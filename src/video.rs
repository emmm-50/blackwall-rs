use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

#[cfg(windows)]
#[path = "windows/video.rs"]
mod backend;
#[cfg(target_os = "linux")]
#[path = "linux/video.rs"]
mod backend;

pub use backend::spawn_video_thread;

pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    #[cfg(windows)]
    nv12: Vec<u8>,
    #[cfg(target_os = "linux")]
    nv12: ffmpeg_next::frame::Video,
    #[cfg(target_os = "linux")]
    converted: bool,
    pub pts_sec: f64,
    pub seq: u64,
}

impl VideoFrame {
    #[cfg(windows)]
    pub fn planes(&self) -> [(&[u8], u32); 2] {
        let (y, uv) = self
            .nv12
            .split_at(self.width as usize * self.height as usize);
        [(y, self.width), (uv, self.width)]
    }

    #[cfg(target_os = "linux")]
    pub fn planes(&self) -> [(&[u8], u32); 2] {
        [0, 1].map(|i| (self.nv12.data(i), self.nv12.stride(i) as u32))
    }
}

pub struct VideoShared {
    pub latest: Mutex<Option<VideoFrame>>,
    pub recycle: Mutex<Option<VideoFrame>>,
    pub paused: AtomicBool,
    pub stop: AtomicBool,
    pub playback_rate: AtomicU32, // f32 bits
}

impl VideoShared {
    pub fn new() -> Self {
        Self {
            latest: Mutex::new(None),
            recycle: Mutex::new(None),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            playback_rate: AtomicU32::new(1.0f32.to_bits()),
        }
    }

    pub fn set_playback_rate(&self, rate: f32) {
        self.playback_rate
            .store(rate.clamp(0.1, 4.0).to_bits(), Ordering::Relaxed);
    }

    pub fn recycle_frame(&self, frame: VideoFrame) {
        if let Ok(mut g) = self.recycle.lock() {
            *g = Some(frame);
        }
    }
}
