//! The MLM2XPRO part of the Settings page.
//!
//! Its options live inside the generic "Launch Monitor" card through the
//! panel's row slots, like the MLM2PRO's and Square Golf's: the ball on the
//! right under the connection mode, the club checkbox on the left, and the
//! numbers under a collapsed "Advanced" heading. The only section the driver
//! brings of its own is "Shot Videos", and only in the video-capable modes.

use super::mode::ConnectionMode;
use super::settings::BallType;
use crate::launch_monitor::mlm::connected_unit;
use crate::launch_monitor::mlm::mlm2pro::ui::ReplaysWindow;
use crate::launch_monitor::mlm::wifi_fields::{WifiFields, WifiFieldsSpec};
use crate::launch_monitor::{
    unit_is_up, ConnectionSlot, EmbeddedNav, EmbeddedPage, LaunchMonitorKind,
    MonitorSettingsSection,
    MonitorUiContext, MonitorUiPanel, SectionPlacement, SectionState, SwitchPick,
};
use crate::settings::AppSettings;
use crate::ui::shot_videos;
use crate::ui::form::{
    self, check_row, combo, note, restore_in, setting_row, valid_any, TextSection,
};
use crate::launch_monitor::mlm::wifi_prompt::{self, WifiPrompt};
use eframe::egui;
use serde_json::json;

#[derive(Default)]
pub struct Mlm2xProPanel {
    /// The "Shot Videos" section exists only in the modes that carry video:
    /// `update` sets it from the settings every frame, before anything draws.
    video_capable: bool,
    /// The shared Wi-Fi window, open while Connect finds no saved network.
    wifi_prompt: Option<WifiPrompt>,
    /// The shared Wi-Fi network fields of the Settings page.
    wifi_fields: WifiFields,
    /// The one Shot Replays window (the MLM2PRO's Alignment window without its
    /// Alignment screen).
    replays: ReplaysWindow,
    /// The shell draws the pages inside the main window.
    embedded: bool,
    /// The Shot Replays page is drawn in the main window.
    inline_shown: bool,
    /// A page change an opener asked for, for the shell to take.
    nav: Option<EmbeddedNav>,
}

/// The rows the generic Video page used to draw, under the same keys and
/// labels: the video download (Shot Vision and Impact Vision clips). The
/// replay opening moved to the one "After Each Shot" choice on the Video
/// page. Bluetooth carries no video, so the section exists only in the
/// video-capable modes.
const SHOT_VIDEOS_SECTION: MonitorSettingsSection = MonitorSettingsSection {
    title: "Shot Videos",
    placement: SectionPlacement::AfterVideo,
    restore: &["/Video/AutoDownloadShotVideos"],
};

const SECTIONS: &[MonitorSettingsSection] = &[];
const SECTIONS_WITH_SHOT_VIDEOS: &[MonitorSettingsSection] = &[SHOT_VIDEOS_SECTION];

/// What the rows say while Tournament Mode is on: the driver sends standard
/// air (1013.25 hPa, 15 °C) whatever the settings say, so the rows grey out.
const TOURNAMENT_AIR_HINT: &str = "Off in Tournament Mode. The unit gets standard \
     air (1013.25 hPa, 15 °C) while Tournament Mode is on.";

impl Mlm2xProPanel {
    /// The toolbar entry: opens the window on the newest shot, closes it
    /// when it is already open.
    fn toggle_replays(&mut self, egui_ctx: &egui::Context) {
        if self.replays.is_open() {
            self.replays.close();
        } else {
            self.replays.open(egui_ctx, None, false);
        }
    }
}

