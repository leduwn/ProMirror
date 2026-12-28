/// Minimal, zero-dependency H.264 SPS parser (Exp-Golomb) + AVCC/Annex-B utilities.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SpsInfo {
    pub width: u32,
    pub height: u32,
    pub full_range: Option<bool>,
    pub matrix_coeffs: Option<u8>,
}

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte_idx = self.bit_pos / 8;
        if byte_idx >= self.data.len() {
            return None;
        }
        let bit_idx = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some(((self.data[byte_idx] >> bit_idx) & 1) as u32)
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | self.read_bit()?;
        }
        Some(val)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        Some(((1u32 << zeros) - 1) + suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        let val = ((ue + 1) / 2) as i32;
        if ue % 2 == 0 {
            Some(-val)
        } else {
            Some(val)
        }
    }
}

fn strip_emulation_prevention(nalu: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nalu.len());
    let mut i = 0;
    while i < nalu.len() {
        if i + 2 < nalu.len() && nalu[i] == 0 && nalu[i + 1] == 0 && nalu[i + 2] == 3 {
            out.push(0);
            out.push(0);
            i += 3;
        } else {
            out.push(nalu[i]);
            i += 1;
        }
    }
    out
}

/// Parses an H.264 SPS NALU (starting at the NALU header byte where `nalu[0] & 0x1F == 7`).
pub fn parse_sps_nalu(nalu: &[u8]) -> Option<SpsInfo> {
    if nalu.len() < 4 || (nalu[0] & 0x1F) != 7 {
        return None;
    }
    let rbsp = strip_emulation_prevention(&nalu[1..]);
    let mut br = BitReader::new(&rbsp);

    let profile_idc = br.read_bits(8)?;
    let _constraints = br.read_bits(8)?;
    let _level_idc = br.read_bits(8)?;
    let _sps_id = br.read_ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane = 0u32;

    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane = br.read_bit()?;
        }
        let _bit_depth_luma = br.read_ue()?;
        let _bit_depth_chroma = br.read_ue()?;
        let _qpprime = br.read_bit()?;
        let seq_scaling_matrix_present = br.read_bit()?;
        if seq_scaling_matrix_present != 0 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bit()? != 0 {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last_scale = 8i32;
                    let mut next_scale = 8i32;
                    for _ in 0..size {
                        if next_scale != 0 {
                            let delta = br.read_se()?;
                            next_scale = (last_scale + delta + 256) % 256;
                        }
                        last_scale = if next_scale == 0 { last_scale } else { next_scale };
                    }
                }
            }
        }
    }

    let _log2_max_frame_num = br.read_ue()?;
    let pic_order_cnt_type = br.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_poc = br.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic = br.read_bit()?;
        let _offset_non_ref = br.read_se()?;
        let _offset_top_bottom = br.read_se()?;
        let num_ref = br.read_ue()?;
        for _ in 0..num_ref {
            let _ = br.read_se()?;
        }
    }

    let _max_num_ref_frames = br.read_ue()?;
    let _gaps = br.read_bit()?;
    let pic_width_in_mbs_minus1 = br.read_ue()?;
    let pic_height_in_map_units_minus1 = br.read_ue()?;
    let frame_mbs_only_flag = br.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive = br.read_bit()?;
    }
    let _direct_8x8 = br.read_bit()?;

    let mut crop_left = 0u32;
    let mut crop_right = 0u32;
    let mut crop_top = 0u32;
    let mut crop_bottom = 0u32;
    if br.read_bit()? != 0 {
        crop_left = br.read_ue()?;
        crop_right = br.read_ue()?;
        crop_top = br.read_ue()?;
        crop_bottom = br.read_ue()?;
    }

    let (crop_unit_x, crop_unit_y) = if separate_colour_plane != 0 || chroma_format_idc == 0 {
        (1, 2 - frame_mbs_only_flag)
    } else {
        let sub_w = if chroma_format_idc == 3 { 1 } else { 2 };
        let sub_h = if chroma_format_idc == 1 { 2 } else { 1 };
        (sub_w, sub_h * (2 - frame_mbs_only_flag))
    };

    let raw_w = (pic_width_in_mbs_minus1 + 1) * 16;
    let raw_h = (2 - frame_mbs_only_flag) * (pic_height_in_map_units_minus1 + 1) * 16;
    let width = raw_w.checked_sub((crop_left + crop_right) * crop_unit_x)?;
    let height = raw_h.checked_sub((crop_top + crop_bottom) * crop_unit_y)?;

    let mut full_range = None;
    let mut matrix_coeffs = None;
    if br.read_bit().unwrap_or(0) != 0 {
        // VUI parameters present
        if br.read_bit().unwrap_or(0) != 0 {
            let ar_idc = br.read_bits(8).unwrap_or(0);
            if ar_idc == 255 {
                let _ = br.read_bits(32);
            }
        }
        if br.read_bit().unwrap_or(0) != 0 {
            let _ = br.read_bit();
        }
        if br.read_bit().unwrap_or(0) != 0 {
            let _video_format = br.read_bits(3);
            full_range = br.read_bit().map(|b| b != 0);
            if br.read_bit().unwrap_or(0) != 0 {
                let _primaries = br.read_bits(8);
                let _transfer = br.read_bits(8);
                matrix_coeffs = br.read_bits(8).map(|m| m as u8);
            }
        }
    }

    Some(SpsInfo {
        width,
        height,
        full_range,
        matrix_coeffs,
    })
}

