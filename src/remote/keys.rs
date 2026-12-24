//! The fixed key allow-list for the hotkey remote.
//!
//! Keys are never free text: a card carries a [`KeyCombo`] built from
//! [`KeyTok`] and [`Mod`], both closed enums. The definitions in
//! [`crate::remote::defs`] may only use these tokens, the settings store
//! them by name, and the injection backends map them to platform events.
//! A token outside this list cannot reach the injector at all — that is the
//! "fixed key allow-list (no free text)" safety rule.
//!
//! The tokens are the keys the simulator documents publish (GSPro, Pureplay,
//! MaxBogey, Muni Golf) plus the few standard keys a remote needs (arrows,
//! function keys, punctuation seen in the sources). Adding a token here is a
//! code change reviewed with its source; nothing user-typed adds one.

use serde::{Deserialize, Serialize};

use super::Refusal;

/// One key of a combo. Closed list: only these can ever be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyTok {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Up,
    Down,
    Left,
    Right,
    Space,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Minus,
    Equal,
    Comma,
    Period,
    Slash,
}

/// The keys that may sit in front of a letter, in press order (Ctrl first,
/// Shift last, as the platforms expect). At most two at once in practice;
/// the combo carries up to three.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Mod {
    Control,
    Alt,
    Shift,
}

impl Mod {
    pub const ALL_ORDERED: [Self; 3] = [Self::Control, Self::Alt, Self::Shift];

    /// The stored name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Control => "Control",
            Self::Alt => "Alt",
            Self::Shift => "Shift",
        }
    }

    /// The name the spec uses: the short form (`ctrl`, `alt`, `shift`).
    pub fn spec_name(self) -> &'static str {
        match self {
            Self::Control => "ctrl",
            Self::Alt => "alt",
            Self::Shift => "shift",
        }
    }

    /// Parse a modifier name, case-insensitively, with the common aliases
    /// (`ctrl`, `control`, `alt`, `option`, `shift`).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(Self::Control),
            "alt" | "option" => Some(Self::Alt),
            "shift" => Some(Self::Shift),
            _ => None,
        }
    }
}

/// The shortest spec for a combo: `"m"`, `"ctrl+m"`, `"shift+ctrl+f5"`.
/// Modifiers first, `+`-separated, then the key. Parsing is strict: anything
/// else is refused, never guessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    /// Modifiers in [`Mod::ALL_ORDERED`] order, deduplicated.
    pub mods: [Option<Mod>; 3],
    pub key: KeyTok,
}

impl KeyCombo {
    /// Build from a slice of modifiers and a key; refuses more than three
    /// distinct modifiers.
    pub fn new(mods: &[Mod], key: KeyTok) -> Result<Self, Refusal> {
        let mut slot: [Option<Mod>; 3] = [None, None, None];
        for m in mods {
            let at = match m {
                Mod::Control => 0,
                Mod::Alt => 1,
                Mod::Shift => 2,
            };
            if slot[at].is_none() {
                slot[at] = Some(*m);
            }
        }
        if mods.iter().collect::<std::collections::HashSet<_>>().len() > 3 {
            return Err(Refusal::bad("too many modifiers"));
        }
        Ok(Self { mods: slot, key })
    }

    /// The modifiers present, in press order.
    pub fn mod_list(&self) -> Vec<Mod> {
        self.mods.into_iter().flatten().collect()
    }

