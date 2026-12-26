use super::{AudioLevels, Spectrum, FFT_SIZE};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use windows::core::GUID;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

pub(super) fn run_loopback(
    levels: &AudioLevels,
    paused: &AtomicBool,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = run_loopback_inner(levels, paused, stop);
        CoUninitialize();
        result
    }
}

unsafe fn run_loopback_inner(
    levels: &AudioLevels,
    paused: &AtomicBool,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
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
    let spectrum = Spectrum::new();

    while !stop.load(Ordering::Relaxed) {
        if paused.load(Ordering::Relaxed) {
            levels.set(0.0, 0.0, 0.0);
            thread::sleep(Duration::from_millis(80));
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
            capture.GetBuffer(&mut data_ptr, &mut frames_avail, &mut flags, None, None)?;

            let is_silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
            let n_frames = frames_avail as usize;

            if is_silent || data_ptr.is_null() {
                for _ in 0..n_frames {
                    ring[ring_pos] = 0.0;
                    ring_pos = (ring_pos + 1) & (FFT_SIZE - 1);
                }
            } else if is_float && bits == 32 {
                let slice = std::slice::from_raw_parts(data_ptr as *const f32, n_frames * channels);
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
                let slice = std::slice::from_raw_parts(data_ptr as *const i16, n_frames * channels);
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
            spectrum.analyze(&ring, ring_pos, levels);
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