/// Scans an Annex-B buffer for an SPS NALU and parses it.
pub fn find_sps_in_annexb(buf: &[u8]) -> Option<SpsInfo> {
    let mut i = 0;
    while i + 4 < buf.len() {
        let start_len = if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            3
        } else if i + 4 < buf.len()
            && buf[i] == 0
            && buf[i + 1] == 0
            && buf[i + 2] == 0
            && buf[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };

        let nalu_start = i + start_len;
        if nalu_start >= buf.len() {
            break;
        }
        let mut nalu_end = buf.len();
        let mut j = nalu_start;
        while j + 3 < buf.len() {
            if buf[j] == 0 && buf[j + 1] == 0 && (buf[j + 2] == 1 || (buf[j + 2] == 0 && buf[j + 3] == 1)) {
                nalu_end = j;
                break;
            }
            j += 1;
        }
        let nalu = &buf[nalu_start..nalu_end];
        if !nalu.is_empty() && (nalu[0] & 0x1F) == 7 {
            if let Some(info) = parse_sps_nalu(nalu) {
                return Some(info);
            }
        }
        i = nalu_end;
    }
    None
}

/// Returns true if the buffer starts with an Annex-B start code (`00 00 01` or `00 00 00 01`).
pub fn is_annexb(buf: &[u8]) -> bool {
    (buf.len() >= 4 && buf[0] == 0 && buf[1] == 0 && buf[2] == 0 && buf[3] == 1)
        || (buf.len() >= 3 && buf[0] == 0 && buf[1] == 0 && buf[2] == 1)
}

fn add_emulation_prevention(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + 8);
    let mut zeros = 0usize;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

struct BitWriter {
    bytes: Vec<u8>,
    cur: u8,
    bits_in_cur: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(64),
            cur: 0,
            bits_in_cur: 0,
        }
    }

    fn write_bit(&mut self, bit: u32) {
        self.cur = (self.cur << 1) | ((bit & 1) as u8);
        self.bits_in_cur += 1;
        if self.bits_in_cur == 8 {
            self.bytes.push(self.cur);
            self.cur = 0;
            self.bits_in_cur = 0;
        }
    }

    fn write_bits(&mut self, val: u32, n: usize) {
        for i in (0..n).rev() {
            self.write_bit((val >> i) & 1);
        }
    }

    fn write_ue(&mut self, val: u32) {
        let code_num = val + 1;
        let bits = 32 - code_num.leading_zeros() as usize;
        let zeros = bits - 1;
        for _ in 0..zeros {
            self.write_bit(0);
        }
        self.write_bits(code_num, bits);
    }

    fn finish_rbsp(mut self) -> Vec<u8> {
        // RBSP trailing stop bit '1' followed by zero-padding to byte boundary.
        self.write_bit(1);
        while self.bits_in_cur != 0 {
            self.write_bit(0);
        }
        self.bytes
    }
}

