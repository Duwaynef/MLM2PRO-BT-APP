//! Application settings schema (`Settings.json`) and atomic persistence.
//!
//! Schema invariants:
//! - Keys are PascalCase, including `KnownBluetoothIDs`.
//! - `Putting.NativePutting` uses `snake_case` keys via `NativePuttingConfig`;
//!   do not add `rename_all = "PascalCase"` there without serde aliases.
//! - Coded values (`WifiPassword`, `KmsCache.*` and `WebApiToken` under
//!   `Monitors.Mlm2Pro`) are stored on disk as `enc:<hex>` and auto-upgraded
//!   from plain on load.
//! - Settings of one launch monitor live under `Monitors.<Kind>`.
//!
//! The file holds exactly the settings this version uses. One in an older
//! layout is backed up and rewritten while loading (see
//! [`crate::settings_upgrade`]). Keys this version does not know are dropped,
//! and a value it cannot use gets its default without affecting the others.

use anyhow::{Context, Result};
use chrono::Local;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::launch_monitor::mlm2pro::settings::Mlm2ProSettings;
use crate::launch_monitor::mlm2xpro::settings::Mlm2xProSettings;
use crate::launch_monitor::sgo::settings::SgoSettings;
use crate::launch_monitor::LaunchMonitorKind;
use crate::logger::LogLevel;
use crate::transform;
use crate::settings_upgrade::{upgrade, version, VERSION_KEY, CURRENT_VERSION};
use crate::ui::replay_player::ReplayAngle;
use crate::ui::window_place::{SavedPlace, WindowGeometry};
use std::sync::{Arc, OnceLock};

const MIN_UI_SCALE_PERCENT: u32 = 70;
const MAX_UI_SCALE_PERCENT: u32 = 200;
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn deserialize_null_default<'de, D, T>(
    deserializer: D,
) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

fn default_true() -> bool {
    true
}

/// Color theme. Every theme has a dark and a light variant, selected by
/// [`ApplicationSettings::dark_theme`].
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub enum AppTheme {
    #[default]
    Default,
    Fairway,
    Sunset,
    Crimson,
    Nordic,
}

impl AppTheme {
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::Fairway,
        Self::Sunset,
        Self::Crimson,
        Self::Nordic,
    ];

    /// Name shown in the UI and stored in `Settings.json`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Fairway => "Fairway",
            Self::Sunset => "Sunset",
            Self::Crimson => "Crimson",
            Self::Nordic => "Nordic",
        }
    }
}

/// A null, unknown or malformed theme falls back to [`AppTheme::Default`]. A
/// plain derive would fail the whole file and reset every setting.
impl<'de> Deserialize<'de> for AppTheme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(raw
            .as_str()
            .and_then(|name| {
                Self::ALL
                    .into_iter()
                    .find(|t| t.name().eq_ignore_ascii_case(name.trim()))
            })
            .unwrap_or_default())
    }
}

/// Stores [`LogLevel`] by name. Like [`AppTheme`], a null, unknown or malformed
/// value falls back to the default instead of resetting every setting.
mod log_level_serde {
    use super::LogLevel;
    use serde::{Deserialize, Deserializer, Serializer};

    const ALL: [LogLevel; 5] = [
        LogLevel::Error,
        LogLevel::Warning,
        LogLevel::Info,
        LogLevel::Debug,
        LogLevel::Trace,
    ];

    fn name(level: LogLevel) -> &'static str {
        match level {
            LogLevel::Error => "Error",
            LogLevel::Warning => "Warning",
            LogLevel::Info => "Info",
            LogLevel::Debug => "Debug",
            LogLevel::Trace => "Trace",
        }
    }

    pub fn serialize<S: Serializer>(level: &LogLevel, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(name(*level))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<LogLevel, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(raw
            .as_str()
            .and_then(|raw| {
                ALL.into_iter()
                    .find(|level| name(*level).eq_ignore_ascii_case(raw.trim()))
            })
            .unwrap_or_default())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct ApplicationSettings {
    pub dark_theme: bool,
    #[serde(default)]
    pub theme: AppTheme,
    /// Low-vision palette: near-black / pure-white surfaces and strong borders.
    #[serde(default)]
    pub high_contrast: bool,
    pub debug_console: bool,
    #[serde(default = "default_true")]
    pub rotate_log_on_startup: bool,
    #[serde(default)]
    pub backup_log_on_rotate: bool,
    /// Most verbose severity written to the log.
    #[serde(default, with = "log_level_serde")]
    pub log_level: crate::logger::LogLevel,
    /// Overall UI zoom in percent (100 = native, clamped 70..=200).
    #[serde(default = "default_ui_scale")]
    pub ui_scale_percent: u32,
    /// Offer preview/test builds as updates, not only stable releases.
    #[serde(default)]
    pub check_preview_updates: bool,
    /// Where the user left the main window.
    pub main_window: WindowGeometry,
}

fn default_ui_scale() -> u32 {
    100
}

impl ApplicationSettings {
    /// UI scale percent clamped into the safe 70..=200 range.
    pub fn clamped_ui_scale_percent(&self) -> u32 {
        self.ui_scale_percent
            .clamp(MIN_UI_SCALE_PERCENT, MAX_UI_SCALE_PERCENT)
    }
}

impl Default for ApplicationSettings {
    fn default() -> Self {
        Self {
            dark_theme: true,
            theme: AppTheme::Default,
            high_contrast: false,
            debug_console: false,
            rotate_log_on_startup: true,
            backup_log_on_rotate: false,
            log_level: LogLevel::Info,
            ui_scale_percent: default_ui_scale(),
            check_preview_updates: false,
            main_window: WindowGeometry::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct OpenConnectSettings {
    /// Which simulator to talk to. [`Simulator::Auto`] looks for any known one
    /// on this computer.
    #[serde(default)]
    pub simulator: Simulator,
    /// Look for the simulator on this computer and connect to it without the
    /// user pressing Connect.
    #[serde(default = "default_true")]
    pub auto_connect: bool,
    /// Tournament Mode: while it is on, only values the launch monitor
    /// measured leave the app, for every simulator. A Pureplay recorded
    /// round forces it on whatever this says.
    #[serde(default = "default_true")]
    pub tournament_mode: bool,
    pub auto_start_gs_pro: bool,
    pub skip_gs_pro_launcher: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub gs_pro_ip: String,
    pub gs_pro_port: u16,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub gs_pro_exe: String,
    pub enable_api_relay: bool,
    pub api_relay_port: u16,
    #[serde(rename = "PretendSquareGolf")]
    pub pretend_sgo: bool,
    /// Send the ball data at once and the club data in a second packet, see
    /// [`Self::sends_split_packets`]. Applies to GSPro, Pureplay Connect,
    /// Custom/Generic and the built-in tester; the four simulators whose
    /// docs never mention the club-only second packet have their own
    /// switches in [`Self::split_packets_by_simulator`].
    pub split_packets: bool,
    /// The per-simulator split-packet switches, stored as one object:
    /// Infinite Tees, Muni Golf, MaxBogey and Pureplay (OpenConnect). All
    /// off by default — their docs do not mention a club-only second
    /// packet. New key, no version bump: a missing file entry takes its
    /// default, an unknown entry is dropped.
    pub split_packets_by_simulator: SplitPacketsBySimulator,
    /// Whether a shot waits for the club data before it goes to a simulator
    /// that does not get split packets. Off (default): the shot goes out at
    /// once with the ball data and the club speed the shot event carries;
    /// club path and attack angle that arrive later update the app's record
    /// only. On: the shot waits up to `CLUB_MERGE_WAIT` for them. New key,
    /// no version bump: older files get the default.
    pub wait_for_club_data: bool,
    /// Where the simulator chooser window is, while the user places it. The
    /// window owns it, like the replay windows'.
    pub simulator_window: WindowGeometry,
}

/// The simulators whose split-packet behaviour is not confirmed by their
/// docs, each with its own switch. Stored as one object
/// (`OpenConnect/SplitPacketsBySimulator`); missing entries take their
/// default (all off), unknown entries are dropped. Never released, so a
/// file carrying the earlier separate keys needs no upgrade step: the
/// unknown keys drop and the defaults apply, exactly as before.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct SplitPacketsBySimulator {
    pub infinite_tees: bool,
    pub muni_golf: bool,
    pub max_bogey: bool,
    pub pureplay_open_connect: bool,
}

/// The simulator the app connects to. Stored by name; a null, unknown or
/// malformed value falls back to [`Simulator::Auto`] like the other enums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "PascalCase")]
pub enum Simulator {
    /// Look for any known simulator on this computer.
    #[default]
    Auto,
    GsPro,
    InfiniteTees,
    MuniGolf,
    MaxBogey,
    PureplayConnect,
    PureplayOpenConnect,
    Custom,
}

impl Simulator {
    pub const ALL: [Self; 8] = [
        Self::Auto,
        Self::GsPro,
        Self::InfiniteTees,
        Self::MuniGolf,
        Self::MaxBogey,
        Self::PureplayConnect,
        Self::PureplayOpenConnect,
        Self::Custom,
    ];

    /// The name stored in `Settings.json` (the variant names).
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::GsPro => "GsPro",
            Self::InfiniteTees => "InfiniteTees",
            Self::MuniGolf => "MuniGolf",
            Self::MaxBogey => "MaxBogey",
            Self::PureplayConnect => "PureplayConnect",
            Self::PureplayOpenConnect => "PureplayOpenConnect",
            Self::Custom => "Custom",
        }
    }

    /// Text shown in the UI. Plain text only: no logo, and no suggestion of a
    /// partnership, approval, certification or endorsement.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::GsPro => "GSPro",
            Self::InfiniteTees => "Infinite Tees",
            Self::MuniGolf => "Muni Golf",
            Self::MaxBogey => "MaxBogey",
            Self::PureplayConnect => "Pureplay",
            Self::PureplayOpenConnect => "Pureplay (OpenConnect)",
            Self::Custom => "Custom",
        }
    }

    /// The port this choice listens on by default; `None` for [`Self::Auto`]
    /// (it looks at every known port) and [`Self::Custom`] (the user's port).
    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Auto | Self::Custom => None,
            Self::GsPro | Self::PureplayOpenConnect => Some(GSPRO_PORT),
            Self::InfiniteTees => Some(INFINITE_TEES_PORT),
            Self::MuniGolf => Some(MUNI_GOLF_PORT),
            Self::MaxBogey => Some(MAXBOGEY_PORT),
            Self::PureplayConnect => Some(PUREPLAY_CONNECT_PORT),
        }
    }

    /// Whether a found listener of `found` belongs to this choice: Auto and
    /// Custom take whatever answers; the OpenConnect choices (GSPro,
    /// MaxBogey, Pureplay OpenConnect) take their own simulator and the
    /// generic unnamed listener on their port, and reject a listener clearly
    /// named as another simulator; the rest take only their own. The search
    /// only looks at the user's port for those choices
    /// (`discovery::scan_ports_settings`), so the listener's port is the
    /// user's port by construction — the user's port wins, never the port
    /// the simulator ships with.
    pub fn matches_found(self, found: crate::open_connect::FoundSimulator) -> bool {
        use crate::open_connect::FoundSimulator as F;
        match self {
            Self::Auto | Self::Custom => true,
            // The OpenConnect choices take their own simulator and the
            // generic listener on their port; a listener clearly named as
            // another simulator is not theirs.
            Self::GsPro => matches!(found, F::GsPro | F::Generic),
            Self::InfiniteTees => found == F::InfiniteTees,
            Self::MuniGolf => found == F::MuniGolf,
            Self::MaxBogey => matches!(found, F::MaxBogey | F::Generic),
            Self::PureplayConnect => found == F::PureplayConnect,
            Self::PureplayOpenConnect => matches!(found, F::PureplayOpenConnect | F::Generic),
        }
    }
}

impl<'de> Deserialize<'de> for Simulator {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(raw
            .as_str()
            .and_then(|name| {
                Self::ALL
                    .into_iter()
                    .find(|s| s.name().eq_ignore_ascii_case(name.trim()))
            })
            .unwrap_or_default())
    }
}

impl OpenConnectSettings {
    /// Which of the choices can use split packets: every one of them — a
    /// simulator that ignores the second packet simply loses the club data
    /// (the setting's hover says so). `Auto` and `Custom` may find any of
    /// them. Packets in the SGO format always claim to contain both, so they
    /// cannot be split.
    pub fn supports_split_packets(&self) -> bool {
        !self.pretend_sgo
    }

    /// Whether the shots for the simulator found as `connected` go in two
    /// packets: the ball data at once, the club data when it arrives. GSPro,
    /// Pureplay Connect, Custom/Generic and the tester follow
    /// [`Self::split_packets`]; Infinite Tees, Muni Golf, MaxBogey and
    /// Pureplay (OpenConnect) have their own switches in
    /// [`Self::split_packets_by_simulator`], because their docs never
    /// mention the club-only second packet. Nothing connected yet gets one
    /// packet per shot.
    pub fn sends_split_packets(
        &self,
        connected: Option<crate::open_connect::FoundSimulator>,
    ) -> bool {
        if self.pretend_sgo {
            return false;
        }
        let by_sim = &self.split_packets_by_simulator;
        match connected {
            None => false,
            Some(crate::open_connect::FoundSimulator::InfiniteTees) => by_sim.infinite_tees,
            Some(crate::open_connect::FoundSimulator::MuniGolf) => by_sim.muni_golf,
            Some(crate::open_connect::FoundSimulator::MaxBogey) => by_sim.max_bogey,
            Some(crate::open_connect::FoundSimulator::PureplayOpenConnect) => {
                by_sim.pureplay_open_connect
            }
            Some(_) => self.split_packets,
        }
    }
}

impl Default for OpenConnectSettings {
    fn default() -> Self {
        Self {
            simulator: Simulator::default(),
            auto_connect: true,
            tournament_mode: true,
            auto_start_gs_pro: false,
            skip_gs_pro_launcher: false,
            gs_pro_ip: "127.0.0.1".to_string(),
            gs_pro_port: GSPRO_PORT,
            gs_pro_exe: default_gspro_exe(),
            enable_api_relay: false,
            api_relay_port: 951,
            pretend_sgo: false,
            split_packets: true,
            split_packets_by_simulator: SplitPacketsBySimulator::default(),
            wait_for_club_data: false,
            simulator_window: WindowGeometry::default(),
        }
    }
}

/// Also used by Pureplay.
pub(crate) const GSPRO_PORT: u16 = 921;
/// MaxBogey Sim's usual port. Its guide says other monitors connect through
/// GSPro Connect, so 921 is inferred from that and not confirmed with the
/// product; the port box changes it like for every other choice.
pub(crate) const MAXBOGEY_PORT: u16 = 921;
pub(crate) const INFINITE_TEES_PORT: u16 = 999;
pub(crate) const MUNI_GOLF_PORT: u16 = 9210;
/// The Pureplay Connect protocol listens here.
pub const PUREPLAY_CONNECT_PORT: u16 = 9760;
/// Where simulators listen unless the user changed it there.
pub const SIMULATOR_PORTS: [u16; 4] = [
    GSPRO_PORT,
    INFINITE_TEES_PORT,
    MUNI_GOLF_PORT,
    PUREPLAY_CONNECT_PORT,
];

fn default_gspro_exe() -> String {
    r"C:\GSProV1\Core\GSP\GSPro.exe".to_string()
}

/// Launch monitor settings that apply to every product.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct LaunchMonitorSettings {
    pub auto_start_launch_monitor: bool,
    pub reconnect_interval: u64,
    pub auto_disarm: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub custom_export_path: String,
}

impl Default for LaunchMonitorSettings {
    fn default() -> Self {
        Self {
            auto_start_launch_monitor: true,
            reconnect_interval: 10,
            auto_disarm: false,
            custom_export_path: "Export".to_string(),
        }
    }
}

/// The Rapsodo unit behind the one "Rapsodo" menu entry. `Auto` finds the
/// model by the advertised name and, when the name tells nothing, by the
/// unit's own characteristics read before anything model-specific is sent;
/// a concrete model is what the user picks. The drivers and their settings
/// sections stay as they are: this is a grouping plus a stored choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum RapsodoModel {
    #[default]
    Auto,
    Mlm2Pro,
    Mlm2xPro,
}

impl RapsodoModel {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Mlm2Pro, Self::Mlm2xPro];

    /// Text shown in the UI. Plain text only.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Mlm2Pro => "MLM2PRO",
            Self::Mlm2xPro => "MLM2XPRO (experimental)",
        }
    }

    /// The driver kind a concrete model names; `Auto` names none until it
    /// detects one.
    pub fn kind(self) -> Option<LaunchMonitorKind> {
        match self {
            Self::Auto => None,
            Self::Mlm2Pro => Some(LaunchMonitorKind::Mlm2Pro),
            Self::Mlm2xPro => Some(LaunchMonitorKind::Mlm2xPro),
        }
    }
}

