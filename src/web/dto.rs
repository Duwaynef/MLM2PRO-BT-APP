//! The explicit read model sent to the tablet. Nothing here serializes
//! `UiState` or `AppSettings` directly, and no serial, token, Wi-Fi value,
//! account value, file path or foreign LAN address enters it.

use crate::launch_monitor::{MonitorLinkState, MonitorRegistry};
use crate::settings::AppSettings;
use crate::state::{SharedContext, SimulatorPhase, Tournament, UiState};
use crate::ui::theme;
use serde::Serialize;

pub const RECENT_SHOTS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Idle,
    Looking,
    Choosing,
    Connecting,
    Connected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChoiceDto {
    pub index: usize,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SimulatorDto {
    pub phase: Phase,
    pub status: String,
    /// The banner's colour family, from the one table the desktop banners
    /// use too: "good", "warning" or "idle".
    pub tone: &'static str,
    pub name: String,
    pub club: String,
    pub handedness: String,
    pub tournament: &'static str,
    pub relay_warning: bool,
    pub choices: Vec<ChoiceDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LinkWarningDto {
    pub mode: String,
    pub message: String,
    /// Fixed tone key ("warning").
    pub tone: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MonitorDto {
    pub model: String,
    pub status: String,
    /// The banner's colour family, from the one table the desktop banners
    /// use too: "good", "warning" or "idle".
    pub tone: &'static str,
    pub battery: String,
    /// The charging state's own words ("charging", "fully charged", ...): the
    /// page shows a bolt beside the battery while charging, like the desktop
    /// badge does.
    pub charging: String,
    pub signal: String,
    pub armed: bool,
    pub connected: bool,
    pub shot_video: bool,
    /// Dismissible warning when USB or Wi-Fi is unstable.
    pub link_warning: Option<LinkWarningDto>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoStatus {
    Ready,
    Downloading,
    /// The download gave up or the session ended without the clip: the page
    /// says "video not received" instead of spinning.
    Failed,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VideoDto {
    pub angle: u8,
    pub label: &'static str,
    pub status: VideoStatus,
    /// The clip's own frame rate, so a page that shows it counts its frames
    /// with the rate it really has. An older shot's second clip has none of
    /// its own saved and carries the shot's one rate, as the page always did.
    pub fps: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MetricsDto {
    pub ball_speed: f64,
    /// Null when the unit did not measure it: never a plain 0.0 on the page.
    pub club_speed: Option<f64>,
    pub spin_rate: Option<f64>,
    pub spin_axis: f64,
    pub launch_horizontal: f64,
    pub launch_vertical: f64,
    pub back_spin: Option<f64>,
    pub side_spin: Option<f64>,
    /// The launch monitor's own values, like the desktop's Last Shot shows
    /// them; null where the unit did not measure them. The distances are the
    /// unit's own yards (not confirmed on hardware), the impact position
    /// inches. A measured 0 (dead centre, a 0° attack) stays a 0.
    pub smash: Option<f64>,
    pub attack_angle: Option<f64>,
    pub club_path: Option<f64>,
    pub carry: Option<f64>,
    pub total: Option<f64>,
    pub side_carry: Option<f64>,
    pub apex: Option<f64>,
    pub descent_angle: Option<f64>,
    pub face_angle: Option<f64>,
    pub dynamic_loft: Option<f64>,
    pub impact_horizontal: Option<f64>,
    pub impact_vertical: Option<f64>,
}

/// A measured quantity above zero, or nothing.
fn measured(value: f64) -> Option<f64> {
    if value > 0.0 {
        Some(value)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ShotDto {
    pub id: String,
    pub number: i32,
    pub club: String,
    pub created_at: i64,
    pub clip_fps: u32,
    pub metrics: MetricsDto,
    pub videos: Vec<VideoDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ThemeDto {
    pub dark: bool,
    pub high_contrast: bool,
    pub accent: String,
    pub surface: String,
    pub panel: String,
    pub card: String,
    pub stripe: String,
    pub button: String,
    pub hover: String,
    pub border: String,
    pub text: String,
    pub strong: String,
    pub muted: String,
    pub ok: String,
    pub warn: String,
    pub danger: String,
    /// The idle grey of a status bar, the desktop's `theme::idle`.
    pub idle: String,
    /// Text on the idle grey and on the danger fill (black or white).
    pub on_idle: String,
    pub on_danger: String,
    /// Category square fills `cat_<name>` and glyph inks `cat_<name>_ink`.
    #[serde(flatten)]
    pub tiles: std::collections::BTreeMap<String, String>,
}

/// One palette as the page paints it: every colour of the desktop's
/// [`theme::Palette`](crate::ui::theme::Palette) at one theme and one
/// contrast level, plus the state colours lifted to the level's text floor
/// (the desktop's [`theme::state_text`](crate::ui::theme::state_text)) for
/// the places the page draws them as text.
///
/// The keys are tiny on purpose: the read model carries one palette per
/// selectable theme per level (126 of them), and `assets/app.js` maps the
/// keys to the page's CSS variables in one place.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PaletteDto {
    #[serde(rename = "ac")]
    pub accent: String,
    #[serde(rename = "oa")]
    pub on_accent: String,
    #[serde(rename = "su")]
    pub surface: String,
    #[serde(rename = "pa")]
    pub panel: String,
    #[serde(rename = "ca")]
    pub card: String,
    #[serde(rename = "st")]
    pub stripe: String,
    #[serde(rename = "bu")]
    pub button: String,
    #[serde(rename = "ho")]
    pub hover: String,
    #[serde(rename = "bo")]
    pub border: String,
    #[serde(rename = "te")]
    pub text: String,
    #[serde(rename = "sg")]
    pub strong: String,
    #[serde(rename = "mu")]
    pub muted: String,
    #[serde(rename = "ok")]
    pub good: String,
    #[serde(rename = "wn")]
    pub warning: String,
    #[serde(rename = "dg")]
    pub error: String,
    /// The idle grey of a status bar, the desktop's `theme::idle`.
    #[serde(rename = "idl")]
    pub idle: String,
    /// The ten category-square fills as concatenated `rrggbb`, in
    /// `theme::CATEGORY_TILES` order (kept compact: 126 palettes ship).
    #[serde(rename = "tl")]
    pub tile_fills: String,
    /// Inks as one letter each, `w` white or `b` black: the ten category
    /// glyphs, then the text on idle (`on_idle`), then on danger.
    #[serde(rename = "ik")]
    pub inks: String,
    #[serde(rename = "okt")]
    pub good_text: String,
    #[serde(rename = "wnt")]
    pub warning_text: String,
    #[serde(rename = "dgt")]
    pub error_text: String,
}

/// A built-in theme as this device can pick it: its own name, and the six
/// level palettes of each of its dark and light variants, in
/// [`ContrastLevel::ALL`](crate::ui::theme::ContrastLevel::ALL) order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BuiltinThemeDto {
    pub id: &'static str,
    pub label: &'static str,
    pub dark: Vec<PaletteDto>,
    pub light: Vec<PaletteDto>,
}

/// A custom slot as this device can pick it: named by the slot's own name;
/// its dark or light form follows its background's luminance, like the PC's.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CustomThemeDto {
    pub id: &'static str,
    pub label: String,
    pub dark: bool,
    pub levels: Vec<PaletteDto>,
}

/// The computer's own look, so the device's "Same as PC" resolves: the
/// stored theme name (custom slots as "Custom1".."Custom3"), the dark mode
/// and the contrast level the PC runs at.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PcLookDto {
    pub theme: &'static str,
    pub dark: bool,
    pub level: &'static str,
    /// The computer's active design style as the page's `data-style` value
    /// (`liquid-slate`, `nordic-precision`, ...), so a device that follows
    /// the PC paints the same style preset.
    #[serde(rename = "designStyle")]
    pub design_style: &'static str,
}

/// The page's `data-style` value of a design style.
pub(crate) fn style_slug(style: crate::settings::DesignStyle) -> &'static str {
    use crate::settings::DesignStyle;
    match style {
        DesignStyle::LiquidSlate => "liquid-slate",
        DesignStyle::NordicPrecision => "nordic-precision",
        DesignStyle::TourBroadcast => "tour-broadcast",
        DesignStyle::ObsidianGlass => "obsidian-glass",
        DesignStyle::SoftStudio => "soft-studio",
        DesignStyle::TacticalPro => "tactical-pro",
    }
}

/// One contrast level as the device's picker shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LevelDto {
    pub id: &'static str,
    pub label: &'static str,
}

/// The device's own look: every palette the page may paint with, so a phone
/// or tablet can carry its own theme and contrast — apart from the
/// computer's — without asking for colours and without writing any PC
/// setting. Built from the same Rust palette code as the desktop
/// ([`theme::Palette::new`](crate::ui::theme::Palette::new),
/// [`theme::Palette::from_custom`](crate::ui::theme::Palette::from_custom)),
/// so there is one source of truth for every surface.
///
/// The table lives behind its own top-level key of the snapshot: a shot or
/// a status patch never carries it, only an edit that really moves a
/// palette or a custom slot's name does.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AppearanceDto {
    pub pc: PcLookDto,
    pub levels: Vec<LevelDto>,
    pub builtin: Vec<BuiltinThemeDto>,
    pub custom: Vec<CustomThemeDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Choice,
    Bool,
    Number,
    Text,
    /// An ordered list of picked values (the Last Shot window's and the two
    /// Home cards' lists), edited as ticks, up/down and Big/Normal.
    ValueList,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OptionDto {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldDto {
    pub id: String,
    pub label: &'static str,
    pub kind: FieldKind,
    /// None for an HTTPS-only row seen over plain HTTP, or any row whose
    /// value never goes back out (the write-only password shows "Set").
    pub value: Option<FieldValue>,
    pub options: Vec<OptionDto>,
    pub unit: &'static str,
    pub note: &'static str,
    /// The phone asks before writing this one.
    pub confirm: bool,
    /// HTTPS-only row (ITEM I).
    pub secure: bool,
    /// The value never comes back; the page shows "set / not set".
    pub write_only: bool,
    /// The value in the default document: the page shows a Reset button
    /// while the current value differs from it, and sends this back.
    pub default: Option<FieldValue>,
    /// Value-list rows only: the entries carry a Big/Normal switch.
    pub big: bool,
}

/// One entry of a value-list row.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ListEntryDto {
    pub id: String,
    pub big: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum FieldValue {
    Text(String),
    Bool(bool),
    Number(f64),
    List(Vec<ListEntryDto>),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SectionDto {
    pub id: &'static str,
    pub title: String,
    pub fields: Vec<FieldDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingsDto {
    pub sections: Vec<SectionDto>,
    /// Where every row lives on the redesigned pages: the main list, the
    /// pages and their groups. Static data from the typed table, so the
    /// placement is testable in specs.rs and the page script renders from
    /// it instead of guessing.
    pub pages: &'static [crate::web::specs::PageDef],
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PageDto {
    pub theme: ThemeDto,
    /// The palettes of every theme and contrast level this device may pick
    /// for itself (the "This device" block); see [`AppearanceDto`].
    pub appearance: AppearanceDto,
    pub simulator: SimulatorDto,
    pub monitor: MonitorDto,
    pub last_shot: Option<ShotDto>,
    pub shots: Vec<ShotDto>,
    /// The settings-document revision: the page reloads its settings model
    /// when it moves, not with every shot.
    pub settings_rev: u64,
    pub putting: PuttingDto,
    /// Whether the page offers its test-shot button at all: Tournament Mode
    /// on or locked, or a Pureplay simulator connected, hides it altogether
    /// (no greyed button, no note, no empty gap); the actions refuse the
    /// shot with the desktop's own words either way.
    pub test_shot_allowed: bool,
    /// The app-update card: what is installed, what the computer found and
    /// what the installer is doing right now (K1, K5).
    pub update: UpdateDto,
    /// Whether this server can also be reached over HTTPS right now: the
    /// connection choice is not HTTP-only and a certificate is available. The
    /// plain-HTTP page offers its "continue over HTTPS" handoff link only when
    /// this is true; the page itself is set per request, never cached.
    pub https_available: bool,
    /// The Remote tab's read model: the section's switches, the layout list
    /// and the four versions of what the selector resolves to.
    pub remote: RemoteDto,
}

/// The connected simulator's identity for the Remote selector: the label the
/// refusals use, the definition id the layout resolves against and the mark
/// the desktop's list shows (changed / unverified / empty).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RemoteSimDto {
    pub id: String,
    pub label: String,
    pub marker: String,
}

/// One row of the Remote layout selector.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RemoteLayoutRowDto {
    pub id: String,
    pub name: String,
    pub marker: String,
    pub active: bool,
}

/// One of the four versions (device x orientation) of the resolved layout.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RemoteViewDto {
    pub slot: String,
    /// "bottom" upright, "right" sideways: where the aim pad sits.
    pub aim: &'static str,
    pub groups: Vec<RemoteGroupDto>,
}

/// One group band of a version.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RemoteGroupDto {
    pub id: String,
    pub label: String,
    pub is_aim: bool,
    pub cards: Vec<RemoteCardDto>,
}

/// One card of a version: everything the page draws and the sheet edits.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RemoteCardDto {
    pub action: String,
    pub label: String,
    pub icon: String,
    /// "Small", "Wide" or "Large".
    pub size: &'static str,
    /// The theme token name the page tints by.
    pub color: &'static str,
    pub show_label: bool,
    pub changed: bool,
    pub has_key: bool,
    /// Why the card cannot be pressed (the tooltip of its disabled look);
    /// `None` when it can.
    pub disabled_reason: Option<String>,
    /// The card's key spec, and the definition's default for "Use default".
    pub key: Option<String>,
    pub default_key: Option<String>,
    /// "Off", "KeepDown" or "SendAfter", with its milliseconds.
    pub hold: &'static str,
    pub hold_ms: u64,
    /// The key a `SendAfter` hold sends after its delay — the real one, so
    /// the page's Hold key row shows it instead of a placeholder.
    pub hold_key: Option<String>,
    pub double_tap_ms: u64,
}

/// The Remote tab's read model. Built from the `Remote` section and the
/// shared layout resolution, so the page and the desktop editor show the
/// same cards in the same order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RemoteDto {
    pub enabled: bool,
    pub bring_to_front: bool,
    /// The connected simulator, for the selector's "auto" line; `None` while
    /// nothing is connected.
    pub simulator: Option<RemoteSimDto>,
    /// The built-in id follow mode resolves to (`general`): the page edits
    /// against it while no layout is picked, instead of the empty string the
    /// operations refuse. One layout set serves every simulator.
    pub follow_id: String,
    /// The selector's rows: the connected simulator's three built-ins and
    /// the user's own layouts.
    pub layouts: Vec<RemoteLayoutRowDto>,
    /// The four versions, in the editor's order.
    pub views: Vec<RemoteViewDto>,
    /// The key allow-list as specs and the user's own icon names.
    pub key_specs: Vec<String>,
    pub user_icons: Vec<String>,
}

fn remote_dto(state: &crate::state::UiState) -> RemoteDto {
    use crate::remote::{
        cards::{CardColor, CardSize, HoldMode},
        defs::{SimDef, Template},
        icons::list_icons,
        preview::{
            builtin_marker, custom_marker, default_key, preview, AimPlacement, PREVIEW_SLOTS,
        },
        settings::RemoteSettings,
    };
    let settings: &RemoteSettings = &state.settings.remote;
    let found = state.simulator.as_ref().map(|t| t.simulator);
    let def = found
        .map(SimDef::for_found)
        .unwrap_or_else(crate::remote::defs::generic);
    let simulator = state.simulator.as_ref().map(|t| RemoteSimDto {
        id: def.id.to_string(),
        label: t.label.clone(),
        marker: builtin_marker(settings, def).label().to_string(),
    });
    let active = settings.active_layout.trim();
    // Follow mode resolves to the connected simulator's General built-in;
    // the page edits against this id while nothing is picked.
    let follow_id = RemoteSettings::builtin_id(Template::General);
    let mut layouts: Vec<RemoteLayoutRowDto> = Template::ALL
        .iter()
        .map(|t| {
            let id = RemoteSettings::builtin_id(*t);
            let row_active = active == id;
            RemoteLayoutRowDto {
                name: t.label().to_string(),
                marker: builtin_marker(settings, def).label().to_string(),
                id,
                active: row_active,
            }
        })
        .collect();
    for layout in &settings.custom_layouts {
        layouts.push(RemoteLayoutRowDto {
            id: layout.id.clone(),
            name: layout.name.clone(),
            marker: custom_marker(settings, &layout.id).label().to_string(),
            active: active == layout.id,
        });
    }
    // The layouts are one set for every simulator, so the page draws the same
    // cards whatever is connected (or nothing); a card the connected
    // simulator has no key for is shown disabled with its reason, and a press
    // is refused until a simulator with keys is connected (`actions.rs`
    // `remote_card`).
    let view_def = def;
    let connected_def = found.map(SimDef::for_found);
    let views: Vec<RemoteViewDto> = PREVIEW_SLOTS
        .iter()
        .map(|(slot, _)| {
            let layout = preview(settings, view_def, *slot);
            RemoteViewDto {
                slot: format!("{slot:?}"),
                aim: match layout.aim {
                    AimPlacement::BottomStrip => "bottom",
                    AimPlacement::RightHalf => "right",
                },
                groups: layout
                    .groups
                    .iter()
                    .map(|group| RemoteGroupDto {
                        id: group.id.clone(),
                        label: group.label.clone(),
                        is_aim: group.is_aim,
                        cards: group
                            .cards
                            .iter()
                            .map(|card| RemoteCardDto {
                                action: card.action.clone(),
                                label: card.label.clone(),
                                icon: card.icon.clone(),
                                size: match card.size {
                                    CardSize::Small => "Small",
                                    CardSize::Wide => "Wide",
                                    CardSize::Large => "Large",
                                },
                                color: match card.color {
                                    CardColor::None => "None",
                                    CardColor::Accent => "Accent",
                                    CardColor::Ok => "Ok",
                                    CardColor::Warn => "Warn",
                                    CardColor::Danger => "Danger",
                                },
                                show_label: card.show_label,
                                changed: card.changed,
                                has_key: card.key.is_some(),
                                disabled_reason: crate::remote::preview::disabled_reason(
                                    connected_def,
                                    card,
                                ),
                                key: card.key.as_ref().map(|k| k.spec()),
                                default_key: default_key(view_def, &card.action).map(|k| k.spec()),
                                hold: match card.hold {
                                    HoldMode::Off => "Off",
                                    HoldMode::KeepDown => "KeepDown",
                                    HoldMode::SendAfter { .. } => "SendAfter",
                                },
                                hold_ms: card.hold.delay_ms().unwrap_or(0),
                                hold_key: match card.hold {
                                    HoldMode::SendAfter { key, .. } => Some(key.spec()),
                                    _ => None,
                                },
                                double_tap_ms: card.double_tap.map(|d| d.interval_ms).unwrap_or(0),
                            })
                            .collect(),
                    })
                    .collect(),
            }
        })
        .collect();
    RemoteDto {
        enabled: settings.enabled,
        bring_to_front: settings.bring_to_front,
        simulator,
        follow_id,
        layouts,
        views,
        key_specs: crate::remote::list_key_specs(),
        user_icons: list_icons(),
    }
}

/// The phone page's app-update card. Over plain HTTP the server sends this
/// with no version and no notes (the secure-only rule) and the page shows a
/// hint instead of the controls.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UpdateDto {
    /// The version running now, as the desktop shows it.
    pub installed: String,
    /// The update the computer found, if any; notes are plain text.
    pub available: Option<UpdateOfferDto>,
    /// What the installer is doing: "idle", "checking", "downloading",
    /// "verifying", "installing", "restarting", or the refusal's reason.
    pub state: String,
    /// Downloaded and total bytes while downloading, for the progress line.
    pub progress: Option<UpdateProgressDto>,
    /// Whether this installation can replace itself (K6).
    pub can_install: bool,
    /// What the last check found when there was nothing to offer:
    /// "up-to-date", or "no-release" — the channel has no release yet (the
    /// stable channel before its first full release), which the page says as
    /// "No stable release yet" and never as up to date. `None` until a check
    /// has run, or while an update is available.
    pub outcome: Option<String>,
}

