use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuPreference {
    Auto,
    Integrated,
    Discrete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoInterop {
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoDecoder {
    Auto,
    D3d12va,
    Vulkan,
    #[serde(rename = "vulkan_direct")]
    VulkanDirect,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub video_path: String,
    pub mask_path: String,
    pub gpu_preference: GpuPreference,
    pub video_interop: VideoInterop,
    pub prefer_vulkan: bool,
    pub video_decoder: VideoDecoder,
    pub warmup_frames: u32,
    pub fps_cap: u32,
    pub fps_battery: u32,
    pub fps_background: u32,
    pub pause_on_fullscreen: bool,
    pub pause_on_maximized: bool,
    pub auto_pause_when_covered: bool,

    pub vfx_master: bool,
    pub abyss_darkness: f32,
    pub contrast_punch: f32,
    pub motion_turbulence: f32,
    pub rogue_ai_arc: bool,
    pub blackwall_scan: f32,
    pub server_leds: f32,

    pub audio_reactive: bool,
    pub audio_on_battery: bool,
    pub audio_sensitivity: f32,

    pub sandevistan_mode: bool,
    pub sandevistan_threshold: f32,

    pub parallax_amount: f32,
    pub idle_breath: bool,
    pub mouse_sensitivity: f32,
    pub smoothing: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            video_path: "bg_4k.webm".to_string(),
            mask_path: "vfx_masks.png".to_string(),
            gpu_preference: GpuPreference::Auto,
            video_interop: VideoInterop::Auto,
            prefer_vulkan: false,
            video_decoder: VideoDecoder::Auto,
            warmup_frames: 150,
            fps_cap: 120,
            fps_battery: 60,
            fps_background: 30,
            pause_on_fullscreen: true,
            pause_on_maximized: true,
            auto_pause_when_covered: false,

            vfx_master: true,
            abyss_darkness: 46.0,
            contrast_punch: 55.0,
            motion_turbulence: 0.0,
            rogue_ai_arc: true,
            blackwall_scan: 60.0,
            server_leds: 60.0,

            audio_reactive: true,
            audio_on_battery: false,
            audio_sensitivity: 65.0,

            sandevistan_mode: false,
            sandevistan_threshold: 55.0,

            parallax_amount: 42.0,
            idle_breath: true,
            mouse_sensitivity: 70.0,
            smoothing: 7.0,
        }
    }
}

pub struct ConfigWatcher {
    path: PathBuf,
    last_mod: Option<SystemTime>,
    last_check: Instant,
    pub cfg: AppConfig,
}

impl ConfigWatcher {
    pub fn load(base_dir: &Path) -> Self {
        let path = base_dir.join("blackwall.toml");
        let last_mod = fs::metadata(&path).and_then(|m| m.modified()).ok();
        let cfg = fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str::<AppConfig>(&s).ok())
            .unwrap_or_default();
        Self {
            path,
            last_mod,
            last_check: Instant::now(),
            cfg,
        }
    }

    pub fn poll_reload(&mut self) -> bool {
        if self.last_check.elapsed().as_millis() < 500 {
            return false;
        }
        self.last_check = Instant::now();
        let mod_time = fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if mod_time.is_some() && mod_time != self.last_mod {
            if let Ok(text) = fs::read_to_string(&self.path) {
                if let Ok(parsed) = toml::from_str::<AppConfig>(&text) {
                    self.cfg = parsed;
                    self.last_mod = mod_time;
                    return true;
                }
            }
        }
        false
    }
}

pub fn resolve_asset(base_dir: &Path, rel_or_abs: &str) -> PathBuf {
    let p = PathBuf::from(rel_or_abs);
    if p.is_absolute() && p.exists() {
        return p;
    }
    let candidate = base_dir.join(&p);
    if candidate.exists() {
        return candidate;
    }
    // Fallback: original Wallpaper Engine workshop directory
    let workshop_fallback = PathBuf::from(
        r"C:\Program Files (x86)\Steam\steamapps\workshop\content\431960\3857647544",
    )
    .join(&p);
    if workshop_fallback.exists() {
        return workshop_fallback;
    }
    candidate
}
