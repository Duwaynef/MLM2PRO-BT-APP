//! The Linux backend. Two paths, chosen by the session:
//!
//! - **X11/XWayland** (a `DISPLAY` is set — the X11 session itself, or
//!   XWayland, which is what the simulator does under Wine): key injection
//!   is XTEST (`XTEST.FakeInput`) straight through x11rb, the same
//!   dependency the bring-to-front uses. enigo is deliberately *not* used
//!   here: its constructor builds every backend it was compiled with, and
//!   its libei backend can hang where no desktop portal answers — which
//!   would stall X11 sessions that would have worked.
//! - **Pure Wayland** (no `DISPLAY`, a `WAYLAND_DISPLAY`): the
//!   xdg-desktop-portal RemoteDesktop (EIS) session through enigo's
//!   `libei` backend — how Plasma 6 lets an app inject. enigo's
//!   `wayland` feature (zwp_virtual_keyboard) is not used: KWin does not
//!   implement it. The portal may be missing, slow, or waiting for an
//!   approval nobody gave, so the construction runs on its own thread
//!   under a deadline and guarded against enigo's panics; every failure
//!   becomes a clear refusal instead of a frozen app.
//!
//! Bring to front: on X11 the simulator's window is found through EWMH
//! (`_NET_CLIENT_LIST` + `_NET_WM_PID`), unminimised when hidden, activated
//! with a `_NET_ACTIVE_WINDOW` message plus input focus, and the result is
//! verified against `_NET_ACTIVE_WINDOW` before any key goes out. A pure
//! Wayland session cannot do this (neither bringing forward nor verifying
//! focus is available through the portal), so with `BringToFront` on the
//! send is refused with that reason; with the toggle off the keys go to
//! whatever is focused.

use std::collections::BTreeMap;
use std::time::Duration;

use super::{InjectError, KeyInjector, KeyStep, Refusal, RefusalKind, TargetInfo};
use crate::remote::keys::{KeyTok, Mod};

/// How long the portal/libei construction may take before it becomes a
/// refusal. A healthy portal answers in milliseconds; the deadline exists
/// for the portal that is missing, wedged, or waiting for an approval.
const PORTAL_TIMEOUT: Duration = Duration::from_secs(5);

pub struct LinuxInjector {
    backend: Backend,
}

enum Backend {
    /// X11 or XWayland: XTEST through a persistent x11rb connection.
    /// Boxed: the connection is large and the variants sit side by side.
    X11(Box<X11Conn>),
    /// A pure Wayland session through the desktop portal (libei/EIS).
    Libei(Box<enigo::Enigo>),
}

/// Which backend the environment asks for, as a decision table the tests
/// pin: a `DISPLAY` means X11 (the X11 session itself or XWayland); only a
/// pure Wayland session goes to the portal; nothing without a display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    X11,
    Libei,
}

fn backend_choice(display: bool, wayland: bool) -> Option<Mode> {
    if display {
        Some(Mode::X11)
    } else if wayland {
        Some(Mode::Libei)
    } else {
        None
    }
}

