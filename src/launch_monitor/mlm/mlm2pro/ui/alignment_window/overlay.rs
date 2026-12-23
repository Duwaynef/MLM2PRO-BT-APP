//! Alignment video overlay painting: RS/GS dashed hitting-area rings, vertical
//! centre lines, and the Ball Placement legend bar (Impact Vision). The Shot
//! Vision tile draws its centre line only: the Ball/Club Data boxes and their
//! two round toggles are gone for good, in every state.

use crate::launch_monitor::mlm2pro::alignment::{
    dash_intervals, gs_box_segments, gs_center_line_x, gs_narrow_segments, rs_center_line_x,
    BallPositionSample, SensorSegment, CENTER_LINE_COLOR, GS_BOX_COLOR,
    GS_BOX_COLOR_NARROW, GS_BOX_DASH_OFF, GS_BOX_DASH_ON, GS_BOX_DASH_PHASE, GS_BOX_STROKE_DP,
    GS_CENTER_LINE_ALPHA, GS_CENTER_STROKE_DP, GS_SENSOR_H, GS_SENSOR_W, LEGEND_BALL_DATA,
    LEGEND_BALL_DOT, LEGEND_BAR_BG, LEGEND_CLUB_DATA, LEGEND_CLUB_DOT, RS_CENTER_STROKE_DP,
    RS_SENSOR_H, RS_SENSOR_W,
};
use crate::ui::theme;
use eframe::egui;

/// Legend bar height in points.
const LEGEND_BAR_H: f32 = 30.0;

/// Overlay inputs for one camera tile.
pub(crate) struct TileOverlay<'a> {
    /// The latest `9053` sample (rings + centre lines derive from it).
    pub sample: &'a BallPositionSample,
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
    theme::from_rgb_bytes(c)
}

pub(super) fn rgba(c: [u8; 3], a: u8) -> egui::Color32 {
    theme::from_rgba_bytes(c, a)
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

/// RS overlay: the opaque white 2pt centre line at `(rx4+rx3)/2`. The Ball/Club
/// Data boxes and their two round toggles are gone for good: the selection is
/// not painted over the camera, in any state.
pub(super) fn paint_rs_overlay(painter: &egui::Painter, img: egui::Rect, ov: &TileOverlay<'_>) {
    let s = ov.sample;
    let sw = (RS_SENSOR_W, RS_SENSOR_H);
    if !s.rs_present {
        return;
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
        theme::from_rgba_bytes(
            [LEGEND_BAR_BG[0], LEGEND_BAR_BG[1], LEGEND_BAR_BG[2]],
            LEGEND_BAR_BG[3],
        ),
    );
    let font = egui::FontId::proportional(13.0);
    let white = theme::video_text();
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

#[cfg(test)]
mod tests {
    use super::super::layout::rs_view_rect;
    use super::*;
    use crate::launch_monitor::mlm2pro::alignment::{rs_box_segments, BoxUIState, CAMERA_RS};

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

    /// Paint one RS overlay into a pass and hand back every shape it drew.
    fn rs_shapes(sample: &BallPositionSample, ball_placement: bool) -> Vec<egui::Shape> {
        let ov = TileOverlay {
            sample,
            camera: CAMERA_RS,
            center_line: true,
            ball_placement,
        };
        let img = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 600.0));
        let ctx = egui::Context::default();
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(800.0, 700.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    paint_rs_overlay(ui.painter(), img, &ov);
                });
            },
        );
        out.shapes
            .iter()
            .map(|c| c.shape.clone())
            // The panel's own background fill is not part of the overlay.
            .filter(|s| !matches!(s, egui::Shape::Rect(_)))
            .collect()
    }

    /// A known `9053` sample: the RS centre line lands exactly where preview
    /// 14 put it — `(rx4+rx3)/2` in sensor space, linearly mapped onto the
    /// view — and the tile draws that line and nothing else, with Ball
    /// Placement on or off: the boxes and the round toggles are gone.
    #[test]
    fn the_rs_tile_draws_only_preview_14s_centre_line() {
        let sample = BallPositionSample {
            rs: [(100, 100), (200, 100), (600, 300), (900, 300)],
            rs_present: true,
            ..Default::default()
        };
        // Preview 14: x = (rx4 + rx3) / 2 = (900 + 600) / 2 = 750 of 1536,
        // linearly scaled onto the 300pt-wide view: 146.484375.
        let golden = 750.0 / 1536.0 * 300.0;
        for ball_placement in [false, true] {
            let shapes = rs_shapes(&sample, ball_placement);
            assert_eq!(
                shapes.len(),
                1,
                "ball_placement={ball_placement}: the RS overlay drew {:?}, it must be the centre line alone",
                shapes.len()
            );
            match &shapes[0] {
                egui::Shape::LineSegment { points, .. } => {
                    assert!(
                        (points[0].x - golden).abs() < 1e-3
                            && (points[1].x - golden).abs() < 1e-3,
                        "the centre line is at {points:?}, preview 14 puts it at {golden}"
                    );
                    assert!(
                        points[0].y <= 0.0 && points[1].y >= 600.0,
                        "the line spans the view: {points:?}"
                    );
                }
                other => panic!("the RS overlay drew {other:?}, not a centre line"),
            }
        }
    }

    /// The two round toggles' widget id cannot exist any more: no source in
    /// the alignment window names it, so nothing can paint or hit-test it.
    #[test]
    fn no_source_can_create_the_data_toggle_widgets() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/launch_monitor/mlm/mlm2pro/ui/alignment_window");
        let mut hits = Vec::new();
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
                    let text = std::fs::read_to_string(&p).unwrap_or_default();
                    // Spelled out so this scan does not flag itself.
                    let needle = ["wizard", "data", "toggle"].join("_");
                    if text.contains(&needle) {
                        hits.push(p.display().to_string());
                    }
                }
            }
        }
        assert!(hits.is_empty(), "the toggle id is back: {hits:?}");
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
            align_x: None,
            align_y: None,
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
