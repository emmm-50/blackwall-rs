use std::f32::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::core::GUID;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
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
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("wasapi-loopback".into())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                if paused.load(Ordering::Acquire) {
                    thread::park();
                    continue;
                }
                let _ = run_loopback(&levels, &paused, &stop);
                levels.set(0.0, 0.0, 0.0);
                if !stop.load(Ordering::Acquire) && !paused.load(Ordering::Acquire) {
                    thread::park_timeout(Duration::from_secs(2));
                }
            }
        })
        .expect("Could not start audio thread")
}

fn run_loopback(
    levels: &Arc<AudioLevels>,
    paused: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = run_loopback_inner(levels, paused, stop);
        CoUninitialize();
        result
    }
}

unsafe fn run_loopback_inner(
    levels: &Arc<AudioLevels>,
    paused: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) -> windows::core::Result<()> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

    let mix_fmt_ptr = audio_client.GetMixFormat()?;
    if mix_fmt_ptr.is_null() {
        return Ok(());
    }
    let wf = *mix_fmt_ptr;
    let channels = wf.nChannels.max(1) as usize;
    let bits = wf.wBitsPerSample;
    let is_float = if wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if wf.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
        let ext = *(mix_fmt_ptr as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    } else {
        false
    };

    // 50ms buffer duration in 100ns units
    let hns_duration: i64 = 500_000;
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK,
        hns_duration,
        0,
        mix_fmt_ptr as *const WAVEFORMATEX,
        None,
    );
    CoTaskMemFree(Some(mix_fmt_ptr as *const _));
    init_res?;

    let capture: IAudioCaptureClient = audio_client.GetService()?;
    audio_client.Start()?;

    let mut ring = [0.0f32; FFT_SIZE];
    let mut ring_pos = 0usize;
    let mut hann = [0.0f32; FFT_SIZE];
    for (i, w) in hann.iter_mut().enumerate() {
        *w = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos());
    }

    let mut re = [0.0f32; FFT_SIZE];
    let mut im = [0.0f32; FFT_SIZE];

    while !stop.load(Ordering::Relaxed) {
        if paused.load(Ordering::Relaxed) {
            levels.set(0.0, 0.0, 0.0);
            audio_client.Stop()?;
            audio_client.Reset()?;
            ring.fill(0.0);
            while paused.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                thread::park();
            }
            if stop.load(Ordering::Acquire) { return Ok(()); }
            audio_client.Start()?;
            continue;
        }

        let mut got_audio = false;
        loop {
            let packet_len = capture.GetNextPacketSize()?;
            if packet_len == 0 {
                break;
            }
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut frames_avail = 0u32;
            let mut flags = 0u32;
            capture.GetBuffer(
                &mut data_ptr,
                &mut frames_avail,
                &mut flags,
                None,
                None,
            )?;

            let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
            let n_frames = frames_avail as usize;

            if is_silent || data_ptr.is_null() {
                for _ in 0..n_frames {
                    ring[ring_pos] = 0.0;
                    ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                }
            } else if is_float && bits == 32 {
                let slice =
                    std::slice::from_raw_parts(data_ptr as *const f32, n_frames * channels);
                for frame in slice.chunks_exact(channels) {
                    let s = if channels >= 2 {
                        0.5 * (frame[0] + frame[1])
                    } else {
                        frame[0]
                    };
                    ring[ring_pos] = s;
                    ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                }
            } else if bits == 16 {
                let slice =
                    std::slice::from_raw_parts(data_ptr as *const i16, n_frames * channels);
                for frame in slice.chunks_exact(channels) {
                    let s = if channels >= 2 {
                        0.5 * (frame[0] as f32 + frame[1] as f32) / 32768.0
                    } else {
                        frame[0] as f32 / 32768.0
                    };
                    ring[ring_pos] = s;
                    ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                }
            }

            capture.ReleaseBuffer(frames_avail)?;
            got_audio = true;
        }

        if got_audio {
            for i in 0..FFT_SIZE {
                let idx = (ring_pos + i) & (FFT_SIZE - 1);
                re[i] = ring[idx] * hann[i];
                im[i] = 0.0;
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
        } else {
            // Gentle decay when no audio packet arrives (system idle/silent)
            let (b, m, h) = levels.get();
            levels.set(b * 0.80, m * 0.80, h * 0.80);
        }

        thread::sleep(Duration::from_millis(16));
    }

    let _ = audio_client.Stop();
    Ok(())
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
