// Universal NV12 (R8_UNORM + R8G8_UNORM) -> BGRA8 BT.709 Pixel & Vertex Shader
// Fast 6-tap scale-adaptive pipeline (5 Y + 1 UV — 4x lower iGPU bandwidth than 24-tap 4x4)
// + Authentic ApowerMirror (WXMedia.dll) GPU Color Grading:
// - Downscaling (> 1.02x): 5-tap hardware-bilinear area filter + zero-extra-tap CAS.
// - 1:1 Native (0.98..1.02x): exact 1:1 sample (only 2 total taps when sharpness == 0).
// - Upscaling (< 0.98x): 5-tap Catmull-Rom Bicubic + zero-extra-tap CAS.
// - H.264 / MPEG-2 Left 4:2:0 chroma siting (-0.5 luma texel U), 1-tap when scale <= 2.0
//   (since NV12 UV is already half-res, 1-tap is both faster and sharper for colored UI text).
// - Authentic WXMedia.dll color math:
//   * FrameColor=0 ("Rực rỡ" / vivid_range=1) uses WXAirplaySetShowJ420(0) Limited-range
//     expansion on iPhone J420 full-range for rich gaming contrast at ZERO extra GPU cost.
//   * FrameColor=1 ("Tiêu chuẩn" / vivid_range=0) uses exact J420 Full-Range 1:1 color.
//   * Multiplicative Brightness (1.0 = neutral, pure black #000000 untouched) -> Saturation -> Contrast.

