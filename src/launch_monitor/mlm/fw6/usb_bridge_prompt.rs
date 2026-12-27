//! Asks how the unit's USB network link is to be provided on macOS. Shared by
//! the MLM2PRO (FW 6) and MLM2XPRO panels, with one saved choice
//! (`Monitors/Mlm2Pro/UsbBridge`): selecting USB mode on the Settings page
//! opens this window, and the "USB Bridge Setup..." button reopens it.
//!
//! macOS has no RNDIS driver, so the link needs a user-space bridge: either
//! the third-party [TetherKit] app/CLI, or this project's own
//! `mlm2pro-usb-bridge` helper ([`crate::launch_monitor::mlm2pro::usb`]).
//! Linux and Windows get the link from their built-in RNDIS drivers and never
//! show this window.
//!
//! [TetherKit]: https://github.com/XiaoMiku01/TetherKit

use crate::launch_monitor::mlm2pro::settings::UsbBridge;
use crate::launch_monitor::mlm2pro::usb;
use crate::launch_monitor::MonitorUiContext;
use crate::state::SharedContext;
use crate::ui::theme::{self, copyable_field};
use eframe::egui;
use std::path::{Path, PathBuf};

/// Whether this operating system needs a user-space USB bridge at all.
pub fn bridge_needed() -> bool {
    std::env::consts::OS == "macos"
}

/// Pure decision for opening the window when the Settings page edits the
/// connection mode: only an actual edit to USB mode on macOS opens it. The
/// caller says whether its own unit's mode is USB, so both units share this.
pub fn should_open_prompt(edited: bool, usb_mode: bool, macos: bool) -> bool {
    edited && macos && usb_mode
}

#[derive(Default)]
pub struct UsbBridgePrompt {
    /// The option selected in the window; `None` until the saved setting (or
    /// a click) fills it in.
    choice: Option<UsbBridge>,
    /// Set when Save persisted the choice, so the panel can refresh the
    /// Settings page draft.
    pub saved: bool,
    /// What came of the last click on "Start Bridge".
    started: Option<Result<(), String>>,
}

/// The helper as the macOS release ships it: next to the app's own program.
fn helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.with_file_name("mlm2pro-usb-bridge"))
}

/// `sudo '<helper>'`, whatever characters the path contains.
fn sudo_command(helper: &Path) -> String {
    let path = helper.to_string_lossy().replace('\'', r"'\''");
    format!("sudo '{path}'")
}

/// The script Terminal runs: macOS asks for the password there, and the bridge
/// runs for as long as that window is open.
fn start_script(helper: &Path) -> String {
    format!(
        "#!/bin/sh\n\
         clear\n\
         echo 'Rapsodo USB bridge'\n\
         echo\n\
         echo 'Enter your Mac password to start it. macOS lets only an administrator'\n\
         echo 'add a network connection. The password goes to macOS, not to the app,'\n\
         echo 'and nothing shows while you type it.'\n\
         echo\n\
         echo 'Keep this window open while you play. Press Control-C to stop.'\n\
         echo\n\
         until {command}; do\n\
         \x20 echo\n\
         \x20 echo 'The bridge is not running. Check that the unit is on and plugged in,'\n\
         \x20 echo 'then press Return to try again.'\n\
         \x20 read -r _ || exit 1\n\
         done\n",
        command = sudo_command(helper)
    )
}

/// Open the helper in a Terminal window.
fn start_helper(helper: &Path) -> Result<(), String> {
    if !helper.is_file() {
        return Err("The built-in bridge is missing from this copy of the app. \
                    Download the app again, or use TetherKit."
            .to_string());
    }
    let dir = tempfile_dir()?;
    let script = dir.join("Launch Monitor USB Bridge.command");
    let failed = |e: std::io::Error| format!("Could not start the bridge: {e}");
    std::fs::write(&script, start_script(helper)).map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .map_err(failed)?;
    }
    let status = std::process::Command::new("/usr/bin/open")
        .args(["-a", "Terminal"])
        .arg(&script)
        .status()
        .map_err(failed)?;
    if status.success() {
        Ok(())
    } else {
        Err("Could not open Terminal. Use the command below instead.".to_string())
    }
}

