//! The SGO driver: connection management behind [`LaunchMonitor`].

use super::clubs::{Club, Handed, Model};
use super::filter;
use super::link::{subscribe, Link, LinkCommand};
use super::protocol::{
    self, BallMetrics, BallStatus, ClubMetrics, DeviceState, Firmware, SpinMode,
};
use super::session::{Desired, Output, Session};
use super::shot;
use super::state::{ConnectedUnit, SgoState};
use super::ui::SgoPanel;
use crate::ble::{close_link, open_link, BleCentral, FoundDevice};
use crate::launch_monitor::{
    ArmIntent, BallState, BallWait, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities,
    MonitorDescriptor, MonitorError, MonitorEvent, MonitorExtension, MonitorFuture,
    MonitorLinkState, MonitorServices, MonitorStatus, TransportKind,
};
use crate::settings::AppSettings;
use crate::state::SharedContext;
use anyhow::{anyhow, Context, Result};
use btleplug::api::{Characteristic, Peripheral as _};
use btleplug::platform::Peripheral;
use std::any::Any;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex};
use tokio::time::{sleep, timeout, Duration};
use uuid::Uuid;

const SCAN_WINDOW: Duration = Duration::from_secs(12);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(12);
const MIN_RECONNECT_INTERVAL_SECS: u64 = 3;

/// The unit needs to be told some club. This one is used until the simulator
/// names the player's.
const DEFAULT_CLUB: Club = Club::Iron(7);

pub const DESCRIPTOR: MonitorDescriptor = MonitorDescriptor {
    kind: LaunchMonitorKind::Sgo,
    vendor: "Square Golf",
    display_name: "Square Golf (Home / Omni)",
    short_name: "Square Golf",
    capabilities: |_| &CAPS,
    create: |services| Arc::new(SgoMonitor::new(services)),
    ui_panel: || Box::new(SgoPanel::default()),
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
    ball_status: true,
};

/// Start or stop measuring the alignment stick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Align(pub bool);

#[derive(Default)]
struct Player {
    club: Option<Club>,
    handed: Handed,
}

struct Inner {
    armed: bool,
    aligning: bool,
    arm_requests: u32,
    player: Player,
    /// The user wants to be connected, so a lost link is restored.
    stay_connected: bool,
    /// Shut down for good; never connect again.
    retired: bool,
    /// Last status handed to the backend.
    status: MonitorStatus,
    /// To the connection task, while there is one.
    commands: Option<UnboundedSender<LinkCommand>>,
    unit: Option<ConnectedUnit>,
    /// The last shot this driver sent. Club data arriving shortly after a
    /// no-wait shot updates it.
    last_shot: Option<LastShot>,
}

/// The last shot this driver sent: its number and when, whether split
/// packets mean the club data still to come follows as a second packet, and
/// the ball the shot was sent with, to rebuild that club packet from.
#[derive(Clone)]
struct LastShot {
    number: i32,
    at: Instant,
    split: bool,
    ball: BallMetrics,
    spin_mode: SpinMode,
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

    fn set_unit(&self, unit: Option<ConnectedUnit>) {
        let changed = {
            let mut inner = self.lock();
            let changed = inner.unit != unit;
            inner.unit = unit.clone();
            changed
        };
        if changed {
            self.ctx
                .update_ui(|ui| ui.monitor_state.get_or_default::<SgoState>().unit = unit);
        }
    }

