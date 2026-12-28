use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use promirror_audio::wasapi::{list_output_devices, AudioControl, WasapiAudioEngine};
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

    let mut list_only = false;
    let mut session = String::from("live");
    let mut device: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--list" => list_only = true,
            "--session" => {
                if let Some(v) = args.next() {
                    session = v;
                }
            }
            "--device" => {
                device = args.next();
            }
            _ => {}
        }
    }

    if list_only {
        match list_output_devices() {
            Ok(devs) => {
                for (i, d) in devs.iter().enumerate() {
                    let tag = if d.is_vb_cable { " [VB-CABLE]" } else { "" };
                    println!("[{i}] {}{tag}", d.name);
                }
            }
            Err(e) => {
                tracing::error!(?e, "failed to enumerate WASAPI output devices");
                std::process::exit(1);
            }
        }
        return;
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), true);
    }

    let ctrl = AudioControl::new();
    let engine = WasapiAudioEngine::start(&session, device, ctrl.clone());

    while !STOP.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_secs(2));
        let pkts = ctrl.telemetry.packets_received.load(Ordering::Relaxed);
        let in_r = ctrl.telemetry.in_sample_rate.load(Ordering::Relaxed);
        let out_r = ctrl.telemetry.out_sample_rate.load(Ordering::Relaxed);
        let buf_ms = ctrl.telemetry.buffer_ms_x10.load(Ordering::Relaxed) as f64 / 10.0;
        let ur = ctrl.telemetry.underruns.load(Ordering::Relaxed);
        let or = ctrl.telemetry.overruns.load(Ordering::Relaxed);
        tracing::info!(
            pkts,
            in_rate = in_r,
            out_rate = out_r,
            buf_ms = format_args!("{buf_ms:.1}"),
            underruns = ur,
            overruns = or,
            "audio telemetry"
        );
    }

    engine.stop();
}