/// A new directory only this user can write to: the script in it asks for the
/// administrator password.
fn tempfile_dir() -> Result<PathBuf, String> {
    let dir =
        std::env::temp_dir().join(format!("mlm2pro-usb-bridge-{:016x}", rand::random::<u64>()));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|e| format!("Could not start the bridge: {e}"))?;
    Ok(dir)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Save,
    Close,
}

pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro_usb_bridge_prompt")
}

impl UsbBridgePrompt {
    /// Draw the window. Returns `false` once it is done with.
    pub fn render(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) -> bool {
        let scale_percent = cx
            .state
            .settings
            .application_settings
            .clamped_ui_scale_percent();
        let mut pressed = None;
        let still_open = theme::show_secondary_window(
            egui_ctx,
            viewport_id(),
            "USB Bridge",
            [600.0, 620.0],
            [460.0, 440.0],
            scale_percent,
            |_, ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| pressed = self.content(ui, cx));
            },
        );
        match pressed {
            Some(Button::Save) => {
                self.save(cx.ctx);
                false
            }
            None if still_open => true,
            Some(Button::Close) | None => false,
        }
    }

    fn content(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) -> Option<Button> {
        let saved_choice = cx.state.settings.monitors.mlm2pro.usb.usb_bridge;
        let mut selected = *self.choice.get_or_insert(saved_choice);

        theme::section_title(ui, "How should the USB link be provided?");
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(
                "Over USB the unit acts as a network adapter, and macOS has no \
                 driver for this kind. A small bridge program fills the gap. Pick \
                 one of the two below, and plug the unit in with a data-capable \
                 USB-C cable.\n\n\
                 Both ask for your Mac password, because macOS lets only an \
                 administrator add a network connection. You type it into macOS's own \
                 prompt; this app never sees it.",
            )
            .weak()
            .size(13.0),
        );
        ui.add_space(6.0);

        // Live link status: the app connects as soon as any bridge provides
        // a 192.168.36.x address, whichever option is chosen.
        ui.horizontal(|ui| match usb::detect_usb_device_ip() {
            Some(ip) => {
                theme::pill(ui, "USB link ready", theme::good(ui.ctx()));
                ui.label(
                    egui::RichText::new(format!("Device at {ip}"))
                        .weak()
                        .size(13.0),
                );
            }
            None => {
                theme::pill(
                    ui,
                    "No USB link yet",
                    theme::idle(&theme::Palette::of(ui.ctx())),
                );
                ui.label(
                    egui::RichText::new("Start your bridge below, then reconnect.")
                        .weak()
                        .size(13.0),
                );
            }
        });
        ui.separator();

        for bridge in UsbBridge::ALL {
            ui.radio_value(
                &mut selected,
                bridge,
                egui::RichText::new(bridge.label()).strong(),
            );
            ui.label(egui::RichText::new(bridge.hint()).weak().size(13.0));
            if selected == bridge {
                self.details(ui, bridge, cx.ctx);
            }
            ui.add_space(6.0);
        }
        self.choice = Some(selected);
        ui.separator();

        let mut pressed = None;
        ui.horizontal_wrapped(|ui| {
            if ui.add(theme::accent_button(ui.ctx(), "Save")).clicked() {
                pressed = Some(Button::Save);
            }
            if ui.button("Close").clicked() {
                pressed = Some(Button::Close);
            }
        });
        ui.label(
            egui::RichText::new(
                "You can change this later with the USB Bridge Setup button in \
                 Settings.",
            )
            .weak()
            .size(13.0),
        );
        pressed
    }

    /// The steps one option needs. Neither may ask the user to build anything.
    fn details(&mut self, ui: &mut egui::Ui, bridge: UsbBridge, ctx: &SharedContext) {
        match bridge {
            UsbBridge::TetherKit => {
                ui.add_space(2.0);
                copyable_field(ui, "Install", "brew install XiaoMiku01/tap/tetherkit-cli");
                copyable_field(ui, "Run", "sudo tetherkit-cli --vid 2207 --pid 0019");
                copyable_field(ui, "Then", "sudo ipconfig set feth0 DHCP");
                ui.label(
                    egui::RichText::new(
                        "Keep it running, then press Connect in this app. The GUI \
                         app (TetherKit.app) does the same in three clicks: \
                         github.com/XiaoMiku01/TetherKit",
                    )
                    .weak()
                    .size(13.0),
                );
            }
            UsbBridge::BuiltIn => {
                ui.add_space(2.0);
                let helper = helper_path();
                if ui.button("Start Bridge").clicked() {
                    self.started = Some(match &helper {
                        Some(helper) => start_helper(helper),
                        None => Err("Could not find the app's own folder.".to_string()),
                    });
                    self.choice = Some(bridge);
                    self.save(ctx);
                }
                match &self.started {
                    Some(Ok(())) => {
                        ui.label("Enter your Mac password in the Terminal window.");
                    }
                    Some(Err(e)) => {
                        ui.label(egui::RichText::new(e).color(theme::error(ui.ctx())));
                    }
                    None => {}
                }
                ui.label(
                    egui::RichText::new(
                        "Opens a Terminal window that asks for your password; nothing \
                         shows while you type it. Keep that window open while you \
                         play, and press Connect in this app. Start the bridge again \
                         after restarting the Mac. If it misbehaves, switch to \
                         TetherKit.",
                    )
                    .weak()
                    .size(13.0),
                );
                if let Some(helper) = helper {
                    ui.label(
                        egui::RichText::new("Or run it in Terminal yourself:")
                            .weak()
                            .size(13.0),
                    );
                    copyable_field(ui, "Run", &sudo_command(&helper));
                }
            }
        }
    }

    fn save(&mut self, ctx: &SharedContext) {
        let Some(bridge) = self.choice else { return };
        ctx.update_settings(|s| s.monitors.mlm2pro.usb.usb_bridge = bridge);
        self.saved = true;
    }
}