impl MonitorUiPanel for Mlm2xProPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2xPro
    }

    fn update(&mut self, _egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        self.video_capable = matches!(
            cx.ctx.get_settings().monitors.mlm2xpro.connection_mode,
            ConnectionMode::Wifi | ConnectionMode::Usb
        );
    }

    fn intercept_connect(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) -> bool {
        if !needs_wifi_prompt(cx.state.settings.monitors.mlm2xpro.connection_mode, &cx.state.settings)
        {
            return false;
        }
        self.wifi_prompt.get_or_insert_with(WifiPrompt::for_xpro);
        crate::ui::theme::focus_window(egui_ctx, wifi_prompt::viewport_id());
        true
    }

    fn open_replays(
        &mut self,
        egui_ctx: &egui::Context,
        shot: Option<&str>,
        autoplay: bool,
    ) -> bool {
        if self.embedded && !self.replays.is_open() {
            self.replays.select(shot, autoplay);
            self.nav = Some(EmbeddedNav::To(EmbeddedPage::Replays));
            return true;
        }
        self.replays.open(egui_ctx, shot, autoplay);
        true
    }

    fn replays_open(&self) -> bool {
        self.replays.is_open() || self.inline_shown
    }

    fn replays_shot(&self) -> Option<&str> {
        if self.inline_shown {
            return self.replays.selected_anywhere();
        }
        self.replays.selected()
    }

    fn embedded_pages(&self) -> &'static [EmbeddedPage] {
        &[EmbeddedPage::Replays]
    }

    fn set_embedded(&mut self, on: bool) {
        self.embedded = on;
    }

    fn embedded_popped_out(&self, _page: EmbeddedPage) -> bool {
        self.replays.is_open()
    }

    fn embedded_pop_out(&mut self, egui_ctx: &egui::Context, _page: EmbeddedPage) {
        self.inline_shown = false;
        self.replays.pop_out(egui_ctx);
    }

    fn embedded_bring_back(&mut self, _cx: &MonitorUiContext<'_>) {
        self.replays.close();
    }

    fn draw_embedded(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        _page: EmbeddedPage,
    ) {
        if !self.inline_shown {
            // Entering the page: point the player at the shot again, as the
            // window's opening does.
            let shot = self.replays.selected_anywhere().map(str::to_string);
            self.replays.select(shot.as_deref(), false);
            self.inline_shown = true;
        }
        self.replays.draw_embedded(cx.ctx, cx.state, ui);
    }

    fn embedded_left(&mut self, _cx: &MonitorUiContext<'_>) {
        if std::mem::take(&mut self.inline_shown) && !self.replays.is_open() {
            self.replays.stop_content();
        }
    }

    fn take_embedded_nav(&mut self) -> Option<EmbeddedNav> {
        self.nav.take()
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, _cx: &MonitorUiContext<'_>) {
        if ui
            .add(egui::Button::new(egui::RichText::new("Shot Replays").strong()).corner_radius(14.0))
            .on_hover_text("Watch saved shot videos in their own OS window")
            .clicked()
        {
            self.toggle_replays(ui.ctx());
        }
    }

    fn nav_toolbar(&mut self, ui: &mut egui::Ui, _cx: &MonitorUiContext<'_>, wide: bool) {
        let shown = self.replays.is_open();
        let text = if shown { "Shot Replays (open)" } else { "Shot Replays" };
        if crate::ui::nav_item(ui, crate::ui::NavIcon::Replay, text, shown, wide)
            .on_hover_text("Watch saved shot videos in their own OS window")
            .clicked()
        {
            self.toggle_replays(ui.ctx());
        }
    }

    fn on_exit(&mut self) {
        self.replays.close();
    }

    fn windows(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        self.replays.render(cx.ctx, cx.state, egui_ctx);
        if let Some(prompt) = &mut self.wifi_prompt {
            if !prompt.render(egui_ctx, cx) {
                self.wifi_prompt = None;
            }
        }
    }

    fn settings_sections(&self) -> &'static [MonitorSettingsSection] {
        if self.video_capable {
            SECTIONS_WITH_SHOT_VIDEOS
        } else {
            SECTIONS
        }
    }

    /// The rows this driver adds to the generic "Launch Monitor" card, for
    /// the shell's "N changed" count.
    fn connection_restore(&self) -> &'static [&'static str] {
        &[
            "/Monitors/Mlm2xPro/BallType",
            "/Monitors/Mlm2xPro/DeviceNameFilter",
            "/Monitors/Mlm2xPro/SendClubSelection",
            "/Monitors/Mlm2xPro/Barometer",
            "/Monitors/Mlm2xPro/Temperature",
            "/Monitors/Mlm2xPro/SleepSeconds",
            "/Monitors/Mlm2xPro/TurnOffSeconds",
        ]
    }

    /// The connection mode sits where the other monitors show theirs, with
    /// its own note underneath; the reconnect wait time is the generic row
    /// the shell draws after this driver's right-column rows.
    fn connection_mode(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        let mut dirty = false;
        // Switching the mode disconnects the unit; the shell asks first.
        let before = draft.monitors.mlm2xpro.connection_mode;
        let mut selected = before;
        let label = before.label().to_string();
        let mut picked = false;
        setting_row(ui, "Connection Mode:", |ui| {
            combo(ui, "xpro_connection_mode", &label, form::MENU_WIDTH, |ui| {
                for candidate in ConnectionMode::ALL {
                    if ui
                        .selectable_value(&mut selected, candidate, candidate.label())
                        .changed()
                    {
                        picked = true;
                    }
                }
            });
        });
        if picked && selected != before {
            if unit_is_up(cx.ctx) {
                *edit.pending_switch = Some(SwitchPick {
                    path: "/Monitors/Mlm2xPro/ConnectionMode",
                    value: json!(selected),
                });
            } else {
                draft.monitors.mlm2xpro.connection_mode = selected;
                dirty = true;
            }
        }
        note(ui, draft.monitors.mlm2xpro.connection_mode.hint());
        dirty
    }

    fn connection_mode_shows_reconnect(&self) -> bool {
        false
    }

    /// The rows among the generic connection settings: the club checkbox on
    /// the left, the ball and the device name on the right.
    fn connection_options(
        &mut self,
        slot: ConnectionSlot,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        let mut dirty = false;
        match slot {
            ConnectionSlot::AfterAutoConnect => {
                let (_, slot) = check_row(ui, |ui| {
                    ui.checkbox(
                        &mut draft.monitors.mlm2xpro.send_club_selection,
                        "Send Selected Club to Launch Monitor",
                    );
                });
                restore_in(
                    ui,
                    slot,
                    cx.ctx,
                    &cx.state.settings,
                    edit.json,
                    draft,
                    edit.undo,
                    &["/Monitors/Mlm2xPro/SendClubSelection"],
                    "",
                );
            }
            ConnectionSlot::BeforeReconnectWait => {
                // The ball menu, the two balls the unit ships with first.
                let ball_label = draft.monitors.mlm2xpro.ball_type.label().to_string();
                let (_, slot) = setting_row(ui, "Ball:", |ui| {
                    combo(ui, "mlm2xpro_ball", &ball_label, form::MENU_WIDTH, |ui| {
                        for ball in BallType::MENU_ORDER {
                            ui.selectable_value(
                                &mut draft.monitors.mlm2xpro.ball_type,
                                ball,
                                ball.label(),
                            );
                        }
                    });
                });
                restore_in(
                    ui,
                    slot,
                    cx.ctx,
                    &cx.state.settings,
                    edit.json,
                    draft,
                    edit.undo,
                    &["/Monitors/Mlm2xPro/BallType"],
                    "",
                );
                note(
                    ui,
                    "The MLM2XPRO comes with Titleist Pro V1 or Callaway Chrome Tour \
                     RPT balls: pick the one in your box.",
                );
                if crate::launch_monitor::mlm::tracking_mode::tracking_mode_row(
                    ui,
                    "xpro_tracking_mode",
                    crate::launch_monitor::mlm::v3::V3Identity::Mlm2xPro,
                    draft,
                ) {
                    dirty = true;
                }
                // A typed field with its own Save, like the rest of the page.
                let device_name = draft.monitors.mlm2xpro.device_name_filter.clone();
                edit.edits.field(
                    ui,
                    "xpro_device_name",
                    "Extra Device Name",
                    TextSection::Monitor(0),
                    &device_name,
                    None,
                    "/Monitors/Mlm2xPro/DeviceNameFilter",
                    valid_any,
                    false,
                    false,
                    true,
                    None,
                    Some(
                        "Also connect to a Bluetooth device whose name contains this. Leave \
                         empty unless your unit is not found.",
                    ),
                    draft,
                    &mut dirty,
                );
            }
        }
        dirty
    }

    /// The connected-unit line, the "Advanced" numbers and the Wi-Fi join
    /// data, below the generic connection settings.
    fn connection_extras(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        let before = draft.monitors.mlm2xpro.clone();
        let wifi_before = draft.monitors.mlm2pro.native_wifi.clone();
        if connected_unit::show_if_connected(ui, cx) {
            ui.add_space(4.0);
        }
        advanced(ui, cx, draft, edit);
        if draft.monitors.mlm2xpro.connection_mode == ConnectionMode::Wifi {
            wifi_setup(ui, &mut self.wifi_fields, draft, edit);
        }
        // Whatever the rows above changed (a drag, a checkbox, a typed
        // field) shows up in the comparison, like the old section's.
        draft.monitors.mlm2xpro != before || draft.monitors.mlm2pro.native_wifi != wifi_before
    }

    fn settings_section(
        &mut self,
        index: usize,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        if index == 0 {
            // "Shot Videos": the rows the generic Video page used to draw.
            return shot_videos::common_rows(ui, cx, draft, edit);
        }
        false
    }
}

