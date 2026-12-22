//! Messages between the generic backend and a launch monitor driver.

use super::MonitorStatus;
use crate::open_connect::OpenConnectApiMessage;
use crate::video::ShotClipDownload;
use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// Why the device is being armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmIntent {
    /// Explicit user request. Ends an alignment hold.
    User,
    /// Requested by the simulator (OpenConnect `201`). Never ends or skips an
    /// alignment hold.
    Simulator,
    /// Only restarts the tilt stream while aligning. Keeps the hold.
    AlignmentPreview,
}

/// `Debug` never shows the phrase.
#[derive(Clone, PartialEq, Eq)]
pub struct WifiJoinInput {
    pub ssid: String,
    pub phrase: String,
}

impl fmt::Debug for WifiJoinInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WifiJoinInput")
            .field("ssid", &self.ssid)
            .field("phrase", &"<redacted>")
            .finish()
    }
}

/// Backend to driver.
#[derive(Debug, Clone)]
pub enum MonitorCommand {
    Connect,
    Disconnect,
    Arm(ArmIntent),
    Disarm,
    /// Round end, simulator gone or user Disconnect: withdraw an ARM still
    /// queued, retried or waiting for the device's post-shot re-arm, without
    /// sending a disarm packet. The unit stays disarmed until the next arm
    /// request (201, SetDetect(1) or a manual ARM).
    CancelPendingArm,
    Resubscribe,
    SyncPlayer {
        club: String,
        handed: String,
    },
    /// Start the live stream of one `LiveVideoSource::cameras` id.
    StartCameraStream {
        camera_id: u8,
    },
    /// Stop the live stream of one camera id.
    StopCameraStream {
        camera_id: u8,
    },
    /// Stop every camera stream the device is currently pushing.
    StopAllCameraStreams,
    ScanWifiNetworks,
    ProvisionWifi(WifiJoinInput),
    Extension(MonitorExtension),
}

/// Driver to backend.
#[allow(dead_code)] // The MLM2PRO driver sends only shots; the rest goes through `SharedContext`.
#[derive(Debug, Clone)]
pub enum MonitorEvent {
    StatusChanged(MonitorStatus),
    /// A measured shot, ready for the simulator. The driver has already
    /// recorded it with `SharedContext::record_shot`.
    Shot(Box<OpenConnectApiMessage>),
    ShotClipReady(ShotClipDownload),
    /// The session is ready, but the user has to align the unit first. Same as
    /// [`SharedContext::hold_for_alignment`]: simulator ARMs are held and the
    /// driver's UI panel is prompted to open its alignment window. The status
    /// line stays the driver's, see [`StatusChanged`](Self::StatusChanged), and
    /// so does ending the hold.
    ///
    /// Ignored in `--headless` runs, where nobody could end the hold.
    ///
    /// [`SharedContext::hold_for_alignment`]: crate::state::SharedContext::hold_for_alignment
    AlignmentRequired,
    Error(String),
    Extension(MonitorExtension),
}

/// Payload only one driver understands, carried through generic code untouched.
#[derive(Clone)]
pub struct MonitorExtension {
    type_name: &'static str,
    payload: Arc<dyn Any + Send + Sync>,
}

impl MonitorExtension {
    pub fn new<T: Any + Send + Sync>(payload: T) -> Self {
        Self {
            type_name: std::any::type_name::<T>(),
            payload: Arc::new(payload),
        }
    }

    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.payload.downcast_ref()
    }
}

/// Shows the payload type only: the contents may be sensitive.
impl fmt::Debug for MonitorExtension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MonitorExtension({})", self.type_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Tilt(f32);

    #[test]
    fn extension_payload_is_only_visible_as_its_own_type() {
        let ext = MonitorExtension::new(Tilt(1.5)).clone();
        assert_eq!(ext.downcast_ref::<Tilt>(), Some(&Tilt(1.5)));
        assert!(ext.downcast_ref::<f32>().is_none());
        let shown = format!("{ext:?}");
        assert!(shown.contains("Tilt") && !shown.contains("1.5"), "{shown}");
    }

    #[test]
    fn debug_output_never_contains_the_wifi_phrase() {
        let cmd = MonitorCommand::ProvisionWifi(WifiJoinInput {
            ssid: "SimNet".into(),
            phrase: "hunter2".into(),
        });
        let shown = format!("{cmd:?}");
        assert!(shown.contains("SimNet") && !shown.contains("hunter2"));
    }
}
