// ProMirror Rust Engine - Direct NV12 -> YUY2 / NV12(Y+UV) GPU Exporter Shader
// Zero RGB round-trip loss! Uses Fast 5-Tap Catmull-Rom Bicubic + subtle CAS micro-sharpening
// on Luma (Y) so OBS / TikTok LIVE Studio Virtual Camera matches the razor-sharp Preview.

cbuffer ExportParams : register(b0) {
    float2 uv_scale;    // (visible_w / tex_w, visible_h / tex_h)
    int rotation;       // 0 = 0deg, 1 = 90deg CW, 2 = 180deg, 3 = 270deg CW
    int full_range;     // 0 = limited (16..235), 1 = full (0..255)
    float2 dst_scale;   // aspect-ratio fit scale in output NDC (<= 1.0)
    float2 out_size;    // (out_w, out_h) in pixels
    float2 tex_size;    // (tex_w, tex_h) in pixels for Catmull-Rom texel steps
    float  brightness;  // multiplicative scale (0.0..2.0, 1.0 = neutral, WXMedia.dll exact)
    float  contrast;    // scale around 0.5 (0.0..2.0, 1.0 = neutral, WXMedia.dll exact)
    float  saturation;  // perceptual BT.709 scale (0.0..2.0, 1.0 = neutral, WXMedia.dll exact)
    float  warmth;      // signed temperature (-50..+50)
    float  sharpness;   // CAS sharpening strength (0.0..1.0)
    int    vivid_range; // 1 = FrameColor=0 ("Rực rỡ"), 0 = FrameColor=1 ("Tiêu chuẩn")
};

Texture2D<float>  tex_y  : register(t0); // R8_UNORM
Texture2D<float2> tex_uv : register(t1); // R8G8_UNORM
SamplerState      samp   : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    float2 positions[4] = {
        float2(-1.0,  1.0),
        float2( 1.0,  1.0),
        float2(-1.0, -1.0),
        float2( 1.0, -1.0)
    };
    float2 uvs[4] = {
        float2(0.0, 0.0),
        float2(1.0, 0.0),
        float2(0.0, 1.0),
        float2(1.0, 1.0)
    };
    VSOut o;
    o.pos = float4(positions[vid], 0.0, 1.0);
    o.uv  = uvs[vid];
    return o;
}

bool map_out_uv_to_src(float2 out_uv, out float2 src_uv) {
    // Undo aspect-ratio letterbox centering in [0..1]
    float2 centered = (out_uv - 0.5) / max(dst_scale, float2(0.0001, 0.0001)) + 0.5;
    if (centered.x < 0.0 || centered.x > 1.0 || centered.y < 0.0 || centered.y > 1.0) {
        src_uv = float2(0.0, 0.0);
        return false;
    }
    float2 ruv = centered;
    if (rotation == 1) {
        ruv = float2(centered.y, 1.0 - centered.x);
    } else if (rotation == 2) {
        ruv = float2(1.0 - centered.x, 1.0 - centered.y);
    } else if (rotation == 3) {
        ruv = float2(1.0 - centered.y, centered.x);
    }
    float2 inv_size = 1.0 / max(tex_size, float2(1.0, 1.0));
    float2 max_uv = max(uv_scale - 0.5 * inv_size, float2(0.0, 0.0));
    src_uv = min(ruv * uv_scale, max_uv);
    return true;
}

