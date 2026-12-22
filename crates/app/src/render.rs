//! Draws the decoder's NV12 texture slice straight to the back buffer (no
//! copy): Y and UV planes are bound as two shader resource views on the
//! decoder's own texture array. Also draws the local touch indicator.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow};
use input::geom::{Rect, Rotation};
use video::{DecodedPicture, decoder::{ChromaLocation, ColourMatrix, ColourRange, VideoColour}};
use windows::{
    Win32::Graphics::{
        Direct3D::{
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, D3D_SRV_DIMENSION_TEXTURE2DARRAY,
            Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
            ID3DBlob,
        },
        Direct3D11::*,
        Dxgi::Common::{DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_UNKNOWN},
    },
    core::{Interface, PCSTR, s},
};

use crate::gpu::Swapchain;

const SHADERS: &str = r#"
cbuffer Quad : register(b0) {
    float4 corner[4]; // xy = NDC, zw = uv; order TL, TR, BL, BR
    float4 color;
    float4 rect;      // the quad in pixels: x, y, w, h
    float4 shape;     // x = corner radius in pixels
    float4 video_bounds; // xy = active UV maximum, z = legacy scaler
    float4 video_range;  // Y scale, Y offset, C scale, neutral C
    float4 video_matrix; // Cr->R, Cb->B, Cb->G, Cr->G
    float4 video_chroma; // xy = siting offset in luma texels, z = BT.2020 CL
};
// Local patch: the iPhone body around the screen (models.rs), drawn here so
// the window stays a plain rectangle. Everything is in phone space: mm from
// the body's top-left corner, phone upright, so turning the picture turns the
// buttons with it while the light stays above the window.
cbuffer Body : register(b1) {
    float4 to_mm[2];  // window px -> phone mm (affine rows); to_mm[0].w = mm per px
    float4 body;      // width, height, corner radius, visible frame width
    float4 screen;    // active area: x, y, w, h
    float4 style;     // screen corner radius, surface (0 matte, 1 polished, 2 brushed),
                      // profile (0 round, 1 flat), home button
    float4 tint;      // frame colour
    float4 light;     // xy: toward the light, zw: window-down (phone space, unit)
    float4 keys[6];   // side (-1 left, 1 right, +-2 Camera Control, 0 none), top, length, protrusion
};
static const float3 GLASS = float3(0.012, 0.012, 0.014);
static const float3 BACKDROP = float3(0.086, 0.086, 0.094);
struct VsOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
float sd_rrect(float2 p, float4 r, float rad) {
    float2 half_size = r.zw * 0.5;
    float2 q = abs(p - r.xy - half_size) - (half_size - rad);
    return length(max(q, 0)) + min(max(q.x, q.y), 0) - rad;
}
// Outward direction of a rounded rectangle's edge nearest to p.
float2 rrect_normal(float2 p, float4 r, float rad) {
    float2 c = r.xy + r.zw * 0.5;
    float2 q = abs(p - c) - (r.zw * 0.5 - rad);
    float2 n = (q.x > 0 && q.y > 0) ? normalize(q) : (q.x > q.y ? float2(1, 0) : float2(0, 1));
    return n * ((p - c) >= 0 ? 1.0 : -1.0);
}
VsOut vs_main(uint id : SV_VertexID) {
    VsOut o;
    o.pos = float4(corner[id].xy, 0, 1);
    o.uv = corner[id].zw;
    return o;
}
Texture2DArray<float>  tex_y  : register(t0);
Texture2DArray<float2> tex_uv : register(t1);
SamplerState smp : register(s0);
float2 active_uv(float2 uv, float2 size) {
    float2 half_texel = 0.5 / size;
    return clamp(uv, half_texel, max(half_texel, video_bounds.xy - half_texel));
}
// Coordinates are in texel-edge space: texel k occupies [k, k+1].
int axis_taps(float center, float span, int budget) {
    if (span <= 1.0) return 1;
    float lo = center - span * 0.5, hi = center + span * 0.5;
    return min(budget, (int)ceil((ceil(hi) - floor(lo)) * 0.5));
}
float2 axis_sample(float center, float span, int tap, int budget) {
    if (span <= 1.0) return float2(center, 1);
    float lo = center - span * 0.5, hi = center + span * 0.5;
    float first = floor(lo), cells = ceil(hi) - first;
    if (cells > 2 * budget) {
        // Extreme minification: bounded, uniformly spaced area quadrature.
        float step = span / budget;
        return float2(lo + (tap + 0.5) * step, 1.0 / budget);
    }
    float k = first + 2 * tap;
    float a = max(0, min(hi, k + 1) - max(lo, k));
    float b = max(0, min(hi, k + 2) - max(lo, k + 1));
    float weight = a + b;
    // Two adjacent positive weights are exactly one linear texture lookup.
    return float2(k + 0.5 + b / max(weight, 1e-8), weight / span);
}
float area_y(float2 uv, float2 span, float2 size) {
    if (all(span <= 1.0)) return tex_y.SampleLevel(smp, float3(active_uv(uv, size), 0), 0);
    float2 center = uv * size;
    int nx = axis_taps(center.x, span.x, 4), ny = axis_taps(center.y, span.y, 4);
    float value = 0;
    [loop] for (int y = 0; y < ny; ++y) {
        float2 sy = axis_sample(center.y, span.y, y, 4);
        [loop] for (int x = 0; x < nx; ++x) {
            float2 sx = axis_sample(center.x, span.x, x, 4);
            value += sx.y * sy.y * tex_y.SampleLevel(smp, float3(active_uv(float2(sx.x, sy.x) / size, size), 0), 0);
        }
    }
    return value;
}
float2 area_uv(float2 uv, float2 span, float2 size) {
    if (all(span <= 1.0)) return tex_uv.SampleLevel(smp, float3(active_uv(uv, size), 0), 0);
    float2 center = uv * size;
    int nx = axis_taps(center.x, span.x, 3), ny = axis_taps(center.y, span.y, 3);
    float2 value = 0;
    [loop] for (int y = 0; y < ny; ++y) {
        float2 sy = axis_sample(center.y, span.y, y, 3);
        [loop] for (int x = 0; x < nx; ++x) {
            float2 sx = axis_sample(center.x, span.x, x, 3);
            value += sx.y * sy.y * tex_uv.SampleLevel(smp, float3(active_uv(float2(sx.x, sy.x) / size, size), 0), 0);
        }
    }
    return value;
}
float bt2020_linear(float v) {
    return v < 0.081 ? v / 4.5 : pow((v + 0.099) / 1.099, 1.0 / 0.45);
}
float bt2020_encoded(float v) {
    return v < 0.018 ? 4.5 * v : 1.099 * pow(v, 0.45) - 0.099;
}
float4 ps_video(VsOut i) : SV_Target {
    uint w, h, n, cw, ch;
    tex_y.GetDimensions(w, h, n);
    tex_uv.GetDimensions(cw, ch, n);
    float2 ys = float2(w, h), cs = float2(cw, ch);
    float2 dx = ddx(i.uv), dy = ddy(i.uv);
    float2 cuv = i.uv + video_chroma.xy / ys;
    float y;
    float2 c;
    [branch] if (video_bounds.z < 0.5) {
        // Quarter turns keep this footprint axis-aligned in source space.
        float2 extent = abs(dx) + abs(dy);
        y = area_y(i.uv, extent * ys, ys);
        c = area_uv(cuv, extent * cs, cs);
    } else {
        // Original four-tap scaler for A/B, with the same colour and bounds.
        float footprint = max(length(dx * ys), length(dy * ys));
        if (footprint <= 1.0) {
            y = tex_y.SampleLevel(smp, float3(active_uv(i.uv, ys), 0), 0);
            c = tex_uv.SampleLevel(smp, float3(active_uv(cuv, cs), 0), 0);
        } else {
            float2 a = 0.25 * (dx + dy), b = 0.25 * (dx - dy);
            y = 0.25 * (tex_y.SampleLevel(smp, float3(active_uv(i.uv + a, ys), 0), 0)
                      + tex_y.SampleLevel(smp, float3(active_uv(i.uv - a, ys), 0), 0)
                      + tex_y.SampleLevel(smp, float3(active_uv(i.uv + b, ys), 0), 0)
                      + tex_y.SampleLevel(smp, float3(active_uv(i.uv - b, ys), 0), 0));
            c = 0.25 * (tex_uv.SampleLevel(smp, float3(active_uv(cuv + a, cs), 0), 0)
                      + tex_uv.SampleLevel(smp, float3(active_uv(cuv - a, cs), 0), 0)
                      + tex_uv.SampleLevel(smp, float3(active_uv(cuv + b, cs), 0), 0)
                      + tex_uv.SampleLevel(smp, float3(active_uv(cuv - b, cs), 0), 0));
        }
    }
    y = (y - video_range.y) * video_range.x;
    c = (c - video_range.w) * video_range.z;
    float3 rgb = float3(y + video_matrix.x * c.y,
                        y + video_matrix.z * c.x + video_matrix.w * c.y,
                        y + video_matrix.y * c.x);
    [branch] if (video_chroma.z > 0.5) {
        // BT.2020 constant luminance reconstructs G in linear light.
        rgb.r = y + c.y * (c.y <= 0 ? 1.7184 : 0.9936);
        rgb.b = y + c.x * (c.x <= 0 ? 1.9404 : 1.5816);
        rgb.g = bt2020_encoded((bt2020_linear(y) - 0.2627 * bt2020_linear(rgb.r)
                              - 0.0593 * bt2020_linear(rgb.b)) / 0.6780);
    }
    // Round the screen's corners like the phone's display: signed distance
    // to a rounded rectangle, one pixel of anti-aliasing.
    float d = sd_rrect(i.pos.xy, rect, shape.x);
    float a = saturate(0.5 - d);
    // Local patch: outside the rounded screen the body drawn underneath
    // shows through (blended), instead of painting the quad's corners.
    return float4(saturate(rgb), a);
}
// Lit metal; n is the surface normal (z toward the viewer). One light above
// the window, toward the viewer's side.
float3 metal(float3 base, float3 n, float surface) {
    float3 l = normalize(float3(light.xy * 0.8, 0.6));
    float3 h = normalize(l + float3(0, 0, 1));
    float diff = saturate(dot(n, l));
    float nh = saturate(dot(n, h));
    if (surface > 1.5) {
        // Brushed titanium: satin, a broad soft highlight.
        return base * (0.45 + 0.5 * diff) + 0.28 * pow(nh, 16) * lerp(1, base, 0.4);
    }
    if (surface > 0.5) {
        // Polished: mirrors a bright sky above and a dark floor below.
        float3 r = reflect(float3(0, 0, -1), n);
        float env = 0.3 + 0.7 * smoothstep(-0.2, 0.8, dot(r.xy, light.xy));
        return base * (0.15 + 0.75 * env) + 0.08 * env + 0.7 * pow(nh, 70);
    }
    // Anodised aluminium: matte, a colour-tinted sheen.
    return base * (0.5 + 0.45 * diff) + 0.22 * pow(nh, 10) * lerp(1, base, 0.5);
}
float hash(float x) { return frac(sin(x * 12.9898) * 43758.5453); }
// iPhone SE: Touch ID home button in the chin, earpiece and camera in the
// forehead (positions est.).
float3 home_face(float2 q, float3 face, float px) {
    float cx = body.x * 0.5;
    float2 hc = float2(cx, (screen.y + screen.w + body.y) * 0.5);
    float dh = length(q - hc) - 5.5;
    float2 hn = normalize(q - hc + 1e-5);
    float3 ring = metal(float3(0.16, 0.16, 0.17), float3(hn * 0.6, 0.8), 1);
    // Slightly concave: the side away from the light catches it.
    float3 cup = GLASS + 0.035 * saturate(0.5 - 0.5 * dot(hn, light.xy)) * saturate(1 + dh / 3);
    face = lerp(face, ring, saturate(0.5 - dh / px));
    face = lerp(face, cup, saturate(0.5 - (dh + 0.35) / px));
    float ey = screen.y * 0.5;
    float de = sd_rrect(q, float4(cx - 5, ey - 0.55, 10, 1.1), 0.55);
    face = lerp(face, float3(0.05, 0.05, 0.055), saturate(0.5 - de / px));
    float2 cam = float2(cx - 8.5, ey);
    face = lerp(face, float3(0.035, 0.035, 0.045), saturate(0.5 - (length(q - cam) - 1.2) / px));
    float glint = length(q - cam - light.xy * 0.45) - 0.28;
    return lerp(face, float3(0.3, 0.3, 0.34), 0.6 * saturate(0.5 - glint / px));
}
float4 ps_body(VsOut i) : SV_Target {
    float2 p = i.pos.xy;
    float2 q = float2(dot(to_mm[0].xy, p) + to_mm[0].z, dot(to_mm[1].xy, p) + to_mm[1].z);
    float px = to_mm[0].w;
    // Under the picture (drawn over this): nothing to work out.
    if (sd_rrect(q, screen, style.x) < -2 * px) return float4(GLASS, 1);
    float4 b = float4(0, 0, body.xy);
    float rad = body.z;
    float d = sd_rrect(q, b, rad);
    // Backdrop and the phone's shadow: soft, dropped a little toward the
    // window's bottom, plus a tight contact shadow. Fades out within the
    // window's margin.
    float drop = sd_rrect(q - light.zw * 0.35, b, rad);
    float shade = 0.55 * (1 - smoothstep(-0.5, 1.1, drop)) + 0.25 * (1 - smoothstep(0, 0.3, d));
    float3 col = BACKDROP * (1 - saturate(shade));
    // Side buttons, standing out of the frame.
    if (d > -1 && (q.x < 0.5 || q.x > body.x - 0.5)) {
        [unroll] for (int k = 0; k < 6; k++) {
            float4 key = keys[k];
            if (key.x == 0) continue;
            bool right = key.x > 0;
            float4 r = float4(right ? body.x - 1 : -key.w, key.y, key.w + 1, key.z);
            float kr = min(key.w * 0.9, key.z * 0.5);
            float dk = sd_rrect(q, r, kr);
            float kcover = saturate(0.5 - dk / px);
            if (kcover <= 0) continue;
            float tilt = lerp(1.5, 0.35, saturate(-dk / key.w));
            float3 n = float3(rrect_normal(q, r, kr) * sin(tilt), cos(tilt));
            float3 kc = abs(key.x) > 1.5
                ? metal(float3(0.10, 0.10, 0.11), n, 1)
                : metal(tint.rgb * 0.94, n, style.y);
            // Darker where it leaves the frame's cut-out.
            float rise = right ? q.x - body.x : -q.x;
            kc *= lerp(0.55, 1, saturate(rise / max(key.w * 0.4, px)));
            col = lerp(col, kc, kcover);
        }
    }
    float cover = saturate(0.5 - d / px);
    if (cover > 0) {
        float band = body.w;
        float2 n2 = rrect_normal(q, b, rad);
        float3 face;
        if (-d < band) {
            // Frame, seen from the front. Round sides curve away across the
            // whole rim; flat sides are a flat face with a small round-over.
            float t = saturate(-d / band);
            float tilt = style.z > 0.5 ? lerp(1.4, 0.06, saturate(t / 0.4)) : lerp(1.5, 0.3, t);
            face = metal(tint.rgb, float3(n2 * sin(tilt), cos(tilt)), style.y);
            if (style.y > 1.5) face *= 1 + 0.06 * (hash(floor(-d / px * 1.5)) - 0.5);
        } else {
            // Black glass. Its edge rounds over and catches the light; a
            // faint sheen runs across it toward the light.
            float inner = -d - band;
            float edge = (1 - smoothstep(0, 0.45, inner)) * saturate(dot(n2, light.xy));
            float sheen = 0.014 * saturate(dot(q / body.xy - 0.5, light.xy) * 1.4 + 0.35);
            face = GLASS + 0.09 * edge * edge + sheen;
            if (style.w > 0) face = home_face(q, face, px);
        }
        // Hairline where the glass sits in the frame.
        face *= lerp(1, 0.3, saturate(1 - abs(-d - band) / max(px, 0.08)));
        col = lerp(col, face, cover);
    }
    return float4(col, 1);
}
// Anti-aliased coverage of lo <= d <= hi; aa is d's change across a pixel.
float band(float d, float aa, float lo, float hi) {
    return saturate((d - lo) / aa + 0.5) * saturate((hi - d) / aa + 0.5);
}
float4 ps_dot(VsOut i) : SV_Target {
    float d = length(i.uv - 0.5) * 2.0;           // 0 at centre, 1 at the rim
    // Coloured = status light: filled, soft edge.
    if (!all(color.rgb > 0.99)) {
        return float4(color.rgb, color.a * saturate((1.0 - d) * 6.0));
    }
    // White = touch indicator (local patch): a white ring and a centre
    // dot, each outlined in dark, so it shows on light pages as on dark
    // ones; the inside is barely tinted.
    float aa = max(fwidth(d), 1e-4);
    float light = band(d, aa, 0.70, 0.86) + band(d, aa, -1.0, 0.17);
    float dark = band(d, aa, 0.60, 0.70) + band(d, aa, 0.86, 0.97) + band(d, aa, 0.17, 0.25);
    float core = 0.12 * band(d, aa, 0.25, 0.60);
    float a = saturate(light + 0.55 * dark + core);
    float white = (light + core) / max(light + 0.55 * dark + core, 1e-4);
    return float4(white.xxx, color.a * a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct QuadCb {
    corner: [[f32; 4]; 4],
    color: [f32; 4],
    rect: [f32; 4],
    shape: [f32; 4],
    video: VideoCb,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VideoCb {
    bounds: [f32; 4],
    range: [f32; 4],
    matrix: [f32; 4],
    chroma: [f32; 4],
}

impl VideoCb {
    fn new(uv_max: (f32, f32), colour: VideoColour, legacy: bool) -> Self {
        let (kr, kb) = match colour.matrix {
            ColourMatrix::Bt601 => (0.299, 0.114),
            ColourMatrix::Bt709 => (0.2126, 0.0722),
            ColourMatrix::Bt2020 | ColourMatrix::Bt2020Cl => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let range = match colour.range {
            ColourRange::Full => [1.0, 0.0, 1.0, 128.0 / 255.0],
            ColourRange::Limited => [255.0 / 219.0, 16.0 / 255.0, 255.0 / 224.0, 128.0 / 255.0],
        };
        // A left-sited sample is half a luma texel before the NV12 centre.
        let (cx, cy) = match colour.chroma {
            ChromaLocation::Left => (0.5, 0.0),
            ChromaLocation::TopLeft => (0.5, 0.5),
            ChromaLocation::Top => (0.0, 0.5),
            ChromaLocation::BottomLeft => (0.5, -0.5),
            ChromaLocation::Bottom => (0.0, -0.5),
            ChromaLocation::Unspecified | ChromaLocation::Center => (0.0, 0.0),
        };
        Self {
            bounds: [uv_max.0, uv_max.1, u8::from(legacy) as f32, 0.0],
            range,
            matrix: [2.0 * (1.0 - kr), 2.0 * (1.0 - kb), -2.0 * kb * (1.0 - kb) / kg, -2.0 * kr * (1.0 - kr) / kg],
            chroma: [cx, cy, u8::from(colour.matrix == ColourMatrix::Bt2020Cl) as f32, 0.0],
        }
    }
}

pub struct Renderer {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    pub swapchain: Swapchain,
    rtv: Option<ID3D11RenderTargetView>,
    back_buffer: Option<ID3D11Texture2D>,
    back_desc: D3D11_TEXTURE2D_DESC,
    vs: ID3D11VertexShader,
    ps_video: ID3D11PixelShader,
    ps_dot: ID3D11PixelShader,
    ps_body: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    legacy_scaler: bool,
    blend: ID3D11BlendState,
    cb: ID3D11Buffer,
    /// The body's constants, uploaded only when they change.
    body_cb: ID3D11Buffer,
    body: Option<Body>,
    body_cache: Option<BodyCache>,
    /// SRVs per (texture, array slice), created once per decoder surface.
    srvs: HashMap<(usize, u32), (ID3D11ShaderResourceView, ID3D11ShaderResourceView)>,
    pub size: (u32, u32),
}

struct BodyCache {
    texture: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    size: (u32, u32),
    body: Option<Body>,
}

/// What to draw this frame.
pub struct Scene<'a> {
    /// The frame around the screen (the theme's); the clear colour when no
    /// body is drawn (iPad).
    pub frame_color: [f32; 3],
    pub picture: Option<&'a DecodedPicture>,
    /// Where the picture goes, in back-buffer pixels.
    pub view: Rect,
    /// Fraction of the texture that is real content (the rest is encoder
    /// padding and decoder alignment).
    pub uv_max: (f32, f32),
    /// How the picture is turned on screen.
    pub rotation: Rotation,
    /// Radius of the screen's rounded corners, pixels.
    pub corner_radius: f64,
    /// Dots to draw over the picture: centre and radius in back-buffer
    /// pixels, and RGBA (touch indicator, connection quality).
    pub dots: Vec<(f64, f64, f64, [f32; 4])>,
    /// Local patch: the iPhone body drawn around the screen.
    pub body: Option<Body>,
}

/// The phone's body around the screen, in phone space (mm, upright): the
/// `Body` constant buffer of `ps_body`.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Body {
    pub to_mm: [[f32; 4]; 2],
    pub body: [f32; 4],
    pub screen: [f32; 4],
    pub style: [f32; 4],
    pub tint: [f32; 4],
    pub light: [f32; 4],
    pub keys: [[f32; 4]; 6],
}

impl Renderer {
    pub fn new(device: ID3D11Device, context: ID3D11DeviceContext, swapchain: Swapchain) -> Result<Self> {
        let legacy_scaler = std::env::var("MIRROR_SCALER").is_ok_and(|v| v.eq_ignore_ascii_case("bilinear"));
        tracing::info!("video scaler: {}", if legacy_scaler { "bilinear (legacy four-tap)" } else { "area" });
        unsafe {
            let vs_code = compile(s!("vs_main"), s!("vs_5_0"))?;
            let psv_code = compile(s!("ps_video"), s!("ps_5_0"))?;
            let psd_code = compile(s!("ps_dot"), s!("ps_5_0"))?;
            let psb_code = compile(s!("ps_body"), s!("ps_5_0"))?;
            let mut vs = None;
            device.CreateVertexShader(blob(&vs_code), None, Some(&mut vs))?;
            let mut ps_video = None;
            device.CreatePixelShader(blob(&psv_code), None, Some(&mut ps_video))?;
            let mut ps_dot = None;
            device.CreatePixelShader(blob(&psd_code), None, Some(&mut ps_dot))?;
            let mut ps_body = None;
            device.CreatePixelShader(blob(&psb_code), None, Some(&mut ps_body))?;

            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;

            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_ZERO,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            device.CreateBlendState(&bd, Some(&mut blend))?;

            let constants = |size: usize| -> Result<ID3D11Buffer> {
                let mut cb = None;
                device.CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: size as u32,
                        Usage: D3D11_USAGE_DYNAMIC,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut cb),
                )?;
                Ok(cb.unwrap())
            };
            let cb = constants(std::mem::size_of::<QuadCb>())?;
            let body_cb = constants(std::mem::size_of::<Body>())?;

            let mut r = Self {
                device,
                context,
                swapchain,
                rtv: None,
                back_buffer: None,
                back_desc: D3D11_TEXTURE2D_DESC::default(),
                vs: vs.unwrap(),
                ps_video: ps_video.unwrap(),
                ps_dot: ps_dot.unwrap(),
                ps_body: ps_body.unwrap(),
                sampler: sampler.unwrap(),
                legacy_scaler,
                blend: blend.unwrap(),
                cb,
                body_cb,
                body: None,
                body_cache: None,
                srvs: HashMap::new(),
                size: (0, 0),
            };
            r.create_rtv()?;
            Ok(r)
        }
    }

    fn create_rtv(&mut self) -> Result<()> {
        unsafe {
            let back: ID3D11Texture2D = self.swapchain.sc.GetBuffer(0)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            self.size = (desc.Width, desc.Height);
            let mut rtv = None;
            self.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            self.rtv = rtv;
            self.back_buffer = Some(back);
            self.back_desc = desc;
        }
        Ok(())
    }

    pub fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        if (w, h) == self.size || w == 0 || h == 0 {
            return Ok(());
        }
        self.rtv = None;
        self.back_buffer = None;
        self.body_cache = None;
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.swapchain.sc.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, self.swapchain.flags)?;
        }
        self.create_rtv()
    }

    fn create_body_cache(&mut self) -> Result<()> {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: self.back_desc.Width,
                Height: self.back_desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: self.back_desc.Format,
                SampleDesc: self.back_desc.SampleDesc,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut texture = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.unwrap();
            let mut rtv = None;
            self.device.CreateRenderTargetView(&texture, None, Some(&mut rtv))?;
            self.body_cache = Some(BodyCache { texture, rtv: rtv.unwrap(), size: self.size, body: None });
        }
        Ok(())
    }

    /// The decoder was recreated: its textures are gone.
    pub fn forget_surfaces(&mut self) {
        self.srvs.clear();
    }

    pub fn draw(&mut self, scene: &Scene) -> Result<()> {
        let rtv = self.rtv.clone().ok_or_else(|| anyhow!("no render target"))?;
        let (bw, bh) = (self.size.0 as f64, self.size.1 as f64);
        unsafe {
            let ctx = &self.context.clone();
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: bw as f32,
                Height: bh as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            // The pixel shaders read colour, rect and corner radius from it
            // too; ps_body its own constants.
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone()), Some(self.body_cb.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));

            let v = scene.view;
            let rect = [v.x as f32, v.y as f32, v.w as f32, v.h as f32];
            if let Some(b) = scene.body {
                let back = self.back_buffer.clone().ok_or_else(|| anyhow!("no back buffer"))?;
                if self.body_cache.as_ref().is_none_or(|c| c.size != self.size) {
                    self.create_body_cache()?;
                }
                if self.body_cache.as_ref().unwrap().body != Some(b) {
                    if self.body != Some(b) {
                        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                        ctx.Map(&self.body_cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
                        *(m.pData as *mut Body) = b;
                        ctx.Unmap(&self.body_cb, 0);
                        self.body = Some(b);
                    }
                    let whole = Rect { x: 0.0, y: 0.0, w: bw, h: bh };
                    let uvs = DISPLAY_CORNERS.map(|(u, v)| (u as f32, v as f32));
                    self.upload(quad(whole, bw, bh, uvs), [0.0; 4], rect, [0.0; 4], VideoCb::default())?;
                    let cache = self.body_cache.as_mut().unwrap();
                    ctx.OMSetRenderTargets(Some(&[Some(cache.rtv.clone())]), None);
                    ctx.OMSetBlendState(None, None, 0xffff_ffff);
                    ctx.PSSetShader(&self.ps_body, None);
                    ctx.Draw(4, 0);
                    cache.body = Some(b);
                }
                // Keep video and UI out of the cached body.
                ctx.OMSetRenderTargets(None, None);
                ctx.CopyResource(&back, &self.body_cache.as_ref().unwrap().texture);
            } else {
                let [r, g, b] = scene.frame_color;
                ctx.ClearRenderTargetView(&rtv, &[r, g, b, 1.0]);
            }
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);

            if let Some(picture) = scene.picture {
                let (y, uv) = self.srv_pair(&picture.texture, picture.index)?;
                // Each displayed corner samples the panel point it shows.
                let uvs = DISPLAY_CORNERS.map(|(u, v)| {
                    let (x, y) = scene.rotation.picture_to_panel(u, v);
                    (x as f32 * scene.uv_max.0, y as f32 * scene.uv_max.1)
                });
                self.upload(
                    quad(v, bw, bh, uvs), [0.0; 4], rect, [scene.corner_radius as f32, 0.0, 0.0, 0.0],
                    VideoCb::new(scene.uv_max, picture.colour, self.legacy_scaler),
                )?;
                ctx.OMSetBlendState(&self.blend, Some(&[0.0; 4]), 0xffff_ffff);
                ctx.PSSetShader(&self.ps_video, None);
                ctx.PSSetShaderResources(0, Some(&[Some(y), Some(uv)]));
                ctx.Draw(4, 0);
                ctx.PSSetShaderResources(0, Some(&[None, None]));
            }

            for &(x, y, r, color) in &scene.dots {
                let rect = Rect { x: x - r, y: y - r, w: 2.0 * r, h: 2.0 * r };
                let uvs = DISPLAY_CORNERS.map(|(u, v)| (u as f32, v as f32));
                self.upload(quad(rect, bw, bh, uvs), color, [0.0; 4], [0.0; 4], VideoCb::default())?;
                ctx.OMSetBlendState(&self.blend, Some(&[0.0; 4]), 0xffff_ffff);
                ctx.PSSetShader(&self.ps_dot, None);
                ctx.Draw(4, 0);
            }
        }
        Ok(())
    }

    fn upload(&self, corner: [[f32; 4]; 4], color: [f32; 4], rect: [f32; 4], shape: [f32; 4], video: VideoCb) -> Result<()> {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&self.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            *(m.pData as *mut QuadCb) = QuadCb { corner, color, rect, shape, video };
            self.context.Unmap(&self.cb, 0);
        }
        Ok(())
    }

    fn srv_pair(&mut self, tex: &ID3D11Texture2D, index: u32) -> Result<(ID3D11ShaderResourceView, ID3D11ShaderResourceView)> {
        let key = (tex.as_raw() as usize, index);
        if let Some(p) = self.srvs.get(&key) {
            return Ok(p.clone());
        }
        // A new decoder means new textures; don't let stale entries pile up.
        if self.srvs.len() > 64 {
            self.srvs.clear();
        }
        let make = |format| -> Result<ID3D11ShaderResourceView> {
            let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                        MostDetailedMip: 0,
                        MipLevels: 1,
                        FirstArraySlice: index,
                        ArraySize: 1,
                    },
                },
            };
            let mut srv = None;
            unsafe { self.device.CreateShaderResourceView(tex, Some(&desc), Some(&mut srv)) }
                .context("CreateShaderResourceView on the decoder texture (needs BIND_SHADER_RESOURCE)")?;
            Ok(srv.unwrap())
        };
        let pair = (make(DXGI_FORMAT_R8_UNORM)?, make(DXGI_FORMAT_R8G8_UNORM)?);
        self.srvs.insert(key, pair.clone());
        Ok(pair)
    }
}

