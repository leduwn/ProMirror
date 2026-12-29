//! One open WASAPI shared-mode output, at the shortest period the device supports.

use std::ffi::c_void;

use windows::core::{Result, GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioClient3, IAudioRenderClient, IMMDevice, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00AA00389B71);

/// Allow 2.67 ms (128 frames @ 48 kHz) on modern HDA/USB audio drivers without burning CPU on 1 ms wakes.
const MIN_PERIOD_MS: u32 = 2;
const LEGACY_BUFFER_100NS: i64 = 200_000;

pub struct Output {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: OwnedEvent,
    format: SampleFormat,
    pub rate: u32,
    pub channels: usize,
    pub period_frames: u32,
    pub buffer_frames: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SampleFormat {
    F32,
    I16,
    I24,
    I32,
}

impl Output {
    pub unsafe fn open(device: &IMMDevice) -> Result<Self> {
        let (client, period_frames, format) = match Self::open_low_latency(device) {
            Ok(opened) => opened,
            Err(e) => {
                // Older drivers, or another program has fixed the engine period.
                tracing::info!(?e, "low-latency audio period unavailable; using the default one");
                Self::open_default(device)?
            }
        };
        let buffer_frames = client.GetBufferSize()?;
        let event = OwnedEvent(CreateEventW(None, false, false, PCWSTR::null())?);
        client.SetEventHandle(event.0)?;
        Ok(Self {
            render: client.GetService()?,
            client,
            event,
            format: format.samples(),
            rate: format.rate(),
            channels: format.channels(),
            period_frames,
            buffer_frames,
        })
    }

    unsafe fn open_low_latency(device: &IMMDevice) -> Result<(IAudioClient, u32, MixFormat)> {
        let client: IAudioClient3 = device.Activate(CLSCTX_ALL, None)?;
        let format = MixFormat(client.GetMixFormat()?);
        let (mut default, mut step, mut min, mut max) = (0u32, 0u32, 0u32, 0u32);
        client.GetSharedModeEnginePeriod(format.0, &mut default, &mut step, &mut min, &mut max)?;
        let floor = format.rate() * MIN_PERIOD_MS / 1000;
        let period = floor.next_multiple_of(step.max(1)).clamp(min, default.max(min));
        tracing::info!(
            rate = format.rate(),
            min_frames = min,
            default_frames = default,
            step_frames = step,
            chosen_frames = period,
            "WASAPI IAudioClient3 engine periods"
        );
        if let Err(first_err) = client.InitializeSharedAudioStream(
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            period,
            format.0,
            None,
        ) {
            if period != default && default > 0 {
                tracing::info!(
                    ?first_err,
                    default_frames = default,
                    "short WASAPI period locked by another app; retrying IAudioClient3 default period"
                );
                let client2: IAudioClient3 = device.Activate(CLSCTX_ALL, None)?;
                client2.InitializeSharedAudioStream(
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    default,
                    format.0,
                    None,
                )?;
                return Ok((client2.into(), default, format));
            }
            return Err(first_err);
        }
        Ok((client.into(), period, format))
    }

    unsafe fn open_default(device: &IMMDevice) -> Result<(IAudioClient, u32, MixFormat)> {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = MixFormat(client.GetMixFormat()?);
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            LEGACY_BUFFER_100NS,
            0,
            format.0,
            None,
        )?;
        let mut period_100ns = 0i64;
        client.GetDevicePeriod(Some(&mut period_100ns), None)?;
        let frames = (period_100ns.max(10_000) as u64 * format.rate() as u64).div_ceil(10_000_000);
        Ok((client, frames as u32, format))
    }

    pub fn period_ms(&self) -> f64 {
        self.period_frames as f64 * 1000.0 / self.rate as f64
    }

    /// Queues silence for `periods` and starts the device.
    pub unsafe fn start(&self, periods: u32) -> Result<()> {
        let frames = (periods * self.period_frames).min(self.buffer_frames);
        self.render.GetBuffer(frames)?;
        self.render
            .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        self.client.Start()
    }

    /// Waits until the device has taken a period of data. False on timeout.
    pub unsafe fn wait(&self, timeout_ms: u32) -> bool {
        WaitForSingleObject(self.event.0, timeout_ms) == WAIT_OBJECT_0
    }

    /// Frames queued but not yet played. Fails once the device is gone.
    pub unsafe fn padding(&self) -> Result<u32> {
        self.client.GetCurrentPadding()
    }

    pub unsafe fn write(&self, samples: &[[f32; 2]]) -> Result<()> {
        let frames = samples.len() as u32;
        let dst = self.render.GetBuffer(frames)?;
        match self.format {
            SampleFormat::F32 => self.fill(dst, samples, f32::to_le_bytes),
            SampleFormat::I16 => {
                self.fill(dst, samples, |s| ((s * 32_767.0).round() as i16).to_le_bytes())
            }
            SampleFormat::I24 => self.fill(dst, samples, |s| {
                let b = ((s * 8_388_607.0).round() as i32).to_le_bytes();
                [b[0], b[1], b[2]]
            }),
            SampleFormat::I32 => self.fill(dst, samples, |s| {
                ((s as f64 * 2_147_483_647.0).round() as i32).to_le_bytes()
            }),
        }
        self.render.ReleaseBuffer(frames, 0)
    }

    unsafe fn fill<const N: usize>(
        &self,
        dst: *mut u8,
        samples: &[[f32; 2]],
        encode: impl Fn(f32) -> [u8; N],
    ) {
        let out = std::slice::from_raw_parts_mut(dst, samples.len() * self.channels * N);
        for (frame, &[l, r]) in out.chunks_exact_mut(self.channels * N).zip(samples) {
            frame.fill(0);
            if self.channels == 1 {
                frame.copy_from_slice(&encode(0.5 * (l + r)));
            } else {
                frame[..N].copy_from_slice(&encode(l));
                frame[N..2 * N].copy_from_slice(&encode(r));
            }
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct OwnedEvent(HANDLE);

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The engine's mix format, freed on drop.
struct MixFormat(*mut WAVEFORMATEX);

impl MixFormat {
    fn rate(&self) -> u32 {
        unsafe { (*self.0).nSamplesPerSec }
    }

    fn channels(&self) -> usize {
        unsafe { (*self.0).nChannels as usize }
    }

    fn samples(&self) -> SampleFormat {
        let wf = unsafe { *self.0 };
        let (tag, bits) = (wf.wFormatTag, wf.wBitsPerSample);
        let is_float = tag == WAVE_FORMAT_IEEE_FLOAT
            || (tag == WAVE_FORMAT_EXTENSIBLE && wf.cbSize >= 22 && {
                let ext = self.0 as *const WAVEFORMATEXTENSIBLE;
                unsafe { std::ptr::addr_of!((*ext).SubFormat).read_unaligned() == SUBTYPE_IEEE_FLOAT }
            });
        match bits {
            32 if is_float => SampleFormat::F32,
            32 => SampleFormat::I32,
            24 => SampleFormat::I24,
            _ => SampleFormat::I16,
        }
    }
}

impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) }
    }
}
