//! The card glyphs: the approved mockup's icon set, drawn through epaint,
//! and the user's own PNGs from the icons folder. The built-in icons are the
//! mockup's 24x24 stroke paths (the same set the phone page inlines), and
//! everything is drawn from the theme's colours — a glyph is tinted by the
//! card's colour token, never painted in a colour of its own.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, Vec2};

/// The mockup's icons: `(icon id, path data, circles as "cx,cy,r;...")` in a
/// 24x24 box, stroke-drawn like the mockup's SVGs. Icons the mockup does not
/// carry keep the hand-drawn arms below.
const SVG_PATHS: &[(&str, &str, &str)] = &[
    ("aim_up", "M12 19V5M6 11l6-6 6 6", ""),
    ("aim_down", "M12 5v14M6 13l6 6 6-6", ""),
    ("aim_left", "M19 12H5M11 6l-6 6 6 6", ""),
    ("aim_right", "M5 12h14M13 6l6 6-6 6", ""),
    (
        "aim_reset",
        "M12 2v5M12 17v5M2 12h5M17 12h5",
        "12,12,6",
    ),
    (
        "aim_point",
        "M12 2v5M12 17v5M2 12h5M17 12h5",
        "12,12,6",
    ),
    (
        "club_up",
        "M15 3L8 18c-.6 1.6-4 1.4-4 3h8c.8 0 .9-1 .5-2M19 10V3M16 6l3-3 3 3",
        "",
    ),
    (
        "club_down",
        "M13 3L7 18c-.6 1.6-4 1.4-4 3h8c.8 0 .9-1 .5-2M19 3v7M16 7l3 3 3-3",
        "",
    ),
    ("putter", "M14 2v17h-9v3h12v-3h-3", "20,20,2"),
    ("mulligan", "M4 12a8 8 0 1 0 3-6.2M4 3v5h5", "12,12,2"),
    ("fast_forward", "M3 6l8 6-8 6zM13 6l8 6-8 6z", ""),
    ("flyover", "M3 17c4-9 9-12 18-12M21 5l-5-2M21 5l-2 5M5 21h14", ""),
    (
        "heat_map",
        "M12 3c2 4 6 6 6 11a6 6 0 0 1-12 0c0-3 2-4 3-6 1 2 2 2 2 2s0-4 1-7z",
        "",
    ),
    ("green_grid", "M4 4h16v16H4zM4 10h16M4 15h16M10 4v16M15 4v16", ""),
    (
        "rangefinder",
        "M11 14h2M5 10l2-5h3M19 10l-2-5h-3",
        "7,14,4;17,14,4",
    ),
    ("scorecard", "M5 3h14v18H5zM5 9h14M5 15h14M12 9v12", ""),
    (
        "hide_ui",
        "M3 12s3-6 9-6 9 6 9 6-3 6-9 6-9-6-9-6zM4 20L20 4",
        "",
    ),
    ("fullscreen", "M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5", ""),
    ("replay", "M20 12a8 8 0 1 1-3-6.2M20 3v5h-5M10 9l5 3-5 3z", ""),
    ("rearm", "M20 12a8 8 0 1 1-3-6.2M20 3v5h-5", ""),
    (
        "switch_hand",
        "M7 12V5a2 2 0 0 1 4 0v5-6a2 2 0 0 1 4 0v7-4a2 2 0 0 1 4 0v7c0 5-3 8-7 8s-5-3-8-8c1-2 2-2 3-1z",
        "",
    ),
    ("tee_mode", "M6 5h12M8 5c0 3 3 3 3 6v10M16 5c0 3-3 3-3 6v10", ""),
    (
        "camera_address",
        "M3 7h4l2-3h6l2 3h4v13H3z",
        "12,13,4",
    ),
    ("camera_behind", "M3 7h4l2-3h6l2 3h4v13H3z", "12,13,4"),
    ("camera_green", "M3 7h4l2-3h6l2 3h4v13H3z", "12,13,4"),
    ("camera_overhead", "M3 7h4l2-3h6l2 3h4v13H3z", "12,13,4"),
    ("cam_to_ball", "M3 7h4l2-3h6l2 3h4v13H3z", "12,13,4"),
    ("free_camera", "M3 7h4l2-3h6l2 3h4v13H3z", "12,13,4"),
];

