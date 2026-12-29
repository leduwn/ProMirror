// Universal NV12 (R8_UNORM + R8G8_UNORM) -> BGRA8 BT.709 Pixel & Vertex Shader
// High-precision scale-adaptive filtering for razor-sharp OBS / TikTok LIVE Studio capture:
// - Downscaling (> 1.02x): 4x4 Separable Lanczos-2 across exact screen-space pixel footprint
//   (ddx/ddy) with local 2x2 min/max Anti-Ringing (zero halos, crisp text & game HUD).
// - 1:1 Native (0.98..1.02x): exact 1:1 luma sample with zero resampling distortion.
// - Upscaling (< 0.98x): 5-tap Catmull-Rom Bicubic reconstruction.
// - Accurate H.264 / MPEG-2 Left NV12 chroma siting (-0.5 luma texel U) for sharp colored text.
// - AMD FidelityFX-style Contrast Adaptive Sharpening (CAS) in screen space.

cbuffer Params : register(b0) {
    float2 uv_scale;     // aperture crop ratio: (visible_w / tex_w, visible_h / tex_h)
    int    rotation;     // 0=0deg, 1=90cw, 2=180, 3=270cw
    int    full_range;   // 0=Limited (16..235), 1=Full (0..255 iPhone native)
    float2 dst_scale;    // aspect-ratio fit scale in NDC (<= 1.0)
    float2 tex_size;     // (tex_w, tex_h) in pixels for exact texel steps
    float  brightness;   // signed offset (-0.5..+0.5, 0 = default, +0.04 = PUBG)
    float  contrast;     // scale (0.5..1.5, 1.0 = default, 1.08 = PUBG)
    float  saturation;   // scale (0.0..2.0, 1.0 = default, 1.17 = PUBG)
    float  warmth;       // signed temperature (-50..+50, -3 = PUBG cool, +18 = EyeCare warm)
    float  sharpness;    // CAS micro-sharpening strength (0.0..1.0, 0.18 = default, 0.24 = PUBG)
    float3 _pad0;
};

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VsOut vs_main(uint vid : SV_VertexID) {
    float2 corners[4] = {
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

    float2 p = corners[vid] * dst_scale;
    float2 u = uvs[vid];

    if (rotation == 1) {
        u = float2(u.y, 1.0 - u.x);
    } else if (rotation == 2) {
        u = float2(1.0 - u.x, 1.0 - u.y);
    } else if (rotation == 3) {
        u = float2(1.0 - u.y, u.x);
    }

    VsOut o;
    o.pos = float4(p, 0.0, 1.0);
    o.uv  = u * uv_scale;
    return o;
}

Texture2D<float>  texY  : register(t0);
Texture2D<float2> texUV : register(t1);
SamplerState      sampLinear : register(s0);

// Fast 5-tap Catmull-Rom Bicubic filter (used when upscaling < 0.98x).
float sample_y_catmull_rom(float2 uv, float2 size, float2 max_uv) {
    float2 inv_size = 1.0 / max(size, float2(1.0, 1.0));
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

    float s0 = texY.SampleLevel(sampLinear, float2(tc12.x, tc0.y), 0.0);
    float s1 = texY.SampleLevel(sampLinear, float2(tc0.x,  tc12.y), 0.0);
    float s2 = texY.SampleLevel(sampLinear, float2(tc12.x, tc12.y), 0.0);
    float s3 = texY.SampleLevel(sampLinear, float2(tc3.x,  tc12.y), 0.0);
    float s4 = texY.SampleLevel(sampLinear, float2(tc12.x, tc3.y), 0.0);

    float cw0 = w12.x * w0.y;
    float cw1 = w0.x  * w12.y;
    float cw2 = w12.x * w12.y;
    float cw3 = w3.x  * w12.y;
    float cw4 = w12.x * w3.y;

    float total_w = cw0 + cw1 + cw2 + cw3 + cw4;
    float res = (s0 * cw0 + s1 * cw1 + s2 * cw2 + s3 * cw3 + s4 * cw4) / max(total_w, 0.0001);
    float lo = min(min(s0, s1), min(min(s2, s3), s4));
    float hi = max(max(s0, s1), max(max(s2, s3), s4));
    return lerp(res, clamp(res, lo, hi), 0.80);
}

// Separable 4x4 Lanczos-2 downscaler in screen-space (rotation-invariant via ddx/ddy)
// with local 2x2 min/max Anti-Ringing (matches OBS Lanczos / mpv crispness without halos).
float sample_y_lanczos2_ar(float2 uv, float2 du, float2 dv, float2 max_uv) {
    // Prefilter-compensated symmetric Lanczos-2 taps at {-1.25, -0.40, +0.40, +1.25} dst pixels:
    // lanczos2(0.40) = +0.706980, lanczos2(1.25) = -0.081062.
    static const float offs[4] = { -1.25, -0.40, 0.40, 1.25 };
    static const float wts[4]  = { -0.081062, 0.706980, 0.706980, -0.081062 };

    float sum = 0.0;
    float wsum = 0.0;
    float lo = 1.0;
    float hi = 0.0;

    [unroll]
    for (int j = 0; j < 4; ++j) {
        float2 row_uv = uv + dv * offs[j];
        float wy = wts[j];
        [unroll]
        for (int k = 0; k < 4; ++k) {
            float2 p = clamp(row_uv + du * offs[k], float2(0.0, 0.0), max_uv);
            float s = texY.SampleLevel(sampLinear, p, 0.0);
            float w = wy * wts[k];
            sum += s * w;
            wsum += w;
            if ((j == 1 || j == 2) && (k == 1 || k == 2)) {
                lo = min(lo, s);
                hi = max(hi, s);
            }
        }
    }

    float res = sum / max(wsum, 0.0001);
    return lerp(res, clamp(res, lo, hi), 0.85);
}

// Crisp 2x2 bilinear chroma integration for downscaling without washing out colored UI text.
float2 sample_uv_downscale(float2 uv, float2 du, float2 dv, float2 max_uv) {
    float2 p0 = clamp(uv + du *  0.25 + dv *  0.25, float2(0.0, 0.0), max_uv);
    float2 p1 = clamp(uv + du * -0.25 + dv *  0.25, float2(0.0, 0.0), max_uv);
    float2 p2 = clamp(uv + du * -0.25 + dv * -0.25, float2(0.0, 0.0), max_uv);
    float2 p3 = clamp(uv + du *  0.25 + dv * -0.25, float2(0.0, 0.0), max_uv);
    return 0.25 * (
        texUV.SampleLevel(sampLinear, p0, 0.0) +
        texUV.SampleLevel(sampLinear, p1, 0.0) +
        texUV.SampleLevel(sampLinear, p2, 0.0) +
        texUV.SampleLevel(sampLinear, p3, 0.0)
    );
}

float4 ps_main(VsOut i) : SV_Target {
    float2 inv_size = 1.0 / max(tex_size, float2(1.0, 1.0));
    float2 max_uv_y = max(uv_scale - 0.5 * inv_size, float2(0.0, 0.0));
    // NV12 chroma plane is half resolution -> inset by 1 full luma texel to prevent padding bleed.
    float2 max_uv_c = max(uv_scale - inv_size, float2(0.0, 0.0));

    float2 du = ddx(i.uv);
    float2 dv = ddy(i.uv);
    float2 footprint = (abs(du) + abs(dv)) * tex_size;
    float  scale = max(footprint.x, footprint.y);

    float2 clamped_y = clamp(i.uv, float2(0.0, 0.0), max_uv_y);
    // H.264 / MPEG-2 4:2:0 Left chroma siting correction (-0.5 luma texel horizontally).
    float2 clamped_c = clamp(i.uv - float2(0.5 * inv_size.x, 0.0), float2(0.0, 0.0), max_uv_c);

    float  y;
    float2 uv;

    if (scale > 1.02) {
        // Downscaling (e.g. 2560x1184 -> 1080p/720p): 4x4 Lanczos-2 + Anti-Ringing.
        y  = sample_y_lanczos2_ar(clamped_y, du, dv, max_uv_y);
        uv = sample_uv_downscale(clamped_c, du, dv, max_uv_c);
    } else if (scale < 0.98) {
        // Upscaling (e.g. 1080p -> 2K/4K monitor): sharp 5-tap Catmull-Rom bicubic luma.
        y  = sample_y_catmull_rom(clamped_y, tex_size, max_uv_y);
        uv = texUV.SampleLevel(sampLinear, clamped_c, 0.0);
    } else {
        // Native 1:1 pixel mapping: exact direct sample with zero resampling distortion.
        y  = texY.SampleLevel(sampLinear, clamped_y, 0.0);
        uv = texUV.SampleLevel(sampLinear, clamped_c, 0.0);
    }

    // Contrast Adaptive Sharpening (CAS) in screen-space: sharpens medium-contrast detail
    // while strictly clamping to local neighborhood bounds so thin text never rings.
    if (sharpness > 0.001) {
        float2 step_u = (scale > 1.02) ? du : float2(inv_size.x, 0.0);
        float2 step_v = (scale > 1.02) ? dv : float2(0.0, inv_size.y);
        float n0 = texY.SampleLevel(sampLinear, clamp(clamped_y - step_v, float2(0.0, 0.0), max_uv_y), 0.0);
        float n1 = texY.SampleLevel(sampLinear, clamp(clamped_y + step_v, float2(0.0, 0.0), max_uv_y), 0.0);
        float n2 = texY.SampleLevel(sampLinear, clamp(clamped_y - step_u, float2(0.0, 0.0), max_uv_y), 0.0);
        float n3 = texY.SampleLevel(sampLinear, clamp(clamped_y + step_u, float2(0.0, 0.0), max_uv_y), 0.0);
        float y_min = min(min(n0, n1), min(min(n2, n3), y));
        float y_max = max(max(n0, n1), max(max(n2, n3), y));
        float y_avg = 0.25 * (n0 + n1 + n2 + n3);
        float local_contrast = y_max - y_min;
        float adaptive = saturate(1.0 - local_contrast * 0.65);
        float strength = ((scale > 1.02) ? (sharpness * 0.78) : sharpness) * adaptive;
        y = clamp(y + (y - y_avg) * strength, y_min, y_max);
    }

    float Y, Cb, Cr;
    if (full_range != 0) {
        // ITU-R BT.709 Full Range [0..1] (iPhone native VUI full_range=1)
        Y  = y;
        Cb = uv.x - 0.5;
        Cr = uv.y - 0.5;
    } else {
        // ITU-R BT.709 Limited Range (Y: 16..235, UV: 16..240)
        Y  = (y - (16.0 / 255.0)) * (255.0 / 219.0);
        Cb = (uv.x - (128.0 / 255.0)) * (255.0 / 224.0);
        Cr = (uv.y - (128.0 / 255.0)) * (255.0 / 224.0);
    }

    // BT.709 YCbCr -> RGB matrix
    float3 rgb = saturate(float3(
        Y + 1.5748 * Cr,
        Y - 0.187324 * Cb - 0.468124 * Cr,
        Y + 1.8556 * Cb
    ));

    // Real-time GPU Color Grading (identical broadcast math on Output Window, Preview & VCam):
    // 1. Brightness & contrast (clamped before saturation to prevent highlight hue clipping).
    if (abs(brightness) > 0.0005 || abs(contrast - 1.0) > 0.0005) {
        rgb = saturate((rgb - 0.5) * contrast + 0.5 + brightness);
    }
    // 2. BT.709 perceptual saturation.
    if (abs(saturation - 1.0) > 0.0005) {
        float luma = dot(rgb, float3(0.2126, 0.7152, 0.0722));
        rgb = saturate(lerp(float3(luma, luma, luma), rgb, saturation));
    }
    // 3. Multiplicative white-balance warmth (keeps pure black #000000 untouched, zero muddy lift).
    if (abs(warmth) > 0.05) {
        float w = warmth / 100.0;
        rgb = saturate(rgb * float3(1.0 + w * 0.22, 1.0 + w * 0.04, 1.0 - w * 0.24));
    }

    return float4(rgb, 1.0);
}
