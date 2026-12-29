//! Standalone 64-bit CLI probe for testing Pure-Rust `promirror-usb-ios` against a real
//! plugged-in iPhone over USB (supports both `libusb0.dll` x64 from `ProMirror-Driver` and
//! `libusb-1.0.dll` x64).
//!
//! Usage:
//!   promirror-usb-probe --list
//!   promirror-usb-probe --duration 10 [--dump-h264 out.h264] [--backend libusb0|libusb1] [--dll path]

use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

use promirror_usb_ios::libusb0_transport::Libusb0DynamicTransport;
use promirror_usb_ios::session::{CmioConfig, CmioEvent, CmioSession, UsbTransport};
use promirror_usb_ios::usb_transport::LibusbDynamicTransport;

enum Backend {
    Auto,
    Libusb0,
    Libusb1,
}

struct Args {
    list_only: bool,
    activate_only: bool,
    reset_qt: bool,
    dump_usb: bool,
    claim_qt: bool,
    post_qt_ctrl: bool,
    cycle_cfg: bool,
    verbose: bool,
    duration_secs: u64,
    display_w: f64,
    display_h: f64,
    serial: Option<String>,
    dll_path: Option<String>,
    dump_h264: Option<String>,
    backend: Backend,
}

struct LoggingTransport<T> {
    inner: T,
    verbose: bool,
    rx_count: u64,
    tx_count: u64,
}

impl<T: UsbTransport> UsbTransport for LoggingTransport<T> {
    fn bulk_read(&mut self, buf: &mut [u8], timeout: Duration) -> promirror_usb_ios::Result<usize> {
        let n = self.inner.bulk_read(buf, timeout)?;
        if self.verbose && n > 0 {
            self.rx_count += 1;
            let show = n.min(32);
            let hex: Vec<String> = buf[..show].iter().map(|b| format!("{b:02X}")).collect();
            println!("[usb RX #{}] {} bytes: {}", self.rx_count, n, hex.join(" "));
        }
        Ok(n)
    }

    fn bulk_write(&mut self, data: &[u8], timeout: Duration) -> promirror_usb_ios::Result<()> {
        if self.verbose {
            self.tx_count += 1;
            let show = data.len().min(32);
            let hex: Vec<String> = data[..show].iter().map(|b| format!("{b:02X}")).collect();
            println!("[usb TX #{}] {} bytes: {}", self.tx_count, data.len(), hex.join(" "));
        }
        self.inner.bulk_write(data, timeout)
    }
}

fn parse_args() -> Args {
    let mut args = Args {
        list_only: false,
        activate_only: false,
        reset_qt: false,
        dump_usb: false,
        claim_qt: false,
        post_qt_ctrl: false,
        cycle_cfg: false,
        verbose: false,
        duration_secs: 10,
        display_w: 2560.0,
        display_h: 1440.0,
        serial: None,
        dll_path: None,
        dump_h264: None,
        backend: Backend::Auto,
    };

    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--list" | "-l" => args.list_only = true,
            "--activate-only" => args.activate_only = true,
            "--reset-qt" => args.reset_qt = true,
            "--dump-usb" => args.dump_usb = true,
            "--claim-qt" => args.claim_qt = true,
            "--post-qt-ctrl" => args.post_qt_ctrl = true,
            "--cycle-cfg" => args.cycle_cfg = true,
            "--verbose" | "-v" => args.verbose = true,
            "--duration" | "-d" => {
                if let Some(v) = raw.get(i + 1) {
                    args.duration_secs = v.parse().unwrap_or(10);
                    i += 1;
                }
            }
            "--display" => {
                if let Some(v) = raw.get(i + 1) {
                    if let Some((w, h)) = v.split_once('x') {
                        args.display_w = w.parse().unwrap_or(2560.0);
                        args.display_h = h.parse().unwrap_or(1440.0);
                    }
                    i += 1;
                }
            }
            "--serial" | "-s" => {
                if let Some(v) = raw.get(i + 1) {
                    args.serial = Some(v.clone());
                    i += 1;
                }
            }
            "--dll" => {
                if let Some(v) = raw.get(i + 1) {
                    args.dll_path = Some(v.clone());
                    i += 1;
                }
            }
            "--dump-h264" => {
                if let Some(v) = raw.get(i + 1) {
                    args.dump_h264 = Some(v.clone());
                    i += 1;
                }
            }
            "--backend" => {
                if let Some(v) = raw.get(i + 1) {
                    args.backend = match v.to_ascii_lowercase().as_str() {
                        "libusb0" | "0" => Backend::Libusb0,
                        "libusb1" | "1" | "libusb-1.0" => Backend::Libusb1,
                        _ => Backend::Auto,
                    };
                    i += 1;
                }
            }
            "--help" | "-h" => {
                println!(
                    "promirror-usb-probe (64-bit Pure-Rust iOS QuickTime CMIO USB probe)\n\
                     Usage:\n\
                       promirror-usb-probe --list\n\
                       promirror-usb-probe --activate-only [--serial <udid>]\n\
                       promirror-usb-probe --duration 10 [--dump-h264 test.h264] [--backend auto|libusb0|libusb1] [--dll <path>]"
                );
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }
    args
}