impl UpdateDto {
    /// What a plain-HTTP connection gets: no version, no notes, no controls —
    /// the page shows its HTTPS hint instead (the secure-only rule).
    pub fn hidden() -> Self {
        UpdateDto {
            installed: String::new(),
            available: None,
            state: "https-only".to_string(),
            progress: None,
            can_install: false,
            outcome: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UpdateOfferDto {
    pub tag: String,
    pub notes: String,
    pub prerelease: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UpdateProgressDto {
    pub downloaded: u64,
    pub total: Option<u64>,
}

/// The Home page's putting card: the state its buttons act on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PuttingDto {
    /// "Enable Webcam Putting", the master switch. Off: the card shows "Off"
    /// and starts nothing.
    pub master: bool,
    pub enabled: bool,
    /// The putting bar's fixed words and colour family, the same the
    /// desktop banner shows: with the master switch off a monitor that
    /// putts from its own unit reads as "Using launch monitor putting".
    pub status: String,
    pub tone: &'static str,
    /// The "Open and Close Putting Window With the Putter" setting: what the
    /// Home card's Auto Close button toggles.
    pub auto_close: bool,
}

pub fn snapshot(ctx: &SharedContext) -> PageDto {
    let state = ctx.snapshot();
    let status = ctx.monitor_status();
    let registry = MonitorRegistry::with_defaults();
    let model = registry
        .descriptor(state.active_monitor)
        .map(|descriptor| descriptor.short_name.to_string())
        .unwrap_or_else(|| "Launch monitor".to_string());
    // The reported link state wins when a driver is up; otherwise the stored
    // one (the harness drives it) decides.
    let connected = state
        .monitor_link
        .or_else(|| status.as_ref().map(|status| status.link))
        .is_some_and(|link| link == MonitorLinkState::Connected);
    let armed = status.as_ref().map(|s| s.armed).unwrap_or(false);
    let mon_bar = crate::status::MonitorBar::from(
        state
            .monitor_link
            .or_else(|| status.as_ref().map(|s| s.link)),
        armed,
        state.arm_unconfirmed,
    );
    let shot_video = state.monitor_capabilities.shot_video_download;
    let simulator = simulator_dto(&state);
    let monitor = MonitorDto {
        model,
        status: mon_bar.phrase().to_string(),
        tone: mon_bar.tone().key(),
        battery: limited(&state.lm_battery, 8, |b| b.is_ascii_digit() || b == b'%'),
        charging: state.lm_charging.label().to_string(),
        signal: limited(&state.lm_rssi, 8, |b| b.is_ascii_digit() || b == b'-'),
        armed,
        connected,
        shot_video,
        link_warning: state.link_warning.as_ref().map(|w| LinkWarningDto {
            mode: safe_text(&w.mode, 16),
            message: safe_text(&w.message, 240),
            tone: w.tone.key(),
        }),
    };
    let shots: Vec<_> = state
        .shot_store
        .iter()
        .take(RECENT_SHOTS)
        .map(|shot| shot_dto(&state.settings, shot, &ctx.shots_dir()))
        .collect();
    let last_shot = shots.first().cloned();
    let (tournament_on, pureplay_on) =
        ctx.read_ui(|ui| (ui.tournament.active(), ui.pureplay_simulator_active()));
    let test_shot_allowed = !(tournament_on || pureplay_on);
    PageDto {
        theme: theme_dto(&state.settings),
        appearance: appearance_dto(&state.settings),
        simulator,
        monitor,
        last_shot,
        shots,
        settings_rev: ctx.settings_revision(),
        putting: PuttingDto {
            master: state.settings.putting.putting_enabled,
            enabled: state.putting_enabled,
            // The same decision the desktop card runs (status.rs): the bar's
            // own state with the master switch on, otherwise the monitor that
            // putts from its own unit reads as using that putting.
            status: state
                .putting_bar
                .shown(state.active_monitor, state.settings.putting.putting_enabled)
                .phrase()
                .to_string(),
            tone: state
                .putting_bar
                .shown(state.active_monitor, state.settings.putting.putting_enabled)
                .tone()
                .key(),
            auto_close: state.settings.putting.only_launch_when_putting,
        },
        test_shot_allowed,
        update: update_dto(&state),
        https_available: false,
        remote: remote_dto(&state),
    }
}

/// The update card's read model: nothing here is a write, and the notes stay
/// plain text for the page to put in `textContent`.
fn update_dto(state: &UiState) -> UpdateDto {
    use crate::state::UpdateInstallState as Install;
    let (state_word, progress) = match &state.update_install_state {
        Install::Idle => ("idle".to_string(), None),
        Install::Checking => ("checking".to_string(), None),
        Install::Downloading { downloaded, total } => (
            "downloading".to_string(),
            Some(UpdateProgressDto {
                downloaded: *downloaded,
                total: *total,
            }),
        ),
        Install::Verifying => ("verifying".to_string(), None),
        Install::Installing => ("installing".to_string(), None),
        Install::Restarting => ("restarting".to_string(), None),
        Install::Error(reason) => (reason.clone(), None),
    };
    UpdateDto {
        installed: crate::updates::current_version_display(),
        available: state
            .available_update
            .as_ref()
            .map(|update| UpdateOfferDto {
                tag: update.tag_name.clone(),
                notes: update.body.clone().unwrap_or_default(),
                prerelease: update.is_prerelease,
            }),
        state: state_word,
        progress,
        can_install: state
            .available_update
            .as_ref()
            .is_some_and(|update| update.can_self_update()),
        outcome: state.update_outcome.map(|outcome| match outcome {
            crate::state::UpdateOutcome::UpToDate => "up-to-date".to_string(),
            crate::state::UpdateOutcome::NoReleaseOnChannel => "no-release".to_string(),
        }),
    }
}

fn simulator_dto(state: &UiState) -> SimulatorDto {
    let sim_bar = crate::status::SimulatorBar::from(state.simulator_link.phase);
    let phase = match state.simulator_link.phase {
        SimulatorPhase::Idle => Phase::Idle,
        SimulatorPhase::Looking => Phase::Looking,
        SimulatorPhase::Choosing => Phase::Choosing,
        SimulatorPhase::Connecting => Phase::Connecting,
        SimulatorPhase::Connected => Phase::Connected,
    };
    SimulatorDto {
        phase,
        status: sim_bar.phrase().to_string(),
        tone: sim_bar.tone().key(),
        name: safe_text(&state.simulator_link.label, 120),
        club: safe_text(&state.gspro_club, 24),
        handedness: safe_text(&state.gspro_handed, 24),
        tournament: match state.tournament {
            Tournament::Off => "off",
            Tournament::On => "on",
            Tournament::Locked => "locked",
        },
        relay_warning: state.relay_unverified,
        choices: state
            .simulator_choices
            .iter()
            .enumerate()
            .map(|(index, target)| ChoiceDto {
                index,
                label: safe_text(&target.label, 120),
            })
            .collect(),
    }
}

fn shot_dto(
    settings: &AppSettings,
    stored: &crate::shot_store::StoredShot,
    shots: &std::path::Path,
) -> ShotDto {
    let shot = &stored.shot;
    // The shot's own flag decides, never the current mode: a Bluetooth shot
    // stays "no video" after a switch to Wi-Fi, and a failed download says
    // so instead of downloading for ever.
    let videos = video_line(stored, settings.video.auto_download_shot_videos, shots);
    ShotDto {
        id: stored.id.clone(),
        number: shot.shot_number,
        club: safe_text(&shot.club, 24),
        created_at: stored.created_at,
        clip_fps: stored.clip_fps.max(1),
        metrics: MetricsDto {
            ball_speed: shot.ball_speed,
            club_speed: measured(shot.club_speed),
            spin_rate: measured(shot.spin_rate),
            spin_axis: shot.spin_axis,
            launch_horizontal: shot.hla,
            launch_vertical: shot.vla,
            // The same gates as the desktop tiles (ui/shot_metrics.rs): a
            // spin rate opens back and side spin. A negative side spin is
            // a measurement (a hook or fade), not an absence, so it passes
            // through; a club speed opens the smash.
            back_spin: if shot.spin_rate > 0.0 {
                Some(shot.back_spin)
            } else {
                None
            },
            side_spin: if shot.spin_rate > 0.0 {
                Some(shot.side_spin)
            } else {
                None
            },
            // The launch monitor's own values: carried straight over, null
            // where the unit did not measure them.
            smash: if shot.club_speed > 0.0 {
                Some(shot.smash_factor)
            } else {
                None
            },
            attack_angle: shot.attack_angle,
            club_path: shot.club_path,
            carry: shot.carry,
            total: shot.total,
            side_carry: shot.side_carry,
            apex: shot.apex,
            descent_angle: shot.descent_angle,
            face_angle: shot.face_angle,
            dynamic_loft: shot.dynamic_loft,
            impact_horizontal: shot.impact_horizontal,
            impact_vertical: shot.impact_vertical,
        },
        videos: videos.to_vec(),
    }
}

/// The two video rows the tablet sees for one shot. The shot's own flag
/// decides, never the current mode: a Bluetooth shot stays "no video" after
/// a switch to Wi-Fi, and a failed download says so instead of downloading
/// for ever. "Ready" stays derived from the files.
pub fn video_line(
    stored: &crate::shot_store::StoredShot,
    auto_download: bool,
    shots: &std::path::Path,
) -> [VideoDto; 2] {
    let downloading = stored.video == crate::shot_store::VideoFlag::Expected && auto_download;
    let failed = stored.video == crate::shot_store::VideoFlag::Failed;
    let video = |angle: u8, label| VideoDto {
        angle,
        label,
        fps: match angle {
            // The Impact Vision clip's own rate; an older shot's second
            // clip has none saved and carries the shot's one rate.
            2 => stored.angle2_clip_fps.unwrap_or(stored.clip_fps).max(1),
            _ => stored.clip_fps.max(1),
        },
        status: if angle_available(stored, angle, shots) {
            VideoStatus::Ready
        } else if failed {
            VideoStatus::Failed
        } else if downloading && angle == 1 {
            VideoStatus::Downloading
        } else {
            VideoStatus::Unavailable
        },
    };
    [video(1, "Shot Vision"), video(2, "Impact Vision")]
}

fn angle_available(
    stored: &crate::shot_store::StoredShot,
    angle: u8,
    shots: &std::path::Path,
) -> bool {
    match angle {
        1 | 2 => stored.clip_available(shots, angle),
        _ => false,
    }
}

/// The settings model, on its own: the page loads it when Settings is
/// opened and while it is open, not with every shot (the snapshot no longer
/// carries it). Generated from the typed table in [`crate::web::specs`]:
/// one section per group, one row per listed setting, nothing else. What
/// the table does not list never appears.
pub(crate) fn settings_snapshot(ctx: &SharedContext, secure: bool) -> SettingsDto {
    let state = ctx.snapshot();
    settings_dto(&state, secure)
}

/// The settings sections, generated from the typed table in
/// [`crate::web::specs`]: one section per group, one row per listed
/// setting, nothing else. What the table does not list never appears.
fn settings_dto(state: &UiState, secure: bool) -> SettingsDto {
    let kind = state.active_monitor;
    let title = MonitorRegistry::with_defaults()
        .descriptor(kind)
        .map(|descriptor| descriptor.short_name.to_string())
        .unwrap_or_else(|| "Launch monitor".to_string());
    SettingsDto {
        sections: crate::web::specs::read_rows(
            &state.settings,
            kind,
            &title,
            secure,
            state.pureplay_simulator_active(),
        ),
        pages: crate::web::specs::layout(),
    }
}

pub(crate) trait WebName {
    fn name_for_web(self) -> &'static str;
}

impl WebName for crate::launch_monitor::mlm2pro::settings::BallType {
    fn name_for_web(self) -> &'static str {
        match self {
            Self::Premium => "Premium",
            Self::Range => "Range",
            Self::ChromeSoftX => "ChromeSoftX",
            Self::ProV1 => "ProV1",
            Self::ProV1x => "ProV1x",
        }
    }
}

impl WebName for crate::launch_monitor::mlm2xpro::settings::BallType {
    fn name_for_web(self) -> &'static str {
        match self {
            Self::Premium => "Premium",
            Self::Range => "Range",
            Self::TitleistProV1 => "TitleistProV1",
            Self::TitleistProV1X => "TitleistProV1X",
            Self::CallawayChromeSoftX => "CallawayChromeSoftX",
            Self::CallawayChromeTour => "CallawayChromeTour",
        }
    }
}

impl WebName for crate::launch_monitor::sgo::settings::ModelSelection {
    fn name_for_web(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::Home => "Home",
            Self::Omni => "Omni",
        }
    }
}

