//! The one Wi-Fi setup window of both MLM units. The MLM2PRO asks how it
//! is to get onto Wi-Fi ("Connect" opens this window in Wi-Fi mode as long as
//! nothing is configured, [`NativeWifiSettings::is_configured`]); the MLM2XPRO
//! has no scan or hotspot, so its window is the typed name and password with
//! the computer's own network preselected. Both save the one network through
//! [`super::wifi_credentials`].
//!
//! [`NativeWifiSettings::is_configured`]: crate::launch_monitor::mlm2pro::settings::NativeWifiSettings::is_configured

use crate::launch_monitor::mlm2pro::{Mlm2ProCommand, Mlm2ProView, WifiMode};
use crate::launch_monitor::{MonitorCommand, MonitorUiContext};
use crate::state::SharedContext;
use crate::ui::theme;
use eframe::egui;

/// What the unit accepts, in bytes.
const MAX_SSID_BYTES: usize = 32;
const MAX_PHRASE_BYTES: usize = 64;

/// Status banner text shown when a unit is not on the user's Wi-Fi yet.
pub const WIFI_SETUP_NEEDED_STATUS: &str = "WI-FI SETUP NEEDED, OPEN SETTINGS";

/// Tell the user `unit_name` is not on their Wi-Fi yet: sets the status
/// banner and shows a snackbar. Shared by MLM2PRO and MLM2XPRO so neither
/// backend silently disconnects without telling the user what to do.
pub fn notify_wifi_setup_needed(ctx: &SharedContext, unit_name: &str, unsent: bool) {
    let hint = if unsent {
        format!(
            "The {unit_name} is not on your Wi-Fi yet. Click \"Send Wi-Fi to {unit_name}\" in Settings."
        )
    } else {
        format!(
            "The {unit_name} is not on your Wi-Fi yet. Choose your network in Settings > Wi-Fi Setup."
        )
    };
    ctx.set_lm_status(WIFI_SETUP_NEEDED_STATUS);
    ctx.show_snackbar(&hint, 8);
}

/// What the user has entered so far.
#[derive(Default)]
pub struct WifiPrompt {
    unit: PromptUnit,
    /// The computer's network was offered once; a cleared box stays empty.
    prefilled: bool,
    choice: Option<WifiMode>,
    ssid: String,
    phrase: String,
    show_phrase: bool,
    /// A scan was asked for, so there may be a Bluetooth link that serves
    /// nothing else.
    scanned: bool,
    /// "Other network…" is picked: the name box stays up for a hidden or
    /// unscanned name even while the name box would otherwise be hidden.
    other: bool,
    /// Set by Save when the typed network is not the computer's: the line is
    /// drawn in the window (if it is still up) and shown as a message.
    warning: Option<String>,
}

/// Which unit the window serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptUnit {
    #[default]
    Mlm2Pro,
    Mlm2xPro,
}

impl PromptUnit {
    fn name(self) -> &'static str {
        match self {
            Self::Mlm2Pro => "MLM2PRO",
            Self::Mlm2xPro => "MLM2XPRO",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Save,
    Cancel,
}

pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("rapsodo_wifi_prompt")
}

/// One frame of an open prompt, the one lifecycle both panels share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptFrame {
    /// Rendered, still open, and its open condition still holds.
    Open,
    /// The prompt finished itself: Save, Cancel or the window's close.
    Finished,
    /// Stale: the open condition stopped holding — the network was
    /// configured elsewhere or the connection mode changed. The prompt
    /// saved nothing; the caller drops it, so it cannot overwrite a
    /// network set up in its place.
    Stale,
}

/// Render `prompt` and say what its frame means. Both panels open the
/// prompt from their intercept of Connect and re-check the open condition
/// every frame (it differs per unit; the panels compute it and pass it in),
/// so a prompt whose reason disappeared closes instead of overwriting a
/// network set up elsewhere.
pub fn frame(
    prompt: &mut WifiPrompt,
    egui_ctx: &egui::Context,
    cx: &MonitorUiContext<'_>,
    condition_holds: bool,
) -> PromptFrame {
    if !condition_holds {
        // Still drop the scan-only link, but never one a camera link is up
        // on (R3): `cancel` refuses while the camera link is connected.
        prompt.cancel(cx.ctx);
        return PromptFrame::Stale;
    }
    if prompt.render(egui_ctx, cx) {
        PromptFrame::Open
    } else {
        PromptFrame::Finished
    }
}

