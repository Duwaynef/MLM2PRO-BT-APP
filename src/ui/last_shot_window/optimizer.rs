//! The Shot Optimizer's rows in the Last Shot window's optimizer area (C2).
//!
//! Off by default: the window's default view is untouched until the checkbox
//! at the top of Customize turns the rows on and an area is placed on them.
//! Every number on a row comes from [`crate::shot_optimizer`], which holds
//! the reference tables and the clamping rules; this file draws them and
//! picks the numbers they compare: this shot, or the average of the session's
//! last shots with the same club.
//!
//! The look follows the design preview the user drew: a card with a header
//! (title, club pill, the This shot / Last 5 average switch), one row per
//! number — muted label, big value with its unit, the state word at the
//! right, a slim track with the green target band and a white marker, the
//! target under it — thin separators between the rows and one reference line
//! at the bottom. In a small slot the reference line becomes an info icon,
//! the target moves beside the state and the value shrinks; nothing overlaps.

use eframe::egui;

use crate::measurement::ShotRecord;
use crate::shot_optimizer::{Club, Inputs, State};
use crate::shot_store::StoredShot;
use crate::state::UiState;
use crate::ui::theme;

/// Which numbers the rows compare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    ThisShot,
    Average,
}

/// How much room one row gets: the target under its track, or beside the
/// state, and how big the value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Density {
    /// Target line under the track, big value.
    Full,
    /// Target on the label line beside the state, big value.
    InlineTarget,
    /// No target line, thinner track, smaller value.
    Small,
    /// No target line, thinnest track, smallest value.
    Tiny,
}

impl Density {
    /// The height one row of this density occupies, separators included, so
    /// the area can pick the densest layout whose five rows all fit.
    fn row_height(self) -> f32 {
        // Measured pitches (label line + track + separators), so the selector
        // picks a layout whose five rows really fit.
        match self {
            Density::Full => 104.0,
            Density::InlineTarget => 64.0,
            Density::Small => 48.0,
            Density::Tiny => 43.0,
        }
    }
}

// The band rectangles the last frame painted, so the fit test can check them
// without pixels: one per drawn row, in viewport coordinates.
#[cfg(test)]
thread_local! {
    pub(crate) static ROWS: std::cell::RefCell<Vec<egui::Rect>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Each row's label rect, track rect and the clip it was drawn under, so
    /// the fit test can assert a whole row is inside the visible rect (never a
    /// half row) without scrolling.
    pub(crate) static ROW_LABELS: std::cell::RefCell<Vec<(egui::Rect, egui::Rect, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The mode switch's two segment rects, so the fit test can assert their
    /// hit areas are whole and do not overlap (a one-click target).
    pub(crate) static SEGMENTS: std::cell::RefCell<Vec<(String, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The card's painted rect of the last draw — the frame as drawn, its
    /// border included, which grows past the slot when the content does not
    /// fit: the fit test checks it sits wholly inside the window.
    pub(crate) static CARD_RECT: std::cell::RefCell<Option<egui::Rect>> =
        const { std::cell::RefCell::new(None) };
}

/// The optimizer card's painted rect of the last draw, for the fit test.
#[cfg(test)]
pub fn last_card_rect() -> Option<egui::Rect> {
    CARD_RECT.with(|r| *r.borrow())
}

/// The card's title: "Shot Optimizer" with the club pill beside it. The
/// title shrinks a step in a narrow slot or a short one, wraps inside itself
/// when even that does not fit on one line, and the pill yields when the two
/// cannot share it — so the title line never grows past the card's own width
/// (the optimizer card in the narrowest column at 640x480) or past its
/// height (the 36 px band the Rows arrangement leaves at 960x560).
fn render_title(ui: &mut egui::Ui, shot: &StoredShot, palette: &theme::Palette) {
    let room = ui.available_width();
    // "Shot Optimizer" measures about 145 px at 18 pt bold and about 113 px
    // at 14 pt; the pill and its spacing about 63 px. The 18 pt line stands
    // about 31 px tall, so a short card carries the 14 pt one (about 25 px).
    let size = if room >= 208.0 && ui.available_height() >= 50.0 {
        18.0
    } else {
        14.0
    };
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::Label::new(egui::RichText::new("Shot Optimizer").strong().size(size))
                .wrap_mode(egui::TextWrapMode::Wrap),
        );
        if size == 18.0 || room >= 176.0 {
            theme::pill(ui, &shot.shot.club, palette.accent);
        }
    });
}

