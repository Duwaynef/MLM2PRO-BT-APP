//! The typed settings table of the tablet page.
//!
//! Every setting the page shows or writes is one row here: an id, the JSON
//! pointer it lives at, its type with the allowed values or the range, the
//! condition under which it appears, and whether the phone asks before
//! writing it. The read model and the validated writes are generated from
//! these rows, so the page and the write list cannot drift apart.
//!
//! Every option that can work remotely is a row. A leaf is excluded only
//! for one of the five reasons the walk test enforces, at leaf level (a
//! prefix may cover several leaves only when they are all window places),
//! and with the reason:
//!
//! 1. a file or program path, or it decides which program runs — shown as
//!    a locked row, "Set on the computer";
//! 2. it would cut the phone off or weaken its own access — everything
//!    under `/Web`;
//! 3. data the app or the driver writes itself — caches, known ids, the
//!    detected model, positions stored from dragging;
//! 4. the read side of secrets — passwords, tokens and account codes are
//!    write-only over HTTPS; writing is offered where the desktop has a
//!    box for it;
//! 5. picking needs the PC itself — dragging a window, a live camera
//!    picture, a file dialog.

use std::sync::OnceLock;

use serde::Serialize;

use crate::launch_monitor::LaunchMonitorKind;
use crate::settings::{read_path, AppSettings, RapsodoModel, Simulator};
use crate::web::actions::ActionValue;
use crate::web::dto::{FieldDto, FieldKind, FieldValue, ListEntryDto, OptionDto, WebName};
use serde_json::{json, Value};

/// The reason a [`Spec::pureplay_lock`] row shows while a Pureplay simulator
/// is active — the same words the desktop field carries, so the page and the
/// desktop never disagree about why the row is locked.
pub const PUREPLAY_LOCK_NOTE: &str =
    "Locked at 1.0 for Pureplay. Use calibration to adjust distance.";

