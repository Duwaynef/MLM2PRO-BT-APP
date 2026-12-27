//! Pure-Rust HSV ball detection with reusable scratch buffers, radius-scaled
//! morphological opening, interior hole filling, circularity scoring, and
//! least-squares circle fitting.

use super::NativePuttingConfig;
use std::f32::consts::PI;

/// Reusable scratch buffers for zero-allocation per-frame ball detection.
#[derive(Default)]
pub(crate) struct VisionScratch {
    /// Binary mask over the ROI (`w * roi_h`). After [`detect_ball_with_scratch`]
    /// returns, this holds the morphologically opened mask (with detected ball
    /// interior holes filled) so preview rendering can display `show_mask`
    /// without recomputing HSV + morphology.
    pub(crate) mask: Vec<u8>,
    morph_tmp: Vec<u8>,
    morph_eroded: Vec<u8>,
    visited: Vec<u8>,
    stack: Vec<(u16, u16)>,
    blob_pixels: Vec<(u16, u16)>,
    local_mask: Vec<u8>,
    fill_stack: Vec<(u16, u16)>,
    boundary: Vec<(f32, f32)>,
    /// Which columns are searched.
    columns: Vec<bool>,
    /// Component pixel indices while dropping sub-min-radius components.
    comp: Vec<usize>,
    /// What came closest to a ball, if none was found.
    pub(crate) ignored: Option<IgnoredBall>,
    pub(crate) roi_y0: usize,
    pub(crate) roi_y1: usize,
}

/// Geometry and shape metrics for a single connected-component blob.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlobMetrics {
    pub area: usize,
    pub perimeter: f32,
    /// Euclidean circularity `4πA / P²` (using Vossepoel–Smeulders contour
    /// weighting on 2×2 marching squares; ~0.95–1.0 for solid circles).
    pub circularity: f32,
    /// Ratio of blob area to the area of its enclosing circle around the
    /// fitted center (`A / (π * r_enc²)`). ~0.90–1.0 for solid circles.
    pub enclosing_fill: f32,
    /// Ratio of blob area to bounding-box area (`π/4 ≈ 0.785` for a circle).
    pub bbox_fill: f32,
    /// Bounding-box aspect ratio (`bbox_w / bbox_h`).
    pub aspect: f32,
    /// Fitted center x (full-frame coordinates when offset is applied).
    pub cx: f32,
    /// Fitted center y (full-frame coordinates when offset is applied).
    pub cy: f32,
    /// Fitted radius in pixels.
    pub radius_px: f32,
    /// RMS radial residual of boundary pixels vs the fitted circle.
    pub circle_rmse: f32,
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

impl VisionScratch {
    /// Drop mask components below the detector's minimum radius after
    /// detection, so the live mask (and the offline stray metrics) only show
    /// what the detector could still call a ball. `keep` is the detected
    /// ball's centre — `(cx, cy)` in full-frame pixels and the ROI's first
    /// row: the component under it is never dropped, however small its bbox
    /// reads (see [`drop_sub_min_radius_components`]).
    pub(crate) fn drop_sub_min_radius(
        &mut self,
        w: usize,
        roi_h: usize,
        min_radius_px: f32,
        keep: Option<(f32, f32, usize)>,
    ) {
        drop_sub_min_radius_components(
            &mut self.mask,
            &mut self.visited,
            &mut self.stack,
            &mut self.comp,
            w,
            roi_h,
            min_radius_px,
            keep,
        );
    }
}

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

/// Radius-scaled morphological opening: 1 pass of 3×3 opening for small balls
/// (`min_radius_px < 16.0`), 2 passes for larger balls so larger noise specks
/// are removed without eroding small balls.
pub(crate) fn morphological_open_scaled(
    mask: &mut [u8],
    tmp: &mut [u8],
    eroded: &mut [u8],
    w: usize,
    h: usize,
    radius_px: f32,
) {
    erode_3x3(mask, tmp, eroded, w, h);
    if radius_px >= 16.0 {
        erode_3x3(eroded, tmp, mask, w, h);
        dilate_3x3(mask, tmp, eroded, w, h);
    }
    dilate_3x3(eroded, tmp, mask, w, h);
}

