//! Transport-agnostic QuickTime CMIO USB session state machine (`FUN_10029b70`,
//! `FUN_1002ad20`, `FUN_1002a7d0`, `FUN_10029420`).

use std::time::{Duration, Instant};

use crate::cm_types::{fourcc, AudioStreamBasicDescription, CmTime};
use crate::fdsc::{FormatDescription, VideoFormatDescription};
use crate::packets::{
    build_asyn_hpa0, build_asyn_hpa1, build_asyn_hpd0, build_asyn_hpd1, build_asyn_need,
    build_ping, build_reply_afmt_ok, build_reply_clock_ref, build_reply_skew, build_reply_time,
    build_reply_u32_zero, decode_packet_ref, CmioFramer, CmioPacketRef,
};
use crate::sbuf::{SampleBufferRef, ScreenRotation};
use crate::Result;

/// Abstraction over a USB Bulk IN/OUT pipe so [`CmioSession`] runs identically on real
/// 64-bit Windows USB hardware and deterministic in-memory loopback tests.
pub trait UsbTransport {
    /// Read up to `buf.len()` bytes from the Bulk IN endpoint.
    /// Return `Ok(0)` on read timeout (non-fatal idle tick).
    fn bulk_read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize>;

    /// Write the full packet `data` to the Bulk OUT endpoint.
    fn bulk_write(&mut self, data: &[u8], timeout: Duration) -> Result<()>;
}

/// Configuration for a QuickTime CMIO USB mirroring session.
#[derive(Debug, Clone)]
pub struct CmioConfig {
    /// Advertised display width in `hpd1` (default `2560.0`, `DAT_10060e80`).
    pub display_width: f64,
    /// Advertised display height in `hpd1` (default `1440.0`, `DAT_10060e78`).
    pub display_height: f64,
    /// Audio format advertised in `hpa1` (default 48 kHz 16-bit stereo LPCM).
    pub audio_format: AudioStreamBasicDescription,
    /// Bulk I/O timeout per read/write call (default 200 ms, matching `FUN_1001db30`).
    pub io_timeout: Duration,
}

impl Default for CmioConfig {
    fn default() -> Self {
        Self {
            display_width: 2560.0,
            display_height: 1440.0,
            audio_format: AudioStreamBasicDescription::default_lpcm_48k(),
            io_timeout: Duration::from_millis(200),
        }
    }
}

/// High-level events produced by [`CmioSession`] for the media / D3D11VA / WASAPI pipeline.
#[derive(Debug, Clone, PartialEq)]
pub enum CmioEvent {
    /// Video dimensions or SPS/PPS changed (from `feed` `fdsc`).
    VideoFormatChanged {
        width: u32,
        height: u32,
        codec: u32,
        sps_pps_annex_b: Vec<u8>,
    },
    /// Decoded H.264 Annex-B video access unit (with SPS/PPS prepended on IDR frames).
    VideoFrame {
        annex_b: Vec<u8>,
        pts_us: u64,
        is_keyframe: bool,
        rotation: Option<ScreenRotation>,
    },
    /// Audio format update (typically 48 kHz, 2ch, 16-bit LPCM).
    AudioFormatChanged(AudioStreamBasicDescription),
    /// Raw LPCM audio samples (`eat!` `sdat`).
    AudioPcm {
        pcm_bytes: Vec<u8>,
        pts_us: u64,
        sample_rate: u32,
        channels: u16,
    },
    /// Device requested stream stop (`SYNC/stop`).
    DeviceStopped,
}

/// Monotonic CoreMedia host clock (`FUN_10020bc0` / `FUN_10020ac0`).
#[derive(Debug, Clone)]
pub struct CmioClock {
    pub local_ref: u64,
    pub device_ref: u64,
    pub timescale: u32,
    pub start: Instant,
    pub skew_hz: f64,
}

