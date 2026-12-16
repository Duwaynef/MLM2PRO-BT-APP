//! Asks how the MLM2PRO is to get onto Wi-Fi: "Connect" opens this window in
//! Wi-Fi mode as long as nothing is configured
//! ([`NativeWifiSettings::is_configured`]).
//!
//! [`NativeWifiSettings::is_configured`]: crate::launch_monitor::mlm2pro::settings::NativeWifiSettings::is_configured

use crate::launch_monitor::mlm2pro::{Mlm2ProCommand, Mlm2ProView, WifiMode};
use crate::launch_monitor::{MonitorCommand, MonitorUiContext};
use crate::state::SharedContext;
use crate::ui::theme;
use eframe::egui;

/// What the unit accepts, in bytes.
const MAX_SSID_BYTES: usize = 32;
const MAX_PASSWORD_BYTES: usize = 64;

/// What the user has entered so far.
#[derive(Default)]
pub struct WifiPrompt {
    choice: Option<WifiMode>,
    ssid: String,
    password: String,
    show_password: bool,
    /// A scan was asked for, so there may be a Bluetooth link that serves
    /// nothing else.
    scanned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Save,
    Cancel,
}

pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro_wifi_prompt")
}

impl WifiPrompt {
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
            "MLM2PRO — Wi-Fi Setup",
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
        theme::section_title(ui, "How should the MLM2PRO connect?");
        ui.add_space(6.0);
        for (mode, label) in [
            (WifiMode::LocalNetwork, "Home Wi-Fi"),
            (WifiMode::DirectAp, "Hotspot"),
        ] {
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
        ui.horizontal_wrapped(|ui| {
            let label = if device.wifi_scanning {
                "Scanning..."
            } else {
                "Scan for Networks"
            };
            if ui
                .add_enabled(!device.wifi_scanning, egui::Button::new(label))
                .on_hover_text("The MLM2PRO looks for networks it can reach. Turn it on first.")
                .clicked()
            {
                self.scanned = true;
                cx.ctx
                    .send(MonitorCommand::from(Mlm2ProCommand::ScanWifiForSetup));
            }
            if self.scanned {
                ui.add(egui::Label::new(&cx.state.lm_status).wrap());
            }
        });
        for (ssid, rssi) in &device.wifi_scan_results {
            let selected = self.ssid == *ssid;
            if ui
                .selectable_label(selected, format!("{ssid} ({rssi} dBm)"))
                .clicked()
            {
                self.ssid = ssid.clone();
            }
        }
        ui.add_space(4.0);
        ui.label("Wi-Fi Network Name:");
        ui.add(
            theme::text_input(&mut self.ssid)
                .hint_text("Pick one above, or type it")
                .desired_width(f32::INFINITY),
        );
        ui.label("Wi-Fi Password:");
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 90.0).max(80.0);
            ui.add(
                theme::text_input(&mut self.password)
                    .password(!self.show_password)
                    .desired_width(width),
            );
            ui.checkbox(&mut self.show_password, "Show");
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
                } else if self.password.len() > MAX_PASSWORD_BYTES {
                    Some("This password is too long.")
                } else {
                    None
                }
            }
        }
    }

    fn save_and_connect(&mut self, ctx: &SharedContext) {
        let Some(mode) = self.choice else { return };
        ctx.update_settings(|s| {
            let wifi = &mut s.monitors.mlm2pro.native_wifi;
            wifi.wifi_mode = mode;
            if mode == WifiMode::LocalNetwork {
                wifi.wifi_ssid = self.ssid.trim().to_string();
                wifi.wifi_password = std::mem::take(&mut self.password);
                // Otherwise connecting stops short of sending them to the unit.
                wifi.auto_provision_wifi = true;
            }
        });
        ctx.send(MonitorCommand::Connect);
    }

    /// Drop the Bluetooth link a scan has opened.
    fn cancel(&self, ctx: &SharedContext) {
        if self.scanned {
            ctx.send(MonitorCommand::Disconnect);
        }
    }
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
        ctx: SharedContext,
        rx: UnboundedReceiver<BackendCommand>,
        egui: egui::Context,
        panel: Mlm2ProPanel,
    }

    impl Test {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "mlm2pro-wifi-prompt-{tag}-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), tx);
            ctx.update_settings(|s| {
                s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
            });
            let mut test = Self {
                dir,
                ctx,
                rx,
                egui: egui::Context::default(),
                panel: Mlm2ProPanel::default(),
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
            output.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
            texts
        }

        fn shows(&mut self, label: &str) -> bool {
            self.frame(vec![]);
            let texts = self.frame(vec![]);
            texts.iter().any(|(text, _)| text.contains(label))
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
    fn home_wifi_is_scanned_saved_encrypted_and_connected() {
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
        t.click("HomeNet (-50 dBm)");
        t.panel.wifi_prompt.as_mut().unwrap().password = "plain-secret".into();
        t.click("Save & Connect");

        assert!(t.panel.wifi_prompt.is_none());
        assert_eq!(t.sent(), ["SettingsUpdated", "Monitor(Connect)"]);
        let wifi = t.wifi();
        assert_eq!(wifi.wifi_mode, WifiMode::LocalNetwork);
        assert_eq!(wifi.wifi_ssid, "HomeNet");
        assert_eq!(wifi.wifi_password, "plain-secret");
        assert!(wifi.auto_provision_wifi, "or the unit would not get them");
        let path = t.dir.join("Settings.json");
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(!file.contains("plain-secret"), "{file}");
        assert!(file.contains("\"WifiPassword\": \"enc:"), "{file}");
        assert_eq!(load_settings(&path).monitors.mlm2pro.native_wifi, wifi);
        assert!(!t.connect(), "not asked again");

        // Unsaved edits on the Settings page must not roll it back.
        let mut draft = AppSettings::default();
        t.panel.sync_draft(&mut draft, &t.ctx.get_settings());
        assert_eq!(draft.monitors.mlm2pro.native_wifi, wifi);
        draft.monitors.mlm2pro.native_wifi.wifi_ssid = "Edited later".into();
        t.panel.sync_draft(&mut draft, &t.ctx.get_settings());
        assert_eq!(
            draft.monitors.mlm2pro.native_wifi.wifi_ssid,
            "Edited later"
        );
    }

    #[test]
    fn hotspot_needs_no_credentials() {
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
        prompt.password = "p".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(prompt.problem().is_some());
    }

    /// Long names and the password row have to fit the smallest window.
    #[test]
    fn everything_fits_the_smallest_window() {
        let t = Test::new("fits");
        let name = "W".repeat(MAX_SSID_BYTES);
        t.ctx.set_wifi_scan_results(vec![(name, -100)]);
        t.ctx.set_lm_status("LOOKING FOR DEVICES (NATIVE)");
        let state = t.ctx.snapshot();
        crate::ui::theme::apply(
            &t.egui,
            crate::ui::theme::theme_key(&state.settings.application_settings),
        );
        let mut prompt = WifiPrompt {
            choice: Some(WifiMode::LocalNetwork),
            ssid: "HomeNet".into(),
            scanned: true,
            ..Default::default()
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0, 420.0));
        for _ in 0..3 {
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
    }
}