/// Which launch monitor is in use, and the settings of each one.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct MonitorsSettings {
    pub active_monitor: LaunchMonitorKind,
    /// The Rapsodo unit the one "Rapsodo" menu entry stands for.
    pub rapsodo_model: RapsodoModel,
    /// What Auto detected last, written by the driver side and never by the
    /// settings page: undo ignores it like the link caches.
    pub rapsodo_detected: Option<RapsodoModel>,
    #[serde(rename = "Mlm2Pro")]
    pub mlm2pro: Mlm2ProSettings,
    #[serde(rename = "SquareGolf")]
    pub sgo: SgoSettings,
    #[serde(rename = "Mlm2xPro")]
    pub mlm2xpro: Mlm2xProSettings,
}

impl MonitorsSettings {
    /// Take over what the user can edit on the Settings page. Each monitor
    /// decides what belongs to its driver instead.
    pub fn merge_draft(&mut self, draft: &Self) {
        self.active_monitor = draft.active_monitor;
        self.rapsodo_model = draft.rapsodo_model;
        self.mlm2pro.merge_draft(&draft.mlm2pro);
        self.sgo.merge_draft(&draft.sgo);
        self.mlm2xpro.merge_draft(&draft.mlm2xpro);
    }

    /// Defaults, except for link data and known devices.
    fn restored_defaults(&self) -> Self {
        Self {
            mlm2pro: self.mlm2pro.restored_defaults(),
            mlm2xpro: self.mlm2xpro.restored_defaults(),
            // The detection is link data like the caches: it stays.
            rapsodo_detected: self.rapsodo_detected,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct PuttingSettings {
    pub putting_enabled: bool,
    pub auto_start_putting: bool,
    pub hide_console_window: bool,
    pub putting_port: u16,
    pub launch_ball_tracker: bool,
    pub only_launch_when_putting: bool,
    pub auto_hide_putting_when_auto_launch_disabled: bool,
    pub keep_putting_cam_on_top: bool,
    pub webcam_index: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub ball_color: String,
    pub cam_preview_width: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub exe_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub additional_exe_args: String,
    pub hide_exe_logs: bool,
    /// Use the clean-room native Rust putting tracker (separate egui window)
    /// instead of the external `ball_tracking.exe` HTTP receiver.
    #[serde(default = "default_true")]
    pub use_native_putting: bool,
    #[serde(default)]
    pub native_putting: crate::putting_tracker::NativePuttingConfig,
}

impl Default for PuttingSettings {
    fn default() -> Self {
        Self {
            putting_enabled: false,
            auto_start_putting: true,
            hide_console_window: true,
            putting_port: 8888,
            launch_ball_tracker: true,
            only_launch_when_putting: true,
            auto_hide_putting_when_auto_launch_disabled: true,
            keep_putting_cam_on_top: true,
            webcam_index: 0,
            ball_color: "white".to_string(),
            cam_preview_width: 450,
            exe_path: "./ball_tracking/ball_tracking.exe".to_string(),
            additional_exe_args: String::new(),
            hide_exe_logs: true,
            use_native_putting: true,
            native_putting: Default::default(),
        }
    }
}

/// Alignment / live-video / shot-replay preferences (see
/// `crate::launch_monitor::mlm2pro::alignment`,
/// `crate::launch_monitor::mlm2pro::file_transfer`,
/// `crate::launch_monitor::mlm2pro::ui` and `crate::ui::replay_player`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct VideoSettings {
    /// Hold a Native Wi-Fi (FW 4.x) session disarmed and open the Alignment
    /// window until the user starts it. The device is never armed
    /// automatically at session-ready either way: only an explicit ARM from
    /// the user or an OpenConnect `201` from the simulator arms it.
    pub alignment_gate_enabled: bool,
    /// Fetch each shot's video over `ZMQFileTransfer` as soon as `9012`
    /// `MLMFileReady` arrives.
    pub auto_download_shot_videos: bool,
    /// Decode the live camera pictures smaller and less often, for slow
    /// computers. Shot replays are not affected.
    pub reduce_live_video: bool,
    /// List the shots of earlier sessions when the app starts. Off by
    /// default: a fresh session starts with an empty list; the saved shots
    /// stay on disk and in the sessions browser either way.
    pub auto_load_shot_history: bool,
    /// Store new shots in one folder per session instead of one per shot.
    pub group_shots_by_session: bool,
    /// Open the Shot Replay window automatically when a new shot video has
    /// been downloaded and attached to its shot.
    pub auto_open_shot_replay: bool,
    /// Re-arm the device when the `9053 HittingAreaData` tilt stream goes
    /// stale while the alignment pane is open. FW 4.1.19 normally keeps it
    /// running while disarmed, so this only covers a stalled stream.
    pub auto_resume_tilt_stream: bool,
    /// Draw the alignment overlay (hitting-zone box, ball-placement box,
    /// centre line) over the video tiles. Toggled from the Video window's
    /// "Alignment overlay" checkbox; default on.
    pub alignment_overlay_enabled: bool,
    /// The videos the Shot Replay window shows: the user's last choice there.
    pub replay_view: ReplayAngle,
    /// Where the user left the Shot Replay window.
    pub replay_window: WindowGeometry,
    /// Open the Last Shot window (big values, drawings and looping videos)
    /// when the app starts.
    pub last_shot_open_at_start: bool,
    /// Show the shot's videos in the Last Shot window.
    pub last_shot_show_videos: bool,
    /// Which video(s) the Last Shot window shows.
    pub last_shot_video: ReplayAngle,
    /// How many times the Last Shot window plays the shot's videos: 1 to 10,
    /// or 0 for endless. The first play is one of them.
    pub last_shot_loops: u8,
    /// Where the user left the Last Shot window.
    pub last_shot_window: WindowGeometry,
    /// Show the popup after a shot instead of the Shot Replay window.
    pub replay_as_popup: bool,
    /// Start the videos of a new shot together, instead of showing the first one
    /// as soon as it is there.
    pub replay_wait_for_both: bool,
    /// The videos the popup shows, and how.
    pub popup_view: ReplayAngle,
    pub popup_layout: ReplayLayout,
    /// How long the popup stays after the video has ended.
    pub popup_linger_secs: u32,
    pub popup_window: SavedPlace,
}

/// How two videos share a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReplayLayout {
    #[default]
    SideBySide,
    Stacked,
}

impl ReplayLayout {
    pub const ALL: [Self; 2] = [Self::SideBySide, Self::Stacked];

    pub fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Side by Side",
            Self::Stacked => "Top and Bottom",
        }
    }
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            alignment_gate_enabled: true,
            auto_download_shot_videos: true,
            reduce_live_video: false,
            auto_load_shot_history: false,
            group_shots_by_session: true,
            auto_open_shot_replay: true,
            auto_resume_tilt_stream: true,
            alignment_overlay_enabled: true,
            replay_view: ReplayAngle::default(),
            replay_window: WindowGeometry::default(),
            last_shot_open_at_start: false,
            last_shot_show_videos: true,
            last_shot_video: ReplayAngle::default(),
            last_shot_loops: 0,
            last_shot_window: WindowGeometry::default(),
            replay_as_popup: false,
            replay_wait_for_both: false,
            popup_view: ReplayAngle::default(),
            popup_layout: ReplayLayout::default(),
            popup_linger_secs: 3,
            popup_window: SavedPlace::default(),
        }
    }
}

/// The opt-in local web page for a tablet near the hitting area.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct WebSettings {
    /// Off: no listener, no web task and no per-frame work.
    pub enabled: bool,
    /// Port of the plain-HTTP home-network page.
    pub port: u16,
}

impl Default for WebSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 8099,
        }
    }
}

/// Read with [`parse`], which copes with older layouts and bad values.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct AppSettings {
    pub application_settings: ApplicationSettings,
    pub open_connect: OpenConnectSettings,
    pub launch_monitor: LaunchMonitorSettings,
    pub putting: PuttingSettings,
    pub video: VideoSettings,
    pub web: WebSettings,
    pub monitors: MonitorsSettings,
}

impl AppSettings {
    /// Take over the settings of a simulator choice: its kind and its usual
    /// port. The GSPro choice also brings back its program path. The menu on
    /// the Simulator page is the only place that applies it.
    pub fn apply_simulator(&mut self, kind: Simulator) {
        self.open_connect.simulator = kind;
        if let Some(port) = kind.default_port() {
            self.open_connect.gs_pro_port = port;
        }
        if kind == Simulator::GsPro {
            self.open_connect.gs_pro_exe = default_gspro_exe();
        }
    }

    /// Defaults, except for link data and known devices.
    pub fn restored_defaults(&self) -> Self {
        Self {
            monitors: self.monitors.restored_defaults(),
            ..Self::default()
        }
    }
}

/// The document as stored in the file.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct SettingsFile<'a> {
    settings_version: u64,
    #[serde(flatten)]
    settings: &'a AppSettings,
}

/// A settings document that was read.
struct Parsed {
    settings: AppSettings,
    /// Version of the layout it had.
    version: u64,
    /// Settings whose value could not be used.
    ignored: Vec<String>,
}

impl Parsed {
    fn ignored_note(&self) -> Option<String> {
        (!self.ignored.is_empty()).then(|| {
            format!(
                "These settings had unusable values and were reset: {}.",
                self.ignored.join(", ")
            )
        })
    }
}

/// Read a settings document of any version.
fn parse(mut document: Map<String, Value>) -> Parsed {
    let version = version(&document);
    // Before the upgrade, which can create a Monitors section: a file whose
    // Monitors is explicitly null says nothing about a unit, while a file
    // without the key at all is an older layout and keeps its unit.
    let monitors_null = matches!(document.get("Monitors"), Some(Value::Null));
    upgrade(&mut document);
    let mut ignored = Vec::new();
    let mut monitors = match document.remove("Monitors") {
        Some(Value::Object(monitors)) => monitors,
        None | Some(Value::Null) => Map::new(),
        Some(_) => {
            ignored.push("Monitors".to_string());
            Map::new()
        }
    };
    let active_monitor = match monitors.remove("ActiveMonitor") {
        None | Some(Value::Null) => LaunchMonitorKind::default(),
        Some(name) => serde_json::from_value(name).unwrap_or_else(|_| {
            ignored.push("Monitors.ActiveMonitor".to_string());
            LaunchMonitorKind::default()
        }),
    };
    // The Rapsodo model: a file without the key keeps the unit its active
    // monitor names, never a guess; a brand new file takes Auto.
    let unit_model = |kind: LaunchMonitorKind| match kind {
        LaunchMonitorKind::Mlm2Pro => RapsodoModel::Mlm2Pro,
        LaunchMonitorKind::Mlm2xPro => RapsodoModel::Mlm2xPro,
        _ => RapsodoModel::default(),
    };
    let rapsodo_model = match monitors.remove("RapsodoModel") {
        None if monitors_null => RapsodoModel::default(),
        None => unit_model(active_monitor),
        Some(Value::Null) => RapsodoModel::default(),
        Some(name) => serde_json::from_value(name).unwrap_or_else(|_| {
            ignored.push("Monitors.RapsodoModel".to_string());
            RapsodoModel::default()
        }),
    };
    let rapsodo_detected = match monitors.remove("RapsodoDetected") {
        None | Some(Value::Null) => None,
        Some(name) => serde_json::from_value(name).unwrap_or_else(|_| {
            ignored.push("Monitors.RapsodoDetected".to_string());
            None
        }),
    };
    let settings = AppSettings {
        application_settings: section(&mut document, "", "ApplicationSettings", &mut ignored),
        open_connect: section(&mut document, "", "OpenConnect", &mut ignored),
        launch_monitor: section(&mut document, "", "LaunchMonitor", &mut ignored),
        putting: section(&mut document, "", "Putting", &mut ignored),
        video: section(&mut document, "", "Video", &mut ignored),
        web: section(&mut document, "", "Web", &mut ignored),
        monitors: MonitorsSettings {
            active_monitor,
            rapsodo_model,
            rapsodo_detected,
            mlm2pro: section(&mut monitors, "Monitors.", "Mlm2Pro", &mut ignored),
            sgo: section(&mut monitors, "Monitors.", "SquareGolf", &mut ignored),
            mlm2xpro: section(&mut monitors, "Monitors.", "Mlm2xPro", &mut ignored),
        },
    };
    Parsed {
        settings,
        version,
        ignored,
    }
}

/// Take the section `key` out of `parent`. What is missing or null gets its
/// default; so does a value of the wrong type or out of range, which is also
/// listed in `ignored`.
fn section<T: Default + DeserializeOwned>(
    parent: &mut Map<String, Value>,
    path: &str,
    key: &str,
    ignored: &mut Vec<String>,
) -> T {
    let mut values = match parent.remove(key) {
        Some(Value::Object(values)) => values,
        None | Some(Value::Null) => return T::default(),
        Some(_) => {
            ignored.push(format!("{path}{key}"));
            return T::default();
        }
    };
    values.retain(|_, value| !value.is_null());
    if let Ok(section) = serde_json::from_value(Value::Object(values.clone())) {
        return section;
    }
    values.retain(|name, value| {
        let alone = Map::from_iter([(name.clone(), value.clone())]);
        let usable = serde_json::from_value::<T>(Value::Object(alone)).is_ok();
        if !usable {
            ignored.push(format!("{path}{key}.{name}"));
        }
        usable
    });
    serde_json::from_value(Value::Object(values)).unwrap_or_default()
}

/// The settings as the document that holds them: the PascalCase sections,
/// without the version key.
pub fn settings_document(settings: &AppSettings) -> Value {
    serde_json::to_value(settings).expect("settings serialize")
}

/// The value at a JSON pointer such as `"/Video/ReplayAsPopup"` or
/// `"/Monitors/Mlm2Pro/BallType"`.
pub fn read_path<'a>(json: &'a Value, pointer: &str) -> Option<&'a Value> {
    json.pointer(pointer)
}

/// A copy of `settings` with the value at `pointer` replaced, read back the
/// same way a file is: through [`parse`], so a value the schema cannot use
/// gets its default instead of breaking the rest. `None` when the path does
/// not exist or the value did not come back unchanged.
pub fn write_path(settings: &AppSettings, pointer: &str, value: &Value) -> Option<AppSettings> {
    let mut document = settings_document(settings);
    // The version of the layout this document is in, so [`upgrade`] is a
    // no-op: an unversioned document counts as version 0 and would reset
    // values like the alignment gate.
    document
        .as_object_mut()
        .expect("settings are an object")
        .insert(VERSION_KEY.to_string(), CURRENT_VERSION.into());
    let target = document.pointer_mut(pointer)?;
    *target = value.clone();
    let parsed = parse(document.as_object()?.clone());
    if !parsed.ignored.is_empty() {
        return None;
    }
    // A theme, model and the like fall back silently; make sure it took.
    if settings_document(&parsed.settings).pointer(pointer)? != value {
        return None;
    }
    Some(parsed.settings)
}

/// The JSON of the live and the default settings, each serialized once per
/// settings Arc, so a page of rows never serializes on every frame.
#[derive(Default)]
pub struct SettingsJsonCache {
    arc: Option<Arc<AppSettings>>,
    live: Option<Value>,
}

static DEFAULT_JSON: OnceLock<Value> = OnceLock::new();

impl SettingsJsonCache {
    /// The live settings' JSON, recomputed only when the Arc is a new one.
    pub fn live(&mut self, settings: &Arc<AppSettings>) -> &Value {
        let stale = self
            .arc
            .as_ref()
            .is_none_or(|seen| !Arc::ptr_eq(seen, settings));
        if stale {
            self.live = Some(settings_document(settings));
            self.arc = Some(Arc::clone(settings));
        }
        self.live.as_ref().expect("just computed")
    }

    /// The default settings' JSON, computed once.
    pub fn defaults() -> &'static Value {
        DEFAULT_JSON.get_or_init(|| settings_document(&AppSettings::default()))
    }
}

