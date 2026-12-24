//! The one Wi-Fi network picker the MLM2PRO's setup window and both MLM
//! units' Settings sections draw (a unit that cannot scan lists the
//! computer's own network instead): the unit's scan as a dropdown — strongest first,
//! four signal bars, the computer's own network marked — with "Other
//! network…" last for a hidden or unscanned name, the scan button and the
//! Refresh of the computer's own network on the same row.
//!
//! Signal: the unit reports the strength as a positive number and the
//! makers' app turns it into four bars without ever showing the number; it
//! is not dBm (the signed dBm of this link lives on another characteristic).
//! The bars here are the same idea: four steps from the magnitude, never a
//! "dBm" label with a positive number.

use crate::ui::form;
use eframe::egui;

/// What the user picked in the row this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Nothing clicked.
    None,
    /// A scanned network (the computer's own among them).
    Selected(String),
    /// "Other network…": the name box is shown for a hidden or unscanned name.
    Other,
}

/// The last menu entry: a name the unit did not list.
pub const OTHER_LABEL: &str = "Other network…";

/// How many of the four signal bars the unit's number means. The number is
/// a magnitude — bigger is stronger, like the makers' app's bars — and
/// negative values are read as their magnitude too, so older captures still
/// show sane bars.
pub fn bar_count(value: i32) -> usize {
    let m = value.unsigned_abs().min(100) as usize;
    if m >= 70 {
        4
    } else if m >= 45 {
        3
    } else if m >= 25 {
        2
    } else {
        1
    }
}

/// The four bars at the right of a menu row, drawn with the painter: the
/// embedded font has no block glyphs, and a number in "dBm" would be a lie.
fn paint_bars(ui: &egui::Ui, row: &egui::Rect, filled: usize) {
    let bar_w = 4.0;
    let gap = 2.0;
    let height = 10.0;
    let right = row.right() - 4.0;
    let weak = ui.visuals().weak_text_color();
    let strong = ui.visuals().strong_text_color();
    for i in 0..4usize {
        let x = right - (4 - i) as f32 * (bar_w + gap) + gap;
        let rect = egui::Rect::from_min_max(
            egui::pos2(x, row.center().y - height / 2.0),
            egui::pos2(x + bar_w, row.center().y + height / 2.0),
        );
        ui.painter()
            .rect_filled(rect, 1.0, if i < filled { strong } else { weak });
    }
}

/// The scan as the menu shows it: strongest first, one entry per name (the
/// strongest of a duplicate kept).
pub fn sorted(results: &[(String, i32)]) -> Vec<(String, i32)> {
    let mut best: Vec<(String, i32)> = Vec::new();
    for (ssid, value) in results {
        match best.iter_mut().find(|(name, _)| name == ssid) {
            Some(slot) if *value > slot.1 => slot.1 = *value,
            Some(_) => {}
            None => best.push((ssid.clone(), *value)),
        }
    }
    best.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    best
}

/// Whether the name box has to be shown: the typed name is not one of the
/// unit's own (a hidden or unscanned network).
pub fn name_box_needed(results: &[(String, i32)], current: &str, other: bool) -> bool {
    if other {
        return true;
    }
    !current.is_empty() && !sorted(results).iter().any(|(ssid, _)| ssid == current)
}

/// One picker row, for [`picker_row`].
pub struct PickerRow<'a> {
    pub id: &'a str,
    /// The unit's scan.
    pub results: &'a [(String, i32)],
    /// The name shown (typed text included).
    pub current: &'a str,
    /// The computer's own network, if known.
    pub this_computer: Option<&'a str>,
    pub scanning: bool,
    /// `Some(allowed)`: the unit scans, and the scan button is enabled when
    /// `allowed`. `None`: the unit cannot scan; there is no scan button and
    /// the computer's own network is listed instead, without signal bars.
    pub scan_allowed: Option<bool>,
    /// The unit's name, for the scan button's hover text.
    pub unit: &'a str,
}

impl PickerRow<'_> {
    /// The menu entries: the scan strongest first, then (for a unit that
    /// cannot scan) the computer's own network, which has no signal.
    fn entries(&self) -> Vec<(String, Option<i32>)> {
        let mut entries: Vec<(String, Option<i32>)> = sorted(self.results)
            .into_iter()
            .map(|(ssid, value)| (ssid, Some(value)))
            .collect();
        if self.scan_allowed.is_none() {
            if let Some(pc) = self.this_computer.filter(|pc| !pc.is_empty()) {
                if !entries.iter().any(|(ssid, _)| ssid == pc) {
                    entries.push((pc.to_string(), None));
                }
            }
        }
        entries
    }

    /// [`name_box_needed`] over this row's entries.
    pub fn name_box_needed(&self, other: bool) -> bool {
        if other {
            return true;
        }
        !self.current.is_empty() && !self.entries().iter().any(|(ssid, _)| ssid == self.current)
    }
}

