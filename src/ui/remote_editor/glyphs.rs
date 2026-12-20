//! The card glyphs: small vector drawings for the built-in icon names, and
//! the user's own PNGs from the icons folder. Everything is drawn from the
//! theme's colours — a glyph is tinted by the card's colour token, never
//! painted in a colour of its own.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, Vec2};

/// An arc as a polyline: epaint 0.31 has no arc shape, and a card glyph
/// does not need a true one.
fn arc(painter: &egui::Painter, centre: Pos2, r: f32, a0: f32, a1: f32, stroke: Stroke) {
    let steps = 24;
    let mut prev = None;
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * i as f32 / steps as f32;
        let p = Pos2::new(centre.x + a.cos() * r, centre.y + a.sin() * r);
        if let Some(q) = prev {
            painter.add(Shape::line_segment([q, p], stroke));
        }
        prev = Some(p);
    }
}

/// A quadratic bezier as a polyline.
fn bezier(painter: &egui::Painter, p0: Pos2, p1: Pos2, p2: Pos2, stroke: Stroke) {
    let steps = 16;
    let mut prev = None;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        let p = Pos2::new(
            u * u * p0.x + 2.0 * u * t * p1.x + t * t * p2.x,
            u * u * p0.y + 2.0 * u * t * p1.y + t * t * p2.y,
        );
        if let Some(q) = prev {
            painter.add(Shape::line_segment([q, p], stroke));
        }
        prev = Some(p);
    }
}

