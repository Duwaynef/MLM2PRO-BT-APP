//! `--putting-replay <dir>`: a recording from `--putting-record --seconds`
//! replayed through the tracker, offline, at the rate it was recorded at.
//!
//! Every frame goes through what the live tracker does to it — decode, shrink
//! to [`super::camera::TRACKING_HEIGHT`] when it is taller, detect — and the
//! detections go through [`super::state_machine::PuttTrackerState`] with the
//! recorded timestamps, so the reported putts are the ones the live tracker
//! would have reported. The calibration is always the built-in
//! ([`NativePuttingConfig::default`]), never the user's settings: the clicks in
//! `replay.txt` (`<name> <frame> <x> <y> [end_frame]`, the frame an `end`
//! naming the number in the frame's file name — `frame_00950.jpg` is frame
//! 950 — in tracking-size pixels of that frame), or — without that file — the
//! zero-input [`super::ball_match::auto_calibrate_sequence`] over the first 30
//! frames. `times.csv` keys its times by the same frame number, so a recording
//! with gaps (pruned frames) pairs every frame with its own time.
//!
//! An `end_frame` limits a ball's detections and putts to its own segment: a
//! recording where each ball is placed, rolled out and replaced has one roll
//! per ball, and the frames after a ball left the view belong to the next one.
//! Each segment also gets the putt direction that matches it — a ball is
//! placed where it is clicked and rolled away from there, so a ball resting on
//! the left half of the frame is a left-to-right putt and the start/track zones
//! mirror to the left; with the built-in right-to-left zones a left-side rest
//! never arms and the roll would report no putt however good the calibration.

use super::ball_match::{auto_calibrate_sequence, auto_match_ball};
use super::camera::TRACKING_HEIGHT;
use super::capture::shrink_rgb;
use super::eval::{load_frame_rgba, rgba_to_rgb};
use super::state_machine::{PuttResult, PuttTrackerState};
use super::vision::{
    count_stray_mask_stats, detect_ball_with_scratch, DetectedBall, StrayMaskStats, VisionScratch,
};
use super::NativePuttingConfig;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Frames the zero-input calibration looks at when there is no `replay.txt`.
const AUTO_CALIB_FRAMES: usize = 30;

/// One recorded frame, decoded and shrunk the way the tracker shrinks it.
struct ReplayFrame {
    /// RGBA at the size the detection runs in.
    rgba: Vec<u8>,
    w: usize,
    h: usize,
    /// Seconds since the recording started (`times.csv`).
    t_secs: f32,
    /// The frame number from the file name (`frame_00950.jpg` → 950): what
    /// `times.csv` and `replay.txt` name frames by, whatever the gaps.
    number: usize,
}

/// One ball to replay: its name, the radius its calibration fitted, the config
/// that calibration produced, and the frames its detections and putts come
/// from (inclusive). A ball with an `end_frame` in `replay.txt` only uses its
/// own segment; the rest of the recording belongs to the next ball.
#[derive(Debug)]
struct Calibration {
    name: String,
    radius_px: f32,
    cfg: NativePuttingConfig,
    segment: std::ops::RangeInclusive<usize>,
}

/// Everything one calibrated ball's replay says: its detections across the
/// frames and the putts the state machine reported. The stats are computed
/// from these, so a test can check them without parsing printed text.
struct BallReport {
    name: String,
    /// The radius the calibration fitted, in tracking pixels: the ruler for
    /// the missed-run and jump limits.
    radius_px: f32,
    /// The frames the detections and putts come from (inclusive).
    segment: std::ops::RangeInclusive<usize>,
    detections: Vec<Option<DetectedBall>>,
    putts: Vec<PuttResult>,
    /// Per-frame post-morphology stray mask pixel/blob counts outside the
    /// detected ball disc (`1.3 * r`).
    stray_stats: Vec<StrayMaskStats>,
}

/// The frame number in a frame file's name: the last run of digits, so
/// `frame_00950.jpg` and `frame_950.png` are both frame 950.
fn frame_number_from_name(path: &Path) -> Option<usize> {
    let stem = path.file_stem()?.to_str()?;
    stem.rsplit(|c: char| !c.is_ascii_digit())
        .find(|run| !run.is_empty())
        .and_then(|run| run.parse().ok())
}