/// One number of an SVG path: separators skipped, then sign, digits, one dot.
fn svg_num(d: &[u8], i: &mut usize) -> f32 {
    while d
        .get(*i)
        .is_some_and(|c| c.is_ascii_whitespace() || *c == b',')
    {
        *i += 1;
    }
    let start = *i;
    if d.get(*i).is_some_and(|c| *c == b'-' || *c == b'+') {
        *i += 1;
    }
    while d.get(*i).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
        *i += 1;
    }
    std::str::from_utf8(&d[start..*i])
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0)
}

fn svg_num_start(c: u8) -> bool {
    c.is_ascii_digit() || c == b'.' || c == b'-' || c == b'+'
}

/// A cubic as points (the first point excluded, the curve ends at `p3`).
fn cubic(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32)) -> Vec<(f32, f32)> {
    let steps = 12;
    (1..=steps)
        .map(|k| {
            let t = k as f32 / steps as f32;
            let u = 1.0 - t;
            (
                u * u * u * p0.0
                    + 3.0 * u * u * t * p1.0
                    + 3.0 * u * t * t * p2.0
                    + t * t * t * p3.0,
                u * u * u * p0.1
                    + 3.0 * u * u * t * p1.1
                    + 3.0 * u * t * t * p2.1
                    + t * t * t * p3.1,
            )
        })
        .collect()
}

/// An endpoint arc as points (SVG's endpoint-to-centre conversion, sampled;
/// the first point excluded).
fn arc_points(
    p0: (f32, f32),
    rx: f32,
    ry: f32,
    large: bool,
    sweep: bool,
    p1: (f32, f32),
) -> Vec<(f32, f32)> {
    if rx == 0.0 || ry == 0.0 {
        return vec![p1];
    }
    let (rx, ry) = (rx.abs(), ry.abs());
    let dx = (p0.0 - p1.0) / 2.0;
    let dy = (p0.1 - p1.1) / 2.0;
    let num = rx * rx * ry * ry - rx * rx * dy * dy - ry * ry * dx * dx;
    let den = rx * rx * dy * dy + ry * ry * dx * dx;
    let base = if den == 0.0 {
        0.0
    } else {
        (num / den).max(0.0).sqrt()
    };
    let two_pi = 2.0 * std::f32::consts::PI;
    // F.6.5.3 gives two candidate centres; the sign alone cannot say which
    // one SVG means, so both are tried and the one whose arc in the sweep
    // direction is large exactly when the flag says so wins. The mockup's
    // open circles (mulligan, replay, rearm) depend on it: the wrong centre
    // draws a sliver instead of the ring.
    for sign in [1.0, -1.0] {
        let cx1 = base * sign * (rx * dy / ry);
        let cy1 = base * sign * (-(ry * dx / rx));
        let cx = cx1 + (p0.0 + p1.0) / 2.0;
        let cy = cy1 + (p0.1 + p1.1) / 2.0;
        let ux = (dx - cx1) / rx;
        let uy = (dy - cy1) / ry;
        let vx = (-dx - cx1) / rx;
        let vy = (-dy - cy1) / ry;
        let theta1 = uy.atan2(ux);
        let mut delta = (vy.atan2(vx) - theta1) % two_pi;
        if delta < 0.0 {
            delta += two_pi;
        }
        let dtheta = if sweep { delta } else { delta - two_pi };
        // An exact half circle is both "large" and "small": accept it with
        // either flag, or the 180° arc collapses to a straight line.
        let half_turn = (dtheta.abs() - std::f32::consts::PI).abs() < 1e-3;
        if half_turn || (dtheta.abs() > std::f32::consts::PI) == large {
            let steps = 16;
            return (1..=steps)
                .map(|k| {
                    let t = theta1 + dtheta * k as f32 / steps as f32;
                    (cx + rx * t.cos(), cy + ry * t.sin())
                })
                .collect();
        }
    }
    vec![p1]
}

