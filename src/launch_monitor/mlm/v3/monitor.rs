//! The MLM2XPRO driver: connection management behind [`LaunchMonitor`].

use super::ball::AlgoMode;
use super::filter;
use super::identity::V3Identity;
use super::lan::{self, LanPorts};
use super::link::{characteristic, subscribe, Characteristics, Link, LinkCommand};
use super::mode::ConnectionMode;
use super::protocol::{self, ShotParameters};
use super::session::{Desired, Output, Session, SessionInfo};
use super::shot;
use super::state::{ConnectedUnit, Mlm2xProState};
use super::trace::{structural_mask, AttemptOutcome, TraceLog, TAG_BLE, TAG_USB, TAG_WIFI};
use super::usb;
use super::wifi;
use crate::ble::{close_link, open_link, BleCentral, FoundDevice};
use crate::launch_monitor::mlm::auto;
use crate::launch_monitor::mlm::bootstrap;
use crate::launch_monitor::mlm::ids;
use crate::launch_monitor::mlm::link_quality::{
    LinkQualityMonitor, LinkTransport, UnstableVerdict,
};
use crate::launch_monitor::mlm::usb_link_info;
use crate::launch_monitor::mlm2pro::alignment;
use crate::launch_monitor::mlm2pro::{
    Mlm2ProCommand, Mlm2ProContext, Mlm2ProView, LM_STATUS_CONNECTED,
};
use crate::launch_monitor::{
    ArmIntent, ChargeState, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities, MonitorCommand,
    MonitorError, MonitorEvent, MonitorExtension, MonitorFuture, MonitorLinkState, MonitorServices,
    MonitorStatus, TransportKind,
};
use crate::logger::LogLevel;
use crate::open_connect::normalize_club_code;
use crate::settings::RapsodoModel;
use crate::state::{SharedContext, SimulatorPhase};
use crate::video::{CameraSpec, LiveStreamInfo, LiveVideoSource};
use anyhow::{anyhow, Context, Result};
use btleplug::api::{Characteristic, Peripheral as _};
use btleplug::platform::Peripheral;
use serde_json::Value;
use std::any::Any;
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::sync::{oneshot, watch, Mutex as AsyncMutex};
use tokio::time::{sleep, timeout, Duration};

const SCAN_WINDOW: Duration = Duration::from_secs(12);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(12);
const MIN_RECONNECT_INTERVAL_SECS: u64 = 3;
const RECONNECT_BACKOFF_BASE: Duration = Duration::from_secs(3);
const RECONNECT_BACKOFF_CAP: Duration = Duration::from_secs(30);
/// A connection that stays healthy this long clears the reconnect streak.
const HEALTHY_RESET_AFTER: Duration = Duration::from_secs(60);
/// After an unexpected drop, skip CoAP re-provisioning for this long so a
/// transient drop never resets the unit's RDC server.
const REPROVISION_COOLDOWN: Duration = Duration::from_secs(60);

/// Tracks unexpected link losses for reconnect back-off, CoAP suppression,
/// and stale-session cleanup on the next connection.
#[derive(Debug, Default, Clone)]
struct ReconnectState {
    streak: u32,
    /// Consecutive connect attempts that found no link at all — the USB cable
    /// case, where there is no loss to count: the same back-off governs them
    /// so a missing cable neither polls the log nor the reconnect loop every
    /// ten seconds forever.
    attempt_streak: u32,
    last_lost_at: Option<Instant>,
    last_lost_in_session: bool,
    connected_since: Option<Instant>,
}

impl ReconnectState {
    fn backoff_delay(&self) -> Duration {
        let streak = self.streak.max(self.attempt_streak);
        if streak == 0 {
            return Duration::ZERO;
        }
        let shift = streak.saturating_sub(1).min(10);
        let secs = RECONNECT_BACKOFF_BASE
            .as_secs()
            .saturating_mul(1u64 << shift);
        Duration::from_secs(secs.min(RECONNECT_BACKOFF_CAP.as_secs()))
    }

    /// A connect attempt that found no link: the count the back-off and the
    /// rate-limited log line read.
    fn note_failed_attempt(&mut self) -> u32 {
        self.attempt_streak = self.attempt_streak.saturating_add(1);
        self.attempt_streak
    }

    /// Whether a CoAP re-provision right now would run too soon after a
    /// drop: within [`REPROVISION_COOLDOWN`] of the last one. The window
    /// alone — not the streak — is the rule: a unit that genuinely needs
    /// re-provisioning must get it once the drop is old enough, however
    /// many attempts followed it.
    fn suppress_reprovision(&self, now: Instant) -> bool {
        self.last_lost_at
            .is_some_and(|at| now.saturating_duration_since(at) < REPROVISION_COOLDOWN)
    }

    fn note_connected(&mut self, now: Instant) {
        if self.connected_since.is_none() {
            self.connected_since = Some(now);
        }
        self.attempt_streak = 0;
    }

    fn note_healthy_tick(&mut self, now: Instant) {
        if self
            .connected_since
            .is_some_and(|at| now.saturating_duration_since(at) >= HEALTHY_RESET_AFTER)
        {
            self.streak = 0;
            self.attempt_streak = 0;
        }
    }

    fn note_link_lost(&mut self, now: Instant, was_in_session: bool) {
        if self
            .connected_since
            .is_some_and(|at| now.saturating_duration_since(at) >= HEALTHY_RESET_AFTER)
        {
            self.streak = 0;
        }
        self.connected_since = None;
        self.streak = self.streak.saturating_add(1);
        self.last_lost_at = Some(now);
        self.last_lost_in_session = was_in_session;
    }

    fn note_reconnect_failure(&mut self) {
        if self.streak > 0 {
            self.streak = self.streak.saturating_add(1);
        }
    }

    fn note_link_stopped(&mut self) {
        self.streak = 0;
        self.attempt_streak = 0;
        self.last_lost_at = None;
        self.last_lost_in_session = false;
        self.connected_since = None;
    }

    fn note_user_connect(&mut self) {
        self.streak = 0;
        self.attempt_streak = 0;
        self.last_lost_at = None;
        self.connected_since = None;
    }

    fn take_stale_session_end(&mut self) -> bool {
        std::mem::take(&mut self.last_lost_in_session)
    }
}

/// The LAN banner while the unit has not taken the authentication yet.
pub const LAN_SIGNING_IN: &str = "CONNECTING, SIGNING IN";

/// The saved link profile for the unit's serial, once the serial is known.
fn cached_profile(
    link_cache: &BTreeMap<String, crate::launch_monitor::mlm::profile::LinkProfile>,
    serial: Option<&str>,
) -> Option<crate::launch_monitor::mlm::profile::LinkProfile> {
    serial.and_then(|s| link_cache.get(s)).cloned()
}

/// The Bluetooth walk's forms: the LAN's one list (`lan::auth_commands`),
/// built from the unit's saved profile — the cloud profile's keys first,
/// the factory null licence's after. Without a complete saved profile the
/// factory null licence's forms stand in for them: a unit still on its
/// factory keys signs in with those, and the session stops only when every
/// form has been refused (or, if the factory licence itself cannot be
/// decoded, at once, logged-only with no popup).
fn ble_auth_forms(
    link_cache: &BTreeMap<String, crate::launch_monitor::mlm::profile::LinkProfile>,
    serial: Option<&str>,
) -> Vec<super::session::AuthForm> {
    let profile = cached_profile(link_cache, serial).filter(|p| p.is_complete());
    lan::auth_commands(profile.as_ref())
        .into_iter()
        .map(|command| super::session::AuthForm {
            data: command.data,
            key: command.key,
            label: command.variant.label(),
            key_label: command.variant.key_label(),
        })
        .collect()
}

/// Store an address the run learned, with the transport it came from, so a
/// later attempt only reuses it on that transport.
fn remember_address(inner: &mut Inner, ip: &str, transport: ConnectionMode) {
    inner.remembered_ip = Some(ip.to_string());
    inner.remembered_transport = Some(transport);
}

/// Returned by `provision_and_connect` when no Wi-Fi network is saved yet,
/// after the user-visible Wi-Fi setup banner and snackbar have been raised.
#[derive(Debug)]
struct WifiNotConfigured;

impl std::fmt::Display for WifiNotConfigured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "no Wi-Fi network is configured: enter the network name and password in Settings first",
        )
    }
}

impl std::error::Error for WifiNotConfigured {}

/// Returned by `provision_and_connect` when the unit refused the Wi-Fi join.
/// The caller shows [`WifiJoinRefused::advice`] as the status and a snackbar.
#[derive(Debug)]
struct WifiJoinRefused {
    code: i32,
}

impl WifiJoinRefused {
    /// What the user is told: the app's advice for the unit's code.
    fn advice(&self) -> &'static str {
        wifi::JoinOutcome::advice(self.code)
    }
}

impl std::fmt::Display for WifiJoinRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the unit refused the Wi-Fi join (code {}: {}). {}",
            self.code,
            protocol::error_text(self.code),
            self.advice()
        )
    }
}

impl std::error::Error for WifiJoinRefused {}

/// The remembered address a Wi-Fi attempt may reuse — only one that came
/// over Wi-Fi itself. The address the USB link serves is the cable's peer
/// (192.168.36.1), never the unit on the home network: the 2026-12-22 log
/// connected "over Wi-Fi" on the cable because this gate did not exist.
fn wifi_reusable_remembered(inner: &Inner) -> Option<String> {
    (inner.remembered_transport == Some(ConnectionMode::Wifi))
        .then(|| inner.remembered_ip.clone())
        .flatten()
}

/// Bluetooth only: the mode that has been tried, and the default.
static BLE_CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Ble],
    wifi_provisioning: false,
    live_video: false,
    shot_video_download: false,
    shot_video_angles: 0,
    alignment: false,
    player_sync: true,
    remote_arm: true,
    ball_status: false,
};

/// Wi-Fi (experimental): Bluetooth provisions the join, the LAN carries the
/// session, live cameras, alignment and shot video downloads.
static LAN_CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Ble, TransportKind::Wifi],
    wifi_provisioning: true,
    live_video: true,
    shot_video_download: true,
    shot_video_angles: 2,
    alignment: true,
    player_sync: true,
    remote_arm: true,
    ball_status: true,
};

/// USB (experimental): the cable is the whole link, carrying live cameras,
/// alignment and shot video downloads.
static USB_CAPS: MonitorCapabilities = MonitorCapabilities {
    transports: &[TransportKind::Usb],
    wifi_provisioning: false,
    live_video: true,
    shot_video_download: true,
    shot_video_angles: 2,
    alignment: true,
    player_sync: true,
    remote_arm: true,
    ball_status: true,
};

pub fn mode_capabilities(mode: ConnectionMode) -> &'static MonitorCapabilities {
    match mode {
        ConnectionMode::Bluetooth => &BLE_CAPS,
        ConnectionMode::Wifi => &LAN_CAPS,
        ConnectionMode::Usb => &USB_CAPS,
    }
}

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
    /// The engine waits for its driver: the MLM2PRO driver keeps its V3
    /// engine in standby until it finds an MLM2PRO on the V3 firmware, so
    /// the reconnect loop never scans on its own before that.
    standby: bool,
    /// Last status handed to the backend.
    status: MonitorStatus,
    /// To the connection task, while there is one.
    commands: Option<UnboundedSender<LinkCommand>>,
    unit: Option<ConnectedUnit>,
    /// Interface names and addresses from when the app started. USB mode
    /// looks for interfaces that appeared or changed since, so the home
    /// network's own interface is never a candidate.
    baseline: BTreeMap<String, Vec<(Ipv4Addr, u8)>>,
    /// Number of the connection attempt now running, or the last one.
    attempt: u64,
    /// The link-health totals of the run that just ended, until the
    /// connection task logs them.
    health_summary: Option<super::link_health::HealthSummary>,
    /// The LAN address learned in this app run, for Wi-Fi reconnects.
    remembered_ip: Option<String>,
    /// Which transport that address came from. Only a Wi-Fi-learned address
    /// may be reused by Wi-Fi mode: the address the USB link serves is the
    /// cable's peer (192.168.36.1), never the unit on the home network (the
    /// 2026-12-22 log connected "over Wi-Fi" on the cable).
    remembered_transport: Option<ConnectionMode>,
    /// Its serial, so a remembered-address reconnect can use the saved link
    /// profile without asking the unit again.
    remembered_serial: Option<String>,
    /// The mode the current or last attempt uses, so a settings change can
    /// tell a mode switch from anything else.
    mode: Option<ConnectionMode>,
    /// The last shot this driver sent. Club data arriving shortly after a
    /// no-wait shot updates it.
    last_shot: Option<LastShot>,
    /// The MLM2PRO's LAN session (Wi-Fi or USB) is published to its UI
    /// state as camera-capable ([`Mlm2ProContext::set_v3_lan_connected`]).
    lan_linked: bool,
    /// The alignment gate was raised for this connection already: once per
    /// connection, like the FW 4.x session.
    alignment_prompted: bool,
    /// Whether the active LAN session is currently inside `StartSession`.
    in_session: bool,
    /// Back-off, CoAP cooldown, and stale-session cleanup state across drops.
    reconnect: ReconnectState,
    /// Link-quality monitor for USB and Wi-Fi (Bluetooth has none).
    link_quality: LinkQualityMonitor,
    /// Last USB adapter interface/address seen when the USB link came up, to
    /// detect adapter re-enumeration between attempts.
    last_usb_iface: Option<String>,
    last_usb_local: Option<Ipv4Addr>,
}

/// The last shot this driver sent: its number and when, whether split
/// packets mean the club data still to come follows as a second packet, and
/// the shot's parameters, to rebuild that club packet from.
#[derive(Clone)]
struct LastShot {
    number: i32,
    at: Instant,
    split: bool,
    metrics: ShotParameters,
}

/// State shared between the driver and its connection task.
pub struct Shared {
    pub ctx: SharedContext,
    event_tx: UnboundedSender<MonitorEvent>,
    inner: Mutex<Inner>,
    /// The trace log of the current attempt, while there is one.
    trace: Mutex<Option<Arc<TraceLog>>>,
    /// The LAN address of the connected unit, while it is connected over LAN.
    lan_ip: Mutex<Option<String>>,
    /// The unit's serial, once it is known, so the trace can mask it.
    serial: Mutex<Option<String>>,
    /// Whose unit this engine runs, and so whose settings it uses.
    identity: V3Identity,
    /// Per camera id: whether a start is wanted and how often a refused start
    /// was retried (see [`camera_retry_delay`]).
    camera_retry: Mutex<[CameraRetry; 2]>,
    /// The ball position video wants the impact camera, which then starts
    /// while the unit stays armed.
    ball_view_camera: std::sync::atomic::AtomicBool,
    /// This engine, for the delayed camera retry's thread.
    me: std::sync::Weak<Shared>,
}

/// How many times a start the unit refused for its state is tried again.
const CAMERA_RETRIES: u8 = 3;

/// The wanted/attempt record of one camera's start.
#[derive(Debug, Default, Clone, Copy)]
struct CameraRetry {
    wanted: bool,
    retries: u8,
}

/// Whether the unit's refusal says only that its state is wrong right now
/// (it answers `not allowed in current state (IdleTag)` while it is still
/// settling after the session setup), as opposed to a real refusal.
fn camera_refused_for_state(text: &str) -> bool {
    text.to_ascii_lowercase()
        .contains("not allowed in current state")
}

/// The pause before the next try of a camera start the unit refused for its
/// state: 1 s, 2 s, 3 s, then none (`None`: show the error).
fn camera_retry_delay(retries_done: u8, text: &str) -> Option<Duration> {
    (camera_refused_for_state(text) && retries_done < CAMERA_RETRIES)
        .then(|| Duration::from_secs(u64::from(retries_done) + 1))
}

impl Shared {
    /// A fresh MLM2XPRO shared state, as the offline tests start from it.
    #[cfg(test)]
    pub fn new(ctx: SharedContext, event_tx: UnboundedSender<MonitorEvent>) -> Arc<Self> {
        Self::with_identity(ctx, event_tx, V3Identity::Mlm2xPro)
    }

