//! Shared cross-thread application state (`SharedContext` / `UiState`) and the
//! `BackendCommand` channel between UI and Tokio backend workers.
//!
//! ## Concurrency & Lock Ordering Invariants
//! - `SharedContext::ui` holds UI-visible state with `Arc`-backed collections
//!   (`settings`, `shot_store`, `shots`) so `snapshot()` is O(1) at 60 FPS.
//! - Never hold `ui` while locking `logger`, `repaint_ctx`, or `shot_store_io`,
//!   and never perform disk I/O while holding `ui`.
//! - `shot_store_io` serializes all `shots/` directory mutations (`load`,
//!   `record`, `delete`, `attach_shot_video`) so dual-angle `9012`
//!   attachments never clobber Angle 1/Angle 2 or concurrent shots.

use crate::launch_monitor::mlm2pro::Mlm2ProView;
use crate::launch_monitor::{
    ChargeState, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities, MonitorCommand,
    MonitorDescriptor, MonitorHandle, MonitorRegistry, MonitorStateSlot, MonitorStatus,
};
use crate::logger::{AppLogger, LogLevel};
use crate::measurement::ShotRecord;
use crate::open_connect::{ClubData, OpenConnectApiMessage, SimulatorTarget};
use crate::putting_tracker::PuttClip;
use crate::settings::{load_settings_with_warning, resolve_data_dir, save_settings, AppSettings};
use crate::shot_store::{self, SessionSummary, StoredShot};
use crate::updates::UpdateInfo;
use crate::video::ShotClipDownload;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc::UnboundedSender;

/// [`ShotRecord::result`] of shots another connector sent through the relay.
pub const RELAYED_RESULT: &str = "Relayed";

/// Cap the in-memory shot tables; disk (`shots/`) remains the source of truth.
const MAX_IN_MEMORY_SHOTS: usize = 500;

/// How far an announced file's shot-name moment may sit from a stored shot's
/// record time for [`SharedContext::find_shot_near`] to call them the same
/// shot: the unit's clock is set from this computer on connect and a shot is
/// recorded seconds after it was hit, so a minute and a half is generous —
/// and the closest shot within it still wins.
const ANNOUNCED_SHOT_WINDOW: i64 = 90;

fn unix_secs(at: std::time::SystemTime) -> i64 {
    at.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(i64::MIN)
}

/// A dismissible warning notice about an unstable USB or Wi-Fi launch
/// monitor connection. Cleared if the connection mode changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkWarning {
    /// "usb" or "wifi" (never an IP, serial or path).
    pub mode: String,
    /// Plain-English message shown on desktop and phone/tablet.
    pub message: String,
    /// Fixed banner tone (always `Tone::Warning`).
    pub tone: crate::status::Tone,
}

/// Live state of the connector relay listener, shown in Settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RelayStatus {
    #[default]
    Stopped,
    Starting(u16),
    Listening(u16),
    /// The port could not be opened; carries the user-facing reason.
    Failed(String),
}

/// What the link to the simulator is doing, for the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SimulatorPhase {
    /// Nothing: not connected and not looking.
    #[default]
    Idle,
    /// Looking for a simulator on this computer.
    Looking,
    /// Several simulators were found; the user chooses one.
    Choosing,
    /// Trying to connect.
    Connecting,
    /// Connected; [`SimulatorLink::label`] names the simulator.
    Connected,
}

/// The link to the simulator: its phase and what it is, in plain text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SimulatorLink {
    pub phase: SimulatorPhase,
    /// The simulator's label, e.g. "GSPro" or "GSPro or Pureplay (port 921)".
    pub label: String,
}

/// One Search Network result row: a host that answered, with the connection
/// the scan kept on the backend side.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkSearchRow {
    pub addr: String,
    pub port: u16,
    /// "DeviceName (192.168.x.x)", or the address alone when no name came.
    pub display: String,
    /// The program wording for the port, e.g. "Simulator on port 921".
    pub label: String,
}

/// The Search Network state the button and the panel read. The scan itself
/// lives in [`crate::open_connect::network_search`], owned by the backend.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NetworkSearchUi {
    /// True from the click until the panel is closed: scanning, or done
    /// with results waiting for a pick.
    pub active: bool,
    /// The scan's progress while it runs.
    pub progress: Option<(usize, usize)>,
    /// The scan ended: the rows (if any) wait for a pick.
    pub finished: bool,
    /// The hosts that answered, in arrival order.
    pub results: Vec<NetworkSearchRow>,
}

/// Tournament Mode: while it is active, only values the launch monitor
/// measured leave the app, for every simulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tournament {
    /// The setting is off and no recorded round is running.
    #[default]
    Off,
    /// The setting is on.
    On,
    /// A Pureplay recorded round is in progress: forced on whatever the
    /// setting says, and it ends with the link.
    Locked,
}

impl Tournament {
    /// Whether measured-only filtering is active.
    pub fn active(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// A shot's source, for the Tournament Mode rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotSource {
    /// A launch monitor, or a built-in putting camera putt.
    LaunchMonitor,
    /// A built-in putting camera putt; `speed_measured` says whether the
    /// speed is the tracker's own measurement (multiplier 1.0).
    BuiltInPutting(bool),
    /// A made-up test shot.
    TestShot,
    /// A shot from a connector relay client.
    Relay,
    /// A putt of the external putting program: any program can post to the
    /// putting port, so a recorded round does not take it.
    ExternalPutting,
}

/// Whether Tournament Mode takes a shot of this source, and the short reason
/// when it does not. Keep the source rules here.
///
/// With the setting on, only the made-up shots are off; everything else goes
/// out exactly as with the mode off. A recorded round requires measured
/// values, so anything that is not a raw measurement of the unit stays out.
pub fn tournament_source_rejection(state: Tournament, source: ShotSource) -> Option<&'static str> {
    match state {
        Tournament::Off => None,
        Tournament::On => match source {
            ShotSource::TestShot => {
                Some("Test shots are off in Tournament Mode. You can turn it off in the settings.")
            }
            _ => None,
        },
        Tournament::Locked => match source {
            ShotSource::LaunchMonitor => None,
            ShotSource::BuiltInPutting(true) => None,
            ShotSource::BuiltInPutting(false) => {
                Some("Pureplay tournament rounds need the putting speed multiplier at 1.0.")
            }
            ShotSource::TestShot => Some("Test shots are off during a Pureplay tournament round."),
            ShotSource::Relay => {
                Some("Shots from relay clients are off during a Pureplay tournament round.")
            }
            ShotSource::ExternalPutting => Some(
                "Pureplay tournament rounds need the built-in putting camera. You can select \
                 it in the putting settings.",
            ),
        },
    }
}

/// Pureplay's written permission has conditions that hold whatever
/// Tournament Mode says: test shots, relay-client shots and external
/// putting never go to a Pureplay simulator. The built-in putting camera
/// stays: its speed and HLA follow the provenance rules.
pub fn pureplay_source_rejection(source: ShotSource) -> Option<&'static str> {
    match source {
        ShotSource::TestShot => Some("Test shots are not sent to Pureplay."),
        ShotSource::Relay => Some("Shots from relay clients are not sent to Pureplay."),
        ShotSource::ExternalPutting => Some(
            "External putting is not sent to Pureplay. Select the built-in putting camera in \
             the putting settings.",
        ),
        _ => None,
    }
}

/// What the updater is doing, shown in the top bar and on the About page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateInstallState {
    #[default]
    Idle,
    Checking,
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
    Installing,
    /// Installed; the app is closing for the new version to take over.
    Restarting,
    /// The last check or installation failed; carries the user-facing reason.
    Error(String),
}

impl UpdateInstallState {
    /// Nothing else may be started meanwhile.
    pub fn is_busy(&self) -> bool {
        !matches!(self, Self::Idle | Self::Error(_))
    }

    /// An update is being installed, as opposed to looked for.
    pub fn is_installing(&self) -> bool {
        self.is_busy() && *self != Self::Checking
    }
}

/// What the last update check found when there was no update to offer: the
/// channel's own outcome, so the About card and the phone's card can say
/// "No stable release yet" instead of claiming the app is up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// This is the newest release the channel offers.
    UpToDate,
    /// The channel has no release to offer: the stable channel before its
    /// first full release.
    NoReleaseOnChannel,
}

#[derive(Debug, Clone)]
pub enum BackendCommand {
    ConnectGsPro,
    /// The simulator was launched: connect as soon as it is ready.
    ConnectLaunchedGsPro,
    DisconnectGsPro,
    /// Connect to one of the simulators the search found. The chooser
    /// window constructs it.
    #[allow(dead_code)]
    ChooseSimulator(SimulatorTarget),
    /// Stop looking for a simulator, like a disconnect. The chooser window
    /// constructs it.
    #[allow(dead_code)]
    CancelSimulatorChoice,
    /// Start a Search Network scan: the user's click on the "Search Network"
    /// button. Never runs on its own.
    SearchNetworkStart,
    /// Stop a running Search Network scan and close its panel.
    SearchNetworkCancel,
    /// The user picked a Search Network result: connect on the connection
    /// the scan kept and store the address as the fixed one. The panel's row
    /// constructs it.
    SearchNetworkChoose {
        addr: String,
        port: u16,
        label: String,
    },
    SendShot(Box<OpenConnectApiMessage>),
    /// The mock tester's helper: one status message with exactly these
    /// values (ready, ball detected), at once.
    SendSimulatorStatus(bool, Option<bool>),
    SendRawOpenConnectJson(String),
    SendTestShot,
    StartGsPro,
    /// For the active launch monitor.
    Monitor(MonitorCommand),
    /// Like `Monitor`, but the device is only contacted after a short delay.
    /// The driver's bookkeeping (e.g. "the user armed") still happens at once.
    MonitorDelayed(MonitorCommand),
    PuttingEnable,
    PuttingDisable,
    StartPutting,
    StopPutting,
    PuttingToggleAutoClose,
    /// A putt was detected by the native Rust putting tracker.
    SubmitNativePutt {
        putt: crate::putting_tracker::PuttShot,
        bypass_club_check: bool,
    },
    /// The replay clip of a native putt is ready. The file is temporary and is
    /// deleted once handled.
    AttachPuttReplay(PuttClip),
    /// A shot video clip was downloaded to `path` (a temporary file). The
    /// backend moves it into the shot store and offers the replay window when
    /// [`VideoSettings::auto_open_shot_replay`](crate::settings::VideoSettings::auto_open_shot_replay)
    /// is on. Drivers emit this through their monitor event channel.
    ShotClipReady(ShotClipDownload),
    /// A shot's impact data zip was downloaded to `path` (a temporary file).
    /// The backend copies it into the shot store beside the shot's clips and
    /// deletes the temporary file either way. Never affects video flags or
    /// opens replay.
    ShotImpactZipReady {
        shot_id: Option<String>,
        path: std::path::PathBuf,
    },
    /// List the stored sessions in [`UiState::sessions`].
    RefreshSessions,
    /// Show a stored session in the shot list, or the live list for `None`.
    ShowSession(Option<String>),
    /// Empty the shot list, and delete what it shows from disk if set.
    ClearShots {
        delete_files: bool,
    },
    /// Delete a stored session from disk, provided it still has `shots` shots:
    /// the user agreed to no more than that.
    DeleteSession {
        id: String,
        shots: usize,
    },
    SettingsUpdated,
    /// Look for a newer release on GitHub.
    CheckForUpdates,
    /// Install [`UiState::available_update`] and restart the app.
    InstallUpdate,
    /// The same install, asked for from the phone page: `version` is the tag
    /// the page saw, and the backend refuses it when what is available moved
    /// on. A successful install leaves the one-run web marker (K3).
    PhoneInstallUpdate {
        version: String,
    },
    /// Turn off the one-run web override a phone-triggered update left, from
    /// the desktop's Phone & Tablet Page section.
    ClearWebOverride,
    Shutdown,
}

impl From<MonitorCommand> for BackendCommand {
    fn from(command: MonitorCommand) -> Self {
        Self::Monitor(command)
    }
}

#[derive(Debug, Clone)]
pub struct UiState {
    pub gspro_status: String,
    pub gspro_club: String,
    pub gspro_handed: String,
    pub lm_status: String,
    pub lm_battery: String,
    /// Charging state that came with the battery level; cleared with it.
    pub lm_charging: ChargeState,
    pub lm_rssi: String,
    /// The launch monitor the backend is driving. Follows the one selected in
    /// the settings once the previous one is shut down.
    pub active_monitor: LaunchMonitorKind,
    /// Auto detection found the other Rapsodo model while the unit was down.
    /// The shell picks it up and switches through the same path as a manual
    /// switch; a request for the running driver, or one that arrives while
    /// the unit is up, is dropped, never queued.
    pub auto_switch_request: Option<LaunchMonitorKind>,
    /// The connection attempt that detected the other model goes on with the
    /// driver it switched to: the backend connects that driver once it is up
    /// (even with Auto-Connect off) and takes this. A request the shell
    /// drops takes it along.
    pub auto_switch_connect: Option<LaunchMonitorKind>,
    /// The link state the monitor reported, when one has. The page's Connect
    /// and Disconnect rules read it; the live monitor status overrides it
    /// once a driver is up. The e2e harness sets it through its control file.
    pub monitor_link: Option<crate::launch_monitor::MonitorLinkState>,
    /// What the active monitor can do in its current mode.
    pub monitor_capabilities: MonitorCapabilities,
    /// The active monitor is not ready to be armed by the simulator. Set and
    /// cleared by its driver.
    pub remote_arm_held: bool,
    /// Dismissible unstable-connection notice for USB or Wi-Fi.
    pub link_warning: Option<LinkWarning>,
    /// An ARM the unit never confirmed: the driver asked for it, its ack
    /// window expired without the unit answering, and nothing since then
    /// confirmed the ARM. The shared status table shows this as a restart
    /// warning on both surfaces; it clears on any confirmation, on disarm,
    /// on disconnect or on a new session.
    pub arm_unconfirmed: bool,
    /// Bumped once per connection that is held for alignment. The GUI opens
    /// the Alignment window when it sees a new value. Only starts over when
    /// another monitor takes over.
    pub alignment_prompt_seq: u64,
    /// Bumped once per shot video that was attached to a stored shot while
    /// `auto_open_shot_replay` is on. The GUI opens (or focuses) the Shot
    /// Replay window for [`Self::replay_prompt_shot`] when it sees a new
    /// value.
    pub replay_prompt_seq: u64,
    /// The shot [`Self::replay_prompt_seq`] was bumped for.
    pub replay_prompt_shot: Option<String>,
    /// The shot whose "Shot details" window was asked for — the Last Shot
    /// window's header or the replay window's shot picker set it; the shell
    /// takes it on the next frame and opens the window. Consumed here:
    /// `None` again once acted on.
    pub details_request: Option<String>,
    /// State only the active monitor's driver and its windows understand.
    pub monitor_state: MonitorStateSlot,
    /// The unit's readiness and ball state, from whichever driver is active.
    pub ball_wait: crate::launch_monitor::BallWait,
    /// The active monitor's status says it is connected and armed, whichever
    /// driver it is (written by the backend from every status change).
    /// `None` until a driver has reported anything at all: a driver that
    /// never reports readiness gets no status messages, and its shots keep
    /// `Ready=true` as before the feature.
    pub lm_armed: Option<bool>,
    /// The last readiness a driver reported while NOT processing: what the
    /// unit was just before a shot. `None`: no driver reports readiness.
    pub ball_wait_settled: Option<crate::launch_monitor::BallWait>,
    /// Where the last shot stands, for the status messages' gap rule.
    pub shot_gate: crate::open_connect::status::ShotGate,
    /// When the last OpenAPI status message went out, for the reply log: a
    /// 200 with no shot awaiting answers it, and the delay is logged.
    pub status_sent_at: Option<Instant>,
    /// The listed shots, newest first (`Arc` for O(1) snapshot): the live list,
    /// or a stored session while [`Self::live_store`] is set.
    pub shot_store: Arc<Vec<StoredShot>>,
    /// The live list while a stored session is shown instead. The next shot
    /// brings it back.
    pub live_store: Option<Arc<Vec<StoredShot>>>,
    /// [`SessionSummary::id`] of the stored session that is shown.
    pub shown_session: Option<String>,
    /// Stored sessions as of the last [`BackendCommand::RefreshSessions`].
    pub sessions: Arc<Vec<SessionSummary>>,
    /// The putting bar's own state: the fixed words and colour both surfaces
    /// show, never free text.
    pub putting_bar: crate::status::PuttingBar,
    pub putting_enabled: bool,
    /// Putting was turned on by the settings or the user, not merely by the
    /// simulator selecting a putter.
    pub putting_wanted: bool,
    /// Current session shots, newest first (`Arc` for O(1) snapshot).
    pub shots: Arc<Vec<ShotRecord>>,
    pub snackbar: Option<(String, Instant, u64)>,
    /// The newest release, if it is newer than this app.
    pub available_update: Option<UpdateInfo>,
    /// What the last check found when there was no update to offer. `None`
    /// until a check has run, and while an update is available.
    pub update_outcome: Option<UpdateOutcome>,
    pub update_install_state: UpdateInstallState,
    /// The GUI must close: an installed update takes over.
    pub should_exit: bool,
    pub relay_status: RelayStatus,
    /// Port of the connected simulator, which may differ from the settings.
    pub simulator_port: Option<u16>,
    /// The simulator the app is connected to, if any. All protocol and
    /// split-packet decisions follow it.
    pub simulator: Option<SimulatorTarget>,
    /// The link to the simulator, for the UI.
    pub simulator_link: SimulatorLink,
    /// The simulators the search found while more than one listens; the
    /// chooser window offers them. Empty while looking or connected.
    pub simulator_choices: Vec<SimulatorTarget>,
    /// A Search Network run: the button and the panel read it.
    pub network_search: NetworkSearchUi,
    /// Tournament Mode: the setting, or a Pureplay recorded round that
    /// forces it on whatever the setting says.
    pub tournament: Tournament,
    /// True while a Pureplay session runs: Pureplay's written permission
    /// keeps test shots, relay-client shots and external putting out of it,
    /// whatever Tournament Mode says.
    pub pureplay_session: bool,
    /// True while the session runs against a Pureplay target: one discovery
    /// named on this computer (its wire or its OpenConnect JSON), or one
    /// that names itself in its own messages. The rules follow the
    /// connected simulator, whatever the settings choice says.
    pub pureplay_target: bool,
    /// True while the Pureplay host has announced a markerless ball
    /// (SetBallType). It may only add caution: every spin value of a shot
    /// on that link is sent as an estimate, whatever the app's ball setting
    /// says. Reset with the link.
    pub pureplay_markerless: bool,
    /// The launch monitor was last armed by the simulator (OpenConnect 201
    /// or the Pureplay equivalent). A manual ARM, a disarm, or the unit
    /// reporting itself disarmed clears it. When the simulator connection
    /// ends, this is what decides whether the app disarms the unit: a unit
    /// the simulator armed is disarmed after the grace period; a manual
    /// ARM is never overridden.
    pub simulator_armed: bool,
    /// How many ARM requests the user or the simulator made (never the unit's
    /// own re-arm after a shot). Only ever counts up; the floating ball pill
    /// reads it to know a new ARM was asked for.
    pub arm_requests: u32,
    /// The relay is on while Tournament Mode is active: other programs can
    /// send shots the connector cannot verify. Warning flag for the UI.
    pub relay_unverified: bool,
    /// Current settings (`Arc` for O(1) snapshot).
    pub settings: Arc<AppSettings>,
    pub next_shot_number: i32,
}

