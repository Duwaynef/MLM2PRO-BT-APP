//! Where the Last Shot window's three areas sit: the six arrangements, what
//! Automatic picks from the window's shape, the fallbacks for a window too
//! small for the chosen one, and the divider rectangles to drag.
//!
//! The places say which area takes which slot; the arrangement says which
//! slot is the large one and how the slots divide the window. An area that
//! is off or has nothing to show gives its space to the others: its slot
//! collapses and the remaining ones divide what is left.
use super::drawings;
use crate::settings::{
    LastShotArea, LastShotArrangement, LastShotLayout, LAST_SHOT_DEFAULT_SPLITS,
};
use eframe::egui;

/// The smallest rectangle each area stays usable at. Values keeps the highest
/// priority for big numbers; Video and Optimizer sit in the middle; Drawings
/// (vector shapes that scale freely) yield space first.
pub const MIN_VALUES: [f32; 2] = [220.0, 120.0];
pub const MIN_DRAWINGS: [f32; 2] = [120.0, 100.0];
pub const MIN_VIDEO: [f32; 2] = [180.0, 110.0];
pub const MIN_OPTIMIZER: [f32; 2] = [180.0, 120.0];
pub const MIN_DISTRIBUTION: [f32; 2] = [180.0, 150.0];
pub const MIN_BIG_STATS: [f32; 2] = [260.0, 150.0];

/// The gap between two areas; the dividers sit in it.
pub const GAP: f32 = 8.0;

/// One resolved layout: the slot rectangles in slot order (`None` for a slot
/// whose area is off or has nothing to show) and the divider rectangles that
/// divide the present slots, in divider order.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub arrangement: LastShotArrangement,
    pub slots: [Option<egui::Rect>; 4],
    pub dividers: [Option<egui::Rect>; 2],
    /// The splits these rectangles were cut with (the saved ones, or the
    /// priority splits when those are still the default): what a divider
    /// drag starts from, so the other divider does not jump.
    pub splits: [f32; 2],
    /// Legacy flag kept false: non-Auto arrangements never collapse away from
    /// the user's chosen arrangement. When space is tight the values area
    /// scrolls inside its own slot.
    pub values_only: bool,
}

/// The drawings area's minimum scales with the pictures it holds: one usable
/// card per picture ([`drawings::GRID_MIN`], the renderer's smallest card that
/// still shows its title, value and picture) plus the gap between them. A
/// drawing never goes below a usable size per picture — when the window cannot
/// hold that, the values area scrolls instead ([`crate::ui::last_shot_window::cards`]).
fn drawings_min(count: usize) -> [f32; 2] {
    if count == 0 {
        return MIN_DRAWINGS;
    }
    let gap = 10.0;
    [
        MIN_DRAWINGS[0].max(drawings::GRID_MIN.x),
        (drawings::GRID_MIN.y * count as f32 + gap * (count as f32 - 1.0)).max(MIN_DRAWINGS[1]),
    ]
}

/// The sliver a slot keeps in a too-small window instead of the whole space
/// collapsing: positive after the gap shrink, so the area still draws its
/// degraded state.
const TIGHT_SLIVER: f32 = 20.0;

fn min_for(area: LastShotArea, drawings_count: usize) -> [f32; 2] {
    match area {
        LastShotArea::Values => MIN_VALUES,
        LastShotArea::Drawings => drawings_min(drawings_count),
        LastShotArea::Video => MIN_VIDEO,
        LastShotArea::Optimizer => MIN_OPTIMIZER,
        LastShotArea::DistributionGrid => MIN_DISTRIBUTION,
        LastShotArea::BigStats => MIN_BIG_STATS,
    }
}

/// Relative space weight for priority sizing: Values gets the most space so
/// big numbers stay readable, Drawings scale freely and give up space first.
fn area_weight(area: LastShotArea) -> f32 {
    match area {
        LastShotArea::Values => 4.5,
        LastShotArea::Video => 1.3,
        LastShotArea::Optimizer => 1.2,
        LastShotArea::Drawings => 0.9,
        LastShotArea::DistributionGrid => 1.0,
        LastShotArea::BigStats => 3.5,
    }
}

/// Divide `total` pixels among `slots` along one axis (`vertical == true` for
/// width / Columns, `false` for height / Rows), favouring Values while trying
/// to keep every slot at or above its minimum. The drawings keep their
/// per-picture minimum before Values grows further; when even that cannot
/// fit, every slot scales proportionally by priority weight and the values
/// area scrolls inside its own slot rather than a drawing turning unreadable.
fn weighted_band_sizes(
    total: f32,
    slots: &[usize],
    layout: &LastShotLayout,
    drawings_count: usize,
    vertical: bool,
) -> Vec<f32> {
    let n = slots.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![total.max(0.0)];
    }
    let total = total.max(0.0);
    let mins: Vec<f32> = slots
        .iter()
        .map(|&s| {
            let m = min_for(layout.places[s], drawings_count);
            if vertical {
                m[0]
            } else {
                m[1]
            }
        })
        .collect();
    let weights: Vec<f32> = slots
        .iter()
        .map(|&s| area_weight(layout.places[s]))
        .collect();
    let weight_sum: f32 = weights.iter().sum();
    let min_sum: f32 = mins.iter().sum();
    if min_sum >= total || weight_sum <= 0.0 {
        // The drawings hold their per-picture minimum as long as the other
        // slots can stay a valid sliver; Values yields first of all (it
        // scrolls), then Video and Optimizer shrink by weight. Below that
        // everything scales proportionally.
        let d = slots
            .iter()
            .position(|&s| layout.places[s] == LastShotArea::Drawings);
        if let Some(di) = d {
            let others = n - 1;
            let need = mins[di] + TIGHT_SLIVER * others as f32;
            if total >= need {
                let mut sizes = vec![0.0; n];
                sizes[di] = mins[di];
                let rest = total - mins[di];
                let ow: f32 = weights
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != di)
                    .map(|(_, &w)| w)
                    .sum();
                let safe = ow.max(1.0);
                let slack = (rest - TIGHT_SLIVER * others as f32).max(0.0);
                for (i, &w) in weights.iter().enumerate() {
                    if i != di {
                        sizes[i] = TIGHT_SLIVER + slack * w / safe;
                    }
                }
                return sizes;
            }
        }
        let safe_sum = weight_sum.max(1.0);
        return weights.iter().map(|w| total * w / safe_sum).collect();
    }
    let slack = total - min_sum;
    mins.iter()
        .zip(weights.iter())
        .map(|(&m, &w)| m + slack * w / weight_sum)
        .collect()
}

