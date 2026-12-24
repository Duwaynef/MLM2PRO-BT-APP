//! Guided calibration: two marks in the camera picture and the real distance
//! between them give the pixels-per-meter scale without knowing the ball.
//! The maths and the state live here so the window (clicks and overlays) and
//! the settings panel (controls) stay thin, and the guards are testable.
//!
//! All pixel coordinates are in the tracking picture — the same space the
//! trail, the detected ball and the speed computation use (the full frame
//! scaled to [`TRACKING_HEIGHT`]; the window's overlay mapping inverts this
//! for clicks). The pipeline has no rotation and no crop, so the display
//! mapping is a contain-fit plus the analysis downscale; if either is ever
//! added, [`display_to_tracking`] must grow the matching inverse.

use super::state_machine::GOLF_BALL_DIAMETER_M;

/// Marks closer than this (tracking pixels) are not a calibration: the
/// ratio would amplify every click error.
pub const MIN_MARK_PX: f32 = 20.0;

/// The units the entered distance can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalibUnit {
    /// Centimetres — the default.
    #[default]
    Cm,
    /// Inches.
    Inch,
}

impl CalibUnit {
    pub fn label(self) -> &'static str {
        match self {
            CalibUnit::Cm => "cm",
            CalibUnit::Inch => "in",
        }
    }

    /// The entered value in metres.
    pub fn to_metres(self, value: f32) -> f32 {
        match self {
            CalibUnit::Cm => value / 100.0,
            CalibUnit::Inch => value * 0.0254,
        }
    }
}

/// Pixels-per-meter from two marks `mark_px` apart in the picture that are
/// `distance_m` apart in reality. Rejects marks that are too close, a
/// distance that is not positive, and any non-finite input or result.
pub fn pixels_per_meter_from_marks(mark_px: f32, distance_m: f32) -> Option<f32> {
    scale_from(mark_px, distance_m)
}

/// The auto calibration's value from a detected ball radius — the same rule
/// the tracker applies (`radius * 2 / golf ball diameter`).
pub fn auto_pixels_per_meter(ball_radius_px: f32) -> Option<f32> {
    if !ball_radius_px.is_finite() || ball_radius_px <= 0.0 {
        return None;
    }
    let ppm = ball_radius_px * 2.0 / GOLF_BALL_DIAMETER_M;
    (ppm.is_finite() && ppm > 0.0).then_some(ppm)
}

fn scale_from(known_px: f32, distance_m: f32) -> Option<f32> {
    if !known_px.is_finite() || known_px < MIN_MARK_PX {
        return None;
    }
    if !distance_m.is_finite() || distance_m <= 0.0 {
        return None;
    }
    let ppm = known_px / distance_m;
    (ppm.is_finite() && ppm > 0.0).then_some(ppm)
}

/// Where a click in the displayed picture lands in the tracking (analysis)
/// pixel space — the inverse of the window's contain-fit + centring overlay
/// mapping, followed by the analysis downscale. `click` and the returned
/// point are relative to their own rects' origins; `rect` is the allocated
/// preview area, `img` the frame size, `tracking` the analysis picture size.
/// A click in the letterbox clamps to the picture edge; a degenerate rect or
/// picture answers `None`.
pub fn display_to_tracking(
    click: (f32, f32),
    rect: (f32, f32),
    img: (f32, f32),
    tracking: (f32, f32),
) -> Option<(f32, f32)> {
    let (rw, rh) = rect;
    let (iw, ih) = img;
    let (tw, th) = tracking;
    if !(rw.is_finite() && rh.is_finite() && iw.is_finite() && ih.is_finite())
        || rw <= 0.0
        || rh <= 0.0
        || iw <= 0.0
        || ih <= 0.0
        || tw <= 0.0
        || th <= 0.0
    {
        return None;
    }
    // The contain-fit the window draws: the picture scaled to fit, centred.
    let scale = (rw / iw).min(rh / ih);
    let x0 = ((rw - iw * scale) / 2.0).max(0.0);
    let y0 = ((rh - ih * scale) / 2.0).max(0.0);
    // Click relative to the picture, clamped into it, then into tracking.
    let px = (click.0 - x0) / scale;
    let py = (click.1 - y0) / scale;
    let px = px.clamp(0.0, iw);
    let py = py.clamp(0.0, ih);
    Some((px * tw / iw, py * th / ih))
}

/// Where the calibration flow is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalibMode {
    /// Not calibrating.
    #[default]
    Off,
    /// Waiting for the first mark.
    PickA,
    /// Waiting for the second mark.
    PickB,
    /// Both marks are set: enter the real distance and apply.
    Enter,
}

/// The guided-calibration state, owned by the putting window and driven from
/// the settings panel.
#[derive(Debug, Clone)]
pub struct CalibState {
    pub mode: CalibMode,
    /// Mark A, tracking pixels.
    pub mark_a: Option<(f32, f32)>,
    /// Mark B, tracking pixels.
    pub mark_b: Option<(f32, f32)>,
    /// The entered real distance, in [`CalibUnit::label`] units.
    pub distance: f32,
    pub unit: CalibUnit,
    /// The picture size the marks were made in; marks do not survive a
    /// picture-size change.
    tracking_size: (f32, f32),
}

