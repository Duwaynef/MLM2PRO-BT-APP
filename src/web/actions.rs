//! The fixed, typed list of writes a paired tablet may make. Everything goes
//! through the same `BackendCommand`, `settings::write_path` and
//! `SharedContext::update_settings` path as the desktop, with the same
//! state-based refusals.

use crate::launch_monitor::{mlm2pro::ConnectionMode, ArmIntent, MonitorCommand};
// The alignment gate's release goes through the same context functions the
// desktop's `set_alignment_gate` calls.
use crate::launch_monitor::mlm2pro::{Mlm2ProContext as _, Mlm2ProView as _};
use crate::settings::{write_path, Simulator};
use crate::state::{BackendCommand, SharedContext, SimulatorPhase};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Action {
    SimulatorConnect,
    SimulatorCancel,
    SimulatorDisconnect,
    SimulatorChoose {
        index: usize,
    },
    MonitorConnect,
    MonitorDisconnect,
    MonitorArm,
    MonitorDisarm,
    /// The Home page's putting card: the same commands the desktop's buttons
    /// send.
    PuttingConnect,
    PuttingDisconnect,
    PuttingAutoClose,
    /// Start the already configured simulator program, as the desktop's
    /// "Start Simulator" does.
    StartSimulator,
    /// One random test shot; refused with the desktop's own words while
    /// Tournament Mode is on or a Pureplay simulator is connected.
    TestShot,
    /// The update card's "Check for updates": the same check the desktop's
    /// menu button sends.
    UpdateCheck,
    /// The update card's "Update and restart": installs the update the page
    /// saw. `version` is the tag the page showed; the backend refuses it when
    /// what is available moved on (K1), and the refusals below keep a live
    /// shot, download or putt out of the restart (K2).
    UpdateInstall {
        version: String,
    },
    /// One write by the table's id, validated by the table's row.
    SetSetting {
        id: String,
        value: ActionValue,
    },
    /// One typed remote operation — the card and layout edits the Remote
    /// tab makes, through the same validation the desktop editor uses.
    RemoteApply {
        op: crate::remote::RemoteOp,
    },
    /// Start a card: a tap card sends on the touch; a hold card stays down
    /// until the matching release.
    RemotePress {
        card: String,
        slot: crate::remote::DeviceSlot,
    },
    /// End a hold: lift, pointer cancel, tab hide or disconnect.
    RemoteRelease {
        card: String,
        slot: crate::remote::DeviceSlot,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActionValue {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub bool: Option<bool>,
    #[serde(default)]
    pub number: Option<f64>,
    /// Value-list rows: the whole list in order.
    #[serde(default)]
    pub list: Option<Vec<ListEntry>>,
}

/// One entry of a value-list write.
#[derive(Debug, Clone, Deserialize)]
pub struct ListEntry {
    pub id: String,
    #[serde(default)]
    pub big: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: u16,
    pub message: String,
}

impl Refusal {
    pub(crate) fn bad(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: 409,
            message: message.into(),
        }
    }
}

/// A remote engine refusal in the page's words: the state-based ones are
/// conflicts, everything else a bad write.
fn remote_refusal(refusal: &crate::remote::Refusal) -> Refusal {
    let status = match refusal.kind {
        crate::remote::RefusalKind::Bad => 400,
        _ => 409,
    };
    Refusal {
        status,
        message: refusal.reason.clone(),
    }
}

pub fn apply(ctx: &SharedContext, action: Action, secure: bool) -> Result<(), Refusal> {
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
                (
                    ui.simulator_link.phase,
                    ui.simulator_choices.get(index).cloned(),
                )
            });
            if target.0 != SimulatorPhase::Choosing {
                return Err(Refusal::conflict(
                    "The simulator search is not waiting for a pick.",
                ));
            }
            let Some(target) = target.1 else {
                return Err(Refusal::conflict(
                    "That simulator is no longer in the list.",
                ));
            };
            ctx.send(BackendCommand::ChooseSimulator(target));
            Ok(())
        }
        Action::MonitorConnect => {
            // The desktop opens its Wi-Fi setup first in this case. The tablet
            // page deliberately has no Wi-Fi fields, so it refuses instead of
            // starting a connection that cannot work.
            let blocked = ctx.read_ui(wifi_connect_blocked);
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
        Action::PuttingConnect => {
            // The master switch (Enable Webcam Putting) is changed in the
            // settings, never here: with it off nothing starts.
            if !crate::ui::putting_master_on(ctx) {
                return Err(Refusal::conflict(crate::ui::PUTTING_OFF_HINT));
            }
            ctx.send(BackendCommand::PuttingEnable);
            Ok(())
        }
        Action::PuttingDisconnect => {
            ctx.send(BackendCommand::PuttingDisable);
            Ok(())
        }
        Action::PuttingAutoClose => {
            if !crate::ui::putting_master_on(ctx) {
                return Err(Refusal::conflict(crate::ui::PUTTING_OFF_HINT));
            }
            ctx.send(BackendCommand::PuttingToggleAutoClose);
            Ok(())
        }
        Action::StartSimulator => {
            ctx.send(BackendCommand::StartGsPro);
            Ok(())
        }
        Action::TestShot => {
            // The same refusals the desktop's greyed-out button carries, with
            // the same words; the backend refuses them too.
            let (tournament, pureplay) =
                ctx.read_ui(|ui| (ui.tournament.active(), ui.pureplay_simulator_active()));
            if tournament {
                return Err(Refusal::conflict(crate::ui::home::TOURNAMENT_OFF_HINT));
            }
            if pureplay {
                return Err(Refusal::conflict(crate::ui::home::PUREPLAY_OFF_HINT));
            }
            ctx.send(BackendCommand::SendTestShot);
            Ok(())
        }
        Action::UpdateCheck => {
            if !secure {
                return Err(Refusal {
                    status: 403,
                    message: "Open this page over HTTPS to update.".to_string(),
                });
            }
            ctx.send(BackendCommand::CheckForUpdates);
            Ok(())
        }
        Action::UpdateInstall { version } => {
            if !secure {
                return Err(Refusal {
                    status: 403,
                    message: "Open this page over HTTPS to update.".to_string(),
                });
            }
            // The refusals with reasons (K2). The version check and the
            // one-at-a-time check run again in the backend; these answer the
            // page with the reason while it can still show it.
            let (busy, offered) = ctx.read_ui(|ui| {
                (
                    ui.update_install_state.is_busy(),
                    ui.available_update
                        .as_ref()
                        .map(|update| (update.tag_name.clone(), update.can_self_update())),
                )
            });
            if busy {
                return Err(Refusal::conflict(
                    "An update is already running on the computer.",
                ));
            }
            let Some((tag, can_install)) = offered else {
                return Err(Refusal::conflict(
                    "No update is available right now. Check for updates again.",
                ));
            };
            if !crate::updates::same_version(&tag, &version) {
                return Err(Refusal::conflict(
                    "The update available changed since the page loaded. Check for updates again.",
                ));
            }
            if !can_install {
                // K6: an installation that cannot replace itself (an old
                // preview, or a release without the archive for this computer)
                // is downloaded on the computer, never restarted from a phone.
                return Err(Refusal::conflict(
                    "This installation cannot replace itself; download the new version on the computer.",
                ));
            }
            if ctx.shot_downloads_running() {
                return Err(Refusal::conflict(
                    "A shot video is still downloading; wait for it to finish.",
                ));
            }
            if ctx.putt_in_progress() {
                return Err(Refusal::conflict(
                    "A putt is being tracked; wait for it to finish.",
                ));
            }
            ctx.send(BackendCommand::PhoneInstallUpdate { version });
            Ok(())
        }
        Action::SetSetting { id, value } => {
            let spec = crate::web::specs::specs()
                .iter()
                .find(|spec| spec.id == id)
                .ok_or_else(|| Refusal::bad("That setting is not on this page."))?;
            // The HTTPS-only rows are decided by the real connection, not by
            // a header or the page: over plain HTTP the write is refused
            // with the reason the row itself shows (ITEM I).
            if spec.secure && !secure {
                return Err(Refusal {
                    status: 403,
                    message: "Open this page over HTTPS to change this.".to_string(),
                });
            }
            let (active, pureplay) =
                ctx.read_ui(|ui| (ui.active_monitor, ui.pureplay_simulator_active()));
            let settings = ctx.get_settings();
            crate::web::specs::check(spec, &settings, active, pureplay)?;
            let value = crate::web::specs::validate(spec, &value)?;
            if spec.id == "simulator" {
                // The simulator row carries the desktop's side effects (the
                // choice's remembered path and port, or its defaults the
                // first time), so it goes through `apply_simulator` exactly
                // like the desktop's own menu. The remembered paths never
                // go out over the page.
                let name = value.as_str().unwrap_or("");
                let simulator = Simulator::ALL
                    .into_iter()
                    .find(|candidate| candidate.name() == name)
                    .ok_or_else(|| Refusal::bad("That simulator is not available here."))?;
                write_with(ctx, |settings| settings.apply_simulator(simulator));
            } else {
                // Rows with a side effect on the desktop go through the same
                // function the desktop's own control calls.
                match spec.id {
                    "nativeColorPreset" => {
                        // The picker's own function: it sets the detection
                        // values that go with the ball, not only the name.
                        let name = value.as_str().unwrap_or("").to_string();
                        write_with(ctx, |settings| {
                            settings.putting.native_putting.choose_ball(&name);
                        });
                    }
                    "alignmentGate" => {
                        // The context-level part of the desktop's
                        // `set_alignment_gate`: turning the gate off releases
                        // a session that waits for its alignment. The desktop
                        // window reacts on its own side.
                        if value.as_bool() == Some(false)
                            && ctx.read_ui(|ui| ui.awaiting_alignment())
                        {
                            ctx.take_awaiting_alignment();
                            ctx.set_lm_status(crate::launch_monitor::mlm2pro::LM_STATUS_CONNECTED);
                        }
                        write_path_value(ctx, spec.path, value)?;
                    }
                    id if id.starts_with("lastShotPlace") => {
                        // The layout's own rule — no area twice — as a refusal
                        // with the reason instead of a silent fallback.
                        let slot: usize = id["lastShotPlace".len()..].parse().unwrap_or(0);
                        let settings = ctx.get_settings();
                        let clash = settings
                            .video
                            .last_shot_layout
                            .places
                            .iter()
                            .enumerate()
                            .any(|(i, place)| {
                                i != slot
                                    && serde_json::to_value(place).ok().as_ref() == Some(&value)
                            });
                        if clash {
                            return Err(Refusal::conflict("That area already takes another slot."));
                        }
                        drop(settings);
                        write_path_value(ctx, spec.path, value)?;
                    }
                    _ => {
                        write_path_value(ctx, spec.path, value)?;
                    }
                }
            }
            Ok(())
        }
        Action::RemoteApply { op } => {
            {
                let settings = ctx.get_settings();
                crate::remote::ops::validate(&op, &settings.remote)
                    .map_err(|e| remote_refusal(&e))?;
            }
            ctx.update_settings(|s| {
                // Validated above; the apply cannot fail on a value that
                // already passed the same check under the same settings.
                let _ = crate::remote::ops::apply(&op, &mut s.remote);
            });
            Ok(())
        }
        Action::RemotePress { card, slot } => {
            let ctrl = ctx.remote().ok_or_else(|| {
                Refusal::conflict("The remote engine is not running on this computer.")
            })?;
            let card = remote_card(ctx, slot, &card)?;
            let held = !matches!(card.hold, crate::remote::HoldMode::Off);
            let result = if held {
                ctrl.press(&card)
            } else {
                ctrl.tap(&card)
            };
            result.map_err(|e| remote_refusal(&e))
        }
        Action::RemoteRelease { card, slot } => {
            let ctrl = ctx.remote().ok_or_else(|| {
                Refusal::conflict("The remote engine is not running on this computer.")
            })?;
            // Release by the action id alone: the release must go through
            // even when the card no longer resolves in the active layout
            // (the layout changed or the simulator went away while the card
            // was held), so it never refuses on a card it cannot find — a
            // refused release would strand a key. The slot named the layout
            // the press resolved; the engine holds the pressed combo.
            let _ = slot;
            ctrl.release_action(&card).map_err(|e| remote_refusal(&e))
        }
    }
}