/// One half of the mode switch: its hit area, its test hook and its click.
fn switch_segment(
    ui: &mut egui::Ui,
    text: &str,
    on: bool,
    enabled: bool,
    palette: &theme::Palette,
    mode: &mut Mode,
) {
    let resp = ui
        .add_enabled_ui(enabled, |ui| segment(ui, text, on, palette))
        .inner;
    #[cfg(test)]
    SEGMENTS.with(|s| s.borrow_mut().push((text.to_string(), resp.rect)));
    if resp.clicked() {
        *mode = if text == "Last 5 average" {
            Mode::Average
        } else {
            Mode::ThisShot
        };
    }
}

/// One input number: a measurement above zero, or nothing. Zero is a missing
/// measurement or a misread, never a real zero.
fn pos(value: f64) -> Option<f32> {
    if value.is_finite() && value > 0.0 {
        Some(value as f32)
    } else {
        None
    }
}

/// The shot's own numbers as the optimizer's inputs.
pub fn inputs_of(record: &ShotRecord, club: Club) -> Inputs {
    Inputs {
        club,
        ball_speed: pos(record.ball_speed),
        club_speed: pos(record.club_speed),
        launch_angle: pos(record.vla),
        spin_rate: pos(record.spin_rate),
        attack: record
            .attack_angle
            .filter(|a| a.is_finite())
            .map(|a| a as f32),
        dynamic_loft: record
            .dynamic_loft
            .filter(|l| l.is_finite())
            .map(|l| l as f32),
        apex: record.apex.filter(|h| h.is_finite()).map(|h| h as f32),
    }
}

/// Whether a stored shot counts towards the average: the same club as the
/// shot on screen, in the same session, and measured well enough to average
/// (a putt is a club name the tables lack, a misread has no ball speed).
fn counts(stored: &StoredShot, club: Club, session: &str) -> bool {
    stored.session == session
        && Club::from_name(&stored.shot.club) == Some(club)
        && pos(stored.shot.ball_speed).is_some()
}

/// The average of the last five shots with the same club in one session —
/// `store` newest first — and how many went into it. Putts and misreads are
/// left out.
pub fn session_average(store: &[StoredShot], club: Club, session: &str) -> (Option<Inputs>, usize) {
    let picked: Vec<&ShotRecord> = store
        .iter()
        .filter(|stored| counts(stored, club, session))
        .take(5)
        .map(|stored| &stored.shot)
        .collect();
    let n = picked.len();
    if n == 0 {
        return (None, 0);
    }
    let mean = |pick: fn(&ShotRecord) -> Option<f64>| -> Option<f32> {
        let values: Vec<f64> = picked.iter().filter_map(|r| pick(r)).collect();
        if values.is_empty() {
            return None;
        }
        Some((values.iter().sum::<f64>() / values.len() as f64) as f32)
    };
    (
        Some(Inputs {
            club,
            ball_speed: mean(|r| pos(r.ball_speed).map(|v| v as f64)),
            club_speed: mean(|r| pos(r.club_speed).map(|v| v as f64)),
            launch_angle: mean(|r| pos(r.vla).map(|v| v as f64)),
            spin_rate: mean(|r| pos(r.spin_rate).map(|v| v as f64)),
            attack: mean(|r| r.attack_angle.filter(|a| a.is_finite())),
            dynamic_loft: mean(|r| r.dynamic_loft.filter(|l| l.is_finite())),
            apex: mean(|r| r.apex.filter(|h| h.is_finite())),
        }),
        n,
    )
}