/// Compute divider ratios for `arrangement` that favour Values reaching its
/// number goal, then Video/Optimizer, then Drawings.
fn priority_splits(
    area: egui::Rect,
    layout: &LastShotLayout,
    arrangement: LastShotArrangement,
    drawings_count: usize,
    present: &dyn Fn(usize) -> bool,
) -> [f32; 2] {
    let ratio = |num: f32, den: f32| -> f32 {
        if den > 0.0 {
            LastShotLayout::clamp_split(num / den)
        } else {
            0.5
        }
    };
    let present_list: Vec<usize> = (0..4).filter(|&s| present(s)).collect();
    match arrangement {
        LastShotArrangement::Auto => LAST_SHOT_DEFAULT_SPLITS,
        LastShotArrangement::Columns | LastShotArrangement::Rows => {
            let vertical = arrangement == LastShotArrangement::Columns;
            let total = if vertical {
                area.width()
            } else {
                area.height()
            };
            let sizes = weighted_band_sizes(total, &present_list, layout, drawings_count, vertical);
            let s0 = sizes.first().map(|&a| ratio(a, total)).unwrap_or(1.0 / 3.0);
            let s1 = if sizes.len() >= 3 {
                ratio(sizes[1], (total - sizes[0]).max(1.0))
            } else {
                0.5
            };
            [s0, s1]
        }
        LastShotArrangement::LargeLeft | LastShotArrangement::LargeRight => {
            let large_slot = if arrangement == LastShotArrangement::LargeLeft {
                0
            } else {
                2
            };
            let stack: Vec<usize> = (0..4).filter(|&s| s != large_slot && present(s)).collect();
            let s0 = if present(large_slot) && !stack.is_empty() {
                let large_min = min_for(layout.places[large_slot], drawings_count)[0];
                let stack_min = stack
                    .iter()
                    .map(|&s| min_for(layout.places[s], drawings_count)[0])
                    .fold(0.0_f32, f32::max);
                let large_w = area_weight(layout.places[large_slot]);
                let stack_w = stack
                    .iter()
                    .map(|&s| area_weight(layout.places[s]))
                    .fold(0.0_f32, f32::max);
                let min_sum = large_min + stack_min;
                let first_w = if min_sum >= area.width() {
                    area.width() * large_w / (large_w + stack_w).max(1.0)
                } else {
                    large_min + (area.width() - min_sum) * large_w / (large_w + stack_w).max(1.0)
                };
                if arrangement == LastShotArrangement::LargeLeft {
                    ratio(first_w, area.width())
                } else {
                    ratio(area.width() - first_w, area.width())
                }
            } else {
                LAST_SHOT_DEFAULT_SPLITS[0]
            };
            let s1 = if stack.len() >= 2 {
                let sizes =
                    weighted_band_sizes(area.height(), &stack, layout, drawings_count, false);
                ratio(sizes[0], area.height())
            } else {
                0.5
            };
            [s0, s1]
        }
        LastShotArrangement::LargeTop | LastShotArrangement::LargeBottom => {
            let large_slot = if arrangement == LastShotArrangement::LargeTop {
                0
            } else {
                2
            };
            let stack: Vec<usize> = (0..4).filter(|&s| s != large_slot && present(s)).collect();
            let s0 = if present(large_slot) && !stack.is_empty() {
                let large_min = min_for(layout.places[large_slot], drawings_count)[1];
                let stack_min = stack
                    .iter()
                    .map(|&s| min_for(layout.places[s], drawings_count)[1])
                    .fold(0.0_f32, f32::max);
                let large_w = area_weight(layout.places[large_slot]);
                let stack_w = stack
                    .iter()
                    .map(|&s| area_weight(layout.places[s]))
                    .fold(0.0_f32, f32::max);
                let min_sum = large_min + stack_min;
                let first_h = if min_sum >= area.height() {
                    area.height() * large_w / (large_w + stack_w).max(1.0)
                } else {
                    large_min + (area.height() - min_sum) * large_w / (large_w + stack_w).max(1.0)
                };
                if arrangement == LastShotArrangement::LargeTop {
                    ratio(first_h, area.height())
                } else {
                    ratio(area.height() - first_h, area.height())
                }
            } else {
                LAST_SHOT_DEFAULT_SPLITS[0]
            };
            let s1 = if stack.len() >= 2 {
                let sizes = weighted_band_sizes(area.width(), &stack, layout, drawings_count, true);
                ratio(sizes[0], area.width())
            } else {
                0.5
            };
            [s0, s1]
        }
        LastShotArrangement::TwoByTwo => {
            // The quadrant floors use the single-card drawings minimum: in a
            // 2x2 the drawings share their row and column with other areas,
            // and forcing the per-picture height there starves the opposite
            // quadrant (at 640x480 the optimizer's notice would not fit).
            // The per-picture minimum still gates Automatic through `fits`,
            // which measures the resolved quadrant.
            let col_min = |slots: [usize; 2]| {
                slots
                    .into_iter()
                    .filter(|&s| present(s))
                    .map(|s| min_for(layout.places[s], 0)[0])
                    .fold(0.0_f32, f32::max)
            };
            let col_w = |slots: [usize; 2]| {
                slots
                    .into_iter()
                    .filter(|&s| present(s))
                    .map(|s| area_weight(layout.places[s]))
                    .fold(0.0_f32, f32::max)
            };
            let row_min = |slots: [usize; 2]| {
                slots
                    .into_iter()
                    .filter(|&s| present(s))
                    .map(|s| min_for(layout.places[s], 0)[1])
                    .fold(0.0_f32, f32::max)
            };
            let row_w = |slots: [usize; 2]| {
                slots
                    .into_iter()
                    .filter(|&s| present(s))
                    .map(|s| area_weight(layout.places[s]))
                    .fold(0.0_f32, f32::max)
            };
            let split_two = |total: f32, m0: f32, m1: f32, w0: f32, w1: f32| -> f32 {
                let wsum = (w0 + w1).max(1.0);
                let first = if m0 + m1 >= total {
                    total * w0 / wsum
                } else {
                    m0 + (total - (m0 + m1)) * w0 / wsum
                };
                ratio(first, total)
            };
            let s0 = split_two(
                area.width(),
                col_min([0, 2]),
                col_min([1, 3]),
                col_w([0, 2]),
                col_w([1, 3]),
            );
            let s1 = split_two(
                area.height(),
                row_min([0, 1]),
                row_min([2, 3]),
                row_w([0, 1]),
                row_w([2, 3]),
            );
            [s0, s1]
        }
    }
}

