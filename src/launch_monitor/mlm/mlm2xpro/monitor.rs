//! The MLM2XPRO driver: connection management behind [`LaunchMonitor`].

use super::filter;
use super::link::{subscribe, Characteristics, Link, LinkCommand};
use super::protocol::{self, ShotParameters};
use super::session::{Desired, Output, Session, SessionInfo};
use super::shot;
use super::state::{ConnectedUnit, Mlm2xProState};
use super::ui::Mlm2xProPanel;
use crate::ble::{close_link, open_link, BleCentral, FoundDevice};
use crate::launch_monitor::{
    ArmIntent, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities, MonitorDescriptor,
    MonitorEvent, MonitorFuture, MonitorLinkState, MonitorServices, MonitorStatus, TransportKind,
};
use crate::open_connect::normalize_club_code;
use crate::state::SharedContext;
use anyhow::{anyhow, Context, Result};
use btleplug::api::{Characteristic, Peripheral as _};
use btleplug::platform::Peripheral;
use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex};
use tokio::time::{sleep, timeout, Duration};
use uuid::Uuid;

const SCAN_WINDOW: Duration = Duration::from_secs(12);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(12);
const MIN_RECONNECT_INTERVAL_SECS: u64 = 3;

pub const DESCRIPTOR: MonitorDescriptor = MonitorDescriptor {
    kind: LaunchMonitorKind::Mlm2xPro,
    vendor: "Rapsodo",
    display_name: "Rapsodo MLM2XPRO",
    short_name: "MLM2XPRO",
    profiles: &[&CAPS],
    capabilities: |_| &CAPS,
    create: |services| Arc::new(Mlm2xProMonitor::new(services)),
    ui_panel: || Box::new(Mlm2xProPanel),
};

static CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Ble],
    wifi_provisioning: false,
    live_video: false,
    shot_video_download: false,
    shot_video_angles: 0,
    alignment: false,
    player_sync: true,
    remote_arm: true,
};

struct Inner {
    armed: bool,
    arm_requests: u32,
    /// As the simulator named it.
    club: Option<String>,
    left_handed: bool,
    /// The user wants to be connected, so a lost link is restored.
    stay_connected: bool,
    /// Shut down for good; never connect again.
    retired: bool,
    /// Last status handed to the backend.
    status: MonitorStatus,
    /// To the connection task, while there is one.
    commands: Option<UnboundedSender<LinkCommand>>,
    unit: Option<ConnectedUnit>,
}

/// State shared between the driver and its connection task.
pub struct Shared {
    pub ctx: SharedContext,
    event_tx: UnboundedSender<MonitorEvent>,
    inner: Mutex<Inner>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_status(&self, change: impl FnOnce(&mut MonitorStatus)) {
        let changed = {
            let mut inner = self.lock();
            let before = inner.status.clone();
            change(&mut inner.status);
            (inner.status != before).then(|| inner.status.clone())
        };
        if let Some(status) = changed {
            let _ = self.event_tx.send(MonitorEvent::StatusChanged(status));
        }
    }

    /// Change the connected unit and show it, if there is one.
    fn change_unit(&self, change: impl FnOnce(&mut ConnectedUnit)) {
        let unit = {
            let mut inner = self.lock();
            let Some(unit) = inner.unit.as_mut() else {
                return;
            };
            let before = unit.clone();
            change(unit);
            (*unit != before).then(|| unit.clone())
        };
        if unit.is_some() {
            self.show_unit(unit);
        }
    }

    fn set_unit(&self, unit: Option<ConnectedUnit>) {
        self.lock().unit = unit.clone();
        self.show_unit(unit);
    }

    fn show_unit(&self, unit: Option<ConnectedUnit>) {
        self.ctx
            .update_ui(|ui| ui.monitor_state.get_or_default::<Mlm2xProState>().unit = unit);
    }

