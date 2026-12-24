//! Ball color/radius calibration:
//! - [`auto_match_ball`]: from one click on a camera frame, work out the ball's
//!   adaptive HSV thresholds and fitted pixel radius.
//! - [`auto_calibrate_sequence`]: zero-input automatic ball discovery, target
//!   selection, adaptive HSV calibration (with inter-ball separation), and
//!   circle fitting.
//!
//! Pure functions on RGBA frames, so they are unit-tested on synthetic scenes.

use super::vision::{
    build_detection_mask_with_scratch, compute_blob_metrics, fill_holes_in_local_mask,
    hsv_in_range, is_plausible_ball, morphological_open_scaled, rgb_to_hsv_opencv, roi_rows,
    VisionScratch, ZoneColumns,
};
use super::NativePuttingConfig;

/// Radius of the circular patch around a click that is measured for initial color.
const SAMPLE_HALF: i32 = 4;
/// Fewest usable pixels around a click.
const MIN_SAMPLES: usize = 12;
/// Darker than this is no ball (shadow, black rubber).
const MIN_BALL_VALUE: u8 = 45;
/// Strict white-ball saturation thresholds: keeps pale/light yellow balls from
/// being misclassified as white (which would drop hue filtering and match
/// white balls and bright highlights).
const WHITE_MAX_MEDIAN_SAT: u8 = 42;
const WHITE_MAX_P75_SAT: u8 = 58;
/// A white ball's saturation cap never goes above this, rim or not: beyond
/// it, pale coloured balls and tinted floors pass.
const WHITE_MAX_S_CAP: u8 = 72;
/// Smallest and largest blob that count as a ball, in frame pixels of radius.
const MIN_MATCH_RADIUS: f32 = 3.0;
/// The blob search stays inside this many pixels around a click.
const SEARCH_HALF: i32 = 90;
/// The roundness (`4πA/P²`) a blob must show to be accepted as a ball to
/// calibrate from — the click's match, the brightness rescue's blob and the
/// cleaning check all gate on it. Stricter than the detector's
/// [`super::vision::MIN_BALL_CIRCULARITY`] (0.58) on purpose: the detector
/// keeps whatever is left of a ball's mask, but calibration hands this range
/// to every frame, and a blob that is only barely round is one a shading
/// change or a mat seam could turn into a crescent — better to refuse the
/// click than to save a range that tracks a half-ball.
const MIN_MATCH_CIRCULARITY: f32 = 0.60;

/// What one click or auto-calibration found for the target ball.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BallMatchResult {
    pub hsv_min: [u8; 3],
    pub hsv_max: [u8; 3],
    /// Fitted radius of the ball, in the pixels of the source frame.
    pub radius_px: f32,
    /// A white or near-achromatic ball (the hue is not used).
    pub white: bool,
    /// Post-morphology stray mask pixels outside the ball disc (and any other
    /// known balls) remaining after background cleaning. Non-zero means no
    /// tighter round range could eliminate all background specks, which will
    /// otherwise flicker in the live detection mask.
    pub stray_px_after: u32,
}

impl BallMatchResult {
    /// Put the match into a config. `scale` turns frame pixels into the pixels
    /// the tracker measures in (tracking height / frame height).
    pub fn apply(&self, cfg: &mut NativePuttingConfig, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let r = self.radius_px * scale;
        cfg.hsv_min = self.hsv_min;
        cfg.hsv_max = self.hsv_max;
        cfg.min_radius_px = (0.55 * r).max(4.0);
        cfg.max_radius_px = (1.6 * r).max(cfg.min_radius_px + 2.0);
    }
}

/// Result of zero-input automatic ball calibration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoCalibResult {
    pub ball: BallMatchResult,
    /// Fitted ball center in source-frame pixel coordinates.
    pub cx: f32,
    pub cy: f32,
    /// Mask circularity `4πA / P²` of the selected candidate.
    pub circularity: f32,
    /// Fill ratio vs enclosing circle of the selected candidate.
    pub enclosing_fill: f32,
    /// Composite selection score.
    pub score: f32,
    /// Number of distinct round ball candidates discovered.
    pub candidates_seen: usize,
    /// Number of frames used to calibrate.
    pub frames_used: usize,
}

impl AutoCalibResult {
    /// Apply the calibrated HSV model and the radius window round the fitted
    /// radius, exactly as [`BallMatchResult::apply`] does.
    pub fn apply(&self, cfg: &mut NativePuttingConfig, scale: f32) {
        // Exactly what a click on this ball puts in: the same radius window
        // keeps the detector's opening the same size (a tighter window moved
        // a 22 px ball over the two-pass opening and ate its rim).
        self.ball.apply(cfg, scale);
    }
}

