//! Sensor-space geometry and the slots of the Alignment screen's camera tile.

use crate::launch_monitor::mlm2pro::alignment::{player_pan_x, RS_SENSOR_H, RS_SENSOR_W};
use eframe::egui;

/// Aspect-locked RS view rect: height-driven with `width = (1536/1440) × height`.
/// When it overflows the container, [`player_pan_x`] computes the
/// container-relative left edge so the sensor point `(x1+x2)/2` lands in the
/// container's centre. Video and overlay share this rect in lockstep.
pub fn rs_view_rect(tile: egui::Rect, x1: i32, x2: i32) -> egui::Rect {
    let view_h = tile.height();
    let view_w = (RS_SENSOR_W as f32 / RS_SENSOR_H as f32) * view_h;
    let left = match player_pan_x(x1, x2, view_w as i32, tile.width() as i32) {
        Some(target) => tile.min.x + target,
        None => tile.center().x - view_w / 2.0,
    };
    egui::Rect::from_min_max(
        egui::pos2(left, tile.min.y),
        egui::pos2(left + view_w, tile.max.y),
    )
}

/// A tile's texture + geometry slot.
pub(super) struct TileSlot<'a> {
    pub tex: &'a mut Option<egui::TextureHandle>,
    pub size: &'a mut [usize; 2],
}

