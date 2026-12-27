//! Data-driven simulator definitions for the hotkey remote.
//!
//! **One layout for every simulator.** [`CATALOGUE`] is the one set of
//! buttons (action id, label, icon, hold default, default size, template
//! membership); a simulator's entry holds only its id, label, how it is
//! detected from [`Simulator`](crate::settings::Simulator) and
//! [`FoundSimulator`](crate::open_connect::FoundSimulator), the source of its
//! keys with the date the source was read, and its **key map**: the key (and
//! hold) each action sends on that simulator. An action the simulator has no
//! key for is shown disabled, never hidden, so the layout never changes with
//! the simulator. Adding a simulator = one key map plus its mapping in
//! [`SimDef::for_simulator`] / [`SimDef::for_found`]; the completeness tests
//! below fail when a mapping, an action or a key is missing.
//!
//! **Keys are never invented.** Every key comes from the source named in the
//! entry:
//! - GSPro: the official keyboard-shortcuts page (gitbook).
//! - Pureplay: the official help-centre keyboard-shortcuts article.
//! - MaxBogey: the user guide (Word document) linked from the download page.
//! - Muni Golf: a community post listing the bindings — **unverified**, the
//!   entry carries `verified: false`.
//! - Infinite Tees: publishes no keyboard shortcuts, so its key map is empty
//!   and every button is disabled; tapping one is refused with a reason.
//!
//! What a source does not document is left out rather than guessed: help
//! overlays (GSPro TAB, Pureplay Tab, MaxBogey `?`), mouse-only controls and
//! editor-only shortcuts are not cards.

use crate::open_connect::FoundSimulator;
use crate::settings::Simulator;

use super::cards::{CardSize, HoldMode};
use super::keys::{KeyCombo, KeyTok, Mod};

/// The built-in layout templates. A built-in layout is one template of the
/// shared [`CATALOGUE`]; its stored id is the template's id (`general`).
/// Older files stored `"<template>/<simulator>"`; the sim part is ignored.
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
        Self::ALL
            .into_iter()
            .find(|t| t.id().eq_ignore_ascii_case(text.trim()))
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

/// One button of the shared layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonDef {
    /// Stable action id; the simulator's key map says which key it sends.
    pub action: &'static str,
    pub label: &'static str,
    /// An id from [`ICONS`].
    pub icon: &'static str,
    /// The hold when the simulator's key map does not say (and for a
    /// simulator that has no key for the action).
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

/// What one action sends on one simulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBinding {
    pub action: &'static str,
    pub key: Option<KeyCombo>,
    pub hold: HoldDefault,
}

/// One simulator: where its keys come from and its key map.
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
    /// The key map: only the actions the simulator documents a key for.
    pub keys: &'static [KeyBinding],
    /// Reserved per-simulator flag: a game that turns out to need synthetic
    /// auto-repeat for its held keys. The engine never sends repeats today;
    /// the flag is here so a future one does not need a data change. Off
    /// everywhere.
    pub auto_repeat: bool,
}

impl SimDef {
    /// The shared groups: the same for every simulator.
    pub fn groups(&self) -> &'static [GroupDef] {
        CATALOGUE
    }

    /// Every button of every group, in order.
    pub fn buttons(&self) -> impl Iterator<Item = &'static ButtonDef> {
        CATALOGUE.iter().flat_map(|g| g.buttons.iter())
    }

    /// The key this simulator's map gives an action (`None`: it publishes
    /// none, so the button is shown disabled).
    pub fn key_for(&self, action: &str) -> Option<KeyCombo> {
        self.keys
            .iter()
            .find(|b| b.action == action)
            .and_then(|b| b.key)
    }

    /// The hold an action defaults to on this simulator.
    pub fn hold_for(&self, button: &ButtonDef) -> HoldDefault {
        self.keys
            .iter()
            .find(|b| b.action == button.action)
            .map(|b| b.hold)
            .unwrap_or(button.hold_default)
    }

    /// The unnamed listener (and the built-in tester): the remote never
    /// assumes which simulator it is, so no press is sent to it.
    pub fn is_generic(&self) -> bool {
        self.id == "generic"
    }

    /// The buttons of one template, grouped, in definition order.
    pub fn buttons_for(
        &self,
        template: Template,
    ) -> Vec<(&'static GroupDef, Vec<&'static ButtonDef>)> {
        CATALOGUE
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
    /// definition: no keys, so every button is disabled rather than guessing
    /// GSPro's.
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
pub const SIM_DEFS: &[&SimDef] = &[
    &GS_PRO,
    &PUREPLAY,
    &MAXBOGEY,
    &MUNI_GOLF,
    &INFINITE_TEES,
    &GENERIC,
];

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
    Some(KeyCombo {
        mods: [None, None, None],
        key,
    })
}
const fn ctrl(key: KeyTok) -> Option<KeyCombo> {
    Some(KeyCombo {
        mods: [Some(Mod::Control), None, None],
        key,
    })
}

