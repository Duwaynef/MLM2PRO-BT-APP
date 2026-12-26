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
    /// The offered name. Lives here, not in the edit buffer: the name box is
    /// usually not drawn, and undrawn edits are pruned every frame. It is
    /// only a suggestion until a pick, a password save or Send Wi-Fi
    /// commits it to the draft.
    suggestion: Option<String>,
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
    /// The network name the panel stands for now: typed text, else the saved
    /// name, else the offered computer network. What Send Wi-Fi sends.
    pub fn effective_ssid(&self, edits: &crate::ui::form::TextEdits, saved: &str) -> String {
        if edits.is_editing(SSID_FIELD) {
            return edits.shown(SSID_FIELD, saved);
        }
        if saved.is_empty() {
            return self.suggestion.clone().unwrap_or_default();
        }
        saved.to_string()
    }

    /// Draw the fields into `ui`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        spec: &WifiFieldsSpec<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> WifiFieldsOutcome {
        let this_computer = if spec.enabled {
            super::wifi_current::cached()
        } else {
            None
        };
        self.show_with(ui, spec, draft, edit, this_computer)
    }

    fn show_with(
        &mut self,
        ui: &mut egui::Ui,
        spec: &WifiFieldsSpec<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
        this_computer: Option<String>,
    ) -> WifiFieldsOutcome {
        let mut outcome = WifiFieldsOutcome::default();
        let (mut ssid, phrase) = {
            let saved = &draft.monitors.mlm2pro.native_wifi;
            (saved.wifi_ssid.clone(), saved.wifi_phrase.clone())
        };
        if spec.enabled {
            // An empty box gets the computer's own network once, as a
            // suggestion only: when the unit's scan lists it, or always for a
            // unit that cannot scan. Committed to draft and marked dirty only
            // on explicit selection, password save, or Send Wi-Fi.
            let shown = self.effective_ssid(edit.edits, &ssid);
            if shown.is_empty() && !self.pc_prefill && !edit.edits.is_editing(SSID_FIELD) {
                if let Some(name) = this_computer.as_deref() {
                    let listed = spec.scan_results.iter().any(|(listed, _)| listed == name);
                    if listed || spec.scan_allowed.is_none() {
                        self.suggestion = Some(name.to_string());
                        self.pc_prefill = true;
                    }
                }
            }
            let shown = self.effective_ssid(edit.edits, &ssid);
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
                    self.suggestion = None;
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
        self.commit_name_on_password_save(edit.edits, draft, &phrase_before, &mut outcome.dirty);
        outcome
    }

    /// A saved password with no saved name takes the name shown (typed or
    /// suggested) with it.
    fn commit_name_on_password_save(
        &self,
        edits: &crate::ui::form::TextEdits,
        draft: &mut AppSettings,
        phrase_before: &str,
        dirty: &mut bool,
    ) {
        let nw = &mut draft.monitors.mlm2pro.native_wifi;
        if nw.wifi_phrase != phrase_before && nw.wifi_ssid.is_empty() {
            let shown = self.effective_ssid(edits, "");
            if !shown.is_empty() {
                nw.wifi_ssid = shown;
                *dirty = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SettingsJsonCache;
    use crate::ui::form::TextEdits;

    fn spec() -> WifiFieldsSpec<'static> {
        WifiFieldsSpec {
            picker_id: "t_pick",
            unit: "MLM2XPRO",
            scan_results: &[],
            scanning: false,
            scan_allowed: None,
            enabled: true,
        }
    }

    /// Run `n` Settings frames the way the page does (begin, draw, prune);
    /// returns whether any frame reported dirty.
    fn frames(
        fields: &mut WifiFields,
        edits: &mut TextEdits,
        draft: &mut AppSettings,
        n: usize,
    ) -> bool {
        let ctx = egui::Context::default();
        let mut json = SettingsJsonCache::default();
        let mut undo = None;
        let mut pending = None;
        let mut dirty = false;
        for _ in 0..n {
            edits.begin_frame();
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut edit = SectionState {
                        edits: &mut *edits,
                        undo: &mut undo,
                        json: &mut json,
                        pending_switch: &mut pending,
                    };
                    let out =
                        fields.show_with(ui, &spec(), draft, &mut edit, Some("HomeNet".into()));
                    dirty |= out.dirty;
                });
            });
            edits.prune_undrawn();
        }
        dirty
    }

    fn empty_draft() -> AppSettings {
        let mut draft = AppSettings::default();
        draft.monitors.mlm2pro.native_wifi.wifi_ssid.clear();
        draft
    }

    #[test]
    fn the_prefill_is_a_suggestion_that_survives_frames_without_touching_the_draft() {
        let mut fields = WifiFields::default();
        let mut edits = TextEdits::default();
        let mut draft = empty_draft();
        let before = draft.clone();
        assert!(!frames(&mut fields, &mut edits, &mut draft, 5));
        assert_eq!(draft, before);
        assert!(!edits.is_editing(SSID_FIELD));
        assert_eq!(fields.effective_ssid(&edits, ""), "HomeNet");
    }

    #[test]
    fn a_password_save_commits_the_suggested_name_with_it() {
        let mut fields = WifiFields::default();
        let mut edits = TextEdits::default();
        let mut draft = empty_draft();
        frames(&mut fields, &mut edits, &mut draft, 3);
        draft.monitors.mlm2pro.native_wifi.wifi_phrase = "secret".into();
        let mut dirty = false;
        fields.commit_name_on_password_save(&edits, &mut draft, "", &mut dirty);
        assert!(dirty);
        assert_eq!(draft.monitors.mlm2pro.native_wifi.wifi_ssid, "HomeNet");
        assert_eq!(draft.monitors.mlm2pro.native_wifi.wifi_phrase, "secret");
    }

    #[test]
    fn send_wifi_uses_the_suggestion_unless_typed_or_saved() {
        let mut fields = WifiFields::default();
        let mut edits = TextEdits::default();
        let mut draft = empty_draft();
        frames(&mut fields, &mut edits, &mut draft, 2);
        assert_eq!(fields.effective_ssid(&edits, ""), "HomeNet");
        assert_eq!(fields.effective_ssid(&edits, "Saved"), "Saved");
        edits.fill(SSID_FIELD, "Typed");
        assert_eq!(fields.effective_ssid(&edits, ""), "Typed");
        edits.fill(SSID_FIELD, "");
        assert_eq!(fields.effective_ssid(&edits, ""), "");
    }
}
