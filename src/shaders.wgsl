// Antigravity · Gemini Ti-22 — Confronting the Blackwall (Native Rust + wgpu/WGSL)
// 1:1 faithful port of all 3 WebGL2 passes + zero-overhead GPU BT.709 NV12 -> RGB decode.

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    // v_uv matches WebGL2 convention: (0,0) = bottom-left, (1,1) = top-right
    @location(0) v_uv: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    let p = positions[vid];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.v_uv = p * 0.5 + 0.5;
    return out;
}

// ============================================================================
// Shared NV12 BT.709 Video Sampling Helper
// tex_uv has (0,0) = top-left, (1,1) = bottom-right
// ============================================================================
fn sample_nv12(
    y_tex: texture_2d<f32>,
    uv_tex: texture_2d<f32>,
    samp: sampler,
    tex_uv: vec2<f32>,
    uv_scale: vec2<f32>,
) -> vec3<f32> {
    let clamped = clamp(tex_uv, vec2<f32>(0.0), vec2<f32>(1.0)) * uv_scale;
    let y_raw = textureSampleLevel(y_tex, samp, clamped, 0.0).r;
    let cbcr = textureSampleLevel(uv_tex, samp, clamped, 0.0).rg;

    // BT.709 studio-range (limited 16..235 / 16..240) NV12 -> RGB
    let y = max(0.0, (y_raw - 0.0627451) * 1.16438356);
    let u = cbcr.x - 0.5;
    let v = cbcr.y - 0.5;

    let r = y + 1.792741 * v;
    let g = y - 0.213249 * u - 0.532909 * v;
    let b = y + 2.112402 * u;
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}

// ============================================================================
// Pass 1A: Downsample & copy current NV12 video frame into 480x270 prev_tex
// ============================================================================
struct CopyUniforms {
    uv_scale: vec2<f32>,
    _pad: vec2<f32>,
};

@group(0) @binding(0) var copy_y_tex: texture_2d<f32>;
@group(0) @binding(1) var copy_uv_tex: texture_2d<f32>;
@group(0) @binding(2) var copy_samp: sampler;
@group(0) @binding(3) var<uniform> copy_u: CopyUniforms;

@fragment
fn fs_copy(in: VsOut) -> @location(0) vec4<f32> {
    // Store top-left oriented image matching WebGL's prevTex layout
    let suv = vec2<f32>(in.v_uv.x, 1.0 - in.v_uv.y);
    let rgb = sample_nv12(copy_y_tex, copy_uv_tex, copy_samp, suv, copy_u.uv_scale);
    return vec4<f32>(rgb, 1.0);
}

// ============================================================================
// Pass 1B: Real-Time Temporal Motion Momentum FBO (480x270)
// ============================================================================
struct MotionUniforms {
    uv_scale: vec2<f32>,
    has_prev: f32,
    decay: f32,
};

@group(0) @binding(0) var mot_y_tex: texture_2d<f32>;
@group(0) @binding(1) var mot_uv_tex: texture_2d<f32>;
@group(0) @binding(2) var mot_prev_tex: texture_2d<f32>;
@group(0) @binding(3) var mot_mom_prev_tex: texture_2d<f32>;
@group(0) @binding(4) var mot_samp: sampler;
@group(0) @binding(5) var<uniform> mot_u: MotionUniforms;

