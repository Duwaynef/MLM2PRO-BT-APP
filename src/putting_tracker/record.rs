//! `--putting-record <dir>`: saves what the putting tracker sees, for
//! `--putting-eval`, `--putting-replay` and as test fixtures.
//!
//! Two ways to record:
//! - `--frames <n>` (the default): n frames decoded and scaled the way the
//!   tracker does before detection, saved as PNGs — the detector's input, but
//!   decoding every frame synchronously is far too slow for a rolling ball.
//! - `--seconds <s>`: every frame for s seconds at the camera's own rate,
//!   kept raw in memory — the MJPEG bytes as they came, or RGB at tracking
//!   size for the formats that are not MJPEG — and only written afterwards,
//!   so nothing between two frames is missed. `--putting-replay` reads them
//!   back at the recorded times.
//!
//! The camera is opened exactly like the tracker opens it (the saved mode, then
//! the saved camera profile through the controls worker, which never sends the
//! values it knows to be harmful).

use super::camera::{PREVIEW_HEIGHT, TRACKING_HEIGHT};
#[cfg(any(target_os = "linux", test))]
use super::capture::jpeg_len;
use super::capture::{decode_at_least, shrink_rgb, OpenCamera};
use super::controls::CameraControls;
use super::NativePuttingConfig;
use nokhwa::utils::FrameFormat;
use nokhwa::Buffer;
use std::path::Path;
use std::time::{Duration, Instant};

/// Frames dropped first, while the exposure settles after the profile.
const SETTLE_FRAMES: usize = 30;

/// Stop a full-rate recording above this much frame data in memory (1.5 GB).
const MAX_RECORD_BYTES: usize = 1536 * 1024 * 1024;

/// One frame of a full-rate recording, kept raw: a compressed picture as it
/// came from the camera, or RGB at tracking size for the formats that are not
/// MJPEG (decoded while the camera ran, so the recording carries no full-size
/// picture per frame).
enum Recorded {
    Compressed(Buffer),
    Tracked(Vec<u8>, usize, usize),
}

impl Recorded {
    fn bytes(&self) -> usize {
        match self {
            Recorded::Compressed(image) => image.buffer().len(),
            Recorded::Tracked(rgb, ..) => rgb.len(),
        }
    }
}