    pub fn desired(&self) -> Desired {
        let settings = self.ctx.get_settings().monitors.mlm2xpro;
        let inner = self.lock();
        let sleep = (settings.sleep_seconds, settings.turn_off_seconds);
        Desired {
            armed: inner.armed,
            arm_requests: inner.arm_requests,
            club: inner.club.clone().filter(|_| settings.send_club_selection),
            info: SessionInfo {
                ball_type: settings.ball_type.code(),
                session_type: settings.session_type.code(),
                barometer: settings.barometer,
                temperature: settings.temperature,
                handedness: u8::from(!inner.left_handed),
            },
            sleep: (sleep.0 > 0 && sleep.1 > 0).then_some(sleep),
        }
    }

    /// Pass a change of [`desired`](Self::desired) on to the unit. Without a
    /// connection it takes effect with the next one.
    fn update_unit(&self) {
        if let Some(commands) = &self.lock().commands {
            let _ = commands.send(LinkCommand::Update);
        }
    }

    pub fn session_changed(&self, session: &Session) {
        self.set_status(|status| {
            status.link = MonitorLinkState::Connected;
            status.armed = session.is_armed();
            status.text = status_text(session).to_string();
        });
    }

    pub fn link_closed(&self) {
        self.lock().commands = None;
        self.set_unit(None);
        self.set_status(|status| {
            *status = MonitorStatus {
                text: "DISCONNECTED".to_string(),
                ..MonitorStatus::default()
            };
        });
    }

    /// The unit cannot be used, so trying again would not help.
    pub fn give_up(&self, reason: &str) {
        self.lock().stay_connected = false;
        self.ctx.show_snackbar(reason, 8);
    }

    pub fn handle(&self, output: Output) {
        let logger = &self.ctx.logger;
        match output {
            Output::Device(info) => {
                logger.info(format!("MLM2XPRO: {info:?}"));
                let firmware = info.firmware.clone().unwrap_or_default();
                if !firmware.is_empty() {
                    self.set_status(|status| status.firmware = firmware);
                }
                self.change_unit(|unit| {
                    for (to, from) in [
                        (&mut unit.name, info.name),
                        (&mut unit.product, info.product),
                        (&mut unit.firmware, info.firmware),
                        (&mut unit.api_version, info.api_version),
                    ] {
                        if let Some(from) = from {
                            *to = from;
                        }
                    }
                });
            }
            Output::Params(params) => {
                self.set_status(|status| {
                    if let Some(battery) = params.battery {
                        status.battery = format!("{battery}%");
                    }
                    if let Some(firmware) = &params.firmware {
                        status.firmware.clone_from(firmware);
                    }
                });
                self.change_unit(|unit| {
                    if let Some(charging) = params.charging {
                        unit.charging = charging;
                    }
                    if let Some(firmware) = params.firmware {
                        unit.firmware = firmware;
                    }
                });
            }
            Output::BallPosition(position) => {
                if self.ctx.verbose_diagnostics() {
                    logger.trace(format!("MLM2XPRO: {position:?}"));
                }
                self.change_unit(|unit| unit.tilt = position.tilt);
            }
            Output::Alignment(alignment) => {
                self.change_unit(|unit| unit.ball = Some(alignment));
            }
            Output::Shot(metrics, club) => {
                logger.debug(format!("MLM2XPRO shot: {metrics:?} {club:?}"));
                self.forward_shot(&metrics, club.as_ref());
            }
            Output::Notice(text) => self.ctx.show_snackbar(text, 5),
            Output::Log(text) => logger.debug(format!("MLM2XPRO: {text}")),
            // Both end the connection, which is the task's job.
            Output::Unusable(_) | Output::Lost(_) => {}
        }
    }

