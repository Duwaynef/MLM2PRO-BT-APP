//! `--putting-record <dir>`: saves what the putting tracker sees, for
//! `--putting-eval` and as test fixtures.
//!
//! The camera is opened exactly like the tracker opens it (the saved mode, then
//! the saved camera profile through the controls worker, which never sends the
//! values it knows to be harmful), and each frame is decoded and scaled the way
//! the tracker does before detection, so the PNGs are the detector's input.

use super::camera::{PREVIEW_HEIGHT, TRACKING_HEIGHT};
use super::capture::{decode_at_least, shrink_rgb, OpenCamera};
use super::controls::CameraControls;
use super::NativePuttingConfig;
use std::path::Path;
use std::time::{Duration, Instant};

/// Frames dropped first, while the exposure settles after the profile.
const SETTLE_FRAMES: usize = 30;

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
    let mut camera = OpenCamera::open(cfg).map_err(|e| format!("camera: {e}"))?;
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