/// The presence gate for one arrangement: a place beyond the arrangement's
/// slot count never presents, so a parked optimizer stays parked.
fn present_for(
    places: &[LastShotArea; 4],
    drawings_present: bool,
    video_present: bool,
    optimizer_present: bool,
    slots: usize,
) -> impl Fn(usize) -> bool + use<'_> {
    move |slot: usize| {
        if slot >= slots {
            return false;
        }
        match places[slot] {
            LastShotArea::Values | LastShotArea::DistributionGrid | LastShotArea::BigStats => true,
            LastShotArea::Drawings => drawings_present,
            LastShotArea::Video => video_present,
            LastShotArea::Optimizer => optimizer_present,
        }
    }
}

/// The number of slots an arrangement shows: the 2x2 grid shows four areas,
/// every other arrangement shows three. A place beyond that count has no
/// effect until the arrangement grows the slot.
pub fn slot_count(arrangement: LastShotArrangement) -> usize {
    if arrangement == LastShotArrangement::TwoByTwo {
        4
    } else {
        3
    }
}

/// Resolve `area` for `layout`: which slot gets which rectangle and where
/// the dividers are. `splits` are the ratios the dividers hold (already
/// clamped by the caller or by [`LastShotLayout::clamp_split`]).
/// `drawings_count` is the number of pictures the shot holds (0 when the
/// drawings area has nothing to show): the drawings area's minimum scales
/// with it, so no picture is ever squeezed below a usable size.
///
/// Non-Auto arrangements are ALWAYS rendered exactly as chosen, never switched
/// to another arrangement. `Auto` picks among the arrangements that meet every
/// present area's minimum the one whose Values area reaches the largest number
/// size; when none meets every minimum, the largest numbers win.
pub fn resolve(
    area: egui::Rect,
    layout: &LastShotLayout,
    video_present: bool,
    drawings_count: usize,
    optimizer_present: bool,
    splits: [f32; 2],
) -> Resolved {
    let drawings_present = drawings_count > 0;
    let chosen = match layout.arrangement {
        LastShotArrangement::Auto => {
            let big_n = layout.values.iter().filter(|v| v.big).count();
            let normal_n = layout.values.len() - big_n;
            let slot = layout
                .places
                .iter()
                .position(|p| *p == LastShotArea::Values)
                .unwrap_or(0);
            let mut best_fit: Option<((f32, f32), LastShotArrangement)> = None;
            let mut best_any: Option<((f32, f32), LastShotArrangement)> = None;
            for arrangement in [
                LastShotArrangement::Columns,
                LastShotArrangement::Rows,
                LastShotArrangement::LargeLeft,
                LastShotArrangement::LargeRight,
                LastShotArrangement::LargeTop,
                LastShotArrangement::LargeBottom,
                LastShotArrangement::TwoByTwo,
            ] {
                // A place beyond the arrangement's slot count has no effect:
                // an optimizer parked in the hidden fourth place of a
                // three-area arrangement stays parked until the arrangement
                // grows a fourth slot.
                let present = present_for(
                    &layout.places,
                    drawings_present,
                    video_present,
                    optimizer_present,
                    slot_count(arrangement),
                );
                let sp = priority_splits(area, layout, arrangement, drawings_count, &present);
                let r = geometry(area, layout, arrangement, &present, sp);
                let Some(rect) = r.slots[slot] else { continue };
                let sizes = super::cards::size_values(
                    rect.width(),
                    rect.height(),
                    big_n,
                    normal_n,
                    2.9,
                    13.0,
                );
                let key = (sizes.big_font, sizes.font);
                if best_any.as_ref().map(|b| key > b.0).unwrap_or(true) {
                    best_any = Some((key, arrangement));
                }
                // An arrangement below a present area's minimum (the
                // drawings' scales with the pictures held) only wins when no
                // arrangement meets every minimum: all minimums met first,
                // the largest Values numbers among those, and the largest
                // numbers of all only when nothing fits.
                if fits(&r, layout, drawings_count, &present)
                    && best_fit.as_ref().map(|b| key > b.0).unwrap_or(true)
                {
                    best_fit = Some((key, arrangement));
                }
            }
            best_fit
                .or(best_any)
                .map(|b| b.1)
                .unwrap_or(LastShotArrangement::LargeLeft)
        }
        other => other,
    };
    let present = present_for(
        &layout.places,
        drawings_present,
        video_present,
        optimizer_present,
        slot_count(chosen),
    );
    // Use priority-aware splits when the saved splits are still at the default
    // or when Auto picked the arrangement; otherwise respect the user's dragged
    // splits and only fall back to priority splits inside the SAME arrangement
    // if the dragged ratios starve a present area.
    let prio = priority_splits(area, layout, chosen, drawings_count, &present);
    // Dragged splits count in Auto too: only untouched defaults are replaced.
    let primary = if splits == LAST_SHOT_DEFAULT_SPLITS {
        prio
    } else {
        splits
    };
    let resolved = geometry(area, layout, chosen, &present, primary);
    if fits(&resolved, layout, drawings_count, &present) || primary == prio {
        return resolved;
    }
    geometry(area, layout, chosen, &present, prio)
}