/// Per-tile render chrome: the header band text (`None` = no band)
/// and the fixed container size.
pub(super) struct TileChrome<'a> {
    pub header: Option<&'a str>,
    pub container: egui::Vec2,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::alignment::{GS_SENSOR_H, GS_SENSOR_W};
    use crate::ui::video_tiles::fit_aspect_inside;

    #[test]
    fn alignment_stage_is_portrait_and_triggers_the_rs_crop() {
        let tile = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(900.0, 400.0));
        let stage = fit_aspect_inside(tile, GS_SENSOR_W as f32 / GS_SENSOR_H as f32);
        assert!((stage.width() / stage.height() - 0.75).abs() < 1e-3);
        assert!((stage.center().x - tile.center().x).abs() < 1e-3);
        assert!((stage.height() - tile.height()).abs() < 1e-3);
        let view_w = (RS_SENSOR_W as f32 / RS_SENSOR_H as f32) * stage.height();
        assert!(
            view_w > stage.width(),
            "RS view overflows the stage -> pan/crop"
        );
    }

    #[test]
    fn reduced_and_full_rs_decodes_crop_to_the_same_image_rect() {
        let tile = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 300.0));
        // The reduced (384x360) and full (768x720) RS decodes keep the sensor
        // aspect, so both map onto the same aspect-locked image rect and the
        // portrait crop does not move with the decode size.
        let reduced = fit_aspect_inside(tile, 384.0 / 360.0);
        let full = fit_aspect_inside(tile, 768.0 / 720.0);
        assert_eq!(
            reduced, full,
            "the image rect does not depend on the decode size"
        );
        let img = rs_view_rect(tile, 967, 967);
        assert!((img.aspect_ratio() - (RS_SENSOR_W as f32 / RS_SENSOR_H as f32)).abs() < 1e-3);
    }

    // Real FW 6.0.9 `9053 HittingAreaData` payloads from a tester's log (lines
    // 227 and 318 of its appLog; identifiers stripped). FW 6 sends `alignX/Y`
    // instead of `x1/x2/y1/y2`, and the RS quad in the 768x720 stream's space.
    const FW6_9053_TILTED: &str = r#"{"Data":{"alignX1":239,"alignX2":239,"alignY1":-408,"alignY2":-472,"evtID":9053,"gsNarrowrx1":367,"gsNarrowrx2":175,"gsNarrowrx3":184,"gsNarrowrx4":348,"gsNarrowry1":-408,"gsNarrowry2":-408,"gsNarrowry3":-472,"gsNarrowry4":-472,"gsrx1":386,"gsrx2":93,"gsrx3":130,"gsrx4":348,"gsry1":-344,"gsry2":-344,"gsry3":-472,"gsry4":-472,"narrowrx1":535,"narrowrx2":500,"narrowrx3":502,"narrowrx4":531,"narrowry1":358,"narrowry2":358,"narrowry3":348,"narrowry4":348,"rx1":538,"rx2":485,"rx3":492,"rx4":531,"ry1":369,"ry2":369,"ry3":348,"ry4":348,"tiltAngleStatus":"tiltedTooFront","tiltAngleStatusScore":-1.0,"tiltMaxLineY":540,"tiltMinLineY":440}}"#;
    const FW6_9053_LEVEL: &str = r#"{"Data":{"alignX1":239,"alignX2":239,"alignY1":485,"alignY2":426,"evtID":9053,"gsNarrowrx1":363,"gsNarrowrx2":177,"gsNarrowrx3":186,"gsNarrowrx4":344,"gsNarrowry1":485,"gsNarrowry2":485,"gsNarrowry3":426,"gsNarrowry4":426,"gsrx1":383,"gsrx2":96,"gsrx3":134,"gsrx4":344,"gsry1":546,"gsry2":546,"gsry3":426,"gsry4":426,"narrowrx1":536,"narrowrx2":499,"narrowrx3":501,"narrowrx4":532,"narrowry1":529,"narrowry2":529,"narrowry3":517,"narrowry4":517,"rx1":540,"rx2":483,"rx3":491,"rx4":532,"ry1":541,"ry2":541,"ry3":517,"ry4":517,"tiltAngleStatus":"OK","tiltAngleStatusScore":-0.078,"tiltMaxLineY":540,"tiltMinLineY":440}}"#;
    // FW 4.1.19 payload (the preview-14 golden one): must read exactly as before.
    const FW4_9053: &str = r#"{"Data":{"evtID":9053,"gsrx1":379,"gsrx2":102,"gsrx3":128,"gsrx4":351,"gsry1":584,"gsry2":585,"gsry3":494,"gsry4":493,"narrowrx1":1017,"narrowrx2":942,"narrowrx3":945,"narrowrx4":1010,"narrowry1":1104,"narrowry2":1104,"narrowry3":1085,"narrowry4":1084,"rx1":1022,"rx2":912,"rx3":923,"rx4":1010,"ry1":1120,"ry2":1121,"ry3":1085,"ry4":1084,"tiltAngleStatus":"OK","x1":967,"x2":967,"y1":1120,"y2":1085}}"#;

    fn parse(json: &str) -> crate::launch_monitor::mlm2pro::alignment::BallPositionSample {
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        crate::launch_monitor::mlm2pro::alignment::parse_ball_position_sample(&v).unwrap()
    }

    /// Where the Shot Vision centre line lands, as a fraction of the stage
    /// width from the stage's left edge, plus the stage and view rects.
    fn line_in_stage(
        s: &crate::launch_monitor::mlm2pro::alignment::BallPositionSample,
    ) -> (f32, egui::Rect, egui::Rect) {
        use crate::launch_monitor::mlm2pro::alignment::rs_center_line_x;
        let tile = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1330.0, 613.0));
        let stage = fit_aspect_inside(tile, GS_SENSOR_W as f32 / GS_SENSOR_H as f32);
        let view = rs_view_rect(stage, s.x1, s.x2);
        let line_x = view.min.x + rs_center_line_x(s) as f32 / RS_SENSOR_W as f32 * view.width();
        ((line_x - stage.min.x) / stage.width(), stage, view)
    }

    #[test]
    fn fw6_shot_quad_is_read_in_sensor_space_and_the_pan_follows_it() {
        for json in [FW6_9053_TILTED, FW6_9053_LEVEL] {
            let s = parse(json);
            // The Impact camera's own lines are kept as sent (GS space).
            assert_eq!(s.align_x, Some((239, 239)));
            assert!(s.align_y.is_some());
            // The quad is doubled into the 1536-wide space the drawing uses.
            assert!(s.rs.iter().all(|p| p.0 > 900 && p.0 < 1100));
            let mid = crate::launch_monitor::mlm2pro::alignment::rs_center_line_x(&s);
            assert_eq!((s.x1, s.x2), (mid, mid), "pan = quad bottom midpoint");
            // 1023 / 1536: the ball sits at two thirds of the frame, not a third.
            let frac = mid as f32 / RS_SENSOR_W as f32;
            assert!((frac - 0.665).abs() < 0.01, "line at {frac}");
            // The pan puts that line within 3 % of the stage's centre (the
            // clamp at the view's edge allows a few px).
            let (at, stage, view) = line_in_stage(&s);
            assert!((at - 0.5).abs() < 0.03, "line at {at} of the stage");
            assert!(view.min.x <= stage.min.x + 1e-3 && view.max.x >= stage.max.x - 1e-3);
        }
        let s = parse(FW6_9053_LEVEL);
        assert_eq!(s.rs[2], (982, 1034));
        assert_eq!(s.rs[3], (1064, 1034));
        assert_eq!(s.rs_narrow.unwrap()[0], (1072, 1058));
    }

    #[test]
    fn fw4_shot_payload_reads_exactly_as_in_preview_14() {
        let s = parse(FW4_9053);
        assert_eq!((s.x1, s.x2), (967, 967));
        assert_eq!((s.align_x, s.align_y), (None, None));
        assert_eq!(s.rs, [(1022, 1120), (912, 1121), (923, 1085), (1010, 1084)]);
        assert_eq!(s.rs_narrow.unwrap()[0], (1017, 1104));
        assert_eq!(
            crate::launch_monitor::mlm2pro::alignment::rs_center_line_x(&s),
            966
        );
        let (at, _, _) = line_in_stage(&s);
        assert!((at - 0.5).abs() < 0.03, "line at {at} of the stage");
    }
}