/// The recorded frames as `(frame number, path)`, sorted by frame number:
/// `frame_00000.jpg`/`.png` and the like. Two files with the same number are
/// an error — the recording cannot say which one is the frame.
fn frame_paths(dir: &Path) -> Result<Vec<(usize, PathBuf)>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut paths: Vec<(usize, PathBuf)> = entries
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .as_deref(),
                    Some("png" | "jpg" | "jpeg"),
                )
        })
        .filter_map(|p| frame_number_from_name(&p).map(|number| (number, p)))
        .collect();
    if paths.is_empty() {
        return Err(format!(
            "no numbered PNG/JPG frames found in {}",
            dir.display()
        ));
    }
    paths.sort_by_key(|(number, _)| *number);
    for pair in paths.windows(2) {
        if pair[0].0 == pair[1].0 {
            return Err(format!(
                "{}: two frames are both number {}",
                dir.display(),
                pair[0].0
            ));
        }
    }
    Ok(paths)
}

/// The time of every frame in seconds since the recording started, one per
/// entry of `numbers` (the frame numbers, in playback order). `times.csv`
/// (`<frame_number>,<secs>` per line) keys frames by the number in their file
/// name, not by list position: a recording with gaps — pruned frames — pairs
/// every frame with its own time. Lines for frames the recording does not
/// have are ignored (a pruned recording keeps its full times); a frame the
/// file does not mention is an error naming the frame, because guessing a
/// time would place its putt wrong. With no file at all, every frame gets
/// 1/30 s.
fn load_times(path: &Path, numbers: &[usize]) -> Result<Vec<f32>, String> {
    const FALLBACK_FPS: f32 = 30.0;
    /// A recording longer than a day is not a putt recording; the cap also
    /// keeps the timestamps inside what an `Instant` can carry.
    const MAX_SECS: f32 = 86_400.0;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => {
            println!(
                "note: no times.csv at {}; assuming {FALLBACK_FPS:.0} fps",
                path.display()
            );
            return Ok(numbers
                .iter()
                .enumerate()
                .map(|(i, _)| i as f32 / FALLBACK_FPS)
                .collect());
        }
    };
    let mut by_number: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(',');
        let (Some(index), Some(secs), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!(
                "times.csv line {}: want <frame_number>,<secs>",
                n + 1
            ));
        };
        let (index, secs) = (index.trim(), secs.trim());
        let index: usize = index
            .parse()
            .map_err(|_| format!("times.csv line {}: {index:?} is not a frame number", n + 1))?;
        let secs: f32 = secs
            .parse()
            .map_err(|_| format!("times.csv line {}: {secs:?} is not a number", n + 1))?;
        if !secs.is_finite() || secs < 0.0 || secs > MAX_SECS {
            return Err(format!(
                "times.csv line {}: {secs} is not a time in seconds",
                n + 1
            ));
        }
        if by_number.insert(index, secs).is_some() {
            return Err(format!(
                "times.csv line {}: frame {index} has two times",
                n + 1
            ));
        }
    }
    let mut times = Vec::with_capacity(numbers.len());
    for &number in numbers {
        match by_number.get(&number) {
            Some(&t) => times.push(t),
            None => {
                return Err(format!(
                    "times.csv has no time for frame {number} ({})",
                    path.display()
                ))
            }
        }
    }
    Ok(times)
}

/// RGB24 to RGBA8 (what the matcher and the detector's callers want).
fn rgba_from_rgb(rgb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(rgb.len() / 3 * 4);
    for px in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    rgba
}

/// Decodes and shrinks every frame the way the tracker does: full size, or
/// tracking height when it is taller. Frames keep their file-name numbers,
/// and `times.csv` keys each frame's time by that number.
fn load_replay_frames(dir: &Path) -> Result<Vec<ReplayFrame>, String> {
    let paths = frame_paths(dir)?;
    let numbers: Vec<usize> = paths.iter().map(|(number, _)| *number).collect();
    let times = load_times(&dir.join("times.csv"), &numbers)?;
    let limit = TRACKING_HEIGHT as usize;
    let mut frames = Vec::with_capacity(paths.len());
    for (i, (number, path)) in paths.iter().enumerate() {
        let (rgba, mut w, mut h) =
            load_frame_rgba(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let rgba = if h > limit {
            let rgb = rgba_to_rgb(&rgba);
            let mut small = Vec::new();
            let (sw, sh) = shrink_rgb(&rgb, (w, h), limit, &mut small);
            (w, h) = (sw, sh);
            rgba_from_rgb(&small)
        } else {
            rgba
        };
        frames.push(ReplayFrame {
            rgba,
            w,
            h,
            t_secs: times[i],
            number: *number,
        });
    }
    Ok(frames)
}

/// One line of `replay.txt`: `<name> <frame> <x> <y> [end_frame]` — a click
/// on the ball in that frame, in tracking-size pixels of that frame, and
/// optionally the last frame of that ball's segment. `frame` and `end_frame`
/// are frame numbers — the number in the frame's file name (`frame_00950.jpg`
/// is 950), mapped to positions inside the recording, so a pruned recording
/// with gaps names the frames it still has. A recording where each ball is
/// placed, rolled out and replaced has one roll per ball: the frames after a
/// ball left the view belong to the next ball, so with an end frame the ball's
/// detections and putts come only from its click's frame to the end frame.
/// `#` starts a comment, like `balls.txt` for the eval harness.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayClick {
    pub name: String,
    /// The clicked frame's number.
    pub frame: usize,
    pub x: f32,
    pub y: f32,
    /// The segment's last frame's number, when given.
    pub end: Option<usize>,
}

