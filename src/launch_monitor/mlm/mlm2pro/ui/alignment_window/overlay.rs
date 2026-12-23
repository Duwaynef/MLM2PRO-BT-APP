//! Alignment video overlay painting: RS/GS dashed hitting-area rings, vertical
//! centre lines, the Ball Placement legend bar (Impact Vision), and the circular
//! Ball/Club Data toggles (Shot Vision).

use crate::launch_monitor::mlm2pro::alignment::{
    dash_intervals, gs_box_segments, gs_center_line_x, gs_narrow_segments, rs_box_segments,
    rs_center_line_x, BallPositionSample, BoxUIState, SensorSegment, CENTER_LINE_COLOR,
    GS_BOX_COLOR, GS_BOX_COLOR_NARROW, GS_BOX_DASH_OFF, GS_BOX_DASH_ON, GS_BOX_DASH_PHASE,
    GS_BOX_STROKE_DP, GS_CENTER_LINE_ALPHA, GS_CENTER_STROKE_DP, GS_SENSOR_H, GS_SENSOR_W,
    LEGEND_BALL_DATA, LEGEND_BALL_DOT, LEGEND_BAR_BG, LEGEND_CLUB_DATA, LEGEND_CLUB_DOT,
    RS_BOX_COLOR_BALL, RS_BOX_COLOR_CLUB, RS_BOX_DASH_OFF, RS_BOX_DASH_ON, RS_BOX_DASH_PHASE,
    RS_BOX_STROKE_DP, RS_CENTER_STROKE_DP, RS_SENSOR_H, RS_SENSOR_W,
};
use eframe::egui;

/// Legend bar height in points.
const LEGEND_BAR_H: f32 = 30.0;

/// Overlay inputs for one camera tile.
pub(crate) struct TileOverlay<'a> {
    /// The latest `9053` sample (rings + centre lines derive from it).
    pub sample: &'a BallPositionSample,
    /// Ball/Club Data ring selection.
    pub box_state: BoxUIState,
    /// Which sensor space this tile maps (`CAMERA_RS` 1536×1440 /
    /// `CAMERA_GS` 480×640).
    pub camera: u8,
    /// Draw the vertical centre line.
    pub center_line: bool,
    /// Ball Placement mode: draw the hitting-area rings, plus the legend bar
    /// (GS) or the Ball/Club Data toggles (RS).
    pub ball_placement: bool,
}

/// Stroke and dash pattern parameters for [`dashed_sensor_segment`].
#[derive(Clone, Copy, Debug)]
struct DashStyle {
    on: f32,
    off: f32,
    phase: f32,
    width: f32,
    color: egui::Color32,
}

pub(super) fn rgb(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

pub(super) fn rgba(c: [u8; 3], a: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], a)
}

/// Sensor -> view mapping: linear scale from sensor coordinates (RS 1536×1440
/// or GS 480×640) onto the video rect.
fn sensor_to_view(img: egui::Rect, sensor_size: (i32, i32), sensor: (i32, i32)) -> egui::Pos2 {
    egui::pos2(
        img.min.x + sensor.0 as f32 / sensor_size.0 as f32 * img.width(),
        img.min.y + sensor.1 as f32 / sensor_size.1 as f32 * img.height(),
    )
}

/// One dashed sensor-space segment using [`dash_intervals`] with stroke width
/// in egui points.
fn dashed_sensor_segment(
    painter: &egui::Painter,
    img: egui::Rect,
    sensor_size: (i32, i32),
    seg: SensorSegment,
    style: DashStyle,
) {
    let a = sensor_to_view(img, sensor_size, seg.0);
    let b = sensor_to_view(img, sensor_size, seg.1);
    let delta = b - a;
    let len = delta.length();
    if !len.is_finite() || len <= 0.0 {
        return;
    }
    let dir = delta / len;
    let stroke = egui::Stroke::new(style.width, style.color);
    for (t0, t1) in dash_intervals(len, style.on, style.off, style.phase) {
        painter.line_segment([a + dir * t0, a + dir * t1], stroke);
    }
}

/// Full-height vertical centre line at a sensor x coordinate.
fn centre_line(
    painter: &egui::Painter,
    img: egui::Rect,
    sensor_size: (i32, i32),
    sensor_x: i32,
    width: f32,
    color: egui::Color32,
) {
    let a = sensor_to_view(img, sensor_size, (sensor_x, 0));
    let b = sensor_to_view(img, sensor_size, (sensor_x, sensor_size.1));
    painter.line_segment([a, b], egui::Stroke::new(width, color));
}

