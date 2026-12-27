use bytemuck::{Pod, Zeroable};
use crate::config::AppConfig;
use std::fs::File;
use std::path::Path;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub(crate) struct MainUniforms {
    res: [f32; 2],
    mouse: [f32; 2],
    uv_scale: [f32; 2],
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

    wave_bins: [[f32; 4]; 8],
    particles: Particles,
}

// Bin particles in the same post-parallax UV space as the mask. The two
// bitsets per tile preserve the original composite order and overlapping dots.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Particles {
    dust: [[f32; 4]; 16],
    embers: [[f32; 4]; 26],
    tiles: [[u32; 4]; 256],
}

impl Particles {
    fn mark(&mut self, x: f32, y: f32, rx: f32, ry: f32, channel: usize, i: usize) {
        let tile = |uv: f32| ((uv * 16.0) as usize).min(15);
        for row in tile(y - ry)..=tile(y + ry) {
            for col in tile(x - rx)..=tile(x + rx) {
                self.tiles[row * 16 + col][channel] |= 1 << i;
            }
        }
    }

    fn at(time: f32, cfg: &AppConfig) -> Self {
        fn hash(x: f32) -> f32 {
            let p = (x * 0.1031).fract();
            let p = p * (p + 33.33);
            (p * (p + p)).fract()
        }
        fn fade(x: f32) -> f32 {
            let x = x.clamp(0.0, 1.0);
            x * x * (3.0 - 2.0 * x)
        }
        let mut p = Self::zeroed();
        if !cfg.vfx_master {
            return p;
        }
        for i in 0..p.dust.len() {
            let f = i as f32;
            let x = (hash(f * 13.7 + 1.1) + time * (0.008 + hash(f * 3.1) * 0.012)).fract();
            if x < 0.22 { continue; }
            let y = (hash(f * 29.3 + 4.7) + time * (0.003 + hash(f * 7.9) * 0.006)).fract();
            let size = 0.001 + hash(f * 5.3) * 0.0014;
            let twinkle = 0.45 + 0.55 * (time * (1.2 + hash(f * 9.1) * 2.0) + f * 2.1).sin();
            p.dust[i] = [x, y, size, twinkle * 0.22];
            p.mark(x, y, size * 9.0 / 16.0, size, 0, i);
        }
        if cfg.blackwall_scan <= 1.0 { return p; }
        for i in 0..p.embers.len() {
            let f = i as f32;
            let speed = 0.032 + hash(f * 9.47 + 0.9) * 0.055;
            let phase = (hash(f * 31.13 + 5.1) + time * speed).fract();
            let y = 0.665 - 0.65 * phase;
            let sway = (time * (0.7 + hash(f * 5.3) * 1.1) + f * 4.2).sin() * 0.0032;
            let x = 0.312 + 0.036 * phase
                + (hash(f * 17.31 + 2.7) - 0.5) * 0.044 * (1.0 + phase) + sway;
            let size = 1.05 + hash(f * 11.9) * 1.05;
            let life = fade(phase / 0.14) * fade((1.0 - phase) / 0.22);
            let shimmer = 0.55 + 0.45 * (time * (2.0 + hash(f * 7.1) * 3.0) + f * 3.7).sin();
            let sign = if hash(f * 23.1) > 0.72 { -1.0 } else { 1.0 };
            p.embers[i] = [x, y, -1.0 / (size * size), sign * life * shimmer];
            // Beyond five radii the Gaussian contributes less than 1.4e-11.
            p.mark(x, y, 5.0 * size / 1920.0, 5.0 * size / (1080.0 * 0.58), 1, i);
        }
        p
    }
}

pub struct SimulationState {
    pub sim_time: f32,
    pub sm_mx: f32,
    pub sm_my: f32,
    pub sm_bass: f32,
    pub sm_mid: f32,
    pub sm_high: f32,
    pub prev_bass: f32,
    pub prev_raw_bass: f32,
    pub bass_avg: f32,

    pub next_arc_time: f32,
    pub arc_end_time: f32,
    pub arc_seed: f32,
    pub audio_arc_trigger: f32,

    pub sandy_active: bool,
    pub sandy_elapsed: f32,
    pub sandy_cooldown: f32,