float sample_y_sharp(float2 uv) {
    float2 size = max(tex_size, float2(1.0, 1.0));
    float2 inv_size = 1.0 / size;
    float2 max_uv = max(uv_scale - 0.5 * inv_size, float2(0.0, 0.0));

    float2 sample_pos = uv * size;
    float2 tc1 = floor(sample_pos - 0.5) + 0.5;
    float2 f = sample_pos - tc1;
    float2 f2 = f * f;
    float2 f3 = f2 * f;

    float2 w0 = f2 - 0.5 * (f3 + f);
    float2 w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    float2 w3 = 0.5 * (f3 - f2);
    float2 w2 = 1.0 - w0 - w1 - w3;

    float2 w12 = w1 + w2;
    float2 tc0 = clamp((tc1 - 1.0) * inv_size, float2(0.0, 0.0), max_uv);
    float2 tc3 = clamp((tc1 + 2.0) * inv_size, float2(0.0, 0.0), max_uv);
    float2 tc12 = clamp((tc1 + w2 / max(w12, float2(0.0001, 0.0001))) * inv_size, float2(0.0, 0.0), max_uv);

    float s0 = tex_y.Sample(samp, float2(tc12.x, tc0.y));
    float s1 = tex_y.Sample(samp, float2(tc0.x,  tc12.y));
    float s2 = tex_y.Sample(samp, float2(tc12.x, tc12.y));
    float s3 = tex_y.Sample(samp, float2(tc3.x,  tc12.y));
    float s4 = tex_y.Sample(samp, float2(tc12.x, tc3.y));

    float cw0 = w12.x * w0.y;
    float cw1 = w0.x  * w12.y;
    float cw2 = w12.x * w12.y;
    float cw3 = w3.x  * w12.y;
    float cw4 = w12.x * w3.y;

    float total_w = cw0 + cw1 + cw2 + cw3 + cw4;
    float y_bicubic = (s0 * cw0 + s1 * cw1 + s2 * cw2 + s3 * cw3 + s4 * cw4) / max(total_w, 0.0001);
    float y_min = min(min(s0, s1), min(min(s3, s4), s2));
    float y_max = max(max(s0, s1), max(max(s3, s4), s2));
    // Anti-ringing clamp prevents Catmull-Rom halos on thin HUD text.
    y_bicubic = lerp(y_bicubic, clamp(y_bicubic, y_min, y_max), 0.80);

    // Contrast Adaptive Sharpening (CAS) clamped to neighbor min/max (0 ringing halos).
    if (sharpness > 0.001) {
        float y_avg = 0.25 * (s0 + s1 + s3 + s4);
        float adaptive = saturate(1.0 - (y_max - y_min) * 0.65);
        float y_sharp = y_bicubic + (y_bicubic - y_avg) * (sharpness * adaptive);
        return clamp(y_sharp, y_min, y_max);
    }
    return y_bicubic;
}

float2 sample_uv_sited(float2 uv) {
    float2 inv_size = 1.0 / max(tex_size, float2(1.0, 1.0));
    float2 max_uv_c = max(uv_scale - inv_size, float2(0.0, 0.0));
    // H.264 / MPEG-2 Left 4:2:0 chroma siting (-0.5 luma texel horizontally).
    float2 c_uv = clamp(uv - float2(0.5 * inv_size.x, 0.0), float2(0.0, 0.0), max_uv_c);
    return tex_uv.Sample(samp, c_uv);
}

void grade_yuv_bt709(inout float y_in, inout float2 uv_in) {
    if (vivid_range == 0 && abs(brightness - 1.0) <= 0.0005 && abs(contrast - 1.0) <= 0.0005 &&
        abs(saturation - 1.0) <= 0.0005 && abs(warmth) <= 0.05) {
        return;
    }
    float Y, Cb, Cr;
    if (full_range != 0 && vivid_range == 0) {
        Y  = y_in;
        Cb = uv_in.x - 0.5;
        Cr = uv_in.y - 0.5;
    } else {
        Y  = (y_in - (16.0 / 255.0)) * (255.0 / 219.0);
        Cb = (uv_in.x - (128.0 / 255.0)) * (255.0 / 224.0);
        Cr = (uv_in.y - (128.0 / 255.0)) * (255.0 / 224.0);
    }

    float3 rgb = saturate(float3(
        Y + 1.5748 * Cr,
        Y - 0.187324 * Cb - 0.468124 * Cr,
        Y + 1.8556 * Cb
    ));
    // Authentic ApowerMirror (WXMedia.dll) Color Grading: identical to Output Window & Preview.
    if (abs(brightness - 1.0) > 0.0005) {
        rgb = saturate(rgb * brightness);
    }
    if (abs(saturation - 1.0) > 0.0005) {
        float luma = dot(rgb, float3(0.2126, 0.7152, 0.0722));
        rgb = saturate(lerp(float3(luma, luma, luma), rgb, saturation));
    }
    if (abs(contrast - 1.0) > 0.0005) {
        rgb = saturate(lerp(float3(0.5, 0.5, 0.5), rgb, contrast));
    }
    if (abs(warmth) > 0.05) {
        float w = warmth / 100.0;
        rgb = saturate(rgb * float3(1.0 + w * 0.22, 1.0 + w * 0.04, 1.0 - w * 0.24));
    }

    // BT.709 RGB -> YCbCr
    float nY  =  0.2126 * rgb.r + 0.7152 * rgb.g + 0.0722 * rgb.b;
    float nCb = -0.114572 * rgb.r - 0.385428 * rgb.g + 0.5 * rgb.b;
    float nCr =  0.5 * rgb.r - 0.454153 * rgb.g - 0.045847 * rgb.b;
    if (full_range != 0) {
        y_in    = saturate(nY);
        uv_in.x = saturate(nCb + 0.5);
        uv_in.y = saturate(nCr + 0.5);
    } else {
        y_in    = saturate(nY * (219.0 / 255.0) + (16.0 / 255.0));
        uv_in.x = saturate(nCb * (224.0 / 255.0) + (128.0 / 255.0));
        uv_in.y = saturate(nCr * (224.0 / 255.0) + (128.0 / 255.0));
    }
}

