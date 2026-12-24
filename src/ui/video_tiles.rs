//! Building blocks of every video view, live or replayed: equal dual-tile
//! layout math, aspect-preserving rect fitting, texture upload, tile painting.

use crate::ui::theme;
use crate::video::{Frame, FramePump};
use eframe::egui;

/// Gap between the two Dual View tiles, in points.
pub const DUAL_VIEW_GAP: f32 = 8.0;
/// Hard floor so a degenerate window can never produce a zero/negative tile.
pub const DUAL_TILE_MIN_H: f32 = 120.0;
/// Fixed header height inside every tile. Both tiles reserve the SAME header
/// band, so their video rects are bit-identical at any window size.
pub const TILE_HEADER_H: f32 = 22.0;

/// Which way two clips share a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackMode {
    SideBySide,
    Stacked,
}

/// The two clips packed into `area` with the least waste: equal heights and
/// widths proportional to their aspects side by side, or equal widths and
/// heights proportional stacked. The block is centred in `area`; a clip whose
/// texture is not known yet counts as 16:9. The gap is between the tiles.
pub fn pack_two(area: egui::Rect, a1: f32, a2: f32, gap: f32, mode: PackMode) -> [egui::Rect; 2] {
    let (a1, a2) = (aspect_or(a1), aspect_or(a2));
    match mode {
        PackMode::SideBySide => {
            // Equal heights h: widths h*a1 and h*a2 plus the gap fit the
            // area; h is the larger value that still does. The area wins
            // over any floor: a tile that leaves the area would cover
            // whatever sits next to it.
            let h = area.height().min((area.width() - gap) / (a1 + a2)).max(1.0);
            let w1 = h * a1;
            let w2 = h * a2;
            let total_w = w1 + w2 + gap;
            let x = area.center().x - total_w / 2.0;
            let y = area.center().y - h / 2.0;
            [
                egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w1, h)),
                egui::Rect::from_min_size(egui::pos2(x + w1 + gap, y), egui::vec2(w2, h)),
            ]
        }
        PackMode::Stacked => {
            // Equal widths w: heights w/a1 and w/a2 plus the gap fit. The
            // area wins over any floor, as above.
            let w = area
                .width()
                .min((area.height() - gap) / (1.0 / a1 + 1.0 / a2))
                .max(1.0);
            let h1 = w / a1;
            let h2 = w / a2;
            let total_h = h1 + h2 + gap;
            let y = area.center().y - total_h / 2.0;
            let x = area.center().x - w / 2.0;
            [
                egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h1)),
                egui::Rect::from_min_size(egui::pos2(x, y + h1 + gap), egui::vec2(w, h2)),
            ]
        }
    }
}

fn aspect_or(a: f32) -> f32 {
    if a.is_finite() && a > 0.0 {
        a
    } else {
        16.0 / 9.0
    }
}

/// The orientation whose packed content fills `area` better: the side-by-side
/// block has aspect `(a1 + a2) / 2`, the stacked one `a1*a2 / (a1 + a2)`.
pub fn pick_pack_mode(area: egui::Rect, a1: f32, a2: f32) -> PackMode {
    let (a1, a2) = (aspect_or(a1), aspect_or(a2));
    let side = a1 + a2;
    let stacked = a1 * a2 / (a1 + a2);
    let area_aspect = (area.width() / area.height().max(1.0)).max(0.01);
    // The mode whose content aspect is closer to the area's uses more of it.
    if (side.ln() - area_aspect.ln()).abs() <= (stacked.ln() - area_aspect.ln()).abs() {
        PackMode::SideBySide
    } else {
        PackMode::Stacked
    }
}

