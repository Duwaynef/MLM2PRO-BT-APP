//! The explicit read model sent to the tablet. Nothing here serializes
//! `UiState` or `AppSettings` directly, and no serial, token, Wi-Fi value,
//! account value, file path or foreign LAN address enters it.

use crate::launch_monitor::{
    LaunchMonitorKind, MonitorLinkState, MonitorRegistry,
};
use crate::settings::{Simulator, AppSettings};
use crate::state::{SimulatorPhase, SharedContext, Tournament, UiState};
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
    pub name: String,
    pub club: String,
    pub handedness: String,
    pub tournament: &'static str,
    pub relay_warning: bool,
    pub choices: Vec<ChoiceDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MonitorDto {
    pub model: String,
    pub status: String,
    pub battery: String,
    /// The charging state's own words ("charging", "fully charged", ...): the
    /// page shows a bolt beside the battery while charging, like the desktop
    /// badge does.
    pub charging: String,
    pub signal: String,
    pub armed: bool,
    pub connected: bool,
    pub shot_video: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoStatus {
    Ready,
    Downloading,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VideoDto {
    pub angle: u8,
    pub label: &'static str,
    pub status: VideoStatus,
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
    if value > 0.0 { Some(value) } else { None }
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
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Choice,
    Bool,
    Number,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OptionDto {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldDto {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub value: FieldValue,
    pub options: Vec<OptionDto>,
    pub unit: &'static str,
    pub note: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum FieldValue {
    Text(String),
    Bool(bool),
    Number(f64),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MonitorSettingsDto {
    pub kind: LaunchMonitorKind,
    pub model: String,
    pub fields: Vec<FieldDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingsDto {
    pub simulator: FieldDto,
    pub auto_connect: FieldDto,
    pub tournament_mode: FieldDto,
    pub monitor: MonitorSettingsDto,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PageDto {
    pub theme: ThemeDto,
    pub simulator: SimulatorDto,
    pub monitor: MonitorDto,
    pub last_shot: Option<ShotDto>,
    pub shots: Vec<ShotDto>,
    pub settings: SettingsDto,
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
    let armed = status.map(|status| status.armed).unwrap_or(false);
    let shot_video = state.monitor_capabilities.shot_video_download;
    let simulator = simulator_dto(&state);
    let monitor = MonitorDto {
        model,
        status: launch_status(&state.lm_status),
        battery: limited(&state.lm_battery, 8, |b| b.is_ascii_digit() || b == b'%'),
        charging: state.lm_charging.label().to_string(),
        signal: limited(&state.lm_rssi, 8, |b| b.is_ascii_digit() || b == b'-'),
        armed,
        connected,
        shot_video,
    };
    let shots: Vec<_> = state
        .shot_store
        .iter()
        .take(RECENT_SHOTS)
        .map(|shot| shot_dto(&state.settings, shot, shot_video, ctx))
        .collect();
    let last_shot = shots.first().cloned();
    PageDto {
        theme: theme_dto(&state.settings),
        simulator,
        monitor,
        last_shot,
        shots,
        settings: settings_dto(&state),
    }
}

fn simulator_dto(state: &UiState) -> SimulatorDto {
    let phase = match state.simulator_link.phase {
        SimulatorPhase::Idle => Phase::Idle,
        SimulatorPhase::Looking => Phase::Looking,
        SimulatorPhase::Choosing => Phase::Choosing,
        SimulatorPhase::Connecting => Phase::Connecting,
        SimulatorPhase::Connected => Phase::Connected,
    };
    SimulatorDto {
        phase,
        status: safe_text(&state.gspro_status, 80),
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

fn launch_status(status: &str) -> String {
    // The drivers' status and log texts can name the unit (its serial) or an
    // address. The tablet only ever gets one of a few safe state words.
    let upper = status.to_ascii_uppercase();
    if upper.contains("ATTEMPTING")
        || upper.contains("CONNECTING")
        || upper.contains("LOOKING")
        || upper.contains("SEARCHING")
    {
        "CONNECTING"
    } else if upper.contains("DISCONNECT") || upper.contains("NOT CONNECTED") {
        "NOT CONNECTED"
    } else if upper.contains("CONNECTED") || upper.contains("READY") {
        "CONNECTED"
    } else if upper.contains("ARMED") {
        "ARMED"
    } else if upper.contains("DISARM") {
        "DISARMED"
    } else {
        ""
    }
    .to_string()
}

fn shot_dto(
    settings: &AppSettings,
    stored: &crate::shot_store::StoredShot,
    shot_video: bool,
    ctx: &SharedContext,
) -> ShotDto {
    let shot = &stored.shot;
    let current = ctx.is_current_session(&stored.session);
    let downloading = shot_video && settings.video.auto_download_shot_videos && current;
    let video = |angle: u8, label| VideoDto {
        angle,
        label,
        status: if angle_available(stored, angle) {
            VideoStatus::Ready
        } else if downloading && angle == 1 {
            VideoStatus::Downloading
        } else {
            VideoStatus::Unavailable
        },
    };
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
        videos: vec![
            video(1, "Shot Vision"),
            video(2, "Impact Vision"),
        ],
    }
}

fn angle_available(stored: &crate::shot_store::StoredShot, angle: u8) -> bool {
    match angle {
        1 => stored.angle1.is_some(),
        2 => stored.angle2.is_some(),
        _ => false,
    }
}

fn settings_dto(state: &UiState) -> SettingsDto {
    let settings = &state.settings;
    let simulator_options = Simulator::ALL
        .into_iter()
        // Custom needs an address and port, which the tablet page does not offer.
        .filter(|simulator| *simulator != Simulator::Custom)
        .map(|simulator| OptionDto {
            value: simulator.name().to_string(),
            label: simulator.label().to_string(),
        })
        .collect();
    SettingsDto {
        simulator: FieldDto {
            key: "simulator",
            label: "Simulator",
            kind: FieldKind::Choice,
            value: FieldValue::Text(settings.open_connect.simulator.name().to_string()),
            options: simulator_options,
            unit: "",
            note: "",
        },
        auto_connect: FieldDto {
            key: "auto_connect",
            label: "Connect Automatically",
            kind: FieldKind::Bool,
            value: FieldValue::Bool(settings.open_connect.auto_connect),
            options: Vec::new(),
            unit: "",
            note: "",
        },
        tournament_mode: FieldDto {
            key: "tournament_mode",
            label: "Tournament Mode",
            kind: FieldKind::Bool,
            value: FieldValue::Bool(settings.open_connect.tournament_mode),
            options: Vec::new(),
            unit: "",
            note: "",
        },
        monitor: monitor_settings_dto(state),
    }
}

fn monitor_settings_dto(state: &UiState) -> MonitorSettingsDto {
    let settings = &state.settings;
    let kind = state.active_monitor;
    let model = MonitorRegistry::with_defaults()
        .descriptor(kind)
        .map(|descriptor| descriptor.short_name.to_string())
        .unwrap_or_else(|| "Launch monitor".to_string());
    let fields = match kind {
        LaunchMonitorKind::Mlm2Pro => {
            let mut fields = vec![
                rapsodo_model_field(settings),
                bool_field(
                    "mlm2pro_auto_wake",
                    "Wake Launch Monitor Automatically",
                    "/Monitors/Mlm2Pro/AutoWake",
                    settings.monitors.mlm2pro.auto_wake,
                    "",
                ),
                choice_field(
                    "mlm2pro_ball",
                    "Ball",
                    "/Monitors/Mlm2Pro/BallType",
                    crate::launch_monitor::mlm2pro::settings::BallType::ALL
                        .into_iter()
                        .map(|ball| (ball.name_for_web().to_string(), ball.label().to_string()))
                        .collect(),
                    ball_name(settings.monitors.mlm2pro.ball_type),
                    "",
                ),
            ];
            if settings.monitors.mlm2pro.connection_mode
                == crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi
            {
                fields.push(choice_field(
                    "mlm2pro_tracking",
                    "Tracking Mode",
                    "/Monitors/Mlm2Pro/AlgoMode",
                    vec![
                        ("Indoor".to_string(), "Indoor".to_string()),
                        ("Outdoor".to_string(), "Outdoor".to_string()),
                    ],
                    if crate::launch_monitor::mlm2pro::settings::tracking_mode(
                        settings.monitors.mlm2pro.native_wifi.algo_mode,
                    ) == 1
                    {
                        "Outdoor"
                    } else {
                        "Indoor"
                    }
                    .to_string(),
                    "From the next connection",
                ));
            }
            fields
        }
        LaunchMonitorKind::Mlm2xPro => {
            let mut fields = vec![rapsodo_model_field(settings)];
            fields.extend([
            choice_field(
                "mlm2xpro_ball",
                "Ball",
                "/Monitors/Mlm2xPro/BallType",
                crate::launch_monitor::mlm2xpro::settings::BallType::MENU_ORDER
                    .into_iter()
                    .map(|ball| (ball.name_for_web().to_string(), ball.label().to_string()))
                    .collect(),
                ball_name(settings.monitors.mlm2xpro.ball_type),
                "",
            ),
            bool_field(
                "mlm2xpro_send_club",
                "Send Selected Club to Launch Monitor",
                "/Monitors/Mlm2xPro/SendClubSelection",
                settings.monitors.mlm2xpro.send_club_selection,
                "",
            ),
            number_field(
                "mlm2xpro_barometer",
                "Air Pressure",
                "/Monitors/Mlm2xPro/Barometer",
                settings.monitors.mlm2xpro.barometer,
                " hPa",
            ),
            number_field(
                "mlm2xpro_temperature",
                "Temperature",
                "/Monitors/Mlm2xPro/Temperature",
                settings.monitors.mlm2xpro.temperature,
                " °C",
            ),
            ]);
            fields
        }
        LaunchMonitorKind::Sgo => vec![
            choice_field(
                "sgo_model",
                "Model",
                "/Monitors/SquareGolf/Model",
                crate::launch_monitor::sgo::settings::ModelSelection::ALL
                    .into_iter()
                    .map(|model| (model.name_for_web().to_string(), model.label().to_string()))
                    .collect(),
                model_name(settings.monitors.sgo.model),
                "A new model setting applies the next time you connect",
            ),
            choice_field(
                "sgo_spin",
                "Spin",
                "/Monitors/SquareGolf/SpinSource",
                crate::launch_monitor::sgo::settings::SpinSource::ALL
                    .into_iter()
                    .map(|spin| (spin.name_for_web().to_string(), spin.label().to_string()))
                    .collect(),
                spin_name(settings.monitors.sgo.spin_source),
                "",
            ),
            bool_field(
                "sgo_send_club",
                "Send Selected Club to Launch Monitor",
                "/Monitors/SquareGolf/SendClubSelection",
                settings.monitors.sgo.send_club_selection,
                "",
            ),
            bool_field(
                "sgo_discard_without_spin",
                "Ignore Full Shots Without Spin",
                "/Monitors/SquareGolf/DiscardShotsWithoutSpin",
                settings.monitors.sgo.discard_shots_without_spin,
                "",
            ),
        ],
        #[cfg(test)]
        LaunchMonitorKind::Mock => Vec::new(),
    };
    MonitorSettingsDto {
        kind,
        model,
        fields,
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

fn ball_name(ball: impl WebName) -> String {
    ball.name_for_web().to_string()
}

fn model_name(model: crate::launch_monitor::sgo::settings::ModelSelection) -> String {
    model.name_for_web().to_string()
}

fn rapsodo_model_name(model: crate::settings::RapsodoModel) -> String {
    model.name_for_web().to_string()
}

/// The Rapsodo Model row both Rapsodo drivers share: the choice from the
/// app's own list, as the desktop's Settings page shows it.
fn rapsodo_model_field(settings: &crate::settings::AppSettings) -> FieldDto {
    choice_field(
        "rapsodo_model",
        "Model",
        "/Monitors/RapsodoModel",
        crate::settings::RapsodoModel::ALL
            .into_iter()
            .map(|model| (model.name_for_web().to_string(), model.label().to_string()))
            .collect(),
        rapsodo_model_name(settings.monitors.rapsodo_model),
        "Auto finds the model by the name the unit advertises, and by the unit's \
         own characteristics when the name tells nothing.",
    )
}

fn spin_name(spin: crate::launch_monitor::sgo::settings::SpinSource) -> String {
    spin.name_for_web().to_string()
}

fn choice_field(
    key: &'static str,
    label: &'static str,
    _path: &'static str,
    options: Vec<(String, String)>,
    value: String,
    note: &'static str,
) -> FieldDto {
    FieldDto {
        key,
        label,
        kind: FieldKind::Choice,
        value: FieldValue::Text(value),
        options: options
            .into_iter()
            .map(|(value, label)| OptionDto { value, label })
            .collect(),
        unit: "",
        note,
    }
}

fn bool_field(
    key: &'static str,
    label: &'static str,
    _path: &'static str,
    value: bool,
    note: &'static str,
) -> FieldDto {
    FieldDto {
        key,
        label,
        kind: FieldKind::Bool,
        value: FieldValue::Bool(value),
        options: Vec::new(),
        unit: "",
        note,
    }
}

fn number_field(
    key: &'static str,
    label: &'static str,
    _path: &'static str,
    value: f64,
    unit: &'static str,
) -> FieldDto {
    FieldDto {
        key,
        label,
        kind: FieldKind::Number,
        value: FieldValue::Number(value),
        options: Vec::new(),
        unit,
        note: "",
    }
}

fn theme_dto(settings: &AppSettings) -> ThemeDto {
    let app = &settings.application_settings;
    let palette = theme::Palette::new(app.theme, app.dark_theme, app.high_contrast);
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
        ok: hex(theme::OK),
        warn: hex(theme::WARN),
        danger: hex(theme::DANGER),
    }
}

fn hex(color: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b())
}

fn safe_text(value: &str, max: usize) -> String {
    limited(value, max, |b| {
        b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_' | b'.' | b':' | b',' | b'(' | b')' | b'/' | b'%')
    })
}

fn limited(value: &str, max: usize, allowed: impl Fn(u8) -> bool) -> String {
    value
        .chars()
        .take(max)
        .filter(|c| c.is_ascii() && allowed(*c as u8))
        .collect()
}