/// The panel-side glue both FW 6 panels (MLM2PRO and MLM2XPRO) use: the
/// open prompt, the "USB Bridge Setup..." button and the draft refresh after
/// a save. One copy, so the two units cannot drift apart.
#[derive(Default)]
pub struct UsbBridgeUi {
    prompt: Option<UsbBridgePrompt>,
    /// The prompt saved a choice the Settings page draft does not know yet.
    saved: bool,
    /// Whether the unit's mode was USB when last looked at, so the prompt
    /// opens when it becomes USB, whichever way it got there.
    last_usb: Option<bool>,
    /// Tests pretend to be on macOS.
    #[cfg(test)]
    pub force_macos: bool,
}

/// Whether the "USB Bridge Setup..." button shows: only where the OS has no
/// RNDIS driver. Either unit, same rule.
pub fn setup_button_shown(macos: bool) -> bool {
    macos
}

impl UsbBridgeUi {
    fn needed(&self) -> bool {
        #[cfg(test)]
        if self.force_macos {
            return true;
        }
        bridge_needed()
    }

    fn open(&mut self, ctx: &egui::Context) {
        self.prompt.get_or_insert_default();
        theme::focus_window(ctx, viewport_id());
    }

    /// Call every frame the connection mode is drawn.
    pub fn sync_mode(&mut self, ctx: &egui::Context, usb_mode: bool) {
        let Some(last) = self.last_usb.replace(usb_mode) else {
            // The first look records the mode without opening anything.
            return;
        };
        if should_open_prompt(last != usb_mode, usb_mode, self.needed()) {
            self.open(ctx);
        }
    }

    /// The "USB Bridge Setup..." button of the USB settings section.
    /// Returns whether the button was drawn.
    pub fn setup_button(&mut self, ui: &mut egui::Ui) -> bool {
        if !setup_button_shown(self.needed()) {
            return false;
        }
        ui.add_space(4.0);
        if ui
            .button("USB Bridge Setup...")
            .on_hover_text("Choose how this computer provides the unit's USB network link")
            .clicked()
        {
            self.open(ui.ctx());
        }
        true
    }

    /// Draw the window while open; call from the panel's `windows`.
    pub fn window(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        if let Some(prompt) = &mut self.prompt {
            let still_open = prompt.render(egui_ctx, cx);
            // Starting the built-in bridge saves the choice, too.
            self.saved |= std::mem::take(&mut prompt.saved);
            if !still_open {
                self.prompt = None;
            }
        }
    }

    /// Call from `sync_draft`: refresh the draft's choice once after a save.
    pub fn sync_draft(
        &mut self,
        draft: &mut crate::settings::AppSettings,
        saved: &crate::settings::AppSettings,
    ) {
        if std::mem::take(&mut self.saved) {
            draft
                .monitors
                .mlm2pro
                .usb
                .clone_from(&saved.monitors.mlm2pro.usb);
        }
    }

