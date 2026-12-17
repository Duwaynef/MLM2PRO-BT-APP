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
use crate::settings_upgrade::{upgrade, version, CURRENT_VERSION};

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
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct OpenConnectSettings {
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
    /// [`Self::sends_split_packets`].
    pub split_packets: bool,
}

impl OpenConnectSettings {
    /// Only GSPro is known to put two packets with the same shot number
    /// together. It is recognized by its port. Packets in the SGO format
    /// always claim to contain both, so they cannot be split.
    pub fn supports_split_packets(&self) -> bool {
        self.gs_pro_port == GSPRO_PORT && !self.pretend_sgo
    }

    /// Whether to split the shots for the simulator on `connected_port`, which is
    /// not always the one from the settings.
    pub fn sends_split_packets(&self, connected_port: Option<u16>) -> bool {
        self.split_packets
            && !self.pretend_sgo
            && connected_port.unwrap_or(self.gs_pro_port) == GSPRO_PORT
    }
}

impl Default for OpenConnectSettings {
    fn default() -> Self {
        Self {
            auto_start_gs_pro: false,
            skip_gs_pro_launcher: false,
            gs_pro_ip: "127.0.0.1".to_string(),
            gs_pro_port: GSPRO_PORT,
            gs_pro_exe: default_gspro_exe(),
            enable_api_relay: false,
            api_relay_port: 951,
            pretend_sgo: false,
            split_packets: true,
        }
    }
}

/// Also used by Pureplay.
const GSPRO_PORT: u16 = 921;
const INFINITE_TEES_PORT: u16 = 999;
const MUNI_GOLF_PORT: u16 = 9210;
/// Where simulators listen unless the user changed it there.
pub const SIMULATOR_PORTS: [u16; 3] = [GSPRO_PORT, INFINITE_TEES_PORT, MUNI_GOLF_PORT];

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

/// Which launch monitor is in use, and the settings of each one.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct MonitorsSettings {
    pub active_monitor: LaunchMonitorKind,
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
        self.mlm2pro.merge_draft(&draft.mlm2pro);
        self.sgo.merge_draft(&draft.sgo);
        self.mlm2xpro.merge_draft(&draft.mlm2xpro);
    }

    /// Defaults, except for link data and known devices.
    fn restored_defaults(&self) -> Self {
        Self {
            mlm2pro: self.mlm2pro.restored_defaults(),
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
    /// Decode frame rate handed to the `ffmpeg` subprocess.
    pub video_fps: u32,
    /// Decode width handed to the `ffmpeg` subprocess.
    pub video_width: u32,
    /// Decode height handed to the `ffmpeg` subprocess.
    pub video_height: u32,
    /// List the shots of earlier sessions when the app starts.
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
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            alignment_gate_enabled: true,
            auto_download_shot_videos: true,
            video_fps: 15,
            video_width: 640,
            video_height: 360,
            auto_load_shot_history: true,
            group_shots_by_session: true,
            auto_open_shot_replay: true,
            auto_resume_tilt_stream: true,
            alignment_overlay_enabled: true,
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
    pub monitors: MonitorsSettings,
}

impl AppSettings {
    pub fn apply_gspro_preset(&mut self) {
        self.open_connect.gs_pro_port = GSPRO_PORT;
        self.open_connect.gs_pro_exe = default_gspro_exe();
    }

    pub fn apply_infinite_tees_preset(&mut self) {
        self.open_connect.gs_pro_port = INFINITE_TEES_PORT;
    }

    pub fn apply_muni_golf_preset(&mut self) {
        self.open_connect.gs_pro_port = MUNI_GOLF_PORT;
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
    let settings = AppSettings {
        application_settings: section(&mut document, "", "ApplicationSettings", &mut ignored),
        open_connect: section(&mut document, "", "OpenConnect", &mut ignored),
        launch_monitor: section(&mut document, "", "LaunchMonitor", &mut ignored),
        putting: section(&mut document, "", "Putting", &mut ignored),
        video: section(&mut document, "", "Video", &mut ignored),
        monitors: MonitorsSettings {
            active_monitor,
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
                let had_plaintext = parsed.settings.monitors.mlm2pro.unscramble_coded_values();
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
    let file = SettingsFile {
        settings_version: CURRENT_VERSION,
        settings: &prepared,
    };
    let json = serde_json::to_string_pretty(&file).context("failed to serialize settings")?;
    write_file_atomic(path, json.as_bytes(), true).context("failed to write Settings.json")?;
    Ok(())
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

        let parsed = read(&json);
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

    #[test]
    fn packets_are_only_split_for_gspro() {
        let mut oc = OpenConnectSettings::default();
        assert!(oc.supports_split_packets() && oc.sends_split_packets(None));
        assert!(oc.sends_split_packets(Some(GSPRO_PORT)));
        assert!(!oc.sends_split_packets(Some(INFINITE_TEES_PORT)), "found there");
        oc.gs_pro_port = MUNI_GOLF_PORT;
        assert!(!oc.supports_split_packets() && !oc.sends_split_packets(None));
        assert!(oc.sends_split_packets(Some(GSPRO_PORT)), "found there");
        oc.gs_pro_port = GSPRO_PORT;
        oc.split_packets = false;
        assert!(oc.supports_split_packets() && !oc.sends_split_packets(None));
        oc.split_packets = true;
        oc.pretend_sgo = true;
        assert!(!oc.supports_split_packets() && !oc.sends_split_packets(None));
    }

    #[test]
    fn presets_update_expected_fields() {
        let mut settings = AppSettings::default();
        settings.apply_infinite_tees_preset();
        assert_eq!(settings.open_connect.gs_pro_port, 999);
        settings.apply_muni_golf_preset();
        assert_eq!(settings.open_connect.gs_pro_port, 9210);
        settings.apply_gspro_preset();
        assert_eq!(settings.open_connect.gs_pro_port, 921);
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
        assert_eq!(legacy.video.video_fps, 24);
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
                "VideoFps": 24,
                "VideoWidth": 1280,
                "VideoHeight": 720,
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
            "/Monitors/ActiveMonitor",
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
            // Added after version 0: the USB bridge choice defaults to TetherKit.
            "/Monitors/Mlm2Pro/UsbBridge",
            "/OpenConnect/SplitPackets",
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
            }
        );
        assert_eq!(
            loaded.open_connect,
            OpenConnectSettings {
                auto_start_gs_pro: true,
                skip_gs_pro_launcher: true,
                gs_pro_ip: "192.0.2.50".into(),
                gs_pro_port: 999,
                gs_pro_exe: r"D:\GSPro.exe".into(),
                enable_api_relay: true,
                api_relay_port: 1951,
                pretend_sgo: true,
                split_packets: true,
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
                video_fps: 24,
                video_width: 1280,
                video_height: 720,
                auto_load_shot_history: true,
                group_shots_by_session: true,
                auto_open_shot_replay: true,
                auto_resume_tilt_stream: false,
                alignment_overlay_enabled: false,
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
        assert_eq!(saved.as_object().unwrap().len(), 7, "{saved}");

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
        assert_eq!(loaded.video.video_fps, 24);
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
}