    fn forward_shot(&self, metrics: &ShotParameters, club: Option<&protocol::ClubParameters>) {
        let logger = &self.ctx.logger;
        let Some(ball) = shot::ball_data(metrics) else {
            logger.warn("MLM2XPRO: shot ignored - no plausible ball speed");
            self.ctx
                .show_snackbar("The launch monitor could not read that shot.", 4);
            return;
        };
        if let Some(carry) = shot::carry_yards(metrics) {
            logger.info(format!("MLM2XPRO: unit's carry {carry} yd"));
            self.change_unit(|unit| unit.last_carry_yards = Some(carry));
        }
        if self.ctx.current_club() == "PT" && self.ctx.read_ui(|ui| ui.putting_enabled) {
            // The webcam tracker reports the same putt.
            logger.info("MLM2XPRO: putt left to the putting camera");
            return;
        }
        let pretend = self.ctx.get_settings().open_connect.pretend_sgo;
        let number = self.ctx.next_shot_number();
        let message = shot::message(number, pretend, ball, metrics, club);
        if self
            .event_tx
            .send(MonitorEvent::Shot(Box::new(message)))
            .is_err()
        {
            logger.error("MLM2XPRO: shot dropped - nobody listens for monitor events");
        }
    }
}

fn status_text(session: &Session) -> &'static str {
    if session.is_setting_up() {
        "CONNECTED, SETTING UP"
    } else if session.is_processing_shot() {
        "CONNECTED, PROCESSING SHOT"
    } else if session.is_armed() {
        "CONNECTED, READY"
    } else {
        "CONNECTED, DISARMED"
    }
}

#[derive(Clone)]
pub struct Mlm2xProMonitor {
    shared: Arc<Shared>,
    central: Arc<BleCentral>,
    /// Held while a connection is set up.
    connecting: Arc<AsyncMutex<()>>,
    /// Changes to abort a connection attempt.
    cancel: Arc<watch::Sender<u64>>,
}

impl Mlm2xProMonitor {
    pub fn new(services: MonitorServices) -> Self {
        let MonitorServices { ctx, event_tx } = services;
        Self {
            shared: Arc::new(Shared {
                ctx,
                event_tx,
                inner: Mutex::new(Inner {
                    armed: false,
                    arm_requests: 0,
                    club: None,
                    left_handed: false,
                    stay_connected: true,
                    retired: false,
                    status: MonitorStatus {
                        text: "DISCONNECTED".to_string(),
                        ..MonitorStatus::default()
                    },
                    commands: None,
                    unit: None,
                }),
            }),
            central: Arc::default(),
            connecting: Arc::default(),
            cancel: Arc::new(watch::Sender::new(0)),
        }
    }

    fn set_text(&self, link: MonitorLinkState, text: impl Into<String>) {
        self.shared.set_status(|status| {
            status.link = link;
            status.text = text.into();
        });
    }

    /// Look for a unit and connect to it, unless that is already going on.
    async fn try_connect(&self) {
        let Ok(_connecting) = self.connecting.try_lock() else {
            return;
        };
        {
            let inner = self.shared.lock();
            if inner.retired || inner.commands.is_some() {
                return;
            }
        }
        let logger = &self.shared.ctx.logger;
        let mut cancel = self.cancel.subscribe();
        let start = *cancel.borrow_and_update();
        self.set_text(MonitorLinkState::Connecting, "LOOKING FOR DEVICE");
        let cancelled = || *self.cancel.borrow() != start;
        let name = self
            .shared
            .ctx
            .get_settings()
            .monitors
            .mlm2xpro
            .device_name_filter;
        let found = match self
            .central
            .find_device(&filter::filter(&name), SCAN_WINDOW, cancelled)
            .await
        {
            Ok(Some(found)) => found,
            Ok(None) => {
                logger.debug("MLM2XPRO: no unit found");
                return self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
            }
            Err(e) => {
                logger.error(format!("MLM2XPRO: {e:#}"));
                return self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
            }
        };
        let peripheral = found.peripheral.clone();
        let result = tokio::select! {
            result = self.set_up(found) => result,
            _ = cancel.changed() => Err(anyhow!("cancelled")),
        };
        if let Err(e) = result {
            logger.warn(format!("MLM2XPRO: not connected - {e:#}"));
            close_link(&peripheral).await;
            self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
        }
    }