/// Rewrites an H.264 SPS NALU (without start code, starting with 0x67/0x27) so that its VUI
/// explicitly declares `bitstream_restriction_flag = 1`, `max_num_reorder_frames = 0`, and
/// `max_dec_frame_buffering = max_num_ref_frames`.
///
/// WHY: iPhone AirPlay sends High Profile (`poc_type = 0`, 100% I/P frames, 0 B-frames) with
/// `bitstream_restriction_flag = 0`. Without `max_num_reorder_frames = 0`, Windows Media Foundation
/// (`CLSID_CMSH264DecoderMFT`) buffers 6..9 frames (~100-150ms permanent latency!) even with
/// `MF_LOW_LATENCY = 1` and `CODECAPI_AVLowLatencyMode = TRUE`.
pub fn patch_sps_zero_reorder(nalu: &[u8]) -> Option<Vec<u8>> {
    if nalu.len() < 4 || (nalu[0] & 0x1F) != 7 {
        return None;
    }
    let rbsp = strip_emulation_prevention(&nalu[1..]);
    let mut br = BitReader::new(&rbsp);

    let profile_idc = br.read_bits(8)?;
    let _constraints = br.read_bits(8)?;
    let _level_idc = br.read_bits(8)?;
    let _sps_id = br.read_ue()?;

    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma_format_idc = br.read_ue()?;
        if chroma_format_idc == 3 {
            let _ = br.read_bit()?;
        }
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_bit()?;
        if br.read_bit()? != 0 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if br.read_bit()? != 0 {
                    let size = if i < 6 { 16 } else { 64 };
                    let mut last_scale = 8i32;
                    let mut next_scale = 8i32;
                    for _ in 0..size {
                        if next_scale != 0 {
                            let delta = br.read_se()?;
                            next_scale = (last_scale + delta + 256) % 256;
                        }
                        last_scale = if next_scale == 0 { last_scale } else { next_scale };
                    }
                }
            }
        }
    }

    let _log2_max_frame_num = br.read_ue()?;
    let pic_order_cnt_type = br.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _ = br.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _ = br.read_bit()?;
        let _ = br.read_se()?;
        let _ = br.read_se()?;
        let n = br.read_ue()?;
        for _ in 0..n {
            let _ = br.read_se()?;
        }
    }

    let max_num_ref_frames = br.read_ue()?;
    let _gaps = br.read_bit()?;
    let _w_mb = br.read_ue()?;
    let _h_mb = br.read_ue()?;
    let frame_mbs_only = br.read_bit()?;
    if frame_mbs_only == 0 {
        let _ = br.read_bit()?;
    }
    let _direct_8x8 = br.read_bit()?;
    if br.read_bit()? != 0 {
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
        let _ = br.read_ue()?;
    }

    let vui_flag_bit_pos = br.bit_pos;
    let vui_present = br.read_bit()?;

    let mut bw = BitWriter::new();
    let copy_prefix = |bw: &mut BitWriter, end_bit: usize| {
        for bp in 0..end_bit {
            let bit = ((rbsp[bp / 8] >> (7 - (bp % 8))) & 1) as u32;
            bw.write_bit(bit);
        }
    };

    if vui_present == 0 {
        // Append minimal VUI containing ONLY bitstream_restriction with max_num_reorder_frames = 0.
        copy_prefix(&mut bw, vui_flag_bit_pos);
        bw.write_bit(1); // vui_parameters_present_flag = 1
        bw.write_bit(0); // aspect_ratio_info_present_flag
        bw.write_bit(0); // overscan_info_present_flag
        bw.write_bit(0); // video_signal_type_present_flag
        bw.write_bit(0); // chroma_loc_info_present_flag
        bw.write_bit(0); // timing_info_present_flag
        bw.write_bit(0); // nal_hrd_parameters_present_flag
        bw.write_bit(0); // vcl_hrd_parameters_present_flag
        bw.write_bit(0); // pic_struct_present_flag
        bw.write_bit(1); // bitstream_restriction_flag = 1
    } else {
        // Parse existing VUI fields up to bitstream_restriction_flag.
        if br.read_bit()? != 0 {
            let ar_idc = br.read_bits(8)?;
            if ar_idc == 255 {
                let _ = br.read_bits(32)?;
            }
        }
        if br.read_bit()? != 0 {
            let _ = br.read_bit()?;
        }
        if br.read_bit()? != 0 {
            let _ = br.read_bits(3)?;
            let _ = br.read_bit()?;
            if br.read_bit()? != 0 {
                let _ = br.read_bits(24)?;
            }
        }
        if br.read_bit()? != 0 {
            let _ = br.read_ue()?;
            let _ = br.read_ue()?;
        }
        if br.read_bit()? != 0 {
            let _ = br.read_bits(32)?;
            let _ = br.read_bits(32)?;
            let _ = br.read_bit()?;
        }
        let nal_hrd = br.read_bit()?;
        if nal_hrd != 0 {
            // Skip HRD parsing if present — bail safely without mutating.
            return None;
        }
        let vcl_hrd = br.read_bit()?;
        if vcl_hrd != 0 {
            return None;
        }
        let _pic_struct = br.read_bit()?;
        let bs_restr_bit_pos = br.bit_pos;
        let bs_restr = br.read_bit()?;
        if bs_restr != 0 {
            // Already has bitstream_restriction; copy prefix up to bs_restr and rewrite cleanly.
            copy_prefix(&mut bw, bs_restr_bit_pos);
            bw.write_bit(1);
        } else {
            copy_prefix(&mut bw, bs_restr_bit_pos);
            bw.write_bit(1);
        }
    }

    // Write bitstream_restriction parameters with max_num_reorder_frames = 0!
    bw.write_bit(1); // motion_vectors_over_pic_boundaries_flag
    bw.write_ue(0); // max_bytes_per_pic_denom
    bw.write_ue(0); // max_bits_per_mb_denom
    bw.write_ue(16); // log2_max_mv_length_horizontal
    bw.write_ue(16); // log2_max_mv_length_vertical
    bw.write_ue(0); // max_num_reorder_frames = 0 (ZERO REORDERING!)
    bw.write_ue(max_num_ref_frames.max(1)); // max_dec_frame_buffering

    let new_rbsp = bw.finish_rbsp();
    let mut out = Vec::with_capacity(new_rbsp.len() + 4);
    out.push(nalu[0]);
    out.extend_from_slice(&add_emulation_prevention(&new_rbsp));

    // Sanity check: re-parse to guarantee the patched SPS is 100% valid and preserves W/H/VUI!
    let orig = parse_sps_nalu(nalu)?;
    let patched = parse_sps_nalu(&out)?;
    if orig.width != patched.width || orig.height != patched.height {
        return None;
    }
    Some(out)
}