/// One SVG path data string as flattened subpaths in the 24x24 box.
pub fn svg_subpaths(d: &str) -> Vec<Vec<(f32, f32)>> {
    let bytes = d.as_bytes();
    let mut subs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let mut pos = (0.0_f32, 0.0_f32);
    let mut first = (0.0_f32, 0.0_f32);
    let mut ctrl: Option<(f32, f32)> = None;
    let mut cmd: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_alphabetic() {
            // Close carries no parameters, so it runs here.
            if c == b'Z' || c == b'z' {
                cur.push(first);
                pos = first;
                ctrl = None;
            }
            cmd = Some(c);
            i += 1;
            continue;
        }
        if !svg_num_start(c) {
            i += 1;
            continue;
        }
        let Some(raw) = cmd else { break };
        let rel = raw.is_ascii_lowercase();
        match raw | 0x20 {
            b'm' => {
                if !cur.is_empty() {
                    subs.push(std::mem::take(&mut cur));
                }
                let p = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                pos = if rel { (pos.0 + p.0, pos.1 + p.1) } else { p };
                cur.push(pos);
                first = pos;
                // Subsequent pairs are implicit linetos.
                cmd = Some(if rel { b'l' } else { b'L' });
            }
            b'l' => {
                let p = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                pos = if rel { (pos.0 + p.0, pos.1 + p.1) } else { p };
                cur.push(pos);
                ctrl = None;
            }
            b'h' => {
                let x = svg_num(bytes, &mut i);
                pos = if rel { (pos.0 + x, pos.1) } else { (x, pos.1) };
                cur.push(pos);
                ctrl = None;
            }
            b'v' => {
                let y = svg_num(bytes, &mut i);
                pos = if rel { (pos.0, pos.1 + y) } else { (pos.0, y) };
                cur.push(pos);
                ctrl = None;
            }
            b'c' => {
                let c1 = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                let c2 = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                let p = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                let (c1, c2, p) = if rel {
                    (
                        (pos.0 + c1.0, pos.1 + c1.1),
                        (pos.0 + c2.0, pos.1 + c2.1),
                        (pos.0 + p.0, pos.1 + p.1),
                    )
                } else {
                    (c1, c2, p)
                };
                cur.extend(cubic(pos, c1, c2, p));
                pos = p;
                ctrl = Some(c2);
            }
            b's' => {
                let c2 = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                let p = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                let (c2, p) = if rel {
                    ((pos.0 + c2.0, pos.1 + c2.1), (pos.0 + p.0, pos.1 + p.1))
                } else {
                    (c2, p)
                };
                let c1 = match ctrl {
                    Some(q) => (2.0 * pos.0 - q.0, 2.0 * pos.1 - q.1),
                    None => pos,
                };
                cur.extend(cubic(pos, c1, c2, p));
                pos = p;
                ctrl = Some(c2);
            }
            b'a' => {
                let rx = svg_num(bytes, &mut i);
                let ry = svg_num(bytes, &mut i);
                let _rot = svg_num(bytes, &mut i);
                let large = svg_num(bytes, &mut i) != 0.0;
                let sweep = svg_num(bytes, &mut i) != 0.0;
                let p = (svg_num(bytes, &mut i), svg_num(bytes, &mut i));
                let end = if rel { (pos.0 + p.0, pos.1 + p.1) } else { p };
                cur.extend(arc_points(pos, rx, ry, large, sweep, end));
                pos = end;
                ctrl = None;
            }
            _ => {
                i += 1;
            }
        }
    }
    if !cur.is_empty() {
        subs.push(cur);
    }
    subs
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
pub fn glyph(painter: &egui::Painter, icon: &str, color: Color32, size: f32, rect: Rect) {
    let centre = rect.center();
    let half = size / 2.0;
    if let Some((_, paths, circles)) = SVG_PATHS.iter().find(|(id, _, _)| *id == icon) {
        // The mockup's 24x24 box, stroked like its SVGs.
        let stroke = Stroke::new((size / 12.0).max(1.5), color);
        let pt = |x: f32, y: f32| {
            Pos2::new(
                centre.x + (x - 12.0) / 24.0 * size,
                centre.y + (y - 12.0) / 24.0 * size,
            )
        };
        for sub in svg_subpaths(paths) {
            let pts: Vec<Pos2> = sub.iter().map(|&(x, y)| pt(x, y)).collect();
            if pts.len() >= 2 {
                painter.add(Shape::Path(egui::epaint::PathShape::line(pts, stroke)));
            }
        }
        for c in circles.split(';').filter(|s| !s.is_empty()) {
            let mut it = c.split(',').flat_map(|s| s.parse::<f32>().ok());
            if let (Some(cx), Some(cy), Some(r)) = (it.next(), it.next(), it.next()) {
                painter.add(Shape::circle_stroke(pt(cx, cy), r / 24.0 * size, stroke));
            }
        }
        return;
    }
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
        painter.add(Shape::circle_stroke(pt(c.0, c.1), r * half, stroke));
    };
    match icon {
        // The icons the mockup does not carry keep their hand drawing.
        "first_person" => {
            circle((0.0, 0.0), 0.6);
            line((-0.6, 0.0), (0.6, 0.0));
        }
        "contours" => {
            circle((0.0, 0.0), 0.45);
            circle((0.0, 0.0), 0.85);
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
    if SVG_PATHS.iter().any(|(id, _, _)| *id == icon) {
        return true;
    }
    matches!(
        icon,
        "first_person"
            | "contours"
            | "fly_to_aim"
            | "hit_shot"
            | "shot_preview"
            | "skip"
            | "skip_flyover"
            | "trails"
            | "unplayable"
            | "weather"
            | "look_target"
    )
}

/// The colour token a card's `CardColor` resolves to in this theme. The
/// default is the theme's full-strength text: the mockup's icons and labels
/// read white on dark, and the plain `text` tone is the app's soft grey.
pub fn tint(
    color: crate::remote::cards::CardColor,
    palette: &crate::ui::theme::Palette,
) -> Color32 {
    use crate::remote::cards::CardColor;
    match color {
        CardColor::None => palette.strong,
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
            for group in def.groups() {
                for button in group.buttons {
                    assert!(
                        has_glyph(button.icon),
                        "{} has no glyph for {}",
                        def.id,
                        button.icon
                    );
                }
            }
        }
        // An unknown name falls back, never panics.
        assert!(!has_glyph("something_new"));
    }

    #[test]
    fn the_svg_parser_walks_the_mockup_paths() {
        // A moveto, a lineto pair and a close: three points plus the close.
        let subs = svg_subpaths("M3 6l8 6-8 6z");
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].len(), 4, "start, two corners, close");
        assert_eq!(subs[0][0], (3.0, 6.0));
        assert_eq!(subs[0][2], (3.0, 18.0));
        // Vertical and horizontal run lengths.
        let subs = svg_subpaths("M4 4h16v16");
        assert_eq!(subs[0], vec![(4.0, 4.0), (20.0, 4.0), (20.0, 20.0)]);
        // An arc ends where the mockup says it ends.
        let subs = svg_subpaths("M4 12a8 8 0 1 0 3-6.2");
        let last = subs[0].last().copied().expect("points");
        assert!(
            (last.0 - 7.0).abs() < 0.01 && (last.1 - 5.8).abs() < 0.01,
            "{last:?}"
        );
    }

    #[test]
    fn the_circular_arcs_sweep_the_whole_ring() {
        // The mockup's mulligan, replay and rearm are open circles: the arc
        // is the large one, so its points must span most of the 24x24 box.
        // A wrong centre parametrisation draws a sliver instead (the broken
        // Mulligan glyph this test pins).
        for id in ["mulligan", "replay", "rearm"] {
            let (_, paths, _) = SVG_PATHS.iter().find(|(icon, _, _)| *icon == id).expect(id);
            let subs = svg_subpaths(paths);
            let arc = subs
                .iter()
                .find(|sub| sub.len() > 4)
                .unwrap_or_else(|| panic!("{id} has no arc"));
            let xs = arc.iter().map(|p| p.0).collect::<Vec<f32>>();
            let ys = arc.iter().map(|p| p.1).collect::<Vec<f32>>();
            let w = xs.iter().cloned().fold(f32::MIN, f32::max)
                - xs.iter().cloned().fold(f32::MAX, f32::min);
            let h = ys.iter().cloned().fold(f32::MIN, f32::max)
                - ys.iter().cloned().fold(f32::MAX, f32::min);
            assert!(
                w > 12.0 && h > 12.0,
                "{id} arc bbox is {w:.1}x{h:.1}, not a ring"
            );
        }
    }

    #[test]
    fn an_exact_half_circle_arc_keeps_its_bulge() {
        // (0,0) to (10,0), r=5: a 180° arc, with either large-arc flag.
        for large in [false, true] {
            let pts = arc_points((0.0, 0.0), 5.0, 5.0, large, true, (10.0, 0.0));
            assert!(
                pts.len() > 2,
                "large={large}: collapsed to {} point(s)",
                pts.len()
            );
            let far = pts.iter().map(|p| p.1.abs()).fold(0.0_f32, f32::max);
            assert!(far > 4.5, "large={large}: bulge {far}");
        }
    }
}