    /// A fresh shared state for the engine of `identity`'s driver.
    pub fn with_identity(
        ctx: SharedContext,
        event_tx: UnboundedSender<MonitorEvent>,
        identity: V3Identity,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            ctx,
            event_tx,
            identity,
            inner: Mutex::new(Inner {
                armed: false,
                arm_requests: 0,
                club: None,
                left_handed: false,
                stay_connected: true,
                retired: false,
                standby: identity == V3Identity::Mlm2Pro,
                status: MonitorStatus {
                    text: "DISCONNECTED".to_string(),
                    ..MonitorStatus::default()
                },
                commands: None,
                unit: None,
                baseline: interface_snapshot(),
                attempt: 0,
                health_summary: None,
                remembered_ip: None,
                remembered_transport: None,
                remembered_serial: None,
                mode: None,
                last_shot: None,
                lan_linked: false,
                alignment_prompted: false,
                in_session: false,
                reconnect: ReconnectState::default(),
                link_quality: LinkQualityMonitor::default(),
                last_usb_iface: None,
                last_usb_local: None,
            }),
            trace: Mutex::new(None),
            lan_ip: Mutex::new(None),
            serial: Mutex::new(None),
            camera_retry: Mutex::new([CameraRetry::default(); 2]),
            ball_view_camera: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Whose unit this engine runs.
    pub fn identity(&self) -> V3Identity {
        self.identity
    }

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
        // Split packets send the club data as its own packet, so the shot
        // never waits for it; the wait setting applies to the one-packet
        // path. Computed before any lock is taken.
        let split = self.ctx.sends_split_packets();
        let settings = self.ctx.get_settings();
        // Tournament Mode (on or locked): only standard values leave the app,
        // so the unit is told standard air whatever the settings say — the
        // same rule the test shots follow.
        let tournament_air = self.ctx.read_ui(|ui| ui.tournament.active());
        // Every setting comes through the identity: an MLM2PRO never reads
        // the MLM2XPRO's hidden copies.
        let sleep = self.identity.sleep_seconds(&settings);
        let send_club = self.identity.send_club_selection(&settings);
        let (barometer, temperature) = if tournament_air {
            (1013.25, 15.0)
        } else {
            self.identity.air(&settings)
        };
        let inner = self.lock();
        Desired {
            armed: inner.armed,
            arm_requests: inner.arm_requests,
            club: inner.club.clone().filter(|_| send_club),
            info: SessionInfo {
                ball_type: self.identity.ball_type(&settings).code(),
                session_type: AlgoMode::from_setting(self.identity.tracking_mode(&settings)).code(),
                barometer,
                temperature,
                handedness: u8::from(!inner.left_handed),
            },
            sleep: (sleep.0 > 0 && sleep.1 > 0).then_some(sleep),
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
        // While the alignment hold waits, the banner says so (the FW 4.x
        // session's wording, branded for the active identity) instead of the
        // plain disarmed line.
        let aligning = !session.is_armed()
            && !session.is_setting_up()
            && !session.is_processing_shot()
            && self.ctx.awaiting_alignment();
        let text = if aligning {
            self.identity.align_status()
        } else {
            status_text(session)
        };
        // The ball state first, so a status change finds it in place.
        // A mode whose capabilities report a ball state (Wi-Fi, USB) has one
        // from the start: no ball view yet means no ball, never "unknown".
        let reports_ball =
            mode_capabilities(self.identity.mode(&self.ctx.get_settings())).ball_status;
        self.ctx.set_ball_wait(ball_wait_of(session, reports_ball));
        self.set_status(|status| {
            status.link = MonitorLinkState::Connected;
            status.armed = session.is_armed();
            status.text = text.to_string();
        });
    }

    pub fn link_closed(&self) {
        let was_linked = {
            let mut inner = self.lock();
            inner.alignment_prompted = false;
            std::mem::take(&mut inner.lan_linked)
        };
        if was_linked {
            self.ctx.set_v3_lan_connected(false);
        }
        self.lock().commands = None;
        self.lock().mode = None;
        self.ball_view_camera
            .store(false, std::sync::atomic::Ordering::SeqCst);
        // Not ready and no ball, for a unit that does have a ball state.
        self.ctx.set_ball_wait(crate::launch_monitor::BallWait {
            ball: crate::launch_monitor::BallState::Missing,
            ..crate::launch_monitor::BallWait::default()
        });
        self.set_unit(None);
        self.set_serial(None);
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
        self.ctx.show_snackbar(self.identity.brand(reason), 8);
    }

    pub fn handle(&self, output: Output) {
        match output {
            Output::Device(info) => {
                // Once per attempt: the unit description, with the serial
                // masked. Without a trace it is the old info line, masked.
                let serial = self.serial.lock().ok().and_then(|g| g.clone());
                match self.trace() {
                    Some(trace) => trace.unit_info(
                        info.name.as_deref().unwrap_or("?"),
                        info.product.as_deref().unwrap_or("?"),
                        info.firmware.as_deref().unwrap_or("?"),
                        info.api_version.as_deref().unwrap_or("?"),
                        serial.as_deref().unwrap_or(""),
                    ),
                    // The "MLM2XPRO: " tag in this file's lines is a template: the
                    // brand of the connected unit (`V3Identity::brand`) replaces
                    // it on the way out, so an MLM2PRO's log says "MLM2PRO: ".
                    None => self.log_line(LogLevel::Info, &format!("MLM2XPRO: {info:?}")),
                }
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
                let charging = params.charging.map(|flag| {
                    if flag {
                        ChargeState::Charging
                    } else {
                        ChargeState::NotCharging
                    }
                });
                self.set_status(|status| {
                    if let Some(battery) = params.battery {
                        status.battery = format!("{battery}%");
                    }
                    if let Some(firmware) = &params.firmware {
                        status.firmware.clone_from(firmware);
                    }
                    if let Some(charging) = charging {
                        status.charging = charging;
                    }
                });
                self.change_unit(|unit| {
                    if let Some(charging) = charging {
                        unit.charging = charging;
                    }
                    if let Some(firmware) = params.firmware {
                        unit.firmware = firmware;
                    }
                });
            }
            Output::BallPosition(position) => {
                if self.ctx.verbose_diagnostics() {
                    self.log_line(LogLevel::Trace, &format!("MLM2XPRO: {position:?}"));
                }
                self.change_unit(|unit| unit.tilt = position.tilt);
            }
            Output::TiltChanged(tilt) => {
                let (level, text) = tilt_log(tilt);
                self.log_line(level, &format!("MLM2XPRO: {text}"));
            }
            Output::Alignment(alignment) => {
                self.change_unit(|unit| unit.ball = Some(alignment));
            }
            // The status line follows it in `session_changed`; this is the
            // one log line per change.
            Output::BallReady(ready) => self.log_line(
                LogLevel::Info,
                if ready {
                    "MLM2XPRO: ball detected - locked on the ball, ready"
                } else {
                    "MLM2XPRO: ball no longer detected"
                },
            ),
            Output::Shot(metrics, club, elapsed) => {
                crate::shot_timing::begin(&self.ctx.logger, elapsed);
                self.log_line(
                    LogLevel::Debug,
                    &format!("MLM2XPRO shot: {metrics:?} {club:?}"),
                );
                self.forward_shot(&metrics, club.as_ref(), elapsed);
            }
            Output::LateClub(club) => {
                // The shot went out at once; this is its club data. Update
                // the stored shot — the simulator hears nothing more.
                self.attach_late_club(&club);
            }
            Output::Notice(text) => self.ctx.show_snackbar(self.identity.brand(&text), 5),
            Output::Warn(text) => self.log_line(LogLevel::Warning, &format!("MLM2XPRO: {text}")),
            Output::Log(text) => self.log_line(LogLevel::Debug, &format!("MLM2XPRO: {text}")),
            Output::Info(text) => self.log_line(LogLevel::Info, &format!("MLM2XPRO: {text}")),
            // Both end the connection, which is the task's job.
            Output::Unusable(_) | Output::Lost(_) => {}
            // The authentication verdict. The Bluetooth link runs the same
            // form walk as the LAN: the session itself puts the next form
            // at the front on a refusal or a no-answer, and the walk ends
            // logged-only (no popup) when the unit took no form, so these
            // lines only report the verdict — the walk's own lines say what
            // follows.
            Output::AuthFinished(true, _, _) => self.log_line(
                LogLevel::Info,
                "MLM2XPRO: APIAuthenticate accepted; continuing to session setup",
            ),
            Output::AuthFinished(false, code, message) => {
                let text = message
                    .filter(|m| !m.trim().is_empty())
                    .map_or_else(String::new, |m| format!("; the unit says: {m}"));
                self.log_line(
                    LogLevel::Warning,
                    &format!(
                        "MLM2XPRO: APIAuthenticate refused (code {code}, {}){text}",
                        protocol::error_text(code)
                    ),
                );
            }
            Output::AuthTimedOut => {
                self.log_line(LogLevel::Warning, "MLM2XPRO: APIAuthenticate got no answer")
            }
            Output::FileReady(_) => {}
            Output::CameraStarted(data) => self.camera_started(&data),
            Output::CameraStopped(camera) => {
                self.log_line(
                    LogLevel::Info,
                    &format!("MLM2XPRO: camera stream stopped (CameraId={camera})"),
                );
                self.ctx.clear_camera_stream(camera);
                self.ctx.note_camera_stopped(camera, Instant::now());
            }
            Output::CameraFailed(camera, text)
                if camera == super::session::CAMERA_ARMED && !self.lock().status.armed =>
            {
                // Shot Vision refused while disarmed: no auto-arm, no retry;
                // the unit stays disarmed and the tile says so.
                let code = camera_failure_code(&text);
                self.log_line(
                    LogLevel::Info,
                    &format!("Shot Vision was refused while the unit is disarmed (code {code})"),
                );
                self.ctx.set_camera_stream_error(
                    camera,
                    "Shot Vision is not available while disarmed on this firmware",
                );
            }
            Output::CameraFailed(camera, text) => {
                if self.is_ball_view_camera(camera) {
                    self.log_line(
                        LogLevel::Info,
                        &format!("MLM2XPRO: ball position video: the unit refused the camera start: {text}"),
                    );
                }
                if self.retry_camera_start(camera, &text) {
                    return;
                }
                self.log_line(
                    LogLevel::Warning,
                    &format!("MLM2XPRO: camera stream refused (CameraId={camera}): {text}"),
                );
                self.ctx.set_camera_stream_error(camera, text);
            }
            Output::AlignmentFeed(data) => {
                // Shared FW6 alignment window's level readout and overlay.
                if let Some(reading) = alignment::parse_tilt_reading(&data) {
                    self.ctx.set_tilt(reading);
                }
                if let Some(sample) = alignment::parse_ball_position_sample(&data) {
                    self.ctx.set_ball_position(sample);
                }
                if let Some(spot) = ball_spot(&data) {
                    self.ctx.set_ball_spot(spot);
                }
            }
            // Bluetooth has no re-provisioning: the activation notice.
            Output::NotSignedIn(_, _) => self
                .ctx
                .show_snackbar(self.identity.brand(super::session::ACTIVATION_NOTICE), 5),
        }
    }

    /// The trace log of the current attempt, if one is running.
    pub fn trace(&self) -> Option<Arc<TraceLog>> {
        self.trace.lock().ok().and_then(|guard| guard.clone())
    }

    fn notify_unstable_link(&self, verdict: UnstableVerdict) {
        let log_line = verdict.log_line();
        self.log_line(LogLevel::Warning, &log_line);
        let show = self
            .lock()
            .link_quality
            .take_session_warning_slot(verdict.transport);
        if show {
            self.ctx
                .set_link_warning(verdict.transport.key(), verdict.notice_text());
        }
    }

    pub fn note_chunk_timeout(&self) {
        let mode = self.lock().mode;
        let Some(transport) = mode.and_then(LinkTransport::from_mode) else {
            return;
        };
        let verdict = self
            .lock()
            .link_quality
            .record_chunk_timeout(transport, Instant::now());
        if let Some(v) = verdict {
            self.notify_unstable_link(v);
        }
    }

    /// The transport name the app labels this link with, and the USB
    /// interface (for the host counters), for the link-health log.
    pub(super) fn link_health_context(&self) -> (&'static str, Option<String>) {
        let inner = self.lock();
        let label = inner
            .mode
            .and_then(LinkTransport::from_mode)
            .map_or("LAN", LinkTransport::label);
        let iface = (inner.mode == Some(ConnectionMode::Usb))
            .then(|| inner.last_usb_iface.clone())
            .flatten();
        (label, iface)
    }

    pub(super) fn set_health_summary(&self, summary: super::link_health::HealthSummary) {
        self.lock().health_summary = Some(summary);
    }

    pub(super) fn take_health_summary(&self) -> Option<super::link_health::HealthSummary> {
        self.lock().health_summary.take()
    }

    /// The end-of-run Info line: the totals the run left, with the drop and
    /// attempt counters read from the driver (nothing is changed).
    fn log_health_summary(&self, transport: ConnectionMode) {
        let Some(summary) = self.take_health_summary() else {
            return;
        };
        let attempts = self.lock().attempt;
        let drops = LinkTransport::from_mode(transport).map_or(0, |t| {
            self.lock().link_quality.drops_in_window(t, Instant::now())
        });
        self.log_line(
            LogLevel::Info,
            &summary.line(drops, attempts.saturating_sub(1)),
        );
    }

    fn note_link_drop(&self, transport: ConnectionMode) {
        let Some(transport) = LinkTransport::from_mode(transport) else {
            return;
        };
        let verdict = self
            .lock()
            .link_quality
            .record_drop(transport, Instant::now());
        if let Some(v) = verdict {
            self.notify_unstable_link(v);
        }
    }

    fn note_usb_probe_missing(&self) {
        self.lock().link_quality.record_usb_probe_missing();
    }

    fn note_usb_probe_found(&self, iface: Option<&str>, local: Option<Ipv4Addr>) {
        let verdict = {
            let mut inner = self.lock();
            let adapter_changed = (inner.last_usb_iface.is_some()
                && iface.is_some()
                && inner.last_usb_iface.as_deref() != iface)
                || (inner.last_usb_local.is_some()
                    && local.is_some()
                    && inner.last_usb_local != local);
            if let Some(name) = iface {
                inner.last_usb_iface = Some(name.to_string());
            }
            if local.is_some() {
                inner.last_usb_local = local;
            }
            inner
                .link_quality
                .record_usb_probe_found(adapter_changed, Instant::now())
        };
        if let Some(v) = verdict {
            self.notify_unstable_link(v);
        }
    }

    fn note_usb_speed(&self, info: &usb_link_info::UsbLinkInfo) {
        let verdict = self.lock().link_quality.record_usb_speed(
            info.speed,
            info.speed_mbps.as_deref(),
            Instant::now(),
        );
        if let Some(v) = verdict {
            self.notify_unstable_link(v);
        }
    }

    pub fn set_trace(&self, trace: Option<Arc<TraceLog>>) {
        if let Ok(mut guard) = self.trace.lock() {
            *guard = trace;
        }
    }

    /// One driver line, through the attempt's trace when one is running -
    /// the one scrubbing funnel - and through the structural mask otherwise,
    /// so no line of this driver bypasses scrubbing.
    fn log_line(&self, level: LogLevel, text: &str) {
        let text = self.identity.brand(text);
        match self.trace() {
            Some(trace) => trace.log(level, &text),
            None => self.ctx.logger.log_at(level, structural_mask(&text)),
        }
    }

    /// The LAN status line: the session's, but the link only counts as
    /// connected once the unit took the authentication. Before that the
    /// banner says so instead of showing a connection that may still be
    /// refused (the 2026-12-21 log went "connected" on the open socket and
    /// then never got past the sign-in).
    pub fn lan_session_changed(&self, session: &Session, signed_in: bool) {
        {
            let mut inner = self.lock();
            inner.in_session = session.is_in_session();
            if signed_in {
                inner.reconnect.note_connected(Instant::now());
            }
        }
        if signed_in {
            self.mlm2pro_lan_ready(session);
            self.session_changed(session);
            return;
        }
        self.set_status(|status| {
            status.link = MonitorLinkState::Connecting;
            status.armed = false;
            status.text = LAN_SIGNING_IN.to_string();
        });
    }

    /// A FW6 unit (MLM2PRO or MLM2XPRO) signed in over the LAN (Wi-Fi or
    /// USB): publish the link to the shared FW6 UI state (the Alignment
    /// window's camera gate, the unit's address for the stream fallback, the
    /// arm state), and once the session setup is done raise the alignment
    /// gate, as the FW 4.x session does: the unit stays disarmed and the
    /// Alignment window opens, unless an arm was already asked for.
    fn mlm2pro_lan_ready(&self, session: &Session) {
        let first = !std::mem::replace(&mut self.lock().lan_linked, true);
        if first {
            if let Some(ip) = self.lan_ip() {
                self.ctx.set_native_wifi_ip(ip);
            }
            self.ctx.set_v3_lan_connected(true);
            self.publish_popup_block();
        }
        let armed = session.is_armed();
        if self.ctx.read_ui(|ui| ui.mlm2pro().native_armed) != armed {
            self.ctx.set_native_armed(armed);
        }
        if session.is_setting_up() {
            return;
        }
        let raise = {
            let mut inner = self.lock();
            let raise = !inner.alignment_prompted && !inner.armed && !armed;
            inner.alignment_prompted = true;
            raise
        };
        if raise && self.ctx.alignment_gate_active() {
            self.log_line(
                LogLevel::Info,
                "MLM2XPRO: session ready - ARM held until the unit is aligned (AlignmentGateEnabled)",
            );
            self.ctx.begin_alignment_hold();
        }
    }

    /// The alignment gate was turned off while a session waited for its
    /// alignment: the hold ends, the cameras stop, and a simulator ready the
    /// hold dropped is honoured while its link is still up; otherwise the
    /// unit stays disarmed. As `Mlm2ProMonitor::release_alignment_if_gate_off`
    /// for the driver that has no wrapper (the MLM2XPRO); the MLM2PRO's own
    /// call finds the hold already taken and does nothing.
    fn release_alignment_if_gate_off(&self, gate_enabled: bool) {
        if gate_enabled || !self.ctx.take_awaiting_alignment() {
            return;
        }
        self.ctx.send(MonitorCommand::StopAllCameraStreams);
        self.ctx.set_lm_status(LM_STATUS_CONNECTED);
        let remembered = self.ctx.take_simulator_ready_dropped();
        let simulator_connected = self
            .ctx
            .read_ui(|ui| ui.simulator_link.phase == SimulatorPhase::Connected);
        if remembered && simulator_connected {
            self.log_line(
                LogLevel::Info,
                "Alignment gate turned off while waiting - the device arms for the simulator's earlier ready",
            );
            self.ctx.send(MonitorCommand::Arm(ArmIntent::Simulator));
        } else {
            self.log_line(
                LogLevel::Info,
                "Alignment gate turned off while waiting - the device stays disarmed until it is asked to arm",
            );
        }
    }

    /// A start the unit refused only because of its state is tried again
    /// after a short pause, up to [`CAMERA_RETRIES`] times, while the start is
    /// still wanted and no stream is up. `true` when a retry was scheduled
    /// (no error is shown yet).
    fn retry_camera_start(&self, camera: u8, text: &str) -> bool {
        let Some(delay) = ({
            let mut state = self.camera_retry.lock().unwrap_or_else(|e| e.into_inner());
            let Some(slot) = state.get_mut(usize::from(camera)) else {
                return false;
            };
            if !slot.wanted {
                return false;
            }
            let delay = camera_retry_delay(slot.retries, text);
            if delay.is_some() {
                slot.retries += 1;
            }
            delay.map(|d| (d, slot.retries))
        }) else {
            return false;
        };
        let (delay, attempt) = delay;
        self.log_line(
            LogLevel::Info,
            &format!(
                "MLM2XPRO: camera start refused for the unit's state (CameraId={camera}); \
                 try {attempt} of {CAMERA_RETRIES} in {} s",
                delay.as_secs()
            ),
        );
        let Some(me) = self.me.upgrade() else {
            return false;
        };
        let shared = me;
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let still_wanted = shared
                .camera_retry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(usize::from(camera))
                .is_some_and(|s| s.wanted);
            if still_wanted && !shared.ctx.has_camera_stream(camera) {
                shared.log_line(
                    LogLevel::Info,
                    &format!(
                        "MLM2XPRO: camera start (CameraId={camera}) sent again, try {attempt}"
                    ),
                );
                shared.request_camera(true, camera);
            }
        });
        true
    }

    /// Whether a start is still wanted for this camera.
    fn camera_wanted(&self, camera: u8) -> bool {
        self.camera_retry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(usize::from(camera))
            .is_some_and(|s| s.wanted)
    }

    /// Note that a start (`true`) or stop is wanted for this camera.
    fn want_camera(&self, camera: u8, wanted: bool) {
        let mut state = self.camera_retry.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = state.get_mut(usize::from(camera)) {
            slot.wanted = wanted;
            slot.retries = 0;
        }
    }

    /// A `9000` camera stream start: the stream goes to the MLM2PRO's UI
    /// state with a `0.0.0.0` host rewritten to the unit's address.
    fn camera_started(&self, data: &Value) {
        let Some(info) = alignment::parse_camera_started(data) else {
            self.log_line(
                LogLevel::Debug,
                "MLM2XPRO: camera stream start without a usable payload",
            );
            return;
        };
        self.log_line(
            LogLevel::Info,
            &format!(
                "MLM2XPRO: camera stream started (CameraId={}) {}x{} @{}fps",
                info.camera_id, info.width, info.height, info.fps
            ),
        );
        if self.is_ball_view_camera(info.camera_id) {
            self.log_line(
                LogLevel::Info,
                "MLM2XPRO: ball position video: the unit accepted the camera start",
            );
        }
        let ip = self.lan_ip();
        let url = alignment::rewrite_stream_url(&info.url, ip.as_deref());
        let camera = info.camera_id;
        self.ctx
            .set_camera_stream(camera, alignment::CameraStreamInfo { url, ..info });
        self.ctx.clear_camera_stream_error(camera);
    }

    /// The LAN address of the connected unit, if it is connected over LAN.
    pub fn lan_ip(&self) -> Option<String> {
        self.lan_ip.lock().ok().and_then(|guard| guard.clone())
    }

    /// Start or stop one camera stream on a LAN session. Shot Vision needs
    /// the unit armed and Impact Vision needs it disarmed, so the desired
    /// arm state follows the request; the session holds the start until the
    /// unit's state allows it.
    pub fn request_camera(&self, start: bool, camera_id: u8) {
        let Some(commands) = self.lock().commands.clone() else {
            return;
        };
        if start
            && camera_id == super::session::CAMERA_DISARMED
            && self
                .ball_view_camera
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            // The ball position video: the unit stays armed.
            let _ = commands.send(LinkCommand::BallViewCamera { start: true });
            return;
        }
        // A window's camera request never arms or disarms the unit on V3:
        // both cameras stream in either state (FW 6; camera 0 armed is
        // untested, the user accepted the risk).
        let _ = commands.send(LinkCommand::Camera { start, camera_id });
    }

    /// Whether `camera` is the impact camera the ball position video asked for.
    fn is_ball_view_camera(&self, camera: u8) -> bool {
        camera == super::session::CAMERA_DISARMED
            && self
                .ball_view_camera
                .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Start or stop the impact camera for the ball position video. Unlike
    /// the Alignment window's start it leaves the unit armed.
    pub fn ball_view_camera(&self, start: bool) {
        use super::session::CAMERA_DISARMED;
        self.log_line(
            LogLevel::Info,
            &format!(
                "MLM2XPRO: ball position video: camera {} requested (CameraId={CAMERA_DISARMED})",
                if start { "start" } else { "stop" }
            ),
        );
        self.ball_view_camera
            .store(start, std::sync::atomic::Ordering::SeqCst);
        self.want_camera(CAMERA_DISARMED, start);
        self.ctx.clear_camera_stream_error(CAMERA_DISARMED);
        self.request_camera(start, CAMERA_DISARMED);
    }

    /// The LAN address of the connected unit, when connected over LAN.
    pub fn set_lan_ip(&self, ip: Option<String>) {
        if let Ok(mut guard) = self.lan_ip.lock() {
            *guard = ip;
        }
    }

    /// Remember the unit's serial, so the trace can mask it in its lines.
    pub fn set_serial(&self, serial: Option<String>) {
        if let Ok(mut guard) = self.serial.lock() {
            *guard = serial;
        }
    }

    /// Hand the connection task's command sender to the shared state, so
    /// driver updates reach it. The production driver does this when it
    /// starts the task; the offline tests do it too.
    pub fn set_commands(&self, commands: Option<UnboundedSender<LinkCommand>>) {
        self.lock().commands = commands;
    }

    /// Ask the unit to arm or disarm. Without a connection it takes effect
    /// with the next one. The user's request count is not touched here.
    pub fn set_armed(&self, armed: bool) {
        // One intent per change of what is wanted; a repeat of the same wish
        // (a camera request, a second click) starts nothing.
        let changed = std::mem::replace(&mut self.lock().armed, armed) != armed;
        if changed {
            self.log_line(
                LogLevel::Info,
                &format!(
                    "Arm intent: the unit should be {}",
                    if armed { "armed" } else { "disarmed" }
                ),
            );
        }
        self.publish_popup_block();
        self.update_unit();
    }

    /// Tells the UI whether the ball position video popup must stay shut: the
    /// desired state is disarmed. The popup then stays out of the way.
    fn publish_popup_block(&self) {
        let blocked = {
            let inner = self.lock();
            !inner.armed
        };
        self.ctx.set_v3_popup_blocked(blocked);
    }

    fn forward_shot(
        &self,
        metrics: &ShotParameters,
        club: Option<&protocol::ClubParameters>,
        elapsed: std::time::Duration,
    ) {
        // Every line here is static text or a number this app computed
        // (the carry): no unit data, no secrets. The shot itself leaves
        // through the event channel, not the log.
        let logger = &self.ctx.logger;
        crate::shot_timing::stamp(logger, "forward-shot");
        let Some(ball) = shot::ball_data(metrics) else {
            logger.warn(
                self.identity
                    .brand("MLM2XPRO: shot ignored - no plausible ball speed"),
            );
            self.ctx
                .show_snackbar("The launch monitor could not read that shot.", 4);
            return;
        };
        if let Some(carry) = shot::carry_yards(metrics) {
            logger.info(
                self.identity
                    .brand(&format!("MLM2XPRO: unit's carry {carry} yd")),
            );
            self.change_unit(|unit| unit.last_carry_yards = Some(carry));
        }
        if metrics.is_putt() {
            logger.info(self.identity.brand(&format!(
                "MLM2XPRO: unit flagged shot as putt (strShotType={:?}, ShotType={:?})",
                metrics.shot_type, metrics.shot_type_id
            )));
        }
        if self.ctx.current_club() == "PT" {
            if self.ctx.putting_camera_running() {
                logger.info(
                    self.identity.brand(
                        "MLM2XPRO: putt dropped — built-in webcam putting tracker is running",
                    ),
                );
                return;
            }
            if self.ctx.external_putting_connected() {
                logger.info(
                    self.identity
                        .brand("MLM2XPRO: putt dropped — external putting app is connected"),
                );
                return;
            }
            logger.info(self.identity.brand(
                "MLM2XPRO: forwarding unit putt (no webcam tracker running and no external putting app connected)",
            ));
        }
        let (pretend, ball_type) = {
            let settings = self.ctx.get_settings();
            (
                settings.open_connect.pretend_sgo,
                self.identity.ball_type(&settings),
            )
        };
        // Split packets: the ball goes now, the club data follows as its
        // own packet when it arrives.
        let split = self.ctx.sends_split_packets();
        let number = self.ctx.next_shot_number();
        let message = shot::message(number, pretend, ball, metrics, club, ball_type);
        if self
            .event_tx
            .send(MonitorEvent::Shot(Box::new(message)))
            .is_err()
        {
            logger.error(
                self.identity
                    .brand("MLM2XPRO: shot dropped - nobody listens for monitor events"),
            );
        }
        crate::shot_timing::stamp(logger, "monitor-event-sent");
        // One info line per shot: how long after the unit's shot event the
        // app handed it to OpenConnect. Users report their delays with it.
        logger.info(self.identity.brand(&format!(
            "MLM2XPRO: shot #{number} sent {} ms after the shot",
            elapsed.as_millis()
        )));
        self.lock().last_shot = Some(LastShot {
            number,
            at: Instant::now(),
            split,
            metrics: metrics.clone(),
        });
    }

    /// Club data that arrived for a shot already sent (no club wait). With
    /// split packets it is the shot's second packet: the simulator gets it
    /// and stores it with the shot. Without them the stored shot takes it
    /// and the simulator hears nothing more.
    fn attach_late_club(&self, club: &protocol::ClubParameters) {
        // Outside the window this is an old shot's data; it stays out of
        // both the record and the simulator.
        let Some(last) = self.lock().last_shot.clone() else {
            return;
        };
        if last.at.elapsed() > std::time::Duration::from_secs(4) {
            return;
        }
        if last.split {
            let (pretend, ball_type) = {
                let settings = self.ctx.get_settings();
                (
                    settings.open_connect.pretend_sgo,
                    self.identity.ball_type(&settings),
                )
            };
            let Some(ball) = shot::ball_data(&last.metrics) else {
                return;
            };
            let message = shot::message(
                last.number,
                pretend,
                ball,
                &last.metrics,
                Some(club),
                ball_type,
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
                self.ctx.logger.error(
                    self.identity
                        .brand("MLM2XPRO: club data dropped - nobody listens for monitor events"),
                );
            }
            return;
        }
        let club_data = crate::open_connect::ClubData {
            angle_of_attack: club.attack_angle.map(crate::measurement::round2),
            path: club.path.map(crate::measurement::round2),
            ..crate::open_connect::ClubData::from_speed(0.0)
        };
        if self.ctx.attach_club_data(last.number, &club_data).is_some() {
            self.ctx.logger.info(self.identity.brand(&format!(
                "MLM2XPRO: club data of shot #{} stored - the shot was sent before it arrived",
                last.number
            )));
        }
    }
}