fn fits(
    resolved: &Resolved,
    layout: &LastShotLayout,
    drawings_count: usize,
    present: &dyn Fn(usize) -> bool,
) -> bool {
    for slot in 0..4 {
        if !present(slot) {
            continue;
        }
        let Some(rect) = resolved.slots[slot] else {
            return false;
        };
        let min = min_for(layout.places[slot], drawings_count);
        if rect.width() < min[0] || rect.height() < min[1] {
            return false;
        }
    }
    true
}

/// The slot rectangles and dividers for one arrangement.
fn geometry(
    area: egui::Rect,
    _layout: &LastShotLayout,
    arrangement: LastShotArrangement,
    present: &dyn Fn(usize) -> bool,
    splits: [f32; 2],
) -> Resolved {
    let [s0, s1] = splits.map(LastShotLayout::clamp_split);
    let mut slots: [Option<egui::Rect>; 4] = [None, None, None, None];
    let mut dividers: [Option<egui::Rect>; 2] = [None, None];
    match arrangement {
        // Automatic never reaches geometry; resolve maps it first.
        LastShotArrangement::Auto => {}
        LastShotArrangement::Columns | LastShotArrangement::Rows => {
            let vertical = arrangement == LastShotArrangement::Columns;
            let bands = band_cuts(area, vertical, present, [s0, s1]);
            for (slot, band) in bands.into_iter().enumerate() {
                slots[slot] = band;
            }
            // Dividers between the present bands.
            let mut cuts: Vec<f32> = Vec::new();
            let count = present_slots(present);
            if count >= 3 {
                cuts.push(first_cut(area, vertical, s0));
                cuts.push(second_cut(area, vertical, s0, s1));
            } else if count == 2 {
                cuts.push(first_cut(area, vertical, s0));
            }
            for (i, cut) in cuts.iter().enumerate() {
                dividers[i] = Some(divider_rect(area, vertical, *cut));
            }
        }
        LastShotArrangement::LargeLeft | LastShotArrangement::LargeRight => {
            let left_first = arrangement == LastShotArrangement::LargeLeft;
            // The large band is the slot the arrangement makes large; the
            // other band stacks the remaining present slots (2 or 3 when the
            // optimizer is placed).
            let large_slot = if left_first { 0 } else { 2 };
            let stack: Vec<usize> = (0..4).filter(|&s| s != large_slot && present(s)).collect();
            let large_present = present(large_slot);
            let large_x = first_cut(area, true, s0);
            let cut = area.min.y + area.height() * s1;
            let small_x0 = if left_first { large_x } else { area.min.x };
            let small_x1 = if left_first { area.max.x } else { large_x };
            let place_stack = |slots: &mut [Option<egui::Rect>; 4],
                               dividers: &mut [Option<egui::Rect>; 2],
                               x0: f32,
                               x1: f32| {
                match stack.len() {
                    1 => {
                        slots[stack[0]] = Some(egui::Rect::from_min_max(
                            egui::pos2(x0, area.min.y),
                            egui::pos2(x1, area.max.y),
                        ));
                    }
                    2 => {
                        slots[stack[0]] = Some(egui::Rect::from_min_max(
                            egui::pos2(x0, area.min.y),
                            egui::pos2(x1, cut),
                        ));
                        slots[stack[1]] = Some(egui::Rect::from_min_max(
                            egui::pos2(x0, cut),
                            egui::pos2(x1, area.max.y),
                        ));
                        dividers[1] = Some(egui::Rect::from_center_size(
                            egui::pos2((x0 + x1) / 2.0, cut),
                            egui::vec2(x1 - x0, GAP),
                        ));
                    }
                    _ => {
                        let mid = (cut + area.max.y) / 2.0;
                        slots[stack[0]] = Some(egui::Rect::from_min_max(
                            egui::pos2(x0, area.min.y),
                            egui::pos2(x1, cut),
                        ));
                        slots[stack[1]] = Some(egui::Rect::from_min_max(
                            egui::pos2(x0, cut),
                            egui::pos2(x1, mid),
                        ));
                        slots[stack[2]] = Some(egui::Rect::from_min_max(
                            egui::pos2(x0, mid),
                            egui::pos2(x1, area.max.y),
                        ));
                        dividers[1] = Some(egui::Rect::from_center_size(
                            egui::pos2((x0 + x1) / 2.0, cut),
                            egui::vec2(x1 - x0, GAP),
                        ));
                    }
                }
            };
            if large_present && !stack.is_empty() {
                let large = egui::Rect::from_min_max(
                    if left_first {
                        egui::pos2(area.min.x, area.min.y)
                    } else {
                        egui::pos2(large_x, area.min.y)
                    },
                    if left_first {
                        egui::pos2(large_x, area.max.y)
                    } else {
                        egui::pos2(area.max.x, area.max.y)
                    },
                );
                slots[large_slot] = Some(large);
                // The splits always sit at a fixed divider slot — s0 at
                // dividers[0], s1 at dividers[1] — so a drag writes the split
                // the divider actually holds, however the arrangement mirrors.
                dividers[0] = Some(divider_rect(area, true, large_x));
                place_stack(&mut slots, &mut dividers, small_x0, small_x1);
            } else if large_present {
                // Nothing to stack: the large area takes the whole window.
                slots[large_slot] = Some(area);
            } else if !stack.is_empty() {
                // The cut is the s1 split, so it sits at dividers[1]: a drag
                // here writes s1 and moves it, not the unused s0.
                place_stack(&mut slots, &mut dividers, area.min.x, area.max.x);
            }
        }
        LastShotArrangement::TwoByTwo => {
            let cut_x = area.min.x + area.width() * s0;
            let cut_y = area.min.y + area.height() * s1;
            let quadrants = [
                egui::Rect::from_min_max(area.min, egui::pos2(cut_x, cut_y)),
                egui::Rect::from_min_max(
                    egui::pos2(cut_x, area.min.y),
                    egui::pos2(area.max.x, cut_y),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(area.min.x, cut_y),
                    egui::pos2(cut_x, area.max.y),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cut_x, cut_y),
                    egui::pos2(area.max.x, area.max.y),
                ),
            ];
            let present_count = (0..4).filter(|slot| present(*slot)).count();
            if present_count <= 2 {
                // Two areas or fewer cannot keep four quadrants: they divide
                // the window in bands instead, each giving its space up.
                slots = band_cuts(area, false, present, [s0, s1]);
            } else if present_count == 0 {
                // Nothing to show: the 2x2 stays empty.
            } else {
                for slot in 0..4 {
                    if present(slot) {
                        slots[slot] = Some(quadrants[slot]);
                    }
                }
                // An absent quadrant gives its space to a present neighbour,
                // so the two stay rectangles side by side.
                for slot in 0..4 {
                    if present(slot) {
                        continue;
                    }
                    let neighbours = match slot {
                        0 => [1, 2],
                        1 => [0, 3],
                        2 => [0, 3],
                        _ => [1, 2],
                    };
                    if let Some(donor) = neighbours.into_iter().find(|o| present(*o)) {
                        let merged = slots[donor].unwrap().union(quadrants[slot]);
                        slots[donor] = Some(merged);
                        slots[slot] = None;
                    }
                }
            }
            dividers[0] = Some(divider_rect(area, true, cut_x));
            dividers[1] = Some(divider_rect(area, false, cut_y));
        }
        LastShotArrangement::LargeTop | LastShotArrangement::LargeBottom => {
            let large_first = arrangement == LastShotArrangement::LargeTop;
            let large_slot = if large_first { 0 } else { 2 };
            let stack: Vec<usize> = (0..4).filter(|&s| s != large_slot && present(s)).collect();
            let large_present = present(large_slot);
            let large_y = first_cut(area, false, s0);
            let cut = area.min.x + area.width() * s1;
            let small_y0 = if large_first { large_y } else { area.min.y };
            let small_y1 = if large_first { area.max.y } else { large_y };
            let place_stack = |slots: &mut [Option<egui::Rect>; 4],
                               dividers: &mut [Option<egui::Rect>; 2],
                               y0: f32,
                               y1: f32| {
                match stack.len() {
                    1 => {
                        slots[stack[0]] = Some(egui::Rect::from_min_max(
                            egui::pos2(area.min.x, y0),
                            egui::pos2(area.max.x, y1),
                        ));
                    }
                    2 => {
                        slots[stack[0]] = Some(egui::Rect::from_min_max(
                            egui::pos2(area.min.x, y0),
                            egui::pos2(cut, y1),
                        ));
                        slots[stack[1]] = Some(egui::Rect::from_min_max(
                            egui::pos2(cut, y0),
                            egui::pos2(area.max.x, y1),
                        ));
                        dividers[1] = Some(egui::Rect::from_center_size(
                            egui::pos2(cut, (y0 + y1) / 2.0),
                            egui::vec2(GAP, y1 - y0),
                        ));
                    }
                    _ => {
                        let mid = (cut + area.max.x) / 2.0;
                        slots[stack[0]] = Some(egui::Rect::from_min_max(
                            egui::pos2(area.min.x, y0),
                            egui::pos2(cut, y1),
                        ));
                        slots[stack[1]] = Some(egui::Rect::from_min_max(
                            egui::pos2(cut, y0),
                            egui::pos2(mid, y1),
                        ));
                        slots[stack[2]] = Some(egui::Rect::from_min_max(
                            egui::pos2(mid, y0),
                            egui::pos2(area.max.x, y1),
                        ));
                        dividers[1] = Some(egui::Rect::from_center_size(
                            egui::pos2(cut, (y0 + y1) / 2.0),
                            egui::vec2(GAP, y1 - y0),
                        ));
                    }
                }
            };
            if large_present && !stack.is_empty() {
                let large = egui::Rect::from_min_max(
                    if large_first {
                        egui::pos2(area.min.x, area.min.y)
                    } else {
                        egui::pos2(area.min.x, large_y)
                    },
                    if large_first {
                        egui::pos2(area.max.x, large_y)
                    } else {
                        egui::pos2(area.max.x, area.max.y)
                    },
                );
                slots[large_slot] = Some(large);
                // The splits always sit at a fixed divider slot — s0 at
                // dividers[0], s1 at dividers[1] — so a drag writes the split
                // the divider actually holds, however the arrangement mirrors.
                dividers[0] = Some(divider_rect(area, false, large_y));
                place_stack(&mut slots, &mut dividers, small_y0, small_y1);
            } else if large_present {
                slots[large_slot] = Some(area);
            } else if !stack.is_empty() {
                // The cut is the s1 split, so it sits at dividers[1]: a drag
                // here writes s1 and moves it, not the unused s0.
                place_stack(&mut slots, &mut dividers, area.min.y, area.max.y);
            }
        }
    }
    // Half a gap on every side, so two slots keep a gap between them and
    // the divider sits inside it.
    let slots = slots.map(|rect| rect.map(|rect| rect.shrink(GAP / 2.0)));
    Resolved {
        arrangement,
        slots,
        dividers,
        splits: [s0, s1],
        values_only: false,
    }
}

