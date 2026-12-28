use std::fs;
use std::time::{Duration, Instant};

use promirror_ipc::protocol::*;
use promirror_ipc::ring::{qpc_delta_ms, qpc_now, ShmRingConsumer};
use promirror_ipc::sps::{avcc_extradata_to_annexb, avcc_packet_to_annexb, is_annexb};
use promirror_ipc::vcam_shm::{VcamShmWriter, VCAM_FMT_NV12, VCAM_FMT_YUY2};
use promirror_media::d3d11_ctx::D3d11Context;
use promirror_media::gpu_processor::GpuNv12Processor;
use promirror_media::mf_decoder::{DecodedSurface, MfH264Decoder};
use promirror_media::preview::PreviewWindow;
use promirror_media::scheduling::{preserve_timer_and_boost_process, MmcssGuard};
use promirror_media::vcam_export::GpuVcamExporter;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11RenderTargetView, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    preserve_timer_and_boost_process();
    let _mmcss = MmcssGuard::enter("Games");

    let mut session = String::from("live");
    let mut file_path: Option<String> = None;
    let mut benchmark = false;
    let mut sw_decode = false;
    let mut enable_vcam = false;
    let mut vcam_w = 1920u32;
    let mut vcam_h = 1080u32;
    let mut vcam_fmt = VCAM_FMT_NV12;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--session" => {
                if let Some(v) = args.next() {
                    session = v;
                }
            }
            "--file" => {
                file_path = args.next();
            }
            "--benchmark" => {
                benchmark = true;
            }
            "--sw-decode" => {
                sw_decode = true;
            }
            "--vcam" => {
                enable_vcam = true;
            }
            "--vcam-size" => {
                if let Some(v) = args.next() {
                    if let Some((ws, hs)) = v.split_once('x') {
                        if let (Ok(w), Ok(h)) = (ws.parse::<u32>(), hs.parse::<u32>()) {
                            vcam_w = w;
                            vcam_h = h;
                        }
                    }
                }
            }
            "--vcam-fmt" => {
                if let Some(v) = args.next() {
                    vcam_fmt = if v.eq_ignore_ascii_case("yuy2") {
                        VCAM_FMT_YUY2
                    } else {
                        VCAM_FMT_NV12
                    };
                }
            }
            _ => {}
        }
    }

    let ctx = D3d11Context::new().expect("D3D11Context init failed");
    let mut processor =
        GpuNv12Processor::new(ctx.device.clone(), ctx.context.clone()).expect("GPU shader init failed");

    if let Some(path) = file_path {
        run_offline_file(
            &ctx,
            &mut processor,
            &path,
            benchmark,
            sw_decode,
            enable_vcam,
            vcam_w,
            vcam_h,
            vcam_fmt,
        );
    } else {
        run_live_shm(
            &ctx,
            &mut processor,
            &session,
            sw_decode,
            enable_vcam,
            vcam_w,
            vcam_h,
            vcam_fmt,
        );
    }
}

