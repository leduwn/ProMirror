use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use promirror_ipc::ring::{qpc_delta_ms, qpc_now};
use promirror_ipc::vcam_shm::{
    vcam_last_device_size_path, VcamShmReader, VCAM_FMT_NV12,
};
use windows::core::{implement, Error, HRESULT, IUnknown, Interface, PCWSTR, PROPVARIANT, Result, GUID};
use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HANDLE};
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFAsyncCallback, IMFMediaEvent, IMFMediaEventGenerator_Impl, IMFMediaEventQueue,
    IMFMediaSource, IMFMediaStream2, IMFMediaStream2_Impl, IMFMediaStream_Impl,
    IMFStreamDescriptor, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MF2DBuffer_LockFlags_Write,
    MFCreate2DMediaBuffer, MFCreateEventQueue, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateStreamDescriptor, MFGetSystemTime, MFSampleExtension_CleanPoint,
    MFSampleExtension_DeviceReferenceSystemTime, MFSampleExtension_Token, MFVideoFormat_NV12,
    MFVideoFormat_YUY2, MF_DEVICESTREAM_FRAMESERVER_SHARED, MF_DEVICESTREAM_STREAM_CATEGORY,
    MF_DEVICESTREAM_STREAM_ID, MF_E_INVALIDREQUEST, MF_E_SHUTDOWN, MF_STREAM_STATE, MEMediaSample,
    MEStreamPaused, MEStreamStarted, MEStreamStopped,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

// MF_STREAM_STATE enum values from mfobjects.h
const STREAM_STATE_STOPPED: MF_STREAM_STATE = MF_STREAM_STATE(0);
const STREAM_STATE_PAUSED: MF_STREAM_STATE = MF_STREAM_STATE(1);
const STREAM_STATE_RUNNING: MF_STREAM_STATE = MF_STREAM_STATE(2);

use crate::frame_gen::{blit_shm_to_vcam_buffer, render_standby_frame};
use crate::guids::{
    build_media_type, build_modes_for_native, parse_media_type, VideoModeSpec,
    MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MF_FRAME_SOURCE_TYPES_COLOR,
    PINNAME_VIDEO_CAPTURE, SUPPORTED_MODES,
};

fn read_persisted_native_size(slot: usize) -> Option<(u32, u32)> {
    let text = std::fs::read_to_string(vcam_last_device_size_path(slot)).ok()?;
    let (ws, hs) = text.trim().split_once('x')?;
    let w = ws.trim().parse::<u32>().ok()?;
    let h = hs.trim().parse::<u32>().ok()?;
    if w >= 64 && h >= 64 {
        Some((w & !1, h & !1))
    } else {
        None
    }
}

struct SendUnknown(Option<IUnknown>);
unsafe impl Send for SendUnknown {}

struct SendQueue(IMFMediaEventQueue);
unsafe impl Send for SendQueue {}

struct StreamShared {
    running: bool,
    shutdown: bool,
    mode: VideoModeSpec,
    pending_tokens: VecDeque<SendUnknown>,
}

#[implement(IMFMediaStream2, IKsControl)]
pub struct ProMirrorMediaStream {
    source: IMFMediaSource,
    descriptor: IMFStreamDescriptor,
    event_queue: IMFMediaEventQueue,
    state: Arc<(Mutex<StreamShared>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
    is_shutdown: AtomicBool,
}

impl ProMirrorMediaStream {
    pub unsafe fn create(
        source: IMFMediaSource,
        stream_id: u32,
        slot: usize,
    ) -> Result<(IMFMediaStream2, IMFStreamDescriptor)> {
        // Read live mirrored phone resolution from SHM (or persisted file) so Mode #0
        // ("Recommended / Default") matches the phone 1:1 with ZERO black bars!
        let native = VcamShmReader::open_slot(slot)
            .ok()
            .and_then(|r| r.native_size())
            .or_else(|| read_persisted_native_size(slot));
        let modes = build_modes_for_native(native);
        let default_mode = modes.first().copied().unwrap_or(SUPPORTED_MODES[0]);
        crate::vcam_log(&format!(
            "MediaStream::create slot={} native={:?} default={}x{} fmt={} total_modes={}",
            slot, native, default_mode.width, default_mode.height, default_mode.format, modes.len()
        ));

        let mut types = Vec::with_capacity(modes.len());
        for &spec in &modes {
            types.push(Some(build_media_type(spec)?));
        }

        let descriptor = MFCreateStreamDescriptor(stream_id, &types)?;
        descriptor.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, stream_id)?;
        descriptor.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        descriptor.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        descriptor.SetUINT32(
            &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
            MF_FRAME_SOURCE_TYPES_COLOR,
        )?;