cbuffer Params : register(b0) {
    float2 uv_scale;     // aperture crop ratio: (visible_w / tex_w, visible_h / tex_h)
    int    rotation;     // 0=0deg, 1=90cw, 2=180, 3=270cw
    int    full_range;   // 0=Limited (16..235), 1=Full (0..255 iPhone native)
    float2 dst_scale;    // aspect-ratio fit scale in NDC (<= 1.0)
    float2 tex_size;     // (tex_w, tex_h) in pixels for exact texel steps
    float  brightness;   // multiplicative scale (0.0..2.0, 1.0 = neutral, WXMedia.dll exact)
    float  contrast;     // scale around 0.5 (0.0..2.0, 1.0 = neutral, WXMedia.dll exact)
    float  saturation;   // perceptual BT.709 scale (0.0..2.0, 1.0 = neutral, WXMedia.dll exact)
    float  warmth;       // signed temperature (-50..+50, 0 = neutral)
    float  sharpness;    // CAS micro-sharpening strength (0.0..1.0)
    int    vivid_range;  // 1 = FrameColor=0 ("Rực rỡ" / I420 punch), 0 = FrameColor=1 ("Tiêu chuẩn" / J420)
    float2 _pad0;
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
// Outputs local neighborhood (y_min, y_max, y_avg) so CAS costs 0 extra texture fetches.
float sample_y_catmull_rom(
    float2 uv,
    float2 size,
    float2 max_uv,
    out float y_min,
    out float y_max,
    out float y_avg
) {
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
    y_min = min(min(s0, s1), min(min(s2, s3), s4));
    y_max = max(max(s0, s1), max(max(s2, s3), s4));
    y_avg = 0.25 * (s0 + s1 + s3 + s4);
    return lerp(res, clamp(res, y_min, y_max), 0.80);
}

// Fast 5-tap hardware-bilinear screen-space downscaler (rotation-invariant via ddx/ddy).
// Each hardware linear tap integrates 2x2 source texels, covering the full pixel footprint
// in 5 taps instead of 16 (4x lower Intel iGPU bandwidth) and supplying exact CAS neighbors
// at 0 extra texture fetches.
float sample_y_downscale_5tap(
    float2 uv,
    float2 du,
    float2 dv,
    float2 max_uv,
    out float y_min,
    out float y_max,
    out float y_avg
) {
    float c  = texY.SampleLevel(sampLinear, uv, 0.0);
    float n0 = texY.SampleLevel(sampLinear, clamp(uv - 0.5 * dv, float2(0.0, 0.0), max_uv), 0.0);
    float n1 = texY.SampleLevel(sampLinear, clamp(uv + 0.5 * dv, float2(0.0, 0.0), max_uv), 0.0);
    float n2 = texY.SampleLevel(sampLinear, clamp(uv - 0.5 * du, float2(0.0, 0.0), max_uv), 0.0);
    float n3 = texY.SampleLevel(sampLinear, clamp(uv + 0.5 * du, float2(0.0, 0.0), max_uv), 0.0);

    y_min = min(c, min(min(n0, n1), min(n2, n3)));
    y_max = max(c, max(max(n0, n1), max(n2, n3)));
    y_avg = 0.25 * (n0 + n1 + n2 + n3);
    // Crisp center-weighted tent (0.44 + 4*0.14 = 1.0): alias-free without soft box blur.
    return 0.44 * c + 0.14 * (n0 + n1 + n2 + n3);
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

    float y;
    float y_min;
    float y_max;
    float y_avg;
    bool  has_cas_neighbors = true;

    if (scale > 1.02) {
        // Downscaling (e.g. 2560x1184 -> 1080p/borderless): 5-tap bilinear area + 0-extra-tap CAS.
        y = sample_y_downscale_5tap(clamped_y, du, dv, max_uv_y, y_min, y_max, y_avg);
    } else if (scale < 0.98) {
        // Upscaling (e.g. 1080p -> 2K/4K monitor): sharp 5-tap Catmull-Rom + 0-extra-tap CAS.
        y = sample_y_catmull_rom(clamped_y, tex_size, max_uv_y, y_min, y_max, y_avg);
    } else {
        // Native 1:1 pixel mapping: exact direct sample (only 2 total taps when sharpness == 0).
        y = texY.SampleLevel(sampLinear, clamped_y, 0.0);
        has_cas_neighbors = false;
        y_min = y;
        y_max = y;
        y_avg = y;
    }

    // NV12 chroma is already half-resolution (e.g. 1280x592 for 2560x1184):
    // for scale <= 2.0, 1 single hardware bilinear tap is BOTH faster AND sharper than 4-tap!
    // Only apply 2-tap diagonal averaging when heavily downscaling > 2.0x (small thumbnails).
    float2 uv;
    if (scale > 2.0) {
        float2 p0 = clamp(clamped_c - 0.25 * (du + dv), float2(0.0, 0.0), max_uv_c);
        float2 p1 = clamp(clamped_c + 0.25 * (du + dv), float2(0.0, 0.0), max_uv_c);
        uv = 0.5 * (
            texUV.SampleLevel(sampLinear, p0, 0.0) +
            texUV.SampleLevel(sampLinear, p1, 0.0)
        );
    } else {
        uv = texUV.SampleLevel(sampLinear, clamped_c, 0.0);
    }

    // Contrast Adaptive Sharpening (CAS): 0 extra texture fetches on downscale/upscale paths,
    // strictly clamped to local [y_min, y_max] so thin game HUD text never rings.
    if (sharpness > 0.001) {
        if (!has_cas_neighbors) {
            float n0 = texY.SampleLevel(sampLinear, clamp(clamped_y - float2(0.0, inv_size.y), float2(0.0, 0.0), max_uv_y), 0.0);
            float n1 = texY.SampleLevel(sampLinear, clamp(clamped_y + float2(0.0, inv_size.y), float2(0.0, 0.0), max_uv_y), 0.0);
            float n2 = texY.SampleLevel(sampLinear, clamp(clamped_y - float2(inv_size.x, 0.0), float2(0.0, 0.0), max_uv_y), 0.0);
            float n3 = texY.SampleLevel(sampLinear, clamp(clamped_y + float2(inv_size.x, 0.0), float2(0.0, 0.0), max_uv_y), 0.0);
            y_min = min(min(n0, n1), min(min(n2, n3), y));
            y_max = max(max(n0, n1), max(max(n2, n3), y));
            y_avg = 0.25 * (n0 + n1 + n2 + n3);
        }
        float adaptive = saturate(1.0 - (y_max - y_min) * 0.65);
        float strength = ((scale > 1.02) ? (sharpness * 0.90) : sharpness) * adaptive;
        y = clamp(y + (y - y_avg) * strength, y_min, y_max);
    }

    // Authentic ApowerMirror FrameColor (WXAirplaySetShowJ420):
    // - vivid_range=1 (FrameColor=0 "Rực rỡ"): Limited-range expansion on iPhone J420 full-range
    //   delivers rich blacks & punchy highlights at ZERO extra shader cost.
    // - vivid_range=0 (FrameColor=1 "Tiêu chuẩn"): Exact J420 full-range 1:1 color.
    float Y, Cb, Cr;
    if (full_range != 0 && vivid_range == 0) {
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

    // Authentic ApowerMirror (WXMedia.dll) Color Grading pipeline:
    // 1. Multiplicative Brightness (1.0 = neutral): keeps pure black #000000 completely untouched!
    if (abs(brightness - 1.0) > 0.0005) {
        rgb = saturate(rgb * brightness);
    }
    // 2. Perceptual BT.709 Saturation BEFORE Contrast (exact WXMedia.dll order).
    if (abs(saturation - 1.0) > 0.0005) {
        float luma = dot(rgb, float3(0.2126, 0.7152, 0.0722));
        rgb = saturate(lerp(float3(luma, luma, luma), rgb, saturation));
    }
    // 3. Contrast around 0.5 AFTER Saturation (exact WXMedia.dll LerpFunc(0.5, resSat, Contrast)).
    if (abs(contrast - 1.0) > 0.0005) {
        rgb = saturate(lerp(float3(0.5, 0.5, 0.5), rgb, contrast));
    }
    // 4. Multiplicative white-balance Warmth (keeps pure black #000000 untouched).
    if (abs(warmth) > 0.05) {
        float w = warmth / 100.0;
        rgb = saturate(rgb * float3(1.0 + w * 0.22, 1.0 + w * 0.04, 1.0 - w * 0.24));
    }

    return float4(rgb, 1.0);
}
