//! 64-bit AirPlay Audio Decoder (`LPCM16`, `AAC-LC`, `AAC-ELD`).
//!
//! Supports three cleanly layered decoding backends with zero 32-bit dependencies:
//! 1. **LPCM16** (`ct = 1`): zero-overhead direct stereo PCM pass-through.
//! 2. **Dynamic 64-bit FDK-AAC** (`fdk-aac-x64.dll` / `libfdk-aac-2.dll` if present):
//!    full ISO/IEC 14496-3 ER AAC-ELD (480 spf, `ASC = [0xF8, 0xE8, 0x50, 0x00]`) & AAC-LC.
//! 3. **Built-in Windows 64-bit Media Foundation `CLSID_CMSAACDecMFT`**:
//!    zero-external-DLL AAC decoder (`MFAudioFormat_AAC` -> 16-bit PCM stereo).

use std::ffi::c_void;
use std::path::PathBuf;

use crate::rtp_audio::AudioCodec;

/// Standard Apple AirPlay Mirroring ER AAC-ELD 44.1 kHz stereo 480-spf `AudioSpecificConfig`.
pub const ASC_AAC_ELD_44100_STEREO_480: [u8; 4] = [0xF8, 0xE8, 0x50, 0x00];
/// Standard AAC-LC 44.1 kHz stereo 1024-spf `AudioSpecificConfig`.
pub const ASC_AAC_LC_44100_STEREO: [u8; 2] = [0x12, 0x10];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedAudioPcm {
    pub sample_rate: u32,
    pub channels: u32,
    /// Interleaved 16-bit little-endian signed PCM bytes (`L, R, L, R, ...`).
    pub pcm_i16_le: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioDecoderBackend {
    LpcmPassthrough,
    FdkAacX64,
    WindowsMediaFoundationAac,
    Unsupported,
}

/// Unified 64-bit AirPlay audio decoder ready to feed `AudioControl::push_direct_pcm`.
pub struct AirPlayAudioDecoder {
    codec: AudioCodec,
    sample_rate: u32,
    channels: u32,
    backend: DecoderInner,
}

enum DecoderInner {
    Lpcm,
    #[cfg(windows)]
    FdkAac(FdkAacX64Decoder),
    #[cfg(windows)]
    MediaFoundation(MfAacDecoder),
    Unsupported,
}

impl AirPlayAudioDecoder {
    pub fn new(codec: AudioCodec, sample_rate: u32, channels: u32) -> Self {
        let sr = if sample_rate >= 8000 { sample_rate } else { 44100 };
        let ch = if channels >= 1 { channels } else { 2 };

        let backend = match codec {
            AudioCodec::Lpcm16Stereo => DecoderInner::Lpcm,
            AudioCodec::AacEld => {
                #[cfg(windows)]
                {
                    if let Ok(fdk) = FdkAacX64Decoder::open(&ASC_AAC_ELD_44100_STEREO_480, 480) {
                        DecoderInner::FdkAac(fdk)
                    } else if let Ok(mf) =
                        MfAacDecoder::new(sr, ch, &ASC_AAC_ELD_44100_STEREO_480)
                    {
                        DecoderInner::MediaFoundation(mf)
                    } else {
                        DecoderInner::Unsupported
                    }
                }
                #[cfg(not(windows))]
                {
                    DecoderInner::Unsupported
                }
            }
            AudioCodec::AacLc => {
                #[cfg(windows)]
                {
                    if let Ok(fdk) = FdkAacX64Decoder::open(&ASC_AAC_LC_44100_STEREO, 1024) {
                        DecoderInner::FdkAac(fdk)
                    } else if let Ok(mf) = MfAacDecoder::new(sr, ch, &ASC_AAC_LC_44100_STEREO) {
                        DecoderInner::MediaFoundation(mf)
                    } else {
                        DecoderInner::Unsupported
                    }
                }
                #[cfg(not(windows))]
                {
                    DecoderInner::Unsupported
                }
            }
            AudioCodec::Alac | AudioCodec::Unknown => DecoderInner::Unsupported,
        };

        Self {
            codec,
            sample_rate: sr,
            channels: ch,
            backend,
        }
    }

    pub fn backend(&self) -> AudioDecoderBackend {
        match &self.backend {
            DecoderInner::Lpcm => AudioDecoderBackend::LpcmPassthrough,
            #[cfg(windows)]
            DecoderInner::FdkAac(_) => AudioDecoderBackend::FdkAacX64,
            #[cfg(windows)]
            DecoderInner::MediaFoundation(_) => AudioDecoderBackend::WindowsMediaFoundationAac,
            DecoderInner::Unsupported => AudioDecoderBackend::Unsupported,
        }
    }

    pub fn codec(&self) -> AudioCodec {
        self.codec
    }

    /// Decodes one decrypted RTP audio access unit into interleaved 16-bit LE PCM.
    pub fn decode(&mut self, access_unit: &[u8]) -> Option<DecodedAudioPcm> {
        if access_unit.is_empty() {
            return None;
        }
        match &mut self.backend {
            DecoderInner::Lpcm => {
                if access_unit.len() % 4 != 0 {
                    return None;
                }
                Some(DecodedAudioPcm {
                    sample_rate: self.sample_rate,
                    channels: self.channels,
                    pcm_i16_le: access_unit.to_vec(),
                })
            }
            #[cfg(windows)]
            DecoderInner::FdkAac(dec) => dec.decode(access_unit).map(|pcm| DecodedAudioPcm {
                sample_rate: self.sample_rate,
                channels: self.channels,
                pcm_i16_le: pcm,
            }),
            #[cfg(windows)]
            DecoderInner::MediaFoundation(dec) => {
                dec.decode(access_unit).map(|pcm| DecodedAudioPcm {
                    sample_rate: self.sample_rate,
                    channels: self.channels,
                    pcm_i16_le: pcm,
                })
            }
            DecoderInner::Unsupported => None,
        }
    }
}

// ================================================================================================
// Backend 1: Dynamic 64-bit Fraunhofer FDK-AAC loader (`fdk-aac-x64.dll` / `libfdk-aac-2.dll`)
// ================================================================================================

#[cfg(windows)]
struct FdkAacX64Decoder {
    _module: windows::Win32::Foundation::HMODULE,
    handle: *mut c_void,
    fn_fill: unsafe extern "C" fn(*mut c_void, *mut *const u8, *const u32, *mut u32) -> i32,
    fn_decode: unsafe extern "C" fn(*mut c_void, *mut i16, i32, u32) -> i32,
    fn_close: unsafe extern "C" fn(*mut c_void),
    pcm_scratch: Vec<i16>,
}

#[cfg(windows)]
unsafe impl Send for FdkAacX64Decoder {}

#[cfg(windows)]
impl FdkAacX64Decoder {
    fn open(asc: &[u8], samples_per_frame: usize) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::{PCSTR, PCWSTR};
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for name in ["fdk-aac-x64.dll", "libfdk-aac-2.dll", "libfdk-aac.dll"] {
                    candidates.push(dir.join(name));
                }
            }
        }
        for name in ["fdk-aac-x64.dll", "libfdk-aac-2.dll"] {
            candidates.push(PathBuf::from(name));
        }

        let mut loaded = None;
        for cand in candidates {
            let wide: Vec<u16> = cand
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(h) = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
                loaded = Some(h);
                break;
            }
        }
        let module = loaded.ok_or_else(|| "no 64-bit fdk-aac DLL found".to_string())?;

        unsafe {
            let p_open = GetProcAddress(module, PCSTR(b"aacDecoder_Open\0".as_ptr()))
                .ok_or("missing aacDecoder_Open")?;
            let p_cfg = GetProcAddress(module, PCSTR(b"aacDecoder_ConfigRaw\0".as_ptr()))
                .ok_or("missing aacDecoder_ConfigRaw")?;
            let p_fill = GetProcAddress(module, PCSTR(b"aacDecoder_Fill\0".as_ptr()))
                .ok_or("missing aacDecoder_Fill")?;
            let p_dec = GetProcAddress(module, PCSTR(b"aacDecoder_DecodeFrame\0".as_ptr()))
                .ok_or("missing aacDecoder_DecodeFrame")?;
            let p_close = GetProcAddress(module, PCSTR(b"aacDecoder_Close\0".as_ptr()))
                .ok_or("missing aacDecoder_Close")?;

            let fn_open: unsafe extern "C" fn(u32, u32) -> *mut c_void = std::mem::transmute(p_open);
            let fn_cfg: unsafe extern "C" fn(*mut c_void, *mut *const u8, *const u32) -> i32 =
                std::mem::transmute(p_cfg);
            let fn_fill = std::mem::transmute(p_fill);
            let fn_decode = std::mem::transmute(p_dec);
            let fn_close: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(p_close);

            // TT_MP4_RAW = 0, nrOfLayers = 1
            let handle = fn_open(0, 1);
            if handle.is_null() {
                return Err("aacDecoder_Open returned null".into());
            }
            let mut ptr = asc.as_ptr();
            let len = asc.len() as u32;
            let err = fn_cfg(handle, &mut ptr, &len);
            if err != 0 {
                fn_close(handle);
                return Err(format!("aacDecoder_ConfigRaw failed: 0x{err:X}"));
            }

            Ok(Self {
                _module: module,
                handle,
                fn_fill,
                fn_decode,
                fn_close,
                pcm_scratch: vec![0i16; samples_per_frame * 2 * 2],
            })
        }
    }

    fn decode(&mut self, au: &[u8]) -> Option<Vec<u8>> {
        let mut ptr = au.as_ptr();
        let size = au.len() as u32;
        let mut valid = size;
        unsafe {
            let err_fill = (self.fn_fill)(self.handle, &mut ptr, &size, &mut valid);
            if err_fill != 0 {
                return None;
            }
            let err_dec = (self.fn_decode)(
                self.handle,
                self.pcm_scratch.as_mut_ptr(),
                self.pcm_scratch.len() as i32,
                0,
            );
            if err_dec != 0 {
                return None;
            }
            // Standard AAC-ELD stereo frame = 480*2 samples; AAC-LC = 1024*2 samples.
            let sample_count = self.pcm_scratch.len() / 2;
            let mut out = Vec::with_capacity(sample_count * 2);
            for &s in &self.pcm_scratch[..sample_count] {
                out.extend_from_slice(&s.to_le_bytes());
            }
            Some(out)
        }
    }
}