/// Offline decode + GPU shader benchmark / playback on a real captured iPhone bitstream (`sample_live.h264`).
#[allow(clippy::too_many_arguments)]
fn run_offline_file(
    ctx: &D3d11Context,
    processor: &mut GpuNv12Processor,
    path: &str,
    benchmark: bool,
    sw_decode: bool,
    enable_vcam: bool,
    vcam_w: u32,
    vcam_h: u32,
    vcam_fmt: u32,
) {
    let raw = fs::read(path).expect("cannot read capture file");
    tracing::info!(path, bytes = raw.len(), benchmark, "loaded capture bitstream");

    // Parse initial 37-byte AirPlay avcC header if present (as captured in Pha 1).
    let (sps_pps, mut offset, init_w, init_h, full_range) = if raw.len() >= 37 && raw[0] == 1 {
        let (annexb, sps) = avcc_extradata_to_annexb(&raw[..37]).expect("invalid avcC header");
        let (w, h, fr) = sps
            .map(|s| (s.width, s.height, s.full_range.unwrap_or(false)))
            .unwrap_or((1920, 1080, false));
        (annexb, 37usize, w, h, fr)
    } else {
        (Vec::new(), 0usize, 1920, 1080, false)
    };

    let dxgi_mgr = if sw_decode { None } else { ctx.mf_dxgi_manager.as_ref() };
    let mut decoder =
        MfH264Decoder::new(dxgi_mgr, init_w, init_h).expect("decoder init failed");

    let mut offscreen_rtv: Option<ID3D11RenderTargetView> = None;
    let mut preview: Option<PreviewWindow> = None;

    if benchmark {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: init_w.max(64),
                Height: init_h.max(64),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            ctx.device.CreateTexture2D(&desc, None, Some(&mut tex)).unwrap();
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            ctx.device
                .CreateRenderTargetView(&tex.unwrap(), None, Some(&mut rtv))
                .unwrap();
            offscreen_rtv = rtv;
        }
    } else {
        preview = Some(
            PreviewWindow::new(ctx, "ProMirror Rust Preview (Press R to Rotate)", 520, 960)
                .expect("preview window init failed"),
        );
    }

    let mut vcam_exporter = if enable_vcam {
        Some(
            GpuVcamExporter::new(ctx.device.clone(), ctx.context.clone())
                .expect("GpuVcamExporter init failed"),
        )
    } else {
        None
    };
    let mut vcam_buf = Vec::with_capacity((vcam_w * vcam_h * 2) as usize);
    let mut vcam_ms_sum = 0.0f64;

    if !sps_pps.is_empty() {
        decoder.feed_annexb(&sps_pps, 0).expect("feed SPS/PPS failed");
    }

    let mut frames_out = Vec::with_capacity(4);
    let mut scratch = Vec::with_capacity(512 * 1024);
    let mut total_aus = 0u64;
    let mut total_decoded = 0u64;
    let mut d3d11_frames = 0u64;
    let mut cpu_frames = 0u64;
    let mut decode_ms_sum = 0.0f64;
    let mut gpu_ms_sum = 0.0f64;
    let t_start = Instant::now();

    // Parse contiguous 4-byte length-prefixed AVCC NAL units from sample_live.h264
    while offset + 4 <= raw.len() {
        if let Some(win) = preview.as_ref() {
            if !win.pump_events() {
                break;
            }
        }
        let nal_len =
            u32::from_be_bytes([raw[offset], raw[offset + 1], raw[offset + 2], raw[offset + 3]])
                as usize;
        if nal_len == 0 || offset + 4 + nal_len > raw.len() {
            break;
        }
        let pkt = &raw[offset..offset + 4 + nal_len];
        offset += 4 + nal_len;

        let _ = avcc_packet_to_annexb(pkt, &mut scratch);
        total_aus += 1;

        let t0 = Instant::now();
        let _ = decoder.feed_annexb(&scratch, (total_aus as i64) * 16_667);
        frames_out.clear();
        if let Err(e) = decoder.drain_frames(&mut frames_out) {
            tracing::warn!(?e, total_aus, "drain_frames warning");
            continue;
        }
        decode_ms_sum += t0.elapsed().as_secs_f64() * 1000.0;

        for surf in frames_out.drain(..) {
            total_decoded += 1;
            match &surf {
                DecodedSurface::D3d11 { .. } => d3d11_frames += 1,
                DecodedSurface::CpuNv12 { .. } => cpu_frames += 1,
            }
            let tg = Instant::now();
            if let Ok(prepared) = processor.prepare_surface(&surf) {
                if let Some(rtv) = offscreen_rtv.as_ref() {
                    let _ = processor.render_prepared_to_rtv(&prepared, rtv, init_w, init_h, 0, full_range);
                } else if let Some(win) = preview.as_mut() {
                    let _ = win.present_prepared(ctx, processor, &prepared, full_range);
                    std::thread::sleep(Duration::from_millis(16));
                }
                gpu_ms_sum += tg.elapsed().as_secs_f64() * 1000.0;

                if let Some(exp) = vcam_exporter.as_mut() {
                    let tv = Instant::now();
                    let _ = exp.export_prepared(
                        &prepared,
                        vcam_w,
                        vcam_h,
                        0,
                        full_range,
                        vcam_fmt,
                        &mut vcam_buf,
                    );
                    vcam_ms_sum += tv.elapsed().as_secs_f64() * 1000.0;
                }
            }
        }
    }

    let elapsed = t_start.elapsed().as_secs_f64().max(0.001);
    let fps = (total_decoded as f64) / elapsed;
    let avg_dec = decode_ms_sum / (total_decoded.max(1) as f64);
    let avg_gpu = gpu_ms_sum / (total_decoded.max(1) as f64);
    let avg_vcam = vcam_ms_sum / (total_decoded.max(1) as f64);

    tracing::info!(
        adapter = %ctx.adapter_name,
        hw_mft = decoder.is_hw_active(),
        total_aus,
        total_decoded,
        d3d11_zero_copy_frames = d3d11_frames,
        cpu_fallback_frames = cpu_frames,
        elapsed_s = format_args!("{elapsed:.3}"),
        max_throughput_fps = format_args!("{fps:.1}"),
        avg_decode_ms = format_args!("{avg_dec:.2}"),
        avg_gpu_shader_ms = format_args!("{avg_gpu:.2}"),
        avg_vcam_export_ms = format_args!("{avg_vcam:.2}"),
        vcam_enabled = enable_vcam,
        "OFFLINE BENCHMARK COMPLETE"
    );
}

