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
use serde::{Deserialize, Deserializer, Serialize, Serializer};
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
use crate::settings_upgrade::{upgrade, version, CURRENT_VERSION, VERSION_KEY};
use crate::transform;
use crate::ui::replay_player::ReplayAngle;
use crate::ui::window_place::{SavedPlace, WindowGeometry};
use std::sync::{Arc, OnceLock};

const MIN_UI_SCALE_PERCENT: u32 = 70;
const MAX_UI_SCALE_PERCENT: u32 = 200;
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A program path as the user meant it: surrounding whitespace and one
/// matching pair of surrounding double (or single) quotes removed (Windows'
/// "Copy as path" puts the quotes in). A path with an inner quote, or none,
/// is left as it is. The one helper every load, check, launch and save of a
/// program path goes through.
#[must_use]
pub fn clean_program_path(path: &str) -> String {
    let trimmed = path.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = trimmed
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            // Only one pair, and only when nothing inside is a quote again.
            if !inner.contains(quote) {
                return inner.trim().to_string();
            }
        }
    }
    trimmed.to_string()
}

/// `deserialize_null_default` for a program path, cleaned on load.
fn deserialize_program_path<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let path: String = deserialize_null_default(deserializer)?;
    Ok(clean_program_path(&path))
}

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

/// A name only a newer version knows gets the default instead of resetting the
/// whole settings file.
pub(crate) fn known_or_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(raw).unwrap_or_default())
}

fn default_true() -> bool {
    true
}

/// Color theme. Every built-in theme has a dark and a light variant, selected
/// by [`ApplicationSettings::dark_theme`]. The three `Custom` variants pick a
/// custom theme slot ([`ApplicationSettings::custom_themes`]); a custom theme
/// is one colour set whose dark or light form follows its background's
/// luminance, so `dark_theme` does not apply to it.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub enum AppTheme {
    #[default]
    Default,
    Fairway,
    Sunset,
    Crimson,
    /// Renamed from "Nordic"; its colours are the MIT-licensed Nord palette,
    /// credited in `licenses/THIRD_PARTY_NOTICES.md`. Saved "Nordic" upgrades to it.
    Glacier,
    Midnight,
    Graphite,
    Sand,
    Orchid,
    /// The first custom theme slot. Stored as "Custom1"; the name shown is
    /// the slot's own, which the user can rename.
    Custom1,
    /// The second custom theme slot, stored as "Custom2".
    Custom2,
    /// The third custom theme slot, stored as "Custom3".
    Custom3,
}

impl AppTheme {
    /// The built-in themes, in the order the UI offers them. The custom slots
    /// are not in this list: they are offered after it, named by their slot.
    pub const ALL: [Self; 9] = [
        Self::Default,
        Self::Fairway,
        Self::Sunset,
        Self::Crimson,
        Self::Glacier,
        Self::Midnight,
        Self::Graphite,
        Self::Sand,
        Self::Orchid,
    ];

    /// The custom slot (0..=2) this theme selects, or `None` for a built-in.
    pub fn custom_slot(self) -> Option<usize> {
        match self {
            Self::Custom1 => Some(0),
            Self::Custom2 => Some(1),
            Self::Custom3 => Some(2),
            _ => None,
        }
    }

    /// Whether this is a built-in theme rather than a custom slot.
    pub fn is_builtin(self) -> bool {
        self.custom_slot().is_none()
    }

    /// Name stored in `Settings.json` (and the fallback label). The custom
    /// slots show their slot's own name instead, via
    /// [`ApplicationSettings::theme_display_name`].
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Fairway => "Fairway",
            Self::Sunset => "Sunset",
            Self::Crimson => "Crimson",
            Self::Glacier => "Glacier",
            Self::Midnight => "Midnight",
            Self::Graphite => "Graphite",
            Self::Sand => "Sand",
            Self::Orchid => "Orchid",
            Self::Custom1 => "Custom1",
            Self::Custom2 => "Custom2",
            Self::Custom3 => "Custom3",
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
                let name = name.trim();
                Self::ALL
                    .into_iter()
                    // The custom slots load by their stored name too; the
                    // slot itself is looked up by `custom_slot`.
                    .chain([Self::Custom1, Self::Custom2, Self::Custom3])
                    .find(|t| t.name().eq_ignore_ascii_case(name))
            })
            .unwrap_or_default())
    }
}

/// The look of the desktop UI's shapes: corner radii, border weight, padding
/// and surface contrast. Colours stay the theme's; a style only reshapes them
/// (see `ui::theme::StyleTokens`). A null, unknown or malformed name loads as
/// the default instead of failing the file.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq, Hash)]
pub enum DesignStyle {
    #[default]
    LiquidSlate,
    NordicPrecision,
    TourBroadcast,
    ObsidianGlass,
    SoftStudio,
    TacticalPro,
}

impl DesignStyle {
    pub const ALL: [Self; 6] = [
        Self::LiquidSlate,
        Self::NordicPrecision,
        Self::TourBroadcast,
        Self::ObsidianGlass,
        Self::SoftStudio,
        Self::TacticalPro,
    ];

    /// The name stored in `Settings.json`.
    pub fn name(self) -> &'static str {
        match self {
            Self::LiquidSlate => "LiquidSlate",
            Self::NordicPrecision => "NordicPrecision",
            Self::TourBroadcast => "TourBroadcast",
            Self::ObsidianGlass => "ObsidianGlass",
            Self::SoftStudio => "SoftStudio",
            Self::TacticalPro => "TacticalPro",
        }
    }

    /// The name the Settings page shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::LiquidSlate => "Liquid Slate",
            Self::NordicPrecision => "Nordic Precision",
            Self::TourBroadcast => "Tour Broadcast",
            Self::ObsidianGlass => "Obsidian Glass",
            Self::SoftStudio => "Soft Studio",
            Self::TacticalPro => "Tactical Pro",
        }
    }
}

impl<'de> Deserialize<'de> for DesignStyle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(raw
            .as_str()
            .and_then(|name| {
                let name = name.trim();
                Self::ALL
                    .into_iter()
                    .find(|s| s.name().eq_ignore_ascii_case(name))
            })
            .unwrap_or_default())
    }
}

/// How the desktop's pages are arranged: Classic, Cockpit Command, Canvas
/// Studio or Range HUD (all four are drawn).
/// Unknown values load as the default.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq, Hash)]
pub enum UiLayout {
    #[default]
    Classic,
    Cockpit,
    Canvas,
    RangeHud,
}

impl UiLayout {
    pub const ALL: [Self; 4] = [Self::Classic, Self::Cockpit, Self::Canvas, Self::RangeHud];

    /// The name stored in `Settings.json`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Cockpit => "Cockpit",
            Self::Canvas => "Canvas",
            Self::RangeHud => "RangeHud",
        }
    }

    /// The name the Settings page shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Cockpit => "Cockpit Command",
            Self::Canvas => "Canvas Studio",
            Self::RangeHud => "Range HUD",
        }
    }
}

impl<'de> Deserialize<'de> for UiLayout {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(raw
            .as_str()
            .and_then(|name| {
                let name = name.trim();
                Self::ALL
                    .into_iter()
                    .find(|s| s.name().eq_ignore_ascii_case(name))
            })
            .unwrap_or_default())
    }
}

/// The longest a custom theme name can be. A longer name never widens a row:
/// every place that shows one truncates it, and the Settings page refuses a
/// longer typed one.
pub const MAX_CUSTOM_THEME_NAME: usize = 32;

/// The built-in variant a custom theme slot was copied from. "Reset to the
/// copied theme" and the tolerant load's colour fallback both start here.
/// Stored as `{"Theme": "Fairway", "Dark": true}`; a theme that is not a
/// built-in, a malformed value or a missing one all fall back to Default dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CopiedVariant {
    pub theme: AppTheme,
    pub dark: bool,
}

impl Default for CopiedVariant {
    fn default() -> Self {
        Self {
            theme: AppTheme::Default,
            dark: true,
        }
    }
}

impl<'de> Deserialize<'de> for CopiedVariant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let theme = raw
            .get("Theme")
            .and_then(Value::as_str)
            .and_then(|name| {
                AppTheme::ALL
                    .into_iter()
                    .find(|t| t.name().eq_ignore_ascii_case(name.trim()))
            })
            .unwrap_or_default();
        let dark = raw.get("Dark").and_then(Value::as_bool).unwrap_or(true);
        Ok(Self { theme, dark })
    }
}

/// A custom theme's eight colours as stored text, each `#rrggbb`. A colour
/// that is missing, of the wrong type or not hex is unusable, and falls back
/// to the copied variant's own colour alone — never the whole theme, never
/// the rest of the file. [`crate::ui::theme::BaseColors::from_stored`] does
/// the parsing; stored here as text so a damaged value survives a round trip
/// until the user edits the slot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CustomColors {
    #[serde(default, deserialize_with = "lenient_text")]
    pub background: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub card: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub text: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub secondary: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub accent: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub good: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub warning: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub error: String,
}

/// A string field that never fails: anything that is not a string is empty,
/// which the readers treat as absent (and fall back on).
fn lenient_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        Value::String(text) => text,
        _ => String::new(),
    })
}

/// One custom theme slot: a name, the built-in variant it was copied from and
/// its eight colours. Dark or light is not stored — it follows the background
/// colour's luminance. Slots are created by copying a built-in; the defaults
/// are copies of Default (dark), so a fresh file's slots are harmless until
/// the user picks one.
///
/// Loading never fails on a slot: a name that is not a string loses itself, a
/// colour that is not hex falls back to the copied variant's own (see
/// [`BaseColors::from_stored`](crate::ui::theme::BaseColors::from_stored)),
/// and the slot list is padded or cut to three by
/// [`ApplicationSettings::normalize_custom_themes`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CustomTheme {
    pub name: String,
    pub copied: CopiedVariant,
    pub colors: CustomColors,
}

impl<'de> Deserialize<'de> for CustomTheme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let field = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
        Ok(Self {
            name: raw
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            copied: serde_json::from_value(field("Copied")).unwrap_or_default(),
            colors: serde_json::from_value(field("Colors")).unwrap_or_default(),
        })
    }
}

/// The name a slot shows before it has one of its own.
pub fn custom_theme_default_name(slot: usize) -> String {
    format!("Custom {}", slot + 1)
}

impl CustomTheme {
    /// The default slot `slot`: named, and a copy of Default (dark).
    pub fn default_with_slot(slot: usize) -> Self {
        let mut theme = Self {
            name: custom_theme_default_name(slot),
            ..Self::default()
        };
        theme.colors =
            crate::ui::theme::BaseColors::from_builtin(AppTheme::Default, true).to_stored();
        theme
    }

    /// The slot's colours parsed into the app's colour set; every colour that
    /// is stored unusable falls back to the copied variant's own.
    pub fn base_colors(&self) -> crate::ui::theme::BaseColors {
        crate::ui::theme::BaseColors::from_stored(self)
    }

    /// The eight colours written back as `#rrggbb` text, replacing whatever
    /// the slot stored (a damaged value is repaired with the slot's first
    /// edit).
    pub fn store_colors(&mut self, colors: &crate::ui::theme::BaseColors) {
        self.colors = colors.to_stored();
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
    /// The six contrast levels the UI offers — the only contrast setting: the
    /// old High Contrast switch was removed in favour of this (a saved `true`
    /// upgrades to High, `false` to Standard). Standard is the default; the
    /// phone's Auto maps to Standard or Enhanced.
    #[serde(default)]
    pub contrast_level: crate::ui::theme::ContrastLevel,
    /// The shape language (radii, borders, padding); the colours stay the theme's.
    #[serde(default)]
    pub design_style: DesignStyle,
    /// How the pages are arranged.
    #[serde(default)]
    pub ui_layout: UiLayout,
    /// The Cockpit layout's navigation rail is collapsed to icons (the
    /// chevron on the rail toggles it). Expanded by default; a new key, so
    /// no version bump.
    #[serde(default)]
    pub cockpit_rail_collapsed: bool,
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
    /// The update channel the user picked. `None` — unset, the fresh file's
    /// state — follows the build: a preview build's channel is Preview, a
    /// full release's is Stable. Only a pick is written; the file never
    /// carries a default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_channel: Option<UpdateChannel>,
    /// Whether the app looks for a newer version by itself at startup (on
    /// by default; a file without the key keeps it on). The Check for
    /// updates button always works.
    pub auto_check_updates: bool,
    /// The three custom theme slots, always exactly three after loading: a
    /// file without the key (or with fewer or more entries) is padded or cut
    /// to three, and every value inside loads alone. New keys, so no version
    /// bump; old files keep their look until the user picks a slot.
    #[serde(default = "default_custom_themes")]
    pub custom_themes: Vec<CustomTheme>,
    /// Where the user left the main window.
    pub main_window: WindowGeometry,
    /// The main window hides the system title bar: on Windows and Linux it
    /// has no decorations and its top bar draws the minimize, maximize and
    /// close buttons, and the window drags from the bar and resizes from its
    /// edges; on macOS the native traffic lights move inside the top bar.
    /// Off by default; applies after restarting the app. Only the main
    /// window — every other window keeps its title bar.
    #[serde(default)]
    pub hide_title_bar: bool,
    /// Show the app's icon in the system tray (notification area / menu
    /// bar), with a right-click menu: show the window, connect or
    /// disconnect the launch monitor and the simulator, quit. Off by
    /// default; where no tray exists (no StatusNotifier host) the app logs
    /// it and runs as if this were off.
    #[serde(default)]
    pub tray_enabled: bool,
    /// With the tray on, the window's close and minimize buttons hide the
    /// window to the tray instead of closing or minimizing it; Quit in the
    /// tray menu is then the way out. Off by default.
    #[serde(default)]
    pub minimize_to_tray: bool,
    /// The 2.0 welcome guide was shown (and closed) once. Written by the
    /// guide itself, never by the Settings page.
    #[serde(default)]
    pub onboarded_v2: bool,
    /// The first-time setup window was saved or closed once. Written by the
    /// window itself, never by the Settings page.
    #[serde(default)]
    pub first_run_setup_done: bool,
}

fn default_ui_scale() -> u32 {
    100
}

/// A Last Shot window with no saved count plays its videos once. Endless is
/// a choice on the Settings page and on the phone, never the surprise of a
/// missing key.
fn default_last_shot_loops() -> u8 {
    1
}

/// The three custom slots of a fresh file: named, and copies of Default
/// (dark), so picking one before editing it changes nothing visible.
fn default_custom_themes() -> Vec<CustomTheme> {
    (0..3).map(CustomTheme::default_with_slot).collect()
}

impl ApplicationSettings {
    /// The custom slot, when the settings carry it.
    pub fn custom_theme(&self, slot: usize) -> Option<&CustomTheme> {
        self.custom_themes.get(slot)
    }

    /// Exactly three custom slots with usable names: a short list is padded
    /// with defaults, a long one cut to three, and a slot without a name gets
    /// its default. Runs on every load, so the rest of the app can index the
    /// slots without checking.
    pub fn normalize_custom_themes(&mut self) {
        self.custom_themes.truncate(3);
        let defaults = default_custom_themes();
        while self.custom_themes.len() < 3 {
            self.custom_themes
                .push(defaults[self.custom_themes.len()].clone());
        }
        for (slot, theme) in self.custom_themes.iter_mut().enumerate() {
            let name = theme.name.trim();
            if name.is_empty() || name.chars().count() > MAX_CUSTOM_THEME_NAME {
                theme.name = custom_theme_default_name(slot);
            } else {
                theme.name = name.to_string();
            }
        }
    }

    /// The name a theme shows as: the built-in's own name, or the custom
    /// slot's name (its default when the slot carries none).
    pub fn theme_display_name(&self, theme: AppTheme) -> String {
        match theme.custom_slot() {
            None => theme.name().to_string(),
            Some(slot) => self
                .custom_theme(slot)
                .map(|s| s.name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| custom_theme_default_name(slot)),
        }
    }
}

impl ApplicationSettings {
    /// UI scale percent clamped into the safe 70..=200 range.
    pub fn clamped_ui_scale_percent(&self) -> u32 {
        self.ui_scale_percent
            .clamp(MIN_UI_SCALE_PERCENT, MAX_UI_SCALE_PERCENT)
    }

    /// The update channel in force: the user's pick, or the build's own —
    /// a preview build offers preview builds, a full release (and anything
    /// built without a tag) only full releases.
    pub fn effective_update_channel(&self) -> UpdateChannel {
        self.update_channel
            .unwrap_or(if crate::updates::is_preview_build() {
                UpdateChannel::Preview
            } else {
                UpdateChannel::Stable
            })
    }
}

/// The update channel: which releases the app offers as updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum UpdateChannel {
    /// Offer preview/test builds and full releases.
    #[default]
    Preview,
    /// Offer full (stable) releases only.
    Stable,
}

impl UpdateChannel {
    pub const ALL: [Self; 2] = [Self::Preview, Self::Stable];

    /// The name stored in `Settings.json` (the variant names).
    pub fn name(self) -> &'static str {
        match self {
            Self::Preview => "Preview",
            Self::Stable => "Stable",
        }
    }

    /// Whether the channel offers preview builds.
    pub fn offers_previews(self) -> bool {
        matches!(self, Self::Preview)
    }
}

impl Default for ApplicationSettings {
    fn default() -> Self {
        Self {
            dark_theme: true,
            theme: AppTheme::Default,
            contrast_level: crate::ui::theme::ContrastLevel::default(),
            design_style: DesignStyle::default(),
            ui_layout: UiLayout::default(),
            cockpit_rail_collapsed: false,
            debug_console: false,
            rotate_log_on_startup: true,
            backup_log_on_rotate: false,
            log_level: LogLevel::Info,
            ui_scale_percent: default_ui_scale(),
            update_channel: None,
            auto_check_updates: true,
            custom_themes: default_custom_themes(),
            main_window: WindowGeometry::default(),
            hide_title_bar: false,
            tray_enabled: false,
            minimize_to_tray: false,
            onboarded_v2: false,
            first_run_setup_done: false,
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
    #[serde(deserialize_with = "deserialize_program_path")]
    pub gs_pro_exe: String,
    /// The program path and port each simulator choice remembers, so
    /// switching away and back restores them. New keys, no version bump: a
    /// file without them takes the default (nothing remembered yet) and the
    /// memory fills in as the user switches. The phone page never shows the
    /// paths.
    pub simulator_slots: SimulatorSlots,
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
    /// OpenAPI status: tell the connected simulator when the launch monitor
    /// is ready and whether it sees a ball (`LaunchMonitorIsReady`,
    /// `LaunchMonitorBallDetected`), with a status message on every change.
    /// On by default; never sent to Pureplay. New key, no version bump: a
    /// file without it takes the default, on.
    pub open_api_status: bool,
    /// With OpenAPI status on: also send `LaunchMonitorBallDetected`. Off
    /// sends only `LaunchMonitorIsReady` (see `StatusFields`). Off by
    /// default: a file without the key sends ready only; the settings page
    /// writes the key explicitly when the user turns it on, so an explicit
    /// on survives this default change.
    pub open_api_include_ball_detected: bool,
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

/// What one simulator choice remembers: the program path and the port that
/// were in force when the user last switched away from it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct RememberedSimulator {
    #[serde(deserialize_with = "deserialize_program_path")]
    pub exe: String,
    pub port: u16,
}

/// The program path and port each named simulator choice remembers, so
/// switching away and back restores them instead of resetting. An entry is
/// `None` until the app has saved that choice's values; until then a named
/// choice takes its defaults — GSPro's program path, an empty path for the
/// others (the app never invents one) and each choice's usual port. Auto and
/// Custom have no memory of their own: they keep whatever is in force, as
/// they always did. New keys under `OpenConnect`, no version bump: a file
/// without them takes the default, and the memory fills in as the user
/// switches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct SimulatorSlots {
    #[serde(deserialize_with = "lenient_remembered")]
    pub gs_pro: Option<RememberedSimulator>,
    #[serde(deserialize_with = "lenient_remembered")]
    pub infinite_tees: Option<RememberedSimulator>,
    #[serde(deserialize_with = "lenient_remembered")]
    pub muni_golf: Option<RememberedSimulator>,
    #[serde(deserialize_with = "lenient_remembered")]
    pub max_bogey: Option<RememberedSimulator>,
    #[serde(deserialize_with = "lenient_remembered")]
    pub pureplay_connect: Option<RememberedSimulator>,
    #[serde(deserialize_with = "lenient_remembered")]
    pub pureplay_open_connect: Option<RememberedSimulator>,
}

/// One remembered entry, taken alone: anything unusable — a wrong type, a
/// half object — falls back to nothing remembered for that choice without
/// touching the others or the rest of the file.
fn lenient_remembered<'de, D>(deserializer: D) -> Result<Option<RememberedSimulator>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

impl SimulatorSlots {
    /// What `kind` remembers, if the app has saved anything for it yet.
    /// Auto and Custom have no memory of their own.
    pub fn get(&self, kind: Simulator) -> Option<&RememberedSimulator> {
        match kind {
            Simulator::Auto | Simulator::Custom => None,
            Simulator::GsPro => self.gs_pro.as_ref(),
            Simulator::InfiniteTees => self.infinite_tees.as_ref(),
            Simulator::MuniGolf => self.muni_golf.as_ref(),
            Simulator::MaxBogey => self.max_bogey.as_ref(),
            Simulator::PureplayConnect => self.pureplay_connect.as_ref(),
            Simulator::PureplayOpenConnect => self.pureplay_open_connect.as_ref(),
        }
    }

