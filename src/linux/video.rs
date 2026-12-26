use super::{VideoFrame, VideoShared};
use ffmpeg::codec::Id;
use ffmpeg::format::Pixel;
use ffmpeg::frame::Video;
use ffmpeg::software::scaling::{Context, Flags};
use ffmpeg::{threading, Error, Packet, Rescale};
use ffmpeg_next as ffmpeg;
use std::path::{Path, PathBuf};
use std::sync::{atomic::Ordering, Arc};
use std::thread;
use std::time::{Duration, Instant};

pub fn spawn_video_thread(video_path: PathBuf, shared: Arc<VideoShared>) {
    let worker = Arc::clone(&shared);
    if let Err(err) = thread::Builder::new()
        .name("ffmpeg-video-decoder".into())
        .spawn(move || {
            if let Err(err) = decode_loop(&video_path, &worker) {
                eprintln!("Failed to decode {}: {err}", video_path.display());
                worker.stop.store(true, Ordering::Relaxed);
            }
        })
    {
        eprintln!("Failed to start video decoder: {err}");
        shared.stop.store(true, Ordering::Relaxed);
    }
}

fn decode_loop(path: &Path, shared: &VideoShared) -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    // ffmpeg-next's path conversion unwraps to_str().
    let path = path.to_str().ok_or("FFmpeg requires a UTF-8 file path")?;
    let mut input = ffmpeg::format::input(&path)?;
    let mut seq = 0;
    if Path::new("/dev/nvidia0").exists() {
        let stream = input
            .streams()
            .best(ffmpeg::media::Type::Video)
            .ok_or(Error::StreamNotFound)?;
        let cuvid = match stream.parameters().id() {
            Id::VP9 => Some("vp9_cuvid"),
            Id::H264 => Some("h264_cuvid"),
            Id::HEVC => Some("hevc_cuvid"),
            _ => None,
        };
        if let Some(codec) = cuvid.and_then(ffmpeg::decoder::find_by_name) {
            match decode_stream(input, shared, Some(codec), &mut seq) {
                Ok(()) => return Ok(()),
                Err(err) => eprintln!(
                    "{} failed: {err}. Switching to software decoding.",
                    codec.name()
                ),
            }
            // Restart from the beginning if hardware decoding failed mid-stream.
            input = ffmpeg::format::input(&path)?;
        }
    }
    decode_stream(input, shared, None, &mut seq)
}

