//! "Click the ball" calibration: from one click on a camera frame, work out
//! the ball's HSV thresholds and its pixel radius.
//!
//! Pure functions on an RGBA frame, so they are unit-tested on synthetic
//! pictures. The window runs it on the newest preview frame and scales the
//! radius into the tracking picture.

use super::vision::{hsv_in_range, rgb_to_hsv_opencv};
use super::NativePuttingConfig;

/// Half-size of the square around the click that is measured for color.
const SAMPLE_HALF: i32 = 3;
/// Fewest usable pixels around the click.
const MIN_SAMPLES: usize = 12;
/// Darker than this is no ball (shadow, black rubber).
const MIN_BALL_VALUE: u8 = 45;
/// Median saturation below this counts as a white ball.
const WHITE_MAX_MEDIAN_SAT: u8 = 70;
/// Smallest and largest blob that count as a ball, in frame pixels of radius.
const MIN_MATCH_RADIUS: f32 = 3.0;
/// The blob search stays inside this many pixels around the click.
const SEARCH_HALF: i32 = 90;

/// What one click found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BallMatchResult {
    pub hsv_min: [u8; 3],
    pub hsv_max: [u8; 3],
    /// Measured radius of the ball, in the pixels of the frame that was clicked.
    pub radius_px: f32,
    /// A white or pale ball (the hue is not used).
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

fn percentile(sorted: &[u8], p: f32) -> u8 {
    let i = ((sorted.len() - 1) as f32 * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

/// Hue (OpenCV, 0..180) is a circle: the mean direction and the largest
/// spread of any sample from it.
fn circular_hue(hues: &[u8]) -> (f32, f32) {
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    for &h in hues {
        let a = h as f32 * std::f32::consts::PI / 90.0;
        sx += a.cos();
        sy += a.sin();
    }
    let mean = sy.atan2(sx).rem_euclid(std::f32::consts::TAU) * 90.0 / std::f32::consts::PI;
    let mut devs: Vec<f32> = hues
        .iter()
        .map(|&h| {
            let d = (h as f32 - mean).abs();
            d.min(180.0 - d)
        })
        .collect();
    devs.sort_by(|a, b| a.total_cmp(b));
    let p90 = devs[((devs.len() - 1) as f32 * 0.9).round() as usize];
    (mean, p90)
}

fn pixel_hsv(rgba: &[u8], w: usize, x: usize, y: usize) -> [u8; 3] {
    let i = (y * w + x) * 4;
    rgb_to_hsv_opencv(rgba[i], rgba[i + 1], rgba[i + 2])
}

/// Measure the ball under a click on an RGBA frame (`w * h * 4` bytes).
///
/// Returns `None` when the click is outside the frame, on something too dark
/// or too small, or on something that fills the search area (the turf).
/// `current` is only used to keep the result consistent with the tracker's
/// other limits.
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

    // 1. The colors around the click.
    let mut samples: Vec<[u8; 3]> = Vec::new();
    for y in (cy - SAMPLE_HALF).max(0)..=(cy + SAMPLE_HALF).min(h as i32 - 1) {
        for x in (cx - SAMPLE_HALF).max(0)..=(cx + SAMPLE_HALF).min(w as i32 - 1) {
            samples.push(pixel_hsv(rgba, w, x as usize, y as usize));
        }
    }
    if samples.len() < MIN_SAMPLES {
        return None;
    }
    let mut sats: Vec<u8> = samples.iter().map(|p| p[1]).collect();
    let mut vals: Vec<u8> = samples.iter().map(|p| p[2]).collect();
    sats.sort_unstable();
    vals.sort_unstable();
    let (med_s, med_v) = (percentile(&sats, 0.5), percentile(&vals, 0.5));
    if med_v < MIN_BALL_VALUE {
        return None;
    }

    // 2. Thresholds around them.
    let white = med_s < WHITE_MAX_MEDIAN_SAT;
    let (hsv_min, hsv_max) = if white {
        let s_max = (percentile(&sats, 0.95) as u16 + 35).clamp(60, 110) as u8;
        let v_min = percentile(&vals, 0.05).saturating_sub(45).max(90);
        ([0, 0, v_min], [180, s_max, 255])
    } else {
        // Hue only from pixels that have one.
        let hues: Vec<u8> = samples
            .iter()
            .filter(|p| p[1] >= WHITE_MAX_MEDIAN_SAT / 2)
            .map(|p| p[0])
            .collect();
        let hues = if hues.is_empty() {
            samples.iter().map(|p| p[0]).collect()
        } else {
            hues
        };
        let (mean, spread) = circular_hue(&hues);
        let margin = (spread + 8.0).clamp(10.0, 24.0);
        let lo = (mean - margin).round() as i32;
        let hi = (mean + margin).round() as i32;
        // Around 0/180 the range wraps: the first number is the larger one.
        let lo = lo.rem_euclid(180) as u8;
        let hi = hi.rem_euclid(180) as u8;
        let s_min = percentile(&sats, 0.1).saturating_sub(45).max(40);
        let v_min = percentile(&vals, 0.1).saturating_sub(60).max(40);
        ([lo, s_min, v_min], [hi, 255, 255])
    };

    // 3. The blob under the click.
    let x0 = (cx - SEARCH_HALF).max(0);
    let y0 = (cy - SEARCH_HALF).max(0);
    let x1 = (cx + SEARCH_HALF).min(w as i32 - 1);
    let y1 = (cy + SEARCH_HALF).min(h as i32 - 1);
    let (bw, bh) = ((x1 - x0 + 1) as usize, (y1 - y0 + 1) as usize);
    let matches = |x: i32, y: i32| {
        hsv_in_range(pixel_hsv(rgba, w, x as usize, y as usize), hsv_min, hsv_max)
    };
    // Start on the click, or on the closest matching pixel next to it.
    let start = (cy - SAMPLE_HALF..=cy + SAMPLE_HALF)
        .flat_map(|y| (cx - SAMPLE_HALF..=cx + SAMPLE_HALF).map(move |x| (x, y)))
        .filter(|&(x, y)| x >= x0 && x <= x1 && y >= y0 && y <= y1 && matches(x, y))
        .min_by_key(|&(x, y)| (x - cx).pow(2) + (y - cy).pow(2))?;

    let mut seen = vec![false; bw * bh];
    let at = |x: i32, y: i32| (y - y0) as usize * bw + (x - x0) as usize;
    let mut stack = vec![start];
    seen[at(start.0, start.1)] = true;
    let (mut area, mut min_x, mut max_x, mut min_y, mut max_y) =
        (0usize, start.0, start.0, start.1, start.1);
    let mut touches_edge = false;
    while let Some((x, y)) = stack.pop() {
        area += 1;
        (min_x, max_x, min_y, max_y) = (min_x.min(x), max_x.max(x), min_y.min(y), max_y.max(y));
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
    // Something that fills the search area is the turf, not a ball.
    if touches_edge {
        return None;
    }
    let (box_w, box_h) = ((max_x - min_x + 1) as f32, (max_y - min_y + 1) as f32);
    let radius_px = (box_w * box_h).sqrt() / 2.0;
    let fill = area as f32 / (box_w * box_h);
    let aspect = box_w / box_h;
    if radius_px < MIN_MATCH_RADIUS || fill < 0.5 || !(0.6..=1.67).contains(&aspect) {
        return None;
    }
    let _ = current;
    Some(BallMatchResult {
        hsv_min,
        hsv_max,
        radius_px,
        white,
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