/// RS overlay: hitting-area dashed ring per `BoxUIState` (Ball: `rx/ry` in
/// `#FFFF00`, Club: `narrowrx/ry` in `#FF6C21`, dash `{10,10}` phase 1.5, 3pt
/// stroke) plus opaque white 2pt centre line at `(rx4+rx3)/2`.
pub(super) fn paint_rs_overlay(painter: &egui::Painter, img: egui::Rect, ov: &TileOverlay<'_>) {
    let s = ov.sample;
    let sw = (RS_SENSOR_W, RS_SENSOR_H);
    if !s.rs_present {
        return;
    }
    if ov.ball_placement {
        if let Some(segs) = rs_box_segments(s, ov.box_state) {
            let color = match ov.box_state {
                BoxUIState::BallAreaActive => rgb(RS_BOX_COLOR_BALL),
                BoxUIState::ClubAreaActive => rgb(RS_BOX_COLOR_CLUB),
            };
            let style = DashStyle {
                on: RS_BOX_DASH_ON,
                off: RS_BOX_DASH_OFF,
                phase: RS_BOX_DASH_PHASE,
                width: RS_BOX_STROKE_DP,
                color,
            };
            for seg in segs {
                dashed_sensor_segment(painter, img, sw, seg, style);
            }
        }
    }
    if ov.center_line {
        centre_line(
            painter,
            img,
            sw,
            rs_center_line_x(s),
            RS_CENTER_STROKE_DP,
            rgb(CENTER_LINE_COLOR),
        );
    }
}

/// GS overlay: outer ring (`#FCD34D`, dash `{15,15}` phase 0, 2pt) and narrow
/// ring (`#FF6C21`, same dash) drawn together, plus the white 3pt centre line
/// at `(gsrx1+gsrx2)/2`.
pub(crate) fn paint_gs_overlay(painter: &egui::Painter, img: egui::Rect, ov: &TileOverlay<'_>) {
    let s = ov.sample;
    let sw = (GS_SENSOR_W, GS_SENSOR_H);
    if ov.ball_placement {
        if let Some(segs) = gs_box_segments(s) {
            let style = DashStyle {
                on: GS_BOX_DASH_ON,
                off: GS_BOX_DASH_OFF,
                phase: GS_BOX_DASH_PHASE,
                width: GS_BOX_STROKE_DP,
                color: rgb(GS_BOX_COLOR),
            };
            for seg in segs {
                dashed_sensor_segment(painter, img, sw, seg, style);
            }
        }
        if let Some(segs) = gs_narrow_segments(s) {
            let style = DashStyle {
                on: GS_BOX_DASH_ON,
                off: GS_BOX_DASH_OFF,
                phase: GS_BOX_DASH_PHASE,
                width: GS_BOX_STROKE_DP,
                color: rgb(GS_BOX_COLOR_NARROW),
            };
            for seg in segs {
                dashed_sensor_segment(painter, img, sw, seg, style);
            }
        }
    }
    if let Some(cx) = gs_center_line_x(s).filter(|_| ov.center_line) {
        centre_line(
            painter,
            img,
            sw,
            cx,
            GS_CENTER_STROKE_DP,
            rgba(CENTER_LINE_COLOR, GS_CENTER_LINE_ALPHA),
        );
    }
}

/// Ball Placement GS legend bar over the video top: translucent `#40000000` band
/// with centered "Ball Data" / "Club Data" colour indicators.
pub(super) fn paint_legend_bar(ui: &egui::Ui, video: egui::Rect) {
    let bar = egui::Rect::from_min_max(
        video.min,
        egui::pos2(video.max.x, video.min.y + LEGEND_BAR_H),
    );
    ui.painter().rect_filled(
        bar,
        0.0,
        egui::Color32::from_rgba_unmultiplied(
            LEGEND_BAR_BG[0],
            LEGEND_BAR_BG[1],
            LEGEND_BAR_BG[2],
            LEGEND_BAR_BG[3],
        ),
    );
    let font = egui::FontId::proportional(13.0);
    let white = egui::Color32::WHITE;
    let (galley_ball, galley_club) = ui.ctx().fonts(|fonts| {
        (
            fonts.layout_no_wrap(LEGEND_BALL_DATA.to_string(), font.clone(), white),
            fonts.layout_no_wrap(LEGEND_CLUB_DATA.to_string(), font.clone(), white),
        )
    });
    let dot_d = 12.0;
    let gap = 24.0;
    let total = dot_d + 4.0 + galley_ball.size().x + gap + dot_d + 4.0 + galley_club.size().x;
    let mut x = bar.center().x - total / 2.0;
    let cy = bar.center().y;
    for (galley, dot) in [
        (galley_ball, LEGEND_BALL_DOT),
        (galley_club, LEGEND_CLUB_DOT),
    ] {
        let text_w = galley.size().x;
        ui.painter()
            .circle_filled(egui::pos2(x + dot_d / 2.0, cy), dot_d / 2.0, rgb(dot));
        ui.painter().galley(
            egui::pos2(x + dot_d + 4.0, cy - galley.size().y / 2.0),
            galley,
            white,
        );
        x += dot_d + 4.0 + text_w + gap;
    }
}

