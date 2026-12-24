//! The Last Shot window's drawings: the launch angle from the side, the
//! direction with club path and face from above and the spin axis on the
//! ball, as pure geometry plus the cards that draw them.
//!
//! Every card reserves its own rects — title, value, legend and picture —
//! laid out from the real text sizes, so nothing overlaps, nothing leaves
//! the card and no title is cut. The top view's small angles (direction,
//! path, face) are drawn enlarged ([`ANGLE_ENLARGE`]) and the card says so;
//! the launch angle and the spin axis are always drawn at their true angle.
//! The spin axis is a full line through the ball's centre: the end the ball
//! curves to sits lower, and the curve's side carries its letter.
//!
//! The ball flight line — the unit's measured path when the shot carries
//! one, else an estimate: a dashed line from the ball along the launch
//! direction, bending to the side the spin axis points at — is opt-in:
//! [`FLIGHT_LINE_ENABLED`] plus the saved `Video.LastShotFlightLine` (the
//! Customize checkbox and the phone row), default off. An estimated line is
//! an estimate, and the setting's text says so; the drawings never carry the
//! word — a dashed, muted line next to the measured arrows is the only mark.
//! The side view draws it at true proportions, one scale for both axes, cut
//! at the frame edge; the top view starts it exactly along the drawn
//! direction arrow and enlarges its sideways offset by the same factor as
//! the arrow ([`ANGLE_ENLARGE`]), the card keeping its "angles enlarged"
//! note. With the setting off the drawings are exactly what they were.
use crate::measurement::ShotRecord;
use crate::ui::last_shot_window::cards::{format_value, value_parts};
use crate::ui::theme;
use eframe::egui;

/// The fixed factor the top view's small angles (direction, path, face) are
/// drawn at — a 3° club path is hard to see at 1:1 — and the cap on the
/// drawn angle so it stays on the ball's side of the target line. The launch
/// angle and the spin axis are always drawn at their true angle; only this
/// drawing says "angles enlarged".
const ANGLE_ENLARGE: f64 = 3.0;
const DRAWN_ANGLE_MAX: f64 = 75.0;

/// The one compile-time switch of the estimated flight line feature. It is
/// on: the math is checked against all 23 TrackMan 2023 tour rows in
/// `crate::ball_flight`'s tests, within the tolerances the tests pin. The
/// saved setting still decides per user — [`flight_line_shown`].
const FLIGHT_LINE_ENABLED: bool = true;

/// Whether the Last Shot window draws the estimated flight line: the switch
/// above and the saved setting, both.
fn flight_line_shown(saved_setting: bool) -> bool {
    FLIGHT_LINE_ENABLED && saved_setting
}

/// The points of the top view's estimated line, resampled from the model's
/// path so the dashes stay even on every shot.
const FLIGHT_STEPS: usize = 32;

/// The smallest card height a drawing stays useful at: below it the arrows
/// collapse and the value sits on the lines.
pub const MIN_DRAW_H: f32 = 110.0;
/// The narrowest card width a drawing stays useful at, side by side.
const MIN_DRAW_W: f32 = 150.0;
/// A picture smaller than this is not useful: a plan that would leave one
/// goes in favour of fewer, bigger drawings.
const USEFUL_PIC: f32 = 100.0;
/// The gap a title keeps from the value below it, and the room a legend row
/// keeps between name and value: touching text reads as one word.
const TEXT_GAP: f32 = 8.0;
/// The room the direction's arrows need to be told apart: the legend gives
/// way (smaller, beside them, shorter names) before they get less.
const ARROWS_MIN: egui::Vec2 = egui::vec2(90.0, 110.0);

/// The three drawings in the order they matter most: the direction first,
/// then the launch angle, then the spin axis — the ones kept when the area
/// is too small for all three.
const PRIORITY: [DrawKind; 3] = [DrawKind::Top, DrawKind::Side, DrawKind::Spin];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawKind {
    Side,
    Top,
    Spin,
}

/// The card titles, longest first: a card too narrow for the full one uses
/// the next, so a title is never cut.
const TITLES: [(DrawKind, &str, &str); 3] = [
    (DrawKind::Side, "Launch Angle", "Launch"),
    (DrawKind::Top, "Direction · Path · Face", "Direction"),
    (DrawKind::Spin, "Spin Axis", "Axis"),
];

/// How the drawings fill their area: stacked, side by side, in two columns,
/// or the useful few first. The plan is the split whose pictures come out
/// largest, never the saved ratios.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    Stack(usize),
    Row(usize),
    TwoCol(usize),
    Fewer(usize),
}

/// The card one plan gives each drawing in an area of `w` x `h`, or `None`
/// when the plan does not fit the area at all: a plan whose cards would
/// overflow it is not a plan.
fn card_size(plan: Plan, w: f32, h: f32) -> Option<(f32, f32)> {
    let gap = 10.0;
    let n = plan.plan_count().max(1);
    match plan {
        Plan::Stack(_) => {
            let ch = (h - gap * (n as f32 - 1.0)) / n as f32;
            (ch >= MIN_DRAW_H - 0.01).then_some((w.max(40.0), ch))
        }
        Plan::Row(_) => {
            let cw = (w - gap * (n as f32 - 1.0)) / n as f32;
            (cw >= MIN_DRAW_W && h >= MIN_DRAW_H - 0.01).then_some((cw, h))
        }
        Plan::TwoCol(_) => {
            let rows = n.div_ceil(2);
            let cw = (w - gap) / 2.0;
            let ch = (h - gap * (rows as f32 - 1.0)) / rows as f32;
            (cw >= MIN_DRAW_W && ch >= MIN_DRAW_H - 0.01).then_some((cw, ch))
        }
        Plan::Fewer(_) => {
            if w / n as f32 >= MIN_DRAW_W {
                let cw = (w - gap * (n as f32 - 1.0)) / n as f32;
                (cw >= MIN_DRAW_W && h >= MIN_DRAW_H - 0.01).then_some((cw, h))
            } else {
                let ch = (h - gap * (n as f32 - 1.0)) / n as f32;
                (ch >= MIN_DRAW_H - 0.01).then_some((w.max(40.0), ch))
            }
        }
    }
}

/// The picture a card of this size leaves once its title, value and note
/// bands are paid for — the estimate the plan is scored by, so a wide short
/// area puts the drawings side by side instead of in three flat strips.
fn picture_of(cw: f32, ch: f32) -> (f32, f32) {
    ((cw - 24.0).max(1.0), (ch - 74.0).max(1.0))
}

fn plan_for(w: f32, h: f32, count: usize) -> Plan {
    let score = |plan: Plan| -> Option<(f32, f32, Plan)> {
        let (cw, ch) = card_size(plan, w, h)?;
        let (pw, ph) = picture_of(cw, ch);
        Some((pw.min(ph), pw * ph, plan))
    };
    let better = |a: (f32, f32, Plan), b: Option<(f32, f32, Plan)>| -> bool {
        a.0 > b.map(|b| b.0).unwrap_or(f32::NEG_INFINITY)
            || ((a.0 - b.map(|b| b.0).unwrap_or(0.0)).abs() < 0.5
                && a.1 > b.map(|b| b.1).unwrap_or(0.0))
    };
    let mut best: Option<(f32, f32, Plan)> = None;
    for plan in [Plan::Stack(count), Plan::Row(count), Plan::TwoCol(count)] {
        if let Some(sc) = score(plan) {
            if better(sc, best) {
                best = Some(sc);
            }
        }
    }
    // All three at a useful picture: keep all three, even if a smaller plan
    // would give the survivors more room.
    if best.map(|b| b.0 >= USEFUL_PIC).unwrap_or(false) {
        return best.unwrap().2;
    }
    // Too cramped for all: the useful few, biggest pictures first.
    for k in (1..count.max(1)).rev() {
        let mut found: Option<(f32, f32, Plan)> = None;
        for plan in [Plan::Stack(k), Plan::Row(k), Plan::TwoCol(k)] {
            if let Some(s) = score(plan) {
                if better(s, found) {
                    found = Some(s);
                }
            }
        }
        if let Some(f) = found {
            if f.0 >= USEFUL_PIC || k == 1 {
                return f.2;
            }
            if better(f, best) {
                best = Some(f);
            }
        }
    }
    best.map(|b| b.2).unwrap_or(Plan::Fewer(1))
}