impl CmioClock {
    pub fn new(local_ref: u64, device_ref: u64) -> Self {
        Self {
            local_ref,
            device_ref,
            timescale: 1_000_000_000,
            start: Instant::now(),
            skew_hz: 48_000.0,
        }
    }

    pub fn current_time(&self) -> CmTime {
        let elapsed_ns = self.start.elapsed().as_nanos() as i64;
        CmTime::new(elapsed_ns, self.timescale, CmTime::FLAG_VALID, 0)
    }
}

/// Stateful QuickTime CMIO USB protocol session.
pub struct CmioSession<T: UsbTransport> {
    transport: T,
    config: CmioConfig,
    framer: CmioFramer,
    read_buf: Vec<u8>,

    audio_clock: Option<CmioClock>,
    device_clock: Option<CmioClock>,
    video_clock_ref: Option<u64>,

    cached_video_fmt: Option<VideoFormatDescription>,
    cached_video_params: Option<Vec<u8>>,
    cached_audio_fmt: AudioStreamBasicDescription,

    // Real-time audio clock skew tracking (`FUN_10020990`) preventing long-session drift
    first_audio_sample: Option<(u64, Instant)>,
    last_audio_skew_hz: f64,

    video_frames: u64,
    audio_frames: u64,
    stopped: bool,
}

impl<T: UsbTransport> CmioSession<T> {
    pub fn new(transport: T, config: CmioConfig) -> Self {
        let cached_audio_fmt = config.audio_format;
        Self {
            transport,
            config,
            framer: CmioFramer::new(),
            // 256 KB Bulk IN buffer: receives full 150-260 KB iPhone IDR frames in 1-2 USB syscalls!
            read_buf: vec![0u8; 256 * 1024],
            audio_clock: None,
            device_clock: None,
            video_clock_ref: None,
            cached_video_fmt: None,
            cached_video_params: None,
            cached_audio_fmt,
            first_audio_sample: None,
            last_audio_skew_hz: cached_audio_fmt.sample_rate,
            video_frames: 0,
            audio_frames: 0,
            stopped: false,
        }
    }

    /// Initiate the QuickTime CMIO USB stream by sending the initial 16-byte `PING`
    /// (`FUN_1001db30` line 24136, 1000 ms timeout).
    pub fn start(&mut self) -> Result<()> {
        let ping = build_ping();
        let timeout = self.config.io_timeout.max(Duration::from_millis(1000));
        self.transport.bulk_write(&ping, timeout)
    }

    /// Perform one Bulk IN read + drain and process every complete CMIO packet zero-copy,
    /// automatically sending protocol replies (`PING`, `rply`, `hpd1`, `hpa1`, `need`)
    /// and returning any resulting media events.
    pub fn poll_once(&mut self) -> Result<Vec<CmioEvent>> {
        let n = self
            .transport
            .bulk_read(&mut self.read_buf, self.config.io_timeout)?;
        if n > 0 {
            self.framer.push(&self.read_buf[..n]);
        }
        let mut events = Vec::new();
        loop {
            // Borrow packet slice directly from `self.framer` (zero extra `Vec` allocation!)
            let pkt_res = {
                let Some(raw) = self.framer.next_packet_slice()? else {
                    break;
                };
                match decode_packet_ref(raw)? {
                    CmioPacketRef::Ping { .. } => {
                        let echo = build_ping();
                        self.transport.bulk_write(&echo, self.config.io_timeout)?;
                        Ok(())
                    }
                    CmioPacketRef::Sync {
                        clock_ref,
                        sub_magic,
                        correlation_id,
                        body,
                    } => handle_sync_ref(
                        &mut self.transport,
                        &self.config,
                        &mut self.audio_clock,
                        &mut self.device_clock,
                        &mut self.video_clock_ref,
                        self.last_audio_skew_hz,
                        &mut self.stopped,
                        clock_ref,
                        sub_magic,
                        correlation_id,
                        body,
                        &mut events,
                    ),
                    CmioPacketRef::Asyn {
                        clock_ref,
                        sub_magic,
                        body,
                    } => handle_asyn_ref(
                        &mut self.transport,
                        &self.config,
                        self.video_clock_ref,
                        &mut self.cached_video_fmt,
                        &mut self.cached_video_params,
                        &mut self.cached_audio_fmt,
                        &mut self.first_audio_sample,
                        &mut self.last_audio_skew_hz,
                        &mut self.video_frames,
                        &mut self.audio_frames,
                        clock_ref,
                        sub_magic,
                        body,
                        &mut events,
                    ),
                    CmioPacketRef::Unknown { magic, .. } => {
                        tracing::debug!("ignoring unknown CMIO packet 0x{magic:08X}");
                        Ok(())
                    }
                }
            };
            pkt_res?;
        }
        self.framer.compact_if_empty();
        Ok(events)
    }

