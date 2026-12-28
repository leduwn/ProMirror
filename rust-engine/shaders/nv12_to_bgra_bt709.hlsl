// Universal NV12 (R8_UNORM + R8G8_UNORM) -> BGRA8 BT.709 Pixel & Vertex Shader
// Uses Fast 5-Tap Catmull-Rom Bicubic luma reconstruction + subtle Contrast Adaptive Sharpening (CAS)
// for razor-sharp UI text and gameplay on both iGPU (Intel/AMD) and discrete GPU (GTX/RTX).

cbuffer Params : register(b0) {
    float2 uv_scale;     // aperture crop ratio: (visible_w / tex_w, visible_h / tex_h)
    int    rotation;     // 0=0deg, 1=90cw, 2=180, 3=270cw
    int    full_range;   // 0=Limited (16..235), 1=Full (0..255 iPhone AirPlay native)
    float2 dst_scale;    // aspect-ratio fit scale in NDC (<= 1.0)
    float2 tex_size;     // (tex_w, tex_h) in pixels for sharp Catmull-Rom texel steps
    float  brightness;   // signed offset (-0.5..+0.5, 0 = default, +0.04 = PUBG)
    float  contrast;     // scale (0.5..1.5, 1.0 = default, 1.08 = PUBG)
    float  saturation;   // scale (0.0..2.0, 1.0 = default, 1.17 = PUBG)
    float  warmth;       // signed temperature (-50..+50, -3 = PUBG cool, +18 = EyeCare warm)
    float  sharpness;    // CAS micro-sharpening strength (0.0..1.0, 0.22 = PUBG)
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

// Fast 5-tap Catmull-Rom Bicubic filter leveraging hardware bilinear taps.
// Gives dramatically sharper edges & text than plain bilinear with negligible GPU cost (<0.05 ms).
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

    float s0 = texY.Sample(sampLinear, float2(tc12.x, tc0.y));
    float s1 = texY.Sample(sampLinear, float2(tc0.x,  tc12.y));
    float s2 = texY.Sample(sampLinear, float2(tc12.x, tc12.y));
    float s3 = texY.Sample(sampLinear, float2(tc3.x,  tc12.y));
    float s4 = texY.Sample(sampLinear, float2(tc12.x, tc3.y));

    float cw0 = w12.x * w0.y;
    float cw1 = w0.x  * w12.y;
    float cw2 = w12.x * w12.y;
    float cw3 = w3.x  * w12.y;
    float cw4 = w12.x * w3.y;

    float total_w = cw0 + cw1 + cw2 + cw3 + cw4;
    float y_bicubic = (s0 * cw0 + s1 * cw1 + s2 * cw2 + s3 * cw3 + s4 * cw4) / max(total_w, 0.0001);

    // Subtle luma micro-sharpening (clamped to neighbor min/max to prevent ringing halos).
    if (sharpness > 0.001) {
        float y_min = min(min(s0, s1), min(min(s3, s4), s2));
        float y_max = max(max(s0, s1), max(max(s3, s4), s2));
        float y_avg = 0.25 * (s0 + s1 + s3 + s4);
        float y_sharp = y_bicubic + (y_bicubic - y_avg) * sharpness;
        return clamp(y_sharp, y_min, y_max);
    }
    return y_bicubic;
}

float4 ps_main(VsOut i) : SV_Target {
    float2 inv_size = 1.0 / max(tex_size, float2(1.0, 1.0));
    float2 max_uv = max(uv_scale - 0.5 * inv_size, float2(0.0, 0.0));
    float2 clamped_uv = min(i.uv, max_uv);

    float  y  = sample_y_catmull_rom(clamped_uv, tex_size, max_uv);
    float2 uv = texUV.Sample(sampLinear, clamped_uv);

    float Y, Cb, Cr;
    if (full_range != 0) {
        // ITU-R BT.709 Full Range [0..1] (iPhone AirPlay native VUI full_range=1)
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

    // Real-time GPU Color Grading (Original / PUBG Mobile / Eye Care / Custom sliders)
    if (abs(brightness) > 0.0005 || abs(contrast - 1.0) > 0.0005) {
        rgb = (rgb - 0.5) * contrast + 0.5 + brightness;
    }
    if (abs(saturation - 1.0) > 0.0005) {
        float luma = dot(rgb, float3(0.2126, 0.7152, 0.0722));
        rgb = lerp(float3(luma, luma, luma), rgb, saturation);
    }
    if (abs(warmth) > 0.05) {
        rgb.r += warmth * 0.0028;
        rgb.g += warmth * 0.0007;
        rgb.b -= warmth * 0.0034;
    }

    return float4(saturate(rgb), 1.0);
}