pub fn parse_replay_clicks(text: &str) -> Result<Vec<ReplayClick>, String> {
    let mut clicks = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if !(4..=5).contains(&parts.len()) {
            return Err(format!(
                "replay.txt line {}: want <name> <frame> <x> <y> [end_frame]",
                n + 1
            ));
        }
        let frame: usize = parts[1].parse().map_err(|_| {
            format!(
                "replay.txt line {}: {:?} is not a frame number",
                n + 1,
                parts[1]
            )
        })?;
        let end: Option<usize> = if parts.len() == 5 {
            Some(parts[4].parse().map_err(|_| {
                format!(
                    "replay.txt line {}: {:?} is not a frame number",
                    n + 1,
                    parts[4]
                )
            })?)
        } else {
            None
        };
        let number = |i: usize| -> Result<f32, String> {
            parts[i]
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("replay.txt line {}: {:?} is not a number", n + 1, parts[i]))
        };
        clicks.push(ReplayClick {
            name: parts[0].to_string(),
            frame,
            x: number(2)?,
            y: number(3)?,
            end,
        });
    }
    Ok(clicks)
}

/// One calibration per `replay.txt` click. A click with no ball under it is
/// noted and skipped, like the eval harness does; a frame number the recording
/// does not have, or an end frame before the click or past its last frame, is
/// an error. An end frame inside a gap belongs to the last frame at or before
/// it — a segment never reaches past the frames it can show.
///
/// The ball's config also gets the putt direction that matches the recording:
/// a ball is placed where it is clicked and rolled away from there, so a ball
/// resting on the left half of the frame is a left-to-right putt and the
/// start/track zones mirror to the left. Without this the built-in
/// right-to-left zones never arm on a left-side rest and the roll reports no
/// putt no matter how good the calibration is.
fn click_calibrations(
    frames: &[ReplayFrame],
    base: &NativePuttingConfig,
    clicks: &[ReplayClick],
) -> Result<Vec<Calibration>, String> {
    let mut out = Vec::new();
    for click in clicks {
        let Some(start) = frames.iter().position(|f| f.number == click.frame) else {
            return Err(format!(
                "replay.txt: frame {} of {} is not a frame of the recording",
                click.frame, click.name
            ));
        };
        let frame = &frames[start];
        let segment = match click.end {
            Some(end) if end < click.frame => {
                return Err(format!(
                    "replay.txt: {} end frame {} is before its click frame {}",
                    click.name, end, click.frame
                ));
            }
            Some(end) if end > frames[frames.len() - 1].number => {
                return Err(format!(
                    "replay.txt: {} end frame {} is past the recording's last frame {}",
                    click.name,
                    end,
                    frames[frames.len() - 1].number
                ));
            }
            // The last frame at or before `end`: an end inside a gap stops at
            // the frame before the gap, the one the segment can actually show.
            Some(end) => {
                let last = frames
                    .iter()
                    .rposition(|f| f.number <= end)
                    .expect("the click's frame is at or before the end");
                start..=last
            }
            None => start..=frames.len() - 1,
        };
        match auto_match_ball(&frame.rgba, frame.w, frame.h, click.x, click.y, base) {
            Some(ball) => {
                let mut cfg = base.clone();
                ball.apply(&mut cfg, 1.0);
                let right_to_left = click.x >= frame.w as f32 / 2.0;
                cfg.set_direction_right_to_left(right_to_left);
                // The segment in frame numbers, the recording's own naming.
                println!(
                    "ball {}: segment frames {}..={}, direction {}",
                    click.name,
                    frames[*segment.start()].number,
                    frames[*segment.end()].number,
                    if right_to_left {
                        "right-to-left"
                    } else {
                        "left-to-right"
                    }
                );
                out.push(Calibration {
                    name: click.name.clone(),
                    radius_px: ball.radius_px,
                    cfg,
                    segment,
                });
            }
            None => println!(
                "ball {}: no ball under the click in frame {}",
                click.name, click.frame
            ),
        }
    }
    if out.is_empty() {
        return Err("no ball under any click in replay.txt".to_string());
    }
    Ok(out)
}

