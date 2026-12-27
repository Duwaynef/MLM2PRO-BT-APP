//! The one-line summary of a unit on the V3 engine (firmware, charge, tilt,
//! ball, last carry), shown on the Settings page by both MLM drivers: the
//! MLM2XPRO always, the MLM2PRO while it runs a unit on the V3 firmware.
//! The engine keeps what it knows in `UiState::monitor_state`
//! ([`Mlm2xProState`]).

use super::v3::protocol::Tilt;
use super::v3::state::{ConnectedUnit, Mlm2xProState};
use crate::launch_monitor::{ChargeState, MonitorUiContext};
use eframe::egui;

/// The line's text.
pub fn text(unit: &ConnectedUnit) -> String {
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
    match unit.charging {
        ChargeState::Charging => parts.push("charging".to_string()),
        ChargeState::Full => parts.push("fully charged".to_string()),
        ChargeState::NotCharging | ChargeState::Unknown => {}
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
    parts.join(", ")
}

/// Draw the line, in the theme's weak text, for `unit`.
pub fn line(ui: &mut egui::Ui, unit: &ConnectedUnit) {
    ui.weak(text(unit));
}

/// Draw the line when the V3 engine reports a connected unit; `true` when
/// it drew one.
pub fn show_if_connected(ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) -> bool {
    let Some(unit) = cx
        .state
        .monitor_state
        .get::<Mlm2xProState>()
        .and_then(|s| s.unit.as_ref())
    else {
        return false;
    };
    line(ui, unit);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unknown values are left out; known ones appear in a fixed order.
    #[test]
    fn the_line_lists_what_is_known_in_order() {
        let mut unit = ConnectedUnit {
            name: "MLM2-M2P".into(),
            ..ConnectedUnit::default()
        };
        assert_eq!(text(&unit), "Connected: MLM2-M2P");
        unit.firmware = "6.0.9".into();
        unit.charging = ChargeState::Charging;
        unit.tilt = Some(Tilt::TooFarBack);
        assert_eq!(
            text(&unit),
            "Connected: MLM2-M2P, firmware 6.0.9, charging, tilted too far back"
        );
    }
}
