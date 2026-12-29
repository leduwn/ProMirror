//! End-to-end integration tests simulating a complete Apple iOS QuickTime CMIO USB
//! handshake, H.264 video stream with SPS/PPS + rotation, 48 kHz LPCM audio stream,
//! clock sync (`time`/`skew`), and graceful teardown (`hpa0`/`hpd0`).

use std::collections::VecDeque;
use std::time::Duration;

use promirror_usb_ios::cm_types::{
    fourcc, AudioStreamBasicDescription, CmDict, CmNumber, CmTime, DictValue,
};
use promirror_usb_ios::fdsc::{build_avcc_record, AudioFormatDescription, FormatDescription, VideoFormatDescription};
use promirror_usb_ios::packets::{decode_packet, CmioPacket, PING_PACKET_BYTES};
use promirror_usb_ios::sbuf::{SampleBuffer, ScreenRotation};
use promirror_usb_ios::session::{CmioConfig, CmioEvent, CmioSession, UsbTransport};
use promirror_usb_ios::Result;

/// Deterministic in-memory USB Bulk IN/OUT loopback transport.
struct MockUsbTransport {
    /// Chunks queued for host Bulk IN reads (supports arbitrary fragmentation).
    in_chunks: VecDeque<Vec<u8>>,
    /// Every raw packet written by the host to Bulk OUT.
    out_packets: Vec<Vec<u8>>,
}

impl MockUsbTransport {
    fn new() -> Self {
        Self {
            in_chunks: VecDeque::new(),
            out_packets: Vec::new(),
        }
    }

    fn push_device_bytes(&mut self, bytes: Vec<u8>) {
        self.in_chunks.push_back(bytes);
    }

    /// Push a packet split into small chunks to stress-test `CmioFramer`.
    fn push_fragmented(&mut self, bytes: &[u8], chunk_size: usize) {
        for chunk in bytes.chunks(chunk_size) {
            self.in_chunks.push_back(chunk.to_vec());
        }
    }
}