/// The band's green and the off-target amber: the theme's own good and
/// warning colours, moved toward white or black until they read on the card,
/// so a custom theme really drives them and they stay legible in both forms.
fn good_color(p: &theme::Palette) -> egui::Color32 {
    theme::readable_on(p, p.good, p.card, 4.5)
}

fn off_color(p: &theme::Palette) -> egui::Color32 {
    theme::readable_on(p, p.warning, p.card, 4.5)
}

/// The marker's outline ring and core, chosen so the marker reads on the
/// track, on the band and off both in either theme.
fn marker_colors(p: &theme::Palette) -> (egui::Color32, egui::Color32) {
    // Ring on the card's own colour, core the theme's marker core (pure
    // white or black by the card's form), so the marker reads on the band
    // and the track in every theme.
    let core = theme::marker_core(p);
    (p.card, core)
}

/// The one reference line at the bottom of the area.
fn reference_line(club: Club) -> &'static str {
    match club {
        Club::Driver => {
            "Targets: the 2010 carry-optimised fitting chart for the driver's \
             ball speed and spin loft, the 2023 tour averages for the rest."
        }
        _ => "Targets: the 2023 tour averages, matched to your club speed.",
    }
}

/// The optimizer's area: the header with its switch, the five rows and the
/// reference line.
pub fn render_area(ui: &mut egui::Ui, ui_state: &UiState, shot: &StoredShot, mode: &mut Mode) {
    #[cfg(test)]
    {
        ROWS.with(|rows| rows.borrow_mut().clear());
        ROW_LABELS.with(|rows| rows.borrow_mut().clear());
        SEGMENTS.with(|rows| rows.borrow_mut().clear());
        CARD_RECT.with(|r| *r.borrow_mut() = None);
    }
    let palette = theme::Palette::of(ui.ctx());
    // A club the tables lack still gets the card and the header, so the area
    // never loses its frame; only the rows are replaced by the reason.
    let club = Club::from_name(&shot.shot.club);
    let (average, count) = match club {
        Some(c) => session_average(&ui_state.shot_store, c, &shot.session),
        None => (None, 0),
    };
    // With no session shots to average there is only this shot; the switch
    // keeps its places but the average side stays greyed.
    let showing_average = *mode == Mode::Average && average.is_some();
    let inputs = club.map(|c| {
        if showing_average {
            average.unwrap_or_else(|| inputs_of(&shot.shot, c))
        } else {
            inputs_of(&shot.shot, c)
        }
    });

    // The room left decides the density, in the order the user set: when the
    // rows stop fitting with the reference line under them, the line becomes
    // the header's info icon; when they still do not fit, the target moves to
    // the label line; then the target is hidden and the bars thin; then the
    // value shrinks. The five rows must stay whole — a slot too small for
    // even the densest layout scrolls rather than painting a half row.
    let outer = ui.available_height();
    let header_est = 34.0 + if showing_average { 21.0 } else { 0.0 };
    let body = (outer - 28.0 - header_est).max(0.0);
    let footer = club.is_some() && body >= 5.0 * Density::Full.row_height() + 26.0;
    // The card's own chrome — its margins and stroke, one or two header
    // lines (the switch drops below the title in a narrow area), the space
    // and the separator, the average's line — plus the notice that stands in
    // for rows that do not fit, which wraps to two lines in a narrow slot. A
    // slot below all of it carries the header alone at the tightest margins:
    // the frame is then smaller than the slot at every window size, so no
    // border is ever cut by the window's edge (the 640x480 cut), and the
    // switch and the rows — which would have nothing to act on in a slot
    // that small — give their room to the header.
    let wide = (ui.available_width() - 30.0) >= 430.0;
    let header_h = if wide { 28.0 } else { 58.0 };
    let avg_h = if showing_average { 21.0 } else { 0.0 };
    // The notice stands 45 px: its two lines in a narrow slot plus its space.
    let tight = outer < 30.0 + header_h + 13.0 + avg_h + 45.0;
    if tight {
        // A band thinner than the compact card's own chrome draws nothing —
        // the floor the video area keeps — instead of a frame the band cannot
        // hold (the 36 px band the Rows arrangement leaves at 960x560).
        if outer < 44.0 {
            return;
        }
        let card = egui::Frame::new()
            .fill(palette.card)
            .stroke(egui::Stroke::new(1.0_f32, palette.border))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(egui::Margin::same(4));
        let _painted = card.show(ui, |ui| {
            render_title(ui, shot, &palette);
        });
        #[cfg(test)]
        CARD_RECT.with(|r| *r.borrow_mut() = Some(_painted.response.rect));
        return;
    }
    let card = egui::Frame::new()
        .fill(palette.card)
        .stroke(egui::Stroke::new(1.0_f32, palette.border))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::same(14));
    let _painted = card.show(ui, |ui| {
        // --- the header: title, club pill, the switch, the info icon ---
        // One line when the area is wide enough for it; in a narrow area the
        // switch drops to a line of its own, never sitting on the title.
        let wide = ui.available_width() >= 430.0;
        let header = |ui: &mut egui::Ui| render_title(ui, shot, &palette);
        let mut tail = |ui: &mut egui::Ui| {
            let room = ui.available_width();
            if room >= 180.0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !footer {
                        if let Some(c) = club {
                            // The icon stands only where the segments beside
                            // it also fit.
                            if room >= 240.0 {
                                ui.button(egui::RichText::new("i").size(12.0))
                                    .on_hover_text(reference_line(c));
                            }
                        }
                    }
                    switch_segment(
                        ui,
                        "Last 5 average",
                        showing_average,
                        average.is_some(),
                        &palette,
                        mode,
                    );
                    switch_segment(ui, "This shot", !showing_average, true, &palette, mode);
                });
            } else {
                // The segments do not fit side by side: one per line,
                // right-aligned, and the info icon yields — nothing to hover
                // in a slot that narrow.
                for (text, on, enabled) in [
                    ("Last 5 average", showing_average, average.is_some()),
                    ("This shot", !showing_average, true),
                ] {
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            switch_segment(ui, text, on, enabled, &palette, mode);
                        });
                    });
                }
            }
        };
        if wide {
            ui.horizontal(|ui| {
                header(ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tail(ui);
                });
            });
        } else {
            header(ui);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    tail(ui);
                });
            });
        }
        ui.add_space(4.0);
        ui.separator();
        let Some(inputs) = inputs else {
            // A club the tables lack: the reason in place of the rows, inside
            // the same card and header as every other state.
            ui.add_space(8.0);
            ui.weak("No reference for this club.");
            return;
        };
        if showing_average {
            ui.add_space(3.0);
            ui.weak(format!("Average of last {count} with this club"));
        }
        // --- the rows, at the densest layout whose five rows all fit ---
        let room = ui.available_height();
        let reserve = if footer { 26.0 } else { 0.0 };
        // The marker stands a little past the track and the five rows must
        // be whole inside the clip, so the room has to carry five pitches
        // plus the marker's reach — five pitches alone would slice the last
        // marker at the bottom edge.
        let reach = 8.0;
        let density = [
            Density::Full,
            Density::InlineTarget,
            Density::Small,
            Density::Tiny,
        ]
        .into_iter()
        .find(|d| room >= reserve + 5.0 * d.row_height() + reach);
        let Some(density) = density else {
            // Even the densest layout would paint a half row in this slot:
            // the area says so instead of slicing one, and paints no row.
            ui.add_space(8.0);
            ui.weak(
                egui::RichText::new("Make the Last Shot window larger to show all five rows.")
                    .size(12.0),
            );
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt("optimizer_rows")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (index, target) in crate::shot_optimizer::evaluate(&inputs).iter().enumerate() {
                    render_row(ui, target, density, &palette, index == 0);
                }
            });
        // --- the reference line, or nothing: the icon above says it ---
        if footer {
            if let Some(c) = club {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);
                ui.weak(egui::RichText::new(reference_line(c)).size(12.0));
            }
        }
    });
    #[cfg(test)]
    CARD_RECT.with(|r| *r.borrow_mut() = Some(_painted.response.rect));
}