    async fn set_up(&self, found: FoundDevice) -> Result<()> {
        let FoundDevice {
            peripheral,
            strength,
            properties,
        } = found;
        let shared = &self.shared;
        let logger = &shared.ctx.logger;
        let name = properties.local_name.clone().unwrap_or_default();
        logger.info(format!("MLM2XPRO: connecting to a unit ({strength:?})"));
        self.set_text(
            MonitorLinkState::Connecting,
            format!("ATTEMPTING TO CONNECT: {name}"),
        );
        open_link(&peripheral, &filter::REQUIRED, logger).await?;
        self.set_text(MonitorLinkState::Connecting, "SETTING UP CONNECTION");

        let characteristics = Characteristics {
            command: characteristic(&peripheral, protocol::COMMAND)?,
            event: characteristic(&peripheral, protocol::EVENT)?,
            heartbeat: characteristic(&peripheral, protocol::HEARTBEAT)?,
        };
        // Open the stream first so that no early message is missed.
        let notifications = timeout(READ_TIMEOUT, peripheral.notifications())
            .await
            .context("timed out opening the notification stream")??;
        subscribe(&peripheral, &characteristics).await?;

        let peer_id = protocol::peer_id()
            .inspect_err(|e| logger.error(format!("MLM2XPRO: no partner id - {e:#}")))
            .ok();
        let session = Session::new(shared.desired(), peer_id);
        shared.set_unit(Some(ConnectedUnit {
            name,
            ..ConnectedUnit::default()
        }));
        shared.set_status(|status| {
            status.rssi = properties.rssi.map_or_else(String::new, |r| r.to_string());
        });
        let (commands_tx, commands) = mpsc::unbounded_channel();
        shared.lock().commands = Some(commands_tx);
        let link = Link {
            peripheral,
            characteristics,
            commands,
            session,
            shared: Arc::clone(shared),
        };
        tokio::spawn(link.run(notifications));
        // Whatever was asked for since `desired()` was read.
        shared.update_unit();
        Ok(())
    }

    /// End the connection, or the attempt to make one, and wait for it.
    async fn close(&self) {
        self.cancel.send_modify(|n| *n += 1);
        let _connecting = self.connecting.lock().await;
        let (ack_tx, ack) = oneshot::channel();
        let sent = {
            let inner = self.shared.lock();
            let commands = inner.commands.as_ref();
            commands.is_some_and(|c| c.send(LinkCommand::Stop(ack_tx)).is_ok())
        };
        if sent && timeout(STOP_TIMEOUT, ack).await.is_err() {
            self.shared
                .ctx
                .logger
                .error("MLM2XPRO: the connection did not close in time");
        }
    }

    fn deferred_update(&self) -> MonitorFuture {
        let shared = Arc::clone(&self.shared);
        Box::pin(async move { shared.update_unit() })
    }
}

fn characteristic(p: &Peripheral, uuid: Uuid) -> Result<Characteristic> {
    p.characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| anyhow!("the unit has no characteristic {uuid}"))
}

