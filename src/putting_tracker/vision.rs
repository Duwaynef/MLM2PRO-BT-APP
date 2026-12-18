//! Pure-Rust HSV ball detection with reusable scratch buffers and separable
//! 3x3 morphological opening.

use super::NativePuttingConfig;

/// Reusable scratch buffers for zero-allocation per-frame ball detection.
#[derive(Default)]
pub(crate) struct VisionScratch {
    /// Binary mask over the ROI (`w * roi_h`). After [`detect_ball_with_scratch`]
    /// returns, this holds the morphologically opened mask so preview rendering
    /// can display `show_mask` without recomputing HSV + morphology.
    pub(crate) mask: Vec<u8>,
    morph_tmp: Vec<u8>,
    morph_eroded: Vec<u8>,
    visited: Vec<u8>,
    stack: Vec<(u16, u16)>,
    /// Which columns are searched.
    columns: Vec<bool>,
    /// What came closest to a ball, if none was found.
    pub(crate) ignored: Option<IgnoredBall>,
    pub(crate) roi_y0: usize,
    pub(crate) roi_y1: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectedBall {
    pub cx: f32,
    pub cy: f32,
    pub radius_px: f32,
    pub area: usize,
    /// Drawn out by its motion while the shutter was open.
    pub blurred: bool,
}

/// Something that has the ball's color and lies in a zone, but is no ball.
#[derive(Debug, Clone, PartialEq)]
pub struct IgnoredBall {
    pub cx: f32,
    pub cy: f32,
    pub radius_px: f32,
    /// Why, for the user.
    pub reason: String,
    /// It looks like a ball, only the radius limits are against it.
    pub wrong_size: bool,
}

/// Converts RGB to OpenCV-compatible HSV using fast integer `u16` arithmetic:
/// H in `0..=180`, S in `0..=255`, V in `0..=255`.
#[inline]
pub fn rgb_to_hsv_opencv(r: u8, g: u8, b: u8) -> [u8; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    if max == 0 {
        return [0, 0, 0];
    }

    let max16 = max as u16;
    let delta16 = delta as u16;
    // Max value: 255 * 255 + 127 = 65152 <= u16::MAX.
    let s = ((delta16 * 255 + (max16 >> 1)) / max16) as u8;

    if delta == 0 {
        return [0, s, max];
    }

    let half_d = delta16 >> 1;
    let h: u16 = if max == r {
        if g >= b {
            (30 * (g - b) as u16 + half_d) / delta16
        } else {
            180 - (30 * (b - g) as u16 + half_d) / delta16
        }
    } else if max == g {
        if b >= r {
            60 + (30 * (b - r) as u16 + half_d) / delta16
        } else {
            60 - (30 * (r - b) as u16 + half_d) / delta16
        }
    } else if r >= g {
        120 + (30 * (r - g) as u16 + half_d) / delta16
    } else {
        120 - (30 * (g - r) as u16 + half_d) / delta16
    };

    [h as u8, s, max]
}

/// In-range test supporting OpenCV hue wrap-around (`min_h > max_h` wraps
/// through 180).
#[inline]
pub(crate) fn hsv_in_range(hsv: [u8; 3], min: [u8; 3], max: [u8; 3]) -> bool {
    let h_ok = if min[0] > max[0] {
        hsv[0] >= min[0] || hsv[0] <= max[0]
    } else {
        hsv[0] >= min[0] && hsv[0] <= max[0]
    };
    h_ok && hsv[1] >= min[1] && hsv[1] <= max[1] && hsv[2] >= min[2] && hsv[2] <= max[2]
}

/// ROI vertical bounds `(y0, y1)` (exclusive end) as pixel rows for a frame of
/// height `h`. Returns `(0, 0)` if `h == 0`.
pub(crate) fn roi_rows(cfg: &NativePuttingConfig, h: usize) -> (usize, usize) {
    if h == 0 {
        return (0, 0);
    }
    let min_f = if cfg.roi_y_min.is_finite() {
        cfg.roi_y_min
    } else {
        0.0
    };
    let max_f = if cfg.roi_y_max.is_finite() {
        cfg.roi_y_max
    } else {
        1.0
    };
    let y0 = (min_f * h as f32).clamp(0.0, (h - 1) as f32) as usize;
    let y1 = (max_f * h as f32).clamp(1.0, h as f32) as usize;
    (y0, y1.max(y0 + 1).min(h))
}

/// The starting and the tracking zone as pixel columns of a frame of width `w`.
/// Nothing outside of them is a ball.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ZoneColumns([(f32, f32); 2]);

impl ZoneColumns {
    pub(crate) fn new(cfg: &NativePuttingConfig, w: usize) -> Self {
        let zones = [
            (cfg.start_zone_x_min, cfg.start_zone_x_max),
            (cfg.track_zone_x_min, cfg.track_zone_x_max),
        ];
        Self(zones.map(|(a, b)| {
            let column = |x: f32| if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 } * w as f32;
            (column(a.min(b)), column(a.max(b)))
        }))
    }

