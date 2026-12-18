//! Building blocks of every video view, live or replayed: equal dual-tile
//! layout math, aspect-preserving rect fitting, texture upload, tile painting.

use crate::video::{Frame, FramePump};
use eframe::egui;

/// Gap between the two Dual View tiles, in points.
pub const DUAL_VIEW_GAP: f32 = 8.0;
/// Hard floors so a degenerate window can never produce a zero/negative tile.
pub const DUAL_TILE_MIN_W: f32 = 160.0;
pub const DUAL_TILE_MIN_H: f32 = 120.0;
/// Fixed header height inside every tile. Both tiles reserve the SAME header
/// band, so their video rects are bit-identical at any window size.
pub const TILE_HEADER_H: f32 = 22.0;

/// Equal size BOTH Dual View tiles are rendered into.
/// Computed from `ui.available_size()` BEFORE any widget renders:
/// `tile_w = ((avail_w - gap) / 2).max(160)`, `tile_h = avail_h.max(120)`.
pub fn dual_tile_size(avail: egui::Vec2, gap: f32) -> egui::Vec2 {
    let tile_w = ((avail.x - gap) / 2.0).max(DUAL_TILE_MIN_W);
    let tile_h = avail.y.max(DUAL_TILE_MIN_H);
    egui::vec2(tile_w, tile_h)
}

/// Fit a frame of the given aspect ratio (`width / height`) inside `rect`,
/// preserving the aspect and centring the result. A non-finite / non-positive
/// aspect falls back to the full rect.
pub fn fit_aspect_inside(rect: egui::Rect, aspect: f32) -> egui::Rect {
    if !(aspect.is_finite() && aspect > 0.0) || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return rect;
    }
    let (rw, rh) = (rect.width(), rect.height());
    let (w, h) = if rw / rh > aspect {
        (rh * aspect, rh)
    } else {
        (rw, rw / aspect)
    };
    egui::Rect::from_center_size(rect.center(), egui::vec2(w, h))
}

/// Truncate `text` so it fits `max_w` points at the 14 pt proportional tile
/// header font (≈7.2 px/char), with an ellipsis.
pub fn truncate_label(text: &str, max_w: f32) -> String {
    const PX_PER_CHAR: f32 = 7.2;
    let budget = ((max_w / PX_PER_CHAR).floor() as usize).saturating_sub(1);
    if text.chars().count() <= budget {
        return text.to_string();
    }
    let mut out: String = text.chars().take(budget.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Upload one frame into an egui texture, recreating it on a size change.
/// Short/corrupt RGB buffers are skipped instead of panicking inside egui.
pub fn upload_texture(
    ctx: &egui::Context,
    id: &str,
    handle: &mut Option<egui::TextureHandle>,
    size: &mut [usize; 2],
    frame: &Frame,
) -> bool {
    if !frame.geometry_ok() {
        return false;
    }
    let dims = [frame.width as usize, frame.height as usize];
    let image = egui::ColorImage::from_rgb(dims, &frame.rgb);
    let tuning = egui::TextureOptions::LINEAR;
    match handle.as_mut() {
        Some(tex) if *size == dims => tex.set(image, tuning),
        _ => {
            *handle = Some(ctx.load_texture(id, image, tuning));
            *size = dims;
        }
    }
    true
}

/// Paint a replay tile into an explicit fixed-size rect, centring the frame
/// with its aspect ratio preserved. It can be clicked.
pub fn paint_tile(
    ui: &mut egui::Ui,
    tex: &Option<egui::TextureHandle>,
    pump: &FramePump,
    max_size: egui::Vec2,
    idle: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(max_size.x.max(1.0), max_size.y.max(1.0)),
        egui::Sense::click(),
    );
    ui.painter()
        .rect_filled(rect, 6.0, egui::Color32::from_gray(28));
    if let Some(t) = tex.as_ref() {
        let [tw, th] = t.size();
        if tw > 0 && th > 0 {
            let ir = fit_aspect_inside(rect, tw as f32 / th as f32);
            ui.painter().image(
                t.id(),
                ir,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            return response;
        }
    }
    let text = if idle {
        "Press Play"
    } else {
        &pump.status().label()
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(15.0),
        egui::Color32::GRAY,
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_tiles_are_always_equal_and_fit_the_available_space() {
        for (avail_w, avail_h) in [
            (320.0, 200.0),
            (720.0, 520.0),
            (1024.0, 720.0),
            (1600.0, 960.0),
            (3840.0, 2160.0),
        ] {
            let tile = dual_tile_size(egui::vec2(avail_w, avail_h), DUAL_VIEW_GAP);
            assert!(
                tile.x >= DUAL_TILE_MIN_W,
                "width floor at {avail_w}x{avail_h}"
            );
            assert!(
                tile.y >= DUAL_TILE_MIN_H,
                "height floor at {avail_w}x{avail_h}"
            );
            assert!(
                2.0 * tile.x + DUAL_VIEW_GAP <= avail_w.max(2.0 * DUAL_TILE_MIN_W + DUAL_VIEW_GAP),
                "tiles+gap overflow at {avail_w}x{avail_h}: {tile:?}"
            );
            assert_eq!(tile.y, avail_h.max(DUAL_TILE_MIN_H));
        }
    }

    #[test]
    fn dual_tile_size_uses_the_exact_task_formula() {
        let tile = dual_tile_size(egui::vec2(1008.0, 600.0), DUAL_VIEW_GAP);
        assert_eq!(tile.x, (1008.0 - DUAL_VIEW_GAP) / 2.0);
        assert_eq!(tile.y, 600.0);
        let tile = dual_tile_size(egui::vec2(10.0, 5.0), DUAL_VIEW_GAP);
        assert_eq!(tile.x, DUAL_TILE_MIN_W);
        assert_eq!(tile.y, DUAL_TILE_MIN_H);
    }

    #[test]
    fn fit_aspect_inside_preserves_aspect_and_centres() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 300.0));
        let ir = fit_aspect_inside(rect, 16.0 / 9.0);
        assert!((ir.width() / ir.height() - 16.0 / 9.0).abs() < 1e-4);
        assert!(ir.width() <= 400.0 + 1e-3 && ir.height() <= 300.0 + 1e-3);
        assert!((ir.center().x - 200.0).abs() < 1e-3 && (ir.center().y - 150.0).abs() < 1e-3);
        let ir = fit_aspect_inside(rect, 3.0 / 4.0);
        assert!((ir.width() / ir.height() - 3.0 / 4.0).abs() < 1e-4);
        assert!((ir.center().x - 200.0).abs() < 1e-3);
        assert_eq!(fit_aspect_inside(rect, 0.0), rect);
        assert_eq!(fit_aspect_inside(rect, f32::NAN), rect);
    }

    #[test]
    fn tile_header_labels_truncate_instead_of_reflowing() {
        assert_eq!(truncate_label("RS (radar)", 400.0), "RS (radar)");
        let long = "GS (impact) · device rejected StartCameraStream (9034 MLMCommandFailed)";
        let out = truncate_label(long, 120.0);
        assert!(out.ends_with('…'));
        assert!(out.chars().count() <= (120.0 / 6.2) as usize);
        let _ = truncate_label(long, 0.0);
    }
}
