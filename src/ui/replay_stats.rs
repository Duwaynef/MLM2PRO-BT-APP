//! The stats band of the replay windows: the turned-on values in the user's
//! order at one of three sizes, stretched evenly over the window's width.
//! The controls — the "+N", the size toggle and the Customize button — live
//! in the window's own top bar beside its own buttons. One list and one size
//! for both the Shot Replay window and the replay browser, saved with the
//! settings.
//!
//! The band's height depends only on the size, the window and the list —
//! never on the shot: a turned-on stat the shot lacks keeps its place with a
//! dim dash. The replay band packs at the widest value each stat can carry;
//! the Home Last Shot tiles pack at the value each tile draws, as many as
//! fit, so no tile is a wide frame around a small number. Slim is one row of
//! about half-height cards with label and value side by side, Compact one
//! row of full cards, Expanded full cards on as many rows as the list needs
//! — capped and scrolled in a short window so the videos and the transport
//! keep their room.

use crate::settings::{ReplayStat, ReplayStatsSettings, ReplayStatsSize};
use crate::shot_store::StoredShot;
use crate::ui::last_shot_window::cards;
use crate::ui::metric_picker;
use crate::ui::quality_badge;
use crate::ui::shot_metrics::{self, MetricId, ShotMetric};
use crate::ui::theme;
use eframe::egui;

/// The band's own state, held by the player of the window that draws it: two
/// windows never share a popup or a drag.
#[derive(Debug, Default)]
pub struct StatsControls {
    /// The Customize popup is open.
    pub customize_open: bool,
    /// The row a drag is holding, across frames.
    pub reorder: Option<usize>,
    /// The list before a Reset, for the Undo.
    pub undo: Option<ReplayStatsSettings>,
}

/// The full card's number and label sizes: the Last Shot cards' own floor.
const FULL_FONT: f32 = 16.0;
const FULL_SMALL: f32 = 13.0;
/// The slim row's number and label sizes.
const SLIM_FONT: f32 = 12.0;
const SLIM_SMALL: f32 = 10.0;
/// The scrollbar the scrolled band keeps for itself.
pub(crate) const SCROLLBAR_W: f32 = 10.0;
/// The room the rest of the player keeps below the band in a short window:
/// the angle bar with its info row, the separator, the transport's fixed
/// band, the videos' own minimum and the spacing. The browser's
/// smallest-window test pins it: below it the transport runs out of the
/// window.
const BELOW: f32 = 290.0;

/// Every stat there is, in the order the turned-off list follows.
fn all_stats() -> Vec<ReplayStat> {
    let mut all = vec![ReplayStat::Result, ReplayStat::Club];
    all.extend(MetricId::ALL.iter().map(|id| ReplayStat::Metric(*id)));
    all
}

/// The row's name, in the picker and on the card.
fn stat_name(stat: ReplayStat) -> &'static str {
    match stat {
        ReplayStat::Result => "Result",
        ReplayStat::Club => "Club",
        ReplayStat::Metric(id) => metric_picker::metric_name(id),
    }
}

/// One turned-on stat as a card: the shot's value — or `None`, the dim dash,
/// when the shot lacks it, so the positions never move — and the widest
/// value the stat can carry, which is what the band packs at. The Home panel's
/// collapsed bar and expanded rows build the same cards for the same packing
/// ([`metric_card`]), so one packing draws every band in the app.
#[derive(Clone)]
pub(crate) struct StatCard {
    /// The card's label, measured and drawn.
    pub label: &'static str,
    /// The card's value as drawn; `None` is the dash.
    pub metric: Option<ShotMetric>,
    /// The id the stripe and the letter follow; `None` for the rows that are
    /// not measurements.
    pub id: Option<MetricId>,
    /// The widest value this stat can carry: the placeholder, never the
    /// shot's own, so the band's height never depends on the shot.
    pub worst_value: &'static str,
    /// The widest unit, with the value above.
    pub worst_unit: &'static str,
}

/// One measured value as a band card, at the widest value its kind carries:
/// what the Home panel's bar builds from its picked list.
pub(crate) fn metric_card(id: MetricId, metric: Option<ShotMetric>) -> StatCard {
    let (_, label, worst_value, worst_unit) = worst_spec(&ReplayStat::Metric(id));
    StatCard {
        label,
        metric,
        id: Some(id),
        worst_value,
        worst_unit,
    }
}

/// What one stat is: its id, its label and the widest value and unit it can
/// carry. The band packs and measures at this alone, so neither the packing
/// nor the "+N" ever depends on the shot being shown.
fn worst_spec(stat: &ReplayStat) -> (Option<MetricId>, &'static str, &'static str, &'static str) {
    match stat {
        ReplayStat::Result => (None, "Result", "Good", ""),
        ReplayStat::Club => (None, "Club", "00000000", ""),
        ReplayStat::Metric(id) => (Some(*id), shot_metrics::label_of(*id), "999.9", "rpm"),
    }
}

/// The worst-case cards of the turned-on list: what the packing and the
/// "+N" are measured at, with no shot in sight.
fn worst_cards(stats: &[ReplayStat]) -> Vec<StatCard> {
    stats
        .iter()
        .map(|stat| {
            let (id, label, worst_value, worst_unit) = worst_spec(stat);
            StatCard {
                label,
                metric: None,
                id,
                worst_value,
                worst_unit,
            }
        })
        .collect()
}

fn stat_cards(shot: &StoredShot, stats: &[ReplayStat]) -> Vec<StatCard> {
    let tiles = shot_metrics::tiles(&shot.shot);
    stats
        .iter()
        .map(|stat| {
            let (id, label, worst_value, worst_unit) = worst_spec(stat);
            let metric = stat_metric(shot, &tiles, stat);
            StatCard {
                label,
                metric,
                id,
                worst_value,
                worst_unit,
            }
        })
        .collect()
}

