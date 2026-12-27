//! Offline evaluation harness for putting ball auto-calibration and detection.
//!
//! Loads a folder of raw PNG/JPG frames (e.g.
//! `research/tests/putting-ball-colors-2026-12-23/frames/`), runs
//! [`super::ball_match::auto_calibrate_sequence`], and reports:
//! - mask circularity (`4πA / P²`) and enclosing-circle fill ratio
//! - fitted radius (and error % when ground truth is provided)
//! - center stability (RMS and max deviation over frames)
//! - false-positive blobs per frame
//!
//! Run from the command line via:
//! `cargo run -- --putting-eval <frames-dir>`

use super::ball_match::{auto_calibrate_sequence, auto_match_ball};
use super::vision::{
    compute_blob_metrics, count_stray_mask_stats, detect_ball_with_scratch,
    fill_holes_in_local_mask, VisionScratch, ZoneColumns,
};
use super::NativePuttingConfig;
use std::path::{Path, PathBuf};

/// Summary metrics for one calibration run evaluated over a frame sequence.
#[derive(Debug, Clone, PartialEq)]
pub struct EvalMetrics {
    pub frames_evaluated: usize,
    pub detected_frames: usize,
    pub detection_rate: f32,
    pub mean_circularity: f32,
    pub mean_enclosing_fill: f32,
    pub mean_radius_px: f32,
    pub radius_error_pct: Option<f32>,
    /// (largest − smallest) / mean detected radius, in percent: on real
    /// frames without a known radius, how steady the size reads.
    pub radius_spread_pct: f32,
    pub mean_cx: f32,
    pub mean_cy: f32,
    pub center_jitter_rms_px: f32,
    pub center_jitter_max_px: f32,
    pub false_positives_per_frame: f32,
    pub total_false_positives: usize,
    /// Post-morphology stray mask pixels outside the detected ball disc
    /// (`1.3 * r`): mean and max per frame.
    pub stray_px_mean: f32,
    pub stray_px_max: usize,
    /// Connected components of stray mask pixels per frame (mean, max).
    pub stray_blobs_mean: f32,
    pub stray_blobs_max: usize,
    /// Percentage of evaluated frames with at least one stray mask pixel.
    pub stray_frames_pct: f32,
    pub hsv_min: [u8; 3],
    pub hsv_max: [u8; 3],
    pub white: bool,
    pub candidates_seen: usize,
}

impl std::fmt::Display for EvalMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let r_err = match self.radius_error_pct {
            Some(e) => format!("{e:.2}%"),
            None => "n/a".to_string(),
        };
        write!(
            f,
            "frames={}/{} ({:.0}%)  circ={:.3}  enc_fill={:.3}  r={:.2}px (err={r_err} spread={:.1}%)  \
             center=({:.2},{:.2}) jitter_rms={:.2}px max={:.2}px  fp/frame={:.3} (total={})  \
             stray_px={:.1}/max={}  stray_blobs={:.2}/max={}  stray_frames={:.0}%  \
             hsv={:?}..{:?} white={} candidates={}",
            self.detected_frames,
            self.frames_evaluated,
            self.detection_rate * 100.0,
            self.mean_circularity,
            self.mean_enclosing_fill,
            self.mean_radius_px,
            self.radius_spread_pct,
            self.mean_cx,
            self.mean_cy,
            self.center_jitter_rms_px,
            self.center_jitter_max_px,
            self.false_positives_per_frame,
            self.total_false_positives,
            self.stray_px_mean,
            self.stray_px_max,
            self.stray_blobs_mean,
            self.stray_blobs_max,
            self.stray_frames_pct,
            self.hsv_min,
            self.hsv_max,
            self.white,
            self.candidates_seen,
        )
    }
}

/// Optional ground truth for a target ball in full-frame pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundTruth {
    pub cx: f32,
    pub cy: f32,
    pub radius_px: f32,
}

/// Convert RGBA8 to tightly packed RGB8.
pub fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    rgb
}

/// Decode a PNG or JPG/JPEG frame into RGBA8 `(rgba, width, height)`.
pub fn load_frame_rgba(path: &Path) -> Result<(Vec<u8>, usize, usize), String> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => {
            let img = image::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let rgba = img.to_rgba8();
            let (w, h) = (rgba.width() as usize, rgba.height() as usize);
            Ok((rgba.into_raw(), w, h))
        }
        "jpg" | "jpeg" => {
            let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            // The C decoder's panics (a damaged file) end this one frame,
            // not the run.
            crate::crash::guard(|| -> Result<(Vec<u8>, usize, usize), String> {
                let text = |e: std::io::Error| format!("{}: {e}", path.display());
                let decoder = mozjpeg::Decompress::new_mem(&data).map_err(text)?;
                let mut picture = decoder.rgb().map_err(text)?;
                let (w, h) = (picture.width(), picture.height());
                let mut rgb = vec![0u8; picture.min_flat_buffer_size()];
                picture.read_scanlines_into::<u8>(&mut rgb).map_err(text)?;
                picture.finish().map_err(text)?;
                let mut rgba = Vec::with_capacity(w * h * 4);
                for px in rgb.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                Ok((rgba, w, h))
            })
            .unwrap_or_else(|_| Err(format!("{}: the JPEG decoder failed", path.display())))
        }
        _ => Err(format!("{}: unsupported image extension", path.display())),
    }
}

