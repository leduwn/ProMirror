pub mod control;
pub mod protocol;
pub mod ring;
pub mod sps;
pub mod vcam_shm;

#[cfg(test)]
mod tests {
    use super::protocol::*;
    use super::ring::*;
    use super::sps::*;

    #[test]
    fn shm_ring_roundtrip_10k_packets_with_wraparound() {
        let pid = std::process::id();
        let shm = format!("Local\\ProMirror_TestRing_{pid}");
        let evt = format!("Local\\ProMirror_TestEvt_{pid}");

        // Small capacity (64 KiB) to force dozens of wrap-arounds over 10,000 packets.
        let producer = ShmRingProducer::create(&shm, &evt, MAGIC_VIDEO_RING, 64 * 1024).unwrap();
        let consumer = ShmRingConsumer::open(&shm, &evt, MAGIC_VIDEO_RING).unwrap();

        let mut out = Vec::new();
        let mut latencies_ms = Vec::with_capacity(10_000);

        for i in 0u32..10_000 {
            let payload_len = ((i as usize * 37) % 1400) + 16;
            let payload: Vec<u8> = (0..payload_len).map(|b| ((i as usize + b) & 0xFF) as u8).collect();
            let hdr = PacketHeader {
                kind: KIND_H264_AU,
                flags: if i % 60 == 0 { PKT_FLAG_KEYFRAME } else { 0 },
                payload_len: payload_len as u32,
                width_or_rate: 2560,
                height_or_ch: 1184,
                _reserved: 0,
                pts_us: (i as i64) * 16_667,
                capture_qpc: qpc_now(),
            };
            let written = if i % 3 == 0 {
                let (prefix, body) = payload.split_at(7);
                producer.try_push_prefixed(hdr, prefix, body)
            } else {
                producer.try_push(hdr, &payload)
            };
            assert!(written.unwrap());
            let got = consumer.try_pop(&mut out).expect("packet must be readable");
            let now = qpc_now();
            latencies_ms.push(qpc_delta_ms(got.capture_qpc, now));

            assert_eq!(got.kind, KIND_H264_AU);
            assert_eq!(got.pts_us, hdr.pts_us);
            assert_eq!(got.width_or_rate, 2560);
            assert_eq!(got.height_or_ch, 1184);
            assert_eq!(out, payload);
        }

        assert_eq!(producer.dropped_packets(), 0);
        latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = latencies_ms[latencies_ms.len() / 2];
        assert!(median < 0.5, "median IPC latency too high: {median} ms");
    }

    #[test]
    fn parse_real_iphone13pro_avcc_extradata() {
        // Real 37-byte avcC captured from iPhone14,2 (iPhone 13 Pro) via AirPlay bridge on 2026-12-18
        let avcc: &[u8] = &[
            0x01, 0x64, 0x00, 0x28, 0xff, 0xe1, 0x00, 0x12,
            0x27, 0x64, 0x00, 0x28, 0xac, 0x13, 0x14, 0x50,
            0x29, 0x02, 0xc7, 0x96, 0x59, 0xb8, 0x08, 0x68,
            0x08, 0x10, 0x01, 0x00, 0x04, 0x28, 0xee, 0x3c,
            0xb0, 0x02, 0x00, 0x00, 0x00,
        ];
        let (annexb, sps) = avcc_extradata_to_annexb(avcc).expect("avcC must parse");
        assert!(is_annexb(&annexb));
        let info = sps.expect("SPS inside avcC must parse");
        assert_eq!(info.width, 648);
        assert_eq!(info.height, 1400);
    }

    #[test]
    fn parse_real_1080p_sps() {
        // Standard High Profile 1920x1080 (cropped from 1920x1088) SPS NALU
        let sps_annexb: &[u8] = &[
            0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9, 0x40, 0x78,
            0x02, 0x27, 0xE5, 0xC0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00,
            0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6, 0x58,
        ];
        let info = find_sps_in_annexb(sps_annexb).expect("SPS should parse");
        assert_eq!(info.width, 1920);
        assert_eq!(info.height, 1080);
    }

    #[test]
    fn vcam_shm_file_backed_triple_buffer_seqlock() {
        use super::vcam_shm::*;
        let pid = std::process::id();
        let tmp_path = std::env::temp_dir().join(format!("promirror_vcam_test_{pid}.shm"));

        let mut writer = VcamShmWriter::create_file_backed(&tmp_path).expect("writer create");
        let reader = VcamShmReader::open_file_backed(&tmp_path).expect("reader open");
        assert_eq!(writer.mode(), VcamTransportMode::FileBacked);
        assert_eq!(reader.mode(), VcamTransportMode::FileBacked);
        assert!(reader.is_producer_alive(5000.0));

        let mut out = Vec::new();
        for f in 1u64..=30 {
            let payload = vec![(f & 0xFF) as u8; 1920 * 1080 * 3 / 2];
            assert!(writer.publish_frame(
                1920,
                1080,
                1920,
                VCAM_FMT_NV12,
                true,
                (f as i64) * 83_333,
                &payload
            ));
            let meta = reader.read_latest_frame(&mut out).expect("must read frame");
            assert_eq!(meta.frame_id, f);
            assert_eq!(meta.width, 1920);
            assert_eq!(meta.height, 1080);
            assert_eq!(meta.format, VCAM_FMT_NV12);
            assert!(meta.full_range);
            assert_eq!(out.len(), payload.len());
            assert_eq!(out[0], (f & 0xFF) as u8);
            assert_eq!(out[out.len() - 1], (f & 0xFF) as u8);
        }

        drop(reader);
        drop(writer);
        let _ = std::fs::remove_file(&tmp_path);
    }
}