/// `9045`'s `ballOfInterest` as `Some(spot)`; `Some(None)` for a ball view
/// without a ball (`[0,0]`), `None` for any other payload.
pub(crate) fn ball_spot(data: &Value) -> Option<Option<(i32, i32)>> {
    let at = data.get("ballOfInterest")?.as_array()?;
    let x = at.first()?.as_f64()? as i32;
    let y = at.get(1)?.as_f64()? as i32;
    Some((x != 0 || y != 0).then_some((x, y)))
}

/// The session's readiness and ball state for the generic app. With
/// `reports_ball` (the mode's own `ball_status` capability) a missing first
/// ball view counts as no ball; without it the ball stays unknown (V3 over
/// Bluetooth carries no ball view).
fn ball_wait_of(session: &Session, reports_ball: bool) -> crate::launch_monitor::BallWait {
    use crate::launch_monitor::{BallState, BallWait};
    BallWait {
        armed: session.is_armed(),
        processing: session.is_processing_shot() || session.is_setting_up(),
        ball: session.ball_ready().map_or(
            if reports_ball {
                BallState::Missing
            } else {
                BallState::Unknown
            },
            |locked| BallState::from_view(session.active_balls(), locked),
        ),
        spot: None,
    }
}

fn status_text(session: &Session) -> &'static str {
    if session.is_setting_up() {
        "CONNECTED, SETTING UP"
    } else if session.is_processing_shot() {
        "CONNECTED, PROCESSING SHOT"
    } else if session.is_armed() {
        // Like the Square Golf's: the unit's ball view (`9045`) says whether
        // a ball is locked; firmware without one stays plain READY.
        match session.ball_ready() {
            None | Some(true) => "CONNECTED, READY",
            Some(false) if session.active_balls() > 0 => "CONNECTED, BALL FOUND",
            Some(false) => "CONNECTED, PLACE BALL",
        }
    } else {
        "CONNECTED, DISARMED"
    }
}

/// A tilt change's log line: a warning while the unit is not level, Debug
/// once it is level again.
fn tilt_log(tilt: protocol::Tilt) -> (LogLevel, &'static str) {
    match tilt {
        protocol::Tilt::Level => (LogLevel::Debug, "the unit is level"),
        protocol::Tilt::TooFarForward => (
            LogLevel::Warning,
            "the unit is tilted too far forward - level it for good readings",
        ),
        protocol::Tilt::TooFarBack => (
            LogLevel::Warning,
            "the unit is tilted too far back - level it for good readings",
        ),
    }
}

#[derive(Clone)]
pub struct V3Monitor {
    shared: Arc<Shared>,
    central: Arc<BleCentral>,
    /// Held while a connection is set up.
    connecting: Arc<AsyncMutex<()>>,
    /// Changes to abort a connection attempt.
    cancel: Arc<watch::Sender<u64>>,
}

impl V3Monitor {
    pub fn new(services: MonitorServices) -> Self {
        Self::with_identity(services, V3Identity::Mlm2xPro)
    }

    /// The V3 engine for `identity`'s driver. The MLM2PRO driver makes one
    /// for an MLM2PRO on the V3 firmware; it starts in standby
    /// ([`Self::set_standby`]).
    pub fn with_identity(services: MonitorServices, identity: V3Identity) -> Self {
        let MonitorServices { ctx, event_tx } = services;
        Self {
            shared: Shared::with_identity(ctx, event_tx, identity),
            // One adapter cache with the MLM2PRO driver's other transports.
            central: BleCentral::shared(),
            connecting: Arc::default(),
            cancel: Arc::new(watch::Sender::new(0)),
        }
    }

    /// Hold the reconnect loop (`true`) or let it run (`false`). The MLM2PRO
    /// driver wakes its V3 engine once it found an MLM2PRO on the V3
    /// firmware and puts it back when the unit is gone or the mode changes.
    pub fn set_standby(&self, standby: bool) {
        self.shared.lock().standby = standby;
    }

    /// The engine's shared state, for the driver's tests.
    #[cfg(test)]
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    fn set_text(&self, link: MonitorLinkState, text: impl Into<String>) {
        self.shared.set_status(|status| {
            status.link = link;
            status.text = text.into();
        });
    }

    /// Which transport the settings ask for.
    fn mode(&self) -> ConnectionMode {
        self.shared.identity.mode(&self.shared.ctx.get_settings())
    }

    /// Look for a unit and connect to it, unless that is already going on.
    async fn try_connect(&self) {
        match self.mode() {
            ConnectionMode::Bluetooth => self.try_connect_ble().await,
            ConnectionMode::Wifi => self.try_connect_wifi().await,
            ConnectionMode::Usb => self.try_connect_usb().await,
        }
    }

    /// The attempt number and a fresh trace log for one attempt, with every
    /// secret of the settings registered for redaction.
    fn begin_attempt(&self, tag: &'static str, unit_hint: &str) -> Arc<TraceLog> {
        let link_cache = self
            .shared
            .identity
            .link_cache(&self.shared.ctx.get_settings());
        let attempt = {
            let mut inner = self.shared.lock();
            inner.attempt += 1;
            inner.mode = Some(self.mode());
            inner.attempt
        };
        let trace = Arc::new(TraceLog::new(
            self.shared.ctx.logger.clone(),
            tag,
            attempt,
            self.mode().label(),
        ));
        let saved_wifi = super::super::wifi_credentials::load(&self.shared.ctx.get_settings());
        trace.add_link_secrets(&saved_wifi.ssid, &saved_wifi.phrase, None);
        for (serial, profile) in &link_cache {
            trace.add_secret(serial, "serial");
            trace.add_link_secrets("", "", Some(profile));
        }
        // The factory null licence's values are key material like any
        // other: registered so no line of the trace can carry them.
        if let Ok(licence) = ids::factory_null_licence() {
            for secret in [
                licence.partner_id,
                licence.api_key,
                licence.secret_key,
                licence.comm_key,
                licence.dh_data,
            ] {
                if !secret.is_empty() {
                    trace.add_secret(&secret, "licence key");
                }
            }
        }
        trace.attempt_header(unit_hint, "");
        self.shared.set_trace(Some(Arc::clone(&trace)));
        trace
    }

    /// Scan for a unit, as all modes that use Bluetooth do. `None` when
    /// nothing was found or the scan failed; the text is set for the user.
    ///
    /// The scan error can carry the unit's name and address, so it goes
    /// through the trace's scrubber like every other line.
    async fn scan_unit(&self, start: u64) -> Option<FoundDevice> {
        self.set_text(MonitorLinkState::Connecting, "LOOKING FOR DEVICE");
        let cancelled = || *self.cancel.borrow() != start;
        let settings = self.shared.ctx.get_settings();
        let identity = self.shared.identity;
        let name = identity.name_filter(&settings);
        // MLM Auto scans for both families: the unit in range is screened
        // by name and, when the name tells nothing, by characteristics read
        // without writing anything, before this driver opens the link. The
        // scan's sightings feed the same both-families policy the MLM2PRO
        // driver applies. The MLM2PRO driver's V3 engine runs a unit that
        // driver already identified: it looks for MLM2PRO names only and
        // screens nothing.
        let auto_scan = identity == V3Identity::Mlm2xPro
            && settings.monitors.rapsodo_model == RapsodoModel::Auto;
        let filter = identity.scan_filter(&name, auto_scan);
        let mut sightings = auto::Sightings::default();
        let found = self
            .central
            .find_device_observing(&filter, SCAN_WINDOW, cancelled, |props| {
                if auto_scan {
                    sightings.offer(props.local_name.as_deref().unwrap_or(""), props.rssi);
                }
            })
            .await;
        match found {
            Ok(Some(found)) => {
                if auto_scan {
                    self.auto_screen(found, &sightings).await
                } else {
                    Some(found)
                }
            }
            Ok(None) => {
                self.shared
                    .log_line(LogLevel::Debug, "MLM2XPRO: no unit found");
                self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
                None
            }
            Err(e) => {
                self.shared
                    .log_line(LogLevel::Error, &format!("MLM2XPRO: {e:#}"));
                self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
                None
            }
        }
    }