/// [`morphological_open_scaled`], then a 3×3 closing, for a ball's colour
/// mask. The closing fills the one-pixel notches dimples, a logo and a rim
/// mixing with the floor leave in a ball's outline (which made round balls
/// read 0.75–0.82 round on real frames), without growing a round blob or
/// bridging blobs more than a pixel apart. Not for a difference-to-background
/// mask: there a ball's own shadow is foreground too, and the closing joins
/// them.
pub(crate) fn morphological_smooth(
    mask: &mut [u8],
    tmp: &mut [u8],
    eroded: &mut [u8],
    w: usize,
    h: usize,
    radius_px: f32,
) {
    morphological_open_scaled(mask, tmp, eroded, w, h, radius_px);
    dilate_3x3(mask, tmp, eroded, w, h);
    erode_3x3(eroded, tmp, mask, w, h);
}

/// Fill interior 0-holes inside a local binary mask (`bw * bh`) using
/// border-seeded 4-connected flood fill. Returns the number of filled pixels.
/// Leaves exterior background untouched so nearby separate balls can never merge.
pub(crate) fn fill_holes_in_local_mask(
    local: &mut [u8],
    bw: usize,
    bh: usize,
    fill_stack: &mut Vec<(u16, u16)>,
) -> usize {
    if bw == 0 || bh == 0 || bw > u16::MAX as usize || bh > u16::MAX as usize {
        return 0;
    }
    fill_stack.clear();

    // Mark exterior 0-pixels reachable from the border as 2.
    for x in 0..bw {
        let top = x;
        if local[top] == 0 {
            local[top] = 2;
            fill_stack.push((x as u16, 0));
        }
        if bh > 1 {
            let bot = (bh - 1) * bw + x;
            if local[bot] == 0 {
                local[bot] = 2;
                fill_stack.push((x as u16, (bh - 1) as u16));
            }
        }
    }
    for y in 1..bh.saturating_sub(1) {
        let left = y * bw;
        if local[left] == 0 {
            local[left] = 2;
            fill_stack.push((0, y as u16));
        }
        if bw > 1 {
            let right = y * bw + bw - 1;
            if local[right] == 0 {
                local[right] = 2;
                fill_stack.push(((bw - 1) as u16, y as u16));
            }
        }
    }

    while let Some((x, y)) = fill_stack.pop() {
        let idx = y as usize * bw + x as usize;
        if x > 0 {
            let n = idx - 1;
            if local[n] == 0 {
                local[n] = 2;
                fill_stack.push((x - 1, y));
            }
        }
        if (x as usize) + 1 < bw {
            let n = idx + 1;
            if local[n] == 0 {
                local[n] = 2;
                fill_stack.push((x + 1, y));
            }
        }
        if y > 0 {
            let n = idx - bw;
            if local[n] == 0 {
                local[n] = 2;
                fill_stack.push((x, y - 1));
            }
        }
        if (y as usize) + 1 < bh {
            let n = idx + bw;
            if local[n] == 0 {
                local[n] = 2;
                fill_stack.push((x, y + 1));
            }
        }
    }

    let mut filled = 0usize;
    for px in local.iter_mut() {
        if *px == 0 {
            *px = 1;
            filled += 1;
        } else if *px == 2 {
            *px = 0;
        }
    }
    filled
}

/// A blob is round enough to be mistaken for a ball — and only then — at the
/// same gate the detector applies, so the offline harness counts the same
/// false positives the app could: a thin crescent where a neighbour ball's
/// shaded rim falls inside another ball's colour box is clutter, not a ball.
pub(crate) const MIN_BALL_CIRCULARITY: f32 = 0.58;
pub(crate) const MIN_BALL_FILL: f32 = 0.62;

pub(crate) fn is_plausible_ball(m: &BlobMetrics) -> bool {
    m.circularity >= MIN_BALL_CIRCULARITY && m.enclosing_fill >= MIN_BALL_FILL
}