    pub fn desired(&self) -> Desired {
        // Split packets send the club data as its own packet, so the shot
        // never waits for it; the wait setting applies to the one-packet
        // path. Computed before any lock is taken.
        let split = self.ctx.sends_split_packets();
        let settings = self.ctx.get_settings();
        let sgo = &settings.monitors.sgo;
        let inner = self.lock();
        Desired {
            armed: inner.armed,
            aligning: inner.aligning,
            arm_requests: inner.arm_requests,
            club: sgo
                .send_club_selection
                .then(|| inner.player.club.unwrap_or(DEFAULT_CLUB)),
            // The setting overrides what the simulator reports.
            handed: sgo.hand.resolve(inner.player.handed),
            spin: sgo.spin_source.into(),
            wait_for_club: settings.open_connect.wait_for_club_data && !split,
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
        // The ball state first, so a status change finds it in place (the
        // V3 engine's order).
        self.ctx.set_ball_wait(ball_wait_of(session));
        self.set_status(|status| {
            status.link = MonitorLinkState::Connected;
            status.armed = session.is_armed();
            status.text = status_text(session).to_string();
        });
        let unit = self.lock().unit.clone();
        if let Some(mut unit) = unit {
            unit.spin = session.spin_mode();
            unit.waiting = session.is_armed() && !session.is_processing_shot();
            unit.ball = session.ball();
            unit.ball_position = session.ball_position();
            unit.aligning = session.is_aligning();
            unit.stick = session.stick();
            if let Some(os) = session.os_version() {
                unit.os_version = format!("{}.{}", os.0, os.1);
            }
            self.set_unit(Some(unit));
        }
    }

    pub fn link_closed(&self) {
        self.lock().commands = None;
        self.set_unit(None);
        // Not ready and no ball, for a unit that has a ball state.
        self.ctx.set_ball_wait(BallWait {
            ball: BallState::Missing,
            ..BallWait::default()
        });
        self.set_status(|status| {
            *status = MonitorStatus {
                text: "DISCONNECTED".to_string(),
                ..MonitorStatus::default()
            };
        });
    }

    pub fn handle(&self, output: Output) {
        match output {
            Output::Battery(level, charge) => {
                self.set_status(|status| {
                    status.battery = format!("{level}%");
                    status.charging = charge;
                });
            }
            Output::Shot(ball, club, elapsed) => self.forward_shot(ball, club, elapsed),
            Output::LateClub(club) => self.attach_late_club(club),
        }
    }

    fn forward_shot(
        &self,
        mut metrics: BallMetrics,
        mut club: ClubMetrics,
        elapsed: std::time::Duration,
    ) {
        let logger = &self.ctx.logger;
        logger.debug(format!("SGO shot: {metrics:?} {club:?}"));
        let settings = self.ctx.get_settings();
        let target_angle = settings.monitors.sgo.target_angle();
        if target_angle != 0.0 {
            logger.debug(format!("SGO: target at {target_angle} degrees"));
            shot::aim(&mut metrics, &mut club, target_angle);
        }
        let Some(ball) = shot::ball_data(&metrics) else {
            logger.warn("SGO: shot ignored - the unit measured no ball speed");
            self.ctx
                .show_snackbar("The launch monitor could not read that shot.", 4);
            return;
        };
        let putting = self.ctx.current_club() == "PT";
        if putting && self.ctx.read_ui(|ui| ui.putting_enabled) {
            // The webcam tracker reports the same putt.
            logger.info("SGO: putt left to the putting camera");
            return;
        }
        if !putting && ball.total_spin == 0.0 {
            let discard = settings.monitors.sgo.discard_shots_without_spin;
            let outcome = if discard { "discarded" } else { "sent anyway" };
            logger.warn(format!("SGO: shot without spin {outcome}"));
            self.ctx
                .show_snackbar(format!("No spin was measured, shot {outcome}."), 4);
            if discard {
                return;
            }
        }
        let number = self.ctx.next_shot_number();
        let pretend = settings.open_connect.pretend_sgo;
        // The spin the unit was actually armed in: the Calculated fallback
        // is an estimate, the measured mode (0x11) a measurement.
        let spin_mode = self
            .lock()
            .unit
            .as_ref()
            .map(|unit| unit.spin)
            .unwrap_or(SpinMode::Calculated);
        let message = shot::message(number, pretend, ball, &metrics, &club, spin_mode);
        if self
            .event_tx
            .send(MonitorEvent::Shot(Box::new(message)))
            .is_err()
        {
            logger.error("SGO: shot dropped - nobody listens for monitor events");
        }
        // One info line per shot: how long after the unit's shot message the
        // app handed it to OpenConnect. Users report their delays with it.
        logger.info(format!(
            "SGO: shot #{number} sent {} ms after the shot",
            elapsed.as_millis()
        ));
        // Split packets: the ball went now, the club data still to come
        // follows as its own packet.
        let split = self.ctx.sends_split_packets();
        self.lock().last_shot = Some(LastShot {
            number,
            at: Instant::now(),
            split,
            ball: metrics,
            spin_mode,
        });
    }

    /// Club data that arrived for a shot already sent (no club wait). With
    /// split packets it is the shot's second packet: the simulator gets it
    /// and stores it with the shot. Without them the stored shot takes it
    /// and the simulator hears nothing more.
    fn attach_late_club(&self, mut club: ClubMetrics) {
        // Outside the window this is an old shot's data; it stays out of
        // both the record and the simulator.
        let Some(last) = self.lock().last_shot.clone() else {
            return;
        };
        if last.at.elapsed() > Duration::from_secs(4) {
            return;
        }
        let (pretend, target_angle) = {
            let settings = self.ctx.get_settings();
            (
                settings.open_connect.pretend_sgo,
                settings.monitors.sgo.target_angle(),
            )
        };
        shot::aim_club(&mut club, target_angle);
        if last.split {
            let Some(ball) = shot::ball_data(&last.ball) else {
                return;
            };
            let message = shot::message(
                last.number,
                pretend,
                ball,
                &last.ball,
                &club,
                last.spin_mode,
            )
            .club_only();
            if !message.is_club_only() {
                // Nothing of this club's was measured; there is no packet.
                return;
            }
            if self
                .event_tx
                .send(MonitorEvent::Shot(Box::new(message)))
                .is_err()
            {
                self.ctx
                    .logger
                    .error("SGO: club data dropped - nobody listens for monitor events");
            }
            return;
        }
        let Some(club_data) = shot::club_data_of(&club) else {
            return;
        };
        if self.ctx.attach_club_data(last.number, &club_data).is_some() {
            self.ctx.logger.info(format!(
                "SGO: club data of shot #{} stored - the shot was sent before it arrived",
                last.number
            ));
        }
    }
}

fn status_text(session: &Session) -> &'static str {
    if session.is_processing_shot() {
        return "CONNECTED, PROCESSING SHOT";
    }
    if session.is_aligning() {
        return "CONNECTED, ALIGNMENT";
    }
    if !session.is_armed() {
        return "CONNECTED, DISARMED";
    }
    match (session.ball(), session.state()) {
        (BallStatus::Ready, _) | (_, DeviceState::Ready) => "CONNECTED, READY",
        (BallStatus::Found, _) => "CONNECTED, BALL FOUND",
        (BallStatus::Missing, _) => "CONNECTED, PLACE BALL",
    }
}