/// Live mode: consumes Annex-B H.264 directly from i686 AirPlay bridge via Shared Memory
/// and renders on GPU using DXGI Flip-Model with smart playout drop (+ optional VCam publish).
#[allow(clippy::too_many_arguments)]
fn run_live_shm(
    ctx: &D3d11Context,
    processor: &mut GpuNv12Processor,
    session: &str,
    sw_decode: bool,
    enable_vcam: bool,
    vcam_w: u32,
    vcam_h: u32,
    vcam_fmt: u32,
) {
    let v_shm = video_shm_name(session);
    let v_evt = video_event_name(session);

    let consumer = ShmRingConsumer::create(&v_shm, &v_evt, MAGIC_VIDEO_RING, 16 * 1024 * 1024)
        .expect("failed to create video shared ring");
    let dxgi_mgr = if sw_decode { None } else { ctx.mf_dxgi_manager.as_ref() };
    let mut decoder =
        MfH264Decoder::new(dxgi_mgr, 1920, 1080).expect("decoder init failed");
    let mut preview =
        PreviewWindow::new(ctx, "ProMirror Rust GPU Preview (Press R to Rotate)", 600, 960)
            .expect("preview window init failed");

    let mut vcam_writer = if enable_vcam {
        VcamShmWriter::open_default().ok()
    } else {
        None
    };
    let mut vcam_exporter = if enable_vcam {
        GpuVcamExporter::new(ctx.device.clone(), ctx.context.clone()).ok()
    } else {
        None
    };
    let mut vcam_buf = Vec::with_capacity((vcam_w * vcam_h * 2) as usize);

    tracing::info!(
        session,
        adapter = %ctx.adapter_name,
        hw_mft = decoder.is_hw_active(),
        allow_tearing = ctx.allow_tearing,
        vcam_publishing = vcam_writer.is_some(),
        "promirror-preview live mode ready; start promirror-airplay-bridge now"
    );

    let mut pkt_buf = Vec::with_capacity(512 * 1024);
    let mut annexb_scratch = Vec::with_capacity(512 * 1024);
    let mut decoded_batch = Vec::with_capacity(4);
    let mut full_range = false;

    let mut last_tick = Instant::now();
    let mut rx_frames = 0u64;
    let mut dec_frames = 0u64;
    let mut rendered_frames = 0u64;
    let mut dropped_post_dec = 0u64;
    let mut dec_ms_sum = 0.0f64;
    let mut gpu_ms_sum = 0.0f64;
    let mut e2e_ms_sum = 0.0f64;
    let mut last_w = 0u32;
    let mut last_h = 0u32;

    while preview.pump_events() {
        let mut latest_surface: Option<(DecodedSurface, i64)> = None;

        // Drain all queued packets (always feed decoder to preserve P-frame references),
        // keeping ONLY the newest decoded surface for presentation (smart playout drop).
        while let Some(pkt) = consumer.try_pop(&mut pkt_buf) {
            match pkt.kind {
                KIND_H264_EXTRADATA => {
                    let data = if is_annexb(&pkt_buf) {
                        pkt_buf.as_slice()
                    } else if let Some((ab, sps)) = avcc_extradata_to_annexb(&pkt_buf) {
                        if let Some(info) = sps {
                            full_range = info.full_range.unwrap_or(false);
                        }
                        annexb_scratch = ab;
                        annexb_scratch.as_slice()
                    } else {
                        pkt_buf.as_slice()
                    };
                    let _ = decoder.feed_annexb(data, 0);
                }
                KIND_H264_AU => {
                    rx_frames += 1;
                    let data = if pkt_buf.len() >= 4
                        && pkt_buf[0] == 0
                        && pkt_buf[1] == 0
                        && pkt_buf[2] == 0
                        && pkt_buf[3] == 1
                    {
                        pkt_buf.as_slice()
                    } else {
                        let (_, sps) = avcc_packet_to_annexb(&pkt_buf, &mut annexb_scratch);
                        if let Some(info) = sps {
                            full_range = info.full_range.unwrap_or(false);
                        }
                        annexb_scratch.as_slice()
                    };
                    let t0 = Instant::now();
                    decoded_batch.clear();
                    if decoder.feed_annexb_and_drain(data, pkt.pts_us, &mut decoded_batch).is_ok() {
                        dec_ms_sum += t0.elapsed().as_secs_f64() * 1000.0;
                        for surf in decoded_batch.drain(..) {
                            dec_frames += 1;
                            if latest_surface.is_some() {
                                dropped_post_dec += 1;
                            }
                            latest_surface = Some((surf, pkt.capture_qpc));
                        }
                    }
                }
                KIND_STREAM_RESET => {
                    decoder.flush();
                }
                _ => {}
            }
        }

        if let Some((surf, cap_qpc)) = latest_surface {
            match &surf {
                DecodedSurface::D3d11 {
                    visible_width,
                    visible_height,
                    ..
                }
                | DecodedSurface::CpuNv12 {
                    visible_width,
                    visible_height,
                    ..
                } => {
                    last_w = *visible_width;
                    last_h = *visible_height;
                }
            }
            let tg = Instant::now();
            if let Ok(prepared) = processor.prepare_surface(&surf) {
                if preview
                    .present_prepared(ctx, processor, &prepared, full_range)
                    .is_ok()
                {
                    rendered_frames += 1;
                    gpu_ms_sum += tg.elapsed().as_secs_f64() * 1000.0;
                    e2e_ms_sum += qpc_delta_ms(cap_qpc, qpc_now());
                }
                if let (Some(exp), Some(writer)) = (vcam_exporter.as_mut(), vcam_writer.as_mut()) {
                    let rot = preview.current_rotation();
                    if let Ok((ew, eh, stride)) = exp.export_prepared(
                        &prepared,
                        vcam_w,
                        vcam_h,
                        rot,
                        full_range,
                        vcam_fmt,
                        &mut vcam_buf,
                    ) {
                        writer.publish_frame(
                            ew,
                            eh,
                            stride,
                            vcam_fmt,
                            full_range,
                            (qpc_now() & 0x7FFF_FFFF_FFFF_FFFF) as i64,
                            &vcam_buf,
                        );
                    }
                }
            }
        } else {
            consumer.wait_for_data(8);
        }

        let elapsed = last_tick.elapsed();
        if elapsed >= Duration::from_secs(1) {
            if rx_frames > 0 {
                let s = elapsed.as_secs_f64();
                let rx_fps = (rx_frames as f64) / s;
                let dec_fps = (dec_frames as f64) / s;
                let out_fps = (rendered_frames as f64) / s;
                let avg_dec = dec_ms_sum / (dec_frames.max(1) as f64);
                let avg_gpu = gpu_ms_sum / (rendered_frames.max(1) as f64);
                let avg_e2e = e2e_ms_sum / (rendered_frames.max(1) as f64);
                tracing::info!(
                    "[MEDIA] rx/dec/out={rx_fps:.1}/{dec_fps:.1}/{out_fps:.1} FPS | {last_w}x{last_h} | hw={} | dec={avg_dec:.2}ms gpu={avg_gpu:.2}ms e2e={avg_e2e:.2}ms | drop_post={dropped_post_dec}",
                    decoder.is_hw_active()
                );
            }
            rx_frames = 0;
            dec_frames = 0;
            rendered_frames = 0;
            dec_ms_sum = 0.0;
            gpu_ms_sum = 0.0;
            e2e_ms_sum = 0.0;
            last_tick = Instant::now();
        }
    }
}
