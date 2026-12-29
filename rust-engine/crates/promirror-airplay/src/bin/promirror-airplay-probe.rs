//! Standalone 64-bit Pure-Rust AirPlay Mirroring receiver diagnostic probe.
//!
//! Advertises `_airplay._tcp` & `_raop._tcp` (via 64-bit Bonjour `dnssd.dll` or Pure-Rust
//! multicast mDNS `224.0.0.251:5353`), serves `GET /info` (2K/1080p/4K @ 60 FPS), runs
//! Ed25519 `/pair-setup` + X25519 `/pair-verify`, and logs every handshake/streaming event.
//!
//! Usage:
//!   promirror-airplay-probe [--name "ProMirror[RUST]"] [--port 46666] [--quality 1080p|2k|4k] [--pure-mdns] [--duration 30]

use std::time::{Duration, Instant};

use promirror_airplay::discovery::detect_lan_ipv4;
use promirror_airplay::plist_codec::DisplayProfile;
use promirror_airplay::session::{AirPlayEvent, AirPlayServer, AirPlayServerConfig};

fn main() {
    let mut name = "ProMirror[RUST]".to_string();
    let mut port: u16 = 46666;
    let mut mac = "4C:CC:6A:88:99:BB".to_string();
    let mut display = DisplayProfile::qhd_2k_60();
    let mut prefer_pure_mdns = false;
    let mut duration_secs: u64 = 30;

    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--name" => {
                if let Some(v) = raw.get(i + 1) {
                    name = v.clone();
                    i += 1;
                }
            }
            "--port" => {
                if let Some(v) = raw.get(i + 1) {
                    port = v.parse().unwrap_or(46666);
                    i += 1;
                }
            }
            "--mac" => {
                if let Some(v) = raw.get(i + 1) {
                    mac = v.clone();
                    i += 1;
                }
            }
            "--quality" => {
                if let Some(v) = raw.get(i + 1) {
                    display = match v.to_ascii_lowercase().as_str() {
                        "1080p" | "hd" => DisplayProfile::hd_1080p_60(),
                        "4k" | "uhd" => DisplayProfile::uhd_4k_60(),
                        _ => DisplayProfile::qhd_2k_60(),
                    };
                    i += 1;
                }
            }
            "--pure-mdns" => prefer_pure_mdns = true,
            "--duration" | "-d" => {
                if let Some(v) = raw.get(i + 1) {
                    duration_secs = v.parse().unwrap_or(30);
                    i += 1;
                }
            }
            "--help" | "-h" => {
                println!(
                    "promirror-airplay-probe (Pure-Rust 64-bit AirPlay Mirroring Probe)\n\
                     Usage:\n\
                       promirror-airplay-probe [--name \"ProMirror[RUST]\"] [--port 46666] [--quality 1080p|2k|4k] [--pure-mdns] [--duration 30]"
                );
                return;
            }
            _ => {}
        }
        i += 1;
    }

    let mut cfg = AirPlayServerConfig::new(name.clone(), mac.clone());
    cfg.bind_ip = "0.0.0.0".to_string();
    cfg.control_port = port;
    cfg.enable_bonjour = true;
    cfg.prefer_pure_rust_mdns = prefer_pure_mdns;
    cfg.display = display;

    let lan_ip = detect_lan_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let (mut server, events) = match AirPlayServer::start(cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[error] failed to start Pure-Rust AirPlay server: {e}");
            std::process::exit(1);
        }
    };

    println!("=== ProMirror Pure-Rust 64-bit AirPlay Probe ===");
    println!(
        "  Service : {name} (MAC {mac})\n\
         Listen  : {} (LAN IP: {lan_ip})\n\
         mDNS    : {}\n\
         Display : {}x{} @ {} FPS\n\
         Waiting : {duration_secs}s (open iPhone Control Center -> Screen Mirroring -> '{name}')",
        server.local_addr(),
        server.advertiser_backend().unwrap_or("disabled"),
        display.width_pixels,
        display.height_pixels,
        display.max_fps,
    );

    let start = Instant::now();
    let deadline = Duration::from_secs(duration_secs);
    let mut video_frames = 0u64;
    let mut audio_packets = 0u64;

    while start.elapsed() < deadline {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(ev) => match ev {
                AirPlayEvent::ClientConnected {
                    session_id,
                    peer_addr,
                } => {
                    println!("[airplay #{session_id}] TCP connected from {peer_addr}");
                }
                AirPlayEvent::DeviceInfo {
                    session_id,
                    name,
                    model,
                    device_id,
                    os_version,
                } => {
                    println!(
                        "[airplay #{session_id}] DeviceInfo: name={name:?} model={model:?} os={os_version:?} id={device_id:?}"
                    );
                }
                AirPlayEvent::Paired { session_id } => {
                    println!("[airplay #{session_id}] Ed25519 + X25519 Pair-Verify PASSED!");
                }
                AirPlayEvent::FairPlayBlocked {
                    session_id,
                    major_version,
                    minor_version,
                    phase,
                    mode,
                } => {
                    println!(
                        "[airplay #{session_id}] Received POST /fp-setup (v{major_version}.{minor_version} phase={phase} mode={mode:?}) -> awaiting pluggable FairPlayProvider"
                    );
                }
                AirPlayEvent::StreamSetup {
                    session_id,
                    video_port,
                    audio_port,
                    timing_port,
                } => {
                    println!(
                        "[airplay #{session_id}] StreamSetup: video_tcp={video_port} audio_udp={audio_port} timing_ntp={timing_port}"
                    );
                }
                AirPlayEvent::VideoConfig {
                    session_id,
                    annex_b_sps_pps,
                    width_source,
                    height_source,
                } => {
                    println!(
                        "[airplay #{session_id}] VideoConfig: {width_source:.0}x{height_source:.0} sps+pps={}B",
                        annex_b_sps_pps.len()
                    );
                }
                AirPlayEvent::VideoFrame { .. } => {
                    video_frames += 1;
                    if video_frames == 1 || video_frames % 60 == 0 {
                        println!("[airplay] video_frames={video_frames}");
                    }
                }
                AirPlayEvent::AudioPacket { codec, .. } => {
                    audio_packets += 1;
                    if audio_packets == 1 || audio_packets % 100 == 0 {
                        println!("[airplay] audio_packets={audio_packets} codec={codec:?}");
                    }
                }
                AirPlayEvent::VolumeChanged {
                    session_id,
                    volume_db,
                } => {
                    println!("[airplay #{session_id}] Volume: {volume_db:.1} dB");
                }
                AirPlayEvent::ClientDisconnected { session_id, reason, .. } => {
                    println!("[airplay #{session_id}] Disconnected: {reason}");
                }
            },
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    println!(
        "[done] Elapsed {:.1}s | video_frames={video_frames} | audio_packets={audio_packets}",
        start.elapsed().as_secs_f64()
    );
    server.stop();
}