fn run_stream<T: UsbTransport>(
    transport: T,
    duration_secs: u64,
    display_w: f64,
    display_h: f64,
    dump_h264: Option<&str>,
    verbose: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut h264_file = match dump_h264 {
        Some(path) => Some(File::create(path)?),
        None => None,
    };

    let transport = LoggingTransport {
        inner: transport,
        verbose,
        rx_count: 0,
        tx_count: 0,
    };
    let mut cfg = CmioConfig::default();
    cfg.display_width = display_w;
    cfg.display_height = display_h;
    let mut session = CmioSession::new(transport, cfg);
    println!("[cmio] Sending initial 16-byte PING (ignoring timeout like FUN_1001db30)...");
    if let Err(e) = session.start() {
        println!("[cmio] Initial PING write returned: {e} — continuing to read ep IN...");
    }
    std::thread::sleep(Duration::from_millis(200));

    let start = Instant::now();
    let deadline = Duration::from_secs(duration_secs);
    let mut last_stat = Instant::now();
    let mut interval_video = 0u64;
    let mut interval_audio_bytes = 0usize;
    let mut total_video_bytes = 0usize;
    let mut total_audio_bytes = 0usize;
    let mut keyframes = 0u64;

    while start.elapsed() < deadline {
        let events = session.poll_once()?;
        for ev in events {
            match ev {
                CmioEvent::VideoFormatChanged {
                    width,
                    height,
                    codec,
                    sps_pps_annex_b,
                } => {
                    println!(
                        "[video] Format: {width}x{height} codec=0x{codec:08X} sps+pps={} bytes",
                        sps_pps_annex_b.len()
                    );
                }
                CmioEvent::VideoFrame {
                    annex_b,
                    pts_us,
                    is_keyframe,
                    rotation,
                } => {
                    interval_video += 1;
                    total_video_bytes += annex_b.len();
                    if is_keyframe {
                        keyframes += 1;
                    }
                    if let Some(f) = h264_file.as_mut() {
                        f.write_all(&annex_b)?;
                    }
                    if session.video_frame_count() <= 3 || is_keyframe {
                        println!(
                            "[video] frame #{} size={}B idr={} pts={}us rot={:?}",
                            session.video_frame_count(),
                            annex_b.len(),
                            is_keyframe,
                            pts_us,
                            rotation
                        );
                    }
                }
                CmioEvent::AudioFormatChanged(asbd) => {
                    println!(
                        "[audio] Format: {} Hz, {} ch, {} bit",
                        asbd.sample_rate, asbd.channels_per_frame, asbd.bits_per_channel
                    );
                }
                CmioEvent::AudioPcm {
                    pcm_bytes,
                    sample_rate,
                    channels,
                    ..
                } => {
                    interval_audio_bytes += pcm_bytes.len();
                    total_audio_bytes += pcm_bytes.len();
                    if session.audio_frame_count() == 1 {
                        println!(
                            "[audio] First LPCM packet: {} bytes @ {} Hz {} ch",
                            pcm_bytes.len(),
                            sample_rate,
                            channels
                        );
                    }
                }
                CmioEvent::DeviceStopped => {
                    println!("[cmio] Device sent SYNC/stop.");
                    return Ok(());
                }
            }
        }

        if last_stat.elapsed() >= Duration::from_secs(1) {
            let secs = last_stat.elapsed().as_secs_f64();
            let fps = interval_video as f64 / secs;
            println!(
                "[stats] {:.1} FPS | total_video={} (IDR={}) {:.1} KB | audio={:.1} KB/s",
                fps,
                session.video_frame_count(),
                keyframes,
                total_video_bytes as f64 / 1024.0,
                (interval_audio_bytes as f64 / 1024.0) / secs
            );
            interval_video = 0;
            interval_audio_bytes = 0;
            last_stat = Instant::now();
        }
    }

    println!("[cmio] Sending graceful teardown (hpa0 + hpd0 x2)...");
    session.stop()?;
    println!(
        "[done] Elapsed {:.2}s | video_frames={} ({:.1} KB) | audio_frames={} ({:.1} KB)",
        start.elapsed().as_secs_f64(),
        session.video_frame_count(),
        total_video_bytes as f64 / 1024.0,
        session.audio_frame_count(),
        total_audio_bytes as f64 / 1024.0
    );
    Ok(())
}

