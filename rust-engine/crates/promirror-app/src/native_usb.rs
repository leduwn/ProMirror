//! Pure-Rust 64-bit native wired iOS USB receiver hosted directly inside `promirror-app`.
//!
//! Replaces 32-bit `libwxaus.dll` + `imobiledevice.dll` + `libssl` + `usbmuxd` with
//! `promirror-usb-ios`, pushing H.264 Annex-B frames straight into [`DirectDecodeSpawner`]
//! (D3D11VA hardware zero-copy) and 48 kHz LPCM audio straight into [`AudioControl`] (WASAPI).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use promirror_audio::wasapi::AudioControl;
use promirror_ipc::protocol::{
    KIND_H264_AU, KIND_H264_EXTRADATA, PKT_FLAG_DISCONTINUITY, PKT_FLAG_KEYFRAME,
};
use promirror_ipc::ring::qpc_now;
use promirror_ipc::sps::patch_annexb_sps_zero_reorder;
use promirror_media::scheduling::MmcssGuard;
use promirror_usb_ios::libusb0_transport::Libusb0DynamicTransport;
use promirror_usb_ios::sbuf::ScreenRotation;
use promirror_usb_ios::session::{CmioConfig, CmioEvent, CmioSession};
use winit::event_loop::EventLoopProxy;

use crate::bridge_client::BridgeEvent;
use crate::decode_pool::DirectDecodeSpawner;
use crate::frames::AppWakeEvent;

/// Stream IDs 10000..20000 belong to native USB. The bridge numbers its own from 100000.
static NEXT_NATIVE_USB_STREAM_ID: AtomicU32 = AtomicU32::new(10_000);

#[derive(Debug, Clone, Copy)]
enum UsbCmd {
    Disconnect,
    Restart,
    CheckDriver,
}

/// Handle to the Pure-Rust 64-bit native USB iOS receiver thread.
pub struct NativeUsbHost {
    stop: Arc<AtomicBool>,
    cmd_tx: mpsc::Sender<UsbCmd>,
    pub events: mpsc::Receiver<BridgeEvent>,
    worker: Option<JoinHandle<()>>,
}

impl NativeUsbHost {
    pub fn start(
        spawner: DirectDecodeSpawner,
        audio_ctrl: Arc<AudioControl>,
        proxy: EventLoopProxy<AppWakeEvent>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (ev_tx, ev_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();

        let stop_bg = stop.clone();
        let worker = thread::Builder::new()
            .name("pm-native-usb-ios".into())
            .spawn(move || {
                native_usb_worker(stop_bg, spawner, audio_ctrl, ev_tx, cmd_rx, proxy);
            })
            .ok();

        Self {
            stop,
            cmd_tx,
            events: ev_rx,
            worker,
        }
    }

    pub fn disconnect(&self) {
        let _ = self.cmd_tx.send(UsbCmd::Disconnect);
    }

    pub fn restart(&self) {
        let _ = self.cmd_tx.send(UsbCmd::Restart);
    }

    pub fn check_driver(&self) {
        let _ = self.cmd_tx.send(UsbCmd::CheckDriver);
    }
}

impl Drop for NativeUsbHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(UsbCmd::Disconnect);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn emit(tx: &mpsc::Sender<BridgeEvent>, proxy: &EventLoopProxy<AppWakeEvent>, ev: BridgeEvent) {
    if tx.send(ev).is_ok() {
        let _ = proxy.send_event(AppWakeEvent::Bridge);
    }
}

fn rot_to_idx(rot: ScreenRotation) -> i32 {
    match rot {
        ScreenRotation::Deg0 => 0,
        ScreenRotation::Deg90 => 1,
        ScreenRotation::Deg180 => 2,
        ScreenRotation::Deg270 => 3,
    }
}

fn classify_ipad_from_model(model: &str) -> i32 {
    if model.starts_with("iPad") {
        1
    } else {
        0
    }
}

fn native_usb_worker(
    stop: Arc<AtomicBool>,
    spawner: DirectDecodeSpawner,
    audio_ctrl: Arc<AudioControl>,
    ev_tx: mpsc::Sender<BridgeEvent>,
    cmd_rx: mpsc::Receiver<UsbCmd>,
    proxy: EventLoopProxy<AppWakeEvent>,
) {
    let mut last_driver_ok: Option<bool> = None;
    let mut cooldown_until: Option<Instant> = None;
    let mut stuck_serial: Option<String> = None;
    let mut startup_failures: (String, u32) = (String::new(), 0);

    while !stop.load(Ordering::Acquire) {
        // Drain pending commands while idle
        let mut force_check_driver = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                UsbCmd::Restart => {
                    cooldown_until = None;
                    stuck_serial = None;
                    startup_failures.1 = 0;
                }
                UsbCmd::CheckDriver => {
                    force_check_driver = true;
                }
                UsbCmd::Disconnect => {
                    // Brief cooldown so manual disconnect doesn't immediately re-grab the same cable.
                    cooldown_until = Some(Instant::now() + Duration::from_secs(3));
                }
            }
        }

