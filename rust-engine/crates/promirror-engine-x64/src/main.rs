mod embedded_view;

// Signal NVIDIA Optimus and AMD Switchable Graphics drivers to ALWAYS bind ProMirror-Engine.exe
// to the High-Performance discrete GPU (NVDEC/VCN + full-clock D3D11) whenever a dGPU is present;
// machines with only an integrated GPU automatically use Intel/AMD iGPU cleanly.
#[no_mangle]
#[used]
pub static NvOptimusEnablement: u32 = 1;

#[no_mangle]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use promirror_audio::wasapi::{AudioControl, WasapiAudioEngine};
use promirror_ipc::control::SharedControlBlock;
use promirror_ipc::protocol::*;
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};
use promirror_ipc::sps::{
    avcc_extradata_to_annexb, avcc_packet_to_annexb, is_annexb, patch_annexb_sps_zero_reorder,
};
use promirror_ipc::vcam_shm::{VcamShmWriter, VCAM_FMT_NV12, VCAM_LAST_DEVICE_SIZE_PATH};
use promirror_vcam::guids::fit_native_size_for_vcam;
use promirror_media::d3d11_ctx::D3d11Context;
use promirror_media::gpu_processor::{ColorGrading, GpuNv12Processor, PreparedSurface};
use promirror_media::mf_decoder::{DecodedSurface, MfH264Decoder};
use promirror_media::scheduling::{preserve_timer_and_boost_process, MmcssGuard};
use promirror_media::vcam_export::GpuVcamExporter;
use promirror_vcam::VirtualCameraSession;
use windows::core::PCSTR;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

use crate::embedded_view::EmbeddedDxgiView;

/// Matches `ProMirror.exe`'s exact DPI awareness (`<dpiAware>True</dpiAware>` = SYSTEM_AWARE)
/// so cross-process `GetClientRect` / `SetWindowPos` match `ProMirror.exe` 1:1 on both single
/// and multi-monitor setups at 100%, 125%, 150%, 175%, and 200% Windows scaling!
fn enable_matching_dpi_awareness() {
    unsafe {
        if let Ok(user32) = LoadLibraryA(PCSTR(b"user32.dll\0".as_ptr())) {
            if let Some(p) = GetProcAddress(user32, PCSTR(b"SetProcessDpiAwarenessContext\0".as_ptr()))
            {
                let f: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(p);
                // DPI_AWARENESS_CONTEXT_SYSTEM_AWARE = (HANDLE)-2 (matches ProMirror.exe manifest!)
                if f(-2isize) != 0 {
                    return;
                }
            }
            if let Some(p) = GetProcAddress(user32, PCSTR(b"SetProcessDPIAware\0".as_ptr())) {
                let f: unsafe extern "system" fn() -> i32 = std::mem::transmute(p);
                let _ = f();
            }
        }
    }
}

/// Non-blocking log writer that offloads disk I/O onto a background thread so
/// `tracing::info!` NEVER stalls the 60fps video decode/render loop on NTFS/Defender spikes.
struct NonBlockingFileWriter {
    tx: mpsc::SyncSender<Vec<u8>>,
}

impl NonBlockingFileWriter {
    fn spawn(mut file: std::fs::File) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(256);
        let _ = std::thread::Builder::new()
            .name("promirror-log-io".into())
            .spawn(move || {
                while let Ok(chunk) = rx.recv() {
                    let _ = file.write_all(&chunk);
                }
                let _ = file.flush();
            });
        Self { tx }
    }
}

struct NonBlockingGuard<'a>(&'a mpsc::SyncSender<Vec<u8>>);

impl<'a> Write for NonBlockingGuard<'a> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.try_send(buf.to_vec());
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for NonBlockingFileWriter {
    type Writer = NonBlockingGuard<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        NonBlockingGuard(&self.tx)
    }
}

