//! The Windows backend: `SendInput` **scan codes**, not virtual keys.
//!
//! Games and simulators poll the raw input state, so every event carries
//! [`KEYEVENTF_SCANCODE`] (the key-up events too — `KEYEVENTF_KEYUP` ored
//! with it), and the arrow keys carry [`KEYEVENTF_EXTENDEDKEY`]. Modifiers
//! are pressed first and released in reverse by the sequence engine in
//! [`super`]; every tap holds its key at least [`MIN_TAP_HOLD_MS`].
//!
//! Two Windows-specific rules live here:
//! - **Administrator mismatch**: when the simulator runs elevated and this
//!   app does not, `SendInput` events are dropped silently by Windows. The
//!   check below refuses with a clear reason instead of letting keys vanish.
//!   A failed check (process gone, access denied) is not a refusal — only a
//!   known mismatch is.
//! - **Bring to front**: the simulator's window is found by its process id,
//!   restored when minimised, brought to the front and verified through
//!   `GetForegroundWindow` before any key goes out (the `BringToFront`
//!   toggle's rule: bring it forward, verify, and when that fails send
//!   nothing).
//!
//! The scan codes are the US-layout set-1 codes; the app never types
//! through a layout-dependent virtual-key path, so a non-US layout still
//! gets the documented keys (the simulators' own bindings are layout
//! dependent — that is the simulator's business, not the injector's).

use super::{InjectError, KeyInjector, KeyStep, Refusal, RefusalKind, TargetInfo};
use crate::remote::keys::{KeyTok, Mod};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, SW_RESTORE,
};

pub struct WinInjector;

pub fn probe() -> Result<Box<dyn KeyInjector>, Refusal> {
    Ok(Box::new(WinInjector))
}

/// The US set-1 scan code of a key, with the extended-key flag.
fn scan_of(key: KeyTok) -> Option<(u8, bool)> {
    let (scan, extended) = match key {
        KeyTok::A => (0x1E, false),
        KeyTok::B => (0x30, false),
        KeyTok::C => (0x2E, false),
        KeyTok::D => (0x20, false),
        KeyTok::E => (0x12, false),
        KeyTok::F => (0x21, false),
        KeyTok::G => (0x22, false),
        KeyTok::H => (0x23, false),
        KeyTok::I => (0x17, false),
        KeyTok::J => (0x24, false),
        KeyTok::K => (0x25, false),
        KeyTok::L => (0x26, false),
        KeyTok::M => (0x32, false),
        KeyTok::N => (0x31, false),
        KeyTok::O => (0x18, false),
        KeyTok::P => (0x19, false),
        KeyTok::Q => (0x10, false),
        KeyTok::R => (0x13, false),
        KeyTok::S => (0x1F, false),
        KeyTok::T => (0x14, false),
        KeyTok::U => (0x16, false),
        KeyTok::V => (0x2F, false),
        KeyTok::W => (0x11, false),
        KeyTok::X => (0x2D, false),
        KeyTok::Y => (0x15, false),
        KeyTok::Z => (0x2C, false),
        KeyTok::Num0 => (0x0B, false),
        KeyTok::Num1 => (0x02, false),
        KeyTok::Num2 => (0x03, false),
        KeyTok::Num3 => (0x04, false),
        KeyTok::Num4 => (0x05, false),
        KeyTok::Num5 => (0x06, false),
        KeyTok::Num6 => (0x07, false),
        KeyTok::Num7 => (0x08, false),
        KeyTok::Num8 => (0x09, false),
        KeyTok::Num9 => (0x0A, false),
        KeyTok::F1 => (0x3B, false),
        KeyTok::F2 => (0x3C, false),
        KeyTok::F3 => (0x3D, false),
        KeyTok::F4 => (0x3E, false),
        KeyTok::F5 => (0x3F, false),
        KeyTok::F6 => (0x40, false),
        KeyTok::F7 => (0x41, false),
        KeyTok::F8 => (0x42, false),
        KeyTok::F9 => (0x43, false),
        KeyTok::F10 => (0x44, false),
        KeyTok::F11 => (0x57, false),
        KeyTok::F12 => (0x58, false),
        KeyTok::Up => (0x48, true),
        KeyTok::Down => (0x50, true),
        KeyTok::Left => (0x4B, true),
        KeyTok::Right => (0x4D, true),
        KeyTok::Space => (0x39, false),
        KeyTok::Enter => (0x1C, false),
        KeyTok::Escape => (0x01, false),
        KeyTok::Tab => (0x0F, false),
        KeyTok::Backspace => (0x0E, false),
        KeyTok::Delete => (0x53, true),
        KeyTok::Home => (0x47, true),
        KeyTok::End => (0x4F, true),
        KeyTok::PageUp => (0x49, true),
        KeyTok::PageDown => (0x51, true),
        KeyTok::Minus => (0x0C, false),
        KeyTok::Equal => (0x0D, false),
        KeyTok::Comma => (0x33, false),
        KeyTok::Period => (0x34, false),
        KeyTok::Slash => (0x35, false),
    };
    Some((scan, extended))
}

/// The scan code of a modifier (the left one; the app's combos never use
/// the right-hand modifiers).
fn scan_of_mod(m: Mod) -> u8 {
    match m {
        Mod::Control => 0x1D,
        Mod::Alt => 0x38,
        Mod::Shift => 0x2A,
    }
}