        if let Ok(handler) = descriptor.GetMediaTypeHandler() {
            if let Some(first) = types.first().and_then(|t| t.as_ref()) {
                let _ = handler.SetCurrentMediaType(first);
            }
        }

        let event_queue = MFCreateEventQueue()?;
        let shared = Arc::new((
            Mutex::new(StreamShared {
                running: false,
                shutdown: false,
                mode: default_mode,
                pending_tokens: VecDeque::new(),
            }),
            Condvar::new(),
        ));

        let stream_obj = Self {
            source,
            descriptor: descriptor.clone(),
            event_queue: event_queue.clone(),
            state: shared.clone(),
            worker: Mutex::new(None),
            is_shutdown: AtomicBool::new(false),
        };

        // Spawn pacing sample producer thread so RequestSample never blocks FrameServer COM calls.
        let q_send = SendQueue(event_queue);
        let handle = thread::Builder::new()
            .name(format!("promirror-vcam-stream-{slot}"))
            .spawn(move || stream_worker_loop(shared, q_send, slot))
            .ok();
        *stream_obj.worker.lock().unwrap() = handle;

        let iface: IMFMediaStream2 = stream_obj.into();
        Ok((iface, descriptor))
    }

    pub unsafe fn start_stream(&self, start_pos: *const PROPVARIANT) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }

        let current_mode = self
            .descriptor
            .GetMediaTypeHandler()
            .ok()
            .and_then(|h| h.GetCurrentMediaType().ok())
            .map(|mt| parse_media_type(&mt))
            .unwrap_or(SUPPORTED_MODES[0]);

        {
            let (lock, cvar) = &*self.state;
            let mut st = lock.lock().unwrap();
            st.mode = current_mode;
            st.running = true;
            cvar.notify_all();
        }

        let pv = if start_pos.is_null() {
            PROPVARIANT::default()
        } else {
            (*start_pos).clone()
        };
        self.event_queue
            .QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), windows::core::HRESULT(0), &pv)?;
        Ok(())
    }

    pub unsafe fn stop_stream(&self) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        {
            let (lock, cvar) = &*self.state;
            let mut st = lock.lock().unwrap();
            st.running = false;
            st.pending_tokens.clear();
            cvar.notify_all();
        }
        self.event_queue.QueueEventParamVar(
            MEStreamStopped.0 as u32,
            &GUID::zeroed(),
            windows::core::HRESULT(0),
            &PROPVARIANT::default(),
        )?;
        Ok(())
    }

    pub unsafe fn shutdown_stream(&self) {
        if self.is_shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let (lock, cvar) = &*self.state;
            let mut st = lock.lock().unwrap();
            st.running = false;
            st.shutdown = true;
            st.pending_tokens.clear();
            cvar.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
        let _ = self.event_queue.Shutdown();
    }
}