fn env_set(name: &str) -> bool {
    std::env::var(name)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

pub fn probe() -> Result<Box<dyn KeyInjector>, Refusal> {
    let Some(mode) = backend_choice(env_set("DISPLAY"), env_set("WAYLAND_DISPLAY")) else {
        return Err(Refusal::platform(
            "This session has no display: the hotkey remote injects into the X11 or Wayland session of the computer running the app.",
        ));
    };
    let injector = match mode {
        Mode::X11 => build_x11()?,
        Mode::Libei => build_libei()?,
    };
    log::info!("remote: input backend {}", injector.name());
    Ok(Box::new(injector))
}

// ---------------------------------------------------------------------------
// X11/XWayland: XTEST through x11rb
// ---------------------------------------------------------------------------

/// The persistent X11 connection plus the keysym -> keycode table resolved
/// once from the session keymap.
struct X11Conn {
    conn: x11rb::rust_connection::RustConnection,
    keycodes: BTreeMap<u32, u16>,
}

fn build_x11() -> Result<LinuxInjector, Refusal> {
    let (conn, _screen_num) = x11rb::connect(None)
        .map_err(|e| Refusal::platform(format!("Could not connect to the X11 display: {e}")))?;
    let keycodes = keyboard_keycodes(&conn)?;
    // Every key the remote can send must exist in this keymap; a layout
    // missing one refuses the whole backend instead of failing mid-send.
    for keysym in needed_keysyms() {
        if !keycodes.contains_key(&keysym) {
            return Err(Refusal::platform(format!(
                "The X11 keymap has no key for the keysym 0x{keysym:04X}, so the remote cannot send every key on this layout."
            )));
        }
    }
    Ok(LinuxInjector {
        backend: Backend::X11(Box::new(X11Conn { conn, keycodes })),
    })
}

/// Read the keyboard mapping into a keysym -> keycode table (the first
/// keycode that carries each keysym wins).
fn keyboard_keycodes(
    conn: &x11rb::rust_connection::RustConnection,
) -> Result<BTreeMap<u32, u16>, Refusal> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = u32::from(setup.max_keycode)
        .checked_sub(u32::from(first))
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| Refusal::platform("The X11 keymap range is invalid."))?;
    let count = u8::try_from(count)
        .map_err(|_| Refusal::platform("The X11 keymap is too large to read."))?;
    let reply = conn
        .get_keyboard_mapping(first, count)
        .map_err(|e| Refusal::platform(format!("Could not read the X11 keymap: {e}")))?
        .reply()
        .map_err(|e| Refusal::platform(format!("Could not read the X11 keymap: {e}")))?;
    let per = usize::from(reply.keysyms_per_keycode).max(1);
    let mut map = BTreeMap::new();
    for (i, chunk) in reply.keysyms.chunks(per).enumerate() {
        let Some(keycode) = u16::try_from(u32::from(first) + i as u32).ok() else {
            continue;
        };
        for &keysym in chunk {
            if keysym != 0 && !map.contains_key(&keysym) {
                map.insert(keysym, keycode);
            }
        }
    }
    Ok(map)
}

/// Every keysym the injector may need: all 67 keys plus the three modifiers.
fn needed_keysyms() -> Vec<u32> {
    let mut out: Vec<u32> = KeyTok::ALL.iter().map(|t| keysym(*t)).collect();
    for m in Mod::ALL_ORDERED {
        out.push(mod_keysym(m));
    }
    out
}

/// The X keysym of one key. All letters and digits are the ASCII codes; the
/// rest are the standard X keysyms. The remote only ever sends lower-case
/// letters, so no shift level is involved.
fn keysym(tok: KeyTok) -> u32 {
    use KeyTok as K;
    match tok {
        K::A => 0x0061,
        K::B => 0x0062,
        K::C => 0x0063,
        K::D => 0x0064,
        K::E => 0x0065,
        K::F => 0x0066,
        K::G => 0x0067,
        K::H => 0x0068,
        K::I => 0x0069,
        K::J => 0x006a,
        K::K => 0x006b,
        K::L => 0x006c,
        K::M => 0x006d,
        K::N => 0x006e,
        K::O => 0x006f,
        K::P => 0x0070,
        K::Q => 0x0071,
        K::R => 0x0072,
        K::S => 0x0073,
        K::T => 0x0074,
        K::U => 0x0075,
        K::V => 0x0076,
        K::W => 0x0077,
        K::X => 0x0078,
        K::Y => 0x0079,
        K::Z => 0x007a,
        K::Num0 => 0x0030,
        K::Num1 => 0x0031,
        K::Num2 => 0x0032,
        K::Num3 => 0x0033,
        K::Num4 => 0x0034,
        K::Num5 => 0x0035,
        K::Num6 => 0x0036,
        K::Num7 => 0x0037,
        K::Num8 => 0x0038,
        K::Num9 => 0x0039,
        K::F1 => 0xFFBE,
        K::F2 => 0xFFBF,
        K::F3 => 0xFFC0,
        K::F4 => 0xFFC1,
        K::F5 => 0xFFC2,
        K::F6 => 0xFFC3,
        K::F7 => 0xFFC4,
        K::F8 => 0xFFC5,
        K::F9 => 0xFFC6,
        K::F10 => 0xFFC7,
        K::F11 => 0xFFC8,
        K::F12 => 0xFFC9,
        K::Left => 0xFF51,
        K::Up => 0xFF52,
        K::Right => 0xFF53,
        K::Down => 0xFF54,
        K::Space => 0x0020,
        K::Enter => 0xFF0D,
        K::Escape => 0xFF1B,
        K::Tab => 0xFF09,
        K::Backspace => 0xFF08,
        K::Delete => 0xFFFF,
        K::Home => 0xFF50,
        K::End => 0xFF57,
        K::PageUp => 0xFF55,
        K::PageDown => 0xFF56,
        K::Minus => 0x002D,
        K::Equal => 0x003D,
        K::Comma => 0x002C,
        K::Period => 0x002E,
        K::Slash => 0x002F,
    }
}