/// Paths the Undo bar never covers: the window places, the link data and
/// everything the drivers or windows write, and the switches that disconnect
/// the unit on purpose.
const UNDO_IGNORED: [&str; 21] = [
    "/ApplicationSettings/MainWindow",
    "/Video/ReplayWindow",
    "/Video/LastShotWindow",
    "/Monitors/SquareGolf/BallWindow",
    "/Monitors/SquareGolf/AlignmentWindow",
    "/Monitors/SquareGolf/TargetAngle",
    "/Monitors/Mlm2Pro/KmsCache",
    "/Monitors/Mlm2Pro/WebApiUrl",
    "/Monitors/Mlm2Pro/WebApiToken",
    "/Monitors/Mlm2Pro/WebApiUserId",
    "/Monitors/Mlm2Pro/WebApiExpireDate",
    "/Monitors/Mlm2Pro/WebApiDeviceId",
    "/Monitors/Mlm2Pro/BluetoothDeviceName",
    "/Monitors/Mlm2Pro/KnownBluetoothIDs",
    "/Putting/NativePutting",
    "/Monitors/ActiveMonitor",
    "/Monitors/Mlm2Pro/ConnectionMode",
    // A switch: undoing it would disconnect the unit without asking.
    "/Monitors/Mlm2Pro/WifiMode",
    // The XPRO's mode is the same kind of switch, and its link cache is
    // written by the driver like the MLM2PRO's.
    "/Monitors/Mlm2xPro/ConnectionMode",
    "/Monitors/Mlm2xPro/KmsCache",
    // Auto's detection is driver data, not a user edit.
    "/Monitors/RapsodoDetected",
];

/// Whether the Undo bar ignores this path, itself or one of its children.
fn undo_ignored(path: &str) -> bool {
    UNDO_IGNORED
        .iter()
        .any(|ignored| path == *ignored || path.starts_with(&format!("{ignored}/")))
}

/// What `after` changed against `before`, as `(pointer, value before)` pairs
/// for the Undo bar. An array counts as one value; ignored paths never appear.
pub fn undo_diff(before: &Value, after: &Value) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    diff_into(String::new(), before, after, &mut out);
    out
}

fn diff_into(path: String, before: &Value, after: &Value, out: &mut Vec<(String, Value)>) {
    if undo_ignored(&path) {
        return;
    }
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, av) in a {
                let child = if path.is_empty() {
                    format!("/{key}")
                } else {
                    format!("{path}/{key}")
                };
                match b.get(key) {
                    Some(bv) => diff_into(child, av, bv, out),
                    None => out.push((child, av.clone())),
                }
            }
        }
        (a, b) if a != b => out.push((path, before.clone())),
        _ => {}
    }
}

/// The name the Settings page gives a setting, for the Undo bar.
pub fn setting_label(pointer: &str) -> String {
    let name = match pointer {
        "/ApplicationSettings/Theme" => "Color Theme",
        "/ApplicationSettings/DarkTheme" => "Dark Mode",
        "/ApplicationSettings/HighContrast" => "High Contrast",
        "/ApplicationSettings/UiScalePercent" => "App Zoom",
        "/ApplicationSettings/LogLevel" => "Log Level",
        "/ApplicationSettings/RotateLogOnStartup" => "Clear Log File on Startup",
        "/ApplicationSettings/BackupLogOnRotate" => "Keep Backup of Previous Log File",
        "/OpenConnect/Simulator" => "Simulator",
        "/OpenConnect/AutoConnect" => "Connect to Simulator Automatically",
        "/OpenConnect/TournamentMode" => "Tournament Mode",
        "/OpenConnect/AutoStartGsPro" => "Launch Simulator Automatically",
        "/OpenConnect/SkipGsProLauncher" => "Skip Simulator Launcher",
        "/OpenConnect/GsProIp" => "Simulator IP Address",
        "/OpenConnect/GsProPort" => "Simulator Port",
        "/OpenConnect/GsProExe" => "Simulator Program Path",
        "/OpenConnect/EnableApiRelay" => "Enable Connector Relay",
        "/OpenConnect/ApiRelayPort" => "Connector Relay Port",
        "/OpenConnect/SplitPackets" => "OpenConnect Split Packets",
        "/OpenConnect/SplitPacketsBySimulator/InfiniteTees" => {
            "Split Packets for Infinite Tees"
        }
        "/OpenConnect/SplitPacketsBySimulator/MuniGolf" => "Split Packets for Muni Golf",
        "/OpenConnect/SplitPacketsBySimulator/MaxBogey" => "Split Packets for MaxBogey",
        "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect" => {
            "Split Packets for Pureplay (OpenConnect)"
        }
        "/OpenConnect/WaitForClubData" => "Wait for Club Path",
        "/LaunchMonitor/AutoStartLaunchMonitor" => "Auto-Connect Launch Monitor",
        "/LaunchMonitor/AutoDisarm" => "Auto-Disarm Between Shots",
        "/LaunchMonitor/ReconnectInterval" => "Reconnect Wait Time",
        "/LaunchMonitor/CustomExportPath" => "Shot Export Folder",
        "/Monitors/Mlm2Pro/AutoWake" => "Wake Launch Monitor Automatically",
        "/Monitors/Mlm2Pro/BallType" => "Ball",
        "/Monitors/Mlm2Pro/AutoProvisionWifi" => "Automatically Send Wi-Fi Settings",
        "/Monitors/Mlm2Pro/WifiSsid" => "Wi-Fi Network Name",
        "/Monitors/Mlm2Pro/WifiPassword" => "Wi-Fi Password",
        "/Monitors/SquareGolf/SpinSource" => "Spin",
        "/Monitors/SquareGolf/SendClubSelection" => "Send Selected Club to Launch Monitor",
        "/Monitors/SquareGolf/DiscardShotsWithoutSpin" => "Ignore Full Shots Without Spin",
        "/Monitors/SquareGolf/ShowBallPosition" => "Show Ball Position While Placing the Ball",
        "/Monitors/Mlm2xPro/BallType" => "Ball",
        "/Monitors/Mlm2xPro/SendClubSelection" => "Send Selected Club to Launch Monitor",
        "/Monitors/Mlm2xPro/DeviceNameFilter" => "Extra Device Name",
        "/Monitors/Mlm2xPro/Barometer" => "Air Pressure",
        "/Monitors/Mlm2xPro/Temperature" => "Temperature",
        "/Monitors/Mlm2xPro/SleepSeconds" => "Sleep After",
        "/Monitors/Mlm2xPro/TurnOffSeconds" => "Switch Off After",
        "/Monitors/Mlm2xPro/ConnectionMode" => "Connection Mode",
        "/Monitors/Mlm2xPro/WifiSsid" => "Wi-Fi Network Name",
        "/Monitors/Mlm2xPro/WifiPassword" => "Wi-Fi Password",
        "/Putting/PuttingEnabled" => "Enable Putting",
        "/Putting/UseNativePutting" => "Use Built-in Putting",
        "/Putting/OnlyLaunchWhenPutting" => "Open and Close Putting Window With the Putter",
        "/Putting/HideConsoleWindow" => "Hide External App Console Window",
        "/Putting/AutoHidePuttingWhenAutoLaunchDisabled" => "Auto-Hide Camera Window",
        "/Putting/KeepPuttingCamOnTop" => "Keep Camera Window on Top",
        "/Putting/HideExeLogs" => "Hide External App Logs",
        "/Putting/BallColor" => "Ball Color",
        "/Putting/ExePath" => "External Putting App Path",
        "/Putting/AdditionalExeArgs" => "Extra Startup Options (External App)",
        "/Video/AlignmentGateEnabled" => "Require Alignment Before Session",
        "/Video/AutoResumeTiltStream" => "Keep Alignment Level Sensor Active",
        "/Video/AutoDownloadShotVideos" => "Automatically Download Shot Videos",
        "/Video/AutoOpenShotReplay" => "Open Shot Replay After Each Shot",
        "/Video/AutoLoadShotHistory" => "Load Previous Shots on Startup",
        "/Video/GroupShotsBySession" => "Save Each Session in Its Own Folder",
        "/Video/ReduceLiveVideo" => "Reduce Live Video Quality",
        "/Video/ReplayAsPopup" => "Show New Shots In",
        "/Video/ReplayWaitForBoth" => "Wait for Both Videos",
        "/Video/ReplayView" => "Shot Replay Videos",
        "/Video/PopupView" => "Video Popup Videos",
        "/Video/PopupLayout" => "Popup Arrangement",
        "/Video/PopupLingerSecs" => "Popup Closes After",
        "/Web/Enabled" => "Enable Phone & Tablet Page",
        "/Web/Port" => "Phone & Tablet Page Port",
        _ => {
            // Fall back to the last key, spaced out: "BallWindow" -> "Ball Window".
            let key = pointer.rsplit('/').next().unwrap_or(pointer);
            let mut out = String::new();
            for (i, c) in key.char_indices() {
                if i > 0 && c.is_uppercase() {
                    out.push(' ');
                }
                out.extend(c.to_uppercase());
            }
            return out;
        }
    };
    name.to_string()
}

pub const CODED_PREFIX: &str = "enc:";

/// Keys whose values are scrambled on disk, wherever they are.
const CODED_KEYS: [&str; 6] = [
    "WifiPassword",
    "WebApiToken",
    "CommKey",
    "DhData",
    "SessionKey",
    "SessionSecret",
];

/// Scrambles a single setting value for storage on disk.
///
/// Empty values stay empty; already-scrambled values pass through untouched.
/// Returns `Err` rather than silently falling back to plain on failure.
pub fn scramble_setting_value(plain: &str) -> Result<String> {
    if plain.is_empty() || plain.starts_with(CODED_PREFIX) {
        return Ok(plain.to_string());
    }
    let coded = transform::scramble(plain.as_bytes(), &transform::APP_SEED)
        .context("failed to scramble setting value")?;
    Ok(format!("{CODED_PREFIX}{}", hex::encode(coded)))
}

/// Unscrambles a single setting value read from disk.
///
/// The returned bool is `true` when the value on disk was still plain, meaning the
/// caller should re-save the settings so the value gets coded.
pub fn unscramble_setting_value(raw: &str) -> (String, bool) {
    if raw.is_empty() {
        return (String::new(), false);
    }
    if let Some(hex_ct) = raw.strip_prefix(CODED_PREFIX) {
        let plain = hex::decode(hex_ct)
            .ok()
            .and_then(|bytes| transform::unscramble(&bytes, &transform::APP_SEED).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok());
        match plain {
            Some(plain) => (plain, false),
            None => (String::new(), false),
        }
    } else {
        (raw.to_string(), true)
    }
}

/// Detect macOS `.app/Contents/MacOS` bundle directories so we never store
/// mutable user data inside a signed application bundle.
fn is_macos_app_bundle_dir(dir: &Path) -> bool {
    let is_macos_dir = dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("MacOS"));
    let parent_is_contents = dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("Contents"));
    let grandparent_is_app = dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.extension())
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    is_macos_dir && parent_is_contents && grandparent_is_app
}