/// Runs every frame through the detector and the state machine, at the
/// recorded times. Pureplay is off: the replay reports what the tracker
/// measures, nothing the app state would scale.
fn track(
    frames: &[ReplayFrame],
    cfg: &NativePuttingConfig,
) -> (
    Vec<Option<DetectedBall>>,
    Vec<PuttResult>,
    Vec<StrayMaskStats>,
) {
    let mut machine = PuttTrackerState::new();
    machine.set_pureplay_active(false);
    let mut scratch = VisionScratch::default();
    let start = Instant::now();
    let mut detections = Vec::with_capacity(frames.len());
    let mut stray_stats = Vec::with_capacity(frames.len());
    let mut putts = Vec::new();
    let mut previous = 0.0f32;
    for frame in frames {
        // The state machine counts on time going forwards (a backwards step
        // would panic its `duration_since`), so a recording whose times.csv
        // goes backwards is fed forwards instead.
        let t_secs = frame.t_secs.max(previous);
        previous = t_secs;
        let rgb = rgba_to_rgb(&frame.rgba);
        let ball = detect_ball_with_scratch(&rgb, frame.w, frame.h, cfg, &mut scratch);
        stray_stats.push(count_stray_mask_stats(
            &scratch.mask,
            frame.w,
            scratch.roi_y0,
            scratch.roi_y1,
            ball.map(|b| (b.cx, b.cy, b.radius_px)),
        ));
        let now = start + Duration::from_secs_f64(f64::from(t_secs));
        if let Some(putt) = machine.update_at(now, ball, frame.w as f32, frame.h as f32, cfg) {
            putts.push(putt);
        }
        detections.push(ball);
    }
    (detections, putts, stray_stats)
}

/// How many detections fall in each fifth of the frame width: where along the
/// putt the ball was seen.
fn fifth_counts(detections: &[Option<DetectedBall>], w: usize) -> [usize; 5] {
    let mut counts = [0usize; 5];
    if w == 0 {
        return counts;
    }
    for d in detections.iter().flatten() {
        let frac = (d.cx / w as f32).clamp(0.0, 1.0);
        counts[((frac * 5.0) as usize).min(4)] += 1;
    }
    counts
}

/// The longest run of frames in a row without the ball, between its first and
/// last detection, counted only from the frame after the last detection before
/// the ball had moved more than `3 * radius` radii from where it first
/// appeared: misses while the ball sits are detector flicker at rest, misses
/// once it is on its way are a lost putt.
fn longest_missed_run(detections: &[Option<DetectedBall>], radius: f32) -> usize {
    let (Some(first), Some(last)) = (
        detections.iter().position(Option::is_some),
        detections.iter().rposition(Option::is_some),
    ) else {
        return 0;
    };
    let origin = detections[first].as_ref().map(|b| (b.cx, b.cy));
    let moved =
        |b: &DetectedBall| origin.is_some_and(|(x, y)| (b.cx - x).hypot(b.cy - y) > 3.0 * radius);
    // The first detection clearly off the resting spot. None: the ball never
    // moved, and its misses are flicker, not a lost putt.
    let Some(moved_at) = detections[first..=last]
        .iter()
        .position(|d| d.as_ref().is_some_and(moved))
        .map(|i| first + i)
    else {
        return 0;
    };
    // The last detection before that: the run starts with the next frame.
    let start = detections[first..moved_at]
        .iter()
        .rposition(Option::is_some)
        .map_or(first, |i| first + i)
        + 1;
    detections[start..=last]
        .iter()
        .fold((0usize, 0usize), |(best, run), d| {
            if d.is_none() {
                (best.max(run + 1), run + 1)
            } else {
                (best, 0)
            }
        })
        .0
}

/// Consecutive detections more than `6 * radius` apart within one frame: a
/// ball does not travel that far between two frames, so one of them is not
/// the ball. Reported as a possible false positive.
fn jump_count(detections: &[Option<DetectedBall>], radius: f32) -> usize {
    let limit = 6.0 * radius;
    detections
        .windows(2)
        .filter(|pair| {
            let (Some(a), Some(b)) = (pair[0].as_ref(), pair[1].as_ref()) else {
                return false;
            };
            (a.cx - b.cx).hypot(a.cy - b.cy) > limit
        })
        .count()
}