fn decode_stream(
    mut input: ffmpeg::format::context::Input,
    shared: &VideoShared,
    hardware: Option<ffmpeg::Codec>,
    seq: &mut u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or(Error::StreamNotFound)?;
    let index = stream.index();
    let time_base = stream.time_base();
    let start = match stream.start_time() {
        ffmpeg::ffi::AV_NOPTS_VALUE => 0,
        ts => ts.rescale(time_base, ffmpeg::rescale::TIME_BASE),
    };
    let fps = f64::from(stream.avg_frame_rate());
    let interval = if fps.is_finite() && fps > 0.0 {
        1.0 / fps
    } else {
        1.0 / 60.0
    };
    let mut context =
        ffmpeg::codec::context::Context::from_parameters(stream.parameters())?.decoder();
    context.set_packet_time_base(time_base);
    let mut decoder = if let Some(codec) = hardware {
        context.open_as(codec)?.video()?
    } else {
        context.set_threading(threading::Config::kind(threading::Type::Frame));
        context.video()?
    };
    let mut decoded = Video::empty();
    let mut converter: Option<Context> = None;
    let mut skipped: Option<VideoFrame> = None;
    let mut previous = None;
    let mut deadline = Instant::now();

    while !shared.stop.load(Ordering::Relaxed) {
        // Drain all delayed frames before seeking. Read packets explicitly because
        // input.packets() silently retries demux errors other than EOF.
        match decoder.receive_frame(&mut decoded) {
            Ok(()) => {}
            Err(Error::Other {
                errno: ffmpeg::error::EAGAIN,
            }) => {
                let mut packet = Packet::empty();
                match packet.read(&mut input) {
                    Ok(()) if packet.stream() == index => decoder.send_packet(&packet)?,
                    Ok(()) => {}
                    Err(Error::Eof) => decoder.send_eof()?,
                    Err(err) => return Err(err.into()),
                }
                continue;
            }
            Err(Error::Eof) => {
                if previous.is_none() {
                    return Err("video contains no decodable frames".into());
                }
                // Some containers report a start earlier than their first keyframe.
                input
                    .seek(start, ..start)
                    .or_else(|_| input.seek(start, ..))?;
                decoder.flush();
                previous = None;
                continue;
            }
            Err(err) => return Err(err.into()),
        }

        let pts = decoded
            .timestamp()
            .map(|ts| ts as f64 * f64::from(time_base))
            .unwrap_or_else(|| previous.map_or(0.0, |last| last + interval));
        let delta = previous
            .map(|last| pts - last)
            .filter(|&d| d > 0.0 && d < 0.5)
            .unwrap_or(interval);
        previous = Some(pts);

        let (w, h) = (decoded.width(), decoded.height());
        if w < 2 || h < 2 {
            return Err("NV12 video requires at least 2x2 pixels".into());
        }
        if decoded.format() == Pixel::CUDA {
            return Err("decoder returned a GPU surface instead of host memory".into());
        }
        // Keep at most one skipped frame locally, without displacing a buffer
        // returned by the renderer when its frame rate is lower than the video's.
        let recycled = skipped
            .take()
            .or_else(|| shared.recycle.lock().unwrap().take());
        // Negative FFmpeg linesizes are exposed as usize by ffmpeg-next. Only
        // forward top-down planes with strides the renderer can use directly.
        let direct = decoded.format() == Pixel::NV12
            && (w | h) & 1 == 0
            && decoded.planes() >= 2
            && [0, 1]
                .into_iter()
                .all(|i| (w as usize..=i32::MAX as usize).contains(&decoded.stride(i)));
        let nv12 = if direct {
            // receive_frame unrefs the previous contents before filling its AVFrame.
            let spare = recycled
                .map(|frame| frame.nv12)
                .unwrap_or_else(Video::empty);
            std::mem::replace(&mut decoded, spare)
        } else {
            if converter.as_ref().is_none_or(|scaler| {
                let src = scaler.input();
                (src.width, src.height, src.format) != (w, h, decoded.format())
            }) {
                // The renderer uses a half-resolution, two-channel UV texture.
                let scaler = Context::get(
                    decoded.format(),
                    w,
                    h,
                    Pixel::NV12,
                    w & !1,
                    h & !1,
                    Flags::BILINEAR,
                )?;
                converter = Some(scaler);
            }
            // A decoder-owned AVFrame may still be referenced by the codec.
            // Only write into buffers previously allocated for swscale output.
            let mut output = recycled
                .filter(|frame| {
                    frame.converted && frame.width == (w & !1) && frame.height == (h & !1)
                })
                .map(|frame| frame.nv12)
                .unwrap_or_else(Video::empty);
            converter.as_mut().unwrap().run(&decoded, &mut output)?;
            output
        };

        if *seq == 0 {
            deadline = Instant::now();
        } else {
            let rate = f32::from_bits(shared.playback_rate.load(Ordering::Relaxed));
            deadline += Duration::from_secs_f64(delta / f64::from(rate));
        }
        loop {
            if shared.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if shared.paused.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(40));
                deadline = Instant::now();
                continue;
            }
            let now = Instant::now();
            if now >= deadline {
                if now - deadline > Duration::from_millis(100) {
                    deadline = now;
                }
                break;
            }
            thread::sleep((deadline - now).min(Duration::from_millis(20)));
        }

        *seq = seq.wrapping_add(1);
        let frame = VideoFrame {
            width: nv12.width(),
            height: nv12.height(),
            nv12,
            converted: !direct,
            pts_sec: pts,
            seq: *seq,
        };
        skipped = shared.latest.lock().unwrap().replace(frame);
    }
    Ok(())
}