/// Ball Placement RS Ball/Club Data toggles: two circular toggle buttons over the
/// video's bottom-right corner (club above ball), active `#C8102E`, inactive
/// `#404040`.
pub(super) fn paint_data_toggles(
    ui: &egui::Ui,
    video: egui::Rect,
    box_state: BoxUIState,
    toggle_click: &mut Option<BoxUIState>,
) {
    let r = 22.0;
    let ball_c = egui::pos2(video.max.x - r - 12.0, video.max.y - r - 12.0);
    let club_c = egui::pos2(ball_c.x, ball_c.y - 2.0 * r - 12.0);
    for (center, which, active) in [
        (club_c, "club", box_state == BoxUIState::ClubAreaActive),
        (ball_c, "ball", box_state == BoxUIState::BallAreaActive),
    ] {
        let circle = egui::Rect::from_center_size(center, egui::vec2(2.0 * r, 2.0 * r));
        let response = ui.interact(
            circle,
            ui.id().with(("wizard_data_toggle", which)),
            egui::Sense::click(),
        );
        let fill = if active {
            rgb([0xC8, 0x10, 0x2E])
        } else {
            rgb([0x40, 0x40, 0x40])
        };
        ui.painter().circle_filled(center, r, fill);
        let white = egui::Color32::WHITE;
        if which == "ball" {
            paint_ball_glyph(ui.painter(), center, white);
        } else {
            paint_club_glyph(ui.painter(), center, white);
        }
        if response.clicked() {
            *toggle_click = Some(match which {
                "club" => BoxUIState::ClubAreaActive,
                _ => BoxUIState::BallAreaActive,
            });
        }
    }
}

/// Golf-ball-on-tee glyph (white strokes), centred at `c`.
fn paint_ball_glyph(painter: &egui::Painter, c: egui::Pos2, color: egui::Color32) {
    painter.circle_stroke(
        c + egui::vec2(0.0, -2.0),
        7.0,
        egui::Stroke::new(1.8_f32, color),
    );
    for d in [
        egui::vec2(-2.5, -4.5),
        egui::vec2(2.5, -4.5),
        egui::vec2(0.0, -1.0),
    ] {
        painter.circle_filled(c + d, 1.1, color);
    }
    painter.line_segment(
        [c + egui::vec2(0.0, 5.0), c + egui::vec2(0.0, 9.0)],
        egui::Stroke::new(1.8_f32, color),
    );
    painter.line_segment(
        [c + egui::vec2(-4.0, 9.0), c + egui::vec2(4.0, 9.0)],
        egui::Stroke::new(1.8_f32, color),
    );
}

/// Golf-club glyph (white strokes: shaft + head), centred at `c`.
fn paint_club_glyph(painter: &egui::Painter, c: egui::Pos2, color: egui::Color32) {
    painter.line_segment(
        [c + egui::vec2(6.0, -8.0), c + egui::vec2(-2.0, 2.0)],
        egui::Stroke::new(2.0_f32, color),
    );
    painter.line_segment(
        [c + egui::vec2(-2.0, 2.0), c + egui::vec2(-6.0, 6.0)],
        egui::Stroke::new(4.0_f32, color),
    );
    painter.line_segment(
        [c + egui::vec2(-6.0, 6.0), c + egui::vec2(-1.0, 8.0)],
        egui::Stroke::new(3.0_f32, color),
    );
}

#[cfg(test)]
mod tests {
    use super::super::layout::rs_view_rect;
    use super::*;