/// The number of present slots across all four places.
fn present_slots(present: &dyn Fn(usize) -> bool) -> usize {
    (0..4).filter(|s| present(*s)).count()
}

fn first_cut(area: egui::Rect, vertical: bool, s0: f32) -> f32 {
    if vertical {
        area.min.x + area.width() * s0
    } else {
        area.min.y + area.height() * s0
    }
}

fn second_cut(area: egui::Rect, vertical: bool, s0: f32, s1: f32) -> f32 {
    let start = first_cut(area, vertical, s0);
    let end = if vertical { area.max.x } else { area.max.y };
    start + (end - start) * s1
}

/// The second split of a Columns/Rows arrangement for a pointer at `pos`:
/// unlike the first, it is a fraction of the span from the first cut to the
/// end (see [`second_cut`]), not of the whole region. `start`/`len` describe
/// the region along the split axis and `s0` is the first split.
pub fn second_split_fraction(start: f32, len: f32, s0: f32, pos: f32) -> f32 {
    let first = start + len * s0;
    let span = start + len - first;
    if span > 0.0 {
        (pos - first) / span
    } else {
        s0
    }
}

/// The bands of a columns/rows arrangement: the present slots divide the
/// window, an absent slot collapses.
fn band_cuts(
    area: egui::Rect,
    vertical: bool,
    present: &dyn Fn(usize) -> bool,
    splits: [f32; 2],
) -> [Option<egui::Rect>; 4] {
    let [s0, s1] = splits;
    let mut out: [Option<egui::Rect>; 4] = [None, None, None, None];
    let cuts: Vec<f32> = match present_slots(present) {
        4 => {
            let c0 = first_cut(area, vertical, s0);
            let c1 = second_cut(area, vertical, s0, s1);
            let end = if vertical { area.max.x } else { area.max.y };
            vec![c0, c1, (c1 + end) / 2.0]
        }
        3 => vec![
            first_cut(area, vertical, s0),
            second_cut(area, vertical, s0, s1),
        ],
        2 => vec![first_cut(area, vertical, s0)],
        _ => vec![],
    };
    let mut bounds = std::iter::once(if vertical { area.min.x } else { area.min.y })
        .chain(cuts)
        .chain(std::iter::once(if vertical {
            area.max.x
        } else {
            area.max.y
        }));
    let mut start = bounds.next().unwrap_or(0.0);
    for (slot, slot_out) in out.iter_mut().enumerate() {
        if !present(slot) {
            continue;
        }
        let end = bounds.next().unwrap_or(start);
        let rect = if vertical {
            egui::Rect::from_min_max(egui::pos2(start, area.min.y), egui::pos2(end, area.max.y))
        } else {
            egui::Rect::from_min_max(egui::pos2(area.min.x, start), egui::pos2(area.max.x, end))
        };
        *slot_out = Some(rect);
        start = end;
    }
    out
}