/// Run one frame of the open Wi-Fi prompt, clearing it on finish or stale and
/// recording whether the saved settings now carry a configured network.
pub fn drive_window(
    slot: &mut Option<WifiPrompt>,
    saved_flag: &mut bool,
    egui_ctx: &egui::Context,
    cx: &MonitorUiContext<'_>,
    condition_holds: bool,
) {
    let Some(prompt) = slot else {
        return;
    };
    match frame(prompt, egui_ctx, cx, condition_holds) {
        PromptFrame::Open => {}
        PromptFrame::Finished => {
            *slot = None;
            // Not after Cancel, which leaves the Settings page alone.
            *saved_flag = cx
                .ctx
                .read_ui(|ui| ui.settings.monitors.mlm2pro.native_wifi.is_configured());
        }
        // Configured elsewhere or the mode changed: the stale prompt
        // saved nothing and leaves the draft alone.
        PromptFrame::Stale => *slot = None,
    }
}

/// Copy the saved Wi-Fi credentials into the Settings draft once the prompt
/// has saved them, so a later Save on the Settings page does not wipe them.
pub fn sync_draft(
    saved_flag: &mut bool,
    draft: &mut crate::settings::AppSettings,
    saved: &crate::settings::AppSettings,
) {
    if std::mem::take(saved_flag) {
        draft
            .monitors
            .mlm2pro
            .native_wifi
            .clone_from(&saved.monitors.mlm2pro.native_wifi);
    }
}