    #[test]
    fn sensor_to_view_is_linear_scale() {
        let img = egui::Rect::from_min_max(egui::pos2(100.0, 50.0), egui::pos2(400.0, 350.0));
        let rs = (RS_SENSOR_W, RS_SENSOR_H);
        assert_eq!(sensor_to_view(img, rs, (0, 0)), egui::pos2(100.0, 50.0));
        assert_eq!(
            sensor_to_view(img, rs, (1536, 1440)),
            egui::pos2(400.0, 350.0)
        );
        assert_eq!(
            sensor_to_view(img, rs, (768, 720)),
            egui::pos2(250.0, 200.0)
        );
        let cx = sensor_to_view(img, rs, (967, 0)).x;
        assert!((cx - (100.0 + 967.0 / 1536.0 * 300.0)).abs() < 1e-3);
        let gs = (GS_SENSOR_W, GS_SENSOR_H);
        assert_eq!(sensor_to_view(img, gs, (0, 0)), egui::pos2(100.0, 50.0));
        assert_eq!(
            sensor_to_view(img, gs, (480, 640)),
            egui::pos2(400.0, 350.0)
        );
        assert_eq!(
            sensor_to_view(img, gs, (240, 320)),
            egui::pos2(250.0, 200.0)
        );
    }

    #[test]
    fn rs_view_rect_is_aspect_locked_centred_and_panned() {
        let tile = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        let r = rs_view_rect(tile, 768, 768);
        let expected_w = (1536.0 / 1440.0) * 300.0;
        assert!((r.width() - expected_w).abs() < 1e-3);
        assert!((r.height() - 300.0).abs() < 1e-3);
        assert!(
            (r.center().x - 200.0).abs() < 1e-3,
            "centred by constraints"
        );
        let tall = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 400.0));
        let r = rs_view_rect(tall, 967, 967);
        assert!(r.width() > tall.width(), "oversize view (pan applies)");
        assert!((r.min.x - (-118.0)).abs() < 1.0, "absolute left = targetX");
        let r2 = rs_view_rect(tall, 768, 768);
        assert!((r2.min.x - (-63.0)).abs() < 1.0);
    }

    #[test]
    fn rs_crop_keeps_quads_pixel_locked_to_the_video() {
        let tile = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 400.0));
        let (x1, x2) = (900, 1100);
        let img = rs_view_rect(tile, x1, x2);
        assert!(
            img.width() > tile.width(),
            "oversize crop rect (pan applies)"
        );

        let mid = (x1 + x2) / 2;
        let mid_px = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), (mid, 0)).x;
        assert!(
            (mid_px - tile.center().x).abs() < 2.0,
            "ball line centred under the crop: {mid_px} vs {}",
            tile.center().x
        );

        let p0 = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), (0, 0));
        let p1536 = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), (1536, 0));
        let slope = (p1536.x - p0.x) / 1536.0;
        assert!((slope - img.width() / RS_SENSOR_W as f32).abs() < 1e-4);
        let probe = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), (mid, 0));
        assert!((probe.x - (p0.x + slope * mid as f32)).abs() < 1e-3);

        let sample = BallPositionSample {
            x1,
            x2,
            rs: [(832, 500), (1168, 500), (1168, 900), (832, 900)],
            rs_present: true,
            rs_narrow: Some([(700, 560), (836, 560), (836, 840), (700, 840)]),
            gs: None,
            gs_narrow: None,
            tilt_angle_status: Some("OK".to_string()),
            tilt_angle_status_score: Some(0.1),
            is_device_placed: Some(true),
            gs_cam_tilt_angle: None,
            zero_direction_angle: None,
        };
        let cx = rs_center_line_x(&sample);
        assert_eq!(cx, (sample.rs[2].0 + sample.rs[3].0) / 2);
        assert_eq!(cx, mid, "quad symmetric about the ball line");
        let cx_px = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), (cx, 0)).x;
        assert!((cx_px - tile.center().x).abs() < 2.0, "centre line centred");
        let segs = rs_box_segments(&sample, BoxUIState::BallAreaActive).unwrap();
        for (a, b) in segs {
            let va = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), a);
            let vb = sensor_to_view(img, (RS_SENSOR_W, RS_SENSOR_H), b);
            assert!((va.x - (p0.x + slope * a.0 as f32)).abs() < 1e-3);
            assert!(
                (vb.y - (p0.y + (img.height() / RS_SENSOR_H as f32) * b.1 as f32)).abs() < 1e-3
            );
        }
    }
}