#[cfg(windows)]
impl Drop for FdkAacX64Decoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.fn_close)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

// ================================================================================================
// Backend 2: Built-in Windows 64-bit Media Foundation `CLSID_CMSAACDecMFT` (zero external DLLs)
// ================================================================================================

#[cfg(windows)]
pub struct MfAacDecoder {
    mft: windows::Win32::Media::MediaFoundation::IMFTransform,
    out_buf_bytes: u32,
    mf_started: bool,
}

#[cfg(windows)]
unsafe impl Send for MfAacDecoder {}

#[cfg(windows)]
impl MfAacDecoder {
    /// Initializes Microsoft's built-in 64-bit `CLSID_CMSAACDecMFT` decoder with a raw
    /// `AudioSpecificConfig` (e.g. `[0x12, 0x10]` for AAC-LC 44.1 kHz stereo or
    /// `[0xF8, 0xE8, 0x50, 0x00]` for ER AAC-ELD 44.1 kHz stereo).
    pub fn new(sample_rate: u32, channels: u32, asc: &[u8]) -> Result<Self, String> {
        use windows::core::GUID;
        use windows::Win32::Media::MediaFoundation::{
            IMFMediaType, IMFTransform, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType,
            MFMediaType_Audio, MFStartup, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
            MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFSTARTUP_NOSOCKET, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION,
            MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
            MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
            MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_USER_DATA, MF_VERSION,
        };
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
        };