/// Inspect every connected component in `scratch.mask` and return the metrics
/// for all valid-sized candidate blobs in the zones.
fn mask_blobs(
    scratch: &VisionScratch,
    w: usize,
    cfg: &NativePuttingConfig,
) -> Vec<super::vision::BlobMetrics> {
    let roi_h = scratch.roi_y1.saturating_sub(scratch.roi_y0);
    if w == 0 || roi_h == 0 || scratch.mask.len() < w * roi_h {
        return Vec::new();
    }
    let zones = ZoneColumns::new(cfg, w);
    let mut visited = vec![0u8; w * roi_h];
    let mut stack: Vec<(u16, u16)> = Vec::new();
    let mut pixels: Vec<(u16, u16)> = Vec::new();
    let mut local = Vec::new();
    let mut fill_stack = Vec::new();
    let mut boundary = Vec::new();
    let mut blobs = Vec::new();

    for sy in 0..roi_h {
        for sx in 0..w {
            let start = sy * w + sx;
            if scratch.mask[start] == 0 || visited[start] != 0 {
                continue;
            }
            stack.clear();
            pixels.clear();
            visited[start] = 1;
            stack.push((sx as u16, sy as u16));
            let (mut min_x, mut max_x, mut min_y, mut max_y) =
                (sx as u16, sx as u16, sy as u16, sy as u16);

            while let Some((x, y)) = stack.pop() {
                pixels.push((x, y));
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                let idx = y as usize * w + x as usize;
                if x > 0 {
                    let n = idx - 1;
                    if scratch.mask[n] != 0 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x - 1, y));
                    }
                }
                if (x as usize) + 1 < w {
                    let n = idx + 1;
                    if scratch.mask[n] != 0 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x + 1, y));
                    }
                }
                if y > 0 {
                    let n = idx - w;
                    if scratch.mask[n] != 0 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x, y - 1));
                    }
                }
                if (y as usize) + 1 < roi_h {
                    let n = idx + w;
                    if scratch.mask[n] != 0 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x, y + 1));
                    }
                }
            }

            // Ignore tiny single-pixel speckle artifacts below half min_radius.
            let bw = (max_x - min_x) as usize + 1;
            let bh = (max_y - min_y) as usize + 1;
            if bw < 3 || bh < 3 || bw > 256 || bh > 256 {
                continue;
            }
            local.clear();
            local.resize(bw * bh, 0);
            for &(px, py) in &pixels {
                local[(py - min_y) as usize * bw + (px - min_x) as usize] = 1;
            }
            fill_holes_in_local_mask(&mut local, bw, bh, &mut fill_stack);
            if let Some(m) = compute_blob_metrics(
                &local,
                bw,
                bh,
                min_x as f32,
                min_y as f32 + scratch.roi_y0 as f32,
                &mut boundary,
            ) {
                if zones.contain(m.cx, 0.0) && m.area >= 9 {
                    blobs.push(m);
                }
            }
        }
    }
    blobs
}

/// The detector's size gate: a blob outside the radius limits is "too small"
/// or "too large", never a ball.
fn ball_sized(m: &super::vision::BlobMetrics, cfg: &NativePuttingConfig) -> bool {
    (cfg.min_radius_px..=cfg.max_radius_px).contains(&m.radius_px)
}