    /// Save the path and port in force for `kind`, the choice being left.
    /// Auto and Custom keep no memory, so this does nothing for them.
    pub fn remember(&mut self, kind: Simulator, exe: &str, port: u16) {
        let value = RememberedSimulator {
            exe: clean_program_path(exe),
            port,
        };
        match kind {
            Simulator::Auto | Simulator::Custom => {}
            Simulator::GsPro => self.gs_pro = Some(value),
            Simulator::InfiniteTees => self.infinite_tees = Some(value),
            Simulator::MuniGolf => self.muni_golf = Some(value),
            Simulator::MaxBogey => self.max_bogey = Some(value),
            Simulator::PureplayConnect => self.pureplay_connect = Some(value),
            Simulator::PureplayOpenConnect => self.pureplay_open_connect = Some(value),
        }
    }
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

    /// The program path a choice takes the first time it is picked, before
    /// the app has anything to remember for it: GSPro's usual path, and an
    /// empty path for every other choice — the app never invents one. Auto
    /// and Custom have no path of their own; they keep whatever is in force.
    pub fn default_exe(self) -> String {
        match self {
            Self::GsPro => default_gspro_exe(),
            _ => String::new(),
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
            simulator_slots: SimulatorSlots::default(),
            enable_api_relay: false,
            api_relay_port: 951,
            pretend_sgo: false,
            split_packets: true,
            split_packets_by_simulator: SplitPacketsBySimulator::default(),
            wait_for_club_data: false,
            open_api_status: true,
            open_api_include_ball_detected: false,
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
    #[serde(deserialize_with = "deserialize_null_default")]
    pub custom_export_path: String,
}

impl Default for LaunchMonitorSettings {
    fn default() -> Self {
        Self {
            auto_start_launch_monitor: true,
            reconnect_interval: 10,
            custom_export_path: "Export".to_string(),
        }
    }
}

/// The MLM unit behind the one "Rapsodo" menu entry. `Auto` finds the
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
    /// The MLM unit the one "Rapsodo" menu entry stands for.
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

    /// The MLM2PRO chosen by hand runs on the MLM2PRO driver. Files written
    /// by the old V3 hand-off (before 2026-12-21) ran an MLM2PRO on the V3
    /// firmware on the MLM2XPRO driver, whose MLM2XPRO-only scan then never
    /// finds the unit again; the MLM2PRO driver runs such a unit itself now.
    pub fn follow_chosen_model(&mut self) {
        if self.rapsodo_model == RapsodoModel::Mlm2Pro
            && self.active_monitor == LaunchMonitorKind::Mlm2xPro
        {
            self.active_monitor = LaunchMonitorKind::Mlm2Pro;
        }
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
    /// "Enable Webcam Putting": the master switch. Off means nothing
    /// putting-related runs (no camera, tracker, popup, `ball_tracking.exe`,
    /// listener or READY bar); on turns it all on. It is independent of
    /// [`Self::use_native_putting`], which only picks the engine.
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
    /// Where the borderless video-only putting popup opens when the putter is
    /// selected: screen, corner or moved place and size, like the shot video
    /// popup's `VideoSettings::popup_window`.
    #[serde(default)]
    pub popup_place: SavedPlace,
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
            popup_place: Default::default(),
        }
    }
}

/// What a video job may use: what detection measured ("Auto", the default),
/// the graphics card even when it measured slower ("Graphics card"), or
/// software only. Detection itself never prefers hardware that measured
/// slower — the "Graphics card" choice is the user asking for it anyway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HwAccelChoice {
    /// Use what detection measured: hardware where it is no slower than
    /// software, software elsewhere.
    #[default]
    Auto,
    /// Software only, whatever detection found.
    Software,
    /// Hardware decoding even where detection measured it slower: the best
    /// working hardware decoder detection found. With no decoder, or a clip
    /// that fails to decode with one, software takes over so the video is
    /// never blank.
    GraphicsCard,
}

impl HwAccelChoice {
    /// The choices in the order the drop-down lists them.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Software, Self::GraphicsCard];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Software => "Software",
            Self::GraphicsCard => "Graphics card",
        }
    }
}

/// How much of a shot's video scrubbing keeps in memory, chosen in the
/// replay player's controls. Playback always streams the file at full
/// quality whatever this says; it is only the scrubbing cache that changes,
/// and stopping or stepping always shows the sharp full-quality frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreloadMode {
    /// Nothing held: scrubbing decodes the wanted position from the file,
    /// one at a time, and the last picture stays until the next arrives.
    NoPreload,
    /// A quarter of each side in full colour — about 100 MB for the swing
    /// camera's clip. Short clips are held at their full size.
    QuarterFull,
    /// The preload size in compact colour (YUV 4:2:0): about half the
    /// memory of the 512 MB choice, converted to full colour on display.
    #[default]
    SmallCompact,
    /// Up to 512 MB of full-colour frames.
    Preload512,
    /// Every frame at the camera's full size — about 1.6 GB for the swing
    /// camera's clip. No cap.
    FullFrame,
}

impl PreloadMode {
    /// The choices in the order the drop-down lists them.
    pub const ALL: [PreloadMode; 5] = [
        PreloadMode::NoPreload,
        PreloadMode::QuarterFull,
        PreloadMode::SmallCompact,
        PreloadMode::Preload512,
        PreloadMode::FullFrame,
    ];

    /// The name the drop-down shows, plain to a golfer.
    pub fn label(self) -> &'static str {
        match self {
            PreloadMode::NoPreload => "No preload",
            PreloadMode::QuarterFull => "Quarter size, full colour",
            PreloadMode::SmallCompact => "Small, compact colour",
            PreloadMode::Preload512 => "512 MB preload",
            PreloadMode::FullFrame => "Full frame preload",
        }
    }

    /// What the choice does, for the drop-down's hover.
    pub fn hint(self) -> &'static str {
        match self {
            PreloadMode::NoPreload => {
                "Nothing held: scrubbing decodes each stop from the file. Playback is unaffected."
            }
            PreloadMode::QuarterFull => {
                "A quarter of each side in full colour, about 100 MB for the swing camera. Playback is unaffected."
            }
            PreloadMode::SmallCompact => {
                "Today's preload size in compact colour, about half the memory. Playback is unaffected. The default."
            }
            PreloadMode::Preload512 => {
                "Up to 512 MB of full-colour frames held for scrubbing."
            }
            PreloadMode::FullFrame => {
                "Every frame at the camera's full size, about 1.6 GB for the swing camera. No cap."
            }
        }
    }
}

/// The size of the replay windows' stats band: how much room one value
/// takes there. Slim is about half a card high with label and value side by
/// side, Compact a full card, Expanded full cards on as many rows as the
/// list needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ReplayStatsSize {
    /// One row of about half-height cards: label and value side by side.
    Slim,
    /// One row of full cards: the label over the value.
    #[default]
    Compact,
    /// Full cards on as many rows as the turned-on list needs.
    Expanded,
}

impl ReplayStatsSize {
    pub const ALL: [ReplayStatsSize; 3] = [
        ReplayStatsSize::Slim,
        ReplayStatsSize::Compact,
        ReplayStatsSize::Expanded,
    ];

    /// The name the size toggle's hover shows.
    pub fn label(self) -> &'static str {
        match self {
            ReplayStatsSize::Slim => "Slim",
            ReplayStatsSize::Compact => "Compact",
            ReplayStatsSize::Expanded => "Expanded",
        }
    }

    /// What the next click of the toggle makes: the cards button's own
    /// order — Expanded -> Compact -> Slim -> Expanded.
    pub fn next(self) -> Self {
        match self {
            ReplayStatsSize::Expanded => ReplayStatsSize::Compact,
            ReplayStatsSize::Compact => ReplayStatsSize::Slim,
            ReplayStatsSize::Slim => ReplayStatsSize::Expanded,
        }
    }

    /// The bars icon the size toggle draws: the Home cards' state button's
    /// own drawing — three bars, one bar, or the bar with the dot.
    pub fn icon(self) -> crate::ui::BarsIcon {
        match self {
            ReplayStatsSize::Expanded => crate::ui::BarsIcon::ThreeBars,
            ReplayStatsSize::Compact => crate::ui::BarsIcon::OneBar,
            ReplayStatsSize::Slim => crate::ui::BarsIcon::BarWithDot,
        }
    }
}

/// One stat of the replay windows' band: a measured value, or one of the two
/// rows that are not measurements (the replay player's Result and Club).
/// Stored as the plain string — "Result", "Club", or the metric's own name —
/// the way the metric lists are stored, so the phone page's value-list row
/// reads and writes it with the ids it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayStat {
    Result,
    Club,
    Metric(crate::ui::shot_metrics::MetricId),
}

impl Serialize for ReplayStat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            ReplayStat::Result => serializer.serialize_str("Result"),
            ReplayStat::Club => serializer.serialize_str("Club"),
            ReplayStat::Metric(id) => id.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ReplayStat {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(de)?;
        match &*text {
            "Result" => Ok(ReplayStat::Result),
            "Club" => Ok(ReplayStat::Club),
            other => serde_json::from_value::<crate::ui::shot_metrics::MetricId>(
                serde_json::Value::String(other.to_string()),
            )
            .map(ReplayStat::Metric)
            .map_err(serde::de::Error::custom),
        }
    }
}

/// The stats band the replay window and the replay browser share: one size
/// and one list of the turned-on stats, in the user's order — first the
/// leftmost. The default is what the replay shows: Result and Club, then
/// every measured value in the order the tiles come in.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplayStatsSettings {
    pub size: ReplayStatsSize,
    pub stats: Vec<ReplayStat>,
}

impl Default for ReplayStatsSettings {
    fn default() -> Self {
        let mut stats = vec![ReplayStat::Result, ReplayStat::Club];
        stats.extend(
            crate::ui::shot_metrics::TILE_ORDER
                .iter()
                .map(|id| ReplayStat::Metric(*id)),
        );
        Self {
            size: ReplayStatsSize::Compact,
            stats,
        }
    }
}

impl<'de> Deserialize<'de> for ReplayStatsSettings {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        Ok(Self::sanitize(serde_json::Value::deserialize(de)?))
    }
}

impl Serialize for ReplayStatsSettings {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("Size", &self.size)?;
        map.serialize_entry("Stats", &self.stats)?;
        map.end()
    }
}

impl ReplayStatsSettings {
    /// The tolerant read: unknown or repeated stats drop, a damaged size
    /// falls back to the default, and a list missing from the file keeps its
    /// default — never a failure. An empty list is a user's choice (nothing
    /// turned on) and stays empty.
    pub fn sanitize(value: serde_json::Value) -> Self {
        let default = ReplayStatsSettings::default();
        let obj = value.as_object().cloned().unwrap_or_default();
        let size =
            serde_json::from_value::<ReplayStatsSize>(obj.get("Size").cloned().unwrap_or_default())
                .unwrap_or(default.size);
        let mut stats = Vec::new();
        match obj.get("Stats") {
            Some(serde_json::Value::Array(list)) => {
                for entry in list {
                    if let Ok(stat) = serde_json::from_value::<ReplayStat>(entry.clone()) {
                        if !stats.contains(&stat) {
                            stats.push(stat);
                        }
                    }
                }
            }
            _ => stats = default.stats.clone(),
        }
        Self { size, stats }
    }
}

/// Alignment / live-video / shot-replay preferences (see
/// `crate::launch_monitor::mlm2pro::alignment`,
/// `crate::launch_monitor::mlm::file_transfer`,
/// `crate::launch_monitor::mlm2pro::ui` and `crate::ui::replay_player`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct VideoSettings {
    /// How much of a shot's video scrubbing keeps in memory; chosen in the
    /// replay player's controls, saved with the rest of the settings.
    pub preload_mode: PreloadMode,
    /// Whether the stored frames are kept compressed: the same resolution
    /// and pictures the preload mode chose, decompressed for the frame
    /// shown. Chosen beside the drop-down, off by default.
    pub lossless_compression: bool,
    /// Hold a Native Wi-Fi (FW 4.x) session disarmed and open the Alignment
    /// window until the user starts it. The device is never armed
    /// automatically at session-ready either way: only an explicit ARM from
    /// the user or an OpenConnect `201` from the simulator arms it.
    pub alignment_gate_enabled: bool,
    /// Fetch each shot's video over `ZMQFileTransfer` as soon as `9012`
    /// `MLMFileReady` arrives.
    pub auto_download_shot_videos: bool,
    /// Keep the unit's impact data zip (`RIF`) next to each shot's videos.
    /// Off by default to save disk space; when on, each shot downloads one
    /// more file after its videos.
    pub save_impact_zip: bool,
    /// Decode the live camera pictures smaller and less often, for slow
    /// computers. Shot replays are not affected.
    pub reduce_live_video: bool,
    /// List the shots of earlier sessions when the app starts. Off by
    /// default: a fresh session starts with an empty list; the saved shots
    /// stay on disk and in the sessions browser either way.
    pub auto_load_shot_history: bool,
    /// Store new shots in one folder per session instead of one per shot.
    pub group_shots_by_session: bool,
    /// Play shot videos during the session but delete the clips when the
    /// app closes (and on the next start after a crash). The shot numbers
    /// stay. Off by default: every clip is kept.
    pub dont_keep_videos: bool,
    /// How many earlier rounds (sessions) to keep on disk besides the one
    /// being played; the oldest are deleted when a shot is saved. `0` keeps
    /// every round.
    pub max_saved_rounds: u32,
    /// Size cap of the shots folder in megabytes; the oldest rounds are
    /// deleted until it fits (the round being played never is). `0` is no
    /// cap.
    pub max_storage_mb: u64,
    /// When the round count or the size cap prunes old rounds, delete only
    /// their video clips and keep the shot data (CSV, metadata). Off by
    /// default: the whole old round is deleted.
    pub prune_videos_only: bool,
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
    /// Legacy/unused: Shot Optimizer visibility now follows whether the
    /// Optimizer area is placed in `last_shot_layout`. Kept so existing
    /// `Settings.json` files continue to deserialize cleanly.
    #[allow(dead_code)]
    pub optimizer_enabled: bool,
    /// The estimated ball flight line in the Last Shot window's drawings: a
    /// dashed line from the ball along the launch direction, bending to the
    /// side the spin axis points at, checked against the TrackMan 2023 tour
    /// averages in `crate::ball_flight`'s tests. Off by default. The line is
    /// an estimate and the setting's text is where it says so — the drawings
    /// never carry the word. The checkbox sits in the Last Shot window's
    /// Customize panel and the phone page's Video section. An estimate, never
    /// a measured value: no tile, no MetricId, and nothing it changes is sent
    /// anywhere.
    pub last_shot_flight_line: bool,
    /// The shot quality badge over the replay and Last Shot videos: a small
    /// card with the club data's provenance (measured or estimated), the
    /// number of club readings and the unit's clear warning flags. Off by
    /// default; shots without the data show nothing.
    pub show_quality_badge: bool,
    /// The ball tracer over the Impact Vision video: the detected ball
    /// positions of the shot's Impact Vision frames, drawn as a trail that
    /// grows with playback. Off by default; shots without the data show
    /// nothing.
    pub show_ball_tracer: bool,
    /// The clubhead overlay over the Impact Vision video: the clubhead
    /// contour and keypoints of the shot's Impact Vision frames. Off by
    /// default; shots without the data show nothing.
    pub show_clubhead_overlay: bool,
    /// The videos the Shot Replay window shows: the user's last choice there.
    pub replay_view: ReplayAngle,
    /// Where the user left the Shot Replay window.
    pub replay_window: WindowGeometry,
    /// The stats band the replay window and the replay browser share: its
    /// size and the turned-on stats in the user's order. Chosen in the band's
    /// own Customize popup and the size drop-down beside it.
    pub replay_stats: ReplayStatsSettings,
    /// Open the Last Shot window (big values, drawings and looping videos)
    /// when the app starts.
    pub last_shot_open_at_start: bool,
    /// Show the shot's videos in the Last Shot window.
    pub last_shot_show_videos: bool,
    /// Which video(s) the Last Shot window shows.
    pub last_shot_video: ReplayAngle,
    /// How many times the Last Shot window plays the shot's videos: 1 to 10,
    /// or 0 for endless. The first play is one of them. A window with no
    /// saved count plays once; endless is a choice, never a surprise.
    #[serde(default = "default_last_shot_loops")]
    pub last_shot_loops: u8,
    /// Where the user left the Last Shot window.
    pub last_shot_window: WindowGeometry,
    /// What the Last Shot window shows and how: the picked values with their
    /// order and size, the arrangement of its three areas and the divider
    /// ratios. Edited only in that window, like the window's place.
    pub last_shot_layout: LastShotLayout,
    /// Show the popup after a shot instead of the Shot Replay window.
    pub replay_as_popup: bool,
    /// Start the videos of a new shot together, instead of showing the first one
    /// as soon as it is there. On by default: the second video arrives a few
    /// seconds after the first, and waiting for it plays the shot once. It
    /// applies to the Both Videos choice; a single video choice plays that
    /// video and waits for it to arrive, this switch or not.
    pub replay_wait_for_both: bool,
    /// The videos the popup shows, and how.
    pub popup_view: ReplayAngle,
    pub popup_layout: ReplayLayout,
    /// How long the popup stays after the last video has finished playing.
    /// Both of them when both play; the one that is picked when only one
    /// does.
    pub popup_linger_secs: u32,
    pub popup_window: SavedPlace,
    /// The floating ball status pill: a small borderless window with only
    /// the ball pill, for every monitor that reports a ball state. Off by
    /// default.
    pub ball_pill_enabled: bool,
    /// When the floating pill shows.
    pub ball_pill_when: BallPillWhen,
    /// Where the user left the floating pill (screen, corner, size).
    pub ball_pill_window: SavedPlace,
    /// What video decoding uses: what detection measured, or software only.
    pub decode_hardware: HwAccelChoice,
    /// What video encoding uses — the Impact Vision clip and the phone's
    /// re-encode: what detection measured, or software only.
    pub encode_hardware: HwAccelChoice,
    /// What detection measured, with the context it was measured in. No page
    /// edits it: the app writes it, and a mismatch with the app version or
    /// the `ffmpeg` invalidates it.
    pub hw_detection: Option<crate::video::hardware::Detection>,
}

/// When the floating ball status pill shows. The variant name is what gets
/// stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BallPillWhen {
    /// Only while the unit is armed and waits for a ball.
    #[default]
    Waiting,
    /// The whole time the unit is connected.
    Connected,
}

impl BallPillWhen {
    pub const ALL: [Self; 2] = [Self::Connected, Self::Waiting];

    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "Whole time connected",
            Self::Waiting => "Only while waiting for a ball",
        }
    }
}

/// How two videos share a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReplayLayout {
    /// The larger video area the window's shape allows, packed by the real
    /// clip aspects; the default for new settings, stored picks stay.
    #[default]
    Automatic,
    SideBySide,
    Stacked,
}

impl ReplayLayout {
    pub const ALL: [Self; 3] = [Self::Automatic, Self::SideBySide, Self::Stacked];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::SideBySide => "Side by Side",
            Self::Stacked => "Top and Bottom",
        }
    }
}

/// What happens after each shot, as the one "After Each Shot" choice on the
/// Video page reads and writes it. The choice is stored in the two existing
/// keys — [`VideoSettings::auto_open_shot_replay`] and
/// [`VideoSettings::replay_as_popup`] — and never adds a key of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterEachShot {
    /// Nothing opens on its own after a shot.
    DontShow,
    /// The Shot Replay window opens with the shot's videos.
    ReplayWindow,
    /// The video popup opens with the shot's videos.
    Popup,
}

impl AfterEachShot {
    pub const ALL: [Self; 3] = [Self::Popup, Self::ReplayWindow, Self::DontShow];

    pub fn label(self) -> &'static str {
        match self {
            Self::Popup => "Video Popup",
            Self::ReplayWindow => "Shot Replay Window",
            Self::DontShow => "Don't Show",
        }
    }

    /// The choice the two keys add up to.
    pub fn of(video: &VideoSettings) -> Self {
        if !video.auto_open_shot_replay {
            Self::DontShow
        } else if video.replay_as_popup {
            Self::Popup
        } else {
            Self::ReplayWindow
        }
    }

    /// Write the choice onto the two keys. "Don't Show" keeps whatever the
    /// window choice was, so switching back does not lose it.
    pub fn apply(self, video: &mut VideoSettings) {
        match self {
            Self::DontShow => video.auto_open_shot_replay = false,
            Self::ReplayWindow => {
                video.auto_open_shot_replay = true;
                video.replay_as_popup = false;
            }
            Self::Popup => {
                video.auto_open_shot_replay = true;
                video.replay_as_popup = true;
            }
        }
    }
}

/// One value the Last Shot window shows: which one, and big or normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastShotValuePick {
    pub id: crate::ui::shot_metrics::MetricId,
    pub big: bool,
}

/// Where the three areas of the Last Shot window sit. The arrangement says
/// which slot is the large one; the places say which area takes which slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum LastShotArea {
    Values,
    Drawings,
    Video,
    /// The Shot Optimizer's sliders; a place can hold it, but until the
    /// optimizer exists it shows nothing and gives its space to the others.
    Optimizer,
    /// The shots' landing grid (the layouts' dispersion plot): where the
    /// recent shots finished, the shown one ringed.
    DistributionGrid,
    /// The big carry / total numbers with the other stats as tiles (the Range
    /// HUD's stage card).
    BigStats,
}