impl WifiPrompt {
    /// The MLM2XPRO's window: always a home network, typed.
    pub fn for_xpro() -> Self {
        Self {
            unit: PromptUnit::Mlm2xPro,
            choice: Some(WifiMode::LocalNetwork),
            ..Self::default()
        }
    }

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
            format!("{} — Wi-Fi Setup", self.unit.name()),
            [560.0, 600.0],
            [440.0, 420.0],
            scale_percent,
            |_, ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| pressed = self.content(ui, cx));
            },
        );
        match pressed {
            Some(Button::Save) => {
                self.save_and_connect(cx.ctx);
                false
            }
            None if still_open => true,
            Some(Button::Cancel) | None => {
                self.cancel(cx.ctx);
                false
            }
        }
    }

    fn content(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) -> Option<Button> {
        let choices: &[(WifiMode, &str)] = match self.unit {
            PromptUnit::Mlm2Pro => &[
                (WifiMode::LocalNetwork, "Home Wi-Fi"),
                (WifiMode::DirectAp, "Hotspot"),
            ],
            PromptUnit::Mlm2xPro => &[],
        };
        if self.unit == PromptUnit::Mlm2xPro {
            theme::section_title(ui, "Which Wi-Fi network should the MLM2XPRO join?");
        } else {
            theme::section_title(ui, "How should the MLM2PRO connect?");
        }
        ui.add_space(6.0);
        for &(mode, label) in choices {
            ui.radio_value(
                &mut self.choice,
                Some(mode),
                egui::RichText::new(label).strong(),
            );
            ui.label(egui::RichText::new(mode.hint()).weak().size(13.0));
            ui.add_space(4.0);
        }
        if self.choice == Some(WifiMode::LocalNetwork) {
            ui.separator();
            self.home_wifi(ui, cx);
        }
        ui.separator();

        let mut pressed = None;
        ui.horizontal_wrapped(|ui| {
            let save = theme::accent_button(ui.ctx(), "Save & Connect");
            if ui.add_enabled(self.problem().is_none(), save).clicked() {
                pressed = Some(Button::Save);
            }
            if ui.button("Cancel").clicked() {
                pressed = Some(Button::Cancel);
            }
        });
        // Only after Save (never while typing): see `save_and_connect`.
        if let Some(warning) = &self.warning {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(warning)
                        .color(theme::warn(ui.ctx()))
                        .size(13.0),
                )
                .wrap(),
            );
        }
        if let Some(problem) = self.problem() {
            ui.label(egui::RichText::new(problem).weak().size(13.0));
        } else {
            ui.label(
                egui::RichText::new("You can change this later in Settings -> Wi-Fi Setup.")
                    .weak()
                    .size(13.0),
            );
        }
        pressed
    }

    fn home_wifi(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        let device = cx.state.mlm2pro();
        let xpro = self.unit == PromptUnit::Mlm2xPro;
        // The computer's own network: Home Wi-Fi has to be the same network
        // the unit joins, so preselect it (the MLM2PRO when its scan lists
        // it, the scanless MLM2XPRO whenever it is known).
        let this_computer = crate::launch_monitor::mlm::wifi_current::cached();
        if let Some(name) = this_computer.as_deref() {
            if let Some(preset) = preselect(
                self.ssid.is_empty() && !self.prefilled,
                xpro,
                name,
                &device.wifi_scan_results,
            ) {
                self.ssid = preset;
                self.prefilled = true;
            }
        }
        if xpro {
            ui.add_space(4.0);
            ui.label("Wi-Fi Network Name:");
            ui.add(
                theme::text_input(&mut self.ssid)
                    .hint_text("Name of the network")
                    .desired_width(f32::INFINITY),
            );
            self.password_box(ui);
            return;
        }
        let (pick, scan_clicked) = crate::launch_monitor::mlm::wifi_picker::row(
            ui,
            "mlm2pro_wifi_setup_scan",
            &device.wifi_scan_results,
            &self.ssid,
            this_computer.as_deref(),
            device.wifi_scanning,
            true,
        );
        if scan_clicked {
            self.scanned = true;
            cx.ctx
                .send(MonitorCommand::from(Mlm2ProCommand::ScanWifiForSetup));
        }
        match pick {
            crate::launch_monitor::mlm::wifi_picker::Pick::Selected(ssid) => {
                self.ssid = ssid;
                self.other = false;
            }
            crate::launch_monitor::mlm::wifi_picker::Pick::Other => self.other = true,
            crate::launch_monitor::mlm::wifi_picker::Pick::None => {}
        }
        if self.scanned {
            ui.add(egui::Label::new(&cx.state.lm_status).wrap());
        }
        // The name box is only for a name the unit did not list: a hidden or
        // unscanned network.
        if crate::launch_monitor::mlm::wifi_picker::name_box_needed(
            &device.wifi_scan_results,
            &self.ssid,
            self.other,
        ) {
            ui.add_space(4.0);
            ui.label("Wi-Fi Network Name:");
            ui.add(
                theme::text_input(&mut self.ssid)
                    .hint_text("Type the name of the hidden network")
                    .desired_width(f32::INFINITY),
            );
        }
        self.password_box(ui);
    }

    fn password_box(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.label("Wi-Fi Password:");
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 90.0).max(80.0);
            ui.add(
                theme::text_input(&mut self.phrase)
                    .password(!self.show_phrase)
                    .desired_width(width),
            );
            ui.checkbox(&mut self.show_phrase, "Show");
        });
        ui.label(
            egui::RichText::new("Your Wi-Fi password is encrypted when it is saved.")
                .weak()
                .size(13.0),
        );
    }

    /// Why it cannot be saved yet.
    fn problem(&self) -> Option<&'static str> {
        match self.choice {
            None => Some("Choose one of the two."),
            Some(WifiMode::DirectAp) => None,
            Some(WifiMode::LocalNetwork) => {
                if self.ssid.trim().is_empty() {
                    Some("Enter the name of your Wi-Fi network.")
                } else if self.ssid.trim().len() > MAX_SSID_BYTES {
                    Some("This network name is too long.")
                } else if self.phrase.len() > MAX_PHRASE_BYTES {
                    Some("This password is too long.")
                } else {
                    None
                }
            }
        }
    }

    fn save_and_connect(&mut self, ctx: &SharedContext) {
        let Some(mode) = self.choice else { return };
        // Not blocking, one press: the network is saved and connected as
        // always. If it is not the computer's, the line goes out as a message
        // too, because this window closes with the save. Read before the
        // refresh below empties the cached name.
        if mode == WifiMode::LocalNetwork {
            let pc = crate::launch_monitor::mlm::wifi_current::cached();
            self.warning = network_mismatch_warning(&self.ssid, pc.as_deref());
            if let Some(warning) = &self.warning {
                ctx.show_snackbar(warning.clone(), 10);
            }
        }
        // Read the computer's network once more: the preselect started from
        // the first read, when the window opened.
        crate::launch_monitor::mlm::wifi_current::refresh();
        let xpro = self.unit == PromptUnit::Mlm2xPro;
        ctx.update_settings(|s| {
            if mode == WifiMode::LocalNetwork {
                super::wifi_credentials::store(s, &self.ssid, std::mem::take(&mut self.phrase));
            }
            if !xpro {
                let wifi = &mut s.monitors.mlm2pro.native_wifi;
                wifi.wifi_mode = mode;
                if mode == WifiMode::LocalNetwork {
                    // Otherwise connecting stops short of sending them to the unit.
                    wifi.auto_provision_wifi = true;
                }
            }
        });
        ctx.send(MonitorCommand::Connect);
    }

    /// Drop the Bluetooth link a scan has opened, unless a camera link is up.
    fn cancel(&self, ctx: &SharedContext) {
        if self.scanned && !ctx.read_ui(|ui| ui.mlm2pro().camera_link_connected()) {
            ctx.send(MonitorCommand::Disconnect);
        }
    }
}

