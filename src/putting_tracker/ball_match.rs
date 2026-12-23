//! Ball color/radius calibration:
//! - [`auto_match_ball`]: from one click on a camera frame, work out the ball's
//!   adaptive HSV thresholds and fitted pixel radius.
//! - [`auto_calibrate_sequence`]: zero-input automatic ball discovery, target
//!   selection, adaptive HSV calibration (with inter-ball separation), and
//!   circle fitting.
//!
//! Pure functions on RGBA frames, so they are unit-tested on synthetic scenes.

use super::vision::{
    compute_blob_metrics, fill_holes_in_local_mask, hsv_in_range, morphological_open_scaled,
    rgb_to_hsv_opencv, roi_rows, ZoneColumns,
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

/// What one click or auto-calibration found for the target ball.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BallMatchResult {
    pub hsv_min: [u8; 3],
    pub hsv_max: [u8; 3],
    /// Fitted radius of the ball, in the pixels of the source frame.
    pub radius_px: f32,
    /// A white or near-achromatic ball (the hue is not used).
    pub white: bool,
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
    let mut signed: Vec<f32> = hues.iter().map(|&h| hue_signed_diff(mean, h as f32)).collect();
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
        ([lo, s_min, v_min], [hi, s_max, 255], mean_h.round().rem_euclid(180.0) as u8)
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
        background.iter().filter(|p| hsv_in_range(**p, *min, *max)).count()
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
            disc_samples.iter().filter(|p| hsv_in_range(**p, *min, *max)).count()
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
    let matches = |x: i32, y: i32| {
        hsv_in_range(pixel_hsv(rgba, w, x as usize, y as usize), hsv_min, hsv_max)
    };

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
        return Some((pixels, super::vision::BlobMetrics {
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
        }, true));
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
    let metrics = compute_blob_metrics(
        &local,
        lw,
        lh,
        min_x as f32,
        min_y as f32,
        &mut boundary,
    )?;
    Some((pixels, metrics, false))
}

/// Measure the ball under a click on an RGBA frame (`w * h * 4` bytes).
///
/// Uses a highlight-resistant circular sample around the click, robust
/// percentiles with strict white vs pale-yellow separation, adaptive upper
/// saturation bounds, two-pass interior re-sampling, interior hole filling,
/// and a least-squares circle fit.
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
    if w == 0 || h == 0 || rgba.len() != w * h * 4 || !click_x.is_finite() || !click_y.is_finite()
    {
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
    let (pixels1, metrics1, edge1) =
        segment_and_fit_around(rgba, w, h, cx, cy, hsv_min, hsv_max)?;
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
        if let Some((_, metrics2, edge2)) =
            segment_and_fit_around(rgba, w, h, metrics1.cx.round() as i32, metrics1.cy.round() as i32, min2, max2)
        {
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

    if final_metrics.radius_px < MIN_MATCH_RADIUS
        || final_metrics.bbox_fill < 0.50
        || final_metrics.circularity < 0.60
        || !(0.6..=1.67).contains(&final_metrics.aspect)
    {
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
    let other_discs: Vec<(f32, f32, f32)> =
        other_balls.iter().map(|c| (c.cx, c.cy, c.radius_px)).collect();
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
    Some(BallMatchResult {
        hsv_min,
        hsv_max,
        radius_px: final_metrics.radius_px,
        white,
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
    if w == 0 || h == 0 || rgba.len() != w * h * 4 || w > u16::MAX as usize || h > u16::MAX as usize {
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
    morphological_open_scaled(&mut mask, &mut tmp, &mut eroded, w, roi_h, cfg.min_radius_px);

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
    let best_idx = (0..tracks.len())
        .max_by(|&a, &b| {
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
    let disc = ring_hsv(frames[0], w, h, (cx, cy, radius_px), (0.0, RIM_RING.1), &other_discs);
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
    // from the track's samples stays as the fallback.
    let ball = frames
        .iter()
        .find_map(|frame| auto_match_ball(frame, w, h, cx, cy, cfg))
        .filter(|m| (m.radius_px - radius_px).abs() <= radius_px * 0.25)
        .unwrap_or(BallMatchResult {
            hsv_min,
            hsv_max,
            radius_px,
            white,
        });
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
        assert!((found.radius_px - r as f32).abs() < 2.5, "r {}", found.radius_px);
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
}