    /// Whether `x` is in a zone, or at most `margin` beside it.
    pub(crate) fn contain(&self, x: f32, margin: f32) -> bool {
        let mut zones = self.0.iter();
        zones.any(|(min, max)| x >= min - margin && x <= max + margin)
    }
}

/// Separable 3x3 binary erosion (`src -> tmp -> dst`) with clamped borders and
/// branchless interior loops.
fn erode_3x3(src: &[u8], tmp: &mut [u8], dst: &mut [u8], w: usize, h: usize) {
    if w == 0 || h == 0 {
        return;
    }

    // Horizontal 3-tap AND
    if w == 1 {
        tmp[..h].copy_from_slice(&src[..h]);
    } else {
        for y in 0..h {
            let row = y * w;
            let s = &src[row..row + w];
            let t = &mut tmp[row..row + w];
            t[0] = s[0] & s[1];
            for x in 1..w - 1 {
                t[x] = s[x - 1] & s[x] & s[x + 1];
            }
            t[w - 1] = s[w - 2] & s[w - 1];
        }
    }

    // Vertical 3-tap AND
    if h == 1 {
        dst[..w].copy_from_slice(&tmp[..w]);
    } else {
        let r0 = &tmp[0..w];
        let r1 = &tmp[w..2 * w];
        for (d, (&a, &b)) in dst[0..w].iter_mut().zip(r0.iter().zip(r1.iter())) {
            *d = a & b;
        }
        for y in 1..h - 1 {
            let prev = &tmp[(y - 1) * w..y * w];
            let curr = &tmp[y * w..(y + 1) * w];
            let next = &tmp[(y + 1) * w..(y + 2) * w];
            let out = &mut dst[y * w..(y + 1) * w];
            for (d, ((&p, &c), &n)) in out
                .iter_mut()
                .zip(prev.iter().zip(curr.iter()).zip(next.iter()))
            {
                *d = p & c & n;
            }
        }
        let r_prev = &tmp[(h - 2) * w..(h - 1) * w];
        let r_last = &tmp[(h - 1) * w..h * w];
        for (d, (&a, &b)) in dst[(h - 1) * w..h * w]
            .iter_mut()
            .zip(r_prev.iter().zip(r_last.iter()))
        {
            *d = a & b;
        }
    }
}

/// Separable 3x3 binary dilation (`src -> tmp -> dst`) with clamped borders and
/// branchless interior loops.
fn dilate_3x3(src: &[u8], tmp: &mut [u8], dst: &mut [u8], w: usize, h: usize) {
    if w == 0 || h == 0 {
        return;
    }

    // Horizontal 3-tap OR
    if w == 1 {
        tmp[..h].copy_from_slice(&src[..h]);
    } else {
        for y in 0..h {
            let row = y * w;
            let s = &src[row..row + w];
            let t = &mut tmp[row..row + w];
            t[0] = s[0] | s[1];
            for x in 1..w - 1 {
                t[x] = s[x - 1] | s[x] | s[x + 1];
            }
            t[w - 1] = s[w - 2] | s[w - 1];
        }
    }

    // Vertical 3-tap OR
    if h == 1 {
        dst[..w].copy_from_slice(&tmp[..w]);
    } else {
        let r0 = &tmp[0..w];
        let r1 = &tmp[w..2 * w];
        for (d, (&a, &b)) in dst[0..w].iter_mut().zip(r0.iter().zip(r1.iter())) {
            *d = a | b;
        }
        for y in 1..h - 1 {
            let prev = &tmp[(y - 1) * w..y * w];
            let curr = &tmp[y * w..(y + 1) * w];
            let next = &tmp[(y + 1) * w..(y + 2) * w];
            let out = &mut dst[y * w..(y + 1) * w];
            for (d, ((&p, &c), &n)) in out
                .iter_mut()
                .zip(prev.iter().zip(curr.iter()).zip(next.iter()))
            {
                *d = p | c | n;
            }
        }
        let r_prev = &tmp[(h - 2) * w..(h - 1) * w];
        let r_last = &tmp[(h - 1) * w..h * w];
        for (d, (&a, &b)) in dst[(h - 1) * w..h * w]
            .iter_mut()
            .zip(r_prev.iter().zip(r_last.iter()))
        {
            *d = a | b;
        }
    }
}