impl WebName for crate::launch_monitor::sgo::settings::SpinSource {
    fn name_for_web(self) -> &'static str {
        match self {
            Self::Measured => "Measured",
            Self::Calculated => "Calculated",
        }
    }
}

impl WebName for crate::launch_monitor::sgo::settings::HandSelection {
    /// The serde names of the enum: what `write_path` takes and the desktop
    /// stores.
    fn name_for_web(self) -> &'static str {
        match self {
            Self::FollowSimulator => "FollowSimulator",
            Self::Right => "Right",
            Self::Left => "Left",
        }
    }
}

impl WebName for crate::settings::RapsodoModel {
    /// The serde names of the enum: what `write_path` takes and the desktop
    /// stores.
    fn name_for_web(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Mlm2Pro => "Mlm2Pro",
            Self::Mlm2xPro => "Mlm2xPro",
        }
    }
}

/// The device-look table: one palette per selectable theme per contrast
/// level, computed with the same Rust code as the desktop, so a phone or
/// tablet paints its own choice exactly like the PC paints the same choice.
pub(crate) fn appearance_dto(settings: &AppSettings) -> AppearanceDto {
    use crate::settings::AppTheme;
    use crate::ui::theme::{ContrastLevel, Palette};
    let app = &settings.application_settings;
    let builtin = AppTheme::ALL
        .iter()
        .map(|theme| BuiltinThemeDto {
            id: theme.name(),
            label: theme.name(),
            dark: ContrastLevel::ALL
                .iter()
                .map(|level| palette_dto(&Palette::new(*theme, true, *level)))
                .collect(),
            light: ContrastLevel::ALL
                .iter()
                .map(|level| palette_dto(&Palette::new(*theme, false, *level)))
                .collect(),
        })
        .collect();
    let custom = [AppTheme::Custom1, AppTheme::Custom2, AppTheme::Custom3]
        .iter()
        .filter_map(|theme| {
            let slot = theme.custom_slot()?;
            let stored = app.custom_theme(slot)?;
            let colors = stored.base_colors();
            Some(CustomThemeDto {
                id: theme.name(),
                label: app.theme_display_name(*theme),
                dark: colors.dark(),
                levels: ContrastLevel::ALL
                    .iter()
                    .map(|level| palette_dto(&Palette::from_custom(&colors, *level)))
                    .collect(),
            })
        })
        .collect();
    AppearanceDto {
        pc: PcLookDto {
            theme: app.theme.name(),
            dark: app.dark_theme,
            level: app.contrast_level.name(),
            design_style: style_slug(app.design_style),
        },
        levels: ContrastLevel::ALL
            .iter()
            .map(|level| LevelDto {
                id: level.name(),
                label: level.name(),
            })
            .collect(),
        builtin,
        custom,
    }
}