    /// Gracefully stop mirroring on the iOS device (`FUN_10029420`: sends `hpa0`, then `hpd0` twice).
    pub fn stop(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        if let Some(audio_clk) = &self.audio_clock {
            let hpa0 = build_asyn_hpa0(audio_clk.device_ref);
            let _ = self.transport.bulk_write(&hpa0, self.config.io_timeout);
        }
        let hpd0 = build_asyn_hpd0();
        let _ = self.transport.bulk_write(&hpd0, self.config.io_timeout);
        let _ = self.transport.bulk_write(&hpd0, self.config.io_timeout);

        // Drain & acknowledge the device's trailing SYNC/stop reply (up to 150 ms) so
        // the Bulk IN FIFO is clean for immediate reconnect without unplugging the cable.
        let drain_deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < drain_deadline {
            let n = match self
                .transport
                .bulk_read(&mut self.read_buf, Duration::from_millis(50))
            {
                Ok(n) if n > 0 => n,
                _ => break,
            };
            self.framer.push(&self.read_buf[..n]);
            while let Ok(Some(raw)) = self.framer.next_packet_slice() {
                if let Ok(CmioPacketRef::Sync {
                    sub_magic,
                    correlation_id,
                    ..
                }) = decode_packet_ref(raw)
                {
                    let reply = build_reply_u32_zero(correlation_id);
                    let _ = self.transport.bulk_write(&reply, Duration::from_millis(100));
                    if sub_magic == fourcc::STOP {
                        self.framer.compact_if_empty();
                        return Ok(());
                    }
                }
            }
            self.framer.compact_if_empty();
        }
        Ok(())
    }

    pub fn video_frame_count(&self) -> u64 {
        self.video_frames
    }

    pub fn audio_frame_count(&self) -> u64 {
        self.audio_frames
    }

    pub fn transport_ref(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }
}

fn find_clock_ref<'a>(
    audio_clock: &'a Option<CmioClock>,
    device_clock: &'a Option<CmioClock>,
    clock_ref: u64,
) -> Option<&'a CmioClock> {
    if let Some(c) = audio_clock {
        if c.local_ref == clock_ref || c.device_ref == clock_ref {
            return Some(c);
        }
    }
    if let Some(c) = device_clock {
        if c.local_ref == clock_ref || c.device_ref == clock_ref {
            return Some(c);
        }
    }
    audio_clock.as_ref().or(device_clock.as_ref())
}