fn init_logging() {
    let log_path = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("ProMirror").join("ProMirror").join("log").join("rust-engine.log"));

    if let Some(path) = log_path {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(file) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
        {
            let writer = NonBlockingFileWriter::spawn(file);
            let _ = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(writer)
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn run_hidden(exe: &str, args: &[&str]) -> bool {
    Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Self-contained elevated registration for Windows 11 `ProMirror Video` Virtual Camera.
/// Copies `promirror_vcam.dll` to `C:\ProgramData\ProMirror\promirror_vcam.dll`, sets ACLs for
/// Windows FrameServer (LOCAL SERVICE / AppContainer / Authenticated Users), and registers CLSID.
fn register_vcam_elevated(src_dll: &str) -> i32 {
    let src = Path::new(src_dll);
    if !src.is_file() {
        return 2;
    }
    let install_dir = Path::new(r"C:\ProgramData\ProMirror");
    if std::fs::create_dir_all(install_dir).is_err() {
        return 3;
    }

    // Best-effort cleanup of previous .old files left behind if FrameServer had locked an older DLL.
    if let Ok(entries) = std::fs::read_dir(install_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("promirror_vcam.dll.old") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    let dst = install_dir.join("promirror_vcam.dll");
    if std::fs::copy(src, &dst).is_err() {
        // If FrameServer holds the old DLL open, rename it aside and copy the new DLL cleanly.
        let old = install_dir.join(format!("promirror_vcam.dll.old.{}", std::process::id()));
        let _ = std::fs::rename(&dst, &old);
        if std::fs::copy(src, &dst).is_err() {
            return 4;
        }
    }

    let dir_s = install_dir.to_string_lossy();
    let dst_s = dst.to_string_lossy();
    let _ = run_hidden(
        "icacls.exe",
        &[
            &dir_s,
            "/grant",
            "*S-1-5-19:(OI)(CI)(M)",
            "*S-1-15-2-1:(OI)(CI)(RX)",
            "*S-1-5-11:(OI)(CI)(M)",
            "/T",
            "/Q",
        ],
    );
    let _ = run_hidden(
        "icacls.exe",
        &[
            &dst_s,
            "/grant",
            "*S-1-5-19:(RX)",
            "*S-1-15-2-1:(RX)",
            "*S-1-5-11:(RX)",
            "/Q",
        ],
    );

    let clsid_key = format!(
        r"HKLM\SOFTWARE\Classes\CLSID\{}",
        promirror_vcam::guids::CLSID_PROMIRROR_VCAM_STR
    );
    let inproc_key = format!(r"{}\InprocServer32", clsid_key);

    let ok1 = run_hidden(
        "reg.exe",
        &["add", &clsid_key, "/ve", "/t", "REG_SZ", "/d", "ProMirror Virtual Camera Source", "/f", "/reg:64"],
    );
    let ok2 = run_hidden(
        "reg.exe",
        &["add", &inproc_key, "/ve", "/t", "REG_SZ", "/d", &dst_s, "/f", "/reg:64"],
    );
    let ok3 = run_hidden(
        "reg.exe",
        &["add", &inproc_key, "/v", "ThreadingModel", "/t", "REG_SZ", "/d", "Both", "/f", "/reg:64"],
    );

    if ok1 && ok2 && ok3 { 0 } else { 5 }
}

fn main() {
    // Handle one-shot elevated Virtual Camera registration mode cleanly without touching engine logs.
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(pos) = raw_args.iter().position(|a| a == "--register-vcam") {
        let dll_arg = raw_args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        std::process::exit(register_vcam_elevated(dll_arg));
    }

    init_logging();
    enable_matching_dpi_awareness();

    preserve_timer_and_boost_process();
    let _mmcss = MmcssGuard::enter("Games");

    let mut session = String::from("promirror");
    let mut host_pid: u32 = 0;
    let mut audio_device: Option<String> = None;
    let mut disable_vcam = false;

    let mut args = raw_args.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--session" => {
                if let Some(v) = args.next() {
                    session = v;
                }
            }
            "--host-pid" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u32>().ok()) {
                    host_pid = v;
                }
            }
            "--audio-device" => {
                audio_device = args.next();
            }
            "--no-vcam" => {
                disable_vcam = true;
            }
            _ => {}
        }
    }

    let ctrl_shm =
        SharedControlBlock::create_or_open(&session).expect("failed to open control SHM");
    let ctrl = ctrl_shm.block();
    ctrl.engine_pid
        .store(std::process::id(), Ordering::Release);
    ctrl.shutdown_requested.store(0, Ordering::Release);
    if host_pid == 0 {
        host_pid = ctrl.host_pid.load(Ordering::Acquire);
    }

    let host_handle = if host_pid != 0 {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, host_pid).ok() }
    } else {
        None
    };

    let ctx = D3d11Context::new().expect("D3D11Context init failed");
    let mut processor =
        GpuNv12Processor::new(ctx.device.clone(), ctx.context.clone()).expect("GPU shader init");
    let mut vcam_exporter =
        GpuVcamExporter::new(ctx.device.clone(), ctx.context.clone()).expect("VCam exporter init");
    let mut decoder =
        MfH264Decoder::new(ctx.mf_dxgi_manager.as_ref(), 1920, 1080).expect("H264 decoder init");
    let mut embedded = EmbeddedDxgiView::new().expect("embedded DXGI view init");

    ctrl.hw_decode_active.store(
        if decoder.is_hw_active() { 1 } else { 0 },
        Ordering::Release,
    );

    let v_shm = video_shm_name(&session);
    let v_evt = video_event_name(&session);
    let video_consumer =
        ShmRingConsumer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024)
            .expect("failed to open video ring");

    // Start low-latency WASAPI audio engine (automatically resamples 44.1 -> 48kHz).
    let audio_ctrl = AudioControl::new();
    let audio_engine = WasapiAudioEngine::start(&session, audio_device, audio_ctrl.clone());

    // Virtual Camera (`ProMirror Video`) is controlled dynamically by `ctrl.vcam_enabled`:
    // when OFF, ZERO VCam SHM / FrameServer / GPU readback resources are allocated!
    let mut vcam_writer: Option<VcamShmWriter> = None;
    let mut vcam_session: Option<VirtualCameraSession> = None;
    let mut vcam_registered_size: Option<(u32, u32)> = None;
    let mut last_vcam_start_try = Instant::now() - Duration::from_secs(10);
    ctrl.vcam_active.store(0, Ordering::Release);

    tracing::info!(
        session,
        host_pid,
        adapter = %ctx.adapter_name,
        hw_mft = decoder.is_hw_active(),
        allow_tearing = ctx.allow_tearing,
        vcam_enabled = (!disable_vcam && ctrl.vcam_enabled.load(Ordering::Acquire) != 0),
        "ProMirror-Engine ready (hosting GPU pipeline for ProMirror UI)"
    );

    let mut pkt_buf = Vec::with_capacity(512 * 1024);
    let mut annexb_scratch = Vec::with_capacity(512 * 1024);
    let mut cached_sps_pps = Vec::with_capacity(256);
    let mut au_combined = Vec::with_capacity(512 * 1024);
    let mut decoded_batch = Vec::with_capacity(4);
    let mut vcam_buf = Vec::new();
    let mut full_range = true; // iPhone AirPlay native VUI is BT.709 Full Range (full_range=1)
    let mut monotonic_frame_idx = 0i64;
    let mut in_flight_qpc: VecDeque<(i64, i64)> = VecDeque::with_capacity(16);
    let mut last_prepared: Option<PreparedSurface> = None;
    let mut last_rot: i32 = -1;
    let mut last_cg: ColorGrading = ColorGrading::default();

    let mut last_tick = Instant::now();
    let mut last_rx_instant = Instant::now() - Duration::from_secs(10);
    let mut rx_frames = 0u64;
    let mut out_frames = 0u64;
    let mut dropped_frames = 0u64;
    let mut dec_ms_sum = 0.0f64;
    let mut gpu_ms_sum = 0.0f64;
    let mut e2e_ms_sum = 0.0f64;
    let mut telemetry_log_counter = 0u32;

    loop {
        if ctrl.shutdown_requested.load(Ordering::Acquire) != 0 {
            tracing::info!("shutdown requested by ProMirror host");
            break;
        }
        if let Some(h) = host_handle {
            let exited = unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 };
            if exited {
                tracing::info!(host_pid, "ProMirror host exited; shutting down engine cleanly");
                break;
            }
        }

        // Sync audio mute/volume & live GPU color grading from ProMirror UI.
        audio_ctrl.set_muted(ctrl.audio_muted.load(Ordering::Relaxed) != 0);
        audio_ctrl.set_volume(f32::from_bits(
            ctrl.audio_volume_bits.load(Ordering::Relaxed),
        ));
        let cg = ColorGrading {
            brightness: ((ctrl.color_brightness.load(Ordering::Relaxed).clamp(-50, 50) + 50) as f32) / 50.0,
            contrast: (ctrl.color_contrast.load(Ordering::Relaxed).clamp(50, 150) as f32) / 100.0,
            saturation: (ctrl.color_saturation.load(Ordering::Relaxed).clamp(0, 200) as f32) / 100.0,
            warmth: ctrl.color_warmth.load(Ordering::Relaxed).clamp(-50, 50) as f32,
            sharpness: (ctrl.color_sharpness.load(Ordering::Relaxed).clamp(0, 100) as f32) / 100.0,
            vivid_range: false,
        };
        processor.set_color_grading(cg);
        vcam_exporter.set_color_grading(cg);

        // Dynamically start or stop Windows 11 Virtual Camera based on user toggle in Settings.
        // When OFF: drops VirtualCameraSession + SHM completely -> 0% VCam GPU/RAM overhead!
        let want_vcam = !disable_vcam && ctrl.vcam_enabled.load(Ordering::Acquire) != 0;
        if want_vcam && vcam_session.is_none() && last_vcam_start_try.elapsed() >= Duration::from_secs(2) {
            last_vcam_start_try = Instant::now();
            let writer = VcamShmWriter::open_default().ok();
            let mut seeded: Option<(u32, u32)> = None;
            if let Some(w) = writer.as_ref() {
                let cw = ctrl.video_width.load(Ordering::Relaxed);
                let ch = ctrl.video_height.load(Ordering::Relaxed);
                let cur_rot_v = ctrl.rotation.load(Ordering::Relaxed).rem_euclid(4);
                let (ew, eh) = if cur_rot_v % 2 == 1 { (ch, cw) } else { (cw, ch) };
                if let Some((fw, fh)) = fit_native_size_for_vcam(ew, eh) {
                    w.set_native_size(fw, fh);
                    seeded = Some((fw, fh));
                } else if let Ok(text) = std::fs::read_to_string(VCAM_LAST_DEVICE_SIZE_PATH) {
                    if let Some((ws, hs)) = text.trim().split_once('x') {
                        if let (Ok(nw), Ok(nh)) = (ws.trim().parse::<u32>(), hs.trim().parse::<u32>()) {
                            if let Some((fw, fh)) = fit_native_size_for_vcam(nw, nh) {
                                w.set_native_size(fw, fh);
                                seeded = Some((fw, fh));
                            }
                        }
                    }
                }
            }
            match VirtualCameraSession::start_default() {
                Ok(s) => {
                    ctrl.vcam_active.store(1, Ordering::Release);
                    tracing::info!(
                        name = s.friendly_name(),
                        native = ?seeded,
                        "Virtual Camera ENABLED by user setting"
                    );
                    vcam_session = Some(s);
                    vcam_writer = writer;
                    vcam_registered_size = seeded;
                }
                Err(e) => {
                    ctrl.vcam_active.store(0, Ordering::Release);
                    tracing::info!(?e, "Virtual Camera start deferred (not registered yet)");
                }
            }
        } else if !want_vcam && (vcam_session.is_some() || vcam_writer.is_some()) {
            tracing::info!("Virtual Camera DISABLED by user setting (0% VCam overhead)");
            vcam_writer = None;
            vcam_session = None;
            vcam_registered_size = None;
            vcam_exporter.release_targets();
            vcam_buf.clear();
            vcam_buf.shrink_to_fit();
            ctrl.vcam_active.store(0, Ordering::Release);
        }

        // Sync embedded DXGI child HWND with ProMirror's DisplayCtrliOS.
        let target_hwnd = ctrl.target_hwnd.load(Ordering::Acquire);
        let surface_resized = embedded.sync_target(&ctx, target_hwnd);
        let user_rot = ctrl.rotation.load(Ordering::Relaxed).rem_euclid(4);
        let stream_rot = ctrl.stream_rotation.load(Ordering::Relaxed).rem_euclid(4);
        let cur_rot = (user_rot + stream_rot).rem_euclid(4);
        let ui_changed = surface_resized || cur_rot != last_rot || cg != last_cg;

        // Process 1 video AU at a time for smooth 60/60 FPS without throwing away normal 2-packet
        // Wi-Fi bursts; only collapse queued frames when true backlog builds up (> 400 KiB or > 2 frames).
        let mut latest_surface: Option<(DecodedSurface, i64)> = None;
        let mut aus_this_tick = 0u32;
        while let Some(pkt) = video_consumer.try_pop(&mut pkt_buf) {
            match pkt.kind {
                KIND_H264_EXTRADATA => {
                    // Cache normalized Annex-B SPS+PPS (already patched for max_num_reorder_frames=0).
                    if let Some((ab, sps)) = avcc_extradata_to_annexb(&pkt_buf) {
                        if let Some(info) = sps {
                            full_range = info.full_range.unwrap_or(true);
                            ctrl.video_width.store(info.width, Ordering::Relaxed);
                            ctrl.video_height.store(info.height, Ordering::Relaxed);
                        }
                        cached_sps_pps = ab;
                    } else if is_annexb(&pkt_buf) {
                        let (patched, info_opt, _) = patch_annexb_sps_zero_reorder(&pkt_buf);
                        if let Some(info) = info_opt {
                            full_range = info.full_range.unwrap_or(true);
                            let sr = ctrl.stream_rotation.load(Ordering::Relaxed).rem_euclid(4);
                            let (dw, dh) = if sr % 2 == 1 {
                                (info.height, info.width)
                            } else {
                                (info.width, info.height)
                            };
                            ctrl.video_width.store(dw, Ordering::Relaxed);
                            ctrl.video_height.store(dh, Ordering::Relaxed);
                        }
                        cached_sps_pps.clear();
                        if !patched.is_empty() {
                            cached_sps_pps.extend_from_slice(&patched);
                        } else {
                            cached_sps_pps.extend_from_slice(&pkt_buf);
                        }
                    }
                }
                KIND_H264_AU => {
                    rx_frames += 1;
                    last_rx_instant = Instant::now();
                    aus_this_tick += 1;
                    // Packets pushed by media_hooks.rs are ALWAYS Annex-B (00 00 00 01); only convert if non-Annex-B.
                    let raw_au: &[u8] = if pkt_buf.len() >= 4
                        && pkt_buf[0] == 0
                        && pkt_buf[1] == 0
                        && pkt_buf[2] == 0
                        && pkt_buf[3] == 1
                    {
                        pkt_buf.as_slice()
                    } else {
                        let (_, sps) = avcc_packet_to_annexb(&pkt_buf, &mut annexb_scratch);
                        if let Some(info) = sps {
                            full_range = info.full_range.unwrap_or(true);
                        }
                        annexb_scratch.as_slice()
                    };

                    // Ensure every keyframe carries [SPS][PPS] inline for Media Foundation MFT.
                    // Only scan for inline SPS on keyframes (skipping full-buffer scan on P-frames!).
                    let is_keyframe = (pkt.flags & PKT_FLAG_KEYFRAME) != 0;
                    let data: &[u8] = if is_keyframe
                        && !cached_sps_pps.is_empty()
                        && promirror_ipc::sps::find_sps_in_annexb(raw_au).is_none()
                    {
                        au_combined.clear();
                        au_combined.extend_from_slice(&cached_sps_pps);
                        au_combined.extend_from_slice(raw_au);
                        au_combined.as_slice()
                    } else {
                        raw_au
                    };

                    let t0 = Instant::now();
                    decoded_batch.clear();
                    monotonic_frame_idx += 1;
                    let mono_pts_us = monotonic_frame_idx * 16_667;
                    if in_flight_qpc.len() >= 32 {
                        in_flight_qpc.pop_front();
                    }
                    in_flight_qpc.push_back((mono_pts_us, pkt.capture_qpc));

                    if let Err(e) =
                        decoder.feed_annexb_and_drain(data, mono_pts_us, &mut decoded_batch)
                    {
                        tracing::warn!(?e, "feed_annexb_and_drain warning");
                    } else {
                        dec_ms_sum += t0.elapsed().as_secs_f64() * 1000.0;
                        for surf in decoded_batch.drain(..) {
                            let surf_pts = match &surf {
                                DecodedSurface::D3d11 { pts_us, .. }
                                | DecodedSurface::CpuNv12 { pts_us, .. } => *pts_us,
                            };
                            // Match output frame PTS to its real capture QPC (true end-to-end latency!).
                            let mut matched_qpc = pkt.capture_qpc;
                            while let Some(&(q_pts, q_cap)) = in_flight_qpc.front() {
                                in_flight_qpc.pop_front();
                                matched_qpc = q_cap;
                                if q_pts >= surf_pts {
                                    break;
                                }
                            }
                            if latest_surface.is_some() {
                                dropped_frames += 1;
                            }
                            latest_surface = Some((surf, matched_qpc));
                        }
                    }

                    // Present EVERY fresh frame smoothly without dropping on large 2560x1184 IDR
                    // keyframes (200-450 KiB each!). Only collapse backlog when ring has > 1.5 MiB
                    // AND the current packet is genuinely stale (> 45ms old).
                    let pkt_age_ms = qpc_delta_ms(pkt.capture_qpc, qpc_now());
                    let real_backlog =
                        video_consumer.available_bytes() > 1536 * 1024 && pkt_age_ms > 45.0;
                    if latest_surface.is_some() && (!real_backlog || aus_this_tick >= 4) {
                        break;
                    }
                }
                KIND_STREAM_RESET => {
                    decoder.flush();
                    in_flight_qpc.clear();
                    last_prepared = None;
                }
                _ => {}
            }
        }

        if let Some((surf, cap_qpc)) = latest_surface {
            let (vis_w, vis_h) = match &surf {
                DecodedSurface::D3d11 {
                    visible_width,
                    visible_height,
                    ..
                }
                | DecodedSurface::CpuNv12 {
                    visible_width,
                    visible_height,
                    ..
                } => (*visible_width, *visible_height),
            };
            let (disp_w, disp_h) = if stream_rot % 2 == 1 {
                (vis_h, vis_w)
            } else {
                (vis_w, vis_h)
            };
            ctrl.video_width.store(disp_w, Ordering::Relaxed);
            ctrl.video_height.store(disp_h, Ordering::Relaxed);

            let rot = cur_rot;
            let tg = Instant::now();

            if let Ok(prepared) = processor.prepare_surface(&surf) {
                // Smooth VSync pacing when caught up; immediate flip if another frame already arrived.
                let vsync = video_consumer.available_bytes() == 0;
                let _ = embedded.present_prepared(
                    &ctx,
                    &mut processor,
                    &prepared,
                    rot,
                    full_range,
                    vsync,
                );
                last_rot = rot;
                last_cg = cg;

                // Sync mirrored device's exact post-rotation native resolution to VCam SHM & persist it.
                // If no app is currently streaming and the device resolution changed (e.g. phone connected
                // or rotated landscape), refresh VirtualCameraSession so FrameServer updates Mode #0
                // ("Recommended / Default") to match the phone 1:1 with ZERO black bars!
                let (eff_w, eff_h) = if rot.rem_euclid(4) % 2 == 1 {
                    (vis_h, vis_w)
                } else {
                    (vis_w, vis_h)
                };
                if vcam_session.is_some() && ctrl.vcam_enabled.load(Ordering::Relaxed) != 0 {
                    if let Some((nw, nh)) = fit_native_size_for_vcam(eff_w, eff_h) {
                        if let Some(writer) = vcam_writer.as_ref() {
                            writer.set_native_size(nw, nh);
                        }
                        if vcam_registered_size != Some((nw, nh)) {
                            let _ = std::fs::write(
                                VCAM_LAST_DEVICE_SIZE_PATH,
                                format!("{nw}x{nh}"),
                            );
                            let consumer_busy = vcam_writer
                                .as_ref()
                                .map(|w| w.is_consumer_active(2000.0))
                                .unwrap_or(false);
                            if !consumer_busy {
                                tracing::info!(
                                    old = ?vcam_registered_size,
                                    new_w = nw,
                                    new_h = nh,
                                    "Refreshing Virtual Camera default resolution to match mirrored device 1:1"
                                );
                                vcam_session = None;
                                match VirtualCameraSession::start_default() {
                                    Ok(s) => {
                                        vcam_session = Some(s);
                                        vcam_registered_size = Some((nw, nh));
                                        ctrl.vcam_active.store(1, Ordering::Release);
                                    }
                                    Err(e) => {
                                        tracing::warn!(?e, "Virtual Camera refresh failed");
                                        ctrl.vcam_active.store(0, Ordering::Release);
                                    }
                                }
                            } else {
                                vcam_registered_size = Some((nw, nh));
                            }
                        }
                    }

                    // ONLY run GPU VCam export when an app (OBS / TikTok LIVE Studio) is actively
                    // consuming frames — and export at the EXACT negotiated (w, h, format)!
                    if let Some(writer) = vcam_writer.as_mut() {
                        if let Some((cw, ch, cfmt)) = writer.consumer_requested_mode(2000.0) {
                            let vw = cw.clamp(64, 2560);
                            let vh = ch.clamp(64, 2560);
                            if let Ok((ew, eh, stride)) = vcam_exporter.export_prepared(
                                &prepared,
                                vw,
                                vh,
                                rot,
                                full_range,
                                cfmt,
                                &mut vcam_buf,
                            ) {
                                writer.publish_frame(
                                    ew,
                                    eh,
                                    stride,
                                    cfmt,
                                    full_range,
                                    (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                                    &vcam_buf,
                                );
                            }
                        } else if writer.is_consumer_active(2000.0) {
                            let (vw, vh) = fit_native_size_for_vcam(eff_w, eff_h)
                                .unwrap_or((1920, 1080));
                            let vfmt = VCAM_FMT_NV12;
                            if let Ok((ew, eh, stride)) = vcam_exporter.export_prepared(
                                &prepared,
                                vw,
                                vh,
                                rot,
                                full_range,
                                vfmt,
                                &mut vcam_buf,
                            ) {
                                writer.publish_frame(
                                    ew,
                                    eh,
                                    stride,
                                    vfmt,
                                    full_range,
                                    (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                                    &vcam_buf,
                                );
                            }
                        } else {
                            writer.heartbeat();
                        }
                    }
                }

                last_prepared = Some(prepared);
                out_frames += 1;
                gpu_ms_sum += tg.elapsed().as_secs_f64() * 1000.0;
                e2e_ms_sum += qpc_delta_ms(cap_qpc, qpc_now());
            }
        } else {
            // If window resized, rotated, or color preset changed while iPhone screen is static
            // (no new H.264 frame arriving), immediately re-render the cached GPU surface so
            // ResizeBuffers NEVER leaves a black screen or stale corner image!
            if ui_changed {
                if let Some(prepared) = last_prepared.as_ref() {
                    let (disp_w, disp_h) = if stream_rot % 2 == 1 {
                        (prepared.visible_height, prepared.visible_width)
                    } else {
                        (prepared.visible_width, prepared.visible_height)
                    };
                    ctrl.video_width.store(disp_w, Ordering::Relaxed);
                    ctrl.video_height.store(disp_h, Ordering::Relaxed);
                    let _ = embedded.present_prepared(
                        &ctx,
                        &mut processor,
                        prepared,
                        cur_rot,
                        full_range,
                        true,
                    );
                    if vcam_session.is_some() && want_vcam {
                        if let Some(writer) = vcam_writer.as_mut() {
                            if let Some((cw, ch, cfmt)) = writer.consumer_requested_mode(2000.0) {
                                let vw = cw.clamp(64, 2560);
                                let vh = ch.clamp(64, 2560);
                                if let Ok((ew, eh, stride)) = vcam_exporter.export_prepared(
                                    prepared,
                                    vw,
                                    vh,
                                    cur_rot,
                                    full_range,
                                    cfmt,
                                    &mut vcam_buf,
                                ) {
                                    writer.publish_frame(
                                        ew,
                                        eh,
                                        stride,
                                        cfmt,
                                        full_range,
                                        (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                                        &vcam_buf,
                                    );
                                }
                            }
                        }
                    }
                    last_rot = cur_rot;
                    last_cg = cg;
                }
            }
            // Keep tight 2ms wakeup while actively streaming (never drop to 50ms on the 1s stats
            // reset boundary!); relax to 30ms only after > 1.5s of genuine idle.
            let streaming_recently = last_rx_instant.elapsed() < Duration::from_millis(1500);
            let wait_ms = if streaming_recently { 2 } else { 30 };
            video_consumer.wait_for_data(wait_ms);
        }

        let elapsed = last_tick.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let s = elapsed.as_secs_f64();
            let rx_fps = (rx_frames as f64) / s;
            let out_fps = (out_frames as f64) / s;
            let avg_dec = dec_ms_sum / (rx_frames.max(1) as f64);
            let avg_gpu = gpu_ms_sum / (out_frames.max(1) as f64);
            let avg_e2e = e2e_ms_sum / (out_frames.max(1) as f64);

            ctrl.rx_fps_x10
                .store((rx_fps * 10.0) as u32, Ordering::Relaxed);
            ctrl.out_fps_x10
                .store((out_fps * 10.0) as u32, Ordering::Relaxed);
            ctrl.decode_ms_x100
                .store((avg_dec * 100.0) as u32, Ordering::Relaxed);
            ctrl.gpu_ms_x100
                .store((avg_gpu * 100.0) as u32, Ordering::Relaxed);

            telemetry_log_counter = telemetry_log_counter.wrapping_add(1);
            if rx_frames > 0 && (telemetry_log_counter % 5 == 1 || dropped_frames > 0) {
                let aud_pkts = audio_ctrl.telemetry.packets_received.load(Ordering::Relaxed);
                let aud_underruns = audio_ctrl.telemetry.underruns.load(Ordering::Relaxed);
                let vcam_cons = vcam_writer
                    .as_ref()
                    .map(|w| w.is_consumer_active(2000.0))
                    .unwrap_or(false);
                tracing::info!(
                    "[RUST-ENGINE] rx/out={rx_fps:.1}/{out_fps:.1} FPS (drop={dropped_frames}) | {}x{} | full_range={} | dec={avg_dec:.2}ms gpu={avg_gpu:.2}ms e2e={avg_e2e:.2}ms | hw={} | vcam={} (consumer={}) | aud_pkts={} underrun={}",
                    ctrl.video_width.load(Ordering::Relaxed),
                    ctrl.video_height.load(Ordering::Relaxed),
                    full_range,
                    decoder.is_hw_active(),
                    vcam_session.is_some(),
                    vcam_cons,
                    aud_pkts,
                    aud_underruns
                );
            }
            rx_frames = 0;
            out_frames = 0;
            dropped_frames = 0;
            dec_ms_sum = 0.0;
            gpu_ms_sum = 0.0;
            e2e_ms_sum = 0.0;
            last_tick = Instant::now();
        }
    }

    drop(vcam_writer);
    drop(vcam_session);
    audio_engine.stop();
    drop(embedded);
    drop(decoder);
    drop(vcam_exporter);
    drop(processor);
    drop(ctx);
    if let Some(h) = host_handle {
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}