/// One palette as the page paints it: the theme's colours plus the state
/// colours lifted to this level's text floor (the desktop's own rule for
/// drawing a state colour as text), all as `#rrggbb`.
pub(crate) fn palette_dto(p: &crate::ui::theme::Palette) -> PaletteDto {
    let lift = |color| crate::ui::theme::state_text(p, p.level, color);
    PaletteDto {
        accent: hex(p.accent),
        on_accent: hex(p.on_accent),
        surface: hex(p.surface),
        panel: hex(p.panel),
        card: hex(p.card),
        stripe: hex(p.stripe),
        button: hex(p.button),
        hover: hex(p.hover),
        border: hex(p.border),
        text: hex(p.text),
        strong: hex(p.strong),
        muted: hex(p.muted),
        good: hex(p.good),
        warning: hex(p.warning),
        error: hex(p.error),
        idle: hex(crate::ui::theme::idle(p)),
        tile_fills: crate::ui::theme::category_tiles(p)
            .iter()
            .map(|(fill, _)| hex(*fill)[1..].to_string())
            .collect(),
        inks: crate::ui::theme::category_tiles(p)
            .iter()
            .map(|(_, ink)| *ink)
            .chain([crate::ui::theme::on_idle(p), crate::ui::theme::on_danger(p)])
            .map(|ink| {
                if ink == egui::Color32::WHITE {
                    'w'
                } else {
                    'b'
                }
            })
            .collect(),
        good_text: hex(lift(p.good)),
        warning_text: hex(lift(p.warning)),
        error_text: hex(lift(p.error)),
    }
}