pub fn resolve_data_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if !is_macos_app_bundle_dir(dir) && is_dir_writable(dir) {
                return dir.to_path_buf();
            }
        }
    }
    if let Some(cfg) = dirs::config_dir() {
        let app_dir = cfg.join("MLM2PRO-BT-APP");
        if fs::create_dir_all(&app_dir).is_ok() {
            return app_dir;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn is_dir_writable(dir: &Path) -> bool {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".mlm2pro_write_test.{}.{seq}", std::process::id()));
    if fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .is_ok()
    {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// Write `bytes` atomically to `path` via a unique sibling temp file, `sync_all`,
/// and rename (with `0600` permissions on Unix when `restrict_permissions` is set).
pub(crate) fn write_file_atomic(
    path: &Path,
    bytes: &[u8],
    restrict_permissions: bool,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).context("failed to create parent directory")?;

    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res: Result<()> = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        if restrict_permissions {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = restrict_permissions;

        let mut file = opts
            .open(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
        file.write_all(bytes)
            .with_context(|| format!("failed to write temp file {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temp file {}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    #[cfg(windows)]
    {
        if fs::rename(&tmp_path, path).is_err() {
            let _ = fs::remove_file(path);
            if let Err(e) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(e).with_context(|| format!("failed to replace {}", path.display()));
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(e).with_context(|| format!("failed to replace {}", path.display()));
        }
    }
    Ok(())
}

/// The JSON object in a settings file. Editors on Windows may put a byte order
/// mark in front of it.
fn read_document(contents: &str) -> serde_json::Result<Map<String, Value>> {
    serde_json::from_str(contents.trim_start_matches('\u{feff}'))
}

/// Keep the document that is about to be replaced, with its values coded.
fn back_up(path: &Path, mut document: Map<String, Value>) -> Result<PathBuf> {
    fn scramble_coded(values: &mut Map<String, Value>) -> Result<()> {
        for (key, value) in values {
            match value {
                Value::Object(values) => scramble_coded(values)?,
                Value::String(text) if CODED_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key)) => {
                    *text = scramble_setting_value(text)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
    scramble_coded(&mut document)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let backup = path.with_file_name(format!("Settings.json.before-upgrade-{stamp}"));
    write_file_atomic(
        &backup,
        serde_json::to_string_pretty(&document)?.as_bytes(),
        true,
    )?;
    Ok(backup)
}

/// Load settings from `path`. A file in an older layout, or with values that
/// cannot be used, is backed up and rewritten. Returns a warning for the user
/// when something was lost.
pub fn load_settings_with_warning(path: &Path) -> (AppSettings, Option<String>) {
    match fs::read_to_string(path) {
        Ok(contents) => match read_document(&contents) {
            Ok(document) => {
                let mut parsed = parse(document.clone());
                let mut had_plaintext = parsed.settings.monitors.mlm2pro.unscramble_coded_values();
                had_plaintext |= parsed.settings.monitors.mlm2xpro.unscramble_coded_values();
                let mut warnings = Vec::from_iter(parsed.ignored_note());
                if parsed.version > CURRENT_VERSION {
                    warnings.push(
                        "Settings.json is from a newer version of the app. Settings this \
                         version does not know will be lost."
                            .to_string(),
                    );
                }
                let replace = parsed.version < CURRENT_VERSION || !parsed.ignored.is_empty();
                let saved = if replace {
                    // Never without a copy of what is replaced.
                    back_up(path, document).and_then(|_| save_settings(path, &parsed.settings))
                } else if had_plaintext {
                    save_settings(path, &parsed.settings)
                } else {
                    Ok(())
                };
                if let Err(e) = saved {
                    warnings.push(format!("Settings.json could not be updated: {e:#}."));
                }
                let warning = (!warnings.is_empty()).then(|| warnings.join(" "));
                (parsed.settings, warning)
            }
            Err(parse_err) => {
                let stamp = Local::now().format("%Y%m%d-%H%M%S");
                let backup = path.with_file_name(format!("Settings.json.corrupt-{stamp}"));
                let backup_note = match fs::rename(path, &backup) {
                    Ok(()) => format!("backed up to {}", backup.display()),
                    Err(e) => format!("backup failed ({e})"),
                };
                let defaults = AppSettings::default();
                let _ = save_settings(path, &defaults);
                let warn = format!(
                    "Settings.json was corrupt ({parse_err}); {backup_note} and reset to defaults."
                );
                (defaults, Some(warn))
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let defaults = AppSettings::default();
            let _ = save_settings(path, &defaults);
            (defaults, None)
        }
        Err(err) => {
            let defaults = AppSettings::default();
            (
                defaults,
                Some(format!(
                    "Could not read Settings.json ({err}); using defaults."
                )),
            )
        }
    }
}

/// Read a settings file to import, of any version. Unlike
/// [`load_settings_with_warning`] this leaves the file alone and fails if it
/// is none. Also returns a note if some of its values could not be used.
pub fn read_exported_settings(path: &Path) -> Result<(AppSettings, Option<String>)> {
    let contents = fs::read_to_string(path).context("the file could not be read")?;
    let document = read_document(&contents).context("this is not a settings file")?;
    let sections = [
        "ApplicationSettings",
        "OpenConnect",
        "LaunchMonitor",
        "Monitors",
    ];
    anyhow::ensure!(
        sections
            .iter()
            .any(|section| document.get(*section).is_some_and(Value::is_object)),
        "this is not a settings file"
    );
    let mut parsed = parse(document);
    parsed.settings.monitors.mlm2pro.unscramble_coded_values();
    parsed.settings.monitors.mlm2xpro.unscramble_coded_values();
    let note = parsed.ignored_note();
    Ok((parsed.settings, note))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn load_settings(path: &Path) -> AppSettings {
    load_settings_with_warning(path).0
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> Result<()> {
    let mut prepared = settings.clone();
    prepared.monitors.mlm2pro.scramble_coded_values()?;
    prepared.monitors.mlm2xpro.scramble_coded_values()?;
    let file = SettingsFile {
        settings_version: CURRENT_VERSION,
        settings: &prepared,
    };
    let json = serde_json::to_string_pretty(&file).context("failed to serialize settings")?;
    write_file_atomic(path, json.as_bytes(), true).context("failed to write Settings.json")?;
    Ok(())
}


/// An `AppSettings` where **every** field differs from its default, for the
/// UI tests that draw the page with everything changed. Uses only reserved
/// documentation-range placeholders (TEST-NET IPs, `.invalid` domains) —
/// never real LAN IPs, MACs, or link data.
#[cfg(test)]
pub(crate) mod distinctive {
    use super::*;
    use crate::launch_monitor::mlm2pro::settings::{
        BallType as Mlm2ProBall, LinkProfile, UsbBridge,
    };
    use crate::launch_monitor::mlm2pro::{ConnectionMode, WifiMode};
    use crate::launch_monitor::mlm2xpro::settings::BallType;
    use crate::launch_monitor::sgo::settings::{ModelSelection, SpinSource};
    use crate::launch_monitor::LaunchMonitorKind;
    use crate::putting_tracker::NativePuttingConfig;

    pub fn settings() -> AppSettings {
        let mut s = AppSettings::default();

        s.application_settings.dark_theme = false;
        s.application_settings.theme = AppTheme::Nordic;
        s.application_settings.high_contrast = true;
        s.application_settings.debug_console = true;
        s.application_settings.log_level = LogLevel::Trace;
        s.application_settings.rotate_log_on_startup = false;
        s.application_settings.backup_log_on_rotate = true;
        s.application_settings.ui_scale_percent = 137;
        s.application_settings.check_preview_updates = true;

        s.open_connect.simulator = Simulator::Custom;
        s.open_connect.auto_connect = false;
        s.open_connect.tournament_mode = false;
        s.open_connect.auto_start_gs_pro = true;
        s.open_connect.skip_gs_pro_launcher = true;
        s.open_connect.gs_pro_ip = "192.0.2.55".to_string(); // TEST-NET-1
        s.open_connect.gs_pro_port = 1921;
        s.open_connect.gs_pro_exe = "distinctive-gspro.exe".to_string();
        s.open_connect.enable_api_relay = true;
        s.open_connect.api_relay_port = 1951;
        s.open_connect.pretend_sgo = true;
        s.open_connect.split_packets = false;
        s.open_connect.split_packets_by_simulator.infinite_tees = true;
        s.open_connect.split_packets_by_simulator.muni_golf = true;
        s.open_connect.split_packets_by_simulator.max_bogey = true;
        s.open_connect.split_packets_by_simulator.pureplay_open_connect = true;
        s.open_connect.wait_for_club_data = true;
        s.open_connect.simulator_window.maximized = true;

        s.monitors.mlm2pro.web_api.web_api_url = "https://webapi.distinctive.invalid/".to_string();
        s.monitors.mlm2pro.web_api.web_api_code = "distinctive-code".to_string();
        s.monitors.mlm2pro.web_api.web_api_user_id = 4242;
        s.monitors.mlm2pro.web_api.web_api_expire_date = 9_999_999;
        s.monitors.mlm2pro.web_api.web_api_device_id = 7777;

        s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        s.launch_monitor.auto_start_launch_monitor = false;
        s.monitors.mlm2pro.bluetooth_device_name = "DistinctiveName".to_string();
        s.launch_monitor.reconnect_interval = 99;
        s.monitors.mlm2pro.auto_wake = false;
        s.launch_monitor.auto_disarm = true;
        s.launch_monitor.custom_export_path = "DistinctiveExport".to_string();
        s.monitors.mlm2pro.known_bluetooth_ids = vec!["distinctive-id-1".to_string()];

        s.monitors.mlm2pro.native_wifi.wifi_mode = WifiMode::DirectAp;
        s.monitors.mlm2pro.native_wifi.wifi_ssid = "DistinctiveSSID".to_string();
        s.monitors.mlm2pro.native_wifi.wifi_phrase = "DistinctivePass".to_string();
        s.monitors.mlm2pro.native_wifi.algo_mode = 42;
        s.monitors.mlm2pro.native_wifi.auto_provision_wifi = true;
        s.monitors.mlm2pro.usb.usb_bridge = UsbBridge::BuiltIn;
        s.monitors.mlm2pro.ball_type = Mlm2ProBall::ProV1;
        let mut cache = std::collections::BTreeMap::new();
        cache.insert(
            "distinctive-serial".to_string(),
            LinkProfile {
                comm_seed: "distinctive-comm-key".to_string(),
                exchange_blob: "distinctive-dh".to_string(),
                session_seed_a: "distinctive-session-key".to_string(),
                session_seed_b: "distinctive-session-value".to_string(),
                coap_sent: true,
                last_known_ip: "192.0.2.99".to_string(),
            },
        );
        s.monitors.mlm2pro.native_wifi.link_cache = cache;

        s.monitors.active_monitor = LaunchMonitorKind::Sgo;
        s.monitors.sgo.model = ModelSelection::Omni;
        s.monitors.sgo.spin_source = SpinSource::Calculated;
        s.monitors.sgo.send_club_selection = false;
        s.monitors.sgo.discard_shots_without_spin = true;
        s.monitors.sgo.show_ball_position = false;
        s.monitors.sgo.ball_window.position = Some([10.0, 20.0]);
        s.monitors.sgo.alignment_window.scale = 2.0;
        s.monitors.sgo.target_angle = 1.5;

        s.monitors.mlm2xpro.connection_mode = crate::launch_monitor::mlm2xpro::mode::ConnectionMode::Usb;
        s.monitors.mlm2xpro.device_name_filter = "DistinctiveXpro".to_string();
        s.monitors.mlm2xpro.ball_type = BallType::Range;
        s.monitors.mlm2xpro.barometer = 990.0;
        s.monitors.mlm2xpro.temperature = 5.0;
        s.monitors.mlm2xpro.send_club_selection = false;
        s.monitors.mlm2xpro.sleep_seconds = 600;
        s.monitors.mlm2xpro.turn_off_seconds = 900;
        s.monitors.mlm2xpro.wifi_ssid = "DistinctiveXproNet".to_string();
        s.monitors.mlm2xpro.wifi_phrase = "DistinctiveXproPass".to_string();
        let mut xpro_cache = std::collections::BTreeMap::new();
        xpro_cache.insert(
            "distinctive-xpro-serial".to_string(),
            LinkProfile {
                comm_seed: "distinctive-xpro-comm-key".to_string(),
                exchange_blob: "distinctive-xpro-dh".to_string(),
                session_seed_a: "distinctive-xpro-session-key".to_string(),
                session_seed_b: "distinctive-xpro-session-value".to_string(),
                coap_sent: false,
                last_known_ip: "192.0.2.98".to_string(),
            },
        );
        s.monitors.mlm2xpro.link_cache = xpro_cache;

        s.putting.putting_enabled = true;
        s.putting.auto_start_putting = false;
        s.putting.hide_console_window = false;
        s.putting.putting_port = 9888;
        s.putting.launch_ball_tracker = false;
        s.putting.only_launch_when_putting = false;
        s.putting.auto_hide_putting_when_auto_launch_disabled = false;
        s.putting.keep_putting_cam_on_top = false;
        s.putting.webcam_index = 3;
        s.putting.ball_color = "orange".to_string();
        s.putting.cam_preview_width = 640;
        s.putting.exe_path = "distinctive-exe".to_string();
        s.putting.additional_exe_args = "--distinctive".to_string();
        s.putting.hide_exe_logs = false;
        s.putting.use_native_putting = false;
        let np = NativePuttingConfig {
            camera_index: 99,
            color_preset: "magenta".to_string(),
            ..Default::default()
        };
        s.putting.native_putting = np;

        s.video.alignment_gate_enabled = false;
        s.video.auto_download_shot_videos = false;
        s.video.reduce_live_video = true;
        s.video.auto_open_shot_replay = false;
        s.video.auto_load_shot_history = true;
        s.video.group_shots_by_session = false;
        s.video.auto_resume_tilt_stream = false;
        s.video.alignment_overlay_enabled = false;
        s.video.replay_view = ReplayAngle::Angle1;
        s.video.replay_window.maximized = true;
        s.video.last_shot_open_at_start = true;
        s.video.last_shot_show_videos = false;
        s.video.last_shot_video = ReplayAngle::Angle1;
        s.video.last_shot_loops = 7;
        s.video.last_shot_window.maximized = true;
        s.web.enabled = true;
        s.web.port = 18_099;
        s.video.replay_as_popup = true;
        s.video.replay_wait_for_both = true;
        s.video.popup_view = ReplayAngle::Angle2;
        s.video.popup_layout = ReplayLayout::Stacked;
        s.video.popup_linger_secs = 9;
        s.video.popup_window.scale = 2.0;
        s.application_settings.main_window.maximized = true;

        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::settings::{
        LinkProfile, NativeWifiSettings, UsbSettings, WebApiSettings,
    };
    use crate::launch_monitor::mlm2pro::ConnectionMode;
    use crate::launch_monitor::mlm2pro::WifiMode;
    use crate::putting_tracker::NativePuttingConfig;
    use std::collections::BTreeMap;

    fn read(json: &str) -> AppSettings {
        parse(read_document(json).unwrap()).settings
    }

    fn temp_settings_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mlm2pro-settings-test-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).expect("failed to create temp settings dir");
        dir.join("Settings.json")
    }

    fn cleanup(path: &Path) {
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn settings_pascal_case_roundtrip() {
        let mut settings = AppSettings::default();
        settings
            .monitors
            .mlm2pro
            .known_bluetooth_ids
            .push("AA:BB:CC:DD:EE:FF".into());
        settings.open_connect.gs_pro_port = 999;

        let json = serde_json::to_string_pretty(&settings).unwrap();
        assert!(json.contains("\"ApplicationSettings\""));
        assert!(json.contains("\"KnownBluetoothIDs\""));
        assert!(json.contains("\"GsProPort\": 999"));

        // The version key every file carries: without one the document
        // counts as an old one, and the upgrade guesses the simulator from
        // the port.
        let mut value: Value = serde_json::from_str(&json).unwrap();
        value[crate::settings_upgrade::VERSION_KEY] = CURRENT_VERSION.into();
        let parsed = read(&value.to_string());
        assert_eq!(parsed, settings);
    }

    #[test]
    fn settings_handles_null_and_missing_fields() {
        let partial = r#"{
            "ApplicationSettings": { "DarkTheme": false },
            "WebApiSettings": { "WebApiToken": null, "WebApiUserId": 12345 }
        }"#;
        let parsed = read(partial);
        assert!(!parsed.application_settings.dark_theme);
        assert_eq!(parsed.monitors.mlm2pro.web_api.web_api_code, "");
        assert_eq!(parsed.monitors.mlm2pro.web_api.web_api_user_id, 12345);
        assert_eq!(parsed.open_connect.gs_pro_port, 921);
    }

    /// Split packets follow the simulator that is connected: every one of
    /// them takes the main switch, Infinite Tees and Muni Golf their own
    /// (they were the two choices that never split), and Pretend SGO is the
    /// one exclusion. The matrix is every found simulator x all three keys x
    /// pretend.
    ///
    /// What changed from `packets_are_only_split_for_gspro_and_pureplay`
    /// The main switch covers GSPro, Pureplay Connect, Custom/Generic and
    /// the built-in tester; Infinite Tees, Muni Golf, MaxBogey and Pureplay
    /// (OpenConnect) have their own switches in the object, all off by
    /// default — their docs never mention the club-only second packet.
    /// `supports_split_packets` no longer looks at the choice: a simulator
    /// that ignores the second packet simply loses the club data, which the
    /// hover warns about.
    #[test]
    fn split_packets_follow_the_simulator_and_their_own_keys() {
        use crate::open_connect::FoundSimulator as F;
        let all = [
            F::GsPro,
            F::InfiniteTees,
            F::MuniGolf,
            F::MaxBogey,
            F::PureplayConnect,
            F::PureplayOpenConnect,
            F::Generic,
            F::Tester,
        ];
        for main in [false, true] {
            for it in [false, true] {
                for muni in [false, true] {
                    for maxbogey in [false, true] {
                        for pureplay in [false, true] {
                            for pretend in [false, true] {
                                let oc = OpenConnectSettings {
                                    split_packets: main,
                                    split_packets_by_simulator: SplitPacketsBySimulator {
                                        infinite_tees: it,
                                        muni_golf: muni,
                                        max_bogey: maxbogey,
                                        pureplay_open_connect: pureplay,
                                    },
                                    pretend_sgo: pretend,
                                    ..OpenConnectSettings::default()
                                };
                                assert_eq!(oc.supports_split_packets(), !pretend);
                                for found in all {
                                    let expected = if pretend {
                                        false
                                    } else {
                                        match found {
                                            F::InfiniteTees => it,
                                            F::MuniGolf => muni,
                                            F::MaxBogey => maxbogey,
                                            F::PureplayOpenConnect => pureplay,
                                            _ => main,
                                        }
                                    };
                                    assert_eq!(
                                        oc.sends_split_packets(Some(found)),
                                        expected,
                                        "main={main} it={it} muni={muni} maxbogey={maxbogey} pureplay={pureplay} pretend={pretend} found={found:?}"
                                    );
                                }
                                assert!(
                                    !oc.sends_split_packets(None),
                                    "nothing connected yet: main={main} pretend={pretend}"
                                );
                            }
                        }
                    }
                }
            }
        }
        // The defaults: the main switch on, the four special simulators off.
        let oc = OpenConnectSettings::default();
        assert!(oc.sends_split_packets(Some(F::GsPro)));
        assert!(oc.sends_split_packets(Some(F::PureplayConnect)));
        assert!(!oc.sends_split_packets(Some(F::InfiniteTees)));
        assert!(!oc.sends_split_packets(Some(F::MuniGolf)));
        assert!(!oc.sends_split_packets(Some(F::MaxBogey)));
        assert!(!oc.sends_split_packets(Some(F::PureplayOpenConnect)));
    }

    /// A file saved before the object existed keeps `SplitPackets` as stored
    /// and gets the object's defaults: all off. Inside the object, a missing
    /// entry takes its default and an unknown one is dropped. The separate
    /// keys of the unreleased draft need no upgrade step: they drop as
    /// unknown keys and the defaults apply, exactly as before.
    #[test]
    fn a_file_without_the_special_keys_keeps_the_main_one() {
        let loaded = read(
            r#"{"SettingsVersion": 3, "OpenConnect": {"Simulator": "GsPro", "SplitPackets": false}}"#,
        );
        assert!(!loaded.open_connect.split_packets, "the stored value stays");
        assert_eq!(
            loaded.open_connect.split_packets_by_simulator,
            SplitPacketsBySimulator::default(),
            "the missing object gets its defaults"
        );
        let loaded = read(
            r#"{"SettingsVersion": 3, "OpenConnect": {"SplitPackets": true, "SplitPacketsBySimulator": {"MuniGolf": true, "FutureSimulator": true}, "SplitPacketsInfiniteTees": true}}"#,
        );
        assert!(loaded.open_connect.split_packets);
        assert!(loaded.open_connect.split_packets_by_simulator.muni_golf);
        assert!(
            !loaded.open_connect.split_packets_by_simulator.infinite_tees,
            "the dropped draft key leaves the default"
        );
        assert!(!loaded.open_connect.split_packets_by_simulator.max_bogey);
        assert!(!loaded.open_connect.split_packets_by_simulator.pureplay_open_connect);
    }

    /// The simulator choice round-trips by name; unknown, null and malformed
    /// values fall back to Auto without disturbing the rest of the section.
    #[test]
    fn simulator_roundtrips_and_tolerates_bad_values() {
        for sim in Simulator::ALL {
            let mut settings = AppSettings::default();
            settings.open_connect.simulator = sim;
            let json = serde_json::to_string_pretty(&settings).unwrap();
            assert!(json.contains(&format!("\"Simulator\": \"{}\"", sim.name())));
            assert_eq!(read(&json), settings, "{sim:?}");
        }
        for raw in [
            r#"{"SettingsVersion": 3, "OpenConnect": {"Simulator": null}}"#,
            r#"{"SettingsVersion": 3, "OpenConnect": {"Simulator": "Neon"}}"#,
            r#"{"SettingsVersion": 3, "OpenConnect": {"Simulator": 3}}"#,
            r#"{"SettingsVersion": 3, "OpenConnect": {"Simulator": ""}}"#,
            "{}",
        ] {
            let parsed = read(raw);
            assert_eq!(parsed.open_connect.simulator, Simulator::Auto, "{raw}");
        }
        // The rest of the section survives a bad simulator value.
        let parsed = read(
            r#"{"SettingsVersion": 3, "OpenConnect": {"Simulator": "Neon", "GsProPort": 1921, "AutoConnect": false}}"#,
        );
        assert_eq!(parsed.open_connect.gs_pro_port, 1921);
        assert!(!parsed.open_connect.auto_connect);
        assert_eq!(parsed.open_connect.simulator, Simulator::Auto);
    }

    /// Item 7: the user's port wins for every choice except Auto. The scan
    /// only looks at the user's port for the specific choices (tested in
    /// `discovery::scan_ports_settings`), so the filter here must not
    /// demand the port the simulator ships with — only the simulator kind.
    #[test]
    fn matches_found_follows_the_choice_not_the_default_port() {
        use crate::open_connect::FoundSimulator as F;
        // Auto and Custom accept whatever is there.
        assert!(Simulator::Auto.matches_found(F::PureplayConnect));
        assert!(Simulator::Custom.matches_found(F::GsPro));
        // Every other choice: only its own simulator, on any port — the
        // user's port, which is the only one the scan looked at.
        assert!(Simulator::GsPro.matches_found(F::GsPro));
        assert!(!Simulator::GsPro.matches_found(F::InfiniteTees));
        assert!(!Simulator::GsPro.matches_found(F::Tester));
        assert!(Simulator::InfiniteTees.matches_found(F::InfiniteTees));
        assert!(!Simulator::InfiniteTees.matches_found(F::GsPro));
        assert!(Simulator::MuniGolf.matches_found(F::MuniGolf));
        // The OpenConnect choices take the generic unnamed listener on their
        // port, and reject a listener clearly named as another simulator.
        assert!(Simulator::GsPro.matches_found(F::Generic));
        assert!(!Simulator::GsPro.matches_found(F::MaxBogey));
        assert!(!Simulator::GsPro.matches_found(F::PureplayOpenConnect));
        assert!(Simulator::MaxBogey.matches_found(F::MaxBogey));
        assert!(Simulator::MaxBogey.matches_found(F::Generic));
        assert!(!Simulator::MaxBogey.matches_found(F::GsPro));
        assert!(!Simulator::MaxBogey.matches_found(F::PureplayConnect));
        assert!(Simulator::PureplayOpenConnect.matches_found(F::Generic));
        assert!(!Simulator::PureplayOpenConnect.matches_found(F::GsPro));
        assert!(Simulator::PureplayConnect.matches_found(F::PureplayConnect));
        assert!(Simulator::PureplayOpenConnect.matches_found(F::PureplayOpenConnect));
        assert!(!Simulator::PureplayOpenConnect.matches_found(F::PureplayConnect));
        assert!(!Simulator::PureplayConnect.matches_found(F::PureplayOpenConnect));
    }

    #[test]
    fn simulator_choices_update_expected_fields() {
        let mut settings = AppSettings::default();
        settings.apply_simulator(Simulator::InfiniteTees);
        assert_eq!(settings.open_connect.gs_pro_port, 999);
        assert_eq!(settings.open_connect.simulator, Simulator::InfiniteTees);
        settings.apply_simulator(Simulator::MuniGolf);
        assert_eq!(settings.open_connect.gs_pro_port, 9210);
        assert_eq!(settings.open_connect.simulator, Simulator::MuniGolf);
        // MaxBogey takes its port but never GSPro's program path.
        settings.open_connect.gs_pro_exe = r"C:\keep\me.exe".to_string();
        settings.apply_simulator(Simulator::MaxBogey);
        assert_eq!(settings.open_connect.gs_pro_port, 921);
        assert_eq!(settings.open_connect.simulator, Simulator::MaxBogey);
        assert_eq!(settings.open_connect.gs_pro_exe, r"C:\keep\me.exe");
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_port, 921);
        assert_eq!(settings.open_connect.simulator, Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_exe, r"C:\GSProV1\Core\GSP\GSPro.exe");
        // Auto and Custom keep the port the user has.
        settings.open_connect.gs_pro_port = 1921;
        settings.apply_simulator(Simulator::Auto);
        settings.apply_simulator(Simulator::Custom);
        assert_eq!(settings.open_connect.gs_pro_port, 1921);
    }

    #[test]
    fn theme_settings_roundtrip_and_tolerate_old_or_bad_values() {
        for theme in AppTheme::ALL {
            let mut settings = AppSettings::default();
            settings.application_settings.theme = theme;
            settings.application_settings.high_contrast = true;
            let json = serde_json::to_string_pretty(&settings).unwrap();
            assert!(json.contains(&format!("\"Theme\": \"{}\"", theme.name())));
            assert!(json.contains("\"HighContrast\": true"));
            assert_eq!(read(&json), settings);
        }
        for raw in [
            "",
            r#", "Theme": null"#,
            r#", "Theme": "Neon""#,
            r#", "Theme": 3"#,
        ] {
            let json = format!(r#"{{"ApplicationSettings": {{"DarkTheme": false{raw}}}}}"#);
            let app = read(&json).application_settings;
            assert_eq!(app.theme, AppTheme::Default, "{raw}");
            assert!(!app.high_contrast && !app.dark_theme);
        }
    }

    #[test]
    fn log_level_roundtrips_and_tolerates_old_or_bad_values() {
        for (level, name) in [
            (LogLevel::Error, "Error"),
            (LogLevel::Warning, "Warning"),
            (LogLevel::Info, "Info"),
            (LogLevel::Debug, "Debug"),
            (LogLevel::Trace, "Trace"),
        ] {
            let mut settings = AppSettings::default();
            settings.application_settings.log_level = level;
            let json = serde_json::to_string_pretty(&settings).unwrap();
            assert!(json.contains(&format!("\"LogLevel\": \"{name}\"")));
            assert_eq!(read(&json), settings);
        }
        for raw in ["{}", r#"{"LogLevel": null}"#, r#"{"LogLevel": "Loud"}"#] {
            let app: ApplicationSettings = serde_json::from_str(raw).unwrap();
            assert_eq!(app.log_level, LogLevel::Info, "{raw}");
        }
        // Keys removed from the schema are ignored, not treated as corruption.
        let removed = r#"{"NativeWifi": {"VerboseDiagnostics": true},
            "OpenConnect": {"LogSquareGolfHeartbeatMessages": true}}"#;
        assert!(parse(read_document(removed).unwrap()).ignored.is_empty());
    }

    #[test]
    fn legacy_settings_without_native_wifi_deserializes() {
        let legacy = r#"{
            "ApplicationSettings": { "DarkTheme": true, "Accent": "Blue" },
            "LaunchMonitor": {
                "AutoStartLaunchMonitor": true,
                "BluetoothDeviceName": "MLM2-",
                "KnownBluetoothIDs": ["11:22:33:44:55:66"]
            }
        }"#;
        let parsed = read(legacy);
        assert_eq!(
            parsed.monitors.mlm2pro.connection_mode,
            ConnectionMode::ThirdPartyBle
        );
        assert_eq!(
            parsed.monitors.mlm2pro.known_bluetooth_ids,
            vec!["11:22:33:44:55:66"]
        );
        assert_eq!(
            parsed.monitors.mlm2pro.native_wifi,
            NativeWifiSettings::default()
        );
        assert_eq!(parsed.application_settings.log_level, LogLevel::Info);
    }

    #[test]
    fn native_wifi_settings_pascal_case_roundtrip() {
        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        settings
            .monitors
            .mlm2pro
            .known_bluetooth_ids
            .push("ID1".into());
        settings.monitors.mlm2pro.native_wifi.wifi_ssid = "SimNet".into();
        settings.monitors.mlm2pro.native_wifi.algo_mode = 1;
        settings.monitors.mlm2pro.native_wifi.auto_provision_wifi = true;

        let json = serde_json::to_string_pretty(&settings).unwrap();
        assert!(json.contains("\"ConnectionMode\""));
        assert!(json.contains("\"NativeWifi\""));
        assert!(json.contains("\"KnownBluetoothIDs\""));
        assert!(json.contains("\"AlgoMode\": 1"));

        let parsed = read(&json);
        assert_eq!(parsed, settings);
    }

    #[test]
    fn usb_connection_mode_roundtrips() {
        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.connection_mode = ConnectionMode::Usb;
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"ConnectionMode\":\"Usb\""), "{json}");
        assert_eq!(
            read(&json).monitors.mlm2pro.connection_mode,
            ConnectionMode::Usb
        );

        // A file with the new value keeps every other setting of its section.
        let legacy = r#"{
            "Monitors": { "Mlm2Pro": {
                "ConnectionMode": "Usb",
                "WifiSsid": "SimNet",
                "AutoWake": false
            } }
        }"#;
        let parsed = read(legacy);
        assert_eq!(
            parsed.monitors.mlm2pro.connection_mode,
            ConnectionMode::Usb
        );
        assert_eq!(parsed.monitors.mlm2pro.native_wifi.wifi_ssid, "SimNet");
        assert!(!parsed.monitors.mlm2pro.auto_wake);
    }

    #[test]
    fn usb_bridge_choice_roundtrips_and_falls_back() {
        use crate::launch_monitor::mlm2pro::settings::UsbBridge;

        // The default (TetherKit) is not written... it is: the section always
        // serialises, so the file records the choice explicitly.
        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.usb.usb_bridge = UsbBridge::BuiltIn;
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"UsbBridge\":\"BuiltIn\""), "{json}");
        assert_eq!(
            read(&json).monitors.mlm2pro.usb.usb_bridge,
            UsbBridge::BuiltIn
        );

        // A missing, null or unknown value keeps the documented default.
        for raw in [
            r#"{"Monitors": {"Mlm2Pro": {}}}"#,
            r#"{"Monitors": {"Mlm2Pro": {"UsbBridge": null}}}"#,
            r#"{"Monitors": {"Mlm2Pro": {"UsbBridge": "nonsense"}}}"#,
        ] {
            assert_eq!(
                read(raw).monitors.mlm2pro.usb.usb_bridge,
                UsbBridge::TetherKit,
                "{raw}"
            );
        }
        // The stored spellings survive a round trip, case-insensitively.
        for (raw, expected) in [
            (r#""TetherKit""#, UsbBridge::TetherKit),
            (r#""BuiltIn""#, UsbBridge::BuiltIn),
            (r#""built-in""#, UsbBridge::BuiltIn),
        ] {
            let parsed: UsbBridge = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed, expected, "{raw}");
        }

        // The choice is user-editable: a settings-page draft carries it.
        let mut saved = AppSettings::default();
        saved.monitors.mlm2pro.usb.usb_bridge = UsbBridge::BuiltIn;
        let mut draft = saved.clone();
        draft.monitors.mlm2pro.usb.usb_bridge = UsbBridge::TetherKit;
        saved.monitors.mlm2pro.merge_draft(&draft.monitors.mlm2pro);
        assert_eq!(
            saved.monitors.mlm2pro.usb.usb_bridge,
            UsbBridge::TetherKit
        );
        // ... while restore-defaults resets it (it is not device data).
        let mut with_builtin = AppSettings::default();
        with_builtin.monitors.mlm2pro.usb.usb_bridge = UsbBridge::BuiltIn;
        let kept = with_builtin.monitors.mlm2pro.restored_defaults();
        assert_eq!(kept.usb.usb_bridge, UsbBridge::TetherKit);
    }


    #[test]
    fn wifi_mode_defaults_to_local_network_and_roundtrips() {
        // A file written before the setting existed keeps the home-Wi-Fi flow.
        let legacy = r#"{
            "Monitors": { "Mlm2Pro": {
                "ConnectionMode": "NativeWifi",
                "WifiSsid": "SimNet",
                "WifiPassword": "pw"
            } }
        }"#;
        let parsed = read(legacy);
        assert_eq!(
            parsed.monitors.mlm2pro.native_wifi.wifi_mode,
            WifiMode::LocalNetwork
        );
        assert_eq!(parsed.monitors.mlm2pro.native_wifi.wifi_ssid, "SimNet");

        // An explicit choice survives a round trip.
        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.native_wifi.wifi_mode = WifiMode::DirectAp;
        let json = serde_json::to_string(&settings).unwrap();
        assert!(json.contains("\"WifiMode\":\"DirectAp\""), "{json}");
        assert_eq!(
            read(&json).monitors.mlm2pro.native_wifi.wifi_mode,
            WifiMode::DirectAp
        );

        // A null, unknown or malformed value gets the default without touching
        // the rest of the file.
        for bad in ["null", "\"nonsense\"", "42", "\"\"", "{}"] {
            let doc = format!(
                r#"{{ "Monitors": {{ "Mlm2Pro": {{ "WifiMode": {bad}, "WifiSsid": "Kept" }} }} }}"#
            );
            let parsed = read(&doc);
            assert_eq!(
                parsed.monitors.mlm2pro.native_wifi.wifi_mode,
                WifiMode::LocalNetwork,
                "{bad}"
            );
            assert_eq!(parsed.monitors.mlm2pro.native_wifi.wifi_ssid, "Kept", "{bad}");
        }
    }

    #[test]
    fn scramble_helpers_roundtrip_and_flags_plaintext() {
        let scrambled = scramble_setting_value("top-value").unwrap();
        assert!(scrambled.starts_with(CODED_PREFIX));
        assert_ne!(scrambled, "top-value");

        // Already scrambled values are passed through untouched.
        assert_eq!(scramble_setting_value(&scrambled).unwrap(), scrambled);
        assert_eq!(scramble_setting_value("").unwrap(), String::new());

        let (plain, needs_resave) = unscramble_setting_value(&scrambled);
        assert_eq!(plain, "top-value");
        assert!(!needs_resave);

        let (plain, needs_resave) = unscramble_setting_value("legacy-value");
        assert_eq!(plain, "legacy-value");
        assert!(needs_resave);

        let (plain, needs_resave) = unscramble_setting_value("");
        assert_eq!(plain, "");
        assert!(!needs_resave);
    }

    #[test]
    fn save_settings_scrambles_wifi_phrase_and_load_returns_plain() {
        let path = temp_settings_path("wifi");

        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.native_wifi.wifi_ssid = "SimNet".into();
        settings.monitors.mlm2pro.native_wifi.wifi_phrase = "hunter2-s3cret".into();

        save_settings(&path, &settings).unwrap();

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("\"WifiPassword\": \"enc:"));
        assert!(!on_disk.contains("hunter2-s3cret"));

        // In-memory settings are never mutated by the save itself.
        assert_eq!(
            settings.monitors.mlm2pro.native_wifi.wifi_phrase,
            "hunter2-s3cret"
        );

        let loaded = load_settings(&path);
        assert_eq!(
            loaded.monitors.mlm2pro.native_wifi.wifi_phrase,
            "hunter2-s3cret"
        );
        assert_eq!(loaded.monitors.mlm2pro.native_wifi.wifi_ssid, "SimNet");

        cleanup(&path);
    }

    #[test]
    fn load_settings_auto_scrambles_plain_wifi_phrase_on_disk() {
        let path = temp_settings_path("plain");

        let manual = r#"{
            "NativeWifi": {
                "WifiSsid": "SimNet",
                "WifiPassword": "clear-text-pass"
            }
        }"#;
        fs::write(&path, manual).unwrap();

        let first = load_settings(&path);
        assert_eq!(
            first.monitors.mlm2pro.native_wifi.wifi_phrase,
            "clear-text-pass"
        );

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("\"WifiPassword\": \"enc:"));
        assert!(!on_disk.contains("clear-text-pass"));
        assert_in_new_layout(&path, "WifiPassword");

        let second = load_settings(&path);
        assert_eq!(
            second.monitors.mlm2pro.native_wifi.wifi_phrase,
            "clear-text-pass"
        );
        assert_eq!(second.monitors.mlm2pro.native_wifi.wifi_ssid, "SimNet");

        cleanup(&path);
    }

    #[test]
    fn link_cache_is_scrambled_on_disk_and_unscrambled_on_load() {
        let path = temp_settings_path("bootstrap");

        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.native_wifi.link_cache.insert(
            "AA:BB:CC:DD:EE:FF".to_string(),
            LinkProfile {
                comm_seed: "comm-key-material".to_string(),
                exchange_blob: "dh-blob-material".to_string(),
                session_seed_a: "seed-material-a".to_string(),
                session_seed_b: "seed-material-b".to_string(),
                coap_sent: true,
                ..LinkProfile::default()
            },
        );

        save_settings(&path, &settings).unwrap();

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("\"KmsCache\""));
        assert!(on_disk.contains("\"CommKey\": \"enc:"));
        assert!(on_disk.contains("\"DhData\": \"enc:"));
        assert!(on_disk.contains("\"SessionKey\": \"enc:"));
        assert!(on_disk.contains("\"SessionSecret\": \"enc:"));
        assert!(!on_disk.contains("comm-key-material"));
        assert!(!on_disk.contains("dh-blob-material"));
        assert!(!on_disk.contains("seed-material-a"));
        assert!(!on_disk.contains("seed-material-b"));

        let loaded = load_settings(&path);
        let creds = loaded
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .get("AA:BB:CC:DD:EE:FF")
            .expect("link cache entry missing after load");
        assert_eq!(creds.comm_seed, "comm-key-material");
        assert_eq!(creds.exchange_blob, "dh-blob-material");
        assert_eq!(creds.session_seed_a, "seed-material-a");
        assert_eq!(creds.session_seed_b, "seed-material-b");
        assert!(creds.coap_sent);
        assert_eq!(loaded.monitors.mlm2pro.native_wifi.link_cache.len(), 1);

        cleanup(&path);
    }

    #[test]
    fn load_settings_upgrades_plain_link_cache_on_disk() {
        let path = temp_settings_path("bootstrap-plain");

        let manual = r#"{
            "NativeWifi": {
                "WifiPassword": "",
                "KmsCache": {
                    "11:22:33:44:55:66": {
                        "CommKey": "plain-comm-key",
                        "DhData": "plain-dh",
                        "SessionKey": "plain-session-key",
                        "SessionSecret": "plain-session-value",
                        "CoapSent": true
                    }
                }
            }
        }"#;
        fs::write(&path, manual).unwrap();

        let loaded = load_settings(&path);
        let creds = loaded
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .get("11:22:33:44:55:66")
            .expect("link cache entry missing after load");
        assert_eq!(creds.comm_seed, "plain-comm-key");
        assert_eq!(creds.exchange_blob, "plain-dh");
        assert_eq!(creds.session_seed_a, "plain-session-key");
        assert_eq!(creds.session_seed_b, "plain-session-value");
        assert!(creds.coap_sent);

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("\"CommKey\": \"enc:"));
        assert!(!on_disk.contains("plain-comm-key"));
        assert!(!on_disk.contains("plain-session-value"));
        assert_in_new_layout(&path, "KmsCache");

        let reloaded = load_settings(&path);
        let creds = reloaded
            .monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .get("11:22:33:44:55:66")
            .expect("link cache entry missing after reload");
        assert_eq!(creds.comm_seed, "plain-comm-key");
        assert_eq!(creds.session_seed_b, "plain-session-value");

        cleanup(&path);
    }

    #[test]
    fn link_profile_is_complete_requires_all_four_fields() {
        let mut creds = LinkProfile {
            comm_seed: "comm".to_string(),
            exchange_blob: String::new(),
            session_seed_a: "seed-a".to_string(),
            session_seed_b: "seed-b".to_string(),
            coap_sent: false,
            ..LinkProfile::default()
        };
        assert!(!creds.is_complete());

        creds.exchange_blob = "dh".to_string();
        assert!(creds.is_complete());
    }

    /// Shot storage defaults: the replay window opens automatically after a
    /// shot video arrives, and nothing is ever deleted on its own.
    #[test]
    fn shot_replay_defaults() {
        let defaults = VideoSettings::default();
        assert!(defaults.auto_open_shot_replay);
        assert!(defaults.auto_download_shot_videos);
        assert!(defaults.auto_resume_tilt_stream);
    }

    /// The replay key round-trips under its PascalCase name and falls back to
    /// the default when absent from an older Settings.json. Retired retention
    /// keys in an older file are ignored without affecting the others.
    #[test]
    fn shot_replay_setting_roundtrip_and_legacy_defaults() {
        let mut settings = AppSettings::default();
        settings.video.auto_open_shot_replay = false;
        settings.video.auto_resume_tilt_stream = false;

        let json = serde_json::to_string_pretty(&settings).unwrap();
        assert!(json.contains("\"AutoOpenShotReplay\": false"));
        assert!(json.contains("\"AutoResumeTiltStream\": false"));

        let parsed = read(&json);
        assert_eq!(parsed, settings);

        // Legacy file without the new keys (and with retired retention keys)
        // -> defaults apply, the retired keys change nothing.
        let legacy = read(
            r#"{"Video": { "AlignmentGateEnabled": true, "VideoFps": 24,
                        "KeepAllShots": false, "MaxShotsToKeep": 3 }}"#,
        );
        assert!(legacy.video.auto_open_shot_replay);
        assert!(legacy.video.auto_resume_tilt_stream);
        // VideoFps is retired like KeepAllShots: dropped, defaults apply.
        assert!(!legacy.video.reduce_live_video);
        assert!(legacy.video.alignment_gate_enabled);
    }

    /// The Video window's "Alignment overlay" checkbox persists across
    /// restarts: default ON, toggling OFF round-trips through
    /// `save_settings`/`load_settings` under the PascalCase key
    /// `Video.AlignmentOverlayEnabled`, and a legacy file without the key
    /// falls back to the default (ON).
    #[test]
    fn alignment_overlay_checkbox_persists() {
        // Default: ON.
        assert!(AppSettings::default().video.alignment_overlay_enabled);

        // Toggle OFF -> disk -> ON? No: it must come back OFF.
        let path = temp_settings_path("alignment-overlay");
        let mut settings = AppSettings::default();
        settings.video.alignment_overlay_enabled = false;
        settings.video.alignment_gate_enabled = true;
        save_settings(&path, &settings).unwrap();

        let json = std::fs::read_to_string(&path).unwrap();
        assert!(json.contains("\"AlignmentOverlayEnabled\": false"));

        let loaded = load_settings(&path);
        assert!(
            !loaded.video.alignment_overlay_enabled,
            "toggle must persist"
        );
        assert!(loaded.video.alignment_gate_enabled);

        // Legacy file without the key -> default ON.
        let legacy = read(r#"{"Video": { "VideoFps": 15 }}"#);
        assert!(legacy.video.alignment_overlay_enabled);

        cleanup(&path);
    }

    /// FW 4.1.19 reconnect recovery: `last_known_ip` is internal-only,
    /// defaults to empty when absent/null on disk, and round-trips through
    /// `save_settings`/`load_settings` under its PascalCase key.
    #[test]
    fn last_known_ip_defaults_and_roundtrips() {
        // Absent field -> empty string (container-level serde default).
        let creds: LinkProfile = serde_json::from_str(
            r#"{"CommKey":"a","DhData":"b","SessionKey":"c","SessionSecret":"d","CoapSent":false}"#,
        )
        .unwrap();
        assert_eq!(creds.last_known_ip, "");

        // Explicit null (legacy/hand-edited files) -> empty string.
        let creds: LinkProfile = serde_json::from_str(r#"{"LastKnownIp":null}"#).unwrap();
        assert_eq!(creds.last_known_ip, "");
        assert!(creds.last_known_ip.is_empty());

        // Full round-trip through disk.
        let path = temp_settings_path("last-known-ip");
        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.native_wifi.link_cache.insert(
            "M2P00000001".to_string(),
            LinkProfile {
                comm_seed: "comm".to_string(),
                last_known_ip: "192.168.1.50".to_string(),
                ..LinkProfile::default()
            },
        );
        save_settings(&path, &settings).unwrap();

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("\"LastKnownIp\": \"192.168.1.50\""));

        let loaded = load_settings(&path);
        assert_eq!(
            loaded
                .monitors
                .mlm2pro
                .native_wifi
                .link_cache
                .get("M2P00000001")
                .map(|c| c.last_known_ip.as_str()),
            Some("192.168.1.50")
        );

        // A fresh entry created without the field still deserializes to "".
        let creds: LinkProfile = serde_json::from_str(r#"{"CommKey":"x"}"#).unwrap();
        assert_eq!(creds.last_known_ip, "");

        cleanup(&path);
    }

    #[test]
    fn web_api_code_is_scrambled_on_disk_and_auto_upgraded() {
        let path = temp_settings_path("web-api-code");
        let legacy = r#"{"WebApiSettings":{"WebApiToken":"987654321"}}"#;
        fs::write(&path, legacy).unwrap();

        let loaded = load_settings(&path);
        assert_eq!(loaded.monitors.mlm2pro.web_api.web_api_code, "987654321");

        let on_disk = fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("\"WebApiToken\": \"enc:"));
        assert!(!on_disk.contains("987654321"));
        assert_in_new_layout(&path, "WebApiToken");

        let reloaded = load_settings(&path);
        assert_eq!(reloaded.monitors.mlm2pro.web_api.web_api_code, "987654321");
        cleanup(&path);
    }

    /// A version 0 file of the first Rust versions, with every value changed
    /// from its default.
    fn flat_settings_json() -> Value {
        let enc = |plain: &str| scramble_setting_value(plain).unwrap();
        serde_json::json!({
            "ApplicationSettings": {
                "DarkTheme": false,
                "Theme": "Nordic",
                "HighContrast": true,
                "Accent": "Green",
                "DebugConsole": true,
                "RotateLogOnStartup": false,
                "BackupLogOnRotate": true,
                "LogLevel": "Debug",
                "UiScalePercent": 120
            },
            "OpenConnect": {
                "AutoConnect": false,
                "TournamentMode": false,
                "AutoStartGsPro": true,
                "SkipGsProLauncher": true,
                "GsProIp": "192.0.2.50",
                "GsProPort": 999,
                "GsProExe": "D:\\GSPro.exe",
                "EnableApiRelay": true,
                "ApiRelayPort": 1951,
                "PretendSquareGolf": true
            },
            "WebApiSettings": {
                "WebApiUrl": "https://example.invalid/",
                "WebApiToken": enc("code-1"),
                "WebApiUserId": 42,
                "WebApiExpireDate": 1_900_000_000_i64,
                "WebApiDeviceId": 7
            },
            "LaunchMonitor": {
                "ConnectionMode": "NativeWifi",
                "AutoStartLaunchMonitor": false,
                "BluetoothDeviceName": "MLM2-TEST",
                "ReconnectInterval": 25,
                "UseBackupManager": false,
                "AutoWake": false,
                "AutoDisarm": true,
                "CustomExportPath": "MyExport",
                "KnownBluetoothIDs": ["test-id-1", "test-id-2"]
            },
            "NativeWifi": {
                "WifiSsid": "SimNet",
                "WifiPassword": enc("wifi-pass"),
                "AlgoMode": 2,
                "AutoProvisionWifi": true,
                "KmsCache": {
                    "SERIAL-1": {
                        "CommKey": enc("comm"),
                        "DhData": enc("dh"),
                        "SessionKey": enc("session"),
                        "SessionSecret": enc("s2"),
                        "CoapSent": true,
                        "LastKnownIp": "192.0.2.10"
                    },
                    "SERIAL-2": {
                        "CommKey": enc("comm-2"),
                        "DhData": enc("dh-2"),
                        "SessionKey": enc("session-2"),
                        "SessionSecret": enc("value-2"),
                        "CoapSent": false,
                        "LastKnownIp": "192.0.2.11"
                    }
                }
            },
            "Putting": {
                "PuttingEnabled": true,
                "AutoStartPutting": false,
                "HideConsoleWindow": false,
                "PuttingPort": 9888,
                "LaunchBallTracker": false,
                "OnlyLaunchWhenPutting": false,
                "AutoHidePuttingWhenAutoLaunchDisabled": false,
                "KeepPuttingCamOnTop": false,
                "WebcamIndex": 2,
                "BallColor": "orange",
                "CamPreviewWidth": 640,
                "ExePath": "D:\\tracker.exe",
                "AdditionalExeArgs": "--extra",
                "HideExeLogs": false,
                "UseNativePutting": false,
                "NativePutting": {
                    "camera_index": 3,
                    "color_preset": "red",
                    "hsv_min": [1, 2, 3],
                    "hsv_max": [4, 5, 6],
                    "min_radius_px": 4.0,
                    "max_radius_px": 32.0,
                    "start_zone_x_min": 0.5,
                    "start_zone_x_max": 0.75,
                    "track_zone_x_min": 0.125,
                    "track_zone_x_max": 0.625,
                    "roi_y_min": 0.25,
                    "roi_y_max": 0.875,
                    "direction_right_to_left": false,
                    "flip_hla": true,
                    "pixels_per_meter": 512.0,
                    "speed_multiplier": 1.5,
                    "show_mask": true,
                    "send_without_pt_club": true
                }
            },
            "Video": {
                "AlignmentGateEnabled": true,
                "AutoDownloadShotVideos": false,
                "ReduceLiveVideo": true,
                "KeepAllShots": false,
                "MaxShotsToKeep": 12,
                "AutoResumeTiltStream": false,
                "AlignmentOverlayEnabled": false
            }
        })
    }

    /// Keeps the upgrade test complete: every setting the upgraded file has must
    /// come from the fixture, or nobody would notice if it got lost. Settings
    /// added after version 0 belong in the list of exceptions.
    #[test]
    fn flat_fixture_changes_every_setting() {
        const ADDED_LATER: &[&str] = &[
            "/ApplicationSettings/CheckPreviewUpdates",
            "/ApplicationSettings/MainWindow",
            "/Video/Replay",
            "/Video/Popup",
            "/Monitors/ActiveMonitor",
            "/Monitors/RapsodoModel",
            "/Monitors/RapsodoDetected",
            "/Monitors/SquareGolf",
            "/Monitors/Mlm2xPro",
            "/Putting/NativePutting/camera_width",
            "/Putting/NativePutting/camera_height",
            "/Putting/NativePutting/camera_fps",
            "/Putting/NativePutting/keep_frame_rate",
            "/Putting/NativePutting/camera_profiles",
            "/Putting/NativePutting/my_balls",
            "/Putting/NativePutting/save_replays",
            "/Putting/NativePutting/replay_quality",
            "/Video/AutoLoadShotHistory",
            "/Video/GroupShotsBySession",
            "/Video/AutoOpenShotReplay",
            // Off does not survive the upgrade, and on is the default.
            "/Video/AlignmentGateEnabled",
            "/Monitors/Mlm2Pro/WifiMode",
            "/Monitors/Mlm2Pro/BallType",
            // Added after version 0: the USB bridge choice defaults to TetherKit.
            "/Monitors/Mlm2Pro/UsbBridge",
            "/OpenConnect/SplitPackets",
            // Added after version 0: the four simulators whose split-packet
            // behaviour is not confirmed by their docs, as one object.
            "/OpenConnect/SplitPacketsBySimulator",
            // Added after version 0: the club-data wait switch.
            "/OpenConnect/WaitForClubData",
            // Added after version 0: the chooser window's place.
            "/OpenConnect/SimulatorWindow",
            // Added after version 0: the Last Shot window's settings.
            "/Video/LastShotOpenAtStart",
            "/Video/LastShotShowVideos",
            "/Video/LastShotVideo",
            "/Video/LastShotLoops",
            "/Video/LastShotWindow",
            // Added after version 0: the opt-in tablet page.
            "/Web/Enabled",
            "/Web/Port",
        ];
        fn unchanged(path: String, a: &Value, default: &Value, out: &mut Vec<String>) {
            match (a, default) {
                (Value::Object(a), Value::Object(default)) if !default.is_empty() => {
                    for (key, value) in a {
                        unchanged(format!("{path}/{key}"), value, &default[key], out);
                    }
                }
                _ if a == default => out.push(path),
                _ => {}
            }
        }
        let upgraded = read(&flat_settings_json().to_string());
        let mut left = Vec::new();
        unchanged(
            String::new(),
            &serde_json::to_value(upgraded).unwrap(),
            &serde_json::to_value(AppSettings::default()).unwrap(),
            &mut left,
        );
        left.retain(|path| !ADDED_LATER.iter().any(|added| path.starts_with(added)));
        assert!(left.is_empty(), "{left:?}");
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn assert_in_new_layout(path: &Path, key: &str) {
        let saved = read_json(path);
        assert_eq!(saved["SettingsVersion"], CURRENT_VERSION);
        assert!(!saved["Monitors"]["Mlm2Pro"][key].is_null(), "{key}");
        for old in ["NativeWifi", "WebApiSettings"] {
            assert!(saved[old].is_null(), "{old}");
        }
    }

    /// Files next to `path` whose name contains `tag`.
    fn siblings(path: &Path, tag: &str) -> Vec<PathBuf> {
        fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.file_name().unwrap().to_string_lossy().contains(tag))
            .collect()
    }

    #[test]
    fn flat_settings_file_migrates_without_losing_a_value() {
        let path = temp_settings_path("migrate");
        let flat = flat_settings_json();
        fs::write(&path, flat.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        assert_eq!(warning, None);
        assert_eq!(
            loaded.application_settings,
            ApplicationSettings {
                dark_theme: false,
                theme: AppTheme::Nordic,
                high_contrast: true,
                debug_console: true,
                rotate_log_on_startup: false,
                backup_log_on_rotate: true,
                log_level: LogLevel::Debug,
                ui_scale_percent: 120,
                check_preview_updates: false,
                main_window: WindowGeometry::default(),
            }
        );
        assert_eq!(
            loaded.open_connect,
            OpenConnectSettings {
                // Port 999 on a remote address is Infinite Tees, kept as it is.
                simulator: Simulator::InfiniteTees,
                auto_connect: false,
                tournament_mode: false,
                auto_start_gs_pro: true,
                skip_gs_pro_launcher: true,
                gs_pro_ip: "192.0.2.50".into(),
                gs_pro_port: 999,
                gs_pro_exe: r"D:\GSPro.exe".into(),
                enable_api_relay: true,
                api_relay_port: 1951,
                pretend_sgo: true,
                split_packets: true,
                // The old file has no such keys: they get the defaults, off.
                split_packets_by_simulator: Default::default(),
                wait_for_club_data: false,
                simulator_window: WindowGeometry::default(),
            }
        );
        assert_eq!(
            loaded.putting,
            PuttingSettings {
                putting_enabled: true,
                auto_start_putting: false,
                hide_console_window: false,
                putting_port: 9888,
                launch_ball_tracker: false,
                only_launch_when_putting: false,
                auto_hide_putting_when_auto_launch_disabled: false,
                keep_putting_cam_on_top: false,
                webcam_index: 2,
                ball_color: "orange".into(),
                cam_preview_width: 640,
                exe_path: r"D:\tracker.exe".into(),
                additional_exe_args: "--extra".into(),
                hide_exe_logs: false,
                use_native_putting: false,
                native_putting: NativePuttingConfig {
                    camera_index: 3,
                    camera_width: 0,
                    camera_height: 0,
                    camera_fps: 0,
                    keep_frame_rate: false,
                    camera_profiles: BTreeMap::new(),
                    color_preset: "red".into(),
                    my_balls: Vec::new(),
                    hsv_min: [1, 2, 3],
                    hsv_max: [4, 5, 6],
                    min_radius_px: 4.0,
                    max_radius_px: 32.0,
                    start_zone_x_min: 0.5,
                    start_zone_x_max: 0.75,
                    track_zone_x_min: 0.125,
                    track_zone_x_max: 0.625,
                    roi_y_min: 0.25,
                    roi_y_max: 0.875,
                    direction_right_to_left: false,
                    flip_hla: true,
                    pixels_per_meter: 512.0,
                    speed_multiplier: 1.5,
                    show_mask: true,
                    send_without_pt_club: true,
                    save_replays: true,
                    replay_quality: crate::putting_tracker::PuttingReplayQuality::High,
                },
            }
        );
        assert_eq!(
            loaded.video,
            VideoSettings {
                alignment_gate_enabled: true,
                auto_download_shot_videos: false,
                reduce_live_video: true,
                auto_load_shot_history: false,
                group_shots_by_session: true,
                auto_open_shot_replay: true,
                auto_resume_tilt_stream: false,
                alignment_overlay_enabled: false,
                ..VideoSettings::default()
            }
        );
        assert_eq!(
            loaded.launch_monitor,
            LaunchMonitorSettings {
                auto_start_launch_monitor: false,
                reconnect_interval: 25,
                auto_disarm: true,
                custom_export_path: "MyExport".into(),
            }
        );
        assert_eq!(loaded.monitors.active_monitor, LaunchMonitorKind::Mlm2Pro);
        assert_eq!(
            loaded.monitors.mlm2pro,
            Mlm2ProSettings {
                connection_mode: ConnectionMode::NativeWifi,
                bluetooth_device_name: "MLM2-TEST".into(),
                auto_wake: false,
                known_bluetooth_ids: vec!["test-id-1".into(), "test-id-2".into()],
                ball_type: Default::default(),
                native_wifi: NativeWifiSettings {
                    wifi_mode: WifiMode::LocalNetwork,
                    wifi_ssid: "SimNet".into(),
                    wifi_phrase: "wifi-pass".into(),
                    algo_mode: 2,
                    auto_provision_wifi: true,
                    link_cache: BTreeMap::from([
                        (
                            "SERIAL-1".to_string(),
                            LinkProfile {
                                comm_seed: "comm".into(),
                                exchange_blob: "dh".into(),
                                session_seed_a: "session".into(),
                                session_seed_b: "s2".into(),
                                coap_sent: true,
                                last_known_ip: "192.0.2.10".into(),
                            },
                        ),
                        (
                            "SERIAL-2".to_string(),
                            LinkProfile {
                                comm_seed: "comm-2".into(),
                                exchange_blob: "dh-2".into(),
                                session_seed_a: "session-2".into(),
                                session_seed_b: "value-2".into(),
                                coap_sent: false,
                                last_known_ip: "192.0.2.11".into(),
                            },
                        ),
                    ]),
                },
                web_api: WebApiSettings {
                    web_api_url: "https://example.invalid/".into(),
                    web_api_code: "code-1".into(),
                    web_api_user_id: 42,
                    web_api_expire_date: 1_900_000_000,
                    web_api_device_id: 7,
                },
                usb: UsbSettings::default(),
            }
        );

        // It was rewritten at once: every value in its new place, coded
        // values unchanged, and nothing else.
        let mut saved = read_json(&path);
        assert_eq!(saved["SettingsVersion"], CURRENT_VERSION);
        // Added after version 0, so the old file has nothing to compare with.
        let native_putting = saved["Putting"]["NativePutting"].as_object_mut().unwrap();
        for key in ["camera_width", "camera_height", "camera_fps"] {
            assert_eq!(native_putting.remove(key), Some(0.into()));
        }
        assert_eq!(
            native_putting.remove("camera_profiles"),
            Some(serde_json::json!({}))
        );
        assert_eq!(
            native_putting.remove("my_balls"),
            Some(serde_json::json!([]))
        );
        assert_eq!(
            native_putting.remove("keep_frame_rate"),
            Some(Value::Bool(false))
        );
        assert_eq!(
            native_putting.remove("save_replays"),
            Some(Value::Bool(true))
        );
        assert_eq!(native_putting.remove("replay_quality"), Some("high".into()));
        let dropped = [
            ("ApplicationSettings", "Accent"),
            ("LaunchMonitor", "UseBackupManager"),
            // Retired with automatic pruning: `shots/` is never auto-deleted.
            ("Video", "KeepAllShots"),
            ("Video", "MaxShotsToKeep"),
        ];
        for (section, values) in flat.as_object().unwrap() {
            for (key, value) in values.as_object().unwrap() {
                let found = [&saved[section][key], &saved["Monitors"]["Mlm2Pro"][key]];
                let expected = usize::from(!dropped.contains(&(section.as_str(), key.as_str())));
                let places = found.iter().filter(|v| !v.is_null()).count();
                assert_eq!(places, expected, "{section}.{key}");
                assert!(expected == 0 || found.contains(&value), "{section}.{key}");
            }
        }
        assert_eq!(saved["Monitors"]["ActiveMonitor"], "Mlm2Pro");
        assert_eq!(saved.as_object().unwrap().len(), 8, "{saved}");

        // The old file is kept, and the new one needs no further upgrade.
        let backups = siblings(&path, ".before-upgrade-");
        assert_eq!(backups.len(), 1);
        assert_eq!(read_json(&backups[0]), flat);
        let before = fs::read_to_string(&path).unwrap();
        assert_eq!(load_settings_with_warning(&path), (loaded, None));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(siblings(&path, ".before-upgrade-").len(), 1);
        cleanup(&path);
    }

    /// A version 2 file is copied aside byte for byte before the upgrade to
    /// version 3, and every value it carries survives the upgrade.
    #[test]
    fn a_version_two_file_is_backed_up_before_the_upgrade_and_keeps_its_values() {
        let path = temp_settings_path("v2");
        let json = serde_json::json!({
            "SettingsVersion": 2,
            "ApplicationSettings": { "DarkTheme": true, "HighContrast": true },
            "OpenConnect": { "GsProIp": "192.0.2.50", "GsProPort": 9210 },
            "Video": { "AutoDownloadShotVideos": false, "ReplayWaitForBoth": true },
            "Monitors": { "ActiveMonitor": "Mlm2Pro" },
        });
        fs::write(&path, json.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        assert_eq!(warning, None, "an upgrade is not a warning");
        // The values survived the upgrade...
        assert!(loaded.application_settings.dark_theme);
        assert!(loaded.application_settings.high_contrast);
        assert!(!loaded.video.auto_download_shot_videos);
        assert!(loaded.video.replay_wait_for_both);
        assert_eq!(loaded.open_connect.gs_pro_port, 9210);
        assert_eq!(loaded.open_connect.gs_pro_ip, "192.0.2.50");
        assert_eq!(loaded.monitors.active_monitor, LaunchMonitorKind::Mlm2Pro);
        // ...the copy was made before the rewrite, and holds the old file
        // with its version 2 stamp, not the upgraded one.
        let backups = siblings(&path, ".before-upgrade-");
        assert_eq!(backups.len(), 1, "the old file must be kept");
        assert_eq!(read_json(&backups[0]), json);
        assert_eq!(read_json(&backups[0])["SettingsVersion"], 2);
        // The upgrade added the version 3 key, and the file needs no more.
        let saved = read_json(&path);
        assert_eq!(saved["SettingsVersion"], CURRENT_VERSION);
        assert_eq!(saved["OpenConnect"]["Simulator"], "MuniGolf");
        let before = fs::read_to_string(&path).unwrap();
        assert_eq!(load_settings_with_warning(&path), (loaded, None));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(siblings(&path, ".before-upgrade-").len(), 1);
        cleanup(&path);
    }

    #[test]
    fn monitors_section_wins_and_gaps_are_filled_from_the_old_keys() {
        let path = temp_settings_path("conflict");
        let mut json = flat_settings_json();
        json["NativeWifi"]["WifiPassword"] = "typed-by-hand".into();
        json["Monitors"] = serde_json::json!({ "Mlm2Pro": {
            "WifiPassword": scramble_setting_value("new-pass").unwrap(),
            "AutoWake": false,
            "AlgoMode": null
        } });
        fs::write(&path, json.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        assert_eq!(warning, None);
        let mlm2pro = &loaded.monitors.mlm2pro;
        assert_eq!(mlm2pro.native_wifi.wifi_phrase, "new-pass");
        assert_eq!(mlm2pro.native_wifi.algo_mode, 2);
        assert_eq!(mlm2pro.known_bluetooth_ids.len(), 2);

        for file in siblings(&path, "Settings.json") {
            let on_disk = fs::read_to_string(&file).unwrap();
            assert!(!on_disk.contains("typed-by-hand"), "plain in {file:?}");
        }
        assert_eq!(load_settings_with_warning(&path), (loaded, None));
        cleanup(&path);
    }

    #[test]
    fn unknown_settings_are_dropped_and_do_not_reset_the_file() {
        let path = temp_settings_path("unknown");
        let mut json = flat_settings_json();
        json["SettingsVersion"] = (CURRENT_VERSION + 1).into();
        json["Later"] = serde_json::json!({ "A": 1 });
        json["Video"]["Later"] = 1.into();
        json["Monitors"] = serde_json::json!({
            "ActiveMonitor": "Future", "Future": { "Port": 1 }, "Mlm2Pro": { "AlgoMode": 2, "Later": 1 }
        });
        fs::write(&path, json.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        let warning = warning.expect("the user is told");
        assert!(warning.contains("newer version"), "{warning}");
        assert!(warning.contains("Monitors.ActiveMonitor"), "{warning}");
        assert_eq!(loaded.monitors.active_monitor, LaunchMonitorKind::Mlm2Pro);
        assert_eq!(loaded.monitors.mlm2pro.native_wifi.algo_mode, 2);
        assert!(loaded.video.reduce_live_video);
        assert!(!fs::read_to_string(&path).unwrap().contains("Later"));
        assert_eq!(siblings(&path, ".before-upgrade-").len(), 1);
        assert_eq!(
            load_settings_with_warning(&path),
            (loaded, None),
            "told once"
        );
        cleanup(&path);

        let nulls = r#"{"Monitors": null, "NativeWifi": null, "Video": null}"#;
        assert_eq!(read(nulls), AppSettings::default());
    }

    /// Every serial's values are upgraded, not just the first one's.
    #[test]
    fn plain_values_of_every_link_profile_serial_are_scrambled() {
        let path = temp_settings_path("bootstrap-serials");
        let creds = |n: u32| {
            serde_json::json!({
                "CommKey": format!("plain-comm-{n}"),
                "DhData": format!("plain-dh-{n}"),
                "SessionKey": format!("plain-session-{n}"),
                "SessionSecret": format!("plain-value-{n}"),
                "CoapSent": n == 2,
                "LastKnownIp": format!("192.0.2.{n}")
            })
        };
        let json = serde_json::json!({ "NativeWifi": { "KmsCache": {
            "SERIAL-1": creds(1), "SERIAL-2": creds(2), "SERIAL-3": creds(3)
        } } });
        fs::write(&path, json.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        assert_eq!(warning, None);
        let cache = &loaded.monitors.mlm2pro.native_wifi.link_cache;
        assert_eq!(cache.len(), 3);
        for n in 1..=3 {
            let creds = &cache[&format!("SERIAL-{n}")];
            assert_eq!(creds.comm_seed, format!("plain-comm-{n}"));
            assert_eq!(creds.exchange_blob, format!("plain-dh-{n}"));
            assert_eq!(creds.session_seed_a, format!("plain-session-{n}"));
            assert_eq!(creds.session_seed_b, format!("plain-value-{n}"));
            assert_eq!(creds.coap_sent, n == 2);
            assert_eq!(creds.last_known_ip, format!("192.0.2.{n}"));
        }
        assert!(!fs::read_to_string(&path).unwrap().contains("plain-"));
        assert_in_new_layout(&path, "KmsCache");
        assert_eq!(load_settings_with_warning(&path), (loaded, None));
        cleanup(&path);
    }

    #[test]
    fn a_null_or_unusable_setting_gets_its_default_and_leaves_the_others_alone() {
        let full = serde_json::to_value(read(&flat_settings_json().to_string())).unwrap();
        let defaults = serde_json::to_value(AppSettings::default()).unwrap();
        let mut pointers = Vec::new();
        for (section, values) in full.as_object().unwrap() {
            for (key, value) in values.as_object().unwrap() {
                if section == "Monitors" && value.is_object() {
                    let keys = value.as_object().unwrap().keys();
                    pointers.extend(keys.map(|k| format!("/Monitors/{key}/{k}")));
                } else {
                    pointers.push(format!("/{section}/{key}"));
                }
            }
        }
        assert!(pointers.len() > 50);
        for pointer in pointers {
            // Fits no setting but those that are numbers with a fraction.
            let fraction = ["TargetAngle", "Barometer", "Temperature"];
            let unusable = if fraction.iter().any(|key| pointer.ends_with(key)) {
                "x".into()
            } else {
                (-1e300).into()
            };
            for (bad, reported) in [(Value::Null, 0), (unusable, 1)] {
                let mut json = full.clone();
                json["SettingsVersion"] = CURRENT_VERSION.into();
                *json.pointer_mut(&pointer).unwrap() = bad.clone();
                let parsed = parse(json.as_object().unwrap().clone());
                let mut expected = full.clone();
                *expected.pointer_mut(&pointer).unwrap() =
                    defaults.pointer(&pointer).unwrap().clone();
                assert_eq!(
                    serde_json::to_value(parsed.settings).unwrap(),
                    expected,
                    "{pointer} = {bad}"
                );
                // Names of a theme, model and the like fall back silently.
                assert!(parsed.ignored.len() <= reported, "{pointer} = {bad}");
            }
        }
    }

    #[test]
    fn a_value_out_of_range_does_not_cost_the_link_data() {
        let path = temp_settings_path("range");
        let mut json = flat_settings_json();
        json["OpenConnect"]["GsProPort"] = 70_000.into();
        json["LaunchMonitor"]["ReconnectInterval"] = (-1).into();
        fs::write(&path, json.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        let warning = warning.expect("the user is told");
        for name in ["OpenConnect.GsProPort", "LaunchMonitor.ReconnectInterval"] {
            assert!(warning.contains(name), "{warning}");
        }
        assert_eq!(loaded.open_connect.gs_pro_port, 921);
        assert_eq!(loaded.open_connect.gs_pro_ip, "192.0.2.50");
        assert_eq!(loaded.launch_monitor.reconnect_interval, 10);
        assert_eq!(loaded.monitors.mlm2pro.web_api.web_api_code, "code-1");
        assert!(siblings(&path, ".corrupt-").is_empty());
        assert_eq!(
            load_settings_with_warning(&path),
            (loaded, None),
            "told once"
        );
        cleanup(&path);
    }

    #[test]
    fn restoring_defaults_keeps_link_data_and_known_devices() {
        let before = read(&flat_settings_json().to_string());
        let after = before.restored_defaults();
        let (old, new) = (&before.monitors.mlm2pro, &after.monitors.mlm2pro);
        assert_eq!(new.web_api, old.web_api);
        assert_eq!(new.native_wifi.link_cache, old.native_wifi.link_cache);
        assert_eq!(new.known_bluetooth_ids, old.known_bluetooth_ids);
        assert_eq!(new.connection_mode, ConnectionMode::ThirdPartyBle);
        assert_eq!(new.native_wifi.wifi_phrase, "");
        assert_eq!(after.open_connect, OpenConnectSettings::default());
    }

    #[test]
    fn exported_settings_can_be_read_back() {
        let dir = std::env::temp_dir().join(format!("settings-export-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("export.json");
        let mut settings = AppSettings::default();
        settings.open_connect.gs_pro_port = 1234;
        settings.monitors.mlm2pro.native_wifi.wifi_phrase = "dummy".into();
        settings.monitors.sgo.ball_window.scale = 1.5;
        save_settings(&path, &settings).unwrap();
        let exported = fs::read_to_string(&path).unwrap();
        assert!(!exported.contains("dummy"));
        assert_eq!(read_exported_settings(&path).unwrap(), (settings, None));

        for other in ["", "[]", "{}", r#"{"name": "x"}"#, r#"{"OpenConnect": 5}"#] {
            fs::write(&path, other).unwrap();
            assert!(read_exported_settings(&path).is_err(), "{other}");
            assert_eq!(fs::read_to_string(&path).unwrap(), other, "left alone");
        }
        assert!(read_exported_settings(&dir.join("missing.json")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_settings_file_is_backed_up_before_reset() {
        let path = temp_settings_path("corrupt-backup");
        fs::write(&path, "{ invalid json !!!").unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        assert_eq!(loaded, AppSettings::default());
        assert!(warning.is_some(), "must surface warning on corrupt JSON");

        let dir = path.parent().unwrap();
        let backups: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("Settings.json.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "expected corrupt backup file");
        assert_eq!(
            fs::read_to_string(dir.join(&backups[0])).unwrap(),
            "{ invalid json !!!"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn macos_app_bundle_dir_detection() {
        assert!(is_macos_app_bundle_dir(Path::new(
            "/Applications/MLM2PRO-BT-APP.app/Contents/MacOS"
        )));
        assert!(!is_macos_app_bundle_dir(Path::new("/home/user/mlm2pro")));
    }

    #[test]
    fn ui_scale_clamps_to_the_safe_range() {
        let mut settings = ApplicationSettings::default();
        assert_eq!(settings.clamped_ui_scale_percent(), 100);
        for (raw, clamped) in [
            (0u32, 70u32),
            (69, 70),
            (70, 70),
            (100, 100),
            (199, 199),
            (200, 200),
            (201, 200),
            (u32::MAX, 200),
        ] {
            settings.ui_scale_percent = raw;
            assert_eq!(settings.clamped_ui_scale_percent(), clamped, "raw={raw}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn save_settings_fails_loudly_on_unwritable_dir() {
        // Fault injection: a read-only data dir must surface an error instead
        // of silently dropping the save (scramble-failure semantics are fatal).
        use std::os::unix::fs::PermissionsExt;
        let path = temp_settings_path("unwritable");
        let ro_dir = path.parent().unwrap().join("ro");
        fs::create_dir_all(&ro_dir).expect("create ro dir");
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod ro dir");
        // Root (or CAP_DAC_OVERRIDE, as in many CI containers) ignores mode
        // bits, so the fault cannot be injected there.
        let probe = ro_dir.join("probe");
        if fs::write(&probe, b"").is_ok() {
            eprintln!("skipped: this user can write to read-only directories");
            let _ = fs::remove_dir_all(&ro_dir);
            cleanup(&path);
            return;
        }
        let ro_path = ro_dir.join("Settings.json");

        let result = save_settings(&ro_path, &AppSettings::default());
        assert!(result.is_err(), "save into a read-only dir must fail");
        assert!(!ro_path.exists(), "no partial file may be left behind");

        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).expect("restore ro dir");
        let _ = fs::remove_dir(&ro_dir);
        cleanup(&path);
    }

    /// Every JSON path the Settings page reads or writes: the restore
    /// buttons, the typed boxes and the window-place groups, with a value
    /// that is valid and differs from the default.
    fn page_paths() -> Vec<(&'static str, Value)> {
        let default = settings_document(&AppSettings::default());
        let place = |pointer: &str| {
            let mut value = default.pointer(pointer).unwrap().clone();
            value["Scale"] = (1.75_f64).into();
            value
        };
        vec![
            // Application.
            ("/ApplicationSettings/Theme", "Nordic".into()),
            ("/ApplicationSettings/DarkTheme", false.into()),
            ("/ApplicationSettings/HighContrast", true.into()),
            ("/ApplicationSettings/UiScalePercent", (101_u32).into()),
            // Debug.
            ("/ApplicationSettings/LogLevel", "Trace".into()),
            (
                "/ApplicationSettings/RotateLogOnStartup",
                false.into(),
            ),
            (
                "/ApplicationSettings/BackupLogOnRotate",
                true.into(),
            ),
            // Simulator.
            ("/OpenConnect/Simulator", "PureplayConnect".into()),
            ("/OpenConnect/AutoConnect", false.into()),
            ("/OpenConnect/TournamentMode", false.into()),
            ("/OpenConnect/AutoStartGsPro", true.into()),
            ("/OpenConnect/SkipGsProLauncher", true.into()),
            ("/OpenConnect/SplitPackets", false.into()),
            (
                "/OpenConnect/SplitPacketsBySimulator/InfiniteTees",
                true.into(),
            ),
            (
                "/OpenConnect/SplitPacketsBySimulator/MuniGolf",
                true.into(),
            ),
            (
                "/OpenConnect/SplitPacketsBySimulator/MaxBogey",
                true.into(),
            ),
            (
                "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect",
                true.into(),
            ),
            ("/OpenConnect/WaitForClubData", true.into()),
            ("/OpenConnect/EnableApiRelay", true.into()),
            ("/OpenConnect/GsProIp", "192.0.2.55".into()),
            ("/OpenConnect/GsProPort", (922_u16).into()),
            ("/OpenConnect/ApiRelayPort", (952_u16).into()),
            ("/OpenConnect/GsProExe", "typed.exe".into()),
            // Launch monitor.
            ("/LaunchMonitor/AutoStartLaunchMonitor", false.into()),
            ("/LaunchMonitor/AutoDisarm", true.into()),
            ("/LaunchMonitor/ReconnectInterval", (11_u64).into()),
            ("/LaunchMonitor/CustomExportPath", "Mine".into()),
            // MLM2PRO.
            ("/Monitors/Mlm2Pro/AutoWake", false.into()),
            ("/Monitors/Mlm2Pro/BallType", "ProV1".into()),
            ("/Monitors/Mlm2Pro/AutoProvisionWifi", true.into()),
            ("/Monitors/Mlm2Pro/WifiSsid", "HomeNet".into()),
            ("/Monitors/Mlm2Pro/WifiPassword", "typed-pass".into()),
            // Square Golf.
            ("/Monitors/SquareGolf/SpinSource", "Calculated".into()),
            (
                "/Monitors/SquareGolf/SendClubSelection",
                false.into(),
            ),
            (
                "/Monitors/SquareGolf/DiscardShotsWithoutSpin",
                true.into(),
            ),
            (
                "/Monitors/SquareGolf/ShowBallPosition",
                false.into(),
            ),
            ("/Monitors/SquareGolf/BallWindow", place("/Monitors/SquareGolf/BallWindow")),
            (
                "/Monitors/SquareGolf/AlignmentWindow",
                place("/Monitors/SquareGolf/AlignmentWindow"),
            ),
            // MLM2XPRO.
            ("/Monitors/Mlm2xPro/BallType", "Range".into()),
            (
                "/Monitors/Mlm2xPro/SendClubSelection",
                false.into(),
            ),
            ("/Monitors/Mlm2xPro/DeviceNameFilter", "mine".into()),
            ("/Monitors/Mlm2xPro/Barometer", (1014.25_f64).into()),
            ("/Monitors/Mlm2xPro/Temperature", (22.0_f64).into()),
            ("/Monitors/Mlm2xPro/SleepSeconds", (1_u32).into()),
            ("/Monitors/Mlm2xPro/TurnOffSeconds", (1_u32).into()),
            // Putting.
            ("/Putting/PuttingEnabled", true.into()),
            ("/Putting/UseNativePutting", false.into()),
            ("/Putting/OnlyLaunchWhenPutting", false.into()),
            ("/Putting/HideConsoleWindow", false.into()),
            (
                "/Putting/AutoHidePuttingWhenAutoLaunchDisabled",
                false.into(),
            ),
            ("/Putting/KeepPuttingCamOnTop", false.into()),
            ("/Putting/HideExeLogs", false.into()),
            ("/Putting/BallColor", "orange".into()),
            ("/Putting/ExePath", "tracker.exe".into()),
            ("/Putting/AdditionalExeArgs", "--fast".into()),
            // Video, alignment, replay and popup.
            ("/Video/AlignmentGateEnabled", false.into()),
            ("/Video/AutoResumeTiltStream", false.into()),
            ("/Video/AutoDownloadShotVideos", false.into()),
            ("/Video/AutoOpenShotReplay", false.into()),
            ("/Video/AutoLoadShotHistory", true.into()),
            ("/Video/GroupShotsBySession", false.into()),
            ("/Video/ReduceLiveVideo", true.into()),
            ("/Video/ReplayAsPopup", true.into()),
            ("/Video/ReplayWaitForBoth", true.into()),
            ("/Video/ReplayView", "Angle1".into()),
            ("/Video/PopupView", "Angle2".into()),
            ("/Video/PopupLayout", "Stacked".into()),
            ("/Video/PopupLingerSecs", (4_u32).into()),
            ("/Video/PopupWindow", place("/Video/PopupWindow")),
        ]
    }

    /// Leaf paths where `before` and `after` differ, without the Undo bar's
    /// ignore list: the test must see every change.
    fn differences(before: &Value, after: &Value, path: &str, out: &mut Vec<String>) {
        match (before, after) {
            (Value::Object(a), Value::Object(b)) => {
                for (key, av) in a {
                    differences(
                        av,
                        b.get(key).unwrap_or(&Value::Null),
                        &format!("{path}/{key}"),
                        out,
                    );
                }
            }
            (a, b) if a != b => out.push(path.to_string()),
            _ => {}
        }
    }

    /// Every path the page uses round-trips through serialization and
    /// [`parse`]: the value comes back, and nothing else changes.
    #[test]
    fn every_page_path_round_trips_alone() {
        let default = AppSettings::default();
        let before = settings_document(&default);
        for (pointer, value) in page_paths() {
            assert!(
                read_path(&before, pointer).is_some(),
                "{pointer}: not a path of the settings"
            );
            let after = write_path(&default, pointer, &value)
                .unwrap_or_else(|| panic!("{pointer}: write_path refused {value}"));
            let after_json = settings_document(&after);
            assert_eq!(
                read_path(&after_json, pointer),
                Some(&value),
                "{pointer}: value did not come back"
            );
            let mut changed = Vec::new();
            differences(&before, &after_json, "", &mut changed);
            let outside: Vec<_> = changed
                .iter()
                .filter(|path| !path.starts_with(pointer))
                .cloned()
                .collect();
            assert!(outside.is_empty(), "{pointer} also changed {outside:?}");
        }
    }

    /// The cache serializes once per settings Arc, and the defaults once.
    #[test]
    fn json_cache_follows_the_settings_arc() {
        let mut cache = SettingsJsonCache::default();
        let first = Arc::new(AppSettings::default());
        let live: *const Value = cache.live(&first);
        assert_eq!(unsafe { &*live }, SettingsJsonCache::defaults());
        // The same Arc: the very same value, not serialized again.
        assert_eq!(cache.live(&first) as *const Value, live);

        let mut changed = (*first).clone();
        changed.application_settings.ui_scale_percent = 137;
        let second = Arc::new(changed);
        assert_ne!(cache.live(&second), SettingsJsonCache::defaults());
        // ... and back to the first Arc.
        assert_eq!(cache.live(&first), SettingsJsonCache::defaults());
    }

    /// The Undo diff skips window places, link data and the switches, and
    /// counts an array as one value.
    #[test]
    fn undo_diff_skips_what_the_drivers_and_windows_write() {
        let mut before = AppSettings::default();
        before.video.popup_linger_secs = 9;
        before.monitors.mlm2pro.native_wifi.link_cache.insert(
            "SERIAL".into(),
            LinkProfile {
                comm_seed: "x".into(),
                ..LinkProfile::default()
            },
        );
        before.monitors.sgo.ball_window.scale = 2.0;
        before.monitors.active_monitor = LaunchMonitorKind::Sgo;
        let mut after = before.clone();
        after.video.popup_linger_secs = 3;
        after.monitors.mlm2pro.native_wifi.link_cache.insert(
            "SERIAL".into(),
            LinkProfile {
                comm_seed: "y".into(),
                ..LinkProfile::default()
            },
        );
        after.monitors.sgo.ball_window.scale = 1.0;
        after.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
        after.monitors.mlm2pro.known_bluetooth_ids = vec!["id".into()];

        let diff = undo_diff(
            &settings_document(&before),
            &settings_document(&after),
        );
        let paths: Vec<_> = diff.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, ["/Video/PopupLingerSecs"]);
        assert_eq!(diff[0].1, serde_json::json!(9));
    }

    /// The Undo bar ignores the Wi-Fi mode switch — undoing it would
    /// disconnect the unit without asking — and covers the popup's place,
    /// which the page and its restore button set (A.10).
    #[test]
    fn undo_ignores_the_wifi_mode_switch_and_covers_the_popup_place() {
        let mut before = settings_document(&AppSettings::default());
        before["Monitors"]["Mlm2Pro"]["WifiMode"] = serde_json::json!("DirectAp");
        before["Video"]["PopupWindow"]["Scale"] = serde_json::json!(2.0);
        let after = settings_document(&AppSettings::default());
        let diff = undo_diff(&before, &after);
        let paths: Vec<&str> = diff.iter().map(|(path, _)| path.as_str()).collect();
        assert!(
            paths.iter().any(|p| p.starts_with("/Video/PopupWindow")),
            "the popup's place is undoable: {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.starts_with("/Monitors/Mlm2Pro/WifiMode")),
            "the switch stays out of the Undo bar: {paths:?}"
        );
    }

    #[test]
    fn ball_defaults_to_the_bundled_callaway_and_a_saved_choice_survives() {
        // No BallType key at all: the ball the unit came with.
        let settings = read(r#"{"Monitors":{"Mlm2Pro":{"ConnectionMode":"Usb"}}}"#);
        assert_eq!(
            settings.monitors.mlm2pro.ball_type,
            crate::launch_monitor::mlm2pro::settings::BallType::ChromeSoftX
        );

        // A saved other choice survives a restart.
        let path = temp_settings_path("ball");
        let mut saved = AppSettings::default();
        saved.monitors.mlm2pro.ball_type = crate::launch_monitor::mlm2pro::settings::BallType::ProV1;
        save_settings(&path, &saved).expect("save");
        let back = load_settings(&path);
        assert_eq!(
            back.monitors.mlm2pro.ball_type,
            crate::launch_monitor::mlm2pro::settings::BallType::ProV1
        );
        cleanup(&path);
    }

    /// The XPRO's mode switch and its link cache are ignored by the Undo bar
    /// exactly like the MLM2PRO's; its ordinary options stay covered.
    #[test]
    fn undo_ignores_the_xpro_mode_switch_and_link_cache() {
        use crate::launch_monitor::mlm::mlm2xpro::mode::ConnectionMode;
        use crate::launch_monitor::mlm::mlm2xpro::settings::BallType;
        let mut before = AppSettings::default();
        before.monitors.mlm2xpro.connection_mode = ConnectionMode::Wifi;
        before.monitors.mlm2xpro.ball_type = BallType::Range;
        before.monitors.mlm2xpro.link_cache.insert(
            "SERIAL".into(),
            LinkProfile {
                comm_seed: "x".into(),
                ..LinkProfile::default()
            },
        );
        let mut after = before.clone();
        after.monitors.mlm2xpro.connection_mode = ConnectionMode::Usb;
        after.monitors.mlm2xpro.ball_type = BallType::Premium;
        after.monitors.mlm2xpro.link_cache.insert(
            "SERIAL".into(),
            LinkProfile {
                comm_seed: "y".into(),
                ..LinkProfile::default()
            },
        );
        let diff = undo_diff(&settings_document(&before), &settings_document(&after));
        let paths: Vec<_> = diff.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, ["/Monitors/Mlm2xPro/BallType"]);
    }

    /// The Undo bar names the XPRO rows the way the page does.
    #[test]
    fn the_xpro_rows_have_their_labels() {
        assert_eq!(setting_label("/Monitors/Mlm2xPro/ConnectionMode"), "Connection Mode");
        assert_eq!(setting_label("/Monitors/Mlm2xPro/WifiSsid"), "Wi-Fi Network Name");
        assert_eq!(setting_label("/Monitors/Mlm2xPro/WifiPassword"), "Wi-Fi Password");
    }
}