/// The row: the "Wi-Fi Network:" dropdown with the scan button and the
/// Refresh beside it. Returns what was picked and whether the scan button
/// was clicked.
#[allow(clippy::too_many_arguments)]
pub fn row(
    ui: &mut egui::Ui,
    id: &str,
    results: &[(String, i32)],
    current: &str,
    this_computer: Option<&str>,
    scanning: bool,
    scan_allowed: bool,
) -> (Pick, bool) {
    picker_row(
        ui,
        &PickerRow {
            id,
            results,
            current,
            this_computer,
            scanning,
            scan_allowed: Some(scan_allowed),
            unit: "MLM2PRO",
        },
    )
}

/// [`row`] for any unit, scanning or not.
pub fn picker_row(ui: &mut egui::Ui, row: &PickerRow<'_>) -> (Pick, bool) {
    let entries = row.entries();
    let current = row.current;
    let this_computer = row.this_computer;
    let current_on_list = !current.is_empty() && entries.iter().any(|(ssid, _)| ssid == current);
    let other = !current.is_empty() && !current_on_list;
    let selected_text = if current_on_list {
        let suffix = if this_computer == Some(current) {
            "  (this computer)"
        } else {
            ""
        };
        format!("{current}{suffix}")
    } else if other {
        OTHER_LABEL.to_string()
    } else {
        "Select network…".to_string()
    };

    let mut pick = Pick::None;
    let mut scan_clicked = false;
    // Wrapped, not a plain horizontal row: the scan button and the Refresh
    // fold under the combo on a narrow window instead of overflowing it.
    ui.horizontal_wrapped(|ui| {
        form::combo(ui, row.id, &selected_text, form::MENU_WIDTH, |ui| {
            for (ssid, value) in &entries {
                let mut label = ssid.clone();
                if this_computer == Some(ssid.as_str()) {
                    label.push_str("  (this computer)");
                }
                let response = ui.selectable_label(current_on_list && ssid == current, label);
                let response = match value {
                    Some(value) => {
                        paint_bars(ui, &response.rect, bar_count(*value));
                        response.on_hover_text(format!(
                            "Signal {} of 4 bars. The unit reports the strength as a number, \
                             not in dBm.",
                            bar_count(*value)
                        ))
                    }
                    None => response.on_hover_text(
                        "The network this computer is on. The unit has to join the same one.",
                    ),
                };
                if response.clicked() {
                    pick = Pick::Selected(ssid.clone());
                }
            }
            if ui.selectable_label(other, OTHER_LABEL).clicked() {
                pick = Pick::Other;
            }
        });
        if let Some(scan_allowed) = row.scan_allowed {
            let scan_label = if row.scanning {
                "Scanning..."
            } else {
                "Scan for Networks"
            };
            if ui
                .add_enabled(scan_allowed && !row.scanning, egui::Button::new(scan_label))
                .on_hover_text(format!(
                    "The {} looks for networks it can reach. Turn it on first.",
                    row.unit
                ))
                .clicked()
            {
                scan_clicked = true;
            }
        }
        // The computer's own network, read again on demand: the picker marks
        // it "(this computer)" and both panels' fields preselect it.
        if ui
            .button(egui::RichText::new("Refresh").small())
            .on_hover_text("Read the network this computer is on again.")
            .clicked()
        {
            super::wifi_current::refresh();
        }
    });
    (pick, scan_clicked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_is_strongest_first_one_entry_per_name() {
        let scan = vec![
            ("Weak".to_string(), 10),
            ("HomeNet".to_string(), 71),
            ("Weak".to_string(), 5),
            ("HomeNet".to_string(), 40),
        ];
        let sorted = sorted(&scan);
        assert_eq!(
            sorted,
            vec![("HomeNet".to_string(), 71), ("Weak".to_string(), 10),]
        );
    }

    #[test]
    fn bars_are_four_steps_and_never_a_dbm_label() {
        assert_eq!(bar_count(71), 4);
        assert_eq!(bar_count(50), 3);
        assert_eq!(bar_count(30), 2);
        assert_eq!(bar_count(5), 1);
        // A negative value is a magnitude too, never printed as dBm here.
        assert_eq!(bar_count(-50), bar_count(50));
    }

    #[test]
    fn the_name_box_appears_only_for_a_name_the_unit_did_not_list() {
        let scan = vec![("HomeNet".to_string(), 71)];
        assert!(!name_box_needed(&scan, "HomeNet", false));
        assert!(!name_box_needed(&scan, "", false), "nothing picked yet");
        assert!(name_box_needed(&scan, "Hidden", false));
        assert!(name_box_needed(&scan, "HomeNet", true), "Other stays open");
    }

    /// A unit that cannot scan lists the computer's own network instead, so
    /// picking it needs no name box; any other name still does.
    #[test]
    fn a_scanless_unit_offers_the_computers_network() {
        let row = |current| PickerRow {
            id: "t",
            results: &[],
            current,
            this_computer: Some("HomeNet"),
            scanning: false,
            scan_allowed: None,
            unit: "MLM2XPRO",
        };
        assert_eq!(row("").entries(), vec![("HomeNet".to_string(), None)]);
        assert!(!row("HomeNet").name_box_needed(false));
        assert!(row("Hidden").name_box_needed(false));
        assert!(row("HomeNet").name_box_needed(true));
        // A scanning unit never gets the extra entry.
        let scanning = PickerRow {
            scan_allowed: Some(true),
            ..row("")
        };
        assert!(scanning.entries().is_empty());
    }
}