/// One half of the mode switch: a segment of the rounded pair.
fn segment(ui: &mut egui::Ui, text: &str, on: bool, palette: &theme::Palette) -> egui::Response {
    let button = egui::Button::new(egui::RichText::new(text).size(12.5).color(if on {
        palette.on_accent
    } else {
        palette.muted
    }))
    .fill(if on {
        palette.accent
    } else {
        theme::transparent()
    })
    .corner_radius(egui::CornerRadius::same(6))
    .min_size(egui::vec2(0.0, 24.0));
    ui.add(button)
}

/// One row: the label and the value with the state at the right, the track
/// with its band and marker, and the target under it — or beside the state
/// when the row is narrow.
fn render_row(
    ui: &mut egui::Ui,
    target: &crate::shot_optimizer::Target,
    density: Density,
    palette: &theme::Palette,
    first: bool,
) {
    // A hairline between rows only where there is room for it; the doubled
    // separator and the extra gap were the room the five rows did not have.
    if !first {
        if density == Density::Full || density == Density::InlineTarget {
            ui.add_space(3.0);
            ui.separator();
            ui.add_space(3.0);
        } else if density == Density::Small {
            ui.add_space(2.0);
        }
        // Tiny gets none: at the densest layout the separators were a row's
        // worth of room the five rows did not have.
    }
    let value_size = match density {
        Density::Full | Density::InlineTarget => 26.0,
        Density::Small => 18.0,
        Density::Tiny => 15.0,
    };
    let track_h = match density {
        Density::Full | Density::InlineTarget => 10.0,
        Density::Small => 7.0,
        Density::Tiny => 4.0,
    };
    let mut label_rect = egui::Rect::NOTHING;
    ui.horizontal(|ui| {
        label_rect = ui
            .label(
                egui::RichText::new(target.label)
                    .color(palette.muted)
                    .size(13.0),
            )
            .on_hover_text(hover_text(target))
            .rect;
        ui.add_space(10.0);
        let current = match target.current {
            Some(value) => format_value(value, target.unit),
            None => "—".to_string(),
        };
        ui.label(egui::RichText::new(current).strong().size(value_size));
        if !target.unit.is_empty() {
            ui.label(
                egui::RichText::new(target.unit)
                    .color(palette.muted)
                    .size(12.0),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let color = match target.state {
                State::In => good_color(palette),
                State::Below | State::Above => off_color(palette),
                State::NoReference | State::NotMeasured => palette.muted,
            };
            if density == Density::InlineTarget {
                // The target on the label line beside the state.
                let target_text = target_text(target);
                ui.label(
                    egui::RichText::new(target_text)
                        .color(palette.muted)
                        .size(12.0),
                );
            }
            ui.colored_label(
                color,
                egui::RichText::new(target.state.word()).strong().size(13.0),
            );
        });
    });
    #[cfg(test)]
    let label_clip = ui.clip_rect();

    // The track: slim and rounded, the green band inside it, the marker
    // standing a little above and below.
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), track_h),
        egui::Sense::hover(),
    );
    #[cfg(test)]
    {
        ROWS.with(|rows| rows.borrow_mut().push(rect));
        ROW_LABELS.with(|rows| rows.borrow_mut().push((label_rect, rect, label_clip)));
    }
    let painter = ui.painter();
    // The track is the recessive inner groove, not the border: the border is
    // pushed up to 4.5:1 at Strong and pure at High, and a track that bright
    // with the level would outshine the green band it exists to frame. The
    // stripe stays within ~1.2:1 of the card at every level and theme.
    painter.rect_filled(rect, egui::CornerRadius::same(5), palette.stripe);
    match (target.green, target.current) {
        (Some(green), current) => {
            let x = |value: f32| {
                let (lo, hi) = target.scale;
                let f = ((value - lo) / (hi - lo)).clamp(0.0, 1.0);
                rect.min.x + f * rect.width()
            };
            let band = egui::Rect::from_min_max(
                egui::pos2(x(green.0), rect.min.y),
                egui::pos2(x(green.1), rect.max.y),
            );
            painter.rect_filled(band, egui::CornerRadius::same(5), good_color(palette));
            if let Some(current) = current {
                let marker_x = x(current);
                // The marker must read in both themes and off the band too:
                // a light outline ring with a dark core on light, the reverse
                // on dark, so it never dissolves into the track or the band.
                let (ring_color, mark_color) = marker_colors(palette);
                let mark_h = track_h + 12.0;
                let ring = egui::Rect::from_center_size(
                    egui::pos2(marker_x, rect.center().y),
                    egui::vec2(10.0, mark_h),
                );
                painter.rect_filled(ring, egui::CornerRadius::same(5), ring_color);
                let mark = egui::Rect::from_center_size(
                    egui::pos2(marker_x, rect.center().y),
                    egui::vec2(6.0, mark_h),
                );
                painter.rect_filled(mark, egui::CornerRadius::same(3), mark_color);
                // Off the scale: an arrow at the end says which way it went.
                if current < target.scale.0 || current > target.scale.1 {
                    let at_end = current > target.scale.1;
                    let tip = if at_end {
                        rect.max.x - 2.0
                    } else {
                        rect.min.x + 2.0
                    };
                    let dir = if at_end { -6.0 } else { 6.0 };
                    let mid = rect.center().y;
                    painter.add(egui::Shape::convex_polygon(
                        vec![
                            egui::pos2(tip, mid),
                            egui::pos2(tip + dir, mid - 4.0),
                            egui::pos2(tip + dir, mid + 4.0),
                        ],
                        palette.strong,
                        egui::Stroke::NONE,
                    ));
                }
            }
        }
        _ => {
            // No band and no value: the row says why instead of drawing a
            // track that claims nothing.
            painter.line_segment(
                [rect.center_top(), rect.center_bottom()],
                egui::Stroke::new(1.0_f32, palette.muted),
            );
        }
    }
    if density == Density::Full {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.weak(egui::RichText::new(target_text(target)).size(12.0));
        });
    }
    ui.add_space(2.0);
}