    #[cfg(test)]
    pub fn close_for_test(&mut self) {
        self.prompt = None;
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.prompt.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_only_opens_for_an_edit_to_usb_on_macos() {
        assert!(should_open_prompt(true, true, true));
        assert!(!should_open_prompt(false, true, true), "not an edit");
        assert!(!should_open_prompt(true, true, false), "not macOS");
        assert!(
            !should_open_prompt(true, false, true),
            "other modes need no bridge"
        );
    }

    /// The button rule and the saved-choice refresh are the same for both
    /// units: the one `Monitors/Mlm2Pro` choice feeds either panel's draft.
    #[test]
    fn both_units_share_the_button_rule_and_the_saved_choice() {
        assert!(setup_button_shown(true));
        assert!(!setup_button_shown(false));
        let mut saved = crate::settings::AppSettings::default();
        saved.monitors.mlm2pro.usb.usb_bridge = UsbBridge::BuiltIn;
        let mut draft = crate::settings::AppSettings::default();
        let mut ui = UsbBridgeUi::default();
        ui.sync_draft(&mut draft, &saved);
        assert_ne!(
            draft.monitors.mlm2pro.usb, saved.monitors.mlm2pro.usb,
            "nothing saved yet"
        );
        ui.saved = true;
        ui.sync_draft(&mut draft, &saved);
        assert_eq!(draft.monitors.mlm2pro.usb, saved.monitors.mlm2pro.usb);
        assert!(!ui.saved);
        // Off macOS the mode becoming USB opens nothing, for either unit.
        let egui_ctx = egui::Context::default();
        ui.sync_mode(&egui_ctx, false);
        ui.sync_mode(&egui_ctx, true);
        assert_eq!(ui.is_open(), bridge_needed());
    }

    #[test]
    fn bridge_labels_and_hints_are_filled_in() {
        for bridge in UsbBridge::ALL {
            assert!(!bridge.label().is_empty());
            assert!(!bridge.hint().is_empty());
        }
    }

    #[test]
    fn the_start_script_quotes_the_path() {
        let helper = Path::new("/Applications/Bob's Golf/mlm2pro-usb-bridge");
        let command = r"sudo '/Applications/Bob'\''s Golf/mlm2pro-usb-bridge'";
        assert_eq!(sudo_command(helper), command);
        let script = start_script(helper);
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(
            script.contains(&format!("\nuntil {command}; do\n")),
            "{script}"
        );
        #[cfg(unix)]
        {
            let check = std::process::Command::new("sh")
                .args(["-n", "-c", &script])
                .status();
            assert!(check.unwrap().success(), "{script}");
        }
    }

    #[test]
    fn a_missing_helper_is_reported() {
        let error = start_helper(Path::new("/nonexistent/mlm2pro-usb-bridge")).unwrap_err();
        assert!(error.contains("TetherKit"), "{error}");
    }

    /// Long option text and command lines have to fit the smallest window.
    #[test]
    fn everything_fits_the_smallest_window() {
        for bridge in UsbBridge::ALL {
            fits_the_smallest_window(bridge);
        }
    }

    fn fits_the_smallest_window(bridge: UsbBridge) {
        let temp_guard = crate::testdirs::TempDirGuard::new("usb-bridge-fits");
        let dir = temp_guard.path().join(format!(
            "mlm2pro-usb-bridge-fits-{bridge:?}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui = egui::Context::default();
        let state = ctx.snapshot();
        crate::ui::theme::apply(
            &egui,
            crate::ui::theme::theme_key(&state.settings.application_settings),
        );
        let mut prompt = UsbBridgePrompt {
            choice: Some(bridge),
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(460.0, 440.0));
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let output = egui.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    let cx = MonitorUiContext {
                        ctx: &ctx,
                        state: &state,
                    };
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| prompt.content(ui, &cx));
                });
            });
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let rect = text.visual_bounding_rect();
                    let clip = shape.clip_rect;
                    assert!(
                        !rect.is_positive()
                            || (rect.left() >= clip.left() - 1.0
                                && rect.right() <= clip.right().min(screen.right()) + 1.0),
                        "{:?} {rect:?}",
                        text.galley.text()
                    );
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
