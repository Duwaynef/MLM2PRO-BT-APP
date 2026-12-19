//! The stats band of the replay windows: the turned-on values in the user's
//! order at one of three sizes, with the "+N", the size drop-down and the
//! Customize button at the row's right end. One list and one size for both
//! the Shot Replay window and the replay browser, saved with the settings.
//!
//! The band's height depends only on the size, the window and the list —
//! never on the shot: a turned-on stat the shot lacks keeps its place with a
//! dim dash, and the cards are packed at the widest value each stat can
//! carry. Compact is one row of about half-height cards with label and value
//! side by side, Comfortable one row of full cards, Expanded full cards on
//! as many rows as the list needs — capped and scrolled in a short window so
//! the videos and the transport keep their room.

use crate::settings::{ReplayStat, ReplayStatsSettings, ReplayStatsSize};
use crate::shot_store::StoredShot;
use crate::ui::last_shot_window::cards;
use crate::ui::metric_picker;
use crate::ui::shot_metrics::{self, MetricId, ShotMetric};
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
/// The compact row's number and label sizes.
const COMPACT_FONT: f32 = 12.0;
const COMPACT_SMALL: f32 = 10.0;
/// The room the controls keep at the row's right end: the cards never run
/// under them and the row never forces the window wider. Wide enough for the
/// widest trio — a two-digit "+N", the "Expanded" drop-down and the
/// Customize button — so the right-to-left trio never reaches back over the
/// cards.
const CONTROLS_W: f32 = 280.0;
/// The scrollbar the scrolled band keeps for itself.
const SCROLLBAR_W: f32 = 10.0;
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
/// value the stat can carry, which is what the band packs at.
struct StatCard {
    /// The card's value as drawn; `None` is the dash.
    metric: Option<ShotMetric>,
    /// The id the stripe and the letter follow; `None` for the rows that are
    /// not measurements.
    id: Option<MetricId>,
    /// The widest value this stat can carry: the placeholder, never the
    /// shot's own, so the band's height never depends on the shot.
    worst_value: &'static str,
    worst_unit: &'static str,
}

fn stat_cards(shot: &StoredShot, stats: &[ReplayStat]) -> Vec<StatCard> {
    let tiles = shot_metrics::tiles(&shot.shot);
    stats
        .iter()
        .map(|stat| match stat {
            ReplayStat::Result => StatCard {
                metric: Some(ShotMetric {
                    id: None,
                    label: "Result",
                    value: shot.shot.result.clone(),
                    unit: "",
                    hover: None,
                }),
                id: None,
                worst_value: "Good",
                worst_unit: "",
            },
            ReplayStat::Club => StatCard {
                metric: Some(ShotMetric {
                    id: None,
                    label: "Club",
                    value: shot.shot.club.clone(),
                    unit: "",
                    hover: None,
                }),
                id: None,
                worst_value: "00000000",
                worst_unit: "",
            },
            ReplayStat::Metric(id) => {
                let tile = tiles.iter().find(|t| t.id == Some(*id));
                StatCard {
                    metric: tile.cloned(),
                    id: Some(*id),
                    worst_value: "999.9",
                    worst_unit: "rpm",
                }
            }
        })
        .collect()
}

/// The label a card's width is measured at: its own, or the dash's.
fn card_label(card: &StatCard) -> &'static str {
    match &card.metric {
        Some(m) => m.label,
        None => card.id.map(shot_metrics::label_of).unwrap_or(""),
    }
}

/// What one card wants at the size's fonts: its width and its height, at the
/// widest value the stat can carry.
fn card_sizes(ui: &mut egui::Ui, card: &StatCard, compact: bool) -> (f32, f32) {
    let label = card_label(card);
    if compact {
        cards::row_card_size(
            ui,
            card.id,
            label,
            card.worst_value,
            card.worst_unit,
            COMPACT_FONT,
            COMPACT_SMALL,
        )
    } else {
        let (row_w, label_w, block) = cards::text_sizes(
            ui,
            card.id,
            label,
            card.worst_value,
            card.worst_unit,
            FULL_FONT,
            FULL_SMALL,
        );
        (
            row_w.max(label_w) + cards::pad_left(FULL_FONT) + 10.0,
            block + 20.0,
        )
    }
}

/// The turned-on list packed at one width: the cards in rows as
/// (index, width). `one_row` stops at the first card that does not fit — the
/// rest is what the "+N" counts; otherwise the cards fall to further rows.
fn pack(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    compact: bool,
    width: f32,
    one_row: bool,
) -> (Vec<Vec<(usize, f32)>>, f32 /*row_h*/) {
    let gap = cards::GAP;
    let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
    let mut row: Vec<(usize, f32)> = Vec::new();
    let mut x: f32 = 0.0;
    let mut row_h: f32 = 0.0;
    for (index, card) in cards.iter().enumerate() {
        let (w, h) = card_sizes(ui, card, compact);
        row_h = row_h.max(h);
        if !row.is_empty() && x + w > width {
            if one_row {
                break;
            }
            rows.push(std::mem::take(&mut row));
            x = 0.0;
        }
        row.push((index, w));
        x += w + gap;
    }
    if !row.is_empty() {
        rows.push(row);
    }
    (rows, row_h)
}

