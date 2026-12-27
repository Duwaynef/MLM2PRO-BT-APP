//! Phase 5 proof of extensibility: a complete but fake second launch monitor.
//!
//! The module exists only under `cargo test`. Adding a product to the app
//! means one [`LaunchMonitorKind`] variant, one [`MonitorDescriptor`] and one
//! driver module; this file is exactly that, with no edit to shared code and
//! none inside any product driver module. The tests prove the second driver
//! registers beside the built-in one, reports its own
//! [`MonitorCapabilities`], and pushes a shot through the same
//! [`MonitorEvent`] channel the backend pump consumes.

use super::{
    ArmIntent, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities, MonitorDescriptor,
    MonitorEvent, MonitorFuture, MonitorLinkState, MonitorServices, MonitorStatus, MonitorUiPanel,
    TransportKind,
};
use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage};
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

/// What the mock claims it can do. Generic code gates every device-specific
/// command on exactly this.
pub static CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Wifi],
    wifi_provisioning: false,
    live_video: false,
    shot_video_download: false,
    shot_video_angles: 0,
    alignment: false,
    player_sync: true,
    remote_arm: true,
    ball_status: false,
};

/// A driver without UI of its own: every [`MonitorUiPanel`] hook has a
/// default, so this is the whole panel.
#[derive(Debug, Default)]
pub struct MockPanel;

impl MonitorUiPanel for MockPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mock
    }
}

/// The mock's registration entry: the same shape every product provides.
pub const DESCRIPTOR: MonitorDescriptor = MonitorDescriptor {
    kind: LaunchMonitorKind::Mock,
    vendor: "Acme Golf",
    display_name: "Acme Mock Monitor",
    short_name: "MOCK",
    capabilities: |_| &CAPS,
    create: |services| Arc::new(MockMonitor::new(services)),
    ui_panel: || Box::new(MockPanel),
};

/// A driver that keeps its state in atoms and talks only through the event
/// channel it was handed: connecting flips the link up, then the "measured"
/// shot leaves as [`MonitorEvent::Shot`] on the backend's event channel.
#[derive(Clone)]
pub struct MockMonitor {
    event_tx: UnboundedSender<MonitorEvent>,
    connected: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
}

impl MockMonitor {
    pub fn new(services: MonitorServices) -> Self {
        Self {
            event_tx: services.event_tx,
            connected: Arc::new(AtomicBool::new(false)),
            armed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::SeqCst)
    }

    /// Test-only: drive the armed flag without a runtime to poll the futures.
    #[cfg(test)]
    pub fn set_armed(&self, armed: bool) {
        self.armed.store(armed, Ordering::SeqCst);
    }

    /// The shot this driver "measures": deterministic, and already in the
    /// shared OpenConnect wire form the simulator expects.
    fn measured_shot() -> OpenConnectApiMessage {
        OpenConnectApiMessage::new_shot(
            42,
            false,
            BallData {
                speed: 148.5,
                spin_axis: 0.0,
                total_spin: 2800.0,
                back_spin: 2800.0,
                side_spin: 0.0,
                hla: 1.1,
                vla: 12.4,
            },
            Some(ClubData::from_speed(110.0)),
            true,
        )
    }

    fn publish(&self, event: MonitorEvent) {
        // A dropped event means the backend is gone; there is nothing to do.
        let _ = self.event_tx.send(event);
    }
}