impl Plan {
    fn plan_count(self) -> usize {
        match self {
            Plan::Stack(n) | Plan::Row(n) | Plan::TwoCol(n) | Plan::Fewer(n) => n,
        }
    }
}
/// One card's reserved rects, from the real text sizes: the title at the
/// top, its value below with a clear gap, the legend and the note in bands
/// of their own, and the picture left with what remains. Nothing is drawn
/// outside these, so nothing overlaps and nothing leaves the card.
struct Bands {
    title: egui::Rect,
    value: Option<egui::Rect>,
    legend: Vec<egui::Rect>,
    note: Option<egui::Rect>,
    picture: egui::Rect,
}

/// The measured text sizes the bands are laid out from.
struct TextSizes {
    title: egui::Vec2,
    value: Option<egui::Vec2>,
    legend_size: f32,
    legend_w: f32,
    legend_rows: usize,
    /// The legend sits in a column beside the arrows instead of under them.
    legend_column: bool,
    note: egui::Vec2,
}

fn bands_for(rect: egui::Rect, kind: DrawKind, t: &TextSizes) -> Bands {
    let title_h = t.title.y.max(14.0);
    let title = egui::Rect::from_min_size(
        rect.min + egui::vec2(12.0, 8.0),
        egui::vec2(t.title.x.min(rect.width() - 24.0), title_h),
    );
    let below = title.max.y + TEXT_GAP;
    let note = t.note;
    let note_band = if kind == DrawKind::Top {
        Some(note.y + 6.0)
    } else {
        None
    };
    match kind {
        DrawKind::Top => {
            let wide = t.legend_column;
            let rows = t.legend_rows.max(1);
            let step = t.legend_size * 1.15 + 5.0;
            if wide {
                // The legend column inside the card on the right, the
                // picture left with the room that remains.
                let lx = rect.max.x - t.legend_w - 6.0;
                let top = below;
                let bottom = rect.max.y - note_band.unwrap_or(6.0) - 4.0;
                let rows = rows
                    .min((((bottom - top - 4.0) / step).floor().max(1.0)) as usize)
                    .max(1);
                let picture = egui::Rect::from_min_max(
                    egui::pos2(rect.min.x + 6.0, top),
                    egui::pos2(lx - 6.0, bottom),
                );
                let mut legend = Vec::new();
                for i in 0..rows {
                    legend.push(egui::Rect::from_min_size(
                        egui::pos2(lx + 6.0, top + 4.0 + i as f32 * step),
                        egui::vec2(t.legend_w - 18.0, t.legend_size),
                    ));
                }
                let note_rect = egui::Rect::from_min_size(
                    egui::pos2(rect.min.x + 12.0, rect.max.y - note.y - 6.0),
                    note,
                );
                return Bands {
                    title,
                    value: None,
                    legend,
                    note: Some(note_rect),
                    picture,
                };
            }
            // Narrow: the legend in a band under the picture, inside the
            // card, and the note under that. A card too short for all the
            // rows keeps as many as the room leaves — the picture never
            // goes under 30 px, and the values live on their own cards too.
            // `below` is absolute, so the room left for the rows is measured
            // from it to the card's bottom, not against the card's height.
            let avail = rect.max.y - below - note_band.unwrap_or(6.0) - 46.0;
            let rows = rows.min((avail / step).floor().max(1.0) as usize).max(1);
            let legend_band = rows as f32 * step + 4.0;
            let picture = egui::Rect::from_min_max(
                egui::pos2(rect.min.x + 6.0, below),
                egui::pos2(
                    rect.max.x - 6.0,
                    rect.max.y - legend_band - note_band.unwrap_or(6.0) - 4.0,
                ),
            );
            let mut legend = Vec::new();
            for i in 0..rows {
                legend.push(egui::Rect::from_min_size(
                    egui::pos2(
                        rect.min.x + 12.0,
                        below + picture.height() + 6.0 + i as f32 * step,
                    ),
                    egui::vec2(rect.width() - 24.0, t.legend_size),
                ));
            }
            let note_rect = egui::Rect::from_min_size(
                egui::pos2(rect.min.x + 12.0, rect.max.y - note.y - 6.0),
                note,
            );
            Bands {
                title,
                value: None,
                legend,
                note: Some(note_rect),
                picture,
            }
        }
        // Side and spin: the value in its own band under the title, the
        // picture with the room below it.
        _ => {
            let value_band = t.value.map(|v| v.y + TEXT_GAP).unwrap_or(0.0);
            let picture = egui::Rect::from_min_max(
                egui::pos2(rect.min.x + 6.0, below + value_band),
                rect.max - egui::vec2(6.0, 6.0),
            );
            let value = t
                .value
                .map(|v| egui::Rect::from_min_size(egui::pos2(rect.min.x + 12.0, below), v));
            Bands {
                title,
                value,
                legend: Vec::new(),
                note: None,
                picture,
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The reserved rects of the last drawings draw, for the overlap test.
    static DRAW_RECTS: std::cell::RefCell<Vec<CardRects>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub struct CardRects {
    pub card: egui::Rect,
    pub title: egui::Rect,
    pub title_w: f32,
    pub value: Option<egui::Rect>,
    pub legend: Vec<egui::Rect>,
    /// The painted name and value rects of every legend row, as they go on
    /// screen: the overlap test measures these, not only the reserved rows.
    pub legend_parts: Vec<(egui::Rect, egui::Rect)>,
    pub note: Option<egui::Rect>,
    pub picture: egui::Rect,
}

#[cfg(test)]
pub fn last_drawing_rects() -> Vec<CardRects> {
    DRAW_RECTS.with(|r| r.borrow().clone())
}

/// The drawings area of the window: the cards fill it by the plan.
/// `flight_setting` is the saved `Video.LastShotFlightLine` value; whether a
/// line is actually drawn is [`FLIGHT_LINE_ENABLED`]'s call as well.
pub fn render_area(ui: &mut egui::Ui, s: &ShotRecord, rect: egui::Rect, flight_setting: bool) {
    #[cfg(test)]
    DRAW_RECTS.with(|r| r.borrow_mut().clear());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    render_drawings(&mut child, s, rect, flight_line_shown(flight_setting));
}

/// How many pictures the shot holds: the side view with ball speed, the
/// direction with ball speed, club path or face angle, the spin axis with
/// spin. The layout reads this to scale the drawings area's minimum.
pub fn drawing_count(s: &ShotRecord) -> usize {
    // The same "measured" gates the tiles use.
    let side = s.ball_speed > 0.0;
    let top = s.ball_speed > 0.0 || s.club_path.is_some() || s.face_angle.is_some();
    let spin = s.spin_rate > 0.0;
    usize::from(side) + usize::from(top) + usize::from(spin)
}

fn render_drawings(ui: &mut egui::Ui, s: &ShotRecord, rect: egui::Rect, flight: bool) {
    let count = drawing_count(s);
    if count == 0 {
        return;
    }
    // The same "measured" gates the tiles use, per kind.
    let side = s.ball_speed > 0.0;
    let top = s.ball_speed > 0.0 || s.club_path.is_some() || s.face_angle.is_some();
    let spin = s.spin_rate > 0.0;
    let plan = plan_for(rect.width(), rect.height(), count);
    // The useful few first, in priority order; a plan that holds fewer
    // cards than there are drawings shows the first few of them.
    let all: Vec<DrawKind> = PRIORITY
        .iter()
        .copied()
        .filter(|kind| match kind {
            DrawKind::Side => side,
            DrawKind::Top => top,
            DrawKind::Spin => spin,
        })
        .collect();
    let gap = 10.0;
    // Every enabled drawing stays on screen while the area can hold them all
    // at the readable minimum: the cards wrap into a grid instead of the plan
    // dropping drawings. Below that floor the lowest-priority ones go.
    let mut per_row = match plan {
        Plan::Row(n) => n.max(1),
        Plan::TwoCol(_) => 2,
        Plan::Stack(_) | Plan::Fewer(_) => 1,
    };
    let mut shown_n = plan.plan_count().min(all.len());
    if shown_n < all.len() {
        let cols =
            (((rect.width() + gap) / (GRID_MIN.x + gap)).floor().max(1.0) as usize).min(all.len());
        let rows = all.len().div_ceil(cols);
        let ch = (rect.height() - gap * (rows as f32 - 1.0)) / rows as f32;
        if rect.width() >= GRID_MIN.x && ch >= GRID_MIN.y {
            per_row = cols;
            shown_n = all.len();
        }
    }
    for (kind, card) in all.iter().zip(card_rects(rect, shown_n, per_row, gap)) {
        draw_card(ui, card, *kind, s, flight);
    }
}

/// The smallest card that still shows its title, its value and a picture.
/// The layout reads this as the per-picture floor of the drawings area: the
/// area's minimum scales with the pictures it holds, never dropping one
/// below a usable size.
pub const GRID_MIN: egui::Vec2 = egui::vec2(120.0, 130.0);

/// The cards of `n` drawings, `per_row` in a row, filling `area` exactly. A
/// short last row stretches; three in two columns give the first (the
/// direction, which also carries the legend) the whole left column.
fn card_rects(area: egui::Rect, n: usize, per_row: usize, gap: f32) -> Vec<egui::Rect> {
    let per_row = per_row.clamp(1, n.max(1));
    let cell = |x: f32, y: f32, w: f32, h: f32| {
        egui::Rect::from_min_size(
            area.min + egui::vec2(x, y),
            egui::vec2(w.max(1.0), h.max(1.0)),
        )
    };
    if n == 3 && per_row == 2 {
        let w = (area.width() - gap) / 2.0;
        let h = (area.height() - gap) / 2.0;
        return vec![
            cell(0.0, 0.0, w, area.height()),
            cell(w + gap, 0.0, w, h),
            cell(w + gap, h + gap, w, h),
        ];
    }
    let rows = n.div_ceil(per_row).max(1);
    let h = (area.height() - gap * (rows as f32 - 1.0)) / rows as f32;
    (0..n)
        .map(|i| {
            let row = i / per_row;
            let in_row = per_row.min(n - row * per_row) as f32;
            let w = (area.width() - gap * (in_row - 1.0)) / in_row;
            cell(
                (i % per_row) as f32 * (w + gap),
                row as f32 * (h + gap),
                w,
                h,
            )
        })
        .collect()
}

/// One drawing card: its fill, its reserved bands and the drawing in the
/// picture band.
fn draw_card(ui: &mut egui::Ui, rect: egui::Rect, kind: DrawKind, s: &ShotRecord, flight: bool) {
    let palette = theme::Palette::of(ui.ctx());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(theme::CORNER_RADIUS.round() as u8),
        palette.card,
        theme::tile_stroke(&palette),
        egui::StrokeKind::Middle,
    );
    // The title and the legend grow with the card, never under 14 px.
    let grow = (rect.height() * 0.085).clamp(14.0, 20.0);
    let (full, short) = TITLES
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map(|(_, f, sh)| (*f, *sh))
        .unwrap_or(("", ""));
    let title_full = ui.painter().layout_no_wrap(
        full.to_string(),
        egui::FontId::proportional(grow),
        palette.muted,
    );
    let title_short = ui.painter().layout_no_wrap(
        short.to_string(),
        egui::FontId::proportional(grow),
        palette.muted,
    );
    let short_title = title_full.size().x > rect.width() - 24.0;
    let title = if short_title { title_short } else { title_full };
    let value = match kind {
        DrawKind::Side => Some(format_value(&value_parts(
            crate::ui::shot_metrics::MetricId::LaunchV,
            &format!("{:.1}", s.vla),
            "°",
        ))),
        DrawKind::Spin => Some(format_value(&value_parts(
            crate::ui::shot_metrics::MetricId::SpinAxis,
            &format!("{:.1}", s.spin_axis),
            "°",
        ))),
        DrawKind::Top => None,
    };
    let value_size = (rect.height() * 0.22).clamp(16.0, 34.0);
    let value_galley = value.map(|v| {
        ui.painter()
            .layout_no_wrap(v, egui::FontId::proportional(value_size), palette.strong)
    });
    use crate::ui::shot_metrics::MetricId;
    let names_full = ["Direction", "Path", "Face"];
    let names_short = ["Dir", "Path", "Face"];
    let ids = [MetricId::LaunchH, MetricId::ClubPath, MetricId::FaceAngle];
    let entries = [
        if s.ball_speed > 0.0 {
            Some(s.hla)
        } else {
            None
        },
        s.club_path,
        s.face_angle,
    ];
    let row_w = rect.width() - 24.0;
    let measure = |fs: f32, short: bool| -> (f32, usize) {
        let names = if short { &names_short } else { &names_full };
        let mut cw = 0.0f32;
        let mut n = 0usize;
        for (i, e) in entries.iter().enumerate() {
            let Some(e) = e else { continue };
            let name = ui.painter().layout_no_wrap(
                names[i].to_string(),
                egui::FontId::proportional(fs),
                palette.text,
            );
            let val = ui.painter().layout_no_wrap(
                format_value(&value_parts(ids[i], &format!("{e:.1}"), "°")),
                egui::FontId::proportional(fs),
                palette.strong,
            );
            cw = cw.max(16.0 + name.size().x + TEXT_GAP + val.size().x + 8.0);
            n += 1;
        }
        (cw, n)
    };
    // The largest legend font that leaves the arrows a useful picture, with
    // the legend under them or in a column beside them; short names take over
    // before the text gets small. Where nothing leaves that much, the choice
    // with the largest picture wins.
    let chosen = 'pick: {
        let mut best = (10.0, true, false);
        if kind != DrawKind::Top {
            break 'pick best;
        }
        let below = 8.0 + title.size().y.max(14.0) + TEXT_GAP;
        let mut best_side = f32::NEG_INFINITY;
        for (short, floor) in [(false, 13.0_f32), (true, 10.0)] {
            let mut fs = grow;
            while fs >= floor {
                let (cw, rows) = measure(fs, short);
                let legend_h = rows as f32 * (fs * 1.15 + 5.0) + 4.0;
                let note_h = (fs * 0.8).max(12.0) * 1.2 + 6.0;
                let room = rect.height() - below - note_h - 4.0;
                // The same bands as `bands_for` lays out.
                let under = (rect.width() - 12.0, room - legend_h, cw <= row_w);
                let beside = (rect.width() - cw - 36.0, room, legend_h <= room);
                for (column, (pw, ph, fits)) in [(false, under), (true, beside)] {
                    if !fits {
                        continue;
                    }
                    if pw >= ARROWS_MIN.x && ph >= ARROWS_MIN.y {
                        break 'pick (fs, short, column);
                    }
                    let side = (pw / ARROWS_MIN.x).min(ph / ARROWS_MIN.y);
                    if side > best_side {
                        best_side = side;
                        best = (fs, short, column);
                    }
                }
                fs -= 1.0;
            }
        }
        best
    };
    let (legend_size, short, legend_column) = chosen;
    let mut legend_w = 0.0f32;
    let mut legend_rows = 0usize;
    let mut legend_texts = Vec::new();
    if kind == DrawKind::Top {
        let names = if short { &names_short } else { &names_full };
        for (i, e) in entries.iter().enumerate() {
            let Some(e) = e else { continue };
            let name = ui.painter().layout_no_wrap(
                names[i].to_string(),
                egui::FontId::proportional(legend_size),
                palette.text,
            );
            let text = format_value(&value_parts(ids[i], &format!("{e:.1}"), "°"));
            let val = ui.painter().layout_no_wrap(
                text,
                egui::FontId::proportional(legend_size),
                palette.strong,
            );
            legend_w = legend_w.max(16.0 + name.size().x + TEXT_GAP + val.size().x + 8.0);
            legend_texts.push((name, val));
            legend_rows += 1;
        }
    }
    let note = ui.painter().layout_no_wrap(
        "angles enlarged".to_string(),
        egui::FontId::proportional((legend_size * 0.8).max(12.0)),
        palette.muted,
    );
    let t = TextSizes {
        title: title.size(),
        value: value_galley.as_ref().map(|g| g.size()),
        legend_size,
        legend_w: (legend_w + 18.0).max(60.0),
        legend_rows,
        legend_column,
        note: note.size(),
    };
    let bands = bands_for(rect, kind, &t);
    #[cfg(test)]
    DRAW_RECTS.with(|r| {
        let mut legend_parts = Vec::new();
        for (row, (name, val)) in bands.legend.iter().zip(legend_texts.iter()) {
            legend_parts.push((
                egui::Rect::from_min_size(
                    egui::pos2(row.min.x + 16.0, row.center().y - name.size().y / 2.0),
                    name.size(),
                ),
                egui::Rect::from_min_size(
                    egui::pos2(
                        row.max.x - val.size().x,
                        row.center().y - val.size().y / 2.0,
                    ),
                    val.size(),
                ),
            ));
        }
        r.borrow_mut().push(CardRects {
            card: rect,
            title: bands.title,
            title_w: title.size().x,
            value: bands.value,
            legend: bands.legend.clone(),
            legend_parts,
            note: bands.note,
            picture: bands.picture,
        })
    });
    ui.painter().galley(bands.title.min, title, palette.muted);
    if let (Some(g), Some(r)) = (value_galley, bands.value) {
        ui.painter().galley(r.min, g, palette.strong);
    }
    if let Some(n) = bands.note {
        ui.painter().galley(n.min, note, palette.muted);
    }
    match kind {
        DrawKind::Side => side_picture(ui, bands.picture, s, flight),
        DrawKind::Top => top_picture(
            ui,
            &bands,
            &legend_texts,
            &entries,
            &palette,
            legend_size,
            s,
            flight,
        ),
        DrawKind::Spin => spin_picture(ui, bands.picture, s, value_size),
    }
}

/// The launch angle from the side, in its picture band: the ground line, the
/// ball, the dashed reference and the ray at the true angle — and, with the
/// flight line on, the flight itself at true proportions, one scale for both
/// axes, starting at the ball along the arrow and cut at the frame edge. The
/// arrow and the line share the true launch angle, so the line leaves the
/// ball exactly along the arrow.
fn side_picture(ui: &egui::Ui, picture: egui::Rect, s: &ShotRecord, flight: bool) {
    let palette = theme::Palette::of(ui.ctx());
    if flight {
        if let Some(pts) = side_flight_points(s, picture) {
            dashed_polyline(ui.painter(), &pts, palette.muted);
        }
    }
    let g = side_geometry(picture, s.vla);
    ui.painter().line(
        vec![g.ground.0, g.ground.1],
        egui::Stroke::new(2.0_f32, palette.muted),
    );
    dashed_line(ui.painter(), g.reference.0, g.reference.1, palette.muted);
    ui.painter().circle_filled(g.ball, 6.0, palette.text);
    ui.painter().line(
        vec![g.line.0, g.line.1],
        egui::Stroke::new(3.5_f32, palette.good),
    );
    arrow_head(ui.painter(), g.line.0, g.line.1, palette.good, 12.0);
}

/// The top view's flight line: from the ball, starting along the launch
/// direction — enlarged like the measured arrows ([`ANGLE_ENLARGE`]), so it
/// leaves the ball in line with the Direction arrow — the shot's measured
/// path when it carries one, else the trajectory model's estimate bending to
/// the side the spin axis points at. Right positive, the app's proven
/// convention; the drivers' own signs are already in it. The bend is at the
/// line's yards-to-px scale and enlarged by the same factor as the arrow, so
/// the whole line reads against the enlarged drawing; the card keeps its
/// "angles enlarged" note.
/// The line stops at the picture's edge: it never leaves the drawing.
fn flight_top(
    painter: &egui::Painter,
    picture: egui::Rect,
    ball: egui::Pos2,
    vroom: f32,
    s: &ShotRecord,
    palette: &theme::Palette,
) {
    let Some(pts) = top_curve_points(s, ball, picture, vroom) else {
        return;
    };
    dashed_polyline(painter, &pts, palette.muted);
}

/// The top view's flight line as screen points, or `None` when there is no
/// path to draw: the shot's measured path when it carries one — measured, it
/// needs no spin gate — else the estimate with its own gates, spin included.
/// See [`flight_top`].
fn top_curve_points(
    s: &ShotRecord,
    ball: egui::Pos2,
    picture: egui::Rect,
    vroom: f32,
) -> Option<Vec<egui::Pos2>> {
    // The measured path when the shot carries one; else the estimate, gates
    // and all: spin must be measured, and the flight conditions must fly.
    let (sampled, carry) = match measured_points(s) {
        Some((mut pts, carry)) => {
            // The arrow already carries the launch direction and the
            // estimate's lateral starts flat, so the estimate's line leaves
            // the ball exactly along the arrow. The measured path carries
            // its own launch direction as real sideways movement: drawn as
            // it is, the line would leave at the arrow's angle plus its own
            // — twice over. The drawn bend is therefore the deviation from
            // the path's own launch line: subtract its initial sideways
            // slope, and the line leaves along the arrow like the estimate's
            // and the bend reads against the spin axis as the estimate's.
            let k = if pts.len() > 1 && pts[1].0 > pts[0].0 {
                let k = (pts[1].2 - pts[0].2) / (pts[1].0 - pts[0].0);
                if k.is_finite() {
                    k
                } else {
                    0.0
                }
            } else {
                0.0
            };
            for p in pts.iter_mut() {
                p.2 -= k * p.0;
            }
            (pts, carry)
        }
        None => {
            if s.spin_rate <= 0.0 || !s.spin_rate.is_finite() {
                return None;
            }
            let flight = crate::ball_flight::flight(s.ball_speed, s.vla, s.spin_rate, s.spin_axis)?;
            resample(&flight.path, s.carry)?
        }
    };
    // The start: the launch direction, enlarged exactly like the arrows, so
    // the line leaves the ball in line with the Direction arrow.
    let start = enlarged_angle(s.hla);
    let (sin0, cos0) = start.to_radians().sin_cos();
    let dir = egui::vec2(sin0 as f32, -cos0 as f32);
    let perp = egui::vec2(cos0 as f32, sin0 as f32);
    // One yards-to-px scale for the forward room; the sideways offset is the
    // path's lateral at the same scale, enlarged by the arrow's factor. The
    // lateral already carries the direction: right positive, the app's axis
    // convention — the measured path's too.
    let fwd = vroom as f64 / carry;
    let lat = fwd * ANGLE_ENLARGE;
    let pts: Vec<egui::Pos2> = sampled
        .iter()
        .map(|&(x, _, z)| {
            egui::pos2(
                ball.x + (dir.x as f64 * x * fwd + perp.x as f64 * z * lat) as f32,
                ball.y + (dir.y as f64 * x * fwd + perp.y as f64 * z * lat) as f32,
            )
        })
        .collect();
    let inner = picture.shrink(4.0);
    clip_to_rect(&pts, inner).filter(|p| p.len() >= 2)
}

/// The side view's flight line as screen points: the shot's measured path
/// when it carries one, else the model's, on one uniform scale — the
/// measured carry when the unit measured one, else the path's own — over the
/// room the launch arrow uses, never squeezed per-axis to the frame. A
/// flight longer than the card is cut at the frame edge.
fn side_flight_points(s: &ShotRecord, picture: egui::Rect) -> Option<Vec<egui::Pos2>> {
    let (pts, carry) = match measured_points(s) {
        Some(measured) => measured,
        None => {
            let flight = crate::ball_flight::flight(s.ball_speed, s.vla, s.spin_rate, s.spin_axis)?;
            resample(&flight.path, s.carry)?
        }
    };
    let ground_y = picture.max.y - 16.0;
    let ball = egui::pos2(picture.min.x + 56.0, ground_y - 6.0);
    let room = (picture.width() - 70.0).max(10.0);
    let scale = room as f64 / carry;
    let screen: Vec<egui::Pos2> = pts
        .iter()
        .map(|&(x, y, _)| egui::Pos2::new(ball.x + (x * scale) as f32, ball.y - (y * scale) as f32))
        .collect();
    let inner = picture.shrink(2.0);
    clip_to_rect(&screen, inner)
}

/// One point of the model's path: forward, up, sideways, in yards.
type FlightPt = (f64, f64, f64);

/// How finely [`measured_points`] samples the unit's polynomials before the
/// dashes are resampled: fine enough that a fast bend keeps its shape.
const MEASURED_SAMPLES: usize = 128;

/// The shot's measured flight path as points (forward, up, sideways-right in
/// yards), resampled like the model's, with the carry the line is scaled to —
/// or `None` when the shot carries no usable path: no trace stored, one that
/// did not parse, or one with no length. The unit's trace runs in device
/// coordinates with its own sign and offsets — [`crate::flight_path`] holds
/// the conversion and the verification behind it — and the result starts at
/// the origin like the model's, so both views draw it the same way.
fn measured_points(s: &ShotRecord) -> Option<(Vec<FlightPt>, f64)> {
    let pts = s.flight_path.as_ref()?.points(MEASURED_SAMPLES);
    resample(&pts, s.carry)
}

/// The flight path resampled to about [`FLIGHT_STEPS`] points, dashes even
/// on every shot, with the carry the line is scaled to — the measured one
/// when the unit measured a positive carry, else the path's own — or `None`
/// when the flight cannot be scaled.
fn resample(path: &[FlightPt], measured: Option<f64>) -> Option<(Vec<FlightPt>, f64)> {
    let end_x = path.last().map(|p| p.0)?;
    if !end_x.is_finite() || end_x <= 0.0 {
        return None;
    }
    let carry = match measured {
        Some(c) if c.is_finite() && c > 0.0 => c,
        _ => end_x,
    };
    let step = (path.len() / FLIGHT_STEPS).max(1);
    let mut out: Vec<(f64, f64, f64)> = path.iter().step_by(step).copied().collect();
    if out.last() != path.last() {
        out.push(*path.last().unwrap());
    }
    Some((out, carry))
}

/// The polyline up to where it leaves `rect`: the point where the crossing
/// segment meets the edge is kept and the rest dropped — a line cut at the
/// frame edge, never shrunk to fit it.
fn clip_to_rect(pts: &[egui::Pos2], rect: egui::Rect) -> Option<Vec<egui::Pos2>> {
    let mut out: Vec<egui::Pos2> = Vec::new();
    for &p in pts {
        if rect.contains(p) {
            out.push(p);
            continue;
        }
        // The first point outside: keep the edge where the segment from the
        // last inside point crosses it, then stop.
        if let Some(&q) = out.last() {
            out.push(exit_point(q, p, rect)?);
        }
        return (!out.is_empty()).then_some(out);
    }
    (!out.is_empty()).then_some(out)
}

/// Where the segment from `from` (inside) to `to` (outside) leaves `rect`.
fn exit_point(from: egui::Pos2, to: egui::Pos2, rect: egui::Rect) -> Option<egui::Pos2> {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let mut t = 1.0_f32;
    if dx > 0.0 {
        t = t.min((rect.max.x - from.x) / dx);
    }
    if dx < 0.0 {
        t = t.min((rect.min.x - from.x) / dx);
    }
    if dy > 0.0 {
        t = t.min((rect.max.y - from.y) / dy);
    }
    if dy < 0.0 {
        t = t.min((rect.min.y - from.y) / dy);
    }
    if !t.is_finite() || t < 0.0 {
        return None;
    }
    Some(egui::Pos2::new(from.x + dx * t, from.y + dy * t))
}

/// A smooth line in dashes: the polyline walked by arc length, so a curve
/// dashes like a straight line does — every `DASH` px drawn, every `GAP` px
/// left out, the phase carried across the corners.
fn dashed_polyline(painter: &egui::Painter, points: &[egui::Pos2], color: egui::Color32) {
    const DASH: f32 = 6.0;
    const GAP: f32 = 4.0;
    const CYCLE: f32 = DASH + GAP;
    if points.len() < 2 {
        return;
    }
    let stroke = egui::Stroke::new(2.0_f32, color);
    let mut phase = 0.0;
    for pair in points.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let seg = (to - from).length();
        if seg < 1e-3 {
            continue;
        }
        let mut t = 0.0;
        while t < seg {
            let in_cycle = (phase + t) % CYCLE;
            let drawing = in_cycle < DASH;
            // How much of the segment this state lasts.
            let until = if drawing {
                DASH - in_cycle
            } else {
                CYCLE - in_cycle
            };
            let step = until.min(seg - t);
            if drawing {
                painter.line(
                    vec![from.lerp(to, t / seg), from.lerp(to, (t + step) / seg)],
                    stroke,
                );
            }
            t += step;
        }
        phase = (phase + seg) % CYCLE;
    }
}

struct SideGeom {
    ground: (egui::Pos2, egui::Pos2),
    ball: egui::Pos2,
    /// The dashed reference horizontal from the ball.
    reference: (egui::Pos2, egui::Pos2),
    /// The launch ray, at the true angle.
    line: (egui::Pos2, egui::Pos2),
}

fn side_geometry(picture: egui::Rect, vla: f64) -> SideGeom {
    let ground_y = picture.max.y - 16.0;
    let ground = (
        egui::pos2(picture.min.x + 8.0, ground_y),
        egui::pos2(picture.max.x - 8.0, ground_y),
    );
    let ball = egui::pos2(picture.min.x + 56.0, ground_y - 6.0);
    let (sin, cos) = vla.to_radians().sin_cos();
    let sin = sin.abs().max(0.08) as f32;
    let cos = cos.abs().max(0.08) as f32;
    // Long enough to stay in the picture at any angle: up the room above the
    // ball, or — for a negative launch angle — down to just above the floor.
    let len = (if vla >= 0.0 {
        ((picture.width() - 70.0) / cos).min((ground_y - picture.min.y - 10.0) / sin)
    } else {
        ((picture.width() - 70.0) / cos).min((picture.max.y - 10.0 - ball.y) / sin)
    })
    .max(16.0);
    SideGeom {
        ground,
        ball,
        reference: (ball, egui::pos2(picture.max.x - 8.0, ball.y)),
        line: (ball, angled_point(ball, len, vla, false)),
    }
}

/// The direction with club path and face from above, in its picture band,
/// and the legend rows in theirs: swatch, name, a clear gap, the value as
/// the cards read it — all inside the card. `flight` is already gated by
/// [`FLIGHT_LINE_ENABLED`], so no line rides here when it is off.
#[allow(clippy::too_many_arguments)]
fn top_picture(
    ui: &egui::Ui,
    bands: &Bands,
    legend_texts: &[(std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>)],
    entries: &[Option<f64>],
    palette: &theme::Palette,
    legend_size: f32,
    s: &ShotRecord,
    flight: bool,
) {
    let picture = bands.picture;
    let colors = [palette.text, palette.good, palette.error];
    let ball = egui::pos2(picture.center().x, picture.max.y - 26.0);
    let vroom = (picture.height() - 40.0).max(12.0);
    let lroom = (ball.x - picture.min.x - 8.0).max(6.0);
    let rroom = (picture.max.x - 8.0 - ball.x).max(6.0);
    dashed_line(
        ui.painter(),
        ball,
        egui::pos2(ball.x, picture.min.y),
        palette.muted,
    );
    if flight {
        flight_top(ui.painter(), picture, ball, vroom, s, palette);
    }
    // Never an arrow without its legend row: the rows are the limit.
    let measured = entries
        .iter()
        .enumerate()
        .filter_map(|(i, v)| v.as_ref().map(|v| (i, v)));
    for (i, value) in measured.take(bands.legend.len()) {
        // Staggered lengths so close angles keep their own arrows.
        let frac = [1.0_f32, 0.8, 0.58][i.min(2)];
        let drawn = enlarged_angle(*value);
        let (sin, cos) = drawn.to_radians().sin_cos();
        let sin = sin.abs().max(0.05) as f32;
        let cos = cos.abs().max(0.05) as f32;
        let len = (vroom / cos).min(lroom / sin).min(rroom / sin).max(10.0) * frac;
        let to = angled_point(ball, len, drawn, true);
        ui.painter()
            .line(vec![ball, to], egui::Stroke::new(3.5_f32, colors[i]));
        arrow_head(ui.painter(), ball, to, colors[i], 12.0);
    }
    ui.painter().circle_filled(ball, 6.0, palette.text);
    // The legend rows: swatch, name, the value right-aligned with a clear
    // gap between them.
    let mut row = 0;
    for (i, value) in entries.iter().enumerate() {
        let Some(_) = value else { continue };
        let Some(lr) = bands.legend.get(row) else {
            break;
        };
        let mid_y = lr.center().y;
        ui.painter().line(
            vec![
                egui::pos2(lr.min.x, mid_y),
                egui::pos2(lr.min.x + 12.0, mid_y),
            ],
            egui::Stroke::new(4.0_f32, colors[i]),
        );
        if let Some((name, val)) = legend_texts.get(row) {
            ui.painter().galley(
                egui::pos2(lr.min.x + 16.0, lr.center().y - name.size().y / 2.0),
                name.clone(),
                colors[i],
            );
            ui.painter().galley(
                egui::pos2(lr.max.x - val.size().x, lr.center().y - val.size().y / 2.0),
                val.clone(),
                palette.strong,
            );
        }
        row += 1;
    }
    let _ = legend_size;
}

/// The spin axis on the ball, in its picture band: a full line through the
/// ball's centre reaching both sides of the card, tilted so the end the ball
/// curves to sits lower, and the curve's letter on the side it curves to.
fn spin_picture(ui: &egui::Ui, picture: egui::Rect, s: &ShotRecord, value_size: f32) {
    let palette = theme::Palette::of(ui.ctx());
    let letter_size = (value_size * 0.7).clamp(14.0, 26.0);
    let letter = ui.painter().layout_no_wrap(
        "R".to_string(),
        egui::FontId::proportional(letter_size),
        palette.strong,
    );
    let g = spin_geometry(picture, s.spin_axis, letter.size());
    ui.painter().circle(
        g.center,
        g.radius,
        theme::transparent(),
        egui::Stroke::new(2.0_f32, palette.muted),
    );
    ui.painter().line(
        vec![g.line.0, g.line.1],
        egui::Stroke::new(3.5_f32, palette.good),
    );
    ui.painter().circle_filled(g.center, 5.0, palette.text);
    if let Some((rect, text)) = g.letter {
        let galley = ui.painter().layout_no_wrap(
            text.to_string(),
            egui::FontId::proportional(letter_size),
            palette.strong,
        );
        ui.painter().galley(rect.min, galley, palette.strong);
    }
}

struct SpinGeom {
    center: egui::Pos2,
    radius: f32,
    /// The full axis line through the centre.
    line: (egui::Pos2, egui::Pos2),
    /// The curve's letter and its rect, on the side the ball curves to.
    letter: Option<(egui::Rect, char)>,
}

/// The screen tilt of the stored axis: positive (the ball curves right, the
/// app's proven convention) puts the right end lower; the screen's y grows
/// down, so the direction is `(cos, sin)` with no flip.
fn spin_geometry(picture: egui::Rect, axis: f64, letter: egui::Vec2) -> SpinGeom {
    let center = picture.center();
    let th = axis.to_radians();
    let d = egui::vec2(th.cos() as f32, th.sin() as f32);
    let half = egui::vec2(picture.width() / 2.0, picture.height() / 2.0);
    let len = (half.x / d.x.abs().max(1e-3))
        .min(half.y / d.y.abs().max(1e-3))
        .max(8.0);
    let radius = (picture.height() * 0.30)
        .min((picture.width() * 0.5 - letter.x - 16.0).max(10.0))
        .max(10.0);
    // The letter sits clear of the axis line — above it where there is room,
    // below it where not — never on top of it.
    let letter_rect = if axis > 0.05 || axis < -0.05 {
        let right = axis > 0.05;
        let x_edge = if right {
            picture.max.x - 6.0 - letter.x
        } else {
            picture.min.x + 6.0
        };
        let slope = d.y / d.x.abs().max(1e-3) * d.x.signum();
        let line_y = center.y + slope * (x_edge + letter.x / 2.0 - center.x);
        let mut y = line_y - letter.y - 4.0;
        if y < picture.min.y + 2.0 {
            y = (line_y + 4.0).min(picture.max.y - letter.y - 2.0);
        }
        Some((
            egui::Rect::from_min_size(egui::pos2(x_edge, y), letter),
            if right { 'R' } else { 'L' },
        ))
    } else {
        None
    };
    SpinGeom {
        center,
        radius,
        line: (center - d * len * 0.96, center + d * len * 0.96),
        letter: letter_rect,
    }
}

/// A filled arrowhead at `to`, pointing along `from -> to`.
fn arrow_head(
    painter: &egui::Painter,
    from: egui::Pos2,
    to: egui::Pos2,
    color: egui::Color32,
    size: f32,
) {
    let dir = (to - from).normalized();
    let side = egui::vec2(-dir.y, dir.x);
    let a = to - dir * size + side * (size * 0.55);
    let b = to - dir * size - side * (size * 0.55);
    painter.add(egui::Shape::convex_polygon(
        vec![to, a, b],
        color,
        egui::Stroke::NONE,
    ));
}

/// A line in dashes, so a reference line never reads as a measured one.
fn dashed_line(painter: &egui::Painter, from: egui::Pos2, to: egui::Pos2, color: egui::Color32) {
    const DASHES: usize = 8;
    for i in (0..DASHES).step_by(2) {
        let a = from.lerp(to, i as f32 / DASHES as f32);
        let b = from.lerp(to, (i + 1) as f32 / DASHES as f32);
        painter.line(vec![a, b], egui::Stroke::new(1.0_f32, color));
    }
}

/// The end of a line of `length` px from `center`, `degrees` off the
/// reference direction, on screen (y grows down). `up` picks the reference:
/// `true` is up the screen (the top view's target line), `false` is to the
/// right (the side view's range line). Positive `degrees` turn right resp.
/// up — the measured angles' own direction.
fn angled_point(center: egui::Pos2, length: f32, degrees: f64, up: bool) -> egui::Pos2 {
    let (sin, cos) = degrees.to_radians().sin_cos();
    if up {
        // 0° straight up; positive turns right.
        egui::pos2(
            center.x + length * sin as f32,
            center.y - length * cos as f32,
        )
    } else {
        // 0° to the right; positive turns up.
        egui::pos2(
            center.x + length * cos as f32,
            center.y - length * sin as f32,
        )
    }
}

/// The drawn angle: enlarged by [`ANGLE_ENLARGE`] so a small angle is
/// visible, capped so a large one still fits the card.
fn enlarged_angle(deg: f64) -> f64 {
    (deg * ANGLE_ENLARGE).clamp(-DRAWN_ANGLE_MAX, DRAWN_ANGLE_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(kind: DrawKind, legend_w: f32, rows: usize) -> TextSizes {
        TextSizes {
            title: egui::vec2(120.0, 16.0),
            value: match kind {
                DrawKind::Top => None,
                _ => Some(egui::vec2(64.0, 24.0)),
            },
            legend_size: 14.0,
            legend_w,
            legend_rows: rows,
            legend_column: false,
            note: egui::vec2(84.0, 12.0),
        }
    }

    /// Every reserved rect stays inside its card and clear of the others, at
    /// the card sizes the plans leave — the old test checked synthetic label
    /// rects against arrows, never the real bands against the real card.
    #[test]
    fn the_bands_stay_inside_the_card_and_apart() {
        let cards = [
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(150.0, 110.0)),
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(195.0, 150.0)),
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(240.0, 180.0)),
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(420.0, 300.0)),
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(950.0, 370.0)),
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(420.0, 630.0)),
        ];
        for kind in [DrawKind::Side, DrawKind::Top, DrawKind::Spin] {
            for card in cards {
                for legend_w in [70.0, 120.0, 200.0] {
                    for rows in [1usize, 3] {
                        let t = sizes(kind, legend_w, rows);
                        let b = bands_for(card, kind, &t);
                        let mut all: Vec<egui::Rect> = vec![b.title, b.picture];
                        all.extend(b.legend.iter().copied());
                        if let Some(v) = b.value {
                            all.push(v);
                        }
                        if let Some(n) = b.note {
                            all.push(n);
                        }
                        for r in &all {
                            assert!(
                                card.contains_rect(*r),
                                "{kind:?} band {r:?} leaves the card {card:?}"
                            );
                        }
                        for i in 0..all.len() {
                            for j in i + 1..all.len() {
                                assert!(
                                    !all[i].intersects(all[j]),
                                    "{kind:?} bands overlap at {card:?}: {:?} vs {:?}",
                                    all[i],
                                    all[j]
                                );
                            }
                        }
                        assert!(
                            b.picture.height() >= 20.0,
                            "{kind:?} picture too short at {card:?}: {:?}",
                            b.picture
                        );
                    }
                }
            }
        }
    }

    /// The plan is the split whose pictures come out largest: a wide short
    /// area goes side by side, a tall narrow one stacks, and cramped areas
    /// show fewer, bigger drawings.
    #[test]
    fn the_plan_gives_the_biggest_picture() {
        assert_eq!(plan_for(950.0, 370.0, 3), Plan::Row(3));
        assert_eq!(plan_for(480.0, 300.0, 3), Plan::Row(3));
        assert_eq!(plan_for(420.0, 630.0, 3), Plan::TwoCol(3));
        assert_eq!(plan_for(195.0, 470.0, 3).plan_count(), 2);
        assert_eq!(plan_for(200.0, 180.0, 3).plan_count(), 1);
    }

    /// The cards fill their area to every edge, apart by exactly the gap and
    /// never on top of each other, whatever the split.
    #[test]
    fn the_cards_fill_their_area() {
        let area = egui::Rect::from_min_size(egui::pos2(796.0, 92.0), egui::vec2(628.0, 243.0));
        for n in 1..=3usize {
            for per_row in 1..=3usize {
                let cards = card_rects(area, n, per_row, 10.0);
                assert_eq!(cards.len(), n);
                let mut covered = 0.0;
                let mut bounds = egui::Rect::NOTHING;
                for (i, a) in cards.iter().enumerate() {
                    assert!(
                        area.expand(0.1).contains_rect(*a),
                        "{n}/{per_row}: {a:?} leaves"
                    );
                    bounds = bounds.union(*a);
                    covered += a.area();
                    for b in &cards[i + 1..] {
                        assert!(
                            !a.expand(4.9).intersects(b.expand(4.9)),
                            "{n}/{per_row} gap"
                        );
                    }
                }
                assert!(
                    (bounds.max - area.max).length() < 0.5,
                    "{n}/{per_row}: {bounds:?}"
                );
                assert!(
                    covered > area.area() * 0.85,
                    "{n}/{per_row}: holes in the area"
                );
            }
        }
    }

    /// A planned card never drops below the useful minimums.
    #[test]
    fn the_plan_keeps_every_drawing_useful() {
        for w in [220.0, 320.0, 480.0, 630.0, 1272.0] {
            for h in [150.0, 200.0, 300.0, 500.0, 700.0] {
                for count in [1, 2, 3] {
                    let plan = plan_for(w, h, count);
                    let (cw, ch) = card_size(plan, w, h).expect("a plan fits its area");
                    assert!(
                        ch >= MIN_DRAW_H - 0.01,
                        "plan {plan:?} at {w}x{h} too short"
                    );
                    assert!(
                        cw >= MIN_DRAW_W - 0.01 || ch >= MIN_DRAW_H,
                        "plan {plan:?} card too narrow at {w}x{h}"
                    );
                    assert!(plan.plan_count() <= count, "a plan never adds drawings");
                }
            }
        }
    }

    /// The spin axis's drawn tilt and its letter agree: the ball curving
    /// right (a positive axis, the proven convention) sits with its right
    /// end lower and an R on the right; negative the other way; zero level.
    #[test]
    fn the_spin_tilt_matches_its_letter() {
        let picture = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 160.0));
        for axis in [25.0_f64, 0.3, -0.3, -25.0] {
            let g = spin_geometry(picture, axis, egui::vec2(10.0, 16.0));
            let (a, b) = g.line;
            let (right, left) = if a.x > b.x { (a, b) } else { (b, a) };
            match g.letter {
                Some((_, 'R')) => assert!(
                    right.y > left.y,
                    "a right curve puts its right end lower: {axis}"
                ),
                Some((_, 'L')) => assert!(
                    left.y > right.y,
                    "a left curve puts its left end lower: {axis}"
                ),
                other => panic!("unexpected letter {other:?} at {axis}"),
            }
            // The letter's rect stays inside the picture, clear of the ball.
            let (rect, _) = g.letter.unwrap();
            assert!(picture.contains_rect(rect));
        }
        let zero = spin_geometry(picture, 0.0, egui::vec2(10.0, 16.0));
        let (a, b) = zero.line;
        assert!((a.y - b.y).abs() < 0.01, "zero tilt is level");
        assert!(zero.letter.is_none(), "zero has no letter");
    }

    /// The drawings' geometry: 0° along the reference, positive turns right
    /// (top view) resp. up (side view), and the screen's y grows down.
    #[test]
    fn angled_points_turn_the_right_way() {
        let center = egui::pos2(100.0, 200.0);
        // Top view: up is -y.
        assert_eq!(
            angled_point(center, 50.0, 0.0, true),
            egui::pos2(100.0, 150.0)
        );
        let right = angled_point(center, 50.0, 90.0, true);
        assert!((right.x - 150.0).abs() < 1e-3 && (right.y - 200.0).abs() < 1e-3);
        let left = angled_point(center, 50.0, -90.0, true);
        assert!((left.x - 50.0).abs() < 1e-3 && (left.y - 200.0).abs() < 1e-3);
        // Side view: right is +x, up is -y.
        let straight = angled_point(center, 50.0, 0.0, false);
        assert_eq!(straight, egui::pos2(150.0, 200.0));
        let up = angled_point(center, 50.0, 45.0, false);
        assert!((up.x - (100.0 + 50.0 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-3);
        assert!((up.y - (200.0 - 50.0 * std::f32::consts::FRAC_1_SQRT_2)).abs() < 1e-3);
    }

    /// The estimated line's shot: a flying driver, with the spin axis as
    /// given. The record's other fields stay at their defaults.
    fn flying_shot(axis: f64) -> ShotRecord {
        ShotRecord {
            ball_speed: 150.0,
            vla: 12.0,
            spin_rate: 2500.0,
            spin_axis: axis,
            hla: 0.0,
            ..Default::default()
        }
    }

    fn test_picture() -> (egui::Rect, egui::Pos2) {
        let picture = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 160.0));
        (picture, egui::pos2(100.0, 134.0))
    }

    /// The top view's estimated line: it starts at the ball exactly along
    /// the drawn (enlarged) direction arrow, curves to the side the spin
    /// axis points at — right positive, the app's convention — and never
    /// leaves the picture.
    #[test]
    fn the_top_line_starts_along_the_arrow_and_curves_to_the_axis_side() {
        let (picture, ball) = test_picture();
        let right = top_curve_points(&flying_shot(25.0), ball, picture, 120.0).unwrap();
        let left = top_curve_points(&flying_shot(-25.0), ball, picture, 120.0).unwrap();
        // Both start exactly at the ball and travel up the picture.
        assert_eq!(right.first(), Some(&ball));
        assert_eq!(left.first(), Some(&ball));
        assert!(right.last().unwrap().y < ball.y, "up the picture");
        // The right curve ends right of the ball, the left one left — and
        // mirrored about the ball's vertical.
        let (rx, ry) = (right.last().unwrap().x, right.last().unwrap().y);
        let (lx, ly) = (left.last().unwrap().x, left.last().unwrap().y);
        assert!(rx > ball.x, "a positive axis curves right: {rx}");
        assert!(lx < ball.x, "a negative axis curves left: {lx}");
        assert!((rx - ball.x - (ball.x - lx)).abs() < 0.5, "mirrored");
        assert!((ry - ly).abs() < 0.5, "the same reach");
        // The start runs exactly along the drawn arrow: a 10° direction is
        // drawn at 30°, and the line leaves at the drawn angle.
        let mut off = flying_shot(0.0);
        off.hla = 10.0;
        let pts = top_curve_points(&off, ball, picture, 120.0).unwrap();
        let a = (pts[1] - pts[0]).normalized();
        let drawn = 30.0_f64.to_radians();
        let want = egui::vec2(drawn.sin() as f32, -(drawn.cos() as f32));
        assert!(
            (a - want).length() < 0.02,
            "the line leaves along the arrow: {a:?} vs {want:?}"
        );
        // Inside the picture, every point.
        let inner = picture.shrink(4.0);
        for p in right.iter().chain(left.iter()).chain(pts.iter()) {
            assert!(inner.expand(0.5).contains(*p), "{p:?} leaves the picture");
        }
    }

    /// The side view's estimated line: one scale for both axes — true
    /// proportions, never squeezed per-axis to the frame — leaving the ball
    /// along the true launch angle, and cut at the frame edge when the
    /// flight is longer than the card.
    #[test]
    fn the_side_line_is_true_scale_and_cut_at_the_frame() {
        let picture = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(220.0, 140.0));
        let shot = flying_shot(0.0);
        let pts = side_flight_points(&shot, picture).unwrap();
        // It starts at the ball the side drawing uses.
        let ground_y = picture.max.y - 16.0;
        let ball = egui::pos2(picture.min.x + 56.0, ground_y - 6.0);
        assert_eq!(pts.first(), Some(&ball));
        // One scale for both axes: a point's screen offsets are its model
        // offsets times the same number (the room over the carry).
        let flight =
            crate::ball_flight::flight(shot.ball_speed, shot.vla, shot.spin_rate, shot.spin_axis)
                .unwrap();
        let (sampled, carry) = resample(&flight.path, None).unwrap();
        let scale = (picture.width() - 70.0) as f64 / carry;
        let mid = sampled.len() / 3;
        let (x, y, _) = sampled[mid];
        let expect = egui::pos2(ball.x + (x * scale) as f32, ball.y - (y * scale) as f32);
        assert!(
            (expect - pts[mid]).length() < 0.5,
            "not one scale: {:?} vs {expect:?}",
            pts[mid]
        );
        // The first segment leaves along the true launch angle, the same
        // angle as the arrow.
        let a = (pts[1] - pts[0]).normalized();
        let (sin, cos) = shot.vla.to_radians().sin_cos();
        let want = egui::vec2(cos as f32, -(sin as f32));
        assert!(
            (a - want).length() < 0.02,
            "the line leaves along the arrow: {a:?} vs {want:?}"
        );
        // A measured carry shorter than the model's makes the line run past
        // the card: it is cut at the edge, not squeezed into it.
        let mut short = flying_shot(0.0);
        short.carry = Some(60.0);
        let cut = side_flight_points(&short, picture).unwrap();
        let inner = picture.shrink(2.0);
        for p in &cut {
            assert!(inner.expand(0.5).contains(*p), "{p:?} leaves");
        }
        assert!(
            cut.last().unwrap().x > picture.max.x - 10.0,
            "cut at the right edge: {:?}",
            cut.last()
        );
    }

    /// The gates: a shot missing speed, launch angle or spin — or any of
    /// them out of the range the flight model flies in — draws no line.
    /// Nothing is invented for a shot that cannot fly.
    #[test]
    fn a_shot_that_cannot_fly_gets_no_line() {
        let (picture, ball) = test_picture();
        // No spin.
        let mut shot = flying_shot(25.0);
        shot.spin_rate = 0.0;
        assert!(top_curve_points(&shot, ball, picture, 120.0).is_none());
        // No speed, and no launch angle.
        shot.spin_rate = 2500.0;
        shot.ball_speed = 0.0;
        assert!(top_curve_points(&shot, ball, picture, 120.0).is_none());
        shot.ball_speed = 150.0;
        shot.vla = 0.0;
        assert!(top_curve_points(&shot, ball, picture, 120.0).is_none());
        // A shot that flies gets one.
        shot.vla = 12.0;
        assert!(top_curve_points(&shot, ball, picture, 120.0).is_some());
    }

    /// The switch is on, so the saved setting decides: a saved `true` draws
    /// the estimated line, a saved `false` (the default) draws nothing.
    #[test]
    fn the_saved_setting_decides_when_the_switch_is_on() {
        assert!(flight_line_shown(true), "a saved true draws the line");
        assert!(!flight_line_shown(false));
    }

    /// A shot with the unit's measured path: coefficients in yards as the
    /// struct holds them — the device's x drifts −1 yd/s, y rises 10 yd/s,
    /// z starts 5 yd out and runs 20 yd/s — over one second.
    fn measured_shot() -> ShotRecord {
        let mut shot = flying_shot(0.0);
        shot.flight_path = Some(crate::flight_path::FlightPath {
            x: [0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            y: [0.0, 10.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            z: [5.0, 20.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            duration_secs: 1.0,
        });
        shot
    }

    /// The side view draws the measured path: one scale for both axes (true
    /// proportions), starting at the ball, the carry the line scales to the
    /// measured one when the shot has it — exactly the points the path
    /// describes, on the room the arrow uses.
    #[test]
    fn the_side_view_draws_the_measured_path_at_true_proportions() {
        let picture = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 160.0));
        let shot = measured_shot();
        let pts = side_flight_points(&shot, picture).unwrap();
        // The ball the side drawing uses; room = width - 70; the path ends
        // 20 yd out and no carry is stored, so the scale is room/20.
        let ball = egui::pos2(picture.min.x + 56.0, picture.max.y - 16.0 - 6.0);
        let scale = (picture.width() - 70.0) as f64 / 20.0;
        assert_eq!(pts.first(), Some(&ball), "it starts at the ball");
        // The resampled points are every fourth sample of 129: sample i*4 is
        // at t = i/32 s, so forward = 20t and up = 10t, on the one scale.
        assert_eq!(pts.len(), 33);
        for (i, p) in pts.iter().enumerate() {
            let t = i as f64 / 32.0;
            let expect = egui::pos2(
                ball.x + (20.0 * t * scale) as f32,
                ball.y - (10.0 * t * scale) as f32,
            );
            assert!(
                (expect - *p).length() < 0.5,
                "sample {i}: {p:?} for {expect:?}"
            );
        }
        // The whole line is inside the picture, cut nowhere.
        let inner = picture.shrink(2.0);
        for p in &pts {
            assert!(inner.contains(*p), "{p:?} leaves the picture");
        }
    }

    /// The top view draws the measured path with the same construction the
    /// estimate uses: it starts at the ball exactly along the (enlarged)
    /// direction arrow — the drawn bend is the deviation from the path's own
    /// launch line — and the sideways offset is enlarged by the same factor
    /// as the arrow. The device's x runs opposite the app's right: a path
    /// bending to the device's +x draws to the LEFT.
    #[test]
    fn the_top_view_draws_the_measured_path_right_positive() {
        let (picture, ball) = test_picture();
        let vroom = 120.0;
        // The fixture with a bend: the device's x = -t + 0.5t² yd, so the
        // path leaves straight and bends to the device's +x — screen left.
        // y = 10t, z = 5 + 20t over one second.
        let mut bent = measured_shot();
        bent.flight_path.as_mut().unwrap().x = [0.0, -1.0, 0.5, 0.0, 0.0, 0.0, 0.0];
        let pts = top_curve_points(&bent, ball, picture, vroom).unwrap();
        assert_eq!(pts.first(), Some(&ball), "it starts at the ball");
        // No stored carry: the scale is vroom over the path's own 20 yd, and
        // the sideways deviation by ANGLE_ENLARGE more. The deviation from
        // the launch line is -0.5t² yd, so at t = i/32 s the point is
        // (ball.x - 9t², ball.y - 120t): it leaves along the arrow and
        // bends left.
        let scale = vroom as f64 / 20.0;
        assert_eq!(pts.len(), 33);
        for (i, p) in pts.iter().enumerate() {
            let t = i as f64 / 32.0;
            let expect = egui::pos2(
                ball.x - (0.5 * t * t * scale * ANGLE_ENLARGE) as f32,
                ball.y - (20.0 * t * scale) as f32,
            );
            assert!(
                (expect - *p).length() < 0.5,
                "sample {i}: {p:?} for {expect:?}"
            );
        }
        assert!(
            (pts[1].x - ball.x).abs() < 0.1,
            "it leaves along the arrow: {:?}",
            pts[1]
        );
        // The mirror: the device's x bending NEGATIVE draws right.
        let mut mirrored = bent;
        mirrored.flight_path.as_mut().unwrap().x = [0.0, -1.0, -0.5, 0.0, 0.0, 0.0, 0.0];
        let right = top_curve_points(&mirrored, ball, picture, vroom).unwrap();
        let last = *right.last().unwrap();
        assert!(
            last.x > ball.x,
            "a device +x bend draws left, -x draws right: {last:?} vs ball {:?}",
            ball
        );
        // Inside the picture, every point.
        let inner = picture.shrink(4.0);
        for p in pts.iter().chain(right.iter()) {
            assert!(inner.expand(0.5).contains(*p), "{p:?} leaves the picture");
        }
    }

    /// No measured path, or one with no length: the drawings fall back to
    /// the estimate, exactly what they drew before — same points, same
    /// gates (the top view's spin gate stays for the estimate).
    #[test]
    fn without_a_usable_measured_path_the_estimate_draws_as_before() {
        let (picture, ball) = test_picture();
        let plain = flying_shot(0.0);

        // A path that parses but does not fly (every coefficient zero) has
        // no length: the side and top views draw the estimate instead.
        let mut degenerate = flying_shot(0.0);
        degenerate.flight_path = Some(crate::flight_path::FlightPath {
            x: [0.0; 7],
            y: [0.0; 7],
            z: [0.0; 7],
            duration_secs: 1.0,
        });
        let side_plain = side_flight_points(&plain, picture).unwrap();
        let side_degenerate = side_flight_points(&degenerate, picture).unwrap();
        assert_eq!(side_plain, side_degenerate, "the estimate, unchanged");
        assert_eq!(
            top_curve_points(&plain, ball, picture, 120.0).unwrap(),
            top_curve_points(&degenerate, ball, picture, 120.0).unwrap(),
        );

        // The top view's estimate gate stays: no spin, no line — measured or
        // not. A shot with no path at all and no spin draws nothing.
        let mut no_spin = flying_shot(0.0);
        no_spin.spin_rate = 0.0;
        assert!(top_curve_points(&no_spin, ball, picture, 120.0).is_none());
        // With a measured path the line draws even without spin: the path
        // is the measurement, not a model that needs spin.
        let mut measured_no_spin = measured_shot();
        measured_no_spin.spin_rate = 0.0;
        assert!(
            top_curve_points(&measured_no_spin, ball, picture, 120.0).is_some(),
            "a measured path needs no spin gate"
        );
        assert!(side_flight_points(&measured_no_spin, picture).is_some());
    }
}