/// Handle all 8 verified `SYNC` sub-types (`FUN_1002ad20`) zero-copy.
#[allow(clippy::too_many_arguments)]
fn handle_sync_ref<T: UsbTransport>(
    transport: &mut T,
    config: &CmioConfig,
    audio_clock: &mut Option<CmioClock>,
    device_clock: &mut Option<CmioClock>,
    video_clock_ref: &mut Option<u64>,
    last_audio_skew_hz: f64,
    stopped: &mut bool,
    clock_ref: u64,
    sub_magic: u32,
    correlation_id: u64,
    body: &[u8],
    events: &mut Vec<CmioEvent>,
) -> Result<()> {
    let timeout = config.io_timeout;
    match sub_magic {
        fourcc::GO => {
            let reply = build_reply_u32_zero(correlation_id);
            transport.bulk_write(&reply, timeout)?;
        }
        fourcc::CWPA => {
            let dev_audio_ref = if body.len() >= 8 {
                u64::from_le_bytes(body[0..8].try_into().unwrap())
            } else {
                clock_ref
            };
            let local_audio_ref = dev_audio_ref.wrapping_add(1000);
            *audio_clock = Some(CmioClock::new(local_audio_ref, dev_audio_ref));

            let hpd1 = build_asyn_hpd1(config.display_width, config.display_height);
            let reply = build_reply_clock_ref(correlation_id, local_audio_ref);
            let hpa1 = build_asyn_hpa1(dev_audio_ref, config.audio_format);

            transport.bulk_write(&hpd1, timeout)?;
            transport.bulk_write(&reply, timeout)?;
            transport.bulk_write(&hpd1, timeout)?;
            transport.bulk_write(&hpa1, timeout)?;
        }
        fourcc::CLOK => {
            let local_ref = clock_ref.wrapping_add(0x1_0000);
            *device_clock = Some(CmioClock::new(local_ref, clock_ref));
            let reply = build_reply_clock_ref(correlation_id, local_ref);
            transport.bulk_write(&reply, timeout)?;
        }
        fourcc::CVRP => {
            let dev_video_ref = if body.len() >= 8 {
                u64::from_le_bytes(body[0..8].try_into().unwrap())
            } else {
                clock_ref
            };
            *video_clock_ref = Some(dev_video_ref);
            let need = build_asyn_need(dev_video_ref);
            transport.bulk_write(&need, timeout)?;
            let reply =
                build_reply_clock_ref(correlation_id, dev_video_ref.wrapping_add(0x10_00AF));
            transport.bulk_write(&reply, timeout)?;
        }
        fourcc::AFMT => {
            let reply = build_reply_afmt_ok(correlation_id);
            transport.bulk_write(&reply, timeout)?;
        }
        fourcc::TIME => {
            let now = find_clock_ref(audio_clock, device_clock, clock_ref)
                .map(CmioClock::current_time)
                .unwrap_or_else(|| CmTime::valid_nanos(0));
            let reply = build_reply_time(correlation_id, now);
            transport.bulk_write(&reply, timeout)?;
        }
        fourcc::SKEW => {
            let skew = if last_audio_skew_hz.is_finite()
                && (47_900.0..=48_100.0).contains(&last_audio_skew_hz)
            {
                last_audio_skew_hz
            } else {
                find_clock_ref(audio_clock, device_clock, clock_ref)
                    .map(|c| c.skew_hz)
                    .unwrap_or(48_000.0)
            };
            let reply = build_reply_skew(correlation_id, skew);
            transport.bulk_write(&reply, timeout)?;
        }
        fourcc::STOP => {
            let reply = build_reply_u32_zero(correlation_id);
            transport.bulk_write(&reply, timeout)?;
            *stopped = true;
            events.push(CmioEvent::DeviceStopped);
        }
        other => {
            tracing::debug!(
                "unhandled SYNC sub-magic 0x{other:08X}, sending zero reply for corr_id={correlation_id}"
            );
            let reply = build_reply_u32_zero(correlation_id);
            transport.bulk_write(&reply, timeout)?;
        }
    }
    Ok(())
}