/// Draw the band: the turned-on cards at the settings' size in the user's
/// order, the controls at the row's right end, and — while it is open — the
/// Customize popup. Returns the cards' rects in the turned-on order, for the
/// tests that hold them inside the window and read their order.
pub fn render_band(
    ui: &mut egui::Ui,
    shot: &StoredShot,
    stats: &ReplayStatsSettings,
    controls: &mut StatsControls,
    picked: &mut Option<ReplayStatsSettings>,
) -> Vec<egui::Rect> {
    let cards = stat_cards(shot, &stats.stats);
    let gap = cards::GAP;
    let avail = ui.available_width();
    let avail_h = ui.available_height();
    let compact = stats.size == ReplayStatsSize::Compact;
    let one_row = stats.size != ReplayStatsSize::Expanded;
    let start = ui.cursor().min;
    let cards_w = (avail - CONTROLS_W - gap).max(40.0);

    // The packing: one row for the two single-row sizes, rows for Expanded,
    // capped and scrolled in a short window so the videos keep their room.
    let (mut rows, row_h) = pack(ui, &cards, compact, cards_w, one_row);
    let shown: usize = rows.iter().map(|r| r.len()).sum();
    let overflow = cards.len() - shown;
    let rows_h = rows.len() as f32 * row_h + (rows.len() as f32 - 1.0).max(0.0) * gap;
    let mut band_h = rows_h.max(row_h);
    let mut capped = false;
    if !one_row {
        let cap = (avail_h - BELOW).max(row_h);
        if rows_h > cap {
            capped = true;
            rows = pack(ui, &cards, compact, (cards_w - SCROLLBAR_W).max(40.0), false).0;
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
                    .show(ui, |ui| draw_rows(ui, &cards, &rows, row_h, compact, &mut rects));
            } else {
                draw_rows(ui, &cards, &rows, row_h, compact, &mut rects);
            }
        },
    );

    // The controls at the row's right end: the "+N" of the stats that did
    // not fit, the size drop-down and the Customize button.
    let controls_rect = egui::Rect::from_min_size(
        egui::pos2(start.x + cards_w + gap, start.y),
        egui::vec2(CONTROLS_W, band_h),
    );
    let mut col = ui.new_child(egui::UiBuilder::new().max_rect(controls_rect));
    col.vertical(|ui| {
        ui.add_space(((band_h - 24.0) / 2.0).max(0.0));
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Customize")
                    .on_hover_text("Choose which stats show, in which order")
                    .clicked()
                {
                    controls.customize_open = !controls.customize_open;
                }
                let mut chosen: Option<ReplayStatsSize> = None;
                egui::ComboBox::from_id_salt("replay_stats_size")
                    .selected_text(stats.size.label())
                    .show_ui(ui, |ui| {
                        for size in ReplayStatsSize::ALL {
                            if ui
                                .selectable_label(stats.size == size, size.label())
                                .clicked()
                            {
                                chosen = Some(size);
                            }
                        }
                    })
                    .response
                    .on_hover_text("How much room one stat takes in the band");
                if let Some(size) = chosen {
                    *picked = Some(ReplayStatsSettings {
                        size,
                        stats: stats.stats.clone(),
                    });
                }
                if overflow > 0
                    && ui
                        .small_button(format!("+{overflow}"))
                        .on_hover_text(format!(
                            "{overflow} turned-on stats did not fit — click for Expanded"
                        ))
                        .clicked()
                {
                    *picked = Some(ReplayStatsSettings {
                        size: ReplayStatsSize::Expanded,
                        stats: stats.stats.clone(),
                    });
                }
            });
        });
    });

    if controls.customize_open {
        customize_popup(ui.ctx(), stats, controls, picked);
    }
    rects
}

/// The band's cards, row by row, in the turned-on order.
fn draw_rows(
    ui: &mut egui::Ui,
    cards: &[StatCard],
    rows: &[Vec<(usize, f32)>],
    row_h: f32,
    compact: bool,
    rects: &mut Vec<egui::Rect>,
) {
    let gap = cards::GAP;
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
                let response = if compact {
                    cards::card_row(
                        ui,
                        card.metric.as_ref(),
                        card.id,
                        rect,
                        COMPACT_FONT,
                        COMPACT_SMALL,
                    )
                } else {
                    cards::card_sized(
                        ui,
                        card.metric.as_ref(),
                        card.id,
                        rect,
                        FULL_FONT,
                        FULL_SMALL,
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

/// The Customize popup, in the Home cards' own popup approach: the picker's
/// rows with their drag reorder, the edits landing at once, Reset with an
/// Undo, Done or Esc closing it.
fn customize_popup(
    ctx: &egui::Context,
    stats: &ReplayStatsSettings,
    controls: &mut StatsControls,
    picked: &mut Option<ReplayStatsSettings>,
) {
    let mut close = false;
    let screen = ctx.screen_rect();
    egui::Window::new("Customize — Replay stats")
        .collapsible(false)
        .resizable(false)
        .default_pos(if screen.width() >= 760.0 {
            egui::pos2(screen.max.x - 356.0, screen.min.y + 90.0)
        } else {
            egui::pos2(
                screen.center().x - 170.0,
                (screen.height() * 0.18).max(40.0),
            )
        })
        .show(ctx, |ui| {
            ui.set_width(340.0);
            ui.weak("Values — Drag a row or use the arrows to reorder");
            let mut values = stats.stats.clone();
            let all = all_stats();
            egui::ScrollArea::vertical()
                .id_salt("replay_stats_customize")
                .max_height(320.0)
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
                *picked = Some(ReplayStatsSettings {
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
                    *picked = Some(ReplayStatsSettings::default());
                }
                if controls.undo.is_some() && ui.weak("Undo").clicked() {
                    if let Some(before) = controls.undo.take() {
                        *picked = Some(before);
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
        });
    if close {
        controls.customize_open = false;
    }
}