fn main() {
    let args = parse_args();
    let dll = args.dll_path.as_deref();
    let serial = args.serial.as_deref();

    if args.dump_usb {
        match Libusb0DynamicTransport::dump_descriptors(dll) {
            Ok(s) => print!("{s}"),
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.reset_qt {
        println!("[qt] Resetting QuickTime USB configuration (wIndex=0 -> wIndex=2)...");
        if let Err(e) = Libusb0DynamicTransport::reset_quicktime_config(dll, serial) {
            eprintln!("[qt] Reset warning: {e}");
        }
        std::thread::sleep(Duration::from_millis(1200));
    }

    if args.list_only {
        println!("=== ProMirror 64-bit iOS USB Probe (List) ===");
        let mut any_ok = false;

        if matches!(args.backend, Backend::Auto | Backend::Libusb0) {
            match Libusb0DynamicTransport::enumerate_ios_devices(dll) {
                Ok(devs) => {
                    any_ok = true;
                    println!("[libusb0 x64] Loaded OK -> {} Apple iOS device(s) found:", devs.len());
                    for d in devs {
                        println!(
                            "  - VID=0x{:04X} PID=0x{:04X} bus={} addr={} serial='{}' cfgs={} active={:?} qt_ready={} qt_cfg={:?} if={:?} in={:02X?} out={:02X?}",
                            d.info.vendor_id,
                            d.info.product_id,
                            d.info.bus_number,
                            d.info.device_address,
                            d.info.serial_number,
                            d.num_configurations,
                            d.active_configuration,
                            d.info.has_qt_interface,
                            d.qt_config_value,
                            d.info.qt_interface_number,
                            d.info.bulk_in_ep,
                            d.info.bulk_out_ep,
                        );
                    }
                }
                Err(e) => println!("[libusb0 x64] Unavailable: {e}"),
            }
        }

        if matches!(args.backend, Backend::Auto | Backend::Libusb1) {
            match LibusbDynamicTransport::enumerate_ios_devices(dll) {
                Ok(devs) => {
                    any_ok = true;
                    println!("[libusb-1.0 x64] Loaded OK -> {} Apple iOS device(s) found:", devs.len());
                    for d in devs {
                        println!(
                            "  - VID=0x{:04X} PID=0x{:04X} bus={} addr={} serial='{}' qt_ready={} if={:?} in={:02X?} out={:02X?}",
                            d.vendor_id,
                            d.product_id,
                            d.bus_number,
                            d.device_address,
                            d.serial_number,
                            d.has_qt_interface,
                            d.qt_interface_number,
                            d.bulk_in_ep,
                            d.bulk_out_ep,
                        );
                    }
                }
                Err(e) => println!("[libusb-1.0 x64] Unavailable: {e}"),
            }
        }

        if !any_ok {
            std::process::exit(1);
        }
        return;
    }

    if args.activate_only {
        let res = match args.backend {
            Backend::Libusb1 => LibusbDynamicTransport::activate_quicktime_config(dll, serial),
            _ => Libusb0DynamicTransport::activate_quicktime_config(dll, serial)
                .or_else(|_| LibusbDynamicTransport::activate_quicktime_config(dll, serial)),
        };
        match res {
            Ok(()) => println!("[ok] Sent QuickTime activation control transfer (0x40/0x52)."),
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    match args.backend {
        Backend::Libusb0 => match Libusb0DynamicTransport::open_first_ready(dll, serial, true) {
            Ok(mut t) => {
                println!("[libusb0 x64] Opened iOS device: {:?}", t.device_info());
                if args.cycle_cfg {
                    println!("[qt] Cycling USB config 3 -> 5 + 0x40/0x52...");
                    println!("[qt] cycle result: {:?}", t.cycle_usb_config());
                }
                match t.unlock_cmio_via_lockdown() {
                    Ok(info) => {
                        println!(
                            "[lockdown] TLS Authenticated OK: name={:?} ios={:?} model={:?} sid={:?} dev_mode={:?} locked={:?} trusted={:?}",
                            info.device_name,
                            info.product_version,
                            info.product_type,
                            info.session_id,
                            info.developer_mode,
                            info.password_protected,
                            info.trusted_host_attached,
                        );
                    }
                    Err(e) => {
                        println!("[lockdown] Warning (continuing anyway): {e}");
                    }
                }
                if args.post_qt_ctrl {
                    println!("[qt] Sending post-lockdown 0x40/0x52 (0, 2)...");
                    println!("[qt] result: {:?}", t.send_qt_enable_on_open());
                    std::thread::sleep(Duration::from_millis(400));
                }
                if args.claim_qt {
                    println!("[qt] Claiming QT interface after lockdown...");
                    println!("[qt] result: {:?}", t.claim_qt_interface_after_lockdown());
                }
                if let Err(e) = run_stream(t, args.duration_secs, args.display_w, args.display_h, args.dump_h264.as_deref(), args.verbose) {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        },
        Backend::Libusb1 => match LibusbDynamicTransport::open_first_ready(dll, serial) {
            Ok(t) => {
                println!("[libusb-1.0 x64] Opened iOS device: {:?}", t.device_info());
                if let Err(e) = run_stream(t, args.duration_secs, args.display_w, args.display_h, args.dump_h264.as_deref(), args.verbose) {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
            Err(e) => {
                eprintln!("[error] {e}");
                std::process::exit(1);
            }
        },
        Backend::Auto => match Libusb0DynamicTransport::open_first_ready(dll, serial, true) {
            Ok(mut t) => {
                println!("[libusb0 x64] Opened iOS device: {:?}", t.device_info());
                if args.cycle_cfg {
                    println!("[qt] Cycling USB config 3 -> 5 + 0x40/0x52...");
                    println!("[qt] cycle result: {:?}", t.cycle_usb_config());
                }
                match t.unlock_cmio_via_lockdown() {
                    Ok(info) => {
                        println!(
                            "[lockdown] TLS Authenticated OK: name={:?} ios={:?} model={:?} sid={:?} dev_mode={:?} locked={:?} trusted={:?}",
                            info.device_name,
                            info.product_version,
                            info.product_type,
                            info.session_id,
                            info.developer_mode,
                            info.password_protected,
                            info.trusted_host_attached,
                        );
                    }
                    Err(e) => {
                        println!("[lockdown] Warning (continuing anyway): {e}");
                    }
                }
                if args.post_qt_ctrl {
                    println!("[qt] Sending post-lockdown 0x40/0x52 (0, 2)...");
                    println!("[qt] result: {:?}", t.send_qt_enable_on_open());
                    std::thread::sleep(Duration::from_millis(400));
                }
                if args.claim_qt {
                    println!("[qt] Claiming QT interface after lockdown...");
                    println!("[qt] result: {:?}", t.claim_qt_interface_after_lockdown());
                }
                if let Err(e) = run_stream(t, args.duration_secs, args.display_w, args.display_h, args.dump_h264.as_deref(), args.verbose) {
                    eprintln!("[error] {e}");
                    std::process::exit(1);
                }
            }
            Err(e0) => match LibusbDynamicTransport::open_first_ready(dll, serial) {
                Ok(t) => {
                    println!("[libusb-1.0 x64] Opened iOS device: {:?}", t.device_info());
                    if let Err(e) = run_stream(t, args.duration_secs, args.display_w, args.display_h, args.dump_h264.as_deref(), args.verbose) {
                        eprintln!("[error] {e}");
                        std::process::exit(1);
                    }
                }
                Err(e1) => {
                    eprintln!("[error] Could not open iOS USB device.\n  libusb0: {e0}\n  libusb1: {e1}");
                    std::process::exit(1);
                }
            },
        },
    }
}