fn percentile_u8(sorted: &[u8], p: f32) -> u8 {
    let i = ((sorted.len() - 1) as f32 * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn percentile_f32(sorted: &[f32], p: f32) -> f32 {
    let i = ((sorted.len() - 1) as f32 * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

/// Shortest signed angular distance from `a` to `b` in OpenCV hue space `0..180`.
/// Result lies in `[-90.0, 90.0]`.
fn hue_signed_diff(a: f32, b: f32) -> f32 {
    let mut d = (b - a).rem_euclid(180.0);
    if d > 90.0 {
        d -= 180.0;
    }
    d
}

/// Hue (OpenCV, 0..180) is a circle: returns `(mean, p10_signed, p90_signed, p90_abs_spread)`.
fn circular_hue_stats(hues: &[u8]) -> (f32, f32, f32, f32) {
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    for &h in hues {
        let a = h as f32 * std::f32::consts::PI / 90.0;
        sx += a.cos();
        sy += a.sin();
    }
    let mean = sy.atan2(sx).rem_euclid(std::f32::consts::TAU) * 90.0 / std::f32::consts::PI;
    let mut signed: Vec<f32> = hues
        .iter()
        .map(|&h| hue_signed_diff(mean, h as f32))
        .collect();
    signed.sort_by(|a, b| a.total_cmp(b));
    let mut abs_devs: Vec<f32> = signed.iter().map(|d| d.abs()).collect();
    abs_devs.sort_by(|a, b| a.total_cmp(b));
    let p10 = percentile_f32(&signed, 0.10);
    let p90 = percentile_f32(&signed, 0.90);
    let spread = percentile_f32(&abs_devs, 0.90);
    (mean, p10, p90, spread)
}

#[inline]
fn pixel_hsv(rgba: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
    let i = (y * w + x) * 4;
    rgb_to_hsv_opencv(rgba[i], rgba[i + 1], rgba[i + 2])
}

/// Remove specular highlight pixels (very high V, much lower S than the
/// sample's upper-quartile S) when enough body pixels remain.
fn filter_ball_samples(samples: &[[u8; 3]]) -> Vec<[u8; 3]> {
    let lit: Vec<[u8; 3]> = samples
        .iter()
        .copied()
        .filter(|p| p[2] >= MIN_BALL_VALUE)
        .collect();
    if lit.len() < MIN_SAMPLES {
        return samples.to_vec();
    }
    let mut sats: Vec<u8> = lit.iter().map(|p| p[1]).collect();
    sats.sort_unstable();
    let p75_s = percentile_u8(&sats, 0.75);
    // Only filter highlights when the ball itself has meaningful saturation.
    if p75_s < 55 {
        return lit;
    }
    let body_sat_floor = (p75_s as f32 * 0.55) as u8;
    let body: Vec<[u8; 3]> = lit
        .iter()
        .copied()
        .filter(|p| !(p[2] >= 225 && p[1] < body_sat_floor))
        .collect();
    if body.len() >= MIN_SAMPLES {
        body
    } else {
        lit
    }
}

/// `(hsv_min, hsv_max, white, med_hsv)` of a ball's colour.
type HsvRange = ([u8; 3], [u8; 3], bool, [u8; 3]);

/// A segmented blob: its pixels, its shape metrics and whether it touches the search window's edge.
type SegmentedBlob = (Vec<(i32, i32)>, super::vision::BlobMetrics, bool);

/// Build adaptive HSV thresholds from filtered interior ball pixels.
/// Returns `Some((hsv_min, hsv_max, white, med_hsv))`.
fn build_hsv_range(samples: &[[u8; 3]]) -> Option<HsvRange> {
    if samples.len() < MIN_SAMPLES {
        return None;
    }
    let filtered = filter_ball_samples(samples);
    let mut sats: Vec<u8> = filtered.iter().map(|p| p[1]).collect();
    let mut vals: Vec<u8> = filtered.iter().map(|p| p[2]).collect();
    sats.sort_unstable();
    vals.sort_unstable();

    let med_s = percentile_u8(&sats, 0.50);
    let p75_s = percentile_u8(&sats, 0.75);
    let med_v = percentile_u8(&vals, 0.50);
    if med_v < MIN_BALL_VALUE {
        return None;
    }

    let white = med_s < WHITE_MAX_MEDIAN_SAT && p75_s < WHITE_MAX_P75_SAT;
    let (hsv_min, hsv_max, med_h) = if white {
        let p95_s = percentile_u8(&sats, 0.95);
        let p05_v = percentile_u8(&vals, 0.05);
        let s_max = (p95_s as u16 + 18).clamp(32, 65) as u8;
        let v_min = p05_v.saturating_sub(35).max(115);
        ([0, 0, v_min], [180, s_max, 255], 0u8)
    } else {
        let hues: Vec<u8> = filtered
            .iter()
            .filter(|p| p[1] >= 25)
            .map(|p| p[0])
            .collect();
        let hues = if hues.len() >= 6 {
            hues
        } else {
            filtered.iter().map(|p| p[0]).collect()
        };
        let (mean_h, _p10_d, _p90_d, spread) = circular_hue_stats(&hues);
        let margin = (spread + 5.0).clamp(6.0, 14.0);
        let lo = (mean_h - margin).round() as i32;
        let hi = (mean_h + margin).round() as i32;
        // Around 0/180 the range wraps: min_h > max_h.
        let lo = lo.rem_euclid(180) as u8;
        let hi = hi.rem_euclid(180) as u8;

        let p05_s = percentile_u8(&sats, 0.05);
        let p95_s = percentile_u8(&sats, 0.95);
        let p05_v = percentile_u8(&vals, 0.05);
        let s_min = p05_s.saturating_sub(30).max(32);
        // For pale/medium-saturation balls (like light yellow), cap s_max so
        // it stays cleanly separated from a more saturated ball of similar hue.
        let s_max = if med_s < 165 {
            (p95_s as u16 + 32).min(255) as u8
        } else {
            255
        };
        let v_min = p05_v.saturating_sub(45).max(55);
        (
            [lo, s_min, v_min],
            [hi, s_max, 255],
            mean_h.round().rem_euclid(180.0) as u8,
        )
    };

    Some((hsv_min, hsv_max, white, [med_h, med_s, med_v]))
}

/// Inner and outer edge of the ball's rim ring, as shares of its radius.
const RIM_RING: (f32, f32) = (0.78, 0.97);
/// The widest hue range the widening makes (OpenCV hue units, of 180).
const MAX_HUE_WIDTH: i32 = 24;
/// What the widening adds beyond a frame's extreme for the next frame's
/// noise, in saturation/brightness and in hue units.
const NOISE_MARGIN_SV: u8 = 16;
/// A white ball's saturation cap meets the grey floor's own saturation within
/// a few units: its margin is smaller (16 let a white ball's blob join the
/// floor in one frame of sixty on a grey carpet).
const NOISE_MARGIN_WHITE_S: u8 = 10;
const NOISE_MARGIN_HUE: f32 = 2.0;
/// The furthest the widening moves either end of the hue range.
const MAX_HUE_STEP: f32 = 6.0;
/// Share of the background ring the widening may let in, in total.
const BACKGROUND_BUDGET: f32 = 0.01;
/// The background ring round the ball, as shares of its radius.
const BACKGROUND_RING: (f32, f32) = (1.3, 2.0);
/// Fewest rim or background pixels for the widening to go on.
const MIN_RING_SAMPLES: usize = 40;

/// HSV of every pixel in the ring `ring` (shares of `r`) round `(cx, cy)`,
/// leaving out the discs (1.25 × radius) of the other balls in `others`.
fn ring_hsv(
    rgba: &[u8],
    w: usize,
    h: usize,
    (cx, cy, r): (f32, f32, f32),
    ring: (f32, f32),
    others: &[(f32, f32, f32)],
) -> Vec<[u8; 3]> {
    let (inner, outer) = (ring.0 * r, ring.1 * r);
    let x0 = (cx - outer).floor().max(0.0) as usize;
    let y0 = (cy - outer).floor().max(0.0) as usize;
    let x1 = ((cx + outer).ceil() as usize).min(w.saturating_sub(1));
    let y1 = ((cy + outer).ceil() as usize).min(h.saturating_sub(1));
    let mut out = Vec::new();
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (fx, fy) = (x as f32, y as f32);
            let d = (fx - cx).hypot(fy - cy);
            let near_other = others
                .iter()
                .any(|&(ox, oy, or)| (fx - ox).hypot(fy - oy) <= or * 1.25);
            if (inner..=outer).contains(&d) && !near_other {
                out.push(pixel_hsv(rgba, w, x, y));
            }
        }
    }
    out
}

/// Widen `(hsv_min, hsv_max)` to take in the ball's own rim, as far as its
/// surroundings allow.
///
/// The range is built from the ball's inner part, so the rim — the shaded
/// side away from the light, the cooler tint of a white ball's edge, the more
/// saturated lower half of a pale ball — falls outside it and the mask loses a
/// crescent: not round, and a radius off centre. Each bound that cuts the rim
/// (V floor, S floor, S cap) steps towards the rim's 1st/99th percentile,
/// one unit at a time, and stops before the background ring round the ball
/// would gain more than [`BACKGROUND_BUDGET`] of its pixels in total: single
/// specks of floor the opening removes may come in, a floor-coloured blob
/// may not. No bound is ever tightened here.
#[allow(clippy::too_many_arguments)]
fn widen_to_rim(
    rgba: &[u8],
    w: usize,
    h: usize,
    ball: (f32, f32, f32),
    others: &[(f32, f32, f32)],
    other_meds: &[[u8; 3]],
    hsv_min: &mut [u8; 3],
    hsv_max: &mut [u8; 3],
    white: bool,
) {
    let rim = ring_hsv(rgba, w, h, ball, RIM_RING, others);
    let background = ring_hsv(rgba, w, h, ball, BACKGROUND_RING, others);
    if rim.len() < MIN_RING_SAMPLES || background.len() < MIN_RING_SAMPLES {
        return;
    }
    let (h_lo, h_hi) = (hsv_min[0], hsv_max[0]);
    let hue_ok = |p: &[u8; 3]| hsv_in_range([p[0], 128, 128], [h_lo, 0, 0], [h_hi, 255, 255]);
    let rim_hue: Vec<[u8; 3]> = rim.iter().copied().filter(|p| white || hue_ok(p)).collect();
    if rim_hue.len() < MIN_RING_SAMPLES / 2 {
        return;
    }
    let rim_at = |channel: usize, p: f32| {
        let mut v: Vec<u8> = rim_hue.iter().map(|px| px[channel]).collect();
        v.sort_unstable();
        percentile_u8(&v, p)
    };
    let admitted = |min: &[u8; 3], max: &[u8; 3]| {
        background
            .iter()
            .filter(|p| hsv_in_range(**p, *min, *max))
            .count()
    };
    // A step may neither let in more background than the budget nor take in
    // another ball's typical colour (one already inside is the separation's
    // business, after this).
    let outside: Vec<[u8; 3]> = other_meds
        .iter()
        .copied()
        .filter(|o| !hsv_in_range(*o, *hsv_min, *hsv_max))
        .collect();
    let allowed = |min: &[u8; 3], max: &[u8; 3], budget: usize| {
        admitted(min, max) <= budget && !outside.iter().any(|o| hsv_in_range(*o, *min, *max))
    };
    let budget = admitted(hsv_min, hsv_max)
        + ((background.len() as f32 * BACKGROUND_BUDGET) as usize).max(1);

    // (channel, is a floor, target)
    // The next frame's noise moves pixels across a bound set at this frame's
    // extreme: each target keeps a margin beyond it.
    let below = |v: u8| v.saturating_sub(NOISE_MARGIN_SV);
    let above = |v: u8| v.saturating_add(NOISE_MARGIN_SV);
    // A white ball's edge is lost to its tint first (S cap), a coloured
    // ball's to shade (V floor): that bound gets the budget first.
    let v_floor = (2usize, true, below(rim_at(2, 0.01)).max(MIN_BALL_VALUE));
    let bounds = if white {
        let cap = rim_at(1, 0.99).saturating_add(NOISE_MARGIN_WHITE_S);
        vec![(1, false, cap.min(WHITE_MAX_S_CAP)), v_floor]
    } else {
        vec![
            v_floor,
            (1, true, below(rim_at(1, 0.01)).max(32)),
            (1, false, above(rim_at(1, 0.99))),
        ]
    };
    for (channel, floor, target) in bounds {
        loop {
            let (mut min, mut max) = (*hsv_min, *hsv_max);
            if floor {
                if min[channel] <= target {
                    break;
                }
                min[channel] -= 1;
            } else {
                if max[channel] >= target {
                    break;
                }
                max[channel] += 1;
            }
            if !allowed(&min, &max, budget) {
                break;
            }
            *hsv_min = min;
            *hsv_max = max;
        }
    }
    if white {
        return;
    }

    // Hue: one side of a pale ball can turn greener or redder than its body
    // (light from a window, a printed logo). Over the whole disc (that side
    // is not only rim), on the pixels the saturation and brightness bounds
    // keep, each end of the hue range steps out to the disc's 2nd/98th
    // percentile — never wider than MAX_HUE_WIDTH, never over the budget,
    // never onto another ball's colour.
    let disc = ring_hsv(rgba, w, h, ball, (0.0, RIM_RING.1), others);
    let width = |min: &[u8; 3], max: &[u8; 3]| (max[0] as i32 - min[0] as i32).rem_euclid(180);
    let centre = (hsv_min[0] as f32 + width(hsv_min, hsv_max) as f32 / 2.0).rem_euclid(180.0);
    let mut deviations: Vec<f32> = disc
        .iter()
        .filter(|p| (hsv_min[1]..=hsv_max[1]).contains(&p[1]) && p[2] >= hsv_min[2])
        .map(|p| hue_signed_diff(centre, p[0] as f32))
        .collect();
    if deviations.len() < MIN_RING_SAMPLES {
        return;
    }
    deviations.sort_by(f32::total_cmp);
    let at = |p: f32| deviations[((deviations.len() - 1) as f32 * p).round() as usize];
    let lo_dev = (centre + at(0.02)).floor() - NOISE_MARGIN_HUE - hsv_min[0] as f32;
    let hi_dev = (centre + at(0.98)).ceil() + NOISE_MARGIN_HUE - hsv_max[0] as f32;
    let lo_step = (-hue_signed_diff(0.0, lo_dev)).clamp(0.0, MAX_HUE_STEP) as u8;
    let hi_step = hue_signed_diff(0.0, hi_dev).clamp(0.0, MAX_HUE_STEP) as u8;
    let lo_target = ((hsv_min[0] as u16 + 180 - lo_step as u16) % 180) as u8;
    let hi_target = ((hsv_max[0] as u16 + hi_step as u16) % 180) as u8;
    for upper in [true, false] {
        loop {
            let (mut min, mut max) = (*hsv_min, *hsv_max);
            if upper {
                if max[0] == hi_target {
                    break;
                }
                max[0] = ((max[0] as u16 + 1) % 180) as u8;
            } else {
                if min[0] == lo_target {
                    break;
                }
                min[0] = ((min[0] as u16 + 179) % 180) as u8;
            }
            if width(&min, &max) > MAX_HUE_WIDTH || !allowed(&min, &max, budget) {
                break;
            }
            *hsv_min = min;
            *hsv_max = max;
        }
    }
}

/// Tighten `(hsv_min, hsv_max)` against the median HSV of every other
/// discovered round ball so all-4-in-view calibrations lock onto strictly one
/// ball while never cutting into the target's own interior (`p10..p90` of
/// `target_samples`), and of the possible cuts the one that keeps most of
/// `disc_samples` (the target's whole disc, rim included).
fn separate_from_other_balls(
    hsv_min: &mut [u8; 3],
    hsv_max: &mut [u8; 3],
    white: bool,
    target_samples: &[[u8; 3]],
    disc_samples: &[[u8; 3]],
    others: &[[u8; 3]],
) {
    if others.is_empty() || target_samples.len() < MIN_SAMPLES {
        return;
    }
    let filtered = filter_ball_samples(target_samples);
    let mut sats: Vec<u8> = filtered.iter().map(|p| p[1]).collect();
    let mut vals: Vec<u8> = filtered.iter().map(|p| p[2]).collect();
    sats.sort_unstable();
    vals.sort_unstable();
    let t_p10_s = percentile_u8(&sats, 0.10);
    let t_p90_s = percentile_u8(&sats, 0.90);
    let t_p10_v = percentile_u8(&vals, 0.10);
    let t_p90_v = percentile_u8(&vals, 0.90);

    let (t_mean_h, t_p10_hd, t_p90_hd) = if !white {
        let hues: Vec<u8> = filtered
            .iter()
            .filter(|p| p[1] >= 25)
            .map(|p| p[0])
            .collect();
        let hues = if hues.len() >= 6 {
            hues
        } else {
            filtered.iter().map(|p| p[0]).collect()
        };
        let (mean, p10d, p90d, _) = circular_hue_stats(&hues);
        (mean, p10d, p90d)
    } else {
        (0.0, 0.0, 0.0)
    };

    for &other in others {
        if !hsv_in_range(other, *hsv_min, *hsv_max) {
            continue;
        }
        let [oh, os, ov] = other;
        // Every cut that keeps the target's p10..p90 core; the one that costs
        // the target's whole disc (rim included) the fewest pixels wins. A cut
        // judged on the core alone can slice off a pale ball's more saturated
        // lower half when its hue already tells it from a deeper neighbour.
        let mut cuts: Vec<([u8; 3], [u8; 3])> = Vec::new();
        let (mut min, mut max) = (*hsv_min, *hsv_max);
        if os > t_p90_s.saturating_add(8) {
            let mid = ((t_p90_s as u16 + os as u16) / 2) as u8;
            max[1] = max[1].min(mid.max(t_p90_s.saturating_add(4)));
            cuts.push((min, max));
        }
        (min, max) = (*hsv_min, *hsv_max);
        if !white && os.saturating_add(8) < t_p10_s {
            let mid = ((t_p10_s as u16 + os as u16) / 2) as u8;
            min[1] = min[1].max(mid.min(t_p10_s.saturating_sub(4)));
            cuts.push((min, max));
        }
        (min, max) = (*hsv_min, *hsv_max);
        if ov.saturating_add(16) < t_p10_v {
            let mid = ((t_p10_v as u16 + ov as u16) / 2) as u8;
            min[2] = min[2].max(mid.min(t_p10_v.saturating_sub(4)));
            cuts.push((min, max));
        }
        (min, max) = (*hsv_min, *hsv_max);
        if ov > t_p90_v.saturating_add(16) {
            let mid = ((t_p90_v as u16 + ov as u16) / 2) as u8;
            max[2] = max[2].min(mid.max(t_p90_v.saturating_add(4)));
            cuts.push((min, max));
        }
        if !white {
            let d_h = hue_signed_diff(t_mean_h, oh as f32);
            let hue_gap = if d_h >= 0.0 {
                d_h - t_p90_hd
            } else {
                (-d_h) + t_p10_hd
            };
            if hue_gap >= 1.0 {
                (min, max) = (*hsv_min, *hsv_max);
                if d_h >= 0.0 {
                    // Other ball is above target hue -> pull hi down to midpoint.
                    let new_hi = (t_mean_h + t_p90_hd + hue_gap * 0.5).floor();
                    max[0] = new_hi.rem_euclid(180.0) as u8;
                } else {
                    // Other ball is below target hue -> pull lo up to midpoint.
                    let new_lo = (t_mean_h + t_p10_hd - hue_gap * 0.5).ceil();
                    min[0] = new_lo.rem_euclid(180.0) as u8;
                }
                cuts.push((min, max));
            }
        }
        let kept = |(min, max): &([u8; 3], [u8; 3])| {
            disc_samples
                .iter()
                .filter(|p| hsv_in_range(**p, *min, *max))
                .count()
        };
        let best = cuts
            .into_iter()
            .filter(|(min, max)| !hsv_in_range(other, *min, *max))
            .max_by_key(kept);
        if let Some((min, max)) = best {
            *hsv_min = min;
            *hsv_max = max;
        }
    }
}

/// Segment the connected blob containing or adjacent to `(cx, cy)` inside a
/// local window using `(hsv_min, hsv_max)`, fill interior specular holes, and
/// compute exact shape metrics & Kåsa circle fit.
fn segment_and_fit_around(
    rgba: &[u8],
    w: usize,
    h: usize,
    cx: i32,
    cy: i32,
    hsv_min: [u8; 3],
    hsv_max: [u8; 3],
) -> Option<SegmentedBlob> {
    let x0 = (cx - SEARCH_HALF).max(0);
    let y0 = (cy - SEARCH_HALF).max(0);
    let x1 = (cx + SEARCH_HALF).min(w as i32 - 1);
    let y1 = (cy + SEARCH_HALF).min(h as i32 - 1);
    let (bw, bh) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
    let matches =
        |x: i32, y: i32| hsv_in_range(pixel_hsv(rgba, w, x as usize, y as usize), hsv_min, hsv_max);

    let start = (cy - SAMPLE_HALF..=cy + SAMPLE_HALF)
        .flat_map(|y| (cx - SAMPLE_HALF..=cx + SAMPLE_HALF).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            x >= x0
                && x <= x1
                && y >= y0
                && y <= y1
                && (x - cx).pow(2) + (y - cy).pow(2) <= SAMPLE_HALF * SAMPLE_HALF
                && matches(x, y)
        })
        .min_by_key(|&(x, y)| (x - cx).pow(2) + (y - cy).pow(2))?;

    let mut seen = vec![false; bw * bh];
    let at = |x: i32, y: i32| (y - y0) as usize * bw + (x - x0) as usize;
    let mut stack = vec![start];
    let mut pixels = Vec::new();
    seen[at(start.0, start.1)] = true;
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (start.0, start.0, start.1, start.1);
    let mut touches_edge = false;

    while let Some((x, y)) = stack.pop() {
        pixels.push((x, y));
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                continue;
            }
            if nx < x0 || nx > x1 || ny < y0 || ny > y1 {
                touches_edge = true;
                continue;
            }
            let i = at(nx, ny);
            if !seen[i] && matches(nx, ny) {
                seen[i] = true;
                stack.push((nx, ny));
            }
        }
    }

    if touches_edge {
        // The area before the pixels move into the result.
        let area = pixels.len();
        return Some((
            pixels,
            super::vision::BlobMetrics {
                area,
                perimeter: 0.0,
                circularity: 0.0,
                enclosing_fill: 0.0,
                bbox_fill: 0.0,
                aspect: 0.0,
                cx: cx as f32,
                cy: cy as f32,
                radius_px: 0.0,
                circle_rmse: f32::INFINITY,
            },
            true,
        ));
    }

    let lw = (max_x - min_x + 1) as usize;
    let lh = (max_y - min_y + 1) as usize;
    let mut local = vec![0u8; lw * lh];
    for &(px, py) in &pixels {
        local[(py - min_y) as usize * lw + (px - min_x) as usize] = 1;
    }
    let mut fill_stack = Vec::new();
    fill_holes_in_local_mask(&mut local, lw, lh, &mut fill_stack);
    let mut boundary = Vec::new();
    let metrics = compute_blob_metrics(&local, lw, lh, min_x as f32, min_y as f32, &mut boundary)?;
    Some((pixels, metrics, false))
}