/// The numbers that used to sit in their own section, under a collapsed
/// "Advanced" heading: air pressure and temperature (greyed out while
/// Tournament Mode is on, because the driver sends standard air then) and
/// the unit's sleep and switch-off times.
fn advanced(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) {
    let tournament_on = cx.state.tournament.active();
    ui.add_space(6.0);
    egui::CollapsingHeader::new("Advanced")
        .default_open(false)
        .show(ui, |ui| {
            let (_, slot) = setting_row(ui, "Air Pressure:", |ui| {
                let inner = ui.add_enabled_ui(!tournament_on, |ui| {
                    ui.add_sized(
                        egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                        egui::DragValue::new(&mut draft.monitors.mlm2xpro.barometer)
                            .suffix(" hPa")
                            .update_while_editing(false),
                    )
                });
                inner.response.on_disabled_hover_text(TOURNAMENT_AIR_HINT);
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/Barometer"],
                " hPa",
            );
            let (_, slot) = setting_row(ui, "Temperature:", |ui| {
                let inner = ui.add_enabled_ui(!tournament_on, |ui| {
                    ui.add_sized(
                        egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                        egui::DragValue::new(&mut draft.monitors.mlm2xpro.temperature)
                            .suffix(" °C")
                            .update_while_editing(false),
                    )
                });
                inner.response.on_disabled_hover_text(TOURNAMENT_AIR_HINT);
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/Temperature"],
                " °C",
            );
            let (_, slot) = setting_row(ui, "Sleep After:", |ui| {
                ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(&mut draft.monitors.mlm2xpro.sleep_seconds)
                        .range(0..=60_000)
                        .suffix(" s")
                        .update_while_editing(false),
                );
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/SleepSeconds"],
                " s",
            );
            let (_, slot) = setting_row(ui, "Switch Off After:", |ui| {
                ui.add_sized(
                    egui::vec2(form::NUMBER_WIDTH, form::ROW_HEIGHT),
                    egui::DragValue::new(&mut draft.monitors.mlm2xpro.turn_off_seconds)
                        .range(0..=60_000)
                        .suffix(" s")
                        .update_while_editing(false),
                );
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/Mlm2xPro/TurnOffSeconds"],
                " s",
            );
            note(ui, "Times are only sent when both are above zero.");
            if tournament_on {
                note(ui, TOURNAMENT_AIR_HINT);
            }
        });
}

/// The Wi-Fi join data of the experimental Wi-Fi mode: the shared network
/// fields ([`wifi_fields`]) with their own Save/Cancel, saved as the rest of
/// the page saves them; the password is coded on disk like the MLM2PRO's.
/// The unit cannot scan, so the picker offers the computer's own network.
fn wifi_setup(
    ui: &mut egui::Ui,
    fields: &mut WifiFields,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) {
    ui.add_space(6.0);
    // The one saved network both MLM units share (the MLM2PRO's keys).
    fields.show(
        ui,
        &WifiFieldsSpec {
            picker_id: "mlm2xpro_wifi_settings_pick",
            unit: "MLM2XPRO",
            scan_results: &[],
            scanning: false,
            scan_allowed: None,
            enabled: true,
        },
        draft,
        edit,
    );
    note(
        ui,
        "The same network as the MLM2PRO's. Sent to the unit over Bluetooth when connecting; from the next connection.",
    );
}

/// Connect asks first in Wi-Fi mode while no network is saved.
fn needs_wifi_prompt(mode: ConnectionMode, settings: &AppSettings) -> bool {
    mode == ConnectionMode::Wifi
        && !crate::launch_monitor::mlm::wifi_credentials::load(settings).is_set()
}

#[cfg(test)]
mod tests {
    /// The unit has clips and no Alignment screen: the one replay window
    /// opens for it too, on the asked shot.
    #[test]
    fn the_replay_window_opens_on_the_asked_shot() {
        let mut panel = Mlm2xProPanel::default();
        let egui_ctx = egui::Context::default();
        assert!(!panel.replays_open());
        assert!(panel.open_replays(&egui_ctx, Some("shot-7"), false));
        assert!(panel.replays_open());
        assert_eq!(panel.replays_shot(), Some("shot-7"));
        assert!(panel.open_replays(&egui_ctx, Some("shot-8"), false));
        assert_eq!(panel.replays_shot(), Some("shot-8"));
        panel.on_exit();
        assert!(!panel.replays_open());
    }

    use super::*;
    use crate::state::SharedContext;
    use tokio::sync::mpsc;

    /// The "Shot Videos" section exists only in the video-capable modes:
    /// Bluetooth carries no video, Wi-Fi and USB do. `update` reads the mode
    /// every frame, so the section follows a mode change without a restart.
    #[test]
    fn the_shot_videos_section_follows_the_connection_mode() {
        let dir = crate::testdirs::TempDirGuard::new("xpro-shot-videos");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        let egui_ctx = egui::Context::default();
        let mut panel = Mlm2xProPanel::default();

        let titles = |panel: &mut Mlm2xProPanel, ctx: &SharedContext| {
            let state = ctx.snapshot();
            let cx = MonitorUiContext { ctx, state: &state };
            panel.update(&egui_ctx, &cx);
            panel
                .settings_sections()
                .iter()
                .map(|s| s.title)
                .collect::<Vec<_>>()
        };

        // Bluetooth (the default mode): no section of its own any more; the
        // options live in the Launch Monitor card.
        assert_eq!(titles(&mut panel, &ctx), Vec::<&str>::new());

        // Wi-Fi and USB carry video: "Shot Videos" joins the list.
        for mode in [ConnectionMode::Wifi, ConnectionMode::Usb] {
            ctx.update_settings(|s| s.monitors.mlm2xpro.connection_mode = mode);
            assert_eq!(
                titles(&mut panel, &ctx),
                ["Shot Videos"],
                "{mode:?}"
            );
        }

        // Back to Bluetooth: the section is gone again.
        ctx.update_settings(|s| s.monitors.mlm2xpro.connection_mode = ConnectionMode::Bluetooth);
        assert_eq!(titles(&mut panel, &ctx), Vec::<&str>::new());
    }

    /// Connect in Wi-Fi mode asks for the network while none is saved; a
    /// network the MLM2PRO saved already counts, so no second popup.
    #[test]
    fn connect_asks_for_wifi_until_the_shared_network_is_saved() {
        let dir = crate::testdirs::TempDirGuard::new("xpro-wifi-prompt");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        let egui_ctx = egui::Context::default();
        let mut panel = Mlm2xProPanel::default();
        ctx.update_settings(|s| s.monitors.mlm2xpro.connection_mode = ConnectionMode::Wifi);
        let ask = |panel: &mut Mlm2xProPanel| {
            let state = ctx.snapshot();
            panel.intercept_connect(&egui_ctx, &MonitorUiContext { ctx: &ctx, state: &state })
        };
        assert!(ask(&mut panel), "nothing saved: the popup opens");
        assert!(panel.wifi_prompt.is_some());

        // The MLM2PRO's saved network is the XPRO's network.
        ctx.update_settings(|s| {
            crate::launch_monitor::mlm::wifi_credentials::store(s, "HomeNet", "pw".into())
        });
        panel.wifi_prompt = None;
        assert!(!ask(&mut panel), "saved by either unit: no popup");

        // Bluetooth mode never asks.
        ctx.update_settings(|s| {
            crate::launch_monitor::mlm::wifi_credentials::store(s, "", String::new());
            s.monitors.mlm2xpro.connection_mode = ConnectionMode::Bluetooth;
        });
        assert!(!ask(&mut panel));
    }
}