/// The shape of the Last Shot window's three areas. `Auto` picks one from the
/// window's shape; the rest are the six arrangements the panel offers.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "PascalCase")]
pub enum LastShotArrangement {
    #[default]
    Auto,
    /// Values, drawings and video side by side.
    Columns,
    /// Values above drawings above video.
    Rows,
    /// One large area left, the two others stacked right.
    LargeLeft,
    /// Two stacked left, one large right.
    LargeRight,
    /// One large area on top, the two others below.
    LargeTop,
    /// Two on top, one large below.
    LargeBottom,
    /// Four areas in two rows of two.
    TwoByTwo,
}

/// What the Last Shot window shows: the picked values in order with their
/// size, the arrangement, which area takes which slot, whether a value that
/// was not measured keeps a place, and the two divider ratios.
///
/// Loaded tolerantly: an unknown value name drops only that entry, repeated
/// names collapse, a damaged arrangement, place or ratio falls back to its
/// default, and a value missing from the list stays available but off.
#[derive(Debug, Clone, PartialEq)]
pub struct LastShotLayout {
    pub arrangement: LastShotArrangement,
    /// Which area takes which slot: three slots for the six arrangements
    /// with three, four for the 2x2 grid.
    pub places: [LastShotArea; 4],
    pub values: Vec<LastShotValuePick>,
    pub keep_missing: bool,
    /// The first divider between slot 0 and slots 1+2, the second between
    /// slots 1 and 2; each the fraction of the space it divides.
    pub splits: [f32; 2],
}

/// The divider ratios a layout starts with.
pub const LAST_SHOT_DEFAULT_SPLITS: [f32; 2] = [0.62, 0.5];

impl LastShotLayout {
    /// The values the window shows out of the box: four big, eight normal,
    /// in this order; every other measured value is available but off.
    pub fn default_values() -> Vec<LastShotValuePick> {
        use crate::ui::shot_metrics::MetricId as M;
        let mut values = Vec::new();
        for id in [M::Carry, M::Total, M::BallSpeed, M::SpinRate] {
            values.push(LastShotValuePick { id, big: true });
        }
        for id in [
            M::ClubSpeed,
            M::Smash,
            M::LaunchV,
            M::LaunchH,
            M::SpinAxis,
            M::Apex,
            M::Attack,
            M::ClubPath,
        ] {
            values.push(LastShotValuePick { id, big: false });
        }
        values
    }

    /// The Cockpit Home's own arrangement: the hero numbers with their stats
    /// large on the left, the flight picture and the distribution grid
    /// stacked beside it.
    pub fn cockpit_home() -> Self {
        Self {
            arrangement: LastShotArrangement::LargeLeft,
            places: [
                LastShotArea::BigStats,
                LastShotArea::Drawings,
                LastShotArea::DistributionGrid,
                LastShotArea::Optimizer,
            ],
            ..Self::default()
        }
    }

    /// The Canvas Home's own arrangement: the hero tile left, the grid and
    /// the flight picture stacked right.
    pub fn canvas_home() -> Self {
        Self {
            arrangement: LastShotArrangement::LargeLeft,
            places: [
                LastShotArea::BigStats,
                LastShotArea::DistributionGrid,
                LastShotArea::Drawings,
                LastShotArea::Optimizer,
            ],
            ..Self::default()
        }
    }

    /// The Range HUD Home's own arrangement: the giant carry / total card
    /// large on top, the picture and the grid below it.
    pub fn range_hud_home() -> Self {
        Self {
            arrangement: LastShotArrangement::LargeTop,
            places: [
                LastShotArea::BigStats,
                LastShotArea::Drawings,
                LastShotArea::DistributionGrid,
                LastShotArea::Optimizer,
            ],
            ..Self::default()
        }
    }

    /// The one ratio a divider may hold: enough of each side stays usable.
    pub fn clamp_split(ratio: f32) -> f32 {
        if ratio.is_finite() {
            ratio.clamp(0.15, 0.85)
        } else {
            LAST_SHOT_DEFAULT_SPLITS[0]
        }
    }
}

impl Default for LastShotLayout {
    fn default() -> Self {
        Self {
            arrangement: LastShotArrangement::Auto,
            places: [
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Video,
                LastShotArea::Optimizer,
            ],
            values: Self::default_values(),
            keep_missing: false,
            splits: LAST_SHOT_DEFAULT_SPLITS,
        }
    }
}

impl Serialize for LastShotLayout {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        serde_json::json!({
            "Arrangement": self.arrangement,
            "Places": self.places,
            "Values": self.values.iter().map(|v| serde_json::json!({
                "Id": v.id, "Big": v.big,
            })).collect::<Vec<_>>(),
            "KeepMissing": self.keep_missing,
            "Splits": self.splits,
        })
        .serialize(ser)
    }
}

impl<'de> Deserialize<'de> for LastShotLayout {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        Ok(Self::sanitize(serde_json::Value::deserialize(de)?))
    }
}

impl LastShotLayout {
    /// The tolerant read: whatever the file holds, the result is a usable
    /// layout — unknown or damaged entries fall back, never fail.
    pub fn sanitize(value: serde_json::Value) -> Self {
        Self::sanitize_over(value, &Self::default())
    }

    /// [`Self::sanitize`] with the layout a damaged or missing part falls
    /// back to: the Last Shot window's default, or a Home layout's own.
    pub fn sanitize_over(value: serde_json::Value, base: &Self) -> Self {
        let obj = value.as_object().cloned().unwrap_or_default();
        let get = |key: &str| obj.get(key).cloned().unwrap_or(serde_json::Value::Null);
        let arrangement = serde_json::from_value::<LastShotArrangement>(get("Arrangement"))
            .unwrap_or(base.arrangement);
        let default_places = base.places;
        let mut places = default_places;
        let parsed: Vec<Option<LastShotArea>> = get("Places")
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|v| serde_json::from_value::<LastShotArea>(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        if parsed.len() == 4 && parsed.iter().all(|p| p.is_some()) {
            let candidate = [
                parsed[0].unwrap(),
                parsed[1].unwrap(),
                parsed[2].unwrap(),
                parsed[3].unwrap(),
            ];
            // A place names one area; a damaged or repeated place would make
            // two areas fight for a slot, so the default stands.
            let repeated = (0..4).any(|i| (i + 1..4).any(|j| candidate[i] == candidate[j]));
            let distinct = !repeated;
            if distinct {
                places = candidate;
            }
        }
        let mut values = Vec::new();
        let list = match get("Values") {
            serde_json::Value::Array(list) => Some(list),
            // A missing or damaged list falls back to the default picks; an
            // empty saved list stays empty (every value off is a choice).
            _ => {
                values = base.values.clone();
                None
            }
        };
        if let Some(list) = list {
            for entry in list {
                let Some(entry_obj) = entry.as_object() else {
                    continue;
                };
                let Some(id) = entry_obj.get("Id").and_then(|v| {
                    serde_json::from_value::<crate::ui::shot_metrics::MetricId>(v.clone()).ok()
                }) else {
                    // An unknown name drops only this entry.
                    continue;
                };
                // A repeated name collapses onto the first.
                if values.iter().any(|v: &LastShotValuePick| v.id == id) {
                    continue;
                }
                let big = entry_obj
                    .get("Big")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                values.push(LastShotValuePick { id, big });
            }
        }
        let keep_missing = get("KeepMissing").as_bool().unwrap_or(base.keep_missing);
        let mut splits = base.splits;
        if let Some(list) = get("Splits").as_array() {
            if list.len() == 2
                && list
                    .iter()
                    .all(|v| v.as_f64().is_some_and(|f| f.is_finite()))
                && list[0].as_f64().unwrap_or(0.0) >= 0.05
                && list[0].as_f64().unwrap_or(0.0) <= 0.95
                && list[1].as_f64().unwrap_or(0.0) >= 0.05
                && list[1].as_f64().unwrap_or(0.0) <= 0.95
            {
                splits = [
                    list[0].as_f64().unwrap() as f32,
                    list[1].as_f64().unwrap() as f32,
                ];
            }
        }
        Self {
            arrangement,
            places,
            values,
            keep_missing,
            splits,
        }
    }
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            preload_mode: PreloadMode::default(),
            lossless_compression: false,
            optimizer_enabled: false,
            last_shot_flight_line: false,
            show_quality_badge: false,
            show_ball_tracer: false,
            show_clubhead_overlay: false,
            alignment_gate_enabled: true,
            auto_download_shot_videos: true,
            save_impact_zip: false,
            reduce_live_video: false,
            auto_load_shot_history: false,
            group_shots_by_session: true,
            dont_keep_videos: false,
            max_saved_rounds: 0,
            max_storage_mb: 0,
            prune_videos_only: false,
            auto_open_shot_replay: true,
            auto_resume_tilt_stream: true,
            alignment_overlay_enabled: true,
            replay_view: ReplayAngle::default(),
            replay_window: WindowGeometry::default(),
            replay_stats: ReplayStatsSettings::default(),
            last_shot_open_at_start: false,
            last_shot_show_videos: true,
            last_shot_video: ReplayAngle::default(),
            last_shot_loops: default_last_shot_loops(),
            last_shot_window: WindowGeometry::default(),
            last_shot_layout: LastShotLayout::default(),
            replay_as_popup: false,
            replay_wait_for_both: true,
            popup_view: ReplayAngle::default(),
            popup_layout: ReplayLayout::default(),
            popup_linger_secs: 3,
            popup_window: SavedPlace::default(),
            ball_pill_enabled: false,
            ball_pill_when: BallPillWhen::default(),
            ball_pill_window: SavedPlace::default(),
            decode_hardware: HwAccelChoice::default(),
            encode_hardware: HwAccelChoice::default(),
            hw_detection: None,
        }
    }
}

impl VideoSettings {
    /// The three overlay toggles as the replay player takes them.
    pub fn overlay_toggles(&self) -> crate::impact_overlay::Toggles {
        crate::impact_overlay::Toggles {
            badge: self.show_quality_badge,
            ball_tracer: self.show_ball_tracer,
            clubhead: self.show_clubhead_overlay,
        }
    }
}

/// The opt-in local web page for a tablet near the hitting area.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct WebSettings {
    /// Off: no listener, no web task and no per-frame work.
    pub enabled: bool,
    /// Port of the home-network page, plain HTTP and TLS alike.
    pub port: u16,
    /// How the page is reached over that port (ITEM I).
    #[serde(default, deserialize_with = "tls_mode_lenient")]
    pub tls: WebTlsMode,
    /// The read-only Status API (`/api/v1/status`, `/api/v1/stream`) on the
    /// same port: no pairing, no login, no personal data. Only ever served
    /// while the page itself is on; off makes those addresses answer 404.
    pub status_api: bool,
    /// How often `/api/v1/stream` runs its safety-net check, in milliseconds (the
    /// stream itself is event-driven: changes are sent at once, this timer only
    /// catches a missed wake)
    /// (`50..=1000`, default `250`). Out-of-range values clamp on load; missing
    /// or garbage values fall back to the default.
    #[serde(
        default = "default_status_api_interval_ms",
        deserialize_with = "status_api_interval_lenient"
    )]
    pub status_api_interval_ms: u64,
}

/// The default, minimum and maximum Status API stream interval (ms).
pub const STATUS_API_INTERVAL_DEFAULT_MS: u64 = 250;
pub const STATUS_API_INTERVAL_MIN_MS: u64 = 50;
pub const STATUS_API_INTERVAL_MAX_MS: u64 = 1000;

fn default_status_api_interval_ms() -> u64 {
    STATUS_API_INTERVAL_DEFAULT_MS
}

/// Clamps a Status API stream interval into `50..=1000` ms, falling back to
/// the default for any non-integer or negative value.
fn status_api_interval_lenient<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(raw
        .as_u64()
        .map(|ms| ms.clamp(STATUS_API_INTERVAL_MIN_MS, STATUS_API_INTERVAL_MAX_MS))
        .unwrap_or(STATUS_API_INTERVAL_DEFAULT_MS))
}

impl Default for WebSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 8099,
            tls: WebTlsMode::default(),
            status_api: true,
            status_api_interval_ms: STATUS_API_INTERVAL_DEFAULT_MS,
        }
    }
}

/// The connection choice of the phone page: one port, either scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum WebTlsMode {
    /// HTTPS, with plain HTTP kept working for existing bookmarks.
    #[default]
    HttpsFallback,
    /// Plain HTTP is refused with a short hint page and no data.
    HttpsOnly,
    /// No TLS at all.
    HttpOnly,
}

impl WebTlsMode {
    pub const ALL: [Self; 3] = [Self::HttpsFallback, Self::HttpsOnly, Self::HttpOnly];

    pub fn name(self) -> &'static str {
        match self {
            Self::HttpsFallback => "HttpsFallback",
            Self::HttpsOnly => "HttpsOnly",
            Self::HttpOnly => "HttpOnly",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::HttpsFallback => "HTTPS, with HTTP as fallback",
            Self::HttpsOnly => "HTTPS only",
            Self::HttpOnly => "HTTP only",
        }
    }
}

/// An unknown or missing connection choice gets the default without taking
/// the rest of the file with it.
fn tls_mode_lenient<'de, D>(deserializer: D) -> Result<WebTlsMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    Ok(WebTlsMode::ALL
        .into_iter()
        .find(|mode| mode.name().eq_ignore_ascii_case(text.trim()))
        .unwrap_or_default())
}

/// How much room a Home card gives its rows: today's density, or a quarter
/// or a half more of every row, text and padding included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HomeDensity {
    #[default]
    Compact,
    Comfortable,
    Spacious,
}

impl HomeDensity {
    pub const ALL: [HomeDensity; 3] = [
        HomeDensity::Compact,
        HomeDensity::Comfortable,
        HomeDensity::Spacious,
    ];
    /// The multiplier the density applies to rows, text and padding.
    pub fn scale(self) -> f32 {
        match self {
            HomeDensity::Compact => 1.0,
            HomeDensity::Comfortable => 1.25,
            HomeDensity::Spacious => 1.5,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            HomeDensity::Compact => "Compact",
            HomeDensity::Comfortable => "Comfortable",
            HomeDensity::Spacious => "Spacious",
        }
    }
}

/// Where the Home status cards live: drawn as always, collapsed to their
/// headers, or replaced by chips in the toolbar whose popups carry the cards'
/// complete content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HomeCardsState {
    #[default]
    Expanded,
    Collapsed,
    TopBar,
}

impl HomeCardsState {
    pub const ALL: [HomeCardsState; 3] = [
        HomeCardsState::Expanded,
        HomeCardsState::Collapsed,
        HomeCardsState::TopBar,
    ];
    pub fn label(self) -> &'static str {
        match self {
            HomeCardsState::Expanded => "Expanded",
            HomeCardsState::Collapsed => "Collapsed",
            HomeCardsState::TopBar => "In the top bar",
        }
    }
    /// The state the toolbar button moves to next.
    pub fn next(self) -> Self {
        match self {
            HomeCardsState::Expanded => HomeCardsState::Collapsed,
            HomeCardsState::Collapsed => HomeCardsState::TopBar,
            HomeCardsState::TopBar => HomeCardsState::Expanded,
        }
    }
}

/// How much of the Home Last Shot card shows, like the Shot Replay stat
/// sizes: Expanded is every picked value as full cards on as many rows as
/// needed, Standard one row of full cards (as many tiles as fit), Compact one
/// slim row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum LastShotLevel {
    #[default]
    Expanded,
    Standard,
    Compact,
}

impl LastShotLevel {
    #[cfg(test)]
    pub const ALL: [LastShotLevel; 3] = [
        LastShotLevel::Expanded,
        LastShotLevel::Standard,
        LastShotLevel::Compact,
    ];
    pub fn label(self) -> &'static str {
        match self {
            LastShotLevel::Expanded => "Expanded",
            LastShotLevel::Standard => "Standard",
            LastShotLevel::Compact => "Compact",
        }
    }
    /// The level the panel's button moves to next:
    /// Expanded -> Standard -> Compact -> Expanded.
    pub fn next(self) -> Self {
        match self {
            LastShotLevel::Expanded => LastShotLevel::Standard,
            LastShotLevel::Standard => LastShotLevel::Compact,
            LastShotLevel::Compact => LastShotLevel::Expanded,
        }
    }
    /// True for the levels drawn as one row.
    pub fn one_row(self) -> bool {
        self != LastShotLevel::Expanded
    }
    /// True when the cards are the slim kind.
    pub fn slim(self) -> bool {
        self == LastShotLevel::Compact
    }
}

/// One Home card's picked values in its order, and its density. The two Home
/// cards keep separate lists: changing one never touches the other. `level`
/// is only the Last Shot card's: `None` (a file without the key) lets the
/// window height pick, as it always did.
#[derive(Debug, Clone, PartialEq)]
pub struct HomePanelSettings {
    pub values: Vec<crate::ui::shot_metrics::MetricId>,
    pub density: HomeDensity,
    pub level: Option<LastShotLevel>,
    /// The Shot Data table's columns drawn in bold, in any order (the
    /// `Bold` key): a column is bold when its id is listed. Only the table
    /// reads it; the Last Shot panel keeps an empty list.
    pub bold: Vec<crate::ui::shot_metrics::MetricId>,
}

/// The columns the Shot Data table draws in bold until the user changes it.
pub const DEFAULT_BOLD_COLUMNS: [crate::ui::shot_metrics::MetricId; 3] = [
    crate::ui::shot_metrics::MetricId::BallSpeed,
    crate::ui::shot_metrics::MetricId::Carry,
    crate::ui::shot_metrics::MetricId::Total,
];

/// The Home page's own settings: the Last Shot panel's and the Shot Data
/// table's values and density, where the status cards live, and which shot
/// labels the Shot Data table shows (one set, shared by the table).
#[derive(Debug, Clone, PartialEq)]
pub struct HomePanelsSettings {
    pub last_shot_panel: HomePanelSettings,
    pub shots_table: HomePanelSettings,
    pub cards_state: HomeCardsState,
    /// The Shot Data table's "Shot" column (the shot number) shows: on by
    /// default, hideable in the table's Customize popup.
    pub show_shot: bool,
    /// The Shot Data table's "Result" column shows: on by default.
    pub show_result: bool,
    /// The shot labels carry the created date after the number: off by
    /// default, so the table stays narrow on "#1"-style labels.
    pub show_date: bool,
    /// Empty columns and tiles hide while it is on: a Shot Data column no
    /// shown shot carries a value for, and a Last Shot tile the current shot
    /// lacks, are left out at draw time — their boxes stay ticked and the
    /// order untouched, so they come back when data arrives. One setting for
    /// both popups, like Show number and Show result; off draws the dash as
    /// it always did.
    pub auto_hide_empty: bool,
    /// What each alternative layout's Home shows: the Last Shot window's
    /// arrangement engine with a setting of its own per layout (Classic's
    /// Home is the cards and stays as it is).
    pub cockpit_home: LastShotLayout,
    pub canvas_home: LastShotLayout,
    pub range_hud_home: LastShotLayout,
}

impl Default for HomePanelSettings {
    fn default() -> Self {
        Self {
            values: crate::ui::shot_metrics::TILE_ORDER.to_vec(),
            density: HomeDensity::Compact,
            level: None,
            bold: Vec::new(),
        }
    }
}

impl Default for HomePanelsSettings {
    fn default() -> Self {
        Self {
            last_shot_panel: HomePanelSettings {
                values: crate::ui::shot_metrics::TILE_ORDER.to_vec(),
                density: HomeDensity::Compact,
                level: None,
                bold: Vec::new(),
            },
            shots_table: HomePanelSettings {
                values: crate::ui::shot_metrics::TABLE_DEFAULT.to_vec(),
                density: HomeDensity::Compact,
                level: None,
                bold: DEFAULT_BOLD_COLUMNS.to_vec(),
            },
            cards_state: HomeCardsState::Expanded,
            show_shot: true,
            show_result: true,
            show_date: false,
            auto_hide_empty: true,
            cockpit_home: LastShotLayout::cockpit_home(),
            canvas_home: LastShotLayout::canvas_home(),
            range_hud_home: LastShotLayout::range_hud_home(),
        }
    }
}

impl Serialize for HomePanelsSettings {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        let panel = |p: &HomePanelSettings, table: bool| {
            let mut obj = serde_json::json!({
                "Values": p.values.iter().map(|v| serde_json::to_value(v).unwrap()).collect::<Vec<_>>(),
                "Density": p.density,
            });
            if let Some(level) = p.level {
                obj["Level"] = serde_json::json!(level);
            }
            // Only the Shot Data table has bold columns.
            if table {
                obj["Bold"] = serde_json::json!(p
                    .bold
                    .iter()
                    .map(|v| serde_json::to_value(v).unwrap())
                    .collect::<Vec<_>>());
            }
            obj
        };
        serde_json::json!({
            "LastShotPanel": panel(&self.last_shot_panel, false),
            "ShotsTable": panel(&self.shots_table, true),
            "CardsState": self.cards_state,
            "ShowShot": self.show_shot,
            "ShowResult": self.show_result,
            "ShowDate": self.show_date,
            "AutoHideEmpty": self.auto_hide_empty,
            "CockpitHome": self.cockpit_home,
            "CanvasHome": self.canvas_home,
            "RangeHudHome": self.range_hud_home,
        })
        .serialize(ser)
    }
}

impl<'de> Deserialize<'de> for HomePanelsSettings {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        Ok(Self::sanitize(serde_json::Value::deserialize(de)?))
    }
}