/// The keysym of one modifier: the left-hand key of each pair.
fn mod_keysym(m: Mod) -> u32 {
    match m {
        Mod::Control => 0xFFE3, // Control_L
        Mod::Alt => 0xFFE9,     // Alt_L
        Mod::Shift => 0xFFE1,   // Shift_L
    }
}

/// One XTEST key event on the core keyboard. Key events ignore the root and
/// position arguments; `deviceid` 0 is the core keyboard, which is what the
/// focused window follows.
fn fake_key(
    conn: &x11rb::rust_connection::RustConnection,
    keycode: u16,
    press: bool,
) -> Result<(), InjectError> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
    use x11rb::protocol::xtest::ConnectionExt as _;
    let keycode = u8::try_from(keycode)
        .map_err(|_| InjectError::new("The keymap reports an impossible keycode."))?;
    conn.xtest_fake_input(
        if press {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        },
        keycode,
        x11rb::CURRENT_TIME,
        0,
        0,
        0,
        0,
    )
    .map_err(|e| InjectError::new(format!("XTEST injection failed: {e}")))?;
    conn.flush()
        .map_err(|e| InjectError::new(format!("XTEST injection failed: {e}")))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Pure Wayland: the desktop portal (libei/EIS) through enigo
// ---------------------------------------------------------------------------

fn build_libei() -> Result<LinuxInjector, Refusal> {
    // A held key never survives the injector: enigo releases on drop too.
    let settings = enigo::Settings {
        release_keys_when_dropped: true,
        ..Default::default()
    };
    // enigo's libei path unwraps when the desktop portal is missing, and
    // the portal call can hang (an approval nobody answers, a wedged
    // portal). The construction therefore runs on its own thread under a
    // deadline, guarded against the panic; a hang becomes the refusal
    // below. If the thread never answers it stays parked on the portal
    // call — one thread, refused fast, and the injector it would have
    // built is dropped (enigo releases any keys on drop).
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("remote-libei-probe".to_string())
        .spawn(move || {
            let _ = tx.send(crate::crash::guard(|| enigo::Enigo::new(&settings)));
        })
        .map_err(|_| Refusal::platform("Could not start the input probe thread."))?;
    let built = rx.recv_timeout(PORTAL_TIMEOUT).map_err(|_| {
        Refusal::platform(
            "The desktop portal did not answer within 5 seconds (it may be missing or waiting for an approval nobody gave). Run the app under X11/XWayland, or ask the session for the portal.",
        )
    })?;
    match built {
        Ok(Ok(enigo)) => Ok(LinuxInjector {
            backend: Backend::Libei(Box::new(enigo)),
        }),
        Ok(Err(e)) => Err(Refusal::platform(format!(
            "Could not open a Wayland input connection for the hotkey remote: {e}"
        ))),
        Err(_) => Err(Refusal::platform(
            "Wayland keyboard injection needs the desktop portal (KDE's RemoteDesktop portal). Run the app under X11/XWayland, or ask the session for the portal.",
        )),
    }
}