/// One turned-on stat's value of one shot, or `None` when the shot lacks it.
fn stat_metric(shot: &StoredShot, tiles: &[ShotMetric], stat: &ReplayStat) -> Option<ShotMetric> {
    match stat {
        ReplayStat::Result => Some(ShotMetric {
            id: None,
            label: "Result",
            value: shot.shot.result.clone(),
            unit: "",
            hover: None,
        }),
        ReplayStat::Club => Some(ShotMetric {
            id: None,
            label: "Club",
            value: shot.shot.club.clone(),
            unit: "",
            hover: None,
        }),
        ReplayStat::Metric(id) => tiles.iter().find(|t| t.id == Some(*id)).cloned(),
    }
}

/// One stat as the compare band shows it: shot A's value, shot B's value and
/// their difference — A − B, formatted with the decimals the values carry —
/// in the turned-on order. The same cards as the single band, one size up:
/// three values where one was.
#[derive(Clone)]
pub(crate) struct CompareCard {
    pub label: &'static str,
    pub id: Option<MetricId>,
    pub a: Option<ShotMetric>,
    pub b: Option<ShotMetric>,
    /// A − B as drawn; `None` for the values that are not numbers and for a
    /// side the shot lacks — the card draws the dash.
    pub diff: Option<String>,
}

/// The difference of the two values, in the values' own decimals and with
/// its sign; `None` when either side is missing or the values are not
/// numbers (the Result and Club rows).
fn diff_of(a: &Option<ShotMetric>, b: &Option<ShotMetric>) -> Option<String> {
    let (a, b) = (a.as_ref()?.value.trim(), b.as_ref()?.value.trim());
    let (x, y) = (a.parse::<f64>().ok()?, b.parse::<f64>().ok()?);
    let decimals = |v: &str| v.split('.').nth(1).map(|f| f.len()).unwrap_or(0);
    let places = decimals(a).max(decimals(b)) as u32;
    let scale = 10f64.powi(places as i32);
    let d = ((x - y) * scale).round() / scale;
    if d == 0.0 {
        return Some("0".to_string());
    }
    Some(format!("{d:+.*}", places as usize))
}

fn compare_cards(
    a_shot: &StoredShot,
    b_shot: &StoredShot,
    stats: &[ReplayStat],
) -> Vec<CompareCard> {
    let tiles_a = shot_metrics::tiles(&a_shot.shot);
    let tiles_b = shot_metrics::tiles(&b_shot.shot);
    stats
        .iter()
        .map(|stat| {
            let (id, label, _, _) = worst_spec(stat);
            let a = stat_metric(a_shot, &tiles_a, stat);
            let b = stat_metric(b_shot, &tiles_b, stat);
            let diff = diff_of(&a, &b);
            CompareCard {
                label,
                id,
                a,
                b,
                diff,
            }
        })
        .collect()
}

/// What one compare card wants at the size's fonts, at the widest values
/// both sides can carry, so the packing never depends on the shots being
/// compared: the widest measurement's value and unit on both sides, and the
/// widest difference a measurement can carry.
fn compare_card_sizes(ui: &mut egui::Ui, card: &CompareCard, slim: bool, scale: f32) -> (f32, f32) {
    let (worst_value, worst_unit) = match card.id {
        Some(_) => ("999.9", "rpm"),
        None => match card.label {
            "Result" => ("Good", ""),
            _ => ("00000000", ""),
        },
    };
    let worst_diff = card.id.map(|_| "+999.9");
    let (a, b) = (
        Some((worst_value, worst_unit)),
        Some((worst_value, worst_unit)),
    );
    if slim {
        cards::compare_row_card_size(
            ui,
            card.id,
            card.label,
            a,
            b,
            worst_diff,
            SLIM_FONT * scale,
            SLIM_SMALL * scale,
        )
    } else {
        cards::compare_card_size(
            ui,
            card.id,
            card.label,
            a,
            b,
            worst_diff,
            FULL_FONT * scale,
            FULL_SMALL * scale,
        )
    }
}

/// The turned-on list packed at one width with the compare cards: the same
/// rows of even columns as [`pack`], measured at the compare cards' widest
/// values. `one_row` keeps a single row — the cards that do not fit are what
/// the "+N" counts.
fn pack_compare(
    ui: &mut egui::Ui,
    cards: &[CompareCard],
    slim: bool,
    width: f32,
    one_row: bool,
    scale: f32,
) -> (Vec<Vec<(usize, f32)>>, f32 /*row_h*/) {
    let gap = cards::GAP;
    let mut row_h: f32 = 0.0;
    let min_need = cards
        .iter()
        .map(|card| {
            let (w, h) = compare_card_sizes(ui, card, slim, scale);
            row_h = row_h.max(h);
            w
        })
        .fold(0.0, f32::max);
    let fits = |n: usize| width - (n as f32 - 1.0) * gap >= min_need * n as f32;
    let per_row = (1..=cards.len()).rev().find(|n| fits(*n)).unwrap_or(1);
    let col_w = (width - (per_row as f32 - 1.0) * gap) / per_row as f32;
    let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
    if one_row {
        let n = per_row.min(cards.len());
        let w = (width - (n as f32 - 1.0) * gap) / n as f32;
        rows.push((0..n).map(|index| (index, w)).collect());
    } else {
        for (start, chunk) in cards.chunks(per_row).enumerate() {
            rows.push(
                chunk
                    .iter()
                    .enumerate()
                    .map(|(i, _)| (start * per_row + i, col_w))
                    .collect(),
            );
        }
    }
    (rows, row_h)
}