/// Records `count` frames into `dir` (created) as `frame_NNN.png`.
pub fn run_record_cli(dir: &Path, count: usize, cfg: &NativePuttingConfig) -> i32 {
    match record(dir, count, cfg) {
        Ok(saved) => {
            println!("putting-record: {saved} frames in {}", dir.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn record(dir: &Path, count: usize, cfg: &NativePuttingConfig) -> Result<usize, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut camera = OpenCamera::open(cfg, None).map_err(|e| format!("camera: {e}"))?;
    let controls = CameraControls::new(|| {});
    controls.open(cfg.camera_index, cfg.camera_profiles.clone());
    let (mut rgb, mut small) = (Vec::new(), Vec::new());
    let started = Instant::now();
    let mut saved = 0usize;
    let mut seen = 0usize;
    while saved < count {
        if started.elapsed() > Duration::from_secs(60) {
            return Err(format!("timed out after {saved} frames"));
        }
        let image = camera.frame().map_err(|e| format!("frame: {e}"))?;
        seen += 1;
        if seen <= SETTLE_FRAMES {
            continue;
        }
        let full = decode_at_least(&image, PREVIEW_HEIGHT, &mut rgb)?;
        let limit = TRACKING_HEIGHT as usize;
        let (tracked, (w, h)) = if full.1 > limit {
            let size = shrink_rgb(&rgb, full, limit, &mut small);
            (&small, size)
        } else {
            (&rgb, full)
        };
        let path = dir.join(format!("frame_{saved:03}.png"));
        image::save_buffer(&path, tracked, w as u32, h as u32, image::ColorType::Rgb8)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        saved += 1;
    }
    let state = controls.state();
    if let Some(error) = state.error {
        eprintln!("note: camera controls: {error}");
    }
    controls.close();
    drop(camera);
    Ok(saved)
}

/// CLI entry point for `--putting-record <dir> --seconds <s>`.
pub fn run_seconds_cli(dir: &Path, seconds: u32, cfg: &NativePuttingConfig) -> i32 {
    match record_seconds(dir, seconds, cfg) {
        Ok((saved, secs)) => {
            let fps = saved as f32 / secs.max(f32::EPSILON);
            println!(
                "putting-record: {saved} frames in {secs:.2} s ({fps:.1} fps) in {}",
                dir.display()
            );
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Keeps one frame the way a full-rate recording does: MJPEG as it came (only
/// the JPEG of the buffer, as [`OpenCamera::frame`] trims it on Linux),
/// anything else decoded to RGB at tracking size now. `None` for a picture
/// that cannot be kept: a recording goes on without it.
fn store_frame(image: &Buffer, rgb: &mut Vec<u8>, small: &mut Vec<u8>) -> Option<Recorded> {
    if image.source_frame_format() == FrameFormat::MJPEG {
        let raw = image.buffer();
        // V4L2 hands out a whole buffer of which the JPEG is a fraction;
        // OpenCamera::frame trims it on Linux already, so this is the safety
        // net for the platforms where it does not, and it drops a buffer with
        // no complete JPEG in it.
        #[cfg(any(target_os = "linux", test))]
        let bytes: &[u8] = {
            let len = jpeg_len(raw)?;
            &raw[..len]
        };
        #[cfg(not(any(target_os = "linux", test)))]
        let bytes = raw;
        return Some(Recorded::Compressed(Buffer::new(
            image.resolution(),
            bytes,
            FrameFormat::MJPEG,
        )));
    }
    // A raw format: unpack it at recording time, at the size the tracker runs
    // in, so the recording does not carry a full-size picture per frame.
    let Ok(full) = decode_at_least(image, PREVIEW_HEIGHT, rgb) else {
        return None;
    };
    let limit = TRACKING_HEIGHT as usize;
    if full.1 > limit {
        let size = shrink_rgb(rgb, full, limit, small);
        Some(Recorded::Tracked(small.clone(), size.0, size.1))
    } else {
        Some(Recorded::Tracked(rgb.clone(), full.0, full.1))
    }
}

/// What a full-rate recording ends up as: the frames saved and the seconds
/// the camera ran for.
type RecordSummary = (usize, f32);

/// Records `seconds` seconds at the camera's own rate: the first
/// [`SETTLE_FRAMES`] frames settle the exposure, then every frame is kept raw
/// in memory with its capture time and written afterwards — JPEG bytes for
/// MJPEG (no re-encode), tracking-size PNGs for the other formats. Stops
/// early above [`MAX_RECORD_BYTES`].
fn record_seconds(
    dir: &Path,
    seconds: u32,
    cfg: &NativePuttingConfig,
) -> Result<RecordSummary, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut camera = OpenCamera::open(cfg, None).map_err(|e| format!("camera: {e}"))?;
    let controls = CameraControls::new(|| {});
    controls.open(cfg.camera_index, cfg.camera_profiles.clone());
    let fps_text = camera
        .mode
        .map(|m| m.fps.to_string())
        .unwrap_or_else(|| "auto".to_string());

    // Settle first: the frames after the profile are not putts. The first one
    // says what the camera actually delivers, which is what the line below
    // reports before the recording runs.
    let mut rgb = Vec::new();
    let mut small = Vec::new();
    let mut frames: Vec<(Recorded, f32)> = Vec::new();
    let mut bytes = 0usize;
    let mut damaged = 0usize;
    let settle_start = Instant::now();
    let mut seen = 0usize;
    let (width, height, format) = loop {
        let image = camera.frame().map_err(|e| format!("frame: {e}"))?;
        seen += 1;
        if settle_start.elapsed() > Duration::from_secs(60) {
            return Err(format!("timed out after {seen} settling frames"));
        }
        let resolution = image.resolution();
        if seen == 1 {
            println!(
                "recording {}x{}@{} {} for {seconds} seconds",
                resolution.width(),
                resolution.height(),
                fps_text,
                image.source_frame_format()
            );
        }
        if seen >= SETTLE_FRAMES {
            break (
                resolution.width() as usize,
                resolution.height() as usize,
                image.source_frame_format(),
            );
        }
    };

    // The recording itself: grab at the camera's own rate, keep every frame,
    // for `seconds`.
    let record_start = Instant::now();
    let deadline = Duration::from_secs(u64::from(seconds));
    let mut early: Option<String> = None;
    while record_start.elapsed() < deadline {
        let image = camera.frame().map_err(|e| format!("frame: {e}"))?;
        let at = record_start.elapsed().as_secs_f32();
        match store_frame(&image, &mut rgb, &mut small) {
            Some(frame) => {
                bytes += frame.bytes();
                frames.push((frame, at));
                if bytes > MAX_RECORD_BYTES {
                    early = Some(format!(
                        "stopping early: {:.1} GB of frames in memory after {at:.1} s",
                        bytes as f64 / 1e9
                    ));
                    break;
                }
            }
            None => damaged += 1,
        }
    }
    println!("done");
    if let Some(note) = early {
        println!("note: {note}");
    }
    if damaged > 0 {
        eprintln!("note: skipped {damaged} picture(s) that could not be kept");
    }
    if frames.is_empty() {
        return Err("no frames were recorded".to_string());
    }
    // The achieved rate, measured before the writing starts: writing takes
    // its own time and must not count against the camera.
    let secs = record_start.elapsed().as_secs_f32();

    // Write what was kept: the JPEG bytes as they are, the decoded frames as
    // PNGs, and the capture times beside them.
    let mut times = String::new();
    for (i, (frame, at)) in frames.iter().enumerate() {
        match frame {
            Recorded::Compressed(image) => {
                let path = dir.join(format!("frame_{i:05}.jpg"));
                std::fs::write(&path, image.buffer())
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            Recorded::Tracked(rgb, w, h) => {
                let path = dir.join(format!("frame_{i:05}.png"));
                image::save_buffer(&path, rgb, *w as u32, *h as u32, image::ColorType::Rgb8)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
        times.push_str(&format!("{i},{at:.6}\n"));
    }
    std::fs::write(dir.join("times.csv"), times).map_err(|e| format!("times.csv: {e}"))?;
    std::fs::write(
        dir.join("mode.txt"),
        format!("{width}x{height}@{fps_text} {format}\n"),
    )
    .map_err(|e| format!("mode.txt: {e}"))?;

    let state = controls.state();
    if let Some(error) = state.error {
        eprintln!("note: camera controls: {error}");
    }
    controls.close();
    drop(camera);
    Ok((frames.len(), secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::putting_tracker::capture::tests::jpeg;
    use nokhwa::utils::Resolution;

    /// A full-rate recording keeps MJPEG as the bytes it came — only the JPEG
    /// of the buffer, no re-encode — drops a buffer with no complete JPEG,
    /// and decodes the other formats to tracking size right away.
    #[test]
    fn full_rate_frames_stay_raw_or_shrink_to_tracking() {
        let data = jpeg(1920, 1080, [200, 60, 30]);
        // The camera's buffer still has an older, longer picture behind it.
        let mut buffer = data.clone();
        buffer.extend([7; 500]);
        let image = Buffer::new(Resolution::new(1920, 1080), &buffer, FrameFormat::MJPEG);
        let mut rgb = Vec::new();
        let mut small = Vec::new();
        match store_frame(&image, &mut rgb, &mut small) {
            Some(Recorded::Compressed(kept)) => {
                assert_eq!(kept.buffer(), &data[..], "the JPEG bytes, unchanged");
                assert_eq!(kept.source_frame_format(), FrameFormat::MJPEG);
            }
            Some(Recorded::Tracked(..)) | None => panic!("MJPEG stays compressed"),
        }
        // A buffer with no complete JPEG in it is dropped, not kept.
        let broken = Buffer::new(Resolution::new(1920, 1080), b"nonsense", FrameFormat::MJPEG);
        assert!(store_frame(&broken, &mut rgb, &mut small).is_none());
        // A raw format is decoded and shrunk to the tracking height.
        let raw = Buffer::new(
            Resolution::new(1920, 1080),
            &[200u8; 1920 * 1080 * 3],
            FrameFormat::RAWRGB,
        );
        match store_frame(&raw, &mut rgb, &mut small) {
            Some(Recorded::Tracked(rgb, w, h)) => {
                assert_eq!((w, h), (853, 480), "tracking size");
                assert_eq!(rgb.len(), 853 * 480 * 3);
            }
            Some(Recorded::Compressed(..)) | None => panic!("raw frames are decoded"),
        }
    }
}