/// Evaluate a calibrated `cfg` across a sequence of RGBA frames.
pub fn evaluate_frames(
    frames_rgba: &[&[u8]],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
    ground_truth: Option<GroundTruth>,
    white: bool,
    candidates_seen: usize,
) -> EvalMetrics {
    let mut scratch = VisionScratch::default();
    let mut detected_frames = 0usize;
    let mut sum_circ = 0.0f32;
    let mut sum_enc = 0.0f32;
    let mut sum_r = 0.0f32;
    let mut centers: Vec<(f32, f32)> = Vec::new();
    let mut total_fp = 0usize;
    let mut stray_px_sum = 0usize;
    let mut stray_px_max = 0usize;
    let mut stray_blobs_sum = 0usize;
    let mut stray_blobs_max = 0usize;
    let mut stray_frames = 0usize;
    let mut radii: Vec<f32> = Vec::new();

    for rgba in frames_rgba {
        let rgb = rgba_to_rgb(rgba);
        let det = detect_ball_with_scratch(&rgb, w, h, cfg, &mut scratch);
        let stray = count_stray_mask_stats(
            &scratch.mask,
            w,
            scratch.roi_y0,
            scratch.roi_y1,
            det.map(|b| (b.cx, b.cy, b.radius_px)),
        );
        stray_px_sum += stray.pixels;
        stray_px_max = stray_px_max.max(stray.pixels);
        stray_blobs_sum += stray.blobs;
        stray_blobs_max = stray_blobs_max.max(stray.blobs);
        if stray.pixels > 0 {
            stray_frames += 1;
        }
        // False positives are blobs the detector could mistake for a ball —
        // round ones of a ball's size — not every speckle: a crescent where a
        // neighbour's shaded rim falls inside the colour box, or the ring
        // round a deeper ball's shine that has a lighter ball's colour, is
        // rejected by the same shape and size gates the detector uses.
        let blobs: Vec<_> = mask_blobs(&scratch, w, cfg)
            .into_iter()
            .filter(|m| super::vision::is_plausible_ball(m) && ball_sized(m, cfg))
            .collect();

        if let Some(ball) = det {
            detected_frames += 1;
            centers.push((ball.cx, ball.cy));
            sum_r += ball.radius_px;
            radii.push(ball.radius_px);

            // Match the blob corresponding to the detected ball.
            let target_idx = blobs
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let da = (a.cx - ball.cx).hypot(a.cy - ball.cy);
                    let db = (b.cx - ball.cx).hypot(b.cy - ball.cy);
                    da.total_cmp(&db)
                })
                .map(|(i, _)| i);

            if let Some(ti) = target_idx {
                sum_circ += blobs[ti].circularity;
                sum_enc += blobs[ti].enclosing_fill;
            }

            let target_ref = ground_truth
                .map(|gt| (gt.cx, gt.cy, gt.radius_px))
                .unwrap_or((ball.cx, ball.cy, ball.radius_px));
            let match_tol = (target_ref.2 * 0.75).max(8.0);
            let mut matched_target = false;
            for b in &blobs {
                let is_target = (b.cx - target_ref.0).hypot(b.cy - target_ref.1) <= match_tol;
                if is_target && !matched_target {
                    matched_target = true;
                } else {
                    total_fp += 1;
                }
            }
        } else {
            total_fp += blobs.len();
        }
    }

    let n = frames_rgba.len().max(1) as f32;
    let nd = detected_frames.max(1) as f32;
    let mean_cx = if centers.is_empty() {
        0.0
    } else {
        centers.iter().map(|c| c.0).sum::<f32>() / centers.len() as f32
    };
    let mean_cy = if centers.is_empty() {
        0.0
    } else {
        centers.iter().map(|c| c.1).sum::<f32>() / centers.len() as f32
    };
    let (jitter_rms, jitter_max) = if centers.len() > 1 {
        let mut sum2 = 0.0f32;
        let mut max_d = 0.0f32;
        for &(cx, cy) in &centers {
            let d = (cx - mean_cx).hypot(cy - mean_cy);
            sum2 += d * d;
            max_d = max_d.max(d);
        }
        ((sum2 / centers.len() as f32).sqrt(), max_d)
    } else {
        (0.0, 0.0)
    };

    let mean_radius_px = if detected_frames > 0 { sum_r / nd } else { 0.0 };
    let radius_error_pct = ground_truth.map(|gt| {
        if gt.radius_px > 0.0 {
            ((mean_radius_px - gt.radius_px).abs() / gt.radius_px) * 100.0
        } else {
            0.0
        }
    });

    EvalMetrics {
        frames_evaluated: frames_rgba.len(),
        detected_frames,
        detection_rate: detected_frames as f32 / n,
        mean_circularity: if detected_frames > 0 {
            sum_circ / nd
        } else {
            0.0
        },
        mean_enclosing_fill: if detected_frames > 0 {
            sum_enc / nd
        } else {
            0.0
        },
        mean_radius_px,
        radius_error_pct,
        radius_spread_pct: radius_spread_pct(&radii),
        mean_cx,
        mean_cy,
        center_jitter_rms_px: jitter_rms,
        center_jitter_max_px: jitter_max,
        false_positives_per_frame: total_fp as f32 / n,
        total_false_positives: total_fp,
        stray_px_mean: stray_px_sum as f32 / n,
        stray_px_max,
        stray_blobs_mean: stray_blobs_sum as f32 / n,
        stray_blobs_max,
        stray_frames_pct: stray_frames as f32 / n * 100.0,
        hsv_min: cfg.hsv_min,
        hsv_max: cfg.hsv_max,
        white,
        candidates_seen,
    }
}

fn radius_spread_pct(radii: &[f32]) -> f32 {
    let mean = radii.iter().sum::<f32>() / radii.len().max(1) as f32;
    let (lo, hi) = radii
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &r| {
            (lo.min(r), hi.max(r))
        });
    if radii.is_empty() || mean <= 0.0 {
        0.0
    } else {
        (hi - lo) / mean * 100.0
    }
}

/// One line of `balls.txt`: `<name> <x> <y> [radius]`, in frame pixels; `#`
/// starts a comment. The radius, when known (measured by hand), gives the
/// radius error.
#[derive(Debug, Clone, PartialEq)]
pub struct BallClick {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub radius: Option<f32>,
}