/// Draw the compare band: the turned-on cards with shot A's value, shot B's
/// value and their difference, at the settings' size in the user's order,
/// stretched evenly over the whole width. The same band shape as
/// [`render_band`] — one row for the two single-row sizes, rows for Expanded,
/// capped and scrolled in a short window. Returns the cards' rects in the
/// turned-on order.
pub fn render_compare_band(
    ui: &mut egui::Ui,
    shot_a: &StoredShot,
    shot_b: &StoredShot,
    stats: &ReplayStatsSettings,
) -> Vec<egui::Rect> {
    let cards = compare_cards(shot_a, shot_b, &stats.stats);
    let gap = cards::GAP;
    let cards_w = ui.available_width();
    let avail_h = ui.available_height();
    let slim = stats.size == ReplayStatsSize::Slim;
    let one_row = stats.size != ReplayStatsSize::Expanded;

    let (mut rows, row_h) = pack_compare(ui, &cards, slim, cards_w, one_row, 1.0);
    let rows_h = rows.len() as f32 * row_h + (rows.len() as f32 - 1.0).max(0.0) * gap;
    let mut band_h = rows_h.max(row_h);
    let mut capped = false;
    if !one_row {
        let cap = (avail_h - BELOW).max(row_h);
        if rows_h > cap {
            capped = true;
            rows = pack_compare(
                ui,
                &cards,
                slim,
                (cards_w - SCROLLBAR_W).max(40.0),
                false,
                1.0,
            )
            .0;
            band_h = whole_rows_height(cap, row_h, gap);
        }
    }

    let mut rects: Vec<egui::Rect> = Vec::with_capacity(cards.len());
    ui.allocate_ui_with_layout(
        egui::vec2(cards_w, band_h),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            if capped {
                egui::ScrollArea::vertical()
                    .id_salt("replay_compare_band")
                    .auto_shrink([false, true])
                    .max_height(band_h)
                    .scroll_bar_visibility(
                        egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible,
                    )
                    .show(ui, |ui| {
                        draw_compare_rows(ui, &cards, &rows, row_h, slim, &mut rects, 1.0)
                    });
            } else {
                draw_compare_rows(ui, &cards, &rows, row_h, slim, &mut rects, 1.0);
            }
        },
    );
    rects
}

/// How many turned-on stats the compare band's single row cannot hold at
/// this width — what the top bar's "+N" counts while comparing. Measured at
/// the widest values both sides can carry, so it never depends on the shots.
pub fn compare_overflow(ui: &mut egui::Ui, stats: &ReplayStatsSettings) -> usize {
    if stats.size == ReplayStatsSize::Expanded || stats.stats.is_empty() {
        return 0;
    }
    let cards = compare_cards_empty(&stats.stats);
    let slim = stats.size == ReplayStatsSize::Slim;
    let gap = cards::GAP;
    let min_need = cards
        .iter()
        .map(|card| compare_card_sizes(ui, card, slim, 1.0).0)
        .fold(0.0, f32::max);
    let width = ui.available_width();
    let fits = |n: usize| width - (n as f32 - 1.0) * gap >= min_need * n as f32;
    let per_row = (1..=cards.len()).rev().find(|n| fits(*n)).unwrap_or(1);
    cards.len().saturating_sub(per_row)
}

/// The worst-case compare cards of the turned-on list: no shots in sight.
fn compare_cards_empty(stats: &[ReplayStat]) -> Vec<CompareCard> {
    stats
        .iter()
        .map(|stat| {
            let (id, label, _, _) = worst_spec(stat);
            CompareCard {
                label,
                id,
                a: None,
                b: None,
                diff: None,
            }
        })
        .collect()
}

/// The compare band's cards, row by row, in the turned-on order: each card
/// draws shot A's value, shot B's value and their difference.
fn draw_compare_rows(
    ui: &mut egui::Ui,
    cards: &[CompareCard],
    rows: &[Vec<(usize, f32)>],
    row_h: f32,
    slim: bool,
    rects: &mut Vec<egui::Rect>,
    scale: f32,
) {
    let gap = cards::GAP;
    ui.spacing_mut().item_spacing.y = 0.0;
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            ui.add_space(gap);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (index, w) in row {
                let card = &cards[*index];
                let (rect, _) = ui.allocate_at_least(egui::vec2(*w, row_h), egui::Sense::hover());
                let a_side = card.a.as_ref().map(|m| (m.value.as_str(), m.unit));
                let b_side = card.b.as_ref().map(|m| (m.value.as_str(), m.unit));
                let diff = card.diff.as_deref().unwrap_or("—");
                let response = if slim {
                    cards::card_compare_row(
                        ui,
                        card.id,
                        rect,
                        card.label,
                        a_side,
                        b_side,
                        Some(diff),
                        SLIM_FONT * scale,
                        SLIM_SMALL * scale,
                    )
                } else {
                    cards::card_compare(
                        ui,
                        card.id,
                        rect,
                        card.label,
                        a_side,
                        b_side,
                        Some(diff),
                        FULL_FONT * scale,
                        FULL_SMALL * scale,
                    )
                };
                rects.push(rect);
                let hover = card.a.as_ref().or(card.b.as_ref()).and_then(|m| m.hover);
                if let Some(hover) = hover {
                    response.on_hover_text(hover);
                }
            }
        });
    }
}

/// The label a card's width is measured at: its own, or the dash's.
fn card_label(card: &StatCard) -> &'static str {
    card.label
}

