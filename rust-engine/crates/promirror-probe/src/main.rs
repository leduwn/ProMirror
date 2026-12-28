use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use promirror_ipc::protocol::*;
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let mut session = String::from("default");
    let mut dump_path: Option<String> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--session" => {
                if let Some(v) = args.next() {
                    session = v;
                }
            }
            "--dump-h264" => {
                if let Some(v) = args.next() {
                    dump_path = Some(v);
                }
            }
            _ => {}
        }
    }

    let v_shm = video_shm_name(&session);
    let v_evt = video_event_name(&session);
    let a_shm = audio_shm_name(&session);
    let a_evt = audio_event_name(&session);

    let video_consumer =
        ShmRingConsumer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024)
            .expect("failed to create video shared ring");
    let audio_consumer =
        ShmRingConsumer::create(&a_shm, &a_evt, MAGIC_AUDIO_RING, 2 * 1024 * 1024)
            .expect("failed to create audio shared ring");

    tracing::info!(
        session = %session,
        video_shm = %v_shm,
        audio_shm = %a_shm,
        "promirror-probe (x64) ready; waiting for i686 bridge packets"
    );

    let running = Arc::new(AtomicBool::new(true));
    let audio_bytes = Arc::new(AtomicU64::new(0));
    let audio_rate = Arc::new(AtomicU64::new(0));
    let audio_ch = Arc::new(AtomicU64::new(0));

    let running_a = running.clone();
    let audio_bytes_t = audio_bytes.clone();
    let audio_rate_t = audio_rate.clone();
    let audio_ch_t = audio_ch.clone();

    let audio_thread = thread::spawn(move || {
        let mut buf = Vec::with_capacity(8192);
        while running_a.load(Ordering::Relaxed) {
            if let Some(pkt) = audio_consumer.try_pop(&mut buf) {
                if pkt.kind == KIND_PCM_AUDIO {
                    audio_bytes_t.fetch_add(buf.len() as u64, Ordering::Relaxed);
                    audio_rate_t.store(pkt.width_or_rate as u64, Ordering::Relaxed);
                    audio_ch_t.store(pkt.height_or_ch as u64, Ordering::Relaxed);
                }
            } else {
                if audio_consumer.is_shutdown() {
                    break;
                }
                audio_consumer.wait_for_data(50);
            }
        }
    });

    let mut dump_file = dump_path.map(|p| File::create(p).expect("cannot create dump file"));
    let mut buf = Vec::with_capacity(512 * 1024);

    let mut last_tick = Instant::now();
    let mut frames_in_sec = 0u64;
    let mut bytes_in_sec = 0u64;
    let mut lat_sum_ms = 0.0f64;
    let mut lat_max_ms = 0.0f64;
    let mut last_w = 0u32;
    let mut last_h = 0u32;
    let mut logged_first_pkt = false;

    while running.load(Ordering::Relaxed) {
        if let Some(pkt) = video_consumer.try_pop(&mut buf) {
            let lat_ms = qpc_delta_ms(pkt.capture_qpc, qpc_now());
            match pkt.kind {
                KIND_H264_EXTRADATA => {
                    let preview_len = buf.len().min(32);
                    tracing::info!(
                        len = buf.len(),
                        hex = %hex_preview(&buf[..preview_len]),
                        "received H264_EXTRADATA"
                    );
                    if let Some(f) = dump_file.as_mut() {
                        let _ = f.write_all(&buf);
                    }
                }
                KIND_H264_AU | KIND_HEVC_AU => {
                    if !logged_first_pkt {
                        logged_first_pkt = true;
                        let preview_len = buf.len().min(16);
                        tracing::info!(
                            len = buf.len(),
                            w = pkt.width_or_rate,
                            h = pkt.height_or_ch,
                            flags = pkt.flags,
                            hex = %hex_preview(&buf[..preview_len]),
                            "first video AU received"
                        );
                    }
                    frames_in_sec += 1;
                    bytes_in_sec += buf.len() as u64;
                    lat_sum_ms += lat_ms;
                    if lat_ms > lat_max_ms {
                        lat_max_ms = lat_ms;
                    }
                    if pkt.width_or_rate > 0 && pkt.height_or_ch > 0 {
                        last_w = pkt.width_or_rate;
                        last_h = pkt.height_or_ch;
                    }
                    if let Some(f) = dump_file.as_mut() {
                        let _ = f.write_all(&buf);
                    }
                }
                KIND_STREAM_RESET => {
                    tracing::info!("received STREAM_RESET");
                    logged_first_pkt = false;
                }
                KIND_WINDOW_INFO => {
                    tracing::info!(
                        w = pkt.width_or_rate,
                        h = pkt.height_or_ch,
                        "received WINDOW_INFO"
                    );
                }
                _ => {}
            }
        } else {
            if video_consumer.is_shutdown() {
                tracing::info!("bridge signaled shutdown; exiting probe");
                break;
            }
            video_consumer.wait_for_data(50);
        }

        let elapsed = last_tick.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let secs = elapsed.as_secs_f64();
            let fps = (frames_in_sec as f64) / secs;
            let mbps = (bytes_in_sec as f64 * 8.0) / (secs * 1_000_000.0);
            let avg_lat = if frames_in_sec > 0 {
                lat_sum_ms / (frames_in_sec as f64)
            } else {
                0.0
            };
            let ab = audio_bytes.swap(0, Ordering::Relaxed);
            let ar = audio_rate.load(Ordering::Relaxed);
            let ac = audio_ch.load(Ordering::Relaxed);
            let drops = video_consumer.dropped_packets();

            if frames_in_sec > 0 || ab > 0 {
                tracing::info!(
                    "[IPC] video rx={fps:.1} FPS | {last_w}x{last_h} | bitrate={mbps:.2} Mbps | ipc_lat avg/max={avg_lat:.2}/{lat_max_ms:.2} ms | drop={drops} | audio={ar}Hz/{ac}ch ({ab} B/s)"
                );
            }

            frames_in_sec = 0;
            bytes_in_sec = 0;
            lat_sum_ms = 0.0;
            lat_max_ms = 0.0;
            last_tick = Instant::now();
        }
    }

    running.store(false, Ordering::Relaxed);
    let _ = audio_thread.join();
}

fn hex_preview(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}