/// 3x3 morphological binary erode then dilate (opening) over `mask` in place,
/// using caller-provided scratch buffers.
fn morphological_open(mask: &mut [u8], tmp: &mut [u8], eroded: &mut [u8], w: usize, h: usize) {
    erode_3x3(mask, tmp, eroded, w, h);
    dilate_3x3(eroded, tmp, mask, w, h);
}

/// Iterative stack-based connected-component labeling + ball selection.
/// Returns the largest valid blob whose center is in a zone, in full-frame
/// coordinates (adding `y0` to `cy`), filtering by radius, ROI area fraction,
/// bounding-box aspect ratio, and bounding-box fill ratio (`>= 0.45`). A ball
/// that rolls fast is a streak as high as the ball. Round blobs go first, so a
/// resting ball wins over a line on the floor.
///
/// If there is none, the largest blob that was turned down comes second, but
/// rather one that only has the wrong size.
fn detect_ball_in_mask(
    mask: &[u8],
    visited: &mut [u8],
    stack: &mut Vec<(u16, u16)>,
    w: usize,
    h: usize,
    y0: usize,
    cfg: &NativePuttingConfig,
) -> (Option<DetectedBall>, Option<IgnoredBall>) {
    const MAX_BLOB_FRAC: f32 = 0.25; // ignore blobs larger than 25% of the ROI
    const MIN_FILL_RATIO: f32 = 0.45; // circle fills pi/4 ~= 0.785; reject streaks/lines
    const MAX_BLUR_ASPECT: f32 = 8.0;
    const MIN_REPORTED_RADIUS: f32 = 4.0; // smaller blobs are noise
    let zones = ZoneColumns::new(cfg, w);

    if w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize {
        return (None, None);
    }

    let roi_area = (w * h) as f32;
    visited.fill(0);
    let mut best: Option<DetectedBall> = None;
    let mut ignored: Option<((bool, usize), IgnoredBall)> = None;
    let searched_margin = cfg.max_radius_px.max(0.0) + 2.0;

    for sy in 0..h {
        let row_off = sy * w;
        for sx in 0..w {
            let start = row_off + sx;
            if mask[start] != 1 || visited[start] != 0 {
                continue;
            }
            stack.clear();
            stack.push((sx as u16, sy as u16));
            visited[start] = 1;

            let mut area = 0usize;
            let mut sum_x = 0.0f32;
            let mut sum_y = 0.0f32;
            let mut min_x = sx as u16;
            let mut max_x = sx as u16;
            let mut min_y = sy as u16;
            let mut max_y = sy as u16;

            while let Some((x, y)) = stack.pop() {
                area += 1;
                sum_x += x as f32;
                sum_y += y as f32;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }

                let idx = y as usize * w + x as usize;
                // 4-connectivity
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
                if (y as usize) + 1 < h {
                    let n = idx + w;
                    if mask[n] == 1 && visited[n] == 0 {
                        visited[n] = 1;
                        stack.push((x, y + 1));
                    }
                }
            }

            let (cx, cy) = (sum_x / area as f32, sum_y / area as f32 + y0 as f32);
            if !zones.contain(cx, 0.0) {
                continue;
            }
            // The outline tells the size. The area would be too small for a ball
            // with a white reflection on it, and the putt too fast.
            let bbox_w = ((max_x - min_x) as u32 + 1) as f32;
            let bbox_h = ((max_y - min_y) as u32 + 1) as f32;
            let aspect = bbox_w / bbox_h;
            let blurred = aspect > 2.0;
            let radius = if blurred {
                bbox_h / 2.0
            } else {
                (bbox_w * bbox_h).sqrt() / 2.0
            };
            let fill_ratio = area as f32 / (bbox_w * bbox_h);
            // A streak that is cut off has its center elsewhere.
            let cut_off = || {
                let (left, right) = (f32::from(min_x) - 2.0, f32::from(max_x) + 2.0);
                left < 0.0
                    || right >= w as f32
                    || !zones.contain(left, searched_margin)
                    || !zones.contain(right, searched_margin)
            };

            let bad_shape = !(0.5..=MAX_BLUR_ASPECT).contains(&aspect)
                || fill_ratio < MIN_FILL_RATIO
                || (blurred && cut_off());
            let wrong_size = radius < cfg.min_radius_px || radius > cfg.max_radius_px;
            let reason = if bad_shape {
                Some("not round".to_string())
            } else if radius < cfg.min_radius_px {
                Some(format!(
                    "{radius:.0} px: too small (minimum {:.0})",
                    cfg.min_radius_px
                ))
            } else if radius > cfg.max_radius_px {
                Some(format!(
                    "{radius:.0} px: too large (maximum {:.0})",
                    cfg.max_radius_px
                ))
            } else if area as f32 > MAX_BLOB_FRAC * roi_area {
                Some("too large for the zones".to_string())
            } else {
                None
            };
            if let Some(reason) = reason {
                // Stricter than for a ball: the user is told to change a setting.
                let round = (0.7..=1.4).contains(&aspect) && fill_ratio >= 0.65;
                let wrong_size = wrong_size && round;
                let rank = (wrong_size, area);
                if radius >= MIN_REPORTED_RADIUS && ignored.as_ref().is_none_or(|(r, _)| rank > *r)
                {
                    let blob = IgnoredBall {
                        cx,
                        cy,
                        radius_px: radius,
                        reason,
                        wrong_size,
                    };
                    ignored = Some((rank, blob));
                }
                continue;
            }

            if best.is_none_or(|b| (!blurred, area) > (!b.blurred, b.area)) {
                best = Some(DetectedBall {
                    cx,
                    cy,
                    radius_px: radius,
                    area,
                    blurred,
                });
            }
        }
    }

    let ignored = ignored.filter(|_| best.is_none()).map(|(_, blob)| blob);
    (best, ignored)
}