/// Draw one icon, tinted `color`, centred in `rect`'s middle at `size` px.
/// Unknown names fall back to the first letter, so a hand-added icon that
/// this build cannot draw still shows something of its own.
pub fn glyph(ui: &egui::Ui, icon: &str, color: Color32, size: f32, rect: Rect) {
    let painter = ui.painter();
    let centre = rect.center();
    let half = size / 2.0;
    let stroke = Stroke::new(size.max(2.0) / 9.0, color);
    // A point in the glyph's own -1..1 space, mapped into the rect.
    let pt = |x: f32, y: f32| Pos2::new(centre.x + x * half, centre.y + y * half);
    let line = |a: (f32, f32), b: (f32, f32)| {
        painter.add(Shape::line_segment([pt(a.0, a.1), pt(b.0, b.1)], stroke))
    };
    let polyline = |pts: &[(f32, f32)]| {
        for pair in pts.windows(2) {
            line(pair[0], pair[1]);
        }
    };
    let circle = |c: (f32, f32), r: f32| {
        painter.add(Shape::circle_stroke(
            pt(c.0, c.1),
            r * half,
            stroke,
        ));
    };
    match icon {
        // Arrows: the aim pad and the four directions.
        "aim_up" | "up" => {
            line((0.0, 1.0), (0.0, -0.8));
            polyline(&[(-0.5, -0.3), (0.0, -0.8), (0.5, -0.3)]);
        }
        "aim_down" | "down" => {
            line((0.0, -1.0), (0.0, 0.8));
            polyline(&[(-0.5, 0.3), (0.0, 0.8), (0.5, 0.3)]);
        }
        "aim_left" | "left" => {
            line((1.0, 0.0), (-0.8, 0.0));
            polyline(&[(-0.3, -0.5), (-0.8, 0.0), (-0.3, 0.5)]);
        }
        "aim_right" | "right" => {
            line((-1.0, 0.0), (0.8, 0.0));
            polyline(&[(0.3, -0.5), (0.8, 0.0), (0.3, 0.5)]);
        }
        // The aim point: a circle with the four ticks.
        "aim_reset" | "aim_point" => {
            circle((0.0, 0.0), 0.55);
            line((0.0, -1.0), (0.0, -0.75));
            line((0.0, 0.75), (0.0, 1.0));
            line((-1.0, 0.0), (-0.75, 0.0));
            line((0.75, 0.0), (1.0, 0.0));
        }
        // The clubs: a shaft leaning one way, the head at its end.
        "club_up" => {
            polyline(&[(0.5, -1.0), (0.0, 0.4), (-0.6, 0.9)]);
            polyline(&[(0.5, -1.0), (0.9, -0.4)]);
            line((-0.8, 0.9), (-0.3, 0.9));
        }
        "club_down" => {
            polyline(&[(0.4, -1.0), (0.0, 0.2), (-0.6, 0.8)]);
            polyline(&[(0.4, -1.0), (0.8, -0.6)]);
            line((-0.8, 0.8), (-0.3, 0.8));
        }
        "putter" => {
            line((0.2, -1.0), (0.2, 0.5));
            line((0.2, 0.5), (-0.7, 0.5));
            line((-0.7, 0.5), (-0.7, 0.9));
            circle((0.7, 0.8), 0.18);
        }
        // The mulligan: a circle with the arrow going round it.
        "mulligan" => {
            arc(painter, pt(0.0, 0.0), 0.7 * half, -1.2, 3.6, stroke);
            polyline(&[(0.1, -0.95), (0.55, -0.7), (0.2, -0.35)]);
            circle((0.0, 0.0), 0.16);
        }
        "fast_forward" => {
            polyline(&[(-0.9, -0.6), (-0.1, 0.0), (-0.9, 0.6), (-0.9, -0.6)]);
            polyline(&[(0.1, -0.6), (0.9, 0.0), (0.1, 0.6), (0.1, -0.6)]);
        }
        "flyover" => {
            bezier(painter, pt(-0.9, 0.6), pt(0.0, -0.9), pt(0.9, -0.4), stroke);
            line((-0.9, 0.9), (0.9, 0.9));
        }
        "heat_map" => {
            bezier(painter, pt(0.0, -1.0), pt(0.9, 0.1), pt(0.0, 0.9), stroke);
            bezier(painter, pt(0.0, 0.9), pt(-0.9, 0.1), pt(0.0, -1.0), stroke);
        }
        "green_grid" => {
            painter.add(Shape::rect_stroke(Rect::from_center_size(centre, Vec2::splat(size * 0.85)), 2.0, stroke, egui::StrokeKind::Middle));
            line((-0.42, -0.85), (-0.42, 0.85));
            line((0.42, -0.85), (0.42, 0.85));
            line((-0.85, -0.15), (0.85, -0.15));
            line((-0.85, 0.45), (0.85, 0.45));
        }
        "rangefinder" | "camera_address" => {
            circle((-0.45, 0.2), 0.4);
            circle((0.45, 0.2), 0.4);
            line((-0.05, 0.2), (0.05, 0.2));
            polyline(&[(-0.5, -0.3), (-0.3, -0.8), (0.3, -0.8), (0.5, -0.3)]);
        }
        "scorecard" | "camera_behind" | "camera_green" | "camera_overhead" => {
            painter.add(Shape::rect_stroke(Rect::from_center_size(centre, Vec2::new(size * 0.8, size * 0.9)), 2.0, stroke, egui::StrokeKind::Middle));
            line((-0.4, -0.3), (0.4, -0.3));
            line((-0.4, 0.1), (0.4, 0.1));
            line((0.0, -0.3), (0.0, 0.7));
        }
        "hide_ui" => {
            arc(painter, pt(0.0, 0.0), 0.75 * half, 0.4, 2.7, stroke);
            arc(painter, pt(0.0, 0.0), 0.75 * half, 3.6, 5.9, stroke);
            line((-0.9, 0.9), (0.9, -0.9));
        }
        "fullscreen" => {
            line((-0.9, -0.4), (-0.9, -0.9));
            line((-0.9, -0.9), (-0.4, -0.9));
            line((0.9, 0.4), (0.9, 0.9));
            line((0.9, 0.9), (0.4, 0.9));
        }
        "replay" | "rearm" => {
            arc(painter, pt(0.0, 0.0), 0.7 * half, -1.6, 3.4, stroke);
            polyline(&[(0.1, -0.95), (0.55, -0.7), (0.2, -0.35)]);
        }
        "cam_to_ball" | "free_camera" | "camera_to_ball" => {
            painter.add(Shape::rect_stroke(
                Rect::from_center_size(centre, Vec2::new(size * 0.85, size * 0.6)),
                2.0,
                stroke,
                egui::StrokeKind::Middle,
            ));
            circle((0.0, 0.0), 0.22);
        }
        "contours" => {
            circle((0.0, 0.0), 0.45);
            circle((0.0, 0.0), 0.85);
        }
        "first_person" => {
            circle((0.0, 0.0), 0.6);
            line((-0.6, 0.0), (0.6, 0.0));
        }
        "fly_to_aim" => {
            line((-0.9, -0.9), (-0.1, -0.1));
            circle((0.3, 0.3), 0.4);
        }
        "hit_shot" => {
            line((-0.8, -0.8), (0.0, 0.0));
            circle((0.35, 0.35), 0.3);
        }
        "shot_preview" => {
            painter.add(Shape::rect_stroke(
                Rect::from_center_size(centre, Vec2::new(size * 0.85, size * 0.7)),
                2.0,
                stroke,
                egui::StrokeKind::Middle,
            ));
            circle((0.0, 0.0), 0.25);
        }
        "skip" => {
            polyline(&[(-0.9, -0.6), (-0.2, 0.0), (-0.9, 0.6), (-0.9, -0.6)]);
            polyline(&[(0.0, -0.6), (0.7, 0.0), (0.0, 0.6), (0.0, -0.6)]);
            line((0.9, -0.6), (0.9, 0.6));
        }
        "skip_flyover" => {
            bezier(painter, pt(-0.9, 0.6), pt(0.0, -0.9), pt(0.9, -0.4), stroke);
            line((-0.9, 0.9), (0.9, -0.9));
        }
        "switch_hand" => {
            circle((0.0, 0.3), 0.5);
            line((-0.4, -0.2), (-0.4, -0.8));
            line((0.0, -0.2), (0.0, -0.9));
            line((0.4, -0.2), (0.4, -0.8));
        }
        "tee_mode" => {
            line((0.0, -0.4), (0.0, 0.8));
            line((-0.7, -0.4), (0.7, -0.4));
            line((-0.4, 0.8), (0.4, 0.8));
        }
        "trails" => {
            line((-0.8, -0.5), (-0.2, -0.5));
            line((-0.6, 0.0), (0.0, 0.0));
            line((-0.4, 0.5), (0.2, 0.5));
        }
        "unplayable" => {
            circle((0.0, 0.0), 0.7);
            line((-0.6, 0.6), (0.6, -0.6));
        }
        "weather" => {
            circle((0.0, -0.2), 0.4);
            line((-0.9, 0.6), (0.9, 0.6));
        }
        "look_target" => {
            circle((0.0, 0.0), 0.45);
            line((0.0, -0.9), (0.0, -0.6));
            line((0.0, 0.6), (0.0, 0.9));
            line((-0.9, 0.0), (-0.6, 0.0));
            line((0.6, 0.0), (0.9, 0.0));
        }
        _ => {
            // The fallback: the name's first letter, so an icon this build
            // cannot draw still reads as something of its own.
            let letter = icon.chars().next().unwrap_or('?').to_ascii_uppercase();
            painter.text(
                centre,
                egui::Align2::CENTER_CENTER,
                letter.to_string(),
                egui::FontId::proportional(size * 0.6),
                color,
            );
        }
    }
}

