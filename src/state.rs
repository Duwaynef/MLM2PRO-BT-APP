//! Shared cross-thread application state (`SharedContext` / `UiState`) and the
//! `BackendCommand` channel between UI and Tokio backend workers.
//!
//! ## Concurrency & Lock Ordering Invariants
//! - `SharedContext::ui` holds UI-visible state with `Arc`-backed collections
//!   (`settings`, `shot_store`, `shots`) so `snapshot()` is O(1) at 60 FPS.
//! - Never hold `ui` while locking `logger`, `repaint_ctx`, or `shot_store_io`,
//!   and never perform disk I/O while holding `ui`.
//! - `shot_store_io` serializes all `shots/` directory mutations (`load`,
//!   `record`, `prune`, `attach_latest_shot_video`) so dual-angle `9012`
//!   attachments never clobber Angle 1/Angle 2 or concurrent shots.

use crate::launch_monitor::{
    LaunchMonitor, LaunchMonitorKind, MonitorCapabilities, MonitorCommand, MonitorDescriptor,
    MonitorHandle, MonitorRegistry, MonitorStateSlot, MonitorStatus,
};
use crate::logger::{AppLogger, LogLevel};
use crate::measurement::ShotRecord;
use crate::open_connect::OpenConnectApiMessage;
use crate::putting_tracker::PuttClip;
use crate::settings::{load_settings_with_warning, resolve_data_dir, save_settings, AppSettings};
use crate::shot_store::{self, SessionSummary, StoredShot};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Instant, SystemTime};
use tokio::sync::mpsc::UnboundedSender;

/// Cap the in-memory shot tables; disk (`shots/`) remains the source of truth.
const MAX_IN_MEMORY_SHOTS: usize = 500;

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

#[derive(Debug, Clone)]
pub enum BackendCommand {
    ConnectGsPro,
    /// The simulator was launched: connect as soon as it is ready.
    ConnectLaunchedGsPro,
    DisconnectGsPro,
    SendShot(OpenConnectApiMessage),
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
        ball_speed: f64,
        hla: f64,
        bypass_club_check: bool,
    },
    /// The replay clip of a native putt is ready. The file is temporary and is
    /// deleted once handled.
    AttachPuttReplay(PuttClip),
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
    pub lm_rssi: String,
    /// The launch monitor the backend is driving. Follows the one selected in
    /// the settings once the previous one is shut down.
    pub active_monitor: LaunchMonitorKind,
    /// What the active monitor can do in its current mode.
    pub monitor_capabilities: MonitorCapabilities,
    /// The active monitor is not ready to be armed by the simulator. Set and
    /// cleared by its driver.
    pub remote_arm_held: bool,
    /// Bumped once per connection that is held for alignment. The GUI opens
    /// the Alignment window when it sees a new value. Only starts over when
    /// another monitor takes over.
    pub alignment_prompt_seq: u64,
    /// State only the active monitor's driver and its windows understand.
    pub monitor_state: MonitorStateSlot,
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
    pub putting_status: String,
    pub putting_enabled: bool,
    /// Putting was turned on by the settings or the user, not merely by the
    /// simulator selecting a putter.
    pub putting_wanted: bool,
    /// Current session shots, newest first (`Arc` for O(1) snapshot).
    pub shots: Arc<Vec<ShotRecord>>,
    pub snackbar: Option<(String, Instant, u64)>,
    pub update_url: Option<String>,
    pub relay_status: RelayStatus,
    /// Current settings (`Arc` for O(1) snapshot).
    pub settings: Arc<AppSettings>,
    pub next_shot_number: i32,
}