/// The session's readiness and ball state for the generic app: the unit's
/// own ball report (`0x11/0x01`) says whether it sees a ball and whether it
/// is locked on one in the hitting area. The same mapping every sender takes
/// its values from ([`simulator_fields`]).
fn ball_wait_of(session: &Session) -> BallWait {
    BallWait {
        armed: session.is_armed(),
        processing: session.is_processing_shot(),
        ball: match session.ball() {
            BallStatus::Missing => BallState::Missing,
            BallStatus::Found => BallState::Found,
            BallStatus::Ready => BallState::Locked,
        },
        spot: None,
    }
}

#[derive(Clone)]
pub struct SgoMonitor {
    shared: Arc<Shared>,
    central: Arc<BleCentral>,
    /// Held while a connection is set up.
    connecting: Arc<AsyncMutex<()>>,
    /// Changes to abort a connection attempt.
    cancel: Arc<watch::Sender<u64>>,
}

impl SgoMonitor {
    pub fn new(services: MonitorServices) -> Self {
        let MonitorServices { ctx, event_tx } = services;
        Self {
            shared: Arc::new(Shared {
                ctx,
                event_tx,
                inner: Mutex::new(Inner {
                    armed: false,
                    aligning: false,
                    arm_requests: 0,
                    player: Player::default(),
                    // Whether to connect without being asked is up to the
                    // auto-connect setting, which can change later.
                    stay_connected: true,
                    retired: false,
                    status: MonitorStatus {
                        text: "DISCONNECTED".to_string(),
                        ..MonitorStatus::default()
                    },
                    commands: None,
                    unit: None,
                    last_shot: None,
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
        let found = match self
            .central
            .find_device(&filter::filter(), SCAN_WINDOW, cancelled)
            .await
        {
            Ok(Some(found)) => found,
            Ok(None) => {
                logger.debug("SGO: no unit found");
                return self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
            }
            Err(e) => {
                logger.error(format!("SGO: {e:#}"));
                return self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
            }
        };
        let peripheral = found.peripheral.clone();
        let result = tokio::select! {
            result = self.set_up(found) => result,
            _ = cancel.changed() => Err(anyhow!("cancelled")),
        };
        if let Err(e) = result {
            logger.warn(format!("SGO: not connected - {e:#}"));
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
        let settings = shared.ctx.get_settings();
        let model = resolve_model(&settings, filter::advertised_model(&properties));
        logger.info(format!(
            "SGO: connecting to a {} ({strength:?})",
            model.name()
        ));
        let codes: Vec<_> = properties
            .manufacturer_data
            .iter()
            .map(|(id, data)| format!("{id:04x}:{}", hex::encode(data)))
            .collect();
        logger.debug(format!("SGO: advertised model data {codes:?}"));
        // What the winning advertisement itself carried: no addresses, only
        // the signal and whether the unit advertised the GATT service UUID.
        logger.debug(format!(
            "SGO: advertisement: rssi {}, service UUID advertised: {}",
            properties
                .rssi
                .map_or_else(|| "unknown".to_string(), |r| format!("{r} dBm")),
            if properties.services.contains(&protocol::SERVICE) {
                "yes"
            } else {
                "no"
            },
        ));
        self.set_text(
            MonitorLinkState::Connecting,
            format!("CONNECTING: {}", model.name()),
        );
        open_link(&peripheral, &filter::REQUIRED, logger).await?;
        self.set_text(MonitorLinkState::Connecting, "SETTING UP CONNECTION");

        let command = characteristic(&peripheral, protocol::COMMAND)?;
        let event = characteristic(&peripheral, protocol::EVENT)?;
        let firmware = read_firmware(&peripheral)
            .await
            .inspect_err(|e| logger.warn(format!("SGO: firmware unknown - {e:#}")))
            .unwrap_or_default();
        let version = firmware
            .launch_monitor
            .map_or_else(String::new, |v| v.to_string());
        logger.info(format!("SGO: firmware {version:?}"));

        // Open the stream first so that no early message is missed.
        let notifications = timeout(READ_TIMEOUT, peripheral.notifications())
            .await
            .context("timed out opening the notification stream")??;
        subscribe(&peripheral, &event).await?;

        let session = Session::new(
            model,
            firmware.launch_monitor,
            shared.desired(),
            Instant::now(),
        );
        shared.set_unit(Some(ConnectedUnit {
            model,
            firmware: version.clone(),
            os_version: String::new(),
            spin: session.spin_mode(),
            waiting: false,
            ball: BallStatus::Missing,
            ball_position: None,
            aligning: false,
            stick: None,
        }));
        shared.set_status(|status| {
            status.firmware = version;
            status.rssi = properties.rssi.map_or_else(String::new, |r| r.to_string());
        });
        let (commands_tx, commands) = mpsc::unbounded_channel();
        shared.lock().commands = Some(commands_tx);
        let link = Link {
            peripheral,
            command,
            event,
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
                .error("SGO: the connection did not close in time");
        }
    }
}

fn resolve_model(settings: &AppSettings, advertised: Model) -> Model {
    settings.monitors.sgo.model.resolve(advertised)
}

fn characteristic(p: &Peripheral, uuid: Uuid) -> Result<Characteristic> {
    p.characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| anyhow!("the unit has no characteristic {uuid}"))
}

async fn read_firmware(p: &Peripheral) -> Result<Firmware> {
    let firmware = characteristic(p, protocol::FIRMWARE)?;
    let json = timeout(READ_TIMEOUT, p.read(&firmware))
        .await
        .context("timed out reading it")??;
    Ok(Firmware::parse(&json))
}

impl LaunchMonitor for SgoMonitor {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Sgo
    }

    fn capabilities(&self) -> &'static MonitorCapabilities {
        &CAPS
    }

    fn status(&self) -> MonitorStatus {
        let mut status = self.shared.lock().status.clone();
        // Signed in and set up: the sign-in and setup phases have their own
        // status lines in this driver.
        status.ready = crate::launch_monitor::text_session_ready(status.link, &status.text);
        status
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

    /// The unit accepts one connection at a time. Staying disconnected until
    /// the user connects again leaves it free for the phone app.
    fn disconnect(&self) -> MonitorFuture {
        {
            let mut inner = self.shared.lock();
            inner.stay_connected = false;
            inner.armed = false;
            inner.aligning = false;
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

    /// Round end, simulator gone or user Disconnect
    /// ([`MonitorCommand::CancelPendingArm`]): the desired state stops the
    /// unit being armed again once it goes idle, and a unit that still
    /// believes it is armed walks back to disarmed.
    fn cancel_pending_arm(&self) -> MonitorFuture {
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
        let this = self.clone();
        Box::pin(async move {
            this.shared.update_unit();
        })
    }

    fn sync_player(&self, club: &str, handed: &str) {
        {
            let mut inner = self.shared.lock();
            if let Some(handed) = Handed::from_simulator(handed) {
                inner.player.handed = handed;
            }
            if !club.is_empty() {
                match Club::from_simulator(club) {
                    Some(club) => inner.player.club = Some(club),
                    None => self
                        .shared
                        .ctx
                        .logger
                        .debug(format!("SGO: unknown club {club:?}")),
                }
            }
        }
        self.shared.update_unit();
    }

    fn extension_command(&self, command: MonitorExtension) -> Result<MonitorFuture, MonitorError> {
        let Some(Align(on)) = command.downcast_ref() else {
            return Err(MonitorError::Unsupported("another monitor's command"));
        };
        self.shared.lock().aligning = *on;
        Ok(self.deferred_update())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl SgoMonitor {
    fn deferred_update(&self) -> MonitorFuture {
        let shared = Arc::clone(&self.shared);
        Box::pin(async move { shared.update_unit() })
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::fixtures;
    use super::super::settings::{HandSelection, SpinSource};
    use super::*;
    use crate::launch_monitor::sgo::protocol::SpinMode;
    use crate::launch_monitor::ChargeState;
    use crate::state::UiState;
    use std::path::PathBuf;
    use tokio::sync::mpsc::UnboundedReceiver;

    struct Fixture {
        dir: PathBuf,
        ctx: SharedContext,
        monitor: SgoMonitor,
        events: UnboundedReceiver<MonitorEvent>,
    }

    impl Fixture {
        fn new() -> Self {
            let temp_guard = crate::testdirs::TempDirGuard::new("sgo-test");
            let dir = temp_guard.path().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let (cmd_tx, _) = mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
            // These tests pin the merged-packet behaviour: the shot waits
            // for its club data. The no-wait and split modes have their own
            // tests, which turn this off.
            ctx.update_settings(|s| s.open_connect.wait_for_club_data = true);
            let (event_tx, events) = mpsc::unbounded_channel();
            let monitor = SgoMonitor::new(MonitorServices {
                ctx: ctx.clone(),
                event_tx,
            });
            Self {
                dir,
                ctx,
                monitor,
                events,
            }
        }

        /// Run a shot through a session and the driver; the message sent.
        fn shot(&mut self, frame: &[u8]) -> Option<crate::open_connect::OpenConnectApiMessage> {
            let shared = &self.monitor.shared;
            let now = Instant::now();
            let mut session = Session::new(Model::Home, None, shared.desired(), now);
            let mut outputs = session.on_notification(frame, now);
            outputs.extend(session.on_notification(&fixtures::home_club(), now));
            for output in outputs {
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
            // The logger and the shot-store worker write asynchronously:
            // flush and drain before the folder goes, or their writes land
            // in /tmp afterwards.
            self.ctx.logger.flush_now();
            self.ctx.drain_shot_store();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn shots_reach_the_backend_in_simulator_form() {
        let mut f = Fixture::new();
        let shot = f.shot(&fixtures::shot(0)).expect("sent");
        let ball = shot.ball_data.unwrap();
        assert_eq!((ball.speed, ball.total_spin), (111.8, 6000.0));
        assert_eq!(ball.spin_axis, -5.0);
        let club = shot.club_data.unwrap();
        assert_eq!((club.speed, club.path), (0.0, Some(3.1)));

        // No ball speed: a misread.
        let mut misread = fixtures::shot(1);
        misread[2] = 0;
        assert!(f.shot(&misread).is_none());
    }

    /// The Home recording of 2026-12-18 22:10:08-22:11:06 (garage run,
    /// shots #8-10, `appLog-20261218-230604.log` lines 3530-3690): the
    /// unit's frames in the order they arrived, split at the three shots.
    /// The app's own writes (the 0x81 arm/re-arm and the 0x83/0x87 polls,
    /// every few seconds) go the other way; the session queues them itself.
    /// The unit's `71` clock frames (~every 3 s, ignored by the driver) and
    /// the `11 10` spin answer are not readiness either, so they are not
    /// here. Nothing in these frames is personal: counters, ball positions
    /// in millimetres, device states. The run had no club wait (the shot
    /// went out at once, "sent 0 ms after the shot"), which is what the
    /// session below is set to.
    const HOME_SHOT8_APPROACH: &[&str] = &[
        // 22:10:09-12: no ball, found out of the area, locked on; the unit
        // says Ready; the lock repeats.
        "1101060000000000000000000000000000",
        "1101070001601400009f0300003eddffff",
        "110108010161150000800200000cddffff",
        "110309040406070001",
        "11010a010161150000800200000cddffff",
    ];
    const HOME_SHOT8_REPLACED: &[&str] = &[
        // 22:10:14-18: the ball was lifted (no ball, Detecting) and placed
        // again: Found, Ready, Ready; the unit says Ready.
        "11010b0000000000000000000000000000",
        "11030c030306070001",
        "11010d00016b000000eff9ffff7addffff",
        "11010e01019f0000009ff9ffff0addffff",
        "11010f01019f0000009ff9ffff0addffff",
        "110310040406070001",
    ];
    const HOME_SHOT8_FIRE: &[&str] = &[
        // 22:10:19-21: the shot, three times as the Home sends it; the club
        // data the unit could not track (every field invalid), three times.
        "1102379e053e07d8ffef011a0e90012401",
        "1102379e053e07d8ffef011a0e90012401",
        "1102379e053e07d8ffef011a0e90012401",
        "110700ffffffffffffffff",
        "110700ffffffffffffffff",
        "110700ffffffffffffffff",
    ];
    const HOME_SHOT9_APPROACH: &[&str] = &[
        // 22:10:22-33 (after the app's re-arm write at 22:10:21): no ball,
        // found, Detecting, no ball, found, locked; the unit says Shot,
        // then the ball is lifted and placed again: locked, Ready x3.
        "1101110000000000000000000000000000",
        "1101120001212affffb0adffff1be3ffff",
        "110313030306070001",
        "1101140000000000000000000000000000",
        "11011500014df9ffffefe3ffff76ddffff",
        "110116010138ffffff9cebffff9fddffff",
        "110317050506070001",
        "1101180000000000000000000000000000",
        "110119000112fffffffb010000d8ddffff",
        "11011a01014dffffff67010000d1ddffff",
        "11011b01014dffffff67010000d1ddffff",
        "11031c040406070001",
        "11011d01014dffffff67010000d1ddffff",
        "11011e01014dffffff67010000d1ddffff",
    ];
    const HOME_SHOT9_FIRE: &[&str] = &[
        // 22:10:34-36: the shot, three times; the unit says Done; the club
        // data, untracked, three times.
        "110237490a15085cffcd1604f85d150af8",
        "110237490a15085cffcd1604f85d150af8",
        "110237490a15085cffcd1604f85d150af8",
        "11031f060606070001",
        "110700ffffffffffffffff",
        "110700ffffffffffffffff",
        "110700ffffffffffffffff",
    ];
    const HOME_SHOT10_APPROACH: &[&str] = &[
        // 22:10:36-22:11:00 (after the app's re-arm write at 22:10:36): a
        // long wait for the ball - no ball, found blips, Detecting - then
        // the battery, a found, a lock, the ball lifted once more, and the
        // lock held through five reports and two Ready states.
        "1101200000000000000000000000000000",
        "1101210001ed330000c7ddffff10dbffff",
        "110122000123f2ffff49caffffd7dcffff",
        "110323030306070001",
        "1101240000000000000000000000000000",
        "1101250000000000000000000000000000",
        "110326030306070001",
        "1101270000000000000000000000000000",
        "1101280000000000000000000000000000",
        "110329030306070001",
        "11012a0000000000000000000000000000",
        "11012b0000000000000000000000000000",
        "11032c030306070001",
        "915e01",
        "11012d0001da05000035fbffff51ddffff",
        "11012e0101a0090000cff4ffff00ddffff",
        "11012f0000000000000000000000000000",
        "11013000010c0e00003ff3ffff98dcffff",
        "1101310101920e0000daf2ffff67dcffff",
        "110332040406070001",
        "1101330101920e0000daf2ffff67dcffff",
        "1101340101920e0000daf2ffff67dcffff",
        "110335040406070001",
        "1101360101920e0000daf2ffff67dcffff",
    ];
    const HOME_SHOT10_FIRE: &[&str] = &[
        // 22:11:01-04: the shot, three times; the club data, untracked,
        // three times; the unit says idle; no ball yet.
        "110237e809ea05ae001f1406f8db12fbf8",
        "110237e809ea05ae001f1406f8db12fbf8",
        "110237e809ea05ae001f1406f8db12fbf8",
        "110700ffffffffffffffff",
        "110700ffffffffffffffff",
        "110700ffffffffffffffff",
        "110337000006070001",
        "1101380000000000000000000000000000",
    ];
    const HOME_SHOT10_NEXT: &[&str] = &[
        // 22:11:06: the next ball is already locked.
        "11013901011d010000ace9ffffd8ddffff",
    ];

    /// The Home recording replayed: the ball reports around all three shots
    /// drive the simulator's ready/ball fields in both field modes. The shot
    /// went out at once (the run had no club wait), so the session is ready
    /// again right after it, ball forgotten; the untracked club data that
    /// follows is late and changes nothing.
    #[test]
    fn the_recorded_home_cycles_drive_the_simulator_fields() {
        use crate::launch_monitor::{simulator_fields, StatusFields};
        let f = Fixture::new();
        let shared = &f.monitor.shared;
        let now = Instant::now();
        let mut session = Session::new(
            Model::Home,
            Some(protocol::Version(1, 10, 29)),
            Desired {
                armed: true,
                aligning: false,
                arm_requests: 1,
                club: Some(Club::Iron(7)),
                handed: Handed::Right,
                spin: SpinMode::Measured,
                // As recorded: the shot goes out at once.
                wait_for_club: false,
            },
            now,
        );
        assert!(session.is_armed(), "the app armed it");
        let ready = |mode: StatusFields| {
            let wait = f.ctx.snapshot().ball_wait;
            simulator_fields(&wait, mode)
        };
        // A macro, not a closure: the borrow of the session lasts one feed.
        macro_rules! feed {
            ($frames:expr) => {
                for frame in $frames {
                    let frame = hex::decode(*frame).expect("a recorded frame");
                    for output in session.on_notification(&frame, now) {
                        shared.handle(output);
                    }
                    shared.session_changed(&session);
                }
            };
        }

        // Shot #8: no ball, found out of the area, locked on - ready with
        // the ball key; the ball was lifted and placed again: locked once
        // more; then the shot: out at once, ball forgotten, ready for the
        // next, the late untracked club data changing nothing.
        feed!(HOME_SHOT8_APPROACH);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(true)));
        assert_eq!(ready(StatusFields::ReadyOnly), (true, None));
        feed!(HOME_SHOT8_REPLACED);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(true)));
        feed!(HOME_SHOT8_FIRE);
        assert!(!session.is_processing_shot(), "the shot went at once");
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(false)));
        assert_eq!(ready(StatusFields::ReadyOnly), (false, None));

        // Shot #9: the same shape - locked before, ready without the ball
        // after.
        feed!(HOME_SHOT9_APPROACH);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(true)));
        feed!(HOME_SHOT9_FIRE);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(false)));

        // Shot #10: a long wait for the ball - every report of it says
        // ready, no ball - then found, locked, lifted once, locked through
        // the shot, and the next ball already locked at the end.
        for i in 0..13 {
            feed!(&HOME_SHOT10_APPROACH[i..i + 1]);
            assert_eq!(
                ready(StatusFields::ReadyAndBall),
                (true, Some(false)),
                "frame {i}"
            );
        }
        feed!(&HOME_SHOT10_APPROACH[13..]);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(true)));
        feed!(HOME_SHOT10_FIRE);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(false)));
        feed!(HOME_SHOT10_NEXT);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(true)));
    }

    /// Not in the recording (that run had no club wait): the club-wait
    /// setting the app supports holds the shot, so the session processes it
    /// and stays not ready until the club data flushes it. The recorded shot
    /// #8 and its untracked club data, in a session that holds them.
    #[test]
    fn a_held_shot_is_not_ready_until_its_club_data() {
        use crate::launch_monitor::{simulator_fields, StatusFields};
        let f = Fixture::new();
        let shared = &f.monitor.shared;
        let now = Instant::now();
        let mut session = Session::new(
            Model::Home,
            Some(protocol::Version(1, 10, 29)),
            Desired {
                armed: true,
                aligning: false,
                arm_requests: 1,
                club: Some(Club::Iron(7)),
                handed: Handed::Right,
                spin: SpinMode::Measured,
                wait_for_club: true,
            },
            now,
        );
        let ready = |mode: StatusFields| {
            let wait = f.ctx.snapshot().ball_wait;
            simulator_fields(&wait, mode)
        };
        macro_rules! feed {
            ($frames:expr) => {
                for frame in $frames {
                    let frame = hex::decode(*frame).expect("a recorded frame");
                    for output in session.on_notification(&frame, now) {
                        shared.handle(output);
                    }
                    shared.session_changed(&session);
                }
            };
        }
        feed!(&["110108010161150000800200000cddffff"]);
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(true)));
        // The shot: held for its club data, so processing; not ready.
        feed!(&["1102379e053e07d8ffef011a0e90012401"]);
        assert!(session.is_processing_shot());
        assert_eq!(ready(StatusFields::ReadyAndBall), (false, Some(false)));
        assert_eq!(ready(StatusFields::ReadyOnly), (false, None));
        // The club data flushes it: ready again, no ball.
        feed!(&["110700ffffffffffffffff"]);
        assert!(!session.is_processing_shot());
        assert_eq!(ready(StatusFields::ReadyAndBall), (true, Some(false)));

        // The link going down clears it: not ready, no ball.
        shared.link_closed();
        assert_eq!(ready(StatusFields::ReadyAndBall), (false, Some(false)));
        assert_eq!(ready(StatusFields::ReadyOnly), (false, None));
    }

    /// No club wait (the default) and no split packets: the shot goes out at
    /// once without club data; the club data that follows updates the stored
    /// shot and reaches no second packet.
    /// A fresh Square session already has a ball state (no ball), never
    /// "unknown": it is not ready until the ball is locked.
    #[tokio::test]
    async fn a_fresh_square_session_has_no_ball_not_unknown() {
        let f = Fixture::new();
        let session = Session::new(
            Model::Home,
            None,
            f.monitor.shared.desired(),
            Instant::now(),
        );
        assert_eq!(ball_wait_of(&session).ball, BallState::Missing);
    }

    #[tokio::test]
    async fn without_waiting_the_shot_goes_at_once_and_late_club_stays_local() {
        let mut f = Fixture::new();
        let ctx = f.monitor.shared.ctx.clone();
        ctx.update_settings(|s| s.open_connect.wait_for_club_data = false);
        let shared = &f.monitor.shared;
        let now = Instant::now();
        let mut session = Session::new(Model::Home, None, shared.desired(), now);

        // The shot event alone: out at once, without club data.
        let outputs = session.on_notification(&fixtures::shot(0), now);
        assert!(matches!(
            outputs[..],
            [Output::Shot(ball, club, _)] if ball.speed.is_some() && club.is_empty()
        ));
        for output in outputs {
            shared.handle(output);
        }
        let message = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(message)) => *message,
            other => panic!("one shot: {other:?}"),
        };
        assert!(message.club_data.is_none(), "no club data in the packet");

        // The backend stores it; then the club data follows.
        ctx.record_shot(crate::open_connect::shot_record_from_msg(
            &message,
            &ctx,
            crate::open_connect::RESULT_SUCCESS,
        ));
        let outputs = session.on_notification(&fixtures::home_club(), now);
        assert!(matches!(outputs[..], [Output::LateClub(_)]));
        for output in outputs {
            shared.handle(output);
        }
        assert!(
            f.events.try_recv().is_err(),
            "the simulator hears nothing more"
        );
        ctx.drain_shot_store();
        let stored = crate::shot_store::load_shots(&ctx.shots_dir())
            .into_iter()
            .find(|s| s.shot.shot_number == message.shot_number)
            .expect("the shot is stored");
        assert_eq!(stored.shot.club_path, Some(3.1));
    }

    /// Split packets: the ball goes at once, and the club data that follows
    /// is the shot's second packet — the simulator gets it.
    #[tokio::test]
    async fn split_packets_send_the_ball_at_once_and_the_club_after() {
        let mut f = Fixture::new();
        let ctx = f.monitor.shared.ctx.clone();
        ctx.update_settings(|s| s.open_connect.wait_for_club_data = false);
        ctx.update_ui(|ui| {
            ui.simulator = Some(crate::open_connect::SimulatorTarget {
                simulator: crate::open_connect::FoundSimulator::GsPro,
                label: "GSPro".to_string(),
                addr: "127.0.0.1".to_string(),
                port: 921,
                owner_pid: 0,
            })
        });
        let shared = &f.monitor.shared;
        let now = Instant::now();
        let mut session = Session::new(Model::Home, None, shared.desired(), now);

        let outputs = session.on_notification(&fixtures::shot(0), now);
        assert!(matches!(
            outputs[..],
            [Output::Shot(ball, club, _)] if ball.speed.is_some() && club.is_empty()
        ));
        for output in outputs {
            shared.handle(output);
        }
        let first = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(message)) => *message,
            other => panic!("one shot: {other:?}"),
        };
        assert!(first.club_data.is_none());

        // The club data arrives as a club-only second packet, with the
        // same shot number.
        let outputs = session.on_notification(&fixtures::home_club(), now);
        assert!(matches!(outputs[..], [Output::LateClub(_)]));
        for output in outputs {
            shared.handle(output);
        }
        let second = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(message)) => *message,
            other => panic!("the club packet: {other:?}"),
        };
        assert!(second.is_club_only());
        assert_eq!(second.shot_number, first.shot_number);
        assert_eq!(second.club_data.unwrap().path, Some(3.1));
    }

    #[tokio::test]
    async fn shots_are_corrected_for_the_alignment() {
        let mut f = Fixture::new();
        let ctx = f.monitor.shared.ctx.clone();
        ctx.update_settings(|s| s.monitors.sgo.target_angle = -1.5);
        let [straight, ..] = fixtures::home_driver_shots();
        let shot = f.shot(&straight).expect("sent");
        let ball = shot.ball_data.unwrap();
        assert_eq!((ball.hla, ball.vla, ball.spin_axis), (1.91, 21.48, 14.47));
        assert_eq!(shot.club_data.unwrap().path, Some(4.6));
    }

    #[tokio::test]
    async fn alignment_is_a_command_of_its_own() {
        let f = Fixture::new();
        let align = |on| {
            f.monitor
                .extension_command(MonitorExtension::new(Align(on)))
        };
        drop(align(true).unwrap());
        assert!(f.monitor.shared.desired().aligning);
        drop(align(false).unwrap());
        assert!(!f.monitor.shared.desired().aligning);
        drop(align(true).unwrap());
        f.monitor.disconnect().await;
        assert!(!f.monitor.shared.desired().aligning);
        let other = MonitorExtension::new("other");
        assert!(f.monitor.extension_command(other).is_err());
    }

    #[tokio::test]
    async fn shots_without_spin_follow_the_setting_but_putts_always_count() {
        let mut f = Fixture::new();
        let mut spinless = fixtures::shot(0);
        spinless[9..].fill(0);
        assert!(f.shot(&spinless).is_some());

        let ctx = f.monitor.shared.ctx.clone();
        ctx.update_settings(|s| s.monitors.sgo.discard_shots_without_spin = true);
        assert!(f.shot(&spinless).is_none());
        ctx.set_gspro_club("PT");
        assert!(f.shot(&spinless).is_some());
        ctx.set_putting_enabled(true);
        assert!(f.shot(&spinless).is_none(), "the camera reports it");
    }

    #[tokio::test]
    async fn commands_before_the_connection_shape_its_start() {
        let f = Fixture::new();
        let (monitor, shared) = (&f.monitor, &f.monitor.shared);
        assert_eq!(shared.desired().club, Some(DEFAULT_CLUB));
        monitor.sync_player("PT", "LEFT");
        monitor.sync_player("??", "");
        drop(monitor.arm(ArmIntent::Simulator));
        shared.ctx.update_settings(|s| {
            s.monitors.sgo.spin_source = SpinSource::Calculated;
        });
        let desired = shared.desired();
        assert_eq!(
            desired,
            Desired {
                armed: true,
                aligning: false,
                arm_requests: 0,
                club: Some(Club::Putter),
                handed: Handed::Left,
                spin: SpinMode::Calculated,
                // The fixture pins the merged-packet behaviour.
                wait_for_club: true,
            }
        );
        drop(monitor.arm(ArmIntent::User));
        assert_eq!(shared.desired().arm_requests, 1);

        shared.ctx.update_settings(|s| {
            s.monitors.sgo.send_club_selection = false;
        });
        assert_eq!(shared.desired().club, None);
        monitor.disconnect().await;
        assert!(!shared.desired().armed);
        assert!(!shared.lock().stay_connected, "until the user connects");
    }

    #[tokio::test]
    async fn the_hand_setting_overrides_what_the_simulator_reports() {
        let f = Fixture::new();
        let shared = &f.monitor.shared;
        f.monitor.sync_player("PT", "RIGHT");
        assert_eq!(shared.desired().handed, Handed::Right);

        shared.ctx.update_settings(|s| {
            s.monitors.sgo.hand = HandSelection::Left;
        });
        assert_eq!(shared.desired().handed, Handed::Left, "the override wins");

        // Back to the simulator's hand, which it last reported as right.
        shared.ctx.update_settings(|s| {
            s.monitors.sgo.hand = HandSelection::FollowSimulator;
        });
        assert_eq!(shared.desired().handed, Handed::Right);

        // The override holds when the simulator says nothing either.
        shared.ctx.update_settings(|s| {
            s.monitors.sgo.hand = HandSelection::Left;
        });
        f.monitor.sync_player("", "");
        assert_eq!(shared.desired().handed, Handed::Left);
    }

    #[tokio::test]
    async fn a_monitor_that_was_shut_down_never_connects_again() {
        let mut f = Fixture::new();
        f.monitor.shutdown().await;
        while f.events.try_recv().is_ok() {}
        f.monitor.connect().await;
        assert!(f.events.try_recv().is_err(), "does not even start looking");
        let background = tokio::time::timeout(Duration::from_secs(2), async {
            f.monitor.start_background_tasks();
            while Arc::strong_count(&f.monitor.shared) > 1 {
                sleep(Duration::from_millis(10)).await;
            }
        });
        background.await.expect("the reconnect loop ends");
    }

    #[tokio::test]
    async fn status_follows_the_session() {
        let mut f = Fixture::new();
        let shared = Arc::clone(&f.monitor.shared);
        shared.set_unit(Some(ConnectedUnit {
            model: Model::Home,
            firmware: "1.8.23".into(),
            os_version: String::new(),
            spin: SpinMode::Calculated,
            waiting: false,
            ball: BallStatus::Missing,
            ball_position: None,
            aligning: false,
            stick: None,
        }));
        let now = Instant::now();
        let mut session = Session::new(Model::Home, None, shared.desired(), now);
        let text = |session: &Session| {
            shared.session_changed(session);
            f.monitor.status().text
        };
        assert_eq!(text(&session), "CONNECTED, DISARMED");
        drop(f.monitor.arm(ArmIntent::User));
        session.set_desired(shared.desired());
        assert_eq!(text(&session), "CONNECTED, PLACE BALL");
        session.on_notification(&[0x11, 1, 0, 1, 1], now);
        assert_eq!(text(&session), "CONNECTED, READY");
        session.on_notification(&[0x11, 0x10, 0, 1, 2], now);
        session.on_notification(&fixtures::shot(0), now);
        assert_eq!(text(&session), "CONNECTED, PROCESSING SHOT");

        let unit = |ui: &UiState| {
            let state = ui.monitor_state.get::<SgoState>();
            state.and_then(|s| s.unit.clone())
        };
        let shown = shared.ctx.read_ui(unit).expect("connected");
        assert_eq!(shown.os_version, "1.2");
        assert_eq!(shown.spin, SpinMode::Measured);
        shared.handle(Output::Battery(80, ChargeState::Charging));
        assert_eq!(f.monitor.status().battery, "80%");
        assert_eq!(f.monitor.status().charging, ChargeState::Charging);

        shared.link_closed();
        assert!(shared.ctx.read_ui(unit).is_none());
        let status = f.monitor.status();
        assert_eq!(status.link, MonitorLinkState::Disconnected);
        assert!(!status.armed && status.battery.is_empty());
        assert_eq!(
            status.charging,
            ChargeState::Unknown,
            "the charging state goes with the battery"
        );
        let last = std::iter::from_fn(|| f.events.try_recv().ok()).last();
        assert!(
            matches!(last, Some(MonitorEvent::StatusChanged(s)) if s == status),
            "the backend is told"
        );
    }
}
