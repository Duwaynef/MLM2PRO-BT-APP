//! The MLM2XPRO part of the Settings page.

use super::protocol::Tilt;
use super::settings::{BallType, SessionType};
use super::state::{ConnectedUnit, Mlm2xProState};
use crate::launch_monitor::{
    LaunchMonitorKind, MonitorSettingsSection, MonitorUiContext, MonitorUiPanel, SectionPlacement,
    SectionState,
};
use crate::settings::AppSettings;
use crate::ui::form::{
    self, check_row, combo, note, restore_in, setting_row, two_columns, valid_any, TextSection,
};
use eframe::egui;

#[derive(Default)]
pub struct Mlm2xProPanel;

const SECTIONS: &[MonitorSettingsSection] = &[MonitorSettingsSection {
    title: "MLM2XPRO",
    placement: SectionPlacement::AfterLaunchMonitor,
    restore: &[
        "/Monitors/Mlm2xPro/BallType",
        "/Monitors/Mlm2xPro/SessionType",
        "/Monitors/Mlm2xPro/SendClubSelection",
        "/Monitors/Mlm2xPro/DeviceNameFilter",
        "/Monitors/Mlm2xPro/Barometer",
        "/Monitors/Mlm2xPro/Temperature",
        "/Monitors/Mlm2xPro/SleepSeconds",
        "/Monitors/Mlm2xPro/TurnOffSeconds",
    ],
}];

impl MonitorUiPanel for Mlm2xProPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2xPro
    }

    fn settings_sections(&self) -> &'static [MonitorSettingsSection] {
        SECTIONS
    }

    fn connection_restore(&self) -> &'static [&'static str] {
        &["/Monitors/Mlm2xPro/SendClubSelection"]
    }

    /// The reconnect wait time sits next to the monitor choice, where the
    /// other monitors show their connection mode.
    fn connection_mode(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        let mut dirty = false;
        let (_, slot) = setting_row(ui, "Reconnect Wait Time:", |ui| {
            form::u64_drag(
                ui,
                &mut draft.launch_monitor.reconnect_interval,
                1..=3600,
                " s",
                &mut dirty,
            );
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &["/LaunchMonitor/ReconnectInterval"],
            " s",
        );
        dirty
    }

    fn connection_mode_shows_reconnect(&self) -> bool {
        true
    }

    fn settings_section(
        &mut self,
        _index: usize,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        ui.weak("Experimental: not yet tested with an MLM2XPRO. Bluetooth only.");
        let state = cx.state.monitor_state.get::<Mlm2xProState>();
        if let Some(unit) = state.and_then(|s| s.unit.as_ref()) {
            connected_unit(ui, unit);
        }
        ui.add_space(6.0);
        let before = draft.monitors.mlm2xpro.clone();
        options(ui, cx, draft, edit);
        draft.monitors.mlm2xpro != before
    }
}

fn connected_unit(ui: &mut egui::Ui, unit: &ConnectedUnit) {
    let mut parts = vec![format!("Connected: {}", unit.name)];
    for (label, value) in [
        ("", &unit.product),
        ("firmware ", &unit.firmware),
        ("API ", &unit.api_version),
    ] {
        if !value.is_empty() {
            parts.push(format!("{label}{value}"));
        }
    }
    if unit.charging {
        parts.push("charging".to_string());
    }
    match unit.tilt {
        Some(Tilt::Level) => parts.push("level".to_string()),
        Some(Tilt::TooFarForward) => parts.push("tilted too far forward".to_string()),
        Some(Tilt::TooFarBack) => parts.push("tilted too far back".to_string()),
        None => {}
    }
    if let Some(ball) = &unit.ball {
        parts.push(if ball.locked_on_ball {
            "ball found".to_string()
        } else {
            format!("{} balls in view", ball.active_balls)
        });
    }
    if let Some(carry) = unit.last_carry_yards {
        parts.push(format!("last carry {carry} yd"));
    }
    ui.weak(parts.join(", "));
}

fn options(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) {
    let mut saved = false;
    let mut payload = (draft, edit);
    two_columns(
        ui,
        &mut payload,
        |left, p| {
            let (draft, edit) = p;
            let ball_label = draft.monitors.mlm2xpro.ball_type.label().to_string();
            let (_, slot) = setting_row(left, "Ball:", |ui| {
                combo(ui, "mlm2xpro_ball", &ball_label, form::MENU_WIDTH, |ui| {
                    for ball in BallType::ALL {
                        ui.selectable_value(
                            &mut draft.monitors.mlm2xpro.ball_type,
                            ball,
                            ball.label(),
                        );
                    }
                });
            });
            restore_in(
                left,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/BallType"],
                "",
            );
            let session_label = draft.monitors.mlm2xpro.session_type.label().to_string();
            let (_, slot) = setting_row(left, "Session Type:", |ui| {
                combo(ui, "mlm2xpro_session", &session_label, form::MENU_WIDTH, |ui| {
                    for kind in SessionType::ALL {
                        ui.selectable_value(
                            &mut draft.monitors.mlm2xpro.session_type,
                            kind,
                            kind.label(),
                        );
                    }
                });
            });
            restore_in(
                left,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/SessionType"],
                "",
            );
            let (_, slot) = check_row(left, |ui| {
                ui.checkbox(
                    &mut draft.monitors.mlm2xpro.send_club_selection,
                    "Send Selected Club to Launch Monitor",
                );
            });
            restore_in(
                left,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/SendClubSelection"],
                "",
            );
            // A typed field with its own Save, like the rest of the page.
            let device_name = draft.monitors.mlm2xpro.device_name_filter.clone();
            edit.edits.field(
                left,
                "xpro_device_name",
                "Extra Device Name",
                TextSection::Monitor(0),
                &device_name,
                None,
                "/Monitors/Mlm2xPro/DeviceNameFilter",
                valid_any,
                false,
                false,
                true,
                None,
                Some(
                    "Also connect to a Bluetooth device whose name contains this. Leave empty \
                     unless your unit is not found.",
                ),
                draft,
                &mut saved,
            );
        },
        |right, p| {
            let (draft, edit) = p;
            // The numbers: a typed number commits on Enter or leaving the box.
            let (_, slot) = setting_row(right, "Air Pressure:", |ui| {
                ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(&mut draft.monitors.mlm2xpro.barometer)
                        .suffix(" hPa")
                        .update_while_editing(false),
                );
            });
            restore_in(
                right,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/Barometer"],
                " hPa",
            );
            let (_, slot) = setting_row(right, "Temperature:", |ui| {
                ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(&mut draft.monitors.mlm2xpro.temperature)
                        .suffix(" °C")
                        .update_while_editing(false),
                );
            });
            restore_in(
                right,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/Temperature"],
                " °C",
            );
            let (_, slot) = setting_row(right, "Sleep After:", |ui| {
                ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(&mut draft.monitors.mlm2xpro.sleep_seconds)
                        .range(0..=60_000)
                        .suffix(" s")
                        .update_while_editing(false),
                );
            });
            restore_in(
                right,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/SleepSeconds"],
                " s",
            );
            let (_, slot) = setting_row(right, "Switch Off After:", |ui| {
                ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(&mut draft.monitors.mlm2xpro.turn_off_seconds)
                        .range(0..=60_000)
                        .suffix(" s")
                        .update_while_editing(false),
                );
            });
            restore_in(
                right,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/TurnOffSeconds"],
                " s",
            );
            note(right, "Times are only sent when both are above zero.");
        },
    );
    let (_draft, _edit) = payload;
}