/// Whether this build draws `icon` itself (the fallback letter covers the
/// rest). The definitions' completeness tests keep their icon names in step
/// with the arms below, via this list.
#[cfg(test)]
pub fn has_glyph(icon: &str) -> bool {
    matches!(
        icon,
        "aim_up" | "up"
            | "aim_down" | "down"
            | "aim_left" | "left"
            | "aim_right" | "right"
            | "aim_reset" | "aim_point"
            | "club_up"
            | "club_down"
            | "putter"
            | "mulligan"
            | "fast_forward"
            | "flyover"
            | "heat_map"
            | "green_grid"
            | "rangefinder"
            | "camera_address"
            | "scorecard"
            | "camera_behind"
            | "camera_green"
            | "camera_overhead"
            | "hide_ui"
            | "fullscreen"
            | "replay"
            | "rearm"
            | "look_target"
            | "cam_to_ball"
            | "free_camera"
            | "contours"
            | "first_person"
            | "fly_to_aim"
            | "hit_shot"
            | "shot_preview"
            | "skip"
            | "skip_flyover"
            | "switch_hand"
            | "tee_mode"
            | "trails"
            | "unplayable"
            | "weather"
    )
}

/// The colour token a card's `CardColor` resolves to in this theme.
pub fn tint(color: crate::remote::cards::CardColor, palette: &crate::ui::theme::Palette) -> Color32 {
    use crate::remote::cards::CardColor;
    match color {
        CardColor::None => palette.text,
        CardColor::Accent => palette.accent,
        CardColor::Ok => palette.good,
        CardColor::Warn => palette.warning,
        CardColor::Danger => palette.error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_definition_icon_has_a_glyph() {
        for def in crate::remote::defs::SIM_DEFS {
            for group in def.groups {
                for button in group.buttons {
                    assert!(has_glyph(button.icon), "{} has no glyph for {}", def.id, button.icon);
                }
            }
        }
        // An unknown name falls back, never panics.
        assert!(!has_glyph("something_new"));
    }
}
