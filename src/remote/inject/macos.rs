//! The macOS backend: keys through enigo's CGEvent path, and the bring to
//! front through `NSRunningApplication` — the simulator app is activated by
//! its process id and verified frontmost before any key goes out (the
//! `BringToFront` toggle's rule). When the process has no application
//! (or activation does not take), nothing is sent and the refusal says so.

use std::time::Duration;

use super::{InjectError, KeyInjector, KeyStep, Refusal, RefusalKind, TargetInfo};
use crate::remote::keys::Mod;

pub struct MacInjector {
    enigo: enigo::Enigo,
}

pub fn probe() -> Result<Box<dyn KeyInjector>, Refusal> {
    let settings = enigo::Settings {
        release_keys_when_dropped: true,
        ..Default::default()
    };
    let enigo = enigo::Enigo::new(&settings)
        .map_err(|e| Refusal::platform(format!("Could not open an input connection: {e}")))?;
    Ok(Box::new(MacInjector { enigo }))
}

impl MacInjector {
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

impl KeyInjector for MacInjector {
    fn name(&self) -> &'static str {
        "macos"
    }

    fn bring_to_front(&mut self, target: &TargetInfo) -> Result<(), Refusal> {
        use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
        if target.pid == 0 {
            return Err(Refusal::new(
                RefusalKind::BringToFront,
                "The simulator's window could not be identified, so it cannot be brought to the front.",
            ));
        }
        // Only user applications are tracked; a simulator without an
        // application has no window to bring forward.
        let Some(app) =
            unsafe { NSRunningApplication::runningApplicationWithProcessIdentifier(target.pid as _) }
        else {
            return Err(Refusal::new(
                RefusalKind::BringToFront,
                format!(
                    "No application window of {} was found to bring to the front.",
                    target.label
                ),
            ));
        };
        unsafe {
            app.activateWithOptions(
                NSApplicationActivationOptions::ActivateAllWindows,
            );
        }
        // Verify it actually became frontmost before any key goes out.
        for _ in 0..20 {
            if unsafe { app.isActive() } {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(Refusal::new(
            RefusalKind::BringToFront,
            format!(
                "{} could not be brought to the front (another app is focused). Nothing was sent.",
                target.label
            ),
        ))
    }

    fn press(&mut self, step: KeyStep) -> Result<(), InjectError> {
        self.key(step, enigo::Direction::Press)
    }

    fn release(&mut self, step: KeyStep) -> Result<(), InjectError> {
        self.key(step, enigo::Direction::Release)
    }
}