fn theme_dto(settings: &AppSettings) -> ThemeDto {
    // The palette at the level the app runs, so the phone page previews the
    // same colours the PC shows — built-in or custom theme alike.
    let (source, level, _) = theme::theme_key(&settings.application_settings);
    let palette = match source {
        theme::ThemeSource::Builtin { theme, dark } => theme::Palette::new(theme, dark, level),
        theme::ThemeSource::Custom(colors) => theme::Palette::from_custom(&colors, level),
    };
    ThemeDto {
        dark: palette.dark,
        high_contrast: palette.high_contrast,
        accent: hex(palette.accent),
        surface: hex(palette.surface),
        panel: hex(palette.panel),
        card: hex(palette.card),
        stripe: hex(palette.stripe),
        button: hex(palette.button),
        hover: hex(palette.hover),
        border: hex(palette.border),
        text: hex(palette.text),
        strong: hex(palette.strong),
        muted: hex(palette.muted),
        ok: hex(palette.good),
        warn: hex(palette.warning),
        danger: hex(palette.error),
        idle: hex(crate::ui::theme::idle(&palette)),
        on_idle: hex(crate::ui::theme::on_idle(&palette)),
        on_danger: hex(crate::ui::theme::on_danger(&palette)),
        tiles: crate::ui::theme::CATEGORY_TILES
            .iter()
            .zip(crate::ui::theme::category_tiles(&palette))
            .flat_map(|(name, (fill, ink))| {
                [
                    (format!("cat_{name}"), hex(fill)),
                    (format!("cat_{name}_ink"), hex(ink)),
                ]
            })
            .collect(),
    }
}