/// The ball is the bright, round thing under the click. When the patch-built
/// colour range only covered its lit side, the segmented blob is a crescent
/// and the roundness gates reject it — but the ball is still there, brighter
/// than the floor around it. Find it by brightness instead: threshold the
/// search window between the click's and the window's own background
/// brightness (scene-relative, no fixed floor), take the bright component
/// under the click, and rebuild the colour range from that whole disc.
///
/// Returns the disc's range and its re-segmented blob when that blob is a
/// round, ball-sized object inside the window; `None` otherwise (the click is
/// on something dark, the bright region fills the window, or it is not round).
fn rescue_by_brightness(
    rgba: &[u8],
    w: usize,
    h: usize,
    cx: i32,
    cy: i32,
) -> Option<([u8; 3], [u8; 3], bool, super::vision::BlobMetrics)> {
    let x0 = (cx - SEARCH_HALF).max(0);
    let y0 = (cy - SEARCH_HALF).max(0);
    let x1 = (cx + SEARCH_HALF).min(w as i32 - 1);
    let y1 = (cy + SEARCH_HALF).min(h as i32 - 1);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    // The window's background brightness: the median V over the whole window
    // (the ball is a small part of it). The click's: the median V of the small
    // patch around it.
    let mut vwin: Vec<u8> = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
    for y in y0..=y1 {
        for x in x0..=x1 {
            vwin.push(pixel_hsv(rgba, w, x as usize, y as usize)[2]);
        }
    }
    vwin.sort_unstable();
    let bg_v = vwin[vwin.len() / 2] as f32;
    let mut vclick: Vec<u8> = Vec::new();
    for y in (cy - SAMPLE_HALF).max(0)..=(cy + SAMPLE_HALF).min(h as i32 - 1) {
        for x in (cx - SAMPLE_HALF).max(0)..=(cx + SAMPLE_HALF).min(w as i32 - 1) {
            if (x - cx).pow(2) + (y - cy).pow(2) <= SAMPLE_HALF * SAMPLE_HALF {
                vclick.push(pixel_hsv(rgba, w, x as usize, y as usize)[2]);
            }
        }
    }
    if vclick.is_empty() {
        return None;
    }
    vclick.sort_unstable();
    let click_v = vclick[vclick.len() / 2] as f32;
    // Halfway between the two, never below the background's own noise: a ball
    // reads brighter than the floor, the floor's texture does not.
    let thresh = ((click_v + bg_v) / 2.0).max(bg_v + 12.0);
    if click_v < thresh {
        return None;
    }
    // The bright component under the click, inside the window.
    let bw = (x1 - x0 + 1) as usize;
    let at = |x: i32, y: i32| (y - y0) as usize * bw + (x - x0) as usize;
    let mut seen = vec![false; bw * (y1 - y0 + 1) as usize];
    let mut stack = vec![(cx, cy)];
    seen[at(cx, cy)] = true;
    let mut pts: Vec<(i32, i32)> = Vec::new();
    let mut touches_edge = false;
    while let Some((x, y)) = stack.pop() {
        pts.push((x, y));
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                continue;
            }
            if nx < x0 || nx > x1 || ny < y0 || ny > y1 {
                touches_edge = true;
                continue;
            }
            let i = at(nx, ny);
            if !seen[i] && pixel_hsv(rgba, w, nx as usize, ny as usize)[2] as f32 >= thresh {
                seen[i] = true;
                stack.push((nx, ny));
            }
        }
    }
    // A ball is a small round thing: it does not fill the window, and it is
    // not a speck.
    if touches_edge || pts.len() < 24 {
        return None;
    }
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (cx, cx, cy, cy);
    for &(x, y) in &pts {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let lw = (max_x - min_x + 1) as usize;
    let lh = (max_y - min_y + 1) as usize;
    let mut local = vec![0u8; lw * lh];
    for &(x, y) in &pts {
        local[(y - min_y) as usize * lw + (x - min_x) as usize] = 1;
    }
    let mut fill_stack = Vec::new();
    fill_holes_in_local_mask(&mut local, lw, lh, &mut fill_stack);
    let mut boundary = Vec::new();
    let m = compute_blob_metrics(&local, lw, lh, min_x as f32, min_y as f32, &mut boundary)?;
    if !(MIN_MATCH_RADIUS..=SEARCH_HALF as f32).contains(&m.radius_px)
        || m.circularity < 0.50
        || m.enclosing_fill < 0.50
    {
        return None;
    }
    // The whole disc's colour is the ball's range: shading, highlight and all.
    let disc = ring_hsv(
        rgba,
        w,
        h,
        (m.cx, m.cy, m.radius_px),
        (0.0, RIM_RING.1),
        &[],
    );
    let (rmin, rmax, rwhite, _) = build_hsv_range(&disc)?;
    // The disc's range re-segmented around the disc's centre. When it finds no
    // seed there — the range matches no pixel under the click — the brightness
    // blob itself stands in: it is the whole ball already, shaded side and all.
    // A re-segmentation that runs off the search window's edge is still refused:
    // that range admits the window's surroundings, not just the ball.
    let rm = match segment_and_fit_around(
        rgba,
        w,
        h,
        m.cx.round() as i32,
        m.cy.round() as i32,
        rmin,
        rmax,
    ) {
        Some((_, rm, false)) => rm,
        Some((_, _, true)) => return None,
        None => m,
    };
    // The re-segmented HSV blob when the disc's range holds it round; else the
    // brightness blob itself — the whole ball, shaded side and all — when a
    // wide hue spread (a ball lit across two hues) would otherwise cut the
    // re-segmented blob into a crescent the gates throw away.
    let round = |b: &super::vision::BlobMetrics| {
        b.radius_px >= MIN_MATCH_RADIUS
            && b.bbox_fill >= 0.50
            && b.circularity >= MIN_MATCH_CIRCULARITY
            && (0.6..=1.67).contains(&b.aspect)
    };
    let accepted = if round(&rm) {
        rm
    } else if round(&m) {
        m
    } else {
        return None;
    };
    Some((rmin, rmax, rwhite, accepted))
}

/// Margin loosened around the cleaned HSV bounds when checking that frame-to-frame
/// noise will not re-admit background specks that flicker in the live mask.
const CLEAN_ROBUST_SV_MARGIN: u8 = 6;
const CLEAN_ROBUST_HUE_MARGIN: u8 = 2;
/// Greedy step sizes for background tightening (S/V step, hue step), smallest
/// first. A speck can sit far outside the current bounds (the widen noise
/// margin alone admits it), so a small step removes nothing and the strict
/// "must reduce stray" rule would stall; the loop escalates to the next step
/// size until a move helps.
const CLEAN_SV_STEP: u8 = 4;
const CLEAN_HUE_STEP: u8 = 1;
const CLEAN_STEPS: [(u8, u8); 5] = [
    (CLEAN_SV_STEP, CLEAN_HUE_STEP),
    (CLEAN_SV_STEP * 2, CLEAN_HUE_STEP * 2),
    (CLEAN_SV_STEP * 4, CLEAN_HUE_STEP * 4),
    (CLEAN_SV_STEP * 8, CLEAN_HUE_STEP * 8),
    (CLEAN_SV_STEP * 16, CLEAN_HUE_STEP * 16),
];
/// A tightening move is refused when it drops the ball blob's circularity more
/// than this below the pre-clean circularity: cleaning may give up a few disc
/// pixels, never the ball's roundness.
const CLEAN_CIRC_TOL: f32 = 0.01;
/// Hard iteration cap per cleaning phase.
const MAX_CLEAN_ITERS: usize = 48;
/// One candidate cleaning move: (score, stray, disc, new min, new max).
type CleanBest = (f32, usize, usize, [u8; 3], [u8; 3]);
/// Long sequences are cleaned on an evenly spaced sample of at most this many
/// frames: the specks cleaning removes are stationary carpet texture (present
/// on essentially every frame), so a sample sees them all, and phase 2's noise
/// margin covers frame-to-frame jitter; sweeping all 600 frames would multiply
/// the greedy search by N for no extra coverage.
const MAX_CLEAN_FRAMES: usize = 120;

/// Evenly spaced sample of `frames` with at most [`MAX_CLEAN_FRAMES`] entries.
fn sample_clean_frames<'a>(frames: &[&'a [u8]]) -> Vec<&'a [u8]> {
    if frames.len() <= MAX_CLEAN_FRAMES {
        return frames.to_vec();
    }
    let step = frames.len().div_ceil(MAX_CLEAN_FRAMES);
    (0..frames.len()).step_by(step).map(|i| frames[i]).collect()
}

/// Convert an RGBA8 slice to tightly packed RGB8 for `build_detection_mask_with_scratch`.
fn rgba_slice_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    rgb
}

/// Loosen HSV bounds by `sv_margin` on S/V and `hue_margin` on H (for
/// coloured balls), simulating next-frame sensor noise around the thresholds.
fn loosen_hsv_range(
    min: [u8; 3],
    max: [u8; 3],
    white: bool,
    sv_margin: u8,
    hue_margin: u8,
) -> ([u8; 3], [u8; 3]) {
    let mut lo = [
        min[0],
        min[1].saturating_sub(sv_margin),
        min[2].saturating_sub(sv_margin),
    ];
    let mut hi = [
        max[0],
        max[1].saturating_add(sv_margin),
        max[2].saturating_add(sv_margin),
    ];
    if !white {
        let width = (max[0] as i32 - min[0] as i32).rem_euclid(180);
        if width + 2 * i32::from(hue_margin) < 178 {
            lo[0] = ((min[0] as u16 + 180 - hue_margin as u16) % 180) as u8;
            hi[0] = ((max[0] as u16 + hue_margin as u16) % 180) as u8;
        }
    }
    (lo, hi)
}

/// Extract the connected foreground component in `mask` covering (or nearest
/// within `SAMPLE_HALF` of) `(cx, cy)`, fill interior holes, and compute its
/// shape metrics.
fn ball_blob_metrics_in_mask(
    mask: &[u8],
    w: usize,
    roi_y0: usize,
    roi_y1: usize,
    cx: f32,
    cy: f32,
) -> Option<super::vision::BlobMetrics> {
    let roi_h = roi_y1.saturating_sub(roi_y0);
    if w == 0 || roi_h == 0 || mask.len() < w * roi_h {
        return None;
    }
    let icx = cx.round() as i32;
    let icy = cy.round() as i32 - roi_y0 as i32;
    let start = (icy - SAMPLE_HALF..=icy + SAMPLE_HALF)
        .flat_map(|y| (icx - SAMPLE_HALF..=icx + SAMPLE_HALF).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            x >= 0
                && y >= 0
                && (x as usize) < w
                && (y as usize) < roi_h
                && (x - icx).pow(2) + (y - icy).pow(2) <= SAMPLE_HALF * SAMPLE_HALF
                && mask[y as usize * w + x as usize] != 0
        })
        .min_by_key(|&(x, y)| (x - icx).pow(2) + (y - icy).pow(2))?;

    let mut visited = vec![0u8; w * roi_h];
    let mut stack = vec![start];
    let mut pixels = Vec::new();
    visited[start.1 as usize * w + start.0 as usize] = 1;
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (start.0, start.0, start.1, start.1);
    while let Some((x, y)) = stack.pop() {
        pixels.push((x, y));
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
        for (nx, ny) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= roi_h {
                continue;
            }
            let idx = ny as usize * w + nx as usize;
            if mask[idx] != 0 && visited[idx] == 0 {
                visited[idx] = 1;
                stack.push((nx, ny));
            }
        }
    }
    let bw = (max_x - min_x + 1) as usize;
    let bh = (max_y - min_y + 1) as usize;
    if bw > 256 || bh > 256 {
        return None;
    }
    let mut local = vec![0u8; bw * bh];
    for &(px, py) in &pixels {
        local[(py - min_y) as usize * bw + (px - min_x) as usize] = 1;
    }
    let mut fill_stack = Vec::new();
    fill_holes_in_local_mask(&mut local, bw, bh, &mut fill_stack);
    let mut boundary = Vec::new();
    compute_blob_metrics(
        &local,
        bw,
        bh,
        min_x as f32,
        min_y as f32 + roi_y0 as f32,
        &mut boundary,
    )
}