/// How a band sizes its cards: the replay windows' fixed fonts times a
/// scale, or the Home Last Shot tiles' per-size table ([`cards::TileLook`]:
/// fonts, insets and the gap together).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Sizing {
    Scale(f32),
    Tile(cards::TileLook),
}

impl Sizing {
    pub(crate) fn style(self, slim: bool) -> cards::CardStyle {
        match self {
            Sizing::Scale(scale) => {
                let (font, small) = if slim {
                    (SLIM_FONT, SLIM_SMALL)
                } else {
                    (FULL_FONT, FULL_SMALL)
                };
                let mut style = cards::CardStyle::plain(font * scale, small * scale);
                style.pad_y = if slim { 7.0 } else { 10.0 };
                style
            }
            Sizing::Tile(look) => look.style(slim),
        }
    }
    pub(crate) fn gap(self) -> f32 {
        match self {
            Sizing::Scale(_) => cards::GAP,
            Sizing::Tile(look) => look.gap,
        }
    }
}

/// What one card wants at the size's fonts: its width and its height, at the
/// widest value the stat can carry.
fn card_sizes(ui: &mut egui::Ui, card: &StatCard, slim: bool, sizing: Sizing) -> (f32, f32) {
    let label = card_label(card);
    let style = sizing.style(slim);
    if slim {
        cards::row_card_size_styled(ui, card.id, label, card.worst_value, card.worst_unit, style)
    } else {
        let (row_w, label_w, block) =
            cards::text_sizes_styled(ui, card.id, label, card.worst_value, card.worst_unit, style);
        (
            row_w.max(label_w) + style.left() + style.right(),
            block + 2.0 * style.pad_y,
        )
    }
}

/// The narrowest a Home tile gets, however little its content measures.
pub(crate) const TILE_MIN_W: f32 = 96.0;

/// What one Home tile's content measures at the size's fonts: the value the
/// shot carries — or the widest value the stat can carry when the shot lacks
/// one and the tile draws its dash. Insets included, so the packing and the
/// drawn tile agree on what the tile needs.
pub(crate) fn card_content_width(
    ui: &mut egui::Ui,
    card: &StatCard,
    slim: bool,
    sizing: Sizing,
) -> f32 {
    let style = sizing.style(slim);
    let (value, unit): (&str, &str) = match card.metric.as_ref() {
        Some(metric) => (&metric.value, metric.unit),
        None => (card.worst_value, card.worst_unit),
    };
    if slim {
        cards::row_card_size_styled(ui, card.id, card.label, value, unit, style).0
    } else {
        let (row_w, label_w, _) =
            cards::text_sizes_styled(ui, card.id, card.label, value, unit, style);
        row_w.max(label_w) + style.left() + style.right()
    }
}

/// The turned-on list packed at one width.
///
/// The replay band ([`Sizing::Scale`]) packs even columns stretched evenly
/// over the width at the widest value each stat can carry, as it always has —
/// its height and its "+N" never depend on the shot. The Home Last Shot tiles
/// ([`Sizing::Tile`]) give every tile the SAME width — the widest content of
/// the tiles shown, after the auto-hide — and pack as many of those equal
/// tiles as the row holds; whatever the row leaves over stays at its end,
/// never widening a tile past the widest value. Recomputed whenever the
/// shown values change.
///
/// The rows are (index, width) pairs; `one_row` keeps a single row — the
/// cards that do not fit are what the "+N" counts; otherwise the cards fall
/// to further rows.
pub(crate) fn pack(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    slim: bool,
    width: f32,
    one_row: bool,
    sizing: Sizing,
) -> (Vec<Vec<(usize, f32)>>, f32 /*row_h*/) {
    let gap = sizing.gap();
    let mut row_h: f32 = 0.0;
    let worst: Vec<f32> = cards
        .iter()
        .map(|card| {
            let (w, h) = card_sizes(ui, card, slim, sizing);
            row_h = row_h.max(h);
            w
        })
        .collect();
    match sizing {
        // The Home tiles: one width for all of them — the widest content
        // shown — and as many equal tiles as the row holds, the leftover at
        // the row's end.
        Sizing::Tile(_) => {
            let tile_w = cards
                .iter()
                .map(|card| card_content_width(ui, card, slim, sizing).max(TILE_MIN_W))
                .fold(0.0, f32::max);
            let per_row = (((width + gap) / (tile_w + gap)).floor() as usize).max(1);
            let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
            let mut next = 0;
            while next < cards.len() {
                let end = (next + per_row).min(cards.len());
                rows.push((next..end).map(|index| (index, tile_w)).collect());
                next = end;
                if one_row {
                    break;
                }
            }
            (rows, row_h)
        }
        // The replay band: even columns stretched over the width.
        Sizing::Scale(_) => {
            let min_need = worst.iter().copied().fold(0.0, f32::max);
            let fits = |n: usize| width - (n as f32 - 1.0) * gap >= min_need * n as f32;
            let per_row = (1..=cards.len()).rev().find(|n| fits(*n)).unwrap_or(1);
            let col_w = (width - (per_row as f32 - 1.0) * gap) / per_row as f32;
            let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
            if one_row {
                let n = per_row.min(cards.len());
                let w = (width - (n as f32 - 1.0) * gap) / n as f32;
                rows.push((0..n).map(|index| (index, w)).collect());
            } else {
                for (start, chunk) in cards.chunks(per_row).enumerate() {
                    rows.push(
                        chunk
                            .iter()
                            .enumerate()
                            .map(|(i, _)| (start * per_row + i, col_w))
                            .collect(),
                    );
                }
            }
            (rows, row_h)
        }
    }
}