/// Corner order of the triangle strip: TL, TR, BL, BR, as (u, v) in 0..1.
const DISPLAY_CORNERS: [(f64, f64); 4] = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];

/// Corners (NDC position + uv) of `rect` in a `bw` x `bh` back buffer, with
/// one texture coordinate per corner (in `DISPLAY_CORNERS` order).
fn quad(rect: Rect, bw: f64, bh: f64, uv: [(f32, f32); 4]) -> [[f32; 4]; 4] {
    let nx = |x: f64| (x / bw * 2.0 - 1.0) as f32;
    let ny = |y: f64| (1.0 - y / bh * 2.0) as f32;
    let (l, t, r, b) = (nx(rect.x), ny(rect.y), nx(rect.x + rect.w), ny(rect.y + rect.h));
    [[l, t, uv[0].0, uv[0].1], [r, t, uv[1].0, uv[1].1], [l, b, uv[2].0, uv[2].1], [r, b, uv[3].0, uv[3].1]]
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    unsafe {
        let mut code = None;
        let mut errors = None;
        let r = D3DCompile(
            SHADERS.as_ptr().cast(),
            SHADERS.len(),
            s!("mirror.hlsl"),
            None,
            None,
            entry,
            target,
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        );
        if let Err(e) = r {
            let msg = errors
                .map(|b: ID3DBlob| String::from_utf8_lossy(blob(&b)).into_owned())
                .unwrap_or_default();
            return Err(anyhow!("shader compile failed: {e} {msg}"));
        }
        Ok(code.unwrap())
    }
}

