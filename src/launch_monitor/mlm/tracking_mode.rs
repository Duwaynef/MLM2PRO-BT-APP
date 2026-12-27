//! Shared Tracking Mode selector row for the MLM2PRO and MLM2XPRO settings
//! panels. Uses the standard form helpers; no hardcoded colours.

use crate::launch_monitor::mlm::v3::ball::AlgoMode;
use crate::launch_monitor::mlm::v3::identity::V3Identity;
use crate::settings::AppSettings;
use crate::ui::form::{self, combo, setting_row};
use eframe::egui;

/// Draw the Tracking Mode (`Indoor` / `Outdoor`) row, reading and writing
/// the device key selected by `identity`. Returns whether the value changed.
pub fn tracking_mode_row(
    ui: &mut egui::Ui,
    id_salt: &str,
    identity: V3Identity,
    draft: &mut AppSettings,
) -> bool {
    let current = AlgoMode::from_setting(identity.tracking_mode(draft));
    let slot = identity.tracking_mode_mut(draft);
    let mut dirty = false;
    setting_row(ui, "Tracking Mode:", |ui| {
        combo(ui, id_salt, current.label(), form::MENU_WIDTH, |ui| {
            for mode in [AlgoMode::Indoor, AlgoMode::Outdoor] {
                let val = i32::from(mode.code());
                if ui.selectable_value(slot, val, mode.label()).changed() {
                    dirty = true;
                }
            }
        });
    });
    dirty
}