pub fn parse_ball_clicks(text: &str) -> Result<Vec<BallClick>, String> {
    let mut clicks = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let number = |i: usize| -> Result<f32, String> {
            parts[i]
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("balls.txt line {}: {:?} is not a number", n + 1, parts[i]))
        };
        if !(3..=4).contains(&parts.len()) {
            return Err(format!(
                "balls.txt line {}: want <name> <x> <y> [radius]",
                n + 1
            ));
        }
        clicks.push(BallClick {
            name: parts[0].to_string(),
            x: number(1)?,
            y: number(2)?,
            radius: if parts.len() == 4 {
                Some(number(3)?)
            } else {
                None
            },
        });
    }
    Ok(clicks)
}

/// Each clicked ball: calibrated from the first frame as the app's targeted
/// click does, then measured across all frames.
pub fn evaluate_clicks(
    frames: &[&[u8]],
    w: usize,
    h: usize,
    base: &NativePuttingConfig,
    clicks: &[BallClick],
) -> Vec<(String, Option<EvalMetrics>)> {
    clicks
        .iter()
        .map(|click| {
            let metrics = frames.first().and_then(|first| {
                let ball = auto_match_ball(first, w, h, click.x, click.y, base)?;
                let mut tuned = base.clone();
                ball.apply(&mut tuned, 1.0);
                let truth = click.radius.map(|radius_px| GroundTruth {
                    cx: click.x,
                    cy: click.y,
                    radius_px,
                });
                Some(evaluate_frames(
                    frames,
                    w,
                    h,
                    &tuned,
                    truth,
                    ball.white,
                    clicks.len(),
                ))
            });
            (click.name.clone(), metrics)
        })
        .collect()
}

/// CLI entry point for `--putting-eval <frames-dir>`.
/// Loads all PNG/JPG/JPEG files sorted by name, runs zero-input auto
/// calibration, evaluates across the sequence, and prints the metrics.
pub fn run_folder_cli(dir: &Path) -> i32 {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", dir.display());
            return 1;
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref(),
                    Some("png" | "jpg" | "jpeg")
                )
        })
        .collect();
    paths.sort();

    if paths.is_empty() {
        eprintln!("error: no PNG/JPG frames found in {}", dir.display());
        return 1;
    }

    let mut loaded: Vec<Vec<u8>> = Vec::with_capacity(paths.len());
    let mut size: Option<(usize, usize)> = None;
    for path in &paths {
        match load_frame_rgba(path) {
            Ok((rgba, w, h)) => {
                if let Some(expected) = size {
                    if (w, h) != expected {
                        eprintln!(
                            "warning: skipping {} ({w}x{h} != {}x{})",
                            path.display(),
                            expected.0,
                            expected.1
                        );
                        continue;
                    }
                } else {
                    size = Some((w, h));
                }
                loaded.push(rgba);
            }
            Err(e) => {
                eprintln!("warning: skipping {e}");
            }
        }
    }

    let Some((w, h)) = size else {
        eprintln!("error: no valid frames decoded from {}", dir.display());
        return 1;
    };
    let refs: Vec<&[u8]> = loaded.iter().map(|v| v.as_slice()).collect();
    let base_cfg = NativePuttingConfig::default();
    println!(
        "putting-eval: {} ({} frames, {w}x{h})",
        dir.display(),
        refs.len()
    );
    let clicks_path = dir.join("balls.txt");
    if clicks_path.is_file() {
        let clicks = match std::fs::read_to_string(&clicks_path)
            .map_err(|e| e.to_string())
            .and_then(|t| parse_ball_clicks(&t))
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        };
        for (name, metrics) in evaluate_clicks(&refs, w, h, &base_cfg, &clicks) {
            match metrics {
                Some(m) => println!("ball {name}: {m}"),
                None => println!("ball {name}: no ball under the click"),
            }
        }
    }
    let Some(calib) = auto_calibrate_sequence(&refs, w, h, &base_cfg) else {
        eprintln!(
            "result: auto-calibration found no ball across {} frames ({w}x{h})",
            refs.len()
        );
        return 2;
    };

    let mut tuned = base_cfg;
    calib.apply(&mut tuned, 1.0);
    let metrics = evaluate_frames(
        &refs,
        w,
        h,
        &tuned,
        None,
        calib.ball.white,
        calib.candidates_seen,
    );
    println!(
        "auto (no input): picked ({:.1},{:.1}) circ={:.3} score={:.2}",
        calib.cx, calib.cy, calib.circularity, calib.score
    );
    println!("auto: {metrics}");
    0
}

/// Synthetic golf ball specification for offline tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub struct SyntheticBall {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
    pub rgb: [u8; 3],
}

/// Fast deterministic LCG PRNG for reproducible synthetic noise.
#[cfg(test)]
struct Lcg(u64);

#[cfg(test)]
impl Lcg {
    fn next_i32(&mut self, amp: i32) -> i32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let v = ((self.0 >> 32) as u32) % (2 * amp as u32 + 1);
        v as i32 - amp
    }
}