/// The combined content aspect the packed block has, for a window that takes
/// the shape of what it shows.
pub fn combined_aspect(mode: PackMode, a1: f32, a2: f32) -> f32 {
    let (a1, a2) = (aspect_or(a1), aspect_or(a2));
    match mode {
        // Equal heights: the widths add up.
        PackMode::SideBySide => a1 + a2,
        // Equal widths: the heights add up, inverted.
        PackMode::Stacked => a1 * a2 / (a1 + a2),
    }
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
/// Short/corrupt pixel buffers are skipped instead of panicking inside egui.
/// A stored YUV frame is converted to full colour here — at display time,
/// only for the frames actually shown — with the clip's own range and
/// matrix, so the sharp frame swaps in without a colour jump.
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
    // A compressed frame is decompressed for the frame shown; a stored YUV
    // frame is converted to full colour here — at display time, only for the
    // frames actually shown — with the clip's own range and matrix, so the
    // sharp frame swaps in without a colour jump.
    let mut raw: Vec<u8> = Vec::new();
    let stored: &[u8] = if frame.compressed {
        if !frame.decompress_into(&mut raw) {
            return false;
        }
        &raw
    } else {
        &frame.rgb
    };
    let converted: Option<Vec<u8>> = frame.yuv.map(|color| {
        let mut rgb = Vec::with_capacity(dims[0] * dims[1] * 3);
        crate::video::yuv420_to_rgb(stored, frame.width, frame.height, color, &mut rgb);
        rgb
    });
    let pixels = converted.as_deref().unwrap_or(stored);
    if pixels.len() != dims[0] * dims[1] * 3 {
        return false;
    }
    let image = egui::ColorImage::from_rgb(dims, pixels);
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
/// with its aspect ratio preserved. It can be clicked. `missing` is a tile
/// whose clip is not on disk: it reads "No video" whatever the decoder says.
pub fn paint_tile(
    ui: &mut egui::Ui,
    tex: &Option<egui::TextureHandle>,
    pump: &FramePump,
    max_size: egui::Vec2,
    idle: bool,
    missing: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(max_size.x.max(1.0), max_size.y.max(1.0)),
        egui::Sense::click(),
    );
    // The letterbox and the idle message take the theme's colours, so every
    // theme and contrast level paints the tile the way the page does.
    let palette = theme::Palette::of(ui.ctx());
    ui.painter().rect_filled(rect, 6.0, palette.surface);
    if tex
        .as_ref()
        .is_none_or(|t| t.size()[0] == 0 || t.size()[1] == 0)
    {
        // An empty or still-loading tile keeps a soft, theme-aware frame:
        // the space it holds reads as video space before the first picture.
        ui.painter().rect_stroke(
            rect,
            6.0,
            egui::Stroke::new(1.0_f32, palette.border),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(t) = tex.as_ref() {
        let [tw, th] = t.size();
        if tw > 0 && th > 0 {
            let ir = fit_aspect_inside(rect, tw as f32 / th as f32);
            ui.painter().image(
                t.id(),
                ir,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                theme::image_tint(),
            );
            return response;
        }
    }
    let text = if missing {
        "No video"
    } else if idle {
        "Press Play"
    } else {
        &pump.status().label()
    };
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(15.0),
        palette.muted,
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_tiles_respect_the_real_aspects_and_stay_inside() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 500.0));
        let [a, b] = pack_two(area, 4.0 / 3.0, 16.0 / 9.0, 4.0, PackMode::SideBySide);
        // Equal heights, widths proportional to the aspects.
        let ha = a.height();
        let hb = b.height();
        assert!((ha - hb).abs() < 0.01);
        assert!((a.width() / b.width() - (4.0 / 3.0) / (16.0 / 9.0)).abs() < 0.01);
        assert!(a.min.x >= 0.0 && b.max.x <= area.max.x + 0.01);
        let [a, b] = pack_two(area, 16.0 / 9.0, 4.0 / 3.0, 4.0, PackMode::Stacked);
        assert!((a.width() - b.width()).abs() < 0.01);
        assert!((a.height() / b.height() - (4.0 / 3.0) / (16.0 / 9.0)).abs() < 0.01);
        assert!(a.min.y >= 0.0 && b.max.y <= area.max.y + 0.01);
    }

    #[test]
    fn packed_tiles_never_leave_a_small_area() {
        let area = egui::Rect::from_min_size(egui::pos2(324.0, 316.0), egui::vec2(304.0, 152.0));
        for mode in [PackMode::SideBySide, PackMode::Stacked] {
            let [a, b] = pack_two(area, 16.0 / 9.0, 16.0 / 9.0, DUAL_VIEW_GAP, mode);
            assert!(area.contains_rect(a), "{mode:?}: {a:?} leaves {area:?}");
            assert!(area.contains_rect(b), "{mode:?}: {b:?} leaves {area:?}");
        }
    }

    #[test]
    fn the_orientation_follows_the_window_shape() {
        let wide = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1600.0, 400.0));
        let tall = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 1600.0));
        assert_eq!(
            pick_pack_mode(wide, 16.0 / 9.0, 16.0 / 9.0),
            PackMode::SideBySide
        );
        assert_eq!(
            pick_pack_mode(tall, 16.0 / 9.0, 16.0 / 9.0),
            PackMode::Stacked
        );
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