/// Draw the band: the turned-on cards at the settings' size in the user's
/// order, stretched evenly over the whole width. Returns the cards' rects in
/// the turned-on order, for the tests that hold them inside the window and
/// read their order. The controls live in the window's own top bar
/// ([`render_controls`]), not beside the band.
#[cfg(test)]
pub fn render_band(
    ui: &mut egui::Ui,
    shot: &StoredShot,
    stats: &ReplayStatsSettings,
) -> Vec<egui::Rect> {
    render_band_with_badge(ui, shot, stats, None)
}

/// Build the extra Quality card for [`render_band_with_badge`]. Uses a fixed
/// `worst_value` so the band's height and packing never depend on the shot.
/// When `lines` is empty, the card shows a dim dash (`—`).
fn badge_card(lines: &[quality_badge::BadgeLine]) -> (StatCard, bool, Option<String>) {
    if lines.is_empty() {
        return (
            StatCard {
                label: "Quality",
                metric: Some(ShotMetric {
                    id: None,
                    label: "Quality",
                    value: "—".to_string(),
                    unit: "",
                    hover: Some("No shot quality data reported by the unit."),
                }),
                id: None,
                worst_value: "Estimated",
                worst_unit: "",
            },
            false,
            None,
        );
    }
    let warning = lines.iter().any(|l| l.warning);
    let summary = if let Some(first_warn) = lines.iter().find(|l| l.warning) {
        if first_warn.text.contains("Radar") {
            "Radar warn"
        } else if first_warn.text.contains("Spin") {
            "Spin warn"
        } else {
            "Warning"
        }
    } else if lines.iter().any(|l| l.text.contains("measured")) {
        "Measured"
    } else if lines.iter().any(|l| l.text.contains("estimated")) {
        "Estimated"
    } else {
        lines[0].text.as_str()
    };
    let hover = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (
        StatCard {
            label: "Quality",
            metric: Some(ShotMetric {
                id: None,
                label: "Quality",
                value: summary.to_string(),
                unit: "",
                hover: None,
            }),
            id: None,
            worst_value: "Estimated",
            worst_unit: "",
        },
        warning,
        Some(hover),
    )
}

/// The band's capped height cut down to whole rows (at least one): the
/// scrolled band never shows a half row at rest.
fn whole_rows_height(cap: f32, row_h: f32, gap: f32) -> f32 {
    let rows = ((cap + gap) / (row_h + gap)).floor().max(1.0);
    rows * row_h + (rows - 1.0) * gap
}

/// [`render_band`] with an optional shot quality badge card appended when
/// `show_quality_badge` is on (`Some(lines)`). `None` leaves the band
/// unchanged; `Some(&[])` keeps the slot with a dim dash so band height never
/// jumps between shots.
pub fn render_band_with_badge(
    ui: &mut egui::Ui,
    shot: &StoredShot,
    stats: &ReplayStatsSettings,
    badge: Option<&[quality_badge::BadgeLine]>,
) -> Vec<egui::Rect> {
    let mut cards = stat_cards(shot, &stats.stats);
    let badge_info = badge.map(|lines| {
        let (card, warning, hover) = badge_card(lines);
        let idx = cards.len();
        cards.push(card);
        (idx, warning, hover)
    });
    let gap = cards::GAP;
    let cards_w = ui.available_width();
    let avail_h = ui.available_height();
    let slim = stats.size == ReplayStatsSize::Slim;
    let one_row = stats.size != ReplayStatsSize::Expanded;

    // The packing: one row for the two single-row sizes, rows for Expanded,
    // capped and scrolled in a short window so the videos keep their room.
    let (mut rows, row_h) = pack(ui, &cards, slim, cards_w, one_row, Sizing::Scale(1.0));
    let rows_h = rows.len() as f32 * row_h + (rows.len() as f32 - 1.0).max(0.0) * gap;
    let mut band_h = rows_h.max(row_h);
    let mut capped = false;
    if !one_row {
        let cap = (avail_h - BELOW).max(row_h);
        if rows_h > cap {
            capped = true;
            rows = pack(
                ui,
                &cards,
                slim,
                (cards_w - SCROLLBAR_W).max(40.0),
                false,
                Sizing::Scale(1.0),
            )
            .0;
            band_h = whole_rows_height(cap, row_h, gap);
        }
    }

    let mut rects: Vec<egui::Rect> = Vec::with_capacity(cards.len());
    let draw_badge = |ui: &mut egui::Ui, rects: &[egui::Rect]| {
        if let Some((idx, warning, hover)) = badge_info.as_ref() {
            if let Some(&rect) = rects.get(*idx) {
                if *warning {
                    let palette = theme::Palette::of(ui.ctx());
                    let stripe = egui::Rect::from_min_size(
                        egui::pos2(rect.min.x + 5.0, rect.min.y + 6.0),
                        egui::vec2(3.0, (rect.height() - 12.0).max(4.0)),
                    );
                    ui.painter()
                        .rect_filled(stripe, egui::CornerRadius::same(2), palette.warning);
                }
                if let Some(hover) = hover {
                    ui.interact(
                        rect,
                        ui.id().with("quality_badge_hover"),
                        egui::Sense::hover(),
                    )
                    .on_hover_text(hover);
                }
            }
        }
    };
    ui.allocate_ui_with_layout(
        egui::vec2(cards_w, band_h),
        egui::Layout::top_down(egui::Align::LEFT),
        |ui| {
            if capped {
                egui::ScrollArea::vertical()
                    .id_salt("replay_stats_band")
                    .auto_shrink([false, true])
                    .max_height(band_h)
                    .scroll_bar_visibility(
                        egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible,
                    )
                    .show(ui, |ui| {
                        draw_rows(
                            ui,
                            &cards,
                            &rows,
                            row_h,
                            slim,
                            &mut rects,
                            Sizing::Scale(1.0),
                            None,
                        );
                        draw_badge(ui, &rects);
                    });
            } else {
                draw_rows(
                    ui,
                    &cards,
                    &rows,
                    row_h,
                    slim,
                    &mut rects,
                    Sizing::Scale(1.0),
                    None,
                );
                draw_badge(ui, &rects);
            }
        },
    );
    rects
}