// ---------------------------------------------------------------------------
// The injector
// ---------------------------------------------------------------------------

impl LinuxInjector {
    fn key(&mut self, step: KeyStep, press: bool) -> Result<(), InjectError> {
        match &mut self.backend {
            Backend::X11(x11) => {
                let keysym = match step {
                    KeyStep::Mod(m) => mod_keysym(m),
                    KeyStep::Key(k) => keysym(k),
                };
                let keycode = *x11.keycodes.get(&keysym).ok_or_else(|| {
                    InjectError::new(format!("The X11 keymap has no key 0x{keysym:04X}"))
                })?;
                fake_key(&x11.conn, keycode, press)
            }
            Backend::Libei(enigo) => {
                use enigo::{Key, Keyboard as _};
                let key = match step {
                    KeyStep::Mod(m) => match m {
                        Mod::Control => Key::Control,
                        Mod::Alt => Key::Alt,
                        Mod::Shift => Key::Shift,
                    },
                    KeyStep::Key(k) => k.enigo(),
                };
                enigo
                    .key(
                        key,
                        if press {
                            enigo::Direction::Press
                        } else {
                            enigo::Direction::Release
                        },
                    )
                    .map_err(|e| InjectError::new(format!("input injection failed: {e}")))
            }
        }
    }
}

impl KeyInjector for LinuxInjector {
    fn name(&self) -> &'static str {
        match self.backend {
            Backend::X11(_) => "x11",
            Backend::Libei(_) => "wayland-portal",
        }
    }

    fn bring_to_front(&mut self, target: &TargetInfo) -> Result<(), Refusal> {
        match self.backend {
            Backend::X11(_) => bring_to_front_x11(target),
            Backend::Libei(_) => Err(Refusal::new(
                RefusalKind::BringToFront,
                "A pure Wayland session does not let this app bring windows to the front or verify which window is focused, so nothing was sent. Turn Bring to front off to send keys to whatever is focused, or run under X11/XWayland.",
            )),
        }
    }

    fn press(&mut self, step: KeyStep) -> Result<(), InjectError> {
        self.key(step, true)
    }

    fn release(&mut self, step: KeyStep) -> Result<(), InjectError> {
        self.key(step, false)
    }
}

// ---------------------------------------------------------------------------
// X11 bring to front (EWMH)
// ---------------------------------------------------------------------------

fn fail(reason: impl Into<String>) -> Refusal {
    Refusal::new(RefusalKind::BringToFront, reason)
}

/// Read one window-list or pid property as u32 words.
fn property_words(
    conn: &impl x11rb::connection::Connection,
    window: x11rb::protocol::xproto::Window,
    property: x11rb::protocol::xproto::Atom,
    max: usize,
) -> Vec<u32> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    let Some(reply) = conn
        .get_property(false, window, property, x11rb::NONE, 0, max as u32)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
    else {
        return Vec::new();
    };
    if reply.format != 32 {
        return Vec::new();
    }
    reply
        .value
        .chunks(4)
        .filter_map(|word| word.try_into().ok().map(u32::from_le_bytes))
        .take(max)
        .collect()
}

fn intern(
    conn: &impl x11rb::connection::Connection,
    name: &[u8],
) -> Option<x11rb::protocol::xproto::Atom> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    conn.intern_atom(false, name)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.atom)
}

