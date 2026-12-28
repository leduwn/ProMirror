//! End-to-end integration tests for `promirror-airplay` over real loopback TCP & UDP sockets.

use std::io::{Cursor, Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use ed25519_dalek::{Signature, Signer, Verifier, VerifyingKey};
use plist::{Dictionary, Value};
use promirror_airplay::crypto::{
    FairPlayError, FairPlayProvider, MirrorVideoCipher, ServerIdentity,
};
use promirror_airplay::mirror_framing::MIRROR_HEADER_SIZE;
use promirror_airplay::rtp_audio::AudioCodec;
use promirror_airplay::session::{AirPlayEvent, AirPlayServer, AirPlayServerConfig};
use rand_core::OsRng;
use sha2::{Digest, Sha512};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519Secret};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

fn sha512_kdf_16(salt: &[u8], secret: &[u8]) -> [u8; 16] {
    let mut h = Sha512::new();
    h.update(salt);
    h.update(secret);
    let d = h.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&d[..16]);
    out
}

fn send_rtsp(
    stream: &mut TcpStream,
    method: &str,
    uri: &str,
    cseq: u32,
    content_type: Option<&str>,
    body: &[u8],
) -> (u16, Vec<u8>) {
    let mut req = format!("{method} {uri} RTSP/1.0\r\nCSeq: {cseq}\r\n");
    if let Some(ct) = content_type {
        req.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream.write_all(req.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }
    stream.flush().unwrap();

    // Read headers + exact Content-Length body
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let hdr_end = loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "unexpected EOF reading RTSP response");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = std::str::from_utf8(&buf[..hdr_end]).unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let content_len: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);

    let body_start = hdr_end + 4;
    while buf.len() < body_start + content_len {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
    }
    (status, buf[body_start..body_start + content_len].to_vec())
}

fn perform_pair_handshake(stream: &mut TcpStream) -> [u8; 32] {
    let client_ed = ServerIdentity::generate();
    let client_x_sec = X25519Secret::random_from_rng(OsRng);
    let client_x_pub = X25519PublicKey::from(&client_x_sec).to_bytes();

    // 1. /pair-setup
    let (st, srv_ed_bytes) = send_rtsp(
        stream,
        "POST",
        "/pair-setup",
        2,
        Some("application/octet-stream"),
        &client_ed.public_key_bytes(),
    );
    assert_eq!(st, 200);
    assert_eq!(srv_ed_bytes.len(), 32);
    let mut srv_ed_pk = [0u8; 32];
    srv_ed_pk.copy_from_slice(&srv_ed_bytes);

    // 2. /pair-verify Step 1
    let mut s1 = Vec::with_capacity(68);
    s1.extend_from_slice(&[0x01, 0, 0, 0]);
    s1.extend_from_slice(&client_x_pub);
    s1.extend_from_slice(&client_ed.public_key_bytes());
    let (st, s1_resp) = send_rtsp(
        stream,
        "POST",
        "/pair-verify",
        3,
        Some("application/octet-stream"),
        &s1,
    );
    assert_eq!(st, 200);
    assert_eq!(s1_resp.len(), 96);

    let mut srv_x_pub = [0u8; 32];
    srv_x_pub.copy_from_slice(&s1_resp[..32]);
    let shared = client_x_sec
        .diffie_hellman(&X25519PublicKey::from(srv_x_pub))
        .to_bytes();
    let aes_key = sha512_kdf_16(b"Pair-Verify-AES-Key", &shared);
    let aes_iv = sha512_kdf_16(b"Pair-Verify-AES-IV", &shared);

    let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());
    let mut srv_sig = [0u8; 64];
    srv_sig.copy_from_slice(&s1_resp[32..96]);
    cipher.apply_keystream(&mut srv_sig);

    let mut srv_msg = [0u8; 64];
    srv_msg[..32].copy_from_slice(&srv_x_pub);
    srv_msg[32..].copy_from_slice(&client_x_pub);
    VerifyingKey::from_bytes(&srv_ed_pk)
        .unwrap()
        .verify(&srv_msg, &Signature::from_bytes(&srv_sig))
        .expect("server pair-verify signature valid");

    // 3. /pair-verify Step 2
    let mut cli_msg = [0u8; 64];
    cli_msg[..32].copy_from_slice(&client_x_pub);
    cli_msg[32..].copy_from_slice(&srv_x_pub);
    let sig_key = ed25519_dalek::SigningKey::from_bytes(&client_ed.seed_bytes());
    let mut enc_cli_sig = sig_key.sign(&cli_msg).to_bytes();
    cipher.apply_keystream(&mut enc_cli_sig);

    let mut s2 = Vec::with_capacity(68);
    s2.extend_from_slice(&[0x00, 0, 0, 0]);
    s2.extend_from_slice(&enc_cli_sig);
    let (st, s2_resp) = send_rtsp(
        stream,
        "POST",
        "/pair-verify",
        4,
        Some("application/octet-stream"),
        &s2,
    );
    assert_eq!(st, 200);
    assert!(s2_resp.is_empty());

    shared
}