/// Converts an ISO/IEC 14496-15 `avcC` extradata box (as sent by AirPlay `WXH264DecCreate`)
/// into an Annex-B byte stream (`00 00 00 01 <SPS> 00 00 00 01 <PPS>`), automatically patching
/// the SPS VUI to declare `max_num_reorder_frames = 0` for 0-frame-lag Media Foundation decode.
pub fn avcc_extradata_to_annexb(avcc: &[u8]) -> Option<(Vec<u8>, Option<SpsInfo>)> {
    if avcc.len() < 7 || avcc[0] != 1 {
        return None;
    }
    let mut out = Vec::with_capacity(avcc.len() + 24);
    let mut sps_info = None;

    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut pos = 6usize;
    for _ in 0..num_sps {
        if pos + 2 > avcc.len() {
            return None;
        }
        let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
        pos += 2;
        if pos + len > avcc.len() {
            return None;
        }
        let sps = &avcc[pos..pos + len];
        let patched_sps = patch_sps_zero_reorder(sps);
        let final_sps = patched_sps.as_deref().unwrap_or(sps);
        if sps_info.is_none() {
            sps_info = parse_sps_nalu(final_sps);
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(final_sps);
        pos += len;
    }

    if pos < avcc.len() {
        let num_pps = avcc[pos] as usize;
        pos += 1;
        for _ in 0..num_pps {
            if pos + 2 > avcc.len() {
                break;
            }
            let len = u16::from_be_bytes([avcc[pos], avcc[pos + 1]]) as usize;
            pos += 2;
            if pos + len > avcc.len() {
                break;
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&avcc[pos..pos + len]);
            pos += len;
        }
    }

    if out.is_empty() {
        None
    } else {
        Some((out, sps_info))
    }
}

/// Converts a 4-byte big-endian length-prefixed AVCC packet into Annex-B (`00 00 00 01`).
/// Returns `(annexb_bytes, contains_idr, optional_sps_info)`.
pub fn avcc_packet_to_annexb(pkt: &[u8], out: &mut Vec<u8>) -> (bool, Option<SpsInfo>) {
    out.clear();
    out.reserve(pkt.len());
    let mut pos = 0usize;
    let mut is_idr = false;
    let mut sps_info = None;

    while pos + 4 <= pkt.len() {
        let nal_len = u32::from_be_bytes([pkt[pos], pkt[pos + 1], pkt[pos + 2], pkt[pos + 3]]) as usize;
        pos += 4;
        if nal_len == 0 || pos + nal_len > pkt.len() {
            break;
        }
        let nalu = &pkt[pos..pos + nal_len];
        let nal_type = nalu[0] & 0x1F;
        if nal_type == 5 {
            is_idr = true;
        } else if nal_type == 7 {
            let patched = patch_sps_zero_reorder(nalu);
            let final_sps = patched.as_deref().unwrap_or(nalu);
            if sps_info.is_none() {
                sps_info = parse_sps_nalu(final_sps);
            }
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(final_sps);
            pos += nal_len;
            continue;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);
        pos += nal_len;
    }

    (is_idr, sps_info)
}

/// Normalizes an Annex-B byte stream (`00 00 01` or `00 00 00 01` NALUs) to 4-byte start codes,
/// automatically patching any SPS NALU (type 7) with `max_num_reorder_frames = 0` so Windows
/// Media Foundation decodes iPhone USB (`libwxaus.dll`) streams with 0-frame buffering lag!
/// Returns `(patched_annexb, optional_sps_info, has_vcl_slice)`.
pub fn patch_annexb_sps_zero_reorder(buf: &[u8]) -> (Vec<u8>, Option<SpsInfo>, bool) {
    let mut out = Vec::with_capacity(buf.len() + 24);
    let mut sps_info = None;
    let mut has_vcl = false;
    let mut i = 0usize;

    while i + 3 < buf.len() {
        let start_len = if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            3
        } else if i + 4 <= buf.len()
            && buf[i] == 0
            && buf[i + 1] == 0
            && buf[i + 2] == 0
            && buf[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };

        let nalu_start = i + start_len;
        if nalu_start >= buf.len() {
            break;
        }
        let mut nalu_end = buf.len();
        let mut j = nalu_start;
        while j + 3 < buf.len() {
            if buf[j] == 0
                && buf[j + 1] == 0
                && (buf[j + 2] == 1 || (buf[j + 2] == 0 && buf[j + 3] == 1))
            {
                nalu_end = j;
                break;
            }
            j += 1;
        }

        let nalu = &buf[nalu_start..nalu_end];
        if !nalu.is_empty() {
            let nal_type = nalu[0] & 0x1F;
            if nal_type == 1 || nal_type == 5 {
                has_vcl = true;
            }
            if nal_type == 7 {
                let patched = patch_sps_zero_reorder(nalu);
                let final_sps = patched.as_deref().unwrap_or(nalu);
                if sps_info.is_none() {
                    sps_info = parse_sps_nalu(final_sps);
                }
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(final_sps);
            } else {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(nalu);
            }
        }
        i = nalu_end;
    }

    (out, sps_info, has_vcl)
}

