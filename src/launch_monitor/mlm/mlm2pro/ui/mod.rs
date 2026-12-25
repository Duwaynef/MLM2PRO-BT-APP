//! MLM2PRO-only UI, plugged into the app shell through [`MonitorUiPanel`]:
//! the settings for the connection mode, Wi-Fi provisioning and 3rd-party
//! handshake. The Alignment window it shows is the shared FW 6 one
//! ([`crate::launch_monitor::mlm::fw6::alignment_window`]).

mod debug_tool;
mod settings_sections;
mod usb_bridge_prompt;

use crate::launch_monitor::mlm::connected_unit;
use crate::launch_monitor::mlm::fw6;
use crate::launch_monitor::mlm::v3::V3Identity;
use crate::launch_monitor::mlm::wifi_fields::WifiFields;
use crate::launch_monitor::mlm::wifi_prompt::{self, WifiPrompt};
use crate::launch_monitor::mlm2pro::{ConnectionMode, Mlm2ProView};
use crate::launch_monitor::{
    ConnectionSlot, LaunchMonitorKind, MonitorSettingsSection, MonitorUiContext, MonitorUiPanel,
    SectionPlacement, SectionState,
};
use crate::settings::AppSettings;
use debug_tool::DebugTool;
use eframe::egui;
use usb_bridge_prompt::UsbBridgePrompt;

const SECTIONS: [MonitorSettingsSection; 3] = [
    MonitorSettingsSection {
        title: "Wi-Fi Setup",
        placement: SectionPlacement::AfterLaunchMonitor,
        restore: &["/Monitors/Mlm2Pro/AutoProvisionWifi"],
    },
    MonitorSettingsSection {
        title: "Third-Party Authorization",
        placement: SectionPlacement::LaunchMonitorAdvanced,
        restore: &[],
    },
    // The rows the generic Video page used to draw for an MLM unit; the
    // replay opening moved to the one "After Each Shot" choice on the Video page.
    fw6::SHOT_VIDEOS_SECTION_MLM2PRO,
];

#[derive(Default)]
pub struct Mlm2ProPanel {
    /// The Alignment / Shot Replays window and its pages (shared with the XPRO).
    align: fw6::alignment_panel::AlignmentPanel,
    /// The ball position video (FW 6, off by default).
    ball_video: fw6::ball_video::BallVideo,
    /// Screen, position and size controls of that window.
    ball_video_place: crate::ui::place_controls::PlaceControls,
    /// The shared Wi-Fi network fields of the Settings page (picker, name
    /// box, password with "Show").
    wifi_fields: WifiFields,
    show_web_api_details: bool,
    debug_tool: DebugTool,
    /// Asks for the Wi-Fi settings a connection needs, while it is open.
    pub(crate) wifi_prompt: Option<WifiPrompt>,
    /// The window has saved settings the Settings page does not know yet.
    wifi_saved: bool,
    /// Asks which program provides the USB link on macOS, while it is open.
    usb_bridge_prompt: Option<UsbBridgePrompt>,
    /// The USB bridge window saved a choice the Settings page does not know yet.
    usb_bridge_saved: bool,
    /// The connection mode the Settings page last showed, so the bridge
    /// window opens when the mode becomes USB, whichever way it got there.
    last_mode: Option<ConnectionMode>,
    /// Shared Windows "Remove Old MLM Pairings" button and confirm modal.
    old_pairings: fw6::old_pairings::OldPairingsUi,
}

impl Mlm2ProPanel {
    /// Open the USB bridge choice when the mode becomes USB, whichever way it
    /// got there: the Settings menu or a confirmed switch.
    fn sync_usb_bridge_prompt(&mut self, ui: &mut egui::Ui, mode: ConnectionMode) {
        let Some(last) = self.last_mode else {
            // The first look records the mode without opening anything.
            self.last_mode = Some(mode);
            return;
        };
        self.last_mode = Some(mode);
        if last != mode
            && usb_bridge_prompt::should_open_prompt(true, mode, usb_bridge_prompt::bridge_needed())
        {
            self.usb_bridge_prompt.get_or_insert_default();
            crate::ui::theme::focus_window(ui.ctx(), usb_bridge_prompt::viewport_id());
        }
    }

    /// The open condition of the Wi-Fi prompt: Connect asks in Native-Wi-Fi
    /// mode while nothing is configured and no RHost link is up. Checked
    /// every frame the prompt is open — when it stops holding (the network
    /// configured in Settings, the mode changed) the prompt is stale and
    /// closes, so it cannot overwrite a network set up elsewhere.
    fn wifi_prompt_condition(&self, cx: &MonitorUiContext<'_>) -> bool {
        let settings = &cx.state.settings.monitors.mlm2pro;
        settings.connection_mode == ConnectionMode::NativeWifi
            && !settings.native_wifi.is_configured()
            && !cx.state.mlm2pro().native_rhost_connected
    }
}

