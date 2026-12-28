use promirror_ipc::vcam_shm::{VcamFrameMeta, VCAM_FMT_NV12, VCAM_FMT_YUY2};

/// Fast, zero-allocation (reuses caller buffer) converter/adapter that guarantees
/// `promirror_vcam.dll` ALWAYS outputs exact `dst_w x dst_h` in the negotiated format
/// (`NV12` or `YUY2`) even if the iPhone rotates mid-stream or the producer hasn't connected yet.
pub fn blit_shm_to_vcam_buffer(
    meta: &VcamFrameMeta,
    src: &[u8],
    dst_w: u32,
    dst_h: u32,
    dst_fmt: u32,
    dst: &mut [u8],
) {
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    // Fast path: exact dimension + format match -> direct memcpy (<0.2 ms!).
    if meta.width == dst_w && meta.height == dst_h && meta.format == dst_fmt {
        if dst_fmt == VCAM_FMT_NV12 {
            let expected = dw * dh * 3 / 2;
            if meta.stride == dst_w && src.len() >= expected && dst.len() >= expected {
                dst[..expected].copy_from_slice(&src[..expected]);
                return;
            }
        } else if dst_fmt == VCAM_FMT_YUY2 {
            let expected = dw * dh * 2;
            if meta.stride == dst_w * 2 && src.len() >= expected && dst.len() >= expected {
                dst[..expected].copy_from_slice(&src[..expected]);
                return;
            }
        }
    }

    // General path: aspect-ratio-preserving letterbox + NV12/YUY2 conversion.
    fill_black(dst, dw, dh, dst_fmt);

    let sw = meta.width as usize;
    let sh = meta.height as usize;
    if sw < 2 || sh < 2 || dw < 2 || dh < 2 {
        return;
    }

    // Fit source into destination keeping aspect ratio (even pixel bounds for 4:2:0 / 4:2:2).
    let (fit_w, fit_h) = if sw * dh > dw * sh {
        let fh = ((dw * sh) / sw).max(2) & !1;
        (dw & !1, fh.min(dh) & !1)
    } else {
        let fw = ((dh * sw) / sh).max(2) & !1;
        (fw.min(dw) & !1, dh & !1)
    };
    let off_x = ((dw - fit_w) / 2) & !1;
    let off_y = ((dh - fit_h) / 2) & !1;

    match (meta.format, dst_fmt) {
        (VCAM_FMT_NV12, VCAM_FMT_NV12) => {
            let s_stride = (meta.stride as usize).max(sw);
            let s_uv_off = s_stride * sh;
            if src.len() < s_uv_off + s_stride * (sh / 2) {
                return;
            }
            let d_uv_off = dw * dh;
            for y in 0..fit_h {
                let sy = (y * sh) / fit_h;
                let s_row = sy * s_stride;
                let d_row = (off_y + y) * dw + off_x;
                for x in 0..fit_w {
                    let sx = (x * sw) / fit_w;
                    dst[d_row + x] = src[s_row + sx];
                }
            }
            for y in 0..(fit_h / 2) {
                let sy = (y * (sh / 2)) / (fit_h / 2);
                let s_row = s_uv_off + sy * s_stride;
                let d_row = d_uv_off + (off_y / 2 + y) * dw + off_x;
                for x in 0..(fit_w / 2) {
                    let sx = (x * (sw / 2)) / (fit_w / 2);
                    dst[d_row + x * 2] = src[s_row + sx * 2];
                    dst[d_row + x * 2 + 1] = src[s_row + sx * 2 + 1];
                }
            }
        }
        (VCAM_FMT_NV12, VCAM_FMT_YUY2) => {
            let s_stride = (meta.stride as usize).max(sw);
            let s_uv_off = s_stride * sh;
            if src.len() < s_uv_off + s_stride * (sh / 2) {
                return;
            }
            let d_stride = dw * 2;
            for y in 0..fit_h {
                let sy = (y * sh) / fit_h;
                let s_y_row = sy * s_stride;
                let s_uv_row = s_uv_off + (sy / 2) * s_stride;
                let d_row = (off_y + y) * d_stride + off_x * 2;
                let mut x = 0;
                while x + 1 < fit_w {
                    let sx0 = (x * sw) / fit_w;
                    let sx1 = ((x + 1) * sw) / fit_w;
                    let uv_x = (sx0 & !1).min(sw - 2);
                    let y0 = src[s_y_row + sx0];
                    let y1 = src[s_y_row + sx1];
                    let u = src[s_uv_row + uv_x];
                    let v = src[s_uv_row + uv_x + 1];
                    let p = d_row + x * 2;
                    dst[p] = y0;
                    dst[p + 1] = u;
                    dst[p + 2] = y1;
                    dst[p + 3] = v;
                    x += 2;
                }
            }
        }
        (VCAM_FMT_YUY2, VCAM_FMT_YUY2) => {
            let s_stride = (meta.stride as usize).max(sw * 2);
            if src.len() < s_stride * sh {
                return;
            }
            let d_stride = dw * 2;
            for y in 0..fit_h {
                let sy = (y * sh) / fit_h;
                let s_row = sy * s_stride;
                let d_row = (off_y + y) * d_stride + off_x * 2;
                let mut x = 0;
                while x + 1 < fit_w {
                    let sx_pair = (((x * sw) / fit_w) & !1).min(sw - 2);
                    let sp = s_row + sx_pair * 2;
                    let dp = d_row + x * 2;
                    dst[dp..dp + 4].copy_from_slice(&src[sp..sp + 4]);
                    x += 2;
                }
            }
        }
        (VCAM_FMT_YUY2, VCAM_FMT_NV12) => {
            let s_stride = (meta.stride as usize).max(sw * 2);
            if src.len() < s_stride * sh {
                return;
            }
            let d_uv_off = dw * dh;
            for y in 0..fit_h {
                let sy = (y * sh) / fit_h;
                let s_row = sy * s_stride;
                let d_y_row = (off_y + y) * dw + off_x;
                let write_uv = (y & 1) == 0;
                let d_uv_row = d_uv_off + (off_y / 2 + y / 2) * dw + off_x;
                let mut x = 0;
                while x + 1 < fit_w {
                    let sx_pair = (((x * sw) / fit_w) & !1).min(sw - 2);
                    let sp = s_row + sx_pair * 2;
                    dst[d_y_row + x] = src[sp];
                    dst[d_y_row + x + 1] = src[sp + 2];
                    if write_uv {
                        dst[d_uv_row + x] = src[sp + 1];
                        dst[d_uv_row + x + 1] = src[sp + 3];
                    }
                    x += 2;
                }
            }
        }
        _ => {}
    }
}