/// The boundary ring's pixel centres sit inside the ball's true edge: an edge
/// pixel's centre lies on average half a pixel inside the edge it marks. That
/// half pixel is geometry and is carried back before the radius is reported.
/// Blur is not: a colour box centred on the ball keeps the mask edge near the
/// half-mixed pixels, i.e. on the true edge, so no blur term is guessed in —
/// the putt speed scales with this radius (pixels per metre), and an extra
/// 0.4 px made a 20 px ball 2% too large and every putt 2% too slow.
const EDGE_EROSION_COMP: f32 = 0.5;

/// Algebraic least-squares circle fit (Kåsa method) using `f64` accumulators.
/// Returns `Some((cx, cy, radius, rmse))` when well-conditioned.
pub(crate) fn fit_circle_kasa(points: &[(f32, f32)]) -> Option<(f32, f32, f32, f32)> {
    let n = points.len();
    if n < 6 {
        return None;
    }
    // Center coordinates first for numerical conditioning.
    let (mut mx, mut my) = (0.0f64, 0.0f64);
    for &(x, y) in points {
        mx += x as f64;
        my += y as f64;
    }
    let nf = n as f64;
    mx /= nf;
    my /= nf;

    let (mut suu, mut suv, mut svv) = (0.0f64, 0.0f64, 0.0f64);
    let (mut suz, mut svz) = (0.0f64, 0.0f64);
    for &(x, y) in points {
        let u = x as f64 - mx;
        let v = y as f64 - my;
        let z = u * u + v * v;
        suu += u * u;
        suv += u * v;
        svv += v * v;
        suz += u * z;
        svz += v * z;
    }

    let det = 2.0 * (suu * svv - suv * suv);
    if det.abs() < 1e-6 {
        return None;
    }
    let uc = (suz * svv - svz * suv) / det;
    let vc = (suu * svz - suv * suz) / det;
    let r2 = uc * uc + vc * vc + (suu + svv) / nf;
    if !r2.is_finite() || r2 <= 0.0 {
        return None;
    }
    let r = r2.sqrt();
    let cx = mx + uc;
    let cy = my + vc;
    if !(cx.is_finite() && cy.is_finite() && r.is_finite()) {
        return None;
    }

    let mut err2 = 0.0f64;
    for &(x, y) in points {
        let d = (x as f64 - cx).hypot(y as f64 - cy) - r;
        err2 += d * d;
    }
    let rmse = (err2 / nf).sqrt();
    Some((cx as f32, cy as f32, r as f32, rmse as f32))
}

/// Marching-squares discrete perimeter estimator with Vossepoel–Smeulders
/// weights (`0.948` cardinal, `1.340 / 2 = 0.670` per corner segment).
/// For digitized circles of radius >= 8, perimeter error is typically < 1%.
pub(crate) fn marching_squares_perimeter(local: &[u8], bw: usize, bh: usize) -> f32 {
    if bw == 0 || bh == 0 {
        return 0.0;
    }
    const W_STRAIGHT: f32 = 0.948;
    const W_CORNER: f32 = 0.670;
    const W_SADDLE: f32 = 1.340;

    let sample = |x: i32, y: i32| -> u8 {
        if x < 0 || y < 0 || x >= bw as i32 || y >= bh as i32 {
            0
        } else {
            u8::from(local[y as usize * bw + x as usize] != 0)
        }
    };

    let mut perim = 0.0f32;
    // Pad by 1 pixel on all sides so outer border edges are counted cleanly.
    for y in -1..(bh as i32) {
        for x in -1..(bw as i32) {
            let a = sample(x, y);
            let b = sample(x + 1, y);
            let c = sample(x, y + 1);
            let d = sample(x + 1, y + 1);
            let code = a | (b << 1) | (c << 2) | (d << 3);
            perim += match code {
                0 | 15 => 0.0,
                1 | 2 | 4 | 8 | 14 | 13 | 11 | 7 => W_CORNER,
                3 | 5 | 10 | 12 => W_STRAIGHT,
                6 | 9 => W_SADDLE,
                _ => 0.0,
            };
        }
    }
    perim
}