/// How many turned-on stats the band's single row cannot hold at this
/// width — what the top bar's "+N" counts. Zero at Expanded: every stat is
/// drawn, scrolled if the window is short. Measured at the widest value each
/// stat can carry, so it never depends on the shot.
pub fn overflow(ui: &mut egui::Ui, stats: &ReplayStatsSettings) -> usize {
    if stats.size == ReplayStatsSize::Expanded || stats.stats.is_empty() {
        return 0;
    }
    let cards = worst_cards(&stats.stats);
    let slim = stats.size == ReplayStatsSize::Slim;
    overflow_cards(ui, &cards, ui.available_width(), slim, Sizing::Scale(1.0))
}

/// How many of `cards` one row at `width` cannot hold: what a "+N" counts.
/// Measured at the widest value each card can carry, so it never depends on
/// the shot being shown. The Home tiles count the greedy content-width row
/// their own [`pack`] makes; the replay band the even columns it packs.
pub(crate) fn overflow_cards(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    width: f32,
    slim: bool,
    sizing: Sizing,
) -> usize {
    let gap = sizing.gap();
    match sizing {
        // The Home tiles count the equal-width row their own [`pack`] makes:
        // as many of the widest content's width as the row holds.
        Sizing::Tile(_) => {
            let tile_w = cards
                .iter()
                .map(|card| card_content_width(ui, card, slim, sizing).max(TILE_MIN_W))
                .fold(0.0, f32::max);
            let per_row = (((width + gap) / (tile_w + gap)).floor() as usize).max(1);
            cards.len().saturating_sub(per_row.min(cards.len()))
        }
        Sizing::Scale(_) => {
            let min_need = cards
                .iter()
                .map(|card| card_sizes(ui, card, slim, sizing).0)
                .fold(0.0, f32::max);
            let fits = |n: usize| width - (n as f32 - 1.0) * gap >= min_need * n as f32;
            let per_row = (1..=cards.len()).rev().find(|n| fits(*n)).unwrap_or(1);
            cards.len().saturating_sub(per_row)
        }
    }
}

/// The stats band's controls — the "+N" of the stats that did not fit, the
/// size toggle and the Customize button — for a window's own top bar, in
/// the given layout (the caller right-aligns them beside its own buttons).
/// Returns the choice the user has just made, for the window to save. The
/// Customize popup itself is [`show_customize_window`], the host's own.
pub fn render_controls(
    ui: &mut egui::Ui,
    stats: &ReplayStatsSettings,
    controls: &mut StatsControls,
    overflow: usize,
) -> Option<ReplayStatsSettings> {
    let mut picked = None;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui
            .button("Customize")
            .on_hover_text("Choose which stats show, in which order")
            .clicked()
        {
            controls.customize_open = !controls.customize_open;
        }
        // The size toggle: the Home cards' state button's own toolbar
        // button and bars icon — click cycles Expanded -> Compact -> Slim ->
        // Expanded, right-click opens the menu of the three.
        let resp = ui
            .add(theme::toolbar_button("", None).min_size(egui::vec2(28.0, theme::TOOLBAR_HEIGHT)));
        crate::ui::draw_cards_icon(
            ui.painter(),
            resp.rect,
            ui.ctx().style().visuals.strong_text_color(),
            stats.size.icon(),
        );
        let hover = format!(
            "Stats: {} — click for {}",
            stats.size.label(),
            stats.size.next().label()
        );
        if resp.clone().on_hover_text(hover).clicked() {
            picked = Some(ReplayStatsSettings {
                size: stats.size.next(),
                stats: stats.stats.clone(),
            });
        }
        if resp.secondary_clicked() {
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new("replay_stats_menu"), resp.rect);
            });
        }
        if let Some(anchor) = ui
            .ctx()
            .data(|d| d.get_temp::<egui::Rect>(egui::Id::new("replay_stats_menu")))
        {
            let mut chosen = None;
            let mut close = false;
            let mut menu_rect = egui::Rect::NOTHING;
            egui::Area::new(egui::Id::new("replay_stats_menu"))
                .fixed_pos(egui::pos2(anchor.min.x, anchor.max.y + 4.0))
                .order(egui::Order::Tooltip)
                .show(ui.ctx(), |ui| {
                    menu_rect = egui::Frame::popup(&ui.ctx().style())
                        .show(ui, |ui| {
                            ui.set_width(170.0);
                            for option in ReplayStatsSize::ALL {
                                if ui
                                    .selectable_label(option == stats.size, option.label())
                                    .clicked()
                                {
                                    chosen = Some(option);
                                    close = true;
                                }
                            }
                        })
                        .response
                        .rect
                });
            // Close only when the click *completes* outside the menu: closing
            // on the press frame would swallow every option click — an option
            // is clicked on release, a frame or two after its press. The same
            // rule the Compare menu follows.
            let outside = ui.ctx().input(|i| {
                let pos = i.pointer.interact_pos().unwrap_or(egui::pos2(-99.0, -99.0));
                i.key_pressed(egui::Key::Escape)
                    || (i.pointer.any_released()
                        && !anchor.contains(pos)
                        && !menu_rect.contains(pos))
            });
            if close {
                if let Some(option) = chosen {
                    picked = Some(ReplayStatsSettings {
                        size: option,
                        stats: stats.stats.clone(),
                    });
                }
            }
            if close || outside {
                ui.ctx()
                    .data_mut(|d| d.remove::<egui::Rect>(egui::Id::new("replay_stats_menu")));
            }
        }
        if overflow > 0
            && ui
                .small_button(format!("+{overflow}"))
                .on_hover_text(format!(
                    "{overflow} turned-on stats did not fit — click for Expanded"
                ))
                .clicked()
        {
            picked = Some(ReplayStatsSettings {
                size: ReplayStatsSize::Expanded,
                stats: stats.stats.clone(),
            });
        }
    });
    picked
}