fn stream_worker_loop(state: Arc<(Mutex<StreamShared>, Condvar)>, queue: SendQueue, slot: usize) {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let pace_timer: Option<HANDLE> = CreateWaitableTimerExW(
            None,
            PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .ok();
        let mut reader: Option<VcamShmReader> = VcamShmReader::open_slot(slot).ok();
        let mut last_open_attempt = qpc_now();
        let mut shm_scratch: Vec<u8> = Vec::with_capacity(4 * 1024 * 1024);
        let mut frame_index: u64 = 0;
        let mut last_emit_qpc = qpc_now();

        loop {
            let (token, mode) = {
                let (lock, cvar) = &*state;
                let mut st = lock.lock().unwrap();
                loop {
                    if st.shutdown {
                        if let Some(h) = pace_timer {
                            let _ = CloseHandle(h);
                        }
                        if com_ok {
                            CoUninitialize();
                        }
                        return;
                    }
                    if st.running {
                        if let Some(tok) = st.pending_tokens.pop_front() {
                            break (tok, st.mode);
                        }
                    }
                    st = cvar.wait(st).unwrap();
                }
            };

            // Pace output cleanly to negotiated FPS (60 / 90 / 120 FPS) using Windows 11
            // High-Resolution Waitable Timer (~0.5ms accuracy, 0% spin-wait CPU in FrameServer).
            let target_ms = 1000.0 * (mode.fps_den.max(1) as f64) / (mode.fps_num.max(1) as f64);
            let elapsed = qpc_delta_ms(last_emit_qpc, qpc_now());
            let rem = target_ms - elapsed;
            if rem > 0.3 {
                if let Some(h) = pace_timer {
                    let due_100ns = -((rem * 10_000.0) as i64).max(1_000);
                    if SetWaitableTimer(h, &due_100ns, 0, None, None, false).is_ok() {
                        let _ = WaitForSingleObject(h, 50);
                    }
                } else if rem > 1.5 {
                    thread::sleep(Duration::from_millis((rem - 1.0) as u64));
                }
            }
            let now_qpc = qpc_now();
            last_emit_qpc = now_qpc;

            // Lazily connect to ProMirror SHM producer if it started after the camera opened.
            let reader_alive = reader
                .as_ref()
                .map(|r| r.is_producer_alive(2500.0))
                .unwrap_or(false);
            if !reader_alive && qpc_delta_ms(last_open_attempt, now_qpc) > 500.0 {
                last_open_attempt = now_qpc;
                if let Ok(r) = VcamShmReader::open_slot(slot) {
                    reader = Some(r);
                }
            }
            // Notify producer engine of the EXACT negotiated resolution & format so GPU exports 1:1!
            if let Some(r) = reader.as_ref() {
                r.set_consumer_mode(mode.width, mode.height, mode.format);
            }

            let sample_size = mode.sample_size();
            let sample = match MFCreateSample() {
                Ok(s) => s,
                Err(_) => continue,
            };
            let fourcc = if mode.format == VCAM_FMT_NV12 {
                MFVideoFormat_NV12.data1
            } else {
                MFVideoFormat_YUY2.data1
            };
            // CRITICAL: Use MFCreate2DMediaBuffer so Windows 11 FrameServer & OBS DirectShow
            // receive genuine IMF2DBuffer/IMF2DBuffer2 with exact 2D pitch (not flat 1D buffer!).
            let buffer = match MFCreate2DMediaBuffer(mode.width, mode.height, fourcc, false)
                .or_else(|_| MFCreateMemoryBuffer(sample_size))
            {
                Ok(b) => b,
                Err(_) => continue,
            };

            let mut filled_via_2d = false;
            if let Ok(buf2d) = buffer.cast::<IMF2DBuffer2>() {
                let mut scan0 = std::ptr::null_mut();
                let mut pitch = 0i32;
                let mut buf_start = std::ptr::null_mut();
                let mut buf_len = 0u32;
                if buf2d
                    .Lock2DSize(
                        MF2DBuffer_LockFlags_Write,
                        &mut scan0,
                        &mut pitch,
                        &mut buf_start,
                        &mut buf_len,
                    )
                    .is_ok()
                {
                    if !buf_start.is_null()
                        && pitch == mode.stride() as i32
                        && buf_len >= sample_size
                    {
                        let dst_slice =
                            std::slice::from_raw_parts_mut(buf_start, sample_size as usize);
                        fill_sample_pixels(
                            reader.as_ref(),
                            &mut shm_scratch,
                            mode,
                            frame_index,
                            dst_slice,
                        );
                        filled_via_2d = true;
                    }
                    let _ = buf2d.Unlock2D();
                    if filled_via_2d {
                        let _ = buffer.SetCurrentLength(sample_size);
                    }
                }
            }

            if !filled_via_2d {
                let mut dst_ptr = std::ptr::null_mut();
                let mut max_len = 0u32;
                if buffer.Lock(&mut dst_ptr, Some(&mut max_len), None).is_ok() && !dst_ptr.is_null()
                {
                    let len = (sample_size as usize).min(max_len as usize);
                    let dst_slice = std::slice::from_raw_parts_mut(dst_ptr, len);
                    if len >= sample_size as usize {
                        fill_sample_pixels(
                            reader.as_ref(),
                            &mut shm_scratch,
                            mode,
                            frame_index,
                            dst_slice,
                        );
                    }
                    let _ = buffer.Unlock();
                    let _ = buffer.SetCurrentLength(sample_size);
                }
            }

            let _ = sample.AddBuffer(&buffer);
            // CRITICAL: Windows 11 FrameServer requires live system-clock timestamps from
            // MFGetSystemTime() (100ns units). 0-based timestamps are discarded as stale!
            let now_mf = MFGetSystemTime();
            let _ = sample.SetSampleTime(now_mf);
            let _ = sample.SetSampleDuration(mode.frame_duration_100ns());
            let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
            let _ = sample.SetUINT64(&MFSampleExtension_DeviceReferenceSystemTime, now_mf as u64);

            if let Some(tok) = token.0 {
                let _ = sample.SetUnknown(&MFSampleExtension_Token, &tok);
            }

            if frame_index == 0 {
                crate::vcam_log(&format!(
                    "first MEMediaSample emitted: {}x{} fmt={} fps={}/{} len={} mf_time={}",
                    mode.width, mode.height, mode.format, mode.fps_num, mode.fps_den, sample_size, now_mf
                ));
            }

            let sample_unk: IUnknown = sample.cast().unwrap();
            let _ = queue.0.QueueEventParamUnk(
                MEMediaSample.0 as u32,
                &GUID::zeroed(),
                windows::core::HRESULT(0),
                &sample_unk,
            );
            frame_index = frame_index.wrapping_add(1);
        }
    }
}