/// Evaluate `(hsv_min, hsv_max)` across `frames_rgb` using the live detector's
/// exact mask pipeline ([`build_detection_mask_with_scratch`]).
/// Returns `(stray_px_sum, ball_disc_px_sum, min_ball_circularity, ball_ok_all_frames)`;
/// `min_ball_circularity` is `None` when `check_round` is false or a frame
/// could not be built (then `ball_ok_all_frames` is false and the stray sum is
/// `usize::MAX`, so a failed measurement is never read as "clean").
#[allow(clippy::too_many_arguments)]
fn measure_mask_for_clean(
    frames_rgb: &[Vec<u8>],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
    ball: (f32, f32, f32),
    others: &[(f32, f32, f32)],
    check_round: bool,
    scratch: &mut VisionScratch,
) -> (usize, usize, Option<f32>, bool) {
    let (bcx, bcy, br) = ball;
    let ball_r2 = br.max(0.0).powi(2);
    let excl_r2 = (1.3 * br.max(0.0)).powi(2);
    let other_excl: Vec<(f32, f32, f32)> = others
        .iter()
        .map(|&(ox, oy, or)| (ox, oy, (1.3 * or.max(0.0)).powi(2)))
        .collect();

    let mut stray_sum = 0usize;
    let mut disc_sum = 0usize;
    let mut min_circ: Option<f32> = None;
    let mut all_ok = true;

    for rgb in frames_rgb {
        let Some((y0, y1)) = build_detection_mask_with_scratch(rgb, w, h, cfg, scratch) else {
            return (usize::MAX, 0, None, false);
        };
        // Same suppression the live detector applies after detection: the
        // cleaning objective is the mask the live view actually shows — and
        // the ball's own component survives it, as it does live, so the
        // roundness check below measures the ball and not an empty mask.
        scratch.drop_sub_min_radius(w, y1 - y0, cfg.min_radius_px, Some((bcx, bcy, y0)));
        let roi_h = y1 - y0;
        for ry in 0..roi_h {
            let fy = (y0 + ry) as f32;
            let dy_b = fy - bcy;
            let row = &scratch.mask[ry * w..(ry + 1) * w];
            for (x, &v) in row.iter().enumerate() {
                if v == 0 {
                    continue;
                }
                let fx = x as f32;
                let dx_b = fx - bcx;
                let d2 = dx_b * dx_b + dy_b * dy_b;
                if d2 <= ball_r2 {
                    disc_sum += 1;
                    continue;
                }
                if d2 <= excl_r2 {
                    continue;
                }
                let in_other = other_excl.iter().any(|&(ox, oy, r2)| {
                    let dx = fx - ox;
                    let dy = fy - oy;
                    dx * dx + dy * dy <= r2
                });
                if !in_other {
                    stray_sum += 1;
                }
            }
        }
        if check_round {
            let m = ball_blob_metrics_in_mask(&scratch.mask, w, y0, y1, bcx, bcy);
            let ok = m.is_some_and(|m| {
                is_plausible_ball(&m)
                    && m.circularity >= MIN_MATCH_CIRCULARITY
                    && m.radius_px >= MIN_MATCH_RADIUS
                    // The detector's size gate: a blob it would call "too small"
                    // or "too large" is not a ball the live view keeps, so a
                    // tightening that shrinks the blob past it is refused here.
                    && m.radius_px >= cfg.min_radius_px
                    && m.radius_px <= cfg.max_radius_px
                    && m.bbox_fill >= 0.50
                    && (0.6..=1.67).contains(&m.aspect)
            });
            if let Some(circ) = m.map(|m| m.circularity) {
                min_circ = Some(min_circ.map_or(circ, |best| best.min(circ)));
            }
            if !ok {
                all_ok = false;
            }
        }
    }
    (stray_sum, disc_sum, min_circ, all_ok)
}

/// Candidate tighten moves around `(min, max)` with step sizes `sv_step` and `h_step`.
fn tighten_candidates(
    min: [u8; 3],
    max: [u8; 3],
    white: bool,
    sv_step: u8,
    h_step: u8,
) -> Vec<([u8; 3], [u8; 3])> {
    let mut moves = Vec::with_capacity(6);
    if min[1] < max[1] {
        let mut lo = min;
        lo[1] = lo[1].saturating_add(sv_step).min(max[1]);
        if lo != min {
            moves.push((lo, max));
        }
        let mut hi = max;
        hi[1] = hi[1].saturating_sub(sv_step).max(min[1]);
        if hi != max {
            moves.push((min, hi));
        }
    }
    if min[2] < max[2] {
        let mut lo = min;
        lo[2] = lo[2].saturating_add(sv_step).min(max[2]);
        if lo != min {
            moves.push((lo, max));
        }
        let mut hi = max;
        hi[2] = hi[2].saturating_sub(sv_step).max(min[2]);
        if hi != max {
            moves.push((min, hi));
        }
    }
    if !white {
        let width = (max[0] as i32 - min[0] as i32).rem_euclid(180);
        if width >= i32::from(h_step) + 2 {
            let mut lo = min;
            lo[0] = ((min[0] as u16 + u16::from(h_step)) % 180) as u8;
            moves.push((lo, max));
            let mut hi = max;
            hi[0] = ((max[0] as u16 + 180 - u16::from(h_step)) % 180) as u8;
            moves.push((min, hi));
        }
    }
    moves
}

/// Jitter margin kept around the ball's measured HSV envelope when a cleaning
/// move pushes a bound inwards: sensor noise and lighting drift make the ball
/// read a few counts darker/less saturated on frames calibration never saw.
const CLEAN_ENV_MARGIN: i32 = 8;
/// A ball's S or V envelope at least this wide means the ball's own shading
/// overlaps the background range: S/V bounds may not be tightened then.
const CLEAN_ENVELOPE_MAX_WIDTH: i32 = 70;

/// (V p02 min, V p98 max, S p02 min, S p98 max, H p02, H p98, H wraps) of the
/// ball disc (0.95 r) over the given frames: the envelope a colour bound must
/// stay outside of. `H wraps` is true when the ball's hues span most of the
/// circle (a red/orange ball crossing 0), where percentiles are meaningless.
fn ball_hsv_envelope(
    frames_rgb: &[Vec<u8>],
    w: usize,
    h: usize,
    ball: (f32, f32, f32),
) -> (u8, u8, u8, u8, u8, u8, bool) {
    let (bcx, bcy, br) = ball;
    let r2 = (br * 0.95).max(0.0).powi(2);
    // Only the ball's own box (centre ± 1.3 r, the widest the disc and its
    // rim reach): the envelope says nothing about the rest of the frame, and
    // a whole-frame scan per frame is most of the envelope's cost.
    let reach = (1.3 * br.max(0.0)).ceil() as i32;
    let bx0 = ((bcx - reach as f32).floor().max(0.0)) as usize;
    let bx1 = ((bcx + reach as f32).ceil().min(w as f32 - 1.0)) as usize;
    let by0 = ((bcy - reach as f32).floor().max(0.0)) as usize;
    let by1 = ((bcy + reach as f32).ceil().min(h as f32 - 1.0)) as usize;
    let (mut v_lo, mut v_hi, mut s_lo, mut s_hi) = (255u8, 0u8, 255u8, 0u8);
    let (mut h_lo, mut h_hi, mut h_wraps) = (255u8, 0u8, false);
    let mut any = false;
    for rgb in frames_rgb {
        let mut vs: Vec<u8> = Vec::new();
        let mut ss: Vec<u8> = Vec::new();
        let mut hs: Vec<u8> = Vec::new();
        for ry in by0..=by1 {
            let dy = ry as f32 - bcy;
            for x in bx0..=bx1 {
                let dx = x as f32 - bcx;
                if dx * dx + dy * dy <= r2 {
                    let i = (ry * w + x) * 3;
                    let hsv = rgb_to_hsv_opencv(rgb[i], rgb[i + 1], rgb[i + 2]);
                    vs.push(hsv[2]);
                    ss.push(hsv[1]);
                    hs.push(hsv[0]);
                }
            }
        }
        if vs.is_empty() {
            continue;
        }
        any = true;
        vs.sort_unstable();
        ss.sort_unstable();
        v_lo = v_lo.min(percentile_u8(&vs, 0.02));
        v_hi = v_hi.max(percentile_u8(&vs, 0.98));
        s_lo = s_lo.min(percentile_u8(&ss, 0.02));
        s_hi = s_hi.max(percentile_u8(&ss, 0.98));
        let hmin = *hs.iter().min().unwrap();
        let hmax = *hs.iter().max().unwrap();
        if (hmax as i32) - (hmin as i32) > 100 {
            // The ball's hues cross 0: percentiles meaningless, H untouchable.
            h_wraps = true;
        } else {
            hs.sort_unstable();
            h_lo = h_lo.min(percentile_u8(&hs, 0.02));
            h_hi = h_hi.max(percentile_u8(&hs, 0.98));
        }
    }
    if !any {
        return (0, 255, 0, 255, 0, 0, true);
    }
    (v_lo, v_hi, s_lo, s_hi, h_lo, h_hi, h_wraps)
}

/// Whether pushing `(hsv_min, hsv_max)` to `(cmin, cmax)` keeps every bound
/// outside the ball's measured HSV envelope (plus [`CLEAN_ENV_MARGIN`]).
/// S/V moves are additionally refused while the ball's own S or V envelope is
/// wide (>= [`CLEAN_ENVELOPE_MAX_WIDTH`]): a wide distribution means the ball
/// overlaps the background's shading range, so any bound near its edge sits
/// inside the per-frame jitter and would cut the ball on frames calibration
/// never saw. Hue is a circle, so the hue bounds are compared around the
/// circle: a range that wraps through 0 (an orange-red ball) has bounds that
/// move across 0 towards the envelope, and "outside the envelope" is the
/// circular distance to it, not the difference of the raw values.
fn move_keeps_ball_envelope(
    cmin: [u8; 3],
    cmax: [u8; 3],
    hsv_min: [u8; 3],
    hsv_max: [u8; 3],
    env: (u8, u8, u8, u8, u8, u8, bool),
) -> bool {
    let (v_lo, v_hi, s_lo, s_hi, h_lo, h_hi, h_wraps) = env;
    let touches_sv = cmin[1] != hsv_min[1]
        || cmax[1] != hsv_max[1]
        || cmin[2] != hsv_min[2]
        || cmax[2] != hsv_max[2];
    if touches_sv
        && (i32::from(v_hi) - i32::from(v_lo) >= CLEAN_ENVELOPE_MAX_WIDTH
            || i32::from(s_hi) - i32::from(s_lo) >= CLEAN_ENVELOPE_MAX_WIDTH)
    {
        return false;
    }
    let touches_h = cmin[0] != hsv_min[0] || cmax[0] != hsv_max[0];
    if touches_h && (h_wraps || i32::from(h_hi) - i32::from(h_lo) >= CLEAN_ENVELOPE_MAX_WIDTH) {
        return false;
    }
    if cmin[2] > hsv_min[2] && i32::from(cmin[2]) > i32::from(v_lo) - CLEAN_ENV_MARGIN {
        return false;
    }
    if cmax[2] < hsv_max[2] && i32::from(cmax[2]) < i32::from(v_hi) + CLEAN_ENV_MARGIN {
        return false;
    }
    if cmin[1] > hsv_min[1] && i32::from(cmin[1]) > i32::from(s_lo) - CLEAN_ENV_MARGIN {
        return false;
    }
    if cmax[1] < hsv_max[1] && i32::from(cmax[1]) < i32::from(s_hi) + CLEAN_ENV_MARGIN {
        return false;
    }
    // A moved hue bound is refused when it sits inside the ball's own hue
    // envelope or within [`CLEAN_ENV_MARGIN`] of either of its edges — the
    // distance measured around the hue circle, so a bound that crossed 0 is
    // still seen as one step from the envelope it left.
    let in_envelope = |h: u8| {
        if h_lo <= h_hi {
            h >= h_lo && h <= h_hi
        } else {
            h >= h_lo || h <= h_hi
        }
    };
    let near_envelope = |h: u8| {
        in_envelope(h)
            || hue_signed_diff(h as f32, h_lo as f32).abs() < CLEAN_ENV_MARGIN as f32
            || hue_signed_diff(h as f32, h_hi as f32).abs() < CLEAN_ENV_MARGIN as f32
    };
    if cmin[0] != hsv_min[0] && near_envelope(cmin[0]) {
        return false;
    }
    if cmax[0] != hsv_max[0] && near_envelope(cmax[0]) {
        return false;
    }
    true
}