/// The EWMH client messages that unminimise and activate a window, as pure
/// data: `(destination window, event mask, event)` per message, in send
/// order. Both go to the root window with `SubstructureRedirect |
/// SubstructureNotify` — the mask a window manager watches — and carry the
/// client window in the event's `window` field, as the EWMH requires. The
/// state message removes the hidden state (action 0 = REMOVE; action 1 would
/// add it, i.e. minimise the window) and only goes out when the window is
/// hidden; the active-window message asks for the activation itself
/// (source 2, CurrentTime).
fn bring_to_front_messages(
    root: u32,
    window: u32,
    wm_state: u32,
    wm_state_hidden: u32,
    active_window: u32,
    hidden: bool,
) -> Vec<(u32, u32, x11rb::protocol::xproto::ClientMessageEvent)> {
    use x11rb::protocol::xproto::{
        ClientMessageData, ClientMessageEvent, EventMask, CLIENT_MESSAGE_EVENT,
    };
    let mask = EventMask::from(
        u32::from(EventMask::SUBSTRUCTURE_NOTIFY) | u32::from(EventMask::SUBSTRUCTURE_REDIRECT),
    );
    let mut out = Vec::new();
    if hidden {
        out.push((
            root,
            u32::from(mask),
            ClientMessageEvent {
                response_type: CLIENT_MESSAGE_EVENT,
                format: 32,
                sequence: 0,
                window,
                type_: wm_state,
                data: ClientMessageData::from([0, wm_state_hidden, 0, 0, 0]),
            },
        ));
    }
    out.push((
        root,
        u32::from(mask),
        ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window,
            type_: active_window,
            data: ClientMessageData::from([2, x11rb::CURRENT_TIME, 0, 0, 0]),
        },
    ));
    out
}

