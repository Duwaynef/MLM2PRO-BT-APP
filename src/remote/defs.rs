//! Data-driven simulator definitions for the hotkey remote.
//!
//! One self-contained entry per simulator: its id, label, how it is detected
//! from [`Simulator`](crate::settings::Simulator) and
//! [`FoundSimulator`](crate::open_connect::FoundSimulator), the source of
//! its keys with the date the source was read, and its groups and buttons
//! (action id, label, icon, key + modifiers, hold default, default size,
//! template membership). Adding a simulator = adding one entry here plus its
//! mapping in [`SimDef::for_simulator`] / [`SimDef::for_found`]; the
//! completeness tests below fail when a mapping, an icon or a key is missing.
//!
//! **Keys are never invented.** Every key comes from the source named in the
//! entry:
//! - GSPro: the official keyboard-shortcuts page (gitbook).
//! - Pureplay: the official help-centre keyboard-shortcuts article.
//! - MaxBogey: the user guide (Word document) linked from the download page.
//! - Muni Golf: a community post listing the bindings — **unverified**, the
//!   entry carries `verified: false`.
//! - Infinite Tees: publishes no keyboard shortcuts, so its buttons exist
//!   with empty keys; tapping one is refused with a reason.
//!
//! What a source does not document is left out rather than guessed: help
//! overlays (GSPro TAB, Pureplay Tab, MaxBogey `?`), mouse-only controls and
//! editor-only shortcuts are not cards.

use crate::open_connect::FoundSimulator;
use crate::settings::Simulator;

use super::cards::{CardSize, HoldMode};
use super::keys::{KeyCombo, KeyTok, Mod};

/// The built-in layout templates. A built-in layout is one template resolved
/// against one simulator's definition; its stored id is the pair, as
/// `"<template>/<simulator>"` (e.g. `general/gspro`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Template {
    /// Every button the simulator publishes, in its groups' order.
    General,
    /// The putting-green subset (green reading, aim, putter, the shot on
    /// the green).
    Putting,
    /// The few essentials that work everywhere (mulligan, fast forward,
    /// scorecard, hide UI, the shot button).
    Minimal,
}

impl Template {
    pub const ALL: [Self; 3] = [Self::General, Self::Putting, Self::Minimal];

    pub fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Putting => "putting",
            Self::Minimal => "minimal",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General golf",
            Self::Putting => "Putting",
            Self::Minimal => "Minimal",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id().eq_ignore_ascii_case(text.trim()))
    }
}

/// The built-in icons a button may use. Part 2/3 draws them; the core only
/// guarantees the ids exist and the definitions stay inside the list.
pub const ICONS: &[&str] = &[
    "aim_down",
    "aim_left",
    "aim_point",
    "aim_reset",
    "aim_right",
    "aim_up",
    "cam_to_ball",
    "camera_address",
    "camera_behind",
    "camera_green",
    "camera_overhead",
    "club_down",
    "club_up",
    "contours",
    "fast_forward",
    "first_person",
    "fly_to_aim",
    "flyover",
    "free_camera",
    "fullscreen",
    "green_grid",
    "heat_map",
    "hide_ui",
    "hit_shot",
    "look_target",
    "mulligan",
    "putter",
    "rangefinder",
    "rearm",
    "replay",
    "scorecard",
    "shot_preview",
    "skip",
    "skip_flyover",
    "switch_hand",
    "tee_mode",
    "trails",
    "unplayable",
    "weather",
];

/// The colour token a built-in icon carries by default: the mockup tints
/// the putter green, the mulligan orange and the reset aim with the accent;
/// everything else carries the theme's normal text colour.
pub fn default_color(icon: &str) -> super::cards::CardColor {
    match icon {
        "putter" => super::cards::CardColor::Ok,
        "mulligan" => super::cards::CardColor::Warn,
        "aim_reset" => super::cards::CardColor::Accent,
        _ => super::cards::CardColor::None,
    }
}