fn blob(b: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC},
        },
    };

    #[test]
    fn colour_constants_expand_range_and_preserve_neutral_chroma() {
        for (range, black, white) in [(ColourRange::Full, 0.0, 255.0), (ColourRange::Limited, 16.0, 235.0)] {
            for (matrix, rc, bc) in [
                (ColourMatrix::Bt601, 1.402, 1.772),
                (ColourMatrix::Bt709, 1.5748, 1.8556),
                (ColourMatrix::Bt2020, 1.4746, 1.8814),
            ] {
                let cb = VideoCb::new((1.0, 1.0), VideoColour { range, matrix, ..VideoColour::default() }, false);
                assert!(((black / 255.0 - cb.range[1]) * cb.range[0]).abs() < 1e-6);
                assert!(((white / 255.0 - cb.range[1]) * cb.range[0] - 1.0).abs() < 1e-6);
                assert_eq!((128.0 / 255.0 - cb.range[3]) * cb.range[2], 0.0);
                assert!((cb.matrix[0] - rc).abs() < 1e-6);
                assert!((cb.matrix[1] - bc).abs() < 1e-6);
            }
        }
        let cb = VideoCb::new((0.8, 0.9), VideoColour { chroma: ChromaLocation::Left, ..VideoColour::default() }, true);
        assert_eq!(cb.bounds, [0.8, 0.9, 1.0, 0.0]);
        assert_eq!(cb.chroma, [0.5, 0.0, 0.0, 0.0]);
    }

    struct TestImage {
        size: (u32, u32),
        active: (u32, u32),
        y: Vec<f32>,
        uv: Vec<[f32; 2]>,
    }

    impl TestImage {
        fn new(size: (u32, u32), active: (u32, u32)) -> Self {
            Self {
                size, active,
                y: vec![0.0; (size.0 * size.1) as usize],
                uv: vec![[128.0 / 255.0; 2]; (size.0 * size.1 / 4) as usize],
            }
        }
    }

    #[derive(Default)]
    struct TestView {
        size: (u32, u32),
        rotation: Rotation,
        colour: VideoColour,
        legacy: bool,
    }

    // Execute the production pixel shader on WARP, including sampling and readback.
    fn test_pixels(image: &TestImage, view: TestView) -> Result<Vec<[f32; 4]>> {
        unsafe {
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_FLAG(0),
                None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx),
            )?;
            let device = device.unwrap();
            let ctx = ctx.unwrap();
            let texture = |size: (u32, u32), format: DXGI_FORMAT, data: *const std::ffi::c_void, pitch: u32| -> Result<ID3D11ShaderResourceView> {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: size.0, Height: size.1, MipLevels: 1, ArraySize: 1, Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                };
                let data = D3D11_SUBRESOURCE_DATA { pSysMem: data, SysMemPitch: pitch, ..Default::default() };
                let mut tex = None;
                device.CreateTexture2D(&desc, Some(&data), Some(&mut tex))?;
                let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                    Format: format, ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2DArray: D3D11_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                    },
                };
                let mut srv = None;
                device.CreateShaderResourceView(&tex.unwrap(), Some(&srv_desc), Some(&mut srv))?;
                Ok(srv.unwrap())
            };
            let y = texture(image.size, DXGI_FORMAT_R32_FLOAT, image.y.as_ptr().cast(), image.size.0 * 4)?;
            let uv = texture((image.size.0 / 2, image.size.1 / 2), DXGI_FORMAT_R32G32_FLOAT, image.uv.as_ptr().cast(), image.size.0 * 4)?;
            let (w, h) = view.size;
            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default()
            };
            let mut target = None;
            device.CreateTexture2D(&desc, None, Some(&mut target))?;
            let target = target.unwrap();
            let mut rtv = None;
            device.CreateRenderTargetView(&target, None, Some(&mut rtv))?;
            let mut vs = None;
            let mut ps = None;
            device.CreateVertexShader(blob(&compile(s!("vs_main"), s!("vs_5_0"))?), None, Some(&mut vs))?;
            device.CreatePixelShader(blob(&compile(s!("ps_video"), s!("ps_5_0"))?), None, Some(&mut ps))?;
            let mut sampler = None;
            device.CreateSamplerState(&D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX, ..Default::default()
            }, Some(&mut sampler))?;
            let active = (image.active.0 as f32 / image.size.0 as f32, image.active.1 as f32 / image.size.1 as f32);
            let uvs = DISPLAY_CORNERS.map(|(u, v)| {
                let (u, v) = view.rotation.picture_to_panel(u, v);
                (u as f32 * active.0, v as f32 * active.1)
            });
            let rect = Rect { x: 0.0, y: 0.0, w: w as f64, h: h as f64 };
            let cb = QuadCb {
                corner: quad(rect, w as f64, h as f64, uvs), color: [0.0; 4],
                rect: [0.0, 0.0, w as f32, h as f32], shape: [0.0; 4],
                video: VideoCb::new(active, view.colour, view.legacy),
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: (&cb as *const QuadCb).cast(), ..Default::default() };
            let mut buffer = None;
            device.CreateBuffer(&D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<QuadCb>() as u32, Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default()
            }, Some(&data), Some(&mut buffer))?;
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() }]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&vs.unwrap(), None);
            ctx.PSSetShader(&ps.unwrap(), None);
            ctx.VSSetConstantBuffers(0, Some(&[buffer.clone()]));
            ctx.PSSetConstantBuffers(0, Some(&[buffer]));
            ctx.PSSetSamplers(0, Some(&[sampler]));
            ctx.PSSetShaderResources(0, Some(&[Some(y), Some(uv)]));
            ctx.OMSetRenderTargets(Some(&[rtv]), None);
            ctx.Draw(4, 0);
            ctx.OMSetRenderTargets(None, None);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut readback = None;
            device.CreateTexture2D(&desc, None, Some(&mut readback))?;
            let readback = readback.unwrap();
            ctx.CopyResource(&readback, &target);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let mut pixels = Vec::with_capacity((w * h) as usize);
            for row in 0..h {
                let ptr = mapped.pData.cast::<u8>().add((row * mapped.RowPitch) as usize).cast::<[f32; 4]>();
                pixels.extend_from_slice(std::slice::from_raw_parts(ptr, w as usize));
            }
            ctx.Unmap(&readback, 0);
            Ok(pixels)
        }
    }

    #[test]
    fn area_shader_matches_pixel_overlap_at_fractional_scales_and_all_rotations() -> Result<()> {
        let mut image = TestImage::new((24, 24), (20, 20));
        for y in 0..20 {
            for x in 0..20 {
                image.y[y * 24 + x] = if (x + 3 * y) % 7 < 2 { 1.0 } else { 0.0 };
            }
        }
        for (ow, oh) in [(3, 3), (5, 5), (6, 6), (8, 8), (10, 10), (20, 20), (32, 32), (5, 32), (32, 5)] {
            for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
                let pixels = test_pixels(&image, TestView { size: (ow, oh), rotation, ..Default::default() })?;
                let (sw, sh) = if matches!(rotation, Rotation::R90 | Rotation::R270) { (oh, ow) } else { (ow, oh) };
                for y in 0..oh {
                    for x in 0..ow {
                        let (u, v) = rotation.picture_to_panel((x as f64 + 0.5) / ow as f64, (y as f64 + 0.5) / oh as f64);
                        let center = (u * 20.0, v * 20.0);
                        let weight = |k: usize, c: f64, span: f64| {
                            if span <= 1.0 {
                                (1.0 - (k as f64 + 0.5 - c).abs()).max(0.0)
                            } else {
                                ((c + span / 2.0).min(k as f64 + 1.0) - (c - span / 2.0).max(k as f64)).max(0.0) / span
                            }
                        };
                        let mut expected = 0.0;
                        let mut total = 0.0;
                        for sy in 0..20 {
                            for sx in 0..20 {
                                // Clamping extends edge texels during magnification.
                                let cx = center.0.clamp(0.5, 19.5);
                                let cy = center.1.clamp(0.5, 19.5);
                                let w = weight(sx, cx, 20.0 / sw as f64) * weight(sy, cy, 20.0 / sh as f64);
                                expected += image.y[sy * 24 + sx] as f64 * w;
                                total += w;
                            }
                        }
                        assert!((total - 1.0).abs() < 1e-5);
                        let actual = pixels[(y * ow + x) as usize];
                        for channel in &actual[..3] {
                            // D3D linear samplers quantize subtexel positions to 8 fractional bits.
                            assert!((*channel as f64 - expected).abs() < 0.004, "size={ow}x{oh} rotation={rotation:?} pixel=({x},{y}) actual={actual:?} expected={expected}");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn video_shader_clamps_padding_and_expands_limited_range_in_both_scalers() -> Result<()> {
        for (range, black, white) in [(ColourRange::Full, 0.0, 255.0), (ColourRange::Limited, 16.0, 235.0)] {
            for code in [black, white, 128.0] {
                let mut image = TestImage::new((32, 32), (20, 20));
                image.y.fill(1.0 - code / 255.0);
                image.uv.fill([0.0, 1.0]);
                for y in 0..20 {
                    for x in 0..20 { image.y[y * 32 + x] = code / 255.0; }
                }
                for y in 0..10 {
                    for x in 0..10 { image.uv[y * 16 + x] = [128.0 / 255.0; 2]; }
                }
                for legacy in [false, true] {
                    // Includes bounded extreme minification and enlargement.
                    for output in [1, 6, 32] {
                        let pixels = test_pixels(&image, TestView {
                            size: (output, output), legacy,
                            colour: VideoColour { range, chroma: ChromaLocation::Left, ..VideoColour::default() },
                            ..Default::default()
                        })?;
                        let expected = ((code - black) / (white - black)).clamp(0.0, 1.0);
                        for pixel in pixels {
                            for channel in &pixel[..3] { assert!((channel - expected).abs() < 2e-4, "{pixel:?} != {expected}"); }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn video_shader_reconstructs_colour_for_each_signalled_matrix() -> Result<()> {
        let rgb = [0.8_f32, 0.3, 0.1];
        for (matrix, kr, kb) in [
            (ColourMatrix::Bt601, 0.299, 0.114),
            (ColourMatrix::Bt709, 0.2126, 0.0722),
            (ColourMatrix::Bt2020, 0.2627, 0.0593),
            (ColourMatrix::Bt2020Cl, 0.2627, 0.0593),
        ] {
            let (y, cb, cr) = if matrix == ColourMatrix::Bt2020Cl {
                let linear = |v: f32| if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) };
                let l = kr * linear(rgb[0]) + (1.0 - kr - kb) * linear(rgb[1]) + kb * linear(rgb[2]);
                let y = if l < 0.018 { l * 4.5 } else { 1.099 * l.powf(0.45) - 0.099 };
                (y, (rgb[2] - y) / 1.9404, (rgb[0] - y) / 0.9936)
            } else {
                let y = kr * rgb[0] + (1.0 - kr - kb) * rgb[1] + kb * rgb[2];
                (y, (rgb[2] - y) / (2.0 * (1.0 - kb)), (rgb[0] - y) / (2.0 * (1.0 - kr)))
            };
            for range in [ColourRange::Full, ColourRange::Limited] {
                let (ys, yo, cs) = if range == ColourRange::Limited { (219.0 / 255.0, 16.0 / 255.0, 224.0 / 255.0) } else { (1.0, 0.0, 1.0) };
                let mut image = TestImage::new((8, 8), (8, 8));
                image.y.fill(y * ys + yo);
                image.uv.fill([cb * cs + 128.0 / 255.0, cr * cs + 128.0 / 255.0]);
                let pixels = test_pixels(&image, TestView { size: (2, 2), colour: VideoColour { range, matrix, ..Default::default() }, ..Default::default() })?;
                for pixel in pixels {
                    for channel in 0..3 {
                        assert!((pixel[channel] - rgb[channel]).abs() < 2e-4, "matrix={matrix:?} range={range:?} pixel={pixel:?}");
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn chroma_uses_its_own_footprint_and_signalled_siting_after_rotation() -> Result<()> {
        let mut image = TestImage::new((8, 8), (8, 8));
        image.y.fill(0.5);
        for y in 0..4 {
            for x in 0..4 {
                image.uv[y * 4 + x] = [128.0 / 255.0 + if (x + y) % 2 == 0 { 0.1 } else { -0.1 }, 128.0 / 255.0];
            }
        }
        let axis_weights = |center: f64, span: f64| -> Vec<(usize, f64)> {
            let (lo, hi) = if span <= 1.0 { (center - 0.5, center + 0.5) } else { (center - span / 2.0, center + span / 2.0) };
            let first = lo.floor() as i32;
            let last = hi.ceil() as i32;
            (first..last).map(|k| {
                let weight = if span <= 1.0 {
                    (1.0 - (center - (k as f64 + 0.5)).abs()).max(0.0)
                } else {
                    (hi.min(k as f64 + 1.0) - lo.max(k as f64)).max(0.0) / span
                };
                (k.clamp(0, 3) as usize, weight)
            }).collect()
        };
        for output in [3, 6] {
            for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
                for chroma in [ChromaLocation::Center, ChromaLocation::Left] {
                    let pixels = test_pixels(&image, TestView {
                        size: (output, output), rotation, colour: VideoColour { chroma, ..VideoColour::default() }, ..Default::default()
                    })?;
                    for y in 0..output {
                        for x in 0..output {
                            let (u, v) = rotation.picture_to_panel((x as f64 + 0.5) / output as f64, (y as f64 + 0.5) / output as f64);
                            let wx = axis_weights(u * 4.0 + if chroma == ChromaLocation::Left { 0.25 } else { 0.0 }, 4.0 / output as f64);
                            let wy = axis_weights(v * 4.0, 4.0 / output as f64);
                            let mut cb = 0.0;
                            for &(sy, yw) in &wy {
                                for &(sx, xw) in &wx { cb += (image.uv[sy * 4 + sx][0] - 128.0 / 255.0) as f64 * xw * yw; }
                            }
                            let actual = pixels[(y * output + x) as usize];
                            assert!((actual[0] - 0.5).abs() < 2e-4);
                            assert!((actual[1] as f64 - (0.5 - 0.187324 * cb)).abs() < 0.004);
                            assert!((actual[2] as f64 - (0.5 + 1.8556 * cb)).abs() < 0.004, "{rotation:?} {chroma:?} size={output} pixel=({x},{y}) actual={actual:?}");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn shaders_compile() {
        for (entry, target) in [
            (s!("vs_main"), s!("vs_5_0")),
            (s!("ps_video"), s!("ps_5_0")),
            (s!("ps_dot"), s!("ps_5_0")),
            (s!("ps_body"), s!("ps_5_0")),
        ] {
            if let Err(e) = compile(entry, target) {
                panic!("{e:#}");
            }
        }
        assert_eq!(std::mem::size_of::<Body>() % 16, 0, "constant buffers are float4s");
        assert_eq!(std::mem::size_of::<QuadCb>() % 16, 0, "constant buffers are float4s");
    }
}