/// The EWMH bring-to-front: find the window by pid, unminimise, activate,
/// focus, verify. A fresh connection per call keeps this simple and stateless.
fn bring_to_front_x11(target: &TargetInfo) -> Result<(), Refusal> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, EventMask, InputFocus};

    if target.pid == 0 {
        return Err(fail(
            "The simulator's window could not be identified, so it cannot be brought to the front.",
        ));
    }
    let (conn, screen_num) = x11rb::connect(None)
        .map_err(|e| fail(format!("Could not connect to the X11 display: {e}")))?;
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Err(fail("The X11 display has no screens."));
    };
    let root = screen.root;
    let (
        Some(client_list),
        Some(wm_pid),
        Some(active_window),
        Some(wm_state),
        Some(wm_state_hidden),
    ) = (
        intern(&conn, b"_NET_CLIENT_LIST"),
        intern(&conn, b"_NET_WM_PID"),
        intern(&conn, b"_NET_ACTIVE_WINDOW"),
        intern(&conn, b"_NET_WM_STATE"),
        intern(&conn, b"_NET_WM_STATE_HIDDEN"),
    )
    else {
        return Err(fail(
            "This X11 window manager does not publish the window list the remote needs to bring the simulator to the front.",
        ));
    };

    // The window of the simulator's process. (`Window` and `Atom` are plain
    // u32 aliases in x11rb.)
    let mut window: Option<u32> = None;
    for candidate in property_words(&conn, root, client_list, 512) {
        let pids = property_words(&conn, candidate, wm_pid, 1);
        if pids.first().copied() == Some(target.pid) {
            window = Some(candidate);
            break;
        }
    }
    let Some(window) = window else {
        return Err(fail(format!(
            "No window of {} was found to bring to the front.",
            target.label
        )));
    };

    // Unminimise when hidden, then activate and focus: both messages go to
    // the root with the substructure masks and the client window in the
    // event (the construction is pinned by the tests below).
    let states = property_words(&conn, window, wm_state, 32);
    let hidden = states.contains(&wm_state_hidden);
    for (destination, event_mask, event) in bring_to_front_messages(
        root,
        window,
        wm_state,
        wm_state_hidden,
        active_window,
        hidden,
    ) {
        let _ = conn.send_event(false, destination, EventMask::from(event_mask), event);
    }
    let _ = conn.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME);
    let _ = conn.flush();

    // Verify it actually became active before any key goes out.
    for _ in 0..10 {
        let active = property_words(&conn, root, active_window, 1);
        if active.first().copied() == Some(window) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(fail(format!(
        "{} could not be brought to the front (another window is focused). Nothing was sent.",
        target.label
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_follows_the_environment() {
        // The probe reads the environment; the decision table is the tested
        // part: a DISPLAY means X11, only a pure Wayland session goes to
        // the portal, nothing without a display.
        let table = [
            // (DISPLAY, WAYLAND_DISPLAY, choice)
            (Some(":0"), Some("wayland-0"), Some(Mode::X11)),
            (Some(":0"), None, Some(Mode::X11)),
            (None, Some("wayland-0"), Some(Mode::Libei)),
            (None, None, None),
        ];
        for (display, wayland, choice) in table {
            assert_eq!(backend_choice(display.is_some(), wayland.is_some()), choice);
        }
    }

    #[test]
    fn every_key_has_its_own_keysym() {
        let mut seen = std::collections::BTreeSet::new();
        for tok in KeyTok::ALL {
            let ks = keysym(tok);
            assert!(ks != 0, "{tok:?} has no keysym");
            assert!(seen.insert(ks), "duplicate keysym 0x{ks:04X} for {tok:?}");
        }
        // The modifiers sit outside the key range and among themselves.
        for m in Mod::ALL_ORDERED {
            let ks = mod_keysym(m);
            assert!(seen.insert(ks), "duplicate modifier keysym 0x{ks:04X}");
        }
        // The letters and digits are the ASCII codes, the arrows and F-keys
        // the standard X keysyms: a few pins so the table cannot drift.
        assert_eq!(keysym(KeyTok::A), 0x61);
        assert_eq!(keysym(KeyTok::Z), 0x7A);
        assert_eq!(keysym(KeyTok::Num0), 0x30);
        assert_eq!(keysym(KeyTok::Up), 0xFF52);
        assert_eq!(keysym(KeyTok::F5), 0xFFC2);
        assert_eq!(keysym(KeyTok::Space), 0x20);
        assert_eq!(mod_keysym(Mod::Control), 0xFFE3);
        assert_eq!(mod_keysym(Mod::Shift), 0xFFE1);
        assert_eq!(mod_keysym(Mod::Alt), 0xFFE9);
    }

    #[test]
    fn the_needed_list_covers_every_key_and_modifier() {
        let needed = needed_keysyms();
        assert_eq!(needed.len(), KeyTok::ALL.len() + 3);
        let unique: std::collections::BTreeSet<_> = needed.iter().copied().collect();
        assert_eq!(unique.len(), needed.len());
    }

    #[test]
    fn the_ewmh_messages_reach_the_root_with_the_client_window_and_the_right_actions() {
        use x11rb::protocol::xproto::EventMask;
        // Fake atoms and windows: the construction is pure data.
        let (root, window, wm_state, hidden, active) = (1u32, 42u32, 100u32, 101u32, 102u32);
        let want_mask =
            u32::from(EventMask::SUBSTRUCTURE_NOTIFY) | u32::from(EventMask::SUBSTRUCTURE_REDIRECT);

        // Hidden: the state message (REMOVE, action 0) then the activate.
        let messages = bring_to_front_messages(root, window, wm_state, hidden, active, true);
        assert_eq!(messages.len(), 2, "a hidden window gets both messages");
        for (destination, mask, event) in &messages {
            // Both go to the root, watched with the substructure masks…
            assert_eq!(*destination, root);
            assert_eq!(*mask, want_mask);
            // …and carry the client window, not the root, in the event.
            assert_eq!(event.window, window);
            assert_eq!(event.format, 32);
        }
        let (_, _, state_event) = &messages[0];
        assert_eq!(state_event.type_, wm_state);
        assert_eq!(
            state_event.data.as_data32(),
            [0, hidden, 0, 0, 0],
            "action 0 removes the hidden state (1 would add it, minimising)"
        );
        let (_, _, activate_event) = &messages[1];
        assert_eq!(activate_event.type_, active);
        assert_eq!(
            activate_event.data.as_data32(),
            [2, x11rb::CURRENT_TIME, 0, 0, 0],
            "source 2 (the window itself), CurrentTime, no requestor"
        );

        // Not hidden: only the activate message, same shape.
        let messages = bring_to_front_messages(root, window, wm_state, hidden, active, false);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].2.type_, active);
        assert_eq!(
            messages[0].2.data.as_data32(),
            [2, x11rb::CURRENT_TIME, 0, 0, 0]
        );
        assert_eq!(messages[0].2.window, window);
    }
}
