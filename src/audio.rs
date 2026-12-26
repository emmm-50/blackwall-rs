use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[cfg(windows)]
#[path = "windows/audio.rs"]
mod backend;
#[cfg(target_os = "linux")]
#[path = "linux/audio.rs"]
mod backend;

const FFT_SIZE: usize = 256;

pub struct AudioLevels {
    bass: AtomicU32,
    mid: AtomicU32,
    high: AtomicU32,
}

impl AudioLevels {
    pub fn new() -> Self {
        Self {
            bass: AtomicU32::new(0.0f32.to_bits()),
            mid: AtomicU32::new(0.0f32.to_bits()),
            high: AtomicU32::new(0.0f32.to_bits()),
        }
    }

    pub fn get(&self) -> (f32, f32, f32) {
        (
            f32::from_bits(self.bass.load(Ordering::Relaxed)),
            f32::from_bits(self.mid.load(Ordering::Relaxed)),
            f32::from_bits(self.high.load(Ordering::Relaxed)),
        )
    }

    fn set(&self, b: f32, m: f32, h: f32) {
        self.bass.store(b.to_bits(), Ordering::Relaxed);
        self.mid.store(m.to_bits(), Ordering::Relaxed);
        self.high.store(h.to_bits(), Ordering::Relaxed);
    }
}

pub fn spawn_audio_thread(
    levels: Arc<AudioLevels>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    thread::Builder::new()
        .name("audio-loopback".into())
        .spawn(move || {
            let mut warned = false;
            while !stop.load(Ordering::Relaxed) {
                if paused.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(80));
                    continue;
                }
                let result = backend::run_loopback(&levels, &paused, &stop);
                levels.set(0.0, 0.0, 0.0);
                if let Err(err) = result {
                    if !warned {
                        eprintln!("System audio monitor unavailable, retrying: {err}");
                        warned = true;
                    }
                }
                if !paused.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(2));
                }
            }
        })
        .ok();
}

struct Spectrum {
    hann: [f32; FFT_SIZE],
}

impl Spectrum {
    fn new() -> Self {
        let mut hann = [0.0f32; FFT_SIZE];
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos());
        }

        Self { hann }
    }

    fn analyze(&self, ring: &[f32; FFT_SIZE], ring_pos: usize, levels: &AudioLevels) {
        let mut re = [0.0f32; FFT_SIZE];
        let mut im = [0.0f32; FFT_SIZE];
        for i in 0..FFT_SIZE {
            let idx = (ring_pos + i) & (FFT_SIZE - 1);
            re[i] = ring[idx] * self.hann[i];
        }
        fft_radix2(&mut re, &mut im);

        // Compute 64 spectrum bins matching index.html's bass/mid/high layout
        let mut b = 0.0f32;
        let mut m = 0.0f32;
        let mut h = 0.0f32;
        let norm = 1.0 / (FFT_SIZE as f32 * 0.25);
        for i in 0..64 {
            let k = i + 1; // skip DC bin
            let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() * norm;
            let v = mag.clamp(0.0, 1.5);
            if i < 6 {
                b += v;
            } else if (8..28).contains(&i) {
                m += v;
            } else if (32..58).contains(&i) {
                h += v;
            }
        }
        let raw_bass = ((b / 6.0) - 0.014).max(0.0);
        let raw_mid = ((m / 20.0) - 0.010).max(0.0);
        let raw_high = ((h / 26.0) - 0.008).max(0.0);
        levels.set(raw_bass, raw_mid, raw_high);
    }
}

fn fft_radix2(re: &mut [f32; FFT_SIZE], im: &mut [f32; FFT_SIZE]) {
    let n = FFT_SIZE;
    // Bit-reversal permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // Cooley-Tukey butterflies
    let mut len = 2usize;
    while len <= n {
        let ang = -2.0 * PI / len as f32;
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();
        let half = len >> 1;
        let mut i = 0;
        while i < n {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
            i += len;
        }
        len <<= 1;
    }
}