impl Default for CalibState {
    fn default() -> Self {
        Self::new()
    }
}

impl CalibState {
    pub fn new() -> Self {
        Self {
            mode: CalibMode::Off,
            mark_a: None,
            mark_b: None,
            distance: 30.0,
            unit: CalibUnit::Cm,
            tracking_size: (0.0, 0.0),
        }
    }

    /// Start over: no marks, no mode. The entered distance and unit stay.
    pub fn reset(&mut self) {
        self.mode = CalibMode::Off;
        self.mark_a = None;
        self.mark_b = None;
    }

    /// Begin a calibration: the first click is mark A.
    pub fn begin(&mut self) {
        self.reset();
        self.mode = CalibMode::PickA;
    }

    /// A click landed at `pt` (tracking pixels) in a picture of `size`.
    /// Marks made in a different picture size are dropped first.
    pub fn add_mark(&mut self, pt: (f32, f32), size: (f32, f32)) {
        if !pt.0.is_finite() || !pt.1.is_finite() {
            return;
        }
        if self.tracking_size != size {
            self.mark_a = None;
            self.mark_b = None;
            self.tracking_size = size;
            // The marks are gone, so the next click is a first mark again.
            // Without this the mode stays where it was: from PickB the next
            // click stores a second mark with no first, and from Enter every
            // click is swallowed — pixels_per_meter() stays None until the
            // user restarts calibration. Off stays Off: no calibration is
            // running to restart.
            if matches!(self.mode, CalibMode::PickB | CalibMode::Enter) {
                self.mode = CalibMode::PickA;
            }
        }
        match self.mode {
            CalibMode::PickA => {
                self.mark_a = Some(pt);
                self.mode = CalibMode::PickB;
            }
            CalibMode::PickB => {
                self.mark_b = Some(pt);
                self.mode = CalibMode::Enter;
            }
            CalibMode::Off | CalibMode::Enter => {}
        }
    }

    /// The distance between the marks, in tracking pixels.
    pub fn mark_distance_px(&self) -> Option<f32> {
        let (a, b) = (self.mark_a?, self.mark_b?);
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let d = dx.hypot(dy);
        d.is_finite().then_some(d)
    }

    /// The entered distance in metres.
    pub fn distance_metres(&self) -> f32 {
        self.unit.to_metres(self.distance)
    }

