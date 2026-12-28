use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::core::{implement, Error, HRESULT, IUnknown, Interface, PROPVARIANT, Result, GUID};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER};
use windows::Win32::Media::MediaFoundation::{
    IMFAsyncCallback, IMFAttributes, IMFGetService, IMFGetService_Impl, IMFMediaEvent,
    IMFMediaEventGenerator_Impl, IMFMediaEventQueue, IMFMediaSource, IMFMediaSourceEx,
    IMFMediaSourceEx_Impl, IMFMediaSource_Impl, IMFMediaStream2, IMFPresentationDescriptor,
    IMFStreamDescriptor, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFCreateAttributes,
    MFCreateEventQueue, MFCreatePresentationDescriptor, MFMEDIASOURCE_IS_LIVE,
    MF_DEVICESTREAM_FRAMESERVER_SHARED, MF_DEVICESTREAM_STREAM_CATEGORY, MF_DEVICESTREAM_STREAM_ID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_CATEGORY,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_HW_SOURCE, MF_E_INVALID_STATE_TRANSITION,
    MF_E_NO_MORE_TYPES, MF_E_SHUTDOWN, MF_E_UNSUPPORTED_SERVICE, MENewStream, MESourceStarted,
    MESourceStopped, MEUpdatedStream,
};

use crate::guids::{
    KSCATEGORY_VIDEO_CAMERA, MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
    MF_FRAME_SOURCE_TYPES_COLOR, PINNAME_VIDEO_CAPTURE,
};
use crate::stream::ProMirrorMediaStream;

struct SourceInner {
    stream: Option<IMFMediaStream2>,
    stream_impl: Option<*const ProMirrorMediaStream>,
    stream_desc: Option<IMFStreamDescriptor>,
    started_once: bool,
}

unsafe impl Send for SourceInner {}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
pub struct ProMirrorMediaSource {
    event_queue: IMFMediaEventQueue,
    source_attrs: IMFAttributes,
    stream_attrs: IMFAttributes,
    inner: Mutex<SourceInner>,
    is_shutdown: AtomicBool,
}

impl ProMirrorMediaSource {
    pub unsafe fn create(
        activate_attrs: Option<&IMFAttributes>,
        slot: usize,
    ) -> Result<IMFMediaSourceEx> {
        let event_queue = MFCreateEventQueue()?;

        let mut source_attrs = None;
        MFCreateAttributes(&mut source_attrs, 8)?;
        let source_attrs = source_attrs.unwrap();
        // Copy Windows 11 FrameServer attributes (MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
        // MF_VIRTUALCAMERA_CONFIGURATION_ENDPOINT_ID, FRIENDLY_NAME, etc.) set on IMFActivate!
        if let Some(src_a) = activate_attrs {
            let _ = src_a.CopyAllItems(&source_attrs);
        }
        source_attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        source_attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_CATEGORY,
            &KSCATEGORY_VIDEO_CAMERA,
        )?;
        source_attrs.SetUINT32(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_HW_SOURCE, 0)?;
        source_attrs.SetUINT32(
            &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
            MF_FRAME_SOURCE_TYPES_COLOR,
        )?;

        let mut stream_attrs = None;
        MFCreateAttributes(&mut stream_attrs, 8)?;
        let stream_attrs = stream_attrs.unwrap();
        stream_attrs.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
        stream_attrs.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        stream_attrs.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        stream_attrs.SetUINT32(
            &MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES,
            MF_FRAME_SOURCE_TYPES_COLOR,
        )?;

        let obj = Self {
            event_queue,
            source_attrs,
            stream_attrs,
            inner: Mutex::new(SourceInner {
                stream: None,
                stream_impl: None,
                stream_desc: None,
                started_once: false,
            }),
            is_shutdown: AtomicBool::new(false),
        };
        let iface: IMFMediaSourceEx = obj.into();

        // Create the single video capture stream (id = 0) bound to this camera slot (0..4).
        let src_base: IMFMediaSource = iface.cast()?;
        let (stream, desc) = ProMirrorMediaStream::create(src_base, 0, slot)?;

        // Keep reference to stream & descriptor inside our inner state.
        // We access `ProMirrorMediaStream` methods via its COM interface / helper.
        {
            let src_impl: &ProMirrorMediaSource = windows::core::AsImpl::as_impl(&iface);
            let stream_impl: &ProMirrorMediaStream = windows::core::AsImpl::as_impl(&stream);
            let mut guard = src_impl.inner.lock().unwrap();
            guard.stream_impl = Some(stream_impl as *const ProMirrorMediaStream);
            guard.stream = Some(stream);
            guard.stream_desc = Some(desc);
        }

        Ok(iface)
    }
}