float black_y() {
    return (full_range != 0) ? 0.0 : (16.0 / 255.0);
}

// Render target: DXGI_FORMAT_R8G8B8A8_UNORM of size (out_w / 2, out_h).
// Each texel writes (R=Y0, G=U, B=Y1, A=V), which in little-endian memory is exact YUY2!
float4 ps_yuy2(VSOut inp) : SV_Target {
    float2 pix_pair = floor(inp.pos.xy);
    float x0 = (pix_pair.x * 2.0 + 0.5) / out_size.x;
    float x1 = (pix_pair.x * 2.0 + 1.5) / out_size.x;
    float y  = (pix_pair.y + 0.5) / out_size.y;

    float2 suv0, suv1;
    bool ok0 = map_out_uv_to_src(float2(x0, y), suv0);
    bool ok1 = map_out_uv_to_src(float2(x1, y), suv1);

    float y0 = ok0 ? sample_y_sharp(suv0) : black_y();
    float y1 = ok1 ? sample_y_sharp(suv1) : black_y();
    float2 uv0 = ok0 ? sample_uv_sited(suv0) : float2(128.0 / 255.0, 128.0 / 255.0);
    float2 uv1 = ok1 ? sample_uv_sited(suv1) : float2(128.0 / 255.0, 128.0 / 255.0);

    if (ok0) grade_yuv_bt709(y0, uv0);
    if (ok1) grade_yuv_bt709(y1, uv1);

    float2 uv;
    if (ok0 && ok1) {
        uv = 0.5 * (uv0 + uv1);
    } else if (ok0) {
        uv = uv0;
    } else if (ok1) {
        uv = uv1;
    } else {
        uv = float2(128.0 / 255.0, 128.0 / 255.0);
    }

    return float4(y0, uv.x, y1, uv.y);
}

// Render target: DXGI_FORMAT_R8_UNORM of size (out_w, out_h) for NV12 Y plane.
float ps_nv12_y(VSOut inp) : SV_Target {
    float2 suv;
    if (!map_out_uv_to_src(inp.uv, suv)) {
        return black_y();
    }
    float yv = sample_y_sharp(suv);
    float2 uvv = sample_uv_sited(suv);
    grade_yuv_bt709(yv, uvv);
    return yv;
}

// Render target: DXGI_FORMAT_R8G8_UNORM of size (out_w / 2, out_h / 2) for NV12 UV plane.
float2 ps_nv12_uv(VSOut inp) : SV_Target {
    float2 suv;
    if (!map_out_uv_to_src(inp.uv, suv)) {
        return float2(128.0 / 255.0, 128.0 / 255.0);
    }
    float yv = tex_y.Sample(samp, suv);
    float2 uvv = sample_uv_sited(suv);
    grade_yuv_bt709(yv, uvv);
    return uvv;
}