@fragment
fn fs_motion(in: VsOut) -> @location(0) vec4<f32> {
    // in.v_uv: (0,0) bottom-left, (1,1) top-right
    // In wgpu render targets, fragment y=0 is top, so tex_uv = (v_uv.x, 1 - v_uv.y)
    let tex_uv = vec2<f32>(in.v_uv.x, 1.0 - in.v_uv.y);

    let curr = sample_nv12(mot_y_tex, mot_uv_tex, mot_samp, tex_uv, mot_u.uv_scale);
    let prev = textureSampleLevel(mot_prev_tex, mot_samp, tex_uv, 0.0).rgb;
    let mom_prev = textureSampleLevel(mot_mom_prev_tex, mot_samp, tex_uv, 0.0).rg;

    let px = vec2<f32>(1.0 / 480.0, 1.0 / 270.0);
    let d0 = length(curr - prev);
    let d1 = length(
        sample_nv12(mot_y_tex, mot_uv_tex, mot_samp, tex_uv + vec2<f32>(px.x, 0.0), mot_u.uv_scale)
        - textureSampleLevel(mot_prev_tex, mot_samp, tex_uv + vec2<f32>(px.x, 0.0), 0.0).rgb
    );
    let d2 = length(
        sample_nv12(mot_y_tex, mot_uv_tex, mot_samp, tex_uv - vec2<f32>(px.x, 0.0), mot_u.uv_scale)
        - textureSampleLevel(mot_prev_tex, mot_samp, tex_uv - vec2<f32>(px.x, 0.0), 0.0).rgb
    );
    let d3 = length(
        sample_nv12(mot_y_tex, mot_uv_tex, mot_samp, tex_uv + vec2<f32>(0.0, px.y), mot_u.uv_scale)
        - textureSampleLevel(mot_prev_tex, mot_samp, tex_uv + vec2<f32>(0.0, px.y), 0.0).rgb
    );
    let d4 = length(
        sample_nv12(mot_y_tex, mot_uv_tex, mot_samp, tex_uv - vec2<f32>(0.0, px.y), mot_u.uv_scale)
        - textureSampleLevel(mot_prev_tex, mot_samp, tex_uv - vec2<f32>(0.0, px.y), 0.0).rgb
    );
    let d = (d0 * 2.0 + d1 + d2 + d3 + d4) / 6.0;

    let raw_mom = smoothstep(0.022, 0.145, d) * mot_u.has_prev;
    let fluid = max(raw_mom * 0.92 + mom_prev.r * 0.20, mom_prev.r * mot_u.decay);
    let sharp = max(raw_mom, mom_prev.g * 0.72);
    return vec4<f32>(clamp(fluid, 0.0, 1.0), clamp(sharp, 0.0, 1.0), 0.0, 1.0);
}

// ============================================================================
// Pass 2: Main Blackwall Compositor & Optical VFX Shader
// ============================================================================
struct MainUniforms {
    res: vec2<f32>,
    mouse: vec2<f32>,
    uv_scale: vec2<f32>,
    time: f32,
    parallax: f32,

    idle_breath: f32,
    vfx_master: f32,
    turbulence: f32,
    rogue_arc: f32,

    blackwall_scan: f32,
    server_leds: f32,
    audio_bass: f32,
    audio_mid: f32,

    audio_high: f32,
    arc_burst: f32,
    arc_seed: f32,
    abyss_dark: f32,

    contrast_punch: f32,
    sandy_phase: f32,
    _pad0: f32,
    _pad1: f32,

    // 32 wave bins packed into 8 vec4s for 16-byte WGSL uniform alignment
    wave_bins: array<vec4<f32>, 8>,
};

@group(0) @binding(0) var main_y_tex: texture_2d<f32>;
@group(0) @binding(1) var main_uv_tex: texture_2d<f32>;
@group(0) @binding(2) var main_mask_tex: texture_2d<f32>;
@group(0) @binding(3) var main_motion_tex: texture_2d<f32>;
@group(0) @binding(4) var main_samp: sampler;
@group(0) @binding(5) var<uniform> u: MainUniforms;

fn get_wave_bin(idx: i32) -> f32 {
    let clamped = clamp(idx, 0, 31);
    let v = u.wave_bins[clamped / 4];
    let rem = clamped % 4;
    if (rem == 0) { return v.x; }
    if (rem == 1) { return v.y; }
    if (rem == 2) { return v.z; }
    return v.w;
}