impl UiState {
    /// Pureplay's written permission, whatever Tournament Mode says: while a
    /// Pureplay session runs (its wire speaks Pureplay), the connected
    /// simulator is a Pureplay target discovery named or one that names
    /// itself, or the active choice is Pureplay (OpenConnect) — the same
    /// simulator on port 921 — test shots, relay-client shots and external
    /// putting never leave the app. The built-in putting camera stays: its
    /// speed and HLA follow the provenance rules.
    pub fn pureplay_simulator_active(&self) -> bool {
        self.pureplay_session
            || self.pureplay_target
            || self.settings.open_connect.simulator
                == crate::settings::Simulator::PureplayOpenConnect
    }

    pub fn new(settings: AppSettings) -> Self {
        let lm_status = initial_lm_status(&settings);
        Self {
            gspro_status: "NOT CONNECTED".to_string(),
            gspro_club: String::new(),
            gspro_handed: String::new(),
            lm_status,
            lm_battery: String::new(),
            lm_charging: ChargeState::default(),
            lm_rssi: String::new(),
            active_monitor: settings.monitors.active_monitor,
            auto_switch_request: None,
            auto_switch_connect: None,
            monitor_link: None,
            monitor_capabilities: MonitorCapabilities::NONE,
            remote_arm_held: false,
            link_warning: None,
            arm_unconfirmed: false,
            alignment_prompt_seq: 0,
            replay_prompt_seq: 0,
            replay_prompt_shot: None,
            details_request: None,
            monitor_state: MonitorStateSlot::default(),
            ball_wait: crate::launch_monitor::BallWait::default(),
            lm_armed: None,
            ball_wait_settled: None,
            shot_gate: Default::default(),
            status_sent_at: None,
            shot_store: Arc::new(Vec::new()),
            live_store: None,
            shown_session: None,
            sessions: Arc::new(Vec::new()),
            putting_bar: crate::status::PuttingBar::default(),
            putting_enabled: false,
            putting_wanted: false,
            shots: Arc::new(Vec::new()),
            snackbar: None,
            available_update: None,
            update_outcome: None,
            update_install_state: UpdateInstallState::default(),
            should_exit: false,
            relay_status: RelayStatus::default(),
            simulator_port: None,
            simulator: None,
            simulator_link: SimulatorLink::default(),
            simulator_choices: Vec::new(),
            network_search: NetworkSearchUi::default(),
            tournament: if settings.open_connect.tournament_mode {
                Tournament::On
            } else {
                Tournament::Off
            },
            pureplay_session: false,
            pureplay_target: false,
            pureplay_markerless: false,
            simulator_armed: false,
            arm_requests: 0,
            relay_unverified: settings.open_connect.enable_api_relay
                && settings.open_connect.tournament_mode,
            settings: Arc::new(settings),
            next_shot_number: 0,
        }
    }

    /// The list new shots go to, shown or not.
    fn live_list(&mut self) -> &mut Vec<StoredShot> {
        Arc::make_mut(self.live_store.as_mut().unwrap_or(&mut self.shot_store))
    }

    /// Stop showing a stored session.
    fn show_live_list(&mut self) {
        self.shown_session = None;
        if let Some(live) = self.live_store.take() {
            self.shot_store = live;
        }
    }
}

/// Whether `clip` shows the putt `stored`, which has none yet. Putts are told
/// apart by their measurements: the next one may be stored before the clip of
/// this one is encoded.
fn is_putt_of(stored: &StoredShot, clip: &PuttClip) -> bool {
    let same = |a: f64, b: f32| (a - b as f64).abs() < 1e-6;
    stored.angle1.is_none()
        && same(stored.shot.ball_speed, clip.ball_speed)
        && same(stored.shot.hla, clip.hla_deg)
}

fn initial_lm_status(settings: &AppSettings) -> String {
    if settings.launch_monitor.auto_start_launch_monitor {
        "Watching for bluetooth devices...".to_string()
    } else {
        "NOT CONNECTED".to_string()
    }
}

/// What is not in the session's CSV yet, because a spreadsheet program had it
/// locked.
#[derive(Default)]
struct CsvBacklog {
    shots: Vec<ShotRecord>,
    /// Rows to replace: the file, the row in it, and the new one.
    changes: Vec<(PathBuf, ShotRecord, ShotRecord)>,
}

/// Work for the shot store's ordered worker. Every disk write goes through
/// one queue, in the order the shots and club data arrived: a late club
/// update can never overtake the write of the shot it belongs to, and two
/// shots in quick succession never claim the same id. The queue keeps the
/// shot path — the task that forwarded the shot — free of disk I/O.
enum ShotStoreJob {
    /// A recorded shot — id chosen and lists updated on the caller: its JSON
    /// and the session CSV are written here, in arrival order.
    Record(Box<StoredShot>),
    /// Club data for a shot the lists already carried and the caller
    /// updated: write the stored shot and its CSV line.
    AttachClub {
        before: Box<ShotRecord>,
        stored: Box<StoredShot>,
    },
    /// Club data whose shot the lists did not carry: find it on disk.
    AttachClubSearch { number: i32, club: ClubData },
    /// A stored shot whose video flag changed: rewrite its JSON.
    Rewrite(Box<StoredShot>),
    /// Everything sent before this job is done when its reply fires.
    Barrier(Sender<()>),
}

/// The shot store's ordered worker: one thread drains the queue, so writes
/// keep arrival order — a shot's own write always precedes the club data
/// update that follows it — and no shot path is blocked by disk I/O. The
/// thread ends when every context holding the queue is dropped.
fn run_shot_store_worker(ctx: SharedContext, rx: Receiver<ShotStoreJob>) {
    for job in rx {
        match job {
            ShotStoreJob::Record(stored) => ctx.record_shot_to_disk(&stored),
            ShotStoreJob::AttachClub { before, stored } => {
                ctx.attach_club_to_disk(&before, &stored)
            }
            ShotStoreJob::AttachClubSearch { number, club } => {
                ctx.attach_club_search_to_disk(number, &club)
            }
            ShotStoreJob::Rewrite(stored) => ctx.rewrite_stored_to_disk(&stored),
            ShotStoreJob::Barrier(reply) => {
                let _ = reply.send(());
            }
        }
    }
}

/// The newest stored shot of `session` with `shot_number`, without reading
/// every stored shot: the ids carry the number (`shot-<date>-<time>-<number>`)
/// and sort with the time, so the folder listing yields the few candidates
/// and only those are read. `None` when no candidate matches — the caller
/// then falls back to the full load for ids of an older format.
fn find_stored_by_number(shots_dir: &Path, session: &str, shot_number: i32) -> Option<StoredShot> {
    let mut ids: Vec<String> = Vec::new();
    // Grouped layout: the session's own folder, one json per shot.
    let session_dir = shot_store::shot_dir(shots_dir, session);
    if let Ok(entries) = std::fs::read_dir(&session_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem() else {
                continue;
            };
            let id = stem.to_string_lossy().into_owned();
            if shot_store::id_carries_number(&id, shot_number) {
                ids.push(id);
            }
        }
    }
    // Ungrouped layout: a folder per shot at the top.
    if let Ok(entries) = std::fs::read_dir(shots_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir() && shot_store::id_carries_number(&name, shot_number) {
                ids.push(name);
            }
        }
    }
    ids.sort();
    ids.reverse(); // the ids sort with the time: newest first
    for id in ids {
        let matches = |s: &StoredShot| {
            s.id == id && s.shot.shot_number == shot_number && s.shot.result != RELAYED_RESULT
        };
        // The grouped meta first, then the ungrouped folder.
        if let Some(stored) = shot_store::read_shot(&session_dir.join(format!("{id}.json")))
            .filter(|s| matches(s) && s.session == session)
        {
            return Some(stored.in_session(session, true));
        }
        if let Some(stored) = shot_store::read_shot(
            &shot_store::shot_dir(shots_dir, &id).join(shot_store::SHOT_META_FILE),
        )
        .filter(|s| matches(s) && s.session == session)
        {
            return Some(stored);
        }
    }
    None
}

/// How many state-change messages a status API stream may lag behind before it
/// is told to resync.
const API_EVENT_CAPACITY: usize = 64;

/// Keeps one web stream counted as a listener for state-change wakes.
pub struct StateWatchGuard(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for StateWatchGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
pub struct SharedContext {
    pub ui: Arc<Mutex<UiState>>,
    pub data_dir: PathBuf,
    pub settings_path: PathBuf,
    pub logger: AppLogger,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    /// Repaints asked for so far: the test knob that shows an idle search
    /// (and the screens around it) runs on no repaint timer.
    repaints: Arc<AtomicU64>,
    /// Bumped on every UI or settings change, so the tablet page can rebuild
    /// its shared snapshot only when something actually moved.
    state_rev: Arc<AtomicU64>,
    /// Woken after every state change while a web stream is listening, so the
    /// tablet page and the status API stream push at once instead of on a
    /// timer. Waking is one atomic load when nobody listens.
    state_notify: Arc<tokio::sync::Notify>,
    /// How many web stream producers are listening on `state_notify`.
    state_watchers: Arc<std::sync::atomic::AtomicUsize>,
    /// One small message per state change (the new revision) for the status
    /// API streams. Sent only while a stream listens; a stream that lags gets
    /// a `resync` event and a full snapshot.
    api_events: tokio::sync::broadcast::Sender<u64>,
    /// How many status API streams listen on `api_events`.
    api_listeners: Arc<std::sync::atomic::AtomicUsize>,
    /// Set by the first change after a stream's last look: the following
    /// changes of the same burst send nothing (the look that is already on
    /// its way will see them), so a shot's run of setters wakes the streams
    /// once, not once per setter.
    api_pending: Arc<std::sync::atomic::AtomicBool>,
    /// Bumped only when the settings document changes: the tablet page loads
    /// its settings model on its own, and this tells it when to load again —
    /// not with every shot.
    settings_rev: Arc<AtomicU64>,
    /// How many times a page asked for `/api/settings`: the headless boot
    /// check reads it to prove the page booted, paired and loaded its
    /// settings model — a page that fails to boot never asks.
    pub settings_fetches: Arc<AtomicUsize>,
    /// Test knob: when non-zero, the page gets one held resource (see the
    /// `/__hold` route) so a headless browser stays on the page long enough
    /// for its asynchronous boot to finish before the screenshot fires.
    pub boot_hold_ms: Arc<AtomicU64>,
    shot_store_io: Arc<Mutex<()>>,
    /// The ordered shot-store worker's queue. `None` in the worker's own
    /// copy of the context, so dropping every other context ends the thread.
    shot_store_tx: Option<Sender<ShotStoreJob>>,
    /// The session of this run, see [`shot_store`].
    session_id: Arc<str>,
    csv_backlog: Arc<Mutex<CsvBacklog>>,
    cmd_tx: UnboundedSender<BackendCommand>,
    headless: bool,
    /// When the last Tournament Mode refusal was shown, so repeated ones do
    /// not log or pop up more than once per ten seconds.
    tournament_notice: Arc<Mutex<Option<Instant>>>,
    /// Weak, because the driver itself holds a context.
    monitor: Arc<Mutex<Option<Weak<dyn LaunchMonitor>>>>,
    /// Shot videos coming off the unit right now, so an update triggered from
    /// the phone waits for them instead of cutting a download in half.
    shot_downloads: Arc<AtomicUsize>,
    /// A putt is being tracked right now (the built-in tracker is following
    /// the ball), so a phone-triggered restart waits for it.
    putt_in_progress: Arc<AtomicBool>,
    /// The built-in webcam putting tracker's live running flag, shared in at
    /// startup (`AppShell::new`); the drop rule reads it, so a tracker stop
    /// is visible at once without a UI frame passing. A fresh `false` flag
    /// stands in where no tracker exists (headless runs, tests).
    putting_camera_running: Arc<Mutex<Arc<AtomicBool>>>,
    /// Set while a phone-triggered install runs: the one-run web marker is
    /// written for that install and for no other.
    phone_update_pending: Arc<AtomicBool>,
    /// The hotkey remote's engine, owned by the context so the web actions
    /// and the backend share one controller; `None` until something needs
    /// it (and on a computer with no injection backend).
    remote_ctrl: Arc<Mutex<Option<Arc<crate::remote::RemoteController>>>>,
    /// Serializes the first spawn of [`Self::remote_ctrl`] so concurrent
    /// callers do not double-spawn while keeping readers of `remote_ctrl`
    /// unblocked during the backend probe.
    remote_init: Arc<Mutex<()>>,
    /// The one-run web override a phone-triggered update left behind: the
    /// port and connection the page ran on, served again after the restart
    /// even when the saved setting is off. Deleted as soon as it is read.
    web_override: Arc<Mutex<Option<WebOverride>>>,
    /// What this start found about an update restart (see `update_restart`);
    /// taken once the restarted app is up.
    update_restart: Arc<Mutex<Option<crate::update_restart::Startup>>>,
}

/// The port and connection a phone-triggered update restarts the page on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebOverride {
    pub port: u16,
    pub tls: crate::settings::WebTlsMode,
}

/// The optional payloads a clip brings with it: the overlay side car
/// and the details record. Both are optional inside, so the struct is
/// always passed and its fields say what came.
pub struct ClipExtras<'a> {
    /// The overlay side car to save beside the shot's clips.
    pub overlay: Option<&'a crate::impact_overlay::ImpactOverlay>,
    /// The compact record to store in the shot's own JSON.
    pub details: Option<&'a crate::shot_details::ShotDetails>,
}

impl SharedContext {
    pub fn new(cmd_tx: UnboundedSender<BackendCommand>) -> Self {
        Self::new_in_dir(resolve_data_dir(), cmd_tx)
    }