/// The one set of buttons every simulator shares, grouped: the layout does
/// not depend on the simulator, only the keys do ([`SimDef::keys`]).
pub static CATALOGUE: &[GroupDef] = &[
    GroupDef {
        id: "clubs",
        label: "Clubs",
        buttons: &[
            ButtonDef {
                action: "club_up",
                label: "Club up",
                icon: "club_up",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "club_down",
                label: "Club down",
                icon: "club_down",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "putter",
                label: "Putter",
                icon: "putter",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Wide,
                templates: &[Template::Putting],
            },
        ],
    },
    GroupDef {
        id: "shot",
        label: "Shot",
        buttons: &[
            ButtonDef {
                action: "mulligan",
                label: "Mulligan",
                icon: "mulligan",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Wide,
                templates: &[Template::Minimal],
            },
            ButtonDef {
                action: "fast_forward",
                label: "Fast forward",
                icon: "fast_forward",
                hold_default: HoldDefault::KeepDown,
                default_size: CardSize::Wide,
                templates: &[Template::Minimal],
            },
            ButtonDef {
                action: "skip",
                label: "Skip",
                icon: "skip",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "hit_shot",
                label: "Hit shot",
                icon: "hit_shot",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[Template::Minimal, Template::Putting],
            },
            ButtonDef {
                action: "unplayable",
                label: "Unplayable",
                icon: "unplayable",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "replay",
                label: "Replay",
                icon: "replay",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "shot_preview",
                label: "Shot preview",
                icon: "shot_preview",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
        ],
    },
    GroupDef {
        id: "camera",
        label: "Camera",
        buttons: &[
            ButtonDef {
                action: "aim_point",
                label: "Aim point",
                icon: "aim_point",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "cam_to_ball",
                label: "Camera to ball",
                icon: "cam_to_ball",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "fly_to_aim",
                label: "Fly to aim point",
                icon: "fly_to_aim",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "first_person",
                label: "First person",
                icon: "first_person",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "camera_address",
                label: "Address view",
                icon: "camera_address",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "camera_behind",
                label: "Behind view",
                icon: "camera_behind",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "camera_green",
                label: "Green view",
                icon: "camera_green",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "camera_overhead",
                label: "Overhead view",
                icon: "camera_overhead",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "look_target",
                label: "Look at target",
                icon: "look_target",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
        ],
    },
    GroupDef {
        id: "view",
        label: "View",
        buttons: &[
            ButtonDef {
                action: "flyover",
                label: "Flyover",
                icon: "flyover",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "heat_map",
                label: "Heat map",
                icon: "heat_map",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "green_grid",
                label: "Green grid",
                icon: "green_grid",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "rangefinder",
                label: "Rangefinder",
                icon: "rangefinder",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "contours",
                label: "Green contours",
                icon: "contours",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "trails",
                label: "Ball trails",
                icon: "trails",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "weather",
                label: "Weather",
                icon: "weather",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "free_camera",
                label: "Free camera",
                icon: "free_camera",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
        ],
    },
    GroupDef {
        id: "menus",
        label: "Menus",
        buttons: &[
            ButtonDef {
                action: "scorecard",
                label: "Scorecard",
                icon: "scorecard",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Wide,
                templates: &[Template::Minimal],
            },
            ButtonDef {
                action: "hide_ui",
                label: "Hide UI",
                icon: "hide_ui",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Wide,
                templates: &[Template::Minimal],
            },
            ButtonDef {
                action: "tee_mode",
                label: "Tee move mode",
                icon: "tee_mode",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
        ],
    },
    GroupDef {
        id: "aim",
        label: "Aim",
        buttons: &[
            ButtonDef {
                action: "aim_left",
                label: "Aim left",
                icon: "aim_left",
                hold_default: HoldDefault::KeepDown,
                default_size: CardSize::Wide,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "aim_right",
                label: "Aim right",
                icon: "aim_right",
                hold_default: HoldDefault::KeepDown,
                default_size: CardSize::Wide,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "aim_up",
                label: "Aim forward",
                icon: "aim_up",
                hold_default: HoldDefault::KeepDown,
                default_size: CardSize::Wide,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "aim_down",
                label: "Aim back",
                icon: "aim_down",
                hold_default: HoldDefault::KeepDown,
                default_size: CardSize::Wide,
                templates: &[Template::Putting],
            },
            ButtonDef {
                action: "aim_reset",
                label: "Reset aim",
                icon: "aim_reset",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[Template::Putting],
            },
        ],
    },
    GroupDef {
        id: "other",
        label: "Other",
        buttons: &[
            ButtonDef {
                action: "switch_hand",
                label: "Switch hand",
                icon: "switch_hand",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "fullscreen",
                label: "Full screen",
                icon: "fullscreen",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
            ButtonDef {
                action: "skip_flyover",
                label: "Skip flyover",
                icon: "skip_flyover",
                hold_default: HoldDefault::Off,
                default_size: CardSize::Small,
                templates: &[],
            },
        ],
    },
    GroupDef {
        id: "monitor",
        label: "Launch monitor",
        buttons: &[ButtonDef {
            action: "rearm",
            label: "Re-arm monitor",
            icon: "rearm",
            hold_default: HoldDefault::Off,
            default_size: CardSize::Small,
            templates: &[],
        }],
    },
];

static KEYS_GS_PRO: &[KeyBinding] = &[
    KeyBinding {
        action: "club_up",
        key: k(KeyTok::I),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "club_down",
        key: k(KeyTok::K),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "putter",
        key: k(KeyTok::U),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "mulligan",
        key: ctrl(KeyTok::M),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fast_forward",
        key: k(KeyTok::Space),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "flyover",
        key: k(KeyTok::O),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "heat_map",
        key: k(KeyTok::Y),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "green_grid",
        key: k(KeyTok::G),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "rangefinder",
        key: k(KeyTok::R),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "scorecard",
        key: k(KeyTok::T),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "hide_ui",
        key: k(KeyTok::H),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "aim_left",
        key: k(KeyTok::Left),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_right",
        key: k(KeyTok::Right),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_up",
        key: k(KeyTok::Up),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_down",
        key: k(KeyTok::Down),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_reset",
        key: k(KeyTok::A),
        hold: HoldDefault::Off,
    },
];

static KEYS_PUREPLAY: &[KeyBinding] = &[
    KeyBinding {
        action: "club_up",
        key: k(KeyTok::I),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "club_down",
        key: k(KeyTok::K),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "putter",
        key: k(KeyTok::U),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fast_forward",
        key: k(KeyTok::Space),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "mulligan",
        key: ctrl(KeyTok::M),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "skip",
        key: k(KeyTok::F7),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "aim_point",
        key: k(KeyTok::F3),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "cam_to_ball",
        key: k(KeyTok::Num6),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fly_to_aim",
        key: k(KeyTok::J),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "first_person",
        key: k(KeyTok::F6),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "flyover",
        key: k(KeyTok::O),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "heat_map",
        key: k(KeyTok::Y),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "green_grid",
        key: k(KeyTok::G),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "contours",
        key: k(KeyTok::E),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "trails",
        key: k(KeyTok::F1),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "weather",
        key: k(KeyTok::L),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "scorecard",
        key: k(KeyTok::T),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "hide_ui",
        key: k(KeyTok::H),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "aim_reset",
        key: k(KeyTok::A),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "switch_hand",
        key: k(KeyTok::N),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fullscreen",
        key: k(KeyTok::F11),
        hold: HoldDefault::Off,
    },
];

static KEYS_MAXBOGEY: &[KeyBinding] = &[
    KeyBinding {
        action: "hit_shot",
        key: k(KeyTok::Space),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "mulligan",
        key: k(KeyTok::M),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "unplayable",
        key: k(KeyTok::U),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "camera_address",
        key: k(KeyTok::Num1),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "camera_behind",
        key: k(KeyTok::Num2),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "camera_green",
        key: k(KeyTok::Num3),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "camera_overhead",
        key: k(KeyTok::Num4),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "look_target",
        key: k(KeyTok::T),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "replay",
        key: k(KeyTok::R),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "aim_left",
        key: k(KeyTok::Left),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_right",
        key: k(KeyTok::Right),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "hide_ui",
        key: k(KeyTok::H),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fullscreen",
        key: k(KeyTok::F11),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "rearm",
        key: k(KeyTok::K),
        hold: HoldDefault::Off,
    },
];

static KEYS_MUNI_GOLF: &[KeyBinding] = &[
    KeyBinding {
        action: "club_up",
        key: k(KeyTok::I),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "club_down",
        key: k(KeyTok::K),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fast_forward",
        key: k(KeyTok::Space),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "mulligan",
        key: k(KeyTok::M),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "shot_preview",
        key: k(KeyTok::P),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "replay",
        key: k(KeyTok::V),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "heat_map",
        key: k(KeyTok::G),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "flyover",
        key: k(KeyTok::H),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "free_camera",
        key: k(KeyTok::F),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "scorecard",
        key: k(KeyTok::S),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "tee_mode",
        key: k(KeyTok::T),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "aim_left",
        key: k(KeyTok::Left),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_right",
        key: k(KeyTok::Right),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_up",
        key: k(KeyTok::Up),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_down",
        key: k(KeyTok::Down),
        hold: HoldDefault::KeepDown,
    },
    KeyBinding {
        action: "aim_reset",
        key: k(KeyTok::R),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "skip_flyover",
        key: k(KeyTok::Enter),
        hold: HoldDefault::Off,
    },
    KeyBinding {
        action: "fullscreen",
        key: k(KeyTok::F11),
        hold: HoldDefault::Off,
    },
];

// "Control + M: Mulligan", "Spacebar: Fast forward. Holding the spacebar
// will speed up the ball flight/roll" (a hold), the aim arrows held.
static GS_PRO: SimDef = SimDef {
    id: "gspro",
    label: "GSPro",
    source_url:
        "https://gspro.gitbook.io/gspro-knowledge-base/in-game-information/keyboard-shortcuts",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    keys: KEYS_GS_PRO,
};

// Left out, on purpose: Tab (the hotkey overlay), X (push to talk), F (FPS
// toggle), numpad minus (mute), the arrow keys (the article lists them only
// as "Move", with no direction published).
static PUREPLAY: SimDef = SimDef {
    id: "pureplay",
    label: "Pureplay",
    source_url:
        "https://support.pureplaygolf.com/hc/en-us/articles/18272069758351-Keyboard-shortcuts",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    keys: KEYS_PUREPLAY,
};

// Left out, on purpose: Esc, W A S D and Q/E (walk the camera), Ctrl+Z/Y/S
// (course editor), ? (the shortcut list) and the mouse controls.
static MAXBOGEY: SimDef = SimDef {
    id: "maxbogey",
    label: "MaxBogey",
    source_url: "https://karlmagnusnokling.no/maxbogey-sim/wp-content/uploads/maxbogey-sim/MaxBogey-User-Guide.docx",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    keys: KEYS_MAXBOGEY,
};

// A community post listing the bindings, not the vendor's own docs. Left
// out, on purpose: Tab (camera switch), the player-switch keys (period,
// comma), W A S D (free-fly camera) and the mouse map controls.
static MUNI_GOLF: SimDef = SimDef {
    id: "munigolf",
    label: "Muni Golf",
    source_url: "https://golfsimulatorforum.com/forum/golf-simulator-brands-and-types/general-and-unlisted/419461-muni-golf-sim-software",
    source_date: "2026-12-19",
    verified: false,
    auto_repeat: false,
    keys: KEYS_MUNI_GOLF,
};

// Infinite Tees publishes no keyboard shortcuts: an empty key map, so the
// buttons are shown disabled; nothing is guessed.
static INFINITE_TEES: SimDef = SimDef {
    id: "infinitetees",
    label: "Infinite Tees",
    source_url: "",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    keys: &[],
};

// The unnamed listener and the built-in tester: no keys rather than a guess
// at which simulator it is.
static GENERIC: SimDef = SimDef {
    id: "generic",
    label: "Generic simulator",
    source_url: "",
    source_date: "2026-12-19",
    verified: true,
    auto_repeat: false,
    keys: &[],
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

    /// The completeness walk over the shared catalogue: every button has an
    /// icon that exists, a hold, a size and valid templates; action ids do
    /// not repeat; groups are non-empty. Every simulator's key map names
    /// only catalogue actions, once each, with keys on the allow-list.
    #[test]
    fn the_catalogue_and_every_key_map_are_complete_and_inside_the_allow_lists() {
        let mut actions: Vec<&str> = Vec::new();
        for group in CATALOGUE {
            assert!(!group.buttons.is_empty(), "empty group {}", group.id);
            for button in group.buttons {
                assert!(
                    ICONS.contains(&button.icon),
                    "icon {} is not built in",
                    button.icon
                );
                assert!(button.hold_default.hold_mode().is_valid());
                assert!(CardSize::ALL.contains(&button.default_size));
                for t in button.templates {
                    assert!(Template::ALL.contains(t));
                }
                assert!(
                    !actions.contains(&button.action),
                    "action {} twice",
                    button.action
                );
                actions.push(button.action);
            }
        }
        for def in SIM_DEFS {
            let mut seen: Vec<&str> = Vec::new();
            for binding in def.keys {
                assert!(
                    actions.contains(&binding.action),
                    "{}: unknown action {}",
                    def.id,
                    binding.action
                );
                assert!(
                    !seen.contains(&binding.action),
                    "{}: {} twice",
                    def.id,
                    binding.action
                );
                seen.push(binding.action);
                let key = binding
                    .key
                    .expect("a key map lists only actions with a key");
                assert!(
                    key.is_allowed(),
                    "{}: key of {} not allowed",
                    def.id,
                    binding.action
                );
                assert_eq!(KeyCombo::parse(&key.spec()).expect("spec parses"), key);
                assert!(binding.hold.hold_mode().is_valid());
            }
        }
    }

    /// The layout is the same for every simulator: the same groups, buttons,
    /// labels, icons, sizes and templates, whatever the simulator.
    #[test]
    fn every_simulator_has_the_same_layout() {
        let shape = |def: &SimDef| -> Vec<(String, String, String, String, String, CardSize)> {
            def.groups()
                .iter()
                .flat_map(|g| {
                    g.buttons.iter().map(move |b| {
                        (
                            g.id.to_string(),
                            g.label.to_string(),
                            b.action.to_string(),
                            b.label.to_string(),
                            b.icon.to_string(),
                            b.default_size,
                        )
                    })
                })
                .collect()
        };
        let first = shape(SIM_DEFS[0]);
        assert!(first.len() > 30);
        for def in SIM_DEFS {
            assert_eq!(shape(def), first, "{}", def.id);
            for template in Template::ALL {
                assert_eq!(
                    def.buttons_for(template)
                        .iter()
                        .map(|(_, b)| b.len())
                        .sum::<usize>(),
                    SIM_DEFS[0]
                        .buttons_for(template)
                        .iter()
                        .map(|(_, b)| b.len())
                        .sum::<usize>(),
                    "{} {template:?}",
                    def.id
                );
            }
        }
    }

    /// The sources: every verified entry names its source and the date it
    /// was read; the unverified one says so; the ones that publish nothing
    /// have an empty key map.
    #[test]
    fn sources_are_recorded_and_the_community_list_is_marked() {
        for def in SIM_DEFS {
            if def.id == "generic" || def.id == "infinitetees" {
                assert_eq!(def.source_url, "");
                assert!(def.keys.is_empty());
                continue;
            }
            assert!(def.source_url.starts_with("https://"), "{}", def.id);
            assert!(!def.source_date.is_empty());
            assert_eq!(def.verified, def.id != "munigolf", "{}", def.id);
        }
    }

    /// The approved GSPro key map, pinned: keys and the hold defaults (fast
    /// forward and the aim arrows held, everything else tapped).
    #[test]
    fn the_approved_gspro_key_map_is_pinned() {
        let def = gspro();
        let key_of = |action: &str| def.key_for(action).map(|k| k.spec());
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
        let held: Vec<&str> = def
            .buttons()
            .filter(|b| def.key_for(b.action).is_some() && def.hold_for(b) == HoldDefault::KeepDown)
            .map(|b| b.action)
            .collect();
        assert_eq!(
            held,
            [
                "fast_forward",
                "aim_left",
                "aim_right",
                "aim_up",
                "aim_down"
            ]
        );
        // Pureplay taps fast forward (its article says nothing of a hold).
        let pp = pureplay();
        let ff = pp.buttons().find(|b| b.action == "fast_forward").unwrap();
        assert_eq!(pp.hold_for(ff), HoldDefault::Off);
    }

    /// The templates: General holds every button; Putting and Minimal are
    /// proper subsets with the functions the names promise.
    #[test]
    fn templates_select_sensible_subsets() {
        let def = gspro();
        let all = def.buttons().count();
        let count = |t: Template| {
            def.buttons_for(t)
                .iter()
                .map(|(_, b)| b.len())
                .sum::<usize>()
        };
        assert_eq!(count(Template::General), all);
        assert!(count(Template::Putting) < all && count(Template::Putting) > 0);
        assert!(count(Template::Minimal) < all && count(Template::Minimal) > 0);
        // No synthetic auto-repeat anywhere yet: the flag is reserved.
        assert!(SIM_DEFS.iter().all(|d| !d.auto_repeat));
    }

    /// Today's bindings, as they were before the layouts became one set:
    /// (simulator, action, key spec, hold). Every simulator x every action
    /// sends exactly this key — or none — and holds like this.
    const BINDINGS_BEFORE: &[(&str, &str, &str, &str)] = &[
        ("gspro", "club_up", "i", "Off"),
        ("gspro", "club_down", "k", "Off"),
        ("gspro", "putter", "u", "Off"),
        ("gspro", "mulligan", "ctrl+m", "Off"),
        ("gspro", "fast_forward", "space", "KeepDown"),
        ("gspro", "flyover", "o", "Off"),
        ("gspro", "heat_map", "y", "Off"),
        ("gspro", "green_grid", "g", "Off"),
        ("gspro", "rangefinder", "r", "Off"),
        ("gspro", "scorecard", "t", "Off"),
        ("gspro", "hide_ui", "h", "Off"),
        ("gspro", "aim_left", "left", "KeepDown"),
        ("gspro", "aim_right", "right", "KeepDown"),
        ("gspro", "aim_up", "up", "KeepDown"),
        ("gspro", "aim_down", "down", "KeepDown"),
        ("gspro", "aim_reset", "a", "Off"),
        ("pureplay", "club_up", "i", "Off"),
        ("pureplay", "club_down", "k", "Off"),
        ("pureplay", "putter", "u", "Off"),
        ("pureplay", "fast_forward", "space", "Off"),
        ("pureplay", "mulligan", "ctrl+m", "Off"),
        ("pureplay", "skip", "f7", "Off"),
        ("pureplay", "aim_point", "f3", "Off"),
        ("pureplay", "cam_to_ball", "6", "Off"),
        ("pureplay", "fly_to_aim", "j", "Off"),
        ("pureplay", "first_person", "f6", "Off"),
        ("pureplay", "flyover", "o", "Off"),
        ("pureplay", "heat_map", "y", "Off"),
        ("pureplay", "green_grid", "g", "Off"),
        ("pureplay", "contours", "e", "Off"),
        ("pureplay", "trails", "f1", "Off"),
        ("pureplay", "weather", "l", "Off"),
        ("pureplay", "scorecard", "t", "Off"),
        ("pureplay", "hide_ui", "h", "Off"),
        ("pureplay", "aim_reset", "a", "Off"),
        ("pureplay", "switch_hand", "n", "Off"),
        ("pureplay", "fullscreen", "f11", "Off"),
        ("maxbogey", "hit_shot", "space", "Off"),
        ("maxbogey", "mulligan", "m", "Off"),
        ("maxbogey", "unplayable", "u", "Off"),
        ("maxbogey", "camera_address", "1", "Off"),
        ("maxbogey", "camera_behind", "2", "Off"),
        ("maxbogey", "camera_green", "3", "Off"),
        ("maxbogey", "camera_overhead", "4", "Off"),
        ("maxbogey", "look_target", "t", "Off"),
        ("maxbogey", "replay", "r", "Off"),
        ("maxbogey", "aim_left", "left", "KeepDown"),
        ("maxbogey", "aim_right", "right", "KeepDown"),
        ("maxbogey", "hide_ui", "h", "Off"),
        ("maxbogey", "fullscreen", "f11", "Off"),
        ("maxbogey", "rearm", "k", "Off"),
        ("munigolf", "club_up", "i", "Off"),
        ("munigolf", "club_down", "k", "Off"),
        ("munigolf", "fast_forward", "space", "KeepDown"),
        ("munigolf", "mulligan", "m", "Off"),
        ("munigolf", "shot_preview", "p", "Off"),
        ("munigolf", "replay", "v", "Off"),
        ("munigolf", "heat_map", "g", "Off"),
        ("munigolf", "flyover", "h", "Off"),
        ("munigolf", "free_camera", "f", "Off"),
        ("munigolf", "scorecard", "s", "Off"),
        ("munigolf", "tee_mode", "t", "Off"),
        ("munigolf", "aim_left", "left", "KeepDown"),
        ("munigolf", "aim_right", "right", "KeepDown"),
        ("munigolf", "aim_up", "up", "KeepDown"),
        ("munigolf", "aim_down", "down", "KeepDown"),
        ("munigolf", "aim_reset", "r", "Off"),
        ("munigolf", "skip_flyover", "enter", "Off"),
        ("munigolf", "fullscreen", "f11", "Off"),
    ];

    #[test]
    fn every_simulator_sends_the_key_it_always_did() {
        for def in SIM_DEFS {
            for button in def.buttons() {
                let before = BINDINGS_BEFORE
                    .iter()
                    .find(|(sim, action, _, _)| *sim == def.id && *action == button.action);
                let key = def.key_for(button.action).map(|k| k.spec());
                assert_eq!(
                    key.as_deref(),
                    before.map(|(_, _, key, _)| *key),
                    "{} {}",
                    def.id,
                    button.action
                );
                if let Some((_, _, _, hold)) = before {
                    assert_eq!(
                        format!("{:?}", def.hold_for(button)),
                        *hold,
                        "{} {} hold",
                        def.id,
                        button.action
                    );
                }
            }
            // No stray binding for an action that has none.
            let bound = BINDINGS_BEFORE
                .iter()
                .filter(|(sim, ..)| *sim == def.id)
                .count();
            assert_eq!(def.keys.len(), bound, "{}", def.id);
        }
    }
}