fn print_report(report: &BallReport, frames: &[ReplayFrame], w: usize) {
    let detected = report.detections.iter().filter(|d| d.is_some()).count();
    let fifths = fifth_counts(&report.detections, w);
    // The segment in frame numbers, the recording's own naming — not the
    // positions they sit at once a recording has gaps.
    let (Some(first), Some(last)) = (
        frames.get(*report.segment.start()),
        frames.get(*report.segment.end()),
    ) else {
        return;
    };
    println!(
        "ball {}: {}/{} frames detected (frames {}..={})",
        report.name,
        detected,
        report.detections.len(),
        first.number,
        last.number
    );
    println!(
        "  width: 0-20%: {}  20-40%: {}  40-60%: {}  60-80%: {}  80-100%: {}",
        fifths[0], fifths[1], fifths[2], fifths[3], fifths[4]
    );
    println!(
        "  longest missed run once the ball moved: {} frame(s)",
        longest_missed_run(&report.detections, report.radius_px)
    );
    println!(
        "  jumps: {} (possible false positive: consecutive detections more than 6 radii apart in one frame)",
        jump_count(&report.detections, report.radius_px)
    );
    let (px_sum, px_max, blob_sum, blob_max, frames_with_stray) = report.stray_stats.iter().fold(
        (0usize, 0usize, 0usize, 0usize, 0usize),
        |(ps, pm, bs, bm, fw), s| {
            (
                ps + s.pixels,
                pm.max(s.pixels),
                bs + s.blobs,
                bm.max(s.blobs),
                fw + usize::from(s.pixels > 0),
            )
        },
    );
    let nf = report.stray_stats.len().max(1) as f32;
    println!(
        "  stray mask: px mean={:.1} max={px_max}  blobs mean={:.2} max={blob_max}  frames with stray={:.0}%",
        px_sum as f32 / nf,
        blob_sum as f32 / nf,
        frames_with_stray as f32 / nf * 100.0,
    );
    if report.putts.is_empty() {
        println!("  putts: none");
    } else {
        for (i, putt) in report.putts.iter().enumerate() {
            println!(
                "  putt {}: {:.2} mph, HLA {:.1} deg, ball_radius_px {:.1}",
                i + 1,
                putt.ball_speed,
                putt.hla_deg,
                putt.ball_radius_px
            );
        }
    }
}

/// Replays the recording in `dir`: loads the frames and times, calibrates
/// (replay.txt clicks or the automatic sequence), runs every calibration
/// through the detector and the state machine, and prints one report per ball.
fn replay(dir: &Path) -> Result<Vec<BallReport>, String> {
    let frames = load_replay_frames(dir)?;
    let (w, h) = (frames[0].w, frames[0].h);
    println!(
        "putting-replay: {} ({} frames, {w}x{h})",
        dir.display(),
        frames.len()
    );
    let base = NativePuttingConfig::default();
    let clicks_path = dir.join("replay.txt");
    let calibrations = if clicks_path.is_file() {
        let text = std::fs::read_to_string(&clicks_path)
            .map_err(|e| format!("{}: {e}", clicks_path.display()))?;
        let clicks = parse_replay_clicks(&text)?;
        if clicks.is_empty() {
            return Err("replay.txt has no clicks".to_string());
        }
        println!("calibration: replay.txt, {} click(s)", clicks.len());
        click_calibrations(&frames, &base, &clicks)?
    } else {
        let take = frames.len().min(AUTO_CALIB_FRAMES);
        println!("calibration: automatic over the first {take} frame(s)");
        let refs: Vec<&[u8]> = frames[..take].iter().map(|f| f.rgba.as_slice()).collect();
        let calib = auto_calibrate_sequence(&refs, w, h, &base).ok_or_else(|| {
            format!("auto-calibration found no ball in the first {take} frame(s)")
        })?;
        let mut cfg = base.clone();
        calib.apply(&mut cfg, 1.0);
        // The same direction rule as a click: the ball the auto-calibration
        // picked rests where a putt starts, so its side of the frame says
        // which way the putt went.
        let right_to_left = calib.cx >= w as f32 / 2.0;
        cfg.set_direction_right_to_left(right_to_left);
        vec![Calibration {
            name: "auto".to_string(),
            radius_px: calib.ball.radius_px,
            cfg,
            segment: 0..=frames.len() - 1,
        }]
    };
    let mut reports = Vec::with_capacity(calibrations.len());
    for cal in calibrations {
        let (detections, putts, stray_stats) = track(&frames[cal.segment.clone()], &cal.cfg);
        let report = BallReport {
            name: cal.name,
            radius_px: cal.radius_px,
            segment: cal.segment,
            detections,
            putts,
            stray_stats,
        };
        print_report(&report, &frames, w);
        reports.push(report);
    }
    Ok(reports)
}

