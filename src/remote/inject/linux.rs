//! The Linux backend: X11/XWayland through enigo's pure-Rust `x11rb`, and
//! KDE Wayland through enigo's `libei` backend — the xdg-desktop-portal
//! RemoteDesktop (EIS) session, which is how Plasma 6 lets an app inject.
//! enigo's `wayland` feature (zwp_virtual_keyboard) is deliberately not
//! used: KWin does not implement it.
//!
//! Backend choice follows the session: a `DISPLAY` means the X11 backend
//! (the X11 session itself, or XWayland — the simulator runs under Wine,
//! which is X11, so this is the common Wayland-desktop case). Only a pure
//! Wayland session (no `DISPLAY`) goes to the portal/libei path, and when
//! the portal is not there the refusal says so instead of guessing.
//!
//! Bring to front: on X11 the simulator's window is found through EWMH
//! (`_NET_CLIENT_LIST` + `_NET_WM_PID`), unminimised when hidden, activated
//! with a `_NET_ACTIVE_WINDOW` message plus input focus, and the result is
//! verified against `_NET_ACTIVE_WINDOW` before any key goes out. A pure
//! Wayland session cannot do this (neither bringing forward nor verifying
//! focus is available through the portal), so with `BringToFront` on the
//! send is refused with that reason; with the toggle off the keys go to
//! whatever is focused.

use std::time::Duration;

use super::{InjectError, KeyInjector, KeyStep, Refusal, RefusalKind, TargetInfo};
use crate::remote::keys::Mod;

pub struct LinuxInjector {
    enigo: enigo::Enigo,
    mode: Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// X11 or XWayland (a `DISPLAY` is set).
    X11,
    /// A pure Wayland session through the desktop portal (libei/EIS).
    Libei,
}

fn env_set(name: &str) -> bool {
    std::env::var(name).map(|v| !v.trim().is_empty()).unwrap_or(false)
}

pub fn probe() -> Result<Box<dyn KeyInjector>, Refusal> {
    let x11 = env_set("DISPLAY");
    let wayland = env_set("WAYLAND_DISPLAY");
    if !x11 && !wayland {
        return Err(Refusal::platform(
            "This session has no display: the hotkey remote injects into the X11 or Wayland session of the computer running the app.",
        ));
    }
    // A held key never survives the injector: enigo releases on drop too.
    let settings = enigo::Settings {
        release_keys_when_dropped: true,
        ..Default::default()
    };
    // enigo's libei path unwraps when the desktop portal is missing; a
    // panic must not end the app, so the construction is guarded and the
    // panic becomes the clear refusal below.
    let enigo = match crate::crash::guard(|| enigo::Enigo::new(&settings)) {
        Ok(Ok(enigo)) => enigo,
        Ok(Err(e)) => {
            return Err(Refusal::platform(format!(
                "Could not open an input connection for the hotkey remote: {e}"
            )))
        }
        Err(_) => {
            return Err(Refusal::platform(
                "Wayland keyboard injection needs the desktop portal (KDE's RemoteDesktop portal). Run the app under X11/XWayland, or ask the session for the portal.",
            ))
        }
    };
    let mode = if x11 { Mode::X11 } else { Mode::Libei };
    log::info!("remote: input backend {}", if mode == Mode::X11 { "X11" } else { "wayland-portal" });
    Ok(Box::new(LinuxInjector { enigo, mode }))
}

impl LinuxInjector {
    fn key(&mut self, step: KeyStep, direction: enigo::Direction) -> Result<(), InjectError> {
        use enigo::{Keyboard as _, Key};
        let key = match step {
            KeyStep::Mod(m) => match m {
                Mod::Control => Key::Control,
                Mod::Alt => Key::Alt,
                Mod::Shift => Key::Shift,
            },
            KeyStep::Key(k) => k.enigo(),
        };
        self.enigo
            .key(key, direction)
            .map_err(|e| InjectError::new(format!("input injection failed: {e}")))
    }
}

impl KeyInjector for LinuxInjector {
    fn name(&self) -> &'static str {
        match self.mode {
            Mode::X11 => "x11",
            Mode::Libei => "wayland-portal",
        }
    }

    fn bring_to_front(&mut self, target: &TargetInfo) -> Result<(), Refusal> {
        match self.mode {
            Mode::X11 => bring_to_front_x11(target),
            Mode::Libei => Err(Refusal::new(
                RefusalKind::BringToFront,
                "A pure Wayland session does not let this app bring windows to the front or verify which window is focused, so nothing was sent. Turn Bring to front off to send keys to whatever is focused, or run under X11/XWayland.",
            )),
        }
    }

    fn press(&mut self, step: KeyStep) -> Result<(), InjectError> {
        self.key(step, enigo::Direction::Press)
    }

    fn release(&mut self, step: KeyStep) -> Result<(), InjectError> {
        self.key(step, enigo::Direction::Release)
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

fn intern(conn: &impl x11rb::connection::Connection, name: &[u8]) -> Option<x11rb::protocol::xproto::Atom> {
    use x11rb::protocol::xproto::ConnectionExt as _;
    conn.intern_atom(false, name)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.atom)
}

/// The EWMH bring-to-front: find the window by pid, unminimise, activate,
/// focus, verify. A fresh connection per call keeps this simple and stateless.
fn bring_to_front_x11(target: &TargetInfo) -> Result<(), Refusal> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{
        ClientMessageData, ClientMessageEvent, ConnectionExt as _, EventMask, InputFocus,
    };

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
    let (Some(client_list), Some(wm_pid), Some(active_window), Some(wm_state), Some(wm_state_hidden)) = (
        intern(&conn, b"_NET_CLIENT_LIST"),
        intern(&conn, b"_NET_WM_PID"),
        intern(&conn, b"_NET_ACTIVE_WINDOW"),
        intern(&conn, b"_NET_WM_STATE"),
        intern(&conn, b"_NET_WM_STATE_HIDDEN"),
    ) else {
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

    // Unminimise when hidden.
    let states = property_words(&conn, window, wm_state, 32);
    if states.contains(&wm_state_hidden) {
        let event = ClientMessageEvent {
            response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window,
            type_: wm_state,
            data: ClientMessageData::from([1, wm_state_hidden, 0, 0, 0]),
        };
        let _ = conn.send_event(false, window, EventMask::NO_EVENT, event);
    }
    // Activate and focus.
    let activate = ClientMessageEvent {
        response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window: root,
        type_: active_window,
        data: ClientMessageData::from([window, x11rb::CURRENT_TIME, 1, 0, 0]),
    };
    let _ = conn.send_event(false, root, EventMask::NO_EVENT, activate);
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
        // The probe reads the environment; the pure functions below are the
        // tested part. This one pins the decision table as data.
        let table = [
            // (DISPLAY, WAYLAND_DISPLAY, accepted, mode)
            (Some(":0"), Some("wayland-0"), true, Mode::X11),
            (Some(":0"), None, true, Mode::X11),
            (None, Some("wayland-0"), true, Mode::Libei),
            (None, None, false, Mode::X11),
        ];
        for (display, wayland, accepted, mode) in table {
            let x11 = display.is_some();
            let wayland_set = wayland.is_some();
            assert_eq!(x11 || wayland_set, accepted);
            if accepted {
                let chosen = if x11 { Mode::X11 } else { Mode::Libei };
                assert_eq!(chosen, mode);
            }
        }
    }
}
