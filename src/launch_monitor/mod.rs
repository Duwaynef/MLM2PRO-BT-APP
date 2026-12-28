//! Device abstraction layer: everything the generic app needs to drive a golf
//! launch monitor without knowing which product it is.
//!
//! A driver implements [`LaunchMonitor`], describes itself with a
//! [`MonitorDescriptor`] and is registered in [`MonitorRegistry`]. Shots leave a
//! driver as [`MonitorEvent::Shot`], already in OpenConnect form.

mod ball_wait;
mod capabilities;
mod device_state;
mod events;
pub mod mlm;
pub use mlm::{mlm2pro, mlm2xpro};
#[cfg(test)]
pub(crate) mod mock_monitor;
mod registry;
pub mod sgo;
mod ui_panel;

pub use ball_wait::{
    ready_for_simulator, shot_fields, simulator_fields, BallState, BallWait, ReadyHold,
    StatusFields,
};
pub use capabilities::{MonitorCapabilities, TransportKind};
pub use device_state::MonitorStateSlot;
pub use events::{ArmIntent, MonitorCommand, MonitorEvent, MonitorExtension, WifiJoinInput};
pub use registry::{LaunchMonitorKind, MonitorDescriptor, MonitorRegistry};
pub use ui_panel::{
    unit_is_up, ConnectionSlot, EmbeddedNav, EmbeddedPage, MonitorAction, MonitorSettingsSection,
    MonitorUiContext, MonitorUiPanel, SectionPlacement, SectionState, SwitchPick,
};

use crate::state::SharedContext;
use crate::video::{LiveVideoSource, ShotClipSource};
use futures::future::BoxFuture;
use std::any::Any;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

/// Whether the active monitor, as `settings` configure it, reports a ball
/// state (`MonitorCapabilities::ball_status`): the floating ball pill's rows
/// show only for those.
pub fn reports_ball_status(settings: &crate::settings::AppSettings) -> bool {
    MonitorRegistry::with_defaults()
        .descriptor(settings.monitors.active_monitor)
        .is_some_and(|d| (d.capabilities)(settings).ball_status)
}

/// Device I/O started by a [`LaunchMonitor`] method. It owns everything it
/// needs, so it can be spawned, delayed or bounded by a timeout. Nothing is sent
/// to the device until it is polled.
pub type MonitorFuture = BoxFuture<'static, ()>;

pub type MonitorHandle = Arc<dyn LaunchMonitor>;

/// What the host application hands a driver at construction time.
pub struct MonitorServices {
    pub ctx: SharedContext,
    pub event_tx: UnboundedSender<MonitorEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorLinkState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
}

/// Whether the unit is charging, as far as its driver knows. `Unknown` is
/// its own state and the default: a driver that cannot tell must never claim
/// "not charging". Cleared back to `Unknown` together with the battery level
/// when the unit disconnects or the monitor changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChargeState {
    #[default]
    Unknown,
    NotCharging,
    Charging,
    Full,
}

impl ChargeState {
    /// Lower-case label for logs and driver panels.
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::NotCharging => "not charging",
            Self::Charging => "charging",
            Self::Full => "fully charged",
        }
    }

    /// Hover text for the battery badge. `None` while the state is unknown:
    /// the badge then shows the percentage only and makes no claim.
    pub fn hover(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::NotCharging => Some("Not charging"),
            Self::Charging => Some("Charging"),
            Self::Full => Some("Fully charged"),
        }
    }
}

/// Status snapshot for the generic UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MonitorStatus {
    pub link: MonitorLinkState,
    pub armed: bool,
    /// User-facing status line.
    pub text: String,
    /// Display strings; empty when unknown.
    pub battery: String,
    /// Charging state that came with the battery level.
    pub charging: ChargeState,
    pub rssi: String,
    pub firmware: String,
    /// The session is usable: signed in, handshake and setup done. A bare
    /// link is not ready; the driver that knows its own handshake sets this
    /// (`sequence` confirms a connect on it, never on the status text).
    pub ready: bool,
    /// `armed` is what the app asked for, and the unit has not confirmed it
    /// yet (the 3rd-party BLE path waits for the unit's own ARM/DISARM event).
    pub arm_unconfirmed: bool,
}

/// `ready` for a driver whose only sign of a finished setup is its status
/// line: connected, and not in a sign-in, set-up or resubscribe phase.
pub fn text_session_ready(link: MonitorLinkState, text: &str) -> bool {
    link == MonitorLinkState::Connected
        && text != "CONNECTED"
        && !text.contains("SIGNING IN")
        && !text.contains("SETTING UP")
        && !text.contains("NOT READY")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MonitorError {
    /// The monitor, in its current mode, cannot do this.
    Unsupported(&'static str),
}

impl std::fmt::Display for MonitorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(what) => write!(f, "launch monitor does not support {what}"),
        }
    }
}

impl std::error::Error for MonitorError {}