/// Remove background specks that survive the live detector's morphology over
/// the whole inspected area (ROI + zones), so calibration never leaves small
/// white specks flickering across the background.
///
/// [`widen_to_rim`] only inspects a small ring (`1.3..2.0 × radius`) around
/// the ball and adds `NOISE_MARGIN_SV`, which can admit carpet-coloured specks
/// elsewhere in the frame (e.g. a yellow ball on an olive/yellow-brown carpet).
/// This runs *after* widening, rescue, and inter-ball separation:
/// 1. Greedily tighten the HSV bounds (best `stray_removed / (ball_lost + 1)`,
///    escalating the step size when a small step removes nothing) until
///    `stray_px == 0` or no move remains that keeps the ball plausible, round
///    within `CLEAN_CIRC_TOL` of its pre-clean circularity, at 95% of its
///    pre-tighten disc fill, and outside the ball's measured HSV envelope
///    (plus [`CLEAN_ENV_MARGIN`], and only while the envelope is narrow).
/// 2. Keep tightening while a noise-loosened copy (`±6` S/V, `±2` H) still
///    admits stray pixels, under the same ball protections.
///
/// Returns `Some(remaining stray pixels summed across `frames_rgba`)` (`u32::MAX`
/// when a frame's mask could not be built), or `None` when the incoming range
/// is not plausible for the whole inspected sequence (the ball's blob fails
/// the detector's roundness on some frame) — then no tightening is safe and
/// the caller should fall back to a wider range.
#[allow(clippy::too_many_arguments)]
fn clean_background(
    frames_rgba: &[&[u8]],
    w: usize,
    h: usize,
    base_cfg: &NativePuttingConfig,
    ball: (f32, f32, f32),
    others: &[(f32, f32, f32)],
    hsv_min: &mut [u8; 3],
    hsv_max: &mut [u8; 3],
    white: bool,
) -> Option<u32> {
    if frames_rgba.is_empty() || w == 0 || h == 0 {
        return Some(0);
    }
    let frames_rgb: Vec<Vec<u8>> = sample_clean_frames(frames_rgba)
        .iter()
        .map(|f| rgba_slice_to_rgb(f))
        .collect();
    let mut cfg = base_cfg.clone();
    cfg.min_radius_px = (0.55 * ball.2).max(4.0);
    cfg.max_radius_px = (1.6 * ball.2).max(cfg.min_radius_px + 2.0);
    // If the clicked ball sits outside the configured ROI/zones, inspect the
    // whole frame so cleaning still sees both the ball and the background.
    let (y0, y1) = roi_rows(&cfg, h);
    let zones = ZoneColumns::new(&cfg, w);
    if !zones.contain(ball.0, 0.0) || ball.1 < y0 as f32 || ball.1 >= y1 as f32 {
        cfg.start_zone_x_min = 0.0;
        cfg.start_zone_x_max = 1.0;
        cfg.track_zone_x_min = 0.0;
        cfg.track_zone_x_max = 1.0;
        cfg.roi_y_min = 0.0;
        cfg.roi_y_max = 1.0;
    }
    cfg.hsv_min = *hsv_min;
    cfg.hsv_max = *hsv_max;

    let mut scratch = VisionScratch::default();
    let (mut cur_stray, mut cur_disc, base_circ, base_ok) =
        measure_mask_for_clean(&frames_rgb, w, h, &cfg, ball, others, true, &mut scratch);
    // The ball's own HSV envelope over the inspected frames: a tightening
    // move may not push a bound into the ball's measured distribution (plus a
    // jitter margin), or frames the calibration did not see -- where the ball
    // reads darker or less saturated -- would lose their rim.
    let env = ball_hsv_envelope(&frames_rgb, w, h, ball);

    if !base_ok {
        return None;
    }
    let min_disc = (cur_disc as f32 * 0.95).floor() as usize;
    // Cleaning must not trade the ball's roundness for background pixels.
    let circ_floor = base_circ.map_or(0.0, |c| c - CLEAN_CIRC_TOL);

    // Phase 1: reach 0 stray pixels on the actual range.
    for _ in 0..MAX_CLEAN_ITERS {
        if cur_stray == 0 {
            break;
        }
        let mut best: Option<CleanBest> = None;
        for &(sv_step, h_step) in &CLEAN_STEPS {
            for (cmin, cmax) in tighten_candidates(*hsv_min, *hsv_max, white, sv_step, h_step) {
                // The cheap envelope check first: a move it refuses never
                // pays for a mask build to measure.
                if !move_keeps_ball_envelope(cmin, cmax, *hsv_min, *hsv_max, env) {
                    continue;
                }
                cfg.hsv_min = cmin;
                cfg.hsv_max = cmax;
                let (cs, cd, bcirc, ok) = measure_mask_for_clean(
                    &frames_rgb,
                    w,
                    h,
                    &cfg,
                    ball,
                    others,
                    true,
                    &mut scratch,
                );
                if !ok || cd < min_disc || cs >= cur_stray {
                    continue;
                }
                if bcirc.is_none_or(|c| c < circ_floor) {
                    continue;
                }
                let removed = cur_stray - cs;
                let lost = cur_disc.saturating_sub(cd);
                let score = removed as f32 / (lost as f32 + 1.0);
                if best.is_none_or(|(bs, b_stray, b_disc, _, _)| match score.total_cmp(&bs) {
                    std::cmp::Ordering::Greater => true,
                    std::cmp::Ordering::Equal => cs < b_stray || (cs == b_stray && cd > b_disc),
                    std::cmp::Ordering::Less => false,
                }) {
                    best = Some((score, cs, cd, cmin, cmax));
                }
            }
            if best.is_some() {
                break;
            }
        }
        let Some((_, ns, nd, nmin, nmax)) = best else {
            break;
        };
        *hsv_min = nmin;
        *hsv_max = nmax;
        cur_stray = ns;
        cur_disc = nd;
    }

    // Phase 2: noise-robustness margin so frame-to-frame jitter stays clean.
    if cur_stray == 0 {
        for _ in 0..MAX_CLEAN_ITERS {
            let (lo_min, lo_max) = loosen_hsv_range(
                *hsv_min,
                *hsv_max,
                white,
                CLEAN_ROBUST_SV_MARGIN,
                CLEAN_ROBUST_HUE_MARGIN,
            );
            cfg.hsv_min = lo_min;
            cfg.hsv_max = lo_max;
            let (lo_stray, _, _, _) =
                measure_mask_for_clean(&frames_rgb, w, h, &cfg, ball, others, false, &mut scratch);
            if lo_stray == 0 {
                break;
            }
            let mut best: Option<CleanBest> = None;
            for &(sv_step, h_step) in &CLEAN_STEPS {
                for (cmin, cmax) in tighten_candidates(*hsv_min, *hsv_max, white, sv_step, h_step) {
                    // The cheap envelope check first (as in phase 1).
                    if !move_keeps_ball_envelope(cmin, cmax, *hsv_min, *hsv_max, env) {
                        continue;
                    }
                    cfg.hsv_min = cmin;
                    cfg.hsv_max = cmax;
                    let (cs, cd, bcirc, ok) = measure_mask_for_clean(
                        &frames_rgb,
                        w,
                        h,
                        &cfg,
                        ball,
                        others,
                        true,
                        &mut scratch,
                    );
                    if !ok || cd < min_disc || cs > 0 {
                        continue;
                    }
                    if bcirc.is_none_or(|c| c < circ_floor) {
                        continue;
                    }
                    let (cl_min, cl_max) = loosen_hsv_range(
                        cmin,
                        cmax,
                        white,
                        CLEAN_ROBUST_SV_MARGIN,
                        CLEAN_ROBUST_HUE_MARGIN,
                    );
                    cfg.hsv_min = cl_min;
                    cfg.hsv_max = cl_max;
                    let (cls, _, _, _) = measure_mask_for_clean(
                        &frames_rgb,
                        w,
                        h,
                        &cfg,
                        ball,
                        others,
                        false,
                        &mut scratch,
                    );
                    if cls >= lo_stray {
                        continue;
                    }
                    let removed = lo_stray - cls;
                    let lost = cur_disc.saturating_sub(cd);
                    let score = removed as f32 / (lost as f32 + 1.0);
                    if best.is_none_or(|(bs, b_cls, b_disc, _, _)| match score.total_cmp(&bs) {
                        std::cmp::Ordering::Greater => true,
                        std::cmp::Ordering::Equal => cls < b_cls || (cls == b_cls && cd > b_disc),
                        std::cmp::Ordering::Less => false,
                    }) {
                        best = Some((score, cls, cd, cmin, cmax));
                    }
                }
                if best.is_some() {
                    break;
                }
            }
            let Some((_, _, nd, nmin, nmax)) = best else {
                break;
            };
            *hsv_min = nmin;
            *hsv_max = nmax;
            cur_disc = nd;
        }
    }
    Some(cur_stray.min(u32::MAX as usize) as u32)
}

/// Measure the ball under a click on an RGBA frame (`w * h * 4` bytes).
///
/// Uses a highlight-resistant circular sample around the click, robust
/// percentiles with strict white vs pale-yellow separation, adaptive upper
/// saturation bounds, two-pass interior re-sampling, interior hole filling,
/// and a least-squares circle fit. When that leaves a crescent (the patch only
/// saw the lit side of a shaded ball), [`rescue_by_brightness`] finds the ball
/// by brightness and rebuilds the range from its whole disc.
///
/// Returns `None` when the click is outside the frame, on something too dark
/// or too small, or on something that fills the search area (the turf).
pub fn auto_match_ball(
    rgba: &[u8],
    w: usize,
    h: usize,
    click_x: f32,
    click_y: f32,
    current: &NativePuttingConfig,
) -> Option<BallMatchResult> {
    if w == 0 || h == 0 || rgba.len() != w * h * 4 || !click_x.is_finite() || !click_y.is_finite() {
        return None;
    }
    let (cx, cy) = (click_x.floor() as i32, click_y.floor() as i32);
    if cx < 0 || cy < 0 || cx >= w as i32 || cy >= h as i32 {
        return None;
    }

    // 1. Initial circular patch around the click.
    let mut samples: Vec<[u8; 3]> = Vec::new();
    for y in (cy - SAMPLE_HALF).max(0)..=(cy + SAMPLE_HALF).min(h as i32 - 1) {
        for x in (cx - SAMPLE_HALF).max(0)..=(cx + SAMPLE_HALF).min(w as i32 - 1) {
            if (x - cx).pow(2) + (y - cy).pow(2) <= SAMPLE_HALF * SAMPLE_HALF {
                samples.push(pixel_hsv(rgba, w, x as usize, y as usize));
            }
        }
    }
    let (mut hsv_min, mut hsv_max, mut white, _) = build_hsv_range(&samples)?;

    // 2. First segmentation pass around the click.
    let (pixels1, metrics1, edge1) = segment_and_fit_around(rgba, w, h, cx, cy, hsv_min, hsv_max)?;
    if edge1 {
        return None;
    }

    // 3. Second pass: re-sample the interior of the segmented ball (excluding
    // the outermost rim pixels to avoid mat bleed) so off-center clicks and
    // shading gradients converge on the true ball distribution.
    let mut interior: Vec<[u8; 3]> = Vec::new();
    let r_inner_sq = (metrics1.radius_px * 0.78).max(2.0).powi(2);
    for &(px, py) in &pixels1 {
        let d2 = (px as f32 - metrics1.cx).powi(2) + (py as f32 - metrics1.cy).powi(2);
        if d2 <= r_inner_sq {
            interior.push(pixel_hsv(rgba, w, px as usize, py as usize));
        }
    }
    let mut final_metrics = metrics1;
    if let Some((min2, max2, white2, _)) = build_hsv_range(&interior) {
        if let Some((_, metrics2, edge2)) = segment_and_fit_around(
            rgba,
            w,
            h,
            metrics1.cx.round() as i32,
            metrics1.cy.round() as i32,
            min2,
            max2,
        ) {
            if !edge2
                && metrics2.radius_px >= MIN_MATCH_RADIUS
                && metrics2.circularity >= 0.65
                && metrics2.bbox_fill >= 0.50
                && (0.6..=1.67).contains(&metrics2.aspect)
            {
                hsv_min = min2;
                hsv_max = max2;
                white = white2;
                final_metrics = metrics2;
            }
        }
    }

    // 4. Roundness gates. A crescent from the patch's too-narrow range does
    //    not have to be the end: the ball is still the bright, round thing
    //    under the click, so a brightness rescue rebuilds the range from its
    //    whole disc before the click is turned away.
    let round = |m: &super::vision::BlobMetrics| {
        m.radius_px >= MIN_MATCH_RADIUS
            && m.bbox_fill >= 0.50
            && m.circularity >= MIN_MATCH_CIRCULARITY
            && (0.6..=1.67).contains(&m.aspect)
    };
    if !round(&final_metrics) {
        if let Some((rmin, rmax, rwhite, rm)) = rescue_by_brightness(rgba, w, h, cx, cy) {
            if round(&rm) {
                hsv_min = rmin;
                hsv_max = rmax;
                white = rwhite;
                final_metrics = rm;
                // The interior the separation below works from is the
                // rescued whole disc now, not the crescent the patch saw: a
                // cut judged on the crescent's p10..p90 could slice off the
                // shaded half the rescue just took in.
                let r_inner_sq = (rm.radius_px * 0.78).max(2.0).powi(2);
                let x0 = ((rm.cx - rm.radius_px).floor().max(0.0)) as usize;
                let x1 = ((rm.cx + rm.radius_px).ceil().min(w as f32 - 1.0)) as usize;
                let y0 = ((rm.cy - rm.radius_px).floor().max(0.0)) as usize;
                let y1 = ((rm.cy + rm.radius_px).ceil().min(h as f32 - 1.0)) as usize;
                interior.clear();
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let d2 = (x as f32 - rm.cx).powi(2) + (y as f32 - rm.cy).powi(2);
                        if d2 <= r_inner_sq {
                            interior.push(pixel_hsv(rgba, w, x, y));
                        }
                    }
                }
            }
        }
    }
    if !round(&final_metrics) {
        return None;
    }
    let candidates = discover_candidates(rgba, w, h, current);
    let other_balls: Vec<&DiscoveredCandidate> = candidates
        .iter()
        .filter(|c| {
            (c.cx - final_metrics.cx).hypot(c.cy - final_metrics.cy)
                > (final_metrics.radius_px * 2.5).max(12.0)
        })
        .collect();
    let other_discs: Vec<(f32, f32, f32)> = other_balls
        .iter()
        .map(|c| (c.cx, c.cy, c.radius_px))
        .collect();
    widen_to_rim(
        rgba,
        w,
        h,
        (final_metrics.cx, final_metrics.cy, final_metrics.radius_px),
        &other_discs,
        &other_balls.iter().map(|c| c.med_hsv).collect::<Vec<_>>(),
        &mut hsv_min,
        &mut hsv_max,
        white,
    );
    // Other balls in view: tighten the saved range against them so a click
    // on one ball never also matches a neighbour's body or shaded rim (a
    // light yellow's box would otherwise take a deep yellow's rim in).
    let others: Vec<[u8; 3]> = other_balls.iter().map(|c| c.med_hsv).collect();
    if !others.is_empty() {
        let disc = ring_hsv(
            rgba,
            w,
            h,
            (final_metrics.cx, final_metrics.cy, final_metrics.radius_px),
            (0.0, RIM_RING.1),
            &other_discs,
        );
        separate_from_other_balls(&mut hsv_min, &mut hsv_max, white, &interior, &disc, &others);
    }
    let stray_px_after = clean_background(
        &[rgba],
        w,
        h,
        current,
        (final_metrics.cx, final_metrics.cy, final_metrics.radius_px),
        &other_discs,
        &mut hsv_min,
        &mut hsv_max,
        white,
    )
    .unwrap_or(u32::MAX);
    Some(BallMatchResult {
        hsv_min,
        hsv_max,
        radius_px: final_metrics.radius_px,
        white,
        stray_px_after,
    })
}