/// The hold a button defaults to. `SendAfter` is never a definition default:
/// it is a user choice on top of the built-in (the engine validates it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HoldDefault {
    #[default]
    Off,
    /// The key stays down while the card is held (the aim arrows: a tap is
    /// one step, a hold keeps moving).
    KeepDown,
}

impl HoldDefault {
    pub fn hold_mode(self) -> HoldMode {
        match self {
            Self::Off => HoldMode::Off,
            Self::KeepDown => HoldMode::KeepDown,
        }
    }
}

/// One button of one simulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonDef {
    /// Stable action id, shared across simulators where the function is the
    /// same (a custom layout cloned from one simulator keeps working on
    /// another when the action exists there).
    pub action: &'static str,
    pub label: &'static str,
    /// An id from [`ICONS`].
    pub icon: &'static str,
    /// The documented key, or `None` when the simulator publishes none
    /// (Infinite Tees). Never guessed.
    pub key: Option<KeyCombo>,
    pub hold_default: HoldDefault,
    pub default_size: CardSize,
    /// The non-General templates this button belongs to. General contains
    /// every button.
    pub templates: &'static [Template],
}

impl ButtonDef {
    pub fn in_template(&self, template: Template) -> bool {
        template == Template::General || self.templates.contains(&template)
    }
}

/// One group of buttons (a row band on the card grid).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupDef {
    pub id: &'static str,
    pub label: &'static str,
    pub buttons: &'static [ButtonDef],
}

/// One simulator's definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimDef {
    /// Stable id: `gspro`, `pureplay`, `maxbogey`, `munigolf`,
    /// `infinitetees`, `generic`.
    pub id: &'static str,
    pub label: &'static str,
    /// Where the keys come from; empty when the simulator publishes none.
    pub source_url: &'static str,
    /// The date the source was read (YYYY-MM-DD).
    pub source_date: &'static str,
    /// False when the source is a community list, not the vendor's own
    /// documentation (Muni Golf). The UI shows this as "unverified".
    pub verified: bool,
    pub groups: &'static [GroupDef],
    /// Reserved per-simulator flag: a game that turns out to need synthetic
    /// auto-repeat for its held keys. The engine never sends repeats today;
    /// the flag is here so a future one does not need a data change. Off
    /// everywhere.
    pub auto_repeat: bool,
}

impl SimDef {
    /// Every button of every group, in order.
    pub fn buttons(&self) -> impl Iterator<Item = &ButtonDef> {
        self.groups.iter().flat_map(|g| g.buttons.iter())
    }

    /// The buttons of one template, grouped, in definition order.
    pub fn buttons_for(&self, template: Template) -> Vec<(&GroupDef, Vec<&ButtonDef>)> {
        self.groups
            .iter()
            .map(|g| {
                (
                    g,
                    g.buttons
                        .iter()
                        .filter(|b| b.in_template(template))
                        .collect::<Vec<&ButtonDef>>(),
                )
            })
            .filter(|(_, buttons)| !buttons.is_empty())
            .collect()
    }

    /// The definition for a simulator choice. Auto and Custom have no
    /// simulator of their own: they map to the generic definition, and the
    /// runtime refines it from what the search actually found
    /// ([`Self::for_found`]).
    pub fn for_simulator(choice: Simulator) -> &'static SimDef {
        match choice {
            Simulator::GsPro => gspro(),
            Simulator::InfiniteTees => infinite_tees(),
            Simulator::MuniGolf => muni_golf(),
            Simulator::MaxBogey => maxbogey(),
            Simulator::PureplayConnect | Simulator::PureplayOpenConnect => pureplay(),
            Simulator::Auto | Simulator::Custom => generic(),
        }
    }

    /// The definition for what the search found (or connected to). The
    /// unnamed listener and the built-in tester map to the generic
    /// definition: the remote never assumes which simulator a generic
    /// listener is, so it publishes no buttons rather than guessing GSPro's.
    pub fn for_found(found: FoundSimulator) -> &'static SimDef {
        match found {
            FoundSimulator::GsPro => gspro(),
            FoundSimulator::InfiniteTees => infinite_tees(),
            FoundSimulator::MuniGolf => muni_golf(),
            FoundSimulator::MaxBogey => maxbogey(),
            FoundSimulator::PureplayConnect | FoundSimulator::PureplayOpenConnect => pureplay(),
            FoundSimulator::Generic | FoundSimulator::Tester => generic(),
        }
    }

    /// The definition by stored id.
    pub fn by_id(id: &str) -> Option<&'static SimDef> {
        SIM_DEFS.iter().find(|d| d.id == id).copied()
    }
}