/// One `SendInput` event: the scan code with the flags the simulator needs.
fn send_step(step: KeyStep, up: bool) -> Result<(), InjectError> {
    let (scan, extended) = match step {
        KeyStep::Mod(m) => (scan_of_mod(m), false),
        KeyStep::Key(k) => scan_of(k).expect("every allow-listed key has a scan code"),
    };
    let mut flags = KEYEVENTF_SCANCODE.0;
    // The key-up carries the scancode too: without it Windows would read
    // the release as a virtual-key event the polling game never sees.
    if up {
        flags |= KEYEVENTF_KEYUP.0;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY.0;
    }
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: u16::from(scan),
                dwFlags: KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    if sent != 1 {
        let err = unsafe { windows::Win32::Foundation::GetLastError() };
        return Err(InjectError::new(format!(
            "Windows refused the key event ({sent} of 1 sent, error {})",
            err.0
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Administrator check
// ---------------------------------------------------------------------------

use windows::Win32::Foundation::{CloseHandle, HANDLE};

/// Whether a process token says the process runs elevated. `None` when it
/// cannot be determined (gone, no access): the caller only refuses on a
/// known mismatch, never on an unanswered check.
fn elevated(handle: HANDLE) -> Option<bool> {
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::OpenProcessToken;
    let mut token = HANDLE(std::ptr::null_mut());
    unsafe { OpenProcessToken(handle, TOKEN_QUERY, &mut token) }.ok()?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(std::ptr::addr_of_mut!(elevation).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    if result.is_err() {
        return None;
    }
    Some(elevation.TokenIsElevated != 0)
}

/// Whether a process runs elevated, by pid.
fn process_elevated(pid: u32) -> Option<bool> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let result = elevated(handle);
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

/// The app's own elevation.
fn self_elevated() -> Option<bool> {
    use windows::Win32::System::Threading::GetCurrentProcess;
    elevated(unsafe { GetCurrentProcess() })
}

// ---------------------------------------------------------------------------
// Bring to front
// ---------------------------------------------------------------------------

struct FindState {
    pid: u32,
    found: Vec<HWND>,
}

unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut FindState);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == state.pid && IsWindowVisible(hwnd).as_bool() {
        state.found.push(hwnd);
    }
    // Keep enumerating: a process can own several windows.
    BOOL::from(true)
}

/// Find the simulator's visible windows by process id.
fn windows_of_pid(pid: u32) -> Vec<HWND> {
    let mut state = FindState {
        pid,
        found: Vec::new(),
    };
    let lparam = LPARAM(std::ptr::addr_of_mut!(state) as isize);
    unsafe {
        let _ = EnumWindows(Some(collect_window), lparam);
    }
    state.found
}

impl KeyInjector for WinInjector {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn prepare(&mut self, target: &TargetInfo) -> Result<(), Refusal> {
        if target.pid == 0 {
            return Ok(());
        }
        // Only a known mismatch refuses: a failed check must not block a
        // working setup.
        let theirs = process_elevated(target.pid);
        let ours = self_elevated();
        if theirs == Some(true) && ours == Some(false) {
            return Err(Refusal::new(
                RefusalKind::Admin,
                format!(
                    "{} is running as administrator and this app is not, so Windows would drop the keys silently. Run this app as administrator, or the simulator without elevation.",
                    target.label
                ),
            ));
        }
        Ok(())
    }

    fn bring_to_front(&mut self, target: &TargetInfo) -> Result<(), Refusal> {
        if target.pid == 0 {
            return Err(Refusal::new(
                RefusalKind::BringToFront,
                "The simulator's window could not be identified, so it cannot be brought to the front.",
            ));
        }
        let windows = windows_of_pid(target.pid);
        let Some(hwnd) = windows.first().copied() else {
            return Err(Refusal::new(
                RefusalKind::BringToFront,
                format!(
                    "No visible {} window was found to bring to the front.",
                    target.label
                ),
            ));
        };
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        // Verify it actually became foreground before any key goes out.
        for _ in 0..10 {
            let foreground = unsafe { GetForegroundWindow() };
            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(foreground, Some(&mut pid));
            }
            if pid == target.pid {
                // The right process is in front — the key can go out.
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Err(Refusal::new(
            RefusalKind::BringToFront,
            format!(
                "{} could not be brought to the front (another window is focused). Nothing was sent.",
                target.label
            ),
        ))
    }

    fn press(&mut self, step: KeyStep) -> Result<(), InjectError> {
        send_step(step, false)
    }

    fn release(&mut self, step: KeyStep) -> Result<(), InjectError> {
        send_step(step, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_allow_listed_key_has_a_scan_code() {
        for key in KeyTok::ALL {
            assert!(scan_of(key).is_some(), "{key:?} missing");
        }
    }

    #[test]
    fn the_arrow_keys_carry_the_extended_flag() {
        for key in [KeyTok::Up, KeyTok::Down, KeyTok::Left, KeyTok::Right] {
            assert!(scan_of(key).expect("scan").1, "{key:?} must be extended");
        }
        // The letters and the space do not.
        assert!(!scan_of(KeyTok::A).expect("scan").1);
        assert!(!scan_of(KeyTok::Space).expect("scan").1);
    }

    #[test]
    fn modifiers_have_their_left_scan_codes() {
        assert_eq!(scan_of_mod(Mod::Control), 0x1D);
        assert_eq!(scan_of_mod(Mod::Shift), 0x2A);
        assert_eq!(scan_of_mod(Mod::Alt), 0x38);
    }
}