fn divider_rect(area: egui::Rect, vertical: bool, cut: f32) -> egui::Rect {
    if vertical {
        egui::Rect::from_center_size(
            egui::pos2(cut, (area.min.y + area.max.y) / 2.0),
            egui::vec2(GAP, area.height()),
        )
    } else {
        egui::Rect::from_center_size(
            egui::pos2((area.min.x + area.max.x) / 2.0, cut),
            egui::vec2(area.width(), GAP),
        )
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_second_split_is_a_fraction_of_what_follows_the_first_cut() {
        // Region 100..300, first split 0.25 -> first cut at 150, span 150.
        assert!((second_split_fraction(100.0, 200.0, 0.25, 150.0) - 0.0).abs() < 1e-6);
        assert!((second_split_fraction(100.0, 200.0, 0.25, 300.0) - 1.0).abs() < 1e-6);
        let f = second_split_fraction(100.0, 200.0, 0.25, 225.0);
        assert!((f - 0.5).abs() < 1e-6);
        // It round-trips through second_cut.
        let area = egui::Rect::from_min_max(egui::pos2(100.0, 0.0), egui::pos2(300.0, 10.0));
        assert!((second_cut(area, true, 0.25, f) - 225.0).abs() < 1e-4);
    }

    use super::*;

    /// Every arrangement x every assignment of the four areas x the sizes the
    /// window gets x with or without the other two areas: the slots stay
    /// inside the window, never overlap, and keep their usable minimum — or
    /// the whole window goes to the values for that size alone.
    #[test]
    fn every_arrangement_and_assignment_fits_every_size() {
        let arrangements = [
            LastShotArrangement::Auto,
            LastShotArrangement::Columns,
            LastShotArrangement::Rows,
            LastShotArrangement::LargeLeft,
            LastShotArrangement::LargeRight,
            LastShotArrangement::LargeTop,
            LastShotArrangement::LargeBottom,
            LastShotArrangement::TwoByTwo,
        ];
        let areas = [
            LastShotArea::Values,
            LastShotArea::Drawings,
            LastShotArea::Video,
            LastShotArea::Optimizer,
        ];
        // Every assignment: the four slots take the four areas in order, and
        // every rotation of the list is a different assignment.
        let mut assignments: Vec<[LastShotArea; 4]> = Vec::new();
        for start in 0..4 {
            let mut order: Vec<LastShotArea> = areas.to_vec();
            order.rotate_left(start);
            // And the swapped partners of the first two.
            for swap in [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)] {
                let mut candidate = order.clone();
                candidate.swap(swap.0, swap.1);
                assignments.push([candidate[0], candidate[1], candidate[2], candidate[3]]);
            }
            assignments.push([order[0], order[1], order[2], order[3]]);
        }
        let sizes = [
            [640.0, 480.0],
            [960.0, 560.0],
            [1280.0, 720.0],
            [1920.0, 1080.0],
            [2560.0, 1440.0],
        ];
        for arrangement in arrangements {
            for places in assignments.iter() {
                let layout = LastShotLayout {
                    arrangement,
                    places: *places,
                    ..Default::default()
                };
                for (video, drawings) in
                    [(true, true), (false, true), (true, false), (false, false)]
                {
                    for [w, h] in sizes {
                        let area = egui::Rect::from_min_size(
                            egui::pos2(0.0, 0.0),
                            egui::vec2(w, h - 60.0),
                        );
                        let resolved = resolve(
                            area,
                            &layout,
                            video,
                            usize::from(drawings) * 3,
                            false,
                            layout.splits,
                        );
                        // Non-Auto arrangements are ALWAYS drawn exactly as
                        // chosen and never collapse to values_only.
                        assert!(
                            !resolved.values_only,
                            "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: collapsed to values_only"
                        );
                        if arrangement != LastShotArrangement::Auto {
                            assert_eq!(
                                resolved.arrangement, arrangement,
                                "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: switched to {:?}",
                                resolved.arrangement
                            );
                        }
                        let mut present: Vec<egui::Rect> = Vec::new();
                        let slots = slot_count(resolved.arrangement);
                        for slot in 0..4 {
                            let expected_present = slot < slots
                                && match places[slot] {
                                    LastShotArea::Values
                                    | LastShotArea::DistributionGrid
                                    | LastShotArea::BigStats => true,
                                    LastShotArea::Drawings => drawings,
                                    LastShotArea::Video => video,
                                    LastShotArea::Optimizer => false,
                                };
                            if !expected_present {
                                assert_eq!(
                                    resolved.slots[slot], None,
                                    "{arrangement:?} {places:?} {w}x{h}: absent slot {slot} was placed"
                                );
                                continue;
                            }
                            let rect = resolved.slots[slot].unwrap_or_else(|| {
                                panic!(
                                    "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: present slot {slot} missing"
                                )
                            });
                            assert!(
                                rect.is_finite() && rect.is_positive(),
                                "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: slot {slot} invalid {rect:?}"
                            );
                            assert!(
                                area.min.x <= rect.min.x && area.min.y <= rect.min.y
                                    && rect.max.x <= area.max.x && rect.max.y <= area.max.y,
                                "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: slot {slot} outside"
                            );
                            present.push(rect);
                        }
                        for (i, a) in present.iter().enumerate() {
                            for b in present.iter().skip(i + 1) {
                                assert!(
                                    !a.intersects(*b),
                                    "{arrangement:?} {places:?} {w}x{h}: slots overlap {a:?} {b:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// With the Shot Optimizer placed in the fourth slot, every non-Auto
    /// arrangement keeps the user's chosen arrangement (never switching to
    /// TwoByTwo) and gives all four areas finite, non-overlapping rectangles.
    #[test]
    fn the_optimizer_in_the_fourth_slot_shows_only_in_the_two_by_two() {
        let places = [
            LastShotArea::Values,
            LastShotArea::Drawings,
            LastShotArea::Video,
            LastShotArea::Optimizer,
        ];
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 660.0));
        let optimizer_slot = places
            .iter()
            .position(|p| *p == LastShotArea::Optimizer)
            .unwrap();
        for arrangement in [
            LastShotArrangement::LargeLeft,
            LastShotArrangement::LargeRight,
            LastShotArrangement::LargeTop,
            LastShotArrangement::LargeBottom,
            LastShotArrangement::Rows,
            LastShotArrangement::Columns,
            LastShotArrangement::TwoByTwo,
        ] {
            let layout = LastShotLayout {
                arrangement,
                places,
                ..Default::default()
            };
            let resolved = resolve(area, &layout, true, 3, true, layout.splits);
            assert!(
                !resolved.values_only,
                "{arrangement:?}: the window collapsed to the values with the optimizer on"
            );
            assert_eq!(
                resolved.arrangement, arrangement,
                "{arrangement:?}: silently switched to {:?}",
                resolved.arrangement
            );
            if arrangement == LastShotArrangement::TwoByTwo {
                // The four-area arrangement shows its fourth place: the
                // optimizer parked there is drawn.
                let rect =
                    resolved.slots[optimizer_slot].expect("the two-by-two shows the optimizer");
                assert!(
                    rect.is_finite() && rect.is_positive(),
                    "{arrangement:?}: invalid optimizer slot {rect:?}"
                );
                assert!(
                    area.contains_rect(rect),
                    "{arrangement:?}: optimizer slot outside area {rect:?}"
                );
            } else {
                // A three-area arrangement has three slots: the parked
                // optimizer stays parked instead of squeezing the three.
                assert_eq!(
                    resolved.slots[optimizer_slot], None,
                    "{arrangement:?}: the parked optimizer must not draw"
                );
            }
        }
    }

    /// Auto picks an arrangement whose Values slot reaches the number goals at
    /// both review sizes when the window allows it.
    #[test]
    fn auto_picks_an_arrangement_reaching_values_goal() {
        let layout = LastShotLayout {
            arrangement: LastShotArrangement::Auto,
            ..Default::default()
        };
        let values_slot = layout
            .places
            .iter()
            .position(|p| *p == LastShotArea::Values)
            .unwrap();
        for (w, h, big_goal, normal_goal) in
            [(1912.0, 1004.0, 90.0, 52.0), (1272.0, 628.0, 52.0, 32.0)]
        {
            let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(w, h));
            let resolved = resolve(area, &layout, true, 3, false, layout.splits);
            assert!(!resolved.values_only);
            let rect = resolved.slots[values_slot].expect("Values slot missing");
            let sizes =
                super::super::cards::size_values(rect.width(), rect.height(), 4, 8, 2.9, 13.0);
            assert!(
                sizes.big_font >= big_goal && sizes.font >= normal_goal,
                "{w}x{h}: Auto picked {:?}, Values only reached {sizes:?}",
                resolved.arrangement
            );
        }
    }

    /// Priority splits give Values the largest share and shrink Drawings
    /// before Video when space is divided.
    #[test]
    fn priority_splits_favour_values_over_drawings() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1280.0, 660.0));
        let layout = LastShotLayout {
            arrangement: LastShotArrangement::Columns,
            places: [
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Video,
                LastShotArea::Optimizer,
            ],
            ..Default::default()
        };
        let resolved = resolve(area, &layout, true, 3, false, layout.splits);
        let v = resolved.slots[0].unwrap();
        let d = resolved.slots[1].unwrap();
        let vid = resolved.slots[2].unwrap();
        assert!(
            v.width() > vid.width(),
            "Values should beat Video: {} vs {}",
            v.width(),
            vid.width()
        );
        assert!(
            vid.width() > d.width(),
            "Video should beat Drawings: {} vs {}",
            vid.width(),
            d.width()
        );
    }

    /// C4-6: the drag handler maps `dividers[i] -> splits[i]`, so the divider
    /// holding s0 must sit at dividers[0] and the one holding s1 at
    /// dividers[1] — in every arrangement, mirrored or not. Before the fix the
    /// Large* forms swapped them depending on the mirror (dragging wrote the
    /// wrong split), and the large-absent branches put the s1-based cut at
    /// dividers[0], so dragging it wrote the unused s0 and the divider never
    /// moved. What matters is the drag axis: a vertical divider is dragged on
    /// x, a horizontal one on y; each must follow its own split. (The extent
    /// across the axis may still follow the other split — a stack's horizontal
    /// divider only spans the stack's width — but that never moves the cut.)
    #[test]
    fn the_split_dividers_sit_at_their_own_slot_in_every_arrangement() {
        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 700.0));
        let layout = LastShotLayout::default();
        let all = |slot: usize| slot < 3;
        let splits = [0.4, 0.6];
        // The coordinate the drag handler writes from: x for a vertical
        // divider, y for a horizontal one.
        let drag_coord = |r: Option<egui::Rect>| -> f32 {
            let r = r.expect("the divider is missing");
            if r.height() > r.width() {
                r.center().x
            } else {
                r.center().y
            }
        };
        // All three areas present: both dividers exist in every arrangement.
        for arrangement in [
            LastShotArrangement::LargeLeft,
            LastShotArrangement::LargeRight,
            LastShotArrangement::LargeTop,
            LastShotArrangement::LargeBottom,
            LastShotArrangement::TwoByTwo,
        ] {
            let base = geometry(area, &layout, arrangement, &all, splits);
            let moved_s0 = geometry(area, &layout, arrangement, &all, [0.75, splits[1]]);
            let moved_s1 = geometry(area, &layout, arrangement, &all, [splits[0], 0.2]);
            assert_ne!(
                drag_coord(base.dividers[0]),
                drag_coord(moved_s0.dividers[0]),
                "{arrangement:?}: dividers[0] did not follow s0"
            );
            assert_eq!(
                drag_coord(base.dividers[1]),
                drag_coord(moved_s0.dividers[1]),
                "{arrangement:?}: dividers[1] followed s0"
            );
            assert_eq!(
                drag_coord(base.dividers[0]),
                drag_coord(moved_s1.dividers[0]),
                "{arrangement:?}: dividers[0] followed s1"
            );
            assert_ne!(
                drag_coord(base.dividers[1]),
                drag_coord(moved_s1.dividers[1]),
                "{arrangement:?}: dividers[1] did not follow s1"
            );
        }
        // The large area off: the only divider left is the stack's s1 cut, and
        // it must still sit at dividers[1].
        for arrangement in [
            LastShotArrangement::LargeLeft,   // large slot 0
            LastShotArrangement::LargeRight,  // large slot 2
            LastShotArrangement::LargeTop,    // large slot 0
            LastShotArrangement::LargeBottom, // large slot 2
        ] {
            let large_slot = if matches!(
                arrangement,
                LastShotArrangement::LargeLeft | LastShotArrangement::LargeTop
            ) {
                0
            } else {
                2
            };
            let stack_only = |slot: usize| slot != large_slot;
            let base = geometry(area, &layout, arrangement, &stack_only, splits);
            let moved_s1 = geometry(area, &layout, arrangement, &stack_only, [splits[0], 0.2]);
            assert_eq!(
                base.dividers[0], None,
                "{arrangement:?}: an s0 divider sits at dividers[0] with the large area off"
            );
            assert_ne!(
                drag_coord(base.dividers[1]),
                drag_coord(moved_s1.dividers[1]),
                "{arrangement:?}: the stack cut did not follow s1"
            );
        }
    }
}