fn hex(color: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

fn safe_text(value: &str, max: usize) -> String {
    limited(value, max, |b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b' ' | b'-' | b'_' | b'.' | b':' | b',' | b'(' | b')' | b'/' | b'%'
            )
    })
}

fn limited(value: &str, max: usize, allowed: impl Fn(u8) -> bool) -> String {
    value
        .chars()
        .take(max)
        .filter(|c| c.is_ascii() && allowed(*c as u8))
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::measurement::ShotRecord;
    use crate::shot_store::{StoredShot, VideoFlag};
    use std::time::SystemTime;

    fn shot(video: VideoFlag) -> StoredShot {
        let mut s = StoredShot::new("t".into(), SystemTime::UNIX_EPOCH, ShotRecord::default());
        s.video = video;
        s
    }

    #[test]
    fn an_old_file_without_the_key_reads_as_no_video() {
        let s = shot(VideoFlag::Failed);
        let mut json = serde_json::to_value(&s).unwrap();
        json.as_object_mut().unwrap().remove("video");
        let stored: StoredShot = serde_json::from_value(json).unwrap();
        assert_eq!(stored.video, VideoFlag::None);
    }

    /// A shots directory with the given shot's clip files really in it.
    /// The guard and the path together: the guard removes the folder when
    /// the test drops it, panics included.
    fn shots_with(
        name: &str,
        shot: &StoredShot,
        files: &[&str],
    ) -> (crate::testdirs::TempDirGuard, std::path::PathBuf) {
        let temp_guard = crate::testdirs::TempDirGuard::new(&format!("dto-shots-{name}"));
        let root = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&root).unwrap();
        let dir = root.join(name);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::create_dir_all(dir.join(&shot.id));
        for file in files {
            std::fs::write(dir.join(&shot.id).join(file), b"clip").unwrap();
        }
        (temp_guard, dir)
    }

    #[test]
    fn a_bluetooth_shot_stays_no_video_after_a_mode_switch() {
        let s = shot(VideoFlag::None);
        let (_keep1, _dir1) = shots_with("bluetooth", &s, &[]);
        let statuses = video_line(&s, true, &_dir1);
        assert_eq!(statuses[0].status, VideoStatus::Unavailable);
        assert_eq!(statuses[1].status, VideoStatus::Unavailable);
    }

    #[test]
    fn a_failed_download_says_so_instead_of_downloading() {
        let s = shot(VideoFlag::Failed);
        let (_keep2, _dir2) = shots_with("failed", &s, &[]);
        let statuses = video_line(&s, true, &_dir2);
        assert_eq!(statuses[0].status, VideoStatus::Failed);
        assert_eq!(statuses[1].status, VideoStatus::Failed);
    }

    #[test]
    fn an_expected_clip_downloads_only_the_swing_angle() {
        let s = shot(VideoFlag::Expected);
        let (_keep3, _dir3) = shots_with("expected", &s, &[]);
        let statuses = video_line(&s, true, &_dir3);
        assert_eq!(statuses[0].status, VideoStatus::Downloading);
        assert_eq!(statuses[1].status, VideoStatus::Unavailable);
        // With auto-download off, even the expected clip waits for nothing.
        let (_keep4, _dir4) = shots_with("expected-off", &s, &[]);
        let off = video_line(&s, false, &_dir4);
        assert_eq!(off[0].status, VideoStatus::Unavailable);
    }

    /// The page counts frames at the rate each clip really has: the Impact
    /// Vision clip's own once the shot saved one, and the shot's one rate
    /// for an older shot's second clip, as the page always used.
    #[test]
    fn each_clip_carries_its_own_frame_rate() {
        let mut s = shot(VideoFlag::None);
        s.angle1 = Some("angle_1.mp4".into());
        s.angle2 = Some("angle_2.mp4".into());
        s.clip_fps = 40;
        let (_keep, dir) = shots_with("fps", &s, &["angle_1.mp4", "angle_2.mp4"]);
        let videos = video_line(&s, true, &dir);
        assert_eq!(videos[0].fps, 40, "the swing clip's own rate");
        assert_eq!(videos[1].fps, 40, "none saved: the shot's one rate");
        // The Impact clip's own rate, once the shot has one saved.
        s.angle2_clip_fps = Some(3);
        let videos = video_line(&s, true, &dir);
        assert_eq!(videos[0].fps, 40);
        assert_eq!(videos[1].fps, 3, "the impact clip's own rate");
    }

    #[test]
    fn two_angles_one_clip_keeps_the_ready_one_ready() {
        let mut s = shot(VideoFlag::Expected);
        s.angle1 = Some("angle_1.mp4".into());
        let (_keep5, _dir5) = shots_with("one-clip", &s, &["angle_1.mp4"]);
        let statuses = video_line(&s, true, &_dir5);
        assert_eq!(statuses[0].status, VideoStatus::Ready);
        assert_eq!(statuses[1].status, VideoStatus::Unavailable);
    }

    /// D1: a clip the record still names but the disk has lost counts as not
    /// available, on the phone page exactly as in the windows.
    #[test]
    fn a_listed_clip_whose_file_is_gone_is_not_ready() {
        let mut s = shot(VideoFlag::None);
        s.angle1 = Some("angle_1.mp4".into());
        s.angle2 = Some("angle_2.mp4".into());
        let (_keep6, dir) = shots_with("gone", &s, &["angle_1.mp4"]);
        let statuses = video_line(&s, true, &dir);
        assert_eq!(statuses[0].status, VideoStatus::Ready);
        assert_eq!(statuses[1].status, VideoStatus::Unavailable);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn link_warning_is_exposed_in_monitor_dto_with_safe_text() {
        let guard = crate::testdirs::TempDirGuard::new("dto-link-warn");
        let dir = guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        assert!(snapshot(&ctx).monitor.link_warning.is_none());

        let msg = "USB connection unstable: 3 drops in 10 minutes. Try a different USB port or cable, and avoid hubs or extension cables.";
        ctx.set_link_warning("usb", msg);
        let w = snapshot(&ctx)
            .monitor
            .link_warning
            .expect("link_warning exposed");
        assert_eq!(w.mode, "usb");
        assert_eq!(w.tone, "warning");
        assert_eq!(w.message, msg);

        ctx.clear_link_warning();
        assert!(snapshot(&ctx).monitor.link_warning.is_none());
    }
}