    pub wave_bins: [f32; 32],
    pub wave_accum_dt: f32,
    pub rng_state: u32,
}

impl SimulationState {
    pub fn new() -> Self {
        Self {
            sim_time: 0.0,
            sm_mx: 0.0,
            sm_my: 0.0,
            sm_bass: 0.0,
            sm_mid: 0.0,
            sm_high: 0.0,
            prev_bass: 0.0,
            prev_raw_bass: 0.0,
            bass_avg: 0.08,

            next_arc_time: 2.4,
            arc_end_time: 0.0,
            arc_seed: 1.0,
            audio_arc_trigger: 0.0,

            sandy_active: false,
            sandy_elapsed: 0.0,
            sandy_cooldown: 0.0,

            wave_bins: [0.0; 32],
            wave_accum_dt: 0.0,
            rng_state: 0x5A17_9C23,
        }
    }

    fn next_rand(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        (x as f32) / (u32::MAX as f32)
    }

    pub fn trigger_sandevistan(&mut self) {
        self.sandy_active = true;
        self.sandy_elapsed = 0.0;
        self.sandy_cooldown = 0.0;
    }
}

pub(crate) fn load_png_rgba(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let file = File::open(path).ok()?;
    let mut decoder = png::Decoder::new(file);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in bytes.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };
    Some((info.width, info.height, rgba))
}

