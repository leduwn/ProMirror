use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use promirror_ipc::ring::qpc_now;
use promirror_ipc::vcam_shm::{VcamShmWriter, VCAM_FMT_NV12};
use promirror_vcam::frame_gen::render_standby_frame;
use promirror_vcam::VirtualCameraSession;
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MF_VERSION, MFSTARTUP_NOSOCKET};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Console::SetConsoleCtrlHandler;

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(_: u32) -> windows::Win32::Foundation::BOOL {
    STOP.store(true, Ordering::SeqCst);
    windows::Win32::Foundation::BOOL(1)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let mut test_pattern = false;
    let mut fps = 60u32;
    let mut name = String::from("ProMirror Video");

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--test-pattern" => test_pattern = true,
            "--fps" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<u32>().ok()) {
                    fps = v.clamp(30, 120);
                }
            }
            "--name" => {
                if let Some(v) = args.next() {
                    name = v;
                }
            }
            _ => {}
        }
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).expect("MFStartup failed");
    }

    let vcam = match VirtualCameraSession::start(&name) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(
                ?e,
                "MFCreateVirtualCamera failed! Did you run scripts\\register-vcam.ps1 as Administrator?"
            );
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
            std::process::exit(1);
        }
    };

    tracing::info!(
        friendly_name = vcam.friendly_name(),
        test_pattern,
        fps,
        "Windows 11 Virtual Camera ACTIVE! Select 'ProMirror Video' in OBS / TikTok LIVE Studio / Camera. Press Ctrl+C to stop."
    );

    let mut writer = if test_pattern {
        Some(VcamShmWriter::open_default().expect("VcamShmWriter init failed"))
    } else {
        None
    };

    if let Some(w) = writer.as_ref() {
        tracing::info!(mode = ?w.mode(), path = ?w.backing_path(), "VCam SHM writer ready");
    }

    let mut frame_buf = vec![0u8; 1920 * 1080 * 3 / 2];
    let mut frame_id = 0u64;
    let interval = Duration::from_secs_f64(1.0 / (fps as f64));
    let mut next_tick = Instant::now();

    while !STOP.load(Ordering::Acquire) {
        if let Some(w) = writer.as_mut() {
            render_standby_frame(&mut frame_buf, 1920, 1080, VCAM_FMT_NV12, frame_id);
            w.publish_frame(
                1920,
                1080,
                1920,
                VCAM_FMT_NV12,
                true,
                (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                &frame_buf,
            );
            frame_id = frame_id.wrapping_add(1);
            next_tick += interval;
            let now = Instant::now();
            if next_tick > now {
                std::thread::sleep(next_tick - now);
            } else {
                next_tick = now;
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    tracing::info!("stopping Virtual Camera...");
    drop(writer);
    drop(vcam);
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}