pub fn fill_black(dst: &mut [u8], w: usize, h: usize, fmt: u32) {
    if fmt == VCAM_FMT_NV12 {
        let y_len = (w * h).min(dst.len());
        dst[..y_len].fill(16);
        if dst.len() > y_len {
            dst[y_len..].fill(128);
        }
    } else {
        for chunk in dst.chunks_exact_mut(4) {
            chunk[0] = 16;
            chunk[1] = 128;
            chunk[2] = 16;
            chunk[3] = 128;
        }
    }
}

/// Renders a lightweight animated dark-slate standby frame (shows immediately in OBS /
/// TikTok LIVE Studio when the virtual camera is active before iPhone connects).
pub fn render_standby_frame(dst: &mut [u8], w: u32, h: u32, fmt: u32, frame_idx: u64) {
    let dw = w as usize;
    let dh = h as usize;
    let bar_y = ((frame_idx * 4) as usize) % dh.max(1);

    if fmt == VCAM_FMT_NV12 {
        let y_len = dw * dh;
        if dst.len() < y_len + dw * (dh / 2) {
            return;
        }
        for y in 0..dh {
            let luma: u8 = if y.abs_diff(bar_y) < 3 {
                72
            } else {
                24 + ((y * 12) / dh.max(1)) as u8
            };
            let row = &mut dst[y * dw..(y + 1) * dw];
            row.fill(luma);
        }
        // Subtle cool-blue tint in UV plane (U=138, V=122)
        let uv = &mut dst[y_len..y_len + dw * (dh / 2)];
        for pair in uv.chunks_exact_mut(2) {
            pair[0] = 138;
            pair[1] = 122;
        }
    } else {
        let stride = dw * 2;
        if dst.len() < stride * dh {
            return;
        }
        for y in 0..dh {
            let luma: u8 = if y.abs_diff(bar_y) < 3 {
                72
            } else {
                24 + ((y * 12) / dh.max(1)) as u8
            };
            let row = &mut dst[y * stride..(y + 1) * stride];
            for px in row.chunks_exact_mut(4) {
                px[0] = luma;
                px[1] = 138;
                px[2] = luma;
                px[3] = 122;
            }
        }
    }
}
