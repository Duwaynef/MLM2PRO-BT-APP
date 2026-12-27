//! The card behaviour model for the hotkey remote.
//!
//! One card is one button of one simulator's definition plus whatever the
//! user changed on it. The behaviour rules (from the approved design):
//!
//! - **Tap** sends the card's key: press, hold at least
//!   [`MIN_TAP_HOLD`](super::inject::MIN_TAP_HOLD) so polling games see it,
//!   release.
//! - **Double-tap** (off by default): one card tap sends the key twice, the
//!   two presses [`DEFAULT_DOUBLE_TAP_INTERVAL_MS`] apart — for the rare
//!   game action that is a double keypress. It is the app tapping the key
//!   twice, not the user tapping the card twice.
//! - **Hold** (off by default, except the aim arrows):
//!   [`HoldMode::KeepDown`] presses the key while the card is held and
//!   releases it when the card is released — a tap is one step, a hold keeps
//!   moving, with no delay; the aim arrows use it so a short tap nudges the
//!   aim once and a long hold walks it.
//!   [`HoldMode::SendAfter`] sends a different key once the card has been
//!   held for `delay_ms` (default
//!   [`DEFAULT_HOLD_DELAY_MS`]); a quick tap still taps the card's own key.
//!
//! No synthetic auto-repeat is ever sent for a hold: the simulator's own
//! repeat does the walking. [`SimDef::auto_repeat`](super::defs::SimDef::auto_repeat)
//! is the reserved per-simulator flag for a game that turns out to need
//! repeats; it is off everywhere and the engine ignores it for now.

use serde::{Deserialize, Serialize};

use super::keys::KeyCombo;

/// How wide a card is on the grid. Only order and size are stored — never
/// coordinates (the phone page lays the cards out in a grid).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CardSize {
    #[default]
    Small,
    Wide,
    Large,
}

impl CardSize {
    pub const ALL: [Self; 3] = [Self::Small, Self::Wide, Self::Large];

    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Wide => "Wide",
            Self::Large => "Large",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "Small" => Some(Self::Small),
            "Wide" => Some(Self::Wide),
            "Large" => Some(Self::Large),
            _ => None,
        }
    }
}

/// The card's colour: one of the app's theme tokens, never a raw colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CardColor {
    #[default]
    None,
    Accent,
    Ok,
    Warn,
    Danger,
}

impl CardColor {
    pub const ALL: [Self; 5] = [Self::None, Self::Accent, Self::Ok, Self::Warn, Self::Danger];

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Accent => "Accent",
            Self::Ok => "Ok",
            Self::Warn => "Warn",
            Self::Danger => "Danger",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "None" => Some(Self::None),
            "Accent" => Some(Self::Accent),
            "Ok" => Some(Self::Ok),
            "Warn" => Some(Self::Warn),
            "Danger" => Some(Self::Danger),
            _ => None,
        }
    }
}

/// The default interval between the two key presses of a double-tap card.
pub const DEFAULT_DOUBLE_TAP_INTERVAL_MS: u64 = 300;
/// The default delay before a `SendAfter` hold sends its other key.
pub const DEFAULT_HOLD_DELAY_MS: u64 = 500;

/// The longest double-tap interval accepted (ms). The phone's steppers and the
/// desktop inspector both cap at this; the bound keeps a hand-rolled request
/// from a paired device from parking the worker (and the exit join) for
/// `u64::MAX` milliseconds.
pub const MAX_DOUBLE_TAP_INTERVAL_MS: u64 = 2000;

/// The longest delay a `SendAfter` hold accepts (ms), matching the desktop
/// inspector's range.
pub const MAX_HOLD_DELAY_MS: u64 = 5000;

/// What holding a card does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum HoldMode {
    /// Holding does nothing extra; the card only taps.
    #[default]
    Off,
    /// Keep the card's key down while the card is held; release on release.
    KeepDown,
    /// After the card has been held `delay_ms`, send `key` once (a tap of
    /// the card's own key still happens on a quick release).
    SendAfter { delay_ms: u64, key: KeyCombo },
}

impl HoldMode {
    /// The delay of a [`HoldMode::SendAfter`], or `None`.
    pub fn delay_ms(&self) -> Option<u64> {
        match self {
            Self::SendAfter { delay_ms, .. } => Some(*delay_ms),
            _ => None,
        }
    }

    /// The other key of a [`HoldMode::SendAfter`], or `None`.
    pub fn send_key(&self) -> Option<&KeyCombo> {
        match self {
            Self::SendAfter { key, .. } => Some(key),
            _ => None,
        }
    }