/// A discovered round foreground candidate in one frame.
struct DiscoveredCandidate {
    cx: f32,
    cy: f32,
    radius_px: f32,
    circularity: f32,
    enclosing_fill: f32,
    in_start_zone: bool,
    score: f32,
    interior_hsv: Vec<[u8; 3]>,
    med_hsv: [u8; 3],
}

/// Compute local median RGB of a coarse `4×4` grid over the ROI so foreground
/// extraction handles strong shading gradients across the mat.
fn estimate_tiled_background(
    rgba: &[u8],
    w: usize,
    y0: usize,
    y1: usize,
    cols: usize,
    rows: usize,
) -> (Vec<[u8; 3]>, f32) {
    let roi_h = y1 - y0;
    let mut bgs = vec![[0u8; 3]; cols * rows];
    let mut rs = Vec::with_capacity(256);
    let mut gs = Vec::with_capacity(256);
    let mut bs = Vec::with_capacity(256);

    for gy in 0..rows {
        let cy0 = y0 + gy * roi_h / rows;
        let cy1 = y0 + (gy + 1) * roi_h / rows;
        for gx in 0..cols {
            let cx0 = gx * w / cols;
            let cx1 = (gx + 1) * w / cols;
            rs.clear();
            gs.clear();
            bs.clear();
            let step_x = ((cx1 - cx0) / 16).max(1);
            let step_y = ((cy1 - cy0) / 16).max(1);
            let mut y = cy0;
            while y < cy1 {
                let mut x = cx0;
                while x < cx1 {
                    let i = (y * w + x) * 4;
                    rs.push(rgba[i]);
                    gs.push(rgba[i + 1]);
                    bs.push(rgba[i + 2]);
                    x += step_x;
                }
                y += step_y;
            }
            if rs.is_empty() {
                continue;
            }
            rs.sort_unstable();
            gs.sort_unstable();
            bs.sort_unstable();
            bgs[gy * cols + gx] = [
                percentile_u8(&rs, 0.5),
                percentile_u8(&gs, 0.5),
                percentile_u8(&bs, 0.5),
            ];
        }
    }

    // Estimate background L1 noise scale using MAD across sampled pixels.
    let mut dists = Vec::with_capacity(1024);
    let step_x = (w / 32).max(1);
    let step_y = (roi_h / 32).max(1);
    let mut y = y0;
    while y < y1 {
        let gy = (((y - y0) * rows) / roi_h).min(rows - 1);
        let mut x = 0;
        while x < w {
            let gx = ((x * cols) / w).min(cols - 1);
            let bg = bgs[gy * cols + gx];
            let i = (y * w + x) * 4;
            let d = (rgba[i] as i32 - bg[0] as i32).abs()
                + (rgba[i + 1] as i32 - bg[1] as i32).abs()
                + (rgba[i + 2] as i32 - bg[2] as i32).abs();
            dists.push(d as f32);
            x += step_x;
        }
        y += step_y;
    }
    dists.sort_by(|a, b| a.total_cmp(b));
    let med = if dists.is_empty() {
        0.0
    } else {
        percentile_f32(&dists, 0.5)
    };
    let mut abs_dev: Vec<f32> = dists.iter().map(|d| (d - med).abs()).collect();
    abs_dev.sort_by(|a, b| a.total_cmp(b));
    let mad = if abs_dev.is_empty() {
        0.0
    } else {
        percentile_f32(&abs_dev, 0.5)
    };
    // Threshold safely above noise floor and smooth gradient variation.
    let thresh = (med + (mad * 5.0).max(28.0)).clamp(55.0, 150.0);
    (bgs, thresh)
}

/// Discover all round, ball-like foreground objects in one RGBA frame using
/// local tiled background subtraction (completely color-agnostic).
fn discover_candidates(
    rgba: &[u8],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
) -> Vec<DiscoveredCandidate> {
    if w == 0 || h == 0 || rgba.len() != w * h * 4 || w > u16::MAX as usize || h > u16::MAX as usize
    {
        return Vec::new();
    }
    let (y0, y1) = roi_rows(cfg, h);
    let roi_h = y1 - y0;
    if roi_h == 0 {
        return Vec::new();
    }

    const GRID_X: usize = 4;
    const GRID_Y: usize = 4;
    let (bgs, thresh) = estimate_tiled_background(rgba, w, y0, y1, GRID_X, GRID_Y);
    let zones = ZoneColumns::new(cfg, w);
    let start_zone = (
        cfg.start_zone_x_min.min(cfg.start_zone_x_max) * w as f32,
        cfg.start_zone_x_min.max(cfg.start_zone_x_max) * w as f32,
    );

    let roi_len = w * roi_h;
    let mut mask = vec![0u8; roi_len];
    let mut dists = vec![0u16; roi_len];
    for ry in 0..roi_h {
        let y = y0 + ry;
        let gy = ((ry * GRID_Y) / roi_h).min(GRID_Y - 1);
        for x in 0..w {
            if !zones.contain(x as f32, cfg.max_radius_px.max(0.0) + 2.0) {
                continue;
            }
            let gx = ((x * GRID_X) / w).min(GRID_X - 1);
            let bg = bgs[gy * GRID_X + gx];
            let i = (y * w + x) * 4;
            let d = (rgba[i] as i32 - bg[0] as i32).abs()
                + (rgba[i + 1] as i32 - bg[1] as i32).abs()
                + (rgba[i + 2] as i32 - bg[2] as i32).abs();
            let idx = ry * w + x;
            dists[idx] = d as u16;
            if d as f32 >= thresh {
                mask[idx] = 1;
            }
        }
    }

    let mut tmp = vec![0u8; roi_len];
    let mut eroded = vec![0u8; roi_len];
    morphological_open_scaled(
        &mut mask,
        &mut tmp,
        &mut eroded,
        w,
        roi_h,
        cfg.min_radius_px,
    );

    let min_r = cfg.min_radius_px.max(MIN_MATCH_RADIUS);
    let max_r = cfg.max_radius_px.max(min_r + 2.0);
    let mut visited = vec![0u8; roi_len];
    let mut stack: Vec<(u16, u16)> = Vec::new();
    let mut pixels: Vec<(u16, u16)> = Vec::new();
    let mut local = Vec::new();
    let mut fill_stack = Vec::new();
    let mut boundary = Vec::new();
    let mut out = Vec::new();

    for sy in 0..roi_h {
        for sx in 0..w {
            let start = sy * w + sx;
            if mask[start] != 1 || visited[start] != 0 {
                continue;
            }
            stack.clear();
            pixels.clear();
            visited[start] = 1;
            stack.push((sx as u16, sy as u16));
            let (mut min_x, mut max_x, mut min_y, mut max_y) =
                (sx as u16, sx as u16, sy as u16, sy as u16);
            let mut sum_dist = 0u64;

            while let Some((x, y)) = stack.pop() {
                let idx = y as usize * w + x as usize;
                sum_dist += dists[idx] as u64;
                pixels.push((x, y));
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                if x > 0 {
                    let n = idx - 1;
                    if mask[n] == 1 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x - 1, y));
                    }
                }
                if (x as usize) + 1 < w {
                    let n = idx + 1;
                    if mask[n] == 1 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x + 1, y));
                    }
                }
                if y > 0 {
                    let n = idx - w;
                    if mask[n] == 1 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x, y - 1));
                    }
                }
                if (y as usize) + 1 < roi_h {
                    let n = idx + w;
                    if mask[n] == 1 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x, y + 1));
                    }
                }
            }

            let bw = (max_x - min_x) as usize + 1;
            let bh = (max_y - min_y) as usize + 1;
            let aspect = bw as f32 / bh as f32;
            if !(0.70..=1.43).contains(&aspect) || bw > 256 || bh > 256 {
                continue;
            }
            local.clear();
            local.resize(bw * bh, 0);
            for &(px, py) in &pixels {
                local[(py - min_y) as usize * bw + (px - min_x) as usize] = 1;
            }
            fill_holes_in_local_mask(&mut local, bw, bh, &mut fill_stack);
            let Some(m) = compute_blob_metrics(
                &local,
                bw,
                bh,
                min_x as f32,
                min_y as f32 + y0 as f32,
                &mut boundary,
            ) else {
                continue;
            };
            if m.radius_px < min_r
                || m.radius_px > max_r
                || m.circularity < 0.72
                || m.enclosing_fill < 0.72
                || !zones.contain(m.cx, 0.0)
            {
                continue;
            }

            // Sample interior pixels (shrunk from rim to exclude mat bleed).
            let r_inner_sq = (m.radius_px * 0.78).max(2.0).powi(2);
            let mut interior_hsv = Vec::new();
            for &(px, py) in &pixels {
                let fy = py as f32 + y0 as f32;
                let d2 = (px as f32 - m.cx).powi(2) + (fy - m.cy).powi(2);
                if d2 <= r_inner_sq {
                    interior_hsv.push(pixel_hsv(rgba, w, px as usize, y0 + py as usize));
                }
            }
            let Some((_, _, _, med_hsv)) = build_hsv_range(&interior_hsv) else {
                continue;
            };
            let contrast = (sum_dist as f32 / pixels.len() as f32).min(500.0) / 500.0;
            let in_start_zone = m.cx >= start_zone.0 && m.cx <= start_zone.1;
            let start_bonus = if in_start_zone { 1.35 } else { 1.0 };
            let score = m.circularity * m.enclosing_fill * (0.6 + 0.4 * contrast) * start_bonus;

            out.push(DiscoveredCandidate {
                cx: m.cx,
                cy: m.cy,
                radius_px: m.radius_px,
                circularity: m.circularity,
                enclosing_fill: m.enclosing_fill,
                in_start_zone,
                score,
                interior_hsv,
                med_hsv,
            });
        }
    }
    out
}