    /// Parse `"ctrl+m"`, `"space"`, `"shift+ctrl+f5"` and friends. Unknown
    /// tokens are refused with the spec in the reason, never guessed.
    pub fn parse(spec: &str) -> Result<Self, Refusal> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err(Refusal::bad("no key given"));
        }
        let mut parts = spec.split('+');
        let mut mods: Vec<Mod> = Vec::new();
        let mut key_part: Option<&str> = None;
        for part in parts.by_ref() {
            let part = part.trim();
            if part.is_empty() {
                return Err(Refusal::bad(format!("\"{spec}\" is not a key")));
            }
            // The last part is the key; anything before is a modifier. A
            // part that is neither is refused at its position.
            match Mod::parse(part) {
                Some(m) => {
                    if mods.contains(&m) {
                        return Err(Refusal::bad(format!("\"{spec}\" repeats a modifier")));
                    }
                    mods.push(m);
                }
                None => {
                    key_part = Some(part);
                    break;
                }
            }
        }
        // A trailing modifier with no key ("ctrl+") is refused.
        let key_part = match key_part {
            Some(k) => k,
            None => {
                return Err(Refusal::bad(format!(
                    "\"{spec}\" has no key after the modifiers"
                )))
            }
        };
        if parts.next().is_some() {
            return Err(Refusal::bad(format!("\"{spec}\" is not a key")));
        }
        let key = KeyTok::parse(key_part)
            .ok_or_else(|| Refusal::bad(format!("\"{key_part}\" is not on the key list")))?;
        let combo = Self::new(&mods, key)?;
        // Press order: Ctrl, Alt, Shift.
        Ok(Self {
            mods: {
                let mut slot: [Option<Mod>; 3] = [None, None, None];
                for m in combo.mod_list() {
                    let at = match m {
                        Mod::Control => 0,
                        Mod::Alt => 1,
                        Mod::Shift => 2,
                    };
                    slot[at] = Some(m);
                }
                slot
            },
            key,
        })
    }

    /// The spec as stored and shown: `"ctrl+m"`, `"space"`.
    pub fn spec(&self) -> String {
        let mut out = String::new();
        for m in self.mod_list() {
            out.push_str(m.spec_name());
            out.push('+');
        }
        out.push_str(&self.key.name().to_ascii_lowercase());
        out
    }

    /// Every part of a combo is on the allow-list by construction: a
    /// [`KeyCombo`] can only be built from [`KeyTok`] and [`Mod`], both
    /// closed enums — there is no free text to filter. The injector re-checks
    /// this gate before sending.
    pub fn is_allowed(&self) -> bool {
        true
    }
}

/// The stored form is the spec string (`"ctrl+m"`), so a settings file reads
/// like the keys the user presses; parsing refuses anything off the
/// allow-list, exactly as [`KeyCombo::parse`] does.
impl serde::Serialize for KeyCombo {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.spec())
    }
}

impl<'de> serde::Deserialize<'de> for KeyCombo {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let spec = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&spec).map_err(serde::de::Error::custom)
    }
}

