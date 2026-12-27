//! Shared FW 6 Settings UI rows: club selection, Advanced numbers (air
//! pressure, temperature, sleep/turn-off timers), alignment gate, and level
//! sensor keep-alive. Both MLM2PRO and MLM2XPRO panels call these directly,
//! choosing the device's own settings keys via [`V3Identity`].

use crate::launch_monitor::mlm::fw6::alignment_window::{set_alignment_gate, AlignmentWindowState};
use crate::launch_monitor::mlm::fw6::paths;
use crate::launch_monitor::mlm::v3::V3Identity;
use crate::launch_monitor::{unit_is_up, MonitorUiContext, SectionState, SwitchPick};
use crate::settings::AppSettings;
use crate::ui::form::{
    self, check_row, combo, note, record_undo, restore, restore_in, restore_with_action_in,
    setting_row,
};
use eframe::egui;
use serde::Serialize;

/// What the air rows say while Tournament Mode is on: the driver sends
/// standard air (1013.25 hPa, 15 °C) whatever the settings say.
const TOURNAMENT_AIR_HINT: &str = "Off in Tournament Mode. The unit gets standard \
     air (1013.25 hPa, 15 °C) while Tournament Mode is on.";

/// The MLM2PRO's air, timer and club-selection keys are FW 6 only: the FW 4.x
/// V2 driver sends its own fixed values and never reads them. The firmware is
/// unknown before the first connection, so the rows stay visible and carry
/// this label instead. The MLM2XPRO is always FW 6 and gets no label.
const FW6_ONLY_NOTE: &str = "Used by FW 6 units only.";
const FW6_ONLY_HINT: &str = "Used by FW 6 units only: on FW 4.x the unit's values \
     are fixed.";

/// What differs between the two units' "Connection Mode:" menus: their own
/// mode list and labels (the units offer different modes), the menu id and
/// the settings path a confirmed switch writes.
pub struct ModeMenu<'a, M> {
    pub id_salt: &'a str,
    pub switch_path: &'static str,
    pub all: &'a [M],
    pub label: fn(M) -> &'static str,
}

/// The "Connection Mode:" menu both MLM units draw. Picking another mode
/// while the unit is up does not write the draft: the shell is asked to
/// confirm the switch first (`pending_switch`). Returns whether the draft
/// changed.
pub fn connection_mode_picker<M: Copy + PartialEq + Serialize>(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    edit: &mut SectionState<'_>,
    menu: &ModeMenu<'_, M>,
    current: &mut M,
) -> bool {
    let before = *current;
    let mut selected = before;
    let shown = (menu.label)(before);
    let mut picked = false;
    setting_row(ui, "Connection Mode:", |ui| {
        combo(ui, menu.id_salt, shown, form::MENU_WIDTH, |ui| {
            for &candidate in menu.all {
                if ui
                    .selectable_value(&mut selected, candidate, (menu.label)(candidate))
                    .changed()
                {
                    picked = true;
                }
            }
        });
    });
    if !(picked && selected != before) {
        return false;
    }
    if unit_is_up(cx.ctx) {
        *edit.pending_switch = Some(SwitchPick {
            path: menu.switch_path,
            value: serde_json::json!(selected),
        });
        false
    } else {
        *current = selected;
        true
    }
}