    pub(crate) fn new_in_dir(data_dir: PathBuf, cmd_tx: UnboundedSender<BackendCommand>) -> Self {
        let settings_path = data_dir.join("Settings.json");
        let log_path = data_dir.join("appLog.log");
        // An update restart keeps the old run's log before the logger opens.
        let restart = crate::update_restart::begin_startup(
            &data_dir,
            crate::update_restart::after_update_from(),
            crate::update_restart::now_unix(),
        );
        let (settings, load_warning) = load_settings_with_warning(&settings_path);
        // A Trace run keeps the previous log: a crash or a restart must not
        // lose the evidence a tester is about to export. The backup folder is
        // size-bound (see `prune_backups`).
        let keep_previous_log = settings.application_settings.rotate_log_on_startup
            && (settings.application_settings.backup_log_on_rotate
                || settings.application_settings.log_level == LogLevel::Trace);
        let logger = AppLogger::new_with_rotation(
            log_path,
            settings.application_settings.rotate_log_on_startup,
            keep_previous_log,
        );
        logger.set_level(settings.application_settings.log_level);
        restart.announce(&logger);
        let mut ui_state = UiState::new(settings);
        // The GUI may draw before the backend has created the driver, so start
        // from what that driver is going to report.
        let kind = ui_state.active_monitor;
        if let Some(monitor) = MonitorRegistry::with_defaults().descriptor(kind) {
            ui_state.monitor_capabilities = *(monitor.capabilities)(&ui_state.settings);
        }
        let ui = Arc::new(Mutex::new(ui_state));

        let (shot_store_tx, shot_store_rx) = std::sync::mpsc::channel::<ShotStoreJob>();
        let ctx = Self {
            ui,
            data_dir,
            settings_path,
            logger,
            repaint_ctx: Arc::new(Mutex::new(None)),
            repaints: Arc::new(AtomicU64::new(0)),
            state_rev: Arc::new(AtomicU64::new(0)),
            state_notify: Arc::new(tokio::sync::Notify::new()),
            state_watchers: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            api_events: tokio::sync::broadcast::channel(API_EVENT_CAPACITY).0,
            api_listeners: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            api_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            settings_rev: Arc::new(AtomicU64::new(0)),
            settings_fetches: Arc::new(AtomicUsize::new(0)),
            boot_hold_ms: Arc::new(AtomicU64::new(0)),
            shot_store_io: Arc::new(Mutex::new(())),
            shot_store_tx: Some(shot_store_tx),
            session_id: shot_store::new_session_id(chrono::Local::now()).into(),
            csv_backlog: Arc::default(),
            cmd_tx,
            headless: false,
            tournament_notice: Arc::new(Mutex::new(None)),
            monitor: Arc::new(Mutex::new(None)),
            shot_downloads: Arc::new(AtomicUsize::new(0)),
            putt_in_progress: Arc::new(AtomicBool::new(false)),
            putting_camera_running: Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))),
            phone_update_pending: Arc::new(AtomicBool::new(false)),
            remote_ctrl: Arc::new(Mutex::new(None)),
            remote_init: Arc::new(Mutex::new(())),
            web_override: Arc::new(Mutex::new(None)),
            update_restart: Arc::new(Mutex::new(Some(restart))),
        };
        // The shot store's ordered worker: one thread drains the queue, so
        // every disk write happens in arrival order and no shot path waits
        // for one. The worker's own copy holds no sender, so the thread ends
        // when every other context is dropped.
        let worker_ctx = Self {
            shot_store_tx: None,
            ..ctx.clone()
        };
        let _ = std::thread::Builder::new()
            .name("shot-store".to_string())
            .spawn(move || run_shot_store_worker(worker_ctx, shot_store_rx));
        if let Some(warn) = load_warning {
            ctx.show_snackbar(warn, 8);
        }
        ctx
    }

    /// Shot videos coming off the unit: a transfer starts and ends through
    /// these, so a phone-triggered update can wait for them.
    pub fn shot_download_started(&self) {
        self.shot_downloads.fetch_add(1, Ordering::SeqCst);
    }

    pub fn shot_download_finished(&self) {
        self.shot_downloads.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn shot_downloads_running(&self) -> bool {
        self.shot_downloads.load(Ordering::SeqCst) > 0
    }

    /// The built-in tracker reports where it is: a putt in progress holds off
    /// a phone-triggered restart.
    pub fn set_putt_in_progress(&self, in_progress: bool) {
        self.putt_in_progress.store(in_progress, Ordering::SeqCst);
    }

    pub fn putt_in_progress(&self) -> bool {
        self.putt_in_progress.load(Ordering::SeqCst)
    }

    /// Share the built-in webcam putting tracker's live running flag (see the
    /// field): the drop rule reads it, so a stop is visible at once.
    pub fn set_putting_camera_state(&self, running: Arc<AtomicBool>) {
        *self
            .putting_camera_running
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = running;
    }

    /// Whether the built-in webcam putting tracker camera is actually running.
    pub fn putting_camera_running(&self) -> bool {
        self.putting_camera_running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .load(Ordering::SeqCst)
    }

    /// Whether the external putting app is actually connected (never while
    /// the built-in webcam tracker is selected).
    pub fn external_putting_connected(&self) -> bool {
        use crate::status::PuttingBar;
        self.read_ui(|ui| {
            !ui.settings.putting.use_native_putting
                && ui.putting_enabled
                && matches!(
                    ui.putting_bar,
                    PuttingBar::Connected
                        | PuttingBar::Ready
                        | PuttingBar::PutterNotSelected
                        | PuttingBar::PuttReceived
                        | PuttingBar::ShotSent
                )
        })
    }

    /// This process was started by the built-in update (`--after-update`).
    pub fn started_by_update(&self) -> bool {
        crate::update_restart::after_update_from().is_some()
    }

    /// The restarted app is up (first frame drawn, or headless startup done):
    /// an update restart deletes its evidence files. Cheap after the first
    /// call; a start by hand keeps them.
    pub fn finish_update_restart(&self) {
        let startup = self
            .update_restart
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(startup) = startup {
            crate::update_restart::finish_startup(&self.data_dir, &startup, &self.logger);
        }
    }

    /// The one-run web override, set at startup from the marker a phone
    /// trigger left and read by the web manager and the update writer.
    pub fn set_web_override(&self, override_: Option<WebOverride>) {
        *self.web_override.lock().unwrap() = override_;
    }

    pub fn web_override(&self) -> Option<WebOverride> {
        *self.web_override.lock().unwrap()
    }

    /// The connection choice the page runs on now: the saved setting, unless
    /// this run is serving the one-run override the saved setting is off.
    pub fn effective_web_tls(&self) -> crate::settings::WebTlsMode {
        match self.web_override() {
            Some(override_) => override_.tls,
            None => self.get_settings().web.tls,
        }
    }

    /// Set while a phone-triggered install runs, so the marker is written for
    /// it and only for it.
    pub fn set_phone_update_pending(&self, pending: bool) {
        self.phone_update_pending.store(pending, Ordering::SeqCst);
    }

    pub fn phone_update_pending(&self) -> bool {
        self.phone_update_pending.load(Ordering::SeqCst)
    }

    /// Mark this run as `--headless`: there is no window to show anything in.
    pub fn with_headless(mut self, headless: bool) -> Self {
        self.headless = headless;
        self
    }

    pub fn is_headless(&self) -> bool {
        self.headless
    }

    /// A handle to the same state whose [`send`](Self::send) goes to `cmd_tx`
    /// instead of the backend.
    pub fn with_command_sink(&self, cmd_tx: UnboundedSender<BackendCommand>) -> Self {
        Self {
            cmd_tx,
            ..self.clone()
        }
    }

    fn lock_ui(&self) -> std::sync::MutexGuard<'_, UiState> {
        self.ui.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Read the UI state without cloning it. `f` runs under the `ui` lock: it
    /// must not call back into the context or do I/O.
    pub fn read_ui<R>(&self, f: impl FnOnce(&UiState) -> R) -> R {
        f(&self.lock_ui())
    }

    /// Change the UI state and repaint. Same rules for `f` as in
    /// [`read_ui`](Self::read_ui).
    pub fn update_ui<R>(&self, f: impl FnOnce(&mut UiState) -> R) -> R {
        let result = f(&mut self.lock_ui());
        self.request_repaint();
        result
    }

    /// Make `monitor` the one [`monitor_status`](Self::monitor_status) reports.
    pub fn set_active_monitor(&self, monitor: &MonitorHandle) {
        *self.monitor.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(monitor));
        let (kind, capabilities) = (monitor.kind(), *monitor.capabilities());
        self.update_ui(|ui| {
            ui.active_monitor = kind;
            ui.monitor_capabilities = capabilities;
        });
    }

    /// Forget everything about the previous monitor, which must be shut down,
    /// and present `next` as the active one.
    pub fn reset_monitor_state(&self, next: &MonitorDescriptor) {
        self.update_ui(|ui| {
            ui.active_monitor = next.kind;
            // A switch request for the monitor that just went is stale.
            ui.auto_switch_request = None;
            ui.monitor_capabilities = *(next.capabilities)(&ui.settings);
            ui.lm_status = initial_lm_status(&ui.settings);
            ui.lm_battery.clear();
            ui.lm_charging = ChargeState::default();
            ui.lm_rssi.clear();
            ui.remote_arm_held = false;
            ui.link_warning = None;
            ui.arm_unconfirmed = false;
            ui.alignment_prompt_seq = 0;
            ui.monitor_state = MonitorStateSlot::default();
            ui.ball_wait = crate::launch_monitor::BallWait::default();
            ui.lm_armed = None;
            ui.ball_wait_settled = None;
        });
    }

    /// `None` while the backend is not running.
    pub fn monitor_status(&self) -> Option<MonitorStatus> {
        let monitor = {
            let guard = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref()?.upgrade()?
        };
        Some(monitor.status())
    }

    pub fn set_monitor_capabilities(&self, capabilities: MonitorCapabilities) {
        self.update_ui(|ui| ui.monitor_capabilities = capabilities);
    }

    /// Show a dismissible unstable-connection warning for `"usb"` or `"wifi"`.
    pub fn set_link_warning(&self, mode: &str, message: impl Into<String>) {
        self.update_ui(|ui| {
            ui.link_warning = Some(LinkWarning {
                mode: mode.to_string(),
                message: message.into(),
                tone: crate::status::Tone::Warning,
            });
        });
    }

    /// Clear any active unstable-connection warning (user dismiss or mode switch).
    pub fn clear_link_warning(&self) {
        let cleared = {
            let mut guard = self.lock_ui();
            guard.link_warning.take().is_some()
        };
        if cleared {
            self.request_repaint();
        }
    }

    /// Whether the active monitor must not be armed by the simulator for now.
    pub fn remote_arm_held(&self) -> bool {
        self.lock_ui().remote_arm_held
    }

    /// Hold simulator ARMs until the user has aligned the unit, and prompt the
    /// active monitor's UI panel to open its alignment window.
    pub fn hold_for_alignment(&self) {
        self.update_ui(|ui| {
            ui.remote_arm_held = true;
            ui.alignment_prompt_seq += 1;
        });
    }

    /// Allow simulator ARMs again, returning whether they were held.
    pub fn release_remote_arm(&self) -> bool {
        let was = std::mem::take(&mut self.lock_ui().remote_arm_held);
        if was {
            self.request_repaint();
        }
        was
    }

    /// Remember that a simulator ready (OpenConnect `201` or the Pureplay
    /// equivalent) arrived while the alignment hold dropped it, so Start
    /// Session can honour it. Set and taken by the generic simulator side;
    /// only the MLM2PRO has the hold, so only it ever sees this.
    pub fn remember_simulator_ready_dropped(&self) {
        self.update_ui(|ui| ui.mlm2pro_mut().simulator_ready_dropped = true);
    }

    /// Take the remembered simulator ready, clearing it.
    pub fn take_simulator_ready_dropped(&self) -> bool {
        let mut taken = false;
        self.update_ui(|ui| {
            taken = std::mem::replace(&mut ui.mlm2pro_mut().simulator_ready_dropped, false);
        });
        taken
    }

    pub fn set_repaint_ctx(&self, ctx: egui::Context) {
        {
            let mut guard = self.repaint_ctx.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ctx.clone());
        }
        self.logger.set_repaint_ctx(ctx);
    }

    pub fn request_repaint(&self) {
        // Every state change asks for a repaint, so the repaint count is the
        // universal "something moved" signal the tablet snapshot cache keys on.
        // Read-only paths never repaint, so this cannot cause false rebuilds.
        let rev = self.note_state_change();
        self.repaints.fetch_add(1, Ordering::Relaxed);
        let ctx_opt = self
            .repaint_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ctx) = ctx_opt {
            ctx.request_repaint();
        }
        // Last, after all the existing work: wake the web streams. No await,
        // no new lock, no clone, no allocation; with no stream open it is one
        // atomic load. The streams coalesce the wakes themselves.
        if self.state_watchers.load(Ordering::SeqCst) > 0 {
            self.state_notify.notify_waiters();
        }
        // The status API streams get the revision as one message: a slot
        // write, never an await, nothing built here. With no stream open the
        // cost is one atomic load. What changed is worked out on the stream's
        // own task, not on the caller's thread.
        if self.api_listeners.load(Ordering::SeqCst) > 0
            && !self.api_pending.swap(true, Ordering::SeqCst)
        {
            let _ = self.api_events.send(rev);
        }
    }

    /// Subscribes a status API stream to state-change messages. Hold the
    /// guard as long as the receiver is used.
    /// A stream calls this right before it looks at the state: changes from
    /// here on send a new message.
    pub fn api_look_starts(&self) {
        self.api_pending.store(false, Ordering::SeqCst);
    }

    pub fn subscribe_api_events(&self) -> (tokio::sync::broadcast::Receiver<u64>, StateWatchGuard) {
        self.api_listeners.fetch_add(1, Ordering::SeqCst);
        // Subscribed after the count: a change in between is caught by the
        // stream's first check.
        (
            self.api_events.subscribe(),
            StateWatchGuard(self.api_listeners.clone()),
        )
    }

    /// Registers a web stream producer for state-change wakes; hold the guard
    /// for as long as the stream listens.
    pub fn watch_state_changes(&self) -> StateWatchGuard {
        self.state_watchers.fetch_add(1, Ordering::SeqCst);
        StateWatchGuard(self.state_watchers.clone())
    }

    /// Completes at the next state change after it was created (create it
    /// before reading [`state_revision`](Self::state_revision) so no change
    /// slips between the two).
    pub fn state_changed(&self) -> tokio::sync::futures::Notified<'_> {
        self.state_notify.notified()
    }

    /// The current state revision; the tablet snapshot cache keys on it.
    pub fn state_revision(&self) -> u64 {
        self.state_rev.load(Ordering::SeqCst)
    }

    /// Record that the state moved, so shared readers (the tablet snapshot
    /// cache) rebuild once. Called from [`request_repaint`](Self::request_repaint),
    /// which every mutator goes through.
    pub fn note_state_change(&self) -> u64 {
        self.state_rev.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The settings-document revision: the tablet page carries it in its
    /// snapshot and reloads its settings model when it moves.
    pub fn settings_revision(&self) -> u64 {
        self.settings_rev.load(Ordering::SeqCst)
    }

    /// The repaints asked for so far: an idle search and the screens around
    /// it ask for none, so the count stays while nothing changes.
    #[cfg(test)]
    pub fn repaint_count(&self) -> u64 {
        self.repaints.load(Ordering::Relaxed)
    }

    /// Queue a command for the backend. A monitor disconnect names the
    /// source location that asked for it (UI, tray, phone page, a prompt),
    /// so the log always shows who ended a session.
    #[track_caller]
    pub fn send(&self, cmd: impl Into<BackendCommand>) {
        let cmd = cmd.into();
        // Disconnect and Disarm are logged with where they were requested
        // from: the reason is the caller (a round end, a gone simulator, a
        // disconnect, the user's button).
        let disconnect = matches!(cmd, BackendCommand::Monitor(MonitorCommand::Disconnect));
        let disarm = matches!(cmd, BackendCommand::Monitor(MonitorCommand::Disarm));
        if disconnect || disarm {
            let at = std::panic::Location::caller();
            let what = if disconnect { "Disconnect" } else { "Disarm" };
            self.logger
                .info(format!("{what} requested from {}:{}", at.file(), at.line()));
        }
        // An ARM is logged the same way, with who asked (user, simulator or
        // the alignment preview), so a live run shows where it came from.
        if let BackendCommand::Monitor(MonitorCommand::Arm(intent)) = &cmd {
            let at = std::panic::Location::caller();
            self.logger.info(format!(
                "Arm requested from {}:{} ({intent:?})",
                at.file(),
                at.line()
            ));
        }
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn snapshot(&self) -> UiState {
        self.lock_ui().clone()
    }

    pub fn get_settings(&self) -> AppSettings {
        (*self.lock_ui().settings).clone()
    }

    /// Whether the log level admits debug output. Lets hot paths skip building
    /// diagnostics that would be dropped.
    pub fn verbose_diagnostics(&self) -> bool {
        self.logger.level() >= LogLevel::Debug
    }

    pub fn update_settings<F: FnOnce(&mut AppSettings)>(&self, f: F) {
        let previous = self.lock_ui().settings.clone();
        let updated = {
            let mut guard = self.lock_ui();
            let mut next = (*guard.settings).clone();
            f(&mut next);
            let arc = Arc::new(next);
            guard.settings = Arc::clone(&arc);
            // Set under the lock so concurrent updates cannot leave a stale level.
            self.logger.set_level(arc.application_settings.log_level);
            arc
        };
        // One line per changed key before it is saved: the key and the old and
        // new value for everything that is not secret; secrets, device ids,
        // MACs and addresses never travel in it (settings.rs).
        crate::settings::log_changed_settings(&self.logger, &previous, &updated);
        // The hardware jobs read the current answer without a handle to the
        // settings: every change mirrors the choices and the stored result.
        crate::video::hardware::sync_settings(&updated.video);
        if let Err(e) = save_settings(&self.settings_path, &updated) {
            self.logger
                .error(format!("Error saving Settings.json: {e}"));
        }
        self.settings_rev.fetch_add(1, Ordering::SeqCst);
        // The remote's gates follow every settings write: the enabled and
        // BringToFront switches live in the Remote section.
        self.remote_sync();
        // The in-memory settings changed either way, so the backend must follow.
        self.send(BackendCommand::SettingsUpdated);
        self.request_repaint();
    }

    pub fn next_shot_number(&self) -> i32 {
        let mut guard = self.lock_ui();
        guard.next_shot_number += 1;
        guard.next_shot_number
    }

    pub fn current_club(&self) -> String {
        self.lock_ui().gspro_club.clone()
    }

    pub fn current_handed(&self) -> String {
        self.lock_ui().gspro_handed.clone()
    }

    pub fn set_gspro_status(&self, s: impl Into<String>) {
        self.lock_ui().gspro_status = s.into();
        self.request_repaint();
    }

    /// The current simulator status, without cloning the whole state. Lets a
    /// writer compare against the live value instead of a cached one.
    pub fn get_gspro_status(&self) -> String {
        self.lock_ui().gspro_status.clone()
    }

    pub fn set_gspro_club(&self, s: impl Into<String>) {
        self.lock_ui().gspro_club = s.into();
        self.request_repaint();
    }

    pub fn set_gspro_handed(&self, s: impl Into<String>) {
        self.lock_ui().gspro_handed = s.into();
        self.request_repaint();
    }

    pub fn set_lm_status(&self, s: impl Into<String>) {
        let next = s.into();
        let charging_cleared;
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.lm_status != next;
            if changed {
                guard.lm_status = next.clone();
            }
            // The unit's own readouts describe it while it is connected:
            // a status that says otherwise clears them, so a disconnected
            // unit never shows a stale battery, bolt or signal. The backend
            // mirrors a driver's StatusChanged right after this, so a
            // driver that reports its own telemetry never loses it here.
            let clears = !next.starts_with("CONNECTED");
            charging_cleared = clears && guard.lm_charging != ChargeState::default();
            if clears
                && (!guard.lm_battery.is_empty()
                    || guard.lm_charging != ChargeState::default()
                    || !guard.lm_rssi.is_empty())
            {
                guard.lm_battery.clear();
                guard.lm_charging = ChargeState::default();
                guard.lm_rssi.clear();
            }
            changed
        };
        if charging_cleared {
            // The claim ends like any other charging change: one line.
            self.logger
                .debug(format!("LM charging: {}", ChargeState::default().label()));
        }
        if changed {
            self.logger.debug(format!("LM Status: {next}"));
        }
        self.request_repaint();
    }

    pub fn set_lm_battery(&self, pct: u8) {
        {
            let mut guard = self.lock_ui();
            let next = format!("{pct}%");
            // The unit repeats its battery every couple of seconds: an
            // unchanged value is no change and wakes nobody.
            if guard.lm_battery == next {
                return;
            }
            guard.lm_battery = next;
        }
        self.request_repaint();
    }

    /// The unit's readiness and ball state. Returns whether it changed.
    pub fn set_ball_wait(&self, wait: crate::launch_monitor::BallWait) -> bool {
        let changed = {
            let mut guard = self.lock_ui();
            // The ball's spot comes by its own route and jitters: kept.
            let wait = crate::launch_monitor::BallWait {
                spot: guard.ball_wait.spot,
                ..wait
            };
            let changed = guard.ball_wait != wait;
            if !wait.processing {
                guard.ball_wait_settled = Some(wait);
            }
            guard.ball_wait = wait;
            // A driver pushing a ball wait reports its readiness too, so the
            // status messages are allowed even before a status change lands.
            if guard.lm_armed.is_none() {
                guard.lm_armed = Some(wait.armed);
            }
            changed
        };
        if changed {
            self.request_repaint();
        }
        changed
    }

    /// Whether the active driver has reported its readiness at least once. A
    /// driver that never reports anything (no status change, no ball wait)
    /// gets no OpenAPI status messages at all: the simulator keeps the
    /// pre-feature behaviour, and its shots carry `Ready=true` (see
    /// [`Self::shot_readiness`]).
    pub fn readiness_reported(&self) -> bool {
        self.lock_ui().lm_armed.is_some()
    }

    /// The unit's readiness for the simulator, from whichever driver is
    /// active: armed from its status, the shot busy flag and ball state from
    /// the drivers that have them (the others leave the ball unknown).
    pub fn simulator_readiness(&self) -> crate::launch_monitor::BallWait {
        let guard = self.lock_ui();
        crate::launch_monitor::BallWait {
            armed: guard.lm_armed.unwrap_or(false),
            ..guard.ball_wait
        }
    }

    /// The readiness just before a shot: the last state reported while the
    /// unit was not processing, never the transient processing state. `None`
    /// for a driver that cannot report readiness (shots then say ready).
    pub fn shot_readiness(&self) -> Option<crate::launch_monitor::BallWait> {
        self.lock_ui().ball_wait_settled
    }

    /// Where the unit sees the ball, without any other repaint trigger.
    pub fn set_ball_spot(&self, spot: Option<(i32, i32)>) {
        self.lock_ui().ball_wait.spot = spot;
    }

    /// Update the charging badge. A change is logged once, like
    /// [`Self::set_lm_status`]; steady 2s telemetry stays silent.
    pub fn set_lm_charging(&self, charge: ChargeState) {
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.lm_charging != charge;
            if changed {
                guard.lm_charging = charge;
            }
            changed
        };
        if changed {
            self.logger
                .debug(format!("LM charging: {}", charge.label()));
        }
        self.request_repaint();
    }

    /// Auto detection found the other Rapsodo model: the shell picks this up
    /// and switches through the same path as a manual switch. The request
    /// waits for one frame; the shell drops it when the unit is up or the
    /// request is for the driver already running. (Detection asks through
    /// [`Self::request_rapsodo_switch_and_connect`].)
    #[cfg(test)]
    pub fn request_rapsodo_switch(&self, kind: LaunchMonitorKind) {
        self.lock_ui().auto_switch_request = Some(kind);
        self.request_repaint();
    }

    /// [`Self::request_rapsodo_switch`] from inside a connection attempt:
    /// the driver switched to connects once it is up.
    pub fn request_rapsodo_switch_and_connect(&self, kind: LaunchMonitorKind) {
        {
            let mut ui = self.lock_ui();
            ui.auto_switch_request = Some(kind);
            ui.auto_switch_connect = Some(kind);
        }
        self.request_repaint();
    }

    /// Whether the driver `kind` that just came up must connect for the
    /// attempt that switched to it. Taken once, and always cleared.
    pub fn take_auto_switch_connect(&self, kind: LaunchMonitorKind) -> bool {
        self.lock_ui().auto_switch_connect.take() == Some(kind)
    }

    pub fn set_lm_rssi(&self, rssi: i16) {
        {
            let mut guard = self.lock_ui();
            let next = rssi.to_string();
            if guard.lm_rssi == next {
                return;
            }
            guard.lm_rssi = next;
        }
        self.request_repaint();
    }

    pub fn set_putting_bar(&self, bar: crate::status::PuttingBar) {
        self.lock_ui().putting_bar = bar;
        self.request_repaint();
    }

    pub fn set_putting_wanted(&self, wanted: bool) {
        self.update_ui(|ui| ui.putting_wanted = wanted);
    }

    pub fn set_putting_enabled(&self, enabled: bool) {
        self.lock_ui().putting_enabled = enabled;
        self.request_repaint();
    }

    pub fn push_shot(&self, shot: ShotRecord) {
        {
            let mut guard = self.lock_ui();
            let shots = Arc::make_mut(&mut guard.shots);
            shots.insert(0, shot);
            shots.truncate(MAX_IN_MEMORY_SHOTS);
        }
        self.request_repaint();
    }

    /// Path of the persistent `shots/` folder (next to `Settings.json`).
    pub fn shots_dir(&self) -> PathBuf {
        shot_store::shots_dir(&self.data_dir)
    }

    /// List the persisted shots of earlier sessions (startup), unless the user
    /// wants to start with an empty list.
    pub fn load_shot_store(&self) {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        self.apply_retention_locked(false, true);
        let shots_dir = self.shots_dir();
        if let Err(e) = std::fs::create_dir_all(&shots_dir) {
            self.logger.error(format!(
                "ShotStore: cannot create {}: {e}",
                shots_dir.display()
            ));
            return;
        }
        if !self.read_ui(|ui| ui.settings.video.auto_load_shot_history) {
            return;
        }
        let mut loaded = shot_store::load_shots(&shots_dir);
        // An "expected" clip of a previous run will not arrive any more:
        // the wait ends with the restart, and the shot reads as no video.
        for st in loaded.iter_mut() {
            if st.video == crate::shot_store::VideoFlag::Expected && st.angle1.is_none() {
                st.video = crate::shot_store::VideoFlag::None;
            }
        }
        let total = loaded.len();
        loaded.truncate(MAX_IN_MEMORY_SHOTS);
        self.lock_ui().shot_store = Arc::new(loaded);
        self.logger.info(format!(
            "ShotStore: loaded {total} persisted shot(s) from {}",
            shots_dir.display()
        ));
        self.request_repaint();
    }

    /// Record one measured shot: the listed record and the stored shot go
    /// in at once; the disk writes — its JSON and the session CSV — follow
    /// on the ordered shot-store worker, so the task that recorded the shot
    /// is not blocked by disk I/O, and a club update queued behind it can
    /// never overtake it. Nothing in `shots/` is ever deleted automatically
    /// — only an explicit user delete removes it.
    pub fn record_shot(&self, shot: ShotRecord) {
        let number = shot.shot_number;
        self.push_shot(shot.clone());
        let grouped = self.read_ui(|ui| ui.settings.video.group_shots_by_session);
        let at = SystemTime::now();
        let id = self.reserve_shot_id(shot.shot_number, at);
        // The recording mode decides whether a clip may still arrive: the
        // per-mode capability is the truth at record time, so a later mode
        // switch can never turn this shot into a "waiting" one.
        let video = if self.read_ui(|ui| ui.monitor_capabilities.shot_video_download)
            && self.get_settings().video.auto_download_shot_videos
        {
            crate::shot_store::VideoFlag::Expected
        } else {
            crate::shot_store::VideoFlag::None
        };
        let mut stored = StoredShot::new(id, at, shot).in_session(&self.session_id, grouped);
        stored.video = video;
        self.update_ui(|ui| {
            ui.show_live_list();
            let list = ui.live_list();
            list.insert(0, stored.clone());
            list.truncate(MAX_IN_MEMORY_SHOTS);
        });
        if let Some(tx) = &self.shot_store_tx {
            // The queue is unbounded and the worker is fast; a send only
            // fails once the app is shutting down, and a shot lost then was
            // lost with the process either way.
            let _ = tx.send(ShotStoreJob::Record(Box::new(stored)));
        }
        crate::shot_timing::stamp(&self.logger, "shot-recorded");
        self.logger
            .info(format!("ShotStore: shot #{number} stored in the UI state"));
    }

    /// An id for a new stored shot. This path does no disk checks at all:
    /// the recording task must never block on disk I/O, and the ordered
    /// worker owns `shots/`. Uniqueness comes from the id's structure
    /// (`shot-<date>-<time>-<number>`, and the per-run session name in the
    /// session layout) plus the in-memory lists, which hold every shot of
    /// this run — including one whose disk write is still pending on the
    /// worker. The suffix loop is unbounded on purpose: the taken set is
    /// finite, so a free id always turns up and the returned id is never
    /// one already in use — and so can never overwrite a saved shot.
    fn reserve_shot_id(&self, shot_number: i32, at: SystemTime) -> String {
        let base = shot_store::new_shot_id(shot_number, at);
        let mut taken: std::collections::HashSet<String> = self.read_ui(|ui| {
            let mut set = std::collections::HashSet::new();
            set.extend(ui.shot_store.iter().map(|s| s.id.clone()));
            if let Some(live) = &ui.live_store {
                set.extend(live.iter().map(|s| s.id.clone()));
            }
            set
        });
        if taken.insert(base.clone()) {
            return base;
        }
        let mut n = 1u32;
        loop {
            let candidate = format!("{base}-{n}");
            if taken.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    }

    /// The worker's half of [`record_shot`](Self::record_shot): the JSON and
    /// the session CSV. Runs on the shot-store thread, in arrival order.
    fn record_shot_to_disk(&self, stored: &StoredShot) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        match shot_store::save_shot(&shots_dir, stored) {
            Ok(_) => {
                self.logger.info(format!(
                    "ShotStore: saved shot {} ({} mph ball)",
                    stored.id, stored.shot.ball_speed
                ));
            }
            Err(e) => self.logger.error(format!("ShotStore: {e}")),
        }
        self.append_to_session_csv(&shots_dir, stored);
        self.apply_retention_locked(false, false);
    }

    /// Run the retention settings on `shots/`: the round count and the size
    /// cap, never touching the session being played. With `end_of_run` (clean
    /// exit) or at startup, "play videos without keeping them" deletes the
    /// clips too. Never panics: failures are logged and the app goes on.
    /// The caller holds `shot_store_io`.
    fn apply_retention_locked(&self, end_of_run: bool, startup: bool) {
        let video = self.get_settings().video;
        let shots_dir = self.shots_dir();
        if !shots_dir.is_dir() {
            return;
        }
        let active = (*self.session_id).to_string();
        let run = || {
            let mut report = shot_store::apply_retention(
                &shots_dir,
                video.max_saved_rounds,
                video.max_storage_mb.saturating_mul(1024 * 1024),
                Some(&active),
                video.prune_videos_only,
            );
            if video.dont_keep_videos && (end_of_run || startup) {
                let keep = (!end_of_run).then_some(active.as_str());
                let ids = shot_store::remove_all_videos_ids(&shots_dir, keep);
                report.videos_removed += ids.len();
                report.videos_stripped.extend(ids);
            }
            report
        };
        let report = match crate::crash::guard(run) {
            Ok(report) => report,
            Err(_) => {
                self.logger
                    .error("ShotStore: retention cleanup failed (panic)");
                return;
            }
        };
        if report.is_empty() {
            return;
        }
        self.logger.info(format!(
            "ShotStore: retention removed {} round(s) with {} shot(s) and the clips of {} shot(s)",
            report.rounds_removed,
            report.shots_removed.len(),
            report.videos_removed
        ));
        // The lists must not show shots that are gone, or clips that are.
        let gone: HashSet<&str> = report.shots_removed.iter().map(String::as_str).collect();
        let stripped: HashSet<&str> = report.videos_stripped.iter().map(String::as_str).collect();
        if !gone.is_empty() || !stripped.is_empty() {
            self.update_ui(|ui| {
                let clean = |list: &mut Vec<StoredShot>| {
                    list.retain(|s| !gone.contains(s.id.as_str()));
                    // Only the shots whose clips were really deleted, whenever
                    // the cleanup ran (mid-session prunes included).
                    for s in list.iter_mut().filter(|s| stripped.contains(s.id.as_str())) {
                        s.angle1 = None;
                        s.angle2 = None;
                        s.impact_zip = None;
                        s.swing_impact_frame = None;
                        s.angle2_clip_fps = None;
                        if s.video == crate::shot_store::VideoFlag::Expected {
                            s.video = crate::shot_store::VideoFlag::None;
                        }
                    }
                };
                clean(Arc::make_mut(&mut ui.shot_store));
                if let Some(live) = ui.live_store.as_mut() {
                    clean(Arc::make_mut(live));
                }
            });
        }
    }

    /// Retention at startup (before the history is listed) and, with
    /// `end_of_run`, at a clean exit.
    pub fn apply_retention_at_boundary(&self, end_of_run: bool) {
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        self.apply_retention_locked(end_of_run, !end_of_run);
    }

    /// The worker's half of a changed video flag: rewrite the shot's JSON.
    /// The session CSV carries no flag, so it stays as it is.
    fn rewrite_stored_to_disk(&self, stored: &StoredShot) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        if let Err(e) = shot_store::save_shot(&shots_dir, stored) {
            self.logger.error(format!("ShotStore: {e}"));
        }
    }

    /// One shot's clip will not arrive after all (the download gave up):
    /// the lists and the JSON on disk follow.
    pub fn mark_shot_video_failed(&self, shot_id: &str) {
        self.mark_videos_failed(|st| st.id == shot_id && st.angle1.is_none());
    }

    /// The same, by shot number: the XPRO driver knows the number, not the
    /// store id. Numbers restart each run, so the mark stays in the current
    /// session — an older session's shot with the same number is not this
    /// run's download.
    pub fn mark_shot_video_failed_by_number(&self, number: u64) {
        self.mark_videos_failed(|st| {
            st.session == *self.session_id
                && st.shot.shot_number == number as i32
                && st.angle1.is_none()
        });
    }

    /// The unit's link went down: a clip of the current session that has not
    /// arrived will never arrive. Those shots read as "not received" instead
    /// of waiting for ever.
    pub fn mark_session_videos_failed(&self) {
        let session = self.session_id.to_string();
        self.mark_videos_failed(|st| st.session == session && st.angle1.is_none());
    }

    /// The shared half: every listed shot the predicate picks that a clip
    /// was actually expected for (`VideoFlag::Expected`) turns to "failed"
    /// in both lists, its JSON is rewritten on the worker, and the repaint
    /// makes the screens follow. A shot that never waited for a clip — test,
    /// relay, auto-download off — keeps its flag and its file.
    fn mark_videos_failed(&self, pred: impl Fn(&StoredShot) -> bool) {
        let updated = {
            let mut ui = self.lock_ui();
            let mut updated: Vec<StoredShot> = Vec::new();
            let mut visit = |list: &mut Vec<StoredShot>| {
                for st in list.iter_mut() {
                    if pred(st) && st.video == crate::shot_store::VideoFlag::Expected {
                        st.video = crate::shot_store::VideoFlag::Failed;
                        updated.push(st.clone());
                    }
                }
            };
            visit(ui.live_list());
            let shown = Arc::as_ptr(&ui.shot_store);
            let live_is_shown = ui
                .live_store
                .as_ref()
                .is_some_and(|l| Arc::as_ptr(l) == shown);
            if !live_is_shown {
                let list = Arc::make_mut(&mut ui.shot_store);
                visit(list);
            }
            updated
        };
        if updated.is_empty() {
            return;
        }
        if let Some(tx) = &self.shot_store_tx {
            for stored in updated {
                let _ = tx.send(ShotStoreJob::Rewrite(Box::new(stored)));
            }
        }
        self.request_repaint();
    }

    /// Wait until every shot-store job sent so far has been done. Tests and
    /// the clean exit use it; the writes themselves stay ordered without it.
    pub fn drain_shot_store(&self) {
        let Some(tx) = &self.shot_store_tx else {
            return;
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if tx.send(ShotStoreJob::Barrier(reply_tx)).is_ok() {
            let _ = reply_rx.recv();
        }
    }

    /// [`Self::drain_shot_store`], but gives up after `limit`: the exit must
    /// not hang on a stuck writer. Returns whether the queue was drained.
    pub fn drain_shot_store_within(&self, limit: Duration) -> bool {
        let Some(tx) = &self.shot_store_tx else {
            return true;
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        if tx.send(ShotStoreJob::Barrier(reply_tx)).is_err() {
            return true;
        }
        let done = reply_rx.recv_timeout(limit).is_ok();
        if !done {
            self.logger
                .warn("Shutdown: the shot store did not finish in time - proceeding without it");
        }
        done
    }

    fn append_to_session_csv(&self, shots_dir: &Path, stored: &StoredShot) {
        let csv = shot_store::session_csv_path(shots_dir, &stored.session, stored.grouped);
        let mut backlog = self.csv_backlog.lock().unwrap_or_else(|e| e.into_inner());
        backlog.shots.push(stored.shot.clone());
        match shot_store::append_session_csv(&csv, &backlog.shots) {
            Ok(()) => backlog.shots.clear(),
            Err(e) => self.logger.warn(format!(
                "ShotStore: cannot write {} ({e}); trying again with the next shot",
                csv.display()
            )),
        }
        self.write_csv_changes(&mut backlog);
    }

    /// Keeps the changes that cannot be written for the next time.
    fn write_csv_changes(&self, backlog: &mut CsvBacklog) {
        backlog.changes.retain(|(csv, old, new)| {
            match shot_store::replace_session_csv_row(csv, old, new) {
                Ok(true) => false,
                Ok(false) => {
                    self.logger.warn(format!(
                        "ShotStore: shot #{} is not in {} any more",
                        old.shot_number,
                        csv.display()
                    ));
                    false
                }
                Err(e) => {
                    self.logger.warn(format!(
                        "ShotStore: cannot update {} ({e}); trying again with the next shot",
                        csv.display()
                    ));
                    true
                }
            }
        });
    }

    /// Add club data that arrived after its shot was recorded: to the lists
    /// at once — the shot was recorded seconds ago, so it is there, and no
    /// disk read happens on this task — then, on the ordered shot-store
    /// worker behind the shot's own write, to the stored shot and its line
    /// in the session's CSV. Returns the id of the shot, `None` when the
    /// lists do not carry it; the worker then looks for it on disk.
    pub fn attach_club_data(&self, shot_number: i32, club: &ClubData) -> Option<String> {
        let Some(mut stored) = self.find_in_lists_for_club(shot_number) else {
            if let Some(tx) = &self.shot_store_tx {
                let _ = tx.send(ShotStoreJob::AttachClubSearch {
                    number: shot_number,
                    club: club.clone(),
                });
            }
            return None;
        };
        let before = stored.shot.clone();
        let id = stored.id.clone();
        stored.shot.add_club_data(club);
        if stored.shot == before {
            // Nothing of the club's was missing or better: nothing to write.
            return Some(id);
        }
        self.show_updated_shot(&stored);
        self.update_ui(|ui| {
            if let Some(i) = ui.shots.iter().position(|s| *s == before) {
                Arc::make_mut(&mut ui.shots)[i] = stored.shot.clone();
            }
        });
        if let Some(tx) = &self.shot_store_tx {
            let _ = tx.send(ShotStoreJob::AttachClub {
                before: Box::new(before),
                stored: Box::new(stored),
            });
        }
        Some(id)
    }

    /// The shot of this session in the listed stores, newest list first.
    /// Relayed shots are numbered by the other connector.
    fn find_in_lists_for_club(&self, shot_number: i32) -> Option<StoredShot> {
        let session_id = self.session_id.clone();
        self.read_ui(|ui| {
            let lists = [Some(&ui.shot_store), ui.live_store.as_ref()];
            for list in lists.into_iter().flatten() {
                if let Some(stored) = list.iter().find(|s| {
                    s.session == *session_id
                        && s.shot.shot_number == shot_number
                        && s.shot.result != RELAYED_RESULT
                }) {
                    return Some(stored.clone());
                }
            }
            None
        })
    }

    /// The worker's half of [`attach_club_data`](Self::attach_club_data):
    /// write the already-updated stored shot and its CSV line.
    fn attach_club_to_disk(&self, before: &ShotRecord, stored: &StoredShot) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        match shot_store::save_shot(&shots_dir, stored) {
            Ok(_) => self
                .logger
                .info(format!("ShotStore: added club data to shot {}", stored.id)),
            Err(e) => self.logger.error(format!("ShotStore: {e}")),
        }
        self.attach_club_csv(&shots_dir, before, stored);
    }

    /// Club data whose shot the lists did not carry: find it on disk — the
    /// slow way, off the shot path — and update it, its CSV line and the
    /// lists that do carry it.
    fn attach_club_search_to_disk(&self, shot_number: i32, club: &ClubData) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        // The ids carry the number and sort with the time, so the few
        // candidates are read instead of every stored shot; the full load
        // is the fallback for ids of an older format.
        let mut shots = match find_stored_by_number(&shots_dir, &self.session_id, shot_number) {
            Some(stored) => vec![stored],
            None => shot_store::load_shots(&shots_dir),
        };
        // Relayed shots are numbered by the other connector.
        let Some(stored) = shots.iter_mut().find(|s| {
            s.session == *self.session_id
                && s.shot.shot_number == shot_number
                && s.shot.result != RELAYED_RESULT
        }) else {
            self.logger.warn(format!(
                "ShotStore: club data arrived but shot #{shot_number} is not stored (ignored)"
            ));
            return;
        };
        let before = stored.shot.clone();
        stored.shot.add_club_data(club);
        if stored.shot == before {
            return;
        }
        match shot_store::save_shot(&shots_dir, stored) {
            Ok(_) => self
                .logger
                .info(format!("ShotStore: added club data to shot {}", stored.id)),
            Err(e) => self.logger.error(format!("ShotStore: {e}")),
        }
        self.attach_club_csv(&shots_dir, &before, stored);
        self.show_updated_shot(stored);
        self.update_ui(|ui| {
            if let Some(i) = ui.shots.iter().position(|s| *s == before) {
                Arc::make_mut(&mut ui.shots)[i] = stored.shot.clone();
            }
        });
    }

    /// The CSV half of a club-data update: the row in the session's CSV, or
    /// the backlog entry that carries it when the file is locked.
    fn attach_club_csv(&self, shots_dir: &Path, before: &ShotRecord, stored: &StoredShot) {
        let Some(csv) = stored.csv_path(shots_dir) else {
            return;
        };
        let mut backlog = self.csv_backlog.lock().unwrap_or_else(|e| e.into_inner());
        match backlog.shots.iter_mut().rfind(|s| **s == *before) {
            Some(waiting) => *waiting = stored.shot.clone(),
            None => {
                let change = (csv, before.clone(), stored.shot.clone());
                backlog.changes.push(change);
                self.write_csv_changes(&mut backlog);
            }
        }
    }

    /// Read the stored sessions from disk for the UI.
    pub fn refresh_sessions(&self) {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let sessions = Arc::new(shot_store::list_sessions(&self.shots_dir()));
        self.update_ui(|ui| ui.sessions = sessions);
    }

    /// Show the stored session `id` in the shot list, or the live list again.
    pub fn show_session(&self, id: Option<String>) {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let Some(id) = id else {
            self.update_ui(UiState::show_live_list);
            return;
        };
        let mut shots = shot_store::load_shots(&self.shots_dir());
        shots.retain(|s| s.session_key() == id);
        if shots.is_empty() {
            self.show_snackbar("That session has no saved shots any more.", 3);
            return;
        }
        self.update_ui(|ui| {
            ui.show_live_list();
            ui.live_store = Some(std::mem::replace(&mut ui.shot_store, Arc::new(shots)));
            ui.shown_session = Some(id);
        });
    }

    /// Empty the shot list. With `delete_files` the listed shots and their
    /// videos are deleted from disk as well; otherwise they stay available as
    /// sessions.
    pub fn clear_shots(&self, delete_files: bool) {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let listed = self.read_ui(|ui| ui.shot_store.clone());
        if delete_files {
            let removed = shot_store::delete_shots(&self.shots_dir(), &listed);
            let failed = listed.len() - removed;
            if failed > 0 {
                self.logger
                    .error(format!("ShotStore: {failed} shot(s) could not be deleted"));
            }
            self.show_snackbar(format!("Deleted {removed} shot(s)."), 3);
        }
        self.update_ui(|ui| {
            let was_stored_session = ui.shown_session.is_some();
            ui.show_live_list();
            if delete_files && was_stored_session {
                let gone: HashSet<&str> = listed.iter().map(|s| s.id.as_str()).collect();
                ui.live_list().retain(|s| !gone.contains(s.id.as_str()));
                if listed.iter().all(|s| s.session != *self.session_id) {
                    return;
                }
            } else {
                ui.shot_store = Arc::default();
            }
            ui.shots = Arc::default();
        });
    }

    /// Whether `id` is the session new shots go to.
    pub fn is_current_session(&self, id: &str) -> bool {
        *self.session_id == *id
    }

    /// Delete the stored session `id` with its videos from disk and from the
    /// lists. Does nothing unless it has exactly `expected` shots.
    pub fn delete_session(&self, id: &str, expected: usize) {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let load = || {
            let mut shots = shot_store::load_shots(&shots_dir);
            shots.retain(|s| s.session_key() == id);
            shots
        };
        let victims = load();
        if victims.len() != expected {
            self.show_snackbar("That session has changed. Nothing was deleted.", 4);
            return;
        }
        shot_store::delete_shots(&shots_dir, &victims);
        // What could not be deleted stays listed.
        let left: HashSet<String> = load().into_iter().map(|s| s.id).collect();
        if left.is_empty() {
            self.show_snackbar("Session deleted.", 3);
        } else {
            let failed = left.len();
            self.logger.error(format!(
                "ShotStore: {failed} shot(s) of {id} could not be deleted"
            ));
            self.show_snackbar(
                format!("{failed} of {expected} shots could not be deleted. Is a file in use?"),
                6,
            );
        }
        let gone: HashSet<&str> = victims
            .iter()
            .map(|s| s.id.as_str())
            .filter(|id| !left.contains(*id))
            .collect();
        let current = self.is_current_session(id);
        if current && left.is_empty() {
            let mut backlog = self.csv_backlog.lock().unwrap_or_else(|e| e.into_inner());
            *backlog = CsvBacklog::default();
        }
        self.update_ui(|ui| {
            if left.is_empty() && ui.shown_session.as_deref() == Some(id) {
                ui.show_live_list();
            }
            let lists = [Some(&mut ui.shot_store), ui.live_store.as_mut()];
            for list in lists.into_iter().flatten() {
                if list.iter().any(|s| gone.contains(s.id.as_str())) {
                    Arc::make_mut(list).retain(|s| !gone.contains(s.id.as_str()));
                }
            }
            if current && left.is_empty() {
                ui.shots = Arc::default();
            }
        });
    }

    /// Id of the newest shot of this session, which a clip that is announced now
    /// belongs to.
    pub fn latest_shot_id(&self) -> Option<String> {
        self.read_ui(|ui| {
            let live = ui.live_store.as_ref().unwrap_or(&ui.shot_store);
            let newest = live.first().filter(|s| s.session == *self.session_id);
            newest.map(|s| s.id.clone())
        })
    }

    /// Id of this session's stored shot whose record time sits closest to
    /// `at`, within [`ANNOUNCED_SHOT_WINDOW`] — the shot an announced file's
    /// name marks (the unit names a shot's files with its own shot time).
    /// `None` when no shot of this session is close enough: the caller then
    /// has no identity to attach to — a clip falls back to the newest shot,
    /// an impact zip is dropped, never attached to a guessed one.
    #[cfg(test)]
    pub fn find_shot_near(&self, at: std::time::SystemTime) -> Option<String> {
        self.find_shot_near_gap(at).map(|(id, _)| id)
    }

    /// Like [`find_shot_near`](Self::find_shot_near), with the distance in
    /// seconds between `at` and the shot's record time.
    pub fn find_shot_near_gap(&self, at: std::time::SystemTime) -> Option<(String, u64)> {
        let at = unix_secs(at);
        self.read_ui(|ui| {
            let live = ui.live_store.as_ref().unwrap_or(&ui.shot_store);
            live.iter()
                .filter(|s| s.session == *self.session_id)
                .filter(|s| s.shot.result != RELAYED_RESULT)
                .map(|s| (s.id.clone(), (s.created_at - at).unsigned_abs()))
                .filter(|(_, gap)| *gap <= ANNOUNCED_SHOT_WINDOW.unsigned_abs())
                .min_by_key(|(_, gap)| *gap)
        })
    }

    /// Signed seconds from `at` to the closest stored shot of this session,
    /// for the two readings of a file name's time (as UTC and as the unit's
    /// local clock): the closer reading wins, and the answer says which one
    /// it was — the log of a dropped file must not report the UTC gap when
    /// the local reading was the closer one.
    pub fn nearest_shot_offset_secs_between(
        &self,
        utc: std::time::SystemTime,
        local: std::time::SystemTime,
    ) -> Option<(i64, bool)> {
        let u = self.nearest_shot_offset_secs(utc);
        let l = self.nearest_shot_offset_secs(local);
        match (u, l) {
            (Some(u), Some(l)) if u.unsigned_abs() <= l.unsigned_abs() => Some((u, true)),
            (Some(_), Some(l)) => Some((l, false)),
            (Some(u), None) => Some((u, true)),
            (None, Some(l)) => Some((l, false)),
            (None, None) => None,
        }
    }

    /// Signed seconds from `at` to the closest stored shot of this session
    /// (positive: the shot is later). For the log line of a file that could
    /// not be matched: it shows the clock offset between name and shot.
    pub fn nearest_shot_offset_secs(&self, at: std::time::SystemTime) -> Option<i64> {
        let at = unix_secs(at);
        self.read_ui(|ui| {
            let live = ui.live_store.as_ref().unwrap_or(&ui.shot_store);
            live.iter()
                .filter(|s| s.session == *self.session_id)
                .filter(|s| s.shot.result != RELAYED_RESULT)
                .map(|s| s.created_at - at)
                .min_by_key(|d| d.unsigned_abs())
        })
    }

    /// The newest stored shot of this session whose own (app-side) shot
    /// number is `number`, and that number's record time.
    pub fn find_shot_by_number(&self, number: i32) -> Option<String> {
        self.read_ui(|ui| {
            let live = ui.live_store.as_ref().unwrap_or(&ui.shot_store);
            live.iter()
                .filter(|s| s.session == *self.session_id)
                .filter(|s| s.shot.result != RELAYED_RESULT)
                .find(|s| s.shot.shot_number == number)
                .map(|s| s.id.clone())
        })
    }

    /// The id of this run's session, for per-session bookkeeping elsewhere.
    pub fn session_key(&self) -> String {
        self.session_id.to_string()
    }

    /// The app-side shot number of the stored shot `id`, if it is listed.
    pub fn shot_number_of(&self, id: &str) -> Option<i32> {
        self.read_ui(|ui| {
            let live = ui.live_store.as_ref().unwrap_or(&ui.shot_store);
            live.iter().find(|s| s.id == id).map(|s| s.shot.shot_number)
        })
    }

    /// Attach a freshly downloaded shot clip to the shot `shot_id` of this
    /// session, or its newest one (the slot `angle` names, or the first free one), serialized via
    /// `shot_store_io` so concurrent dual-angle downloads never overwrite each
    /// other. `impact_frame` is the swing video's announced impact frame,
    /// stored with the shot for the compare view's alignment; `None` when the
    /// announcement carried none.
    ///
    /// The clip is a temporary download: it is copied into the shot's folder
    /// and its source file is deleted in every case, so nothing ever piles up
    /// outside `shots/`. Returns the id of the shot the clip was attached to,
    /// `None` when there was none to attach it to.
    ///
    /// `overlay` is the shot's Impact Vision extras that came with the same
    /// RIFF zip: it is written beside the clips — before the clip itself
    /// becomes visible, so a view that picks the clip up always finds the
    /// extras with it. A write failure is logged and never blocks the clip.
    pub fn attach_shot_video(
        &self,
        shot_id: Option<&str>,
        clip_fps: u32,
        clip: &Path,
        angle: Option<u8>,
        impact_frame: Option<u32>,
        extras: ClipExtras<'_>,
    ) -> Option<String> {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let mut shots = shot_store::load_shots(&shots_dir);
        let mut session = shots.iter_mut().filter(|s| s.session == *self.session_id);
        let Some(stored) = session.find(|s| shot_id.is_none_or(|id| s.id == id)) else {
            self.logger
                .warn("ShotStore: shot video arrived but no stored shot to attach it to (ignored)");
            self.discard_temp_clip(clip);
            return None;
        };
        if let Some(overlay) = extras.overlay {
            match crate::impact_overlay::save(&shots_dir, stored, overlay) {
                Ok(()) => self.logger.debug(format!(
                    "ShotStore: saved the shot's Impact extras beside shot {}",
                    stored.id
                )),
                Err(e) => self.logger.error(format!("ShotStore: {e}")),
            }
        }
        if let Some(details) = extras.details {
            // The compact record rides in the shot's own JSON: the store
            // saves it with the clip below.
            stored.details = Some(details.clone());
            self.logger.debug(format!(
                "ShotStore: stored the shot's details record for {}",
                stored.id
            ));
        }
        let attached = match shot_store::attach_shot_video(
            &shots_dir,
            stored,
            clip_fps,
            clip,
            angle,
            impact_frame,
        ) {
            Ok(Some(name)) => {
                self.logger
                    .info(format!("ShotStore: attached {name} to shot {}", stored.id));
                Some(stored.id.clone())
            }
            Ok(None) => {
                self.logger.info(format!(
                    "ShotStore: shot {} already has this clip (ignored)",
                    stored.id
                ));
                None
            }
            Err(e) => {
                self.logger.error(format!("ShotStore: {e}"));
                None
            }
        };
        self.show_updated_shot(stored);
        self.discard_temp_clip(clip);
        if attached.is_some() {
            self.apply_retention_locked(false, false);
        }
        attached
    }

    /// Attach a shot's impact data zip to the shot identified by `shot_id`
    /// in this session. Never guesses the newest shot when `shot_id` is
    /// `None`, and never touches video flags or clips. Always deletes the
    /// temporary file `zip`.
    pub fn attach_shot_impact_zip(&self, shot_id: Option<&str>, zip: &Path) -> Option<String> {
        let Some(shot_id) = shot_id else {
            self.logger.warn(
                "ShotStore: impact zip arrived with no shot to attach to (its name \
                 resolved to nothing - ignored)",
            );
            self.discard_temp_clip(zip);
            return None;
        };
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let mut shots = shot_store::load_shots(&shots_dir);
        let Some(stored) = shots
            .iter_mut()
            .find(|s| s.session == *self.session_id && s.id == shot_id)
        else {
            self.logger.warn(format!(
                "ShotStore: impact zip arrived for unknown shot {shot_id} (ignored)"
            ));
            self.discard_temp_clip(zip);
            return None;
        };
        // The zip's own record rides with the shot when the driver's
        // download path did not carry it already — the V3 path attaches
        // the zip, not the clip — parsed here while the temp file is
        // still in place, and kept only when it holds something.
        let parsed_details = if stored.details.is_none() {
            crate::launch_monitor::mlm2pro::riff::parse_riff_details(zip)
                .ok()
                .filter(|d| !d.is_empty())
        } else {
            None
        };
        let attached = match shot_store::attach_shot_impact_zip(&shots_dir, stored, zip) {
            Ok(Some(name)) => {
                self.logger
                    .info(format!("ShotStore: attached {name} to shot {}", stored.id));
                Some(stored.id.clone())
            }
            Ok(None) => {
                self.logger.info(format!(
                    "ShotStore: shot {} already has an impact zip (ignored)",
                    stored.id
                ));
                None
            }
            Err(e) => {
                self.logger.error(format!("ShotStore: {e}"));
                None
            }
        };
        self.show_updated_shot(stored);
        self.discard_temp_clip(zip);
        if attached.is_some() {
            if let Some(d) = parsed_details {
                stored.details = Some(d);
                // The attach saved its own clone of the shot; the record
                // rides with a save of its own.
                if let Err(e) = shot_store::save_shot(&shots_dir, stored) {
                    self.logger.error(format!("ShotStore: {e}"));
                }
                self.show_updated_shot(stored);
            }
            self.apply_retention_locked(false, false);
        }
        attached
    }

    /// Delete a downloaded clip's temporary file once it is (or can no longer
    /// be) part of the shot store. `shots/` itself is only ever touched by an
    /// explicit user delete — see [`shot_store::delete_shots`].
    fn discard_temp_clip(&self, clip: &Path) {
        match std::fs::remove_file(clip) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.logger.warn(format!(
                "ShotStore: cannot delete temporary clip {}: {e}",
                clip.display()
            )),
        }
    }

    /// Attach a putt replay to its putt. Putts that were not recorded (no putter
    /// selected) must not leave their clip on another shot. Returns the stored
    /// file name, `None` if this session has no such putt.
    pub fn attach_putt_video(&self, clip: &PuttClip) -> Result<Option<String>, String> {
        // Pending shot writes land first: the lists and the disk must not
        // be worked on while a queued write is still coming.
        self.drain_shot_store();
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let mut shots = shot_store::load_shots(&shots_dir);
        let mut session = shots.iter_mut().filter(|s| s.session == *self.session_id);
        let Some(stored) = session.find(|s| is_putt_of(s, clip)) else {
            return Ok(None);
        };
        let name =
            shot_store::attach_shot_video(&shots_dir, stored, clip.fps, &clip.path, None, None)?;
        self.show_updated_shot(stored);
        Ok(name)
    }

    /// Replace one shot wherever it is listed. It is not after the list was
    /// cleared.
    fn show_updated_shot(&self, updated: &StoredShot) {
        self.update_ui(|ui| {
            let lists = [Some(&mut ui.shot_store), ui.live_store.as_mut()];
            for list in lists.into_iter().flatten() {
                if let Some(i) = list.iter().position(|s| s.id == updated.id) {
                    Arc::make_mut(list)[i] = updated.clone();
                }
            }
        });
    }

    pub fn show_snackbar(&self, msg: impl Into<String>, secs: u64) {
        let msg = msg.into();
        self.logger.info(format!("SnackBarMessagePublished: {msg}"));
        self.lock_ui().snackbar = Some((msg, Instant::now(), secs));
        self.request_repaint();
    }

    /// Clear the snackbar once its display timeout has elapsed.
    pub fn clear_expired_snackbar(&self) {
        let mut guard = self.lock_ui();
        if let Some((_, created, secs)) = &guard.snackbar {
            if created.elapsed().as_secs_f32() >= *secs as f32 {
                guard.snackbar = None;
            }
        }
    }

    pub fn set_simulator_port(&self, port: Option<u16>) {
        self.update_ui(|ui| ui.simulator_port = port);
    }

    /// The simulator the app is connected to.
    pub fn set_simulator(&self, simulator: Option<SimulatorTarget>) {
        self.update_ui(|ui| ui.simulator = simulator);
        self.remote_sync();
    }

    /// The hotkey remote's engine, started on first use. `None` when no
    /// injection backend exists on this computer: every send then refuses
    /// with the engine's own words, never a panic.
    pub fn remote(&self) -> Option<Arc<crate::remote::RemoteController>> {
        self.remote_with(crate::remote::RemoteController::spawn_default)
    }

    /// [`Self::remote`], with the engine's backend a caller can swap (the
    /// tests pass the fake). The worker starts on the default (off) gate,
    /// so a fresh engine is synced with the real settings and connection
    /// right away — otherwise every press after app start fails with "the
    /// remote is off" until some later settings write happens to sync it.
    fn remote_with(
        &self,
        spawn: impl FnOnce() -> Result<crate::remote::RemoteController, crate::remote::Refusal>,
    ) -> Option<Arc<crate::remote::RemoteController>> {
        if let Some(ready) = self.remote_ctrl.lock().expect("remote lock").clone() {
            return Some(ready);
        }
        // Serialize the first spawn so concurrent callers cannot double-spawn;
        // sync the fresh controller before storing it so no caller observes an
        // unsynced controller. Readers of `remote_ctrl` stay unblocked while
        // the spawn probe runs.
        let _init = self.remote_init.lock().expect("remote init lock");
        if let Some(ready) = self.remote_ctrl.lock().expect("remote lock").clone() {
            return Some(ready);
        }
        let spawned = spawn().ok().map(Arc::new);
        if let Some(ctrl) = &spawned {
            self.remote_sync_controller(ctrl);
        }
        let mut guard = self.remote_ctrl.lock().expect("remote lock");
        if guard.is_none() && spawned.is_some() {
            *guard = spawned;
        }
        guard.clone()
    }

    /// Keep the engine's gates current: the Remote switches and the
    /// connected simulator. Called after every settings write and every
    /// connection move, so a tap can never run against a stale gate.
    pub fn remote_sync(&self) {
        let Some(ctrl) = self.remote_ctrl.lock().expect("remote lock").clone() else {
            return;
        };
        self.remote_sync_controller(&ctrl);
    }

    fn remote_sync_controller(&self, ctrl: &crate::remote::RemoteController) {
        let settings = self.get_settings();
        let remote = settings.remote.clone();
        let connection = self.read_ui(|ui| {
            ui.simulator.as_ref().map(|t| {
                // Local means this computer: loopback or one of this
                // computer's own addresses. The port-discovered local
                // targets carry owner_pid 0 and stay local by their address;
                // an address on another computer is refused by the engine.
                let own = crate::remote::own_addresses();
                crate::remote::ConnectionInfo {
                    local: crate::remote::target_is_local(&t.addr, &own),
                    pid: t.owner_pid,
                    label: t.label.clone(),
                }
            })
        });
        drop(settings);
        ctrl.update(&remote, connection.as_ref());
    }

    /// Release every held key: a client is gone, the simulator went away, or
    /// the app is closing.
    pub fn remote_release_all(&self) {
        if let Some(ctrl) = self.remote_ctrl.lock().expect("remote lock").clone() {
            ctrl.release_all();
        }
    }

    /// Test-only: install a controller (the tests' fake backend) so the web
    /// actions can be exercised on a computer without an injection backend.
    #[cfg(test)]
    pub fn set_remote_for_test(&self, ctrl: Arc<crate::remote::RemoteController>) {
        *self.remote_ctrl.lock().expect("remote lock") = Some(ctrl);
    }

    /// True while a Pureplay session runs: the connector sets it when the
    /// session's wire speaks Pureplay and clears it when the session ends.
    pub fn set_pureplay_session(&self, on: bool) {
        self.update_ui(|ui| ui.pureplay_session = on);
    }

    /// The Pureplay rules follow the connected target: discovery named a
    /// Pureplay program, or the simulator names itself in its messages.
    pub fn set_pureplay_target(&self, on: bool) {
        self.update_ui(|ui| ui.pureplay_target = on);
    }

    /// The host's ball announcement (SetBallType): only ever adds caution —
    /// a markerless ball makes every spin value of the link's shots an
    /// estimate. Reset with the link.
    pub fn set_pureplay_markerless(&self, on: bool) {
        self.update_ui(|ui| ui.pureplay_markerless = on);
    }

    /// Whether the simulator holds the arm: set when a simulator ARM goes
    /// out, cleared by a manual ARM, by a disarm, or by the unit reporting
    /// itself disarmed. The simulator-gone disarm paths read it so a manual
    /// ARM is never overridden.
    pub fn set_simulator_armed(&self, on: bool) {
        self.update_ui(|ui| ui.simulator_armed = on);
    }

    pub fn pureplay_markerless(&self) -> bool {
        self.read_ui(|ui| ui.pureplay_markerless)
    }

    /// The link to the simulator, for the UI. Repaints only on a change.
    pub fn set_simulator_link(&self, link: SimulatorLink) {
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.simulator_link != link;
            if changed {
                guard.simulator_link = link;
            }
            changed
        };
        if changed {
            self.request_repaint();
        }
    }

    /// The simulators the search found; the chooser offers them. Repaints
    /// only on a change.
    pub fn set_simulator_choices(&self, choices: Vec<SimulatorTarget>) {
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.simulator_choices != choices;
            if changed {
                guard.simulator_choices = choices;
            }
            changed
        };
        if changed {
            self.request_repaint();
        }
    }

    /// Tournament Mode as the setting says it, unless a recorded round holds
    /// it on: turning the setting off during a round takes effect only when
    /// the round ends. Repaints only on a change.
    pub fn refresh_tournament(&self) {
        if self.tournament_locked() {
            return;
        }
        let wanted = if self.read_ui(|ui| ui.settings.open_connect.tournament_mode) {
            Tournament::On
        } else {
            Tournament::Off
        };
        self.set_tournament(wanted, false);
    }

    fn set_tournament(&self, next: Tournament, announce: bool) {
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.tournament != next;
            if changed {
                guard.tournament = next;
            }
            changed
        };
        if !changed {
            return;
        }
        self.request_repaint();
        self.refresh_relay_unverified();
        if announce {
            let (line, note) = match next {
                Tournament::Locked => {
                    // One notice per round: which ball to use when the
                    // selection gives no measured spin, and the built-in
                    // camera when external putting is selected.
                    let mut note = self.tournament_round_notice();
                    let line = "Pureplay: recorded round started, measured values only";
                    note = note.trim().to_string();
                    (line, note)
                }
                _ => (
                    "Pureplay: recorded round ended",
                    "Pureplay recorded round ended.".to_string(),
                ),
            };
            self.logger.info(line);
            if !note.is_empty() {
                self.show_snackbar(note, 8);
            }
        }
    }

    /// The notice shown once when a recorded round starts.
    fn tournament_round_notice(&self) -> String {
        use crate::launch_monitor::LaunchMonitorKind as K;
        let s = self.get_settings();
        let mut parts: Vec<&str> = Vec::new();
        let kind = s.monitors.active_monitor;
        let no_measured_spin = if kind == K::Mlm2Pro {
            s.monitors.mlm2pro.ball_type
                != crate::launch_monitor::mlm2pro::settings::BallType::ChromeSoftX
        } else if kind == K::Mlm2xPro {
            s.monitors.mlm2xpro.ball_type
                != crate::launch_monitor::mlm2xpro::settings::BallType::CallawayChromeSoftX
        } else if kind == K::Sgo {
            s.monitors.sgo.spin_source != crate::launch_monitor::sgo::settings::SpinSource::Measured
        } else {
            true
        };
        const MEASURED_ONLY: &str = "Pureplay recorded round: measured values only.";
        let hint = if !no_measured_spin {
            MEASURED_ONLY
        } else if kind == K::Mlm2Pro || kind == K::Mlm2xPro {
            "Pureplay recorded round: select the RPT ball that came with the unit \
             for measured spin."
        } else if kind == K::Sgo {
            "Pureplay recorded round: select the Measured spin mode for measured spin."
        } else {
            MEASURED_ONLY
        };
        parts.push(hint);
        // Any program can post to the putting port: a recorded round takes
        // the built-in camera only.
        if !s.putting.use_native_putting {
            parts.push(
                "Pureplay recorded rounds need the built-in putting camera. You can \
                select it in the putting settings.",
            );
        }
        parts.join(" ")
    }

    /// Whether a Pureplay recorded round is in progress.
    #[allow(dead_code)] // The settings UI uses it in phase 2.
    pub fn tournament_locked(&self) -> bool {
        matches!(self.read_ui(|ui| ui.tournament), Tournament::Locked)
    }

    /// The relay warning flag: relay enabled AND Tournament Mode active.
    /// Repaints on a change; the snackbar and the log line come once, when
    /// the combination starts.
    pub fn refresh_relay_unverified(&self) {
        let unverified = {
            let guard = self.lock_ui();
            guard.settings.open_connect.enable_api_relay && guard.tournament.active()
        };
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.relay_unverified != unverified;
            if changed {
                guard.relay_unverified = unverified;
            }
            changed
        };
        if changed {
            self.request_repaint();
            if unverified {
                const NOTE: &str = "The connector relay is on. In Tournament Mode the connector \
                    can't verify data sent by other programs.";
                self.logger.info(NOTE);
                self.show_snackbar(NOTE, 8);
            }
        }
    }

    /// A Pureplay recorded round started: it forces Tournament Mode on,
    /// whatever the setting says.
    pub fn tournament_round_started(&self) {
        self.set_tournament(Tournament::Locked, true);
    }

    /// A Pureplay recorded round ended (or the link went): back to what the
    /// setting says.
    pub fn tournament_round_ended(&self) {
        let was_locked = matches!(self.read_ui(|ui| ui.tournament), Tournament::Locked);
        let wanted = if self.read_ui(|ui| ui.settings.open_connect.tournament_mode) {
            Tournament::On
        } else {
            Tournament::Off
        };
        self.set_tournament(wanted, was_locked);
    }

    /// Whether measured-only filtering is active.
    pub fn tournament_active(&self) -> bool {
        self.read_ui(|ui| ui.tournament).active()
    }

    /// Report a Tournament Mode notice (a refusal or a hint). Repeated ones
    /// log and pop up at most once per ten seconds.
    pub fn tournament_notice(&self, text: &str) -> bool {
        let now = Instant::now();
        let due = {
            let mut guard = self
                .tournament_notice
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match *guard {
                Some(last) if now.saturating_duration_since(last) < Duration::from_secs(10) => {
                    false
                }
                _ => {
                    *guard = Some(now);
                    true
                }
            }
        };
        if !due {
            return false;
        }
        self.logger.info(text);
        self.show_snackbar(text, 6);
        true
    }

    /// Refuse a shot source while Tournament Mode is active, when the rules
    /// say so. Returns whether the refusal was reported; repeated ones log
    /// and pop up at most once per ten seconds.
    pub fn tournament_refuse(&self, source: ShotSource) -> bool {
        let state = self.read_ui(|ui| ui.tournament);
        match tournament_source_rejection(state, source) {
            Some(reason) => {
                // May be throttled; the shot stays refused either way.
                self.tournament_notice(reason);
                true
            }
            None => false,
        }
    }

    /// Pureplay's written permission, whatever Tournament Mode says: test
    /// shots, relay-client shots and external putting never go to a Pureplay
    /// simulator; the built-in putting camera stays. Returns whether the
    /// source was refused; repeated refusals log and pop up at most once per
    /// ten seconds, like the tournament ones.
    pub fn pureplay_refuse(&self, source: ShotSource) -> bool {
        if !self.pureplay_simulator_active() {
            return false;
        }
        match pureplay_source_rejection(source) {
            Some(reason) => {
                // May be throttled; the shot stays refused either way.
                self.tournament_notice(reason);
                true
            }
            None => false,
        }
    }

    /// Pureplay's written permission: see [`UiState::pureplay_simulator_active`].
    pub fn pureplay_simulator_active(&self) -> bool {
        self.read_ui(|ui| ui.pureplay_simulator_active())
    }

    /// Whether the simulator gets ball and club data in separate packets.
    pub fn sends_split_packets(&self) -> bool {
        self.read_ui(|ui| {
            let settings = &ui.settings.open_connect;
            settings.sends_split_packets(ui.simulator.as_ref().map(|t| t.simulator))
        })
    }

    pub fn set_relay_status(&self, status: RelayStatus) {
        self.lock_ui().relay_status = status;
        self.request_repaint();
    }

    pub fn set_update_install_state(&self, state: UpdateInstallState) {
        self.update_ui(|ui| ui.update_install_state = state);
    }

    /// Enter [`UpdateInstallState::Checking`], unless the updater is busy.
    pub fn begin_update_check(&self) -> bool {
        self.update_ui(|ui| {
            let free = !ui.update_install_state.is_busy();
            if free {
                ui.update_install_state = UpdateInstallState::Checking;
            }
            free
        })
    }

    /// Claim the updater for installing the available update. `None` if it is
    /// busy already, or the update has to be installed by hand.
    pub fn begin_update_install(&self) -> Option<UpdateInfo> {
        self.update_ui(|ui| {
            if ui.update_install_state.is_busy() {
                return None;
            }
            let update = ui.available_update.clone()?;
            if !update.can_self_update() {
                return None;
            }
            ui.update_install_state = UpdateInstallState::Downloading {
                downloaded: 0,
                total: None,
            };
            Some(update)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx(tag: &str) -> (crate::testdirs::TempDirGuard, SharedContext, PathBuf) {
        // The guard comes first so callers bind it first: it drops last,
        // after everything that uses the folder.
        let guard = crate::testdirs::TempDirGuard::new(&format!("state-test-{tag}"));
        let dir = guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        (guard, SharedContext::new_in_dir(dir.clone(), tx), dir)
    }

    fn sample_record(num: i32) -> ShotRecord {
        ShotRecord {
            shot_number: num,
            result: "Good".into(),
            club: "7I".into(),
            smash_factor: 1.38,
            club_speed: 85.0,
            ball_speed: 117.3,
            spin_axis: 0.0,
            spin_rate: 6500.0,
            hla: 0.5,
            vla: 18.0,
            back_spin: 6500.0,
            side_spin: 0.0,
            attack_angle: None,
            club_path: None,
            ..Default::default()
        }
    }

    #[test]
    fn the_video_flag_follows_the_recording_mode() {
        let (_guard, ctx, _dir) = test_ctx("video-flag");
        ctx.record_shot(sample_record(1));
        let first = ctx.read_ui(|ui| ui.shot_store[0].video);
        assert_eq!(first, crate::shot_store::VideoFlag::None);

        ctx.set_monitor_capabilities(crate::launch_monitor::MonitorCapabilities {
            shot_video_download: true,
            ..crate::launch_monitor::MonitorCapabilities::NONE
        });
        ctx.record_shot(sample_record(2));
        let newest = ctx.read_ui(|ui| ui.shot_store[0].video);
        assert_eq!(newest, crate::shot_store::VideoFlag::Expected);
    }

    #[test]
    fn a_failed_clip_is_rewritten_to_the_disk() {
        let (_guard, ctx, _dir) = test_ctx("video-failed");
        ctx.set_monitor_capabilities(crate::launch_monitor::MonitorCapabilities {
            shot_video_download: true,
            ..crate::launch_monitor::MonitorCapabilities::NONE
        });
        ctx.record_shot(sample_record(3));
        let id = ctx.read_ui(|ui| ui.shot_store[0].id.clone());
        ctx.mark_shot_video_failed_by_number(3);
        ctx.drain_shot_store();

        // The worker rewrote the shot's JSON: the flag is on disk, too.
        let shots = ctx.shots_dir();
        let mut text = None;
        for entry in std::fs::read_dir(&shots).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                for inner in std::fs::read_dir(&path).unwrap().flatten() {
                    let inner = inner.path();
                    if inner.extension().is_some_and(|e| e == "json") {
                        let t = std::fs::read_to_string(&inner).unwrap();
                        if t.contains(&id) {
                            text = Some(t);
                        }
                    }
                }
            } else if path.extension().is_some_and(|e| e == "json") {
                let t = std::fs::read_to_string(&path).unwrap();
                if t.contains(&id) {
                    text = Some(t);
                }
            }
        }
        let text = text.expect("the shot's JSON on disk");
        assert!(
            text.contains("failed"),
            "the flag must reach the disk: {text}"
        );
    }

    /// A short Wi-Fi drop marks the missing clip failed; a reconnect that
    /// still delivers it must end READY — the file wins over the flag.
    #[test]
    fn a_reconnected_clip_wins_over_the_failed_flag() {
        let (_guard, ctx, dir) = test_ctx("video-reconnect");
        ctx.set_monitor_capabilities(crate::launch_monitor::MonitorCapabilities {
            shot_video_download: true,
            ..crate::launch_monitor::MonitorCapabilities::NONE
        });
        ctx.record_shot(sample_record(4));
        ctx.mark_session_videos_failed();
        let shot = ctx.read_ui(|ui| ui.shot_store[0].clone());
        assert_eq!(shot.video, crate::shot_store::VideoFlag::Failed);

        let clip = dir.join("clip4.mp4");
        std::fs::write(&clip, b"clip").unwrap();
        ctx.attach_shot_video(
            None,
            15,
            &clip,
            Some(1),
            None,
            ClipExtras {
                overlay: None,
                details: None,
            },
        );
        ctx.drain_shot_store();

        let shot = ctx.read_ui(|ui| ui.shot_store[0].clone());
        let videos = crate::web::dto::video_line(&shot, true, &ctx.shots_dir());
        assert_eq!(videos[0].status, crate::web::dto::VideoStatus::Ready);
    }

    /// C3-5: a link drop marks only the shots a clip was actually expected
    /// for. Test/relay/auto-download-off shots (`video == None`) were flipped
    /// to Failed and their JSON rewritten though no clip was ever coming, and
    /// the flip asked for no repaint of its own.
    #[test]
    fn a_link_drop_only_marks_the_shots_that_were_waiting_for_a_clip() {
        let (_guard, ctx, _dir) = test_ctx("video-linkdrop");
        // No download capability: the first shot waits for no clip.
        ctx.record_shot(sample_record(1));
        ctx.set_monitor_capabilities(crate::launch_monitor::MonitorCapabilities {
            shot_video_download: true,
            ..crate::launch_monitor::MonitorCapabilities::NONE
        });
        // The second one waits.
        ctx.record_shot(sample_record(2));

        let before = ctx.repaint_count();
        ctx.mark_session_videos_failed();

        let flags = ctx.read_ui(|ui| {
            ui.shot_store
                .iter()
                .map(|s| (s.shot.shot_number, s.video))
                .collect::<Vec<_>>()
        });
        let flag_of = |num: i32| flags.iter().find(|(n, _)| *n == num).map(|(_, v)| *v);
        assert_eq!(
            flag_of(1),
            Some(crate::shot_store::VideoFlag::None),
            "a shot that never waited for a clip stays unmarked"
        );
        assert_eq!(
            flag_of(2),
            Some(crate::shot_store::VideoFlag::Failed),
            "the shot that waited still turns failed"
        );
        assert!(
            ctx.repaint_count() > before,
            "the flip asks for the repaint that shows it"
        );
    }

    /// C3-5: the by-number mark stays in the current session. Shot numbers
    /// restart each run, so after a restart an XPRO mark found an older
    /// session's shot with the same number and rewrote it to Failed.
    #[test]
    fn the_by_number_mark_stays_in_the_current_session() {
        let (_guard, ctx, _dir) = test_ctx("video-cross-session");
        // An older session's shot, with the number this run is about to record.
        let mut old = crate::shot_store::StoredShot::new(
            "shot-old-session".into(),
            SystemTime::now(),
            sample_record(9),
        );
        old.session = "older-session".into();
        crate::shot_store::save_shot(&ctx.shots_dir(), &old).unwrap();
        ctx.update_settings(|s| s.video.auto_load_shot_history = true);
        ctx.load_shot_store();
        // The shot this run records: it waits for its clip.
        ctx.set_monitor_capabilities(crate::launch_monitor::MonitorCapabilities {
            shot_video_download: true,
            ..crate::launch_monitor::MonitorCapabilities::NONE
        });
        ctx.record_shot(sample_record(9));

        ctx.mark_shot_video_failed_by_number(9);

        let flags = ctx.read_ui(|ui| {
            ui.shot_store
                .iter()
                .map(|s| (s.session.clone(), s.video))
                .collect::<Vec<_>>()
        });
        let current = ctx.session_id.to_string();
        assert!(
            flags.iter().any(|(session, video)| *session == current
                && *video == crate::shot_store::VideoFlag::Failed),
            "the current session's shot turns failed: {flags:?}"
        );
        assert_eq!(
            flags
                .iter()
                .find(|(session, _)| session == "older-session")
                .map(|(_, video)| *video),
            Some(crate::shot_store::VideoFlag::None),
            "an older session's shot with the same number is untouched"
        );
    }

    #[test]
    fn an_expected_clip_ends_with_the_restart() {
        let (_guard, ctx, _dir) = test_ctx("video-restart");
        let mut stored = crate::shot_store::StoredShot::new(
            "shot-old".into(),
            SystemTime::now(),
            sample_record(7),
        );
        stored.video = crate::shot_store::VideoFlag::Expected;
        crate::shot_store::save_shot(&ctx.shots_dir(), &stored).unwrap();

        ctx.update_settings(|s| s.video.auto_load_shot_history = true);
        ctx.load_shot_store();
        let loaded = ctx.read_ui(|ui| {
            ui.shot_store
                .iter()
                .find(|s| s.id == "shot-old")
                .map(|s| s.video)
        });
        assert_eq!(loaded, Some(crate::shot_store::VideoFlag::None));
    }

    #[test]
    fn concurrent_attach_shot_video_preserves_both_angles() {
        let (_guard, ctx, dir) = test_ctx("dual-angle");
        ctx.record_shot(sample_record(1));

        let c1 = dir.join("clip1.mp4");
        let c2 = dir.join("clip2.mp4");
        std::fs::write(&c1, b"video-one").unwrap();
        std::fs::write(&c2, b"video-two").unwrap();

        // The `9012` swing clip and the `9002` Impact clip name their slots.
        let ctx1 = ctx.clone();
        let ctx2 = ctx.clone();
        let (c1_for_task, c2_for_task) = (c1.clone(), c2.clone());
        let t1 = std::thread::spawn(move || {
            ctx1.attach_shot_video(
                None,
                30,
                &c1_for_task,
                Some(1),
                None,
                ClipExtras {
                    overlay: None,
                    details: None,
                },
            )
        });
        let t2 = std::thread::spawn(move || {
            ctx2.attach_shot_video(
                None,
                30,
                &c2_for_task,
                Some(2),
                None,
                ClipExtras {
                    overlay: None,
                    details: None,
                },
            )
        });
        t1.join().unwrap();
        t2.join().unwrap();

        let snap = ctx.snapshot();
        assert_eq!(snap.shot_store.len(), 1);
        assert_eq!(snap.shot_store[0].video_count(), 2);
        assert!(snap.shot_store[0].angle1.is_some());
        assert!(snap.shot_store[0].angle2.is_some());
        // The temporary downloads are gone: `shots/` holds the only copies.
        assert!(!c1.exists() && !c2.exists());
    }

    /// The id path does no disk checks at all: the in-memory lists hold
    /// every shot of this run (including one with a pending write), the
    /// suffix loop is bounded, and an exhausted loop returns the base.
    #[test]
    fn reserve_shot_id_never_returns_an_id_already_in_use() {
        let (_guard, ctx, _dir) = test_ctx("shot-id");
        let at = SystemTime::now();
        let base = shot_store::new_shot_id(7, at);
        // Empty lists: the base id is free.
        assert_eq!(ctx.reserve_shot_id(7, at), base);

        // This run already holds the base id (a shot whose write is still
        // pending on the worker): the next one gets a suffix.
        let taken = StoredShot::new(base.clone(), at, sample_record(7));
        ctx.update_ui(|ui| ui.shot_store = Arc::new(vec![taken]));
        assert_eq!(ctx.reserve_shot_id(7, at), format!("{base}-1"));

        // Both held now: -2. The live list counts too.
        let live = StoredShot::new(format!("{base}-1"), at, sample_record(8));
        ctx.update_ui(|ui| ui.live_store = Some(Arc::new(vec![live])));
        assert_eq!(ctx.reserve_shot_id(7, at), format!("{base}-2"));

        // Every candidate up to the old bound is held: the loop goes one
        // past it rather than hand back an id already in use — a returned
        // id is never one that is taken, so it can never overwrite a shot.
        let mut all = vec![StoredShot::new(base.clone(), at, sample_record(9))];
        for n in 1u32..=1_000 {
            all.push(StoredShot::new(
                format!("{base}-{n}"),
                at,
                sample_record(10),
            ));
        }
        ctx.update_ui(|ui| {
            ui.shot_store = Arc::new(all);
            ui.live_store = None;
        });
        assert_eq!(ctx.reserve_shot_id(7, at), format!("{base}-1001"));
    }

    /// The next ball may be hit before the clips of the last one are here.
    #[test]
    fn a_clip_goes_to_the_shot_it_was_announced_for() {
        let (_guard, ctx, dir) = test_ctx("late-clip");
        assert_eq!(ctx.latest_shot_id(), None);
        ctx.record_shot(sample_record(1));
        ctx.drain_shot_store();
        let first = ctx.latest_shot_id().expect("recorded");
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        assert_ne!(ctx.latest_shot_id().as_ref(), Some(&first));

        let clip = dir.join("clip.mp4");
        std::fs::write(&clip, b"video").unwrap();
        let attached = ctx.attach_shot_video(
            Some(&first),
            40,
            &clip,
            Some(1),
            None,
            ClipExtras {
                overlay: None,
                details: None,
            },
        );
        assert_eq!(attached.as_ref(), Some(&first));
        let videos = |id: &str| {
            let store = ctx.snapshot().shot_store;
            store.iter().find(|s| s.id == id).unwrap().video_count()
        };
        assert_eq!(videos(&first), 1);
        assert_eq!(videos(&ctx.latest_shot_id().unwrap()), 0);

        // Its shot was deleted: the clip must not end up on another one.
        std::fs::write(&clip, b"video").unwrap();
        assert_eq!(
            ctx.attach_shot_video(
                Some("gone"),
                40,
                &clip,
                Some(1),
                None,
                ClipExtras {
                    overlay: None,
                    details: None
                }
            ),
            None
        );
        assert!(!clip.exists());
        assert_eq!(videos(&ctx.latest_shot_id().unwrap()), 0);
    }

    /// An impact zip goes to the shot its name marks, not to the newest one:
    /// a later shot recorded before the zip lands must not steal it, and a
    /// zip with no shot to attach to is deleted, never attached anywhere.
    #[test]
    fn an_impact_zip_goes_to_the_shot_its_name_marks() {
        let (_guard, ctx, dir) = test_ctx("zip-name");
        // Shot A is recorded; its announced name marks this moment...
        ctx.record_shot(sample_record(1));
        ctx.drain_shot_store();
        let first = ctx.latest_shot_id().expect("recorded");
        let created = ctx
            .read_ui(|ui| {
                ui.shot_store
                    .iter()
                    .find(|s| s.id == first)
                    .map(|s| s.created_at)
            })
            .expect("A stored");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(created as u64);
        // ...and then shot B: B is the newest shot when the zip lands.
        std::thread::sleep(Duration::from_millis(1100));
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        let newest = ctx.latest_shot_id().expect("recorded");
        assert_ne!(newest, first, "B is the newest shot");

        // The name marks A, not the newest one.
        assert_eq!(
            ctx.find_shot_near(at).as_deref(),
            Some(first.as_str()),
            "the closest shot within the window wins"
        );
        let zip = dir.join("impact-src.zip");
        std::fs::write(&zip, b"zip-bytes").unwrap();
        let attached = ctx.attach_shot_impact_zip(ctx.find_shot_near(at).as_deref(), &zip);
        assert_eq!(attached.as_deref(), Some(first.as_str()));
        ctx.drain_shot_store();

        let stored = shot_store::load_shots(&ctx.shots_dir());
        let a = stored.iter().find(|s| s.id == first).expect("A stored");
        let b = stored.iter().find(|s| s.id == newest).expect("B stored");
        let zip_name = format!("{first}_impact.zip");
        assert_eq!(a.impact_zip.as_deref(), Some(zip_name.as_str()));
        assert!(ctx
            .shots_dir()
            .join(&*ctx.session_id)
            .join(&zip_name)
            .is_file());
        assert!(b.impact_zip.is_none(), "the newest shot keeps no zip");
        assert!(!zip.exists(), "the temporary zip is deleted");

        // A moment no shot of the session is close to marks nothing...
        let far = at + Duration::from_secs((ANNOUNCED_SHOT_WINDOW + 10) as u64);
        assert_eq!(ctx.find_shot_near(far), None);
        // ...and a zip with no shot to attach to is deleted, not attached.
        let orphan = dir.join("orphan.zip");
        std::fs::write(&orphan, b"x").unwrap();
        assert_eq!(ctx.attach_shot_impact_zip(None, &orphan), None);
        assert!(!orphan.exists());
        // An older session's shot at the same moment is never picked, even
        // when it is the first one in the list.
        let old = StoredShot::new("shot-old".into(), at, sample_record(9))
            .in_session("older-session", true);
        shot_store::save_shot(&ctx.shots_dir(), &old).unwrap();
        ctx.update_ui(|ui| {
            let list = Arc::make_mut(&mut ui.shot_store);
            list.insert(0, old);
        });
        assert_eq!(ctx.find_shot_near(at).as_deref(), Some(first.as_str()));
    }

    /// A zip that arrives for a shot without a record — the V3 path
    /// attaches the zip, not the clip — carries the shot's own details
    /// record into the store; a zip that holds nothing readable attaches
    /// no record and changes nothing else.
    #[test]
    fn an_impact_zip_carries_the_details_record_when_the_shot_has_none() {
        let (_guard, ctx, dir) = test_ctx("zip-details");
        ctx.record_shot(sample_record(1));
        ctx.drain_shot_store();
        let first = ctx.latest_shot_id().expect("recorded");
        let zip = dir.join("real-details.zip");
        std::fs::write(
            &zip,
            include_bytes!("launch_monitor/mlm/mlm2pro/riff_fixtures/details_fixture_1.zip"),
        )
        .unwrap();
        let attached = ctx.attach_shot_impact_zip(Some(first.as_str()), &zip);
        assert_eq!(attached.as_deref(), Some(first.as_str()));
        ctx.drain_shot_store();
        let stored = shot_store::load_shots(&ctx.shots_dir());
        let a = stored.iter().find(|s| s.id == first).expect("A stored");
        let d = a.details.as_ref().expect("the record rode with the zip");
        assert!(!d.is_empty());
        assert!(d.timing.as_ref().and_then(|t| t.gs_impact_frame).is_some());

        // A shot whose zip holds nothing readable keeps no record.
        std::thread::sleep(Duration::from_millis(1100));
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        let second = ctx.latest_shot_id().expect("recorded");
        let junk = dir.join("junk.zip");
        std::fs::write(&junk, b"not a zip at all").unwrap();
        assert_eq!(
            ctx.attach_shot_impact_zip(Some(second.as_str()), &junk)
                .as_deref(),
            Some(second.as_str())
        );
        ctx.drain_shot_store();
        let stored = shot_store::load_shots(&ctx.shots_dir());
        let b = stored.iter().find(|s| s.id == second).expect("B stored");
        assert!(b.details.is_none(), "an unreadable zip attaches no record");
    }

    fn sample_putt(num: i32) -> ShotRecord {
        ShotRecord {
            club: "PT".into(),
            ball_speed: 8.4,
            spin_rate: 0.0,
            back_spin: 0.0,
            vla: 0.0,
            ..sample_record(num)
        }
    }

    fn putt_clip(dir: &Path, ball_speed: f32) -> PuttClip {
        let path = dir.join("putt.mp4");
        std::fs::write(&path, b"putt-video").unwrap();
        PuttClip {
            path,
            fps: 48,
            ball_speed,
            hla_deg: 0.5,
        }
    }

    #[test]
    fn putt_video_finds_its_putt() {
        let (_guard, ctx, dir) = test_ctx("putt-replay");
        let mut second = sample_putt(2);
        second.ball_speed = 5.25;
        let clip = putt_clip(&dir, 8.4);
        assert_eq!(ctx.attach_putt_video(&clip), Ok(None), "not recorded");

        // The next putt and a full shot came before the clip was encoded.
        ctx.record_shot(sample_putt(1));
        ctx.record_shot(second);
        ctx.record_shot(sample_record(3));
        ctx.drain_shot_store();
        assert!(ctx.attach_putt_video(&clip).unwrap().is_some());
        let snap = ctx.snapshot();
        let videos: Vec<usize> = snap.shot_store.iter().map(|s| s.video_count()).collect();
        assert_eq!(videos, [0, 0, 1]);
        assert_eq!(snap.shot_store[2].clip_fps, 48);
        let stored = shot_store::shot_video_path(&ctx.shots_dir(), &snap.shot_store[2], 1);
        assert_eq!(std::fs::read(stored.unwrap()).unwrap(), b"putt-video");

        // A second clip does not become the other angle.
        assert_eq!(ctx.attach_putt_video(&clip), Ok(None));
    }

    #[test]
    fn each_shot_goes_to_the_session_folder_and_its_csv() {
        let (_guard, ctx, _dir) = test_ctx("session");
        ctx.record_shot(sample_record(1));
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        let folder = ctx.shots_dir().join(&*ctx.session_id);
        let csv = std::fs::read_to_string(folder.join("shots.csv")).unwrap();
        let numbers: Vec<&str> = csv.lines().filter_map(|l| l.split(',').next()).collect();
        assert_eq!(numbers, ["ShotNumber", "1", "2"]);
        assert_eq!(std::fs::read_dir(ctx.shots_dir()).unwrap().count(), 1);

        // A CSV that cannot be written catches up with the next shot.
        std::fs::remove_file(folder.join("shots.csv")).unwrap();
        std::fs::create_dir(folder.join("shots.csv")).unwrap();
        ctx.record_shot(sample_record(3));
        ctx.drain_shot_store();
        std::fs::remove_dir(folder.join("shots.csv")).unwrap();
        ctx.record_shot(sample_record(4));
        ctx.drain_shot_store();
        let csv = std::fs::read_to_string(folder.join("shots.csv")).unwrap();
        assert_eq!(csv.lines().count(), 3, "header, 3 and 4: {csv}");

        ctx.update_settings(|s| s.video.group_shots_by_session = false);
        ctx.record_shot(sample_record(5));
        ctx.drain_shot_store();
        let last = &ctx.snapshot().shot_store[0];
        assert!(ctx.shots_dir().join(&last.id).join("meta.json").is_file());
    }

    /// Club data comes seconds after the ball data, possibly after the next ball.
    #[test]
    fn late_club_data_reaches_the_shot_everywhere() {
        let (_guard, ctx, _dir) = test_ctx("late-club");
        let club = |speed, aoa, path| ClubData {
            angle_of_attack: aoa,
            path,
            ..ClubData::from_speed(speed)
        };
        ctx.record_shot(sample_record(1));
        let mut relayed = sample_record(1);
        relayed.result = RELAYED_RESULT.into();
        ctx.record_shot(relayed.clone());
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        let data = club(90.0, Some(-4.48), Some(1.5));
        let id = ctx.attach_club_data(1, &data).expect("stored");
        ctx.drain_shot_store();

        let check = |shot: &ShotRecord| {
            assert_eq!((shot.club_speed, shot.smash_factor), (90.0, 1.3));
            assert_eq!(
                (shot.attack_angle, shot.club_path),
                (Some(-4.48), Some(1.5))
            );
            assert_eq!(shot.ball_speed, 117.3);
        };
        let snap = ctx.snapshot();
        let listed = snap.shot_store.iter().find(|s| s.id == id).unwrap();
        check(&listed.shot);
        check(&snap.shots[2]);
        assert_eq!(
            (&snap.shots[0], &snap.shots[1]),
            (&sample_record(2), &relayed)
        );
        let on_disk = shot_store::load_shots(&ctx.shots_dir());
        check(&on_disk.iter().find(|s| s.id == id).unwrap().shot);
        let csv_file = ctx.shots_dir().join(&*ctx.session_id).join("shots.csv");
        let csv = || std::fs::read_to_string(&csv_file).unwrap();
        let rows = [listed.shot.clone(), relayed, sample_record(2)];
        assert_eq!(csv(), crate::measurement::format_shots_csv(&rows));

        // Speed only leaves the angles alone, and unknown shots are ignored.
        ctx.attach_club_data(1, &club(0.0, None, None));
        check(&ctx.snapshot().shots[2]);
        assert_eq!(ctx.attach_club_data(77, &data), None);

        // A CSV that cannot be written gets the club data with the next shot.
        let content = csv();
        std::fs::remove_file(&csv_file).unwrap();
        std::fs::create_dir(&csv_file).unwrap();
        ctx.attach_club_data(2, &data).unwrap();
        ctx.drain_shot_store();
        ctx.record_shot(sample_record(3));
        ctx.drain_shot_store();
        ctx.attach_club_data(3, &data).unwrap();
        ctx.drain_shot_store();
        std::fs::remove_dir(&csv_file).unwrap();
        std::fs::write(&csv_file, content).unwrap();
        ctx.record_shot(sample_record(4));
        ctx.drain_shot_store();
        assert_eq!(csv().matches(",-4.48,1.5").count(), 3, "{}", csv());
        assert_eq!(csv().lines().count(), 6);
    }

    /// Late club data carries the face angle, dynamic loft and impact
    /// position (only the Omni reports the last two) into the stored
    /// record, and a 0 speed leaves the shot's own club speed alone.
    #[test]
    fn late_club_data_carries_face_loft_and_impact() {
        let (_guard, ctx, _dir) = test_ctx("late-club-extras");
        ctx.record_shot(sample_record(1));
        ctx.drain_shot_store();
        let club = ClubData {
            face_to_target: Some(-1.2),
            loft: Some(24.5),
            impact_horizontal: Some(0.5),
            impact_vertical: Some(-0.25),
            ..ClubData::from_speed(0.0)
        };
        ctx.attach_club_data(1, &club).expect("stored");
        let shot = &ctx.snapshot().shot_store[0].shot;
        assert_eq!(shot.face_angle, Some(-1.2));
        assert_eq!(shot.dynamic_loft, Some(24.5));
        assert_eq!(shot.impact_horizontal, Some(0.5));
        assert_eq!(shot.impact_vertical, Some(-0.25));
        assert_eq!(shot.club_speed, 85.0);
    }

    /// With many stored shots the late-club update leaves the caller's task
    /// free: the lists answer it, the ordered worker writes — no full load
    /// on the shot path, however big the store grows.
    #[test]
    fn late_club_with_many_stored_shots_leaves_the_caller_free() {
        let (_guard, ctx, _dir) = test_ctx("attach-many");
        for n in 1..=300 {
            ctx.record_shot(sample_record(n));
        }
        ctx.drain_shot_store();
        assert_eq!(shot_store::load_shots(&ctx.shots_dir()).len(), 300);

        let club = ClubData {
            path: Some(2.5),
            ..ClubData::from_speed(0.0)
        };
        let started = Instant::now();
        let id = ctx.attach_club_data(150, &club).expect("listed");
        let elapsed = started.elapsed();
        ctx.drain_shot_store();
        assert!(
            elapsed < Duration::from_secs(1),
            "the caller waited {elapsed:?}"
        );
        let stored = shot_store::load_shots(&ctx.shots_dir())
            .into_iter()
            .find(|s| s.id == id)
            .expect("stored");
        assert_eq!(stored.shot.club_path, Some(2.5));
    }

    /// Recording queues its disk writes instead of doing them on the
    /// caller's task: with a backlog waiting, the next record and its late
    /// club update return at once, and the writes keep arrival order — the
    /// club update lands behind its shot's own write, never before it.
    #[test]
    fn queued_shots_and_their_late_club_keep_their_order() {
        let (_guard, ctx, _dir) = test_ctx("ordered-queue");
        for n in 1..=200 {
            ctx.record_shot(sample_record(n));
        }
        let started = Instant::now();
        ctx.record_shot(sample_record(201));
        let club = ClubData {
            path: Some(1.5),
            ..ClubData::from_speed(0.0)
        };
        let _ = ctx.attach_club_data(201, &club);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "the caller waited {elapsed:?}"
        );
        ctx.drain_shot_store();

        let stored = shot_store::load_shots(&ctx.shots_dir());
        assert_eq!(stored.len(), 201, "every shot written exactly once");
        let ids: HashSet<&str> = stored.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids.len(), 201, "no id claimed twice");
        let shot = stored
            .iter()
            .find(|s| s.shot.shot_number == 201)
            .expect("stored");
        assert_eq!(shot.shot.club_path, Some(1.5), "the club update landed");
    }

    /// A context whose `shots/` folder has an earlier session with one shot.
    fn ctx_with_history(tag: &str) -> (crate::testdirs::TempDirGuard, SharedContext, PathBuf) {
        let (guard, ctx, dir) = test_ctx(tag);
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let old = StoredShot::new("shot-001700000000-9".into(), at, sample_record(9))
            .in_session("session-20231114-221320", true);
        shot_store::save_shot(&ctx.shots_dir(), &old).unwrap();
        (guard, ctx, dir)
    }

    fn listed(ctx: &SharedContext) -> Vec<i32> {
        ctx.read_ui(|ui| ui.shot_store.iter().map(|s| s.shot.shot_number).collect())
    }

    /// The unit's own readouts describe it while it is connected: a status
    /// that says otherwise clears them, so a disconnected unit never shows
    /// a stale battery, bolt or signal. Connected statuses keep them.
    #[test]
    fn a_disconnected_status_clears_the_unit_readouts() {
        let (_guard, ctx, _dir) = test_ctx("clear-readouts");
        ctx.set_lm_status("CONNECTED, READY");
        ctx.set_lm_battery(80);
        ctx.set_lm_charging(crate::launch_monitor::ChargeState::Charging);
        ctx.set_lm_rssi(-55);
        let state = ctx.snapshot();
        assert_eq!(state.lm_battery, "80%");
        assert_eq!(
            state.lm_charging,
            crate::launch_monitor::ChargeState::Charging
        );
        assert_eq!(state.lm_rssi, "-55");

        ctx.set_lm_status("DISCONNECTED");
        let state = ctx.snapshot();
        assert!(
            state.lm_battery.is_empty(),
            "stale battery after disconnect"
        );
        assert_eq!(
            state.lm_charging,
            crate::launch_monitor::ChargeState::default()
        );
        assert!(state.lm_rssi.is_empty(), "stale signal after disconnect");

        // Connected again: the readouts are the driver's to set.
        ctx.set_lm_status("CONNECTED");
        assert!(ctx.snapshot().lm_battery.is_empty());
        ctx.set_lm_battery(45);
        assert_eq!(ctx.snapshot().lm_battery, "45%");
    }

    /// Auto detection's switch request waits in the UI state, and a monitor
    /// switch clears it: a request for the monitor that just went is stale.
    #[test]
    fn the_auto_switch_request_waits_and_a_switch_clears_it() {
        let (_guard, ctx, _dir) = test_ctx("auto-switch-request");
        assert!(ctx.read_ui(|ui| ui.auto_switch_request).is_none());

        ctx.request_rapsodo_switch(LaunchMonitorKind::Mlm2xPro);
        assert_eq!(
            ctx.read_ui(|ui| ui.auto_switch_request),
            Some(LaunchMonitorKind::Mlm2xPro)
        );

        // The backend's monitor swap clears the stale request.
        let registry = MonitorRegistry::with_defaults();
        let descriptor = registry
            .descriptor(LaunchMonitorKind::Mlm2Pro)
            .expect("the MLM2PRO descriptor");
        ctx.reset_monitor_state(descriptor);
        assert!(ctx.read_ui(|ui| ui.auto_switch_request).is_none());
    }

    #[test]
    fn earlier_shots_are_listed_at_startup_only_if_wanted() {
        let (_guard, ctx, _dir) = ctx_with_history("autoload");
        ctx.update_settings(|s| s.video.auto_load_shot_history = false);
        ctx.load_shot_store();
        assert!(listed(&ctx).is_empty());
        ctx.update_settings(|s| s.video.auto_load_shot_history = true);
        ctx.load_shot_store();
        assert_eq!(listed(&ctx), [9]);
    }

    /// The app opens a fresh session: with the default settings nothing
    /// loads at startup. The shots stay on disk and in the sessions browser.
    #[test]
    fn a_fresh_start_lists_no_earlier_shots() {
        let (_guard, ctx, _dir) = ctx_with_history("fresh-start");
        ctx.load_shot_store();
        assert!(listed(&ctx).is_empty());
        assert_eq!(shot_store::load_shots(&ctx.shots_dir()).len(), 1);
        ctx.refresh_sessions();
        assert_eq!(ctx.snapshot().sessions.len(), 1);
    }

    #[test]
    fn a_stored_session_is_shown_until_the_next_shot() {
        let (_guard, ctx, _dir) = ctx_with_history("show-session");
        ctx.record_shot(sample_record(1));
        ctx.drain_shot_store();
        ctx.refresh_sessions();
        let sessions = ctx.snapshot().sessions;
        assert_eq!(sessions.len(), 2);
        let old = sessions[1].id.clone();

        ctx.show_session(Some(old.clone()));
        assert_eq!(listed(&ctx), [9]);
        assert_eq!(ctx.snapshot().shown_session.as_ref(), Some(&old));
        ctx.show_session(None);
        assert_eq!(listed(&ctx), [1]);

        ctx.show_session(Some(old));
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        assert_eq!(listed(&ctx), [2, 1]);
        assert_eq!(ctx.snapshot().shown_session, None);
        ctx.show_session(Some("session-gone".into()));
        assert_eq!(listed(&ctx), [2, 1]);
    }

    #[test]
    fn clearing_keeps_the_files_unless_told_otherwise() {
        let (_guard, ctx, dir) = ctx_with_history("clear");
        ctx.record_shot(sample_putt(1));
        ctx.drain_shot_store();
        ctx.clear_shots(false);
        assert!(listed(&ctx).is_empty() && ctx.snapshot().shots.is_empty());
        assert_eq!(shot_store::load_shots(&ctx.shots_dir()).len(), 2);

        // A late clip is stored, but does not fill the list again.
        let clip = putt_clip(&dir, 8.4);
        assert!(ctx.attach_putt_video(&clip).unwrap().is_some());
        assert!(listed(&ctx).is_empty());

        // Deleting while looking at an old session leaves the live one alone.
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        ctx.show_session(Some("session-20231114-221320".into()));
        ctx.clear_shots(true);
        assert_eq!(listed(&ctx), [2]);
        assert_eq!(ctx.snapshot().shots.len(), 1);
        assert_eq!(shot_store::load_shots(&ctx.shots_dir()).len(), 2);

        ctx.show_session(Some(ctx.session_id.to_string()));
        ctx.clear_shots(true);
        assert!(listed(&ctx).is_empty() && ctx.snapshot().shots.is_empty());
        assert_eq!(std::fs::read_dir(ctx.shots_dir()).unwrap().count(), 0);

        // No clip for a shot that is gone.
        ctx.attach_shot_video(
            None,
            30,
            &clip.path,
            None,
            None,
            ClipExtras {
                overlay: None,
                details: None,
            },
        );
        assert!(listed(&ctx).is_empty());
    }

    #[test]
    fn deleting_a_session_leaves_all_others_alone() {
        const OLD: &str = "session-20231114-221320";
        let (_guard, ctx, _dir) = ctx_with_history("delete-session");
        ctx.update_settings(|s| s.video.auto_load_shot_history = true);
        ctx.load_shot_store();
        ctx.record_shot(sample_record(1));
        ctx.drain_shot_store();
        let current = ctx.session_id.to_string();
        // A shot of an older version, listed by day.
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let legacy = StoredShot::new("shot-001600000000-5".into(), at, sample_record(5));
        shot_store::save_shot(&ctx.shots_dir(), &legacy).unwrap();
        // Not ours, even though it is in the session's folder.
        let notes = ctx.shots_dir().join(OLD).join("notes.txt");
        std::fs::write(&notes, "mine").unwrap();
        let stored = || {
            let shots = shot_store::load_shots(&ctx.shots_dir());
            shots.iter().map(|s| s.shot.shot_number).collect::<Vec<_>>()
        };
        assert_eq!(stored(), [1, 9, 5]);

        // Not what the user agreed to, or no session at all.
        for (id, shots) in [(OLD, 2), (OLD, 0), ("..", 0), ("session-gone", 1), ("", 0)] {
            ctx.delete_session(id, shots);
            assert_eq!(stored(), [1, 9, 5], "{id}");
        }

        // While it is shown: back to the live list, which had it as well.
        ctx.show_session(Some(OLD.into()));
        assert_eq!(listed(&ctx), [9]);
        ctx.delete_session(OLD, 1);
        assert_eq!((stored(), listed(&ctx)), (vec![1, 5], vec![1]));
        assert_eq!(ctx.snapshot().shown_session, None);
        assert_eq!(ctx.snapshot().shots.len(), 1);
        assert!(notes.is_file());

        // The current one while another is shown, which stays.
        let day = legacy.session_key();
        ctx.show_session(Some(day.clone()));
        ctx.delete_session(&current, 1);
        assert_eq!((stored(), listed(&ctx)), (vec![5], vec![5]));
        assert_eq!(ctx.snapshot().shown_session.as_ref(), Some(&day));
        assert!(ctx.snapshot().shots.is_empty());
        assert!(!ctx.shots_dir().join(&current).exists());

        // And it goes on with the next shot.
        ctx.record_shot(sample_record(2));
        ctx.drain_shot_store();
        assert_eq!((stored(), listed(&ctx)), (vec![2, 5], vec![2]));
        let csv = ctx.shots_dir().join(&current).join("shots.csv");
        assert_eq!(std::fs::read_to_string(csv).unwrap().lines().count(), 2);

        ctx.delete_session(&day, 1);
        assert_eq!(stored(), [2]);
    }

    #[cfg(unix)]
    #[test]
    fn a_session_that_cannot_be_deleted_stays_listed() {
        use std::os::unix::fs::PermissionsExt;
        let (_guard, ctx, _dir) = ctx_with_history("delete-fails");
        ctx.update_settings(|s| s.video.auto_load_shot_history = true);
        ctx.load_shot_store();
        let folder = ctx.shots_dir().join("session-20231114-221320");
        let lock = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        lock(0o555);
        // Root may delete anything.
        if std::fs::write(folder.join("probe"), "").is_err() {
            ctx.delete_session("session-20231114-221320", 1);
            assert_eq!(listed(&ctx), [9]);
            let (text, ..) = ctx.snapshot().snackbar.unwrap();
            assert!(text.contains("could not be deleted"), "{text}");
        }
        lock(0o755);
    }

    #[test]
    fn only_one_update_is_installed_at_a_time() {
        let (_guard, ctx, _dir) = test_ctx("update");
        assert!(ctx.begin_update_install().is_none(), "there is none");
        let update = UpdateInfo {
            tag_name: "v9.0.0".into(),
            html_url: "https://example.test/v9.0.0".into(),
            asset_name: Some("a.tar.gz".into()),
            asset_url: Some("https://example.test/a.tar.gz".into()),
            sha256sums_url: None,
            body: None,
            is_prerelease: false,
        };
        ctx.update_ui(|ui| ui.available_update = Some(update.clone()));
        assert!(ctx.begin_update_install().is_none(), "no checksums");
        ctx.update_ui(|ui| {
            let update = ui.available_update.as_mut().unwrap();
            update.sha256sums_url = Some("https://example.test/SHA256SUMS.txt".into());
        });
        assert!(ctx.begin_update_check());
        assert!(!ctx.begin_update_check() && ctx.begin_update_install().is_none());

        ctx.set_update_install_state(UpdateInstallState::Error("offline".into()));
        assert!(ctx.begin_update_install().is_some(), "can be tried again");
        assert!(ctx.begin_update_install().is_none());
        assert!(!ctx.begin_update_check());
    }

    #[test]
    fn snapshot_shares_arc_collections() {
        let (_guard, ctx, _dir) = test_ctx("arc");
        ctx.record_shot(sample_record(1));
        let a = ctx.snapshot();
        let b = ctx.snapshot();
        assert!(Arc::ptr_eq(&a.shot_store, &b.shot_store));
        assert!(Arc::ptr_eq(&a.shots, &b.shots));
        assert!(Arc::ptr_eq(&a.settings, &b.settings));
    }

    /// The source rules, state by state.
    #[test]
    fn tournament_source_rules_per_state() {
        use super::ShotSource as S;
        // Off: nothing is refused.
        for source in [
            S::LaunchMonitor,
            S::BuiltInPutting(true),
            S::BuiltInPutting(false),
            S::TestShot,
            S::Relay,
            S::ExternalPutting,
        ] {
            assert_eq!(
                tournament_source_rejection(Tournament::Off, source),
                None,
                "{source:?}"
            );
        }
        // On: only the made-up test shots.
        assert_eq!(
            tournament_source_rejection(Tournament::On, S::TestShot),
            Some("Test shots are off in Tournament Mode. You can turn it off in the settings.")
        );
        for source in [
            S::LaunchMonitor,
            S::BuiltInPutting(true),
            S::BuiltInPutting(false),
            S::Relay,
            S::ExternalPutting,
        ] {
            assert_eq!(
                tournament_source_rejection(Tournament::On, source),
                None,
                "{source:?}"
            );
        }
        // Locked: the raw-measurement rules.
        assert_eq!(
            tournament_source_rejection(Tournament::Locked, S::LaunchMonitor),
            None
        );
        assert_eq!(
            tournament_source_rejection(Tournament::Locked, S::BuiltInPutting(true)),
            None
        );
        assert_eq!(
            tournament_source_rejection(Tournament::Locked, S::BuiltInPutting(false)),
            Some("Pureplay tournament rounds need the putting speed multiplier at 1.0.")
        );
        assert_eq!(
            tournament_source_rejection(Tournament::Locked, S::TestShot),
            Some("Test shots are off during a Pureplay tournament round.")
        );
        assert_eq!(
            tournament_source_rejection(Tournament::Locked, S::Relay),
            Some("Shots from relay clients are off during a Pureplay tournament round.")
        );
        assert_eq!(tournament_source_rejection(Tournament::Locked, S::ExternalPutting),
            Some("Pureplay tournament rounds need the built-in putting camera. You can select it in the putting settings."));
    }

    /// Pureplay's written permission, whatever Tournament Mode says: test
    /// shots, relay-client shots and external putting never go to a Pureplay
    /// simulator; the simulator's own shots and the built-in camera stay.
    #[test]
    fn pureplay_source_rules() {
        use super::ShotSource as S;
        assert_eq!(
            pureplay_source_rejection(S::TestShot),
            Some("Test shots are not sent to Pureplay.")
        );
        assert_eq!(
            pureplay_source_rejection(S::Relay),
            Some("Shots from relay clients are not sent to Pureplay.")
        );
        assert_eq!(
            pureplay_source_rejection(S::ExternalPutting),
            Some("External putting is not sent to Pureplay. Select the built-in putting camera in the putting settings.")
        );
        for source in [
            S::LaunchMonitor,
            S::BuiltInPutting(true),
            S::BuiltInPutting(false),
        ] {
            assert_eq!(pureplay_source_rejection(source), None, "{source:?}");
        }
    }

    /// The session flag, the choice and the connected target decide: a
    /// Pureplay session, the Pureplay (OpenConnect) choice, or a Pureplay
    /// target discovery named or self-naming activates the rules; the refuse
    /// helper reports them and leaves the simulator's own shots alone.
    #[test]
    fn pureplay_refuse_follows_the_session_the_choice_and_the_target() {
        let (_guard, ctx, _dir) = test_ctx("pureplay-refuse");
        use super::ShotSource as S;
        // Nothing connected, the default choice: no refusals.
        assert!(!ctx.pureplay_simulator_active());
        assert!(!ctx.pureplay_refuse(S::TestShot));

        // A Pureplay session runs: the three sources are refused, the rest
        // pass.
        ctx.set_pureplay_session(true);
        assert!(ctx.pureplay_simulator_active());
        assert!(ctx.pureplay_refuse(S::TestShot));
        assert!(ctx.pureplay_refuse(S::Relay));
        assert!(ctx.pureplay_refuse(S::ExternalPutting));
        assert!(!ctx.pureplay_refuse(S::LaunchMonitor));
        assert!(!ctx.pureplay_refuse(S::BuiltInPutting(true)));

        // The session ends, but the Pureplay (OpenConnect) choice keeps the
        // rules.
        ctx.set_pureplay_session(false);
        assert!(!ctx.pureplay_refuse(S::TestShot));
        ctx.update_settings(|s| {
            s.open_connect.simulator = crate::settings::Simulator::PureplayOpenConnect
        });
        assert!(ctx.pureplay_simulator_active());
        assert!(ctx.pureplay_refuse(S::TestShot));

        // The target flag: a Pureplay program discovery named on this
        // computer, or one that names itself — the rules follow the
        // connected simulator whatever the choice says.
        ctx.update_settings(|s| s.open_connect.simulator = crate::settings::Simulator::Auto);
        assert!(!ctx.pureplay_simulator_active());
        ctx.set_pureplay_target(true);
        assert!(ctx.pureplay_simulator_active());
        assert!(ctx.pureplay_refuse(S::TestShot));
        assert!(ctx.pureplay_refuse(S::Relay));
        assert!(ctx.pureplay_refuse(S::ExternalPutting));
        assert!(!ctx.pureplay_refuse(S::LaunchMonitor));
        ctx.set_pureplay_target(false);
        assert!(!ctx.pureplay_simulator_active());
        assert!(!ctx.pureplay_refuse(S::TestShot));
    }

    /// The setting drives the state; a recorded round holds it on whatever
    /// the setting says, and the relay warning follows the combination.
    #[test]
    fn tournament_state_matrix() {
        let (_guard, ctx, _dir) = test_ctx("tournament-state");
        // The default: the setting is on.
        assert_eq!(ctx.snapshot().tournament, Tournament::On);
        assert!(ctx.tournament_active());

        // The setting off takes effect while nothing is locked.
        ctx.update_settings(|s| s.open_connect.tournament_mode = false);
        ctx.refresh_tournament();
        assert_eq!(ctx.snapshot().tournament, Tournament::Off);
        assert!(!ctx.tournament_active());

        // A recorded round forces it on.
        ctx.tournament_round_started();
        assert_eq!(ctx.snapshot().tournament, Tournament::Locked);
        assert!(ctx.tournament_active());
        assert!(ctx.tournament_locked());

        // Turning the setting off during the round takes effect at its end.
        ctx.update_settings(|s| s.open_connect.tournament_mode = true);
        ctx.refresh_tournament();
        assert_eq!(
            ctx.snapshot().tournament,
            Tournament::Locked,
            "the round holds it"
        );
        ctx.tournament_round_ended();
        assert_eq!(ctx.snapshot().tournament, Tournament::On);

        // And with the setting off, the round still ends at Off.
        ctx.update_settings(|s| s.open_connect.tournament_mode = false);
        ctx.tournament_round_started();
        assert_eq!(ctx.snapshot().tournament, Tournament::Locked);
        ctx.tournament_round_ended();
        assert_eq!(ctx.snapshot().tournament, Tournament::Off);

        // The relay warning: relay on and the mode active, announced once.
        ctx.update_settings(|s| {
            s.open_connect.enable_api_relay = true;
            s.open_connect.tournament_mode = true;
        });
        ctx.refresh_tournament();
        ctx.refresh_relay_unverified();
        assert!(ctx.snapshot().relay_unverified);
        let first = ctx.snapshot().snackbar.expect("the warning");
        assert!(first.0.contains("can't verify data sent by other programs"));
        ctx.refresh_relay_unverified();
        assert!(ctx.snapshot().relay_unverified);
        // Unrelated changes do not repeat it.
        ctx.update_settings(|s| s.video.reduce_live_video = true);
        ctx.refresh_relay_unverified();
        assert_eq!(ctx.snapshot().snackbar.map(|(m, ..)| m), Some(first.0));
        // Relay off: the warning is gone.
        ctx.update_settings(|s| s.open_connect.enable_api_relay = false);
        ctx.refresh_relay_unverified();
        assert!(!ctx.snapshot().relay_unverified);
    }

    /// Repeated refusals stay refused, but are reported at most once per ten
    /// seconds.
    #[test]
    fn tournament_notices_are_throttled() {
        let (_guard, ctx, _dir) = test_ctx("tournament-throttle");
        assert!(ctx.tournament_refuse(ShotSource::TestShot));
        let first = ctx.snapshot().snackbar.expect("the refusal");
        // Refused again, but the notice does not pop up again.
        assert!(ctx.tournament_refuse(ShotSource::TestShot));
        let again = ctx.snapshot().snackbar.expect("still there");
        assert_eq!(again.0, first.0);
        assert_eq!(again.1, first.1, "no new popup within ten seconds");
        // A source the state takes is not refused at all.
        assert!(!ctx.tournament_refuse(ShotSource::LaunchMonitor));
    }

    // ---- The hotkey remote's gates ----------------------------------------

    fn remote_tap_card() -> crate::remote::cards::ResolvedCard {
        use crate::remote::cards::{CardColor, CardSize, HoldMode, ResolvedCard};
        use crate::remote::keys::KeyCombo;
        ResolvedCard {
            action: "mulligan".to_string(),
            group: "shot".to_string(),
            label: "Mulligan".to_string(),
            icon: "mulligan".to_string(),
            show_label: true,
            size: CardSize::Small,
            color: CardColor::None,
            key: Some(KeyCombo::parse("ctrl+m").expect("key")),
            double_tap: None,
            hold: HoldMode::Off,
            changed: false,
        }
    }

    fn remote_target(addr: &str) -> crate::open_connect::SimulatorTarget {
        crate::open_connect::SimulatorTarget {
            simulator: crate::open_connect::FoundSimulator::GsPro,
            label: "GSPro".to_string(),
            addr: addr.to_string(),
            port: 921,
            owner_pid: 4242,
        }
    }

    /// The engine starts on its own thread with the default (off) gate: the
    /// first `remote()` call after app start must sync the real settings and
    /// connection right away, or the first press fails with "remote is off".
    #[test]
    fn the_first_remote_call_syncs_the_gates() {
        let (_guard, ctx, _dir) = test_ctx("remote-first-sync");
        ctx.update_settings(|s| s.remote.enabled = true);
        ctx.set_simulator(Some(remote_target("127.0.0.1")));
        let clock = crate::remote::inject::fakes::FakeClock::default();
        let inj = crate::remote::inject::fakes::FakeInjector::new(clock.clone());
        let events = inj.events();
        let ctrl = ctx
            .remote_with(|| crate::remote::RemoteController::spawn(Box::new(inj)))
            .expect("the controller starts on the fake backend");
        // The very first tap after app start goes through: the gate is no
        // longer the worker's default.
        ctrl.tap(&remote_tap_card())
            .expect("the first press after app start must not fail with \"remote is off\"");
        assert!(!events.steps().is_empty(), "the tap reached the injector");
    }

    /// `local` follows the target address, not a hardcoded true: a simulator
    /// on another computer is refused with the engine's own words.
    #[test]
    fn a_simulator_on_another_computer_is_refused() {
        let (_guard, ctx, _dir) = test_ctx("remote-not-local");
        ctx.update_settings(|s| s.remote.enabled = true);
        // TEST-NET-1: an address no computer of this app owns.
        ctx.set_simulator(Some(remote_target("192.0.2.99")));
        let clock = crate::remote::inject::fakes::FakeClock::default();
        let inj = crate::remote::inject::fakes::FakeInjector::new(clock.clone());
        let ctrl = ctx
            .remote_with(|| crate::remote::RemoteController::spawn(Box::new(inj)))
            .expect("the controller starts on the fake backend");
        let e = ctrl.tap(&remote_tap_card()).unwrap_err();
        assert_eq!(e.kind, crate::remote::RefusalKind::NotLocal);
    }
}

#[cfg(test)]
mod debug_tmp {
    // temporary - removed
}