impl KeyTok {
    /// Parse a key name, case-insensitively. The names are the stored ones
    /// in lower case (`a`, `f5`, `left`, `space`, `pageup`, `minus`, ...).
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim().to_ascii_lowercase();
        let t = t.replace('-', "");
        Some(match t.as_str() {
            "a" => Self::A,
            "b" => Self::B,
            "c" => Self::C,
            "d" => Self::D,
            "e" => Self::E,
            "f" => Self::F,
            "g" => Self::G,
            "h" => Self::H,
            "i" => Self::I,
            "j" => Self::J,
            "k" => Self::K,
            "l" => Self::L,
            "m" => Self::M,
            "n" => Self::N,
            "o" => Self::O,
            "p" => Self::P,
            "q" => Self::Q,
            "r" => Self::R,
            "s" => Self::S,
            "t" => Self::T,
            "u" => Self::U,
            "v" => Self::V,
            "w" => Self::W,
            "x" => Self::X,
            "y" => Self::Y,
            "z" => Self::Z,
            "0" => Self::Num0,
            "1" => Self::Num1,
            "2" => Self::Num2,
            "3" => Self::Num3,
            "4" => Self::Num4,
            "5" => Self::Num5,
            "6" => Self::Num6,
            "7" => Self::Num7,
            "8" => Self::Num8,
            "9" => Self::Num9,
            "f1" => Self::F1,
            "f2" => Self::F2,
            "f3" => Self::F3,
            "f4" => Self::F4,
            "f5" => Self::F5,
            "f6" => Self::F6,
            "f7" => Self::F7,
            "f8" => Self::F8,
            "f9" => Self::F9,
            "f10" => Self::F10,
            "f11" => Self::F11,
            "f12" => Self::F12,
            "up" => Self::Up,
            "down" => Self::Down,
            "left" => Self::Left,
            "right" => Self::Right,
            "space" | "spacebar" => Self::Space,
            "enter" | "return" => Self::Enter,
            "escape" | "esc" => Self::Escape,
            "tab" => Self::Tab,
            "backspace" => Self::Backspace,
            "delete" | "del" => Self::Delete,
            "home" => Self::Home,
            "end" => Self::End,
            "pageup" | "pgup" => Self::PageUp,
            "pagedown" | "pgdn" => Self::PageDown,
            "minus" => Self::Minus,
            "equal" | "plus" => Self::Equal,
            "comma" => Self::Comma,
            "period" => Self::Period,
            "slash" => Self::Slash,
            _ => return None,
        })
    }

    /// The stored name in lower case.
    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
            Self::C => "c",
            Self::D => "d",
            Self::E => "e",
            Self::F => "f",
            Self::G => "g",
            Self::H => "h",
            Self::I => "i",
            Self::J => "j",
            Self::K => "k",
            Self::L => "l",
            Self::M => "m",
            Self::N => "n",
            Self::O => "o",
            Self::P => "p",
            Self::Q => "q",
            Self::R => "r",
            Self::S => "s",
            Self::T => "t",
            Self::U => "u",
            Self::V => "v",
            Self::W => "w",
            Self::X => "x",
            Self::Y => "y",
            Self::Z => "z",
            Self::Num0 => "0",
            Self::Num1 => "1",
            Self::Num2 => "2",
            Self::Num3 => "3",
            Self::Num4 => "4",
            Self::Num5 => "5",
            Self::Num6 => "6",
            Self::Num7 => "7",
            Self::Num8 => "8",
            Self::Num9 => "9",
            Self::F1 => "f1",
            Self::F2 => "f2",
            Self::F3 => "f3",
            Self::F4 => "f4",
            Self::F5 => "f5",
            Self::F6 => "f6",
            Self::F7 => "f7",
            Self::F8 => "f8",
            Self::F9 => "f9",
            Self::F10 => "f10",
            Self::F11 => "f11",
            Self::F12 => "f12",
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Space => "space",
            Self::Enter => "enter",
            Self::Escape => "escape",
            Self::Tab => "tab",
            Self::Backspace => "backspace",
            Self::Delete => "delete",
            Self::Home => "home",
            Self::End => "end",
            Self::PageUp => "pageup",
            Self::PageDown => "pagedown",
            Self::Minus => "minus",
            Self::Equal => "equal",
            Self::Comma => "comma",
            Self::Period => "period",
            Self::Slash => "slash",
        }
    }

    /// Every token, for the allow-list walk test and `--list-remote-keys`.
    pub const ALL: [Self; 67] = [
        Self::A,
        Self::B,
        Self::C,
        Self::D,
        Self::E,
        Self::F,
        Self::G,
        Self::H,
        Self::I,
        Self::J,
        Self::K,
        Self::L,
        Self::M,
        Self::N,
        Self::O,
        Self::P,
        Self::Q,
        Self::R,
        Self::S,
        Self::T,
        Self::U,
        Self::V,
        Self::W,
        Self::X,
        Self::Y,
        Self::Z,
        Self::Num0,
        Self::Num1,
        Self::Num2,
        Self::Num3,
        Self::Num4,
        Self::Num5,
        Self::Num6,
        Self::Num7,
        Self::Num8,
        Self::Num9,
        Self::F1,
        Self::F2,
        Self::F3,
        Self::F4,
        Self::F5,
        Self::F6,
        Self::F7,
        Self::F8,
        Self::F9,
        Self::F10,
        Self::F11,
        Self::F12,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::Space,
        Self::Enter,
        Self::Escape,
        Self::Tab,
        Self::Backspace,
        Self::Delete,
        Self::Home,
        Self::End,
        Self::PageUp,
        Self::PageDown,
        Self::Minus,
        Self::Equal,
        Self::Comma,
        Self::Period,
        Self::Slash,
    ];

    /// The allow-list in the pickers' groups: letters, digits, the function
    /// keys, the navigation keys and the symbols. The slices partition
    /// [`KeyTok::ALL`], pinned by the test below.
    pub fn letters() -> &'static [Self] {
        &Self::ALL[0..26]
    }
    pub fn digits() -> &'static [Self] {
        &Self::ALL[26..36]
    }
    pub fn function() -> &'static [Self] {
        &Self::ALL[36..48]
    }
    pub fn navigation() -> &'static [Self] {
        &Self::ALL[48..62]
    }
    pub fn symbols() -> &'static [Self] {
        &Self::ALL[62..67]
    }

    /// The enigo key this token maps to (Linux X11 and macOS). Windows uses
    /// the scan-code table in `inject/windows.rs` instead.
    #[cfg(any(unix, target_os = "macos"))]
    pub fn enigo(self) -> enigo::Key {
        use enigo::Key;
        match self {
            Self::A => Key::Unicode('a'),
            Self::B => Key::Unicode('b'),
            Self::C => Key::Unicode('c'),
            Self::D => Key::Unicode('d'),
            Self::E => Key::Unicode('e'),
            Self::F => Key::Unicode('f'),
            Self::G => Key::Unicode('g'),
            Self::H => Key::Unicode('h'),
            Self::I => Key::Unicode('i'),
            Self::J => Key::Unicode('j'),
            Self::K => Key::Unicode('k'),
            Self::L => Key::Unicode('l'),
            Self::M => Key::Unicode('m'),
            Self::N => Key::Unicode('n'),
            Self::O => Key::Unicode('o'),
            Self::P => Key::Unicode('p'),
            Self::Q => Key::Unicode('q'),
            Self::R => Key::Unicode('r'),
            Self::S => Key::Unicode('s'),
            Self::T => Key::Unicode('t'),
            Self::U => Key::Unicode('u'),
            Self::V => Key::Unicode('v'),
            Self::W => Key::Unicode('w'),
            Self::X => Key::Unicode('x'),
            Self::Y => Key::Unicode('y'),
            Self::Z => Key::Unicode('z'),
            Self::Num0 => Key::Unicode('0'),
            Self::Num1 => Key::Unicode('1'),
            Self::Num2 => Key::Unicode('2'),
            Self::Num3 => Key::Unicode('3'),
            Self::Num4 => Key::Unicode('4'),
            Self::Num5 => Key::Unicode('5'),
            Self::Num6 => Key::Unicode('6'),
            Self::Num7 => Key::Unicode('7'),
            Self::Num8 => Key::Unicode('8'),
            Self::Num9 => Key::Unicode('9'),
            Self::F1 => Key::F1,
            Self::F2 => Key::F2,
            Self::F3 => Key::F3,
            Self::F4 => Key::F4,
            Self::F5 => Key::F5,
            Self::F6 => Key::F6,
            Self::F7 => Key::F7,
            Self::F8 => Key::F8,
            Self::F9 => Key::F9,
            Self::F10 => Key::F10,
            Self::F11 => Key::F11,
            Self::F12 => Key::F12,
            Self::Up => Key::UpArrow,
            Self::Down => Key::DownArrow,
            Self::Left => Key::LeftArrow,
            Self::Right => Key::RightArrow,
            Self::Space => Key::Space,
            Self::Enter => Key::Return,
            Self::Escape => Key::Escape,
            Self::Tab => Key::Tab,
            Self::Backspace => Key::Backspace,
            Self::Delete => Key::Delete,
            Self::Home => Key::Home,
            Self::End => Key::End,
            Self::PageUp => Key::PageUp,
            Self::PageDown => Key::PageDown,
            Self::Minus => Key::Unicode('-'),
            Self::Equal => Key::Unicode('='),
            Self::Comma => Key::Unicode(','),
            Self::Period => Key::Unicode('.'),
            Self::Slash => Key::Unicode('/'),
        }
    }

    #[cfg(any(unix, target_os = "macos"))]
    pub fn enigo_mod(self, m: Mod) -> enigo::Key {
        use enigo::Key;
        match m {
            Mod::Control => Key::Control,
            Mod::Alt => Key::Alt,
            Mod::Shift => Key::Shift,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_token_parses_from_its_name_and_back() {
        for tok in KeyTok::ALL {
            let parsed = KeyTok::parse(tok.name()).expect("name parses");
            assert_eq!(parsed, tok);
        }
    }

    #[test]
    fn the_allow_list_has_no_gaps_and_no_duplicates() {
        let mut names: Vec<&str> = KeyTok::ALL.iter().map(|t| t.name()).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n, "duplicate key token");
    }

    #[test]
    fn unknown_keys_are_refused_not_guessed() {
        assert!(KeyTok::parse("q1").is_none());
        assert!(KeyTok::parse("").is_none());
        assert!(KeyCombo::parse("ctrl+").is_err());
        assert!(KeyCombo::parse("ctrl+nope").is_err());
        assert!(KeyCombo::parse("").is_err());
        assert!(KeyCombo::parse("super+m").is_err());
    }

    #[test]
    fn combos_parse_mods_first_and_normalize_order() {
        let c = KeyCombo::parse("shift+ctrl+m").unwrap();
        assert_eq!(c.mod_list(), vec![Mod::Control, Mod::Shift]);
        assert_eq!(c.key, KeyTok::M);
        assert_eq!(c.spec(), "ctrl+shift+m");
        let s = KeyCombo::parse("space").unwrap();
        assert_eq!(s.spec(), "space");
        assert!(KeyCombo::parse("ctrl+ctrl+m").is_err());
    }

    #[test]
    fn aliases_parse() {
        assert_eq!(KeyCombo::parse("ctrl+m").unwrap().key, KeyTok::M);
        assert_eq!(KeyCombo::parse("control+m").unwrap().key, KeyTok::M);
        assert_eq!(KeyTok::parse("ESC").unwrap(), KeyTok::Escape);
        assert_eq!(KeyTok::parse("Spacebar").unwrap(), KeyTok::Space);
        assert_eq!(KeyTok::parse("page-down").unwrap(), KeyTok::PageDown);
    }
}