/// Generate one synthetic RGBA frame on a dark-green putting mat with:
/// - smooth 2D shading gradient
/// - spherical shading + offset specular highlight on every ball
/// - uniform per-pixel RGB noise
/// - slight 3×3 box blur (simulating camera optics / motion)
#[cfg(test)]
pub fn make_synthetic_frame(
    w: usize,
    h: usize,
    balls: &[SyntheticBall],
    seed: u64,
    noise_amp: i32,
) -> Vec<u8> {
    let mut rng = Lcg(seed);
    let mut raw = vec![0u8; w * h * 4];
    let bg_base = [24.0f32, 74.0, 32.0];

    for y in 0..h {
        let fy = y as f32;
        let gy = fy / h.max(1) as f32;
        for x in 0..w {
            let fx = x as f32;
            let gx = fx / w.max(1) as f32;
            // Smooth diagonal shading gradient across the mat (0.78..1.18).
            let mat_shade = 0.78 + 0.25 * gx + 0.15 * gy;
            let mut rgb = [
                bg_base[0] * mat_shade,
                bg_base[1] * mat_shade,
                bg_base[2] * mat_shade,
            ];

            for ball in balls {
                let dx = fx - ball.cx;
                let dy = fy - ball.cy;
                let d2 = dx * dx + dy * dy;
                let r2 = ball.radius * ball.radius;
                if d2 <= r2 {
                    let norm_r2 = d2 / r2;
                    // Gentle spherical shading.
                    let shade = 1.0 - 0.16 * norm_r2;
                    // Offset specular highlight (near-white spot).
                    let hx = dx + ball.radius * 0.30;
                    let hy = dy + ball.radius * 0.30;
                    let spec = (-((hx * hx + hy * hy) / (r2 * 0.08))).exp() * 0.65;
                    for c in 0..3 {
                        let base = ball.rgb[c] as f32 * shade;
                        rgb[c] = base * (1.0 - spec) + 255.0 * spec;
                    }
                    break;
                }
            }

            let i = (y * w + x) * 4;
            for c in 0..3 {
                let n = if noise_amp > 0 {
                    rng.next_i32(noise_amp)
                } else {
                    0
                };
                raw[i + c] = (rgb[c].round() as i32 + n).clamp(0, 255) as u8;
            }
            raw[i + 3] = 255;
        }
    }

    // Slight weighted 3×3 blur (center weight 4, cardinal 1, corner 0).
    let mut out = raw.clone();
    for y in 1..h.saturating_sub(1) {
        for x in 1..w.saturating_sub(1) {
            let i = (y * w + x) * 4;
            for c in 0..3 {
                let sum = raw[i + c] as u32 * 4
                    + raw[i - 4 + c] as u32
                    + raw[i + 4 + c] as u32
                    + raw[i - w * 4 + c] as u32
                    + raw[i + w * 4 + c] as u32;
                out[i + c] = (sum / 8) as u8;
            }
            out[i + 3] = 255;
        }
    }
    out
}