#[test]
fn strict_cleanroom_handshake_verifies_pairing_and_classifies_fp_setup() {
    let mut cfg = AirPlayServerConfig::new("ProMirror[E2E]", "AA:BB:CC:DD:EE:01");
    cfg.bind_ip = "127.0.0.1".into();
    cfg.control_port = 0;
    cfg.enable_bonjour = false;

    let (mut server, events) = AirPlayServer::start(cfg).unwrap();
    let mut cli = TcpStream::connect(server.local_addr()).unwrap();
    cli.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

    // OPTIONS & GET /info
    let (st, _) = send_rtsp(&mut cli, "OPTIONS", "*", 0, None, &[]);
    assert_eq!(st, 200);

    let (st, info_body) = send_rtsp(&mut cli, "GET", "/info", 1, None, &[]);
    assert_eq!(st, 200);
    assert!(info_body.starts_with(b"bplist00"));

    // Full Ed25519 + X25519 Pair-Setup & Pair-Verify
    let _shared = perform_pair_handshake(&mut cli);

    // POST /fp-setup must fail closed with 501 + FairPlayBlocked diagnostic event
    let fply_req = [
        b'F', b'P', b'L', b'Y', 0x03, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x02, 0x00, 0x02,
        0x00,
    ];
    let (st, _) = send_rtsp(
        &mut cli,
        "POST",
        "/fp-setup",
        5,
        Some("application/octet-stream"),
        &fply_req,
    );
    assert_eq!(st, 501);

    let (st, _) = send_rtsp(&mut cli, "TEARDOWN", "rtsp://127.0.0.1/1", 6, None, &[]);
    assert_eq!(st, 200);
    drop(cli);
    server.stop();

    let all: Vec<AirPlayEvent> = events.try_iter().collect();
    assert!(all.iter().any(|e| matches!(e, AirPlayEvent::Paired { .. })));
    assert!(all.iter().any(|e| matches!(
        e,
        AirPlayEvent::FairPlayBlocked {
            major_version: 3,
            minor_version: 1,
            mode: Some(2),
            ..
        }
    )));
    assert!(all
        .iter()
        .any(|e| matches!(e, AirPlayEvent::ClientDisconnected { .. })));
}

/// Test-only synthetic provider to verify the ENTIRE encrypted video + RTP audio pipeline
/// end-to-end without any proprietary keys.
struct MockLoopbackFairPlay([u8; 16]);

impl FairPlayProvider for MockLoopbackFairPlay {
    fn handle_fp_setup(&mut self, _req: &[u8]) -> Result<Vec<u8>, FairPlayError> {
        Ok(vec![0x01; 32])
    }
    fn decrypt_ekey(&mut self, _ekey_72: &[u8]) -> Result<[u8; 16], FairPlayError> {
        Ok(self.0)
    }
}

