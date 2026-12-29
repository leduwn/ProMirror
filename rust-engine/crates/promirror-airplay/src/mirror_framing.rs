//! AirPlay Mirroring 128-byte TCP stream demuxer and AVCC/avcC -> Annex-B H.264 converter.

pub const MIRROR_HEADER_SIZE: usize = 128;
pub const MAX_MIRROR_PAYLOAD_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorPayloadType {
    VideoAvcc,       // 0
    CodecConfigAvcc, // 1 (AVCDecoderConfigurationRecord: SPS + PPS)
    Heartbeat,       // 2
    StreamingReport, // 5
    Unknown(u16),
}

impl From<u16> for MirrorPayloadType {
    fn from(v: u16) -> Self {
        match v {
            0 | 0x1000 => Self::VideoAvcc,
            1 => Self::CodecConfigAvcc,
            2 => Self::Heartbeat,
            5 => Self::StreamingReport,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MirrorPacketHeader {
    pub payload_size: u32,
    pub payload_type: MirrorPayloadType,
    pub flags: u16,
    pub ntp_timestamp: u64,
    pub width_source: f32,
    pub height_source: f32,
    pub width_display: f32,
    pub height_display: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MirrorPacket {
    pub header: MirrorPacketHeader,
    pub payload: Vec<u8>,
}

/// Zero-copy borrowed packet slice from [`MirrorStreamDemuxer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MirrorPacketRef<'a> {
    pub header: MirrorPacketHeader,
    pub payload: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FramingError {
    PayloadTooLarge(u32),
    InvalidAvccConfig,
    InvalidAvccNaluLength,
}

impl MirrorPacketHeader {
    pub fn parse(hdr: &[u8; MIRROR_HEADER_SIZE]) -> Result<Self, FramingError> {
        let payload_size = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        if payload_size as usize > MAX_MIRROR_PAYLOAD_SIZE {
            return Err(FramingError::PayloadTooLarge(payload_size));
        }
        let payload_type = u16::from_le_bytes([hdr[4], hdr[5]]).into();
        let flags = u16::from_le_bytes([hdr[6], hdr[7]]);
        let ntp_timestamp = u64::from_le_bytes([
            hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13], hdr[14], hdr[15],
        ]);
        // AirPlay Mirroring carries source width/height floats at offsets 16..24 and display at 40..48
        let width_source = f32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
        let height_source = f32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
        let width_display = f32::from_le_bytes([hdr[40], hdr[41], hdr[42], hdr[43]]);
        let height_display = f32::from_le_bytes([hdr[44], hdr[45], hdr[46], hdr[47]]);

        Ok(Self {
            payload_size,
            payload_type,
            flags,
            ntp_timestamp,
            width_source,
            height_source,
            width_display,
            height_display,
        })
    }
}

/// Incremental zero-copy cursor TCP stream demuxer for 128-byte AirPlay Mirroring packets.
#[derive(Default)]
pub struct MirrorStreamDemuxer {
    buf: Vec<u8>,
    read_pos: usize,
}

impl MirrorStreamDemuxer {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(512 * 1024),
            read_pos: 0,
        }
    }

    pub fn push_bytes(&mut self, data: &[u8]) {
        if self.read_pos > 0 && self.read_pos == self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
        } else if self.read_pos > 256 * 1024 {
            self.buf.drain(..self.read_pos);
            self.read_pos = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// Zero-copy borrow of the next complete packet payload (allows in-place AES decryption).
    pub fn next_packet_mut(&mut self) -> Result<Option<(MirrorPacketHeader, &mut [u8])>, FramingError> {
        let avail = self.buf.len() - self.read_pos;
        if avail < MIRROR_HEADER_SIZE {
            return Ok(None);
        }
        let start = self.read_pos;
        let mut hdr_arr = [0u8; MIRROR_HEADER_SIZE];
        hdr_arr.copy_from_slice(&self.buf[start..start + MIRROR_HEADER_SIZE]);
        let header = MirrorPacketHeader::parse(&hdr_arr)?;
        let total = MIRROR_HEADER_SIZE + (header.payload_size as usize);
        if avail < total {
            return Ok(None);
        }
        self.read_pos = start + total;
        Ok(Some((header, &mut self.buf[start + MIRROR_HEADER_SIZE..start + total])))
    }

    pub fn compact_if_empty(&mut self) {
        if self.read_pos == self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
        }
    }

    pub fn next_packet(&mut self) -> Result<Option<MirrorPacket>, FramingError> {
        let out = self
            .next_packet_mut()?
            .map(|(header, payload)| MirrorPacket {
                header,
                payload: payload.to_vec(),
            });
        self.compact_if_empty();
        Ok(out)
    }
}

/// Converts an ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`payload_type == 1`)
/// into an Annex-B byte stream (`00 00 00 01 [SPS] 00 00 00 01 [PPS]`) ready for D3D11VA.
/// Returns `(annex_b_bytes, nalu_length_size)`.
pub fn avcc_config_to_annex_b(cfg: &[u8]) -> Result<(Vec<u8>, usize), FramingError> {
    if cfg.len() < 7 || cfg[0] != 1 {
        return Err(FramingError::InvalidAvccConfig);
    }
    let length_size = ((cfg[4] & 0x03) as usize) + 1;
    let num_sps = (cfg[5] & 0x1F) as usize;
    let mut pos = 6usize;
    let mut out = Vec::with_capacity(cfg.len() + 16);

    for _ in 0..num_sps {
        if pos + 2 > cfg.len() {
            return Err(FramingError::InvalidAvccConfig);
        }
        let len = u16::from_be_bytes([cfg[pos], cfg[pos + 1]]) as usize;
        pos += 2;
        if len == 0 || pos + len > cfg.len() {
            return Err(FramingError::InvalidAvccConfig);
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&cfg[pos..pos + len]);
        pos += len;
    }

    if pos >= cfg.len() {
        return Err(FramingError::InvalidAvccConfig);
    }
    let num_pps = cfg[pos] as usize;
    pos += 1;
    for _ in 0..num_pps {
        if pos + 2 > cfg.len() {
            return Err(FramingError::InvalidAvccConfig);
        }
        let len = u16::from_be_bytes([cfg[pos], cfg[pos + 1]]) as usize;
        pos += 2;
        if len == 0 || pos + len > cfg.len() {
            return Err(FramingError::InvalidAvccConfig);
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&cfg[pos..pos + len]);
        pos += len;
    }

    Ok((out, length_size))
}

/// Converts length-prefixed AVCC H.264 NAL units (`payload_type == 0`) to Annex-B (`00 00 00 01`).
pub fn avcc_nalus_to_annex_b(payload: &[u8], length_size: usize, out: &mut Vec<u8>) -> Result<(), FramingError> {
    if !(1..=4).contains(&length_size) {
        return Err(FramingError::InvalidAvccNaluLength);
    }
    out.clear();
    let mut pos = 0usize;
    while pos < payload.len() {
        if pos + length_size > payload.len() {
            return Err(FramingError::InvalidAvccNaluLength);
        }
        let mut nalu_len = 0usize;
        for &b in &payload[pos..pos + length_size] {
            nalu_len = (nalu_len << 8) | (b as usize);
        }
        pos += length_size;
        if nalu_len == 0 || pos + nalu_len > payload.len() {
            return Err(FramingError::InvalidAvccNaluLength);
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&payload[pos..pos + nalu_len]);
        pos += nalu_len;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demuxes_fragmented_128_byte_mirror_packets() {
        let mut pkt = vec![0u8; MIRROR_HEADER_SIZE];
        let payload = b"hello_video";
        pkt[0..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        pkt[4..6].copy_from_slice(&0u16.to_le_bytes()); // VideoAvcc
        pkt[8..16].copy_from_slice(&424242u64.to_le_bytes());
        pkt[16..20].copy_from_slice(&1920.0f32.to_le_bytes());
        pkt[20..24].copy_from_slice(&888.0f32.to_le_bytes());
        pkt.extend_from_slice(payload);

        let mut demux = MirrorStreamDemuxer::new();
        demux.push_bytes(&pkt[..60]);
        assert!(demux.next_packet().unwrap().is_none());
        demux.push_bytes(&pkt[60..132]);
        assert!(demux.next_packet().unwrap().is_none());
        demux.push_bytes(&pkt[132..]);

        let out = demux.next_packet().unwrap().unwrap();
        assert_eq!(out.header.payload_type, MirrorPayloadType::VideoAvcc);
        assert_eq!(out.header.ntp_timestamp, 424242);
        assert_eq!(out.header.width_source, 1920.0);
        assert_eq!(out.header.height_source, 888.0);
        assert_eq!(out.payload, payload);
        assert!(demux.next_packet().unwrap().is_none());
    }

    #[test]
    fn converts_avcc_config_and_nalus_to_annex_b() {
        // Minimal valid avcC: version=1, profile=64, compat=0, level=31, lenSizeMinusOne=3 (4B)
        let sps = [0x67, 0x64, 0x00, 0x1F];
        let pps = [0x68, 0xEE, 0x3C, 0x80];
        let mut avcc = vec![1, 0x64, 0x00, 0x1F, 0xFF, 0xE1];
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sps);
        avcc.push(1);
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&pps);

        let (annex_cfg, len_sz) = avcc_config_to_annex_b(&avcc).unwrap();
        assert_eq!(len_sz, 4);
        assert_eq!(
            annex_cfg,
            vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]
        );

        let idr = [0x65, 0x88, 0x84, 0x21, 0xA0];
        let mut avcc_frame = Vec::new();
        avcc_frame.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        avcc_frame.extend_from_slice(&idr);

        let mut annex_frame = Vec::new();
        avcc_nalus_to_annex_b(&avcc_frame, len_sz, &mut annex_frame).unwrap();
        assert_eq!(annex_frame, vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xA0]);
    }
}