/// The card the page's press means: the active layout for this device's
/// slot, resolved against the connected simulator's definition.
pub(super) fn remote_card(
    ctx: &SharedContext,
    slot: crate::remote::DeviceSlot,
    action: &str,
) -> Result<crate::remote::ResolvedCard, Refusal> {
    let settings = ctx.get_settings();
    let found = ctx.read_ui(|ui| ui.simulator.as_ref().map(|t| t.simulator));
    if found
        .map(crate::remote::defs::SimDef::for_found)
        .unwrap_or_else(crate::remote::defs::generic)
        .is_generic()
    {
        return Err(Refusal::conflict(
            "No simulator with a remote is connected, so there is nothing to press.",
        ));
    }
    let layout = crate::remote::resolve_active_layout(&settings.remote, found, slot);
    drop(settings);
    layout
        .cards
        .into_iter()
        .find(|c| c.action == action)
        .ok_or_else(|| Refusal::bad("That card is not in the active layout."))
}

fn write_with(ctx: &SharedContext, change: impl FnOnce(&mut crate::settings::AppSettings)) {
    ctx.update_settings(change);
}

/// The live value took the write: equal, or equal as a number (an f32 field
/// stores 1.0 where the write sent 1, and vice versa).
fn same_value(live: &Value, expected: &Value) -> bool {
    if live == expected {
        return true;
    }
    match (live.as_f64(), expected.as_f64()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Whether the phone page must refuse `MonitorConnect` because the active
/// MLM unit is set to Wi-Fi and no network has been configured yet.
fn wifi_connect_blocked(ui: &crate::state::UiState) -> bool {
    use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as XproMode;
    use crate::launch_monitor::LaunchMonitorKind;
    match ui.active_monitor {
        LaunchMonitorKind::Mlm2Pro => {
            let mlm = &ui.settings.monitors.mlm2pro;
            mlm.connection_mode == ConnectionMode::NativeWifi && !mlm.native_wifi.is_configured()
        }
        LaunchMonitorKind::Mlm2xPro => {
            let xpro = &ui.settings.monitors.mlm2xpro;
            xpro.connection_mode == XproMode::Wifi
                && !crate::launch_monitor::mlm::wifi_credentials::load(&ui.settings).is_set()
        }
        _ => false,
    }
}

fn write_path_value(ctx: &SharedContext, path: &'static str, value: Value) -> Result<(), Refusal> {
    // Recompute under the settings lock, as the desktop switches do: a driver
    // write that lands in between stays.
    ctx.update_settings(|settings| {
        if let Some(updated) = write_path(settings, path, &value) {
            *settings = updated;
        }
    });
    // `write_path` can refuse a value; read the live setting back so a refusal
    // is reported instead of looking like a silent success. The comparison is
    // by number: an f32 field stores 1.0 where the write sent 1.
    let expected = value.clone();
    let took = ctx.read_ui(|ui| {
        crate::settings::settings_document(&ui.settings)
            .pointer(path)
            .is_some_and(|live| same_value(live, &expected))
    });
    if took {
        Ok(())
    } else {
        Err(Refusal::bad("That setting could not be saved."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as XproMode;
    use crate::launch_monitor::LaunchMonitorKind;
    use crate::state::UiState;

    #[test]
    fn wifi_connect_blocked_covers_mlm2pro_and_mlm2xpro_wifi_modes() {
        let mut settings = crate::settings::AppSettings::default();
        settings.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
        settings.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        assert!(wifi_connect_blocked(&UiState::new(settings.clone())));

        settings.monitors.active_monitor = LaunchMonitorKind::Mlm2xPro;
        settings.monitors.mlm2xpro.connection_mode = XproMode::Wifi;
        assert!(wifi_connect_blocked(&UiState::new(settings.clone())));

        settings.monitors.mlm2xpro.connection_mode = XproMode::Bluetooth;
        assert!(!wifi_connect_blocked(&UiState::new(settings.clone())));

        settings.monitors.mlm2xpro.connection_mode = XproMode::Wifi;
        crate::launch_monitor::mlm::wifi_credentials::store(&mut settings, "HomeNet", "pw".into());
        assert!(!wifi_connect_blocked(&UiState::new(settings)));
    }
}