/// The line shown when the typed network is not the one this computer is on.
/// `None` when they match (trimmed, ignoring upper/lower case), when nothing
/// is typed yet, or when the computer's network is unknown (a wired PC, or
/// not read yet): no warning without evidence.
fn network_mismatch_warning(typed: &str, pc: Option<&str>) -> Option<String> {
    let typed = typed.trim();
    let pc = pc?.trim();
    if typed.is_empty() || pc.is_empty() || typed.eq_ignore_ascii_case(pc) {
        return None;
    }
    Some(format!(
        "This is not the network this computer is on ({pc}). The unit and this PC must be on the same network."
    ))
}

/// The network to put in an empty name box: the computer's own, when the
/// MLM2PRO's scan lists it or for the scanless MLM2XPRO.
fn preselect(wanted: bool, xpro: bool, pc: &str, scan: &[(String, i32)]) -> Option<String> {
    (wanted && (xpro || scan.iter().any(|(ssid, _)| ssid == pc))).then(|| pc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::settings::NativeWifiSettings;
    use crate::launch_monitor::mlm2pro::ui::Mlm2ProPanel;
    use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProContext};
    use crate::launch_monitor::MonitorUiPanel;
    use crate::settings::{load_settings, AppSettings};
    use crate::state::BackendCommand;
    use std::path::PathBuf;
    use tokio::sync::mpsc::UnboundedReceiver;

    struct Test {
        dir: PathBuf,
        /// Keeps the temp folder alive; its own Drop removes it.
        #[allow(dead_code)]
        temp_keep: crate::testdirs::TempDirGuard,
        ctx: SharedContext,
        rx: UnboundedReceiver<BackendCommand>,
        egui: egui::Context,
        panel: Mlm2ProPanel,
        /// The Wi-Fi picker's runner and cache are process-wide statics, so
        /// these tests run one at a time; held until the test ends.
        _guard: std::sync::MutexGuard<'static, ()>,
        /// The same story for the computer's own Wi-Fi name reader: its fake
        /// runner and cache are statics too, and its background probe reads
        /// the runner when it runs, not when it is spawned. Held for the
        /// test's whole life.
        _wifi_guard: std::sync::MutexGuard<'static, ()>,
    }

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A fake OS answer: the computer is on HomeNet.
    fn fake_current_ssid(_args: &[String]) -> std::io::Result<std::process::Output> {
        // Both families provide ExitStatusExt with from_raw; the test only
        // needs a successful status, however its OS encodes one.
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        // The answer must be in the format this OS's parser reads, or the
        // preselect sees nothing: nmcli rows on Linux, networksetup on
        // macOS, netsh on Windows.
        #[cfg(target_os = "linux")]
        let stdout = "wifi:HomeNet\n";
        #[cfg(target_os = "macos")]
        let stdout = "Current Wi-Fi Network: HomeNet\n";
        #[cfg(target_os = "windows")]
        let stdout = "    SSID            : HomeNet\n";
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        let stdout = "";
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    impl Test {
        fn new(tag: &str) -> Self {
            let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let wifi_guard = crate::launch_monitor::mlm::wifi_current::TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let temp_guard = crate::testdirs::TempDirGuard::new(&format!("wifi-prompt-{tag}"));
            let dir = temp_guard.path().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), tx);
            ctx.update_settings(|s| {
                s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
            });
            let mut test = Self {
                dir,
                temp_keep: temp_guard,
                ctx,
                rx,
                egui: egui::Context::default(),
                panel: Mlm2ProPanel::default(),
                _guard: guard,
                _wifi_guard: wifi_guard,
            };
            test.sent();
            test
        }

        /// Click "Connect" on the Home page. Returns whether the window opened.
        fn connect(&mut self) -> bool {
            let state = self.ctx.snapshot();
            let cx = MonitorUiContext {
                ctx: &self.ctx,
                state: &state,
            };
            let held_back = self.panel.intercept_connect(&self.egui, &cx);
            assert_eq!(held_back, self.panel.wifi_prompt.is_some());
            held_back
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
            let state = self.ctx.snapshot();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            let (ctx, panel) = (&self.ctx, &mut self.panel);
            let output = self.egui.clone().run(input, |egui_ctx| {
                panel.windows(egui_ctx, &MonitorUiContext { ctx, state: &state });
            });
            let mut texts = Vec::new();
            fn walk(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
                match shape {
                    egui::Shape::Text(t) => {
                        out.push((t.galley.text().to_string(), t.visual_bounding_rect()));
                    }
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
                    _ => {}
                }
            }
            output
                .shapes
                .iter()
                .for_each(|s| walk(&s.shape, &mut texts));
            texts
        }

        fn shows(&mut self, label: &str) -> bool {
            self.frame(vec![]);
            let texts = self.frame(vec![]);
            texts.iter().any(|(text, _)| text.contains(label))
        }

        /// Every text drawn in the last frame, with the clip rect it was
        /// drawn under: what the window actually shows, not what was laid
        /// out beyond a scroll viewport.
        fn frame_clips(&mut self) -> Vec<(String, egui::Rect, egui::Rect)> {
            let state = self.ctx.snapshot();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                events: vec![],
                ..Default::default()
            };
            let (ctx, panel) = (&self.ctx, &mut self.panel);
            let output = self.egui.clone().run(input, |egui_ctx| {
                panel.windows(egui_ctx, &MonitorUiContext { ctx, state: &state });
            });
            let mut texts = Vec::new();
            fn walk(
                shape: &egui::Shape,
                clip: egui::Rect,
                out: &mut Vec<(String, egui::Rect, egui::Rect)>,
            ) {
                match shape {
                    egui::Shape::Text(t) => {
                        out.push((t.galley.text().to_string(), t.visual_bounding_rect(), clip))
                    }
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
                    _ => {}
                }
            }
            for s in &output.shapes {
                walk(&s.shape, s.clip_rect, &mut texts);
            }
            texts
        }

        fn click(&mut self, label: &str) {
            for _ in 0..3 {
                self.frame(vec![]);
            }
            let texts = self.frame(vec![]);
            let found = texts.iter().find(|(text, _)| text == label);
            let pos = found
                .unwrap_or_else(|| panic!("no {label:?} in {texts:?}"))
                .1
                .center();
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
        }

        /// Click the first text that contains `frag` (a menu entry carries
        /// the signal bars after the name, so an exact match is brittle).
        fn click_contains(&mut self, frag: &str) {
            for _ in 0..3 {
                self.frame(vec![]);
            }
            let texts = self.frame(vec![]);
            let found = texts.iter().find(|(text, _)| text.contains(frag));
            let pos = found
                .unwrap_or_else(|| panic!("no {frag:?} in {texts:?}"))
                .1
                .center();
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
        }

        fn sent(&mut self) -> Vec<String> {
            std::iter::from_fn(|| self.rx.try_recv().ok())
                .map(|c| format!("{c:?}"))
                .collect()
        }

        fn wifi(&self) -> NativeWifiSettings {
            self.ctx.get_settings().monitors.mlm2pro.native_wifi
        }
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn configured_means_a_hotspot_or_a_network_name() {
        let mut wifi = NativeWifiSettings::default();
        assert!(!wifi.is_configured());
        wifi.wifi_ssid = "  ".into();
        assert!(!wifi.is_configured());
        wifi.wifi_ssid = "HomeNet".into();
        assert!(wifi.is_configured(), "a network may have no password");
        wifi.wifi_ssid.clear();
        wifi.wifi_mode = WifiMode::DirectAp;
        assert!(wifi.is_configured());
    }

    #[test]
    fn connect_only_asks_in_wifi_mode_and_as_long_as_nothing_is_configured() {
        let mut t = Test::new("asks");
        assert!(t.connect());
        t.panel.wifi_prompt = None;

        t.ctx.set_native_rhost_connected(true);
        assert!(!t.connect(), "connected already");
        t.ctx.set_native_rhost_connected(false);

        t.ctx
            .update_settings(|s| s.monitors.mlm2pro.native_wifi.wifi_ssid = "HomeNet".into());
        assert!(!t.connect());

        t.ctx.update_settings(|s| {
            s.monitors.mlm2pro.native_wifi.wifi_ssid.clear();
            s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle;
        });
        assert!(!t.connect(), "needs no Wi-Fi");
    }

    #[test]
    fn home_wifi_is_scanned_saved_scrambled_and_connected() {
        let mut t = Test::new("home");
        assert!(t.connect());
        t.click("Save & Connect");
        assert!(t.sent().is_empty(), "nothing chosen yet");

        t.click("Home Wi-Fi");
        assert!(t.shows("password is encrypted when it is saved"));
        t.click("Scan for Networks");
        let sent = t.sent();
        assert!(sent.len() == 1 && sent[0].contains("Extension"), "{sent:?}");
        t.ctx.set_wifi_scanning(true);
        assert!(t.shows("Scanning..."));
        t.ctx.set_wifi_scanning(false);
        t.ctx
            .set_wifi_scan_results(vec![("HomeNet".into(), -50), ("Other".into(), -70)]);
        t.click("Select network…");
        t.click_contains("HomeNet");
        t.panel.wifi_prompt.as_mut().unwrap().phrase = "plain-input".into();
        t.click("Save & Connect");

        assert!(t.panel.wifi_prompt.is_none());
        assert_eq!(t.sent(), ["SettingsUpdated", "Monitor(Connect)"]);
        let wifi = t.wifi();
        assert_eq!(wifi.wifi_mode, WifiMode::LocalNetwork);
        assert_eq!(wifi.wifi_ssid, "HomeNet");
        assert_eq!(wifi.wifi_phrase, "plain-input");
        assert!(wifi.auto_provision_wifi, "or the unit would not get them");
        let path = t.dir.join("Settings.json");
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(!file.contains("plain-input"), "{file}");
        assert!(file.contains("\"WifiPassword\": \"enc:"), "{file}");
        assert_eq!(load_settings(&path).monitors.mlm2pro.native_wifi, wifi);
        assert!(!t.connect(), "not asked again");

        // Unsaved edits on the Settings page must not roll it back.
        let mut draft = AppSettings::default();
        t.panel.sync_draft(&mut draft, &t.ctx.get_settings());
        assert_eq!(draft.monitors.mlm2pro.native_wifi, wifi);
        draft.monitors.mlm2pro.native_wifi.wifi_ssid = "Edited later".into();
        t.panel.sync_draft(&mut draft, &t.ctx.get_settings());
        assert_eq!(draft.monitors.mlm2pro.native_wifi.wifi_ssid, "Edited later");
    }

    /// The computer's own network is preselected when the scan has it, so
    /// Home Wi-Fi is the same network the unit joins.
    #[test]
    fn the_computers_own_network_is_preselected_when_the_scan_has_it() {
        let mut t = Test::new("preselect");
        assert!(t.connect());
        t.click("Home Wi-Fi");
        crate::launch_monitor::mlm::wifi_current::set_runner(Some(fake_current_ssid));
        t.ctx
            .set_wifi_scan_results(vec![("HomeNet".into(), 71), ("Other".into(), 11)]);
        // `cached()` refreshes in the background; pump frames until it arrives.
        let mut ssid = String::new();
        for _ in 0..50 {
            t.shows("Wi-Fi Password:");
            ssid = t
                .panel
                .wifi_prompt
                .as_ref()
                .map(|p| p.ssid.clone())
                .unwrap_or_default();
            if ssid == "HomeNet" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(ssid, "HomeNet", "the scan's own network is preselected");
        crate::launch_monitor::mlm::wifi_current::set_runner(None);
    }

    #[test]
    fn the_wrong_network_warning_is_pure_and_careful() {
        let warn = network_mismatch_warning("Cafe", Some("HomeNet")).expect("different");
        assert_eq!(
            warn,
            "This is not the network this computer is on (HomeNet). The unit and this PC must be on the same network."
        );
        assert_eq!(network_mismatch_warning("HomeNet", Some("HomeNet")), None);
        assert_eq!(
            network_mismatch_warning("  homenet ", Some("HomeNet")),
            None
        );
        assert_eq!(network_mismatch_warning("HomeNet", Some(" HOMENET")), None);
        assert_eq!(network_mismatch_warning("Cafe", None), None, "PC unknown");
        assert_eq!(network_mismatch_warning("Cafe", Some("  ")), None);
        assert_eq!(network_mismatch_warning("  ", Some("HomeNet")), None);
    }

    /// Save-only: nothing is said while typing; a Save with a network that
    /// is not the computer's saves in the same press and says so in a
    /// message (the window closes with the save); a match or an unknown
    /// computer network says nothing.
    #[test]
    fn the_wrong_network_warning_comes_only_with_save() {
        const WARNING: &str = "This is not the network this computer is on (HomeNet).";
        for (typed, runner, warned) in [
            ("Cafe", true, true),
            ("HomeNet", true, false),
            ("homenet ", true, false),
            ("Cafe", false, false),
        ] {
            let mut t = Test::new("wrong-net");
            assert!(t.connect());
            t.click("Home Wi-Fi");
            if runner {
                crate::launch_monitor::mlm::wifi_current::set_runner(Some(fake_current_ssid));
                for _ in 0..200 {
                    if crate::launch_monitor::mlm::wifi_current::cached().is_some() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            t.ctx.set_wifi_scan_results(vec![(typed.into(), 71)]);
            let prompt = t.panel.wifi_prompt.as_mut().unwrap();
            prompt.ssid = typed.into();
            prompt.prefilled = true;
            assert!(!t.shows(WARNING), "{typed}: nothing before Save");
            assert!(t.ctx.snapshot().snackbar.is_none());
            t.click("Save & Connect");
            assert_eq!(
                t.wifi().wifi_ssid,
                typed.trim(),
                "{typed}: saved in one press"
            );
            assert!(t.sent().iter().any(|c| c.contains("Connect")));
            let message = t.ctx.snapshot().snackbar.map(|(m, _, _)| m);
            match (warned, message) {
                (true, Some(m)) => assert!(m.contains(WARNING), "{m}"),
                (false, None) => {}
                (w, m) => panic!("{typed}: warned {w} but message {m:?}"),
            }
            crate::launch_monitor::mlm::wifi_current::set_runner(None);
        }
    }

    #[test]
    fn the_xpro_preselects_the_computers_network_without_a_scan() {
        let pc = "HomeNet";
        let scan = [("Other".to_string(), 10)];
        // MLM2PRO: only when its scan lists it.
        assert_eq!(preselect(true, false, pc, &scan), None);
        assert_eq!(
            preselect(true, false, pc, &[("HomeNet".into(), 5)]),
            Some("HomeNet".into())
        );
        // MLM2XPRO: has no scan, so the computer's network is enough...
        assert_eq!(preselect(true, true, pc, &[]), Some("HomeNet".into()));
        // ...but never over something already typed or cleared.
        assert_eq!(preselect(false, true, pc, &[]), None);
    }

    #[test]
    fn the_xpro_window_saves_the_one_shared_network() {
        let mut t = Test::new("xpro-save");
        let mut prompt = WifiPrompt::for_xpro();
        assert_eq!(
            prompt.problem(),
            Some("Enter the name of your Wi-Fi network.")
        );
        prompt.ssid = " XproNet ".into();
        prompt.phrase = "xpro-pass".into();
        assert_eq!(prompt.problem(), None);
        prompt.save_and_connect(&t.ctx);
        assert_eq!(t.sent(), ["SettingsUpdated", "Monitor(Connect)"]);
        // The MLM2PRO reads the same values, and its mode is untouched.
        let wifi = t.wifi();
        assert_eq!(wifi.wifi_ssid, "XproNet");
        assert_eq!(wifi.wifi_phrase, "xpro-pass");
        assert_eq!(wifi.wifi_mode, NativeWifiSettings::default().wifi_mode);
        assert!(!wifi.auto_provision_wifi, "the MLM2PRO's switch is its own");
        let saved = crate::launch_monitor::mlm::wifi_credentials::load(&t.ctx.get_settings());
        assert_eq!(
            (saved.ssid.as_str(), saved.phrase.as_str()),
            ("XproNet", "xpro-pass")
        );
        let file = std::fs::read_to_string(t.dir.join("Settings.json")).unwrap();
        assert!(!file.contains("xpro-pass"), "{file}");
        // Saved under the MLM2PRO's old keys, so existing files keep working.
        assert!(file.contains("\"WifiSsid\": \"XproNet\""), "{file}");
    }

    /// Sixteen networks: the menu shows at least eight of them without
    /// scrolling, where the window allows — egui's 200 px cap showed a few
    /// and hid the rest behind an unmarked scroll.
    #[test]
    fn the_network_menu_shows_at_least_eight_of_sixteen() {
        let mut t = Test::new("menu16");
        assert!(t.connect());
        t.click("Home Wi-Fi");
        let nets: Vec<(String, i32)> = (0..16).map(|i| (format!("Net{i:02}"), 90 - i)).collect();
        t.ctx.set_wifi_scan_results(nets);
        t.shows("Wi-Fi Password:"); // a couple of frames; the picker runs in them
        t.click("Select network…");
        let mut visible = 0;
        for _ in 0..3 {
            let rows = t.frame_clips();
            visible = rows
                .iter()
                .filter(|(text, rect, clip)| {
                    text.starts_with("Net") && clip.contains(rect.center())
                })
                .count();
            if visible >= 8 {
                break;
            }
        }
        assert!(visible >= 8, "only {visible} of 16 networks show");
    }

    #[test]
    fn hotspot_needs_no_wifi_phrase() {
        let mut t = Test::new("hotspot");
        assert!(t.connect());
        t.click("Hotspot");
        assert!(!t.shows("Wi-Fi Password:"));
        t.click("Save & Connect");
        assert_eq!(t.sent(), ["SettingsUpdated", "Monitor(Connect)"]);
        assert_eq!(t.wifi().wifi_mode, WifiMode::DirectAp);
        assert!(!t.wifi().auto_provision_wifi);
        assert!(t.panel.wifi_prompt.is_none());
    }

    #[test]
    fn cancel_changes_nothing_and_drops_the_scans_link() {
        let mut t = Test::new("cancel");
        assert!(t.connect());
        t.click("Cancel");
        assert!(t.panel.wifi_prompt.is_none() && t.sent().is_empty());
        assert!(!t.wifi().is_configured());

        assert!(t.connect());
        t.click("Home Wi-Fi");
        t.click("Scan for Networks");
        t.sent();
        t.click("Cancel");
        assert_eq!(t.sent(), ["Monitor(Disconnect)"]);
    }

    /// R3: a stale prompt (its reason is gone) never drops a Bluetooth link
    /// a camera link is up on; a scan-only link is still cleaned up.
    #[test]
    fn a_stale_prompt_keeps_a_camera_link_but_cleans_up_a_scan_only_link() {
        let mut t = Test::new("stale");
        t.ctx.set_native_rhost_connected(true);
        let mut prompt = WifiPrompt {
            scanned: true,
            ..Default::default()
        };
        let state = t.ctx.snapshot();
        let cx = MonitorUiContext {
            ctx: &t.ctx,
            state: &state,
        };
        assert!(matches!(
            frame(&mut prompt, &t.egui, &cx, false),
            PromptFrame::Stale
        ));
        assert!(t.sent().is_empty(), "camera link up: no Disconnect");

        t.ctx.set_native_rhost_connected(false);
        let state = t.ctx.snapshot();
        let cx = MonitorUiContext {
            ctx: &t.ctx,
            state: &state,
        };
        assert!(matches!(
            frame(&mut prompt, &t.egui, &cx, false),
            PromptFrame::Stale
        ));
        assert_eq!(t.sent(), ["Monitor(Disconnect)"]);
    }

    #[test]
    fn what_the_unit_would_refuse_cannot_be_saved() {
        let mut prompt = WifiPrompt {
            choice: Some(WifiMode::LocalNetwork),
            ssid: " ".into(),
            ..Default::default()
        };
        assert!(prompt.problem().is_some());
        prompt.ssid = "n".repeat(MAX_SSID_BYTES);
        assert!(prompt.problem().is_none());
        prompt.ssid.push('n');
        assert!(prompt.problem().is_some());
        prompt.ssid = "HomeNet".into();
        prompt.phrase = "p".repeat(MAX_PHRASE_BYTES + 1);
        assert!(prompt.problem().is_some());
    }

    /// Long names and the password row have to fit the smallest window.
    #[test]
    fn everything_fits_the_smallest_window() {
        let t = Test::new("fits");
        // The wrong-network warning row is drawn too: the computer is on
        // another network than the long name typed below.
        crate::launch_monitor::mlm::wifi_current::set_runner(Some(fake_current_ssid));
        let name = "W".repeat(MAX_SSID_BYTES);
        t.ctx.set_wifi_scan_results(vec![(name.clone(), -100)]);
        t.ctx.set_lm_status("LOOKING FOR DEVICES");
        let state = t.ctx.snapshot();
        crate::ui::theme::apply(
            &t.egui,
            crate::ui::theme::theme_key(&state.settings.application_settings),
        );
        let mut prompt = WifiPrompt {
            choice: Some(WifiMode::LocalNetwork),
            ssid: name,
            scanned: true,
            warning: network_mismatch_warning("Cafe", Some("HomeNet")),
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0, 420.0));
        let mut warned = false;
        for _ in 0..100 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let output = t.egui.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    let cx = MonitorUiContext {
                        ctx: &t.ctx,
                        state: &state,
                    };
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| prompt.content(ui, &cx));
                });
            });
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    warned |= text
                        .galley
                        .text()
                        .contains("not the network this computer is on");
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
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(warned, "the wrong-network warning row was drawn");
        crate::launch_monitor::mlm::wifi_current::set_runner(None);
    }

    #[test]
    fn notify_wifi_setup_needed_sets_banner_and_snackbar_for_each_unit() {
        for (unit, unsent, expected_needle) in [
            ("MLM2PRO", false, "The MLM2PRO is not on your Wi-Fi yet. Choose your network in Settings > Wi-Fi Setup."),
            ("MLM2PRO", true, "The MLM2PRO is not on your Wi-Fi yet. Click \"Send Wi-Fi to MLM2PRO\" in Settings."),
            ("MLM2XPRO", false, "The MLM2XPRO is not on your Wi-Fi yet. Choose your network in Settings > Wi-Fi Setup."),
        ] {
            let t = Test::new("wifi-needed");
            notify_wifi_setup_needed(&t.ctx, unit, unsent);
            let snap = t.ctx.snapshot();
            assert_eq!(snap.lm_status, WIFI_SETUP_NEEDED_STATUS);
            assert_eq!(
                snap.snackbar.as_ref().map(|(msg, _, _)| msg.as_str()),
                Some(expected_needle),
            );
        }
    }
}