fn sample_wave(h_norm: f32) -> f32 {
    let x = clamp(h_norm, 0.0, 1.0) * 31.0;
    let i0 = i32(floor(x));
    let i1 = min(31, i0 + 1);
    let f = fract(x);
    let s = f * f * (3.0 - 2.0 * f);
    return mix(get_wave_bin(i0), get_wave_bin(i1), s);
}

fn hash11(p_in: f32) -> f32 {
    var p = fract(p_in * 0.1031);
    p = p * (p + 33.33);
    p = p * (p + p);
    return fract(p);
}

fn hash21(p_in: vec2<f32>) -> f32 {
    var p = fract(p_in * vec2<f32>(123.34, 456.21));
    p = p + dot(p, p + 45.32);
    return fract(p.x * p.y);
}

fn noise1(x: f32) -> f32 {
    let i = floor(x);
    let f = fract(x);
    let s = f * f * (3.0 - 2.0 * f);
    return mix(hash11(i), hash11(i + 1.0), s);
}

fn cover_uv(uv: vec2<f32>, res: vec2<f32>, vid_aspect: f32) -> vec2<f32> {
    let screen_aspect = res.x / max(1.0, res.y);
    var c = uv - 0.5;
    if (screen_aspect > vid_aspect) {
        c.y = c.y * (vid_aspect / screen_aspect);
    } else {
        c.x = c.x * (screen_aspect / vid_aspect);
    }
    return c + 0.5;
}