/// The line under (or beside) a row: the target range, or the reason there
/// is none.
fn target_text(target: &crate::shot_optimizer::Target) -> String {
    match target.green {
        // A one-sided band runs to the end of the track, so the upper number
        // is just where the track stops: say "or more", not a false ceiling.
        Some(green) if target.one_sided => format!(
            "Target {} {} or more",
            format_value(green.0, target.unit),
            target.unit
        ),
        Some(green) => format!(
            "Target {}–{} {}",
            format_value(green.0, target.unit),
            format_value(green.1, target.unit),
            target.unit
        ),
        None => target.reason.to_string(),
    }
}

/// The hover note: what the row compares against, and the assumption the
/// evaluation made when something was missing.
fn hover_text(target: &crate::shot_optimizer::Target) -> String {
    let base = match target.label {
        "Spin Loft" => {
            "The loft the ball leaves with: dynamic loft minus attack angle. On the \
             driver the reference is the 2010 fitting chart's own dynamic loft for \
             the swing; two degrees either side is good. No club but the driver has \
             a published reference."
        }
        "Ball Speed" => {
            "The reference ball speed for this swing: the 2010 \
             carry-optimised fitting chart on the driver, the tour averages' \
             smash factor on every other club. Three percent under the \
             reference is the bottom of the good band; faster is never a \
             fault. The tolerance is the app's own choice, not the source's."
        }
        "Launch Angle" => {
            "The PING optimal launch-and-spin chart for this \
             ball speed and attack angle. The driver's chart gives an \
             optimum, so one degree either side is near optimal; the tour \
             averages are averages, so two degrees — the app's own choice, \
             not the source's."
        }
        "Spin Rate" => {
            "The spin rate the same PING chart pairs with that \
             launch angle: three hundred rpm either side on the driver's \
             chart optimum, ten percent on the tour averages — the app's own \
             choice, not the source's."
        }
        _ => {
            "The tour averages' maximum height for this club, between the \
             two tours; four yards either side."
        }
    };
    match target.reason {
        "" => base.to_string(),
        reason => format!("{base}\n{reason}"),
    }
}