    /// MLM Auto: the unit found is screened before the link opens, with
    /// the same policy the MLM2PRO driver applies: both families in range —
    /// the last-used model stays, else the strongest signal decides; a name
    /// that tells nothing is confirmed by characteristics read without
    /// writing anything. The other model is detected and remembered, never
    /// connected to. `None` when this driver must not open the link — the
    /// log names the model only, never a serial or an address.
    async fn auto_screen(
        &self,
        found: FoundDevice,
        sightings: &auto::Sightings,
    ) -> Option<FoundDevice> {
        let advertised = found.properties.local_name.as_deref().unwrap_or("");
        if auto::screen_best(
            &self.shared.ctx,
            &found.peripheral,
            advertised,
            sightings,
            RapsodoModel::Mlm2xPro,
        )
        .await
        {
            // This attempt ends here: the banner must leave LOOKING FOR
            // DEVICE, or the shell never takes the switch request.
            self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
            None
        } else {
            Some(found)
        }
    }

    /// Bluetooth mode: the connection that has been tried, and the default.
    async fn try_connect_ble(&self) {
        let Ok(_connecting) = self.connecting.try_lock() else {
            return;
        };
        {
            let inner = self.shared.lock();
            if inner.retired || inner.commands.is_some() {
                return;
            }
        }
        let mut cancel = self.cancel.subscribe();
        let start = *cancel.borrow_and_update();
        let trace = self.begin_attempt(TAG_BLE, "name unknown until found");
        let Some(found) = self.scan_unit(start).await else {
            trace.summary(&AttemptOutcome::Failed("no unit found".into()));
            return;
        };
        let peripheral = found.peripheral.clone();
        let result = tokio::select! {
            result = self.set_up(found, &trace) => result,
            _ = cancel.changed() => Err(anyhow!("cancelled")),
        };
        match result {
            Ok(()) => trace.summary(&AttemptOutcome::Ended("connected over Bluetooth".into())),
            Err(e) => {
                brand_log(
                    self.shared.identity(),
                    &trace,
                    LogLevel::Warning,
                    &format!("MLM2XPRO: not connected - {e:#}"),
                );
                trace.summary(&AttemptOutcome::Failed(format!("{e:#}")));
                close_link(&peripheral).await;
                self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
            }
        }
    }

    /// Wi-Fi mode (experimental): provision the join over Bluetooth, learn the
    /// unit's address, then run the LAN data plane. A remembered address from
    /// an earlier success is tried first, so a reconnect does not provision
    /// again.
    async fn try_connect_wifi(&self) {
        let Ok(_connecting) = self.connecting.try_lock() else {
            return;
        };
        {
            let inner = self.shared.lock();
            if inner.retired || inner.commands.is_some() {
                return;
            }
        }
        let mut cancel = self.cancel.subscribe();
        let start = *cancel.borrow_and_update();
        let trace = self.begin_attempt(TAG_WIFI, "over Bluetooth, then Wi-Fi");
        // A remembered Wi-Fi address first. An address learned over USB
        // never counts here — Wi-Fi mode joins over Bluetooth instead (see
        // `wifi_reusable_remembered`).
        let remembered = wifi_reusable_remembered(&self.shared.lock());
        if remembered.is_none() && self.shared.lock().remembered_ip.is_some() {
            trace.note(
                "the address learned earlier this run came from the USB link; \
                 Wi-Fi mode joins over Bluetooth instead",
            );
        }
        let remembered_serial = self.shared.lock().remembered_serial.clone();
        if let Some(ip) = remembered {
            trace.note(&format!(
                "trying the Wi-Fi address learned earlier this run: {}",
                super::trace::loggable_ip(&ip.parse().unwrap_or([0, 0, 0, 0].into()))
            ));
            let remembered_result = tokio::select! {
                result = self.start_lan(
                    &ip,
                    remembered_serial.as_deref(),
                    &trace,
                    "the Wi-Fi address learned earlier this run",
                    ConnectionMode::Wifi,
                ) => Some(result),
                _ = cancel.changed() => None,
            };
            match remembered_result {
                Some(Ok(())) => return,
                Some(Err(_)) => {}
                None => {
                    trace.summary(&AttemptOutcome::Failed("cancelled".into()));
                    self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
                    return;
                }
            }
        }
        let Some(found) = self.scan_unit(start).await else {
            trace.summary(&AttemptOutcome::Failed(
                "no unit found over Bluetooth".into(),
            ));
            return;
        };
        let peripheral = found.peripheral.clone();
        let name = found.properties.local_name.clone().unwrap_or_default();
        let serial = bootstrap::extract_serial_from_device_name(&name);
        let result = tokio::select! {
            result = self.provision_and_connect(found, serial, &trace) => result,
            _ = cancel.changed() => Err(anyhow!("cancelled")),
        };
        // A successful start leaves the summary to the conversation task,
        // which ends it when the link does.
        if let Err(e) = result {
            brand_log(
                self.shared.identity(),
                &trace,
                LogLevel::Warning,
                &format!("MLM2XPRO: not connected - {e:#}"),
            );
            trace.summary(&AttemptOutcome::Failed(format!("{e:#}")));
            let text = if e.downcast_ref::<WifiNotConfigured>().is_some() {
                super::super::wifi_prompt::WIFI_SETUP_NEEDED_STATUS
            } else if let Some(refused) = e.downcast_ref::<WifiJoinRefused>() {
                // Shown until the next attempt, and once as a snackbar.
                self.shared.ctx.show_snackbar(refused.advice(), 8);
                refused.advice()
            } else {
                "DISCONNECTED"
            };
            self.set_text(MonitorLinkState::Disconnected, text);
        }
        let _ = close_link(&peripheral).await;
    }

    /// Provision the unit over Bluetooth and start the LAN data plane.
    async fn provision_and_connect(
        &self,
        found: FoundDevice,
        mut serial: Option<String>,
        trace: &Arc<TraceLog>,
    ) -> Result<()> {
        let saved_wifi = super::super::wifi_credentials::load(&self.shared.ctx.get_settings());
        if !saved_wifi.is_set() {
            let unit = self.shared.identity.brand("MLM2XPRO");
            super::super::wifi_prompt::notify_wifi_setup_needed(&self.shared.ctx, &unit, false);
            return Err(WifiNotConfigured.into());
        }
        open_link(
            &found.peripheral,
            &filter::REQUIRED,
            &self.shared.ctx.logger,
        )
        .await?;
        if serial.is_none() {
            serial = recover_gap_name(&found.peripheral, &self.shared, trace)
                .await
                .and_then(|name| bootstrap::extract_serial_from_device_name(&name));
        }
        note_v3_marker(
            self.shared.identity(),
            found.peripheral.characteristics().iter(),
            trace,
        );
        trace_gatt_map(self.shared.identity(), &found.peripheral, trace);
        self.set_text(MonitorLinkState::Connecting, "PROVISIONING WI-FI");
        // The vendor runs the same handshake before its ConnectNetwork; the
        // join path builds it from the session's one builder.
        let peer_id = protocol::peer_id()
            .inspect_err(|e| {
                brand_log(
                    self.shared.identity(),
                    trace,
                    LogLevel::Error,
                    &format!("MLM2XPRO: no partner id - {e:#}"),
                );
            })
            .ok();
        // The cached cloud profile's comm key for this serial: the unit
        // decrypts under it after a CoAP /dh upload of that profile.
        let link_cache = self
            .shared
            .identity
            .link_cache(&self.shared.ctx.get_settings());
        let profile_key = serial
            .as_deref()
            .and_then(|s| link_cache.get(s))
            .and_then(|p| protocol::decode_comm_key(&p.comm_seed).ok());
        let outcome = wifi::provision(
            &found.peripheral,
            &saved_wifi.ssid,
            &saved_wifi.phrase,
            peer_id,
            profile_key,
            trace,
            &self.shared.ctx.logger,
        )
        .await?;
        let reply_ip = match outcome {
            wifi::JoinOutcome::Joined { ip } => Some(ip),
            wifi::JoinOutcome::JoinedNoIp => None,
            wifi::JoinOutcome::Refused(code) => {
                self.shared.lock().stay_connected = false;
                return Err(WifiJoinRefused { code }.into());
            }
        };
        // The join verification — GetNetworkStatus (1055) — goes out inside
        // `wifi::provision` itself, over the same Bluetooth link, whenever
        // the join reply carried no address or the join went unanswered
        // (`Data` the empty string, `IsEncrypted` false, a 5 s wait). The
        // check is non-fatal and
        // only ever adds an address, so it can no longer fail a join that
        // already worked.
        // The address: the reply, then mDNS, then the saved one. A saved
        // address on the unit's USB subnet is the cable's peer, not the
        // unit on the network — older USB runs saved it as `last_known_ip`
        // — so it never stands in for a Wi-Fi address.
        let saved = serial
            .as_deref()
            .and_then(|s| link_cache.get(s))
            .and_then(|p| {
                let saved = p.last_known_ip.as_str();
                (!saved.is_empty() && !saved.parse::<Ipv4Addr>().is_ok_and(ids::on_usb_subnet))
                    .then_some(saved)
            });
        let ip = wifi::learn_ip(
            reply_ip.as_deref(),
            serial.as_deref().unwrap_or(""),
            saved,
            trace,
        )
        .await
        .ok_or_else(|| {
            anyhow!(
                "the unit joined Wi-Fi but has no address the app could learn; \
                     check the router's client list"
            )
        })?;
        remember_address(&mut self.shared.lock(), &ip, ConnectionMode::Wifi);
        self.start_lan(
            &ip,
            serial.as_deref(),
            trace,
            "the Wi-Fi address the join provisioned",
            ConnectionMode::Wifi,
        )
        .await
    }

    /// USB mode (experimental): find the link the unit serves over USB-C and
    /// run the LAN data plane on it.
    async fn try_connect_usb(&self) {
        let Ok(_connecting) = self.connecting.try_lock() else {
            return;
        };
        {
            let inner = self.shared.lock();
            if inner.retired || inner.commands.is_some() {
                return;
            }
        }
        let mut cancel = self.cancel.subscribe();
        let trace = self.begin_attempt(TAG_USB, "over the USB-C cable");
        self.set_text(MonitorLinkState::Connecting, "LOOKING FOR THE USB LINK");
        let baseline = self.shared.lock().baseline.clone();
        let mut cancelled = false;
        let result = tokio::select! {
            result = async {
                let detect_baseline = baseline.clone();
                let detect_trace = Arc::clone(&trace);
                let detected = tokio::task::spawn_blocking(move || {
                    usb::detect(&detect_baseline, &detect_trace)
                })
                .await
                .unwrap_or(None);
                let link = match detected {
                    Some(link) => link,
                    None => {
                        self.shared.note_usb_probe_missing();
                        return Err(anyhow!(usb::missing_link_advice()));
                    }
                };
                self.shared
                    .note_usb_probe_found(link.iface.as_deref(), link.local);
                let answered = link
                    .answered
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join("/");
                trace.note(&format!(
                    "USB link found: {} on {} via {}; ports {} answered; adapter {}",
                    super::trace::loggable_ip(&link.peer.into()),
                    link.iface.as_deref().unwrap_or("?"),
                    link.how,
                    answered,
                    link.usb_ids.as_deref().unwrap_or("unknown (OS does not expose it)")
                ));
                let ip = link.peer.to_string();
                remember_address(&mut self.shared.lock(), &ip, ConnectionMode::Usb);
                self.start_lan(&ip, None, &trace, "the USB link", ConnectionMode::Usb)
                    .await
            } => result,
            _ = cancel.changed() => {
                cancelled = true;
                Err(anyhow!("cancelled"))
            }
        };
        // A successful start leaves the summary to the conversation task.
        if let Err(e) = result {
            // The "not connected" line is rate-limited once attempts repeat:
            // the first three warn, then every tenth one informs, and the
            // attempts between stay out of the log (the trace log keeps
            // every attempt). A cancel is not an attempt: it logs as before.
            let level = if cancelled {
                Some(LogLevel::Warning)
            } else {
                let attempts = {
                    let mut inner = self.shared.lock();
                    inner.reconnect.note_failed_attempt()
                };
                usb_attempt_log_level(attempts)
            };
            if let Some(level) = level {
                brand_log(
                    self.shared.identity(),
                    &trace,
                    level,
                    &format!("MLM2XPRO: not connected - {e:#}"),
                );
            }
            trace.summary(&AttemptOutcome::Failed(format!("{e:#}")));
            self.set_text(MonitorLinkState::Disconnected, "DISCONNECTED");
        }
    }

