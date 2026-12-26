//! The Wi-Fi network fields both MLM units' Settings sections draw: the
//! network picker ([`super::wifi_picker`]), the name box for a network the
//! picker does not list, and the password with its "Show" checkbox. Both
//! units edit the one saved network (`/Monitors/Mlm2Pro/WifiSsid` and
//! `/Monitors/Mlm2Pro/WifiPassword`, the password coded on disk), so the
//! fields keep those keys and the `wifi_ssid`/`wifi_phrase` edit ids.
//!
//! Everything here is laid out with the form helpers; no colour is set.

use super::wifi_picker::{self, Pick, PickerRow};
use crate::launch_monitor::SectionState;
use crate::settings::AppSettings;
use crate::ui::form::{valid_any, TextSection};
use eframe::egui;

/// The ids the typed fields are saved under.
pub const SSID_FIELD: &str = "wifi_ssid";
pub const PHRASE_FIELD: &str = "wifi_phrase";

/// What one panel remembers between frames.
#[derive(Debug, Default)]
pub struct WifiFields {
    /// The computer's network was offered once; a cleared box stays empty.
    pc_prefill: bool,
    /// "Other network…" is picked: the name box stays up.
    other: bool,
    /// The password is shown in clear.
    show_phrase: bool,
}

/// What the fields show this frame.
pub struct WifiFieldsSpec<'a> {
    /// The picker's egui id.
    pub picker_id: &'a str,
    /// The unit's name, for the scan button's hover text.
    pub unit: &'a str,
    /// The unit's scan (empty for a unit that cannot scan).
    pub scan_results: &'a [(String, i32)],
    pub scanning: bool,
    /// `Some(allowed)` for a unit that scans, `None` for one that cannot
    /// (it lists the computer's own network instead).
    pub scan_allowed: Option<bool>,
    /// `false` greys the password and drops the picker and the name box
    /// (the MLM2PRO's Direct Connect: the saved network is not used).
    pub enabled: bool,
}

/// What happened this frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WifiFieldsOutcome {
    /// A field changed the draft.
    pub dirty: bool,
    /// The scan button was clicked: the caller asks the unit to scan.
    pub scan_clicked: bool,
}

impl WifiFields {
    /// Draw the fields into `ui`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        spec: &WifiFieldsSpec<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> WifiFieldsOutcome {
        let mut outcome = WifiFieldsOutcome::default();
        let (mut ssid, phrase) = {
            let saved = &draft.monitors.mlm2pro.native_wifi;
            (saved.wifi_ssid.clone(), saved.wifi_phrase.clone())
        };
        if spec.enabled {
            let this_computer = super::wifi_current::cached();
            // An empty box gets the computer's own network once in the edit
            // buffer only: when the unit's scan lists it, or always for a
            // unit that cannot scan. Committed to draft and marked dirty only
            // on explicit selection, password save, or Send Wi-Fi.
            let shown = edit.edits.shown(SSID_FIELD, &ssid);
            if shown.is_empty() && !self.pc_prefill {
                if let Some(name) = this_computer.as_deref() {
                    let listed = spec.scan_results.iter().any(|(listed, _)| listed == name);
                    if listed || spec.scan_allowed.is_none() {
                        edit.edits.fill(SSID_FIELD, name);
                        self.pc_prefill = true;
                    }
                }
            }
            let shown = edit.edits.shown(SSID_FIELD, &ssid);
            let row = PickerRow {
                id: spec.picker_id,
                results: spec.scan_results,
                current: &shown,
                this_computer: this_computer.as_deref(),
                scanning: spec.scanning,
                scan_allowed: spec.scan_allowed,
                unit: spec.unit,
            };
            let (pick, scan_clicked) = wifi_picker::picker_row(ui, &row);
            outcome.scan_clicked = scan_clicked;
            match pick {
                Pick::Selected(name) => {
                    draft.monitors.mlm2pro.native_wifi.wifi_ssid = name.clone();
                    ssid = name.clone();
                    edit.edits.fill(SSID_FIELD, &name);
                    outcome.dirty = true;
                    self.other = false;
                }
                Pick::Other => self.other = true,
                Pick::None => {}
            }
            // The name box only for a name the picker does not list: a
            // hidden or unscanned network.
            if row.name_box_needed(self.other) {
                edit.edits.field(
                    ui,
                    SSID_FIELD,
                    "Wi-Fi Network Name",
                    TextSection::Monitor(0),
                    &ssid,
                    Some("wifi"),
                    "/Monitors/Mlm2Pro/WifiSsid",
                    valid_any,
                    false,
                    false,
                    true,
                    None,
                    None,
                    draft,
                    &mut outcome.dirty,
                );
            }
        }
        let show_phrase = &mut self.show_phrase;
        let phrase_before = draft.monitors.mlm2pro.native_wifi.wifi_phrase.clone();
        edit.edits.field(
            ui,
            PHRASE_FIELD,
            "Wi-Fi Password",
            TextSection::Monitor(0),
            &phrase,
            Some("wifi"),
            "/Monitors/Mlm2Pro/WifiPassword",
            valid_any,
            !*show_phrase,
            false,
            spec.enabled,
            Some(&mut |ui| {
                ui.checkbox(show_phrase, "Show");
            }),
            None,
            draft,
            &mut outcome.dirty,
        );
        if draft.monitors.mlm2pro.native_wifi.wifi_phrase != phrase_before
            && draft.monitors.mlm2pro.native_wifi.wifi_ssid.is_empty()
        {
            let shown = edit.edits.shown(SSID_FIELD, "");
            if !shown.is_empty() {
                draft.monitors.mlm2pro.native_wifi.wifi_ssid = shown;
                outcome.dirty = true;
            }
        }
        outcome
    }
}