/// Shared "Send Selected Club to Launch Monitor" checkbox row.
pub fn send_club_row(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    identity: V3Identity,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    let row = paths(identity);
    let fw6_only = identity == V3Identity::Mlm2Pro;
    let (_, slot) = check_row(ui, |ui| {
        let mut checkbox = ui.checkbox(
            identity.send_club_selection_mut(draft),
            "Send Selected Club to Launch Monitor",
        );
        if fw6_only {
            checkbox = checkbox.on_hover_text(FW6_ONLY_HINT);
        }
        if checkbox.changed() {
            dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &[row.send_club],
        "",
    );
    if fw6_only {
        note(ui, FW6_ONLY_NOTE);
    }
    dirty
}

/// Shared collapsed "Advanced" block for air pressure, temperature (disabled
/// while Tournament Mode is on), and sleep/switch-off timers.
pub fn advanced_rows(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    identity: V3Identity,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    let tournament_on = cx.state.tournament.active();
    let row = paths(identity);
    let fw6_only = identity == V3Identity::Mlm2Pro;

    ui.add_space(6.0);
    let header = egui::CollapsingHeader::new("Advanced")
        .id_salt(format!("{}_advanced", identity.settings_prefix()))
        .default_open(false);
    let advanced = header.show(ui, |ui| {
        // Each row takes its own fresh reference: a reference kept across
        // the next row's `restore_in` would borrow the draft twice.
        let barometer = identity.air_mut(draft).0;
        let (_, slot) = setting_row(ui, "Air Pressure:", |ui| {
            let inner = ui.add_enabled_ui(!tournament_on, |ui| {
                let resp = ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(barometer)
                        .suffix(" hPa")
                        .update_while_editing(false),
                );
                if resp.changed() {
                    dirty = true;
                }
            });
            inner.response.on_disabled_hover_text(TOURNAMENT_AIR_HINT);
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &[row.barometer],
            " hPa",
        );
        let temperature = identity.air_mut(draft).1;
        let (_, slot) = setting_row(ui, "Temperature:", |ui| {
            let inner = ui.add_enabled_ui(!tournament_on, |ui| {
                let resp = ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(temperature)
                        .suffix(" °C")
                        .update_while_editing(false),
                );
                if resp.changed() {
                    dirty = true;
                }
            });
            inner.response.on_disabled_hover_text(TOURNAMENT_AIR_HINT);
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &[row.temperature],
            " °C",
        );
        let sleep_seconds = identity.sleep_seconds_mut(draft).0;
        let (_, slot) = setting_row(ui, "Sleep After:", |ui| {
            let resp = ui.add_sized(
                egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                egui::DragValue::new(sleep_seconds)
                    .range(0..=60_000)
                    .suffix(" s")
                    .update_while_editing(false),
            );
            if resp.changed() {
                dirty = true;
            }
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &[row.sleep],
            " s",
        );
        let turn_off_seconds = identity.sleep_seconds_mut(draft).1;
        let (_, slot) = setting_row(ui, "Switch Off After:", |ui| {
            let resp = ui.add_sized(
                egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                egui::DragValue::new(turn_off_seconds)
                    .range(0..=60_000)
                    .suffix(" s")
                    .update_while_editing(false),
            );
            if resp.changed() {
                dirty = true;
            }
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &[row.turn_off],
            " s",
        );
        note(ui, "Times are only sent when both are above zero.");
        if fw6_only {
            note(ui, FW6_ONLY_NOTE);
        }
        if tournament_on {
            note(ui, TOURNAMENT_AIR_HINT);
        }
    });
    if fw6_only {
        advanced.header_response.on_hover_text(FW6_ONLY_HINT);
    }
    dirty
}

/// Shared level sensor keep-alive checkbox row for the Alignment window.
pub fn level_sensor_option(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    ui.horizontal_wrapped(|ui| {
        if ui
            .checkbox(
                &mut draft.video.auto_resume_tilt_stream,
                "Keep Alignment Level Sensor Active",
            )
            .on_hover_text(
                "Automatically refreshes the launch monitor if the tilt/level readout \
                 pauses while you are aligning.",
            )
            .changed()
        {
            dirty = true;
        }
        restore(
            ui,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &["/Video/AutoResumeTiltStream"],
            "",
        );
    });
    dirty
}

/// Shared pre-session alignment gate row, which applies immediately. Returns
/// `true` if turning the gate off released a waiting session and the caller
/// should close its Alignment window.
pub fn alignment_gate_row(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    alignment: &mut AlignmentWindowState,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut close_window = false;
    note(
        ui,
        "Alignment setup and shot video replays (available in Wi-Fi or USB \
         mode; requires FFmpeg).",
    );

    let mut gate = cx.state.settings.video.alignment_gate_enabled;
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(&mut gate, "Require Alignment Before Session")
            .on_hover_text(
                "Same setting as \"Require alignment before session\" in the Alignment \
                 window. When checked, the Alignment window opens before your session \
                 so you can line up the launch monitor, and hitting stays paused until \
                 you click Start Session. When unchecked, alignment is skipped. Either \
                 way the launch monitor connects disarmed and is armed by your ARM or \
                 the simulator.",
            )
            .changed()
        {
            let before = cx.ctx.get_settings();
            if set_alignment_gate(cx.ctx, alignment, cx.state, gate) {
                close_window = true;
            }
            let after = cx.ctx.get_settings();
            record_undo(edit.undo, &before, &after);
        }
    });
    restore_with_action_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &["/Video/AlignmentGateEnabled"],
        "",
        || {
            if set_alignment_gate(cx.ctx, alignment, cx.state, true) {
                close_window = true;
            }
        },
    );
    ui.add_space(6.0);
    close_window
}