impl SimulationState {
    pub(crate) fn uniforms(&mut self, dt: f32, cfg: &AppConfig, target_mx: f32, target_my: f32,
        raw_audio: (f32, f32, f32), size: (u32,u32)) -> (MainUniforms, f32) {
        let dt = dt.clamp(0.001, 0.05);
        let sens_mouse = (cfg.mouse_sensitivity / 100.0).clamp(0.0, 1.0);
        let smoothing = (cfg.smoothing / 100.0).clamp(0.02, 0.30);

        // Smooth mouse damping
        let damp = 1.0 - (-dt * (3.5 + (0.32 - smoothing) * 28.0)).exp();
        self.sm_mx += (target_mx * sens_mouse - self.sm_mx) * damp;
        self.sm_my += (target_my * sens_mouse - self.sm_my) * damp;

        let (b_in, m_in, h_in) = if cfg.audio_reactive {
            raw_audio
        } else {
            (0.0, 0.0, 0.0)
        };

        // Sandevistan Dual-Gate Audio Impact Detector + Timeline
        let mut sandy_phase = -1.0f32;
        let mut time_scale = 1.0f32;
        if self.sandy_active {
            self.sandy_elapsed += dt;
            if self.sandy_elapsed >= 5.0 {
                self.sandy_active = false;
                self.sandy_elapsed = 0.0;
                self.sandy_cooldown = 8.0;
                sandy_phase = -1.0;
                time_scale = 1.0;
            } else {
                sandy_phase = self.sandy_elapsed;
                if self.sandy_elapsed < 0.15 {
                    time_scale = 1.0 - (self.sandy_elapsed / 0.15) * 0.76;
                } else if self.sandy_elapsed < 4.58 {
                    time_scale = 0.24;
                } else {
                    time_scale =
                        0.24 + ((self.sandy_elapsed - 4.58) / 0.36).min(1.0) * 0.76;
                }
            }
        } else if cfg.sandevistan_mode {
            if self.sandy_cooldown > 0.0 {
                self.sandy_cooldown = (self.sandy_cooldown - dt).max(0.0);
            }
            self.bass_avg += (b_in - self.bass_avg) * (dt * 0.65).min(1.0);
            let raw_delta = b_in - self.prev_raw_bass;
            let th = (cfg.sandevistan_threshold / 100.0).clamp(0.1, 1.0);
            let abs_min = 0.14 + 0.34 * th;
            let surge_ratio = 1.45 + 0.75 * th;
            let delta_min = 0.045 + 0.105 * th;
            if cfg.audio_reactive
                && self.sandy_cooldown <= 0.0
                && b_in > abs_min
                && b_in > self.bass_avg.max(0.05) * surge_ratio
                && raw_delta > delta_min
            {
                self.sandy_active = true;
                self.sandy_elapsed = 0.0;
                sandy_phase = 0.0;
            }
        }
        self.prev_raw_bass = b_in;


        let sim_dt = dt * time_scale;
        self.sim_time += sim_dt;
        let t = self.sim_time;

        let audio_sens = if cfg.audio_reactive {
            cfg.audio_sensitivity / 100.0
        } else {
            0.0
        };
        self.sm_bass += ((b_in * 2.4 * audio_sens).min(1.2) - self.sm_bass) * (dt * 16.0).min(1.0);
        self.sm_mid += ((m_in * 2.2 * audio_sens).min(1.2) - self.sm_mid) * (dt * 12.0).min(1.0);
        self.sm_high += ((h_in * 2.6 * audio_sens).min(1.2) - self.sm_high) * (dt * 18.0).min(1.0);

        let bass_delta = self.sm_bass - self.prev_bass;
        self.prev_bass = self.sm_bass;
        if cfg.audio_reactive
            && (bass_delta > 0.14 || self.sm_high > 0.58)
            && t > self.arc_end_time + 0.55
        {
            self.audio_arc_trigger = 1.0;
        }

        // Stochastic Rogue-AI waist-belt micro-lightning envelope
        let mut arc_burst = 0.0f32;
        if t >= self.next_arc_time || self.audio_arc_trigger > 0.5 {
            let dur = if self.audio_arc_trigger > 0.5 {
                0.15
            } else {
                0.14 + self.next_rand() * 0.16
            };
            self.arc_end_time = t + dur;
            self.next_arc_time = self.arc_end_time + 3.6 + self.next_rand() * 4.2;
            self.audio_arc_trigger = 0.0;
        }
        if t < self.arc_end_time {
            let step_id = (t * 26.0).floor();
            let flk = (((step_id * 12.9898).sin() * 43758.5453) % 1.0 + 1.0) % 1.0;
            arc_burst = if flk > 0.28 { 0.55 + 0.45 * flk } else { 0.12 };
            self.arc_seed = step_id * 0.73 + 3.1;
        }

        // Physical 32-stage upward tidal propagation buffer
        self.wave_accum_dt += sim_dt;
        let step_sec = 0.065;
        while self.wave_accum_dt >= step_sec {
            self.wave_accum_dt -= step_sec;
            for i in (1..32).rev() {
                self.wave_bins[i] =
                    self.wave_bins[i - 1] * 0.972 + self.wave_bins[i] * 0.015;
            }
            let idle_pulse = (0.5 + 0.5 * (t * (6.28318 / 7.5)).sin()).powf(3.2) * 0.28;
            let bass_inject = (self.sm_bass * 1.10).min(1.15);
            self.wave_bins[0] = (idle_pulse + bass_inject).min(1.25);
        }

        // Pack wave_bins into 8 vec4s
        let mut packed_waves = [[0.0f32; 4]; 8];
        for i in 0..8 {
            packed_waves[i] = [
                self.wave_bins[i * 4],
                self.wave_bins[i * 4 + 1],
                self.wave_bins[i * 4 + 2],
                self.wave_bins[i * 4 + 3],
            ];
        }

        let main_u = MainUniforms {
            res: [size.0 as f32, size.1 as f32],
            mouse: [self.sm_mx, self.sm_my],
            uv_scale: [1.0, 1.0],
            time: t,
            parallax: cfg.parallax_amount / 100.0,
            idle_breath: if cfg.idle_breath { 1.0 } else { 0.0 },
            vfx_master: if cfg.vfx_master { 1.0 } else { 0.0 },
            turbulence: cfg.motion_turbulence / 100.0,
            rogue_arc: if cfg.rogue_ai_arc { 1.0 } else { 0.0 },
            blackwall_scan: cfg.blackwall_scan / 100.0,
            server_leds: cfg.server_leds / 100.0,
            audio_bass: self.sm_bass,
            audio_mid: self.sm_mid,
            audio_high: self.sm_high,
            arc_burst,
            arc_seed: self.arc_seed,
            abyss_dark: cfg.abyss_darkness / 100.0,
            contrast_punch: cfg.contrast_punch / 100.0,
            sandy_phase,
            _pad0: 0.0,
            _pad1: 0.0,
            wave_bins: packed_waves,
            particles: Particles::at(t, cfg),
        };
        (main_u, time_scale)
    }
}