    /// A valid hold for storage and sending: `SendAfter` needs a delay of at
    /// least 50 ms (anything shorter is a tap) and at most
    /// [`MAX_HOLD_DELAY_MS`] (anything longer parks the worker), plus an
    /// allow-listed key.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Off | Self::KeepDown => true,
            Self::SendAfter { delay_ms, key } => {
                (50..=MAX_HOLD_DELAY_MS).contains(delay_ms) && key.is_allowed()
            }
        }
    }
}

/// The double-tap behaviour of a card: off, or on with an interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DoubleTap {
    pub interval_ms: u64,
}

impl DoubleTap {
    pub const DEFAULT_INTERVAL_MS: u64 = DEFAULT_DOUBLE_TAP_INTERVAL_MS;

    /// A valid double-tap: the interval leaves time for the first press,
    /// release and the minimum hold of both, and is at most
    /// [`MAX_DOUBLE_TAP_INTERVAL_MS`] so a hand-rolled request cannot park the
    /// worker (and the exit join) indefinitely.
    pub fn is_valid(&self) -> bool {
        (50..=MAX_DOUBLE_TAP_INTERVAL_MS).contains(&self.interval_ms)
    }
}

/// One card as the runtimes and the UI see it: the definition's defaults
/// with every stored change applied. Keys are never stored here as text;
/// [`ResolvedCard::key`] is the allow-listed combo or `None` when the
/// simulator publishes no key for the action.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCard {
    /// The action id (stable across simulators where the function matches).
    pub action: String,
    /// The group id the card sits in (definitions group their buttons).
    pub group: String,
    pub label: String,
    /// Built-in icon id or a user icon name (the bare file name; the
    /// `user/<name>` prefix older entries carry still reads).
    pub icon: String,
    pub show_label: bool,
    pub size: CardSize,
    pub color: CardColor,
    /// The key to send, or `None` when nothing is assigned (a simulator
    /// that publishes no shortcuts). Tapping such a card is refused with a
    /// reason, never sent as nothing.
    pub key: Option<KeyCombo>,
    /// `Some` when the card double-taps its key.
    pub double_tap: Option<DoubleTap>,
    pub hold: HoldMode,
    /// True when any stored change applies to this card (the UI marks it
    /// "changed from default"); the default key stays derivable from the
    /// definition either way.
    pub changed: bool,
}

impl ResolvedCard {
    /// Whether sending this card's key can work at all.
    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_colors_cover_their_names() {
        for s in CardSize::ALL {
            assert_eq!(CardSize::parse(s.name()), Some(s));
        }
        for c in CardColor::ALL {
            assert_eq!(CardColor::parse(c.name()), Some(c));
        }
        assert_eq!(CardSize::parse("small"), None);
        assert_eq!(CardColor::parse("red"), None);
    }

    #[test]
    fn hold_modes_validate_their_delays_and_keys() {
        assert!(HoldMode::Off.is_valid());
        assert!(HoldMode::KeepDown.is_valid());
        let combo = KeyCombo::parse("m").unwrap();
        assert!(HoldMode::SendAfter {
            delay_ms: 500,
            key: combo
        }
        .is_valid());
        assert!(!HoldMode::SendAfter {
            delay_ms: 10,
            key: combo
        }
        .is_valid());
        // The upper bound keeps a huge delay off the worker.
        assert!(!HoldMode::SendAfter {
            delay_ms: MAX_HOLD_DELAY_MS + 1,
            key: combo
        }
        .is_valid());
        assert!(HoldMode::SendAfter {
            delay_ms: MAX_HOLD_DELAY_MS,
            key: combo
        }
        .is_valid());
    }

    #[test]
    fn double_tap_defaults_to_300_ms_and_rejects_tiny_intervals() {
        let d = DoubleTap {
            interval_ms: DoubleTap::DEFAULT_INTERVAL_MS,
        };
        assert!(d.is_valid());
        assert!(!DoubleTap { interval_ms: 5 }.is_valid());
    }

    #[test]
    fn double_tap_and_hold_delays_are_capped() {
        // A paired device hand-rolling a request must not be able to park the
        // worker with u64::MAX: both bounds refuse it.
        assert!(!DoubleTap {
            interval_ms: u64::MAX
        }
        .is_valid());
        assert!(!DoubleTap {
            interval_ms: MAX_DOUBLE_TAP_INTERVAL_MS + 1
        }
        .is_valid());
        assert!(DoubleTap {
            interval_ms: MAX_DOUBLE_TAP_INTERVAL_MS
        }
        .is_valid());
        let combo = KeyCombo::parse("m").unwrap();
        assert!(!HoldMode::SendAfter {
            delay_ms: u64::MAX,
            key: combo
        }
        .is_valid());
    }
}
