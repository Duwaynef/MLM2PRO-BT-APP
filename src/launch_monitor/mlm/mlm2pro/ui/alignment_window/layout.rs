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
}
