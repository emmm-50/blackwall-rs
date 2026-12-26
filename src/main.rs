#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod config;
mod renderer;
mod video;

#[cfg_attr(windows, path = "windows/window.rs")]
#[cfg_attr(target_os = "linux", path = "linux/window.rs")]
mod window;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use audio::{spawn_audio_thread, AudioLevels};
use config::{resolve_asset, ConfigWatcher};
use renderer::Renderer;
use video::{spawn_video_thread, VideoShared};

type AppResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct WindowEvents {
    close: bool,
    resize: Option<(u32, u32)>,
    key: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunMode {
    #[cfg(windows)]
    WallpaperEngine,
    Windowed,
    Standalone,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForegroundState {
    Desktop,
    Windowed,
    Maximized,
    Fullscreen,
}

fn main() -> AppResult<()> {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    let mode = if args.iter().any(|a| a == "--windowed") {
        RunMode::Windowed
    } else if args.iter().any(|a| a == "--standalone") {
        RunMode::Standalone
    } else {
        RunMode::WallpaperEngine
    };
    #[cfg(target_os = "linux")]
    let mode = {
        const USAGE: &str = "Usage: blackwall-rs [--windowed | --standalone]";
        match args.get(1).map(String::as_str) {
            Some("-h" | "--help") => {
                println!("{USAGE}\nDefaults to windowed preview. Desktop mode requires X11.");
                return Ok(());
            }
            None => RunMode::Windowed,
            Some("--windowed") if args.len() == 2 => RunMode::Windowed,
            Some("--standalone") if args.len() == 2 => RunMode::Standalone,
            _ => return Err(USAGE.into()),
        }
    };

    let base_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let mut cfg_watcher = ConfigWatcher::load(&base_dir);
    let video_path = resolve_asset(&base_dir, &cfg_watcher.cfg.video_path);
    let mask_path = resolve_asset(&base_dir, &cfg_watcher.cfg.mask_path);

    #[cfg(target_os = "linux")]
    if !video_path.is_file() {
        return Err(format!(
            "Video not found: {}. Set video_path in {}/blackwall.toml",
            video_path.display(),
            base_dir.display()
        )
        .into());
    }

    let (mut window, cw, ch) = window::Window::new(mode)?;
    let mut renderer = Renderer::new(window.target(), cw, ch, &mask_path);

    let video_shared = Arc::new(VideoShared::new());
    spawn_video_thread(video_path, Arc::clone(&video_shared));

    let audio_levels = Arc::new(AudioLevels::new());
    let audio_paused = Arc::new(AtomicBool::new(!cfg_watcher.cfg.audio_reactive));
    let audio_stop = Arc::new(AtomicBool::new(false));
    spawn_audio_thread(
        Arc::clone(&audio_levels),
        Arc::clone(&audio_paused),
        Arc::clone(&audio_stop),
    );

    let mut manual_pause = false;
    let mut fg_state = ForegroundState::Desktop;
    let mut rendered_video_frames: u32 = 0;
    let mut last_cover_check = Instant::now();
    let mut last_frame_time = Instant::now();
    let mut next_deadline = Instant::now();

    loop {
        let events = window.poll()?;
        if events.close {
            break;
        }
        if video_shared.stop.load(Ordering::Relaxed) {
            return Err("Video decoder stopped".into());
        }
        if let Some((rw, rh)) = events.resize {
            renderer.resize(rw, rh);
        }

        match events.key {
            0x1B => break,                                                    // VK_ESCAPE
            0x56 => cfg_watcher.cfg.vfx_master = !cfg_watcher.cfg.vfx_master, // 'V'
            0x53 => renderer.sim.trigger_sandevistan(),                       // 'S'
            0x4D => {
                // 'M'
                cfg_watcher.cfg.motion_turbulence = if cfg_watcher.cfg.motion_turbulence > 1.0 {
                    0.0
                } else {
                    65.0
                };
            }
            0x50 => manual_pause = !manual_pause, // 'P'
            _ => {}
        }

        cfg_watcher.poll_reload();

        // Classify every 200 ms. Wait for real frames before allowing an automatic pause.
        if mode != RunMode::Windowed && last_cover_check.elapsed().as_millis() >= 200 {
            last_cover_check = Instant::now();
            fg_state = window.foreground();
        } else if mode == RunMode::Windowed {
            fg_state = ForegroundState::Desktop;
        }

        let cfg = &cfg_watcher.cfg;
        let auto_paused = if mode == RunMode::Windowed || rendered_video_frames < 5 {
            false
        } else {
            match fg_state {
                ForegroundState::Fullscreen => {
                    cfg.pause_on_fullscreen || cfg.auto_pause_when_covered
                }
                ForegroundState::Maximized => cfg.pause_on_maximized || cfg.auto_pause_when_covered,
                ForegroundState::Windowed => cfg.fps_background == 0,
                ForegroundState::Desktop => false,
            }
        };

        let paused = manual_pause || auto_paused;
        video_shared.paused.store(paused, Ordering::Relaxed);
        audio_paused.store(paused || !cfg.audio_reactive, Ordering::Relaxed);

        if paused {
            last_frame_time = Instant::now();
            next_deadline = Instant::now();
            thread::sleep(Duration::from_millis(80));
            continue;
        }

        let now = Instant::now();
        if now < next_deadline {
            let remain = next_deadline - now;
            #[cfg(windows)]
            if remain > Duration::from_millis(2) {
                thread::sleep(remain - Duration::from_millis(1));
            }
            #[cfg(target_os = "linux")]
            thread::sleep(remain.min(Duration::from_millis(10)));
            continue;
        }

        let dt = (now - last_frame_time).as_secs_f32();
        last_frame_time = now;

        let (mx, my) = window.cursor();
        let raw_audio = audio_levels.get();
        if renderer.render(dt, cfg, mx, my, raw_audio, &video_shared) {
            rendered_video_frames = rendered_video_frames.saturating_add(1);
        }

        let target_fps = match fg_state {
            ForegroundState::Desktop => cfg.fps_cap,
            _ => cfg.fps_background.min(cfg.fps_cap),
        }
        .clamp(10, 240) as f64;
        let interval = Duration::from_secs_f64(1.0 / target_fps);
        next_deadline = (next_deadline + interval).max(Instant::now());
    }

    video_shared.stop.store(true, Ordering::Relaxed);
    audio_stop.store(true, Ordering::Relaxed);
    Ok(())
}