/// The band's cards, row by row, in the turned-on order. `justify` is the
/// width the rows are justified to: the leftover after the tiles is handed
/// out as even extra gaps between them (the same gap in every row, so the
/// last row stays left-aligned with it), never into wider tiles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_rows(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    rows: &[Vec<(usize, f32)>],
    row_h: f32,
    slim: bool,
    rects: &mut Vec<egui::Rect>,
    sizing: Sizing,
    justify: Option<f32>,
) {
    let gap = sizing.gap();
    // One extra gap for every row, taken from the fullest row: the last,
    // shorter row keeps the same gap and stays left-aligned.
    let extra = match justify {
        Some(jw) => {
            let per = rows.iter().map(|r| r.len()).max().unwrap_or(1);
            let used: f32 = rows
                .first()
                .map(|r| {
                    r.iter().map(|(_, w)| *w).sum::<f32>() + (r.len() as f32 - 1.0).max(0.0) * gap
                })
                .unwrap_or(0.0);
            // The leftover goes into the gaps *between* the tiles: a row of
            // `per` tiles has `per - 1` gaps to share it, so the row ends
            // exactly at the justify width. A lone tile has no gap to fill.
            if per > 1 {
                (jw - used).max(0.0) / (per - 1) as f32
            } else {
                0.0
            }
        }
        None => 0.0,
    };
    // The rows' own gap is the space added between them; the layout's own
    // vertical spacing stays out of it, so every row gap is exactly the
    // cards' gap.
    ui.spacing_mut().item_spacing.y = 0.0;
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            ui.add_space(gap);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap + extra;
            for (index, w) in row {
                let card = &cards[*index];
                let (rect, _) = ui.allocate_at_least(egui::vec2(*w, row_h), egui::Sense::hover());
                let style = sizing.style(slim);
                let response = if slim {
                    cards::card_row_styled(ui, card.metric.as_ref(), card.id, rect, style)
                } else {
                    cards::card_styled(ui, card.metric.as_ref(), card.id, rect, style)
                };
                rects.push(rect);
                if let Some(hover) = card.metric.as_ref().and_then(|m| m.hover) {
                    response.on_hover_text(hover);
                }
            }
        });
    }
}

