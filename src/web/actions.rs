//! The fixed, typed list of writes a paired tablet may make. Everything goes
//! through the same `BackendCommand`, `settings::write_path` and
//! `SharedContext::update_settings` path as the desktop, with the same
//! state-based refusals.

use crate::launch_monitor::{mlm2pro::ConnectionMode, ArmIntent, MonitorCommand};
use crate::settings::{write_path, Simulator};
use crate::state::{BackendCommand, SharedContext, SimulatorPhase};
use crate::web::dto::WebName;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Action {
    SimulatorConnect,
    SimulatorCancel,
    SimulatorDisconnect,
    SimulatorChoose { index: usize },
    MonitorConnect,
    MonitorDisconnect,
    MonitorArm,
    MonitorDisarm,
    SetSimulator { value: String },
    SetAutoConnect { value: bool },
    SetTournamentMode { value: bool },
    SetMonitorField { key: String, value: ActionValue },
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActionValue {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub bool: Option<bool>,
    #[serde(default)]
    pub number: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub message: &'static str,
}

impl Refusal {
    fn bad(message: &'static str) -> Self {
        Self { status: 400, message }
    }

    fn conflict(message: &'static str) -> Self {
        Self { status: 409, message }
    }
}

pub fn apply(ctx: &SharedContext, action: Action) -> Result<(), Refusal> {
    match action {
        Action::SimulatorConnect => {
            let phase = ctx.read_ui(|ui| ui.simulator_link.phase);
            if phase != SimulatorPhase::Idle {
                return Err(Refusal::conflict(
                    "The simulator link is already looking or connected.",
                ));
            }
            ctx.send(BackendCommand::ConnectGsPro);
            Ok(())
        }
        Action::SimulatorCancel => {
            let phase = ctx.read_ui(|ui| ui.simulator_link.phase);
            if !matches!(
                phase,
                SimulatorPhase::Looking | SimulatorPhase::Connecting | SimulatorPhase::Choosing
            ) {
                return Err(Refusal::conflict("There is no simulator search to cancel."));
            }
            ctx.send(BackendCommand::CancelSimulatorChoice);
            Ok(())
        }
        Action::SimulatorDisconnect => {
            let phase = ctx.read_ui(|ui| ui.simulator_link.phase);
            if phase != SimulatorPhase::Connected {
                return Err(Refusal::conflict("The simulator is not connected."));
            }
            ctx.send(BackendCommand::DisconnectGsPro);
            Ok(())
        }
        Action::SimulatorChoose { index } => {
            let target = ctx.read_ui(|ui| {
                (ui.simulator_link.phase, ui.simulator_choices.get(index).cloned())
            });
            if target.0 != SimulatorPhase::Choosing {
                return Err(Refusal::conflict("The simulator search is not waiting for a pick."));
            }
            let Some(target) = target.1 else {
                return Err(Refusal::conflict("That simulator is no longer in the list."));
            };
            ctx.send(BackendCommand::ChooseSimulator(target));
            Ok(())
        }
        Action::MonitorConnect => {
            // The desktop opens its Wi-Fi setup first in this case. The tablet
            // page deliberately has no Wi-Fi fields, so it refuses instead of
            // starting a connection that cannot work.
            let blocked = ctx.read_ui(|ui| {
                let mlm = &ui.settings.monitors.mlm2pro;
                ui.active_monitor == crate::launch_monitor::LaunchMonitorKind::Mlm2Pro
                    && mlm.connection_mode == ConnectionMode::NativeWifi
                    && !mlm.native_wifi.is_configured()
            });
            if blocked {
                return Err(Refusal::conflict(
                    "Set up the launch monitor in the desktop app first.",
                ));
            }
            ctx.send(MonitorCommand::Connect);
            Ok(())
        }
        Action::MonitorDisconnect => {
            ctx.send(MonitorCommand::Disconnect);
            Ok(())
        }
        Action::MonitorArm => {
            ctx.send(MonitorCommand::Arm(ArmIntent::User));
            Ok(())
        }
        Action::MonitorDisarm => {
            ctx.send(MonitorCommand::Disarm);
            Ok(())
        }
        Action::SetSimulator { value } => {
            let simulator = Simulator::ALL
                .into_iter()
                .find(|candidate| candidate.name().eq_ignore_ascii_case(value.trim()));
            let Some(simulator) = simulator else {
                return Err(Refusal::bad("That simulator is not available here."));
            };
            if simulator == Simulator::Custom {
                return Err(Refusal::bad(
                    "A custom simulator address is set in the desktop app.",
                ));
            }
            write_with(ctx, |settings| settings.apply_simulator(simulator));
            Ok(())
        }
        Action::SetAutoConnect { value } => {
            write_path_value(ctx, "/OpenConnect/AutoConnect", json!(value))?;
            Ok(())
        }
        Action::SetTournamentMode { value } => {
            write_path_value(ctx, "/OpenConnect/TournamentMode", json!(value))?;
            Ok(())
        }
        Action::SetMonitorField { key, value } => {
            let key = key.trim();
            let active = ctx.read_ui(|ui| ui.active_monitor);
            match (active, key) {
                (crate::launch_monitor::LaunchMonitorKind::Mlm2Pro, "mlm2pro_auto_wake") => {
                    write_path_value(
                        ctx,
                        "/Monitors/Mlm2Pro/AutoWake",
                        json!(bool_value(&value, "That switch is not a yes or no.")?),
                    )?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Mlm2Pro, "mlm2pro_ball") => {
                    let text = text_value(&value)?;
                    if !crate::launch_monitor::mlm2pro::settings::BallType::ALL
                        .iter()
                        .any(|ball| ball.name_for_web() == text)
                    {
                        return Err(Refusal::bad("That ball is not on this list."));
                    }
                    write_path_value(ctx, "/Monitors/Mlm2Pro/BallType", json!(text))?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Mlm2Pro, "mlm2pro_tracking") => {
                    let text = text_value(&value)?;
                    let mode = match text.as_str() {
                        "Indoor" => 0,
                        "Outdoor" => 1,
                        _ => return Err(Refusal::bad("That tracking mode is not on this list.")),
                    };
                    let native = ctx.read_ui(|ui| {
                        ui.settings.monitors.mlm2pro.connection_mode == ConnectionMode::NativeWifi
                    });
                    if !native {
                        return Err(Refusal::conflict(
                            "Tracking Mode is only offered for Native Wi-Fi.",
                        ));
                    }
                    write_path_value(ctx, "/Monitors/Mlm2Pro/AlgoMode", json!(mode))?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Mlm2xPro, "mlm2xpro_ball") => {
                    let text = text_value(&value)?;
                    if !crate::launch_monitor::mlm2xpro::settings::BallType::MENU_ORDER
                        .iter()
                        .any(|ball| ball.name_for_web() == text)
                    {
                        return Err(Refusal::bad("That ball is not on this list."));
                    }
                    write_path_value(ctx, "/Monitors/Mlm2xPro/BallType", json!(text))?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Mlm2xPro, "mlm2xpro_send_club") => {
                    write_path_value(
                        ctx,
                        "/Monitors/Mlm2xPro/SendClubSelection",
                        json!(bool_value(&value, "That switch is not a yes or no.")?),
                    )?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Mlm2xPro, "mlm2xpro_barometer")
                | (crate::launch_monitor::LaunchMonitorKind::Mlm2xPro, "mlm2xpro_temperature") => {
                    let number = number_value(&value)?;
                    let path = if key == "mlm2xpro_barometer" {
                        "/Monitors/Mlm2xPro/Barometer"
                    } else {
                        "/Monitors/Mlm2xPro/Temperature"
                    };
                    write_path_value(ctx, path, json!(number))?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Sgo, "sgo_model") => {
                    let text = text_value(&value)?;
                    if !crate::launch_monitor::sgo::settings::ModelSelection::ALL
                        .iter()
                        .any(|model| model.name_for_web() == text)
                    {
                        return Err(Refusal::bad("That model is not on this list."));
                    }
                    write_path_value(ctx, "/Monitors/SquareGolf/Model", json!(text))?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Sgo, "sgo_spin") => {
                    let text = text_value(&value)?;
                    if !crate::launch_monitor::sgo::settings::SpinSource::ALL
                        .iter()
                        .any(|spin| spin.name_for_web() == text)
                    {
                        return Err(Refusal::bad("That spin source is not on this list."));
                    }
                    write_path_value(ctx, "/Monitors/SquareGolf/SpinSource", json!(text))?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Sgo, "sgo_send_club") => {
                    write_path_value(
                        ctx,
                        "/Monitors/SquareGolf/SendClubSelection",
                        json!(bool_value(&value, "That switch is not a yes or no.")?),
                    )?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Sgo, "sgo_discard_without_spin") => {
                    write_path_value(
                        ctx,
                        "/Monitors/SquareGolf/DiscardShotsWithoutSpin",
                        json!(bool_value(&value, "That switch is not a yes or no.")?),
                    )?;
                }
                (crate::launch_monitor::LaunchMonitorKind::Mlm2Pro, "rapsodo_model")
                | (crate::launch_monitor::LaunchMonitorKind::Mlm2xPro, "rapsodo_model") => {
                    let text = text_value(&value)?;
                    if !crate::settings::RapsodoModel::ALL
                        .iter()
                        .any(|model| model.name_for_web() == text)
                    {
                        return Err(Refusal::bad("That model is not on this list."));
                    }
                    write_path_value(ctx, "/Monitors/RapsodoModel", json!(text))?;
                }
                _ => return Err(Refusal::bad("That setting is not offered here.")),
            }
            Ok(())
        }
    }
}

fn write_with(ctx: &SharedContext, change: impl FnOnce(&mut crate::settings::AppSettings)) {
    ctx.update_settings(change);
}

fn write_path_value(
    ctx: &SharedContext,
    path: &'static str,
    value: Value,
) -> Result<(), Refusal> {
    // Recompute under the settings lock, as the desktop switches do: a driver
    // write that lands in between stays.
    ctx.update_settings(|settings| {
        if let Some(updated) = write_path(settings, path, &value) {
            *settings = updated;
        }
    });
    // `write_path` can refuse a value; read the live setting back so a refusal
    // is reported instead of looking like a silent success.
    let expected = value.clone();
    let took = ctx.read_ui(|ui| {
        crate::settings::settings_document(&ui.settings)
            .pointer(path)
            .is_some_and(|live| *live == expected)
    });
    if took {
        Ok(())
    } else {
        Err(Refusal::bad("That setting could not be saved."))
    }
}

fn text_value(value: &ActionValue) -> Result<String, Refusal> {
    match &value.text {
        Some(text) if text.len() <= 80 => Ok(text.trim().to_string()),
        _ => Err(Refusal::bad("That value is not text this page accepts.")),
    }
}

fn bool_value(value: &ActionValue, message: &'static str) -> Result<bool, Refusal> {
    value.bool.ok_or_else(|| Refusal::bad(message))
}

fn number_value(value: &ActionValue) -> Result<f64, Refusal> {
    match value.number {
        Some(number) if number.is_finite() => Ok(number),
        _ => Err(Refusal::bad("That number is not usable.")),
    }
}