/// Detect the ball on a full RGB24 frame using reusable scratch buffers.
/// Leaves the morphologically opened ROI mask in `scratch.mask` for `show_mask`.
pub(crate) fn detect_ball_with_scratch(
    rgb: &[u8],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
    scratch: &mut VisionScratch,
) -> Option<DetectedBall> {
    scratch.ignored = None;
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(3))?;
    if w == 0 || h == 0 || rgb.len() < expected {
        scratch.mask.clear();
        scratch.roi_y0 = 0;
        scratch.roi_y1 = 0;
        return None;
    }

    let (y0, y1) = roi_rows(cfg, h);
    let roi_h = y1 - y0;
    let roi_len = w * roi_h;

    scratch.roi_y0 = y0;
    scratch.roi_y1 = y1;
    scratch.mask.resize(roi_len, 0);
    scratch.morph_tmp.resize(roi_len, 0);
    scratch.morph_eroded.resize(roi_len, 0);
    scratch.visited.resize(roi_len, 0);

    // A ball's width beyond the zones is needed to see all of a ball at their
    // edge. Half a ball would be off center, which falsifies the speed.
    let zones = ZoneColumns::new(cfg, w);
    let margin = cfg.max_radius_px.max(0.0) + 2.0;
    scratch.columns.clear();
    let columns = (0..w).map(|x| zones.contain(x as f32, margin));
    scratch.columns.extend(columns);

    let roi_rgb = &rgb[y0 * w * 3..y1 * w * 3];
    let rows = roi_rgb.chunks_exact(w * 3);
    for (row, dst) in rows.zip(scratch.mask.chunks_exact_mut(w)) {
        let pixels = row.as_chunks::<3>().0.iter().zip(&scratch.columns);
        for ((px, &wanted), dst) in pixels.zip(dst) {
            *dst = u8::from(
                wanted && {
                    let hsv = rgb_to_hsv_opencv(px[0], px[1], px[2]);
                    hsv_in_range(hsv, cfg.hsv_min, cfg.hsv_max)
                },
            );
        }
    }

    morphological_open(
        &mut scratch.mask,
        &mut scratch.morph_tmp,
        &mut scratch.morph_eroded,
        w,
        roi_h,
    );

    let (ball, ignored) = detect_ball_in_mask(
        &scratch.mask,
        &mut scratch.visited,
        &mut scratch.stack,
        w,
        roi_h,
        y0,
        cfg,
    );
    scratch.ignored = ignored;
    ball
}