impl HomePanelsSettings {
    /// The tolerant read: unknown or repeated ids drop, a damaged density or
    /// state falls back to its default, and a list missing from the file
    /// keeps its default — never a failure.
    pub fn sanitize(value: serde_json::Value) -> Self {
        use crate::ui::shot_metrics::MetricId;
        let obj = value.as_object().cloned().unwrap_or_default();
        let get = |key: &str| obj.get(key).cloned().unwrap_or(serde_json::Value::Null);
        let panel = |key: &str, default: &HomePanelSettings| -> HomePanelSettings {
            let p = get(key);
            let mut values = Vec::new();
            match p.get("Values") {
                Some(serde_json::Value::Array(list)) => {
                    for entry in list {
                        let id = serde_json::from_value::<MetricId>(entry.clone()).ok();
                        if let Some(id) = id {
                            if !values.contains(&id) {
                                values.push(id);
                            }
                        }
                    }
                }
                _ => values = default.values.clone(),
            }
            let density = serde_json::from_value::<HomeDensity>(
                p.get("Density").cloned().unwrap_or(serde_json::Value::Null),
            )
            .unwrap_or(default.density);
            // A missing or damaged level stays unset: the window height picks.
            let level = serde_json::from_value::<LastShotLevel>(
                p.get("Level").cloned().unwrap_or(serde_json::Value::Null),
            )
            .ok();
            // A file without the key takes the card's defaults; a list
            // keeps only known, distinct ids.
            let bold = match p.get("Bold") {
                Some(serde_json::Value::Array(list)) => {
                    let mut bold = Vec::new();
                    for entry in list {
                        if let Ok(id) = serde_json::from_value::<MetricId>(entry.clone()) {
                            if !bold.contains(&id) {
                                bold.push(id);
                            }
                        }
                    }
                    bold
                }
                _ => default.bold.clone(),
            };
            // The Last Shot panel never reads it.
            let bold = if key == "ShotsTable" {
                bold
            } else {
                Vec::new()
            };
            HomePanelSettings {
                values,
                density,
                level,
                bold,
            }
        };
        let default = HomePanelsSettings::default();
        let cards_state = serde_json::from_value::<HomeCardsState>(get("CardsState"))
            .unwrap_or(default.cards_state);
        let flag = |key: &str, d: bool| -> bool { get(key).as_bool().unwrap_or(d) };
        Self {
            last_shot_panel: panel("LastShotPanel", &default.last_shot_panel),
            shots_table: panel("ShotsTable", &default.shots_table),
            cards_state,
            show_shot: flag("ShowShot", default.show_shot),
            show_result: flag("ShowResult", default.show_result),
            show_date: flag("ShowDate", default.show_date),
            auto_hide_empty: flag("AutoHideEmpty", default.auto_hide_empty),
            cockpit_home: LastShotLayout::sanitize_over(get("CockpitHome"), &default.cockpit_home),
            canvas_home: LastShotLayout::sanitize_over(get("CanvasHome"), &default.canvas_home),
            range_hud_home: LastShotLayout::sanitize_over(
                get("RangeHudHome"),
                &default.range_hud_home,
            ),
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
    pub home_panels: HomePanelsSettings,
    /// The hotkey remote: the `Remote` section. New keys only need a
    /// default — a file without the section takes it.
    pub remote: crate::remote::settings::RemoteSettings,
}

impl AppSettings {
    /// Take over the settings of a simulator choice: the path and port the
    /// choice remembers, or — the first time — its defaults (GSPro's program
    /// path, an empty path for the others, the usual port). What is in force
    /// is remembered for the choice being left, so switching back restores
    /// it; Auto and Custom have no defaults of their own and keep whatever
    /// is in force until the app has something to give them. A first pick of
    /// a named choice whose default path is empty carries a path the user
    /// picked over instead of wiping it: a path that is not the choice being
    /// left's default and not the app's default GSPro path survives (browsing
    /// a program under Auto/Custom and then picking its simulator keeps it).
    /// Picking the choice already in force changes nothing. The menu on the
    /// Simulator page is the only place that applies it, and the phone page's
    /// simulator row goes through it too.
    pub fn apply_simulator(&mut self, kind: Simulator) {
        let oc = &mut self.open_connect;
        if oc.simulator == kind {
            return;
        }
        let left = oc.simulator;
        oc.simulator_slots
            .remember(left, &oc.gs_pro_exe, oc.gs_pro_port);
        oc.simulator = kind;
        if let Some(remembered) = oc.simulator_slots.get(kind).cloned() {
            oc.gs_pro_exe = remembered.exe;
            oc.gs_pro_port = remembered.port;
            return;
        }
        // Nothing remembered for this choice yet: a named choice takes its
        // defaults; Auto and Custom keep the path and port in force.
        if !matches!(kind, Simulator::Auto | Simulator::Custom) {
            let default = kind.default_exe();
            // A path the user picked — different from the choice being left's
            // own default and from the app's default GSPro path — is carried
            // over instead of wiped to empty; a stock or empty path takes the
            // new choice's default.
            let stock = oc.gs_pro_exe == left.default_exe() || oc.gs_pro_exe == default_gspro_exe();
            let carried = default.is_empty() && !oc.gs_pro_exe.is_empty() && !stock;
            if !carried {
                oc.gs_pro_exe = default;
            }
        }
        if let Some(port) = kind.default_port() {
            oc.gs_pro_port = port;
        }
    }

    /// Defaults, except for link data and known devices.
    pub fn restored_defaults(&self) -> Self {
        Self {
            monitors: self.monitors.restored_defaults(),
            // Having seen the welcome guide or first-time setup is not a
            // preference to reset.
            application_settings: ApplicationSettings {
                onboarded_v2: self.application_settings.onboarded_v2,
                first_run_setup_done: self.application_settings.first_run_setup_done,
                ..ApplicationSettings::default()
            },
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
    // The MLM model: a file without the key keeps the unit its active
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
    let mut settings = AppSettings {
        application_settings: section(&mut document, "", "ApplicationSettings", &mut ignored),
        open_connect: section(&mut document, "", "OpenConnect", &mut ignored),
        launch_monitor: section(&mut document, "", "LaunchMonitor", &mut ignored),
        putting: section(&mut document, "", "Putting", &mut ignored),
        video: section(&mut document, "", "Video", &mut ignored),
        web: section(&mut document, "", "Web", &mut ignored),
        home_panels: section(&mut document, "", "HomePanels", &mut ignored),
        remote: section(&mut document, "", "Remote", &mut ignored),
        monitors: MonitorsSettings {
            active_monitor,
            rapsodo_model,
            rapsodo_detected,
            mlm2pro: section(&mut monitors, "Monitors.", "Mlm2Pro", &mut ignored),
            sgo: section(&mut monitors, "Monitors.", "SquareGolf", &mut ignored),
            mlm2xpro: section(&mut monitors, "Monitors.", "Mlm2xPro", &mut ignored),
        },
    };
    // The custom slots are always exactly three with usable names, whatever
    // the file carried.
    settings.application_settings.normalize_custom_themes();
    // The remote's limits (layout count, versions, names) are clamped the
    // same way, whatever a hand-edited file carried.
    settings.remote.normalize();
    settings.monitors.follow_chosen_model();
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
///
/// A leaf the document does not carry yet is inserted — the update channel
/// stays out of a fresh file until it is picked, and the phone's first pick
/// goes through here. [`Value::Null`] un-picks: the field's own
/// `skip_serializing_if` writes the key out again, and its absence reads back
/// as the write.
pub fn write_path(settings: &AppSettings, pointer: &str, value: &Value) -> Option<AppSettings> {
    let mut document = settings_document(settings);
    // The version of the layout this document is in, so [`upgrade`] is a
    // no-op: an unversioned document counts as version 0 and would reset
    // values like the alignment gate.
    document
        .as_object_mut()
        .expect("settings are an object")
        .insert(VERSION_KEY.to_string(), CURRENT_VERSION.into());
    // A program path is stored clean (no quotes from "Copy as path").
    let cleaned;
    let value = match value {
        Value::String(text) if pointer.ends_with("/GsProExe") || pointer.ends_with("/Exe") => {
            cleaned = Value::String(clean_program_path(text));
            &cleaned
        }
        other => other,
    };
    set_path(&mut document, pointer, value.clone());
    let parsed = parse(document.as_object()?.clone());
    if !parsed.ignored.is_empty() {
        return None;
    }
    // A theme, model and the like fall back silently; make sure it took.
    // An un-pick (Null) comes back as the key gone — the pick gone with it.
    let after = settings_document(&parsed.settings);
    let read_back = after.pointer(pointer);
    let took = match value {
        Value::Null => read_back.is_none_or(|v| v == &Value::Null),
        other => read_back == Some(other),
    };
    if !took {
        return None;
    }
    Some(parsed.settings)
}

/// Put `value` at `pointer`, inserting the object levels and the leaf the
/// path names when the document does not carry them yet. A segment that
/// cannot hold a value — a scalar in the way, an array index past the end —
/// leaves the document untouched, so the caller's read-back refuses it.
fn set_path(document: &mut Value, pointer: &str, value: Value) {
    let segments: Vec<&str> = pointer.split('/').skip(1).collect();
    let Some((last, parents)) = segments.split_last() else {
        return;
    };
    let mut target = document;
    for segment in parents {
        target = match target {
            Value::Object(map) => map
                .entry(segment.to_string())
                .or_insert_with(|| Value::Object(serde_json::Map::new())),
            Value::Array(list) => match segment.parse::<usize>() {
                Ok(index) => match list.get_mut(index) {
                    Some(slot) => slot,
                    None => return,
                },
                Err(_) => return,
            },
            _ => return,
        };
    }
    match target {
        Value::Object(map) => {
            map.insert(last.to_string(), value);
        }
        Value::Array(list) => {
            // Only a fresh append: an index past the end would leave a hole.
            if let Ok(index) = last.parse::<usize>() {
                if index == list.len() {
                    list.push(value);
                } else if let Some(slot) = list.get_mut(index) {
                    *slot = value;
                }
            }
        }
        _ => {}
    }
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
const UNDO_IGNORED: [&str; 22] = [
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
    // The remote's layouts are edited through the typed operations of the
    // Remote tab and the PC editor, never on the Settings page; its Undo
    // bar does not reach them.
    "/Remote",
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
            // A key only the after document carries: the first pick of a
            // setting a fresh file leaves out (the update channel). Putting
            // it back is un-picking — the Null [`write_path`] takes as the
            // un-pick.
            for (key, bv) in b {
                if !a.contains_key(key) {
                    let child = if path.is_empty() {
                        format!("/{key}")
                    } else {
                        format!("{path}/{key}")
                    };
                    diff_into(child, &Value::Null, bv, out);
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
        "/ApplicationSettings/ContrastLevel" => "Contrast",
        "/ApplicationSettings/DesignStyle" => "Style",
        "/ApplicationSettings/UiLayout" => "Layout",
        "/ApplicationSettings/UiScalePercent" => "App Zoom",
        "/ApplicationSettings/TrayEnabled" => "Enable System Tray",
        "/ApplicationSettings/MinimizeToTray" => "Minimize / Close to Tray",
        "/ApplicationSettings/CustomThemes" => "Custom Theme",
        "/ApplicationSettings/CustomThemes/0/Name" => "Custom Theme Name",
        "/ApplicationSettings/CustomThemes/1/Name" => "Custom Theme Name",
        "/ApplicationSettings/CustomThemes/2/Name" => "Custom Theme Name",
        "/ApplicationSettings/AutoCheckUpdates" => "Check for updates automatically",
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
        "/OpenConnect/SplitPacketsBySimulator/InfiniteTees" => "Split Packets for Infinite Tees",
        "/OpenConnect/SplitPacketsBySimulator/MuniGolf" => "Split Packets for Muni Golf",
        "/OpenConnect/SplitPacketsBySimulator/MaxBogey" => "Split Packets for MaxBogey",
        "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect" => {
            "Split Packets for Pureplay (OpenConnect)"
        }
        "/OpenConnect/WaitForClubData" => "Wait for Club Path",
        "/LaunchMonitor/AutoStartLaunchMonitor" => "Auto-Connect Launch Monitor",
        "/LaunchMonitor/ReconnectInterval" => "Reconnect Wait Time",
        "/LaunchMonitor/CustomExportPath" => "Shot Export Folder",
        "/Monitors/Mlm2Pro/BallType" => "Ball",
        "/Monitors/Mlm2Pro/SendClubSelection" => "Send Selected Club to Launch Monitor",
        "/Monitors/Mlm2Pro/Barometer" => "Air Pressure",
        "/Monitors/Mlm2Pro/Temperature" => "Temperature",
        "/Monitors/Mlm2Pro/SleepSeconds" => "Sleep After",
        "/Monitors/Mlm2Pro/TurnOffSeconds" => "Switch Off After",
        "/Monitors/Mlm2Pro/ShowBallPositionVideo" => {
            "Show Ball Position Video While Placing the Ball"
        }
        "/Monitors/Mlm2Pro/BallVideoCloseDelay" => "Close after ready",
        "/Monitors/Mlm2Pro/BallVideoStayOpen" => "Stay Open After the Ball Is Ready",
        "/Monitors/Mlm2Pro/AutoProvisionWifi" => "Automatically Send Wi-Fi Settings",
        "/Monitors/Mlm2Pro/WifiSsid" => "Wi-Fi Network Name",
        "/Monitors/Mlm2Pro/WifiPassword" => "Wi-Fi Password",
        "/Monitors/SquareGolf/SpinSource" => "Spin",
        "/Monitors/SquareGolf/Hand" => "Hand",
        "/Monitors/SquareGolf/SendClubSelection" => "Send Selected Club to Launch Monitor",
        "/Monitors/SquareGolf/DiscardShotsWithoutSpin" => "Ignore Full Shots Without Spin",
        "/Monitors/SquareGolf/ShowBallPosition" => "Show Ball Position While Placing the Ball",
        "/Monitors/Mlm2xPro/BallType" => "Ball",
        "/Monitors/Mlm2xPro/TrackingMode" => "Tracking Mode",
        "/Monitors/Mlm2xPro/SendClubSelection" => "Send Selected Club to Launch Monitor",
        "/Monitors/Mlm2xPro/DeviceNameFilter" => "Extra Device Name",
        "/Monitors/Mlm2xPro/Barometer" => "Air Pressure",
        "/Monitors/Mlm2xPro/Temperature" => "Temperature",
        "/Monitors/Mlm2xPro/SleepSeconds" => "Sleep After",
        "/Monitors/Mlm2xPro/TurnOffSeconds" => "Switch Off After",
        "/Monitors/Mlm2xPro/ShowBallPositionVideo" => {
            "Show Ball Position Video While Placing the Ball"
        }
        "/Monitors/Mlm2xPro/BallVideoCloseDelay" => "Close after ready",
        "/Monitors/Mlm2xPro/BallVideoStayOpen" => "Stay Open After the Ball Is Ready",
        "/Monitors/Mlm2xPro/ConnectionMode" => "Connection Mode",

        "/Putting/PuttingEnabled" => "Enable Webcam Putting",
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
        "/Video/SaveImpactZip" => "Keep the unit's shot zip files",
        "/Video/AutoOpenShotReplay" => "After Each Shot",
        "/Video/AutoLoadShotHistory" => "Load Previous Shots on Startup",
        "/Video/GroupShotsBySession" => "Save Each Session in Its Own Folder",
        "/Video/DontKeepVideos" => "Play Videos Without Keeping Them",
        "/Video/MaxSavedRounds" => "Keep Shots for",
        "/Video/MaxStorageMb" => "Storage Limit",
        "/Video/PruneVideosOnly" => "Only Delete Videos on Cleanup",
        "/Video/ReduceLiveVideo" => "Reduce Live Video Quality",
        "/Video/DecodeHardware" => "Video Decode Hardware",
        "/Video/EncodeHardware" => "Video Encode Hardware",
        "/Video/ReplayAsPopup" => "After Each Shot (place)",
        "/Video/ReplayWaitForBoth" => "Wait for Both Videos",
        "/Video/ReplayView" => "Shot Replay Videos",
        "/Video/PreloadMode" => "Scrub Preload",
        "/Video/LosslessCompression" => "Lossless Compression",
        "/Video/PopupView" => "Video Popup Videos",
        "/Video/PopupLayout" => "Popup Arrangement",
        "/Video/PopupLingerSecs" => "Popup Closes After",
        "/Web/Enabled" => "Enable Phone & Tablet Page",
        "/Web/Port" => "Phone & Tablet Page Port",
        "/Web/Tls" => "Phone & Tablet Page Connection",
        "/Web/StatusApi" => "Status API (no login)",
        "/Web/StatusApiIntervalMs" => "Status API Stream Interval",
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

/// Keys whose value never travels in a log line: the coded secrets, the
/// network name and the device identities. The SSID is a secret like the
/// password — the trace masks it as "wifi name" — and a home network name
/// gives away a household. A change under one of them is told by its key
/// name alone, and the walk never descends into it, so no serial stored as
/// a key inside the cache can leak either.
const SECRET_KEYS: [&str; 8] = [
    "WifiPassword",
    "WifiSsid",
    "WebApiToken",
    "WebApiUserId",
    "WebApiDeviceId",
    "KmsCache",
    "KnownBluetoothIDs",
    "BluetoothDeviceName",
];

/// One log line per changed setting: the key path and the old and new value
/// for everything that is not secret. The coded values (Wi-Fi password, KMS
/// cache, Web API token and account ids, device names), anything stored as
/// `enc:`, MACs and addresses never travel in a line: those keys are told by
/// their name alone. Called from the single path every live settings change
/// goes through before it is saved.
pub fn log_changed_settings(
    logger: &crate::logger::AppLogger,
    old: &AppSettings,
    new: &AppSettings,
) {
    for line in changed_lines(old, new) {
        logger.info(line);
    }
}

/// The changed lines, empty while nothing changed: one per key that moved,
/// secrets and addresses as `(value hidden)`, and at most a screenful of them
/// so an import cannot flood the log.
fn changed_lines(old: &AppSettings, new: &AppSettings) -> Vec<String> {
    let (Ok(old_json), Ok(new_json)) = (serde_json::to_value(old), serde_json::to_value(new))
    else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    walk_changed("", &old_json, &new_json, &mut lines);
    if lines.len() > 40 {
        let extra = lines.len() - 40;
        lines.truncate(40);
        lines.push(format!("+{extra} more changed"));
    }
    lines
}

fn walk_changed(path: &str, old: &Value, new: &Value, lines: &mut Vec<String>) {
    let (Value::Object(old_map), Value::Object(new_map)) = (old, new) else {
        if old != new {
            lines.push(format!(
                "{path}: {} -> {}",
                render_change(Some(old)),
                render_change(Some(new))
            ));
        }
        return;
    };
    let mut keys: Vec<&String> = old_map.keys().chain(new_map.keys()).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        let child = format!("{path}/{key}");
        if SECRET_KEYS.contains(&key.as_str()) {
            let (o, n) = (old_map.get(key), new_map.get(key));
            if o != n {
                lines.push(format!("{child}: (value hidden)"));
            }
            continue;
        }
        walk_changed(
            &child,
            old_map.get(key).unwrap_or(&Value::Null),
            new_map.get(key).unwrap_or(&Value::Null),
            lines,
        );
    }
}

/// One side of a changed value: the secret-shaped ones (coded, MACs,
/// addresses) as `(value hidden)`, quoted pastes without their quotes,
/// long strings cut, everything else as it is.
fn render_change(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "(absent)".to_string();
    };
    let Value::String(text) = value else {
        return value.to_string();
    };
    if text.starts_with("enc:") || looks_like_address(text) {
        return "(value hidden)".to_string();
    }
    // A quoted paste ("Copy as path") never travels with its quotes: the
    // app names the file without them at start-up, and a change line that
    // carried the quoted form back would undo that.
    let text = text.replace('"', "");
    let text = text.trim();
    if text.chars().count() > 80 {
        return format!("{}…", text.chars().take(80).collect::<String>());
    }
    text.to_string()
}

/// A MAC (six hex pairs) or an IPv4 address (four decimal octets): the two
/// shapes that must never travel in a log line, whatever the key.
fn looks_like_address(value: &str) -> bool {
    let parts: Vec<&str> = value.split([':', '-']).collect();
    if parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return true;
    }
    let octets: Vec<&str> = value.split('.').collect();
    octets.len() == 4
        && octets.iter().all(|p| {
            !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && p.parse::<u8>().is_ok()
        })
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
    use crate::launch_monitor::sgo::settings::{HandSelection, ModelSelection, SpinSource};
    use crate::launch_monitor::LaunchMonitorKind;
    use crate::putting_tracker::NativePuttingConfig;

    /// A job result with values no default or real measurement carries.
    fn distinctive_job(hardware: Option<&str>) -> crate::video::hardware::JobResult {
        crate::video::hardware::JobResult {
            hardware: hardware.map(str::to_string),
            software_ms: 123,
            hardware_ms: hardware.map(|_| 45),
            best_responding: Some("distinctive-decoder".to_string()),
        }
    }

    pub fn settings() -> AppSettings {
        let mut s = AppSettings::default();
        s.home_panels.cards_state = HomeCardsState::TopBar;
        s.home_panels.show_shot = false;
        s.home_panels.show_result = false;
        s.home_panels.show_date = true;
        s.home_panels.auto_hide_empty = false;
        s.home_panels.last_shot_panel = HomePanelSettings {
            values: {
                let mut rev = crate::ui::shot_metrics::TILE_ORDER.to_vec();
                rev.reverse();
                rev
            },
            density: HomeDensity::Comfortable,
            level: Some(LastShotLevel::Standard),
            bold: Vec::new(),
        };
        s.home_panels.shots_table = HomePanelSettings {
            values: {
                let mut rev = crate::ui::shot_metrics::TABLE_ORDER.to_vec();
                rev.truncate(7);
                rev
            },
            density: HomeDensity::Spacious,
            level: None,
            bold: vec![
                crate::ui::shot_metrics::MetricId::BackSpin,
                crate::ui::shot_metrics::MetricId::Carry,
            ],
        };
        // Each layout's Home arrangement, none at its default.
        s.home_panels.cockpit_home = LastShotLayout {
            arrangement: LastShotArrangement::Rows,
            places: [
                LastShotArea::DistributionGrid,
                LastShotArea::BigStats,
                LastShotArea::Values,
                LastShotArea::Drawings,
            ],
            keep_missing: true,
            splits: [0.4, 0.3],
            values: vec![LastShotValuePick {
                id: crate::ui::shot_metrics::MetricId::Carry,
                big: true,
            }],
        };
        s.home_panels.canvas_home = LastShotLayout {
            arrangement: LastShotArrangement::Columns,
            places: [
                LastShotArea::Values,
                LastShotArea::DistributionGrid,
                LastShotArea::BigStats,
                LastShotArea::Drawings,
            ],
            ..LastShotLayout::canvas_home()
        };
        s.home_panels.range_hud_home = LastShotLayout {
            arrangement: LastShotArrangement::TwoByTwo,
            splits: [0.3, 0.7],
            ..LastShotLayout::range_hud_home()
        };
        s.video.replay_stats = ReplayStatsSettings {
            size: ReplayStatsSize::Expanded,
            stats: vec![ReplayStat::Club, ReplayStat::Result],
        };

        s.application_settings.dark_theme = false;
        s.application_settings.theme = AppTheme::Glacier;
        s.application_settings.contrast_level = crate::ui::theme::ContrastLevel::Enhanced;
        s.application_settings.design_style = DesignStyle::ObsidianGlass;
        s.application_settings.ui_layout = UiLayout::Cockpit;
        s.application_settings.cockpit_rail_collapsed = true;
        // One custom slot, named and coloured; the others stay default.
        s.application_settings.custom_themes[0].name = "Distinctive Theme".to_string();
        s.application_settings.custom_themes[0].colors.background = "#101418".to_string();
        s.application_settings.custom_themes[0].colors.accent = "#336699".to_string();
        s.application_settings.debug_console = true;
        s.application_settings.log_level = LogLevel::Trace;
        s.application_settings.rotate_log_on_startup = false;
        s.application_settings.backup_log_on_rotate = true;
        s.application_settings.ui_scale_percent = 137;
        s.application_settings.update_channel = Some(UpdateChannel::Stable);
        s.application_settings.auto_check_updates = false;
        s.application_settings.hide_title_bar = true;
        s.application_settings.tray_enabled = true;
        s.application_settings.minimize_to_tray = true;
        s.application_settings.onboarded_v2 = true;
        s.application_settings.first_run_setup_done = true;

        s.open_connect.simulator = Simulator::Custom;
        s.open_connect.auto_connect = false;
        s.open_connect.tournament_mode = false;
        s.open_connect.auto_start_gs_pro = true;
        s.open_connect.skip_gs_pro_launcher = true;
        s.open_connect.gs_pro_ip = "192.0.2.55".to_string(); // TEST-NET-1
        s.open_connect.gs_pro_port = 1921;
        s.open_connect.gs_pro_exe = "distinctive-gspro.exe".to_string();
        s.open_connect.simulator_slots.gs_pro = Some(RememberedSimulator {
            exe: "distinctive-remembered.exe".to_string(),
            port: 4711,
        });
        s.open_connect.enable_api_relay = true;
        s.open_connect.api_relay_port = 1951;
        s.open_connect.pretend_sgo = true;
        s.open_connect.split_packets = false;
        s.open_connect.split_packets_by_simulator.infinite_tees = true;
        s.open_connect.split_packets_by_simulator.muni_golf = true;
        s.open_connect.split_packets_by_simulator.max_bogey = true;
        s.open_connect
            .split_packets_by_simulator
            .pureplay_open_connect = true;
        s.open_connect.wait_for_club_data = true;
        s.open_connect.open_api_status = false;
        s.open_connect.open_api_include_ball_detected = true;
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
        let layout = LastShotLayout {
            arrangement: LastShotArrangement::Rows,
            places: [
                LastShotArea::Video,
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Optimizer,
            ],
            values: LastShotLayout::default_values()
                .into_iter()
                .rev()
                .enumerate()
                .map(|(i, mut v)| {
                    if i == 0 {
                        v.big = !v.big;
                    }
                    v
                })
                .collect(),
            keep_missing: true,
            splits: [0.7, 0.35],
        };
        s.video.last_shot_layout = layout;
        s.video.last_shot_flight_line = true;
        s.video.show_quality_badge = true;
        s.video.show_ball_tracer = true;
        s.video.show_clubhead_overlay = true;
        s.monitors.mlm2pro.fw6.show_ball_position_video = false;
        s.monitors.mlm2pro.fw6.ball_video_window.scale = 1.75;
        s.monitors.mlm2pro.fw6.ball_video_close_delay = 6.5;
        s.monitors.mlm2pro.fw6.ball_video_stay_open = true;
        s.monitors.mlm2pro.fw6.barometer = 1001.5;
        s.monitors.mlm2pro.fw6.temperature = 11.0;
        s.monitors.mlm2pro.fw6.send_club_selection = false;
        s.monitors.mlm2pro.fw6.sleep_seconds = 300;
        s.monitors.mlm2pro.fw6.turn_off_seconds = 600;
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
        s.monitors.sgo.hand = HandSelection::Left;
        s.monitors.sgo.send_club_selection = false;
        s.monitors.sgo.discard_shots_without_spin = true;
        s.monitors.sgo.show_ball_position = false;
        s.monitors.sgo.ball_window.position = Some([10.0, 20.0]);
        s.monitors.sgo.alignment_window.scale = 2.0;
        s.monitors.sgo.target_angle = 1.5;

        s.monitors.mlm2xpro.connection_mode =
            crate::launch_monitor::mlm2xpro::mode::ConnectionMode::Usb;
        s.monitors.mlm2xpro.device_name_filter = "DistinctiveXpro".to_string();
        s.monitors.mlm2xpro.ball_type = BallType::Range;
        s.monitors.mlm2xpro.tracking_mode = 1;
        s.monitors.mlm2xpro.fw6.barometer = 990.0;
        s.monitors.mlm2xpro.fw6.temperature = 5.0;
        s.monitors.mlm2xpro.fw6.send_club_selection = false;
        s.monitors.mlm2xpro.fw6.sleep_seconds = 600;
        s.monitors.mlm2xpro.fw6.turn_off_seconds = 900;
        s.monitors.mlm2xpro.fw6.show_ball_position_video = false;
        s.monitors.mlm2xpro.fw6.ball_video_window.scale = 1.5;
        s.monitors.mlm2xpro.fw6.ball_video_close_delay = 4.5;
        s.monitors.mlm2xpro.fw6.ball_video_stay_open = true;
        s.monitors.mlm2pro.native_wifi.wifi_ssid = "DistinctiveXproNet".to_string();
        s.monitors.mlm2pro.native_wifi.wifi_phrase = "DistinctiveXproPass".to_string();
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
        s.putting.popup_place = SavedPlace {
            corner: crate::ui::window_place::Corner::TopLeft,
            position: Some([7.0, 8.0]),
            scale: 1.25,
            ..Default::default()
        };

        s.video.alignment_gate_enabled = false;
        s.video.optimizer_enabled = true;
        s.video.auto_download_shot_videos = false;
        s.video.save_impact_zip = true;
        s.video.reduce_live_video = true;
        s.video.auto_open_shot_replay = false;
        s.video.auto_load_shot_history = true;
        s.video.group_shots_by_session = false;
        s.video.dont_keep_videos = true;
        s.video.max_saved_rounds = 5;
        s.video.max_storage_mb = 2048;
        s.video.prune_videos_only = true;
        s.video.auto_resume_tilt_stream = false;
        s.video.alignment_overlay_enabled = false;
        s.video.preload_mode = PreloadMode::FullFrame;
        s.video.lossless_compression = true;
        s.video.replay_view = ReplayAngle::Angle1;
        s.video.replay_window.maximized = true;
        s.video.last_shot_open_at_start = true;
        s.video.last_shot_show_videos = false;
        s.video.last_shot_video = ReplayAngle::Angle1;
        s.video.last_shot_loops = 7;
        s.video.last_shot_window.maximized = true;
        s.web.enabled = true;
        s.web.port = 18_099;
        s.web.tls = WebTlsMode::HttpsOnly;
        s.web.status_api = false;
        s.web.status_api_interval_ms = 100;
        s.video.replay_as_popup = true;
        s.video.replay_wait_for_both = false;
        s.video.popup_view = ReplayAngle::Angle2;
        s.video.popup_layout = ReplayLayout::Stacked;
        s.video.decode_hardware = HwAccelChoice::Software;
        s.video.encode_hardware = HwAccelChoice::Software;
        s.video.hw_detection = Some(crate::video::hardware::Detection {
            app_version: "distinctive".into(),
            ffmpeg: "/distinctive/ffmpeg".into(),
            ffmpeg_version: "distinctive ffmpeg".into(),
            decode: distinctive_job(Some("vaapi")),
            impact_encode: distinctive_job(Some("h264_nvenc")),
            reencode: distinctive_job(None),
        });
        s.video.popup_linger_secs = 9;
        s.video.popup_window.scale = 2.0;
        s.video.ball_pill_enabled = true;
        s.video.ball_pill_when = BallPillWhen::Connected;
        s.video.ball_pill_window.scale = 1.5;
        s.application_settings.main_window.maximized = true;

        // The remote: every field differs from the default.
        s.remote.enabled = true;
        s.remote.bring_to_front = false;
        s.remote.active_layout = "putting".to_string();
        s.remote.overrides.insert(
            "general".to_string(),
            crate::remote::settings::BuiltinOverride {
                hidden: vec!["scorecard".to_string()],
                order: Vec::new(),
                cards: vec![crate::remote::settings::CardOverride {
                    key: None,
                    icon: None,
                    action: "mulligan".to_string(),
                    show_label: Some(false),
                    size: Some(crate::remote::cards::CardSize::Wide),
                    color: Some(crate::remote::cards::CardColor::Accent),
                    double_tap: None,
                    hold: None,
                }],
            },
        );
        s.remote
            .custom_layouts
            .push(crate::remote::settings::CustomLayout {
                id: "cl-distinctive".to_string(),
                name: "Distinctive Layout".to_string(),
                from: "general/gspro".to_string(),
                cards: Vec::new(),
                versions: vec![crate::remote::settings::LayoutVersion {
                    slot: crate::remote::settings::DeviceSlot::TabletLandscape,
                    cards: vec![crate::remote::settings::CardPlacement {
                        action: "mulligan".to_string(),
                        size: crate::remote::cards::CardSize::Large,
                    }],
                }],
            });

        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_path_assigns_inside_an_array_and_appends_only_at_the_end() {
        let mut doc = serde_json::json!({"list": [1, 2, 3]});
        set_path(&mut doc, "/list/1", serde_json::json!(9));
        assert_eq!(doc["list"], serde_json::json!([1, 9, 3]));
        set_path(&mut doc, "/list/3", serde_json::json!(4));
        assert_eq!(doc["list"], serde_json::json!([1, 9, 3, 4]));
        set_path(&mut doc, "/list/9", serde_json::json!(5));
        assert_eq!(doc["list"], serde_json::json!([1, 9, 3, 4]));
    }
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

    /// The change log tells what moved with the old and the new value, and
    /// hides every secret, device id, MAC and address: the key is named, the
    /// value never travels. Equal settings log nothing.
    #[test]
    fn the_change_log_tells_what_moved_and_hides_the_secrets() {
        let mut old = AppSettings::default();
        let mut new = AppSettings::default();
        new.video.reduce_live_video = !new.video.reduce_live_video;
        new.putting.putting_port = old.putting.putting_port + 1111;
        old.monitors.mlm2pro.native_wifi.wifi_phrase = "old-phrase".into();
        new.monitors.mlm2pro.native_wifi.wifi_phrase = "new-phrase".into();
        old.monitors.mlm2pro.known_bluetooth_ids = vec!["DEV-OLD".into()];
        new.monitors.mlm2pro.known_bluetooth_ids = vec!["DEV-NEW".into(), "DEV-NEW2".into()];
        old.open_connect.gs_pro_ip = "192.0.2.11".into();
        new.open_connect.gs_pro_ip = "198.51.100.77".into();
        new.monitors.mlm2pro.native_wifi.wifi_ssid = "TestNetSecret".into();
        old.open_connect.gs_pro_exe = "  \"/old/GSPro.exe\"  ".into();
        new.open_connect.gs_pro_exe = "  \"/new/GSPro.exe\"  ".into();

        let lines = changed_lines(&old, &new);
        let joined = lines.join("\n");
        // The plain changes: the key, the old and the new value.
        assert!(
            lines.iter().any(|l| l.contains("ReduceLiveVideo")),
            "{joined}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("PuttingPort") && l.contains("->")),
            "{joined}"
        );
        // The secret and the device ids: the key, never the values.
        assert!(
            lines
                .iter()
                .any(|l| l.contains("WifiPassword") && l.contains("(value hidden)")),
            "{joined}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("WifiSsid") && l.contains("(value hidden)")),
            "{joined}"
        );
        assert!(!joined.contains("old-phrase") && !joined.contains("new-phrase"));
        assert!(!joined.contains("TestNetSecret"));
        assert!(!joined.contains("DEV-OLD") && !joined.contains("DEV-NEW"));
        // Addresses never travel, whatever the key; the MAC shape is the
        // same rule (checked directly, no natural field carries one here).
        assert!(!joined.contains("192.0.2.11") && !joined.contains("198.51.100.77"));
        assert!(lines.iter().any(|l| l.contains("GsProIp")));
        assert!(looks_like_address("AA:BB:CC:DD:EE:FF"));
        assert!(looks_like_address("84-2F-57-AB-CD-EF"));
        assert!(!looks_like_address("TestNetSecret"));
        // A quoted "Copy as path" paste travels without its quotes, the way
        // the start-up line names the file.
        assert!(joined.contains("/new/GSPro.exe"), "{joined}");
        assert!(!joined.contains("GSPro.exe\""), "{joined}");
        // Equal settings: nothing at all.
        assert!(changed_lines(&old, &old).is_empty());
    }

    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn temp_settings_path(tag: &str) -> (crate::testdirs::TempDirGuard, PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("settings-test-{tag}"));
        let dir = temp_guard.path().to_path_buf();
        fs::create_dir_all(&dir).expect("failed to create temp settings dir");
        (temp_guard, dir.join("Settings.json"))
    }

    fn cleanup(path: &Path) {
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    /// The Last Shot card's display level: a file without it stays unset (the
    /// window height picks), every level survives a write and read, a damaged
    /// value is dropped, and the button cycles through all three.
    #[test]
    fn the_last_shot_level_persists_and_defaults_cleanly() {
        let old = HomePanelsSettings::sanitize(serde_json::json!({
            "LastShotPanel": { "Values": ["Carry"], "Density": "Spacious" }
        }));
        assert_eq!(old.last_shot_panel.level, None);
        let json = serde_json::to_value(&old).unwrap();
        assert!(json["LastShotPanel"].get("Level").is_none());
        for level in LastShotLevel::ALL {
            let mut s = HomePanelsSettings::default();
            s.last_shot_panel.level = Some(level);
            s.last_shot_panel.density = HomeDensity::Spacious;
            let back = HomePanelsSettings::sanitize(serde_json::to_value(&s).unwrap());
            assert_eq!(back, s, "{level:?} survives a restart");
        }
        let bad = HomePanelsSettings::sanitize(serde_json::json!({
            "LastShotPanel": { "Level": "Huge" }
        }));
        assert_eq!(bad.last_shot_panel.level, None);
        let mut level = LastShotLevel::Expanded;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(level);
            level = level.next();
        }
        assert_eq!(seen, LastShotLevel::ALL.to_vec());
        assert_eq!(level, LastShotLevel::Expanded, "the cycle closes");
    }

    /// The Shot Data table's label settings: the number and the result show
    /// by default, the date does not; the three survive a restart, and a
    /// file without the keys keeps the defaults.
    #[test]
    fn the_shot_label_columns_persist_and_default_cleanly() {
        let d = HomePanelsSettings::default();
        assert!(d.show_shot && d.show_result && !d.show_date);
        let old = HomePanelsSettings::sanitize(serde_json::json!({
            "LastShotPanel": { "Values": ["Carry"] }
        }));
        assert!(old.show_shot && old.show_result && !old.show_date);
        let s = HomePanelsSettings {
            show_shot: false,
            show_result: false,
            show_date: true,
            ..Default::default()
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["ShowShot"], false);
        assert_eq!(json["ShowResult"], false);
        assert_eq!(json["ShowDate"], true);
        assert_eq!(
            HomePanelsSettings::sanitize(json),
            s,
            "they survive a restart"
        );
    }

    /// The auto-hide-empty flag: on by default, a file without the key
    /// keeps the default, and a turned-off value survives a restart.
    #[test]
    fn the_auto_hide_empty_flag_defaults_on_and_round_trips() {
        let d = HomePanelsSettings::default();
        assert!(d.auto_hide_empty);
        let old = HomePanelsSettings::sanitize(serde_json::json!({}));
        assert!(
            old.auto_hide_empty,
            "a file without the key keeps the default"
        );
        let s = HomePanelsSettings {
            auto_hide_empty: false,
            ..Default::default()
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["AutoHideEmpty"], false);
        assert_eq!(
            HomePanelsSettings::sanitize(json),
            s,
            "it survives a restart"
        );
    }

    /// The Shot Data bold columns: Ball Speed, Carry and Total by default, a
    /// file without the key takes them, an empty list stays empty (nothing
    /// bold), damaged entries drop, and the list survives a restart.
    #[test]
    fn the_shot_data_bold_columns_default_and_round_trip() {
        use crate::ui::shot_metrics::MetricId;
        let d = HomePanelsSettings::default();
        assert_eq!(
            d.shots_table.bold,
            vec![MetricId::BallSpeed, MetricId::Carry, MetricId::Total]
        );
        let old = HomePanelsSettings::sanitize(serde_json::json!({
            "ShotsTable": { "Values": ["Carry"] }
        }));
        assert_eq!(
            old.shots_table.bold, d.shots_table.bold,
            "no key: the defaults"
        );
        let none = HomePanelsSettings::sanitize(serde_json::json!({
            "ShotsTable": { "Bold": [] }
        }));
        assert!(none.shots_table.bold.is_empty(), "an empty list is kept");
        let mut s = HomePanelsSettings::default();
        s.shots_table.bold = vec![MetricId::Smash, MetricId::Total];
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(
            json["ShotsTable"]["Bold"],
            serde_json::json!(["Smash", "Total"])
        );
        assert_eq!(HomePanelsSettings::sanitize(json), s);
        let bad = HomePanelsSettings::sanitize(serde_json::json!({
            "ShotsTable": { "Bold": ["Carry", "Carry", "Nope", 3] }
        }));
        assert_eq!(bad.shots_table.bold, vec![MetricId::Carry]);
    }

    /// The Home panels section reads tolerantly: unknown and repeated ids
    /// drop, a damaged list or density falls back to the default, and what
    /// survives writes back as it read.
    #[test]
    fn the_home_panels_section_reads_tolerantly() {
        use crate::ui::shot_metrics::MetricId;
        let value = serde_json::json!({
            "LastShotPanel": {
                "Values": ["Carry", "Carry", "Nonsense", 5],
                "Density": "Wide"
            },
            "ShotsTable": { "Values": "broken" },
            "CardsState": 7,
        });
        let parsed = HomePanelsSettings::sanitize(value);
        assert_eq!(parsed.last_shot_panel.values, vec![MetricId::Carry]);
        assert_eq!(parsed.last_shot_panel.density, HomeDensity::Compact);
        assert_eq!(
            parsed.shots_table.values,
            crate::ui::shot_metrics::TABLE_DEFAULT.to_vec(),
            "a damaged list falls back to the default"
        );
        assert_eq!(parsed.cards_state, HomeCardsState::Expanded);
        let back = serde_json::to_value(&parsed).expect("serialize");
        assert_eq!(HomePanelsSettings::sanitize(back), parsed);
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

    /// The Last Shot window's layout round-trips through a settings file,
    /// and a damaged one falls back value by value: an unknown name drops
    /// only that entry, repeats collapse, a bad arrangement, place or ratio
    /// falls back to its default, and a missing values list falls back to
    /// the default picks while an empty one stays empty.
    /// Each layout's Home arrangement has its own default (Cockpit holds the
    /// distribution grid, the Range HUD the big stats first), survives a
    /// round trip with the new area kinds, and a damaged one falls back to
    /// that layout's own default, not the Last Shot window's.
    #[test]
    fn home_layouts_have_their_own_defaults_and_roundtrip() {
        let d = HomePanelsSettings::default();
        assert!(d
            .cockpit_home
            .places
            .contains(&LastShotArea::DistributionGrid));
        assert_eq!(d.range_hud_home.places[0], LastShotArea::BigStats);
        assert_eq!(d.range_hud_home.arrangement, LastShotArrangement::LargeTop);
        assert_ne!(d.cockpit_home, LastShotLayout::default());
        assert_ne!(d.cockpit_home, d.canvas_home);
        // The Last Shot window's own default is untouched: no new kinds.
        assert_eq!(
            LastShotLayout::default().places,
            [
                LastShotArea::Values,
                LastShotArea::Drawings,
                LastShotArea::Video,
                LastShotArea::Optimizer
            ]
        );
        let mut s = d.clone();
        s.canvas_home.places = [
            LastShotArea::DistributionGrid,
            LastShotArea::BigStats,
            LastShotArea::Values,
            LastShotArea::Drawings,
        ];
        s.canvas_home.arrangement = LastShotArrangement::Rows;
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["CanvasHome"]["Places"][0], "DistributionGrid");
        assert_eq!(json["CanvasHome"]["Places"][1], "BigStats");
        assert_eq!(HomePanelsSettings::sanitize(json), s);
        let damaged = HomePanelsSettings::sanitize(serde_json::json!({
            "CockpitHome": { "Places": ["Values", "Values", "Video", 3], "Arrangement": "Bogus" },
            "RangeHudHome": 7,
        }));
        assert_eq!(damaged.cockpit_home, d.cockpit_home);
        assert_eq!(damaged.range_hud_home, d.range_hud_home);
    }

    #[test]
    fn ball_pill_settings_default_off_round_trip_and_reset() {
        let d = AppSettings::default();
        assert!(!d.video.ball_pill_enabled, "off by default");
        assert_eq!(d.video.ball_pill_when, BallPillWhen::Waiting);
        assert_eq!(d.video.ball_pill_window, SavedPlace::default());
        // An old file without the keys gets the defaults.
        let old = read(&format!(
            r#"{{ "SettingsVersion": {CURRENT_VERSION}, "Video": {{}} }}"#
        ));
        assert!(!old.video.ball_pill_enabled);
        assert_eq!(old.video.ball_pill_when, BallPillWhen::Waiting);
        // A bad value gets the default without touching the others.
        let bad = read(&format!(
            r#"{{ "SettingsVersion": {CURRENT_VERSION}, "Video": {{ "BallPillEnabled": true, "BallPillWhen": "Never" }} }}"#
        ));
        assert!(bad.video.ball_pill_enabled);
        assert_eq!(bad.video.ball_pill_when, BallPillWhen::Waiting);
        // PascalCase keys round-trip, the place included.
        let mut s = AppSettings::default();
        s.video.ball_pill_enabled = true;
        s.video.ball_pill_when = BallPillWhen::Connected;
        s.video.ball_pill_window.scale = 1.5;
        s.video.ball_pill_window.position = Some([10.0, 20.0]);
        let json = serde_json::to_string_pretty(&s).unwrap();
        for key in [
            "\"BallPillEnabled\": true",
            "\"BallPillWhen\": \"Connected\"",
            "\"BallPillWindow\"",
        ] {
            assert!(json.contains(key), "{key}");
        }
        let mut value: Value = serde_json::from_str(&json).unwrap();
        value[crate::settings_upgrade::VERSION_KEY] = CURRENT_VERSION.into();
        let back = read(&value.to_string());
        assert_eq!(back.video.ball_pill_when, BallPillWhen::Connected);
        assert_eq!(back.video.ball_pill_window, s.video.ball_pill_window);
        // Restoring the defaults puts all three back.
        let reset = back.restored_defaults();
        assert!(!reset.video.ball_pill_enabled);
        assert_eq!(reset.video.ball_pill_when, BallPillWhen::Waiting);
        assert_eq!(reset.video.ball_pill_window, SavedPlace::default());
    }

    #[test]
    fn status_api_interval_round_trips_clamps_and_resets() {
        assert_eq!(
            WebSettings::default().status_api_interval_ms,
            STATUS_API_INTERVAL_DEFAULT_MS
        );
        // Missing key falls back to the default.
        let missing = read(&format!(
            r#"{{ "SettingsVersion": {CURRENT_VERSION}, "Web": {{}} }}"#
        ));
        assert_eq!(missing.web.status_api_interval_ms, 250);
        // Out-of-range values clamp on load.
        let low = read(&format!(
            r#"{{ "SettingsVersion": {CURRENT_VERSION}, "Web": {{ "StatusApiIntervalMs": 10 }} }}"#
        ));
        assert_eq!(low.web.status_api_interval_ms, 50);
        let high = read(&format!(
            r#"{{ "SettingsVersion": {CURRENT_VERSION}, "Web": {{ "StatusApiIntervalMs": 5000 }} }}"#
        ));
        assert_eq!(high.web.status_api_interval_ms, 1000);
        // Non-integer or negative values fall back to the default.
        for garbage in [r#""fast""#, "-5", "true", "null"] {
            let parsed = read(&format!(
                r#"{{ "SettingsVersion": {CURRENT_VERSION}, "Web": {{ "StatusApiIntervalMs": {garbage} }} }}"#
            ));
            assert_eq!(
                parsed.web.status_api_interval_ms, 250,
                "garbage value {garbage}"
            );
        }
        // Valid value round-trips under the PascalCase key.
        let mut s = AppSettings::default();
        s.web.status_api_interval_ms = 100;
        let json = serde_json::to_string_pretty(&s).unwrap();
        assert!(json.contains("\"StatusApiIntervalMs\": 100"));
        let mut value: Value = serde_json::from_str(&json).unwrap();
        value[crate::settings_upgrade::VERSION_KEY] = CURRENT_VERSION.into();
        let back = read(&value.to_string());
        assert_eq!(back.web.status_api_interval_ms, 100);
        // restored_defaults resets it back to 250.
        assert_eq!(back.restored_defaults().web.status_api_interval_ms, 250);
    }

    #[test]
    fn last_shot_layout_roundtrips_and_tolerates_damage() {
        use crate::ui::shot_metrics::MetricId;
        // A customized layout survives save + load unchanged.
        let mut settings = AppSettings::default();
        let layout = LastShotLayout {
            arrangement: LastShotArrangement::LargeRight,
            places: [
                LastShotArea::Video,
                LastShotArea::Drawings,
                LastShotArea::Values,
                LastShotArea::Optimizer,
            ],
            values: vec![
                LastShotValuePick {
                    id: MetricId::SpinRate,
                    big: true,
                },
                LastShotValuePick {
                    id: MetricId::Carry,
                    big: false,
                },
            ],
            keep_missing: true,
            splits: [0.3, 0.7],
        };
        settings.video.last_shot_layout = layout.clone();
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(read(&json).video.last_shot_layout, layout);

        // A damaged layout: every piece falls back on its own, the rest stands.
        let damaged = r#"{
            "Video": {
                "LastShotLayout": {
                    "Arrangement": "Nonsense",
                    "Places": ["Values", "Values", "Nonsense", "Video"],
                    "Values": [
                        { "Id": "Carry", "Big": true },
                        { "Id": "Carry", "Big": false },
                        { "Id": "NoSuchMetric", "Big": true },
                        { "Id": "SpinRate" }
                    ],
                    "KeepMissing": "yes",
                    "Splits": ["abc", 5.0]
                }
            }
        }"#;
        let parsed = read(damaged);
        let layout = &parsed.video.last_shot_layout;
        assert_eq!(layout.arrangement, LastShotArrangement::Auto);
        assert_eq!(layout.places, LastShotLayout::default().places);
        assert_eq!(
            layout.values,
            vec![
                LastShotValuePick {
                    id: MetricId::Carry,
                    big: true,
                },
                LastShotValuePick {
                    id: MetricId::SpinRate,
                    big: false,
                },
            ]
        );
        assert!(!layout.keep_missing);
        assert_eq!(layout.splits, LAST_SHOT_DEFAULT_SPLITS);

        // A missing or damaged values list falls back to the default picks;
        // an empty saved list stays empty (every value off is a choice).
        let no_values = r#"{ "Video": { "LastShotLayout": { "Arrangement": "Rows" } } }"#;
        assert_eq!(
            read(no_values).video.last_shot_layout.values,
            LastShotLayout::default_values()
        );
        let empty_values = r#"{ "Video": { "LastShotLayout": { "Values": [] } } }"#;
        assert!(read(empty_values).video.last_shot_layout.values.is_empty());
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
        assert!(
            !loaded
                .open_connect
                .split_packets_by_simulator
                .pureplay_open_connect
        );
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

    #[test]
    fn auto_check_updates_is_on_by_default_and_round_trips() {
        assert!(
            AppSettings::default()
                .application_settings
                .auto_check_updates
        );
        // An existing file without the key keeps the check on.
        let old = read(r#"{"ApplicationSettings": {"UiScalePercent": 120}}"#);
        assert!(old.application_settings.auto_check_updates);
        let off = read(r#"{"ApplicationSettings": {"AutoCheckUpdates": false}}"#);
        assert!(!off.application_settings.auto_check_updates);
        // An unusable value takes the default, and Restore Defaults turns it on.
        let bad = read(r#"{"ApplicationSettings": {"AutoCheckUpdates": "no"}}"#);
        assert!(bad.application_settings.auto_check_updates);
        let mut settings = AppSettings::default();
        settings.application_settings.auto_check_updates = false;
        let json = settings_document(&settings).to_string();
        assert!(json.contains("\"AutoCheckUpdates\":false"), "{json}");
        assert!(
            settings
                .restored_defaults()
                .application_settings
                .auto_check_updates
        );
    }

    /// The update channel: unset stays out of the file (a fresh file never
    /// carries it), a pick round-trips as its name and overrides the build's
    /// own channel, and a damaged value falls back to unset.
    #[test]
    fn update_channel_roundtrips_and_stays_out_of_the_file_unless_picked() {
        // Unset: no key in the document at all, and the channel in force is
        // the build's own.
        let fresh = AppSettings::default();
        let json = serde_json::to_string(&fresh).unwrap();
        assert!(!json.contains("UpdateChannel"), "{json}");
        assert_eq!(read(&json), fresh);
        assert_eq!(
            fresh.application_settings.effective_update_channel(),
            if crate::updates::is_preview_build() {
                UpdateChannel::Preview
            } else {
                UpdateChannel::Stable
            }
        );
        // A pick round-trips as its name.
        for channel in UpdateChannel::ALL {
            let mut settings = AppSettings::default();
            settings.application_settings.update_channel = Some(channel);
            let json = serde_json::to_string_pretty(&settings).unwrap();
            assert!(
                json.contains(&format!("\"UpdateChannel\": \"{}\"", channel.name())),
                "{json}"
            );
            assert_eq!(read(&json), settings, "{channel:?}");
            assert_eq!(
                settings.application_settings.effective_update_channel(),
                channel
            );
        }
        // A damaged value leaves the channel unset, the rest of the file as
        // it is.
        for raw in [
            r#"{"ApplicationSettings": {"UpdateChannel": null}}"#,
            r#"{"ApplicationSettings": {"UpdateChannel": "Neon"}}"#,
            r#"{"ApplicationSettings": {"UpdateChannel": 3}}"#,
        ] {
            assert_eq!(read(raw).application_settings.update_channel, None, "{raw}");
        }
    }

    /// The hidden title bar switch: a file without the key keeps today's
    /// behaviour (off); `true` loads as on; the restore default is off.
    #[test]
    fn the_hidden_title_bar_switch_loads_and_restores() {
        assert!(
            !read(r#"{"ApplicationSettings": {}}"#)
                .application_settings
                .hide_title_bar
        );
        assert!(!AppSettings::default().application_settings.hide_title_bar);
        assert!(
            read(r#"{"ApplicationSettings": {"HideTitleBar": true}}"#)
                .application_settings
                .hide_title_bar
        );
        // A damaged value is the default, not an error.
        assert!(
            !read(r#"{"ApplicationSettings": {"HideTitleBar": 3}}"#)
                .application_settings
                .hide_title_bar
        );
        let restored = AppSettings {
            application_settings: ApplicationSettings {
                hide_title_bar: true,
                ..ApplicationSettings::default()
            },
            ..AppSettings::default()
        }
        .restored_defaults();
        assert!(!restored.application_settings.hide_title_bar);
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
        // A first pick of MaxBogey takes its port; the path the user picked
        // under Muni Golf comes along (it is not Muni's default), and the
        // app never invents a path for a simulator it does not know one for.
        settings.open_connect.gs_pro_exe = r"C:\keep\me.exe".to_string();
        settings.apply_simulator(Simulator::MaxBogey);
        assert_eq!(settings.open_connect.gs_pro_port, 921);
        assert_eq!(settings.open_connect.simulator, Simulator::MaxBogey);
        assert_eq!(settings.open_connect.gs_pro_exe, r"C:\keep\me.exe");
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_port, 921);
        assert_eq!(settings.open_connect.simulator, Simulator::GsPro);
        assert_eq!(
            settings.open_connect.gs_pro_exe,
            r"C:\GSProV1\Core\GSP\GSPro.exe"
        );
        // Auto and Custom keep the port the user has.
        settings.open_connect.gs_pro_port = 1921;
        settings.apply_simulator(Simulator::Auto);
        settings.apply_simulator(Simulator::Custom);
        assert_eq!(settings.open_connect.gs_pro_port, 1921);
    }

    /// The Muni → GSPro → Muni round trip: a typed path and a changed port
    /// survive the detour, and GSPro keeps its own values.
    #[test]
    fn simulator_slots_remember_the_path_and_port_per_choice() {
        let mut settings = AppSettings::default();
        settings.apply_simulator(Simulator::MuniGolf);
        // A first pick: the usual port, no path.
        assert_eq!(settings.open_connect.gs_pro_port, MUNI_GOLF_PORT);
        assert_eq!(settings.open_connect.gs_pro_exe, "");
        // The user changes both under Muni.
        settings.open_connect.gs_pro_port = 1234;
        settings.open_connect.gs_pro_exe = r"D:\muni\muni.exe".into();
        // Away to GSPro: Muni's values are remembered, GSPro takes its own
        // defaults (its usual path and port, not Muni's).
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(
            settings.open_connect.gs_pro_exe,
            r"C:\GSProV1\Core\GSP\GSPro.exe"
        );
        assert_eq!(settings.open_connect.gs_pro_port, GSPRO_PORT);
        assert_eq!(
            settings
                .open_connect
                .simulator_slots
                .get(Simulator::MuniGolf),
            Some(&RememberedSimulator {
                exe: r"D:\muni\muni.exe".into(),
                port: 1234,
            })
        );
        // Back to Muni: both come back exactly as they were.
        settings.apply_simulator(Simulator::MuniGolf);
        assert_eq!(settings.open_connect.gs_pro_exe, r"D:\muni\muni.exe");
        assert_eq!(settings.open_connect.gs_pro_port, 1234);
        // GSPro keeps what the user typed under it: away and back.
        settings.apply_simulator(Simulator::GsPro);
        settings.open_connect.gs_pro_exe = r"D:\gspro.exe".into();
        settings.open_connect.gs_pro_port = 1921;
        settings.apply_simulator(Simulator::InfiniteTees);
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_exe, r"D:\gspro.exe");
        assert_eq!(settings.open_connect.gs_pro_port, 1921);
    }

    /// A first pick of a named choice takes its defaults even when something
    /// else is in force; picking the choice already in force changes nothing
    /// (the menu cannot do it, the phone page can send it).
    #[test]
    fn a_first_pick_takes_the_defaults_and_a_repeated_pick_is_a_no_op() {
        let mut settings = AppSettings::default();
        settings.open_connect.gs_pro_exe = r"C:\typed\by\the\user.exe".into();
        settings.open_connect.gs_pro_port = 4321;
        // GSPro was never picked: it takes its default path and port, not
        // what is in force.
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_exe, default_gspro_exe());
        assert_eq!(settings.open_connect.gs_pro_port, GSPRO_PORT);
        // Picking GSPro again keeps the user's edits.
        settings.open_connect.gs_pro_port = 5555;
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_port, 5555);
        assert_eq!(settings.open_connect.gs_pro_exe, default_gspro_exe());
    }

    /// Auto and Custom have no memory of their own: switching to them keeps
    /// the path and port in force, exactly as before the slots existed.
    #[test]
    fn auto_and_custom_keep_what_is_in_force() {
        let mut settings = AppSettings::default();
        settings.open_connect.gs_pro_exe = r"C:\typed\by\the\user.exe".into();
        settings.open_connect.gs_pro_port = 4321;
        settings.apply_simulator(Simulator::Auto);
        assert_eq!(
            settings.open_connect.gs_pro_exe,
            r"C:\typed\by\the\user.exe"
        );
        assert_eq!(settings.open_connect.gs_pro_port, 4321);
        settings.apply_simulator(Simulator::Custom);
        assert_eq!(
            settings.open_connect.gs_pro_exe,
            r"C:\typed\by\the\user.exe"
        );
        assert_eq!(settings.open_connect.gs_pro_port, 4321);
        // A named detour takes over while it is picked... the path the user
        // picked under Auto comes along (it is not Auto's, nor Muni's,
        // default).
        settings.apply_simulator(Simulator::MuniGolf);
        assert_eq!(
            settings.open_connect.gs_pro_exe,
            r"C:\typed\by\the\user.exe"
        );
        assert_eq!(settings.open_connect.gs_pro_port, MUNI_GOLF_PORT);
        // ...and is still in force when the user comes back to Auto: Auto
        // has nothing to give them.
        settings.apply_simulator(Simulator::Auto);
        assert_eq!(
            settings.open_connect.gs_pro_exe,
            r"C:\typed\by\the\user.exe"
        );
        assert_eq!(settings.open_connect.gs_pro_port, MUNI_GOLF_PORT);
    }

    /// The tester's scenario: browse a program under Auto, then pick the
    /// simulator it belongs to — the path must survive the first pick, not
    /// be wiped to empty. A stock path (the choice being left's own default)
    /// is not "picked": the first pick takes the new choice's default.
    #[test]
    fn a_picked_path_survives_a_first_pick_and_a_stock_path_does_not() {
        // Auto with a browsed path -> the first pick of Muni Golf keeps it.
        let mut settings = AppSettings::default();
        settings.open_connect.gs_pro_exe = r"D:\muni\muni.exe".into();
        settings.apply_simulator(Simulator::MuniGolf);
        assert_eq!(settings.open_connect.gs_pro_exe, r"D:\muni\muni.exe");
        assert_eq!(settings.open_connect.gs_pro_port, MUNI_GOLF_PORT);
        // Leaving Muni remembers it for Muni; Auto keeps it in force, and
        // picking Muni again restores the remembered entry.
        settings.apply_simulator(Simulator::Auto);
        assert_eq!(settings.open_connect.gs_pro_exe, r"D:\muni\muni.exe");
        settings.apply_simulator(Simulator::MuniGolf);
        assert_eq!(settings.open_connect.gs_pro_exe, r"D:\muni\muni.exe");
        // A stock GSPro path takes Muni's empty default on the first pick.
        let mut settings = AppSettings::default();
        settings.apply_simulator(Simulator::GsPro);
        assert_eq!(settings.open_connect.gs_pro_exe, default_gspro_exe());
        settings.apply_simulator(Simulator::MuniGolf);
        assert_eq!(settings.open_connect.gs_pro_exe, "");
    }

    /// The style and the layout default for old files, round-trip by name and
    /// fall back to the default for a null, unknown or malformed value without
    /// touching the other settings.
    #[test]
    fn design_style_and_ui_layout_roundtrip_and_default() {
        let app = read("{}").application_settings;
        assert_eq!(app.design_style, DesignStyle::LiquidSlate);
        assert_eq!(app.ui_layout, UiLayout::Classic);
        for style in DesignStyle::ALL {
            for layout in UiLayout::ALL {
                let mut settings = AppSettings::default();
                settings.application_settings.design_style = style;
                settings.application_settings.ui_layout = layout;
                let json = serde_json::to_string(&settings).unwrap();
                assert!(json.contains(&format!("\"DesignStyle\":\"{}\"", style.name())));
                assert!(json.contains(&format!("\"UiLayout\":\"{}\"", layout.name())));
                let back = read(&json).application_settings;
                assert_eq!((back.design_style, back.ui_layout), (style, layout));
            }
        }
        for raw in ["null", "\"Nope\"", "7", "{}", "\"\""] {
            let json = format!(
                "{{\"ApplicationSettings\":{{\"DesignStyle\":{raw},\"UiLayout\":{raw},\"DarkTheme\":false}}}}"
            );
            let app = read(&json).application_settings;
            assert_eq!(app.design_style, DesignStyle::LiquidSlate, "{raw}");
            assert_eq!(app.ui_layout, UiLayout::Classic, "{raw}");
            assert!(!app.dark_theme, "{raw}: the other settings survive");
        }
        let app = read(
            r#"{"ApplicationSettings":{"DesignStyle":"tacticalpro","UiLayout":" RangeHud "}}"#,
        )
        .application_settings;
        assert_eq!(app.design_style, DesignStyle::TacticalPro);
        assert_eq!(app.ui_layout, UiLayout::RangeHud);
    }

    /// The slots survive a save and load, and a damaged entry falls back to
    /// nothing remembered for that choice alone, without touching the others.
    #[test]
    fn simulator_slots_roundtrip_and_tolerate_bad_values() {
        let mut settings = AppSettings::default();
        settings.apply_simulator(Simulator::MuniGolf);
        settings.open_connect.gs_pro_exe = r"D:\muni.exe".into();
        settings.apply_simulator(Simulator::InfiniteTees);
        settings.open_connect.gs_pro_exe = r"D:\it.exe".into();
        settings.apply_simulator(Simulator::MaxBogey);
        settings.open_connect.gs_pro_exe = r"D:\max.exe".into();
        settings.apply_simulator(Simulator::GsPro);
        // Muni, Infinite Tees and MaxBogey are all remembered now.
        for kind in [
            Simulator::MuniGolf,
            Simulator::InfiniteTees,
            Simulator::MaxBogey,
        ] {
            assert!(
                settings.open_connect.simulator_slots.get(kind).is_some(),
                "{kind:?} should be remembered"
            );
        }
        let json = serde_json::to_value(&settings.open_connect).unwrap();
        let loaded: OpenConnectSettings = serde_json::from_value(json).unwrap();
        assert_eq!(
            loaded.simulator_slots,
            settings.open_connect.simulator_slots
        );
        // A damaged entry falls back alone; the rest stand.
        let mut broken = serde_json::to_value(&settings.open_connect).unwrap();
        broken["SimulatorSlots"]["MuniGolf"] = serde_json::json!({ "Port": "nope" });
        broken["SimulatorSlots"]["InfiniteTees"] = serde_json::json!("not an object");
        let loaded: OpenConnectSettings = serde_json::from_value(broken).unwrap();
        assert_eq!(loaded.simulator_slots.muni_golf, None);
        assert_eq!(loaded.simulator_slots.infinite_tees, None);
        assert!(loaded.simulator_slots.max_bogey.is_some());
        // An old file without the key takes the default.
        let old = serde_json::json!({ "GsProPort": 999 });
        let loaded: OpenConnectSettings = serde_json::from_value(old).unwrap();
        assert_eq!(loaded.simulator_slots, SimulatorSlots::default());
        assert_eq!(loaded.gs_pro_port, 999);
    }

    #[test]
    fn theme_settings_roundtrip_and_tolerate_old_or_bad_values() {
        for theme in AppTheme::ALL {
            let mut settings = AppSettings::default();
            settings.application_settings.theme = theme;
            settings.application_settings.contrast_level = crate::ui::theme::ContrastLevel::High;
            let json = serde_json::to_string_pretty(&settings).unwrap();
            assert!(json.contains(&format!("\"Theme\": \"{}\"", theme.name())));
            assert!(json.contains("\"ContrastLevel\": \"High\""));
            assert!(!json.contains("HighContrast"));
            assert_eq!(read(&json), settings);
        }
        // Every level survives a round-trip under its own name.
        for level in crate::ui::theme::ContrastLevel::ALL {
            let mut settings = AppSettings::default();
            settings.application_settings.contrast_level = level;
            let json = serde_json::to_string(&settings).unwrap();
            assert!(
                json.contains(&format!("\"ContrastLevel\":\"{}\"", level.name())),
                "{level:?}: {json}"
            );
            assert_eq!(
                read(&json).application_settings.contrast_level,
                level,
                "{level:?}"
            );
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
            assert!(!app.dark_theme);
            assert_eq!(
                app.contrast_level,
                crate::ui::theme::ContrastLevel::Standard,
                "{raw}"
            );
        }
    }

    /// The custom theme slots: stored by name like any theme, always exactly
    /// three after loading, and every value inside loads alone — a bad name,
    /// a bad colour or a wrong type falls back on its own, never taking the
    /// rest of the slot or the file with it.
    #[test]
    fn custom_theme_slots_roundtrip_and_tolerate_bad_values() {
        // The custom variants round-trip by their stored name.
        for theme in [AppTheme::Custom1, AppTheme::Custom2, AppTheme::Custom3] {
            let mut settings = AppSettings::default();
            settings.application_settings.theme = theme;
            let json = serde_json::to_string(&settings).unwrap();
            assert!(json.contains(&format!("\"Theme\":\"{}\"", theme.name())));
            assert_eq!(read(&json).application_settings.theme, theme);
        }
        // A named, coloured, copied slot survives unchanged.
        let mut settings = AppSettings::default();
        settings.application_settings.custom_themes[1].name = "My Theme".into();
        settings.application_settings.custom_themes[1]
            .colors
            .background = "#101820".into();
        settings.application_settings.custom_themes[1].colors.accent = "#3366cc".into();
        settings.application_settings.custom_themes[1].copied = CopiedVariant {
            theme: AppTheme::Sunset,
            dark: false,
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(read(&json), settings);

        // A file without the key (every old file) gets the three defaults.
        let app = read(r#"{"ApplicationSettings": {"DarkTheme": false}}"#).application_settings;
        assert_eq!(app.custom_themes.len(), 3);
        assert_eq!(app.custom_themes[0].name, "Custom 1");
        assert_eq!(app.custom_themes[2].name, "Custom 3");
        assert_eq!(
            app.custom_themes[0],
            CustomTheme::default_with_slot(0),
            "the defaults are copies of Default (dark)"
        );
        // A long list is cut to three.
        let app = read(
            r#"{"ApplicationSettings": {"CustomThemes": [
                {"Name": "A"}, {"Name": "B"}, {"Name": "C"}, {"Name": "D"}
            ]}}"#,
        )
        .application_settings;
        assert_eq!(app.custom_themes.len(), 3);
        assert_eq!(app.custom_themes[2].name, "C");

        // One bad value per kind falls back alone.
        let app = read(
            r##"{"ApplicationSettings": {"CustomThemes": [
                {"Name": "Half Broken",
                 "Copied": {"Theme": "Fairway", "Dark": true},
                 "Colors": {"Background": "#101820", "Card": "oops",
                            "Text": null, "Accent": 42}}
            ]}}"##,
        )
        .application_settings;
        let slot = &app.custom_themes[0];
        assert_eq!(slot.name, "Half Broken");
        assert_eq!(
            slot.copied,
            CopiedVariant {
                theme: AppTheme::Fairway,
                dark: true
            }
        );
        assert_eq!(slot.colors.background, "#101820", "the good value stays");
        assert_eq!(slot.colors.card, "oops", "a bad colour is kept as typed");
        assert_eq!(slot.colors.text, "", "null becomes absent");
        assert_eq!(slot.colors.accent, "", "a wrong type becomes absent");
        // The app reads the fallbacks from the copied variant, one by one.
        let colors = slot.base_colors();
        let builtin = crate::ui::theme::BaseColors::from_builtin(AppTheme::Fairway, true);
        assert_eq!(
            colors.background,
            eframe::egui::Color32::from_rgb(0x10, 0x18, 0x20)
        );
        assert_eq!(colors.card, builtin.card);
        assert_eq!(colors.text, builtin.text);
        assert_eq!(colors.accent, builtin.accent);
        assert_eq!(colors.error, builtin.error);

        // A slot whose whole object is unusable still loads as a default-ish
        // slot: the name falls back, the colours to the copied variant's.
        let app = read(r#"{"ApplicationSettings": {"CustomThemes": [null, {"Name": ""}]}}"#)
            .application_settings;
        assert_eq!(app.custom_themes.len(), 3);
        assert_eq!(
            app.custom_themes[0].name, "Custom 1",
            "a null slot is the default"
        );
        assert_eq!(
            app.custom_themes[1].name, "Custom 2",
            "an empty name is the default"
        );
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
        assert_eq!(parsed.monitors.mlm2pro.connection_mode, ConnectionMode::Usb);
        assert_eq!(parsed.monitors.mlm2pro.native_wifi.wifi_ssid, "SimNet");
    }

    /// The dropped AutoWake key: an old file that has it loads fine, keeps
    /// its other values, and the next save no longer writes it.
    #[test]
    fn an_old_auto_wake_key_loads_and_is_not_saved_again() {
        let (_keep, path) = temp_settings_path("auto-wake");
        let mut json = flat_settings_json();
        json["Monitors"] = serde_json::json!({ "Mlm2Pro": {
            "ConnectionMode": "Usb",
            "AutoWake": false
        } });
        fs::write(&path, json.to_string()).unwrap();
        let loaded = load_settings(&path);
        assert_eq!(loaded.monitors.mlm2pro.connection_mode, ConnectionMode::Usb);
        save_settings(&path, &loaded).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("AutoWake"), "AutoWake was written again");
        let again = load_settings(&path);
        assert_eq!(again.monitors.mlm2pro.connection_mode, ConnectionMode::Usb);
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
        assert_eq!(saved.monitors.mlm2pro.usb.usb_bridge, UsbBridge::TetherKit);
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
            assert_eq!(
                parsed.monitors.mlm2pro.native_wifi.wifi_ssid, "Kept",
                "{bad}"
            );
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
        let (_keep, path) = temp_settings_path("wifi");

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
        let (_keep, path) = temp_settings_path("plain");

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
        let (_keep, path) = temp_settings_path("bootstrap");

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
        let (_keep, path) = temp_settings_path("bootstrap-plain");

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

    /// The one "After Each Shot" choice reads and writes the two existing
    /// keys — no key of its own: every choice round-trips from either
    /// starting state, and "Don't Show" keeps the place it was given.
    #[test]
    fn after_each_shot_maps_onto_the_two_existing_keys() {
        use crate::settings::AfterEachShot;
        let mut video = VideoSettings::default();
        // The defaults: open in the Shot Replay Window.
        assert_eq!(AfterEachShot::of(&video), AfterEachShot::ReplayWindow);

        for choice in AfterEachShot::ALL {
            for popup in [false, true] {
                video.auto_open_shot_replay = true;
                video.replay_as_popup = popup;
                choice.apply(&mut video);
                assert_eq!(
                    AfterEachShot::of(&video),
                    choice,
                    "{choice:?} from popup={popup}"
                );
            }
        }

        // "Don't Show" keeps the place, so switching back does not lose it.
        video.replay_as_popup = true;
        AfterEachShot::DontShow.apply(&mut video);
        assert!(video.replay_as_popup, "the place stays");
        AfterEachShot::Popup.apply(&mut video);
        assert!(video.auto_open_shot_replay && video.replay_as_popup);
    }

    /// "Don't Show" opens neither the popup nor the replay window on any
    /// shot path: the only prompt a new shot raises reads the switch the
    /// choice turns off, so no window is offered for the shot at all.
    #[test]
    fn dont_show_opens_neither_the_popup_nor_the_replay_window() {
        use crate::settings::AfterEachShot;
        let mut video = VideoSettings::default();
        AfterEachShot::DontShow.apply(&mut video);
        // The gate in `handle_shot_clip_ready` prompts the GUI only with
        // this switch on; with it off nothing opens after any shot.
        assert!(
            !video.auto_open_shot_replay,
            "the shot path's gate is closed"
        );
        // Both places it could have opened lead nowhere with the gate shut.
        for popup in [false, true] {
            video.replay_as_popup = popup;
            assert_eq!(AfterEachShot::of(&video), AfterEachShot::DontShow);
        }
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

    /// The decode choice "Graphics card" stores and loads under the same key
    /// like every other value, and a value of a build that does not know it —
    /// what an older app reads of a newer file — resets only that key: the
    /// rest of the Video section and of the file keeps its values.
    #[test]
    fn the_graphics_card_decode_choice_round_trips_and_an_unknown_one_costs_nothing_else() {
        // The choice itself: saved under the same key, loaded under the name.
        let mut settings = AppSettings::default();
        settings.video.decode_hardware = HwAccelChoice::GraphicsCard;
        settings.video.encode_hardware = HwAccelChoice::Software;
        settings.video.group_shots_by_session = true;
        let json = serde_json::to_string_pretty(&settings).unwrap();
        assert!(json.contains("\"DecodeHardware\": \"GraphicsCard\""));
        let parsed = read(&json);
        assert_eq!(parsed, settings);

        // What the page and the phone write goes through `write_path`, which
        // reads the value back the same way a file does.
        let written = write_path(
            &AppSettings::default(),
            "/Video/DecodeHardware",
            &serde_json::json!("GraphicsCard"),
        )
        .expect("the decode path accepts the graphics card");
        assert_eq!(written.video.decode_hardware, HwAccelChoice::GraphicsCard);
        assert_eq!(
            settings_document(&written).pointer("/Video/DecodeHardware"),
            Some(&serde_json::json!("GraphicsCard"))
        );

        // A name this build does not know — an older app reading a newer
        // file — drops that one key, lists it, and leaves everything else.
        let mut document = settings_document(&settings);
        document.as_object_mut().unwrap().insert(
            crate::settings_upgrade::VERSION_KEY.to_string(),
            CURRENT_VERSION.into(),
        );
        *document.pointer_mut("/Video/DecodeHardware").unwrap() =
            serde_json::json!("FutureDecoder");
        let parsed = parse(document.as_object().unwrap().clone());
        assert_eq!(
            parsed.settings.video.decode_hardware,
            HwAccelChoice::default()
        );
        assert_eq!(
            parsed.settings.video.encode_hardware,
            HwAccelChoice::Software
        );
        assert!(parsed.settings.video.group_shots_by_session);
        assert!(
            parsed
                .ignored
                .iter()
                .any(|name| name == "Video.DecodeHardware"),
            "{:?}",
            parsed.ignored
        );
    }

    /// A file the old V3 hand-off wrote (the MLM2PRO chosen, the MLM2XPRO
    /// driver active) comes back on the MLM2PRO driver, which runs a FW
    /// 6.0.9 MLM2PRO itself; Auto and an MLM2XPRO choice keep theirs.
    #[test]
    fn an_mlm2pro_left_on_the_mlm2xpro_driver_comes_back() {
        use crate::launch_monitor::LaunchMonitorKind as K;
        let load = |model: RapsodoModel, active: K| {
            let mut settings = AppSettings::default();
            settings.monitors.rapsodo_model = model;
            settings.monitors.active_monitor = active;
            settings.monitors.rapsodo_detected = Some(RapsodoModel::Mlm2xPro);
            let mut document = settings_document(&settings);
            document.as_object_mut().unwrap().insert(
                crate::settings_upgrade::VERSION_KEY.to_string(),
                CURRENT_VERSION.into(),
            );
            parse(document.as_object().unwrap().clone())
                .settings
                .monitors
                .active_monitor
        };
        assert_eq!(load(RapsodoModel::Mlm2Pro, K::Mlm2xPro), K::Mlm2Pro);
        assert_eq!(load(RapsodoModel::Mlm2Pro, K::Mlm2Pro), K::Mlm2Pro);
        assert_eq!(load(RapsodoModel::Mlm2xPro, K::Mlm2xPro), K::Mlm2xPro);
        assert_eq!(load(RapsodoModel::Auto, K::Mlm2xPro), K::Mlm2xPro);
        assert_eq!(load(RapsodoModel::Mlm2Pro, K::Sgo), K::Sgo);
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
        let (_keep, path) = temp_settings_path("alignment-overlay");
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
        let (_keep, path) = temp_settings_path("last-known-ip");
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
        let (_keep, path) = temp_settings_path("web-api-code");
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
        let mut document = serde_json::json!({
            "ApplicationSettings": {
                "DarkTheme": false,
                "Theme": "Glacier",
                "HighContrast": true,
                "Accent": "Green",
                "DebugConsole": true,
                "RotateLogOnStartup": false,
                "BackupLogOnRotate": true,
                "LogLevel": "Debug",
                "UiScalePercent": 120
            },
            "HomePanels": {
                "LastShotPanel": {
                    "Values": ["ImpactV", "BallSpeed"],
                    "Density": "Spacious"
                },
                "ShotsTable": {
                    "Values": ["Carry"],
                    "Density": "Comfortable",
                    "Bold": ["BallSpeed"]
                },
                "CardsState": "TopBar"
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
        });
        // The putting popup's place, built apart: the json! macro is at its
        // recursion limit with one more nested object inside it.
        document["Putting"]["PopupPlace"] = serde_json::json!({
            "Screen": {"Name": "FlatScreen", "Model": "FlatModel"},
            "Corner": "TopLeft",
            "Position": [10.0, 20.0],
            "Scale": 1.25,
            "Size": [300.0, 400.0],
        });
        document
    }

    /// Keeps the upgrade test complete: every setting the upgraded file has must
    /// come from the fixture, or nobody would notice if it got lost. Settings
    /// added after version 0 belong in the list of exceptions.
    #[test]
    fn retention_settings_default_to_keeping_everything_and_round_trip() {
        let d = VideoSettings::default();
        assert!(!d.dont_keep_videos);
        assert_eq!((d.max_saved_rounds, d.max_storage_mb), (0, 0));
        let mut custom = AppSettings::default();
        custom.video.dont_keep_videos = true;
        custom.video.max_saved_rounds = 7;
        custom.video.max_storage_mb = 5120;
        let json = serde_json::to_value(&custom).unwrap();
        assert_eq!(json["Video"]["DontKeepVideos"], true);
        assert_eq!(json["Video"]["MaxSavedRounds"], 7);
        assert_eq!(json["Video"]["MaxStorageMb"], 5120);
        let back: VideoSettings = serde_json::from_value(json["Video"].clone()).unwrap();
        assert_eq!(back.max_storage_mb, 5120);
        assert!(back.dont_keep_videos);
        // An old file without the keys keeps everything.
        let old: VideoSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old, VideoSettings::default());
        assert!(!old.save_impact_zip);
    }

    #[test]
    fn save_impact_zip_defaults_false_and_round_trips() {
        let d = VideoSettings::default();
        assert!(!d.save_impact_zip);
        let mut custom = AppSettings::default();
        custom.video.save_impact_zip = true;
        let json = serde_json::to_value(&custom).unwrap();
        assert_eq!(json["Video"]["SaveImpactZip"], true);
        let back: VideoSettings = serde_json::from_value(json["Video"].clone()).unwrap();
        assert!(back.save_impact_zip);
        let old: VideoSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.save_impact_zip);
    }

    #[test]
    fn flat_fixture_changes_every_setting() {
        const ADDED_LATER: &[&str] = &[
            "/ApplicationSettings/MainWindow",
            // The style and the layout arrived with the design system.
            "/ApplicationSettings/DesignStyle",
            "/ApplicationSettings/UiLayout",
            "/ApplicationSettings/CockpitRailCollapsed",
            "/Video/Replay",
            "/Video/Popup",
            "/Video/OptimizerEnabled",
            "/Monitors/ActiveMonitor",
            "/Monitors/RapsodoModel",
            "/Monitors/RapsodoDetected",
            "/Monitors/SquareGolf",
            "/Monitors/Mlm2xPro",
            "/Putting/NativePutting/camera_width",
            "/Putting/NativePutting/camera_height",
            "/Putting/NativePutting/camera_fps",
            "/Putting/NativePutting/camera_backend",
            "/Putting/NativePutting/camera_format",
            "/Putting/NativePutting/limit_processing_fps",
            "/Putting/NativePutting/processing_fps_limit",
            "/Putting/NativePutting/keep_frame_rate",
            "/Putting/NativePutting/camera_profiles",
            "/Putting/NativePutting/my_balls",
            "/Putting/NativePutting/save_replays",
            "/Putting/NativePutting/replay_quality",
            "/Video/AutoLoadShotHistory",
            "/Video/GroupShotsBySession",
            "/Video/AutoOpenShotReplay",
            // Retention: keep everything by default.
            "/Video/DontKeepVideos",
            "/Video/MaxSavedRounds",
            "/Video/MaxStorageMb",
            "/Video/PruneVideosOnly",
            "/Video/SaveImpactZip",
            // The scrub preload mode arrived later; the old file keeps the
            // default, which is today's behaviour.
            "/Video/PreloadMode",
            "/Video/LosslessCompression",
            // The hardware detection arrived after version 0.
            "/Video/DecodeHardware",
            "/Video/EncodeHardware",
            "/Video/HwDetection",
            // Off does not survive the upgrade, and on is the default.
            "/Video/AlignmentGateEnabled",
            "/Monitors/Mlm2Pro/WifiMode",
            "/Monitors/Mlm2Pro/BallType",
            // Added later: the ball position video, on by default.
            "/Monitors/Mlm2Pro/ShowBallPositionVideo",
            "/Monitors/Mlm2Pro/BallVideoWindow",
            "/Monitors/Mlm2Pro/BallVideoCloseDelay",
            "/Monitors/Mlm2Pro/BallVideoStayOpen",
            // Added later: the FW 6 shared settings rows — an old file keeps
            // the defaults, the values the MLM2PRO driver used to send fixed.
            "/Monitors/Mlm2Pro/Barometer",
            "/Monitors/Mlm2Pro/Temperature",
            "/Monitors/Mlm2Pro/SendClubSelection",
            "/Monitors/Mlm2Pro/SleepSeconds",
            "/Monitors/Mlm2Pro/TurnOffSeconds",
            // Added later: OpenAPI status, on by default.
            "/OpenConnect/OpenApiStatus",
            "/OpenConnect/OpenApiIncludeBallDetected",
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
            "/Video/LastShotLayout",
            // Added after version 0: the Last Shot window's estimated
            // flight line, off until the user picks it on.
            "/Video/LastShotFlightLine",
            // Added after version 0: the three video overlays, off until
            // the user picks them on.
            "/Video/ShowQualityBadge",
            "/Video/ShowBallTracer",
            "/Video/ShowClubheadOverlay",
            // Added after version 0: the opt-in tablet page.
            "/Web/Enabled",
            "/Web/Port",
            // Added after version 0: the page's TLS connection choice.
            "/Web/Tls",
            // Added after version 0: the read-only Status API's switch,
            // on by default.
            "/Web/StatusApi",
            // Added after version 0: the three custom theme slots.
            "/ApplicationSettings/CustomThemes",
            // Added after version 0: the main window's hidden title bar,
            // off until the user picks it on.
            "/ApplicationSettings/HideTitleBar",
            // Added after version 0: the system tray switches, off until
            // the user picks them on.
            "/ApplicationSettings/TrayEnabled",
            "/ApplicationSettings/MinimizeToTray",
            // Added after version 0: the 2.0 welcome guide's seen flag.
            "/ApplicationSettings/OnboardedV2",
            // Added after version 0: the first-time setup window's done flag.
            "/ApplicationSettings/FirstRunSetupDone",
            // Added after version 0: the startup update check, on by default.
            "/ApplicationSettings/AutoCheckUpdates",
            // Added after version 0: the path and port each simulator
            // choice remembers.
            "/OpenConnect/SimulatorSlots",
            // Added after version 0: the hotkey remote's section.
            "/Remote",
            // Added after version 0: the Shot Data table's label columns —
            // the number and the result show, the date does not.
            "/HomePanels/ShowShot",
            // Added after version 0: each alternative layout's Home
            // arrangement (a file without the keys takes the defaults).
            "/HomePanels/CockpitHome",
            "/HomePanels/CanvasHome",
            "/HomePanels/RangeHudHome",
            // Added after version 0: the Shot Data columns drawn in bold
            // (a file without the key takes the defaults).
            "/HomePanels/ShotsTable/Bold",
            "/HomePanels/ShowResult",
            "/HomePanels/ShowDate",
            // Added after version 0: the draw-time hide of empty columns
            // and tiles, on by default.
            "/HomePanels/AutoHideEmpty",
            // Added after version 0: the floating ball status pill.
            "/Video/BallPill",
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
        let (_keep, path) = temp_settings_path("migrate");
        let flat = flat_settings_json();
        fs::write(&path, flat.to_string()).unwrap();

        let (loaded, warning) = load_settings_with_warning(&path);
        assert_eq!(warning, None);
        // The legacy switch became the level and is gone from the rewrite.
        let saved = read_json(&path);
        assert_eq!(saved["ApplicationSettings"]["ContrastLevel"], "High");
        assert!(saved["ApplicationSettings"].get("HighContrast").is_none());
        assert_eq!(
            loaded.application_settings,
            ApplicationSettings {
                dark_theme: false,
                theme: AppTheme::Glacier,
                contrast_level: crate::ui::theme::ContrastLevel::High,
                design_style: DesignStyle::default(),
                ui_layout: UiLayout::default(),
                cockpit_rail_collapsed: false,
                debug_console: true,
                rotate_log_on_startup: false,
                backup_log_on_rotate: true,
                log_level: LogLevel::Debug,
                ui_scale_percent: 120,
                update_channel: None,
                auto_check_updates: true,
                custom_themes: default_custom_themes(),
                main_window: WindowGeometry::default(),
                hide_title_bar: false,
                tray_enabled: false,
                minimize_to_tray: false,
                onboarded_v2: false,
                first_run_setup_done: false,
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
                // The old file has no such key: nothing is remembered yet.
                simulator_slots: SimulatorSlots::default(),
                enable_api_relay: true,
                api_relay_port: 1951,
                pretend_sgo: true,
                split_packets: true,
                // The old file has no such keys: they get the defaults, off.
                split_packets_by_simulator: Default::default(),
                wait_for_club_data: false,
                // The old file has no such keys: the defaults — status on,
                // the ball key off.
                open_api_status: true,
                open_api_include_ball_detected: false,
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
                    camera_backend: Default::default(),
                    camera_format: Default::default(),
                    limit_processing_fps: false,
                    processing_fps_limit: 60,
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
                popup_place: SavedPlace {
                    screen: Some(crate::ui::window_place::ScreenId {
                        name: "FlatScreen".into(),
                        model: "FlatModel".into(),
                    }),
                    corner: crate::ui::window_place::Corner::TopLeft,
                    position: Some([10.0, 20.0]),
                    scale: 1.25,
                    size: Some([300.0, 400.0]),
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
                custom_export_path: "MyExport".into(),
            }
        );
        assert_eq!(loaded.monitors.active_monitor, LaunchMonitorKind::Mlm2Pro);
        assert_eq!(
            loaded.monitors.mlm2pro,
            Mlm2ProSettings {
                connection_mode: ConnectionMode::NativeWifi,
                bluetooth_device_name: "MLM2-TEST".into(),
                known_bluetooth_ids: vec!["test-id-1".into(), "test-id-2".into()],
                ball_type: Default::default(),
                // The old file has no FW 6 / ball-video keys: all defaults (video on,
                // default place, the values the driver used to send fixed).
                fw6: Default::default(),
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
        for key in ["limit_processing_fps", "processing_fps_limit"] {
            assert!(native_putting.remove(key).is_some());
        }
        assert_eq!(
            native_putting.remove("camera_profiles"),
            Some(serde_json::json!({}))
        );
        assert_eq!(
            native_putting.remove("my_balls"),
            Some(serde_json::json!([]))
        );
        assert_eq!(native_putting.remove("camera_backend"), Some("Auto".into()));
        assert_eq!(native_putting.remove("camera_format"), Some("Auto".into()));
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
            // Version 4: the switch became the contrast level — converted
            // (true -> High, false -> Standard) and dropped from the file.
            ("ApplicationSettings", "HighContrast"),
            ("LaunchMonitor", "UseBackupManager"),
            // Dropped: wake-before-arm is automatic, nothing read it.
            ("LaunchMonitor", "AutoWake"),
            // Removed with the Auto-Disarm setting: 203 always disarms now.
            ("LaunchMonitor", "AutoDisarm"),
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
        // 9 sections plus the new Remote one.
        assert_eq!(saved.as_object().unwrap().len(), 10, "{saved}");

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
        let (_keep, path) = temp_settings_path("v2");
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
        assert_eq!(
            loaded.application_settings.contrast_level,
            crate::ui::theme::ContrastLevel::High
        );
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
        // The legacy High Contrast switch became the level and is dropped.
        assert_eq!(saved["ApplicationSettings"]["ContrastLevel"], "High");
        assert!(saved["ApplicationSettings"].get("HighContrast").is_none());
        let before = fs::read_to_string(&path).unwrap();
        assert_eq!(load_settings_with_warning(&path), (loaded, None));
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
        assert_eq!(siblings(&path, ".before-upgrade-").len(), 1);
        cleanup(&path);
    }

    #[test]
    fn monitors_section_wins_and_gaps_are_filled_from_the_old_keys() {
        let (_keep, path) = temp_settings_path("conflict");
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
        let (_keep, path) = temp_settings_path("unknown");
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
        let (_keep, path) = temp_settings_path("bootstrap-serials");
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
        let (_keep, path) = temp_settings_path("range");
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

    /// The preview 9 defaults — Wait for Both Videos on, the Shot Data
    /// table's nine default columns — on a new install and after Restore
    /// Defaults alike; a restored file keeps its link data and known
    /// devices, not its old lists.
    #[test]
    fn the_new_video_and_table_defaults_survive_restore() {
        let fresh = AppSettings::default();
        assert!(
            fresh.video.replay_wait_for_both,
            "Wait for Both is on by default"
        );
        assert_eq!(
            fresh.home_panels.shots_table.values,
            crate::ui::shot_metrics::TABLE_DEFAULT.to_vec(),
            "the table starts with the nine default columns"
        );
        // A current file carrying the old values — the switch off, all
        // twenty columns: the upgrade leaves it, Restore Defaults gives
        // the new ones.
        let mut old = flat_settings_json();
        old[crate::settings_upgrade::VERSION_KEY] = serde_json::json!(CURRENT_VERSION);
        old["Video"]["ReplayWaitForBoth"] = serde_json::json!(false);
        old["HomePanels"]["ShotsTable"]["Values"] =
            serde_json::json!(crate::ui::shot_metrics::TABLE_ORDER
                .iter()
                .map(|id| serde_json::json!(id))
                .collect::<Vec<_>>());
        let loaded = read(&old.to_string());
        assert!(!loaded.video.replay_wait_for_both, "a saved value stays");
        let restored = loaded.restored_defaults();
        assert!(restored.video.replay_wait_for_both);
        assert_eq!(
            restored.home_panels.shots_table.values,
            crate::ui::shot_metrics::TABLE_DEFAULT.to_vec()
        );
    }

    #[test]
    fn exported_settings_can_be_read_back() {
        let temp_guard = crate::testdirs::TempDirGuard::new("settings-export");
        let dir = temp_guard.path().to_path_buf();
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
        let (_keep, path) = temp_settings_path("corrupt-backup");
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
        let (_keep, path) = temp_settings_path("unwritable");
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
            ("/ApplicationSettings/Theme", "Glacier".into()),
            ("/ApplicationSettings/DarkTheme", false.into()),
            ("/ApplicationSettings/ContrastLevel", "Strong".into()),
            ("/ApplicationSettings/UiScalePercent", (101_u32).into()),
            // Debug.
            ("/ApplicationSettings/LogLevel", "Trace".into()),
            ("/ApplicationSettings/RotateLogOnStartup", false.into()),
            ("/ApplicationSettings/BackupLogOnRotate", true.into()),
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
            ("/OpenConnect/SplitPacketsBySimulator/MuniGolf", true.into()),
            ("/OpenConnect/SplitPacketsBySimulator/MaxBogey", true.into()),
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
            ("/LaunchMonitor/ReconnectInterval", (11_u64).into()),
            ("/LaunchMonitor/CustomExportPath", "Mine".into()),
            // MLM2PRO.
            ("/Monitors/Mlm2Pro/BallType", "ProV1".into()),
            ("/Monitors/Mlm2Pro/AutoProvisionWifi", true.into()),
            ("/Monitors/Mlm2Pro/WifiSsid", "HomeNet".into()),
            ("/Monitors/Mlm2Pro/WifiPassword", "typed-pass".into()),
            // Square Golf.
            ("/Monitors/SquareGolf/SpinSource", "Calculated".into()),
            ("/Monitors/SquareGolf/Hand", "Left".into()),
            ("/Monitors/SquareGolf/SendClubSelection", false.into()),
            ("/Monitors/SquareGolf/DiscardShotsWithoutSpin", true.into()),
            ("/Monitors/SquareGolf/ShowBallPosition", false.into()),
            (
                "/Monitors/SquareGolf/BallWindow",
                place("/Monitors/SquareGolf/BallWindow"),
            ),
            (
                "/Monitors/SquareGolf/AlignmentWindow",
                place("/Monitors/SquareGolf/AlignmentWindow"),
            ),
            // MLM2XPRO.
            ("/Monitors/Mlm2xPro/BallType", "Range".into()),
            ("/Monitors/Mlm2xPro/SendClubSelection", false.into()),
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
            ("/Video/DecodeHardware", "GraphicsCard".into()),
        ]
    }

    /// An old file that still carries the removed Auto-Disarm key loads with
    /// every other value intact: the key is unknown now and is simply
    /// dropped, in the current layout as in the C# one the upgrade walks.
    #[test]
    fn the_removed_auto_disarm_key_loads_and_is_dropped() {
        let temp_guard = crate::testdirs::TempDirGuard::new("settings-autodisarm");
        let dir = temp_guard.path().join(format!(
            "settings-autodisarm-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Settings.json");
        let mut s = AppSettings::default();
        s.launch_monitor.auto_start_launch_monitor = false;
        s.launch_monitor.reconnect_interval = 77;
        s.launch_monitor.custom_export_path = "KeepMe".into();
        s.video.last_shot_show_videos = false;
        save_settings(&path, &s).unwrap();
        // Stamp the removed key into the saved file, as an old one carries it.
        let text = std::fs::read_to_string(&path).unwrap();
        let mut value: Value = serde_json::from_str(&text).unwrap();
        value["LaunchMonitor"]["AutoDisarm"] = Value::Bool(true);
        std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let loaded = load_settings(&path);
        assert!(!loaded.launch_monitor.auto_start_launch_monitor);
        assert_eq!(loaded.launch_monitor.reconnect_interval, 77);
        assert_eq!(loaded.launch_monitor.custom_export_path, "KeepMe");
        assert!(!loaded.video.last_shot_show_videos);
        std::fs::remove_dir_all(&dir).unwrap();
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

    /// Contrast has a single source of truth: a phone write of Standard after
    /// High lands on Standard. Nothing else keeps High alive any more — the
    /// legacy High Contrast switch that used to override the level is gone.
    #[test]
    fn a_standard_write_after_high_sticks() {
        use crate::ui::theme::ContrastLevel;
        let mut settings = AppSettings::default();
        settings.application_settings.contrast_level = ContrastLevel::High;
        // What the phone row writes: the level through its own path.
        let after = write_path(
            &settings,
            "/ApplicationSettings/ContrastLevel",
            &serde_json::json!("Standard"),
        )
        .expect("the level path accepts Standard");
        assert_eq!(
            after.application_settings.contrast_level,
            ContrastLevel::Standard
        );
        // And the file the phone's write becomes reads back the same way.
        let document = settings_document(&after);
        assert_eq!(
            read_path(&document, "/ApplicationSettings/ContrastLevel"),
            Some(&serde_json::json!("Standard"))
        );
        assert_eq!(
            read(&document.to_string())
                .application_settings
                .contrast_level,
            ContrastLevel::Standard
        );
    }

    /// The Contrast row's restore button from High: it writes the row's
    /// default over the stored level, and Standard is what sticks.
    #[test]
    fn restoring_the_contrast_row_from_high_lands_on_standard() {
        use crate::ui::theme::ContrastLevel;
        let mut settings = AppSettings::default();
        settings.application_settings.contrast_level = ContrastLevel::High;
        // What the button does: the default of the row's path over the value.
        let default = settings_document(&AppSettings::default());
        let value = read_path(&default, "/ApplicationSettings/ContrastLevel")
            .expect("the default document carries the level")
            .clone();
        assert_eq!(value, serde_json::json!("Standard"));
        let after = write_path(&settings, "/ApplicationSettings/ContrastLevel", &value)
            .expect("the level path accepts its default");
        assert_eq!(
            after.application_settings.contrast_level,
            ContrastLevel::Standard
        );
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
        // The Last Shot window's layout is a user choice: Undo covers it,
        // so a Reset in the Customize panel can be taken back.
        after.video.last_shot_layout.arrangement = LastShotArrangement::Rows;

        let diff = undo_diff(&settings_document(&before), &settings_document(&after));
        let paths: Vec<_> = diff.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/Video/LastShotLayout/Arrangement",
                "/Video/PopupLingerSecs"
            ]
        );
        assert_eq!(diff[0].1, serde_json::json!("Auto"));
        assert_eq!(diff[1].1, serde_json::json!(9));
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
            !paths
                .iter()
                .any(|p| p.starts_with("/Monitors/Mlm2Pro/WifiMode")),
            "the switch stays out of the Undo bar: {paths:?}"
        );
    }

    /// C3-4: the first pick of a setting a fresh file leaves out (the update
    /// channel) saves through [`write_path`]'s leaf insertion, and the Undo
    /// bar records it as the Null un-pick. Before the fix `write_path`
    /// refused a missing path — the phone could never pick the channel from
    /// a fresh file — and `undo_diff` walked only the before document's
    /// keys, so the first pick was invisible to the Undo bar.
    #[test]
    fn the_first_pick_of_an_unset_channel_saves_and_un_picks() {
        let fresh = AppSettings::default();
        let pointer = "/ApplicationSettings/UpdateChannel";
        // A fresh file carries no key at all.
        assert!(read_path(&settings_document(&fresh), pointer).is_none());

        // The pick saves through the inserted leaf.
        let picked = write_path(&fresh, pointer, &serde_json::json!("Stable"))
            .expect("the first pick saves");
        assert_eq!(
            picked.application_settings.update_channel,
            Some(UpdateChannel::Stable)
        );
        assert_eq!(
            read_path(&settings_document(&picked), pointer),
            Some(&serde_json::json!("Stable"))
        );

        // The Undo bar sees the first pick: putting it back is the un-pick.
        let diff = undo_diff(&settings_document(&fresh), &settings_document(&picked));
        assert_eq!(
            diff,
            vec![(pointer.to_string(), serde_json::json!(null))],
            "the first pick is recorded as the un-pick"
        );

        // And the un-pick write restores the fresh file: the key is out.
        let undone =
            write_path(&picked, pointer, &serde_json::json!(null)).expect("the un-pick saves");
        assert_eq!(undone.application_settings.update_channel, None);
        assert!(read_path(&settings_document(&undone), pointer).is_none());

        // A change of an existing pick still works the old way.
        let changed = write_path(&picked, pointer, &serde_json::json!("Preview"))
            .expect("changing the pick saves");
        assert_eq!(
            changed.application_settings.update_channel,
            Some(UpdateChannel::Preview)
        );
    }

    /// A path the schema does not know is still refused: the inserted leaf
    /// lands in `ignored`, and the write fails rather than corrupting the
    /// file with a key the loader drops.
    #[test]
    fn an_unknown_leaf_is_still_refused() {
        let fresh = AppSettings::default();
        assert!(write_path(
            &fresh,
            "/ApplicationSettings/NoSuchSetting",
            &serde_json::json!(1)
        )
        .is_none());
        // And a scalar in the way: the write refuses, the document is whole.
        assert!(write_path(
            &fresh,
            "/ApplicationSettings/Theme/Deeper",
            &serde_json::json!("x")
        )
        .is_none());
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
        let (_keep, path) = temp_settings_path("ball");
        let mut saved = AppSettings::default();
        saved.monitors.mlm2pro.ball_type =
            crate::launch_monitor::mlm2pro::settings::BallType::ProV1;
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
        assert_eq!(
            setting_label("/Monitors/Mlm2xPro/ConnectionMode"),
            "Connection Mode"
        );
    }

    /// A missing key means one play, not endless; a saved count — endless
    /// included — is what the window does.
    #[test]
    fn last_shot_loops_defaults_to_one_and_keeps_a_saved_count() {
        let missing: VideoSettings =
            serde_json::from_str(r#"{"LastShotShowVideos": true}"#).unwrap();
        assert_eq!(missing.last_shot_loops, 1, "a missing key plays once");
        assert_eq!(VideoSettings::default().last_shot_loops, 1);
        assert_eq!(
            AppSettings::default()
                .restored_defaults()
                .video
                .last_shot_loops,
            1,
            "Restore Defaults gives one play"
        );
        let endless: VideoSettings = serde_json::from_str(r#"{"LastShotLoops": 0}"#).unwrap();
        assert_eq!(endless.last_shot_loops, 0, "saved endless stays endless");
        let seven: VideoSettings = serde_json::from_str(r#"{"LastShotLoops": 7}"#).unwrap();
        assert_eq!(seven.last_shot_loops, 7, "saved counts stay counts");
    }

    /// The putting popup's place round-trips through `Settings.json` under
    /// its PascalCase key, and a file without the key keeps the default:
    /// the main screen, bottom right.
    #[test]
    fn the_putting_popup_place_round_trips() {
        let place = SavedPlace {
            corner: crate::ui::window_place::Corner::TopLeft,
            position: Some([10.0, 20.0]),
            scale: 1.25,
            ..Default::default()
        };
        let putting = PuttingSettings {
            popup_place: place.clone(),
            ..Default::default()
        };
        let json = serde_json::to_string(&putting).unwrap();
        assert!(json.contains("\"PopupPlace\""), "{json}");
        let back: PuttingSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.popup_place, place);
        let old: PuttingSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.popup_place, SavedPlace::default());
        assert_eq!(
            old.popup_place.corner,
            crate::ui::window_place::Corner::BottomRight
        );
    }

    /// "Copy as path" puts quotes around a program path; every load, save and
    /// check works with the clean one.
    #[test]
    fn program_paths_lose_their_surrounding_quotes_and_nothing_else() {
        for (given, clean) in [
            (r#""C:\Sim Dir\Sim.exe""#, r"C:\Sim Dir\Sim.exe"),
            ("'/opt/sim/Sim'", "/opt/sim/Sim"),
            ("  \"/opt/my sim/Sim\"  ", "/opt/my sim/Sim"),
            ("   ", ""),
            ("  /opt/sim/Sim  ", "/opt/sim/Sim"),
            (r"C:\Sim Dir\Sim.exe", r"C:\Sim Dir\Sim.exe"),
            // An inner quote, or a lone one, is not ours to touch.
            (r#""a"b""#, r#""a"b""#),
            (r#""C:\Sim.exe"#, r#""C:\Sim.exe"#),
            ("", ""),
        ] {
            assert_eq!(clean_program_path(given), clean, "{given:?}");
        }
    }

    #[test]
    fn a_quoted_path_in_a_loaded_file_resolves_to_the_clean_existing_path() {
        let dir = crate::testdirs::TempDirGuard::new("quoted-exe");
        let exe = dir.path().join("MaxBogey Sim.exe");
        std::fs::write(&exe, b"x").unwrap();
        let clean = exe.to_string_lossy().into_owned();
        let quoted = format!("\"{clean}\"");
        let document = serde_json::json!({
            "SettingsVersion": CURRENT_VERSION,
            "OpenConnect": {
                "Simulator": "MaxBogey",
                "GsProExe": quoted,
                "SimulatorSlots": { "MaxBogey": { "Exe": quoted, "Port": 921 } },
            }
        });
        let loaded = parse(document.as_object().unwrap().clone()).settings;
        assert_eq!(loaded.open_connect.gs_pro_exe, clean);
        assert_eq!(
            loaded
                .open_connect
                .simulator_slots
                .get(Simulator::MaxBogey)
                .map(|r| r.exe.clone()),
            Some(clean.clone())
        );
        assert!(std::path::Path::new(&loaded.open_connect.gs_pro_exe).exists());
        // Saving back writes the clean value.
        let saved = settings_document(&loaded);
        assert_eq!(saved["OpenConnect"]["GsProExe"], clean);
    }

    #[test]
    fn a_quoted_typed_path_is_stored_clean() {
        let settings = AppSettings::default();
        let typed = serde_json::json!("\"D:\\My Sims\\sim.exe\"");
        let after = write_path(&settings, "/OpenConnect/GsProExe", &typed).expect("accepted");
        assert_eq!(after.open_connect.gs_pro_exe, r"D:\My Sims\sim.exe");
        let plain = serde_json::json!(r"D:\My Sims\sim.exe");
        let after = write_path(&settings, "/OpenConnect/GsProExe", &plain).unwrap();
        assert_eq!(after.open_connect.gs_pro_exe, r"D:\My Sims\sim.exe");
    }
}