/// A value as the settings document stores it; read-back compares by this.
#[derive(Debug, Clone, PartialEq)]
pub enum Stored {
    Num(f64),
    Text(&'static str),
    Bool(bool),
}

/// One allowed value of a choice row.
#[derive(Debug, Clone)]
pub struct Choice {
    /// What the page sends and sees.
    pub id: &'static str,
    pub label: &'static str,
    /// A settings pointer whose current string value is the label, for the
    /// choices a user can name (the custom theme slots). The table is built
    /// once, so a dynamic label is read from the document per render; a leaf
    /// that is not there or not a string falls back to `label`.
    pub label_path: Option<&'static str>,
    pub stored: Stored,
}

/// The type of a row, with its allowed values or its range.
#[derive(Debug, Clone)]
pub enum Kind {
    Bool,
    Choice(Vec<Choice>),
    Text {
        max: usize,
    },
    Number {
        min: f64,
        max: f64,
        unit: &'static str,
    },
    /// An ordered list of picked values, edited on the page as ticks,
    /// up/down and (for `big`) a Big/Normal switch: the Last Shot window's
    /// values and the two Home cards' lists.
    ValueList {
        options: Vec<Choice>,
        big: bool,
    },
}

/// Settings numbers are stored as f32 by the driver code, and an f32 read
/// back as f64 carries noise (`0.7` becomes `0.699999988079071`). The page
/// shows and sends the value the desktop shows, and a write lands the same
/// clean number, so every number here is rounded to six decimals: no setting
/// in the document means more than that, and the noise is gone.
pub fn round_value(number: f64) -> f64 {
    let rounded = (number * 1_000_000.0).round() / 1_000_000.0;
    if rounded.fract() == 0.0 {
        rounded as i64 as f64
    } else {
        rounded
    }
}

/// One row of the table.
pub struct Spec {
    pub id: &'static str,
    /// JSON pointer into the settings document.
    pub path: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    pub section: &'static str,
    /// Some(kind) shows the row only while that monitor is active.
    pub monitor: Option<LaunchMonitorKind>,
    /// The extra condition under which the row appears and accepts writes.
    pub when: Option<fn(&AppSettings) -> bool>,
    /// The phone asks before writing this one.
    pub confirm: bool,
    /// HTTPS-only: over plain HTTP the row shows without a value and the
    /// write is refused with a clear reason (ITEM I).
    pub secure: bool,
    /// The value never goes back out; the page shows "set / not set".
    pub write_only: bool,
    /// Reason 1: the row shows without a value, "Set on the computer", and
    /// writes are refused.
    pub locked: bool,
    /// Locked while a Pureplay simulator is active (`UiState::
    /// pureplay_simulator_active`): the row shows without a value and with
    /// the lock's reason, and writes are refused — the same lock the desktop
    /// field carries. The saved value is never changed by it.
    pub pureplay_lock: bool,
    /// The key a fresh file does not have until the user picks one
    /// (`/ApplicationSettings/UpdateChannel`): the walk test lets the row's
    /// pointer be missing there, and the read model shows the value in force
    /// instead. The pick saves through the inserted leaf, and the desktop's
    /// Undo bar un-picks it with a Null write; the row itself still carries
    /// no restore default — a "put the default back" control on the page
    /// would be a new visible control, not a write-list change.
    pub unset_ok: bool,
    pub note: &'static str,
}

/// The section ids, in the order the page shows them — the desktop's order.
pub const SECTIONS: [(&str, &str); 8] = [
    ("application", "Application"),
    ("connection", "Simulator Connection"),
    ("launch-monitor", "Launch Monitor"),
    ("monitor", ""),
    ("putting", "Webcam Putting"),
    ("video", "Video"),
    ("home", "Home"),
    ("debug", "Debug"),
];

fn native_wifi(settings: &AppSettings) -> bool {
    settings.monitors.mlm2pro.connection_mode
        == crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi
}

/// The rows an MLM unit in Wi-Fi or USB mode offers: both modes run the
/// same FW 4.x data plane, and the desktop offers them in both (the user's
/// rule: Tracking is offered for USB too).
fn native_wifi_or_usb(settings: &AppSettings) -> bool {
    matches!(
        settings.monitors.mlm2pro.connection_mode,
        crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi
            | crate::launch_monitor::mlm2pro::ConnectionMode::Usb
    )
}

/// The active monitor is an MLM unit on Wi-Fi or USB: the FW 6 alignment
/// window's cameras need the LAN data plane. The MLM2XPRO over Bluetooth
/// (its default) carries no cameras, so its rows stay hidden there; the
/// Square Golf monitor has no rows under this condition.
/// The active monitor reports a ball state: the pill's rows show for it.
fn ball_status_monitor(settings: &AppSettings) -> bool {
    crate::launch_monitor::reports_ball_status(settings)
}

fn mlm_lan_mode(settings: &AppSettings) -> bool {
    match settings.monitors.active_monitor {
        LaunchMonitorKind::Mlm2Pro => native_wifi_or_usb(settings),
        LaunchMonitorKind::Mlm2xPro => matches!(
            settings.monitors.mlm2xpro.connection_mode,
            crate::launch_monitor::mlm2xpro::mode::ConnectionMode::Wifi
                | crate::launch_monitor::mlm2xpro::mode::ConnectionMode::Usb
        ),
        LaunchMonitorKind::Sgo => false,
        // The test-only stand-in carries no cameras either.
        #[cfg(test)]
        LaunchMonitorKind::Mock => false,
    }
}

/// The desktop's "Shot Videos" section: the MLM2PRO always has it (folded in
/// Bluetooth), the MLM2XPRO only in the video-capable Wi-Fi and USB modes
/// (Bluetooth carries no video), Square Golf never.
fn shot_videos_section(settings: &AppSettings) -> bool {
    match settings.monitors.active_monitor {
        LaunchMonitorKind::Mlm2Pro => true,
        LaunchMonitorKind::Mlm2xPro => mlm_lan_mode(settings),
        LaunchMonitorKind::Sgo => false,
        #[cfg(test)]
        LaunchMonitorKind::Mock => false,
    }
}

/// The USB bridge choice is offered where the desktop shows it: only on a PC
/// that needs the bridge (macOS), for either MLM unit (one shared setting).
fn usb_bridge_offered_on(macos: bool, active: LaunchMonitorKind) -> bool {
    macos
        && matches!(
            active,
            LaunchMonitorKind::Mlm2Pro | LaunchMonitorKind::Mlm2xPro
        )
}

fn usb_bridge_offered(settings: &AppSettings) -> bool {
    usb_bridge_offered_on(
        crate::launch_monitor::mlm::fw6::usb_bridge_prompt::bridge_needed(),
        settings.monitors.active_monitor,
    )
}

fn wifi_local_network(settings: &AppSettings) -> bool {
    native_wifi(settings)
        && settings.monitors.mlm2pro.native_wifi.wifi_mode
            == crate::launch_monitor::mlm2pro::WifiMode::LocalNetwork
}

fn use_native_putting(settings: &AppSettings) -> bool {
    settings.putting.use_native_putting
}

fn custom_address(settings: &AppSettings) -> bool {
    settings.open_connect.simulator == Simulator::Custom
}

/// Dark Mode only applies to the built-in themes: a custom theme is one
/// colour set whose dark or light form follows its background's luminance, so
/// the row is not offered while one of them is active.
fn builtin_theme(settings: &AppSettings) -> bool {
    settings.application_settings.theme.is_builtin()
}

/// The MLM model row only makes sense with an MLM unit active: with
/// Square active the page would otherwise show two rows named "Model".
fn rapsodo_active(settings: &AppSettings) -> bool {
    matches!(
        settings.monitors.active_monitor,
        LaunchMonitorKind::Mlm2Pro | LaunchMonitorKind::Mlm2xPro
    )
}

fn build() -> Vec<Spec> {
    use LaunchMonitorKind as K;
    #[allow(clippy::too_many_arguments)]
    fn spec(
        id: &'static str,
        path: &'static str,
        label: &'static str,
        kind: Kind,
        section: &'static str,
        monitor: Option<LaunchMonitorKind>,
        when: Option<fn(&AppSettings) -> bool>,
        confirm: bool,
        note: &'static str,
    ) -> Spec {
        Spec {
            id,
            path,
            label,
            kind,
            section,
            monitor,
            when,
            confirm,
            secure: false,
            write_only: false,
            locked: false,
            pureplay_lock: false,
            unset_ok: false,
            note,
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn secure_spec(
        id: &'static str,
        path: &'static str,
        label: &'static str,
        kind: Kind,
        section: &'static str,
        monitor: Option<LaunchMonitorKind>,
        when: Option<fn(&AppSettings) -> bool>,
        confirm: bool,
        write_only: bool,
        note: &'static str,
    ) -> Spec {
        Spec {
            secure: true,
            write_only,
            ..spec(id, path, label, kind, section, monitor, when, confirm, note)
        }
    }
    /// A reason-1 row: shown, no value, "Set on the computer", writes refused.
    fn locked_spec(
        id: &'static str,
        path: &'static str,
        label: &'static str,
        section: &'static str,
        note: &'static str,
    ) -> Spec {
        Spec {
            locked: true,
            ..spec(
                id,
                path,
                label,
                Kind::Text { max: 0 },
                section,
                None,
                None,
                false,
                note,
            )
        }
    }
    /// A row over a key the file does not have until the user picks one.
    fn unset_ok_spec(mut spec: Spec) -> Spec {
        spec.unset_ok = true;
        spec
    }
    let choices = |pairs: &[(&'static str, &'static str)]| -> Vec<Choice> {
        pairs
            .iter()
            .map(|(id, label)| Choice {
                id,
                label,
                label_path: None,
                stored: Stored::Text(id),
            })
            .collect()
    };
    let simulator: Vec<Choice> = Simulator::ALL
        .into_iter()
        .map(|simulator| Choice {
            id: simulator.name(),
            label: simulator.label(),
            label_path: None,
            stored: Stored::Text(simulator.name()),
        })
        .collect();
    let rapsodo: Vec<Choice> = RapsodoModel::ALL
        .into_iter()
        .map(|model| Choice {
            id: model.name_for_web(),
            label: model.label(),
            label_path: None,
            stored: Stored::Text(model.name_for_web()),
        })
        .collect();
    let ball: Vec<Choice> = crate::launch_monitor::mlm2pro::settings::BallType::ALL
        .into_iter()
        .map(|ball| Choice {
            id: ball.name_for_web(),
            label: ball.label(),
            label_path: None,
            stored: Stored::Text(ball.name_for_web()),
        })
        .collect();
    let xpro_ball: Vec<Choice> = crate::launch_monitor::mlm2xpro::settings::BallType::MENU_ORDER
        .into_iter()
        .map(|ball| Choice {
            id: ball.name_for_web(),
            label: ball.label(),
            label_path: None,
            stored: Stored::Text(ball.name_for_web()),
        })
        .collect();
    let tracking: Vec<Choice> = vec![
        Choice {
            id: "Indoor",
            label: "Indoor",
            label_path: None,
            stored: Stored::Num(0.0),
        },
        Choice {
            id: "Outdoor",
            label: "Outdoor",
            label_path: None,
            stored: Stored::Num(1.0),
        },
    ];
    let connection_mode: Vec<Choice> = crate::launch_monitor::mlm2pro::ConnectionMode::ALL
        .into_iter()
        .map(|mode| Choice {
            id: format!("{mode:?}").leak(),
            label: mode.label(),
            label_path: None,
            stored: Stored::Text(match mode {
                crate::launch_monitor::mlm2pro::ConnectionMode::ThirdPartyBle => "ThirdPartyBle",
                crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi => "NativeWifi",
                crate::launch_monitor::mlm2pro::ConnectionMode::Usb => "Usb",
            }),
        })
        .collect();
    let xpro_mode: Vec<Choice> = vec![
        Choice {
            id: "Bluetooth",
            label: "Bluetooth Only",
            label_path: None,
            stored: Stored::Text("Bluetooth"),
        },
        Choice {
            id: "Wifi",
            label: "Wi-Fi (experimental)",
            label_path: None,
            stored: Stored::Text("Wifi"),
        },
        Choice {
            id: "Usb",
            label: "USB Cable (experimental)",
            label_path: None,
            stored: Stored::Text("Usb"),
        },
    ];
    let wifi_mode: Vec<Choice> = vec![
        Choice {
            id: "LocalNetwork",
            label: "Home Wi-Fi (Local Network)",
            label_path: None,
            stored: Stored::Text("LocalNetwork"),
        },
        Choice {
            id: "DirectAp",
            label: "Direct Connect (MLM2PRO Hotspot)",
            label_path: None,
            stored: Stored::Text("DirectAp"),
        },
    ];
    let usb_bridge: Vec<Choice> = vec![
        Choice {
            id: "TetherKit",
            label: "Use TetherKit (third-party app)",
            label_path: None,
            stored: Stored::Text("TetherKit"),
        },
        Choice {
            id: "BuiltIn",
            label: "Use the built-in helper (experimental)",
            label_path: None,
            stored: Stored::Text("BuiltIn"),
        },
    ];
    let monitors: Vec<Choice> = vec![
        Choice {
            id: "Mlm2Pro",
            label: "Rapsodo MLM2PRO",
            label_path: None,
            stored: Stored::Text("Mlm2Pro"),
        },
        Choice {
            id: "SquareGolf",
            label: "Square Golf (Home / Omni)",
            label_path: None,
            stored: Stored::Text("SquareGolf"),
        },
        Choice {
            id: "Mlm2xPro",
            label: "Rapsodo MLM2XPRO",
            label_path: None,
            stored: Stored::Text("Mlm2xPro"),
        },
    ];
    let sgo_model: Vec<Choice> = crate::launch_monitor::sgo::settings::ModelSelection::ALL
        .into_iter()
        .map(|model| Choice {
            id: model.name_for_web(),
            label: model.label(),
            label_path: None,
            stored: Stored::Text(model.name_for_web()),
        })
        .collect();
    let sgo_spin: Vec<Choice> = crate::launch_monitor::sgo::settings::SpinSource::ALL
        .into_iter()
        .map(|spin| Choice {
            id: spin.name_for_web(),
            label: spin.label(),
            label_path: None,
            stored: Stored::Text(spin.name_for_web()),
        })
        .collect();
    let sgo_hand: Vec<Choice> = crate::launch_monitor::sgo::settings::HandSelection::ALL
        .into_iter()
        .map(|hand| Choice {
            id: hand.name_for_web(),
            label: hand.label(),
            label_path: None,
            stored: Stored::Text(hand.name_for_web()),
        })
        .collect();
    let theme: Vec<Choice> = crate::settings::AppTheme::ALL
        .into_iter()
        .map(|t| Choice {
            id: t.name(),
            label: t.name(),
            label_path: None,
            stored: Stored::Text(t.name()),
        })
        // The three custom slots, selectable by their name like any built-in;
        // their colours are edited on the PC only, so there is no row for them
        // (the exclusion list carries them).
        .chain(
            [
                ("Custom1", "/ApplicationSettings/CustomThemes/0/Name"),
                ("Custom2", "/ApplicationSettings/CustomThemes/1/Name"),
                ("Custom3", "/ApplicationSettings/CustomThemes/2/Name"),
            ]
            .map(|(id, label_path)| Choice {
                id,
                label: id,
                label_path: Some(label_path),
                stored: Stored::Text(id),
            }),
        )
        .collect();
    let contrast: Vec<Choice> = crate::ui::theme::ContrastLevel::ALL
        .into_iter()
        .map(|l| Choice {
            id: l.name(),
            label: l.name(),
            label_path: None,
            stored: Stored::Text(l.name()),
        })
        .collect();
    let replay_angle: Vec<Choice> = crate::ui::replay_player::ReplayAngle::ALL
        .into_iter()
        .map(|view| Choice {
            id: format!("{view:?}").leak(),
            label: view.setting_label(),
            label_path: None,
            stored: Stored::Text(match view {
                crate::ui::replay_player::ReplayAngle::SideBySide => "SideBySide",
                crate::ui::replay_player::ReplayAngle::Angle1 => "Angle1",
                crate::ui::replay_player::ReplayAngle::Angle2 => "Angle2",
            }),
        })
        .collect();
    let replay_layout: Vec<Choice> = crate::settings::ReplayLayout::ALL
        .into_iter()
        .map(|layout| Choice {
            id: layout.label(),
            label: layout.label(),
            label_path: None,
            stored: Stored::Text(match layout {
                crate::settings::ReplayLayout::Automatic => "Automatic",
                crate::settings::ReplayLayout::SideBySide => "SideBySide",
                crate::settings::ReplayLayout::Stacked => "Stacked",
            }),
        })
        .collect();
    let ball_pill_when: Vec<Choice> = crate::settings::BallPillWhen::ALL
        .into_iter()
        .map(|when| Choice {
            id: when.label(),
            label: when.label(),
            label_path: None,
            stored: Stored::Text(match when {
                crate::settings::BallPillWhen::Connected => "Connected",
                crate::settings::BallPillWhen::Waiting => "Waiting",
            }),
        })
        .collect();
    let arrangement: Vec<Choice> = choices(&[
        ("Auto", "Automatic"),
        ("Columns", "Columns"),
        ("Rows", "Rows"),
        ("LargeLeft", "Large left"),
        ("LargeRight", "Large right"),
        ("LargeTop", "Large top"),
        ("LargeBottom", "Large bottom"),
        ("TwoByTwo", "2 by 2 grid"),
    ]);
    let places: Vec<Choice> = choices(&[
        ("Values", "Values"),
        ("Drawings", "Drawings"),
        ("Video", "Video"),
        ("Optimizer", "Optimizer"),
    ]);
    let home_density: Vec<Choice> = vec![
        Choice {
            id: "Compact",
            label: "Compact",
            label_path: None,
            stored: Stored::Text("Compact"),
        },
        Choice {
            id: "Comfortable",
            label: "Comfortable",
            label_path: None,
            stored: Stored::Text("Comfortable"),
        },
        Choice {
            id: "Spacious",
            label: "Spacious",
            label_path: None,
            stored: Stored::Text("Spacious"),
        },
    ];
    let cards_state: Vec<Choice> = vec![
        Choice {
            id: "Expanded",
            label: "Expanded",
            label_path: None,
            stored: Stored::Text("Expanded"),
        },
        Choice {
            id: "Collapsed",
            label: "Collapsed",
            label_path: None,
            stored: Stored::Text("Collapsed"),
        },
        Choice {
            id: "TopBar",
            label: "In the top bar",
            label_path: None,
            stored: Stored::Text("TopBar"),
        },
    ];
    let mut loops: Vec<Choice> = (1..=10u8)
        .map(|n| Choice {
            id: format!("{n}").leak(),
            label: Box::leak(format!("{n} plays").into_boxed_str()),
            label_path: None,
            stored: Stored::Num(n as f64),
        })
        .collect();
    loops.push(Choice {
        id: "Endless",
        label: "Endless",
        label_path: None,
        stored: Stored::Num(0.0),
    });
    let putting_quality: Vec<Choice> = crate::putting_tracker::PuttingReplayQuality::ALL
        .into_iter()
        .map(|quality| Choice {
            id: quality.label(),
            label: quality.label(),
            label_path: None,
            stored: Stored::Text(match quality {
                crate::putting_tracker::PuttingReplayQuality::Low => "Low",
                crate::putting_tracker::PuttingReplayQuality::Medium => "Medium",
                crate::putting_tracker::PuttingReplayQuality::High => "High",
                crate::putting_tracker::PuttingReplayQuality::VeryHigh => "VeryHigh",
                crate::putting_tracker::PuttingReplayQuality::Max => "Max",
            }),
        })
        .collect();
    let putt_direction: Vec<Choice> = vec![
        Choice {
            id: "true",
            label: "Right to Left",
            label_path: None,
            stored: Stored::Bool(true),
        },
        Choice {
            id: "false",
            label: "Left to Right",
            label_path: None,
            stored: Stored::Bool(false),
        },
    ];
    let window_scale: Vec<Choice> = vec![
        Choice {
            id: "0.5",
            label: "Extra Small (0.5x)",
            label_path: None,
            stored: Stored::Num(0.5),
        },
        Choice {
            id: "0.75",
            label: "Small (0.75x)",
            label_path: None,
            stored: Stored::Num(0.75),
        },
        Choice {
            id: "1.0",
            label: "Default (1x)",
            label_path: None,
            stored: Stored::Num(1.0),
        },
        Choice {
            id: "1.5",
            label: "Large (1.5x)",
            label_path: None,
            stored: Stored::Num(1.5),
        },
        Choice {
            id: "2.0",
            label: "Extra Large (2x)",
            label_path: None,
            stored: Stored::Num(2.0),
        },
    ];
    let corner: Vec<Choice> = choices(&[
        ("TopLeft", "Top Left"),
        ("TopRight", "Top Right"),
        ("BottomLeft", "Bottom Left"),
        ("BottomRight", "Bottom Right"),
        ("Center", "Center"),
    ]);
    let log_level: Vec<Choice> = choices(&[
        ("Error", "Error"),
        ("Warning", "Warning"),
        ("Info", "Info"),
        ("Debug", "Debug"),
        ("Trace", "Trace"),
    ]);
    let metrics: Vec<Choice> = crate::ui::shot_metrics::TILE_ORDER
        .iter()
        .map(|id| Choice {
            id: serde_json::to_value(*id)
                .unwrap_or_default()
                .as_str()
                .unwrap_or("?")
                .to_string()
                .leak(),
            label: crate::ui::shot_metrics::label_of(*id),
            label_path: None,
            stored: Stored::Text(""),
        })
        .collect();
    // The replay windows' stats band: the two rows that are not measurements
    // first, then every measured value in the tiles' order. The ids are the
    // plain strings the settings store.
    let replay_stats_values: Vec<Choice> = {
        let mut values = vec![
            Choice {
                id: "Result",
                label: "Result",
                label_path: None,
                stored: Stored::Text(""),
            },
            Choice {
                id: "Club",
                label: "Club",
                label_path: None,
                stored: Stored::Text(""),
            },
        ];
        values.extend(metrics.iter().cloned());
        values
    };
    let replay_stats_size: Vec<Choice> = crate::settings::ReplayStatsSize::ALL
        .into_iter()
        .map(|size| Choice {
            id: size.label(),
            label: size.label(),
            label_path: None,
            stored: Stored::Text(size.label()),
        })
        .collect();
    let ball_presets: Vec<Choice> = crate::putting_tracker::preset_names()
        .iter()
        .map(|name| Choice {
            id: name,
            label: name,
            label_path: None,
            stored: Stored::Text(name),
        })
        .collect();
    let update_channel: Vec<Choice> = crate::settings::UpdateChannel::ALL
        .into_iter()
        .map(|channel| Choice {
            id: channel.name(),
            label: channel.name(),
            label_path: None,
            stored: Stored::Text(channel.name()),
        })
        .collect();

    vec![
        // ── Application (the desktop's order: Application, Simulator,
        //    Launch Monitor, the monitor's own, Putting, Video, Home,
        //    Debug) ──────────────────────────────────────────────────────
        spec(
            "appTheme",
            "/ApplicationSettings/Theme",
            "Theme",
            Kind::Choice(theme),
            "application",
            None,
            None,
            false,
            "Applies at once; the custom themes keep their own colours.",
        ),
        spec(
            "darkTheme",
            "/ApplicationSettings/DarkTheme",
            "Dark mode",
            Kind::Bool,
            "application",
            None,
            Some(builtin_theme),
            false,
            "Applies at once.",
        ),
        spec(
            "contrastLevel",
            "/ApplicationSettings/ContrastLevel",
            "Contrast",
            Kind::Choice(contrast),
            "application",
            None,
            None,
            false,
            "High is the black-and-white look; the others soften or lift the theme.",
        ),
        spec(
            "uiScale",
            "/ApplicationSettings/UiScalePercent",
            "Zoom",
            Kind::Number {
                min: 70.0,
                max: 200.0,
                unit: "%",
            },
            "application",
            None,
            None,
            false,
            "Applies at once.",
        ),
        unset_ok_spec(spec(
            "updateChannel",
            "/ApplicationSettings/UpdateChannel",
            "Update channel",
            Kind::Choice(update_channel),
            "application",
            None,
            None,
            false,
            "Preview offers preview builds, Stable only full releases.",
        )),
        spec(
            "autoCheckUpdates",
            "/ApplicationSettings/AutoCheckUpdates",
            "Check for updates automatically",
            Kind::Bool,
            "application",
            None,
            None,
            false,
            "Checked each time the app starts; the manual check still works.",
        ),
        // ── Simulator Connection ────────────────────────────────────────
        spec(
            "simulator",
            "/OpenConnect/Simulator",
            "Simulator",
            Kind::Choice(simulator),
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "autoConnect",
            "/OpenConnect/AutoConnect",
            "Connect Automatically",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "tournamentMode",
            "/OpenConnect/TournamentMode",
            "Tournament Mode",
            Kind::Bool,
            "connection",
            None,
            None,
            true,
            "",
        ),
        secure_spec(
            "customSimulatorAddress",
            "/OpenConnect/GsProIp",
            "Custom address",
            Kind::Text { max: 64 },
            "connection",
            None,
            Some(custom_address),
            true,
            false,
            "",
        ),
        secure_spec(
            "customSimulatorPort",
            "/OpenConnect/GsProPort",
            "Custom port",
            Kind::Number {
                min: 1024.0,
                max: 65535.0,
                unit: "",
            },
            "connection",
            None,
            Some(custom_address),
            true,
            false,
            "",
        ),
        secure_spec(
            "enableApiRelay",
            "/OpenConnect/EnableApiRelay",
            "Connector relay",
            Kind::Bool,
            "connection",
            None,
            None,
            true,
            false,
            "Forward simulator data to another connector app on the relay port.",
        ),
        secure_spec(
            "relayPort",
            "/OpenConnect/ApiRelayPort",
            "Relay port",
            Kind::Number {
                min: 1024.0,
                max: 65535.0,
                unit: "",
            },
            "connection",
            None,
            None,
            true,
            false,
            "The address a tablet dials for relayed data; changing it moves the relay.",
        ),
        spec(
            "autoStartSimulator",
            "/OpenConnect/AutoStartGsPro",
            "Launch automatically",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "skipLauncher",
            "/OpenConnect/SkipGsProLauncher",
            "Skip its launcher",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "splitPackets",
            "/OpenConnect/SplitPackets",
            "Split packets",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "On: ball data goes right away; Off: the shot waits up to 3.5 s for club data.",
        ),
        spec(
            "splitInfiniteTees",
            "/OpenConnect/SplitPacketsBySimulator/InfiniteTees",
            "Infinite Tees",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "splitMuniGolf",
            "/OpenConnect/SplitPacketsBySimulator/MuniGolf",
            "Muni Golf",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "splitMaxBogey",
            "/OpenConnect/SplitPacketsBySimulator/MaxBogey",
            "MaxBogey",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        spec(
            "splitPureplayOpenConnect",
            "/OpenConnect/SplitPacketsBySimulator/PureplayOpenConnect",
            "Pureplay (OpenConnect)",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "The app's Pureplay wire can send club data as its own frame.",
        ),
        spec(
            "waitForClubData",
            "/OpenConnect/WaitForClubData",
            "Wait for club path",
            Kind::Bool,
            "connection",
            None,
            None,
            false,
            "",
        ),
        locked_spec(
            "gsProExe",
            "/OpenConnect/GsProExe",
            "Program path",
            "connection",
            "Set on the computer.",
        ),
        // ── Launch Monitor ──────────────────────────────────────────────
        spec(
            "activeMonitor",
            "/Monitors/ActiveMonitor",
            "Monitor",
            Kind::Choice(monitors),
            "launch-monitor",
            None,
            None,
            true,
            "",
        ),
        spec(
            "rapsodoModel",
            "/Monitors/RapsodoModel",
            "Model",
            Kind::Choice(rapsodo),
            "launch-monitor",
            None,
            Some(rapsodo_active),
            false,
            "",
        ),
        spec(
            "autoStartLaunchMonitor",
            "/LaunchMonitor/AutoStartLaunchMonitor",
            "Connect automatically",
            Kind::Bool,
            "launch-monitor",
            None,
            None,
            false,
            "",
        ),
        spec(
            "reconnectWait",
            "/LaunchMonitor/ReconnectInterval",
            "Retry after",
            Kind::Number {
                min: 1.0,
                max: 3600.0,
                unit: " s",
            },
            "launch-monitor",
            None,
            None,
            false,
            "",
        ),
        locked_spec(
            "exportPath",
            "/LaunchMonitor/CustomExportPath",
            "Export folder",
            "launch-monitor",
            "Set on the computer.",
        ),
        // ── The active monitor's own rows ───────────────────────────────
        spec(
            "mlm2proConnectionMode",
            "/Monitors/Mlm2Pro/ConnectionMode",
            "Connect using",
            Kind::Choice(connection_mode),
            "monitor",
            Some(K::Mlm2Pro),
            None,
            true,
            "",
        ),
        spec(
            "mlm2proBall",
            "/Monitors/Mlm2Pro/BallType",
            "Ball",
            Kind::Choice(ball),
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            "",
        ),
        spec(
            "mlm2proTracking",
            "/Monitors/Mlm2Pro/AlgoMode",
            "Tracking",
            Kind::Choice(tracking.clone()),
            "monitor",
            Some(K::Mlm2Pro),
            Some(native_wifi_or_usb),
            false,
            "From the next connection",
        ),
        Spec {
            monitor: Some(K::Mlm2Pro),
            ..locked_spec(
                "mlm2proBluetoothName",
                "/Monitors/Mlm2Pro/BluetoothDeviceName",
                "Bluetooth name",
                "monitor",
                "Remembers the last device connected.",
            )
        },
        secure_spec(
            "mlm2proWifiMode",
            "/Monitors/Mlm2Pro/WifiMode",
            "Wi-Fi mode",
            Kind::Choice(wifi_mode),
            "monitor",
            Some(K::Mlm2Pro),
            Some(native_wifi),
            true,
            false,
            "Switching reconnects the unit for a moment.",
        ),
        secure_spec(
            "mlm2proWifiSsid",
            "/Monitors/Mlm2Pro/WifiSsid",
            "Network name",
            Kind::Text { max: 64 },
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            false,
            "",
        ),
        secure_spec(
            "mlm2proWifiPassword",
            "/Monitors/Mlm2Pro/WifiPassword",
            "Password",
            Kind::Text { max: 128 },
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            true,
            "",
        ),
        secure_spec(
            "mlm2proAutoProvision",
            "/Monitors/Mlm2Pro/AutoProvisionWifi",
            "Send Wi-Fi on connect",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2Pro),
            Some(wifi_local_network),
            false,
            false,
            "",
        ),
        spec(
            "mlm2proUsbBridge",
            "/Monitors/Mlm2Pro/UsbBridge",
            "USB bridge",
            Kind::Choice(usb_bridge),
            "monitor",
            None,
            Some(usb_bridge_offered),
            false,
            "Only needed on a Mac with the USB cable.",
        ),
        spec(
            "mlm2proSendClub",
            "/Monitors/Mlm2Pro/SendClubSelection",
            "Send club",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            "Used by FW 6 units only.",
        ),
        spec(
            "mlm2proBarometer",
            "/Monitors/Mlm2Pro/Barometer",
            "Air Pressure",
            Kind::Number {
                min: 800.0,
                max: 1200.0,
                unit: " hPa",
            },
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            "Used by FW 6 units only.",
        ),
        spec(
            "mlm2proTemperature",
            "/Monitors/Mlm2Pro/Temperature",
            "Temperature",
            Kind::Number {
                min: -30.0,
                max: 60.0,
                unit: " °C",
            },
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            "Used by FW 6 units only.",
        ),
        spec(
            "mlm2proSleep",
            "/Monitors/Mlm2Pro/SleepSeconds",
            "Sleep after",
            Kind::Number {
                min: 0.0,
                max: 60000.0,
                unit: " s",
            },
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            "Sent only when both times are above zero. Used by FW 6 units only.",
        ),
        spec(
            "mlm2proTurnOff",
            "/Monitors/Mlm2Pro/TurnOffSeconds",
            "Switch off after",
            Kind::Number {
                min: 0.0,
                max: 60000.0,
                unit: " s",
            },
            "monitor",
            Some(K::Mlm2Pro),
            None,
            false,
            "Used by FW 6 units only.",
        ),
        spec(
            "mlm2xproConnectionMode",
            "/Monitors/Mlm2xPro/ConnectionMode",
            "Connect using",
            Kind::Choice(xpro_mode),
            "monitor",
            Some(K::Mlm2xPro),
            None,
            true,
            "Wi-Fi and USB are experimental.",
        ),
        spec(
            "mlm2xproDeviceNameFilter",
            "/Monitors/Mlm2xPro/DeviceNameFilter",
            "Device name filter",
            Kind::Text { max: 64 },
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "Also connect to devices whose name contains this.",
        ),
        spec(
            "mlm2xproBall",
            "/Monitors/Mlm2xPro/BallType",
            "Ball",
            Kind::Choice(xpro_ball),
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "",
        ),
        spec(
            "mlm2xproTracking",
            "/Monitors/Mlm2xPro/TrackingMode",
            "Tracking",
            Kind::Choice(tracking.clone()),
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "",
        ),
        spec(
            "mlm2xproSendClub",
            "/Monitors/Mlm2xPro/SendClubSelection",
            "Send club",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "",
        ),
        spec(
            "mlm2xproBarometer",
            "/Monitors/Mlm2xPro/Barometer",
            "Air Pressure",
            Kind::Number {
                min: 800.0,
                max: 1200.0,
                unit: " hPa",
            },
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "",
        ),
        spec(
            "mlm2xproTemperature",
            "/Monitors/Mlm2xPro/Temperature",
            "Temperature",
            Kind::Number {
                min: -30.0,
                max: 60.0,
                unit: " °C",
            },
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "",
        ),
        spec(
            "mlm2xproSleep",
            "/Monitors/Mlm2xPro/SleepSeconds",
            "Sleep after",
            Kind::Number {
                min: 0.0,
                max: 60000.0,
                unit: " s",
            },
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "Sent only when both times are above zero.",
        ),
        spec(
            "mlm2xproTurnOff",
            "/Monitors/Mlm2xPro/TurnOffSeconds",
            "Switch off after",
            Kind::Number {
                min: 0.0,
                max: 60000.0,
                unit: " s",
            },
            "monitor",
            Some(K::Mlm2xPro),
            None,
            false,
            "",
        ),
        // The ball position video, per device: the window's
        // own corner/size/screen stay on the computer (the placement
        // controls offer them there), like the Square Golf window's.
        spec(
            "mlm2proBallVideo",
            "/Monitors/Mlm2Pro/ShowBallPositionVideo",
            "Ball position video",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2Pro),
            Some(mlm_lan_mode),
            false,
            "FW 6 over Wi-Fi or USB. On by default. Opens while the unit waits \
             for the ball, closes on a shot, a disarm or a disconnect.",
        ),
        spec(
            "mlm2proBallVideoDelay",
            "/Monitors/Mlm2Pro/BallVideoCloseDelay",
            "Close after ready",
            Kind::Number {
                min: 0.0,
                max: 10.0,
                unit: " s",
            },
            "monitor",
            Some(K::Mlm2Pro),
            Some(mlm_lan_mode),
            false,
            "",
        ),
        spec(
            "mlm2proBallVideoStay",
            "/Monitors/Mlm2Pro/BallVideoStayOpen",
            "Stay open after ready",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2Pro),
            Some(mlm_lan_mode),
            false,
            "Keeps the window open once the ball is ready.",
        ),
        spec(
            "mlm2xproBallVideo",
            "/Monitors/Mlm2xPro/ShowBallPositionVideo",
            "Ball position video",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2xPro),
            Some(mlm_lan_mode),
            false,
            "FW 6 over Wi-Fi or USB. On by default. Opens while the unit waits \
             for the ball, closes on a shot, a disarm or a disconnect. Hidden \
             over Bluetooth, which carries no cameras.",
        ),
        spec(
            "mlm2xproBallVideoDelay",
            "/Monitors/Mlm2xPro/BallVideoCloseDelay",
            "Close after ready",
            Kind::Number {
                min: 0.0,
                max: 10.0,
                unit: " s",
            },
            "monitor",
            Some(K::Mlm2xPro),
            Some(mlm_lan_mode),
            false,
            "",
        ),
        spec(
            "mlm2xproBallVideoStay",
            "/Monitors/Mlm2xPro/BallVideoStayOpen",
            "Stay open after ready",
            Kind::Bool,
            "monitor",
            Some(K::Mlm2xPro),
            Some(mlm_lan_mode),
            false,
            "Keeps the window open once the ball is ready.",
        ),
        spec(
            "sgoModel",
            "/Monitors/SquareGolf/Model",
            "Model",
            Kind::Choice(sgo_model),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "",
        ),
        spec(
            "sgoSpin",
            "/Monitors/SquareGolf/SpinSource",
            "Spin",
            Kind::Choice(sgo_spin),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "",
        ),
        spec(
            "sgoHand",
            "/Monitors/SquareGolf/Hand",
            "Hand",
            Kind::Choice(sgo_hand),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "Right or Left overrides the hand the simulator reports, for \
             the club and the alignment stick.",
        ),
        spec(
            "sgoSendClub",
            "/Monitors/SquareGolf/SendClubSelection",
            "Send club",
            Kind::Bool,
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "",
        ),
        spec(
            "sgoDiscardWithoutSpin",
            "/Monitors/SquareGolf/DiscardShotsWithoutSpin",
            "Ignore shots without spin",
            Kind::Bool,
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "",
        ),
        spec(
            "sgoShowBallPosition",
            "/Monitors/SquareGolf/ShowBallPosition",
            "Show ball position window",
            Kind::Bool,
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "Opens while the unit waits for the ball, closes when it is ready.",
        ),
        spec(
            "sgoTargetAngle",
            "/Monitors/SquareGolf/TargetAngle",
            "Target angle",
            Kind::Number {
                min: -5.0,
                max: 5.0,
                unit: "°",
            },
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "Degrees to the right of where the unit points.",
        ),
        spec(
            "sgoBallCorner",
            "/Monitors/SquareGolf/BallWindow/Corner",
            "Corner",
            Kind::Choice(corner.clone()),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "",
        ),
        spec(
            "sgoBallScale",
            "/Monitors/SquareGolf/BallWindow/Scale",
            "Size",
            Kind::Choice(window_scale.clone()),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "Picking a size undoes a manual resize.",
        ),
        spec(
            "sgoAlignCorner",
            "/Monitors/SquareGolf/AlignmentWindow/Corner",
            "Corner",
            Kind::Choice(corner.clone()),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "",
        ),
        spec(
            "sgoAlignScale",
            "/Monitors/SquareGolf/AlignmentWindow/Scale",
            "Size",
            Kind::Choice(window_scale.clone()),
            "monitor",
            Some(K::Sgo),
            None,
            false,
            "Picking a size undoes a manual resize.",
        ),
        // ── Putting ─────────────────────────────────────────────────────
        spec(
            "puttingEnabled",
            "/Putting/PuttingEnabled",
            "Webcam Putting",
            Kind::Bool,
            "putting",
            None,
            None,
            false,
            "The master switch: off means nothing putting-related runs.",
        ),
        spec(
            "onlyLaunchWhenPutting",
            "/Putting/OnlyLaunchWhenPutting",
            "Open with the putter",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "autoHidePutting",
            "/Putting/AutoHidePuttingWhenAutoLaunchDisabled",
            "Auto-hide camera window",
            Kind::Bool,
            "putting",
            None,
            None,
            false,
            "",
        ),
        spec(
            "keepCamOnTop",
            "/Putting/KeepPuttingCamOnTop",
            "Keep on top",
            Kind::Bool,
            "putting",
            None,
            None,
            false,
            "",
        ),
        spec(
            "hideConsoleWindow",
            "/Putting/HideConsoleWindow",
            "Hide console window",
            Kind::Bool,
            "putting",
            None,
            None,
            false,
            "",
        ),
        spec(
            "hideExeLogs",
            "/Putting/HideExeLogs",
            "Hide logs",
            Kind::Bool,
            "putting",
            None,
            None,
            false,
            "",
        ),
        spec(
            "camPreviewWidth",
            "/Putting/CamPreviewWidth",
            "Preview width",
            Kind::Number {
                min: 64.0,
                max: 3840.0,
                unit: " px",
            },
            "putting",
            None,
            None,
            false,
            "",
        ),
        spec(
            "ballColor",
            "/Putting/BallColor",
            "Ball color",
            Kind::Text { max: 64 },
            "putting",
            None,
            None,
            false,
            "",
        ),
        spec(
            "webcamIndex",
            "/Putting/WebcamIndex",
            "Camera number",
            Kind::Number {
                min: 0.0,
                max: 64.0,
                unit: "",
            },
            "putting",
            None,
            None,
            false,
            "",
        ),
        // The built-in tracker's own options, as the putting side panel has
        // them; they only do something while it is the tracker in use.
        spec(
            "nativeCameraIndex",
            "/Putting/NativePutting/camera_index",
            "Tracker camera number",
            Kind::Number {
                min: 0.0,
                max: 64.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeCameraWidth",
            "/Putting/NativePutting/camera_width",
            "Tracker width",
            Kind::Number {
                min: 0.0,
                max: 8192.0,
                unit: " px",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "0 is automatic.",
        ),
        spec(
            "nativeCameraHeight",
            "/Putting/NativePutting/camera_height",
            "Tracker height",
            Kind::Number {
                min: 0.0,
                max: 8192.0,
                unit: " px",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "0 is automatic.",
        ),
        spec(
            "nativeCameraFps",
            "/Putting/NativePutting/camera_fps",
            "Tracker frame rate",
            // A choice, not a number: the stored "Unlimited" (`UNLIMITED_FPS`,
            // the highest rate the camera offers) is far above any sane number
            // range, and a stored rate the camera reports is shown as its
            // current value while the page offers the two the desktop always
            // has. The camera's reported rates are picked on the computer.
            Kind::Choice(vec![
                Choice {
                    id: "automatic",
                    label: "Automatic",
                    label_path: None,
                    stored: Stored::Num(0.0),
                },
                Choice {
                    id: "unlimited",
                    label: "Unlimited",
                    label_path: None,
                    stored: Stored::Num(crate::putting_tracker::UNLIMITED_FPS as f64),
                },
            ]),
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Automatic lets the camera choose; Unlimited takes the highest rate it offers.",
        ),
        spec(
            "nativeLimitProcessingFps",
            "/Putting/NativePutting/limit_processing_fps",
            "Limit FPS for processing",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Looks at no more than this many frames a second; replays keep every frame.",
        ),
        spec(
            "nativeProcessingFpsLimit",
            "/Putting/NativePutting/processing_fps_limit",
            "Processing limit",
            Kind::Number {
                min: 30.0,
                max: 240.0,
                unit: " fps",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Only used while the limit is on.",
        ),
        spec(
            "nativeKeepFrameRate",
            "/Putting/NativePutting/keep_frame_rate",
            "Keep frame rate in low light",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Keeps the camera from slowing down in low light.",
        ),
        spec(
            "nativeColorPreset",
            "/Putting/NativePutting/color_preset",
            "Ball color",
            Kind::Choice(ball_presets),
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Also sets the detection colour below.",
        ),
        spec(
            "nativeDirection",
            "/Putting/NativePutting/direction_right_to_left",
            "Putt direction",
            Kind::Choice(putt_direction),
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeFlipHla",
            "/Putting/NativePutting/flip_hla",
            "Invert push / pull",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Only if pushes show up as pulls (mirrored camera).",
        ),
        spec(
            "nativeHsvMinHue",
            "/Putting/NativePutting/hsv_min/0",
            "Min hue",
            Kind::Number {
                min: 0.0,
                max: 255.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeHsvMinSaturation",
            "/Putting/NativePutting/hsv_min/1",
            "Min saturation",
            Kind::Number {
                min: 0.0,
                max: 255.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeHsvMinValue",
            "/Putting/NativePutting/hsv_min/2",
            "Min value",
            Kind::Number {
                min: 0.0,
                max: 255.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeHsvMaxHue",
            "/Putting/NativePutting/hsv_max/0",
            "Max hue",
            Kind::Number {
                min: 0.0,
                max: 255.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeHsvMaxSaturation",
            "/Putting/NativePutting/hsv_max/1",
            "Max saturation",
            Kind::Number {
                min: 0.0,
                max: 255.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeHsvMaxValue",
            "/Putting/NativePutting/hsv_max/2",
            "Max value",
            Kind::Number {
                min: 0.0,
                max: 255.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeMinRadius",
            "/Putting/NativePutting/min_radius_px",
            "Smallest radius",
            Kind::Number {
                min: 1.0,
                max: 400.0,
                unit: " px",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeMaxRadius",
            "/Putting/NativePutting/max_radius_px",
            "Largest radius",
            Kind::Number {
                min: 1.0,
                max: 400.0,
                unit: " px",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativePixelsPerMeter",
            "/Putting/NativePutting/pixels_per_meter",
            "Pixels per meter",
            Kind::Number {
                min: 0.0,
                max: 20000.0,
                unit: " px/m",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "0 calibrates from the ball's size.",
        ),
        spec(
            "nativeStartZoneMin",
            "/Putting/NativePutting/start_zone_x_min",
            "Start zone left",
            Kind::Number {
                min: 0.0,
                max: 1.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "A fraction of the frame width, as the panel shows it.",
        ),
        spec(
            "nativeStartZoneMax",
            "/Putting/NativePutting/start_zone_x_max",
            "Start zone right",
            Kind::Number {
                min: 0.0,
                max: 1.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeTrackZoneMin",
            "/Putting/NativePutting/track_zone_x_min",
            "Tracking zone left",
            Kind::Number {
                min: 0.0,
                max: 1.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeTrackZoneMax",
            "/Putting/NativePutting/track_zone_x_max",
            "Tracking zone right",
            Kind::Number {
                min: 0.0,
                max: 1.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeRoiMin",
            "/Putting/NativePutting/roi_y_min",
            "Height band top",
            Kind::Number {
                min: 0.0,
                max: 1.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "A fraction of the frame height.",
        ),
        spec(
            "nativeRoiMax",
            "/Putting/NativePutting/roi_y_max",
            "Height band bottom",
            Kind::Number {
                min: 0.0,
                max: 1.0,
                unit: "",
            },
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        // Locked while a Pureplay simulator is active: the tracker uses an
        // effective 1.0 then (the speed counts as measured), the saved value
        // comes back for every other simulator, and neither the page nor the
        // write path may move it in the meantime.
        Spec {
            pureplay_lock: true,
            ..spec(
                "nativeSpeedMultiplier",
                "/Putting/NativePutting/speed_multiplier",
                "Speed",
                Kind::Number {
                    min: 0.5,
                    max: 2.0,
                    unit: " x",
                },
                "putting",
                None,
                Some(use_native_putting),
                false,
                "Raise if putts run short, lower if long; Pureplay rounds take 1.0.",
            )
        },
        spec(
            "nativeSendWithoutPtClub",
            "/Putting/NativePutting/send_without_pt_club",
            "Test putts without putter",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Sends putts to the simulator whatever club is selected.",
        ),
        spec(
            "nativeSaveReplays",
            "/Putting/NativePutting/save_replays",
            "Save putt replays",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Saves a clip of every putt with the shot.",
        ),
        spec(
            "nativeReplayQuality",
            "/Putting/NativePutting/replay_quality",
            "Video quality",
            Kind::Choice(putting_quality),
            "putting",
            None,
            Some(use_native_putting),
            false,
            "",
        ),
        spec(
            "nativeShowMask",
            "/Putting/NativePutting/show_mask",
            "Show detection view",
            Kind::Bool,
            "putting",
            None,
            Some(use_native_putting),
            false,
            "Shows what counts as ball, in white.",
        ),
        locked_spec(
            "puttingExePath",
            "/Putting/ExePath",
            "External app path",
            "putting",
            "Set on the computer.",
        ),
        locked_spec(
            "puttingExeArgs",
            "/Putting/AdditionalExeArgs",
            "Extra startup options",
            "putting",
            "Set on the computer.",
        ),
        locked_spec(
            "useNativePutting",
            "/Putting/UseNativePutting",
            "Use built-in putting",
            "putting",
            "Set on the computer.",
        ),
        // ── Video ───────────────────────────────────────────────────────
        spec(
            "groupShotsBySession",
            "/Video/GroupShotsBySession",
            "Group by session",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "One folder per session; off saves a folder per shot.",
        ),
        spec(
            "dontKeepVideos",
            "/Video/DontKeepVideos",
            "Play videos without keeping them",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "Clips are deleted when the app closes.",
        ),
        spec(
            "pruneVideosOnly",
            "/Video/PruneVideosOnly",
            "Only delete videos on cleanup",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "Cleanup removes old clips but keeps the shot data.",
        ),
        spec(
            "maxSavedRounds",
            "/Video/MaxSavedRounds",
            "Keep shots for",
            Kind::Number {
                min: 0.0,
                max: 1000.0,
                unit: " rounds",
            },
            "video",
            None,
            None,
            false,
            "0 keeps every round; older rounds are deleted.",
        ),
        spec(
            "maxStorageMb",
            "/Video/MaxStorageMb",
            "Storage limit",
            Kind::Number {
                min: 0.0,
                max: 1000000.0,
                unit: " MB",
            },
            "video",
            None,
            None,
            false,
            "0 is unlimited; the oldest rounds are deleted to fit.",
        ),
        spec(
            "autoLoadShotHistory",
            "/Video/AutoLoadShotHistory",
            "Load previous shots",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "Lists earlier sessions' shots at startup.",
        ),
        spec(
            "decodeHardware",
            "/Video/DecodeHardware",
            "Video decode",
            Kind::Choice(vec![
                Choice {
                    id: "Auto",
                    label: "Auto",
                    label_path: None,
                    stored: Stored::Text("Auto"),
                },
                Choice {
                    id: "Software",
                    label: "Software",
                    label_path: None,
                    stored: Stored::Text("Software"),
                },
                Choice {
                    id: "GraphicsCard",
                    label: "Graphics card",
                    label_path: None,
                    stored: Stored::Text("GraphicsCard"),
                },
            ]),
            "video",
            None,
            None,
            false,
            "Auto uses the fastest measured hardware; Software never does. \
             Graphics card lowers processor use, but on most PCs replays are \
             slower to start than with Software.",
        ),
        spec(
            "encodeHardware",
            "/Video/EncodeHardware",
            "Video encode",
            Kind::Choice(vec![
                Choice {
                    id: "Auto",
                    label: "Auto",
                    label_path: None,
                    stored: Stored::Text("Auto"),
                },
                Choice {
                    id: "Software",
                    label: "Software",
                    label_path: None,
                    stored: Stored::Text("Software"),
                },
            ]),
            "video",
            None,
            None,
            false,
            "Auto uses the fastest measured hardware; Software never does.",
        ),
        spec(
            "replayShowIn",
            "/Video/ReplayAsPopup",
            "Show in",
            Kind::Choice(vec![
                Choice {
                    id: "Window",
                    label: "Shot Replay Window",
                    label_path: None,
                    stored: Stored::Bool(false),
                },
                Choice {
                    id: "Popup",
                    label: "Video Popup",
                    label_path: None,
                    stored: Stored::Bool(true),
                },
            ]),
            "video",
            None,
            Some(|s: &crate::settings::AppSettings| s.video.auto_open_shot_replay),
            false,
            "Also remembers what you choose in the window.",
        ),
        spec(
            "replayView",
            "/Video/ReplayView",
            "Videos",
            Kind::Choice(replay_angle.clone()),
            "video",
            None,
            None,
            false,
            "Also remembers what you choose in the window, and where you put it.",
        ),
        spec(
            "replayStatsSize",
            "/Video/ReplayStats/Size",
            "Size",
            Kind::Choice(replay_stats_size.clone()),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "replayStatsValues",
            "/Video/ReplayStats/Stats",
            "Values",
            Kind::ValueList {
                options: replay_stats_values,
                big: false,
            },
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "replayWaitForBoth",
            "/Video/ReplayWaitForBoth",
            "Wait for both videos",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "With Both Videos: on starts both together, off plays the first right away.",
        ),
        spec(
            "popupView",
            "/Video/PopupView",
            "Videos",
            Kind::Choice(replay_angle.clone()),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "popupLayout",
            "/Video/PopupLayout",
            "Arrangement",
            Kind::Choice(replay_layout),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "popupLinger",
            "/Video/PopupLingerSecs",
            "Closes after",
            Kind::Number {
                min: 0.0,
                max: 60.0,
                unit: " s",
            },
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "lastShotOpenAtStart",
            "/Video/LastShotOpenAtStart",
            "Open at start",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "Applies when the app starts.",
        ),
        spec(
            "lastShotShowVideos",
            "/Video/LastShotShowVideos",
            "Show videos",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "A shot without videos shows its numbers only.",
        ),
        spec(
            "lastShotOptimizer",
            "/Video/OptimizerEnabled",
            "Optimizer",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "Rows show where each number sits against the references.",
        ),
        spec(
            "lastShotFlightLine",
            "/Video/LastShotFlightLine",
            "Flight line",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "Measured path, or a dashed estimate when the unit carries none.",
        ),
        spec(
            "showQualityBadge",
            "/Video/ShowQualityBadge",
            "Quality badge",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "A Quality card in the replay stats band with the unit's own shot notes.",
        ),
        spec(
            "showBallTracer",
            "/Video/ShowBallTracer",
            "Ball tracer",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "A trail that grows with playback.",
        ),
        spec(
            "showClubheadOverlay",
            "/Video/ShowClubheadOverlay",
            "Clubhead outline",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "The contour and keypoints over the video.",
        ),
        spec(
            "lastShotVideo",
            "/Video/LastShotVideo",
            "Video",
            Kind::Choice(replay_angle),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "lastShotLoops",
            "/Video/LastShotLoops",
            "Plays",
            Kind::Choice(loops),
            "video",
            None,
            None,
            false,
            "The first play counts as one; a new shot starts over.",
        ),
        spec(
            "lastShotArrangement",
            "/Video/LastShotLayout/Arrangement",
            "Arrangement",
            Kind::Choice(arrangement),
            "video",
            None,
            None,
            false,
            "The areas below say which one goes where.",
        ),
        spec(
            "lastShotValues",
            "/Video/LastShotLayout/Values",
            "Values",
            Kind::ValueList {
                options: metrics.clone(),
                big: true,
            },
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "lastShotPlace0",
            "/Video/LastShotLayout/Places/0",
            "Area 1",
            Kind::Choice(places.clone()),
            "video",
            None,
            None,
            false,
            "Each area takes one slot, and no area twice.",
        ),
        spec(
            "lastShotPlace1",
            "/Video/LastShotLayout/Places/1",
            "Area 2",
            Kind::Choice(places.clone()),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "lastShotPlace2",
            "/Video/LastShotLayout/Places/2",
            "Area 3",
            Kind::Choice(places.clone()),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "lastShotPlace3",
            "/Video/LastShotLayout/Places/3",
            "Area 4",
            Kind::Choice(places),
            "video",
            None,
            None,
            false,
            "The fourth area is the 2 by 2 grid's.",
        ),
        spec(
            "popupCorner",
            "/Video/PopupWindow/Corner",
            "Popup Window Corner",
            Kind::Choice(corner.clone()),
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "popupScale",
            "/Video/PopupWindow/Scale",
            "Popup Window Size",
            Kind::Choice(window_scale.clone()),
            "video",
            None,
            None,
            false,
            "Picking a size undoes a manual resize.",
        ),
        // The floating ball status pill, for a monitor that reports a ball
        // state. Its screen and dragged place stay on the computer.
        spec(
            "ballPillEnabled",
            "/Video/BallPillEnabled",
            "Floating ball status pill",
            Kind::Bool,
            "video",
            None,
            Some(ball_status_monitor),
            false,
            "A small window with only the ball status, kept on top.",
        ),
        spec(
            "ballPillWhen",
            "/Video/BallPillWhen",
            "Pill shows",
            Kind::Choice(ball_pill_when),
            "video",
            None,
            Some(ball_status_monitor),
            false,
            "",
        ),
        spec(
            "ballPillCorner",
            "/Video/BallPillWindow/Corner",
            "Pill Window Corner",
            Kind::Choice(corner.clone()),
            "video",
            None,
            Some(ball_status_monitor),
            false,
            "",
        ),
        spec(
            "ballPillScale",
            "/Video/BallPillWindow/Scale",
            "Pill Window Size",
            Kind::Choice(window_scale.clone()),
            "video",
            None,
            Some(ball_status_monitor),
            false,
            "Picking a size undoes a manual resize.",
        ),
        spec(
            "lastShotKeepMissing",
            "/Video/LastShotLayout/KeepMissing",
            "Keep missing",
            Kind::Bool,
            "video",
            None,
            None,
            false,
            "",
        ),
        spec(
            "alignmentGate",
            "/Video/AlignmentGateEnabled",
            "Alignment gate",
            Kind::Bool,
            "video",
            None,
            Some(mlm_lan_mode),
            false,
            "Same switch as the Alignment window's own.",
        ),
        spec(
            "alignmentOverlay",
            "/Video/AlignmentOverlayEnabled",
            "Alignment overlay",
            Kind::Bool,
            "video",
            None,
            Some(mlm_lan_mode),
            false,
            "Draws the boxes and centre line over the video tiles.",
        ),
        spec(
            "autoResumeTilt",
            "/Video/AutoResumeTiltStream",
            "Level sensor",
            Kind::Bool,
            "video",
            None,
            Some(mlm_lan_mode),
            false,
            "",
        ),
        spec(
            "autoDownloadVideos",
            "/Video/AutoDownloadShotVideos",
            "Download videos",
            Kind::Bool,
            "video",
            None,
            Some(shot_videos_section),
            false,
            "Saves each shot's clip from the launch monitor.",
        ),
        spec(
            "saveImpactZip",
            "/Video/SaveImpactZip",
            "Save impact zip",
            Kind::Bool,
            "video",
            None,
            Some(rapsodo_active),
            false,
            "Keeps the unit's impact data zip next to the shot's videos. Off saves space; on, each shot downloads one more file after its videos.",
        ),
        spec(
            "autoOpenReplay",
            "/Video/AutoOpenShotReplay",
            "Open after each shot",
            Kind::Bool,
            "video",
            None,
            Some(rapsodo_active),
            false,
            "On: a new shot's video opens where \"Show in:\" picks — the Shot Replay Window \
             or the Video Popup. Off: Don't Show — nothing opens after any shot. The \
             computer's one \"After Each Shot\" choice is these two keys.",
        ),
        spec(
            "reduceLiveVideo",
            "/Video/ReduceLiveVideo",
            "Reduce live video quality",
            Kind::Bool,
            "video",
            None,
            Some(shot_videos_section),
            false,
            "Shows the alignment cameras smaller and with fewer pictures per second. Shot \
             replays are not affected.",
        ),
        // ── Home ────────────────────────────────────────────────────────
        spec(
            "homePanelValues",
            "/HomePanels/LastShotPanel/Values",
            "Values",
            Kind::ValueList {
                options: metrics.clone(),
                big: false,
            },
            "home",
            None,
            None,
            false,
            "",
        ),
        spec(
            "homePanelDensity",
            "/HomePanels/LastShotPanel/Density",
            "Last shot size",
            Kind::Choice(home_density.clone()),
            "home",
            None,
            None,
            false,
            "",
        ),
        spec(
            "homeTableValues",
            "/HomePanels/ShotsTable/Values",
            "Values",
            Kind::ValueList {
                options: metrics,
                big: false,
            },
            "home",
            None,
            None,
            false,
            "",
        ),
        spec(
            "homeTableDensity",
            "/HomePanels/ShotsTable/Density",
            "Shot data size",
            Kind::Choice(home_density),
            "home",
            None,
            None,
            false,
            "",
        ),
        spec(
            "cardsState",
            "/HomePanels/CardsState",
            "Status cards",
            Kind::Choice(cards_state),
            "home",
            None,
            None,
            false,
            "",
        ),
        // ── Debug, last and collapsed like the rest ─────────────────────
        spec(
            "debugConsole",
            "/ApplicationSettings/DebugConsole",
            "Debug console",
            Kind::Bool,
            "debug",
            None,
            None,
            false,
            "",
        ),
        spec(
            "logLevel",
            "/ApplicationSettings/LogLevel",
            "Log level",
            Kind::Choice(log_level),
            "debug",
            None,
            None,
            false,
            "",
        ),
        spec(
            "rotateLog",
            "/ApplicationSettings/RotateLogOnStartup",
            "Rotate log on startup",
            Kind::Bool,
            "debug",
            None,
            None,
            false,
            "",
        ),
        spec(
            "backupLog",
            "/ApplicationSettings/BackupLogOnRotate",
            "Backup log on rotate",
            Kind::Bool,
            "debug",
            None,
            None,
            false,
            "",
        ),
        spec(
            "pretendSquareGolf",
            "/OpenConnect/PretendSquareGolf",
            "Pretend Square Golf",
            Kind::Bool,
            "debug",
            None,
            None,
            false,
            "A debug switch: the app talks as if Square Golf were connected.",
        ),
    ]
}

/// The table, built once.
pub fn specs() -> &'static [Spec] {
    static SPECS: OnceLock<Vec<Spec>> = OnceLock::new();
    SPECS.get_or_init(build)
}

// ── The page layout ─────────────────────────────────────────────────────────
//
// Where every row lives on the redesigned Settings pages: the main list, the
// pages, and the groups inside them. The page script renders from this table
// and the settings model carries it, so the placement is data, testable here
// — the test below fails when a spec row has no place, a nav row points at no
// page, or two rows that can be on screen together share a name on one page.

/// One nav row: tapping it opens another page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct NavRowDef {
    pub page: &'static str,
    pub label: &'static str,
}

/// One group inside a page: an inset card with a heading and a one-line
/// footnote. `device` marks the groups the page script fills with the
/// browser's own rows ("look" = the device's theme and contrast, "videos" =
/// the automatic-videos preference); `list` marks a group whose value-list
/// rows draw as Shown / Hidden lists with a drag handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct GroupDef {
    pub id: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    pub fields: &'static [&'static str],
    pub navs: &'static [NavRowDef],
    pub device: &'static str,
    pub list: bool,
}

/// One page of the Settings tab. `list_group` places it in the main list
/// ("device" = This Phone, "core" = the three without a heading, "computer" =
/// under "On the computer"); an empty value makes it a subpage. `segment`
/// names a choice row drawn as a three-way segmented control; `update_card`
/// carries the app-update card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PageDef {
    pub id: &'static str,
    pub title: &'static str,
    pub parent: &'static str,
    pub icon: &'static str,
    pub list_group: &'static str,
    pub segment: &'static str,
    pub update_card: bool,
    pub groups: &'static [GroupDef],
}

const fn nav(page: &'static str, label: &'static str) -> NavRowDef {
    NavRowDef { page, label }
}

const fn grp(
    id: &'static str,
    title: &'static str,
    note: &'static str,
    fields: &'static [&'static str],
    navs: &'static [NavRowDef],
    device: &'static str,
    list: bool,
) -> GroupDef {
    GroupDef {
        id,
        title,
        note,
        fields,
        navs,
        device,
        list,
    }
}

/// The whole Settings layout, in the order the pages draw them.
pub static LAYOUT: [PageDef; 27] = [
    PageDef {
        id: "this-phone",
        title: "This Phone",
        parent: "",
        icon: "phone",
        list_group: "device",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "look",
                "",
                "Saved in this browser only — the computer's settings never change.",
                &[],
                &[
                    nav("device-lastshot-values", "Last Shot values"),
                    nav("device-table-values", "Shot rows"),
                ],
                "look",
                false,
            ),
            grp(
                "videos",
                "Automatic videos",
                "Shows shot videos on this phone by itself.",
                &[],
                &[],
                "videos",
                false,
            ),
        ],
    },
    PageDef {
        id: "monitor",
        title: "Launch Monitor",
        parent: "",
        icon: "radar",
        list_group: "core",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "unit",
                "",
                "Monitor switches the driver; a Model pick applies on the next connect.",
                &["activeMonitor", "rapsodoModel", "sgoModel"],
                &[],
                "",
                false,
            ),
            grp(
                "connection",
                "Connection",
                "Switching the mode reconnects the unit; names and passwords apply on the next connect.",
                &[
                    "mlm2proConnectionMode",
                    "mlm2xproConnectionMode",
                    "mlm2proWifiMode",
                    "mlm2proWifiSsid",
                    "mlm2proWifiPassword",
                    "mlm2proAutoProvision",
                    "mlm2proUsbBridge",
                    "mlm2proBluetoothName",
                    "mlm2xproDeviceNameFilter",
                ],
                &[],
                "",
                false,
            ),
            grp(
                "startup",
                "Startup",
                "",
                &["autoStartLaunchMonitor", "reconnectWait"],
                &[],
                "",
                false,
            ),
            grp(
                "hitting",
                "Hitting",
                "",
                &[
                    "mlm2proBall",
                    "mlm2xproBall",
                    "mlm2proTracking",
                    "mlm2xproTracking",
                    "sgoSpin",
                    "sgoHand",
                    "mlm2proBarometer",
                    "mlm2xproBarometer",
                    "mlm2proTemperature",
                    "mlm2xproTemperature",
                    "mlm2proSleep",
                    "mlm2xproSleep",
                    "mlm2proTurnOff",
                    "mlm2xproTurnOff",
                    "mlm2proSendClub",
                    "mlm2xproSendClub",
                    "sgoSendClub",
                    "sgoDiscardWithoutSpin",
                    "sgoTargetAngle",
                ],
                &[
                    nav("monitor-alignment", "Alignment"),
                    nav("monitor-square-windows", "Square windows"),
                ],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "monitor-square-windows",
        title: "Square windows",
        parent: "monitor",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "ball",
            "Ball position window",
            "",
            &["sgoShowBallPosition", "sgoBallCorner", "sgoBallScale"],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "monitor-alignment",
        title: "Alignment",
        parent: "monitor",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "gate",
                "",
                "",
                &["alignmentGate", "alignmentOverlay", "autoResumeTilt", "reduceLiveVideo"],
                &[],
                "",
                false,
            ),
            grp(
                "ball-video",
                "Ball Position Video",
                "",
                &[
                    "mlm2proBallVideo",
                    "mlm2proBallVideoDelay",
                    "mlm2proBallVideoStay",
                    "mlm2xproBallVideo",
                    "mlm2xproBallVideoDelay",
                    "mlm2xproBallVideoStay",
                ],
                &[],
                "",
                false,
            ),
            grp(
                "window",
                "Alignment window",
                "",
                &["sgoAlignCorner", "sgoAlignScale"],
                &[],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "simulator",
        title: "Simulator",
        parent: "",
        icon: "sim",
        list_group: "core",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "unit",
                "",
                "",
                &[
                    "simulator",
                    "customSimulatorAddress",
                    "customSimulatorPort",
                    "autoConnect",
                    "autoStartSimulator",
                    "skipLauncher",
                    "gsProExe",
                ],
                &[],
                "",
                false,
            ),
            grp(
                "play",
                "Play",
                "",
                &["tournamentMode"],
                &[],
                "",
                false,
            ),
            grp(
                "shot-data",
                "Shot data",
                "Waiting holds each shot up to 3.5 seconds so club path and attack angle go with it; split-packet simulators ignore it.",
                &["waitForClubData"],
                &[nav("simulator-split-packets", "Split packets")],
                "",
                false,
            ),
            grp(
                "advanced",
                "Advanced",
                "",
                &[],
                &[nav("simulator-relay", "Connector relay")],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "simulator-split-packets",
        title: "Split packets",
        parent: "simulator",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "splits",
            "",
            "One simulator at a time: the row for the simulator in use.",
            &[
                "splitPackets",
                "splitInfiniteTees",
                "splitMuniGolf",
                "splitMaxBogey",
                "splitPureplayOpenConnect",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "simulator-relay",
        title: "Connector relay",
        parent: "simulator",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "relay",
            "",
            "",
            &["enableApiRelay", "relayPort"],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "putting",
        title: "Webcam Putting",
        parent: "",
        icon: "putt",
        list_group: "core",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "start",
                "",
                "Starts the camera when your simulator picks the putter.",
                &["puttingEnabled", "onlyLaunchWhenPutting"],
                &[],
                "",
                false,
            ),
            grp(
                "putting",
                "Webcam Putting",
                "",
                &["nativeColorPreset", "nativeDirection", "nativeSpeedMultiplier"],
                &[],
                "",
                false,
            ),
            grp(
                "replays",
                "Replays",
                "",
                &["nativeSaveReplays", "nativeReplayQuality", "nativeSendWithoutPtClub"],
                &[],
                "",
                false,
            ),
            grp(
                "more",
                "More",
                "",
                &[],
                &[
                    nav("putting-camera", "Camera"),
                    nav("putting-ball", "Ball detection"),
                    nav("putting-zones", "Zones & calibration"),
                    nav("putting-window", "Camera window"),
                    nav("putting-external", "External app"),
                ],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "putting-camera",
        title: "Camera",
        parent: "putting",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "cam",
            "",
            "",
            &[
                "webcamIndex",
                "nativeCameraIndex",
                "nativeCameraWidth",
                "nativeCameraHeight",
                "nativeCameraFps",
                "nativeLimitProcessingFps",
                "nativeProcessingFpsLimit",
                "nativeKeepFrameRate",
                "camPreviewWidth",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "putting-ball",
        title: "Ball detection",
        parent: "putting",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "color",
                "Color thresholds",
                "",
                &[
                    "nativeFlipHla",
                    "nativeHsvMinHue",
                    "nativeHsvMinSaturation",
                    "nativeHsvMinValue",
                    "nativeHsvMaxHue",
                    "nativeHsvMaxSaturation",
                    "nativeHsvMaxValue",
                ],
                &[],
                "",
                false,
            ),
            grp(
                "radius",
                "Ball radius",
                "",
                &["nativeMinRadius", "nativeMaxRadius"],
                &[],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "putting-zones",
        title: "Zones & calibration",
        parent: "putting",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "zones",
            "",
            "Where the tracker looks for the ball.",
            &[
                "nativePixelsPerMeter",
                "nativeStartZoneMin",
                "nativeStartZoneMax",
                "nativeTrackZoneMin",
                "nativeTrackZoneMax",
                "nativeRoiMin",
                "nativeRoiMax",
                "nativeShowMask",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "putting-window",
        title: "Camera window",
        parent: "putting",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "window",
            "",
            "",
            &["autoHidePutting", "keepCamOnTop"],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "putting-external",
        title: "External app",
        parent: "putting",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "ext",
            "",
            "",
            &[
                "useNativePutting",
                "ballColor",
                "puttingExePath",
                "puttingExeArgs",
                "hideConsoleWindow",
                "hideExeLogs",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "replay",
        title: "Shot Replay",
        parent: "",
        icon: "play",
        list_group: "computer",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "open",
                "",
                "",
                &["autoOpenReplay", "replayShowIn", "replayView", "replayWaitForBoth"],
                &[],
                "",
                false,
            ),
            grp(
                "on-video",
                "On the video",
                "",
                &["showBallTracer", "showClubheadOverlay", "showQualityBadge"],
                &[],
                "",
                false,
            ),
            grp(
                "layout",
                "Layout",
                "",
                &[],
                &[nav("replay-stats", "Replay stats"), nav("replay-popup", "Video popup")],
                "",
                false,
            ),
            grp(
                "ball-pill",
                "Ball status pill",
                "",
                &["ballPillEnabled", "ballPillWhen", "ballPillCorner", "ballPillScale"],
                &[],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "replay-stats",
        title: "Replay stats",
        parent: "replay",
        icon: "",
        list_group: "",
        segment: "replayStatsSize",
        update_card: false,
        groups: &[grp(
            "values",
            "",
            "Drag ≡ to change the order. On the computer.",
            &["replayStatsValues"],
            &[],
            "",
            true,
        )],
    },
    PageDef {
        id: "replay-popup",
        title: "Video popup",
        parent: "replay",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "popup",
            "",
            "",
            &["popupView", "popupLayout", "popupLinger", "popupCorner", "popupScale"],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "lastshot",
        title: "Last Shot Window",
        parent: "",
        icon: "chart",
        list_group: "computer",
        segment: "",
        update_card: false,
        groups: &[grp(
            "window",
            "",
            "",
            &[
                "lastShotOpenAtStart",
                "lastShotShowVideos",
                "lastShotVideo",
                "lastShotLoops",
                "lastShotFlightLine",
                "lastShotOptimizer",
                "lastShotKeepMissing",
            ],
            &[nav("lastshot-layout", "Layout"), nav("lastshot-values", "Values")],
            "",
            false,
        )],
    },
    PageDef {
        id: "lastshot-layout",
        title: "Layout",
        parent: "lastshot",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "layout",
            "",
            "",
            &[
                "lastShotArrangement",
                "lastShotPlace0",
                "lastShotPlace1",
                "lastShotPlace2",
                "lastShotPlace3",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "lastshot-values",
        title: "Values",
        parent: "lastshot",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "values",
            "",
            "Drag ≡ to change the order. On the computer.",
            &["lastShotValues"],
            &[],
            "",
            true,
        )],
    },
    PageDef {
        id: "home",
        title: "Home Screen",
        parent: "",
        icon: "home",
        list_group: "computer",
        segment: "",
        update_card: false,
        groups: &[
            grp(
                "panel",
                "Last shot panel",
                "On the computer.",
                &["homePanelDensity"],
                &[nav("home-panel-values", "Panel values")],
                "",
                false,
            ),
            grp(
                "table",
                "Shot data table",
                "On the computer.",
                &["homeTableDensity"],
                &[nav("home-table-values", "Table values")],
                "",
                false,
            ),
            grp(
                "cards",
                "Cards",
                "",
                &["cardsState"],
                &[],
                "",
                false,
            ),
        ],
    },
    PageDef {
        id: "home-panel-values",
        title: "Panel values",
        parent: "home",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "values",
            "",
            "Drag ≡ to change the order. On the computer.",
            &["homePanelValues"],
            &[],
            "",
            true,
        )],
    },
    PageDef {
        id: "home-table-values",
        title: "Table values",
        parent: "home",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "values",
            "",
            "Drag ≡ to change the order. On the computer.",
            &["homeTableValues"],
            &[],
            "",
            true,
        )],
    },
    PageDef {
        id: "storage",
        title: "Shots & Storage",
        parent: "",
        icon: "folder",
        list_group: "computer",
        segment: "",
        update_card: false,
        groups: &[grp(
            "shots",
            "",
            "",
            &[
                "autoDownloadVideos",
                "saveImpactZip",
                "groupShotsBySession",
                "dontKeepVideos",
                "pruneVideosOnly",
                "maxSavedRounds",
                "maxStorageMb",
                "autoLoadShotHistory",
                "exportPath",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "app",
        title: "App",
        parent: "",
        icon: "gear",
        list_group: "computer",
        segment: "",
        update_card: true,
        groups: &[grp(
            "app",
            "",
            "",
            &[
                "appTheme",
                "darkTheme",
                "contrastLevel",
                "uiScale",
                "updateChannel",
                "autoCheckUpdates",
                "decodeHardware",
                "encodeHardware",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "advanced",
        title: "Advanced",
        parent: "",
        icon: "tool",
        list_group: "computer",
        segment: "",
        update_card: false,
        groups: &[grp(
            "debug",
            "",
            "",
            &[
                "debugConsole",
                "logLevel",
                "rotateLog",
                "backupLog",
                "pretendSquareGolf",
            ],
            &[],
            "",
            false,
        )],
    },
    PageDef {
        id: "device-lastshot-values",
        title: "Last Shot values",
        parent: "this-phone",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "values",
            "",
            "Drag ≡ to change the order. Saved in this browser only.",
            &[],
            &[],
            "device-lastshot",
            true,
        )],
    },
    PageDef {
        id: "device-table-values",
        title: "Shot rows",
        parent: "this-phone",
        icon: "",
        list_group: "",
        segment: "",
        update_card: false,
        groups: &[grp(
            "values",
            "",
            "Drag ≡ to change the order. Saved in this browser only.",
            &[],
            &[],
            "device-table",
            true,
        )],
    },
];

/// The layout, for the read model and the tests.
pub fn layout() -> &'static [PageDef] {
    &LAYOUT
}

/// The default document, for the restore buttons' defaults.
fn default_document() -> &'static Value {
    static DEFAULT: OnceLock<Value> = OnceLock::new();
    DEFAULT.get_or_init(|| serde_json::to_value(AppSettings::default()).unwrap_or_default())
}

/// Leaves of the settings document that the page deliberately does not
/// carry, with the reason. The walk test below makes this list honest: every
/// leaf must be a row above or an entry here, the reason must be one of the
/// five, and a prefix may cover several leaves only when they are all window
/// places (reason 3's dragged positions are the exception the test allows).
#[cfg(test)]
const R_PATH: &str = "file or program path, or decides which program runs";
#[cfg(test)]
const R_WEB: &str = "would cut the phone off or weaken its own access";
#[cfg(test)]
const R_DRIVER: &str = "data the app or driver writes itself";
#[cfg(test)]
const R_SECRET: &str = "secret read side";
#[cfg(test)]
const R_PC: &str = "picking needs the PC itself";

#[cfg(test)]
pub const EXCLUDED: &[(&str, &str)] = &[
    // Reason 2: the page's own settings — offering them would let a phone
    // cut off the very access it is on.
    ("/Web/Enabled", R_WEB),
    ("/Web/Port", R_WEB),
    ("/Web/Tls", R_WEB),
    // The read-only Status API's own switch: the page's access, and the
    // phone has no use for turning its own door open or shut.
    ("/Web/StatusApi", R_WEB),
    // Hidden everywhere: backup timer only since the event-driven stream
    // (58c5342); no row on the desktop or the phone, the key stays in
    // Settings.json.
    ("/Web/StatusApiIntervalMs", R_WEB),
    // Reason 3: data the app or the driver writes itself.
    ("/Monitors/RapsodoDetected", R_DRIVER),
    ("/Monitors/Mlm2Pro/KnownBluetoothIDs", R_DRIVER),
    ("/Monitors/Mlm2Pro/KmsCache", R_DRIVER),
    ("/Monitors/Mlm2xPro/KmsCache", R_DRIVER),
    ("/Monitors/Mlm2Pro/WebApiUrl", R_DRIVER),
    ("/Monitors/Mlm2Pro/WebApiToken", R_DRIVER),
    ("/Monitors/Mlm2Pro/WebApiUserId", R_DRIVER),
    ("/Monitors/Mlm2Pro/WebApiExpireDate", R_DRIVER),
    ("/Monitors/Mlm2Pro/WebApiDeviceId", R_DRIVER),
    // Read-only on the desktop (a disabled box); the app manages it.
    ("/Putting/PuttingPort", R_DRIVER),
    // No editor anywhere; the backend manages both.
    ("/Putting/AutoStartPutting", R_DRIVER),
    ("/Putting/LaunchBallTracker", R_DRIVER),
    // Positions stored from dragging the windows themselves.
    ("/ApplicationSettings/MainWindow", R_DRIVER),
    ("/OpenConnect/SimulatorWindow", R_DRIVER),
    // The main window's own chrome: a choice about the computer's window
    // itself, picked on the computer's Settings page, where the window is.
    ("/ApplicationSettings/HideTitleBar", R_PC),
    // The putting popup's place: picked on the computer's Settings page, or
    // by dragging the popup window itself.
    ("/Putting/PopupPlace", R_DRIVER),
    // The computer's system tray: a choice about the computer's own window.
    ("/ApplicationSettings/TrayEnabled", R_PC),
    ("/ApplicationSettings/MinimizeToTray", R_PC),
    // The computer's own welcome guide: seen once, on the computer.
    ("/ApplicationSettings/OnboardedV2", R_PC),
    // The computer's own first-time setup window: saved or dismissed once,
    // on the computer.
    ("/ApplicationSettings/FirstRunSetupDone", R_PC),
    // The desktop's shape language and page arrangement: the phone page has
    // its own layout and takes only the colours.
    ("/ApplicationSettings/DesignStyle", R_PC),
    ("/ApplicationSettings/UiLayout", R_PC),
    // The desktop Shot Data table's own columns and labels: the phone page
    // shows shots its own way and does not carry the table's toggles.
    ("/HomePanels/ShowShot", R_PC),
    // Which Shot Data columns are bold: the desktop table's own look.
    ("/HomePanels/ShotsTable/Bold", R_PC),
    ("/HomePanels/ShowResult", R_PC),
    ("/HomePanels/ShowDate", R_PC),
    ("/HomePanels/AutoHideEmpty", R_PC),
    // Each layout's Home arrangement is the desktop layouts' own.
    ("/HomePanels/CockpitHome", R_PC),
    ("/HomePanels/CanvasHome", R_PC),
    ("/HomePanels/RangeHudHome", R_PC),
    // The Cockpit rail's collapsed state: the desktop's own navigation.
    ("/ApplicationSettings/CockpitRailCollapsed", R_PC),
    // The path and port each simulator choice remembers: written by the app
    // when the choice changes (on the desktop or from the phone's own
    // simulator row), and the page never shows a program path — not the one
    // in force and not a remembered one.
    ("/OpenConnect/SimulatorSlots", R_DRIVER),
    ("/Video/ReplayWindow", R_DRIVER),
    ("/Video/LastShotWindow", R_DRIVER),
    // The custom theme slots: written by the app from the PC's editor (a
    // colour picker the page has no widget for), so the app manages this
    // data; the page only picks a finished slot by name, through the Theme
    // row above. One prefix covers the three slots' names, copy sources and
    // colours — every leaf the app writes for them.
    ("/ApplicationSettings/CustomThemes", R_DRIVER),
    // The popup's corner and size are rows above (the desktop's place
    // controls offer them); these three are what dragging leaves behind.
    ("/Video/PopupWindow/Position", R_DRIVER),
    ("/Video/PopupWindow/Size", R_DRIVER),
    ("/Video/PopupWindow/Screen", R_PC),
    // The floating ball pill's place, the same way as the popup's.
    ("/Video/BallPillWindow/Position", R_DRIVER),
    ("/Video/BallPillWindow/Size", R_DRIVER),
    ("/Video/BallPillWindow/Screen", R_PC),
    // The Last Shot window's divider ratios: stored from dragging them.
    ("/Video/LastShotLayout/Splits/0", R_DRIVER),
    ("/Video/LastShotLayout/Splits/1", R_DRIVER),
    // The hardware detection's stored result: written by the app itself,
    // with the context it was measured in; the two rows above are the
    // Auto/Software choices the page does offer.
    ("/Video/HwDetection", R_DRIVER),
    // The scrub preload mode: chosen in the desktop replay player's own
    // drop-down; the phone's player streams the file and holds nothing to
    // choose for.
    ("/Video/PreloadMode", R_PC),
    ("/Video/LosslessCompression", R_PC),
    // The hotkey remote's layouts: structured data edited through the typed
    // operations of the Remote tab (part 2) and the PC editor (part 3), not
    // through settings rows — the app writes it, like the window places and
    // the driver data above. One prefix covers the section's leaves.
    ("/Remote", R_DRIVER),
    ("/Monitors/SquareGolf/BallWindow/Position", R_DRIVER),
    ("/Monitors/SquareGolf/BallWindow/Size", R_DRIVER),
    ("/Monitors/SquareGolf/AlignmentWindow/Position", R_DRIVER),
    ("/Monitors/SquareGolf/AlignmentWindow/Size", R_DRIVER),
    // Reason 5: picking needs the PC itself.
    ("/Putting/NativePutting/my_balls", R_PC),
    ("/Putting/NativePutting/camera_backend", R_PC),
    ("/Putting/NativePutting/camera_format", R_PC),
    ("/Putting/NativePutting/camera_profiles", R_PC),
    ("/Monitors/SquareGolf/BallWindow/Screen", R_PC),
    // The ball position video's window place is a PC setting;
    // the phone page does not list it (the on/off, delay and stay-open rows
    // are on the Monitor > Alignment page now). The OpenAPI status settings
    // are PC settings too.
    ("/Monitors/Mlm2Pro/BallVideoWindow/Position", R_DRIVER),
    ("/Monitors/Mlm2Pro/BallVideoWindow/Size", R_DRIVER),
    ("/Monitors/Mlm2Pro/BallVideoWindow/Corner", R_PC),
    ("/Monitors/Mlm2Pro/BallVideoWindow/Scale", R_PC),
    ("/Monitors/Mlm2Pro/BallVideoWindow/Screen", R_PC),
    ("/Monitors/Mlm2xPro/BallVideoWindow/Position", R_DRIVER),
    ("/Monitors/Mlm2xPro/BallVideoWindow/Size", R_DRIVER),
    ("/Monitors/Mlm2xPro/BallVideoWindow/Corner", R_PC),
    ("/Monitors/Mlm2xPro/BallVideoWindow/Scale", R_PC),
    ("/Monitors/Mlm2xPro/BallVideoWindow/Screen", R_PC),
    ("/OpenConnect/OpenApiStatus", R_PC),
    ("/OpenConnect/OpenApiIncludeBallDetected", R_PC),
    ("/Monitors/SquareGolf/AlignmentWindow/Screen", R_PC),
    // Reason 4 has no exclusion entries: the secret rows are the write-only
    // HTTPS rows of the table (the two Wi-Fi passwords), and the read side
    // never goes out. R_SECRET stays defined because the walk test allows it.
];

/// Does `leaf` fall under `prefix`? Exact, or the prefix of a longer path
/// whose next character is a `/` (a child) or a `[` (an array item): the
/// plain `starts_with` this replaces once made `/Wifi` swallow `/WifiMode`
/// and `/Values[1]` swallow `/Values[10]`.
#[cfg(test)]
fn under(leaf: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    leaf == prefix
        || (leaf.starts_with(prefix)
            && matches!(leaf.as_bytes().get(prefix.len()), Some(b'/') | Some(b'[')))
}

/// The read model: the sections with their rows, generated from the table.
/// `monitor_title` heads the monitor section.
pub fn read_rows(
    settings: &AppSettings,
    active: LaunchMonitorKind,
    monitor_title: &str,
    secure: bool,
    pureplay_active: bool,
) -> Vec<dto::SectionDto> {
    let mut document = serde_json::to_value(settings).unwrap_or_default();
    // The channel the user never picked shows the one in force: the build's
    // own. The document here is the read model's, not the file's — the file
    // itself stays without the key until a pick is made.
    if document
        .pointer("/ApplicationSettings/UpdateChannel")
        .is_none()
    {
        if let Some(section) = document
            .pointer_mut("/ApplicationSettings")
            .and_then(Value::as_object_mut)
        {
            let channel = settings
                .application_settings
                .effective_update_channel()
                .name();
            section.insert("UpdateChannel".to_string(), json!(channel));
        }
    }
    let mut out: Vec<dto::SectionDto> = Vec::new();
    for (id, title) in SECTIONS {
        let title = if id == "monitor" {
            monitor_title.to_string()
        } else {
            title.to_string()
        };
        let mut fields = Vec::new();
        for spec in specs() {
            if spec.section != id {
                continue;
            }
            if spec.monitor.is_some_and(|kind| kind != active) {
                continue;
            }
            if spec.when.is_some_and(|when| !when(settings)) {
                continue;
            }
            fields.push(row(spec, &document, secure, pureplay_active));
        }
        if !fields.is_empty() {
            out.push(dto::SectionDto { id, title, fields });
        }
    }
    out
}

/// One row of the read model. Over plain HTTP an HTTPS-only row shows
/// without its value and with the reason on its note; a locked row never
/// shows its value at all; a Pureplay-locked row shows the lock's reason
/// while a Pureplay simulator is active.
fn row(spec: &Spec, document: &Value, secure: bool, pureplay_active: bool) -> FieldDto {
    let leaf = read_path(document, spec.path)
        .cloned()
        .unwrap_or(Value::Null);
    let (kind, value) = match &spec.kind {
        Kind::Bool => (
            FieldKind::Bool,
            FieldValue::Bool(leaf.as_bool().unwrap_or(false)),
        ),
        Kind::Choice(allowed) => {
            let matched = choice_view(allowed, &leaf);
            // A stored value the page does not offer (a window scale that is
            // not a preset, say) still shows as its current value.
            let value = match matched {
                Some(id) => FieldValue::Text(id),
                None => match &leaf {
                    Value::String(text) => FieldValue::Text(text.clone()),
                    Value::Number(number) => {
                        FieldValue::Number(round_value(number.as_f64().unwrap_or(0.0)))
                    }
                    other => FieldValue::Text(other.to_string()),
                },
            };
            (FieldKind::Choice, value)
        }
        Kind::Number { .. } => (
            FieldKind::Number,
            FieldValue::Number(round_value(leaf.as_f64().unwrap_or_default())),
        ),
        Kind::Text { .. } => (
            FieldKind::Text,
            FieldValue::Text(leaf.as_str().unwrap_or("").to_string()),
        ),
        Kind::ValueList { options, big } => (
            FieldKind::ValueList,
            FieldValue::List(list_view(&leaf, *big, options)),
        ),
    };
    let (options, unit) = match &spec.kind {
        Kind::Choice(allowed)
        | Kind::ValueList {
            options: allowed, ..
        } => (
            allowed
                .iter()
                .map(|choice| option_dto(choice, document))
                .collect(),
            "",
        ),
        Kind::Number { unit, .. } => (Vec::new(), *unit),
        Kind::Text { .. } => (Vec::new(), ""),
        Kind::Bool => (Vec::new(), ""),
    };
    let pureplay_locked = spec.pureplay_lock && pureplay_active;
    let hidden = spec.locked || (spec.secure && !secure) || pureplay_locked;
    let note = if pureplay_locked {
        PUREPLAY_LOCK_NOTE
    } else if spec.locked {
        spec.note
    } else if hidden {
        "Open this page over HTTPS to change this"
    } else if spec.write_only {
        "Never sent back; type the new one and save"
    } else {
        spec.note
    };
    let value = if hidden {
        None
    } else if spec.write_only {
        let set = match &leaf {
            Value::String(text) => !text.is_empty(),
            other => !other.is_null(),
        };
        Some(FieldValue::Text(
            if set { "Saved" } else { "Not set" }.to_string(),
        ))
    } else {
        Some(value)
    };
    let default = if spec.write_only
        || spec.locked
        || spec.unset_ok
        || (spec.secure && !secure)
        || pureplay_locked
    {
        None
    } else {
        default_row(spec)
    };
    FieldDto {
        id: spec.id.to_string(),
        label: spec.label,
        kind,
        value,
        default,
        options,
        unit,
        note,
        confirm: spec.confirm,
        secure: spec.secure,
        write_only: spec.write_only,
        big: matches!(&spec.kind, Kind::ValueList { big: true, .. }),
    }
}

/// One allowed value as the read model carries it. A choice with a
/// `label_path` shows the document's current string there — the custom theme
/// slots, named by the user — falling back to the row's own label.
fn option_dto(choice: &Choice, document: &Value) -> OptionDto {
    let label = match choice.label_path.and_then(|path| document.pointer(path)) {
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        _ => choice.label.to_string(),
    };
    OptionDto {
        value: choice.id.to_string(),
        label,
    }
}

/// The choice id that matches the stored leaf, if any.
fn choice_view(allowed: &[Choice], leaf: &Value) -> Option<String> {
    let id = match leaf {
        Value::String(text) => allowed
            .iter()
            .find(|choice| matches!(&choice.stored, Stored::Text(stored) if *stored == text))
            .map(|choice| choice.id),
        Value::Number(number) => allowed
            .iter()
            .find(|choice| {
                matches!(&choice.stored, Stored::Num(stored) if stored == &number.as_f64().unwrap_or(f64::NAN))
            })
            .map(|choice| choice.id),
        Value::Bool(flag) => allowed
            .iter()
            .find(|choice| matches!(&choice.stored, Stored::Bool(stored) if stored == flag))
            .map(|choice| choice.id),
        _ => None,
    };
    id.map(|id| id.to_string())
}

/// One entry of a value list, as the read model carries it.
fn list_view(leaf: &Value, big: bool, options: &[Choice]) -> Vec<ListEntryDto> {
    let Some(items) = leaf.as_array() else {
        return Vec::new();
    };
    let mut out: Vec<ListEntryDto> = Vec::new();
    for item in items {
        let (id, entry_big) = match item {
            Value::Object(map) => {
                let id = map.get("Id").and_then(Value::as_str).unwrap_or("");
                let big = map.get("Big").and_then(Value::as_bool).unwrap_or(false);
                (id, big)
            }
            other => (other.as_str().unwrap_or(""), false),
        };
        // An unknown name in a damaged file drops out of the list, as the
        // desktop's tolerant read does; the page offers only known ones.
        if id.is_empty() || !options.iter().any(|choice| choice.id == id) {
            continue;
        }
        if out.iter().any(|seen: &ListEntryDto| seen.id == id) {
            continue;
        }
        out.push(ListEntryDto {
            id: id.to_string(),
            big: big && entry_big,
        });
    }
    out
}

/// The restore default of one row: its value in the default document.
fn default_row(spec: &Spec) -> Option<FieldValue> {
    let leaf = read_path(default_document(), spec.path)
        .cloned()
        .unwrap_or(Value::Null);
    match &spec.kind {
        Kind::Bool => Some(FieldValue::Bool(leaf.as_bool().unwrap_or(false))),
        Kind::Choice(allowed) => {
            let id = choice_view(allowed, &leaf);
            Some(FieldValue::Text(id.unwrap_or_default()))
        }
        Kind::Number { .. } => Some(FieldValue::Number(round_value(
            leaf.as_f64().unwrap_or_default(),
        ))),
        Kind::Text { .. } => Some(FieldValue::Text(leaf.as_str().unwrap_or("").to_string())),
        Kind::ValueList { options, big } => Some(FieldValue::List(list_view(&leaf, *big, options))),
    }
}

/// The checks every write goes through before the table's row is written.
pub fn check(
    spec: &Spec,
    settings: &AppSettings,
    active: LaunchMonitorKind,
    pureplay_active: bool,
) -> Result<(), Refusal> {
    if spec.locked {
        return Err(Refusal::conflict("This is set on the computer."));
    }
    if spec.pureplay_lock && pureplay_active {
        // The same lock the desktop field carries, with the same words.
        return Err(Refusal::conflict(PUREPLAY_LOCK_NOTE));
    }
    if spec.monitor.is_some_and(|kind| kind != active) {
        return Err(Refusal {
            status: 409,
            message: "That setting belongs to another launch monitor.".to_string(),
        });
    }
    if spec.when.is_some_and(|when| !when(settings)) {
        return Err(Refusal {
            status: 409,
            message: "That setting is not offered right now.".to_string(),
        });
    }
    Ok(())
}

/// The validated write: the value the phone sent, coerced to what the
/// settings document stores, or a refusal saying why not.
pub fn validate(spec: &Spec, value: &ActionValue) -> Result<Value, Refusal> {
    if spec.locked {
        return Err(Refusal::conflict("This is set on the computer."));
    }
    match &spec.kind {
        Kind::Bool => value
            .bool
            .map(Value::Bool)
            .ok_or(Refusal::bad("That switch is not a yes or no.")),
        Kind::Choice(allowed) => {
            let text = value
                .text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .ok_or(Refusal::bad("That setting needs a choice from the list."))?;
            let choice = allowed
                .iter()
                .find(|choice| choice.id.eq_ignore_ascii_case(text))
                .ok_or(Refusal::bad("That value is not on the list."))?;
            Ok(match &choice.stored {
                // Whole numbers go as integers: the document stores some of
                // them as i32 and `1.0` would not deserialize into those.
                Stored::Num(n) if n.fract() == 0.0 => json!(*n as i64),
                Stored::Num(n) => json!(n),
                Stored::Text(t) => json!(t),
                Stored::Bool(b) => json!(b),
            })
        }
        Kind::Text { max } => {
            let text = value
                .text
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty() && text.len() <= *max)
                .ok_or(Refusal::bad("That text is not accepted here."))?;
            Ok(json!(text))
        }
        Kind::Number { min, max, .. } => {
            let (min, max) = (*min, *max);
            let number = value
                .number
                .map(round_value)
                .filter(|number| number.is_finite() && (min..=max).contains(number))
                .ok_or(Refusal::bad("That number is outside the range."))?;
            // Whole numbers go as integers: the document stores many of them
            // as u32/i32 and `10.0` would not deserialize into those.
            if number.fract() == 0.0 {
                Ok(json!(number as i64))
            } else {
                Ok(json!(number))
            }
        }
        Kind::ValueList { options, big } => {
            let entries = value
                .list
                .as_ref()
                .ok_or(Refusal::bad("That list is not a list."))?;
            if entries.len() > options.len() {
                return Err(Refusal::bad("That list has more values than there are."));
            }
            let mut seen: Vec<&str> = Vec::new();
            let mut stored = Vec::new();
            for entry in entries {
                let choice = options
                    .iter()
                    .find(|choice| choice.id == entry.id)
                    .ok_or(Refusal::bad("That value is not on the list."))?;
                if seen.contains(&choice.id) {
                    return Err(Refusal::bad("That value is in the list twice."));
                }
                seen.push(choice.id);
                if *big {
                    stored.push(json!({
                        "Id": choice.id,
                        "Big": entry.big.unwrap_or(false),
                    }));
                } else {
                    stored.push(json!(choice.id));
                }
            }
            Ok(Value::Array(stored))
        }
    }
}

use crate::web::actions::Refusal;
use crate::web::dto;

#[cfg(test)]
mod tests {
    use super::*;

    /// The redesign's placement contract, the one the page script renders
    /// from: every row of the table has exactly one place on the pages, every
    /// place names a real row, every nav row and parent names a real page,
    /// every value-list row has its own list page, the main list carries the
    /// ten top-level pages, and no two rows that can be on screen together
    /// share a name on one page (sentence-case names, no colons).
    #[test]
    fn every_spec_row_has_a_place_on_the_page() {
        let layout = layout();
        let specs = specs();
        let page_ids: Vec<&str> = layout.iter().map(|p| p.id).collect();
        let spec_ids: Vec<&str> = specs.iter().map(|s| s.id).collect();

        // The main list: This Phone, the three core pages, then the six
        // computer pages, in that order.
        let list: Vec<&str> = layout
            .iter()
            .filter(|p| !p.list_group.is_empty())
            .map(|p| p.id)
            .collect();
        assert_eq!(
            list,
            vec![
                "this-phone",
                "monitor",
                "simulator",
                "putting",
                "replay",
                "lastshot",
                "home",
                "storage",
                "app",
                "advanced",
            ],
            "the main list carries the ten top-level pages in order"
        );
        for group in ["device", "core", "computer"] {
            assert!(
                layout.iter().any(|p| p.list_group == group),
                "the main list has no {group} group"
            );
        }

        // Every row of the table has exactly one place; every place a row.
        let mut placed: Vec<(&str, &str, &GroupDef)> = Vec::new();
        for page in layout {
            assert!(page_ids.contains(&page.id));
            for g in page.groups {
                for field in g.fields {
                    placed.push((page.id, field, g));
                }
            }
            // A segmented row lives on its page too.
            if !page.segment.is_empty() {
                let host = page
                    .groups
                    .iter()
                    .find(|g| g.fields.contains(&page.segment))
                    .unwrap_or(&page.groups[0]);
                placed.push((page.id, page.segment, host));
            }
        }
        for spec in specs {
            let hits: Vec<&(&str, &str, &GroupDef)> =
                placed.iter().filter(|(_, id, _)| *id == spec.id).collect();
            assert_eq!(
                hits.len(),
                1,
                "the row {} has {} places on the pages",
                spec.id,
                hits.len()
            );
            // A value list draws as a Shown/Hidden list on its own page.
            if matches!(spec.kind, Kind::ValueList { .. }) {
                assert!(
                    hits[0].2.list,
                    "the value list {} is not on a list page",
                    spec.id
                );
            }
        }
        for (page, field, _) in &placed {
            assert!(
                spec_ids.contains(field),
                "the page {page} places the unknown row {field}"
            );
        }

        // Every nav row and parent names a real page; a subpage's parent is
        // a top-level page or itself a subpage (never a subpage's subpage
        // more than one level, which the Back bar could not walk).
        for page in layout {
            if !page.parent.is_empty() {
                assert!(
                    page_ids.contains(&page.parent),
                    "the page {} has the missing parent {}",
                    page.id,
                    page.parent
                );
                let parent = layout.iter().find(|p| p.id == page.parent).unwrap();
                assert!(
                    !parent.list_group.is_empty(),
                    "the page {} hangs under another subpage",
                    page.id
                );
            }
            for g in page.groups {
                for nav in g.navs {
                    assert!(
                        page_ids.contains(&nav.page),
                        "the page {} navs to the missing page {}",
                        page.id,
                        nav.page
                    );
                }
            }
        }

        // Names: sentence case without colons, and no two rows that can be
        // on screen together share a name on one page. Whether two rows can
        // be on screen together is read from the table itself: the monitor
        // condition and the `when` predicate are evaluated over sample
        // settings (every active monitor, the connection modes the
        // conditions ask about), so a pair that never shows together — the
        // two "Model" rows of different units — is allowed to repeat.
        let configs = sample_configs();
        for page in layout {
            let mut names: Vec<(&str, &str, Option<&Spec>)> = Vec::new();
            for g in page.groups {
                for field in g.fields {
                    let spec = specs.iter().find(|s| s.id == *field).unwrap();
                    assert!(
                        !spec.label.contains(':'),
                        "the row {} keeps a colon in its name",
                        spec.id
                    );
                    names.push((spec.label, spec.id, Some(spec)));
                }
                for nav in g.navs {
                    names.push((nav.label, nav.page, None));
                }
            }
            for (i, (name_a, id_a, spec_a)) in names.iter().enumerate() {
                for (name_b, id_b, spec_b) in &names[i + 1..] {
                    if name_a != name_b {
                        continue;
                    }
                    let both = configs
                        .iter()
                        .any(|settings| visible(*spec_a, settings) && visible(*spec_b, settings));
                    if both {
                        panic!(
                            "the page {} shows two rows named {name_a:?} ({id_a}, {id_b})",
                            page.id
                        );
                    }
                }
            }
        }
    }

    /// A row shows when its monitor is the active one (or none) and its
    /// `when` predicate accepts the settings — the read model's own rule.
    fn visible(spec: Option<&Spec>, settings: &AppSettings) -> bool {
        match spec {
            None => true,
            Some(spec) => {
                (spec.monitor.is_none() || spec.monitor == Some(settings.monitors.active_monitor))
                    && spec.when.is_none_or(|when| when(settings))
            }
        }
    }

    /// The settings shapes the row conditions ask about: every active
    /// monitor, and the MLM connection modes the conditions branch on.
    fn sample_configs() -> Vec<AppSettings> {
        use crate::launch_monitor::mlm2pro::ConnectionMode;
        let mut configs = Vec::new();
        for kind in [
            LaunchMonitorKind::Mlm2Pro,
            LaunchMonitorKind::Mlm2xPro,
            LaunchMonitorKind::Sgo,
        ] {
            let mut settings = AppSettings::default();
            settings.monitors.active_monitor = kind;
            configs.push(settings.clone());
            for mode in [
                ConnectionMode::NativeWifi,
                ConnectionMode::Usb,
                ConnectionMode::ThirdPartyBle,
            ] {
                let mut wifi = settings.clone();
                wifi.monitors.mlm2pro.connection_mode = mode;
                configs.push(wifi.clone());
                let mut local = wifi.clone();
                local.monitors.mlm2pro.native_wifi.wifi_mode =
                    crate::launch_monitor::mlm2pro::WifiMode::LocalNetwork;
                configs.push(local);
                let mut direct = wifi;
                direct.monitors.mlm2pro.native_wifi.wifi_mode =
                    crate::launch_monitor::mlm2pro::WifiMode::DirectAp;
                configs.push(direct);
            }
            let mut custom = settings.clone();
            custom.open_connect.simulator = Simulator::Custom;
            configs.push(custom);
        }
        configs
    }

    /// Every leaf of the settings document is a row of the table or an
    /// exclusion with one of the five reasons, and every row's pointer
    /// really exists. Leaves now include the empty arrays, objects and nulls
    /// the old walk could not see (KnownBluetoothIDs was one of them).
    #[test]
    fn every_setting_is_listed_or_excluded() {
        let document = serde_json::to_value(AppSettings::default()).unwrap();
        let mut leaves = Vec::new();
        collect_leaves("", &document, &mut leaves);
        assert!(!leaves.is_empty());
        for leaf in &leaves {
            let listed = specs().iter().any(|spec| under(leaf, spec.path));
            let excluded = EXCLUDED.iter().any(|(prefix, _)| under(leaf, prefix));
            assert!(
                listed || excluded,
                "{leaf} is neither in the table nor in the exclusion list"
            );
        }
        for spec in specs() {
            if spec.unset_ok {
                // The key a fresh file does not have until the user picks
                // one; the row shows the value in force instead.
                continue;
            }
            assert!(
                read_path(&document, spec.path).is_some(),
                "the row {} points at {} which the document does not have",
                spec.id,
                spec.path
            );
        }
        // And no exclusion swallows a row: the table wins where they meet.
        for (prefix, _) in EXCLUDED {
            assert!(
                !specs().iter().any(|spec| under(spec.path, prefix)),
                "{prefix} excludes a listed row"
            );
        }
    }

    /// The exclusion list carries one of the five allowed reasons, and a
    /// prefix that covers more than one leaf is allowed only for the window
    /// places the rule exempts (reason 3's dragged positions).
    /// `Web.StatusApiIntervalMs` is hidden: no phone row (excluded), no desktop
    /// row (the label is gone from the Settings page), key still clamps.
    #[test]
    fn hidden_status_api_interval_has_no_row_but_still_loads_and_clamps() {
        assert!(EXCLUDED
            .iter()
            .any(|(p, _)| *p == "/Web/StatusApiIntervalMs"));
        let src = include_str!("../ui/settings.rs");
        let label = ["Stream ", "interval:"].concat();
        assert!(!src.contains(&label), "desktop row must stay hidden");
        let parsed: crate::settings::WebSettings =
            serde_json::from_str(r#"{ "StatusApiIntervalMs": 5000 }"#).unwrap();
        assert_eq!(parsed.status_api_interval_ms, 1000);
        let json = serde_json::to_string(&parsed).unwrap();
        assert!(json.contains("StatusApiIntervalMs"));
    }

    #[test]
    fn exclusions_carry_an_allowed_reason_and_no_hidden_sections() {
        let document = serde_json::to_value(AppSettings::default()).unwrap();
        let mut leaves = Vec::new();
        collect_leaves("", &document, &mut leaves);
        for (prefix, reason) in EXCLUDED {
            assert!(
                matches!(*reason, R_PATH | R_WEB | R_DRIVER | R_SECRET | R_PC),
                "{prefix} is excluded for {reason:?}, which is not one of the five"
            );
            let covered: Vec<&String> = leaves.iter().filter(|leaf| under(leaf, prefix)).collect();
            assert!(
                !covered.is_empty(),
                "{prefix} excludes nothing the document has"
            );
            // A prefix over several leaves is a window place, or the desktop's
            // own list (the Shot Data bold columns), never a section.
            if covered.len() > 1 {
                assert!(
                    *reason == R_DRIVER
                        || (*reason == R_PC
                            && (*prefix == "/HomePanels/ShotsTable/Bold"
                                || prefix.ends_with("Home"))),
                    "{prefix} covers {} leaves but is not a window place",
                    covered.len()
                );
            }
            // No prefix may hide a whole top section.
            for section in [
                "/ApplicationSettings",
                "/OpenConnect",
                "/LaunchMonitor",
                "/Putting",
                "/Video",
                "/Web",
                "/Monitors",
                "/HomePanels",
            ] {
                assert_ne!(
                    *prefix, section,
                    "{prefix} hides the whole {section} section"
                );
            }
        }
    }

    /// The whole table as one line per leaf, for the report: `path | on the
    /// phone | reason if not`. Run with `--nocapture`.
    #[test]
    fn report_table() {
        let document = serde_json::to_value(AppSettings::default()).unwrap();
        let mut leaves = Vec::new();
        collect_leaves("", &document, &mut leaves);
        leaves.sort();
        for leaf in &leaves {
            if let Some(spec) = specs().iter().find(|spec| under(leaf, spec.path)) {
                println!("{leaf} | yes | {} ({})", spec.id, spec.section);
            } else if let Some((_, reason)) =
                EXCLUDED.iter().find(|(prefix, _)| under(leaf, prefix))
            {
                println!("{leaf} | no | {reason}");
            } else {
                println!("{leaf} | MISSING");
            }
        }
    }

    fn collect_leaves(prefix: &str, value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                for (key, child) in map {
                    let path = if prefix.is_empty() {
                        format!("/{key}")
                    } else {
                        format!("{prefix}/{key}")
                    };
                    collect_leaves(&path, child, out);
                }
            }
            // An empty object or array is a leaf of its own: the walk must
            // see KnownBluetoothIDs, the link caches and the empty lists.
            Value::Object(map) if map.is_empty() => out.push(prefix.to_string()),
            Value::Array(items) if items.is_empty() => out.push(prefix.to_string()),
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    // Pointer form, as `serde_json::pointer` and the table's
                    // paths use it: `/…/Places/0`, not `/…/Places[0]`.
                    collect_leaves(&format!("{prefix}/{index}"), child, out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }

    /// Sensitive values the page must never carry, whatever the scheme:
    /// the read model is generated from the table, so anything not a row is
    /// absent by construction — this pins that down with values that would
    /// be obvious in a response. Locked rows (reason 1) never show their
    /// path's value either.
    #[test]
    fn excluded_values_are_never_sent() {
        let mut settings = AppSettings::default();
        settings.monitors.mlm2pro.native_wifi.wifi_ssid = "SECRETSSID".into();
        settings.monitors.mlm2pro.native_wifi.wifi_phrase = "SECRETPHRASE".into();
        settings.monitors.mlm2pro.known_bluetooth_ids = vec!["AA:BB:CC:DD:EE:FF".into()];
        settings.monitors.mlm2pro.web_api.web_api_code = "WEBTOKEN".into();
        settings.open_connect.gs_pro_ip = "10.9.8.7".into();
        settings.open_connect.gs_pro_exe = "/secret/gspro.exe".into();
        // A remembered path for a choice: the page shows neither this nor
        // the key it lives under.
        settings.open_connect.simulator_slots.gs_pro = Some(crate::settings::RememberedSimulator {
            exe: "/secret/remembered.exe".into(),
            port: 4711,
        });
        settings.launch_monitor.custom_export_path = "/secret/export".into();
        settings.putting.exe_path = "/secret/ball_tracking.exe".into();

        let sections = read_rows(
            &settings,
            LaunchMonitorKind::Mlm2Pro,
            "MLM2PRO",
            false,
            false,
        );
        let serialized = serde_json::to_string(&sections).unwrap();
        for secret in [
            "SECRETSSID",
            "SECRETPHRASE",
            "AA:BB:CC:DD:EE:FF",
            "WEBTOKEN",
            "10.9.8.7",
            "/secret/gspro.exe",
            "/secret/remembered.exe",
            "SimulatorSlots",
            "/secret/export",
            "/secret/ball_tracking.exe",
            "WebApiToken",
            "KnownBluetoothIDs",
            "CustomExportPath",
        ] {
            assert!(
                !serialized.contains(secret),
                "the read model carries {secret:?}: {serialized}"
            );
        }
        // The locked rows are there, without values.
        for id in ["gsProExe", "exportPath", "puttingExePath"] {
            let field = sections
                .iter()
                .flat_map(|section| section.fields.iter())
                .find(|field| field.id == id)
                .unwrap_or_else(|| panic!("{id} is not a row"));
            assert!(field.value.is_none(), "{id} shows a value");
            assert_eq!(field.note, "Set on the computer.");
        }
    }

    #[test]
    fn writes_are_validated_against_the_row() {
        let spec = specs()
            .iter()
            .find(|spec| spec.id == "mlm2xproBarometer")
            .unwrap();
        let ok = ActionValue {
            text: None,
            bool: None,
            number: Some(1013.0),
            list: None,
        };
        assert!(validate(spec, &ok).is_ok());
        for bad in [f64::NAN, 799.0, 1201.0] {
            let value = ActionValue {
                text: None,
                bool: None,
                number: Some(bad),
                list: None,
            };
            assert!(validate(spec, &value).is_err(), "{bad} must be refused");
        }
        let wrong = ActionValue {
            text: None,
            bool: Some(true),
            number: None,
            list: None,
        };
        assert!(validate(spec, &wrong).is_err(), "a switch is not a number");

        let choice = specs().iter().find(|spec| spec.id == "simulator").unwrap();
        // Custom is on the page now, with its address and port rows.
        let custom = ActionValue {
            text: Some("Custom".into()),
            bool: None,
            number: None,
            list: None,
        };
        assert_eq!(validate(choice, &custom).unwrap(), json!("Custom"));
        let nonsense = ActionValue {
            text: Some("NoSuchSim".into()),
            bool: None,
            number: None,
            list: None,
        };
        assert!(
            validate(choice, &nonsense).is_err(),
            "an unknown one is not"
        );
        let gspro = ActionValue {
            text: Some("gspro".into()),
            bool: None,
            number: None,
            list: None,
        };
        assert_eq!(validate(choice, &gspro).unwrap(), json!("GsPro"));

        // The value lists take known ids in order, once each.
        let list_spec = specs()
            .iter()
            .find(|spec| spec.id == "lastShotValues")
            .unwrap();
        let two = ActionValue {
            text: None,
            bool: None,
            number: None,
            list: Some(vec![
                crate::web::actions::ListEntry {
                    id: "Carry".into(),
                    big: Some(true),
                },
                crate::web::actions::ListEntry {
                    id: "Total".into(),
                    big: Some(false),
                },
            ]),
        };
        assert_eq!(
            validate(list_spec, &two).unwrap(),
            json!([{"Id": "Carry", "Big": true}, {"Id": "Total", "Big": false}])
        );
        let twice = ActionValue {
            text: None,
            bool: None,
            number: None,
            list: Some(vec![
                crate::web::actions::ListEntry {
                    id: "Carry".into(),
                    big: None,
                },
                crate::web::actions::ListEntry {
                    id: "Carry".into(),
                    big: None,
                },
            ]),
        };
        assert!(validate(list_spec, &twice).is_err(), "once each");
        let unknown = ActionValue {
            text: None,
            bool: None,
            number: None,
            list: Some(vec![crate::web::actions::ListEntry {
                id: "NoSuchMetric".into(),
                big: None,
            }]),
        };
        assert!(validate(list_spec, &unknown).is_err(), "known ids only");

        // Locked rows refuse every write, with the reason they show.
        let locked = specs().iter().find(|spec| spec.id == "gsProExe").unwrap();
        let err = validate(
            locked,
            &ActionValue {
                text: Some("/tmp/x".into()),
                bool: None,
                number: None,
                list: None,
            },
        )
        .unwrap_err();
        assert_eq!(err.message, "This is set on the computer.");
    }

    /// The tracker frame rate row is a choice: the stored Unlimited
    /// (`UNLIMITED_FPS`) shows as "unlimited" instead of a number above any
    /// sane range, Automatic as "automatic", and a rate the camera reports
    /// still shows as the value in force; a page write lands as the u32.
    #[test]
    fn the_tracker_frame_rate_row_offers_automatic_and_unlimited() {
        let mut settings = AppSettings::default();
        settings.putting.use_native_putting = true;
        let row = |settings: &AppSettings| {
            read_rows(settings, LaunchMonitorKind::Mlm2Pro, "MLM2PRO", true, false)
                .into_iter()
                .flat_map(|section| section.fields)
                .find(|field| field.id == "nativeCameraFps")
                .expect("the row is on the Camera page")
        };
        let field = row(&settings);
        assert_eq!(field.value, Some(FieldValue::Text("automatic".into())));
        settings.putting.native_putting.camera_fps = crate::putting_tracker::UNLIMITED_FPS;
        let field = row(&settings);
        assert_eq!(field.value, Some(FieldValue::Text("unlimited".into())));
        assert_eq!(
            field
                .options
                .iter()
                .map(|option| option.value.as_str())
                .collect::<Vec<_>>(),
            vec!["automatic", "unlimited"]
        );
        // A rate the camera reports stays visible as the value in force.
        settings.putting.native_putting.camera_fps = 120;
        let field = row(&settings);
        assert_eq!(field.value, Some(FieldValue::Number(120.0)));
        // The page writes a choice id; it lands as the stored u32.
        let spec = specs()
            .iter()
            .find(|spec| spec.id == "nativeCameraFps")
            .expect("the row");
        let value = validate(
            spec,
            &ActionValue {
                text: Some("unlimited".into()),
                bool: None,
                number: None,
                list: None,
            },
        )
        .expect("unlimited is on the list");
        assert_eq!(value, json!(crate::putting_tracker::UNLIMITED_FPS as i64));
        let written =
            crate::settings::write_path(&settings, spec.path, &value).expect("the leaf exists");
        assert_eq!(
            written.putting.native_putting.camera_fps,
            crate::putting_tracker::UNLIMITED_FPS
        );
    }

    #[test]
    fn rows_follow_their_monitor_and_condition() {
        let mut settings = AppSettings::default();
        let kind = LaunchMonitorKind::Mlm2Pro;
        let rows = read_rows(&settings, kind, "MLM2PRO", true, false);
        let monitor = rows.iter().find(|section| section.id == "monitor").unwrap();
        let ids: Vec<&str> = monitor
            .fields
            .iter()
            .map(|field| field.id.as_str())
            .collect();
        assert!(ids.contains(&"mlm2proBall"));
        assert!(
            !ids.contains(&"mlm2proTracking"),
            "Tracking Mode needs Wi-Fi or USB"
        );
        settings.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::Usb;
        let rows = read_rows(&settings, kind, "MLM2PRO", true, false);
        let ids: Vec<&str> = rows
            .iter()
            .find(|section| section.id == "monitor")
            .unwrap()
            .fields
            .iter()
            .map(|field| field.id.as_str())
            .collect();
        assert!(
            ids.contains(&"mlm2proTracking"),
            "Tracking Mode is offered for USB too"
        );
        settings.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::NativeWifi;
        let rows = read_rows(&settings, kind, "MLM2PRO", true, false);
        let ids: Vec<&str> = rows
            .iter()
            .find(|section| section.id == "monitor")
            .unwrap()
            .fields
            .iter()
            .map(|field| field.id.as_str())
            .collect();
        assert!(ids.contains(&"mlm2proTracking"));
        // The square driver's rows do not appear for an MLM unit.
        assert!(!ids.contains(&"sgoSpin"));
    }

    /// The seven rows that were once thought MLM2PRO-only follow what each
    /// unit's own desktop page offers. The MLM2XPRO has all seven: the Shot
    /// Videos section (download, gate, level sensor, live video quality) and
    /// the Alignment window's centre line in Wi-Fi and USB mode, the replay
    /// opening and the shot zip on pages every unit has. Bluetooth carries
    /// no video, so the XPRO's video rows are hidden there; Square Golf
    /// has none of them.
    #[test]
    fn the_video_and_alignment_rows_follow_each_units_desktop_page() {
        use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as XMode;
        const SEVEN: [&str; 7] = [
            "alignmentGate",
            "alignmentOverlay",
            "autoResumeTilt",
            "autoDownloadVideos",
            "saveImpactZip",
            "autoOpenReplay",
            "reduceLiveVideo",
        ];
        let shown = |settings: &AppSettings| -> Vec<&'static str> {
            let specs = build();
            SEVEN
                .iter()
                .copied()
                .filter(|id| {
                    let spec = specs.iter().find(|s| s.id == *id).unwrap();
                    visible(Some(spec), settings)
                })
                .collect()
        };

        let mut xpro = AppSettings::default();
        xpro.monitors.active_monitor = LaunchMonitorKind::Mlm2xPro;
        for mode in [XMode::Wifi, XMode::Usb] {
            xpro.monitors.mlm2xpro.connection_mode = mode;
            assert_eq!(shown(&xpro), SEVEN, "the XPRO over {mode:?} has all seven");
        }
        xpro.monitors.mlm2xpro.connection_mode = XMode::Bluetooth;
        assert_eq!(
            shown(&xpro),
            ["saveImpactZip", "autoOpenReplay"],
            "over Bluetooth the XPRO keeps only the two rows its desktop shows"
        );

        let mut pro = AppSettings::default();
        pro.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
        pro.monitors.mlm2pro.connection_mode = crate::launch_monitor::mlm2pro::ConnectionMode::Usb;
        assert_eq!(shown(&pro), SEVEN, "the MLM2PRO over USB has all seven");
        pro.monitors.mlm2pro.connection_mode =
            crate::launch_monitor::mlm2pro::ConnectionMode::ThirdPartyBle;
        assert_eq!(
            shown(&pro),
            [
                "autoDownloadVideos",
                "saveImpactZip",
                "autoOpenReplay",
                "reduceLiveVideo"
            ],
            "the MLM2PRO's Shot Videos section stays (folded) over Bluetooth"
        );

        let mut sgo = AppSettings::default();
        sgo.monitors.active_monitor = LaunchMonitorKind::Sgo;
        assert!(shown(&sgo).is_empty(), "Square Golf has none of the seven");
    }

    /// The Alignment page is reachable from the Launch Monitor page.
    #[test]
    fn the_alignment_page_has_a_link_from_the_monitor_page() {
        let monitor = LAYOUT.iter().find(|p| p.id == "monitor").unwrap();
        assert!(
            monitor
                .groups
                .iter()
                .flat_map(|g| g.navs)
                .any(|n| n.page == "monitor-alignment"),
            "no row on the Launch Monitor page opens the Alignment page"
        );
    }

    #[test]
    fn the_pureplay_lock_row_shows_its_reason_and_refuses_writes() {
        let settings = AppSettings::default();
        let kind = LaunchMonitorKind::Mlm2Pro;
        let spec = specs()
            .iter()
            .find(|spec| spec.id == "nativeSpeedMultiplier")
            .expect("the row exists");

        // At rest the row is an ordinary one: a value, the normal note, and
        // a write that passes the condition check.
        let row = |pureplay: bool| {
            read_rows(&settings, kind, "MLM2PRO", true, pureplay)
                .iter()
                .find(|section| section.id == "putting")
                .unwrap()
                .fields
                .iter()
                .find(|field| field.id == "nativeSpeedMultiplier")
                .unwrap()
                .clone()
        };
        let at_rest = row(false);
        assert!(at_rest.value.is_some(), "the row shows its value at rest");
        assert_ne!(at_rest.note, PUREPLAY_LOCK_NOTE);
        assert!(at_rest.default.is_some());
        check(spec, &settings, kind, false).unwrap();

        // While a Pureplay simulator is active the row is locked: no value,
        // the lock's reason as the note, no restore default, and the write
        // refused with the very same words the desktop note carries.
        let locked = row(true);
        assert!(locked.value.is_none(), "the locked row shows no value");
        assert_eq!(locked.note, PUREPLAY_LOCK_NOTE);
        assert!(locked.default.is_none(), "no restore default while locked");
        let err = check(spec, &settings, kind, true).unwrap_err();
        assert_eq!(err.message, PUREPLAY_LOCK_NOTE);

        // The lock never changes the saved value.
        assert!((settings.putting.native_putting.speed_multiplier - 1.0).abs() < f32::EPSILON);
    }

    /// The restore defaults come from the default document and match the row
    /// kinds; the value lists carry the default picks.
    #[test]
    fn restore_defaults_are_the_default_document() {
        let sections = read_rows(
            &AppSettings::default(),
            LaunchMonitorKind::Mlm2Pro,
            "M",
            true,
            false,
        );
        let field = sections
            .iter()
            .flat_map(|section| section.fields.iter())
            .find(|field| field.id == "lastShotLoops")
            .unwrap();
        // The default is 1 play, whose choice id is "1"; endless stays a
        // choice, never the default.
        assert_eq!(field.default, Some(FieldValue::Text("1".into())));
        let values = sections
            .iter()
            .flat_map(|section| section.fields.iter())
            .find(|field| field.id == "lastShotValues")
            .unwrap();
        match &values.default {
            Some(FieldValue::List(list)) => {
                assert_eq!(list.len(), 12);
                assert!(list[0].big);
            }
            other => panic!("a value list default is missing: {other:?}"),
        }
        // A write-only row has no restore: its current value never comes back.
        let password = sections
            .iter()
            .flat_map(|section| section.fields.iter())
            .find(|field| field.id == "mlm2proWifiPassword")
            .unwrap();
        assert_eq!(password.default, None);
    }

    /// The update channel row: no pick shows the channel in force (the
    /// build's own), a pick shows itself, and the row carries no restore
    /// default — un-picking is not a write the page can make.
    #[test]
    fn the_update_channel_row_shows_the_channel_in_force() {
        use crate::settings::UpdateChannel;
        let field_of = |settings: &AppSettings| {
            read_rows(settings, LaunchMonitorKind::Mlm2Pro, "M", true, false)
                .iter()
                .flat_map(|section| section.fields.iter())
                .find(|field| field.id == "updateChannel")
                .cloned()
                .expect("the channel row")
        };
        let effective = AppSettings::default()
            .application_settings
            .effective_update_channel();
        // No pick: the channel in force shows.
        let field = field_of(&AppSettings::default());
        assert_eq!(
            field.value,
            Some(FieldValue::Text(effective.name().to_string()))
        );
        assert_eq!(field.default, None, "un-picking is not a write");
        // A pick shows itself, whatever the build is.
        let mut settings = AppSettings::default();
        settings.application_settings.update_channel = Some(UpdateChannel::Stable);
        assert_eq!(
            field_of(&settings).value,
            Some(FieldValue::Text("Stable".into()))
        );
        settings.application_settings.update_channel = Some(UpdateChannel::Preview);
        assert_eq!(
            field_of(&settings).value,
            Some(FieldValue::Text("Preview".into()))
        );
        // The choices are the two channels, and the write takes their names.
        let spec = specs()
            .iter()
            .find(|spec| spec.id == "updateChannel")
            .unwrap();
        let ids: Vec<&str> = match &spec.kind {
            Kind::Choice(choices) => choices.iter().map(|choice| choice.id).collect(),
            other => panic!("not a choice: {other:?}"),
        };
        assert_eq!(ids, ["Preview", "Stable"]);
        let write = ActionValue {
            text: Some("Stable".into()),
            bool: None,
            number: None,
            list: None,
        };
        assert_eq!(validate(spec, &write).unwrap(), json!("Stable"));
    }

    /// The startup update check has a phone row next to the channel.
    #[test]
    fn the_auto_check_updates_row_is_a_bool_in_the_application_section() {
        let row = specs().iter().find(|s| s.id == "autoCheckUpdates").unwrap();
        assert_eq!(row.path, "/ApplicationSettings/AutoCheckUpdates");
        assert_eq!(row.section, "application");
        assert!(matches!(row.kind, Kind::Bool));
        assert!(row.monitor.is_none() && row.when.is_none());
    }

    /// One shared USB bridge row for both units, offered on macOS only.
    #[test]
    fn the_usb_bridge_row_follows_the_desktop() {
        let row = specs().iter().find(|s| s.id == "mlm2proUsbBridge").unwrap();
        assert_eq!(row.path, "/Monitors/Mlm2Pro/UsbBridge");
        assert!(row.monitor.is_none(), "one row for both units");
        assert!(row.when.is_some());
        assert!(specs().iter().all(|s| s.id != "mlm2xproUsbBridge"));
        for unit in [LaunchMonitorKind::Mlm2Pro, LaunchMonitorKind::Mlm2xPro] {
            assert!(usb_bridge_offered_on(true, unit), "{unit:?} on macOS");
            assert!(!usb_bridge_offered_on(false, unit), "{unit:?} elsewhere");
        }
        assert!(!usb_bridge_offered_on(true, LaunchMonitorKind::Sgo));
        // Through the read model on this PC: shown exactly when macOS.
        for unit in [LaunchMonitorKind::Mlm2Pro, LaunchMonitorKind::Mlm2xPro] {
            let mut settings = AppSettings::default();
            settings.monitors.active_monitor = unit;
            assert_eq!(
                (row.when.unwrap())(&settings),
                cfg!(target_os = "macos"),
                "{unit:?}"
            );
        }
    }

    #[test]
    fn the_putting_section_and_page_are_named_webcam_putting() {
        assert_eq!(
            SECTIONS
                .iter()
                .find(|(id, _)| *id == "putting")
                .map(|(_, t)| *t),
            Some("Webcam Putting")
        );
        let page = layout().iter().find(|p| p.id == "putting").unwrap();
        assert_eq!(page.title, "Webcam Putting");
        assert!(specs().iter().any(|s| s.id == "mlm2xproTracking"
            && s.path == "/Monitors/Mlm2xPro/TrackingMode"
            && s.monitor == Some(LaunchMonitorKind::Mlm2xPro)));
    }
}