impl IMFMediaEventGenerator_Impl for ProMirrorMediaSource_Impl {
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

impl IMFMediaSource_Impl for ProMirrorMediaSource_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        let guard = self.inner.lock().unwrap();
        let desc = guard
            .stream_desc
            .clone()
            .ok_or_else(|| Error::from(MF_E_SHUTDOWN))?;
        unsafe {
            let pd = MFCreatePresentationDescriptor(Some(&[Some(desc)]))?;
            pd.SelectStream(0)?;
            Ok(pd)
        }
    }

    fn Start(
        &self,
        ppresentationdescriptor: Option<&IMFPresentationDescriptor>,
        _pguidtimeformat: *const GUID,
        pvarstartposition: *const PROPVARIANT,
    ) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        let mut guard = self.inner.lock().unwrap();
        let stream = guard
            .stream
            .clone()
            .ok_or_else(|| Error::from(MF_E_SHUTDOWN))?;
        let stream_ptr = guard.stream_impl.ok_or_else(|| Error::from(MF_E_SHUTDOWN))?;

        // Apply any media type selected on the passed presentation descriptor.
        if let Some(pd) = ppresentationdescriptor {
            unsafe {
                let mut selected = windows::Win32::Foundation::BOOL(0);
                let mut sd_opt = None;
                if pd.GetStreamDescriptorByIndex(0, &mut selected, &mut sd_opt).is_ok() {
                    if let Some(sd) = sd_opt {
                        if let Ok(h_in) = sd.GetMediaTypeHandler() {
                            if let Ok(mt) = h_in.GetCurrentMediaType() {
                                if let Some(our_sd) = guard.stream_desc.as_ref() {
                                    if let Ok(h_our) = our_sd.GetMediaTypeHandler() {
                                        let _ = h_our.SetCurrentMediaType(&mt);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let is_update = guard.started_once;
        guard.started_once = true;
        drop(guard);

        crate::vcam_log(&format!("MediaSource::Start is_update={is_update}"));

        unsafe {
            // CRITICAL: Transition stream to RUNNING state *BEFORE* queuing MENewStream /
            // MESourceStarted! Otherwise Windows 11 FrameServer's event thread immediately calls
            // RequestSample() before start_stream() sets running=true and aborts with 0x0 black!
            (&*stream_ptr).start_stream(pvarstartposition)?;

            let stream_unk: IUnknown = stream.cast()?;
            let evt_id = if is_update {
                MEUpdatedStream.0 as u32
            } else {
                MENewStream.0 as u32
            };
            self.event_queue.QueueEventParamUnk(
                evt_id,
                &GUID::zeroed(),
                windows::core::HRESULT(0),
                &stream_unk,
            )?;

            let pv = if pvarstartposition.is_null() {
                PROPVARIANT::default()
            } else {
                (*pvarstartposition).clone()
            };
            self.event_queue.QueueEventParamVar(
                MESourceStarted.0 as u32,
                &GUID::zeroed(),
                windows::core::HRESULT(0),
                &pv,
            )?;
        }
        Ok(())
    }

    fn Stop(&self) -> Result<()> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        let stream_ptr = self.inner.lock().unwrap().stream_impl;
        unsafe {
            if let Some(ptr) = stream_ptr {
                let _ = (&*ptr).stop_stream();
            }
            self.event_queue.QueueEventParamVar(
                MESourceStopped.0 as u32,
                &GUID::zeroed(),
                windows::core::HRESULT(0),
                &PROPVARIANT::default(),
            )?;
        }
        Ok(())
    }

    fn Pause(&self) -> Result<()> {
        Err(Error::from(MF_E_INVALID_STATE_TRANSITION))
    }

    fn Shutdown(&self) -> Result<()> {
        if self.is_shutdown.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let mut guard = self.inner.lock().unwrap();
        let stream_ptr = guard.stream_impl.take();
        let _stream_hold = guard.stream.take();
        guard.stream_desc = None;
        drop(guard);

        unsafe {
            if let Some(ptr) = stream_ptr {
                (&*ptr).shutdown_stream();
            }
            let _ = self.event_queue.Shutdown();
        }
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for ProMirrorMediaSource_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        Ok(self.source_attrs.clone())
    }

    fn GetStreamAttributes(&self, dwstreamidentifier: u32) -> Result<IMFAttributes> {
        if self.is_shutdown.load(Ordering::Acquire) {
            return Err(Error::from(MF_E_SHUTDOWN));
        }
        if dwstreamidentifier != 0 {
            return Err(Error::from(MF_E_NO_MORE_TYPES));
        }
        Ok(self.stream_attrs.clone())
    }

    fn SetD3DManager(&self, _pmanager: Option<&IUnknown>) -> Result<()> {
        // Software camera source allocates system-memory samples cleanly on all GPUs.
        Ok(())
    }
}

impl IMFGetService_Impl for ProMirrorMediaSource_Impl {
    fn GetService(
        &self,
        _guidservice: *const GUID,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppvobject = std::ptr::null_mut();
            if *riid == IKsControl::IID {
                let ks: IKsControl = self.cast()?;
                return ks.query(riid, ppvobject).ok();
            }
        }
        Err(Error::from(MF_E_UNSUPPORTED_SERVICE))
    }
}

// ERROR_SET_NOT_FOUND = 0x80070492 (standard KS response for unsupported camera control sets).
const E_PROP_SET_UNSUPPORTED: HRESULT = HRESULT(0x8007_0492u32 as i32);

impl IKsControl_Impl for ProMirrorMediaSource_Impl {
    fn KsProperty(
        &self,
        _property: *const KSIDENTIFIER,
        _propertylength: u32,
        _propertydata: *mut c_void,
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
        _methoddata: *mut c_void,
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
        _eventdata: *mut c_void,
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