#[test]
fn full_encrypted_mirror_video_and_rtp_audio_streaming_e2e() {
    let test_aes_key = [0x3Cu8; 16];
    let stream_conn_id = 0x1122_3344_5566_7788u64;

    let mut cfg = AirPlayServerConfig::new("ProMirror[STREAM]", "AA:BB:CC:DD:EE:02");
    cfg.bind_ip = "127.0.0.1".into();
    cfg.control_port = 0;
    cfg.enable_bonjour = false;
    cfg.expected_audio_codec = AudioCodec::Lpcm16Stereo;

    let fp = Arc::new(Mutex::new(MockLoopbackFairPlay(test_aes_key)));
    let (mut server, events) = AirPlayServer::start_with_fairplay(cfg, fp).unwrap();
    let mut cli = TcpStream::connect(server.local_addr()).unwrap();
    cli.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

    // 1. Pair-Setup + Pair-Verify
    let shared_secret = perform_pair_handshake(&mut cli);

    // 2. /fp-setup (mocked)
    let (st, _) = send_rtsp(
        &mut cli,
        "POST",
        "/fp-setup",
        5,
        Some("application/octet-stream"),
        b"FPLY\x03\x01\x01\x00\x00\x00\x00\x04\x02\x00\x02\x00",
    );
    assert_eq!(st, 200);

    // 3. SETUP with Binary Plist containing ekey + streamConnectionID + device metadata
    let mut setup_dict = Dictionary::new();
    setup_dict.insert("name".into(), Value::String("iPhone 16 Pro".into()));
    setup_dict.insert("model".into(), Value::String("iPhone17,1".into()));
    setup_dict.insert("ekey".into(), Value::Data(vec![0x77; 72]));
    let mut s_vid = Dictionary::new();
    s_vid.insert("type".into(), Value::Integer(110u64.into()));
    s_vid.insert("streamConnectionID".into(), Value::Integer(stream_conn_id.into()));
    setup_dict.insert("streams".into(), Value::Array(vec![Value::Dictionary(s_vid)]));
    let mut setup_body = Vec::new();
    Value::Dictionary(setup_dict)
        .to_writer_binary(&mut setup_body)
        .unwrap();

    let (st, setup_resp) = send_rtsp(
        &mut cli,
        "SETUP",
        "rtsp://127.0.0.1/1",
        6,
        Some("application/x-apple-binary-plist"),
        &setup_body,
    );
    assert_eq!(st, 200);

    // Extract dynamically allocated video & audio ports from SETUP bplist response
    let parsed_resp = Value::from_reader(Cursor::new(&setup_resp)).unwrap();
    let streams = parsed_resp
        .as_dictionary()
        .unwrap()
        .get("streams")
        .unwrap()
        .as_array()
        .unwrap();
    let video_port = streams[0]
        .as_dictionary()
        .unwrap()
        .get("dataPort")
        .unwrap()
        .as_unsigned_integer()
        .unwrap() as u16;
    let audio_port = streams[1]
        .as_dictionary()
        .unwrap()
        .get("dataPort")
        .unwrap()
        .as_unsigned_integer()
        .unwrap() as u16;

    // 4. RECORD
    let (st, _) = send_rtsp(&mut cli, "RECORD", "rtsp://127.0.0.1/1", 7, None, &[]);
    assert_eq!(st, 200);

    // 5. Connect to video TCP dataPort & send avcC SPS/PPS + AES-128-CTR encrypted IDR NALU!
    let mut vid_tx = TcpStream::connect(("127.0.0.1", video_port)).unwrap();

    // Packet A: CodecConfigAvcc (type = 1)
    let sps = [0x67u8, 0x64, 0x00, 0x28];
    let pps = [0x68u8, 0xEE, 0x3C, 0x80];
    let mut avcc = vec![1, 0x64, 0x00, 0x28, 0xFF, 0xE1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(&sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(&pps);

    let mut hdr_cfg = [0u8; MIRROR_HEADER_SIZE];
    hdr_cfg[0..4].copy_from_slice(&(avcc.len() as u32).to_le_bytes());
    hdr_cfg[4..6].copy_from_slice(&1u16.to_le_bytes());
    hdr_cfg[16..20].copy_from_slice(&2560.0f32.to_le_bytes());
    hdr_cfg[20..24].copy_from_slice(&1184.0f32.to_le_bytes());
    vid_tx.write_all(&hdr_cfg).unwrap();
    vid_tx.write_all(&avcc).unwrap();

    // Packet B: Encrypted VideoAvcc (type = 0)
    let idr_nalu = [0x65u8, 0x88, 0x84, 0x21, 0xA0, 0xBB, 0xCC, 0xDD];
    let mut avcc_frame = Vec::new();
    avcc_frame.extend_from_slice(&(idr_nalu.len() as u32).to_be_bytes());
    avcc_frame.extend_from_slice(&idr_nalu);

    let mut enc_cipher = MirrorVideoCipher::new(&test_aes_key, &shared_secret, stream_conn_id);
    enc_cipher.decrypt_in_place(&mut avcc_frame);

    let mut hdr_vid = [0u8; MIRROR_HEADER_SIZE];
    hdr_vid[0..4].copy_from_slice(&(avcc_frame.len() as u32).to_le_bytes());
    hdr_vid[4..6].copy_from_slice(&0u16.to_le_bytes());
    hdr_vid[8..16].copy_from_slice(&99887766u64.to_le_bytes());
    vid_tx.write_all(&hdr_vid).unwrap();
    vid_tx.write_all(&avcc_frame).unwrap();
    vid_tx.flush().unwrap();

    // 6. Send UDP RFC 3550 LPCM16 audio packet to negotiated audio_port
    let aud_tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let pcm_samples = [0x10u8, 0x00, 0x20, 0x00, 0x30, 0x00, 0x40, 0x00];
    let mut rtp_pkt = vec![
        0x80, 0x60, 0x00, 0x2A, // V=2, PT=96, Seq=42
        0x00, 0x00, 0x10, 0x00, // TS=4096
        0x12, 0x34, 0x56, 0x78, // SSRC
    ];
    rtp_pkt.extend_from_slice(&pcm_samples);
    aud_tx.send_to(&rtp_pkt, ("127.0.0.1", audio_port)).unwrap();

    // Wait briefly for worker threads to emit events, then TEARDOWN cleanly
    let mut got_cfg = false;
    let mut got_frame = false;
    let mut got_audio = false;
    let mut got_dev = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline && !(got_cfg && got_frame && got_audio && got_dev) {
        if let Ok(ev) = events.recv_timeout(Duration::from_millis(50)) {
            match ev {
                AirPlayEvent::DeviceInfo { name, model, .. } => {
                    assert_eq!(name.as_deref(), Some("iPhone 16 Pro"));
                    assert_eq!(model.as_deref(), Some("iPhone17,1"));
                    got_dev = true;
                }
                AirPlayEvent::VideoConfig {
                    annex_b_sps_pps,
                    width_source,
                    height_source,
                    ..
                } => {
                    assert_eq!(width_source, 2560.0);
                    assert_eq!(height_source, 1184.0);
                    assert_eq!(
                        annex_b_sps_pps,
                        vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x28, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]
                    );
                    got_cfg = true;
                }
                AirPlayEvent::VideoFrame {
                    annex_b_nalus,
                    ntp_timestamp,
                    ..
                } => {
                    assert_eq!(ntp_timestamp, 99887766);
                    let mut expected = vec![0, 0, 0, 1];
                    expected.extend_from_slice(&idr_nalu);
                    assert_eq!(annex_b_nalus, expected);
                    got_frame = true;
                }
                AirPlayEvent::AudioPacket {
                    sequence_number,
                    timestamp,
                    payload,
                    ..
                } => {
                    assert_eq!(sequence_number, 42);
                    assert_eq!(timestamp, 4096);
                    assert_eq!(payload, pcm_samples);
                    got_audio = true;
                }
                _ => {}
            }
        }
    }

    assert!(got_dev, "expected DeviceInfo event");
    assert!(got_cfg, "expected VideoConfig Annex-B event");
    assert!(got_frame, "expected decrypted VideoFrame Annex-B event");
    assert!(got_audio, "expected AudioPacket RTP event");

    let (st, _) = send_rtsp(&mut cli, "TEARDOWN", "rtsp://127.0.0.1/1", 8, None, &[]);
    assert_eq!(st, 200);
    drop(vid_tx);
    drop(cli);
    server.stop();
}
