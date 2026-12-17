//! The MLM2XPRO part of the Settings page.

use super::protocol::Tilt;
use super::settings::{BallType, Mlm2xProSettings, SessionType};
use super::state::{ConnectedUnit, Mlm2xProState};
use crate::launch_monitor::{
    LaunchMonitorKind, MonitorSettingsSection, MonitorUiContext, MonitorUiPanel, SectionPlacement,
};
use crate::settings::AppSettings;
use crate::ui::form::two_columns;
use crate::ui::theme;
use eframe::egui;

#[derive(Default)]
pub struct Mlm2xProPanel;

const SECTIONS: &[MonitorSettingsSection] = &[MonitorSettingsSection {
    title: "MLM2XPRO",
    placement: SectionPlacement::AfterLaunchMonitor,
}];

impl MonitorUiPanel for Mlm2xProPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2xPro
    }

    fn settings_sections(&self) -> &'static [MonitorSettingsSection] {
        SECTIONS
    }

    fn settings_section(
        &mut self,
        _index: usize,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
    ) -> bool {
        ui.weak("Experimental: not yet tested with an MLM2XPRO. Bluetooth only.");
        let state = cx.state.monitor_state.get::<Mlm2xProState>();
        if let Some(unit) = state.and_then(|s| s.unit.as_ref()) {
            connected_unit(ui, unit);
        }
        ui.add_space(6.0);
        let draft = &mut draft.monitors.mlm2xpro;
        let before = draft.clone();
        options(ui, draft);
        *draft != before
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

fn options(ui: &mut egui::Ui, draft: &mut Mlm2xProSettings) {
    two_columns(ui, |left, right| {
        left.horizontal(|ui| {
            ui.label("Ball:");
            egui::ComboBox::from_id_salt("mlm2xpro_ball")
                .selected_text(draft.ball_type.label())
                .show_ui(ui, |ui| {
                    for ball in BallType::ALL {
                        ui.selectable_value(&mut draft.ball_type, ball, ball.label());
                    }
                });
        });
        left.horizontal(|ui| {
            ui.label("Session Type:");
            egui::ComboBox::from_id_salt("mlm2xpro_session")
                .selected_text(draft.session_type.label())
                .show_ui(ui, |ui| {
                    for kind in SessionType::ALL {
                        ui.selectable_value(&mut draft.session_type, kind, kind.label());
                    }
                });
        });
        left.checkbox(
            &mut draft.send_club_selection,
            "Send Selected Club to Launch Monitor",
        );
        left.horizontal(|ui| {
            ui.label("Extra Device Name:");
            ui.add(theme::text_input(&mut draft.device_name_filter).desired_width(120.0))
                .on_hover_text(
                    "Also connect to a Bluetooth device whose name contains this. Leave empty \
                     unless your unit is not found.",
                );
        });
        number(right, "Air Pressure:", &mut draft.barometer, " hPa");
        number(right, "Temperature:", &mut draft.temperature, " °C");
        seconds(right, "Sleep After:", &mut draft.sleep_seconds);
        seconds(right, "Switch Off After:", &mut draft.turn_off_seconds);
        right.weak("Times are only sent when both are above zero.");
    });
}

fn number(ui: &mut egui::Ui, label: &str, value: &mut f64, unit: &str) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::DragValue::new(value).suffix(unit));
    });
}

fn seconds(ui: &mut egui::Ui, label: &str, value: &mut u32) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.add(egui::DragValue::new(value).range(0..=60_000).suffix(" s"));
    });
}