/// Compute exact shape metrics and a Kåsa circle fit for a single filled
/// component stored in `local` (`bw * bh`, values `0` or `1`).
/// Returned `cx`/`cy` are shifted by `(offset_x, offset_y)`.
pub(crate) fn compute_blob_metrics(
    local: &[u8],
    bw: usize,
    bh: usize,
    offset_x: f32,
    offset_y: f32,
    boundary: &mut Vec<(f32, f32)>,
) -> Option<BlobMetrics> {
    if bw == 0 || bh == 0 || local.len() < bw * bh {
        return None;
    }

    let mut area = 0usize;
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    boundary.clear();

    for y in 0..bh {
        let row = y * bw;
        for x in 0..bw {
            if local[row + x] == 0 {
                continue;
            }
            area += 1;
            sum_x += x as f64;
            sum_y += y as f64;
            let on_edge = x == 0
                || y == 0
                || x + 1 == bw
                || y + 1 == bh
                || local[row + x - 1] == 0
                || local[row + x + 1] == 0
                || local[row - bw + x] == 0
                || local[row + bw + x] == 0;
            if on_edge {
                boundary.push((x as f32, y as f32));
            }
        }
    }
    if area == 0 {
        return None;
    }

    let centroid_x = (sum_x / area as f64) as f32;
    let centroid_y = (sum_y / area as f64) as f32;
    let bbox_w = bw as f32;
    let bbox_h = bh as f32;
    let bbox_r = (bbox_w * bbox_h).sqrt() * 0.5;
    let bbox_fill = area as f32 / (bbox_w * bbox_h);
    let aspect = bbox_w / bbox_h;

    let perimeter = marching_squares_perimeter(local, bw, bh);
    let circularity = if perimeter > 1e-3 {
        (4.0 * PI * area as f32 / (perimeter * perimeter)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let (cx_local, cy_local, radius_px, circle_rmse) = match fit_circle_kasa(boundary) {
        Some((fx, fy, fr, rmse))
            if fr.is_finite()
                && fr >= 0.60 * bbox_r
                && fr <= 1.40 * bbox_r
                && rmse <= 0.25 * fr
                && (fx - centroid_x).hypot(fy - centroid_y) <= 0.5 * bbox_r =>
        {
            (fx, fy, fr + EDGE_EROSION_COMP, rmse)
        }
        _ => (centroid_x, centroid_y, bbox_r, f32::INFINITY),
    };

    // Enclosing radius around the fitted center using boundary pixels.
    let mut max_d2 = 0.0f32;
    for &(bx, by) in boundary.iter() {
        let d2 = (bx - cx_local).powi(2) + (by - cy_local).powi(2);
        if d2 > max_d2 {
            max_d2 = d2;
        }
    }
    let r_enc = max_d2.sqrt() + 0.5;
    let enclosing_fill = if r_enc > 0.5 {
        (area as f32 / (PI * r_enc * r_enc)).clamp(0.0, 1.0)
    } else {
        0.0
    };

    Some(BlobMetrics {
        area,
        perimeter,
        circularity,
        enclosing_fill,
        bbox_fill,
        aspect,
        cx: cx_local + offset_x,
        cy: cy_local + offset_y,
        radius_px,
        circle_rmse,
    })
}

/// Iterative stack-based connected-component labeling + ball selection.
/// Returns the highest-scoring valid blob whose center is in a zone, in
/// full-frame coordinates (adding `y0` to `cy`), filtering by radius, ROI area
/// fraction, bounding-box aspect ratio, fill ratio, and (for non-blurred blobs)
/// circularity + least-squares circle fit. Interior holes (e.g. specular
/// highlights) are filled locally without bridging nearby balls.
///
/// Round blobs go first, so a resting ball wins over a line on the floor.
/// If there is none, the largest blob that was turned down comes second, but
/// rather one that only has the wrong size.
#[allow(clippy::too_many_arguments)]
fn detect_ball_in_mask(
    mask: &mut [u8],
    visited: &mut [u8],
    stack: &mut Vec<(u16, u16)>,
    blob_pixels: &mut Vec<(u16, u16)>,
    local_mask: &mut Vec<u8>,
    fill_stack: &mut Vec<(u16, u16)>,
    boundary: &mut Vec<(f32, f32)>,
    w: usize,
    h: usize,
    y0: usize,
    cfg: &NativePuttingConfig,
) -> (Option<DetectedBall>, Option<IgnoredBall>) {
    const MAX_BLOB_FRAC: f32 = 0.25; // ignore blobs larger than 25% of the ROI
    const MIN_FILL_RATIO: f32 = 0.45; // circle fills pi/4 ~= 0.785; reject streaks/lines
    const MAX_BLUR_ASPECT: f32 = 8.0;
    const MIN_REPORTED_RADIUS: f32 = 4.0; // smaller blobs are noise
    const MAX_HOLE_FILL_DIM: usize = 256;
    let zones = ZoneColumns::new(cfg, w);

    if w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize {
        return (None, None);
    }

    let roi_area = (w * h) as f32;
    visited.fill(0);
    let mut best: Option<(f32, DetectedBall)> = None;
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
            blob_pixels.clear();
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
                blob_pixels.push((x, y));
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

            let mut cx = sum_x / area as f32;
            let mut cy = sum_y / area as f32 + y0 as f32;
            if !zones.contain(cx, 0.0) {
                continue;
            }
            let bw = (max_x - min_x) as usize + 1;
            let bh = (max_y - min_y) as usize + 1;
            let bbox_w = bw as f32;
            let bbox_h = bh as f32;
            let aspect = bbox_w / bbox_h;
            let blurred = aspect > 2.0;

            let mut radius = if blurred {
                bbox_h / 2.0
            } else {
                (bbox_w * bbox_h).sqrt() / 2.0
            };
            let mut fill_ratio = area as f32 / (bbox_w * bbox_h);
            let mut shape_score = area as f32;
            let mut circularity_ok = true;
            let mut filled_any = false;

            // For non-blurred blobs of reasonable size, fill interior holes
            // (specular highlights), compute circularity, and fit a circle.
            if !blurred
                && (0.55..=1.8).contains(&aspect)
                && bw <= MAX_HOLE_FILL_DIM
                && bh <= MAX_HOLE_FILL_DIM
            {
                local_mask.clear();
                local_mask.resize(bw * bh, 0);
                for &(px, py) in blob_pixels.iter() {
                    local_mask[(py - min_y) as usize * bw + (px - min_x) as usize] = 1;
                }
                if fill_holes_in_local_mask(local_mask, bw, bh, fill_stack) > 0 {
                    filled_any = true;
                }
                if let Some(m) = compute_blob_metrics(
                    local_mask,
                    bw,
                    bh,
                    min_x as f32,
                    min_y as f32 + y0 as f32,
                    boundary,
                ) {
                    area = m.area;
                    cx = m.cx;
                    cy = m.cy;
                    radius = m.radius_px;
                    fill_ratio = m.bbox_fill;
                    if !zones.contain(cx, 0.0) {
                        continue;
                    }
                    circularity_ok = is_plausible_ball(&m);
                    shape_score =
                        m.area as f32 * m.circularity.max(0.1) * m.enclosing_fill.max(0.1);
                }
            }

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
                || !circularity_ok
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

            let candidate = DetectedBall {
                cx,
                cy,
                radius_px: radius,
                area,
                blurred,
            };
            if best.is_none_or(|(best_score, b)| (!blurred, shape_score) > (!b.blurred, best_score))
            {
                // Write the filled interior holes back into `mask` so
                // `show_mask` displays a clean solid circle.
                if filled_any {
                    for ly in 0..bh {
                        let dst_row = (min_y as usize + ly) * w + min_x as usize;
                        let src_row = ly * bw;
                        for lx in 0..bw {
                            if local_mask[src_row + lx] == 1 {
                                mask[dst_row + lx] = 1;
                                // Part of this blob now: the scan must not
                                // start a phantom blob from a filled hole.
                                visited[dst_row + lx] = 1;
                            }
                        }
                    }
                }
                best = Some((shape_score, candidate));
            }
        }
    }

    let best = best.map(|(_, ball)| ball);
    let ignored = ignored.filter(|_| best.is_none()).map(|(_, blob)| blob);
    (best, ignored)
}