/// CLI entry point for `--putting-replay <dir>`.
pub fn run_cli(dir: &Path) -> i32 {
    match replay(dir) {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ball_at(cx: f32) -> Option<DetectedBall> {
        Some(DetectedBall {
            cx,
            cy: 0.0,
            radius_px: 10.0,
            area: 314,
            blurred: false,
        })
    }

    #[test]
    fn times_pair_with_frames_by_number_not_position() {
        let guard = crate::testdirs::TempDirGuard::new("putting-replay-times");
        let path = guard.path().join("times.csv");
        // No file: 1/30 s per frame, in list order.
        let numbers = [0usize, 1, 5, 9];
        let times = load_times(&path, &numbers).unwrap();
        assert_eq!(times, vec![0.0, 1.0 / 30.0, 2.0 / 30.0, 3.0 / 30.0]);
        // The file keys frames by their number: frame 5 reads its own time,
        // not the time sitting at its list position.
        std::fs::write(&path, "0,0.0\n1,0.033\n5,0.2\n9,0.45\n").unwrap();
        let times = load_times(&path, &numbers).unwrap();
        assert!(times[0].abs() < 1e-6, "{times:?}");
        assert!((times[1] - 0.033).abs() < 1e-6, "{times:?}");
        assert!((times[2] - 0.2).abs() < 1e-6, "{times:?}");
        assert!((times[3] - 0.45).abs() < 1e-6, "{times:?}");
        // A frame the file does not mention is an error naming the frame:
        // guessing a time would place its putt wrong.
        std::fs::write(&path, "0,0.0\n1,0.033\n").unwrap();
        let err = load_times(&path, &[0, 1, 5]).unwrap_err();
        assert!(err.contains("frame 5"), "{err}");
        // Lines for frames the recording does not have are ignored: a pruned
        // recording keeps its full times.
        std::fs::write(&path, "0,0.0\n7,0.5\n1,0.033\n").unwrap();
        let times = load_times(&path, &[0, 1]).unwrap();
        assert!(
            times[0].abs() < 1e-6 && (times[1] - 0.033).abs() < 1e-6,
            "{times:?}"
        );
        // Bad lines are errors, not panics.
        for bad in [
            "0", "0,1,2", "x,1", "0,x", "-1,0.5", "0,-1", "0,1\n0,2", "0,nan", "0,inf",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(
                load_times(&path, &[0, 1, 5]).is_err(),
                "{bad:?} was accepted"
            );
        }
    }

    #[test]
    fn frame_numbers_come_from_the_file_names() {
        let n = |name: &str| frame_number_from_name(std::path::Path::new(name));
        assert_eq!(n("frame_00950.jpg"), Some(950));
        assert_eq!(n("frame_950.png"), Some(950));
        assert_eq!(n("00950.png"), Some(950));
        assert_eq!(n("frame_000.png"), Some(0));
        assert_eq!(n("img_frame_12_copy.jpg"), Some(12));
        assert_eq!(n("frame.png"), None);
        assert_eq!(n("no digits here.jpg"), None);
    }

    #[test]
    fn replay_txt_lines_parse() {
        let clicks = parse_replay_clicks(
            "# comment\norange 0 10 20\n\nwhite 12 1.5 2.5 # note\nlight_yellow 1008 186 258 1082\n",
        )
        .unwrap();
        assert_eq!(clicks.len(), 3);
        assert_eq!(
            clicks[0],
            ReplayClick {
                name: "orange".into(),
                frame: 0,
                x: 10.0,
                y: 20.0,
                end: None
            }
        );
        assert_eq!(clicks[1].frame, 12);
        assert!((clicks[1].x - 1.5).abs() < 1e-6);
        assert_eq!(clicks[1].end, None);
        // The optional end frame.
        assert_eq!(
            clicks[2],
            ReplayClick {
                name: "light_yellow".into(),
                frame: 1008,
                x: 186.0,
                y: 258.0,
                end: Some(1082)
            }
        );
        for bad in [
            "orange 0 10",
            "orange x 10 20",
            "orange -1 10 20",
            "orange 0 10 20 30 40",
            "orange 0 10 20 x",
            "orange 0 10 20 nan",
            "orange 0 nan 20",
        ] {
            assert!(parse_replay_clicks(bad).is_err(), "{bad:?} was accepted");
        }
    }

    /// The end frame is a frame number: before the click or past the
    /// recording's last frame it is an error, named for the ball; so is a
    /// click on a frame number the recording does not have.
    #[test]
    fn replay_txt_end_frame_is_validated() {
        let frames = vec![
            ReplayFrame {
                rgba: vec![0u8; 4 * 4 * 4],
                w: 4,
                h: 4,
                t_secs: 0.0,
                number: 0,
            },
            ReplayFrame {
                rgba: vec![0u8; 4 * 4 * 4],
                w: 4,
                h: 4,
                t_secs: 1.0 / 30.0,
                number: 1,
            },
        ];
        let base = NativePuttingConfig::default();
        let click = |frame, end| ReplayClick {
            name: "a".into(),
            frame,
            x: 1.0,
            y: 1.0,
            end,
        };
        let err = click_calibrations(&frames, &base, &[click(0, Some(5))]).unwrap_err();
        assert!(err.contains("past the recording's last frame 1"), "{err}");
        let err = click_calibrations(&frames, &base, &[click(1, Some(0))]).unwrap_err();
        assert!(err.contains("before its click frame"), "{err}");
        let err = click_calibrations(&frames, &base, &[click(2, None)]).unwrap_err();
        assert!(err.contains("frame 2 of a is not a frame"), "{err}");
    }

    /// `replay.txt` names frames by their number: a click on frame 10 of a
    /// recording numbered 0, 1, 2, 10, 11 lands on the frame numbered 10
    /// (position 3), not on a position the gaps make wrong; an end frame
    /// inside the gap stops at the last frame at or before it.
    #[test]
    fn clicks_and_ends_are_frame_numbers_across_gaps() {
        let frame = |number: usize| ReplayFrame {
            rgba: draw_frame(60, 40, 30.0, 20.0, 9.0),
            w: 60,
            h: 40,
            t_secs: number as f32 / 30.0,
            number,
        };
        let frames = vec![frame(0), frame(1), frame(2), frame(10), frame(11)];
        let base = NativePuttingConfig::default();
        let click = |frame, end| ReplayClick {
            name: "a".into(),
            frame,
            x: 30.0,
            y: 20.0,
            end,
        };
        // A click on frame 10: the ball is under the click on every frame, so
        // a calibration that lands at all means it read the frame numbered 10
        // — and its segment starts at that frame's position.
        let cals = click_calibrations(&frames, &base, &[click(10, None)]).unwrap();
        assert_eq!(cals[0].segment, 3..=4);
        // An end frame inside the gap (5 lies between 2 and 10): the segment
        // stops at the last frame at or before it — frame 2, position 2.
        let cals = click_calibrations(&frames, &base, &[click(0, Some(5))]).unwrap();
        assert_eq!(cals[0].segment, 0..=2);
        // An end frame on a real frame: that frame ends the segment.
        let cals = click_calibrations(&frames, &base, &[click(0, Some(10))]).unwrap();
        assert_eq!(cals[0].segment, 0..=3);
        let cals = click_calibrations(&frames, &base, &[click(0, Some(11))]).unwrap();
        assert_eq!(cals[0].segment, 0..=4);
        // A frame number the recording does not have, and an end past its
        // last frame, are errors naming the number.
        let err = click_calibrations(&frames, &base, &[click(7, None)]).unwrap_err();
        assert!(err.contains("frame 7"), "{err}");
        let err = click_calibrations(&frames, &base, &[click(0, Some(12))]).unwrap_err();
        assert!(err.contains("past the recording's last frame 11"), "{err}");
    }

    #[test]
    fn fifth_counts_split_the_width() {
        let detections = [
            ball_at(5.0),
            ball_at(25.0),
            ball_at(45.0),
            ball_at(65.0),
            ball_at(85.0),
            ball_at(100.0),
            None,
        ];
        assert_eq!(fifth_counts(&detections, 100), [1, 1, 1, 1, 2]);
        assert_eq!(fifth_counts(&[], 0), [0, 0, 0, 0, 0]);
    }

    #[test]
    fn missed_runs_count_only_once_the_ball_moved() {
        // Never seen: nothing to count.
        assert_eq!(longest_missed_run(&[None, None], 10.0), 0);
        // At rest, however many flickers: the ball never moved more than
        // 3 radii, so no run counts.
        assert_eq!(
            longest_missed_run(&[ball_at(100.0), None, None, ball_at(102.0), None], 10.0),
            0
        );
        // The ball moves (100 px > 3 radii) and is lost for 3 frames before
        // reappearing: the run is 3.
        assert_eq!(
            longest_missed_run(&[ball_at(100.0), None, None, None, ball_at(200.0)], 10.0),
            3
        );
        // The longest of the runs wins; the miss before the ball moved does
        // not count.
        assert_eq!(
            longest_missed_run(
                &[
                    ball_at(100.0),
                    None,
                    ball_at(105.0),
                    None,
                    None,
                    ball_at(140.0),
                    None,
                    None,
                    None,
                    None,
                    ball_at(400.0),
                ],
                10.0
            ),
            4
        );
    }

    #[test]
    fn jumps_count_consecutive_detections_far_apart() {
        // 61 px > 6 radii (60) in one frame: one jump.
        assert_eq!(jump_count(&[ball_at(100.0), ball_at(161.0)], 10.0), 1);
        // Exactly 6 radii is not more than 6 radii.
        assert_eq!(jump_count(&[ball_at(100.0), ball_at(160.0)], 10.0), 0);
        // A miss between the two: not consecutive frames, not a jump.
        assert_eq!(jump_count(&[ball_at(100.0), None, ball_at(300.0)], 10.0), 0);
        // Two jumps in one sequence.
        assert_eq!(
            jump_count(
                &[
                    ball_at(10.0),
                    ball_at(200.0),
                    ball_at(210.0),
                    ball_at(400.0)
                ],
                10.0
            ),
            2
        );
    }

    /// One frame as `simulated_putts` draws a putt: a flat orange ball on a
    /// green mat, at `cx`, `cy`.
    fn draw_frame(w: usize, h: usize, cx: f32, cy: f32, radius: f32) -> Vec<u8> {
        const MAT: [u8; 3] = [50, 95, 60];
        const BALL: [u8; 3] = [245, 125, 30];
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                let color = if dx * dx + dy * dy <= radius * radius {
                    BALL
                } else {
                    MAT
                };
                let i = (y * w + x) * 4;
                rgba[i..i + 3].copy_from_slice(&color);
                rgba[i + 3] = 255;
            }
        }
        rgba
    }

    /// End to end: synthetic PNG frames of an orange ball at rest in the
    /// start zone and then rolling left at 2 mph, with `times.csv` and a
    /// `replay.txt` click, replay to exactly one putt within 10% of the
    /// drawn speed.
    #[test]
    fn a_drawn_putt_replays_to_exactly_one_putt() {
        let guard = crate::testdirs::TempDirGuard::new("putting-replay-e2e");
        let dir = guard.path();
        const W: usize = 853;
        const H: usize = 480;
        const RADIUS: f32 = 20.0;
        const REST_X: f32 = 700.0;
        const REST_Y: f32 = 240.0;
        const REST_FRAMES: usize = 12;
        const FPS: f32 = 30.0;
        const DRAWN_MPH: f32 = 2.0;
        // The drawn speed in pixels per frame: 2 mph over a ball of the
        // regulation diameter the calibration fits.
        let px_per_m = RADIUS * 2.0 / 0.04267;
        let px_per_frame = DRAWN_MPH / 2.23694 * px_per_m / FPS;
        let mut times = String::new();
        for k in 0..45usize {
            let x = if k < REST_FRAMES {
                REST_X
            } else {
                REST_X - (k - REST_FRAMES + 1) as f32 * px_per_frame
            };
            let path = dir.join(format!("frame_{k:05}.png"));
            let rgba = draw_frame(W, H, x, REST_Y, RADIUS);
            image::save_buffer(&path, &rgba, W as u32, H as u32, image::ColorType::Rgba8)
                .expect("drawn frame");
            times.push_str(&format!("{k},{:.6}\n", k as f32 / FPS));
        }
        std::fs::write(dir.join("times.csv"), times).expect("times.csv");
        std::fs::write(
            dir.join("replay.txt"),
            format!("orange 0 {REST_X} {REST_Y}\n"),
        )
        .expect("replay.txt");

        let reports = replay(dir).expect("replay of the drawn frames");
        assert_eq!(reports.len(), 1);
        let report = &reports[0];
        assert_eq!(report.name, "orange");
        assert_eq!(report.putts.len(), 1, "{:?}", report.putts);
        let measured = report.putts[0].ball_speed;
        assert!(
            (measured - DRAWN_MPH).abs() <= 0.1 * DRAWN_MPH,
            "drawn {DRAWN_MPH} mph, measured {measured}"
        );
        // The ball was seen along the whole roll and never jumped.
        assert!(report.detections.iter().flatten().count() >= 30);
        assert_eq!(jump_count(&report.detections, report.radius_px), 0);

        // With an end frame the ball's stats only use its own segment: cut off
        // mid-roll, the segment sees the ball for exactly those frames and the
        // putt never finishes inside it.
        std::fs::write(
            dir.join("replay.txt"),
            format!("orange 0 {REST_X} {REST_Y} 20\n"),
        )
        .expect("replay.txt");
        let reports = replay(dir).expect("replay with an end frame");
        assert_eq!(reports[0].detections.len(), 21, "frames 0..=20");
        assert_eq!(reports[0].putts.len(), 0, "the roll is cut off mid-track");

        // Without replay.txt the zero-input calibration takes over and finds
        // the same ball: the same one putt, at the same speed.
        std::fs::remove_file(dir.join("replay.txt")).expect("replay.txt");
        let reports = replay(dir).expect("replay without replay.txt");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].name, "auto");
        assert_eq!(reports[0].putts.len(), 1, "{:?}", reports[0].putts);
        let measured = reports[0].putts[0].ball_speed;
        assert!(
            (measured - DRAWN_MPH).abs() <= 0.1 * DRAWN_MPH,
            "auto: drawn {DRAWN_MPH} mph, measured {measured}"
        );
    }
}