/// The Customize popup as its own opaque OS window — the app's own pattern
/// for every secondary window: an in-viewport popup draws under the host
/// window's own content in these multi-viewport windows, so the picker lives
/// in a window of its own. The rows, the live commits, Reset with Undo and
/// Done are the Home popup's; Esc, Done or the window's close button closes
/// it. Returns the choice the user has just made, for the host to save.
pub fn show_customize_window(
    parent_ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    stats: &ReplayStatsSettings,
    controls: &mut StatsControls,
    scale_percent: u32,
) -> Option<ReplayStatsSettings> {
    if !controls.customize_open {
        return None;
    }
    let screen = parent_ctx.screen_rect();
    // The whole popup — the scrolling list, Reset/Undo and Done — stays on
    // screen even in the smallest replay window: the list gives up height
    // before the window does.
    let scroll_h = (screen.height() - 220.0).clamp(120.0, 320.0);
    let mut picked = None;
    let mut close = false;
    let still_open = theme::show_secondary_window(
        parent_ctx,
        viewport_id,
        "Customize — Replay stats",
        [360.0, scroll_h + 150.0],
        [300.0, 220.0],
        scale_percent,
        |ctx, ui| {
            ui.set_width(340.0);
            ui.weak("Values — Drag a row or use the arrows to reorder");
            let mut values = stats.stats.clone();
            let all = all_stats();
            egui::ScrollArea::vertical()
                .id_salt("replay_stats_customize")
                .max_height(scroll_h)
                .show(ui, |ui| {
                    metric_picker::pick_rows_generic(
                        ui,
                        &mut values,
                        &mut controls.reorder,
                        &all,
                        &|stat| stat_name(*stat),
                        &mut |_, _| {},
                        &|_| None,
                    );
                });
            if values != stats.stats {
                picked = Some(ReplayStatsSettings {
                    size: stats.size,
                    stats: values,
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Reset to default").clicked() {
                    controls.undo = Some(ReplayStatsSettings {
                        size: stats.size,
                        stats: stats.stats.clone(),
                    });
                    picked = Some(ReplayStatsSettings::default());
                }
                if controls.undo.is_some() && ui.weak("Undo").clicked() {
                    if let Some(before) = controls.undo.take() {
                        picked = Some(before);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Done").clicked() {
                        close = true;
                    }
                });
            });
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
        },
    );
    if close || !still_open {
        controls.customize_open = false;
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metric(value: &str) -> Option<ShotMetric> {
        Some(ShotMetric {
            id: None,
            label: "Ball Speed",
            value: value.to_string(),
            unit: "mph",
            hover: None,
        })
    }

    /// The difference reads with the values' own decimals and its sign; a
    /// side that is missing or a value that is not a number has none — the
    /// card draws the dash.
    #[test]
    fn the_difference_reads_with_the_values_own_decimals_and_sign() {
        assert_eq!(
            diff_of(&metric("113.0"), &metric("108.2")).as_deref(),
            Some("+4.8")
        );
        assert_eq!(
            diff_of(&metric("108.2"), &metric("113.0")).as_deref(),
            Some("-4.8")
        );
        assert_eq!(
            diff_of(&metric("113.0"), &metric("113.0")).as_deref(),
            Some("0")
        );
        assert_eq!(
            diff_of(&metric("113"), &metric("108.24")).as_deref(),
            Some("+4.76")
        );
        assert_eq!(
            diff_of(&metric("-2.5"), &metric("1.25")).as_deref(),
            Some("-3.75")
        );
        assert_eq!(diff_of(&None, &metric("1")), None);
        assert_eq!(diff_of(&metric("1"), &None), None);
        assert_eq!(
            diff_of(&metric("Good"), &metric("Fail")),
            None,
            "not numbers"
        );
    }

    /// The compare cards of the turned-on list, in the user's order: every
    /// stat carries both shots' values and their difference.
    #[test]
    fn the_compare_cards_carry_both_shots_in_the_users_order() {
        let a = StoredShot::new(
            "a".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord {
                shot_number: 1,
                result: "Good".into(),
                club: "7I".into(),
                ball_speed: 113.0,
                ..Default::default()
            },
        );
        let b = StoredShot::new(
            "b".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord {
                shot_number: 2,
                result: "Fail".into(),
                club: "P".into(),
                ball_speed: 108.2,
                ..Default::default()
            },
        );
        let stats = vec![
            ReplayStat::Result,
            ReplayStat::Metric(crate::ui::shot_metrics::MetricId::BallSpeed),
        ];
        let cards = compare_cards(&a, &b, &stats);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].label, "Result");
        assert_eq!(cards[0].diff, None, "a result is no number");
        assert_eq!(cards[0].a.as_ref().unwrap().value, "Good");
        assert_eq!(cards[0].b.as_ref().unwrap().value, "Fail");
        assert_eq!(cards[1].label, "Ball Speed");
        assert_eq!(cards[1].diff.as_deref(), Some("+4.8"));
    }

    /// The size menu closes only on a click that *completes* outside it — the
    /// Compare menu's own rule. Closing on the press frame swallows the
    /// option's click: an option is clicked on release, a frame or two after
    /// its press. So a press in the menu's area keeps it open, and a click
    /// that completes outside closes it.
    #[test]
    fn the_size_menu_closes_only_on_a_completed_outside_click() {
        let ctx = egui::Context::default();
        // The menu opens under the size button; the anchor is all it needs.
        let anchor = egui::Rect::from_min_size(egui::pos2(30.0, 30.0), egui::vec2(28.0, 28.0));
        ctx.data_mut(|d| d.insert_temp(egui::Id::new("replay_stats_menu"), anchor));
        let stats = ReplayStatsSettings::default();
        let mut controls = StatsControls::default();
        let input = |events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(660.0, 500.0),
            )),
            events,
            ..Default::default()
        };
        let mut frame = |ctx: &egui::Context, events: Vec<egui::Event>| {
            ctx.run(input(events), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = render_controls(ui, &stats, &mut controls, 0);
                });
            })
        };
        let menu_open = |ctx: &egui::Context| {
            ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::new("replay_stats_menu")))
                .is_some()
        };
        let button = |pressed, pos| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        // A press in the menu's area — where an option sits — must not close
        // the menu: the option is clicked on release, a frame or two after
        // this press. Closing here is the bug this fixes.
        let in_menu = egui::pos2(60.0, 80.0);
        frame(
            &ctx,
            vec![egui::Event::PointerMoved(in_menu), button(true, in_menu)],
        );
        assert!(
            menu_open(&ctx),
            "the press closed the menu before the option's click completed"
        );
        // A click that completes well outside the menu closes it.
        let outside = egui::pos2(400.0, 400.0);
        frame(
            &ctx,
            vec![egui::Event::PointerMoved(outside), button(false, outside)],
        );
        assert!(
            !menu_open(&ctx),
            "a completed outside click must close the menu"
        );
    }

    #[test]
    fn quality_badge_card_keeps_band_height_independent_of_shot() {
        let ctx = egui::Context::default();
        let shot = StoredShot::new(
            "s1".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord {
                shot_number: 1,
                club: "7I".into(),
                ball_speed: 120.0,
                ..Default::default()
            },
        );
        let stats = ReplayStatsSettings {
            size: ReplayStatsSize::Compact,
            stats: vec![ReplayStat::Club],
        };
        let empty_badge = quality_badge::lines(&shot.shot, None);
        assert!(empty_badge.is_empty());
        let measured_shot = crate::measurement::ShotRecord {
            club_est_type: Some(0),
            club_num_gs_obs: Some(5),
            ..Default::default()
        };
        let filled_badge = quality_badge::lines(&measured_shot, None);
        assert!(!filled_badge.is_empty());

        let draw = |badge: Option<&[quality_badge::BadgeLine]>| {
            let mut rects = Vec::new();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        rects = render_band_with_badge(ui, &shot, &stats, badge);
                    });
                },
            );
            rects
        };

        let off = draw(None);
        let on_empty = draw(Some(&empty_badge));
        let on_filled = draw(Some(&filled_badge));
        assert_eq!(off.len(), 1, "setting off adds no quality card");
        assert_eq!(on_empty.len(), 2, "setting on keeps the empty slot");
        assert_eq!(on_filled.len(), 2, "setting on shows the quality card");
        assert_eq!(
            on_empty[1].height(),
            on_filled[1].height(),
            "band height must not depend on the shot's quality data"
        );
    }
}