/// Build the live detector's binary mask over the configured ROI and zone
/// columns (with `max_radius_px + 2` column margin), HSV-thresholded and
/// morphologically smoothed with [`morphological_smooth`].
///
/// Reused by calibration's background-cleaning step so it evaluates the exact
/// same post-morphology mask that causes stray specks to flicker on screen.
pub(crate) fn build_detection_mask_with_scratch(
    rgb: &[u8],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
    scratch: &mut VisionScratch,
) -> Option<(usize, usize)> {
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

    morphological_smooth(
        &mut scratch.mask,
        &mut scratch.morph_tmp,
        &mut scratch.morph_eroded,
        w,
        roi_h,
        cfg.min_radius_px,
    );
    Some((y0, y1))
}

/// Stray-mask-pixel counts for one frame's post-morphology detector mask.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StrayMaskStats {
    /// Foreground mask pixels outside the excluded ball disc (`1.3 * radius`).
    pub pixels: usize,
    /// 4-connected foreground components of stray pixels.
    pub blobs: usize,
}

/// Count stray pixels and stray connected components in `mask` (as left in
/// [`VisionScratch::mask`]), excluding pixels within `1.3 * radius` of
/// `(cx, cy)` when `ball` is `Some`.
///
/// The live preview shows `scratch.mask` directly, so any surviving pixel
/// outside the ball disc appears as background flicker.
pub(crate) fn count_stray_mask_stats(
    mask: &[u8],
    w: usize,
    roi_y0: usize,
    roi_y1: usize,
    ball: Option<(f32, f32, f32)>,
) -> StrayMaskStats {
    let roi_h = roi_y1.saturating_sub(roi_y0);
    if w == 0 || roi_h == 0 || mask.len() < w * roi_h {
        return StrayMaskStats::default();
    }
    let excl = ball.map(|(cx, cy, r)| (cx, cy, (1.3 * r.max(0.0)).powi(2)));
    let in_excl = |x: usize, y_full: usize| -> bool {
        excl.is_some_and(|(cx, cy, r2)| {
            let dx = x as f32 - cx;
            let dy = y_full as f32 - cy;
            dx * dx + dy * dy <= r2
        })
    };

    let mut visited = vec![0u8; w * roi_h];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut stats = StrayMaskStats::default();

    for sy in 0..roi_h {
        for sx in 0..w {
            let start = sy * w + sx;
            if mask[start] == 0 || visited[start] != 0 {
                continue;
            }
            if in_excl(sx, roi_y0 + sy) {
                visited[start] = 1;
                continue;
            }
            stats.blobs += 1;
            visited[start] = 1;
            stack.push((sx, sy));
            while let Some((x, y)) = stack.pop() {
                stats.pixels += 1;
                if x > 0 {
                    let n = y * w + (x - 1);
                    if mask[n] != 0 && visited[n] == 0 && !in_excl(x - 1, roi_y0 + y) {
                        visited[n] = 1;
                        stack.push((x - 1, y));
                    }
                }
                if x + 1 < w {
                    let n = y * w + (x + 1);
                    if mask[n] != 0 && visited[n] == 0 && !in_excl(x + 1, roi_y0 + y) {
                        visited[n] = 1;
                        stack.push((x + 1, y));
                    }
                }
                if y > 0 {
                    let n = (y - 1) * w + x;
                    if mask[n] != 0 && visited[n] == 0 && !in_excl(x, roi_y0 + y - 1) {
                        visited[n] = 1;
                        stack.push((x, y - 1));
                    }
                }
                if y + 1 < roi_h {
                    let n = (y + 1) * w + x;
                    if mask[n] != 0 && visited[n] == 0 && !in_excl(x, roi_y0 + y + 1) {
                        visited[n] = 1;
                        stack.push((x, y + 1));
                    }
                }
            }
        }
    }
    stats
}