impl MonitorUiPanel for Mlm2ProPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2Pro
    }

    fn update(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        self.align.update(egui_ctx, cx);
    }

    // Shot Replays / Alignment: shared with the MLM2XPRO.
    crate::forward_alignment_panel!();

    fn intercept_connect(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) -> bool {
        if !self.wifi_prompt_condition(cx) {
            return false;
        }
        self.wifi_prompt.get_or_insert_default();
        crate::ui::theme::focus_window(egui_ctx, wifi_prompt::viewport_id());
        true
    }

    fn sync_draft(&mut self, draft: &mut AppSettings, saved: &AppSettings) {
        if std::mem::take(&mut self.wifi_saved) {
            let (draft, saved) = (
                &mut draft.monitors.mlm2pro.native_wifi,
                &saved.monitors.mlm2pro.native_wifi,
            );
            draft.clone_from(saved);
        }
        if std::mem::take(&mut self.usb_bridge_saved) {
            let (draft, saved) = (&mut draft.monitors.mlm2pro.usb, &saved.monitors.mlm2pro.usb);
            draft.clone_from(saved);
        }
    }

    fn connection_mode(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        let edited = settings_sections::connection_mode(ui, cx, &mut draft.monitors.mlm2pro, edit);
        // On macOS the USB link needs a user-space bridge: the mode becoming
        // USB opens the choice window, whichever way it got there.
        self.sync_usb_bridge_prompt(ui, draft.monitors.mlm2pro.connection_mode);
        edited
    }

    fn connection_restore(&self) -> &'static [&'static str] {
        &[
            "/Monitors/Mlm2Pro/AutoWake",
            "/Monitors/Mlm2Pro/SendClubSelection",
            "/Monitors/Mlm2Pro/BallType",
            "/Monitors/Mlm2Pro/Barometer",
            "/Monitors/Mlm2Pro/Temperature",
            "/Monitors/Mlm2Pro/SleepSeconds",
            "/Monitors/Mlm2Pro/TurnOffSeconds",
        ]
    }

    fn connection_mode_hint(&self, draft: &AppSettings) -> Option<&'static str> {
        Some(draft.monitors.mlm2pro.connection_mode.hint())
    }

    /// An MLM2PRO on the V3 firmware: the same connected-unit line as the
    /// MLM2XPRO's (firmware, charge, tilt), below the generic connection
    /// settings. Nothing while the unit runs the V2 firmware.
    fn connection_extras(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        if connected_unit::show_if_connected(ui, cx) {
            ui.add_space(4.0);
        }
        let dirty = fw6::settings_ui::advanced_rows(ui, cx, V3Identity::Mlm2Pro, draft, edit);
        self.old_pairings.show(ui, cx);
        dirty
    }

    fn connection_options(
        &mut self,
        slot: ConnectionSlot,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        settings_sections::connection_options(slot, ui, cx, draft, edit)
    }

    fn settings_sections(&self) -> &'static [MonitorSettingsSection] {
        &SECTIONS
    }

    fn settings_section_starts_collapsed(&self, index: usize, draft: &AppSettings) -> bool {
        // Wi-Fi Setup and Shot Videos (alignment, live video) need Wi-Fi or
        // USB; over Bluetooth only they have nothing to do.
        matches!(index, 0 | 2)
            && draft.monitors.mlm2pro.connection_mode
                == crate::launch_monitor::mlm2pro::ConnectionMode::ThirdPartyBle
    }

    fn settings_section(
        &mut self,
        index: usize,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        match index {
            0 => self.wifi_setup(ui, cx, draft, edit),
            1 => {
                self.third_party_handshake(ui, cx);
                false
            }
            2 => self.align.shot_videos_rows(
                ui,
                cx,
                V3Identity::Mlm2Pro,
                &mut self.ball_video_place,
                draft,
                edit,
            ),
            _ => false,
        }
    }

    fn debug_tool_open(&mut self) -> Option<&mut bool> {
        Some(&mut self.debug_tool.open)
    }

    fn debug_window(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        if self.debug_tool.open {
            debug_tool::render(&mut self.debug_tool, cx, egui_ctx);
        }
    }

    fn windows(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        let prompt_needed = self.wifi_prompt_condition(cx);
        if let Some(prompt) = &mut self.wifi_prompt {
            match wifi_prompt::frame(prompt, egui_ctx, cx, prompt_needed) {
                wifi_prompt::PromptFrame::Open => {}
                wifi_prompt::PromptFrame::Finished => {
                    self.wifi_prompt = None;
                    // Not after Cancel, which leaves the Settings page alone.
                    let saved = |ui: &crate::state::UiState| {
                        let mlm2pro = &ui.settings.monitors.mlm2pro;
                        mlm2pro.native_wifi.is_configured()
                    };
                    self.wifi_saved = cx.ctx.read_ui(saved);
                }
                // Configured elsewhere or the mode changed: the stale prompt
                // saved nothing and leaves the draft alone.
                wifi_prompt::PromptFrame::Stale => self.wifi_prompt = None,
            }
        }
        if let Some(prompt) = &mut self.usb_bridge_prompt {
            let still_open = prompt.render(egui_ctx, cx);
            // Starting the built-in bridge saves the choice, too.
            self.usb_bridge_saved |= std::mem::take(&mut prompt.saved);
            if !still_open {
                self.usb_bridge_prompt = None;
            }
        }
        self.old_pairings.window(egui_ctx, cx);
        // The camera is the Alignment window's while that is open.
        self.ball_video
            .show(egui_ctx, cx, self.align.show_alignment);
        self.align.render_window(egui_ctx, cx);
    }

    fn on_exit(&mut self) {
        self.ball_video.stop_decoder();
        self.align.alignment.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm::fw6::alignment_window::VideoTab;
    use crate::state::SharedContext;

    /// Draw the top-bar buttons, click the one labelled `click`, and return the
    /// labels shown afterwards.
    fn toolbar(
        panel: &mut Mlm2ProPanel,
        egui_ctx: &egui::Context,
        ctx: &SharedContext,
        click: &str,
    ) -> Vec<String> {
        let mut frame = |events: Vec<egui::Event>| {
            let state = ctx.snapshot();
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let output = egui_ctx.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    ui.horizontal(|ui| panel.toolbar(ui, &MonitorUiContext { ctx, state: &state }));
                });
            });
            let labels = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_string(),
                    t.pos + t.galley.rect.center().to_vec2(),
                )),
                _ => None,
            });
            labels.collect::<Vec<_>>()
        };
        frame(vec![]);
        let shown = frame(vec![]);
        let (_, pos) = *shown
            .iter()
            .find(|(label, _)| label == click)
            .unwrap_or_else(|| panic!("no {click:?} in {shown:?}"));
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(vec![button(true)]);
        frame(vec![button(false)]);
        frame(vec![]).into_iter().map(|(label, _)| label).collect()
    }

    #[test]
    fn each_toolbar_button_opens_switches_to_and_closes_its_own_tab() {
        let temp_guard = crate::testdirs::TempDirGuard::new("toolbar");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let mut panel = Mlm2ProPanel::default();
        let mut click = |label| {
            let labels = toolbar(&mut panel, &egui_ctx, &ctx, label);
            (
                labels,
                panel.align.show_alignment,
                panel.align.alignment.tab,
            )
        };

        let (labels, open, tab) = click("Shot Replays");
        assert_eq!(labels, ["Shot Replays (open)", "Alignment"]);
        assert!(open && tab == VideoTab::Replay);

        let (labels, open, tab) = click("Alignment");
        assert_eq!(labels, ["Shot Replays", "Alignment (open)"]);
        assert!(open && tab == VideoTab::Alignment, "switched, not closed");

        let (_, open, _) = click("Shot Replays");
        assert!(open);
        let (labels, open, _) = click("Shot Replays (open)");
        assert_eq!(labels, ["Shot Replays", "Alignment"]);
        assert!(!open);

        // Alignment does not come back on the tab used last.
        let (_, open, tab) = click("Alignment");
        assert!(open && tab == VideoTab::Alignment);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A prompt that goes stale while it is open closes without saving: a
    /// network configured elsewhere — or a connection-mode change — ends its
    /// open condition, so it cannot overwrite what was set up in its place.
    /// A prompt whose condition still holds stays open.
    #[test]
    fn a_stale_wifi_prompt_closes_instead_of_overwriting() {
        let temp_guard = crate::testdirs::TempDirGuard::new("wifi-stale-prompt");
        let dir = temp_guard.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let egui_ctx = egui::Context::default();
        let mut panel = Mlm2ProPanel::default();
        // The panel frames read the process-wide Wi-Fi-name cache.
        let _wifi_guard = crate::launch_monitor::mlm::wifi_current::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::NativeWifi;
        });

        let frames = |panel: &mut Mlm2ProPanel| {
            let state = ctx.snapshot();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                ..Default::default()
            };
            let _ = egui_ctx.run(input, |egui_ctx| {
                panel.windows(
                    egui_ctx,
                    &MonitorUiContext {
                        ctx: &ctx,
                        state: &state,
                    },
                );
            });
        };
        let connect = |panel: &mut Mlm2ProPanel| {
            let state = ctx.snapshot();
            panel.intercept_connect(
                &egui_ctx,
                &MonitorUiContext {
                    ctx: &ctx,
                    state: &state,
                },
            )
        };

        // Connect opens it in Wi-Fi mode while nothing is configured, and it
        // stays open while the condition holds.
        assert!(connect(&mut panel));
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_some(), "open while needed");

        // A network set up in Settings ends the open prompt.
        ctx.update_settings(|s| {
            crate::launch_monitor::mlm::wifi_credentials::store(s, "HomeNet", "pw".into())
        });
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_none(), "a stale prompt closes");

        // A mode change does the same: open again, switch mode, it closes.
        ctx.update_settings(|s| {
            crate::launch_monitor::mlm::wifi_credentials::store(s, "", String::new());
        });
        assert!(connect(&mut panel));
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_some());
        ctx.update_settings(|s| {
            s.monitors.mlm2pro.connection_mode = ConnectionMode::ThirdPartyBle;
        });
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_none(), "a mode change ends the prompt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