impl LaunchMonitor for Mlm2xProMonitor {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2xPro
    }

    fn capabilities(&self) -> &'static MonitorCapabilities {
        &CAPS
    }

    fn status(&self) -> MonitorStatus {
        self.shared.lock().status.clone()
    }

    fn start_background_tasks(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                let settings = this.shared.ctx.get_settings().launch_monitor;
                let wanted = {
                    let inner = this.shared.lock();
                    if inner.retired {
                        break;
                    }
                    inner.stay_connected
                };
                if settings.auto_start_launch_monitor && wanted {
                    this.try_connect().await;
                }
                let wait = settings.reconnect_interval.max(MIN_RECONNECT_INTERVAL_SECS);
                sleep(Duration::from_secs(wait)).await;
            }
        });
    }

    fn connect(&self) -> MonitorFuture {
        self.shared.lock().stay_connected = true;
        let this = self.clone();
        Box::pin(async move { this.try_connect().await })
    }

    fn disconnect(&self) -> MonitorFuture {
        {
            let mut inner = self.shared.lock();
            inner.stay_connected = false;
            inner.armed = false;
        }
        let this = self.clone();
        Box::pin(async move { this.close().await })
    }

    fn shutdown(&self) -> MonitorFuture {
        self.shared.lock().retired = true;
        self.disconnect()
    }

    fn arm(&self, intent: ArmIntent) -> MonitorFuture {
        {
            let mut inner = self.shared.lock();
            inner.armed = true;
            if intent == ArmIntent::User {
                inner.arm_requests = inner.arm_requests.wrapping_add(1);
            }
        }
        self.deferred_update()
    }

    fn disarm(&self) -> MonitorFuture {
        self.shared.lock().armed = false;
        self.deferred_update()
    }

    fn resubscribe(&self) -> MonitorFuture {
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            if let Some(commands) = &shared.lock().commands {
                let _ = commands.send(LinkCommand::Resubscribe);
            }
        })
    }

    fn settings_changed(&self) -> MonitorFuture {
        self.deferred_update()
    }

    fn sync_player(&self, club: &str, handed: &str) {
        {
            let mut inner = self.shared.lock();
            match handed.trim().chars().next() {
                Some('L' | 'l') => inner.left_handed = true,
                Some('R' | 'r') => inner.left_handed = false,
                _ => {}
            }
            let club = normalize_club_code(club);
            if !club.is_empty() {
                inner.club = Some(club);
            }
        }
        self.shared.update_unit();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::fixtures;
    use super::super::settings::BallType;
    use super::*;
    use crate::open_connect::OpenConnectApiMessage;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;
    use tokio::sync::mpsc::UnboundedReceiver;

    struct Fixture {
        dir: PathBuf,
        monitor: Mlm2xProMonitor,
        events: UnboundedReceiver<MonitorEvent>,
    }

    impl Fixture {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("mlm2xpro-test-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let (cmd_tx, _) = mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
            let (event_tx, events) = mpsc::unbounded_channel();
            let monitor = Mlm2xProMonitor::new(MonitorServices { ctx, event_tx });
            Self {
                dir,
                monitor,
                events,
            }
        }

        fn shot(&mut self) -> Option<OpenConnectApiMessage> {
            let shared = &self.monitor.shared;
            let now = Instant::now();
            let mut session = Session::new(shared.desired(), None);
            session.on_message(&fixtures::event(2006, fixtures::shot()), now);
            for output in session.on_message(&fixtures::event(2039, serde_json::Value::Null), now) {
                shared.handle(output);
            }
            while let Ok(event) = self.events.try_recv() {
                if let MonitorEvent::Shot(message) = event {
                    return Some(*message);
                }
            }
            None
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn shots_reach_the_backend_and_putts_go_to_the_camera() {
        let mut f = Fixture::new();
        let first = f.shot().expect("sent");
        assert_eq!(first.ball_data.unwrap().speed, 134.2);
        assert_eq!(f.shot().unwrap().shot_number, first.shot_number + 1);

        let ctx = f.monitor.shared.ctx.clone();
        ctx.set_gspro_club("PT");
        assert!(f.shot().is_some());
        ctx.set_putting_enabled(true);
        assert!(f.shot().is_none(), "the camera reports it");
    }

    #[tokio::test]
    async fn settings_and_simulator_shape_what_the_unit_is_asked() {
        let f = Fixture::new();
        let (monitor, shared) = (&f.monitor, &f.monitor.shared);
        assert_eq!(shared.desired().club, None);
        assert_eq!(shared.desired().info.handedness, 1);
        monitor.sync_player("_pt", "LH");
        monitor.sync_player("", "");
        drop(monitor.arm(ArmIntent::Simulator));
        shared.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.ball_type = BallType::CallawayChromeTour;
            s.monitors.mlm2xpro.sleep_seconds = 600;
        });
        let desired = shared.desired();
        assert_eq!(desired.club.as_deref(), Some("PT"));
        assert_eq!((desired.info.handedness, desired.info.ball_type), (0, 5));
        assert_eq!((desired.armed, desired.arm_requests), (true, 0));
        assert_eq!(desired.sleep, None, "needs both times");
        drop(monitor.arm(ArmIntent::User));
        assert_eq!(shared.desired().arm_requests, 1);

        shared.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.turn_off_seconds = 900;
            s.monitors.mlm2xpro.send_club_selection = false;
        });
        assert_eq!(shared.desired().sleep, Some((600, 900)));
        assert_eq!(shared.desired().club, None);
        monitor.disconnect().await;
        assert!(!shared.desired().armed);
        assert!(!shared.lock().stay_connected, "until the user connects");
    }

    #[tokio::test]
    async fn status_and_unit_follow_the_events() {
        let mut f = Fixture::new();
        let shared = Arc::clone(&f.monitor.shared);
        shared.set_unit(Some(ConnectedUnit::default()));
        let session = Session::new(shared.desired(), None);
        shared.session_changed(&session);
        assert_eq!(f.monitor.status().text, "CONNECTED, SETTING UP");

        let mut session = session;
        let params = serde_json::json!({
            "BatteryStatus": {"Percentage": 55}, "FwVersion": "3.2.0",
        });
        for output in session.on_message(&fixtures::event(2001, params), Instant::now()) {
            shared.handle(output);
        }
        let status = f.monitor.status();
        assert_eq!(
            (status.battery.as_str(), status.firmware.as_str()),
            ("55%", "3.2.0")
        );
        let unit = |ctx: &SharedContext| {
            ctx.read_ui(|ui| {
                ui.monitor_state
                    .get::<Mlm2xProState>()
                    .and_then(|s| s.unit.clone())
            })
        };
        assert_eq!(unit(&shared.ctx).unwrap().firmware, "3.2.0");

        shared.link_closed();
        assert!(unit(&shared.ctx).is_none());
        let last = std::iter::from_fn(|| f.events.try_recv().ok()).last();
        assert!(matches!(
            last,
            Some(MonitorEvent::StatusChanged(s)) if s == f.monitor.status()
        ));
    }

    #[tokio::test]
    async fn a_monitor_that_was_shut_down_never_connects_again() {
        let mut f = Fixture::new();
        f.monitor.shutdown().await;
        while f.events.try_recv().is_ok() {}
        f.monitor.connect().await;
        assert!(f.events.try_recv().is_err(), "does not even start looking");
    }

    #[test]
    fn the_registry_offers_it() {
        let registry = crate::launch_monitor::MonitorRegistry::with_defaults();
        let descriptor = registry.descriptor(LaunchMonitorKind::Mlm2xPro).unwrap();
        assert_eq!(descriptor.display_name, "Rapsodo MLM2XPRO");
        assert_eq!((descriptor.ui_panel)().kind(), LaunchMonitorKind::Mlm2xPro);
    }

    #[test]
    fn settings_survive_a_save_and_load() {
        let mut settings = crate::settings::AppSettings::default();
        settings.monitors.active_monitor = LaunchMonitorKind::Mlm2xPro;
        settings.monitors.mlm2xpro.ball_type = BallType::Range;
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["Monitors"]["ActiveMonitor"], "Mlm2xPro");
        assert_eq!(json["Monitors"]["Mlm2xPro"]["BallType"], "Range");

        let dir = std::env::temp_dir().join(format!("mlm2xpro-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        SharedContext::new_in_dir(dir.clone(), tx.clone())
            .update_settings(|s| s.clone_from(&settings));
        let loaded = SharedContext::new_in_dir(dir.clone(), tx).get_settings();
        assert_eq!(loaded.monitors, settings.monitors);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
