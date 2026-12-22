use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID, HSTRING, PROPVARIANT};
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Multithread, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSourceReader, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateSourceReaderFromURL, MFShutdown,
    MFStartup, MFMediaType_Video, MF_SOURCE_READER_D3D_MANAGER,
    MFSTARTUP_FULL, MFVideoFormat_NV12, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub nv12: Vec<u8>,
    pub pts_sec: f64,
    pub seq: u64,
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

pub fn spawn_video_thread(video_path: PathBuf, shared: Arc<VideoShared>) {
    thread::Builder::new()
        .name("mf-video-decoder".into())
        .spawn(move || {
            let _ = decode_loop(&video_path, &shared);
        })
        .ok();
}

fn query_video_dims(reader: &IMFSourceReader) -> windows::core::Result<(u32, u32, u32, f64)> {
    unsafe {
        let mt = reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)?;
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let w = (size >> 32) as u32;
        let h = (size & 0xFFFF_FFFF) as u32;
        let stride = mt
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .map(|s| (s as i32).unsigned_abs())
            .unwrap_or(w);
        let fps = mt
            .GetUINT64(&MF_MT_FRAME_RATE)
            .map(|r| {
                let num = (r >> 32) as f64;
                let den = (r & 0xFFFF_FFFF) as f64;
                if den > 0.0 && num > 0.0 {
                    num / den
                } else {
                    60.0
                }
            })
            .unwrap_or(60.0);
        Ok((w, h, stride.max(w), fps))
    }
}

fn decode_loop(video_path: &PathBuf, shared: &Arc<VideoShared>) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;

        let res = decode_loop_inner(video_path, shared, true)
            .or_else(|_| decode_loop_inner(video_path, shared, false));

        let _ = MFShutdown();
        CoUninitialize();
        res
    }
}

unsafe fn enable_dxva(attrs: &IMFAttributes) -> windows::core::Result<()> {
    let mut device = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        None,
    )?;
    let device = device.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
    let mut token = 0;
    let mut manager = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    manager.ResetDevice(&device, token)?;
    attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)
}

unsafe fn decode_loop_inner(
    video_path: &PathBuf,
    shared: &Arc<VideoShared>,
    hardware: bool,
) -> windows::core::Result<()> {
    let mut attrs_opt: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs_opt, 2)?;
    let attrs = attrs_opt.unwrap();
    let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
    if hardware {
        enable_dxva(&attrs)?;
    } else {
        let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
    }

    let url = HSTRING::from(video_path.as_os_str());
    let reader = MFCreateSourceReaderFromURL(&url, Some(&attrs))?;

    let stream_idx = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let out_mt: IMFMediaType = MFCreateMediaType()?;
    out_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    out_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
    reader.SetCurrentMediaType(stream_idx, None, &out_mt)?;

    let (mut width, mut height, mut default_stride, mut fps) = query_video_dims(&reader)?;
    let mut frame_dur = 1.0 / fps.clamp(10.0, 120.0);

    let mut seq = 0u64;
    let mut last_pts_sec: Option<f64> = None;
    let mut next_present = Instant::now();

    while !shared.stop.load(Ordering::Relaxed) {
        if shared.paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
            next_present = Instant::now();
            continue;
        }

        let mut flags = 0u32;
        let mut ts_100ns = 0i64;
        let mut sample_opt = None;

        reader.ReadSample(
            stream_idx,
            0,
            None,
            Some(&mut flags),
            Some(&mut ts_100ns),
            Some(&mut sample_opt),
        )?;

        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
            if let Ok((w, h, s, f)) = query_video_dims(&reader) {
                width = w;
                height = h;
                default_stride = s;
                fps = f;
                frame_dur = 1.0 / fps.clamp(10.0, 120.0);
            }
        }

        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            let zero = PROPVARIANT::from(0i64);
            let _ = reader.SetCurrentPosition(&GUID::zeroed(), &zero);
            last_pts_sec = None;
            continue;
        }

        let Some(sample) = sample_opt else {
            continue;
        };

        let pts_sec = (ts_100ns.max(0) as f64) * 1e-7;
        let rate = f32::from_bits(shared.playback_rate.load(Ordering::Relaxed)).max(0.1) as f64;
        let delta_sec = match last_pts_sec {
            Some(prev) if pts_sec > prev && (pts_sec - prev) < 0.5 => (pts_sec - prev) / rate,
            _ => frame_dur / rate,
        };
        last_pts_sec = Some(pts_sec);

        let contig = sample.ConvertToContiguousBuffer()?;

        let y_size = (width * height) as usize;
        let uv_h = (height / 2) as usize;
        let uv_row = width as usize;
        let uv_size = uv_row * uv_h;

        // Recycle one tightly packed NV12 frame across decoder and renderer.
        let mut frame = shared
            .recycle
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .filter(|f| f.nv12.len() == y_size + uv_size)
            .unwrap_or_else(|| VideoFrame {
                width,
                height,
                nv12: vec![0; y_size + uv_size],
                pts_sec: 0.0,
                seq: 0,
            });

        // Let Media Foundation remove surface pitch and padding on GPU buffers.
        let mut copied = false;
        if let Ok(buf) = contig.cast::<IMF2DBuffer>() {
            if buf.GetContiguousLength()? as usize == frame.nv12.len() {
                buf.ContiguousCopyTo(&mut frame.nv12)?;
                copied = true;
            }
        }
        if !copied && hardware {
            return Err(E_FAIL.into());
        }
        if !copied {
            let (y_data, uv_data) = frame.nv12.split_at_mut(y_size);
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            contig.Lock(&mut ptr, None, Some(&mut cur_len))?;
            if !ptr.is_null() {
                let len = cur_len as usize;
                let pitch_u = default_stride as usize;
                let est_plane_h = ((len * 2) / (3 * pitch_u)).max(height as usize);
                let uv_offset = pitch_u * est_plane_h;
                if uv_offset + pitch_u * uv_h <= len {
                    let raw = std::slice::from_raw_parts(ptr, len);
                    if pitch_u == width as usize {
                        y_data.copy_from_slice(&raw[..y_size]);
                        uv_data.copy_from_slice(&raw[uv_offset..uv_offset + uv_size]);
                    } else {
                        for row in 0..(height as usize) {
                            let src = &raw[row * pitch_u..row * pitch_u + width as usize];
                            y_data[row * width as usize..(row + 1) * width as usize]
                                .copy_from_slice(src);
                        }
                        for row in 0..uv_h {
                            let base = uv_offset + row * pitch_u;
                            let src = &raw[base..base + uv_row];
                            uv_data[row * uv_row..(row + 1) * uv_row]
                                .copy_from_slice(src);
                        }
                    }
                    copied = true;
                }
            }
            let _ = contig.Unlock();
        }

        drop(contig);
        drop(sample);
        if copied {
            let now = Instant::now();
            if next_present > now {
                let wait = next_present - now;
                if wait < Duration::from_millis(500) {
                    thread::sleep(wait);
                }
                next_present += Duration::from_secs_f64(delta_sec);
            } else {
                next_present = now + Duration::from_secs_f64(delta_sec);
            }

            seq = seq.wrapping_add(1);
            frame.width = width;
            frame.height = height;
            frame.pts_sec = pts_sec;
            frame.seq = seq;

            if let Ok(mut guard) = shared.latest.lock() {
                if let Some(old) = guard.replace(frame) {
                    shared.recycle_frame(old);
                }
            }
        }
    }

    Ok(())
}
