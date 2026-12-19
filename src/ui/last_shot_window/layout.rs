//! Where the Last Shot window's three areas sit: the six arrangements, what
//! Automatic picks from the window's shape, the fallbacks for a window too
//! small for the chosen one, and the divider rectangles to drag.
//!
//! The places say which area takes which slot; the arrangement says which
//! slot is the large one and how the slots divide the window. An area that
//! is off or has nothing to show gives its space to the others: its slot
//! collapses and the remaining ones divide what is left.
use crate::settings::{
    LastShotArea, LastShotArrangement, LastShotLayout, LAST_SHOT_DEFAULT_SPLITS,
};
use eframe::egui;

/// The smallest rectangle each area stays usable at.
pub const MIN_VALUES: [f32; 2] = [260.0, 140.0];
pub const MIN_DRAWINGS: [f32; 2] = [220.0, 150.0];
pub const MIN_VIDEO: [f32; 2] = [260.0, 150.0];
pub const MIN_OPTIMIZER: [f32; 2] = [240.0, 180.0];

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
    /// True when no arrangement fitted and only the values stay, for this
    /// size alone; the saved setting does not change.
    pub values_only: bool,
}

fn min_for(area: LastShotArea) -> [f32; 2] {
    match area {
        LastShotArea::Values => MIN_VALUES,
        LastShotArea::Drawings => MIN_DRAWINGS,
        LastShotArea::Video => MIN_VIDEO,
        LastShotArea::Optimizer => MIN_OPTIMIZER,
    }
}

/// The arrangements tried when the chosen one cannot fit, in order.
const FALLBACKS: [LastShotArrangement; 4] = [
    LastShotArrangement::LargeLeft,
    LastShotArrangement::LargeTop,
    LastShotArrangement::Rows,
    LastShotArrangement::Columns,
];

/// Resolve `area` for `layout`: which slot gets which rectangle and where
/// the dividers are. `splits` are the ratios the dividers hold (already
/// clamped by the caller or by [`LastShotLayout::clamp_split`]).
pub fn resolve(
    area: egui::Rect,
    layout: &LastShotLayout,
    video_present: bool,
    drawings_present: bool,
    optimizer_present: bool,
    splits: [f32; 2],
) -> Resolved {
    let present = |slot: usize| -> bool {
        match layout.places[slot] {
            LastShotArea::Values => true,
            LastShotArea::Drawings => drawings_present,
            LastShotArea::Video => video_present,
            // While the Shot Optimizer is off its place shows nothing and
            // gives its space to the others, so the default view is unchanged.
            LastShotArea::Optimizer => optimizer_present,
        }
    };
    // The ratios each arrangement starts from: the saved ones were dragged
    // in another arrangement and can starve this one's bands.
    let sane = |a: LastShotArrangement| -> [f32; 2] {
        if matches!(
            a,
            LastShotArrangement::Columns | LastShotArrangement::Rows
        ) {
            [1.0 / 3.0, 0.5]
        } else {
            LAST_SHOT_DEFAULT_SPLITS
        }
    };
    let chosen = match layout.arrangement {
        LastShotArrangement::Auto => {
            // Automatic picks by the numbers it can show, not by the shape:
            // every arrangement that fits is scored by the largest number
            // size its values area allows, drawings and video keeping their
            // minimums, and the best wins.
            let big_n = layout.values.iter().filter(|v| v.big).count();
            let normal_n = layout.values.len() - big_n;
            let slot = layout
                .places
                .iter()
                .position(|p| *p == LastShotArea::Values)
                .unwrap_or(0);
            let mut best: Option<((f32, f32), LastShotArrangement)> = None;
            for arrangement in [
                LastShotArrangement::Columns,
                LastShotArrangement::Rows,
                LastShotArrangement::LargeLeft,
                LastShotArrangement::LargeRight,
                LastShotArrangement::LargeTop,
                LastShotArrangement::LargeBottom,
                LastShotArrangement::TwoByTwo,
            ] {
                let sp = sane(arrangement);
                let r = geometry(area, layout, arrangement, &present, sp);
                if !fits(&r, layout, &present) {
                    continue;
                }
                let Some(rect) = r.slots[slot] else { continue };
                let sizes = super::cards::size_values(
                    rect.width(),
                    rect.height(),
                    big_n,
                    normal_n,
                    2.9,
                    13.0,
                );
                // The big numbers lead: a window that cannot show them big
                // has failed its purpose even if the normal ones read well.
                let key = (sizes.big_font, sizes.font);
                if best.as_ref().map(|b| key > b.0).unwrap_or(true) {
                    best = Some((key, arrangement));
                }
            }
            best.map(|b| b.1).unwrap_or(LastShotArrangement::LargeLeft)
        }
        other => other,
    };
    let mut candidates: Vec<(LastShotArrangement, [f32; 2])> = vec![(chosen, splits)];
    for arrangement in std::iter::once(chosen).chain(FALLBACKS.iter().copied()) {
        let alt = sane(arrangement);
        if candidates.last() != Some(&(arrangement, alt)) {
            candidates.push((arrangement, alt));
        }
    }
    for (arrangement, sp) in candidates {
        let resolved = geometry(area, layout, arrangement, &present, sp);
        if fits(&resolved, layout, &present) {
            return resolved;
        }
    }
    // Nothing fits: the values alone, scrolling, for this size only.
    Resolved {
        arrangement: chosen,
        slots: [Some(area), None, None, None],
        dividers: [None, None],
        values_only: true,
    }
}