/// Automatically find, select, and calibrate **one** target ball across a
/// sequence of RGBA frames with no user input. Uses temporal stability scoring
/// across frames and separates the chosen ball's HSV range from all other
/// discovered round balls in view.
pub fn auto_calibrate_sequence(
    frames: &[&[u8]],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
) -> Option<AutoCalibResult> {
    if frames.is_empty() {
        return None;
    }

    struct Track {
        sum_cx: f32,
        sum_cy: f32,
        sum_r: f32,
        sum_circ: f32,
        sum_enc: f32,
        sum_score: f32,
        count: usize,
        in_start_zone: bool,
        positions: Vec<(f32, f32)>,
        hsv_samples: Vec<[u8; 3]>,
        med_hsv: [u8; 3],
    }

    let mut tracks: Vec<Track> = Vec::new();
    let mut max_candidates_in_frame = 0usize;

    for frame in frames {
        let cands = discover_candidates(frame, w, h, cfg);
        max_candidates_in_frame = max_candidates_in_frame.max(cands.len());
        for c in cands {
            let match_idx = tracks.iter().enumerate().find_map(|(i, t)| {
                let tcx = t.sum_cx / t.count as f32;
                let tcy = t.sum_cy / t.count as f32;
                let tr = t.sum_r / t.count as f32;
                let tol = (tr * 0.65).max(8.0);
                ((c.cx - tcx).hypot(c.cy - tcy) <= tol).then_some(i)
            });
            if let Some(i) = match_idx {
                let t = &mut tracks[i];
                t.sum_cx += c.cx;
                t.sum_cy += c.cy;
                t.sum_r += c.radius_px;
                t.sum_circ += c.circularity;
                t.sum_enc += c.enclosing_fill;
                t.sum_score += c.score;
                t.count += 1;
                t.in_start_zone |= c.in_start_zone;
                t.positions.push((c.cx, c.cy));
                t.hsv_samples.extend(c.interior_hsv);
                t.med_hsv = c.med_hsv;
            } else {
                tracks.push(Track {
                    sum_cx: c.cx,
                    sum_cy: c.cy,
                    sum_r: c.radius_px,
                    sum_circ: c.circularity,
                    sum_enc: c.enclosing_fill,
                    sum_score: c.score,
                    count: 1,
                    in_start_zone: c.in_start_zone,
                    positions: vec![(c.cx, c.cy)],
                    hsv_samples: c.interior_hsv,
                    med_hsv: c.med_hsv,
                });
            }
        }
    }

    if tracks.is_empty() {
        return None;
    }

    let n_frames = frames.len() as f32;
    let best_idx = (0..tracks.len()).max_by(|&a, &b| {
        let track_score = |t: &Track| -> f32 {
            let persistence = t.count as f32 / n_frames;
            let mcx = t.sum_cx / t.count as f32;
            let mcy = t.sum_cy / t.count as f32;
            let jitter = if t.positions.len() > 1 {
                let var: f32 = t
                    .positions
                    .iter()
                    .map(|&(px, py)| (px - mcx).powi(2) + (py - mcy).powi(2))
                    .sum::<f32>()
                    / t.positions.len() as f32;
                var.sqrt()
            } else {
                0.0
            };
            let stability = 1.0 / (1.0 + jitter * 0.25);
            let mean_q = t.sum_score / t.count as f32;
            let start_boost = if t.in_start_zone { 1.15 } else { 1.0 };
            mean_q * persistence * stability * start_boost
        };
        track_score(&tracks[a]).total_cmp(&track_score(&tracks[b]))
    })?;

    let other_meds: Vec<[u8; 3]> = tracks
        .iter()
        .enumerate()
        .filter(|(i, t)| *i != best_idx && t.count >= (frames.len() / 2).max(1))
        .map(|(_, t)| t.med_hsv)
        .collect();

    let best = &tracks[best_idx];
    let (mut hsv_min, mut hsv_max, white, _) = build_hsv_range(&best.hsv_samples)?;

    let cx = best.sum_cx / best.count as f32;
    let cy = best.sum_cy / best.count as f32;
    let radius_px = best.sum_r / best.count as f32;
    let other_discs: Vec<(f32, f32, f32)> = tracks
        .iter()
        .enumerate()
        .filter(|(i, t)| *i != best_idx && t.count > 0)
        .map(|(_, t)| {
            let n = t.count as f32;
            (t.sum_cx / n, t.sum_cy / n, t.sum_r / n)
        })
        .collect();
    widen_to_rim(
        frames[0],
        w,
        h,
        (cx, cy, radius_px),
        &other_discs,
        &other_meds,
        &mut hsv_min,
        &mut hsv_max,
        white,
    );
    let disc = ring_hsv(
        frames[0],
        w,
        h,
        (cx, cy, radius_px),
        (0.0, RIM_RING.1),
        &other_discs,
    );
    separate_from_other_balls(
        &mut hsv_min,
        &mut hsv_max,
        white,
        &best.hsv_samples,
        &disc,
        &other_meds,
    );

    let circularity = best.sum_circ / best.count as f32;
    let enclosing_fill = best.sum_enc / best.count as f32;
    let score = best.sum_score / best.count as f32;

    // The chosen ball is then calibrated exactly as a click on its centre
    // would calibrate it, so the button and a click agree; the range built
    // from the track's samples stays as the fallback. Then clean over all
    // frames so specks appearing on any frame of the sequence are removed.
    let mut ball = frames
        .iter()
        .find_map(|frame| auto_match_ball(frame, w, h, cx, cy, cfg))
        .filter(|m| (m.radius_px - radius_px).abs() <= radius_px * 0.25)
        .unwrap_or(BallMatchResult {
            hsv_min,
            hsv_max,
            radius_px,
            white,
            stray_px_after: 0,
        });
    match clean_background(
        frames,
        w,
        h,
        cfg,
        (cx, cy, ball.radius_px),
        &other_discs,
        &mut ball.hsv_min,
        &mut ball.hsv_max,
        ball.white,
    ) {
        Some(stray) => ball.stray_px_after = stray,
        None => {
            // The incoming range (auto_match_ball may have cleaned it on a
            // single frame) is not plausible for the whole sequence: fall
            // back to the track range and clean from there, so a range that
            // would lose the ball on some frames is never kept. The track's
            // white verdict goes with its range: a white ball's range with a
            // coloured ball's white flag (or the reverse) tracks neither.
            ball.hsv_min = hsv_min;
            ball.hsv_max = hsv_max;
            ball.white = white;
            ball.stray_px_after = clean_background(
                frames,
                w,
                h,
                cfg,
                (cx, cy, ball.radius_px),
                &other_discs,
                &mut ball.hsv_min,
                &mut ball.hsv_max,
                ball.white,
            )
            .unwrap_or(u32::MAX);
        }
    }
    Some(AutoCalibResult {
        ball,
        cx,
        cy,
        circularity,
        enclosing_fill,
        score,
        candidates_seen: max_candidates_in_frame,
        frames_used: best.count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::putting_tracker::detect_ball;

    const W: usize = 320;
    const H: usize = 180;

    /// A frame of `bg`, with a shaded disc of `ball` (darker towards the rim).
    fn frame(bg: [u8; 3], ball: [u8; 3], (cx, cy): (i32, i32), r: i32) -> Vec<u8> {
        let mut out = vec![255u8; W * H * 4];
        for y in 0..H as i32 {
            for x in 0..W as i32 {
                let d2 = (x - cx).pow(2) + (y - cy).pow(2);
                let rgb = if d2 <= r * r {
                    let shade = 1.0 - 0.18 * (d2 as f32 / (r * r) as f32);
                    ball.map(|c| (c as f32 * shade) as u8)
                } else {
                    bg
                };
                let i = (y as usize * W + x as usize) * 4;
                out[i..i + 3].copy_from_slice(&rgb);
            }
        }
        out
    }

    fn rgb_of(rgba: &[u8]) -> Vec<u8> {
        rgba.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect()
    }

    /// Match a click on the ball, then check the tracker finds that ball, round.
    fn check(bg: [u8; 3], ball: [u8; 3], r: i32) {
        let centre = (160, 90);
        let rgba = frame(bg, ball, centre, r);
        let cfg = NativePuttingConfig::default();
        // Click a little off centre, like a person would.
        let m = auto_match_ball(&rgba, W, H, 162.0, 88.0, &cfg).expect("no match");
        assert!(
            (m.radius_px - r as f32).abs() <= 2.0,
            "radius {} vs {r}",
            m.radius_px
        );
        let mut tuned = NativePuttingConfig {
            // Whole picture, so only the color and radius decide.
            start_zone_x_min: 0.0,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 1.0,
            roi_y_min: 0.0,
            roi_y_max: 1.0,
            ..NativePuttingConfig::default()
        };
        m.apply(&mut tuned, 1.0);
        assert!(tuned.min_radius_px >= 4.0);
        assert!(tuned.min_radius_px < r as f32 && tuned.max_radius_px > r as f32);
        let found = detect_ball(&rgb_of(&rgba), W, H, &tuned).expect("ball not detected");
        assert!((found.cx - centre.0 as f32).abs() < 2.0, "cx {}", found.cx);
        assert!((found.cy - centre.1 as f32).abs() < 2.0, "cy {}", found.cy);
        assert!(
            (found.radius_px - r as f32).abs() < 2.5,
            "r {}",
            found.radius_px
        );
    }

    #[test]
    fn white_ball_on_dark_turf() {
        let turf = [20, 60, 25];
        check(turf, [245, 245, 240], 14);
        let rgba = frame(turf, [245, 245, 240], (160, 90), 14);
        let m = auto_match_ball(&rgba, W, H, 160.0, 90.0, &NativePuttingConfig::default()).unwrap();
        assert!(m.white);
        assert_eq!((m.hsv_min[0], m.hsv_max[0]), (0, 180));
    }

    #[test]
    fn yellow_ball_on_green_turf() {
        check([30, 110, 40], [235, 220, 40], 12);
    }

    #[test]
    fn orange_ball_on_green_turf() {
        check([30, 110, 40], [255, 130, 20], 10);
    }

    #[test]
    fn pink_ball_on_green_turf() {
        check([30, 110, 40], [250, 90, 170], 11);
    }

    #[test]
    fn red_ball_wraps_around_hue_zero() {
        // Slightly magenta-red and orange-red pixels on both sides of 0.
        for ball in [[235, 20, 40], [235, 30, 10]] {
            check([30, 110, 40], ball, 13);
            let rgba = frame([30, 110, 40], ball, (160, 90), 13);
            let m =
                auto_match_ball(&rgba, W, H, 160.0, 90.0, &NativePuttingConfig::default()).unwrap();
            assert!(!m.white);
            assert!(
                m.hsv_min[0] > m.hsv_max[0],
                "wraps: {:?} {:?}",
                m.hsv_min,
                m.hsv_max
            );
        }
    }

    #[test]
    fn apply_sets_forgiving_radius_limits() {
        let m = BallMatchResult {
            hsv_min: [1, 2, 3],
            hsv_max: [4, 5, 6],
            radius_px: 10.0,
            white: false,
            stray_px_after: 0,
        };
        let mut cfg = NativePuttingConfig::default();
        m.apply(&mut cfg, 0.5);
        assert_eq!((cfg.hsv_min, cfg.hsv_max), ([1, 2, 3], [4, 5, 6]));
        assert_eq!(cfg.min_radius_px, 4.0);
        assert!((cfg.max_radius_px - 8.0).abs() < 1e-4);
        m.apply(&mut cfg, 2.0);
        assert!((cfg.min_radius_px - 11.0).abs() < 1e-4);
        assert!((cfg.max_radius_px - 32.0).abs() < 1e-4);
    }

    #[test]
    fn refuses_turf_dark_spots_and_edges() {
        let cfg = NativePuttingConfig::default();
        let rgba = frame([30, 110, 40], [235, 220, 40], (160, 90), 12);
        // The turf fills the search area.
        assert!(auto_match_ball(&rgba, W, H, 40.0, 40.0, &cfg).is_none());
        // Outside, and a bad frame.
        assert!(auto_match_ball(&rgba, W, H, -1.0, 5.0, &cfg).is_none());
        assert!(auto_match_ball(&rgba, W, H, f32::NAN, 5.0, &cfg).is_none());
        assert!(auto_match_ball(&rgba[..100], W, H, 5.0, 5.0, &cfg).is_none());
        // Black.
        let dark = frame([0, 0, 0], [5, 5, 5], (160, 90), 12);
        assert!(auto_match_ball(&dark, W, H, 160.0, 90.0, &cfg).is_none());
    }

    /// Deterministic speckle in `-12..=12`, for a carpet-like texture.
    fn speckle(x: i32, y: i32) -> i32 {
        let h = (x.wrapping_mul(73856093) ^ y.wrapping_mul(19349663)).unsigned_abs() % 25;
        h as i32 - 12
    }

    /// A textured `bg` carpet, a ball of `ball` at `(cx, cy)` with radius `r`,
    /// its hue sweeping `hue_from..=hue_to` across the disc (a ball lit across
    /// two hues reads a wide hue spread), optionally darkened towards the left,
    /// and a dark cast-shadow ellipse hugging its lower left.
    #[allow(clippy::too_many_arguments)]
    fn shaded_scene(
        bg: [u8; 3],
        ball_hue_from: u8,
        ball_hue_to: u8,
        ball_sv: [u8; 2],
        (cx, cy): (i32, i32),
        r: i32,
        shadow: bool,
        shade_left: bool,
    ) -> Vec<u8> {
        let mut out = vec![0u8; W * H * 4];
        for y in 0..H as i32 {
            for x in 0..W as i32 {
                let n = speckle(x, y);
                let mut rgb = bg.map(|c| (c as i32 + n).clamp(0, 255) as u8);
                if shadow {
                    // Cast shadow: a flat dark ellipse to the lower left.
                    let sx = (x - (cx - r)) as f32 / (r as f32 * 1.6);
                    let sy = (y - (cy + r / 2)) as f32 / (r as f32 * 0.9);
                    if sx * sx + sy * sy <= 1.0 {
                        rgb = rgb.map(|c| ((c as f32) * 0.4) as u8);
                    }
                }
                let d2 = (x - cx).pow(2) + (y - cy).pow(2);
                if d2 <= r * r {
                    let t = ((x - (cx - r)) as f32 / (2 * r) as f32).clamp(0.0, 1.0);
                    let hue =
                        ball_hue_from as f32 + (ball_hue_to as f32 - ball_hue_from as f32) * t;
                    let mut shade = 1.0f32;
                    if shade_left {
                        // Darker towards the left (the shadow side).
                        shade = 1.0 - 0.30 * (((cx - x) as f32) / (r as f32)).max(0.0);
                    }
                    let mut px = [0u8; 3];
                    hsv_to_rgb_opencv(
                        hue,
                        ball_sv[0],
                        ((ball_sv[1] as f32) * shade) as u8,
                        &mut px,
                    );
                    rgb = px;
                }
                let i = (y as usize * W + x as usize) * 4;
                out[i..i + 3].copy_from_slice(&rgb);
                out[i + 3] = 255;
            }
        }
        out
    }

    /// Inverse of `rgb_to_hsv_opencv` for drawing synthetic balls: `hue` in
    /// OpenCV units (0..180), `s`/`v` in 0..255.
    fn hsv_to_rgb_opencv(hue: f32, s: u8, v: u8, out: &mut [u8; 3]) {
        let h = hue.rem_euclid(180.0) * 2.0; // to degrees 0..360
        let ss = s as f32 / 255.0;
        let vv = v as f32 / 255.0;
        let c = vv * ss;
        let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
        let m = vv - c;
        let (r1, g1, b1) = if h < 60.0 {
            (c, x, 0.0)
        } else if h < 120.0 {
            (x, c, 0.0)
        } else if h < 180.0 {
            (0.0, c, x)
        } else if h < 240.0 {
            (0.0, x, c)
        } else if h < 300.0 {
            (x, 0.0, c)
        } else {
            (c, 0.0, x)
        };
        out[0] = ((r1 + m) * 255.0) as u8;
        out[1] = ((g1 + m) * 255.0) as u8;
        out[2] = ((b1 + m) * 255.0) as u8;
    }

    /// A ball with a dark shadow hugging it, on a textured carpet, lit across
    /// two hues: the patch under the click only sees the lit side, so the
    /// colour range it builds cuts the ball into a crescent. The click must
    /// still find the whole ball (the brightness rescue), at its true radius.
    #[test]
    fn shadowed_ball_on_textured_carpet_is_found() {
        let cfg = NativePuttingConfig::default();
        // Carpet: dark grey-brown, speckled. Ball: light yellow sweeping to
        // yellow-green across the disc, darker to the left, shadow lower left.
        let rgba = shaded_scene([70, 60, 50], 22, 55, [200, 235], (170, 95), 20, true, true);
        let m = auto_match_ball(&rgba, W, H, 176.0, 92.0, &cfg)
            .expect("shadowed ball on textured carpet not found");
        assert!(
            (m.radius_px - 20.0).abs() <= 4.0,
            "radius {} vs 20",
            m.radius_px
        );
        // The calibrated ball must actually track: detect it on the same frame.
        let mut tuned = NativePuttingConfig {
            start_zone_x_min: 0.0,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 1.0,
            roi_y_min: 0.0,
            roi_y_max: 1.0,
            ..NativePuttingConfig::default()
        };
        m.apply(&mut tuned, 1.0);
        let found = detect_ball(&rgb_of(&rgba), W, H, &tuned).expect("ball not detected");
        assert!((found.cx - 170.0).abs() < 5.0, "cx {}", found.cx);
        assert!((found.cy - 95.0).abs() < 5.0, "cy {}", found.cy);
    }

    /// A dim room: the whole picture is dark and the ball is only a little
    /// brighter than the floor. The fixed brightness floors must not throw the
    /// ball away — the click still calibrates it and the tracker finds it.
    #[test]
    fn ball_in_a_dim_scene_is_found() {
        let cfg = NativePuttingConfig::default();
        // Dim grey-green floor (V ~ 55), a white-ish ball (V ~ 170) r 18.
        let rgba = shaded_scene([40, 50, 42], 0, 0, [40, 170], (160, 90), 18, false, false);
        let m =
            auto_match_ball(&rgba, W, H, 162.0, 88.0, &cfg).expect("ball in a dim scene not found");
        assert!(
            (m.radius_px - 18.0).abs() <= 4.0,
            "radius {} vs 18",
            m.radius_px
        );
        let mut tuned = NativePuttingConfig {
            start_zone_x_min: 0.0,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 1.0,
            roi_y_min: 0.0,
            roi_y_max: 1.0,
            ..NativePuttingConfig::default()
        };
        m.apply(&mut tuned, 1.0);
        let found = detect_ball(&rgb_of(&rgba), W, H, &tuned).expect("ball not detected");
        assert!((found.cx - 160.0).abs() < 5.0, "cx {}", found.cx);
        assert!((found.cy - 90.0).abs() < 5.0, "cy {}", found.cy);
    }

    /// Deterministic LCG for reproducible noisy carpet speckle frames.
    struct TestLcg(u64);

    impl TestLcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 32) as u32
        }
    }

    /// Build a noisy olive/yellow-brown carpet frame with scattered
    /// `speck_size`×`speck_size` yellow-brown speckle blocks (surviving 3×3
    /// morphological opening; `speck_size` 16 also survives the size-gate
    /// drop, its bbox radius 8 above the 7.7 px minimum) outside the ball's
    /// immediate 2.2×r ring, plus a shaded ball at `(cx, cy)`. The specks'
    /// saturation starts at `speck_s` and runs up 11.
    #[allow(clippy::too_many_arguments)]
    fn noisy_yellow_brown_carpet_scene(
        ball_hue: u8,
        ball_s: u8,
        ball_v: u8,
        (cx, cy): (i32, i32),
        r: i32,
        seed: u64,
        speck_size: usize,
        speck_s: u8,
    ) -> Vec<u8> {
        let mut rng = TestLcg(seed);
        let mut out = vec![255u8; W * H * 4];
        let carpet_base = [98i32, 88, 36]; // olive / yellow-brown (H≈25, S≈161, V≈98)

        for y in 0..H {
            for x in 0..W {
                let n = (rng.next_u32() % 17) as i32 - 8;
                let i = (y * W + x) * 4;
                for c in 0..3 {
                    out[i + c] = (carpet_base[c] + n).clamp(0, 255) as u8;
                }
            }
        }

        // Inject scattered speckle blocks outside 2.2*r of the ball: close to
        // the yellow ball's hue (H=28..30), dimmer than the ball (V=186..192,
        // its rim at ~201) so widen_to_rim's NOISE_MARGIN_SV lets them in
        // unless clean_background tightens back. `speck_s` keeps their
        // saturation within CLEAN_ENV_MARGIN of the ball's when set at 218:
        // the S bound may not rise past s_lo - 8, so only the V bound can
        // remove them — the test then proves the tightening, not a side road.
        let mut placed = 0usize;
        for _ in 0..400 {
            if placed >= 18 {
                break;
            }
            let sx = 8 + (rng.next_u32() as usize % (W - 2 * speck_size - 8));
            let sy = 8 + (rng.next_u32() as usize % (H - 2 * speck_size - 8));
            let d = ((sx as i32 - cx) as f32).hypot((sy as i32 - cy) as f32);
            if d < r as f32 * 2.2 {
                continue;
            }
            let sh = 28.0 + (rng.next_u32() % 3) as f32;
            let ss = speck_s + (rng.next_u32() % 11) as u8;
            let sv = 186 + (rng.next_u32() % 7) as u8;
            let mut sp = [0u8; 3];
            hsv_to_rgb_opencv(sh, ss, sv, &mut sp);
            for dy in 0..speck_size {
                for dx in 0..speck_size {
                    let i = ((sy + dy) * W + (sx + dx)) * 4;
                    out[i..i + 3].copy_from_slice(&sp);
                }
            }
            placed += 1;
        }

        // Shaded ball disc (rim darkened to 0.82× V ≈ 201, clearly above the
        // speckle clusters at V=186..192 so widen_to_rim's NOISE_MARGIN_SV
        // admits them and clean_background must tighten v_min back up).
        for y in (cy - r).max(0)..=(cy + r).min(H as i32 - 1) {
            for x in (cx - r).max(0)..=(cx + r).min(W as i32 - 1) {
                let d2 = (x - cx).pow(2) + (y - cy).pow(2);
                if d2 <= r * r {
                    let shade = 1.0 - 0.18 * (d2 as f32 / (r * r) as f32);
                    let mut px = [0u8; 3];
                    hsv_to_rgb_opencv(
                        ball_hue as f32,
                        ball_s,
                        (ball_v as f32 * shade) as u8,
                        &mut px,
                    );
                    let i = (y as usize * W + x as usize) * 4;
                    out[i..i + 3].copy_from_slice(&px);
                }
            }
        }
        out
    }

    /// (a) Yellow ball on a noisy yellow-brown carpet with per-frame random
    /// speckle: after `auto_match_ball`, the live detector mask has 0 stray
    /// pixels on the calibration frame and on 5 freshly-noised frames, and the
    /// ball is still detected with circularity >= 0.85.
    #[test]
    fn yellow_ball_on_speckled_carpet_cleans_to_zero_stray() {
        let base = NativePuttingConfig {
            start_zone_x_min: 0.0,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 1.0,
            roi_y_min: 0.0,
            roi_y_max: 1.0,
            ..NativePuttingConfig::default()
        };
        let cal_frame = noisy_yellow_brown_carpet_scene(29, 225, 245, (160, 90), 14, 1, 3, 212);
        let m =
            auto_match_ball(&cal_frame, W, H, 160.0, 90.0, &base).expect("yellow ball not matched");
        assert_eq!(m.stray_px_after, 0, "calibration left stray pixels: {m:?}");

        let mut tuned = base.clone();
        m.apply(&mut tuned, 1.0);
        let mut scratch = VisionScratch::default();

        for seed in [1u64, 2, 3, 4, 5, 6] {
            let rgba = noisy_yellow_brown_carpet_scene(29, 225, 245, (160, 90), 14, seed, 3, 212);
            let rgb = rgb_of(&rgba);
            let det = crate::putting_tracker::vision::detect_ball_with_scratch(
                &rgb,
                W,
                H,
                &tuned,
                &mut scratch,
            )
            .unwrap_or_else(|| panic!("ball not detected on seed {seed}"));
            let stray = crate::putting_tracker::vision::count_stray_mask_stats(
                &scratch.mask,
                W,
                scratch.roi_y0,
                scratch.roi_y1,
                Some((det.cx, det.cy, det.radius_px)),
            );
            assert_eq!(
                stray.pixels, 0,
                "seed {seed}: stray={stray:?} range={:?}..{:?}",
                m.hsv_min, m.hsv_max
            );
            let metrics = ball_blob_metrics_in_mask(
                &scratch.mask,
                W,
                scratch.roi_y0,
                scratch.roi_y1,
                det.cx,
                det.cy,
            )
            .expect("ball blob metrics");
            assert!(
                metrics.circularity >= 0.85,
                "seed {seed}: circularity {:.3} < 0.85",
                metrics.circularity
            );
        }
    }

    /// (b) Orange ball on the same noisy yellow-brown carpet — with speck
    /// blocks too big for the size-gate drop — is unaffected by cleaning: the
    /// specks sit outside its hue range, so the range it returns and the range
    /// cleaning starts from are the same, and the radius stays within 3%.
    #[test]
    fn orange_ball_on_speckled_carpet_is_unchanged_by_cleaning() {
        let base = NativePuttingConfig {
            start_zone_x_min: 0.0,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 1.0,
            roi_y_min: 0.0,
            roi_y_max: 1.0,
            ..NativePuttingConfig::default()
        };
        let rgba = noisy_yellow_brown_carpet_scene(12, 235, 245, (160, 90), 14, 1, 16, 218);
        let m = auto_match_ball(&rgba, W, H, 160.0, 90.0, &base).expect("orange ball not matched");
        assert_eq!(m.stray_px_after, 0, "orange left stray pixels: {m:?}");
        assert!(
            ((m.radius_px - 14.0) / 14.0).abs() <= 0.03,
            "orange radius {} drifted > 3% from 14.0",
            m.radius_px
        );
        // Pre-clean vs post-clean: cleaning has nothing to take out (the
        // specks are outside the orange hue range), so it changes nothing.
        let (mut min_copy, mut max_copy) = (m.hsv_min, m.hsv_max);
        let stray = clean_background(
            &[&rgba],
            W,
            H,
            &base,
            (160.0, 90.0, m.radius_px),
            &[],
            &mut min_copy,
            &mut max_copy,
            m.white,
        );
        assert_eq!(stray, Some(0));
        assert_eq!((min_copy, max_copy), (m.hsv_min, m.hsv_max));
    }

    /// (c) Speck blocks bigger than the size gate: 16×16 yellow-brown blocks
    /// (bbox radius 8, above the 7.7 px minimum cleaning works with) that
    /// `drop_sub_min_radius` cannot remove — only tightening the colour range
    /// can. Their saturation sits within [`CLEAN_ENV_MARGIN`] of the ball's,
    /// so the S bound may not rise past them: the V bound is the only road to
    /// zero stray, and the match must take it.
    #[test]
    fn yellow_ball_cleans_speck_blocks_bigger_than_the_size_gate() {
        let base = NativePuttingConfig {
            start_zone_x_min: 0.0,
            start_zone_x_max: 1.0,
            track_zone_x_min: 0.0,
            track_zone_x_max: 1.0,
            roi_y_min: 0.0,
            roi_y_max: 1.0,
            ..NativePuttingConfig::default()
        };
        let rgba = noisy_yellow_brown_carpet_scene(29, 225, 245, (160, 90), 14, 7, 16, 218);
        let m = auto_match_ball(&rgba, W, H, 160.0, 90.0, &base).expect("yellow ball not matched");
        // Zero stray: the blocks — too big for the drop — are gone, so the
        // tightening removed them.
        assert_eq!(m.stray_px_after, 0, "big speck blocks survived: {m:?}");
        // The V bound passed the blocks' brightness (they read V 186..192)
        // but stays below the ball's own rim (~201): the blocks are too
        // small to be discovered as balls, so no separation cut could have
        // jumped the bound over the rim — only the cleaning loop got here,
        // and it stopped under the envelope's margin.
        assert!(
            (193..200).contains(&(m.hsv_min[2] as i32)),
            "v_min {} is not the cleaning loop's road past the blocks",
            m.hsv_min[2]
        );
        // The ball itself is still there: round, at its size, detectable.
        assert!(
            ((m.radius_px - 14.0) / 14.0).abs() <= 0.03,
            "radius {} drifted > 3% from 14.0",
            m.radius_px
        );
        let mut tuned = base.clone();
        m.apply(&mut tuned, 1.0);
        let mut scratch = VisionScratch::default();
        let det = crate::putting_tracker::vision::detect_ball_with_scratch(
            &rgb_of(&rgba),
            W,
            H,
            &tuned,
            &mut scratch,
        )
        .expect("ball not detected after cleaning");
        let metrics = ball_blob_metrics_in_mask(
            &scratch.mask,
            W,
            scratch.roi_y0,
            scratch.roi_y1,
            det.cx,
            det.cy,
        )
        .expect("ball blob metrics");
        assert!(
            metrics.circularity >= 0.85,
            "circularity {:.3} < 0.85",
            metrics.circularity
        );
    }

    /// Hue is a circle, so the envelope check compares around it: a wrapped
    /// range (min 175) tightening across 0 towards a non-wrapped envelope
    /// (2..20) is refused when the step lands inside the envelope or within
    /// its margin — including a step that crossed 0 and landed just outside
    /// it, which the linear comparison accepted (0 is not above 175) — and is
    /// allowed while the bound is still a margin away on the wrapped side,
    /// which the linear comparison refused (171 is above 2 − 8).
    #[test]
    fn hue_envelope_check_is_wrap_aware() {
        // V/S envelopes wide open; H envelope 2..20, not wrapping.
        let env = (0u8, 255, 0, 255, 2, 20, false);
        // A wrapped range for an orange-red ball: min 175 > max 8.
        let (hsv_min, hsv_max) = ([175u8, 100, 100], [8u8, 200, 200]);
        // (175 + 5) mod 180 = 0: crossed 0, landed outside the envelope —
        // but 2 units from its low edge, inside the jitter margin.
        let cmin = [((175 + 5) % 180) as u8, 100, 100];
        assert!(!move_keeps_ball_envelope(
            cmin, hsv_max, hsv_min, hsv_max, env
        ));
        // (175 + 13) mod 180 = 8: inside the envelope.
        let cmin = [((175 + 13) % 180) as u8, 100, 100];
        assert!(!move_keeps_ball_envelope(
            cmin, hsv_max, hsv_min, hsv_max, env
        ));
        // A valid step on the wrapped side: min 170 → 171, still 11 units
        // around the circle from the envelope's low edge (2).
        let (min2, max2) = ([170u8, 100, 100], [5u8, 200, 200]);
        let cmin = [171u8, 100, 100];
        assert!(move_keeps_ball_envelope(cmin, max2, min2, max2, env));
    }
}