impl LaunchMonitor for MockMonitor {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mock
    }

    fn capabilities(&self) -> &'static MonitorCapabilities {
        &CAPS
    }

    fn status(&self) -> MonitorStatus {
        MonitorStatus {
            ready: self.is_connected(),
            link: if self.is_connected() {
                MonitorLinkState::Connected
            } else {
                MonitorLinkState::Disconnected
            },
            armed: self.is_armed(),
            text: "MOCK".to_string(),
            ..MonitorStatus::default()
        }
    }

    fn start_background_tasks(&self) {}

    fn connect(&self) -> MonitorFuture {
        let this = self.clone();
        Box::pin(async move {
            this.connected.store(true, Ordering::SeqCst);
            this.publish(MonitorEvent::StatusChanged(this.status()));
            // A shot "measured" the moment the link comes up.
            this.publish(MonitorEvent::Shot(Box::new(Self::measured_shot())));
        })
    }

    fn disconnect(&self) -> MonitorFuture {
        let this = self.clone();
        Box::pin(async move {
            this.connected.store(false, Ordering::SeqCst);
            this.armed.store(false, Ordering::SeqCst);
            this.publish(MonitorEvent::StatusChanged(this.status()));
        })
    }

    fn arm(&self, _intent: ArmIntent) -> MonitorFuture {
        self.armed.store(true, Ordering::SeqCst);
        super::done()
    }

    fn disarm(&self) -> MonitorFuture {
        self.armed.store(false, Ordering::SeqCst);
        super::done()
    }

    fn resubscribe(&self) -> MonitorFuture {
        super::done()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::{MonitorCommand, MonitorHandle, MonitorRegistry};
    use crate::settings::AppSettings;
    use crate::state::{BackendCommand, SharedContext};
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    /// A registered mock driver plus the channels the backend would own.
    struct Fixture {
        dir: PathBuf,
        ctx: SharedContext,
        monitor: MonitorHandle,
        events: UnboundedReceiver<MonitorEvent>,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let temp_guard = crate::testdirs::TempDirGuard::new("mock-monitor");
            let dir = temp_guard.path().join(format!(
                "mock-monitor-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let (cmd_tx, _backend_commands) = mpsc::unbounded_channel::<BackendCommand>();
            let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
            let (event_tx, events) = mpsc::unbounded_channel();
            let mut registry = MonitorRegistry::with_defaults();
            registry.register(DESCRIPTOR);
            let monitor = registry
                .create(
                    LaunchMonitorKind::Mock,
                    MonitorServices {
                        ctx: ctx.clone(),
                        event_tx,
                    },
                )
                .expect("the mock registers like any other kind");
            // The same wiring `backend::run_with_registry` does.
            ctx.set_active_monitor(&monitor);
            Self {
                dir,
                ctx,
                monitor,
                events,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn recv(events: &mut UnboundedReceiver<MonitorEvent>) -> MonitorEvent {
        tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .expect("timed out waiting for a monitor event")
            .expect("the event channel is still open")
    }

    /// The registry holds the mock beside the built-in driver: both answers
    /// lookups, and each descriptor reports its own capabilities.
    #[test]
    fn a_second_monitor_registers_beside_the_builtin_driver() {
        let mut registry = MonitorRegistry::with_defaults();
        let builtin_count = registry.descriptors().len();
        assert!(registry.descriptor(LaunchMonitorKind::Mock).is_none());

        registry.register(DESCRIPTOR);

        assert_eq!(registry.descriptors().len(), builtin_count + 1);
        let mock = registry.descriptor(LaunchMonitorKind::Mock).unwrap();
        assert_eq!(mock.kind, LaunchMonitorKind::Mock);
        assert_eq!(mock.display_name, "Acme Mock Monitor");
        assert_eq!(mock.vendor, "Acme Golf");
        let caps = (mock.capabilities)(&AppSettings::default());
        assert!(caps.player_sync);
        assert!(caps.remote_arm);
        assert!(!caps.alignment);
        assert!(!caps.live_video);

        // The built-in driver is untouched and keeps its own capabilities:
        // the mode decides. The default settings run the BLE-only mode,
        // which has no alignment; the camera modes do. (The old
        // `supports` hook asked "any mode"; asserting it on the default
        // settings alone would ask the wrong question.)
        let builtin = registry.descriptor(LaunchMonitorKind::default()).unwrap();
        assert_eq!(builtin.kind, LaunchMonitorKind::default());
        assert!(
            !((builtin.capabilities)(&AppSettings::default())).alignment,
            "the default BLE-only mode has no alignment"
        );
        let mut camera = AppSettings::default();
        camera.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi;
        assert!(
            (builtin.capabilities)(&camera).alignment,
            "the Wi-Fi mode keeps the alignment gate"
        );
    }

    /// A driver created through the registry reports its capabilities to the
    /// generic UI surface, and the generic command dispatch gates on them.
    #[tokio::test]
    async fn created_driver_reports_capabilities_and_gates_commands() {
        let f = Fixture::new("caps");
        assert_eq!(f.monitor.kind(), LaunchMonitorKind::Mock);
        assert_eq!(f.monitor.capabilities(), &CAPS);
        assert_eq!(f.ctx.snapshot().monitor_capabilities, CAPS);
        let status = f.ctx.monitor_status().expect("the mock is active");
        assert_eq!(status, f.monitor.status());
        assert_eq!(status.link, MonitorLinkState::Disconnected);
        assert_eq!(status.text, "MOCK");

        // Gating follows the reported capabilities, not the product.
        assert!(f
            .monitor
            .execute(MonitorCommand::SyncPlayer {
                club: "DR".into(),
                handed: "RIGHT".into(),
            })
            .is_ok());
        assert!(f
            .monitor
            .execute(MonitorCommand::StartCameraStream { camera_id: 0 })
            .is_err());
        assert!(f.monitor.execute(MonitorCommand::ScanWifiNetworks).is_err());

        // The concrete driver stays reachable through the typed downcast.
        let mock = f.monitor.downcast_ref::<MockMonitor>().expect("concrete");
        assert!(!mock.is_connected());
        assert!(!mock.is_armed());
    }

    /// Connecting through the generic dispatch puts the driver on the wire:
    /// status first, then the shot as [`MonitorEvent::Shot`] - the same
    /// [`OpenConnectApiMessage`] the backend forwards to the simulator.
    #[tokio::test]
    async fn connect_emits_status_and_shot_on_the_event_channel() {
        let mut f = Fixture::new("shot");

        f.monitor
            .execute(MonitorCommand::Connect)
            .expect("connect is supported")
            .await;

        match recv(&mut f.events).await {
            MonitorEvent::StatusChanged(status) => {
                assert_eq!(status.link, MonitorLinkState::Connected);
                assert_eq!(status.text, "MOCK");
            }
            other => panic!("expected StatusChanged, got {other:?}"),
        }
        let shot = match recv(&mut f.events).await {
            MonitorEvent::Shot(msg) => msg,
            other => panic!("expected Shot, got {other:?}"),
        };
        assert_eq!(shot.shot_number, 42);
        assert_eq!(shot.ball_data.as_ref().expect("ball data").speed, 148.5);
        // Still the shared wire type: it serializes to the simulator schema.
        let json = shot.to_json().expect("valid floats");
        assert!(json.contains("\"ShotNumber\":42"), "{json}");
        assert!(f.events.try_recv().is_err(), "no stray events");

        // Arm through the same dispatch; the status snapshot follows.
        f.monitor
            .execute(MonitorCommand::Arm(ArmIntent::User))
            .expect("arming is supported")
            .await;
        let status = f.ctx.monitor_status().expect("the mock is active");
        assert_eq!(status.link, MonitorLinkState::Connected);
        assert!(status.armed);

        // Teardown clears the link and says so on the event channel.
        f.monitor
            .execute(MonitorCommand::Disconnect)
            .expect("disconnect is supported")
            .await;
        let status = f.ctx.monitor_status().expect("the mock is active");
        assert_eq!(status.link, MonitorLinkState::Disconnected);
        assert!(!status.armed);
        match recv(&mut f.events).await {
            MonitorEvent::StatusChanged(status) => {
                assert_eq!(status.link, MonitorLinkState::Disconnected);
            }
            other => panic!("expected StatusChanged, got {other:?}"),
        }
    }
}