fn fits(
    resolved: &Resolved,
    layout: &LastShotLayout,
    present: &dyn Fn(usize) -> bool,
) -> bool {
    for slot in 0..4 {
        if !present(slot) {
            continue;
        }
        let Some(rect) = resolved.slots[slot] else {
            return false;
        };
        let min = min_for(layout.places[slot]);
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
            if count == 3 {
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
            // other band stacks the two remaining slots. An area that is off
            // gives its band to the others, so each band exists only when
            // its area does.
            let large_slot = if left_first { 0 } else { 2 };
            // The stack takes the two slots that are not the large one.
            let (stack_a, stack_b) = if large_slot == 0 { (1, 2) } else { (0, 1) };
            let large_present = present(large_slot);
            let stack_present = present(stack_a) || present(stack_b);
            let large_x = first_cut(area, true, s0);
            let cut = area.min.y + area.height() * s1;
            let small_x0 = if left_first { large_x } else { area.min.x };
            let small_x1 = if left_first { area.max.x } else { large_x };
            if large_present && stack_present {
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
                dividers[if left_first { 0 } else { 1 }] =
                    Some(divider_rect(area, true, large_x));
                if present(stack_a) && present(stack_b) {
                    slots[stack_a] = Some(egui::Rect::from_min_max(
                        egui::pos2(small_x0, area.min.y),
                        egui::pos2(small_x1, cut),
                    ));
                    slots[stack_b] = Some(egui::Rect::from_min_max(
                        egui::pos2(small_x0, cut),
                        egui::pos2(small_x1, area.max.y),
                    ));
                    dividers[if left_first { 1 } else { 0 }] =
                        Some(egui::Rect::from_center_size(
                            egui::pos2((small_x0 + small_x1) / 2.0, cut),
                            egui::vec2(small_x1 - small_x0, GAP),
                        ));
                } else {
                    let slot = if present(stack_a) { stack_a } else { stack_b };
                    slots[slot] = Some(egui::Rect::from_min_max(
                        egui::pos2(small_x0, area.min.y),
                        egui::pos2(small_x1, area.max.y),
                    ));
                }
            } else if large_present {
                // Nothing to stack: the large area takes the whole window.
                slots[large_slot] = Some(area);
            } else if present(stack_a) && present(stack_b) {
                slots[stack_a] = Some(egui::Rect::from_min_max(
                    area.min,
                    egui::pos2(area.max.x, cut),
                ));
                slots[stack_b] = Some(egui::Rect::from_min_max(
                    egui::pos2(area.min.x, cut),
                    area.max,
                ));
                dividers[0] = Some(egui::Rect::from_center_size(
                    egui::pos2((area.min.x + area.max.x) / 2.0, cut),
                    egui::vec2(area.width(), GAP),
                ));
            } else if let Some(slot) = [stack_a, stack_b].into_iter().find(|s| present(*s)) {
                slots[slot] = Some(area);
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
            // The stack takes the two slots that are not the large one.
            let (stack_a, stack_b) = if large_slot == 0 { (1, 2) } else { (0, 1) };
            let large_present = present(large_slot);
            let stack_present = present(stack_a) || present(stack_b);
            let large_y = first_cut(area, false, s0);
            let cut = area.min.x + area.width() * s1;
            let small_y0 = if large_first { large_y } else { area.min.y };
            let small_y1 = if large_first { area.max.y } else { large_y };
            if large_present && stack_present {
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
                dividers[if large_first { 0 } else { 1 }] =
                    Some(divider_rect(area, false, large_y));
                if present(stack_a) && present(stack_b) {
                    slots[stack_a] = Some(egui::Rect::from_min_max(
                        egui::pos2(area.min.x, small_y0),
                        egui::pos2(cut, small_y1),
                    ));
                    slots[stack_b] = Some(egui::Rect::from_min_max(
                        egui::pos2(cut, small_y0),
                        egui::pos2(area.max.x, small_y1),
                    ));
                    dividers[if large_first { 1 } else { 0 }] =
                        Some(egui::Rect::from_center_size(
                            egui::pos2(cut, (small_y0 + small_y1) / 2.0),
                            egui::vec2(GAP, small_y1 - small_y0),
                        ));
                } else {
                    let slot = if present(stack_a) { stack_a } else { stack_b };
                    slots[slot] = Some(egui::Rect::from_min_max(
                        egui::pos2(area.min.x, small_y0),
                        egui::pos2(area.max.x, small_y1),
                    ));
                }
            } else if large_present {
                slots[large_slot] = Some(area);
            } else if present(stack_a) && present(stack_b) {
                slots[stack_a] = Some(egui::Rect::from_min_max(
                    egui::pos2(area.min.x, area.min.y),
                    egui::pos2(cut, area.max.y),
                ));
                slots[stack_b] = Some(egui::Rect::from_min_max(
                    egui::pos2(cut, area.min.y),
                    area.max,
                ));
                dividers[0] = Some(egui::Rect::from_center_size(
                    egui::pos2(cut, (area.min.y + area.max.y) / 2.0),
                    egui::vec2(GAP, area.height()),
                ));
            } else if let Some(slot) = [stack_a, stack_b].into_iter().find(|s| present(*s)) {
                slots[slot] = Some(area);
            }
        }
    }
    // Half a gap on every side    }
    // Half a gap on every side, so two slots keep a gap between them and
    // the divider sits inside it.
    let slots = slots.map(|rect| rect.map(|rect| rect.shrink(GAP / 2.0)));
    Resolved {
        arrangement,
        slots,
        dividers,
        values_only: false,
    }
}

/// The slot rectangles of one arrangement for a thumbnail: every slot
/// present, the saved places irrelevant.
fn present_slots(present: &dyn Fn(usize) -> bool) -> usize {
    (0..3).filter(|s| present(*s)).count()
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
        3 => vec![
            first_cut(area, vertical, s0),
            second_cut(area, vertical, s0, s1),
        ],
        2 => vec![first_cut(area, vertical, s0)],
        _ => vec![],
    };
    let mut bounds = std::iter::once(if vertical { area.min.x } else { area.min.y })
        .chain(cuts)
        .chain(std::iter::once(if vertical { area.max.x } else { area.max.y }));
    let mut start = bounds.next().unwrap_or(0.0);
    for (slot, slot_out) in out.iter_mut().enumerate() {
        if !present(slot) {
            continue;
        }
        let end = bounds.next().unwrap_or(start);
        let rect = if vertical {
            egui::Rect::from_min_max(
                egui::pos2(start, area.min.y),
                egui::pos2(end, area.max.y),
            )
        } else {
            egui::Rect::from_min_max(
                egui::pos2(area.min.x, start),
                egui::pos2(area.max.x, end),
            )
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
                assignments.push([
                    candidate[0],
                    candidate[1],
                    candidate[2],
                    candidate[3],
                ]);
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
                for (video, drawings) in [(true, true), (false, true), (true, false), (false, false)] {
                    for [w, h] in sizes {
                        let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(w, h - 60.0));
                        let resolved = resolve(area, &layout, video, drawings, false, layout.splits);
                        if resolved.values_only {
                            // Only the values stay: they own the whole area.
                            assert_eq!(resolved.slots[0], Some(area));
                            continue;
                        }
                        let mut present: Vec<egui::Rect> = Vec::new();
                        for slot in 0..4 {
                            let Some(rect) = resolved.slots[slot] else {
                                continue;
                            };
                            assert!(
                                area.min.x <= rect.min.x && area.min.y <= rect.min.y
                                    && rect.max.x <= area.max.x && rect.max.y <= area.max.y,
                                "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: slot {slot} outside"
                            );
                            let min = min_for(places[slot]);
                            assert!(
                                rect.width() >= min[0] - 0.5 && rect.height() >= min[1] - 0.5,
                                "{arrangement:?} {places:?} {w}x{h} v={video} d={drawings}: slot {slot} too small {rect:?}"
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
}