    /// The pixels-per-meter the marks give, with every guard applied.
    pub fn pixels_per_meter(&self) -> Option<f32> {
        pixels_per_meter_from_marks(self.mark_distance_px()?, self.distance_metres())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_give_the_scale_and_the_guards_hold() {
        // 300 px for 30 cm: 1000 px/m (f32-exact to within a rounding).
        let ppm = pixels_per_meter_from_marks(300.0, 0.30).expect("300 px / 30 cm");
        assert!((ppm - 1000.0).abs() < 0.01);
        // Marks too close.
        assert_eq!(pixels_per_meter_from_marks(19.9, 0.30), None);
        let edge = pixels_per_meter_from_marks(MIN_MARK_PX, 0.30).expect("exactly at the bound");
        assert!((edge - 20.0 / 0.30).abs() < 1e-3);
        // Zero or negative distance.
        assert_eq!(pixels_per_meter_from_marks(300.0, 0.0), None);
        assert_eq!(pixels_per_meter_from_marks(300.0, -0.3), None);
        // Non-finite anywhere.
        assert_eq!(pixels_per_meter_from_marks(f32::NAN, 0.3), None);
        assert_eq!(pixels_per_meter_from_marks(300.0, f32::INFINITY), None);
        assert_eq!(pixels_per_meter_from_marks(f32::INFINITY, 0.3), None);
    }

    #[test]
    fn auto_value_follows_the_ball_radius() {
        // Same rule as the tracker: diameter / regulation ball diameter.
        let auto = auto_pixels_per_meter(10.0).expect("a radius");
        assert!((auto - 20.0 / GOLF_BALL_DIAMETER_M).abs() < 1e-3);
        assert_eq!(auto_pixels_per_meter(0.0), None);
        assert_eq!(auto_pixels_per_meter(-1.0), None);
        assert_eq!(auto_pixels_per_meter(f32::NAN), None);
    }

    #[test]
    fn clicks_map_back_to_the_tracking_picture() {
        // A 1280x720 frame shown in a 640x360 rect: scale 0.5, no letterbox.
        let centre = display_to_tracking(
            (320.0, 180.0),
            (640.0, 360.0),
            (1280.0, 720.0),
            (640.0, 360.0),
        );
        assert_eq!(centre, Some((320.0, 180.0)));
        let corner =
            display_to_tracking((0.0, 0.0), (640.0, 360.0), (1280.0, 720.0), (640.0, 360.0));
        assert_eq!(corner, Some((0.0, 0.0)));
        // Letterbox: a 640x360 rect showing a 1280x480 frame (wider) — the
        // picture is height-fit, letterboxed left/right; a click in the
        // letterbox clamps to the picture edge.
        let wide = display_to_tracking(
            (10.0, 180.0),
            (640.0, 360.0),
            (1280.0, 480.0),
            (960.0, 360.0),
        );
        assert!(wide.is_some_and(|(x, y)| x >= 0.0 && y >= 0.0));
        // Degenerate inputs answer None.
        assert!(
            display_to_tracking((0.0, 0.0), (0.0, 360.0), (1280.0, 720.0), (640.0, 360.0))
                .is_none()
        );
        assert!(
            display_to_tracking((0.0, 0.0), (640.0, 360.0), (0.0, 720.0), (640.0, 360.0)).is_none()
        );
        assert!(
            display_to_tracking((0.0, 0.0), (640.0, 360.0), (1280.0, 720.0), (0.0, 360.0))
                .is_none()
        );
    }

    #[test]
    fn the_flow_walks_pick_a_pick_b_enter_and_drops_stale_marks() {
        let mut calib = CalibState::new();
        assert_eq!(calib.mode, CalibMode::Off);
        assert_eq!(calib.distance, 30.0);
        assert_eq!(calib.unit, CalibUnit::Cm);

        calib.begin();
        assert_eq!(calib.mode, CalibMode::PickA);
        calib.add_mark((100.0, 100.0), (640.0, 360.0));
        assert_eq!(calib.mode, CalibMode::PickB);
        assert_eq!(calib.mark_a, Some((100.0, 100.0)));
        calib.add_mark((400.0, 100.0), (640.0, 360.0));
        assert_eq!(calib.mode, CalibMode::Enter);
        assert_eq!(calib.mark_distance_px(), Some(300.0));
        // 30 cm default: 300 px / 0.30 m.
        let ppm = calib.pixels_per_meter().expect("300 px / 30 cm");
        assert!((ppm - 1000.0).abs() < 0.01);

        // A different picture size drops the marks: the click that lands
        // there is the first mark of the new picture — not a swallowed one,
        // and not a second mark without a first (C4-8).
        calib.add_mark((0.0, 0.0), (960.0, 360.0));
        assert_eq!(calib.mark_a, Some((0.0, 0.0)));
        assert_eq!(calib.mark_b, None);
        assert_eq!(calib.mode, CalibMode::PickB);

        // Non-finite clicks are ignored.
        calib.begin();
        calib.add_mark((f32::NAN, 0.0), (640.0, 360.0));
        assert_eq!(calib.mode, CalibMode::PickA);

        // Reset keeps the entered distance and unit.
        calib.unit = CalibUnit::Inch;
        calib.distance = 12.0;
        calib.reset();
        assert_eq!(calib.mode, CalibMode::Off);
        assert_eq!(calib.unit, CalibUnit::Inch);
        assert_eq!(calib.distance, 12.0);
    }

    /// C4-8: a picture-size change between the two marks drops them; the mode
    /// must go back to picking the first mark, or the flow stays stuck — from
    /// PickB the next click stores a second mark with no first, and from
    /// Enter every click is swallowed — so pixels_per_meter() stays None
    /// until the user restarts calibration.
    #[test]
    fn a_size_change_between_the_marks_starts_the_picking_again() {
        // The stuck state: mark A in the old picture, the size changes, and
        // the click that would be mark B…
        let mut calib = CalibState::new();
        calib.begin();
        calib.add_mark((100.0, 100.0), (640.0, 360.0));
        assert_eq!(calib.mode, CalibMode::PickB);
        calib.add_mark((400.0, 100.0), (960.0, 360.0));
        // …becomes the first mark of the new picture, not a second one.
        assert_eq!(calib.mark_a, Some((400.0, 100.0)));
        assert_eq!(calib.mark_b, None);
        assert_eq!(calib.mode, CalibMode::PickB);
        // The flow completes and gives a scale again.
        calib.add_mark((400.0, 400.0), (960.0, 360.0));
        assert_eq!(calib.mode, CalibMode::Enter);
        assert_eq!(calib.mark_distance_px(), Some(300.0));
        let ppm = calib.pixels_per_meter().expect("the marks give a scale");
        assert!((ppm - 1000.0).abs() < 0.01);

        // From Enter (both marks in the old picture): the size change drops
        // them and the next click is a first mark again, not a swallowed one.
        let mut calib = CalibState::new();
        calib.begin();
        calib.add_mark((100.0, 100.0), (640.0, 360.0));
        calib.add_mark((400.0, 100.0), (640.0, 360.0));
        assert_eq!(calib.mode, CalibMode::Enter);
        calib.add_mark((0.0, 0.0), (960.0, 360.0));
        assert_eq!(calib.mark_a, Some((0.0, 0.0)));
        assert_eq!(calib.mark_b, None);
        assert_eq!(calib.mode, CalibMode::PickB);
    }

    #[test]
    fn units_convert() {
        assert_eq!(CalibUnit::Cm.to_metres(30.0), 0.30);
        assert!((CalibUnit::Inch.to_metres(12.0) - 0.3048).abs() < 1e-6);
        assert_eq!(CalibUnit::default(), CalibUnit::Cm);
    }
}