        // Check libusb0.dll availability & scan for connected iOS USB devices.
        let devs = match Libusb0DynamicTransport::enumerate_ios_devices(None) {
            Ok(list) => {
                if last_driver_ok != Some(true) || force_check_driver {
                    last_driver_ok = Some(true);
                    emit(
                        &ev_tx,
                        &proxy,
                        BridgeEvent::UsbDriverInfo {
                            driver_ok: true,
                            trusted: true,
                        },
                    );
                }
                list
            }
            Err(_) => {
                if last_driver_ok != Some(false) || force_check_driver {
                    last_driver_ok = Some(false);
                    emit(
                        &ev_tx,
                        &proxy,
                        BridgeEvent::UsbDriverInfo {
                            driver_ok: false,
                            trusted: false,
                        },
                    );
                }
                thread::sleep(Duration::from_millis(800));
                continue;
            }
        };

        if devs.is_empty() {
            cooldown_until = None;
            if stuck_serial.take().is_some() {
                startup_failures.1 = 0;
                emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 24 });
            }
            thread::sleep(Duration::from_millis(500));
            continue;
        }

        let current_serial = devs[0].info.serial_number.clone();
        if stuck_serial.as_deref() == Some(current_serial.as_str()) {
            // Keep showing the diagnostic guidance calmly until cable is replugged or user clicks Retry.
            thread::sleep(Duration::from_millis(350));
            continue;
        }
        if startup_failures.0 != current_serial {
            startup_failures = (current_serial.clone(), 0);
            stuck_serial = None;
        }

        if let Some(until) = cooldown_until {
            if Instant::now() < until {
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            cooldown_until = None;
        }

        // Found an Apple iOS device on libusb0 -> start QuickTime CMIO session!
        tracing::info!(
            serial = %current_serial,
            cfgs = devs[0].num_configurations,
            qt_ready = devs[0].info.has_qt_interface,
            attempt = startup_failures.1 + 1,
            "native 64-bit USB detected Apple iOS device"
        );
        emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 1 });

        let mut transport = match Libusb0DynamicTransport::open_first_ready(None, None, true) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(%e, "native USB open_first_ready failed; retrying");
                thread::sleep(Duration::from_millis(700));
                continue;
            }
        };

        // On second attempt for the same phone, cycle USB config (3 -> 5 + 0x40/0x52) to clear stale QT state.
        if startup_failures.1 == 1 {
            tracing::info!(serial = %current_serial, "retrying with USB config cycle 3 -> 5");
            let _ = transport.cycle_usb_config();
        }

        emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 3 });

        // Authenticate trusted Lockdown TLS session via Pure-Rust usbmux + rustls.
        let mut dev_mode: Option<bool> = None;
        let mut dev_locked: Option<bool> = None;
        let (dev_name, dev_model) = match transport.unlock_cmio_via_lockdown() {
            Ok(info) => {
                dev_mode = info.developer_mode;
                dev_locked = info.password_protected;
                let name = info
                    .device_name
                    .unwrap_or_else(|| "iPhone (USB)".to_string());
                let model = info.product_type.unwrap_or_default();
                tracing::info!(
                    name = %name,
                    model = %model,
                    ios = ?info.product_version,
                    dev_mode = ?dev_mode,
                    locked = ?dev_locked,
                    trusted = ?info.trusted_host_attached,
                    "native USB Lockdown TLS authenticated"
                );
                emit(
                    &ev_tx,
                    &proxy,
                    BridgeEvent::UsbDriverInfo {
                        driver_ok: true,
                        trusted: true,
                    },
                );
                (name, model)
            }
            Err(e) => {
                let msg = e.to_string();
                tracing::warn!(%msg, "native USB Lockdown TLS auth warning");
                if msg.contains("no valid Apple Lockdown pair record")
                    || msg.contains("InvalidHostID")
                    || msg.contains("PairingDialogResponsePending")
                {
                    emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 21 });
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
                if msg.contains("PasswordProtected") {
                    emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 26 });
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
                ("iPhone (USB)".to_string(), String::new())
            }
        };

        let ipad_flag = classify_ipad_from_model(&dev_model);
        emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 6 });

        let stream_id = NEXT_NATIVE_USB_STREAM_ID.fetch_add(1, Ordering::Relaxed);
        let Some(mut decode_stream) = spawner.open_stream(stream_id, true) else {
            tracing::error!("failed to open DirectVideoStream for native USB");
            thread::sleep(Duration::from_secs(1));
            continue;
        };

        emit(
            &ev_tx,
            &proxy,
            BridgeEvent::StreamOpen {
                stream_id,
                via_usb: true,
                session: None,
            },
        );
        emit(
            &ev_tx,
            &proxy,
            BridgeEvent::UsbWindow {
                w: 0,
                h: 0,
                ipad: ipad_flag,
                model: dev_model.clone(),
                name: dev_name.clone(),
            },
        );

        let mut session = CmioSession::new(transport, CmioConfig::default());
        // Elevate active USB receive thread to MMCSS Games priority so OBS/TikTok/games
        // cannot preempt USB Bulk IN reads or delay `ASYN/need` replies.
        let _mmcss_usb = MmcssGuard::enter("Games");
        if let Err(e) = session.start() {
            tracing::debug!(%e, "initial CMIO PING write timed out (non-fatal, polling Bulk IN)");
        }

        let mut last_rot: Option<i32> = None;
        let mut got_first_video = false;
        let mut last_activity = Instant::now();
        let mut user_disconnected = false;
        let mut idle_reconnect = false;
        let mut cur_w = 0u32;
        let mut cur_h = 0u32;

        while !stop.load(Ordering::Acquire) {
            // Check control commands from UI
            let mut break_session = false;
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    UsbCmd::Disconnect => {
                        user_disconnected = true;
                        break_session = true;
                    }
                    UsbCmd::Restart => {
                        break_session = true;
                    }
                    UsbCmd::CheckDriver => {
                        emit(
                            &ev_tx,
                            &proxy,
                            BridgeEvent::UsbDriverInfo {
                                driver_ok: true,
                                trusted: true,
                            },
                        );
                    }
                }
            }
            if break_session {
                break;
            }

            match session.poll_once() {
                Ok(events) => {
                    if !events.is_empty() {
                        last_activity = Instant::now();
                    }
                    for ev in events {
                        match ev {
                            CmioEvent::VideoFormatChanged {
                                width,
                                height,
                                mut sps_pps_annex_b,
                                ..
                            } => {
                                cur_w = width;
                                cur_h = height;
                                let _ = patch_annexb_sps_zero_reorder(&mut sps_pps_annex_b);
                                decode_stream.push_packet(
                                    KIND_H264_EXTRADATA,
                                    0,
                                    qpc_now(),
                                    sps_pps_annex_b,
                                );
                                emit(
                                    &ev_tx,
                                    &proxy,
                                    BridgeEvent::UsbWindow {
                                        w: width,
                                        h: height,
                                        ipad: ipad_flag,
                                        model: dev_model.clone(),
                                        name: dev_name.clone(),
                                    },
                                );
                            }
                            CmioEvent::VideoFrame {
                                mut annex_b,
                                is_keyframe,
                                rotation,
                                ..
                            } => {
                                if !got_first_video {
                                    got_first_video = true;
                                    startup_failures.1 = 0;
                                    stuck_serial = None;
                                    emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 10 });
                                }
                                if let Some(rot) = rotation {
                                    let r = rot_to_idx(rot);
                                    if last_rot != Some(r) {
                                        last_rot = Some(r);
                                        emit(
                                            &ev_tx,
                                            &proxy,
                                            BridgeEvent::StreamRot { stream_id, rot: r },
                                        );
                                        let (dw, dh) = if r % 2 == 1 {
                                            (cur_h, cur_w)
                                        } else {
                                            (cur_w, cur_h)
                                        };
                                        if dw > 0 && dh > 0 {
                                            emit(
                                                &ev_tx,
                                                &proxy,
                                                BridgeEvent::UsbWindow {
                                                    w: dw,
                                                    h: dh,
                                                    ipad: ipad_flag,
                                                    model: dev_model.clone(),
                                                    name: dev_name.clone(),
                                                },
                                            );
                                        }
                                    }
                                }

                                let mut flags = if is_keyframe { PKT_FLAG_KEYFRAME } else { 0 };
                                if is_keyframe {
                                    let _ = patch_annexb_sps_zero_reorder(&mut annex_b);
                                    if session.video_frame_count() == 1 {
                                        flags |= PKT_FLAG_DISCONTINUITY;
                                    }
                                }
                                decode_stream.push_packet(
                                    KIND_H264_AU,
                                    flags,
                                    qpc_now(),
                                    annex_b,
                                );
                            }
                            CmioEvent::AudioPcm {
                                pcm_bytes,
                                sample_rate,
                                channels,
                                ..
                            } => {
                                audio_ctrl.push_direct_pcm(
                                    stream_id,
                                    sample_rate,
                                    channels as u32,
                                    pcm_bytes,
                                );
                            }
                            CmioEvent::AudioFormatChanged(_) => {}
                            CmioEvent::DeviceStopped => {
                                tracing::info!("iOS device sent SYNC/stop");
                                idle_reconnect = true;
                                break_session = true;
                            }
                        }
                    }
                    if break_session {
                        break;
                    }

                    // If never received any packet after 4 seconds on startup (e.g. stale state),
                    // cleanly cycle and retry.
                    if !got_first_video && last_activity.elapsed() > Duration::from_secs(4) {
                        tracing::debug!("native USB startup timeout (no video yet); retrying");
                        idle_reconnect = true;
                        break;
                    }
                    // If streaming was active and device went completely silent for > 3s, treat as unplugged.
                    if got_first_video && last_activity.elapsed() > Duration::from_secs(3) {
                        tracing::info!("native USB stream timed out (device unplugged/locked)");
                        break;
                    }
                }
                Err(e) => {
                    tracing::info!(%e, "native USB transport ended (device disconnected)");
                    break;
                }
            }
        }

        // Graceful stop (`hpa0 + hpd0 x2` + 150ms SYNC/stop drain) so next connect is instant!
        let _ = session.stop();
        drop(decode_stream);
        emit(&ev_tx, &proxy, BridgeEvent::StreamClose { stream_id });

        if !got_first_video && idle_reconnect && !user_disconnected {
            startup_failures.1 = startup_failures.1.saturating_add(1);
            if startup_failures.1 >= 2 {
                let diag_code = if dev_locked == Some(true) {
                    26
                } else if dev_mode == Some(false) {
                    27
                } else {
                    28
                };
                tracing::warn!(
                    serial = %current_serial,
                    dev_mode = ?dev_mode,
                    locked = ?dev_locked,
                    diag_code,
                    "native USB CMIO did not respond after recovery retry"
                );
                stuck_serial = Some(current_serial);
                emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: diag_code });
                continue;
            }
            thread::sleep(Duration::from_millis(350));
            continue;
        }

        emit(&ev_tx, &proxy, BridgeEvent::UsbState { code: 24 });

        if user_disconnected {
            cooldown_until = Some(Instant::now() + Duration::from_secs(4));
        } else if idle_reconnect {
            thread::sleep(Duration::from_millis(400));
        } else {
            thread::sleep(Duration::from_millis(800));
        }
    }
}