impl IMFMediaEventGenerator_Impl for ProMirrorMediaStream_Impl {
    fn GetEvent(&self, dwflags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        unsafe { self.event_queue.GetEvent(dwflags.0) }
    }

    fn BeginGetEvent(
        &self,
        pcallback: Option<&IMFAsyncCallback>,
        punkstate: Option<&IUnknown>,
    ) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        unsafe { self.event_queue.BeginGetEvent(pcallback, punkstate) }
    }

    fn EndGetEvent(
        &self,
        presult: Option<&windows::Win32::Media::MediaFoundation::IMFAsyncResult>,
    ) -> Result<IMFMediaEvent> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        unsafe { self.event_queue.EndGetEvent(presult) }
    }

    fn QueueEvent(
        &self,
        met: u32,
        guidextendedtype: *const GUID,
        hrstatus: windows::core::HRESULT,
        pvvalue: *const PROPVARIANT,
    ) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        unsafe {
            let ext = if guidextendedtype.is_null() {
                GUID::zeroed()
            } else {
                *guidextendedtype
            };
            let pv = if pvvalue.is_null() {
                PROPVARIANT::default()
            } else {
                (*pvvalue).clone()
            };
            self.event_queue
                .QueueEventParamVar(met, &ext, hrstatus, &pv)
        }
    }
}