/// Handle inbound `ASYN` sub-types (`FUN_1002a7d0`) zero-copy with early `ASYN/need` ack.
#[allow(clippy::too_many_arguments)]
fn handle_asyn_ref<T: UsbTransport>(
    transport: &mut T,
    config: &CmioConfig,
    video_clock_ref: Option<u64>,
    cached_video_fmt: &mut Option<VideoFormatDescription>,
    cached_video_params: &mut Option<Vec<u8>>,
    cached_audio_fmt: &mut AudioStreamBasicDescription,
    first_audio_sample: &mut Option<(u64, Instant)>,
    last_audio_skew_hz: &mut f64,
    video_frames: &mut u64,
    audio_frames: &mut u64,
    clock_ref: u64,
    sub_magic: u32,
    body: &[u8],
    events: &mut Vec<CmioEvent>,
) -> Result<()> {
    match sub_magic {
        fourcc::FEED => {
            // Pipeline optimization: send `ASYN/need` IMMEDIATELY before parsing `sbuf` and
            // converting AVCC -> Annex-B so iPhone encodes the next frame in parallel with PC!
            let need_ref = video_clock_ref.unwrap_or(clock_ref);
            let need = build_asyn_need(need_ref);
            transport.bulk_write(&need, config.io_timeout)?;

            let (sbuf, _) = SampleBufferRef::decode(body)?;

            if let Some(FormatDescription::Video(vfmt)) = &sbuf.format_desc {
                let params = vfmt.to_annex_b_params();
                let changed = cached_video_fmt.as_ref() != Some(vfmt);
                *cached_video_fmt = Some(vfmt.clone());
                *cached_video_params = Some(params.clone());
                if changed {
                    events.push(CmioEvent::VideoFormatChanged {
                        width: vfmt.width,
                        height: vfmt.height,
                        codec: vfmt.codec,
                        sps_pps_annex_b: params,
                    });
                }
            }

            if !sbuf.sample_data.is_empty() {
                let (annex_b, is_keyframe) =
                    sbuf.video_to_annex_b(cached_video_params.as_deref())?;
                if !annex_b.is_empty() {
                    *video_frames += 1;
                    events.push(CmioEvent::VideoFrame {
                        annex_b,
                        pts_us: sbuf.output_presentation_ts.to_micros(),
                        is_keyframe,
                        rotation: sbuf.rotation,
                    });
                }
            }
        }
        fourcc::EAT => {
            let (sbuf, _) = SampleBufferRef::decode(body)?;
            if let Some(FormatDescription::Audio(afmt)) = &sbuf.format_desc {
                if *cached_audio_fmt != afmt.asbd {
                    *cached_audio_fmt = afmt.asbd;
                    *last_audio_skew_hz = afmt.asbd.sample_rate;
                    events.push(CmioEvent::AudioFormatChanged(afmt.asbd));
                }
            }
            let pts_us = sbuf.output_presentation_ts.to_micros();
            if pts_us > 0 {
                let now = Instant::now();
                match *first_audio_sample {
                    None => *first_audio_sample = Some((pts_us, now)),
                    Some((start_pts, start_host)) => {
                        let dt_dev_us = pts_us.saturating_sub(start_pts);
                        let dt_host_us = now.duration_since(start_host).as_micros() as u64;
                        if dt_dev_us >= 500_000 && dt_host_us >= 500_000 {
                            let nominal = cached_audio_fmt.sample_rate;
                            let measured = nominal * (dt_host_us as f64 / dt_dev_us as f64);
                            *last_audio_skew_hz = measured.clamp(nominal - 50.0, nominal + 50.0);
                        }
                    }
                }
            }
            if !sbuf.sample_data.is_empty() {
                *audio_frames += 1;
                events.push(CmioEvent::AudioPcm {
                    pcm_bytes: sbuf.sample_data.to_vec(),
                    pts_us,
                    sample_rate: cached_audio_fmt.sample_rate.round() as u32,
                    channels: cached_audio_fmt.channels_per_frame as u16,
                });
            }
        }
        fourcc::SPRP | fourcc::RELS | fourcc::SRAT | fourcc::TBAS | fourcc::TJMP => {
            tracing::trace!(
                "received CMIO clock/property notification 0x{sub_magic:08X} for clock 0x{clock_ref:X}"
            );
        }
        other => {
            tracing::debug!("ignoring unknown ASYN sub-magic 0x{other:08X}");
        }
    }
    Ok(())
}