/// Generate `n` noisy synthetic frames of the same scene.
#[cfg(test)]
pub fn make_synthetic_sequence(
    w: usize,
    h: usize,
    balls: &[SyntheticBall],
    n: usize,
    noise_amp: i32,
) -> Vec<Vec<u8>> {
    (0..n)
        .map(|k| {
            make_synthetic_frame(
                w,
                h,
                balls,
                0x9E37_79B9_7F4A_7C15 ^ (k as u64 + 1),
                noise_amp,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 480;
    const H: usize = 270;
    const N_FRAMES: usize = 12;

    const LIGHT_YELLOW: [u8; 3] = [242, 238, 128];
    const DEEP_YELLOW: [u8; 3] = [242, 206, 18];
    const WHITE: [u8; 3] = [242, 242, 240];
    const ORANGE: [u8; 3] = [250, 122, 18];

    fn full_zone_cfg() -> NativePuttingConfig {
        NativePuttingConfig {
            start_zone_x_min: 0.65,
            start_zone_x_max: 0.95,
            track_zone_x_min: 0.05,
            track_zone_x_max: 0.65,
            roi_y_min: 0.10,
            roi_y_max: 0.90,
            min_radius_px: 8.0,
            max_radius_px: 35.0,
            ..NativePuttingConfig::default()
        }
    }

    fn assert_single_color(name: &str, rgb: [u8; 3], r: f32) {
        let ball = SyntheticBall {
            cx: 360.0,
            cy: 135.0,
            radius: r,
            rgb,
        };
        let frames = make_synthetic_sequence(W, H, &[ball], N_FRAMES, 6);
        let refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let base = full_zone_cfg();
        let calib = auto_calibrate_sequence(&refs, W, H, &base)
            .unwrap_or_else(|| panic!("{name}: auto_calibrate_sequence returned None"));
        let mut tuned = base;
        calib.apply(&mut tuned, 1.0);
        let m = evaluate_frames(
            &refs,
            W,
            H,
            &tuned,
            Some(GroundTruth {
                cx: ball.cx,
                cy: ball.cy,
                radius_px: ball.radius,
            }),
            calib.ball.white,
            calib.candidates_seen,
        );
        assert_eq!(m.detected_frames, N_FRAMES, "{name}: {m}");
        assert!(
            m.mean_circularity >= 0.90,
            "{name}: circularity < 0.90: {m}"
        );
        assert!(
            m.radius_error_pct.unwrap() <= 5.0,
            "{name}: radius error > 5%: {m}"
        );
        assert_eq!(m.total_false_positives, 0, "{name}: false positives: {m}");
    }

    #[test]
    fn single_light_yellow_ball_meets_targets() {
        assert_single_color("light_yellow", LIGHT_YELLOW, 16.0);
    }

    #[test]
    fn single_deep_yellow_ball_meets_targets() {
        assert_single_color("deep_yellow", DEEP_YELLOW, 16.0);
    }

    #[test]
    fn single_white_ball_meets_targets() {
        assert_single_color("white", WHITE, 16.0);
    }

    #[test]
    fn single_orange_ball_meets_targets() {
        assert_single_color("orange", ORANGE, 16.0);
    }

    #[test]
    fn all_four_balls_in_view_auto_locks_onto_one() {
        let balls = [
            SyntheticBall {
                cx: 110.0,
                cy: 135.0,
                radius: 16.0,
                rgb: LIGHT_YELLOW,
            },
            SyntheticBall {
                cx: 210.0,
                cy: 135.0,
                radius: 16.0,
                rgb: DEEP_YELLOW,
            },
            SyntheticBall {
                cx: 310.0,
                cy: 135.0,
                radius: 16.0,
                rgb: WHITE,
            },
            SyntheticBall {
                cx: 400.0,
                cy: 135.0,
                radius: 16.0,
                rgb: ORANGE,
            },
        ];
        let frames = make_synthetic_sequence(W, H, &balls, N_FRAMES, 6);
        let refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let base = full_zone_cfg();
        let calib = auto_calibrate_sequence(&refs, W, H, &base)
            .expect("all-4 auto_calibrate_sequence returned None");
        assert!(
            calib.candidates_seen >= 4,
            "saw only {}",
            calib.candidates_seen
        );

        // Chosen ball should match one of the 4 ground-truth balls.
        let target = balls
            .iter()
            .min_by(|a, b| {
                (a.cx - calib.cx)
                    .hypot(a.cy - calib.cy)
                    .total_cmp(&(b.cx - calib.cx).hypot(b.cy - calib.cy))
            })
            .copied()
            .unwrap();
        assert!(
            (target.cx - calib.cx).hypot(target.cy - calib.cy) <= 3.0,
            "auto picked off-ball ({}, {})",
            calib.cx,
            calib.cy
        );

        let mut tuned = base;
        calib.apply(&mut tuned, 1.0);
        let m = evaluate_frames(
            &refs,
            W,
            H,
            &tuned,
            Some(GroundTruth {
                cx: target.cx,
                cy: target.cy,
                radius_px: target.radius,
            }),
            calib.ball.white,
            calib.candidates_seen,
        );
        assert_eq!(m.detected_frames, N_FRAMES, "all4: {m}");
        assert!(m.mean_circularity >= 0.90, "all4 circularity < 0.90: {m}");
        assert!(
            m.radius_error_pct.unwrap() <= 5.0,
            "all4 radius error > 5%: {m}"
        );
        assert_eq!(m.total_false_positives, 0, "all4 false positives: {m}");
    }

    #[test]
    fn ball_clicks_read_names_points_and_an_optional_radius() {
        let clicks =
            parse_ball_clicks("# comment\nwhite 10 20\n\norange 1.5 2.5 22 # measured\n").unwrap();
        assert_eq!(clicks.len(), 2);
        assert_eq!(
            clicks[0],
            BallClick {
                name: "white".into(),
                x: 10.0,
                y: 20.0,
                radius: None
            }
        );
        assert_eq!(clicks[1].radius, Some(22.0));
        assert!(parse_ball_clicks("white 10").is_err());
        assert!(parse_ball_clicks("white 10 y").is_err());
        assert!(parse_ball_clicks("white 10 20 inf").is_err());
    }

    /// The size gate only drops what the detector drops: a second ball of
    /// the same colour and size still counts, every frame; a speck of that
    /// colour below the radius limit does not.
    #[test]
    fn a_twin_ball_is_a_false_positive_and_a_small_speck_is_not() {
        let target = SyntheticBall {
            cx: 110.0,
            cy: 135.0,
            radius: 16.0,
            rgb: LIGHT_YELLOW,
        };
        let twin = SyntheticBall {
            cx: 300.0,
            cy: 135.0,
            ..target
        };
        let speck = SyntheticBall {
            cx: 300.0,
            cy: 135.0,
            radius: 4.0,
            ..target
        };
        let base = full_zone_cfg();
        let gt = Some(GroundTruth {
            cx: target.cx,
            cy: target.cy,
            radius_px: target.radius,
        });
        let tuned = |frames: &[Vec<u8>]| {
            let calib = auto_match_ball(&frames[0], W, H, target.cx, target.cy, &base)
                .expect("auto_match_ball failed");
            let mut cfg = base.clone();
            calib.apply(&mut cfg, 1.0);
            cfg
        };
        let frames = make_synthetic_sequence(W, H, &[target, twin], N_FRAMES, 6);
        let refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let m = evaluate_frames(&refs, W, H, &tuned(&frames), gt, false, 2);
        assert_eq!(m.total_false_positives, N_FRAMES, "twin: {m}");

        let frames = make_synthetic_sequence(W, H, &[target, speck], N_FRAMES, 6);
        let refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let m = evaluate_frames(&refs, W, H, &tuned(&frames), gt, false, 2);
        assert_eq!(m.total_false_positives, 0, "speck: {m}");
    }

    /// (c) Verify stray mask metrics count exact pixels, connected-component
    /// blobs, and percentage of frames with stray pixels -- and that components
    /// below the detector's min radius are suppressed from the mask (they can
    /// never become the ball, so they must not flicker): the injected 4x4
    /// speck stays invisible, the two 20x20 squares (bbox radius 10 >= the
    /// configured min radius 8) are counted as 800 px / 2 blobs on one frame.
    #[test]
    fn stray_metric_counts_known_injected_specks() {
        let ball_rgb = [230u8, 220, 40];
        let mut cfg = full_zone_cfg();
        cfg.start_zone_x_min = 0.0;
        cfg.start_zone_x_max = 1.0;
        cfg.track_zone_x_min = 0.0;
        cfg.track_zone_x_max = 1.0;
        cfg.roi_y_min = 0.0;
        cfg.roi_y_max = 1.0;
        cfg.min_radius_px = 8.0;
        cfg.max_radius_px = 35.0;

        let make_frame = |with_specks: bool| {
            let mut rgba = vec![0u8; W * H * 4];
            for y in 0..H as i32 {
                for x in 0..W as i32 {
                    let i = (y as usize * W + x as usize) * 4;
                    rgba[i + 3] = 255;
                    if (x - 120).pow(2) + (y - 120).pow(2) <= 16 * 16 {
                        rgba[i..i + 3].copy_from_slice(&ball_rgb);
                    }
                }
            }
            if with_specks {
                // Two 20x20 squares well outside 1.3 * 16 (~21 px) of (120, 120):
                // each survives 3x3 opening AND the min-radius suppression.
                for (sx, sy) in [(255usize, 75usize), (335usize, 175usize)] {
                    for dy in 0..20 {
                        for dx in 0..20 {
                            let i = ((sy + dy) * W + (sx + dx)) * 4;
                            rgba[i..i + 3].copy_from_slice(&ball_rgb);
                        }
                    }
                }
                // A 4x4 speck: below the min radius, suppressed from the mask.
                for dy in 0..4 {
                    for dx in 0..4 {
                        let i = ((200 + dy) * W + (400 + dx)) * 4;
                        rgba[i..i + 3].copy_from_slice(&ball_rgb);
                    }
                }
            }
            rgba
        };

        let f_specks = make_frame(true);
        let f_clean = make_frame(false);
        let m = evaluate_frames(&[&f_specks, &f_clean], W, H, &cfg, None, false, 1);
        assert_eq!(m.detected_frames, 2, "{m}");
        assert!((m.stray_px_mean - 400.0).abs() < 1e-3, "{m}");
        assert_eq!(m.stray_px_max, 800, "{m}");
        assert!((m.stray_blobs_mean - 1.0).abs() < 1e-3, "{m}");
        assert_eq!(m.stray_blobs_max, 2, "{m}");
        assert!((m.stray_frames_pct - 50.0).abs() < 1e-3, "{m}");
    }

    #[test]
    fn all_four_balls_targeted_click_each_isolates_only_itself() {
        let balls = [
            (
                "light_yellow",
                SyntheticBall {
                    cx: 110.0,
                    cy: 135.0,
                    radius: 16.0,
                    rgb: LIGHT_YELLOW,
                },
            ),
            (
                "deep_yellow",
                SyntheticBall {
                    cx: 210.0,
                    cy: 135.0,
                    radius: 16.0,
                    rgb: DEEP_YELLOW,
                },
            ),
            (
                "white",
                SyntheticBall {
                    cx: 310.0,
                    cy: 135.0,
                    radius: 16.0,
                    rgb: WHITE,
                },
            ),
            (
                "orange",
                SyntheticBall {
                    cx: 400.0,
                    cy: 135.0,
                    radius: 16.0,
                    rgb: ORANGE,
                },
            ),
        ];
        let specs: Vec<SyntheticBall> = balls.iter().map(|(_, b)| *b).collect();
        let frames = make_synthetic_sequence(W, H, &specs, N_FRAMES, 6);
        let refs: Vec<&[u8]> = frames.iter().map(|v| v.as_slice()).collect();
        let base = full_zone_cfg();

        for (name, ball) in balls {
            let match_res = auto_match_ball(&frames[0], W, H, ball.cx, ball.cy, &base)
                .unwrap_or_else(|| panic!("{name}: auto_match_ball failed"));
            let mut tuned = base.clone();
            match_res.apply(&mut tuned, 1.0);
            let m = evaluate_frames(
                &refs,
                W,
                H,
                &tuned,
                Some(GroundTruth {
                    cx: ball.cx,
                    cy: ball.cy,
                    radius_px: ball.radius,
                }),
                match_res.white,
                4,
            );
            assert_eq!(m.detected_frames, N_FRAMES, "{name}: {m}");
            assert!(
                m.mean_circularity >= 0.90,
                "{name}: circularity < 0.90: {m}"
            );
            assert!(
                m.radius_error_pct.unwrap() <= 5.0,
                "{name}: radius error > 5%: {m}"
            );
            assert_eq!(m.total_false_positives, 0, "{name}: false positives: {m}");
        }
    }
}

/// Real webcam frames: four balls (light yellow, orange, white, deep yellow)
/// on a grey-brown carpet, Razer Kiyo Pro Ultra at the tracking size (853x480),
/// cropped to the balls (230x230 from x 320, y 120), every 5th of 60 frames
/// recorded with `--putting-record`. On all 60 frames the per-ball click
/// calibration reads 0.906–0.945 round with no false positive (the full log is
/// kept in research/tests/putting-ball-colors-2026-12-23/); the gate below
/// leaves room for the 12-frame subset's noise.
#[cfg(test)]
mod real_frames {
    use super::*;

    const BALLS: [(&str, f32, f32); 4] = [
        ("light_yellow", 68.0, 63.0),
        ("orange", 136.0, 68.0),
        ("white", 73.0, 172.0),
        ("deep_yellow", 161.0, 167.0),
    ];

    fn frames() -> (Vec<Vec<u8>>, usize, usize) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/putting_tracker/ball_fixtures");
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("ball fixtures")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "png"))
            .collect();
        paths.sort();
        assert_eq!(paths.len(), 12, "fixture frames");
        let mut size = (0, 0);
        let frames = paths
            .iter()
            .map(|p| {
                let (rgba, w, h) = load_frame_rgba(p).expect("fixture frame");
                size = (w, h);
                rgba
            })
            .collect();
        (frames, size.0, size.1)
    }

    fn assert_good(name: &str, m: &EvalMetrics, n: usize) {
        assert_eq!(m.detected_frames, n, "{name}: {m}");
        assert!(m.mean_circularity >= 0.88, "{name}: not round: {m}");
        assert_eq!(m.total_false_positives, 0, "{name}: {m}");
        assert!(m.center_jitter_rms_px < 1.0, "{name}: jitter: {m}");
        assert!(m.radius_spread_pct < 5.0, "{name}: radius spread: {m}");
    }

    /// A click on each ball locks onto that ball alone: round, steady, and
    /// none of the other three balls (nor the carpet) passes its colour box.
    #[test]
    fn each_clicked_ball_is_round_and_alone() {
        let (frames, w, h) = frames();
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        let clicks: Vec<BallClick> = BALLS
            .iter()
            .map(|&(name, x, y)| BallClick {
                name: name.into(),
                x,
                y,
                radius: None,
            })
            .collect();
        for (name, metrics) in
            evaluate_clicks(&refs, w, h, &NativePuttingConfig::default(), &clicks)
        {
            let m = metrics.unwrap_or_else(|| panic!("{name}: no ball under the click"));
            assert_good(&name, &m, refs.len());
            let (x, y) = BALLS
                .iter()
                .find(|b| b.0 == name)
                .map(|b| (b.1, b.2))
                .unwrap();
            assert!(
                (m.mean_cx - x).hypot(m.mean_cy - y) < 4.0,
                "{name}: off the ball: {m}"
            );
        }
    }

    /// With no input, calibration picks one of the four balls by itself and
    /// that ball alone is found.
    #[test]
    fn zero_input_auto_locks_onto_one_ball() {
        let (frames, w, h) = frames();
        let refs: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
        let base = NativePuttingConfig::default();
        let calib = auto_calibrate_sequence(&refs, w, h, &base).expect("auto found no ball");
        let on_ball = BALLS
            .iter()
            .any(|&(_, x, y)| (calib.cx - x).hypot(calib.cy - y) < 4.0);
        assert!(on_ball, "auto picked ({}, {})", calib.cx, calib.cy);
        let mut tuned = base;
        calib.apply(&mut tuned, 1.0);
        let m = evaluate_frames(
            &refs,
            w,
            h,
            &tuned,
            None,
            calib.ball.white,
            calib.candidates_seen,
        );
        assert_good("auto", &m, refs.len());
    }
}