    /// Open the LAN data plane to `ip` and start the conversation task.
    /// `transport` is the link the address runs on — Wi-Fi or the USB cable
    /// — and it says so in the log and in the saved profile: only a
    /// Wi-Fi address belongs in `last_known_ip`.
    async fn start_lan(
        &self,
        ip: &str,
        serial: Option<&str>,
        trace: &Arc<TraceLog>,
        source: &str,
        transport: ConnectionMode,
    ) -> Result<()> {
        let identity = self.shared.identity;
        // Looked up by the serial known after the device identity step: over
        // USB it only arrives there, and the profile is still this driver's
        // own (the MLM2PRO's licence for an MLM2PRO).
        let link_cache = identity.link_cache(&self.shared.ctx.get_settings());
        self.set_text(MonitorLinkState::Connecting, "CONNECTING TO THE UNIT");
        let (suppress_reprovision, end_stale_session) = {
            let inner = self.shared.lock();
            (
                inner.reconnect.suppress_reprovision(Instant::now()),
                inner.reconnect.last_lost_in_session,
            )
        };
        let connection_result = lan::connect(
            ip,
            serial,
            |known| cached_profile(&link_cache, known),
            LanPorts::default(),
            self.shared.desired(),
            trace,
        )
        .await;
        let mut connection = match connection_result {
            Ok(connection) => connection,
            Err(e) => {
                self.shared.lock().reconnect.note_reconnect_failure();
                return Err(e);
            }
        };
        connection.set_reconnect_context(suppress_reprovision, end_stale_session);
        self.shared.lock().reconnect.take_stale_session_end();
        // Save what the attempt learned that is safe before any login: the
        // serial, and the address of an already cached unit (its keys stay
        // as they are). The link profile itself is saved only once a login
        // with it was accepted (`lan.rs`), never from an unproven attempt.
        let learned_serial = connection
            .serial
            .clone()
            .or_else(|| serial.map(str::to_string));
        if let Some(serial) = &learned_serial {
            trace.add_secret(serial, "serial");
            self.shared.set_serial(Some(serial.clone()));
            self.shared.lock().remembered_serial = Some(serial.clone());
        }
        if let (Some(serial), ConnectionMode::Wifi) = (learned_serial.clone(), transport) {
            let ip = ip.to_string();
            self.shared
                .ctx
                .update_settings(|s| identity.save_address(s, &serial, &ip));
        }
        self.shared.set_lan_ip(Some(ip.to_string()));
        let (commands_tx, commands) = mpsc::unbounded_channel();
        self.shared.set_commands(Some(commands_tx));
        // Which transport the link runs on, in its own line: the 2026-12-22
        // log's "Wi-Fi mode" was really the USB cable, and nothing said so.
        trace.note(&format!(
            "the connected link runs over {}",
            match transport {
                ConnectionMode::Wifi => "Wi-Fi",
                ConnectionMode::Usb => "the USB cable",
                ConnectionMode::Bluetooth => "Bluetooth",
            }
        ));
        // Before the task starts: its own status (signing in, then the
        // session's) must never be overwritten by this line.
        trace.state(
            "DISCONNECTED",
            "CONNECTING",
            &format!("the LAN data plane is open via {source}"),
        );
        self.set_text(
            MonitorLinkState::Connecting,
            format!("CONNECTED VIA {source}"),
        );
        // Log USB link speed once when a USB link comes up, off the async
        // path with a short timeout so probing never blocks or panics.
        if transport == ConnectionMode::Usb {
            let shared_probe = Arc::clone(&self.shared);
            let iface = self.shared.lock().last_usb_iface.clone();
            tokio::spawn(async move {
                let result = tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::task::spawn_blocking(move || {
                        usb_link_info::probe_usb_link(iface.as_deref())
                    }),
                )
                .await;
                match result {
                    Ok(Ok(info_result)) => {
                        let line = usb_link_info::format_probe_result(&info_result);
                        if let Ok(info) = &info_result {
                            shared_probe.log_line(LogLevel::Info, &line);
                            if let Some(counters) = info.nonzero_counter_summary() {
                                shared_probe.log_line(LogLevel::Warning, &counters);
                            }
                            shared_probe.note_usb_speed(info);
                        } else {
                            shared_probe.log_line(LogLevel::Info, &line);
                        }
                    }
                    Ok(Err(_)) => shared_probe
                        .log_line(LogLevel::Info, "USB speed: unknown (probe task aborted)"),
                    Err(_) => shared_probe
                        .log_line(LogLevel::Info, "USB speed: unknown (probe timed out)"),
                }
            });
        }
        let shared = Arc::clone(&self.shared);
        let trace_for_task = Arc::clone(trace);
        tokio::spawn(async move {
            let end = connection.run(commands, &shared, &trace_for_task).await;
            let outcome = match end {
                lan::RunEnd::Stopped => {
                    let mut inner = shared.lock();
                    inner.in_session = false;
                    inner.reconnect.note_link_stopped();
                    AttemptOutcome::Ended("disconnected".into())
                }
                lan::RunEnd::Lost(reason) => {
                    {
                        let mut inner = shared.lock();
                        let was_in_session = std::mem::take(&mut inner.in_session);
                        inner
                            .reconnect
                            .note_link_lost(Instant::now(), was_in_session);
                    }
                    shared.note_link_drop(transport);
                    AttemptOutcome::Lost(reason)
                }
                lan::RunEnd::Unusable(reason) => {
                    let mut inner = shared.lock();
                    inner.in_session = false;
                    inner.reconnect.note_link_stopped();
                    AttemptOutcome::Unusable(reason)
                }
            };
            shared.link_closed();
            shared.set_lan_ip(None);
            shared.log_health_summary(transport);
            shared.set_trace(None);
            trace_for_task.summary(&outcome);
        });
        Ok(())
    }

    async fn set_up(&self, found: FoundDevice, trace: &TraceLog) -> Result<()> {
        let FoundDevice {
            peripheral,
            strength,
            properties,
        } = found;
        let shared = &self.shared;
        let logger = &shared.ctx.logger;
        let mut name = properties.local_name.clone().unwrap_or_default();
        // The serial inside the name must never reach a log line.
        let mut serial = bootstrap::extract_serial_from_device_name(&name);
        if let Some(known) = &serial {
            trace.add_secret(known, "serial");
            shared.set_serial(Some(known.clone()));
        }
        brand_log(
            self.shared.identity(),
            trace,
            LogLevel::Info,
            &format!("MLM2XPRO: connecting to a unit ({strength:?})"),
        );
        self.set_text(
            MonitorLinkState::Connecting,
            format!("CONNECTING: {}", super::trace::mask_serial_names(&name)),
        );
        open_link(&peripheral, &filter::REQUIRED, logger).await?;
        if name.trim().is_empty() {
            if let Some(gap) = recover_gap_name(&peripheral, shared, trace).await {
                name = gap;
                // The recovered name may carry the serial too;
                // `recover_gap_name` has already masked and remembered it.
                serial = serial.or_else(|| bootstrap::extract_serial_from_device_name(&name));
            }
        }
        note_v3_marker(
            self.shared.identity(),
            peripheral.characteristics().iter(),
            trace,
        );
        trace_gatt_map(self.shared.identity(), &peripheral, trace);
        self.set_text(MonitorLinkState::Connecting, "SETTING UP CONNECTION");

        // What the unit advertises and offers, once per attempt. The full GATT
        // service discovery is skipped: it can stall, and the characteristics
        // below are the ones the driver uses.
        let services: Vec<String> = properties
            .services
            .iter()
            .map(|uuid| uuid.to_string())
            .collect();
        let offered: Vec<(String, String)> = peripheral
            .characteristics()
            .iter()
            .map(|c| (c.uuid.to_string(), format!("{:?}", c.properties)))
            .collect();
        trace.advertisement(&services, &offered);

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
            .inspect_err(|e| {
                brand_log(
                    self.shared.identity(),
                    trace,
                    LogLevel::Error,
                    &format!("MLM2XPRO: no partner id - {e:#}"),
                )
            })
            .ok();
        let mut session = Session::new(shared.desired(), peer_id);
        session.set_query_sleep(protocol::sleep_query_enabled());
        // The authentication walk: the same forms as the LAN, the cloud
        // profile's keys first (the 2026-12-22 log: the unit takes the
        // profile's keys under the static key and refuses the factory
        // null's with code 4 and 14). A refusal or a no-answer puts the
        // next form at the front. Without a complete profile the factory
        // null licence's forms stand in for them; the session stops only
        // when every form has been refused - Bluetooth has no CoAP
        // re-provisioning to fall back on.
        let link_cache = shared.identity.link_cache(&shared.ctx.get_settings());
        let forms = ble_auth_forms(&link_cache, serial.as_deref());
        if forms.is_empty() {
            shared.log_line(
                LogLevel::Info,
                "MLM2XPRO: no Bluetooth authentication form is available - neither a \
                 complete saved profile nor a readable factory licence; the \
                 authentication stops here and the notice says why",
            );
        }
        session.set_auth_walk(forms);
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

    /// The driver's disconnect with the caller's reason for the log: the
    /// unit is no longer wanted and the connection (or attempt) ends.
    pub fn disconnect_because(&self, reason: &'static str) -> MonitorFuture {
        {
            let mut inner = self.shared.lock();
            inner.stay_connected = false;
            inner.armed = false;
        }
        // A hold ends with the connection: no session will finish its
        // alignment while the unit is gone.
        self.shared.ctx.release_remote_arm();
        let this = self.clone();
        Box::pin(async move { this.close(reason).await })
    }

    /// End the connection, or the attempt to make one, and wait for it.
    /// `reason` is static text naming who asked, so the log always says why
    /// a session ended or an attempt was cancelled.
    async fn close(&self, reason: &'static str) {
        self.shared.log_line(
            LogLevel::Info,
            &format!("MLM2XPRO: closing the connection ({reason})"),
        );
        self.cancel.send_modify(|n| *n += 1);
        let _connecting = self.connecting.lock().await;
        let (ack_tx, ack) = oneshot::channel();
        let sent = {
            let inner = self.shared.lock();
            let commands = inner.commands.as_ref();
            commands.is_some_and(|c| c.send(LinkCommand::Stop(ack_tx)).is_ok())
        };
        if sent && timeout(STOP_TIMEOUT, ack).await.is_err() {
            // Static text: the line carries no unit data.
            self.shared.log_line(
                LogLevel::Error,
                "MLM2XPRO: the connection did not close in time",
            );
        }
    }

    fn deferred_update(&self) -> MonitorFuture {
        let shared = Arc::clone(&self.shared);
        Box::pin(async move { shared.update_unit() })
    }
}

/// The unit's code in a `CameraFailed` text ("... (code N) ..."), `?` when
/// the text carries none.
fn camera_failure_code(text: &str) -> String {
    text.split("(code ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .map_or_else(|| "?".to_string(), str::to_string)
}

/// Whether the unit offers the V3 marker characteristic. The tester's real
/// MLM2XPRO (2026-12-20) never did; [`filter::REQUIRED`] deliberately leaves
/// it out, so its absence is one INFO line and not a failure.
fn marker_offered<'a>(characteristics: impl IntoIterator<Item = &'a Characteristic>) -> bool {
    characteristics
        .into_iter()
        .any(|c| c.uuid == protocol::MARKER)
}

/// The rate the "not connected" line is logged at while connect attempts keep
/// finding no link: the first three warn, then every tenth one informs, and
/// the attempts between stay out of the log (the trace log keeps every
/// attempt). Never zero: the first attempt always warns.
fn usb_attempt_log_level(attempts: u32) -> Option<LogLevel> {
    match attempts {
        1..=3 => Some(LogLevel::Warning),
        n if n % 10 == 0 => Some(LogLevel::Info),
        _ => None,
    }
}

/// The one INFO line for a unit without the marker, at connect.
/// The unit's name from its GAP Device Name, for an advertisement that came
/// without one (Windows often delivers the name only in a later scan
/// response). The serial inside it is masked in the trace and remembered,
/// exactly as when the advertisement carries it; the name itself is never
/// logged.
/// Log one line to the attempt's trace with the unit's own brand tag.
fn brand_log(identity: V3Identity, trace: &TraceLog, level: LogLevel, text: &str) {
    trace.log(level, &identity.brand(text));
}

async fn recover_gap_name(
    peripheral: &Peripheral,
    shared: &Shared,
    trace: &TraceLog,
) -> Option<String> {
    let name = crate::ble::read_gap_name(peripheral).await?;
    if let Some(serial) = bootstrap::extract_serial_from_device_name(&name) {
        trace.add_secret(&serial, "serial");
        shared.set_serial(Some(serial));
    }
    brand_log(
        shared.identity(),
        trace,
        LogLevel::Info,
        "MLM2XPRO: unit name read from the GAP Device Name (nameless advertisement)",
    );
    Some(name)
}

fn note_v3_marker<'a>(
    identity: V3Identity,
    characteristics: impl IntoIterator<Item = &'a Characteristic>,
    trace: &TraceLog,
) {
    if !marker_offered(characteristics) {
        brand_log(
            identity,
            trace,
            LogLevel::Info,
            "MLM2XPRO: V3 marker characteristic not offered by this unit; \
             continuing with command/event/heartbeat",
        );
    }
}

/// What the GATT map looks like after discovery: one line per service, every
/// characteristic with its properties, so the next log says exactly what the
/// unit offers. UUIDs and properties are protocol constants, never unit data.
fn trace_gatt_map(identity: V3Identity, peripheral: &Peripheral, trace: &TraceLog) {
    for service in peripheral.services() {
        let characteristics: Vec<String> = service
            .characteristics
            .iter()
            .map(|c| format!("{} [{:?}]", c.uuid, c.properties))
            .collect();
        brand_log(
            identity,
            trace,
            LogLevel::Trace,
            &format!(
                "MLM2XPRO: service {}: {}",
                service.uuid,
                characteristics.join(", ")
            ),
        );
    }
}

/// The interfaces as they are now: name -> IPv4 addresses with their prefix.
fn interface_snapshot() -> BTreeMap<String, Vec<(Ipv4Addr, u8)>> {
    usb::current_interfaces()
        .into_iter()
        .map(|i| (i.name, i.addrs))
        .collect()
}

impl LaunchMonitor for V3Monitor {
    fn kind(&self) -> LaunchMonitorKind {
        self.shared.identity.kind()
    }