fn parallax_uv(uv: vec2<f32>) -> vec2<f32> {
    let p = u.parallax;
    var breath = vec2<f32>(0.0);
    if (u.idle_breath > 0.5) {
        breath = vec2<f32>(sin(u.time * 0.38) * 0.0022, cos(u.time * 0.27) * 0.0016);
    }
    let m = u.mouse * p * 0.0145 + breath;
    var zoom = 1.0 + p * 0.032;
    if (u.idle_breath > 0.5) {
        zoom = zoom + 0.004;
    }
    if (u.sandy_phase >= 0.0) {
        let s_kick = (1.0 - smoothstep(0.0, 0.16, u.sandy_phase)) * 0.042;
        let s_hold = smoothstep(0.0, 0.14, u.sandy_phase) * (1.0 - smoothstep(4.60, 4.98, u.sandy_phase)) * 0.022;
        zoom = zoom + s_kick + s_hold;
    }
    let c = (uv - 0.5) / zoom;
    let tilt = 1.0 + c.x * u.mouse.x * p * 0.018 + c.y * u.mouse.y * p * 0.012;
    let out_uv = c * tilt + 0.5 + m;
    return clamp(out_uv, vec2<f32>(0.001), vec2<f32>(0.999));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let base_uv = cover_uv(in.v_uv, u.res, 16.0 / 9.0);
    let uv = parallax_uv(base_uv);
    // Top-left origin for textures (matches HTML video/image coordinates exactly!)
    let tex_uv = vec2<f32>(uv.x, 1.0 - uv.y);

    let mask = textureSampleLevel(main_mask_tex, main_samp, tex_uv, 0.0);
    let mot_sample = textureSampleLevel(main_motion_tex, main_samp, tex_uv, 0.0).rg;
    let mom_fluid = mot_sample.r;
    let mom_sharp = mot_sample.g;

    // ------------------------------------------------------------------
    // 1. BASE SAMPLE + SUBTLE MOTION-DRIVEN BLACKWALL DATA TURBULENCE
    // ------------------------------------------------------------------
    let turb_strength = u.vfx_master * u.turbulence * mask.a;
    let live_mom = smoothstep(0.07, 0.72, mom_fluid) * turb_strength;

    let band_y = floor(tex_uv.y * 270.0);
    let t_quant = floor(u.time * 18.0);
    let band_rand = hash21(vec2<f32>(band_y, t_quant));
    let fine_rand = hash21(vec2<f32>(floor(tex_uv.x * 240.0), band_y + t_quant * 7.0));

    let glitch_gate = smoothstep(0.76, 0.97, band_rand) * live_mom;
    let micro_shift = (band_rand - 0.5) * 0.0042 * glitch_gate * (1.0 + u.audio_bass * 0.65);

    var final_uv = tex_uv;
    if (mask.r > 0.05 && u.vfx_master > 0.5 && u.blackwall_scan > 0.01) {
        let haze_x = sin(tex_uv.y * 52.0 - u.time * 2.2) * 0.00038 * mask.r * u.blackwall_scan;
        let haze_uv = vec2<f32>(clamp(tex_uv.x + haze_x, 0.001, 0.999), tex_uv.y);
        if (textureSampleLevel(main_mask_tex, main_samp, haze_uv, 0.0).r > 0.15) {
            final_uv = haze_uv;
        }
    }

    var col = sample_nv12(main_y_tex, main_uv_tex, main_samp, final_uv, u.uv_scale);

    if (live_mom > 0.004) {
        let r_uv = vec2<f32>(clamp(final_uv.x + micro_shift + 0.0012 * live_mom, 0.001, 0.999), final_uv.y);
        let b_uv = vec2<f32>(clamp(final_uv.x - micro_shift * 0.6, 0.001, 0.999), final_uv.y);
        let r_split = sample_nv12(main_y_tex, main_uv_tex, main_samp, r_uv, u.uv_scale).r;
        let b_split = sample_nv12(main_y_tex, main_uv_tex, main_samp, b_uv, u.uv_scale).b;

        let scan_micro = 0.5 + 0.5 * sin(tex_uv.y * 920.0 + u.time * 22.0 + band_rand * 6.28);
        let data_fleck = smoothstep(0.955, 0.995, fine_rand) * (0.45 + 0.55 * mom_sharp);
        let void_cut = smoothstep(0.94, 0.99, hash21(vec2<f32>(floor(tex_uv.x * 160.0), band_y + t_quant * 13.0))) * glitch_gate;

        var split_col = vec3<f32>(
            mix(col.r, r_split, 0.34 * live_mom),
            col.g * (1.0 - 0.06 * glitch_gate),
            mix(col.b, b_split, 0.18 * live_mom),
        );
        split_col = split_col * (1.0 - 0.24 * void_cut);

        let crimson_turbulence = vec3<f32>(0.92, 0.05, 0.13) * (
            live_mom * scan_micro * 0.068 +
            glitch_gate * 0.085 +
            data_fleck * live_mom * 0.24
        ) * (1.0 + u.audio_bass * 0.45 + u.audio_high * 0.30);

        col = split_col + crimson_turbulence;
    }

    // ------------------------------------------------------------------
    // 2. BLACKWALL MONOLITH — UPWARD TIDAL WAVE + 26 RISING 1PX EMBERS
    // ------------------------------------------------------------------
    if (mask.r > 0.01 && u.vfx_master > 0.5 && u.blackwall_scan > 0.01) {
        let s_amt = u.blackwall_scan * mask.r;
        let h_norm = clamp((0.665 - tex_uv.y) / 0.665, 0.0, 1.0);
        let height_atten = mix(1.0, 0.42, smoothstep(0.15, 0.98, h_norm));

        let tidal_wave = sample_wave(h_norm);
        let slow_tide = pow(0.5 + 0.5 * sin(h_norm * 6.28318 * 1.15 - u.time * 0.85), 2.4);
        let rib_luma = smoothstep(0.28, 0.72, col.r);
        let combined_wave = (slow_tide * 0.48 + tidal_wave * 0.92) * height_atten;

        let wave_col = mix(vec3<f32>(0.96, 0.05, 0.12), vec3<f32>(1.0, 0.28, 0.32), clamp(combined_wave * 0.55, 0.0, 1.0));
        col = col + wave_col * s_amt * (0.055 + 0.21 * combined_wave) * (0.45 + 0.55 * rib_luma);

        var ember_glow = 0.0;
        var ember_white = 0.0;
        for (var i = 0; i < 26; i = i + 1) {
            let fi = f32(i);
            let col_rand = hash11(fi * 17.31 + 2.7);
            let spd = 0.032 + hash11(fi * 9.47 + 0.9) * 0.055;
            let phase = fract(hash11(fi * 31.13 + 5.1) + u.time * spd);
            let ey = mix(0.665, 0.015, phase);
            let x_center = mix(0.312, 0.348, phase);
            let x_half_w = mix(0.022, 0.044, phase);
            let sway = sin(u.time * (0.7 + hash11(fi * 5.3) * 1.1) + fi * 4.2) * 0.0032;
            let ex = x_center + (col_rand - 0.5) * 2.0 * x_half_w + sway;

            let d_px = (tex_uv - vec2<f32>(ex, ey)) * vec2<f32>(1920.0, 1080.0);
            let d_core = length(d_px * vec2<f32>(1.0, 0.58));
            let sz = 1.05 + hash11(fi * 11.9) * 1.05;
            let life_fade = smoothstep(0.0, 0.14, phase) * smoothstep(1.0, 0.78, phase);
            let shimmer = 0.55 + 0.45 * sin(u.time * (2.0 + hash11(fi * 7.1) * 3.0) + fi * 3.7);
            let dot_val = exp(-d_core * d_core / (sz * sz)) * life_fade * shimmer;

            if (hash11(fi * 23.1) > 0.72) {
                ember_white = ember_white + dot_val;
            } else {
                ember_glow = ember_glow + dot_val;
            }
        }
        let ember_boost = 0.85 + 0.55 * u.audio_mid + 0.75 * u.audio_high;
        let ember_mask = smoothstep(0.10, 0.45, mask.r) * u.blackwall_scan;
        col = col + (vec3<f32>(1.0, 0.12, 0.20) * ember_glow * 0.82 + vec3<f32>(1.0, 0.80, 0.84) * ember_white * 0.78) * ember_mask * ember_boost;
    }

    // ------------------------------------------------------------------
    // 3. NATIVE SERVER-CANYON PINPOINT LEDs + RANGEFINDER PULSE (mask.g)
    // ------------------------------------------------------------------
    if (mask.g > 0.01 && u.vfx_master > 0.5 && u.server_leds > 0.01) {
        let cell = floor(tex_uv * vec2<f32>(260.0, 146.0));
        let ph = hash21(cell) * 6.28318;
        let spd = 0.7 + hash21(cell + 19.7) * 2.4;
        let twinkle = pow(0.5 + 0.5 * sin(u.time * spd + ph), 3.5);

        let y_line = mix(294.0 / 1080.0, 405.0 / 1080.0, clamp(tex_uv.x / (555.0 / 1920.0), 0.0, 1.0));
        let on_line = smoothstep(0.016, 0.003, abs(tex_uv.y - y_line)) * step(tex_uv.x, 565.0 / 1920.0);
        let line_pulse = pow(0.5 + 0.5 * sin(tex_uv.x * 48.0 - u.time * 3.8), 6.0);

        let led_tint = mix(vec3<f32>(0.75, 0.88, 1.0), vec3<f32>(1.0, 0.10, 0.16), smoothstep(0.05, 0.22, col.r - 0.5 * (col.g + col.b)));
        let audio_spark = 1.0 + u.audio_mid * 0.65 + u.audio_high * 0.90;
        col = col + led_tint * mask.g * u.server_leds * (0.24 * twinkle + 0.55 * on_line * line_pulse) * audio_spark;
    }

    // ------------------------------------------------------------------
    // 4. BACK WAIST-BELT ROGUE-AI BLACKWALL MICRO-LIGHTNING (mask.b)
    // ------------------------------------------------------------------
    if (mask.b > 0.01 && u.vfx_master > 0.5 && u.rogue_arc > 0.5 && u.arc_burst > 0.01) {
        let p_px = tex_uv * vec2<f32>(1920.0, 1080.0);
        let a_px = vec2<f32>(1194.0, 566.0);
        let b_px = vec2<f32>(1322.0, 656.0);
        let ab = b_px - a_px;
        let ab_len = length(ab);
        let t_dir = ab / ab_len;
        let n_dir = vec2<f32>(-t_dir.y, t_dir.x);

        let rel = p_px - a_px;
        let s = dot(rel, t_dir) / ab_len;
        let n = dot(rel, n_dir);

        if (s > -0.08 && s < 1.08 && abs(n) < 28.0) {
            let seg_fade = smoothstep(-0.05, 0.12, s) * smoothstep(1.05, 0.85, s);
            let seed_t = u.arc_seed * 17.3;
            let j1 = (noise1(s * 9.0 + seed_t) - 0.5) * 11.5;
            let j2 = (noise1(s * 23.0 + seed_t * 2.3) - 0.5) * 5.2;
            let j3 = (noise1(s * 54.0 + seed_t * 5.1) - 0.5) * 2.0;
            let arc_center = j1 + j2 + j3;

            let b_center = arc_center + (noise1(s * 16.0 + seed_t * 3.7) - 0.5) * 9.0;
            let b_mask = smoothstep(0.25, 0.45, s) * smoothstep(0.88, 0.62, s) * step(0.45, hash11(u.arc_seed * 3.1));

            let d_main = abs(n - arc_center);
            let d_branch = abs(n - b_center);

            let core = exp(-d_main * d_main * 0.72) + 0.55 * b_mask * exp(-d_branch * d_branch * 0.95);
            let halo = exp(-d_main * 0.24) * 0.42 + 0.22 * b_mask * exp(-d_branch * 0.30);

            let bite_diff = abs(n - arc_center - 2.4);
            let black_bite = exp(-bite_diff * bite_diff * 0.45) * mask.b * u.arc_burst * seg_fade;
            col = col * (1.0 - 0.72 * black_bite);

            let sp_cell = floor(p_px * 0.45);
            let sp_rand = hash21(sp_cell + floor(u.arc_seed * 29.0));
            let spark_dot = smoothstep(0.984, 0.998, sp_rand) * smoothstep(16.0, 2.0, d_main);

            let arc_weight = mask.b * u.arc_burst * seg_fade;
            let arc_col =
                vec3<f32>(1.0, 0.42, 0.48) * core * 1.45 +
                vec3<f32>(1.0, 0.04, 0.11) * halo * 1.15 +
                vec3<f32>(1.0, 0.18, 0.24) * spark_dot * 1.35;
            col = col + arc_col * arc_weight;
        }
    }

    // ------------------------------------------------------------------
    // 5. WHISPER-FINE DRIFTING SUBTERRANEAN DUST MOTES
    // ------------------------------------------------------------------
    if (u.vfx_master > 0.5) {
        var dust_accum = 0.0;
        for (var i = 0; i < 16; i = i + 1) {
            let fi = f32(i);
            let sp = vec2<f32>(
                fract(hash11(fi * 13.7 + 1.1) + u.time * (0.008 + hash11(fi * 3.1) * 0.012)),
                fract(hash11(fi * 29.3 + 4.7) + u.time * (0.003 + hash11(fi * 7.9) * 0.006)),
            );
            if (sp.x < 0.22) { continue; }
            let delta = (tex_uv - sp) * vec2<f32>(16.0 / 9.0, 1.0);
            let dist = length(delta);
            let sz = 0.0010 + hash11(fi * 5.3) * 0.0014;
            let tw = 0.45 + 0.55 * sin(u.time * (1.2 + hash11(fi * 9.1) * 2.0) + fi * 2.1);
            dust_accum = dust_accum + smoothstep(sz, 0.0, dist) * tw * 0.22;
        }
        col = col + vec3<f32>(0.84, 0.90, 1.0) * dust_accum * (0.65 + 0.35 * u.audio_mid);
    }

    // ------------------------------------------------------------------
    // 6. HIGH-CONTRAST CHIAROSCURO DARK GRADE
    // ------------------------------------------------------------------
    if (u.abyss_dark > 0.005 || u.contrast_punch > 0.005) {
        let d = u.abyss_dark;
        let c = u.contrast_punch;
        var g_col = max(col, vec3<f32>(0.0));
        let lum = dot(g_col, vec3<f32>(0.2126, 0.7152, 0.0722));
        let red_pop = smoothstep(0.08, 0.30, g_col.r - 0.5 * (g_col.g + g_col.b));

        let shadow_mask = 1.0 - smoothstep(0.08, 0.58, lum);
        let toe_factor = 1.0 - shadow_mask * (0.44 * d) * (1.0 - 0.55 * red_pop);
        g_col = g_col * toe_factor;

        if (c > 0.005) {
            let l2 = max(1e-4, dot(g_col, vec3<f32>(0.2126, 0.7152, 0.0722)));
            let pivot = 0.44;
            let power = 1.0 + 0.58 * c;
            let l_low = pivot * pow(clamp(l2 / pivot, 0.0, 1.0), power);
            let l_high = 1.0 - (1.0 - pivot) * pow(clamp((1.0 - l2) / (1.0 - pivot), 0.0, 1.0), 1.0 + 0.34 * c);
            var l_s = l_high;
            if (l2 < pivot) { l_s = l_low; }
            l_s = clamp(l_s * (1.0 + smoothstep(0.55, 0.96, l2) * 0.10 * c), 0.0, 1.0);
            g_col = g_col * (l_s / l2);
            let l_final = dot(g_col, vec3<f32>(0.2126, 0.7152, 0.0722));
            g_col = mix(vec3<f32>(l_final), g_col, 1.0 + 0.14 * c);
        }

        let deep_trough = smoothstep(0.24, 0.03, lum);
        g_col = mix(g_col, g_col * vec3<f32>(0.88, 0.92, 1.00), deep_trough * 0.32 * d);
        col = g_col;
    }

    // Cinema edge vignette
    let vc = base_uv - 0.5;
    let vig = 1.0 - dot(vc, vc) * (0.14 + 0.18 * u.abyss_dark);
    col = col * clamp(vig, 0.72, 1.0);

    // ------------------------------------------------------------------
    // 7. SANDEVISTAN OVERDRIVE (5s Impact -> Inverted Slow-Mo -> Katana Cut)
    // ------------------------------------------------------------------
    if (u.sandy_phase >= 0.0) {
        let sp = u.sandy_phase;
        let p_a = vec2<f32>(vc.x * 1.7778, vc.y);
        let d_n = p_a.x * (-0.4540) + p_a.y * (-0.8910);
        let d_t = p_a.x * (0.8910)  + p_a.y * (-0.4540);
        let abs_dn = abs(d_n);

        let l_orig = dot(col, vec3<f32>(0.2126, 0.7152, 0.0722));
        let inv_l = clamp((1.0 - l_orig - 0.5) * 1.34 + 0.52, 0.0, 1.0);
        let inv_mono = vec3<f32>(inv_l * 0.96, inv_l * 0.985, inv_l * 1.00);
        let red_sig = clamp((col.r - 0.5 * (col.g + col.b) - 0.06) * 2.8, 0.0, 1.0);
        let inv_raw = clamp((1.0 - col - 0.5) * 1.25 + 0.52, vec3<f32>(0.0), vec3<f32>(1.0));
        var inv_col = mix(inv_mono, inv_raw, red_sig * 0.84);

        let r_edge = length(p_a);
        let periph = smoothstep(0.55, 1.15, r_edge);
        inv_col = mix(inv_col, inv_col * vec3<f32>(0.92, 0.98, 1.04) + vec3<f32>(0.0, 0.06, 0.09), periph * 0.45);

        if (sp < 0.18) {
            let imp = 1.0 - smoothstep(0.055, 0.175, sp);
            let bw_ink = smoothstep(0.29, 0.44, l_orig);
            let ink_col = mix(vec3<f32>(0.98, 0.99, 1.0), vec3<f32>(0.02, 0.03, 0.05), bw_ink);
            let ang = atan2(p_a.y, p_a.x);
            let rays = pow(0.5 + 0.5 * sin(ang * 44.0 + floor(sp * 45.0) * 1.7), 6.0);
            let ray_mask = smoothstep(0.24, 0.68, r_edge) * rays * imp;
            var impact_frame = mix(ink_col, vec3<f32>(0.03, 0.04, 0.06), ray_mask * 0.85);
            let init_flash = exp(-abs_dn * abs_dn * 1800.0) * (1.0 - smoothstep(0.02, 0.12, sp)) * 1.8;
            impact_frame = impact_frame + vec3<f32>(1.0, 0.18, 0.28) * init_flash;
            col = mix(inv_col, impact_frame, imp);
        } else if (sp < 4.46) {
            col = inv_col;
        } else {
            if (sp < 4.60) {
                let s_u = clamp((sp - 4.46) / 0.13, 0.0, 1.0);
                let e_u = 1.0 - pow(1.0 - s_u, 3.0);
                let head_t = -1.05 + 2.10 * e_u;
                let behind = smoothstep(head_t + 0.04, head_t - 0.03, d_t);
                let core_b = exp(-abs_dn * abs_dn * 2600.0) * behind * 2.2;
                let halo_b = exp(-abs_dn * 42.0) * behind * 0.85;
                col = inv_col + vec3<f32>(1.0, 0.92, 0.95) * core_b + vec3<f32>(1.0, 0.08, 0.18) * halo_b;
            } else {
                let w_u = clamp((sp - 4.60) / 0.38, 0.0, 1.0);
                let cut_dist = 0.86 * (1.0 - pow(w_u, 1.85));
                let in_inv = smoothstep(cut_dist + 0.003, cut_dist - 0.003, abs_dn);
                let echo_outer = max(0.0, cut_dist - 0.014);
                let echo_inner = max(0.0, cut_dist - 0.014 - 0.055 * (1.0 - w_u));
                let in_echo = smoothstep(echo_inner - 0.002, echo_inner + 0.002, abs_dn) * smoothstep(echo_outer + 0.002, echo_outer - 0.002, abs_dn);

                let normal_col = col;
                var out_c = mix(normal_col, inv_col, in_inv);
                out_c = mix(
                    out_c,
                    vec3<f32>(0.04, 0.05, 0.08) * (1.0 - l_orig) + vec3<f32>(0.95, 0.12, 0.22) * (0.25 + 0.55 * red_sig),
                    in_echo * 0.55 * (1.0 - w_u),
                );

                let edge_d = abs(abs_dn - cut_dist);
                let bev_fade = 1.0 - smoothstep(0.86, 1.0, w_u);
                let bev_core = exp(-edge_d * edge_d * 3200.0) * 1.9 * bev_fade;
                let bev_halo = exp(-edge_d * 58.0) * 0.72 * bev_fade;
                out_c = out_c + vec3<f32>(1.0, 0.88, 0.92) * bev_core + vec3<f32>(1.0, 0.08, 0.17) * bev_halo;

                let snap_flash = exp(-abs_dn * abs_dn * 1800.0) * smoothstep(4.92, 4.97, sp) * (1.0 - smoothstep(4.97, 5.00, sp)) * 1.6;
                out_c = out_c + vec3<f32>(1.0, 0.22, 0.30) * snap_flash;
                col = out_c;
            }
        }
    }

    return vec4<f32>(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