impl UsbTransport for MockUsbTransport {
    fn bulk_read(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<usize> {
        let Some(front) = self.in_chunks.pop_front() else {
            return Ok(0);
        };
        let n = front.len().min(buf.len());
        buf[..n].copy_from_slice(&front[..n]);
        if n < front.len() {
            self.in_chunks.push_front(front[n..].to_vec());
        }
        Ok(n)
    }

    fn bulk_write(&mut self, data: &[u8], _timeout: Duration) -> Result<()> {
        self.out_packets.push(data.to_vec());
        Ok(())
    }
}

fn make_sync_packet(clock_ref: u64, sub_magic: u32, corr_id: u64, body: &[u8]) -> Vec<u8> {
    let total_len = (28 + body.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&fourcc::SYNC.to_le_bytes());
    out.extend_from_slice(&clock_ref.to_le_bytes());
    out.extend_from_slice(&sub_magic.to_le_bytes());
    out.extend_from_slice(&corr_id.to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn make_asyn_packet(clock_ref: u64, sub_magic: u32, body: &[u8]) -> Vec<u8> {
    let total_len = (20 + body.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&fourcc::ASYN.to_le_bytes());
    out.extend_from_slice(&clock_ref.to_le_bytes());
    out.extend_from_slice(&sub_magic.to_le_bytes());
    out.extend_from_slice(body);
    out
}

#[test]
fn full_iphone_cmio_usb_handshake_video_audio_and_teardown() {
    let mock = MockUsbTransport::new();
    let mut session = CmioSession::new(mock, CmioConfig::default());

    // 1. Host initiates session with 16-byte PING
    session.start().unwrap();
    assert_eq!(session.transport_ref().out_packets.len(), 1);
    assert_eq!(session.transport_ref().out_packets[0], PING_PACKET_BYTES);

    // 2. Device responds with PING -> SYNC/go! -> SYNC/cwpa -> SYNC/clok -> SYNC/afmt -> SYNC/cvrp
    let dev_audio_clk = 0x0000_0001_0000_0010u64;
    let dev_main_clk = 0x0000_0002_0000_0020u64;
    let dev_video_clk = 0x0000_0003_0000_0030u64;

    let mut handshake = Vec::new();
    handshake.extend_from_slice(&PING_PACKET_BYTES);
    handshake.extend_from_slice(&make_sync_packet(0, fourcc::GO, 100, &[]));
    handshake.extend_from_slice(&make_sync_packet(1, fourcc::CWPA, 101, &dev_audio_clk.to_le_bytes()));
    handshake.extend_from_slice(&make_sync_packet(dev_main_clk, fourcc::CLOK, 102, &[]));
    handshake.extend_from_slice(&make_sync_packet(dev_audio_clk, fourcc::AFMT, 103, &[]));
    handshake.extend_from_slice(&make_sync_packet(1, fourcc::CVRP, 104, &dev_video_clk.to_le_bytes()));

    // Fragment into awkward 13-byte USB chunks to verify streaming reassembly!
    session.transport_mut().push_fragmented(&handshake, 13);

    let mut all_events = Vec::new();
    for _ in 0..64 {
        let evs = session.poll_once().unwrap();
        all_events.extend(evs);
        if session.transport_ref().in_chunks.is_empty() {
            break;
        }
    }
    assert!(all_events.is_empty());

    // Verify exact host outbound sequence:
    // [0] initial PING
    // [1] echoed PING
    // [2] rply(go!, corr=100, 24B)
    // [3] ASYN/hpd1
    // [4] rply(cwpa, corr=101, dev_audio_clk + 1000)
    // [5] ASYN/hpd1
    // [6] ASYN/hpa1(dev_audio_clk)
    // [7] rply(clok, corr=102, dev_main_clk + 0x10000)
    // [8] rply(afmt, corr=103, dict{"Error":0})
    // [9] ASYN/need(dev_video_clk)
    // [10] rply(cvrp, corr=104, dev_video_clk + 0x1000AF)
    let outs = &session.transport_ref().out_packets;
    assert_eq!(outs.len(), 11, "unexpected outbound packet count");
    assert_eq!(outs[1], PING_PACKET_BYTES);

    // Check go! reply (24B)
    assert_eq!(outs[2].len(), 24);
    assert_eq!(u32::from_le_bytes(outs[2][4..8].try_into().unwrap()), fourcc::RPLY);
    assert_eq!(u64::from_le_bytes(outs[2][8..16].try_into().unwrap()), 100);

    // Check cwpa exact 4-packet burst (hpd1, rply, hpd1, hpa1)
    assert!(matches!(
        decode_packet(&outs[3]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::HPD1 && a.clock_ref == 1
    ));
    assert_eq!(outs[4].len(), 28);
    assert_eq!(
        u64::from_le_bytes(outs[4][20..28].try_into().unwrap()),
        dev_audio_clk + 1000
    );
    assert!(matches!(
        decode_packet(&outs[5]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::HPD1
    ));
    assert!(matches!(
        decode_packet(&outs[6]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::HPA1 && a.clock_ref == dev_audio_clk
    ));

    // Check clok reply
    assert_eq!(
        u64::from_le_bytes(outs[7][20..28].try_into().unwrap()),
        dev_main_clk + 0x1_0000
    );

    // Check afmt reply dict {"Error": 0}
    let (afmt_dict, rest) = CmDict::decode(&outs[8][20..]).unwrap();
    assert!(rest.is_empty());
    assert_eq!(
        afmt_dict.get_str("Error"),
        Some(&DictValue::Number(CmNumber::I32(0)))
    );

    // Check cvrp initial need + reply
    assert!(matches!(
        decode_packet(&outs[9]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::NEED && a.clock_ref == dev_video_clk
    ));
    assert_eq!(
        u64::from_le_bytes(outs[10][20..28].try_into().unwrap()),
        dev_video_clk + 0x10_00AF
    );

    // 3. Device streams a landscape 90° H.264 IDR frame via ASYN/feed + 48 kHz stereo PCM via ASYN/eat!
    let sps = vec![0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9];
    let pps = vec![0x68, 0xEB, 0xE3, 0xCB];
    let avcc_cfg = build_avcc_record(&sps, &pps);

    let idr_nalu = [0x65u8, 0x88, 0x84, 0x21, 0x00, 0xFF];
    let mut sdat_video = Vec::new();
    sdat_video.extend_from_slice(&(idr_nalu.len() as u32).to_be_bytes());
    sdat_video.extend_from_slice(&idr_nalu);

    let mut satt = CmDict::new();
    satt.push_idx(1, DictValue::Number(CmNumber::I32(7))); // 270 deg

    let video_sbuf = SampleBuffer {
        output_presentation_ts: CmTime::valid_nanos(1_250_000_000),
        num_samples: 1,
        format_desc: Some(FormatDescription::Video(VideoFormatDescription {
            width: 1179,
            height: 2556,
            codec: fourcc::AVC1,
            sps_list: vec![sps.clone()],
            pps_list: vec![pps.clone()],
            avcc_raw: avcc_cfg,
            nal_length_size: 4,
        })),
        sample_data: sdat_video,
        sample_sizes: Vec::new(),
        sample_timings: Vec::new(),
        attachments: Some(satt),
        rotation: Some(ScreenRotation::Deg270),
    };
    let mut video_sbuf_raw = Vec::new();
    video_sbuf.encode(&mut video_sbuf_raw);

    let pcm_samples = vec![0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    let audio_sbuf = SampleBuffer {
        output_presentation_ts: CmTime::valid_nanos(1_260_000_000),
        num_samples: 2,
        format_desc: Some(FormatDescription::Audio(AudioFormatDescription {
            asbd: AudioStreamBasicDescription::default_lpcm_48k(),
        })),
        sample_data: pcm_samples.clone(),
        sample_sizes: Vec::new(),
        sample_timings: Vec::new(),
        attachments: None,
        rotation: None,
    };
    let mut audio_sbuf_raw = Vec::new();
    audio_sbuf.encode(&mut audio_sbuf_raw);

    session
        .transport_mut()
        .push_device_bytes(make_asyn_packet(dev_video_clk, fourcc::FEED, &video_sbuf_raw));
    session
        .transport_mut()
        .push_device_bytes(make_asyn_packet(dev_audio_clk, fourcc::EAT, &audio_sbuf_raw));

    let ev1 = session.poll_once().unwrap();
    let ev2 = session.poll_once().unwrap();

    // Feed must emit VideoFormatChanged + VideoFrame (Annex-B with SPS+PPS+IDR + 270°)
    assert_eq!(ev1.len(), 2);
    assert!(matches!(
        &ev1[0],
        CmioEvent::VideoFormatChanged { width: 1179, height: 2556, codec: fourcc::AVC1, .. }
    ));
    match &ev1[1] {
        CmioEvent::VideoFrame {
            annex_b,
            pts_us,
            is_keyframe,
            rotation,
        } => {
            assert_eq!(*pts_us, 1_250_000);
            assert!(*is_keyframe);
            assert_eq!(*rotation, Some(ScreenRotation::Deg270));
            assert_eq!(&annex_b[0..4], &[0, 0, 0, 1]);
            assert_eq!(&annex_b[4..4 + sps.len()], &sps[..]);
        }
        other => panic!("expected VideoFrame, got {other:?}"),
    }

    // Host must have immediately replied with ASYN/need after `feed`!
    assert!(matches!(
        decode_packet(session.transport_ref().out_packets.last().unwrap()).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::NEED && a.clock_ref == dev_video_clk
    ));

    // Audio `eat!` must emit AudioPcm @ 48 kHz 2ch
    assert_eq!(ev2.len(), 1);
    assert_eq!(
        ev2[0],
        CmioEvent::AudioPcm {
            pcm_bytes: pcm_samples,
            pts_us: 1_260_000,
            sample_rate: 48_000,
            channels: 2,
        }
    );

    // 4. Clock queries (`time` + `skew`) and device `stop`
    session
        .transport_mut()
        .push_device_bytes(make_sync_packet(dev_audio_clk + 1000, fourcc::TIME, 200, &[]));
    session
        .transport_mut()
        .push_device_bytes(make_sync_packet(dev_audio_clk + 1000, fourcc::SKEW, 201, &[]));
    session
        .transport_mut()
        .push_device_bytes(make_sync_packet(0, fourcc::STOP, 202, &[]));

    assert!(session.poll_once().unwrap().is_empty());
    let time_reply = session.transport_ref().out_packets.last().unwrap();
    assert_eq!(time_reply.len(), 44);
    let cm_time = CmTime::from_le_bytes(&time_reply[20..44]).unwrap();
    assert!(cm_time.is_valid());
    assert_eq!(cm_time.timescale, 1_000_000_000);

    assert!(session.poll_once().unwrap().is_empty());
    let skew_reply = session.transport_ref().out_packets.last().unwrap();
    assert_eq!(skew_reply.len(), 28);
    assert_eq!(
        f64::from_le_bytes(skew_reply[20..28].try_into().unwrap()),
        48_000.0
    );

    let stop_evs = session.poll_once().unwrap();
    assert_eq!(stop_evs, vec![CmioEvent::DeviceStopped]);
    assert_eq!(session.video_frame_count(), 1);
    assert_eq!(session.audio_frame_count(), 1);
}

#[test]
fn host_graceful_stop_sends_hpa0_and_double_hpd0() {
    let mock = MockUsbTransport::new();
    let mut session = CmioSession::new(mock, CmioConfig::default());

    // Register audio clock via cwpa (header clock_ref=1, body[0..8]=device_audio_clock_ref)
    session
        .transport_mut()
        .push_device_bytes(make_sync_packet(1, fourcc::CWPA, 1, &0xABCDu64.to_le_bytes()));
    session.poll_once().unwrap();

    let before = session.transport_ref().out_packets.len();
    session.stop().unwrap();
    let sent = &session.transport_ref().out_packets[before..];

    assert_eq!(sent.len(), 3);
    assert!(matches!(
        decode_packet(&sent[0]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::HPA0 && a.clock_ref == 0xABCD
    ));
    assert!(matches!(
        decode_packet(&sent[1]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::HPD0 && a.clock_ref == 1
    ));
    assert!(matches!(
        decode_packet(&sent[2]).unwrap(),
        CmioPacket::Asyn(a) if a.sub_magic == fourcc::HPD0 && a.clock_ref == 1
    ));
}
