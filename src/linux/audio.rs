use super::{AudioLevels, Spectrum, FFT_SIZE};
use libpulse_binding::{
    def::BufferAttr,
    error::PAErr,
    sample::{Format, Spec},
    stream::Direction,
};
use libpulse_simple_binding::Simple;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn run_loopback(
    levels: &AudioLevels,
    paused: &AtomicBool,
    stop: &AtomicBool,
) -> Result<(), PAErr> {
    let spec = Spec {
        format: Format::FLOAT32NE,
        channels: 1,
        rate: 48_000,
    };
    // Read 16 ms per frame, matching the WASAPI analysis cadence.
    let mut samples = [0.0f32; 768];
    let fragment = std::mem::size_of_val(&samples) as u32;
    let attr = BufferAttr {
        maxlength: fragment * 4,
        fragsize: fragment,
        ..Default::default()
    };
    // Never fall back to the default recording source, which may be a microphone.
    let monitor = Simple::new(
        None,
        "Blackwall",
        Direction::Record,
        Some("@DEFAULT_MONITOR@"),
        "System audio spectrum",
        &spec,
        None,
        Some(&attr),
    )?;
    let spectrum = Spectrum::new();
    while !paused.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
        monitor.read(bytemuck::cast_slice_mut(&mut samples))?;
        let latest = samples.last_chunk::<FFT_SIZE>().unwrap();
        spectrum.analyze(latest, 0, levels);
    }
    Ok(())
}