impl UiState {
    pub fn new(settings: AppSettings) -> Self {
        let lm_status = initial_lm_status(&settings);
        Self {
            gspro_status: "NOT CONNECTED".to_string(),
            gspro_club: String::new(),
            gspro_handed: String::new(),
            lm_status,
            lm_battery: String::new(),
            lm_rssi: String::new(),
            active_monitor: settings.monitors.active_monitor,
            monitor_capabilities: MonitorCapabilities::NONE,
            remote_arm_held: false,
            alignment_prompt_seq: 0,
            monitor_state: MonitorStateSlot::default(),
            shot_store: Arc::new(Vec::new()),
            live_store: None,
            shown_session: None,
            sessions: Arc::new(Vec::new()),
            putting_status: String::new(),
            putting_enabled: false,
            putting_wanted: false,
            shots: Arc::new(Vec::new()),
            snackbar: None,
            update_url: None,
            relay_status: RelayStatus::default(),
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

#[derive(Clone)]
pub struct SharedContext {
    pub ui: Arc<Mutex<UiState>>,
    pub data_dir: PathBuf,
    pub settings_path: PathBuf,
    pub logger: AppLogger,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    shot_store_io: Arc<Mutex<()>>,
    /// The session of this run, see [`shot_store`].
    session_id: Arc<str>,
    /// Shots not in the session's CSV yet, because a spreadsheet program had it
    /// locked.
    csv_backlog: Arc<Mutex<Vec<ShotRecord>>>,
    cmd_tx: UnboundedSender<BackendCommand>,
    headless: bool,
    /// Weak, because the driver itself holds a context.
    monitor: Arc<Mutex<Option<Weak<dyn LaunchMonitor>>>>,
}

impl SharedContext {
    pub fn new(cmd_tx: UnboundedSender<BackendCommand>) -> Self {
        Self::new_in_dir(resolve_data_dir(), cmd_tx)
    }

    pub(crate) fn new_in_dir(data_dir: PathBuf, cmd_tx: UnboundedSender<BackendCommand>) -> Self {
        let settings_path = data_dir.join("Settings.json");
        let log_path = data_dir.join("appLog.log");
        let (settings, load_warning) = load_settings_with_warning(&settings_path);
        let logger = AppLogger::new_with_rotation(
            log_path,
            settings.application_settings.rotate_log_on_startup,
            settings.application_settings.backup_log_on_rotate,
        );
        logger.set_level(settings.application_settings.log_level);
        let mut ui_state = UiState::new(settings);
        // The GUI may draw before the backend has created the driver, so start
        // from what that driver is going to report.
        let kind = ui_state.active_monitor;
        if let Some(monitor) = MonitorRegistry::with_defaults().descriptor(kind) {
            ui_state.monitor_capabilities = *(monitor.capabilities)(&ui_state.settings);
        }
        let ui = Arc::new(Mutex::new(ui_state));

        let ctx = Self {
            ui,
            data_dir,
            settings_path,
            logger,
            repaint_ctx: Arc::new(Mutex::new(None)),
            shot_store_io: Arc::new(Mutex::new(())),
            session_id: shot_store::new_session_id(chrono::Local::now()).into(),
            csv_backlog: Arc::default(),
            cmd_tx,
            headless: false,
            monitor: Arc::new(Mutex::new(None)),
        };
        if let Some(warn) = load_warning {
            ctx.show_snackbar(warn, 8);
        }
        ctx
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
            ui.monitor_capabilities = *(next.capabilities)(&ui.settings);
            ui.lm_status = initial_lm_status(&ui.settings);
            ui.lm_battery.clear();
            ui.lm_rssi.clear();
            ui.remote_arm_held = false;
            ui.alignment_prompt_seq = 0;
            ui.monitor_state = MonitorStateSlot::default();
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

    pub fn set_repaint_ctx(&self, ctx: egui::Context) {
        {
            let mut guard = self.repaint_ctx.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(ctx.clone());
        }
        self.logger.set_repaint_ctx(ctx);
    }

    pub fn request_repaint(&self) {
        let ctx_opt = self
            .repaint_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(ctx) = ctx_opt {
            ctx.request_repaint();
        }
    }

    pub fn send(&self, cmd: impl Into<BackendCommand>) {
        let _ = self.cmd_tx.send(cmd.into());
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
        if let Err(e) = save_settings(&self.settings_path, &updated) {
            self.logger
                .error(format!("Error saving Settings.json: {e}"));
        }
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
        let changed = {
            let mut guard = self.lock_ui();
            let changed = guard.lm_status != next;
            if changed {
                guard.lm_status = next.clone();
            }
            changed
        };
        if changed {
            self.logger.debug(format!("LM Status: {next}"));
        }
        self.request_repaint();
    }

    pub fn set_lm_battery(&self, pct: u8) {
        self.lock_ui().lm_battery = format!("{pct}%");
        self.request_repaint();
    }

    pub fn set_lm_rssi(&self, rssi: i16) {
        self.lock_ui().lm_rssi = rssi.to_string();
        self.request_repaint();
    }

    pub fn set_putting_status(&self, s: impl Into<String>) {
        self.lock_ui().putting_status = s.into();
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
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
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
        let total = loaded.len();
        loaded.truncate(MAX_IN_MEMORY_SHOTS);
        self.lock_ui().shot_store = Arc::new(loaded);
        self.logger.info(format!(
            "ShotStore: loaded {total} persisted shot(s) from {}",
            shots_dir.display()
        ));
        self.request_repaint();
    }

    /// Record one measured shot: in-memory lists, persistent `shots/` folder
    /// (JSON metrics and the session's CSV) and retention pruning.
    pub fn record_shot(&self, shot: ShotRecord) {
        self.push_shot(shot.clone());

        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let (grouped, keep_all, max_keep) = self.read_ui(|ui| {
            let video = &ui.settings.video;
            (
                video.group_shots_by_session,
                video.keep_all_shots,
                video.effective_shot_limit(),
            )
        });
        let at = SystemTime::now();
        let id = shot_store::unique_shot_id(&shots_dir, &self.session_id, shot.shot_number, at);
        let stored = StoredShot::new(id, at, shot).in_session(&self.session_id, grouped);
        match shot_store::save_shot(&shots_dir, &stored) {
            Ok(_) => {
                self.logger.info(format!(
                    "ShotStore: saved shot {} ({} mph ball)",
                    stored.id, stored.shot.ball_speed
                ));
            }
            Err(e) => self.logger.error(format!("ShotStore: {e}")),
        }
        self.append_to_session_csv(&shots_dir, &stored);

        if !keep_all {
            shot_store::prune_shots(&shots_dir, max_keep);
        }

        self.update_ui(|ui| {
            ui.show_live_list();
            let list = ui.live_list();
            list.insert(0, stored);
            list.truncate(max_keep.min(MAX_IN_MEMORY_SHOTS));
        });
    }

    fn append_to_session_csv(&self, shots_dir: &Path, stored: &StoredShot) {
        let csv = shot_store::session_csv_path(shots_dir, &stored.session, stored.grouped);
        let mut backlog = self.csv_backlog.lock().unwrap_or_else(|e| e.into_inner());
        backlog.push(stored.shot.clone());
        match shot_store::append_session_csv(&csv, &backlog) {
            Ok(()) => backlog.clear(),
            Err(e) => self.logger.warn(format!(
                "ShotStore: cannot write {} ({e}); trying again with the next shot",
                csv.display()
            )),
        }
    }

    /// Re-apply retention after shot retention settings change and drop the
    /// shots from the lists that were removed.
    pub fn prune_shot_store(&self) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let video = self.read_ui(|ui| ui.settings.video.clone());
        if video.keep_all_shots {
            return;
        }
        let kept = shot_store::prune_shots(&self.shots_dir(), video.effective_shot_limit());
        self.update_ui(|ui| {
            ui.live_list().retain(|s| kept.contains(&s.id));
            Arc::make_mut(&mut ui.shot_store).retain(|s| kept.contains(&s.id));
        });
    }

    /// Read the stored sessions from disk for the UI.
    pub fn refresh_sessions(&self) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let sessions = Arc::new(shot_store::list_sessions(&self.shots_dir()));
        self.update_ui(|ui| ui.sessions = sessions);
    }

    /// Show the stored session `id` in the shot list, or the live list again.
    pub fn show_session(&self, id: Option<String>) {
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
            backlog.clear();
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

    /// Attach a freshly downloaded shot clip to the newest shot of this session
    /// (Angle 1 / Angle 2 slots), serialized via `shot_store_io` so concurrent
    /// dual-angle downloads never overwrite each other.
    pub fn attach_latest_shot_video(&self, clip_fps: u32, cache_clip: &Path) {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let mut shots = shot_store::load_shots(&shots_dir);
        let Some(stored) = shots.first_mut().filter(|s| s.session == *self.session_id) else {
            self.logger
                .warn("ShotStore: shot video arrived but no stored shot to attach it to (ignored)");
            return;
        };
        match shot_store::attach_shot_video(&shots_dir, stored, clip_fps, cache_clip) {
            Ok(Some(name)) => self
                .logger
                .info(format!("ShotStore: attached {name} to shot {}", stored.id)),
            Ok(None) => self.logger.info(format!(
                "ShotStore: shot {} already has both angles (clip ignored)",
                stored.id
            )),
            Err(e) => self.logger.error(format!("ShotStore: {e}")),
        }
        self.show_updated_shot(stored);
    }

    /// Attach a putt replay to its putt. Putts that were not recorded (no putter
    /// selected) must not leave their clip on another shot. Returns the stored
    /// file name, `None` if this session has no such putt.
    pub fn attach_putt_video(&self, clip: &PuttClip) -> Result<Option<String>, String> {
        let _io = self.shot_store_io.lock().unwrap_or_else(|e| e.into_inner());
        let shots_dir = self.shots_dir();
        let mut shots = shot_store::load_shots(&shots_dir);
        let mut session = shots.iter_mut().filter(|s| s.session == *self.session_id);
        let Some(stored) = session.find(|s| is_putt_of(s, clip)) else {
            return Ok(None);
        };
        let name = shot_store::attach_shot_video(&shots_dir, stored, clip.fps, &clip.path)?;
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

    pub fn set_relay_status(&self, status: RelayStatus) {
        self.lock_ui().relay_status = status;
        self.request_repaint();
    }

    pub fn set_update_url(&self, url: impl Into<String>) {
        self.lock_ui().update_url = Some(url.into());
        self.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static STATE_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn test_ctx(tag: &str) -> (SharedContext, PathBuf) {
        let seq = STATE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-state-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        (SharedContext::new_in_dir(dir.clone(), tx), dir)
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
        }
    }

    #[test]
    fn concurrent_attach_latest_shot_video_preserves_both_angles() {
        let (ctx, dir) = test_ctx("dual-angle");
        ctx.record_shot(sample_record(1));

        let c1 = dir.join("clip1.mp4");
        let c2 = dir.join("clip2.mp4");
        std::fs::write(&c1, b"video-one").unwrap();
        std::fs::write(&c2, b"video-two").unwrap();

        let ctx1 = ctx.clone();
        let ctx2 = ctx.clone();
        let t1 = std::thread::spawn(move || ctx1.attach_latest_shot_video(30, &c1));
        let t2 = std::thread::spawn(move || ctx2.attach_latest_shot_video(30, &c2));
        t1.join().unwrap();
        t2.join().unwrap();

        let snap = ctx.snapshot();
        assert_eq!(snap.shot_store.len(), 1);
        assert_eq!(snap.shot_store[0].video_count(), 2);
        assert!(snap.shot_store[0].angle1.is_some());
        assert!(snap.shot_store[0].angle2.is_some());

        let _ = std::fs::remove_dir_all(&dir);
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
        let (ctx, dir) = test_ctx("putt-replay");
        let mut second = sample_putt(2);
        second.ball_speed = 5.25;
        let clip = putt_clip(&dir, 8.4);
        assert_eq!(ctx.attach_putt_video(&clip), Ok(None), "not recorded");

        // The next putt and a full shot came before the clip was encoded.
        ctx.record_shot(sample_putt(1));
        ctx.record_shot(second);
        ctx.record_shot(sample_record(3));
        assert!(ctx.attach_putt_video(&clip).unwrap().is_some());
        let snap = ctx.snapshot();
        let videos: Vec<usize> = snap.shot_store.iter().map(|s| s.video_count()).collect();
        assert_eq!(videos, [0, 0, 1]);
        assert_eq!(snap.shot_store[2].clip_fps, 48);
        let stored = shot_store::shot_video_path(&ctx.shots_dir(), &snap.shot_store[2], 1);
        assert_eq!(std::fs::read(stored.unwrap()).unwrap(), b"putt-video");

        // A second clip does not become the other angle.
        assert_eq!(ctx.attach_putt_video(&clip), Ok(None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_shot_goes_to_the_session_folder_and_its_csv() {
        let (ctx, dir) = test_ctx("session");
        ctx.record_shot(sample_record(1));
        ctx.record_shot(sample_record(2));
        let folder = ctx.shots_dir().join(&*ctx.session_id);
        let csv = std::fs::read_to_string(folder.join("shots.csv")).unwrap();
        let numbers: Vec<&str> = csv.lines().filter_map(|l| l.split(',').next()).collect();
        assert_eq!(numbers, ["ShotNumber", "1", "2"]);
        assert_eq!(std::fs::read_dir(ctx.shots_dir()).unwrap().count(), 1);

        // A CSV that cannot be written catches up with the next shot.
        std::fs::remove_file(folder.join("shots.csv")).unwrap();
        std::fs::create_dir(folder.join("shots.csv")).unwrap();
        ctx.record_shot(sample_record(3));
        std::fs::remove_dir(folder.join("shots.csv")).unwrap();
        ctx.record_shot(sample_record(4));
        let csv = std::fs::read_to_string(folder.join("shots.csv")).unwrap();
        assert_eq!(csv.lines().count(), 3, "header, 3 and 4: {csv}");

        ctx.update_settings(|s| s.video.group_shots_by_session = false);
        ctx.record_shot(sample_record(5));
        let last = &ctx.snapshot().shot_store[0];
        assert!(ctx.shots_dir().join(&last.id).join("meta.json").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A context whose `shots/` folder has an earlier session with one shot.
    fn ctx_with_history(tag: &str) -> (SharedContext, PathBuf) {
        let (ctx, dir) = test_ctx(tag);
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let old = StoredShot::new("shot-001700000000-9".into(), at, sample_record(9))
            .in_session("session-20231114-221320", true);
        shot_store::save_shot(&ctx.shots_dir(), &old).unwrap();
        (ctx, dir)
    }

    fn listed(ctx: &SharedContext) -> Vec<i32> {
        ctx.read_ui(|ui| ui.shot_store.iter().map(|s| s.shot.shot_number).collect())
    }

    #[test]
    fn earlier_shots_are_listed_at_startup_only_if_wanted() {
        let (ctx, dir) = ctx_with_history("autoload");
        ctx.update_settings(|s| s.video.auto_load_shot_history = false);
        ctx.load_shot_store();
        assert!(listed(&ctx).is_empty());
        ctx.update_settings(|s| s.video.auto_load_shot_history = true);
        ctx.load_shot_store();
        assert_eq!(listed(&ctx), [9]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stored_session_is_shown_until_the_next_shot() {
        let (ctx, dir) = ctx_with_history("show-session");
        ctx.record_shot(sample_record(1));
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
        assert_eq!(listed(&ctx), [2, 1]);
        assert_eq!(ctx.snapshot().shown_session, None);
        ctx.show_session(Some("session-gone".into()));
        assert_eq!(listed(&ctx), [2, 1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_keeps_the_files_unless_told_otherwise() {
        let (ctx, dir) = ctx_with_history("clear");
        ctx.record_shot(sample_putt(1));
        ctx.clear_shots(false);
        assert!(listed(&ctx).is_empty() && ctx.snapshot().shots.is_empty());
        assert_eq!(shot_store::load_shots(&ctx.shots_dir()).len(), 2);

        // A late clip is stored, but does not fill the list again.
        let clip = putt_clip(&dir, 8.4);
        assert!(ctx.attach_putt_video(&clip).unwrap().is_some());
        assert!(listed(&ctx).is_empty());

        // Deleting while looking at an old session leaves the live one alone.
        ctx.record_shot(sample_record(2));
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
        ctx.attach_latest_shot_video(30, &clip.path);
        assert!(listed(&ctx).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_session_leaves_all_others_alone() {
        const OLD: &str = "session-20231114-221320";
        let (ctx, dir) = ctx_with_history("delete-session");
        ctx.load_shot_store();
        ctx.record_shot(sample_record(1));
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
        assert_eq!((stored(), listed(&ctx)), (vec![2, 5], vec![2]));
        let csv = ctx.shots_dir().join(&current).join("shots.csv");
        assert_eq!(std::fs::read_to_string(csv).unwrap().lines().count(), 2);

        ctx.delete_session(&day, 1);
        assert_eq!(stored(), [2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_session_that_cannot_be_deleted_stays_listed() {
        use std::os::unix::fs::PermissionsExt;
        let (ctx, dir) = ctx_with_history("delete-fails");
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_shares_arc_collections() {
        let (ctx, dir) = test_ctx("arc");
        ctx.record_shot(sample_record(1));
        let a = ctx.snapshot();
        let b = ctx.snapshot();
        assert!(Arc::ptr_eq(&a.shot_store, &b.shot_store));
        assert!(Arc::ptr_eq(&a.shots, &b.shots));
        assert!(Arc::ptr_eq(&a.settings, &b.settings));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