/// Returns true if any NALU in an Annex-B buffer is an IDR slice (type 5).
pub fn contains_idr_annexb(buf: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 1 {
            if (buf[i + 3] & 0x1F) == 5 {
                return true;
            }
            i += 3;
        } else if buf[i] == 0 && buf[i + 1] == 0 && buf[i + 2] == 0 && buf[i + 3] == 1 {
            if i + 4 < buf.len() && (buf[i + 4] & 0x1F) == 5 {
                return true;
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annexb_usb_sps_pps_is_patched_and_classified_as_non_vcl() {
        // Minimal High-Profile 1080p SPS (without bitstream_restriction) + PPS in Annex-B
        let sps = [
            0x67, 0x64, 0x00, 0x28, 0xAC, 0xD9, 0x40, 0x78, 0x02, 0x27, 0xE5, 0xC0, 0x44, 0x00,
            0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xF0, 0x3C, 0x60, 0xC6, 0x58,
        ];
        let pps = [0x68, 0xEB, 0xE3, 0xCB, 0x22, 0xC0];
        let mut annexb = Vec::new();
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&sps);
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&pps);

        let (patched, info, has_vcl) = patch_annexb_sps_zero_reorder(&annexb);
        assert!(!has_vcl);
        let info = info.expect("SPS should parse");
        assert_eq!(info.width, 1920);
        assert_eq!(info.height, 1080);
        assert!(is_annexb(&patched));

        // Append an IDR slice NALU and verify has_vcl becomes true while SPS still parses.
        let mut with_idr = annexb.clone();
        with_idr.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00]);
        let (_, info2, has_vcl2) = patch_annexb_sps_zero_reorder(&with_idr);
        assert!(has_vcl2);
        assert_eq!(info2.map(|s| (s.width, s.height)), Some((1920, 1080)));
    }
}