/// Detect the ball on a full RGB24 frame using the configured pipeline.
/// Returns `DetectedBall` with `cx` and `cy` in full-frame pixel coordinates.
#[allow(dead_code)]
pub fn detect_ball(
    rgb: &[u8],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
) -> Option<DetectedBall> {
    let mut scratch = VisionScratch::default();
    detect_ball_with_scratch(rgb, w, h, cfg, &mut scratch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hsv(r: u8, g: u8, b: u8) -> [u8; 3] {
        rgb_to_hsv_opencv(r, g, b)
    }

    #[test]
    fn hsv_conversions() {
        // Pure red: H=0
        let h = hsv(255, 0, 0);
        assert_eq!(h, [0, 255, 255]);
        // Pure green: H=120 deg -> 60 in OpenCV
        let h = hsv(0, 255, 0);
        assert_eq!(h[0], 60);
        assert_eq!(h[1], 255);
        // Pure blue: 240 deg -> 120
        let h = hsv(0, 0, 255);
        assert_eq!(h[0], 120);
        // Yellow: 60 deg -> 30
        let h = hsv(255, 255, 0);
        assert_eq!(h, [30, 255, 255]);
        // White: low saturation, full value
        let h = hsv(255, 255, 255);
        assert_eq!(h, [0, 0, 255]);
        // Black
        let h = hsv(0, 0, 0);
        assert_eq!(h[2], 0);
    }

    #[test]
    fn hsv_wrap_around_red() {
        assert!(hsv_in_range(
            [179, 200, 200],
            [170, 100, 100],
            [10, 255, 255]
        ));
        assert!(hsv_in_range([5, 200, 200], [170, 100, 100], [10, 255, 255]));
        assert!(!hsv_in_range(
            [90, 200, 200],
            [170, 100, 100],
            [10, 255, 255]
        ));
    }

    #[test]
    fn detects_synthetic_ball_blob() {
        let (w, h) = (200usize, 100usize);
        let mut frame = vec![0u8; w * h * 3];
        // Paint a yellow disc of radius 10 at full-frame (60, 40).
        // Default ROI rows are 0.15..0.85 -> y in [15, 85); detect_ball returns
        // full-frame pixel coordinates.
        let (cx, cy, r) = (60i32, 40i32, 10i32);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                if (x - cx).pow(2) + (y - cy).pow(2) <= r * r {
                    let i = (y as usize * w + x as usize) * 3;
                    frame[i] = 230;
                    frame[i + 1] = 220;
                    frame[i + 2] = 40;
                }
            }
        }
        let cfg = NativePuttingConfig::default();
        let ball = detect_ball(&frame, w, h, &cfg).expect("ball not detected");
        assert!((ball.cx - 60.0).abs() < 2.5, "cx={}", ball.cx);
        assert!((ball.cy - 40.0).abs() < 2.5, "cy={}", ball.cy);
        assert!((ball.radius_px - 10.0).abs() < 2.0, "r={}", ball.radius_px);
    }

    fn paint_ball(frame: &mut [u8], w: usize, (cx, cy): (i32, i32), r: i32) {
        for (i, px) in frame.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            if (x - cx).pow(2) + (y - cy).pow(2) <= r * r {
                *px = [230, 220, 40];
            }
        }
    }

    #[test]
    fn only_balls_inside_the_zones_count() {
        let (w, h) = (600usize, 200usize);
        let cfg = NativePuttingConfig {
            // Columns 60 to 180 and 240 to 480.
            start_zone_x_min: 0.1,
            start_zone_x_max: 0.3,
            track_zone_x_min: 0.4,
            track_zone_x_max: 0.8,
            min_radius_px: 5.0,
            max_radius_px: 40.0,
            ..NativePuttingConfig::default()
        };
        let seen = |balls: &[(i32, i32)]| {
            let mut frame = vec![0u8; w * h * 3];
            for &(x, r) in balls {
                paint_ball(&mut frame, w, (x, 100), r);
            }
            detect_ball(&frame, w, h, &cfg).map(|ball| ball.cx.round() as i32)
        };
        for x in [20, 45, 200, 220, 500, 570] {
            assert_eq!(seen(&[(x, 12)]), None, "outside at {x}");
        }
        for x in [100, 300, 470] {
            assert_eq!(seen(&[(x, 12)]), Some(x), "inside at {x}");
        }
        // Something larger beside the zones does not hide the ball.
        assert_eq!(seen(&[(100, 12), (540, 30)]), Some(100));
        // At the edge the whole ball is seen, so its center is exact.
        for x in [62, 178, 242, 478] {
            assert_eq!(seen(&[(x, 12)]), Some(x), "edge at {x}");
        }
    }

    #[test]
    fn tells_why_the_ball_is_ignored() {
        let (w, h) = (600usize, 200usize);
        let mut frame = vec![0u8; w * h * 3];
        paint_ball(&mut frame, w, (300, 100), 20);
        let mut scratch = VisionScratch::default();
        let mut look = |min, max| {
            let cfg = NativePuttingConfig {
                min_radius_px: min,
                max_radius_px: max,
                ..NativePuttingConfig::default()
            };
            let ball = detect_ball_with_scratch(&frame, w, h, &cfg, &mut scratch);
            (ball.is_some(), scratch.ignored.clone().map(|b| b.reason))
        };
        let because = |reason: &str| (false, Some(reason.to_string()));
        assert_eq!(look(33.0, 119.0), because("20 px: too small (minimum 33)"));
        assert_eq!(look(5.0, 12.0), because("20 px: too large (maximum 12)"));
        assert_eq!(look(8.0, 60.0), (true, None));
    }

    #[test]
    fn a_ball_of_the_wrong_size_goes_before_other_clutter() {
        let (w, h) = (600usize, 200usize);
        let mut frame = vec![0u8; w * h * 3];
        paint_ball(&mut frame, w, (480, 100), 20);
        // A larger streak, like the edge of a mat.
        for y in 60..180 {
            for x in 200..230 {
                frame[(y * w + x) * 3..][..3].copy_from_slice(&[230, 220, 40]);
            }
        }
        let mut scratch = VisionScratch::default();
        let cfg = NativePuttingConfig {
            min_radius_px: 33.0,
            ..NativePuttingConfig::default()
        };
        assert!(detect_ball_with_scratch(&frame, w, h, &cfg, &mut scratch).is_none());
        let ball = scratch.ignored.take().unwrap();
        assert!(ball.wrong_size && (ball.cx - 480.0).abs() < 1.0);

        // The streak alone is no reason to change the size.
        paint_ball_black(&mut frame, w, (480, 100), 22);
        assert!(detect_ball_with_scratch(&frame, w, h, &cfg, &mut scratch).is_none());
        assert!(!scratch.ignored.take().unwrap().wrong_size);
    }

    fn paint_ball_black(frame: &mut [u8], w: usize, (cx, cy): (i32, i32), r: i32) {
        for (i, px) in frame.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            if (x - cx).pow(2) + (y - cy).pow(2) <= r * r {
                *px = [0; 3];
            }
        }
    }

    #[test]
    fn swapped_zone_edges_still_make_a_zone() {
        let cfg = NativePuttingConfig {
            start_zone_x_min: 0.3,
            start_zone_x_max: 0.1,
            ..NativePuttingConfig::default()
        };
        let zones = ZoneColumns::new(&cfg, 100);
        assert!(zones.contain(20.0, 0.0) && !zones.contain(95.0, 0.0));
        assert!(zones.contain(73.0, 5.0) && !zones.contain(73.0, 0.0));
    }

    #[test]
    fn rejects_elongated_streak_and_diagonal_line() {
        let (w, h) = (200usize, 100usize);
        let cfg = NativePuttingConfig::default();

        // Horizontal streak: 60x6 px (aspect 10:1 -> rejected).
        let mut h_streak = vec![0u8; w * h * 3];
        for y in 47..53 {
            for x in 40..100 {
                let i = (y * w + x) * 3;
                h_streak[i] = 230;
                h_streak[i + 1] = 220;
                h_streak[i + 2] = 40;
            }
        }
        assert!(detect_ball(&h_streak, w, h, &cfg).is_none());

        // Diagonal thin band: 40x40 bbox with low fill ratio (< 0.45 -> rejected).
        let mut diag = vec![0u8; w * h * 3];
        for k in 0..40usize {
            for dy in 0..4usize {
                for dx in 0..4usize {
                    let y = 25 + k + dy;
                    let x = 50 + k + dx;
                    if y < h && x < w {
                        let i = (y * w + x) * 3;
                        diag[i] = 230;
                        diag[i + 1] = 220;
                        diag[i + 2] = 40;
                    }
                }
            }
        }
        assert!(detect_ball(&diag, w, h, &cfg).is_none());
    }

    #[test]
    fn guards_empty_or_undersized_frames() {
        let cfg = NativePuttingConfig::default();
        assert_eq!(roi_rows(&cfg, 0), (0, 0));
        assert!(detect_ball(&[], 0, 0, &cfg).is_none());
        assert!(detect_ball(&[0u8; 10], 100, 100, &cfg).is_none());
    }
}