fn format_value(value: f32, unit: &str) -> String {
    let decimals = match unit {
        "rpm" | "yd" => 0,
        _ => 1,
    };
    format!("{value:.decimals$}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measurement::ShotRecord;

    /// A stored shot with the numbers the average needs, in one session.
    fn shot(id: &str, club: &str, ball_speed: f64, club_speed: f64) -> StoredShot {
        let record = ShotRecord {
            club: club.into(),
            ball_speed,
            club_speed,
            ..Default::default()
        };
        StoredShot::new(id.into(), std::time::UNIX_EPOCH, record).in_session("S1", false)
    }

    /// One good shot: the average is that shot, and one went into it.
    #[test]
    fn one_shot_averages_itself() {
        let store = [shot("a", "7I", 160.0, 90.0)];
        let (inputs, n) = session_average(&store, Club::Iron7, "S1");
        assert_eq!(n, 1);
        let inputs = inputs.expect("one good shot averages");
        assert_eq!(inputs.ball_speed, Some(160.0));
        assert_eq!(inputs.club_speed, Some(90.0));
    }

    /// Seven good shots with the same club: the newest five go in, not all
    /// seven, and the count says five.
    #[test]
    fn seven_shots_average_the_newest_five() {
        // Newest first, as the store lists them: 157 down to 151.
        let store: Vec<StoredShot> = (1..=7)
            .map(|i| shot(&format!("s{i}"), "7I", 158.0 - i as f64, 88.0))
            .collect();
        let (inputs, n) = session_average(&store, Club::Iron7, "S1");
        assert_eq!(n, 5, "only the last five count");
        let inputs = inputs.expect("five good shots average");
        // The five newest are 157,156,155,154,153 → mean 155.
        assert_eq!(inputs.ball_speed, Some(155.0));
    }

    /// Putts, misreads and other clubs are left out of the average.
    #[test]
    fn putts_misreads_and_other_clubs_are_left_out() {
        let store = vec![
            shot("good1", "7I", 160.0, 90.0),
            shot("putt", "Putter", 20.0, 3.0), // a club the tables lack
            shot("misread", "7I", 0.0, 90.0),  // no ball speed: a misread
            shot("other", "Driver", 250.0, 110.0), // a different club
            shot("good2", "7I", 170.0, 92.0),
        ];
        let (inputs, n) = session_average(&store, Club::Iron7, "S1");
        assert_eq!(n, 2, "only the two good 7I shots count");
        let inputs = inputs.expect("two good shots average");
        assert_eq!(inputs.ball_speed, Some(165.0));
        assert_eq!(inputs.club_speed, Some(91.0));
    }

    /// Relative-luminance contrast of two opaque colours, for the contrast
    /// test below.
    fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
        let lum = |c: egui::Color32| {
            let f = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        };
        let (la, lb) = (lum(a), lum(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// Every theme's Optimizer colours stay readable in both modes at every
    /// contrast level: the band and the state words on the card, the weak
    /// text, the track recessive against the card, the band standing clear of
    /// the track, and the marker against the band, the track and the card.
    #[test]
    fn optimizer_colors_read_in_every_theme() {
        use crate::settings::AppTheme;
        use crate::ui::theme::ContrastLevel;
        for theme in AppTheme::ALL {
            for dark in [true, false] {
                for level in ContrastLevel::ALL {
                    let p = theme::Palette::new(theme, dark, level);
                    let name = format!("{} dark={dark} {level:?}", theme.name());
                    let good = good_color(&p);
                    let off = off_color(&p);
                    let (ring, mark) = marker_colors(&p);
                    let track = p.stripe;
                    let (band, state, weak) = (
                        contrast(good, p.card),
                        contrast(off, p.card),
                        contrast(p.muted, p.card),
                    );
                    let (on_band, on_track, on_ring) = (
                        contrast(mark, good),
                        contrast(mark, track),
                        contrast(mark, ring),
                    );
                    let (track_recessive, band_on_track) =
                        (contrast(track, p.card), contrast(good, track));
                    assert!(band >= 3.0, "{name}: band {band:.2}");
                    assert!(state >= 3.0, "{name}: state {state:.2}");
                    assert!(weak >= 3.0, "{name}: weak {weak:.2}");
                    // The track stays a recessive groove at every level, and
                    // the band stands clear of it.
                    assert!(
                        track_recessive <= 1.6,
                        "{name}: track not recessive {track_recessive:.2}"
                    );
                    assert!(
                        band_on_track >= 3.0,
                        "{name}: band on track {band_on_track:.2}"
                    );
                    // The marker core must read on the band, on the track and
                    // on the card; the ring separates it from the band, so the
                    // core only has to stay distinguishable where it sits on
                    // green.
                    assert!(on_band >= 2.0, "{name}: marker on band {on_band:.2}");
                    assert!(on_track >= 3.0, "{name}: marker on track {on_track:.2}");
                    assert!(on_ring >= 2.2, "{name}: marker vs ring {on_ring:.2}");
                }
            }
        }
    }

    /// The target line: a one-sided band says "or more" (its upper number is
    /// just the track end), a two-sided band quotes both ends, and a space
    /// always separates the number from its unit.
    #[test]
    fn target_text_is_one_sided_and_spaced() {
        let two = crate::shot_optimizer::Target {
            label: "Spin Rate",
            unit: "rpm",
            current: Some(2500.0),
            green: Some((2200.0, 2800.0)),
            scale: (1000.0, 10000.0),
            state: State::In,
            reason: "",
            one_sided: false,
        };
        assert_eq!(target_text(&two), "Target 2200–2800 rpm");
        let one = crate::shot_optimizer::Target {
            label: "Ball Speed",
            unit: "mph",
            current: Some(165.0),
            green: Some((160.3, 231.0)),
            scale: (96.0, 225.0),
            state: State::In,
            reason: "",
            one_sided: true,
        };
        assert_eq!(target_text(&one), "Target 160.3 mph or more");
    }

    /// A session with nothing to average gives no inputs, so the area falls
    /// back to this shot.
    #[test]
    fn an_empty_session_has_no_average() {
        let store = vec![shot("putt", "Putter", 20.0, 3.0)];
        let (inputs, n) = session_average(&store, Club::Iron7, "S1");
        assert_eq!(n, 0);
        assert!(inputs.is_none());
    }

    /// Shots of another session do not count towards this one's average.
    #[test]
    fn another_session_is_not_averaged() {
        let store = vec![StoredShot::new(
            "old".into(),
            std::time::UNIX_EPOCH,
            ShotRecord {
                club: "7I".into(),
                ball_speed: 160.0,
                ..Default::default()
            },
        )
        .in_session("OLD", false)];
        let (inputs, n) = session_average(&store, Club::Iron7, "S1");
        assert_eq!(n, 0);
        assert!(inputs.is_none());
    }
}