/// One launch monitor driver.
///
/// Methods returning a [`MonitorFuture`] apply their local bookkeeping (e.g.
/// "the user disarmed") before returning; only the device I/O is deferred.
///
/// The backend polls every future once before it handles the next command, so
/// I/O that only queues a message keeps its order.
pub trait LaunchMonitor: Send + Sync + 'static {
    fn kind(&self) -> LaunchMonitorKind;

    /// What the monitor can do in its current mode.
    fn capabilities(&self) -> &'static MonitorCapabilities;

    /// Must be cheap and never wait for device I/O.
    fn status(&self) -> MonitorStatus;

    /// Start auto-connect, reconnect and watchdog tasks.
    fn start_background_tasks(&self);

    /// Connect on user request.
    fn connect(&self) -> MonitorFuture;

    /// Ordered teardown of the active link.
    fn disconnect(&self) -> MonitorFuture;

    /// Final teardown, on exit or before another monitor takes over, including
    /// any stale link of an inactive mode. Background tasks end, and nothing may
    /// touch the device or the shared state once this has finished.
    fn shutdown(&self) -> MonitorFuture {
        self.disconnect()
    }

    fn arm(&self, intent: ArmIntent) -> MonitorFuture;

    fn disarm(&self) -> MonitorFuture;

    /// Withdraw an ARM that is still queued, still retried or waiting for
    /// the device's post-shot re-arm ([`MonitorCommand::CancelPendingArm`]).
    /// The unit stays disarmed until the next arm request. Drivers without a
    /// re-arm path keep this no-op.
    fn cancel_pending_arm(&self) -> MonitorFuture {
        Box::pin(std::future::ready(()))
    }

    /// Re-subscribe to device notifications.
    fn resubscribe(&self) -> MonitorFuture;

    /// The user changed the settings. Await this before issuing more commands:
    /// it may tear down one transport and switch to another.
    fn settings_changed(&self) -> MonitorFuture {
        Box::pin(std::future::ready(()))
    }

    /// Club / handedness selected in the simulator.
    fn sync_player(&self, _club: &str, _handed: &str) {}

    /// `Some` exactly when [`MonitorCapabilities::live_video`] is set.
    fn live_video(&self) -> Option<&dyn LiveVideoSource> {
        None
    }

    /// Clip downloads from the connected device, if it offers any right now.
    #[allow(dead_code)] // The MLM2PRO driver downloads its clips itself, as they are announced.
    fn shot_clips(&self) -> Option<Box<dyn ShotClipSource>> {
        None
    }

    fn scan_wifi_networks(&self) -> Result<MonitorFuture, MonitorError> {
        Err(MonitorError::Unsupported("Wi-Fi network scans"))
    }

    fn provision_wifi(&self, _join: WifiJoinInput) -> Result<MonitorFuture, MonitorError> {
        Err(MonitorError::Unsupported("Wi-Fi provisioning"))
    }

    /// Handle a command only this driver understands.
    fn extension_command(&self, _command: MonitorExtension) -> Result<MonitorFuture, MonitorError> {
        Err(MonitorError::Unsupported("this extension command"))
    }

    /// `self`, for `downcast_ref` on `dyn LaunchMonitor`.
    fn as_any(&self) -> &dyn Any;
}

impl dyn LaunchMonitor {
    /// The concrete driver, for code that belongs to that driver.
    #[allow(dead_code)] // So far drivers are only reached through the trait, except in tests.
    pub fn downcast_ref<T: LaunchMonitor>(&self) -> Option<&T> {
        self.as_any().downcast_ref()
    }

    /// Dispatch a [`MonitorCommand`] to the matching method.
    pub fn execute(&self, command: MonitorCommand) -> Result<MonitorFuture, MonitorError> {
        let video = || {
            self.live_video()
                .ok_or(MonitorError::Unsupported("live video"))
        };
        let capabilities = self.capabilities();
        Ok(match command {
            MonitorCommand::Arm(ArmIntent::Simulator) if !capabilities.remote_arm => {
                return Err(MonitorError::Unsupported("being armed by the simulator"));
            }
            MonitorCommand::Connect => self.connect(),
            MonitorCommand::Disconnect => self.disconnect(),
            MonitorCommand::Arm(intent) => self.arm(intent),
            MonitorCommand::Disarm => self.disarm(),
            MonitorCommand::CancelPendingArm => self.cancel_pending_arm(),
            MonitorCommand::Resubscribe => self.resubscribe(),
            MonitorCommand::SyncPlayer { club, handed } => {
                // Comes with every simulator message, so not worth an error.
                if capabilities.player_sync {
                    self.sync_player(&club, &handed);
                }
                done()
            }
            MonitorCommand::StartCameraStream { camera_id } => {
                video()?.start_stream(camera_id);
                done()
            }
            MonitorCommand::StopCameraStream { camera_id } => {
                video()?.stop_stream(camera_id);
                done()
            }
            MonitorCommand::StopAllCameraStreams => {
                // Cleanup: nothing to stop is not an error.
                if let Some(video) = self.live_video() {
                    video.stop_all_streams();
                }
                done()
            }
            MonitorCommand::ScanWifiNetworks => self.scan_wifi_networks()?,
            MonitorCommand::ProvisionWifi(join) => self.provision_wifi(join)?,
            MonitorCommand::Extension(command) => self.extension_command(command)?,
        })
    }
}

fn done() -> MonitorFuture {
    Box::pin(std::future::ready(()))
}

#[cfg(test)]
mod tests {
    use super::ChargeState;

    /// The default is `Unknown`: a driver that cannot tell never claims
    /// "not charging". Every state has a log label; every state but unknown
    /// has a hover that says what the unit reported.
    #[test]
    fn charge_state_defaults_to_unknown_and_names_every_state() {
        assert_eq!(ChargeState::default(), ChargeState::Unknown);
        assert_eq!(ChargeState::Unknown.label(), "unknown");
        assert_eq!(ChargeState::NotCharging.label(), "not charging");
        assert_eq!(ChargeState::Charging.label(), "charging");
        assert_eq!(ChargeState::Full.label(), "fully charged");

        assert_eq!(ChargeState::Unknown.hover(), None);
        assert_eq!(ChargeState::NotCharging.hover(), Some("Not charging"));
        assert_eq!(ChargeState::Charging.hover(), Some("Charging"));
        assert_eq!(ChargeState::Full.hover(), Some("Fully charged"));
    }
}