impl IMFMediaStream_Impl for ProMirrorMediaStream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        Ok(self.source.clone())
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        Ok(self.descriptor.clone())
    }

    fn RequestSample(&self, ptoken: Option<&IUnknown>) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        if !st.running {
            return Err(Error::from(MF_E_INVALIDREQUEST));
        }
        st.pending_tokens.push_back(SendUnknown(ptoken.cloned()));
        cvar.notify_one();
        Ok(())
    }
}

impl IMFMediaStream2_Impl for ProMirrorMediaStream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        unsafe {
            if value == STREAM_STATE_RUNNING {
                self.start_stream(std::ptr::null())
            } else if value == STREAM_STATE_PAUSED {
                {
                    let (lock, cvar) = &*self.state;
                    let mut st = lock.lock().unwrap();
                    st.running = false;
                    cvar.notify_all();
                }
                self.event_queue.QueueEventParamVar(
                    MEStreamPaused.0 as u32,
                    &GUID::zeroed(),
                    windows::core::HRESULT(0),
                    &PROPVARIANT::default(),
                )?;
                Ok(())
            } else if value == STREAM_STATE_STOPPED {
                self.stop_stream()
            } else {
                Err(Error::from(E_INVALIDARG))
            }
        }
    }

    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        if st.running {
            Ok(STREAM_STATE_RUNNING)
        } else {
            Ok(STREAM_STATE_STOPPED)
        }
    }
}

const E_PROP_SET_UNSUPPORTED: HRESULT = HRESULT(0x8007_0492u32 as i32);

impl IKsControl_Impl for ProMirrorMediaStream_Impl {
    fn KsProperty(
        &self,
        _property: *const KSIDENTIFIER,
        _propertylength: u32,
        _propertydata: *mut std::ffi::c_void,
        _datalength: u32,
        bytesreturned: *mut u32,
    ) -> Result<()> {
        if !bytesreturned.is_null() {
            unsafe {
                *bytesreturned = 0;
            }
        }
        Err(Error::from(E_PROP_SET_UNSUPPORTED))
    }

    fn KsMethod(
        &self,
        _method: *const KSIDENTIFIER,
        _methodlength: u32,
        _methoddata: *mut std::ffi::c_void,
        _datalength: u32,
        bytesreturned: *mut u32,
    ) -> Result<()> {
        if !bytesreturned.is_null() {
            unsafe {
                *bytesreturned = 0;
            }
        }
        Err(Error::from(E_PROP_SET_UNSUPPORTED))
    }

    fn KsEvent(
        &self,
        _event: *const KSIDENTIFIER,
        _eventlength: u32,
        _eventdata: *mut std::ffi::c_void,
        _datalength: u32,
        bytesreturned: *mut u32,
    ) -> Result<()> {
        if !bytesreturned.is_null() {
            unsafe {
                *bytesreturned = 0;
            }
        }
        Err(Error::from(E_PROP_SET_UNSUPPORTED))
    }
}

fn fill_sample_pixels(
    reader: Option<&VcamShmReader>,
    shm_scratch: &mut Vec<u8>,
    mode: VideoModeSpec,
    frame_index: u64,
    dst_slice: &mut [u8],
) {
    let mut copied_live = false;
    if let Some(r) = reader {
        if r.is_producer_alive(2500.0) {
            if let Some(meta) = r.read_latest_frame(shm_scratch) {
                blit_shm_to_vcam_buffer(
                    &meta,
                    shm_scratch,
                    mode.width,
                    mode.height,
                    mode.format,
                    dst_slice,
                );
                copied_live = true;
            }
        }
    }
    if !copied_live {
        render_standby_frame(dst_slice, mode.width, mode.height, mode.format, frame_index);
    }
}
