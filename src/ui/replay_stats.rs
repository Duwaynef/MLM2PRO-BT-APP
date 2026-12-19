//! The stats band of the replay windows: the turned-on values in the user's
//! order at one of three sizes, stretched evenly over the window's width.
//! The controls — the "+N", the size toggle and the Customize button — live
//! in the window's own top bar beside its own buttons. One list and one size
//! for both the Shot Replay window and the replay browser, saved with the
//! settings.
//!
//! The band's height depends only on the size, the window and the list —
//! never on the shot: a turned-on stat the shot lacks keeps its place with a
//! dim dash, and the cards are packed at the widest value each stat can
//! carry. Slim is one row of about half-height cards with label and value
//! side by side, Compact one row of full cards, Expanded full cards on
//! as many rows as the list needs — capped and scrolled in a short window so
//! the videos and the transport keep their room.

use crate::settings::{ReplayStat, ReplayStatsSettings, ReplayStatsSize};
use crate::shot_store::StoredShot;
use crate::ui::last_shot_window::cards;
use crate::ui::metric_picker;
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
        ReplayStat::Metric(id) => (
            Some(*id),
            shot_metrics::label_of(*id),
            "999.9",
            "rpm",
        ),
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
            let metric = match stat {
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
            };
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

/// The label a card's width is measured at: its own, or the dash's.
fn card_label(card: &StatCard) -> &'static str {
    card.label
}

/// What one card wants at the size's fonts: its width and its height, at the
/// widest value the stat can carry.
fn card_sizes(ui: &mut egui::Ui, card: &StatCard, slim: bool, scale: f32) -> (f32, f32) {
    let label = card_label(card);
    if slim {
        cards::row_card_size(
            ui,
            card.id,
            label,
            card.worst_value,
            card.worst_unit,
            SLIM_FONT * scale,
            SLIM_SMALL * scale,
        )
    } else {
        let font = FULL_FONT * scale;
        let (row_w, label_w, block) = cards::text_sizes(
            ui,
            card.id,
            label,
            card.worst_value,
            card.worst_unit,
            font,
            FULL_SMALL * scale,
        );
        (row_w.max(label_w) + cards::pad_left(font) + 10.0, block + 20.0)
    }
}

/// The turned-on list packed at one width: the cards in rows as
/// (index, width), the rows of even columns that fill the width. A column is
/// the width left after the gaps divided by the column count, and never
/// narrower than the widest card's content, so a stretched card's text never
/// runs past its card and the rows line up. `one_row` keeps a single row —
/// the cards that do not fit are what the "+N" counts; otherwise the cards
/// fall to further rows of the same columns.
pub(crate) fn pack(
    ui: &mut egui::Ui,
    cards: &[StatCard],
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
            let (w, h) = card_sizes(ui, card, slim, scale);
            row_h = row_h.max(h);
            w
        })
        .fold(0.0, f32::max);
    // The most even columns that fit: the column is the width left after the
    // gaps, and it has to hold the widest card's content.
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

/// Draw the band: the turned-on cards at the settings' size in the user's
/// order, stretched evenly over the whole width. Returns the cards' rects in
/// the turned-on order, for the tests that hold them inside the window and
/// read their order. The controls live in the window's own top bar
/// ([`render_controls`]), not beside the band.
pub fn render_band(
    ui: &mut egui::Ui,
    shot: &StoredShot,
    stats: &ReplayStatsSettings,
) -> Vec<egui::Rect> {
    let cards = stat_cards(shot, &stats.stats);
    let gap = cards::GAP;
    let cards_w = ui.available_width();
    let avail_h = ui.available_height();
    let slim = stats.size == ReplayStatsSize::Slim;
    let one_row = stats.size != ReplayStatsSize::Expanded;

    // The packing: one row for the two single-row sizes, rows for Expanded,
    // capped and scrolled in a short window so the videos keep their room.
    let (mut rows, row_h) = pack(ui, &cards, slim, cards_w, one_row, 1.0);
    let rows_h = rows.len() as f32 * row_h + (rows.len() as f32 - 1.0).max(0.0) * gap;
    let mut band_h = rows_h.max(row_h);
    let mut capped = false;
    if !one_row {
        let cap = (avail_h - BELOW).max(row_h);
        if rows_h > cap {
            capped = true;
            rows = pack(ui, &cards, slim, (cards_w - SCROLLBAR_W).max(40.0), false, 1.0).0;
            band_h = cap;
        }
    }

    let mut rects: Vec<egui::Rect> = Vec::with_capacity(cards.len());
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
                    .show(ui, |ui| draw_rows(ui, &cards, &rows, row_h, slim, &mut rects, 1.0));
            } else {
                draw_rows(ui, &cards, &rows, row_h, slim, &mut rects, 1.0);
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
    overflow_cards(ui, &cards, ui.available_width(), slim, 1.0)
}

/// How many of `cards` one row at `width` cannot hold: what a "+N" counts.
/// Measured at the widest value each card can carry, so it never depends on
/// the shot being shown.
pub(crate) fn overflow_cards(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    width: f32,
    slim: bool,
    scale: f32,
) -> usize {
    let gap = cards::GAP;
    let min_need = cards
        .iter()
        .map(|card| card_sizes(ui, card, slim, scale).0)
        .fold(0.0, f32::max);
    let fits = |n: usize| width - (n as f32 - 1.0) * gap >= min_need * n as f32;
    let per_row = (1..=cards.len()).rev().find(|n| fits(*n)).unwrap_or(1);
    cards.len().saturating_sub(per_row)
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
        let resp = ui.add(
            theme::toolbar_button("", None).min_size(egui::vec2(28.0, theme::TOOLBAR_HEIGHT)),
        );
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
            egui::Area::new(egui::Id::new("replay_stats_menu"))
                .fixed_pos(egui::pos2(anchor.min.x, anchor.max.y + 4.0))
                .order(egui::Order::Tooltip)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(&ui.ctx().style()).show(ui, |ui| {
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
                    });
                });
            let outside = ui.ctx().input(|i| {
                i.key_pressed(egui::Key::Escape)
                    || (i.pointer.any_pressed()
                        && !anchor.contains(
                            i.pointer
                                .interact_pos()
                                .unwrap_or(egui::pos2(-99.0, -99.0)),
                        ))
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

/// The band's cards, row by row, in the turned-on order.
pub(crate) fn draw_rows(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    rows: &[Vec<(usize, f32)>],
    row_h: f32,
    slim: bool,
    rects: &mut Vec<egui::Rect>,
    scale: f32,
) {
    let gap = cards::GAP;
    // The rows' own gap is the space added between them; the layout's own
    // vertical spacing stays out of it, so every row gap is exactly the
    // cards' gap.
    ui.spacing_mut().item_spacing.y = 0.0;
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            ui.add_space(gap);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (index, w) in row {
                let card = &cards[*index];
                let (rect, _) =
                    ui.allocate_at_least(egui::vec2(*w, row_h), egui::Sense::hover());
                let response = if slim {
                    cards::card_row(
                        ui,
                        card.metric.as_ref(),
                        card.id,
                        rect,
                        SLIM_FONT * scale,
                        SLIM_SMALL * scale,
                    )
                } else {
                    cards::card_sized(
                        ui,
                        card.metric.as_ref(),
                        card.id,
                        rect,
                        FULL_FONT * scale,
                        FULL_SMALL * scale,
                    )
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