/// Zero every connected component whose bounding-box radius is below
/// `min_radius_px` -- the size gate [`detect_ball_in_mask`] applies -- so the
/// mask only keeps components the detector could still call a ball. The bbox
/// radius mirrors the detector's non-blurred estimate (`sqrt(bw*bh)/2`).
///
/// The component under `keep` — the detected ball's centre, `(cx, cy)` in
/// full-frame pixels with the ROI's first row — is never dropped, however
/// small its bbox reads: the detector gated on that blob's *fitted* radius
/// (the circle fit plus the half-pixel edge correction, which can read above
/// the bbox radius), so erasing its component would hide a ball the live view
/// is still tracking.
const KEEP_SEARCH_HALF: i32 = 6;

#[allow(clippy::too_many_arguments)]
fn drop_sub_min_radius_components(
    mask: &mut [u8],
    visited: &mut Vec<u8>,
    stack: &mut Vec<(u16, u16)>,
    comp: &mut Vec<usize>,
    w: usize,
    h: usize,
    min_radius_px: f32,
    keep: Option<(f32, f32, usize)>,
) {
    if min_radius_px <= 0.0 || w == 0 || h == 0 || mask.len() < w * h {
        return;
    }
    // The mask pixel nearest the detected ball's centre: the flood that
    // starts there is the component that must survive.
    let mut keep_idx: Option<usize> = None;
    if let Some((cx, cy, y0)) = keep {
        let icx = cx.round() as i32;
        let icy = cy.round() as i32 - y0 as i32;
        let mut best_d2 = i32::MAX;
        for dy in -KEEP_SEARCH_HALF..=KEEP_SEARCH_HALF {
            for dx in -KEEP_SEARCH_HALF..=KEEP_SEARCH_HALF {
                let (x, y) = (icx + dx, icy + dy);
                if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                    continue;
                }
                let idx = y as usize * w + x as usize;
                if mask[idx] != 1 {
                    continue;
                }
                let d2 = dx * dx + dy * dy;
                if d2 < best_d2 {
                    best_d2 = d2;
                    keep_idx = Some(idx);
                }
            }
        }
    }
    let len = w * h;
    visited.resize(len, 0);
    visited[..len].fill(0);
    for start in 0..len {
        if mask[start] != 1 || visited[start] != 0 {
            continue;
        }
        let (sx, sy) = (start % w, start / w);
        visited[start] = 1;
        stack.clear();
        stack.push((sx as u16, sy as u16));
        comp.clear();
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (sx, sx, sy, sy);
        let mut keeps_ball = false;
        while let Some((x, y)) = stack.pop() {
            let idx = y as usize * w + x as usize;
            comp.push(idx);
            if Some(idx) == keep_idx {
                keeps_ball = true;
            }
            let (x, y) = (x as usize, y as usize);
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
            for (nx, ny) in [
                (x as i32 - 1, y as i32),
                (x as i32 + 1, y as i32),
                (x as i32, y as i32 - 1),
                (x as i32, y as i32 + 1),
            ] {
                if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
                    continue;
                }
                let n = ny as usize * w + nx as usize;
                if mask[n] == 1 && visited[n] == 0 {
                    visited[n] = 1;
                    stack.push((nx as u16, ny as u16));
                }
            }
        }
        let bw = (max_x - min_x + 1) as f32;
        let bh = (max_y - min_y + 1) as f32;
        if !keeps_ball && (bw * bh).sqrt() / 2.0 < min_radius_px {
            for idx in comp.iter() {
                mask[*idx] = 0;
            }
        }
    }
}