    fn capabilities(&self) -> &'static MonitorCapabilities {
        mode_capabilities(self.mode())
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
                let (wanted, is_connected) = {
                    let mut inner = this.shared.lock();
                    if inner.retired {
                        break;
                    }
                    inner.reconnect.note_healthy_tick(Instant::now());
                    (
                        inner.stay_connected && !inner.standby,
                        inner.commands.is_some(),
                    )
                };
                if settings.auto_start_launch_monitor && wanted && !is_connected {
                    this.try_connect().await;
                }
                let base = Duration::from_secs(
                    settings.reconnect_interval.max(MIN_RECONNECT_INTERVAL_SECS),
                );
                let (wait, log_backoff) = {
                    let inner = this.shared.lock();
                    // Only while an auto-reconnect would actually follow:
                    // with `auto_start` off nothing reconnects, however long
                    // the wait, and the line would say otherwise. A streak of
                    // failed attempts that found no link (the USB cable case)
                    // backs off the same way a lost connection does; the
                    // "lost connection" wording stays with the lost streak.
                    if settings.auto_start_launch_monitor
                        && !inner.retired
                        && inner.commands.is_none()
                        && inner.stay_connected
                        && !inner.standby
                        && (inner.reconnect.streak > 0 || inner.reconnect.attempt_streak > 0)
                    {
                        (
                            inner.reconnect.backoff_delay().max(base),
                            inner.reconnect.streak > 0,
                        )
                    } else {
                        (base, false)
                    }
                };
                if log_backoff {
                    this.shared.log_line(
                        LogLevel::Info,
                        &format!(
                            "MLM2XPRO: waiting {} s before reconnecting after the lost connection",
                            wait.as_secs()
                        ),
                    );
                }
                sleep(wait).await;
            }
        });
    }

    fn connect(&self) -> MonitorFuture {
        {
            let mut inner = self.shared.lock();
            inner.stay_connected = true;
            inner.reconnect.note_user_connect();
        }
        let this = self.clone();
        Box::pin(async move { this.try_connect().await })
    }

    fn disconnect(&self) -> MonitorFuture {
        self.disconnect_because("disconnect requested")
    }

    fn shutdown(&self) -> MonitorFuture {
        self.shared.lock().retired = true;
        self.disconnect()
    }

    fn arm(&self, intent: ArmIntent) -> MonitorFuture {
        self.arm_now(intent)
    }

    fn disarm(&self) -> MonitorFuture {
        self.shared.set_armed(false);
        self.deferred_update()
    }

    /// Round end, simulator gone or user Disconnect
    /// ([`MonitorCommand::CancelPendingArm`]): the desired state stops
    /// issuing an ARM and a retried one is dropped, so the unit stays
    /// disarmed until the next arm request.
    fn cancel_pending_arm(&self) -> MonitorFuture {
        self.shared.set_armed(false);
        if let Some(commands) = &self.shared.lock().commands {
            let _ = commands.send(LinkCommand::CancelPendingArm);
        }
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
            let wanted = this.mode();
            let driven = this.shared.lock().mode;
            if driven.is_some_and(|driven| driven != wanted) {
                // The mode switch the user confirmed: disconnect, and let the
                // reconnect loop pick the new mode up. The user did not ask
                // to disconnect, so the unit stays wanted. The line carries
                // only the two mode enums, never unit data.
                this.shared.log_line(
                    LogLevel::Info,
                    &format!(
                        "MLM2XPRO: connection mode switched from {driven:?} to {wanted:?}; reconnecting"
                    ),
                );
                this.shared.ctx.clear_link_warning();
                this.close("connection mode switched").await;
                this.shared.lock().stay_connected = true;
                // The old session's alignment hold ends with the switch: a
                // Bluetooth link carries no alignment at all, and a new LAN
                // session raises its own hold once more.
                this.shared.ctx.release_remote_arm();
            } else {
                // The gate may have been turned off on the Settings page or
                // the phone while the unit waits for its alignment.
                let gate = this.shared.ctx.get_settings().video.alignment_gate_enabled;
                this.shared.release_alignment_if_gate_off(gate);
                this.deferred_update().await;
            }
        })
    }

    fn sync_player(&self, club: &str, handed: &str) {
        {
            let mut inner = self.shared.lock();
            match handed.trim().chars().next() {
                Some('L' | 'l') => inner.left_handed = true,
                Some('R' | 'r') => inner.left_handed = false,
                _ => {}
            }
            // For the MLM2XPRO, "PT" is sent as "PT" (the unit's own code).
            // For the MLM2PRO (no putting even on FW6), "PT" still rides as
            // "DR". Empty/unknown clubs ride as "DR" on both. The app's own
            // club (`current_club`) stays what the simulator said.
            inner.club = Some(wire_club(self.shared.identity, club));
        }
        self.shared.update_unit();
    }

    /// Camera streams over a LAN session (Wi-Fi or USB) for both FW6
    /// identities. Bluetooth mode carries no live video.
    fn live_video(&self) -> Option<&dyn LiveVideoSource> {
        (self.mode() != ConnectionMode::Bluetooth).then_some(self)
    }

    fn extension_command(&self, command: MonitorExtension) -> Result<MonitorFuture, MonitorError> {
        match command.downcast_ref::<Mlm2ProCommand>() {
            Some(Mlm2ProCommand::BallViewCamera { start }) => {
                if self.mode() == ConnectionMode::Bluetooth {
                    return Err(MonitorError::Unsupported(
                        "the ball position video over Bluetooth",
                    ));
                }
                let this = self.clone();
                let start = *start;
                Ok(Box::pin(async move { this.ball_view_camera(start) }))
            }
            _ => Err(MonitorError::Unsupported("this extension command")),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The FW6 units' two cameras, under the ids the units use.
static CAMERAS: [CameraSpec; 2] = [
    CameraSpec {
        id: alignment::CAMERA_RS,
        label: "Shot Vision",
    },
    CameraSpec {
        id: alignment::CAMERA_GS,
        label: "Impact Vision",
    },
];

impl V3Monitor {
    /// The arm itself: one intent, as the user or the simulator asked.
    pub fn arm_now(&self, intent: ArmIntent) -> MonitorFuture {
        // The Alignment window never arms the unit on V3: its level feed and
        // both cameras run disarmed.
        if intent == ArmIntent::AlignmentPreview {
            self.shared.log_line(
                LogLevel::Info,
                "Alignment preview arm ignored: the window never arms the unit",
            );
            return crate::launch_monitor::done();
        }
        if intent == ArmIntent::User {
            {
                let mut inner = self.shared.lock();
                inner.arm_requests = inner.arm_requests.wrapping_add(1);
            }
            self.shared.ctx.clear_user_disarmed();
            // As in `Mlm2ProMonitor::arm` and on the FW 4.x session: the
            // user's ARM ends the alignment hold, and the banner stops
            // saying ALIGN.
            if self.shared.ctx.take_awaiting_alignment() {
                self.shared.ctx.set_lm_status(LM_STATUS_CONNECTED);
            }
        }
        self.shared.set_armed(true);
        self.deferred_update()
    }

    /// The ball position video's camera (Wi-Fi or USB only): the impact
    /// stream starts or stops without disarming the unit.
    pub fn ball_view_camera(&self, start: bool) {
        if self.mode() != ConnectionMode::Bluetooth {
            self.shared.ball_view_camera(start);
        }
    }
}

impl LiveVideoSource for V3Monitor {
    fn cameras(&self) -> &'static [CameraSpec] {
        &CAMERAS
    }

    fn active_stream(&self, camera_id: u8) -> Option<LiveStreamInfo> {
        self.shared.ctx.read_ui(|ui| {
            ui.mlm2pro()
                .camera_streams
                .get(usize::from(camera_id))
                .cloned()
                .flatten()
        })
    }

    /// `10009 StartCameraStream`; a stream already up is left alone.
    fn start_stream(&self, camera_id: u8) {
        if usize::from(camera_id) >= CAMERAS.len() {
            self.shared.log_line(
                LogLevel::Warning,
                &format!("MLM2XPRO: ignoring a camera start for unknown CameraId={camera_id}"),
            );
            return;
        }
        if self.shared.ctx.has_camera_stream(camera_id) {
            return;
        }
        self.shared.ctx.clear_camera_stream_error(camera_id);
        self.shared.want_camera(camera_id, true);
        self.shared.log_line(
            LogLevel::Info,
            &format!("MLM2XPRO: camera start requested (CameraId={camera_id})"),
        );
        self.shared.request_camera(true, camera_id);
    }

    /// `10010 StopCameraStream`.
    fn stop_stream(&self, camera_id: u8) {
        self.shared.want_camera(camera_id, false);
        self.shared.ctx.clear_camera_stream_error(camera_id);
        self.shared.request_camera(false, camera_id);
    }

    /// Stops only the cameras that run or are still wanted: a window closing
    /// with one view open sends one `10010`, not one per camera (the
    /// 2026-12-27 log showed a stop for a stream that never ran).
    fn stop_all_streams(&self) {
        for camera in &CAMERAS {
            if self.shared.ctx.has_camera_stream(camera.id) || self.shared.camera_wanted(camera.id)
            {
                self.stop_stream(camera.id);
            }
        }
    }
}

/// The club code that goes to the unit.
///
/// For the MLM2XPRO, the putter travels as `"PT"` (its own code from the
/// decompiled FW6 app, `ConnectionManagerKt.checkPutter`). For the MLM2PRO
/// (which does not putt even on FW6), `"PT"` continues to ride as `"DR"`.
/// An empty or unknown club rides as `"DR"` on both. The app's own club
/// (`current_club`) is separate and untouched by this.
fn wire_club(identity: V3Identity, club: &str) -> String {
    let trimmed = normalize_club_code(club);
    if trimmed.is_empty() {
        "DR".to_string()
    } else if trimmed == "PT" {
        match identity {
            V3Identity::Mlm2xPro => "PT".to_string(),
            V3Identity::Mlm2Pro => "DR".to_string(),
        }
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::super::ball::BallType;
    use super::super::protocol::fixtures;
    use super::*;
    use crate::open_connect::OpenConnectApiMessage;
    use serde_json::json;

    #[test]
    fn a_refused_join_carries_the_advice_and_the_log_text() {
        let refused = WifiJoinRefused { code: 18 };
        assert_eq!(refused.advice(), "The Wi-Fi password is wrong.");
        let err: anyhow::Error = refused.into();
        assert!(err.downcast_ref::<WifiNotConfigured>().is_none());
        let text = format!("{err:#}");
        assert!(text.contains("code 18: wrong Wi-Fi password"), "{text}");
        assert!(text.contains("The Wi-Fi password is wrong."), "{text}");
    }
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Instant;
    use tokio::sync::mpsc::UnboundedReceiver;
    use uuid::Uuid;

    /// A start refused only for the unit's state is retried 3 times with a
    /// growing pause; any other refusal, and the fourth, show the error.
    #[test]
    fn a_state_refusal_of_the_camera_start_is_retried_three_times() {
        let text = "The camera did not start: failed (code -1) - StartCameraStream not allowed in current state (IdleTag)";
        assert_eq!(camera_retry_delay(0, text), Some(Duration::from_secs(1)));
        assert_eq!(camera_retry_delay(1, text), Some(Duration::from_secs(2)));
        assert_eq!(camera_retry_delay(2, text), Some(Duration::from_secs(3)));
        assert_eq!(camera_retry_delay(3, text), None, "then the error shows");
        assert_eq!(
            camera_retry_delay(0, "The camera did not start: not supported (code 16)"),
            None,
            "a real refusal is not retried"
        );
    }

    /// Closing the Alignment window with one view open stops that view only:
    /// no `10010` for a stream that never ran (2026-12-27 log).
    #[test]
    fn stop_all_streams_stops_only_cameras_that_run() {
        let f = Fixture::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        f.monitor.shared.set_commands(Some(tx));
        f.ctx.update_ui(|ui| {
            ui.mlm2pro_mut().camera_streams[0] = Some(
                crate::launch_monitor::mlm2pro::alignment::CameraStreamInfo {
                    camera_id: 0,
                    fps: 20,
                    width: 768,
                    height: 720,
                    url: "rtsp://192.0.2.44:554/live".to_string(),
                },
            );
        });
        f.monitor.stop_all_streams();
        let mut stops = Vec::new();
        while let Ok(LinkCommand::Camera { start, camera_id }) = rx.try_recv() {
            assert!(!start);
            stops.push(camera_id);
        }
        assert_eq!(stops, [0], "only the running camera is stopped");
    }

    /// Over USB the serial is unknown until the device identity step: the
    /// saved profile (the MLM2PRO's `KmsCache` entry) is found by the serial
    /// learned there, and nothing is guessed without one.
    #[test]
    fn the_saved_profile_follows_the_learned_serial() {
        use crate::launch_monitor::mlm::profile::LinkProfile;
        let mut cache = BTreeMap::new();
        let profile = LinkProfile {
            comm_seed: "c".into(),
            exchange_blob: "d".into(),
            session_seed_a: "a".into(),
            session_seed_b: "b".into(),
            ..LinkProfile::default()
        };
        cache.insert("S1".to_string(), profile.clone());
        assert_eq!(cached_profile(&cache, Some("S1")), Some(profile));
        assert_eq!(cached_profile(&cache, Some("S2")), None, "another unit");
        assert_eq!(cached_profile(&cache, None), None, "no serial, no guess");
    }

    /// A remembered address is only reusable by the transport it came from:
    /// the address the USB link serves is the cable's peer, never a Wi-Fi
    /// address (the 2026-12-22 log connected "over Wi-Fi" on the cable).
    #[test]
    fn only_a_wifi_learned_address_is_reused_by_wifi_mode() {
        let f = Fixture::new();
        {
            let mut inner = f.monitor.shared.lock();
            inner.remembered_ip = Some("192.0.2.1".into());
            inner.remembered_transport = Some(ConnectionMode::Wifi);
            assert_eq!(
                wifi_reusable_remembered(&inner),
                Some("192.0.2.1".to_string())
            );
            inner.remembered_transport = Some(ConnectionMode::Usb);
            assert_eq!(
                wifi_reusable_remembered(&inner),
                None,
                "the cable's peer is not a Wi-Fi address"
            );
            inner.remembered_transport = None;
            assert_eq!(
                wifi_reusable_remembered(&inner),
                None,
                "no transport recorded, no reuse"
            );
        }
    }

    /// The remembered address carries its transport, so a later attempt
    /// knows what it may reuse.
    #[test]
    fn the_remembered_address_carries_its_transport() {
        let f = Fixture::new();
        {
            let mut inner = f.monitor.shared.lock();
            remember_address(&mut inner, "192.168.36.1", ConnectionMode::Usb);
            assert_eq!(inner.remembered_ip.as_deref(), Some("192.168.36.1"));
            assert_eq!(inner.remembered_transport, Some(ConnectionMode::Usb));
            remember_address(&mut inner, "192.0.2.9", ConnectionMode::Wifi);
            assert_eq!(inner.remembered_ip.as_deref(), Some("192.0.2.9"));
            assert_eq!(inner.remembered_transport, Some(ConnectionMode::Wifi));
        }
        assert_eq!(
            wifi_reusable_remembered(&f.monitor.shared.lock()),
            Some("192.0.2.9".to_string())
        );
    }

    /// Only the Wi-Fi transport's address is saved, and only into an entry
    /// that already exists: the keys are never touched, and no profile is
    /// created from an unproven attempt.
    #[test]
    fn an_address_is_saved_only_into_an_existing_entry_with_its_keys_untouched() {
        use super::super::identity::V3Identity;
        let mut settings = crate::settings::AppSettings::default();
        V3Identity::Mlm2xPro.save_address(&mut settings, "S1", "192.0.2.77");
        assert!(V3Identity::Mlm2xPro.link_cache(&settings).is_empty());
        let profile = crate::launch_monitor::mlm::profile::LinkProfile {
            comm_seed: "c".into(),
            exchange_blob: "d".into(),
            session_seed_a: "a".into(),
            session_seed_b: "b".into(),
            ..Default::default()
        };
        V3Identity::Mlm2xPro.save_profile(&mut settings, "S1", profile.clone());
        V3Identity::Mlm2xPro.save_address(&mut settings, "S1", "192.0.2.77");
        let saved = V3Identity::Mlm2xPro.link_cache(&settings)["S1"].clone();
        assert_eq!(saved.last_known_ip, "192.0.2.77");
        assert!(saved.same_keys(&profile));
    }

    /// Open an encrypted `10001` body under `key`, if it opens as JSON.
    fn open_auth(data: &Value, key: &[u8; 32]) -> Option<Value> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.as_str()?)
            .ok()?;
        let plain =
            crate::transform::unscramble_with_offset(&bytes, key, &protocol::COMM_OFFSET).ok()?;
        serde_json::from_slice(&plain).ok()
    }

    /// Bluetooth and the LAN share the one form list: with a complete
    /// saved profile the cloud profile's forms come first — the static-key
    /// form at the front, the one the 2026-12-22 log shows the unit taking
    /// — and the factory null licence's after. Without a complete saved
    /// profile the factory null licence's forms stand in for them, and the
    /// session stops only when every form has been refused.
    #[test]
    fn the_ble_walk_uses_the_lans_form_list() {
        use crate::launch_monitor::mlm::profile::LinkProfile;
        use base64::Engine as _;
        let mut cache = BTreeMap::new();
        cache.insert(
            "S1".to_string(),
            LinkProfile {
                comm_seed: base64::engine::general_purpose::STANDARD.encode([9u8; 32]),
                exchange_blob: "ble-walk-dh".into(),
                session_seed_a: "ble-walk-a".into(),
                session_seed_b: "ble-walk-b".into(),
                ..LinkProfile::default()
            },
        );
        // An incomplete profile is no profile: nothing decodes from it.
        cache.insert(
            "S2".to_string(),
            LinkProfile {
                comm_seed: "c".into(),
                ..LinkProfile::default()
            },
        );
        let forms = ble_auth_forms(&cache, Some("S1"));
        assert_eq!(forms.len(), 5, "three profile forms, two factory null");
        assert_eq!(
            forms[0].label,
            lan::AuthVariant::ProfileKeysStatic.label(),
            "the cloud profile's keys under the static key go first"
        );
        assert_eq!(
            forms[0].key_label,
            lan::AuthVariant::ProfileKeysStatic.key_label()
        );
        // The first form's body opens under the static comm key and really
        // carries the saved profile's session keys.
        let static_key = protocol::comm_seed().expect("the static key decodes");
        let body = open_auth(&forms[0].data, &static_key)
            .expect("the first form opens under the static key");
        assert_eq!(body["ApiKey"], "ble-walk-a");
        assert_eq!(body["SecretKey"], "ble-walk-b");
        assert_eq!(
            forms[4].label,
            lan::AuthVariant::NullKeysPlaintext.label(),
            "the factory null licence's forms come after"
        );
        // The factory null forms carry the licence's own key material —
        // never the static Bluetooth key the old diagnostic used.
        let licence = ids::factory_null_licence().expect("the licence unscrambles");
        let licence_key = protocol::decode_comm_key(&licence.comm_key).unwrap();
        assert_eq!(forms[3].key, licence_key, "the encrypted null form's key");
        // Without a complete saved profile — an incomplete one, another
        // unit's, none at all — the factory null licence's forms stand in
        // for them: a unit on its factory keys still signs in, and the
        // session stops only when every form has been refused.
        let expected = lan::auth_commands(None);
        assert!(
            !expected.is_empty(),
            "the factory null licence's forms exist"
        );
        let empty: BTreeMap<String, LinkProfile> = BTreeMap::new();
        for (cache, serial) in [
            (&cache, Some("S2")),
            (&cache, Some("S3")),
            (&cache, None),
            (&empty, Some("S1")),
        ] {
            let forms = ble_auth_forms(cache, serial);
            assert_eq!(forms.len(), expected.len(), "{serial:?}");
            for (form, command) in forms.iter().zip(&expected) {
                assert_eq!(form.label, command.variant.label());
            }
        }
    }

    struct Fixture {
        dir: PathBuf,
        /// Keeps the temp folder alive; its own Drop removes it.
        #[allow(dead_code)]
        temp_keep: crate::testdirs::TempDirGuard,
        ctx: SharedContext,
        monitor: V3Monitor,
        events: UnboundedReceiver<MonitorEvent>,
    }

    impl Fixture {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_keep = crate::testdirs::TempDirGuard::new(&format!("xpro-test-{seq}"));
            let dir = temp_keep.path().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let (cmd_tx, _) = mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), cmd_tx);
            let (event_tx, events) = mpsc::unbounded_channel();
            let monitor = V3Monitor::new(MonitorServices {
                ctx: ctx.clone(),
                event_tx,
            });
            Self {
                dir,
                temp_keep,
                ctx,
                monitor,
                events,
            }
        }

        fn shot(&mut self) -> Option<OpenConnectApiMessage> {
            let shared = &self.monitor.shared;
            let now = Instant::now();
            let mut session = Session::new(shared.desired(), None);
            // Both events' outputs are processed: with the club wait off the
            // shot goes out at the shot event, with it on at the completion.
            for output in session.on_message(&fixtures::event(2006, fixtures::shot()), now) {
                shared.handle(output);
            }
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
            // The logger and the shot-store worker write asynchronously:
            // flush and drain before the folder goes, or their writes land
            // in /tmp afterwards.
            self.ctx.logger.flush_now();
            self.ctx.drain_shot_store();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[tokio::test]
    async fn shots_reach_the_backend_and_putts_drop_only_when_tracker_active() {
        let mut f = Fixture::new();
        let first = f.shot().expect("sent");
        assert_eq!(first.ball_data.unwrap().speed, 134.2);
        assert_eq!(f.shot().unwrap().shot_number, first.shot_number + 1);

        let ctx = f.monitor.shared.ctx.clone();
        ctx.set_gspro_club("PT");
        assert!(f.shot().is_some(), "no tracker running: forward unit putt");

        // Putting enabled in settings alone must NOT drop the unit's putt.
        ctx.set_putting_enabled(true);
        assert!(
            f.shot().is_some(),
            "putting_enabled without a running camera or external app must forward"
        );

        // The built-in webcam tracker's live flag — the same Arc the
        // tracker owns and `AppShell::new` shares in at startup. A stop is
        // visible to the drop rule at once: no UI frame has to pass in
        // between (L3).
        let tracker_running = Arc::new(AtomicBool::new(false));
        ctx.set_putting_camera_state(Arc::clone(&tracker_running));
        tracker_running.store(true, Ordering::SeqCst);
        assert!(f.shot().is_none(), "running webcam tracker reports it");
        tracker_running.store(false, Ordering::SeqCst);
        assert!(
            f.shot().is_some(),
            "camera stopped without a UI frame: forward again"
        );

        // External putting app actually connected: drop the unit's putt.
        ctx.update_settings(|s| s.putting.use_native_putting = false);
        ctx.set_putting_bar(crate::status::PuttingBar::Connected);
        assert!(
            f.shot().is_none(),
            "connected external putting app reports it"
        );
        ctx.set_putting_bar(crate::status::PuttingBar::Disconnected);
        assert!(
            f.shot().is_some(),
            "external app disconnected: forward again"
        );
    }

    /// Before the first ball view: a mode that reports a ball state (Wi-Fi,
    /// USB) says "no ball", so the simulator is not told ready without a
    /// locked ball; Bluetooth carries no ball view and stays unknown.
    #[tokio::test]
    async fn the_ball_is_missing_not_unknown_before_the_first_view_on_lan_and_usb() {
        use crate::launch_monitor::BallState;
        let f = Fixture::new();
        let session = Session::new(f.monitor.shared.desired(), None);
        assert_eq!(ball_wait_of(&session, true).ball, BallState::Missing);
        assert_eq!(ball_wait_of(&session, false).ball, BallState::Unknown);
        assert!(mode_capabilities(ConnectionMode::Wifi).ball_status);
        assert!(mode_capabilities(ConnectionMode::Usb).ball_status);
        assert!(!mode_capabilities(ConnectionMode::Bluetooth).ball_status);
    }

    #[tokio::test]
    async fn slow_putting_flagged_shot_is_forwarded() {
        let mut f = Fixture::new();
        let shared = &f.monitor.shared;
        let now = Instant::now();
        let mut session = Session::new(shared.desired(), None);
        let payload = serde_json::json!({
            "BallSpeed": 1.5,
            "LaunchAngle": 1.0,
            "LaunchDirection": -0.5,
            "strShotType": "PUTTING",
            "ShotType": 3,
            "ValidShotParams": true,
        });
        for output in session.on_message(&fixtures::event(2006, payload), now) {
            shared.handle(output);
        }
        let msg = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(m)) => *m,
            other => panic!("expected slow putt to be forwarded, got {other:?}"),
        };
        assert_eq!(msg.ball_data.unwrap().speed, 3.4); // 1.5 m/s ≈ 3.4 mph
    }

    /// The MLM2XPRO accepts `"PT"` directly (decompiled FW6 app).
    #[tokio::test]
    async fn the_xpro_sends_pt_for_the_putter_and_keeps_app_club_pt() {
        let mut f = Fixture::new();
        let (monitor, shared) = (&f.monitor, &f.monitor.shared);
        let ctx = f.monitor.shared.ctx.clone();
        ctx.set_gspro_club("PT");
        monitor.sync_player("PT", "RH");
        assert_eq!(shared.desired().club.as_deref(), Some("PT"));
        assert_eq!(
            f.ctx.current_club(),
            "PT",
            "the app still calls it the putter"
        );
        monitor.sync_player("", "");
        assert_eq!(
            shared.desired().club.as_deref(),
            Some("DR"),
            "an unknown club goes as the driver"
        );
        monitor.sync_player("7i", "");
        assert_eq!(shared.desired().club.as_deref(), Some("7I"));
        monitor.sync_player("PT", "");
        let message = f.shot().expect("the shot goes out");
        let record = crate::open_connect::shot_record_from_msg(
            &message,
            &f.ctx,
            crate::open_connect::RESULT_SUCCESS,
        );
        assert_eq!(record.club, "PT");
    }

    /// The log's brand tag is the connected unit's: an MLM2PRO identity writes
    /// "MLM2PRO: ", an MLM2XPRO identity "MLM2XPRO: ", whichever tag the
    /// source line carries.
    #[tokio::test]
    async fn the_log_tag_is_the_units_own_brand() {
        for (identity, tag) in [
            (V3Identity::Mlm2Pro, "MLM2PRO: "),
            (V3Identity::Mlm2xPro, "MLM2XPRO: "),
        ] {
            let f = Fixture::new();
            let (event_tx, _events) = mpsc::unbounded_channel();
            let engine = V3Monitor::with_identity(
                MonitorServices {
                    ctx: f.ctx.clone(),
                    event_tx,
                },
                identity,
            );
            engine
                .shared
                .log_line(LogLevel::Info, "MLM2XPRO: tag probe one");
            engine
                .shared
                .log_line(LogLevel::Info, "MLM2XPRO: ball position video: probe two");
            let log = f.ctx.logger.snapshot_arc().to_string();
            assert!(
                log.contains(&format!("{tag}tag probe one")),
                "{identity:?}: {log}"
            );
            assert!(
                log.contains(&format!("{tag}ball position video: probe two")),
                "{identity:?}: {log}"
            );
            let other = if tag == "MLM2PRO: " {
                "MLM2XPRO: "
            } else {
                "MLM2PRO: "
            };
            assert!(!log.contains(&format!("{other}tag probe")), "{log}");
        }
    }

    /// The MLM2PRO does not putt even on FW6: `"PT"` continues to ride as `"DR"`,
    /// while the app's own club stays `"PT"`.
    #[tokio::test]
    async fn the_mlm2pro_putter_rides_as_the_driver_and_the_app_still_calls_it_pt() {
        let f = Fixture::new();
        let (event_tx, _events) = mpsc::unbounded_channel();
        let engine = V3Monitor::with_identity(
            MonitorServices {
                ctx: f.ctx.clone(),
                event_tx,
            },
            V3Identity::Mlm2Pro,
        );
        f.ctx.set_gspro_club("PT");
        engine.sync_player("PT", "RH");
        assert_eq!(engine.shared.desired().club.as_deref(), Some("DR"));
        assert_eq!(
            f.ctx.current_club(),
            "PT",
            "the app still calls it the putter"
        );
        engine.sync_player("", "");
        assert_eq!(engine.shared.desired().club.as_deref(), Some("DR"));
        engine.sync_player("7i", "");
        assert_eq!(engine.shared.desired().club.as_deref(), Some("7I"));
    }

    /// No club wait (the default) and no split packets: the shot goes out at
    /// once without club data; the club data that follows updates the stored
    /// shot and reaches no second packet.
    #[tokio::test]
    async fn without_waiting_the_shot_goes_at_once_and_late_club_stays_local() {
        let mut f = Fixture::new();
        let ctx = f.monitor.shared.ctx.clone();
        let shared = &f.monitor.shared;
        let now = Instant::now();
        let mut session = Session::new(shared.desired(), None);

        // The shot event alone: out at once, without club data.
        let outputs = session.on_message(&fixtures::event(2006, fixtures::shot()), now);
        assert!(matches!(
            &outputs[..],
            [Output::Info(_), Output::Shot(_, None, _)]
        ));
        for output in outputs {
            shared.handle(output);
        }
        let message = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(message)) => *message,
            other => panic!("one shot: {other:?}"),
        };
        // The shot's own club speed is in the packet; the attack angle and
        // path of the separate club event are not.
        let club = message
            .club_data
            .as_ref()
            .expect("the shot carries its club speed");
        assert!(club.angle_of_attack.is_none() && club.path.is_none());
        assert_eq!(club.speed, 94.0);

        // The backend stores it; then the club data follows.
        ctx.record_shot(crate::open_connect::shot_record_from_msg(
            &message,
            &ctx,
            crate::open_connect::RESULT_SUCCESS,
        ));
        let outputs = session.on_message(
            &fixtures::event(
                2021,
                serde_json::json!({"AttackAngle": -2.0, "ClubPath": 1.0}),
            ),
            now,
        );
        assert!(matches!(&outputs[..], [Output::LateClub(_)]));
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
        assert_eq!(stored.shot.attack_angle, Some(-2.0));
        assert_eq!(stored.shot.club_path, Some(1.0));
    }

    /// Split packets: the ball goes at once, and the club data that follows
    /// is the shot's second packet — the simulator gets it.
    #[tokio::test]
    async fn split_packets_send_the_ball_at_once_and_the_club_after() {
        let mut f = Fixture::new();
        let ctx = f.monitor.shared.ctx.clone();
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
        let mut session = Session::new(shared.desired(), None);

        let outputs = session.on_message(&fixtures::event(2006, fixtures::shot()), now);
        assert!(matches!(
            &outputs[..],
            [Output::Info(_), Output::Shot(_, None, _)]
        ));
        for output in outputs {
            shared.handle(output);
        }
        let first = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(message)) => *message,
            other => panic!("one shot: {other:?}"),
        };
        assert!(first.club_data.unwrap().path.is_none());

        // The club data arrives as a club-only second packet.
        let outputs = session.on_message(
            &fixtures::event(
                2021,
                serde_json::json!({"AttackAngle": -2.0, "ClubPath": 1.0}),
            ),
            now,
        );
        assert!(matches!(&outputs[..], [Output::LateClub(_)]));
        for output in outputs {
            shared.handle(output);
        }
        let second = match f.events.try_recv() {
            Ok(MonitorEvent::Shot(message)) => *message,
            other => panic!("the club packet: {other:?}"),
        };
        assert!(second.is_club_only());
        assert_eq!(second.shot_number, first.shot_number);
        assert_eq!(second.club_data.unwrap().path, Some(1.0));
    }

    #[tokio::test]
    async fn settings_and_simulator_shape_what_the_unit_is_asked() {
        let f = Fixture::new();
        let (monitor, shared) = (&f.monitor, &f.monitor.shared);
        assert_eq!(shared.desired().club, None);
        assert_eq!(shared.desired().info.handedness, 1);
        monitor.sync_player("_pt", "LH");
        // On MLM2XPRO, "_pt" goes out as "PT".
        assert_eq!(shared.desired().club.as_deref(), Some("PT"));
        monitor.sync_player("", "");
        drop(monitor.arm(ArmIntent::Simulator));
        shared.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.ball_type = BallType::CallawayChromeTour;
            s.monitors.mlm2xpro.fw6.sleep_seconds = 600;
        });
        let desired = shared.desired();
        // The empty club that followed rides as the driver.
        assert_eq!(desired.club.as_deref(), Some("DR"));
        assert_eq!((desired.info.handedness, desired.info.ball_type), (0, 5));
        assert_eq!((desired.armed, desired.arm_requests), (true, 0));
        assert_eq!(desired.sleep, None, "needs both times");
        drop(monitor.arm(ArmIntent::User));
        assert_eq!(shared.desired().arm_requests, 1);

        shared.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.fw6.turn_off_seconds = 900;
            s.monitors.mlm2xpro.fw6.send_club_selection = false;
        });
        assert_eq!(shared.desired().sleep, Some((600, 900)));
        assert_eq!(shared.desired().club, None);
        monitor.disconnect().await;
        assert!(!shared.desired().armed);
        assert!(!shared.lock().stay_connected, "until the user connects");
    }

    /// Tournament Mode (on or locked) sends standard air whatever the
    /// settings say; outside it the settings go through. The session type
    /// follows the unit's Tracking Mode (Indoor 0 / Outdoor 1).
    #[tokio::test]
    async fn tournament_mode_sends_standard_air_and_tracking_mode() {
        let f = Fixture::new();
        let shared = Arc::clone(&f.monitor.shared);
        shared.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.fw6.barometer = 999.0;
            s.monitors.mlm2xpro.fw6.temperature = 33.0;
            s.open_connect.tournament_mode = true;
        });
        shared.ctx.refresh_tournament();
        let info = shared.desired().info;
        assert_eq!(
            (info.barometer, info.temperature),
            (1013.25, 15.0),
            "standard air while Tournament Mode is on"
        );
        assert_eq!(
            info.session_type,
            AlgoMode::Indoor.code(),
            "default Indoor (0)"
        );

        shared.ctx.update_settings(|s| {
            s.open_connect.tournament_mode = false;
            s.monitors.mlm2xpro.tracking_mode = 1;
        });
        shared.ctx.refresh_tournament();
        let info = shared.desired().info;
        assert_eq!(
            (info.barometer, info.temperature),
            (999.0, 33.0),
            "the settings outside tournaments"
        );
        assert_eq!(info.session_type, AlgoMode::Outdoor.code(), "Outdoor (1)");

        // MLM2PRO identity reads its own AlgoMode, not MLM2XPRO's TrackingMode.
        let (event_tx, _events) = mpsc::unbounded_channel();
        let pro = V3Monitor::with_identity(
            MonitorServices {
                ctx: f.ctx.clone(),
                event_tx,
            },
            V3Identity::Mlm2Pro,
        );
        assert_eq!(
            pro.shared.desired().info.session_type,
            AlgoMode::Indoor.code()
        );
        f.ctx
            .update_settings(|s| s.monitors.mlm2pro.native_wifi.algo_mode = 1);
        assert_eq!(
            pro.shared.desired().info.session_type,
            AlgoMode::Outdoor.code()
        );
    }

    #[tokio::test]
    async fn the_lan_link_is_connecting_until_the_unit_takes_the_sign_in() {
        let f = Fixture::new();
        let shared = Arc::clone(&f.monitor.shared);
        let session = Session::new(shared.desired(), None);
        // The 2026-12-21 log: the banner went "connected" on the open socket,
        // then the unit refused the sign-in. Not connected before that.
        shared.lan_session_changed(&session, false);
        let status = f.monitor.status();
        assert_eq!(status.link, MonitorLinkState::Connecting);
        assert_eq!(status.text, LAN_SIGNING_IN);
        assert!(!status.armed);
        shared.lan_session_changed(&session, true);
        let status = f.monitor.status();
        assert_eq!(status.link, MonitorLinkState::Connected);
        assert_eq!(status.text, "CONNECTED, SETTING UP");
    }

    /// The MLM2PRO driver's V3 engine uses the MLM2PRO's settings: its mode
    /// (Wi-Fi stays Wi-Fi), its ball, and it waits in standby until the
    /// MLM2PRO driver wakes it. Its notices name the MLM2PRO.
    #[tokio::test]
    async fn the_mlm2pro_engine_uses_the_mlm2pro_settings() {
        use crate::launch_monitor::mlm2pro::settings::BallType as ProBall;
        use crate::launch_monitor::mlm2pro::ConnectionMode as Pro;
        let f = Fixture::new();
        f.ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = Pro::NativeWifi;
            s.monitors.mlm2pro.ball_type = ProBall::ProV1;
            s.monitors.mlm2xpro.connection_mode = ConnectionMode::Bluetooth;
            s.monitors.mlm2xpro.ball_type = BallType::Range;
        });
        let (event_tx, _events) = mpsc::unbounded_channel();
        let engine = V3Monitor::with_identity(
            MonitorServices {
                ctx: f.ctx.clone(),
                event_tx,
            },
            V3Identity::Mlm2Pro,
        );
        assert_eq!(engine.mode(), ConnectionMode::Wifi);
        assert_eq!(
            engine.shared.desired().info.ball_type,
            BallType::TitleistProV1.code()
        );
        assert!(
            engine.shared.lock().standby,
            "standby until the MLM2PRO driver wakes it"
        );
        engine.set_standby(false);
        assert!(!engine.shared.lock().standby);
        // The MLM2XPRO's own engine never waits.
        assert!(!f.monitor.shared.lock().standby);
        assert_eq!(f.monitor.mode(), ConnectionMode::Bluetooth);
    }

    /// The MLM2PRO's V3 LAN session (Wi-Fi or USB) behaves like the FW 4.x
    /// one for the Alignment window: once signed in the camera gate opens
    /// and the unit's address is known; once the setup is done the
    /// alignment gate raises its hold (and opens the window) exactly once
    /// per connection; `9000`/`9001` keep the camera streams, `9053` the
    /// level readout; the link's end clears it all.
    #[tokio::test]
    async fn the_mlm2pro_lan_session_opens_the_alignment_like_the_fw4_session() {
        use crate::launch_monitor::mlm2pro::ConnectionMode as Pro;
        let f = Fixture::new();
        f.ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = Pro::Usb;
            s.video.alignment_gate_enabled = true;
        });
        let (event_tx, _events) = mpsc::unbounded_channel();
        let engine = V3Monitor::with_identity(
            MonitorServices {
                ctx: f.ctx.clone(),
                event_tx,
            },
            V3Identity::Mlm2Pro,
        );
        assert!(engine.live_video().is_some(), "USB carries the cameras");
        let shared = Arc::clone(&engine.shared);
        shared.set_lan_ip(Some("192.168.36.1".into()));
        let mut session = Session::new(shared.desired(), None);

        // Still setting up: the camera gate opens, no hold yet.
        shared.lan_session_changed(&session, true);
        let snap = f.ctx.snapshot();
        assert!(snap.mlm2pro().camera_link_connected());
        assert_eq!(snap.mlm2pro().native_wifi_ip, "192.168.36.1");
        assert_eq!(
            snap.alignment_prompt_seq, 0,
            "no prompt before the setup is done"
        );

        // Setup done, nothing asked to arm: the hold, once.
        let now = Instant::now();
        while let Some(message) = session.next_message(now) {
            let value: Value = serde_json::from_slice(&message).unwrap();
            let number = value["CommandNumber"].as_u64().unwrap() as u32;
            if value["CommandID"] == 4029 {
                session.on_message(&fixtures::event(9040, Value::Null), now);
            } else {
                session.on_message(&fixtures::result(number, 0, Value::Null), now);
            }
        }
        assert!(!session.is_setting_up());
        shared.lan_session_changed(&session, true);
        shared.lan_session_changed(&session, true);
        let snap = f.ctx.snapshot();
        assert!(snap.awaiting_alignment());
        assert_eq!(snap.alignment_prompt_seq, 1, "one prompt per connection");
        assert_eq!(
            engine.status().text,
            crate::launch_monitor::mlm2pro::LM_STATUS_ALIGN_UNIT
        );

        // A camera stream and the level feed reach the Alignment window.
        shared.handle(Output::CameraStarted(json!({
            "CameraId": 0, "Url": "rtsp://0.0.0.0:554/rapsodo/live",
            "Width": 768, "Height": 720, "Fps": 20,
        })));
        let stream = engine.active_stream(0).expect("the stream is kept");
        assert_eq!(stream.url, "rtsp://192.168.36.1:554/rapsodo/live");
        shared.handle(Output::AlignmentFeed(json!({
            "tiltAngleStatus": "OK", "tiltAngleStatusScore": 0.1,
        })));
        assert!(f.ctx.snapshot().mlm2pro().tilt.is_some());
        shared.handle(Output::CameraStopped(0));
        assert!(engine.active_stream(0).is_none());
        shared.handle(Output::CameraFailed(1, "refused".into()));
        assert!(f.ctx.snapshot().mlm2pro().camera_stream_errors[1].is_some());
        // Shot Vision refused while the unit is disarmed: no auto-arm, a
        // one-line note for the tile, and the code in the log.
        shared.handle(Output::CameraFailed(
            0,
            "The camera did not start: Command refused (code 8)".into(),
        ));
        assert_eq!(
            f.ctx.snapshot().mlm2pro().camera_stream_errors[0].as_deref(),
            Some("Shot Vision is not available while disarmed on this firmware")
        );
        assert!(!shared.desired().armed, "the unit stays disarmed");
        assert!(f
            .ctx
            .logger
            .snapshot_arc()
            .to_string()
            .contains("Shot Vision was refused while the unit is disarmed (code 8)"),);

        // The link's end clears the camera gate and the hold.
        shared.link_closed();
        let snap = f.ctx.snapshot();
        assert!(!snap.mlm2pro().camera_link_connected());
        assert!(!snap.awaiting_alignment());
        assert!(snap.mlm2pro().tilt.is_none());

        // The MLM2XPRO's Bluetooth link carries no live video; its LAN
        // session's alignment hold follows the gate — the next test.
        assert!(f.monitor.live_video().is_none());
    }

    /// The MLM2XPRO's V3 LAN session (Wi-Fi or USB) raises the alignment
    /// hold exactly like the MLM2PRO's when the gate is on — the arm waits
    /// for the Alignment window, and the banner names the MLM2XPRO — and
    /// raises nothing when the gate is off, so arming is never blocked.
    #[tokio::test]
    async fn xpro_lan_alignment_hold_follows_the_gate() {
        let ladder = |session: &mut Session, now: Instant| {
            while let Some(message) = session.next_message(now) {
                let value: Value = serde_json::from_slice(&message).unwrap();
                let number = value["CommandNumber"].as_u64().unwrap() as u32;
                if value["CommandID"] == 4029 {
                    session.on_message(&fixtures::event(9040, Value::Null), now);
                } else {
                    session.on_message(&fixtures::result(number, 0, Value::Null), now);
                }
            }
        };

        // Gate on: the hold, once per connection, and the arm waits.
        let f = Fixture::new();
        f.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.connection_mode = ConnectionMode::Usb;
            s.video.alignment_gate_enabled = true;
        });
        let shared = Arc::clone(&f.monitor.shared);
        assert!(f.monitor.live_video().is_some(), "USB carries the cameras");
        shared.set_lan_ip(Some("192.168.36.1".into()));
        let mut session = Session::new(shared.desired(), None);
        shared.lan_session_changed(&session, true);
        let now = Instant::now();
        ladder(&mut session, now);
        assert!(!session.is_setting_up());
        shared.lan_session_changed(&session, true);
        shared.lan_session_changed(&session, true);
        let snap = f.ctx.snapshot();
        assert!(snap.awaiting_alignment(), "the gate holds the arm");
        assert_eq!(snap.alignment_prompt_seq, 1, "one prompt per connection");
        assert_eq!(
            f.monitor.status().text,
            V3Identity::Mlm2xPro.align_status(),
            "the banner names the MLM2XPRO"
        );

        // Gate off: nothing is held, so the simulator's arm goes through.
        let f = Fixture::new();
        f.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.connection_mode = ConnectionMode::Usb;
            s.video.alignment_gate_enabled = false;
        });
        let shared = Arc::clone(&f.monitor.shared);
        let mut session = Session::new(shared.desired(), None);
        shared.lan_session_changed(&session, true);
        ladder(&mut session, Instant::now());
        assert!(!session.is_setting_up());
        shared.lan_session_changed(&session, true);
        let snap = f.ctx.snapshot();
        assert!(!snap.awaiting_alignment(), "no hold with the gate off");
        assert_eq!(snap.alignment_prompt_seq, 0, "no prompt with the gate off");
    }

    /// The ball position video's camera command is refused over Bluetooth —
    /// that transport carries no video at all — and accepted over Wi-Fi or
    /// USB (with no unit connected it simply asks for nothing).
    #[tokio::test]
    async fn ball_view_camera_is_refused_over_bluetooth_and_accepted_over_lan() {
        let f = Fixture::new();
        // The Fixture's engine is the MLM2XPRO's, Bluetooth by default.
        let engine = &f.monitor;
        let ext = MonitorExtension::new(Mlm2ProCommand::BallViewCamera { start: true });
        assert!(
            matches!(
                engine.extension_command(ext.clone()),
                Err(MonitorError::Unsupported(_))
            ),
            "Bluetooth carries no video"
        );
        f.ctx
            .update_settings(|s| s.monitors.mlm2xpro.connection_mode = ConnectionMode::Usb);
        let future = engine
            .extension_command(ext)
            .expect("USB carries the cameras");
        future.await;
    }

    /// Drive a LAN session to its setup-done state, so the alignment gate
    /// raises its hold: the shape every hold test starts from.
    fn lan_session_held(f: &Fixture) -> Session {
        f.ctx.update_settings(|s| {
            s.monitors.mlm2xpro.connection_mode = ConnectionMode::Usb;
            s.video.alignment_gate_enabled = true;
        });
        let shared = Arc::clone(&f.monitor.shared);
        shared.set_lan_ip(Some("192.168.36.1".into()));
        let mut session = Session::new(shared.desired(), None);
        shared.lan_session_changed(&session, true);
        let now = Instant::now();
        while let Some(message) = session.next_message(now) {
            let value: Value = serde_json::from_slice(&message).unwrap();
            let number = value["CommandNumber"].as_u64().unwrap() as u32;
            if value["CommandID"] == 4029 {
                session.on_message(&fixtures::event(9040, Value::Null), now);
            } else {
                session.on_message(&fixtures::result(number, 0, Value::Null), now);
            }
        }
        shared.lan_session_changed(&session, true);
        assert!(f.ctx.remote_arm_held(), "the gate holds the arm");
        session
    }

    /// The user's ARM ends the alignment hold — as on the FW 4.x session and
    /// in the MLM2PRO's wrapper — so the later simulator ARMs (the backend
    /// drops them while the hold is up) are no longer dropped, and the arm
    /// the user asked for goes out.
    #[tokio::test]
    async fn xpro_user_arm_ends_the_alignment_hold() {
        let f = Fixture::new();
        lan_session_held(&f);

        f.monitor.arm(ArmIntent::User).await;
        assert!(!f.ctx.remote_arm_held(), "the user's ARM ends the hold");
        assert_eq!(
            f.ctx.snapshot().lm_status,
            LM_STATUS_CONNECTED,
            "the banner stops saying ALIGN"
        );
        assert!(f.monitor.shared.desired().armed, "the arm goes to the unit");
    }

    /// FW 6: the Alignment window's own preview arm is ignored (it never arms
    /// the unit), and a user ARM goes out once without closing any window or
    /// touching the camera streams.
    #[tokio::test]
    async fn v3_alignment_preview_never_arms_and_user_arm_leaves_cameras_alone() {
        let f = Fixture::new();
        lan_session_held(&f);
        f.monitor.arm(ArmIntent::AlignmentPreview).await;
        assert!(!f.monitor.shared.desired().armed, "the preview never arms");
        f.ctx
            .update_ui(|ui| ui.mlm2pro_mut().camera_streams[0] = None);
        f.monitor.arm(ArmIntent::User).await;
        assert!(f.monitor.shared.desired().armed);
        assert_eq!(f.monitor.shared.desired().arm_requests, 1, "one ARM");
    }

    /// Turning the alignment gate off while a session waits — the Settings
    /// page or the phone writes the key — releases the hold in the driver's
    /// settings reaction, and a simulator ready the hold dropped arms the
    /// unit while its link is still up.
    #[tokio::test]
    async fn xpro_gate_off_releases_the_hold() {
        let f = Fixture::new();
        lan_session_held(&f);
        // A simulator ready that arrived during the hold, its link up.
        f.ctx.remember_simulator_ready_dropped();
        f.ctx.update_ui(|ui| {
            ui.simulator_link = crate::state::SimulatorLink {
                phase: crate::state::SimulatorPhase::Connected,
                label: String::new(),
            };
        });

        f.ctx
            .update_settings(|s| s.video.alignment_gate_enabled = false);
        f.monitor.settings_changed().await;

        assert!(!f.ctx.remote_arm_held(), "gate off releases the hold");
        assert_eq!(f.ctx.snapshot().lm_status, LM_STATUS_CONNECTED);
        assert!(
            !f.ctx.take_simulator_ready_dropped(),
            "the remembered ready was honoured (the arm went out)"
        );
    }

    /// The hold ends with the connection: a disconnect releases it, and so
    /// does switching to the Bluetooth link, which carries no alignment.
    #[tokio::test]
    async fn disconnect_and_bluetooth_switch_release_the_hold() {
        let f = Fixture::new();
        lan_session_held(&f);
        f.monitor.disconnect().await;
        assert!(!f.ctx.remote_arm_held(), "a disconnect releases the hold");

        let f = Fixture::new();
        lan_session_held(&f);
        // A driven session on USB, then the user switches to Bluetooth.
        f.monitor.shared.lock().mode = Some(ConnectionMode::Usb);
        f.ctx
            .update_settings(|s| s.monitors.mlm2xpro.connection_mode = ConnectionMode::Bluetooth);
        f.monitor.settings_changed().await;
        assert!(
            !f.ctx.remote_arm_held(),
            "the Bluetooth switch releases the hold"
        );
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

        // Nothing was said about charging: unknown, not "not charging".
        assert_eq!(status.charging, ChargeState::Unknown);
        assert_eq!(unit(&shared.ctx).unwrap().charging, ChargeState::Unknown);

        // The unit starts charging: status and panel both know it.
        let params = serde_json::json!({
            "BatteryStatus": {"Percentage": 60, "IsCharging": 1},
        });
        for output in session.on_message(&fixtures::event(2001, params), Instant::now()) {
            shared.handle(output);
        }
        assert_eq!(f.monitor.status().charging, ChargeState::Charging);
        assert_eq!(unit(&shared.ctx).unwrap().charging, ChargeState::Charging);

        // Unplugged: "not charging", a state of its own.
        let params = serde_json::json!({
            "BatteryStatus": {"Percentage": 60, "IsCharging": 0},
        });
        for output in session.on_message(&fixtures::event(2001, params), Instant::now()) {
            shared.handle(output);
        }
        assert_eq!(f.monitor.status().charging, ChargeState::NotCharging);
        assert_eq!(
            unit(&shared.ctx).unwrap().charging,
            ChargeState::NotCharging
        );

        shared.link_closed();
        assert!(unit(&shared.ctx).is_none());
        assert_eq!(
            f.monitor.status().charging,
            ChargeState::Unknown,
            "the charging state goes with the unit"
        );
        let last = std::iter::from_fn(|| f.events.try_recv().ok()).last();
        assert!(matches!(
            last,
            Some(MonitorEvent::StatusChanged(s)) if s == f.monitor.status()
        ));
    }

    /// FW 6.0.9's `9045` ball view drives the live Ball Detected / Ready
    /// status like the Square Golf's: one StatusChanged per change, none for
    /// the ~1 Hz repeats; firmware that never sends it stays plain READY.
    #[tokio::test]
    async fn the_ball_view_drives_the_ready_status_on_changes_only() {
        let mut f = Fixture::new();
        let shared = Arc::clone(&f.monitor.shared);
        shared.set_unit(Some(ConnectedUnit::default()));
        let now = Instant::now();
        let mut session = Session::new(shared.desired(), None);
        // Finish the handshake, then the unit arms.
        while let Some(message) = session.next_message(now) {
            let command: serde_json::Value = serde_json::from_slice(&message).unwrap();
            let reply = if command["CommandID"] == 4029 {
                fixtures::event(9040, serde_json::Value::Null)
            } else {
                let number = command["CommandNumber"].as_u64().unwrap() as u32;
                fixtures::result(number, 0, serde_json::Value::Null)
            };
            session.on_message(&reply, now);
        }
        session.on_message(&fixtures::event(2023, serde_json::Value::Null), now);
        shared.session_changed(&session);
        assert_eq!(
            f.monitor.status().text,
            "CONNECTED, READY",
            "no ball view yet"
        );
        while f.events.try_recv().is_ok() {}

        let view = |locked: bool, balls: u32| {
            fixtures::event(
                9045,
                serde_json::json!({
                    "allBalls": [], "ballOfInterest": [0, 0],
                    "isLockedOnBallOfInterest": locked, "numActiveBalls": balls,
                }),
            )
        };
        let feed = |session: &mut Session, message: Vec<u8>| {
            for output in session.on_message(&message, now) {
                shared.handle(output);
            }
            shared.session_changed(session);
        };
        let status_events = |f: &mut Fixture| {
            std::iter::from_fn(|| f.events.try_recv().ok())
                .filter(|e| matches!(e, MonitorEvent::StatusChanged(_)))
                .count()
        };
        feed(&mut session, view(false, 0));
        assert_eq!(f.monitor.status().text, "CONNECTED, PLACE BALL");
        assert_eq!(status_events(&mut f), 1);
        for _ in 0..5 {
            feed(&mut session, view(false, 0));
        }
        assert_eq!(status_events(&mut f), 0, "repeats send nothing");
        feed(&mut session, view(false, 1));
        assert_eq!(f.monitor.status().text, "CONNECTED, BALL FOUND");
        feed(&mut session, view(true, 1));
        assert_eq!(f.monitor.status().text, "CONNECTED, READY");
        assert_eq!(status_events(&mut f), 2);
        for _ in 0..5 {
            feed(&mut session, view(true, 1));
        }
        assert_eq!(status_events(&mut f), 0, "a held lock sends nothing");
        feed(&mut session, view(false, 0));
        assert_eq!(f.monitor.status().text, "CONNECTED, PLACE BALL");
        assert_eq!(status_events(&mut f), 1);
    }

    #[test]
    fn tilt_changes_warn_only_while_the_unit_is_not_level() {
        assert_eq!(tilt_log(protocol::Tilt::Level).0, LogLevel::Debug);
        assert_eq!(tilt_log(protocol::Tilt::TooFarForward).0, LogLevel::Warning);
        assert_eq!(tilt_log(protocol::Tilt::TooFarBack).0, LogLevel::Warning);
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

        let temp_guard = crate::testdirs::TempDirGuard::new("mlm2xpro-settings");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = mpsc::unbounded_channel();
        SharedContext::new_in_dir(dir.clone(), tx.clone())
            .update_settings(|s| s.clone_from(&settings));
        let loaded = SharedContext::new_in_dir(dir.clone(), tx).get_settings();
        assert_eq!(loaded.monitors, settings.monitors);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_marker_check_only_looks_for_the_marker() {
        use btleplug::api::CharPropFlags;
        let char_with = |uuid: Uuid| Characteristic {
            uuid,
            service_uuid: Uuid::nil(),
            properties: CharPropFlags::empty(),
            descriptors: Default::default(),
        };
        // The tester's unit: command, event, heartbeat — no marker.
        let three = [
            char_with(protocol::COMMAND),
            char_with(protocol::EVENT),
            char_with(protocol::HEARTBEAT),
        ];
        assert!(!marker_offered(three.iter()), "no marker among the three");
        // A unit that does offer it, unpair included, still counts.
        let with_marker = [
            char_with(protocol::MARKER),
            char_with(protocol::COMMAND),
            char_with(protocol::EVENT),
            char_with(protocol::HEARTBEAT),
            char_with(protocol::UNPAIR),
        ];
        assert!(marker_offered(with_marker.iter()));
    }

    #[test]
    fn reconnect_backoff_grows_caps_and_resets() {
        let t0 = Instant::now();
        let mut state = ReconnectState::default();
        assert_eq!(state.backoff_delay(), Duration::ZERO);
        assert!(!state.suppress_reprovision(t0));

        // Consecutive drops grow: 3 s, 6 s, 12 s, 24 s, cap 30 s.
        let expected = [3u64, 6, 12, 24, 30, 30];
        for (i, secs) in expected.iter().enumerate() {
            state.note_link_lost(t0 + Duration::from_secs(i as u64 * 5), false);
            assert_eq!(state.backoff_delay(), Duration::from_secs(*secs));
        }

        // Healthy for 60 s resets the streak on the next drop, while still
        // suppressing CoAP right after the new drop.
        let connected_at = t0 + Duration::from_secs(100);
        state.note_connected(connected_at);
        let healthy_drop = connected_at + HEALTHY_RESET_AFTER;
        state.note_link_lost(healthy_drop, true);
        assert_eq!(state.streak, 1);
        assert_eq!(state.backoff_delay(), Duration::from_secs(3));
        assert!(state.suppress_reprovision(healthy_drop + Duration::from_secs(19)));
        // The 60 s window is the rule, not the streak: the suppression ends
        // with the drop's age even while the streak is alive.
        assert!(state.suppress_reprovision(healthy_drop + Duration::from_secs(59)));
        assert!(!state.suppress_reprovision(healthy_drop + Duration::from_secs(61)));
        assert!(state.take_stale_session_end());
        assert!(!state.take_stale_session_end());

        // User-initiated connect resets streak and CoAP suppression.
        state.note_user_connect();
        assert_eq!(state.streak, 0);
        assert_eq!(state.backoff_delay(), Duration::ZERO);
        assert!(!state.suppress_reprovision(healthy_drop + Duration::from_secs(20)));
    }

    /// A connect attempt that finds no link — the USB cable case, where there
    /// is no loss to count — backs off like a lost connection does: 3 s
    /// doubling, capped at 30 s, reset by a connect or a user connect. And
    /// the "not connected" line is rate-limited: the first three warn, every
    /// tenth informs, the rest stay out of the log.
    #[test]
    fn failed_connect_attempts_back_off_and_their_log_throttles() {
        let mut state = ReconnectState::default();
        assert_eq!(state.backoff_delay(), Duration::ZERO);
        let expected = [3u64, 6, 12, 24, 30, 30];
        for (i, secs) in expected.iter().enumerate() {
            assert_eq!(state.note_failed_attempt(), i as u32 + 1);
            assert_eq!(state.backoff_delay(), Duration::from_secs(*secs));
        }
        // A successful connect clears the attempt streak.
        state.note_connected(Instant::now());
        assert_eq!(state.attempt_streak, 0);
        assert_eq!(state.backoff_delay(), Duration::ZERO);
        assert_eq!(state.note_failed_attempt(), 1);
        // So does a user connect and a stopped link.
        state.note_user_connect();
        assert_eq!(state.backoff_delay(), Duration::ZERO);
        assert_eq!(state.note_failed_attempt(), 1);
        state.note_link_stopped();
        assert_eq!(state.attempt_streak, 0);

        // The log rate: 1-3 warn, every tenth informs, the rest are silent.
        assert_eq!(usb_attempt_log_level(1), Some(LogLevel::Warning));
        assert_eq!(usb_attempt_log_level(3), Some(LogLevel::Warning));
        assert_eq!(usb_attempt_log_level(4), None);
        assert_eq!(usb_attempt_log_level(9), None);
        assert_eq!(usb_attempt_log_level(10), Some(LogLevel::Info));
        assert_eq!(usb_attempt_log_level(11), None);
        assert_eq!(usb_attempt_log_level(20), Some(LogLevel::Info));
    }

    #[test]
    fn lan_and_usb_caps_expose_live_video_and_alignment_while_ble_does_not() {
        let ble = mode_capabilities(ConnectionMode::Bluetooth);
        assert!(!ble.live_video && !ble.alignment);
        let lan = mode_capabilities(ConnectionMode::Wifi);
        assert!(lan.live_video && lan.alignment);
        let usb = mode_capabilities(ConnectionMode::Usb);
        assert!(usb.live_video && usb.alignment);
    }

    #[test]
    fn xpro_alignment_feed_reaches_shared_ui_state() {
        let dir = crate::testdirs::TempDirGuard::new("xpro-align-feed");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared::with_identity(ctx.clone(), event_tx, V3Identity::Mlm2xPro);
        let payload = json!({
            "Data": {
                "evtID": 9053,
                "tiltAngleStatus": "OK",
                "tiltAngleStatusScore": -0.08,
                "gsrx1": 383, "gsrx2": 96, "gsrx3": 134, "gsrx4": 344,
                "gsry1": 546, "gsry2": 546, "gsry3": 426, "gsry4": 426
            }
        });
        shared.handle(Output::AlignmentFeed(payload));
        let snap = ctx.snapshot();
        assert!(
            snap.mlm2pro().tilt.is_some(),
            "XPRO tilt reaches shared UI state"
        );
        assert!(
            snap.mlm2pro().ball_position.is_some(),
            "XPRO hitting-area sample reaches shared UI state"
        );
        assert_eq!(
            V3Identity::Mlm2xPro.align_status(),
            "CONNECTED, ALIGN YOUR MLM2XPRO"
        );
        assert_eq!(
            V3Identity::Mlm2Pro.align_status(),
            "CONNECTED, ALIGN YOUR MLM2PRO"
        );
    }

    #[test]
    fn mlm2pro_default_desired_matches_previous_fixed_values() {
        let dir = crate::testdirs::TempDirGuard::new("m2p-default-desired");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        ctx.update_settings(|s| s.open_connect.tournament_mode = false);
        // The setting defaults to on and the UI state follows it at startup:
        // sync it, or `desired()` would send the tournament air.
        ctx.refresh_tournament();
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Shared::with_identity(ctx, event_tx, V3Identity::Mlm2Pro);
        shared.lock().club = Some("7I".to_string());
        let desired = shared.desired();
        assert_eq!(desired.sleep, None, "0/0 leaves the unit's own timers");
        assert_eq!(desired.club.as_deref(), Some("7I"), "club sent by default");
        assert_eq!(desired.info.barometer, 1013.25);
        assert_eq!(desired.info.temperature, 21.0);
    }
}