        // CLSID_CMSAACDecMFT = {32D186A7-218F-4C75-8876-DD77273A8999}
        const CLSID_CMS_AAC_DEC_MFT: GUID =
            GUID::from_u128(0x32D186A7_218F_4C75_8876_DD77273A8999);

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mf_started = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok();

            let mft: IMFTransform =
                CoCreateInstance(&CLSID_CMS_AAC_DEC_MFT, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(CLSID_CMSAACDecMFT) failed: {e}"))?;

            // Build MF_MT_USER_DATA: 12-byte HEAACWAVEINFO prefix + raw AudioSpecificConfig.
            let mut user_data = vec![0u8; 12 + asc.len()];
            // wPayloadType = 0 (raw AAC frames), wAudioProfileLevelIndication = 0xFE, wStructType = 0
            user_data[2] = 0xFE;
            user_data[12..].copy_from_slice(asc);

            let in_type: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(in): {e}"))?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0).map_err(|e| e.to_string())?;
            in_type
                .SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0xFE)
                .map_err(|e| e.to_string())?;
            in_type.SetBlob(&MF_MT_USER_DATA, &user_data).map_err(|e| e.to_string())?;

            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("MFT SetInputType(AAC) failed: {e}"))?;

            let block_align = channels * 2;
            let out_type: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(out): {e}"))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).map_err(|e| e.to_string())?;
            out_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align).map_err(|e| e.to_string())?;
            out_type
                .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate * block_align)
                .map_err(|e| e.to_string())?;

            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| format!("MFT SetOutputType(PCM16) failed: {e}"))?;

            let out_info = mft.GetOutputStreamInfo(0).unwrap_or_default();
            let out_buf_bytes = out_info.cbSize.max(16 * 1024);

            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            Ok(Self {
                mft,
                out_buf_bytes,
                mf_started,
            })
        }
    }

    pub fn decode(&mut self, access_unit: &[u8]) -> Option<Vec<u8>> {
        use std::mem::ManuallyDrop;
        use windows::Win32::Media::MediaFoundation::{
            MFCreateMemoryBuffer, MFCreateSample, MFT_OUTPUT_DATA_BUFFER,
        };

        unsafe {
            let in_buf = MFCreateMemoryBuffer(access_unit.len() as u32).ok()?;
            let mut ptr = std::ptr::null_mut();
            in_buf.Lock(&mut ptr, None, None).ok()?;
            std::ptr::copy_nonoverlapping(access_unit.as_ptr(), ptr, access_unit.len());
            let _ = in_buf.Unlock();
            in_buf.SetCurrentLength(access_unit.len() as u32).ok()?;

            let in_sample = MFCreateSample().ok()?;
            in_sample.AddBuffer(&in_buf).ok()?;
            if self.mft.ProcessInput(0, &in_sample, 0).is_err() {
                return None;
            }

            let mut pcm_out = Vec::new();
            loop {
                let out_sample = MFCreateSample().ok()?;
                let out_buf = MFCreateMemoryBuffer(self.out_buf_bytes).ok()?;
                out_sample.AddBuffer(&out_buf).ok()?;

                let mut odb = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(Some(out_sample.clone())),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.mft.ProcessOutput(0, &mut odb, &mut status);
                // Always release ManuallyDrop handles so COM refs never leak.
                let produced = ManuallyDrop::into_inner(std::ptr::read(&odb[0].pSample));
                let _ev = ManuallyDrop::into_inner(std::ptr::read(&odb[0].pEvents));

                if res.is_err() {
                    break;
                }
                if let Some(sample) = produced {
                    if let Ok(buf) = sample.ConvertToContiguousBuffer() {
                        let mut p = std::ptr::null_mut();
                        let mut cur_len = 0u32;
                        if buf.Lock(&mut p, None, Some(&mut cur_len)).is_ok() {
                            if cur_len > 0 && !p.is_null() {
                                pcm_out.extend_from_slice(std::slice::from_raw_parts(
                                    p,
                                    cur_len as usize,
                                ));
                            }
                            let _ = buf.Unlock();
                        }
                    }
                }
            }
            if pcm_out.is_empty() {
                None
            } else {
                Some(pcm_out)
            }
        }
    }
}