/// Every definition, in the order the UI offers them.
pub const SIM_DEFS: &[&SimDef] = &[&GS_PRO, &PUREPLAY, &MAXBOGEY, &MUNI_GOLF, &INFINITE_TEES, &GENERIC];

pub fn gspro() -> &'static SimDef {
    &GS_PRO
}
pub fn pureplay() -> &'static SimDef {
    &PUREPLAY
}
pub fn maxbogey() -> &'static SimDef {
    &MAXBOGEY
}
pub fn muni_golf() -> &'static SimDef {
    &MUNI_GOLF
}
pub fn infinite_tees() -> &'static SimDef {
    &INFINITE_TEES
}
pub fn generic() -> &'static SimDef {
    &GENERIC
}

// Key constructors: const, and only the allow-listed tokens.
const fn k(key: KeyTok) -> Option<KeyCombo> {
    Some(KeyCombo { mods: [None, None, None], key })
}
const fn ctrl(key: KeyTok) -> Option<KeyCombo> {
    Some(KeyCombo { mods: [Some(Mod::Control), None, None], key })
}

static GS_PRO: SimDef = SimDef {
    id: "gspro",
    label: "GSPro",
    source_url: "https://gspro.gitbook.io/gspro-knowledge-base/in-game-information/keyboard-shortcuts",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    groups: &[
        GroupDef {
            id: "clubs",
            label: "Clubs",
            buttons: &[
                ButtonDef { action: "club_up", label: "Club up", icon: "club_up", key: k(KeyTok::I), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "club_down", label: "Club down", icon: "club_down", key: k(KeyTok::K), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "putter", label: "Putter", icon: "putter", key: k(KeyTok::U), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
            ],
        },
        GroupDef {
            id: "shot",
            label: "Shot",
            buttons: &[
                // "Control + M: Mulligan ... press Control and M together".
                ButtonDef { action: "mulligan", label: "Mulligan", icon: "mulligan", key: ctrl(KeyTok::M), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                // "Spacebar: Fast forward. Holding the spacebar will speed
                // up the ball flight/roll" — a hold, so KeepDown by default.
                ButtonDef { action: "fast_forward", label: "Fast forward", icon: "fast_forward", key: k(KeyTok::Space), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Minimal] },
            ],
        },
        GroupDef {
            id: "view",
            label: "View",
            buttons: &[
                ButtonDef { action: "flyover", label: "Flyover", icon: "flyover", key: k(KeyTok::O), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "heat_map", label: "Heat map", icon: "heat_map", key: k(KeyTok::Y), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "green_grid", label: "Green grid", icon: "green_grid", key: k(KeyTok::G), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "rangefinder", label: "Rangefinder", icon: "rangefinder", key: k(KeyTok::R), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "menus",
            label: "Menus",
            buttons: &[
                ButtonDef { action: "scorecard", label: "Scorecard", icon: "scorecard", key: k(KeyTok::T), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "hide_ui", label: "Hide UI", icon: "hide_ui", key: k(KeyTok::H), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
            ],
        },
        GroupDef {
            id: "aim",
            label: "Aim",
            buttons: &[
                // "Left Arrow: Aim Left ... Holding the spacebar" style keys:
                // the aim arrows move the aim point; the design keeps them
                // held so a tap is one step and a hold keeps moving.
                ButtonDef { action: "aim_left", label: "Aim left", icon: "aim_left", key: k(KeyTok::Left), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_right", label: "Aim right", icon: "aim_right", key: k(KeyTok::Right), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_up", label: "Aim forward", icon: "aim_up", key: k(KeyTok::Up), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_down", label: "Aim back", icon: "aim_down", key: k(KeyTok::Down), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_reset", label: "Reset aim", icon: "aim_reset", key: k(KeyTok::A), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
            ],
        },
    ],
};

static PUREPLAY: SimDef = SimDef {
    id: "pureplay",
    label: "Pureplay",
    source_url: "https://support.pureplaygolf.com/hc/en-us/articles/18272069758351-Keyboard-shortcuts",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    groups: &[
        GroupDef {
            id: "clubs",
            label: "Clubs",
            buttons: &[
                ButtonDef { action: "club_up", label: "Club up", icon: "club_up", key: k(KeyTok::I), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "club_down", label: "Club down", icon: "club_down", key: k(KeyTok::K), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "putter", label: "Select putter", icon: "putter", key: k(KeyTok::U), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
            ],
        },
        GroupDef {
            id: "shot",
            label: "Shot",
            buttons: &[
                ButtonDef { action: "fast_forward", label: "Fast forward", icon: "fast_forward", key: k(KeyTok::Space), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "mulligan", label: "Mulligan", icon: "mulligan", key: ctrl(KeyTok::M), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "skip", label: "Skip", icon: "skip", key: k(KeyTok::F7), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "camera",
            label: "Camera",
            buttons: &[
                ButtonDef { action: "aim_point", label: "Aim point", icon: "aim_point", key: k(KeyTok::F3), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "cam_to_ball", label: "Camera to ball", icon: "cam_to_ball", key: k(KeyTok::Num6), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "fly_to_aim", label: "Fly to aim point", icon: "fly_to_aim", key: k(KeyTok::J), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "first_person", label: "First person", icon: "first_person", key: k(KeyTok::F6), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "view",
            label: "View",
            buttons: &[
                ButtonDef { action: "flyover", label: "Flyover", icon: "flyover", key: k(KeyTok::O), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "heat_map", label: "Heat map", icon: "heat_map", key: k(KeyTok::Y), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "green_grid", label: "Green grid", icon: "green_grid", key: k(KeyTok::G), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "contours", label: "Green contours", icon: "contours", key: k(KeyTok::E), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "trails", label: "Ball trails", icon: "trails", key: k(KeyTok::F1), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "weather", label: "Weather", icon: "weather", key: k(KeyTok::L), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "menus",
            label: "Menus",
            buttons: &[
                ButtonDef { action: "scorecard", label: "Scorecard", icon: "scorecard", key: k(KeyTok::T), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "hide_ui", label: "Hide HUD", icon: "hide_ui", key: k(KeyTok::H), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
            ],
        },
        GroupDef {
            id: "aim",
            label: "Aim",
            buttons: &[
                ButtonDef { action: "aim_reset", label: "Reset aim", icon: "aim_reset", key: k(KeyTok::A), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
            ],
        },
        GroupDef {
            id: "other",
            label: "Other",
            buttons: &[
                ButtonDef { action: "switch_hand", label: "Switch hand", icon: "switch_hand", key: k(KeyTok::N), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "fullscreen", label: "Full screen", icon: "fullscreen", key: k(KeyTok::F11), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        // Left out, on purpose: Tab (the hotkey overlay), X (push to talk),
        // F (FPS toggle), numpad minus (mute), the arrow keys (the article
        // lists them only as "Move", with no direction published).
    ],
};

static MAXBOGEY: SimDef = SimDef {
    id: "maxbogey",
    label: "MaxBogey",
    source_url: "https://karlmagnusnokling.no/maxbogey-sim/wp-content/uploads/maxbogey-sim/MaxBogey-User-Guide.docx",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    groups: &[
        GroupDef {
            id: "shot",
            label: "Shot",
            buttons: &[
                // "Space — Hit the shot (or putt on the green)".
                ButtonDef { action: "hit_shot", label: "Hit shot", icon: "hit_shot", key: k(KeyTok::Space), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Minimal, Template::Putting] },
                ButtonDef { action: "mulligan", label: "Mulligan", icon: "mulligan", key: k(KeyTok::M), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "unplayable", label: "Unplayable", icon: "unplayable", key: k(KeyTok::U), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "camera",
            label: "Camera",
            buttons: &[
                // "1 2 3 4 — Camera: address, behind, green, overhead".
                ButtonDef { action: "camera_address", label: "Address view", icon: "camera_address", key: k(KeyTok::Num1), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "camera_behind", label: "Behind view", icon: "camera_behind", key: k(KeyTok::Num2), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "camera_green", label: "Green view", icon: "camera_green", key: k(KeyTok::Num3), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "camera_overhead", label: "Overhead view", icon: "camera_overhead", key: k(KeyTok::Num4), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                // The guide groups "← / → · T · R — Games: aim · look at the
                // target · replay": the arrows aim, T looks at the target,
                // R replays.
                ButtonDef { action: "look_target", label: "Look at target", icon: "look_target", key: k(KeyTok::T), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "replay", label: "Replay", icon: "replay", key: k(KeyTok::R), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "aim",
            label: "Aim",
            buttons: &[
                ButtonDef { action: "aim_left", label: "Aim left", icon: "aim_left", key: k(KeyTok::Left), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_right", label: "Aim right", icon: "aim_right", key: k(KeyTok::Right), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
            ],
        },
        GroupDef {
            id: "view",
            label: "View",
            buttons: &[
                // "H — Hide or show every panel", "F11 — Full screen".
                ButtonDef { action: "hide_ui", label: "Hide panels", icon: "hide_ui", key: k(KeyTok::H), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "fullscreen", label: "Full screen", icon: "fullscreen", key: k(KeyTok::F11), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "monitor",
            label: "Launch monitor",
            buttons: &[
                // "K — Re-arm the launch monitor".
                ButtonDef { action: "rearm", label: "Re-arm monitor", icon: "rearm", key: k(KeyTok::K), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        // Left out, on purpose: Esc (close a window/sheet/menu), W A S D and
        // Q/E (walk the camera), Ctrl+Z/Y/S (course editor), ? (the shortcut
        // list) and the mouse controls (drag, wheel, double-click).
    ],
};

static MUNI_GOLF: SimDef = SimDef {
    id: "munigolf",
    label: "Muni Golf",
    // A community post listing the bindings, not the vendor's own docs.
    source_url: "https://golfsimulatorforum.com/forum/golf-simulator-brands-and-types/general-and-unlisted/419461-muni-golf-sim-software",
    source_date: "2026-12-19",
    verified: false,
    auto_repeat: false,
    groups: &[
        GroupDef {
            id: "clubs",
            label: "Clubs",
            buttons: &[
                ButtonDef { action: "club_up", label: "Club up", icon: "club_up", key: k(KeyTok::I), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "club_down", label: "Club down", icon: "club_down", key: k(KeyTok::K), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "shot",
            label: "Shot",
            buttons: &[
                // "Hold Space: speed up the ball flight".
                ButtonDef { action: "fast_forward", label: "Fast forward", icon: "fast_forward", key: k(KeyTok::Space), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "mulligan", label: "Mulligan", icon: "mulligan", key: k(KeyTok::M), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "shot_preview", label: "Shot preview", icon: "shot_preview", key: k(KeyTok::P), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "replay", label: "Shot replay", icon: "replay", key: k(KeyTok::V), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "view",
            label: "View",
            buttons: &[
                ButtonDef { action: "heat_map", label: "Slope heat map", icon: "heat_map", key: k(KeyTok::G), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "flyover", label: "Hole flyover", icon: "flyover", key: k(KeyTok::H), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "free_camera", label: "Free camera", icon: "free_camera", key: k(KeyTok::F), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "menus",
            label: "Menus",
            buttons: &[
                ButtonDef { action: "scorecard", label: "Scorecard", icon: "scorecard", key: k(KeyTok::S), hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "tee_mode", label: "Tee move mode", icon: "tee_mode", key: k(KeyTok::T), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "aim",
            label: "Aim",
            buttons: &[
                ButtonDef { action: "aim_left", label: "Aim left", icon: "aim_left", key: k(KeyTok::Left), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_right", label: "Aim right", icon: "aim_right", key: k(KeyTok::Right), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_up", label: "Aim further", icon: "aim_up", key: k(KeyTok::Up), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_down", label: "Aim shorter", icon: "aim_down", key: k(KeyTok::Down), hold_default: HoldDefault::KeepDown, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_reset", label: "Reset aim", icon: "aim_reset", key: k(KeyTok::R), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
            ],
        },
        GroupDef {
            id: "other",
            label: "Other",
            buttons: &[
                ButtonDef { action: "skip_flyover", label: "Skip flyover", icon: "skip_flyover", key: k(KeyTok::Enter), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "fullscreen", label: "Full screen", icon: "fullscreen", key: k(KeyTok::F11), hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        // Left out, on purpose: Tab (camera switch), the player-switch
        // keys (period, comma), W A S D (free-fly camera) and the mouse
        // map controls. The whole entry is unverified (community list).
    ],
};

static INFINITE_TEES: SimDef = SimDef {
    id: "infinitetees",
    label: "Infinite Tees",
    // Infinite Tees publishes no keyboard shortcuts. The buttons mirror the
    // GSPro shape with empty keys so the cards exist and the refusal says
    // what is missing; nothing is guessed.
    source_url: "",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    groups: &[
        GroupDef {
            id: "clubs",
            label: "Clubs",
            buttons: &[
                ButtonDef { action: "club_up", label: "Club up", icon: "club_up", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "club_down", label: "Club down", icon: "club_down", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "putter", label: "Putter", icon: "putter", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
            ],
        },
        GroupDef {
            id: "shot",
            label: "Shot",
            buttons: &[
                ButtonDef { action: "mulligan", label: "Mulligan", icon: "mulligan", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "fast_forward", label: "Fast forward", icon: "fast_forward", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
            ],
        },
        GroupDef {
            id: "view",
            label: "View",
            buttons: &[
                ButtonDef { action: "flyover", label: "Flyover", icon: "flyover", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
                ButtonDef { action: "heat_map", label: "Heat map", icon: "heat_map", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "green_grid", label: "Green grid", icon: "green_grid", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
                ButtonDef { action: "rangefinder", label: "Rangefinder", icon: "rangefinder", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[] },
            ],
        },
        GroupDef {
            id: "menus",
            label: "Menus",
            buttons: &[
                ButtonDef { action: "scorecard", label: "Scorecard", icon: "scorecard", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
                ButtonDef { action: "hide_ui", label: "Hide UI", icon: "hide_ui", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Minimal] },
            ],
        },
        GroupDef {
            id: "aim",
            label: "Aim",
            buttons: &[
                ButtonDef { action: "aim_left", label: "Aim left", icon: "aim_left", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_right", label: "Aim right", icon: "aim_right", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_up", label: "Aim forward", icon: "aim_up", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_down", label: "Aim back", icon: "aim_down", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Wide, templates: &[Template::Putting] },
                ButtonDef { action: "aim_reset", label: "Reset aim", icon: "aim_reset", key: None, hold_default: HoldDefault::Off, default_size: CardSize::Small, templates: &[Template::Putting] },
            ],
        },
    ],
};

static GENERIC: SimDef = SimDef {
    id: "generic",
    label: "Generic simulator",
    source_url: "",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    // The unnamed listener and the built-in tester: no buttons rather than
    // a guess at which simulator it is.
    groups: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Every simulator choice and every found listener maps to a definition:
    /// the named ones to their own entry, Auto/Custom/Generic/Tester to the
    /// generic one. Adding a variant without a mapping fails here.
    #[test]
    fn every_simulator_and_found_maps_to_an_entry_or_generic() {
        for choice in Simulator::ALL {
            let def = SimDef::for_simulator(choice);
            assert!(SIM_DEFS.iter().any(|d| std::ptr::eq(*d, def)), "{choice:?}");
            match choice {
                Simulator::Auto | Simulator::Custom => assert_eq!(def.id, "generic"),
                Simulator::GsPro => assert_eq!(def.id, "gspro"),
                Simulator::InfiniteTees => assert_eq!(def.id, "infinitetees"),
                Simulator::MuniGolf => assert_eq!(def.id, "munigolf"),
                Simulator::MaxBogey => assert_eq!(def.id, "maxbogey"),
                Simulator::PureplayConnect | Simulator::PureplayOpenConnect => {
                    assert_eq!(def.id, "pureplay")
                }
            }
        }
        let found = [
            FoundSimulator::GsPro,
            FoundSimulator::InfiniteTees,
            FoundSimulator::MuniGolf,
            FoundSimulator::MaxBogey,
            FoundSimulator::PureplayConnect,
            FoundSimulator::PureplayOpenConnect,
            FoundSimulator::Generic,
            FoundSimulator::Tester,
        ];
        for f in found {
            let def = SimDef::for_found(f);
            assert!(SIM_DEFS.iter().any(|d| std::ptr::eq(*d, def)), "{f:?}");
        }
        assert_eq!(SimDef::for_found(FoundSimulator::Generic).id, "generic");
        assert_eq!(SimDef::for_found(FoundSimulator::Tester).id, "generic");
    }

    #[test]
    fn ids_are_unique_and_every_definition_is_reachable() {
        let mut ids: Vec<&str> = SIM_DEFS.iter().map(|d| d.id).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate simulator id");
        for def in SIM_DEFS {
            assert!(std::ptr::eq(SimDef::by_id(def.id).expect("by id"), *def));
        }
    }

    /// The completeness walk: every button has an icon that exists, a key on
    /// the allow-list (or none at all), a hold default, a size and at least
    /// one template; action ids do not repeat inside one simulator; groups
    /// are non-empty.
    #[test]
    fn every_button_is_complete_and_inside_the_allow_lists() {
        for def in SIM_DEFS {
            let mut actions: Vec<&str> = Vec::new();
            for group in def.groups {
                assert!(!group.buttons.is_empty(), "{}: empty group {}", def.id, group.id);
                for button in group.buttons {
                    assert!(
                        ICONS.contains(&button.icon),
                        "{}: icon {} is not a built-in icon",
                        def.id,
                        button.icon
                    );
                    if let Some(key) = button.key {
                        assert!(key.is_allowed(), "{}: key {} not allowed", def.id, button.icon);
                        // The spec round-trips: what is stored is what parses.
                        let parsed = KeyCombo::parse(&key.spec()).expect("spec parses");
                        assert_eq!(parsed, key);
                    }
                    assert!(button.hold_default.hold_mode().is_valid());
                    assert!(CardSize::ALL.contains(&button.default_size));
                    for t in button.templates {
                        assert!(Template::ALL.contains(t));
                    }
                    assert!(
                        !actions.contains(&button.action),
                        "{}: action {} twice",
                        def.id,
                        button.action
                    );
                    actions.push(button.action);
                }
            }
        }
    }

    /// The sources: every verified entry names its source and the date it
    /// was read; the unverified one says so.
    #[test]
    fn sources_are_recorded_and_the_community_list_is_marked() {
        for def in SIM_DEFS {
            if def.id == "generic" || def.id == "infinitetees" {
                // Nothing published: no source URL, and the buttons carry no
                // keys (checked in the walk above).
                assert_eq!(def.source_url, "");
                assert!(def.buttons().all(|b| b.key.is_none()));
                continue;
            }
            assert!(def.source_url.starts_with("https://"), "{}", def.id);
            assert!(!def.source_date.is_empty());
            assert_eq!(def.verified, def.id != "munigolf", "{}", def.id);
        }
    }

    /// The approved GSPro defaults, pinned: the five groups, their keys and
    /// the hold defaults (fast forward and the aim arrows held, everything
    /// else tapped).
    #[test]
    fn the_approved_gspro_groups_are_pinned() {
        let def = gspro();
        let groups: Vec<&str> = def.groups.iter().map(|g| g.id).collect();
        assert_eq!(groups, ["clubs", "shot", "view", "menus", "aim"]);
        let key_of = |action: &str| {
            def.buttons()
                .find(|b| b.action == action)
                .and_then(|b| b.key)
                .map(|k| k.spec())
        };
        assert_eq!(key_of("club_up").as_deref(), Some("i"));
        assert_eq!(key_of("club_down").as_deref(), Some("k"));
        assert_eq!(key_of("putter").as_deref(), Some("u"));
        assert_eq!(key_of("mulligan").as_deref(), Some("ctrl+m"));
        assert_eq!(key_of("fast_forward").as_deref(), Some("space"));
        assert_eq!(key_of("flyover").as_deref(), Some("o"));
        assert_eq!(key_of("heat_map").as_deref(), Some("y"));
        assert_eq!(key_of("green_grid").as_deref(), Some("g"));
        assert_eq!(key_of("rangefinder").as_deref(), Some("r"));
        assert_eq!(key_of("scorecard").as_deref(), Some("t"));
        assert_eq!(key_of("hide_ui").as_deref(), Some("h"));
        assert_eq!(key_of("aim_reset").as_deref(), Some("a"));
        assert_eq!(key_of("aim_left").as_deref(), Some("left"));
        assert_eq!(key_of("aim_right").as_deref(), Some("right"));
        assert_eq!(key_of("aim_up").as_deref(), Some("up"));
        assert_eq!(key_of("aim_down").as_deref(), Some("down"));
        // Holds: fast forward and the four aim arrows.
        let held: Vec<&str> = def
            .buttons()
            .filter(|b| b.hold_default == HoldDefault::KeepDown)
            .map(|b| b.action)
            .collect();
        assert_eq!(held, ["fast_forward", "aim_left", "aim_right", "aim_up", "aim_down"]);
    }

    /// The templates: General holds every button; Putting and Minimal are
    /// proper subsets with the functions the names promise.
    #[test]
    fn templates_select_sensible_subsets() {
        for def in SIM_DEFS {
            let all = def.buttons().count();
            let general = def
                .buttons_for(Template::General)
                .iter()
                .map(|(_, b)| b.len())
                .sum::<usize>();
            assert_eq!(general, all, "{}: general must hold every button", def.id);
            if all > 0 {
                let putting = def
                    .buttons_for(Template::Putting)
                    .iter()
                    .map(|(_, b)| b.len())
                    .sum::<usize>();
                let minimal = def
                    .buttons_for(Template::Minimal)
                    .iter()
                    .map(|(_, b)| b.len())
                    .sum::<usize>();
                assert!(putting < all && putting > 0, "{}: putting", def.id);
                assert!(minimal < all && minimal > 0, "{}: minimal", def.id);
            }
        }
        // No synthetic auto-repeat anywhere yet: the flag is reserved.
        assert!(SIM_DEFS.iter().all(|d| !d.auto_repeat));
    }
}