/// Detect the ball on a full RGB24 frame using reusable scratch buffers.
/// Leaves the morphologically opened ROI mask (with detected-ball interior
/// holes filled) in `scratch.mask` for `show_mask`.
pub(crate) fn detect_ball_with_scratch(
    rgb: &[u8],
    w: usize,
    h: usize,
    cfg: &NativePuttingConfig,
    scratch: &mut VisionScratch,
) -> Option<DetectedBall> {
    scratch.ignored = None;
    let (y0, y1) = build_detection_mask_with_scratch(rgb, w, h, cfg, scratch)?;
    let roi_h = y1 - y0;
    scratch.visited.resize(w * roi_h, 0);

    let (ball, ignored) = detect_ball_in_mask(
        &mut scratch.mask,
        &mut scratch.visited,
        &mut scratch.stack,
        &mut scratch.blob_pixels,
        &mut scratch.local_mask,
        &mut scratch.fill_stack,
        &mut scratch.boundary,
        w,
        roi_h,
        y0,
        cfg,
    );
    scratch.ignored = ignored;
    // Mirror the detector's size gate in the mask AFTER detection: a component
    // the detector would call "too small" can never become the ball, yet it
    // does flicker in the live mask (carpet speckle that survives opening).
    // Dropping them keeps the live view clean without touching the colour
    // range; the ignored-blob feedback above already saw the full mask. The
    // detected ball's own component is kept whatever its bbox reads: the
    // detector gated on its fitted radius, and a mask without the tracked
    // ball would contradict the ring drawn over it.
    scratch.drop_sub_min_radius(
        w,
        roi_h,
        cfg.min_radius_px,
        ball.as_ref().map(|b| (b.cx, b.cy, y0)),
    );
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

    /// The post-detection size-gate drop mirrors the detector's gate, but the
    /// detector gates on the blob's *fitted* radius (the circle fit plus the
    /// half-pixel edge correction) while the drop reads the component's bbox
    /// radius — and a small disc's fit reads above its bbox (a 6.8 px disc:
    /// bbox radius 6.5, fit 6.84). A ball the detector kept must survive the
    /// drop however its bbox reads, or the live mask would erase the very ball
    /// it draws a ring around. A speck below the gate with no fit above it is
    /// still dropped.
    #[test]
    fn the_size_gate_drop_keeps_the_detected_ball_and_drops_small_specks() {
        let (w, h) = (220usize, 220usize);
        let mut frame = vec![0u8; w * h * 3];
        // A 6.8 px disc at (110, 110) on black, and a 4x4 speck of the same
        // colour far from it.
        for (i, px) in frame.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            if (x - 110.0).hypot(y - 110.0) <= 6.8 {
                *px = [230, 220, 40];
            }
        }
        for dy in 0..4i32 {
            for dx in 0..4i32 {
                let i = ((170 + dy) as usize * w + (40 + dx) as usize) * 3;
                frame[i..i + 3].copy_from_slice(&[230, 220, 40]);
            }
        }
        let cfg = NativePuttingConfig {
            // Between the ball's bbox radius (6.5) and its fitted radius
            // (6.84): the detector keeps it, the bbox reading does not.
            min_radius_px: 6.7,
            max_radius_px: 40.0,
            ..NativePuttingConfig::default()
        };
        let mut scratch = VisionScratch::default();
        let det = detect_ball_with_scratch(&frame, w, h, &cfg, &mut scratch)
            .expect("ball detected: its fitted radius is above the gate");
        assert!(det.radius_px >= 6.7, "fit {}", det.radius_px);
        // The ball's own component survives: the mask still covers its centre.
        let icx = det.cx.round() as usize;
        let icy = det.cy.round() as usize - scratch.roi_y0;
        assert_eq!(
            scratch.mask[icy * w + icx],
            1,
            "the detected ball's component was dropped"
        );
        // The speck, below the gate with no fit above it, is gone (the mask is
        // ROI-local: its rows start at `roi_y0`).
        let speck_y = 171usize as i32 - scratch.roi_y0 as i32;
        assert!(
            (speck_y as usize) < scratch.roi_y1 - scratch.roi_y0,
            "speck row outside the ROI"
        );
        assert_eq!(
            scratch.mask[speck_y as usize * w + 41],
            0,
            "the small speck survived the drop"
        );
    }
}