#[cfg(windows)]
impl Drop for MfAacDecoder {
    fn drop(&mut self) {
        if self.mf_started {
            unsafe {
                let _ = windows::Win32::Media::MediaFoundation::MFShutdown();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lpcm16_passthrough_decodes_cleanly() {
        let mut dec = AirPlayAudioDecoder::new(AudioCodec::Lpcm16Stereo, 44100, 2);
        assert_eq!(dec.backend(), AudioDecoderBackend::LpcmPassthrough);
        let input = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        let out = dec.decode(&input).unwrap();
        assert_eq!(out.sample_rate, 44100);
        assert_eq!(out.channels, 2);
        assert_eq!(out.pcm_i16_le, input);
        assert!(dec.decode(&[1, 2, 3]).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn windows_mf_aac_lc_initializes_on_64bit_windows() {
        let res = MfAacDecoder::new(44100, 2, &ASC_AAC_LC_44100_STEREO);
        assert!(res.is_ok(), "CLSID_CMSAACDecMFT AAC-LC failed: {:?}", res.err());
    }

    #[cfg(windows)]
    #[test]
    fn probe_windows_mf_aac_eld_support() {
        // Empirical check on the host OS: reports whether built-in CMSAACDecMFT accepts ER AAC-ELD.
        let res = MfAacDecoder::new(44100, 2, &ASC_AAC_ELD_44100_STEREO_480);
        println!(
            "Windows built-in CMSAACDecMFT ER AAC-ELD support = {:?}",
            res.as_ref().map(|_| "SUPPORTED").map_err(|e| e.as_str())
        );
    }
}
