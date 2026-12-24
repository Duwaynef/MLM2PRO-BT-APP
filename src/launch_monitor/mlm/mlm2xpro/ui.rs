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
use crate::launch_monitor::mlm::fw6;
use crate::launch_monitor::mlm::fw6::alignment_window::{
    self, set_alignment_gate, AlignmentWindowState, VideoTab, WindowOutcome,
};
use crate::launch_monitor::mlm::mlm2pro::Mlm2ProView;
use crate::launch_monitor::mlm::v3::V3Identity;
use crate::launch_monitor::mlm::wifi_fields::{WifiFields, WifiFieldsSpec};
use crate::launch_monitor::mlm::wifi_prompt::{self, WifiPrompt};
use crate::launch_monitor::{
    unit_is_up, ConnectionSlot, EmbeddedNav, EmbeddedPage, LaunchMonitorKind,
    MonitorSettingsSection, MonitorUiContext, MonitorUiPanel, SectionPlacement, SectionState,
    SwitchPick,
};
use crate::settings::AppSettings;
use crate::state::{SharedContext, UiState};
use crate::ui::form::{self, combo, note, restore_in, setting_row, valid_any, TextSection};
use crate::ui::place_controls::PlaceControls;
use crate::ui::shot_videos;
use eframe::egui;
use serde_json::json;

pub struct Mlm2xProPanel {
    /// The "Shot Videos" section and Alignment window exist only in the modes
    /// that carry video: `update` sets it from the settings every frame,
    /// before anything draws.
    video_capable: bool,
    /// The shared Wi-Fi window, open while Connect finds no saved network.
    wifi_prompt: Option<WifiPrompt>,
    /// The shared Wi-Fi network fields of the Settings page.
    wifi_fields: WifiFields,
    /// Shared Alignment & Shot Replays window (Alignment tab enabled over
    /// Wi-Fi or USB).
    alignment: AlignmentWindowState,
    show_alignment: bool,
    /// Last `UiState::alignment_prompt_seq` that opened the window.
    last_alignment_prompt_seq: u64,
    /// Experimental: the ball position video (FW 6, off by default).
    ball_video: fw6::ball_video::BallVideo,
    /// Screen, position and size controls of that window.
    ball_video_place: PlaceControls,
    /// Shared Windows "Remove Old MLM Pairings" button and confirm modal.
    old_pairings: fw6::old_pairings::OldPairingsUi,
    /// The shell draws the pages inside the main window.
    embedded: bool,
    /// The tab drawn in the main window last frame, while it is.
    inline_shown: Option<VideoTab>,
    /// A page change an opener asked for, for the shell to take.
    nav: Option<EmbeddedNav>,
}

impl Default for Mlm2xProPanel {
    fn default() -> Self {
        let mut alignment = AlignmentWindowState::default();
        alignment.set_replays_only(true);
        Self {
            video_capable: false,
            wifi_prompt: None,
            wifi_fields: WifiFields::default(),
            alignment,
            show_alignment: false,
            last_alignment_prompt_seq: 0,
            ball_video: fw6::ball_video::BallVideo::for_identity(V3Identity::Mlm2xPro),
            ball_video_place: PlaceControls::default(),
            old_pairings: fw6::old_pairings::OldPairingsUi::default(),
            embedded: false,
            inline_shown: None,
            nav: None,
        }
    }
}

/// The rows the generic Video page used to draw, under the same keys and
/// labels: the video download (Shot Vision and Impact Vision clips), the
/// experimental ball position video, alignment gate, level sensor, and camera
/// quality. Bluetooth carries no video, so the section exists only in the
/// video-capable modes.
const SHOT_VIDEOS_SECTION: MonitorSettingsSection = MonitorSettingsSection {
    title: "Shot Videos",
    placement: SectionPlacement::AfterVideo,
    restore: &[
        "/Video/AutoDownloadShotVideos",
        "/Monitors/Mlm2xPro/ShowBallPositionVideo",
        "/Monitors/Mlm2xPro/BallVideoWindow",
        "/Monitors/Mlm2xPro/BallVideoCloseDelay",
        "/Monitors/Mlm2xPro/BallVideoStayOpen",
        "/Video/ReduceLiveVideo",
        "/Video/AlignmentGateEnabled",
        "/Video/AutoResumeTiltStream",
    ],
};

const SECTIONS: &[MonitorSettingsSection] = &[];
const SECTIONS_WITH_SHOT_VIDEOS: &[MonitorSettingsSection] = &[SHOT_VIDEOS_SECTION];

impl Mlm2xProPanel {
    fn leave_inline(&mut self, ctx: &SharedContext) {
        match self.inline_shown.take() {
            Some(VideoTab::Alignment) => alignment_window::close(ctx, &mut self.alignment, false),
            Some(VideoTab::Replay) => self.alignment.stop_replay(),
            None => {}
        }
    }

    fn close_alignment(&mut self, ctx: &SharedContext, start_session: bool) {
        self.show_alignment = false;
        alignment_window::close(ctx, &mut self.alignment, start_session);
    }

    fn open_alignment(&mut self, egui_ctx: &egui::Context) {
        self.show_alignment = true;
        crate::ui::theme::focus_window(egui_ctx, alignment_window::viewport_id());
    }

    fn activate_tab(
        &mut self,
        shared: &SharedContext,
        egui_ctx: &egui::Context,
        tab: VideoTab,
        shown: bool,
    ) {
        if shown {
            self.close_alignment(shared, false);
        } else {
            self.alignment.show_tab(tab);
            self.open_alignment(egui_ctx);
        }
    }

    fn tab_button(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &SharedContext,
        tab: VideoTab,
        label: &str,
        hover: &str,
    ) {
        let shown = self.show_alignment && self.alignment.tab == tab;
        let text = if shown {
            format!("{label} (open)")
        } else {
            label.to_string()
        };
        if ui
            .add(egui::Button::new(egui::RichText::new(text).strong()).corner_radius(14.0))
            .on_hover_text(hover)
            .clicked()
        {
            self.activate_tab(ctx, ui.ctx(), tab, shown);
        }
    }

    fn nav_tab_button(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        tab: VideoTab,
        label: &str,
        hover: &str,
        wide: bool,
    ) {
        let icon = match tab {
            VideoTab::Replay => crate::ui::NavIcon::Replay,
            VideoTab::Alignment => crate::ui::NavIcon::Alignment,
        };
        let shown = self.show_alignment && self.alignment.tab == tab;
        let text = if shown {
            format!("{label} (open)")
        } else {
            label.to_string()
        };
        if crate::ui::nav_item(ui, icon, &text, shown, wide)
            .on_hover_text(hover)
            .clicked()
        {
            self.activate_tab(cx.ctx, ui.ctx(), tab, shown);
        }
    }
}

impl MonitorUiPanel for Mlm2xProPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Mlm2xPro
    }

    fn update(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        self.video_capable = matches!(
            cx.ctx.get_settings().monitors.mlm2xpro.connection_mode,
            ConnectionMode::Wifi | ConnectionMode::Usb
        );
        self.alignment.set_replays_only(!self.video_capable);
        self.alignment
            .sync_connection(cx.state.mlm2pro().camera_link_connected());
        if self.video_capable
            && alignment_window::take_alignment_prompt(
                &mut self.last_alignment_prompt_seq,
                cx.state,
            )
        {
            self.alignment.begin_alignment_prompt();
            if self.embedded && !self.show_alignment {
                self.inline_shown = None;
                self.nav = Some(EmbeddedNav::To(EmbeddedPage::Alignment));
            } else {
                self.open_alignment(egui_ctx);
            }
        }
    }

    fn intercept_connect(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) -> bool {
        if !needs_wifi_prompt(
            cx.state.settings.monitors.mlm2xpro.connection_mode,
            &cx.state.settings,
        ) {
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
        self.alignment.select_replay(shot, autoplay);
        if self.embedded && !self.show_alignment {
            self.nav = Some(EmbeddedNav::To(EmbeddedPage::Replays));
            return true;
        }
        self.open_alignment(egui_ctx);
        true
    }

    fn replays_open(&self) -> bool {
        let shown = self.show_alignment || self.inline_shown.is_some();
        shown && self.alignment.tab == VideoTab::Replay
    }

    fn replays_shot(&self) -> Option<&str> {
        let shown = self.show_alignment || self.inline_shown.is_some();
        let shown = shown && self.alignment.tab == VideoTab::Replay;
        shown.then(|| self.alignment.selected_replay()).flatten()
    }

    fn embedded_pages(&self) -> &'static [EmbeddedPage] {
        if self.video_capable {
            &[EmbeddedPage::Replays, EmbeddedPage::Alignment]
        } else {
            &[EmbeddedPage::Replays]
        }
    }

    fn set_embedded(&mut self, on: bool) {
        self.embedded = on;
    }

    fn embedded_popped_out(&self, _page: EmbeddedPage) -> bool {
        self.show_alignment
    }

    fn embedded_pop_out(&mut self, egui_ctx: &egui::Context, page: EmbeddedPage) {
        self.inline_shown = None;
        self.alignment.show_tab(match page {
            EmbeddedPage::Replays => VideoTab::Replay,
            EmbeddedPage::Alignment => VideoTab::Alignment,
        });
        self.open_alignment(egui_ctx);
    }

    fn embedded_bring_back(&mut self, cx: &MonitorUiContext<'_>) {
        self.close_alignment(cx.ctx, false);
    }

    fn draw_embedded(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>, page: EmbeddedPage) {
        let tab = match page {
            EmbeddedPage::Replays => VideoTab::Replay,
            EmbeddedPage::Alignment => VideoTab::Alignment,
        };
        if self.inline_shown != Some(tab) {
            self.leave_inline(cx.ctx);
            self.alignment.show_tab(tab);
            if tab == VideoTab::Replay {
                let shot = self.alignment.selected_replay().map(str::to_string);
                self.alignment.select_replay(shot.as_deref(), false);
            }
            self.inline_shown = Some(tab);
        }
        match alignment_window::draw_embedded(cx.ctx, &mut self.alignment, cx.state, ui) {
            WindowOutcome::Open => {}
            WindowOutcome::Closed => {
                self.inline_shown = None;
                self.close_alignment(cx.ctx, false);
                self.nav = Some(EmbeddedNav::Home);
            }
            WindowOutcome::SessionStarted => {
                self.inline_shown = None;
                self.close_alignment(cx.ctx, true);
                self.nav = Some(EmbeddedNav::Home);
            }
        }
    }

    fn embedded_left(&mut self, cx: &MonitorUiContext<'_>) {
        if !self.show_alignment {
            self.leave_inline(cx.ctx);
        }
    }

    fn take_embedded_nav(&mut self) -> Option<EmbeddedNav> {
        self.nav.take()
    }

    fn settings_side_effect(
        &mut self,
        ctx: &SharedContext,
        path: &str,
        value: &serde_json::Value,
        ui_state: &UiState,
    ) {
        if path != "/Video/AlignmentGateEnabled" {
            return;
        }
        let Some(enabled) = value.as_bool() else {
            return;
        };
        if set_alignment_gate(ctx, &mut self.alignment, ui_state, enabled) {
            self.close_alignment(ctx, false);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        self.tab_button(
            ui,
            cx.ctx,
            VideoTab::Replay,
            "Shot Replays",
            "Watch saved shot videos in their own OS window",
        );
        if self.video_capable {
            self.tab_button(
                ui,
                cx.ctx,
                VideoTab::Alignment,
                "Alignment",
                "Opens Alignment in its own OS window:\n\
                 line up and level the launch monitor\n\
                 and check ball placement",
            );
        }
    }

    fn nav_toolbar(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>, wide: bool) {
        self.nav_tab_button(
            ui,
            cx,
            VideoTab::Replay,
            "Shot Replays",
            "Watch saved shot videos in their own OS window",
            wide,
        );
        if self.video_capable {
            self.nav_tab_button(
                ui,
                cx,
                VideoTab::Alignment,
                "Alignment",
                "Opens Alignment in its own OS window:\n\
                 line up and level the launch monitor\n\
                 and check ball placement",
                wide,
            );
        }
    }

    fn on_exit(&mut self) {
        self.show_alignment = false;
        self.ball_video.stop_decoder();
        self.alignment.stop_all();
    }

    fn windows(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        let prompt_needed = needs_wifi_prompt(
            cx.state.settings.monitors.mlm2xpro.connection_mode,
            &cx.state.settings,
        );
        if let Some(prompt) = &mut self.wifi_prompt {
            // Finished (Save/Cancel/close) and stale (the network configured
            // elsewhere or the mode changed) both end the prompt; a stale one
            // saved nothing and cannot overwrite what replaced it.
            if !matches!(
                wifi_prompt::frame(prompt, egui_ctx, cx, prompt_needed),
                wifi_prompt::PromptFrame::Open
            ) {
                self.wifi_prompt = None;
            }
        }
        self.old_pairings.window(egui_ctx, cx);
        // The camera is the Alignment window's while that is open.
        self.ball_video.show(egui_ctx, cx, self.show_alignment);
        if !self.show_alignment {
            return;
        }
        match alignment_window::render(cx.ctx, &mut self.alignment, cx.state, egui_ctx) {
            WindowOutcome::Open => {}
            WindowOutcome::Closed => self.close_alignment(cx.ctx, false),
            WindowOutcome::SessionStarted => self.close_alignment(cx.ctx, true),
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
                dirty |= fw6::settings_ui::send_club_row(ui, cx, V3Identity::Mlm2xPro, draft, edit);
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
        fw6::settings_ui::advanced_rows(ui, cx, V3Identity::Mlm2xPro, draft, edit);
        self.old_pairings.show(ui, cx);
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
            let mut dirty = shot_videos::common_rows(ui, cx, draft, edit);
            dirty |= fw6::ball_video::settings_rows(
                ui,
                cx,
                V3Identity::Mlm2xPro,
                &mut self.ball_video_place,
                draft,
                edit,
            );
            if fw6::settings_ui::alignment_gate_row(ui, cx, &mut self.alignment, draft, edit) {
                self.close_alignment(cx.ctx, false);
            }
            dirty |= fw6::settings_ui::level_sensor_option(ui, cx, draft, edit);
            dirty |= shot_videos::reduce_live_video_row(ui, cx, draft, edit);
            return dirty;
        }
        false
    }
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
            assert_eq!(titles(&mut panel, &ctx), ["Shot Videos"], "{mode:?}");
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
            panel.intercept_connect(
                &egui_ctx,
                &MonitorUiContext {
                    ctx: &ctx,
                    state: &state,
                },
            )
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

    #[test]
    fn shot_videos_section_renders_ball_video_and_alignment_rows() {
        let dir = crate::testdirs::TempDirGuard::new("xpro-replay-tab-rows");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        ctx.update_settings(|s| s.monitors.mlm2xpro.connection_mode = ConnectionMode::Wifi);
        let egui_ctx = egui::Context::default();
        let mut panel = Mlm2xProPanel::default();
        let state = ctx.snapshot();
        let cx = MonitorUiContext {
            ctx: &ctx,
            state: &state,
        };
        panel.update(&egui_ctx, &cx);
        let sections = panel.settings_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].placement, SectionPlacement::AfterVideo);

        let mut draft = ctx.get_settings();
        let mut json = crate::settings::SettingsJsonCache::default();
        let mut edits = form::TextEdits::default();
        let mut undo = None;
        let mut pending_switch = None;
        let out = egui_ctx.run(egui::RawInput::default(), |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                let mut edit = SectionState {
                    json: &mut json,
                    edits: &mut edits,
                    undo: &mut undo,
                    pending_switch: &mut pending_switch,
                };
                panel.settings_section(0, ui, &cx, &mut draft, &mut edit);
            });
        });
        let mut texts = Vec::new();
        fn collect(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        out.shapes
            .iter()
            .for_each(|s| collect(&s.shape, &mut texts));
        for expected in [
            "Ball Position Video (Experimental)",
            "Show Ball Position Video While Placing the Ball",
            "Stay Open After the Ball Is Ready",
            "Require Alignment Before Session",
            "Keep Alignment Level Sensor Active",
            "Reduce Live Video Quality (Slow Computers)",
        ] {
            assert!(
                texts.iter().any(|t| t == expected),
                "missing {expected:?} in {texts:?}"
            );
        }
    }

    /// A prompt that goes stale while it is open closes without saving: the
    /// shared network saved elsewhere — or a mode change — ends its open
    /// condition, so it cannot overwrite what replaced it.
    #[test]
    fn a_stale_wifi_prompt_closes() {
        let dir = crate::testdirs::TempDirGuard::new("xpro-wifi-stale");
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        let egui_ctx = egui::Context::default();
        let mut panel = Mlm2xProPanel::default();
        // The panel frames read the process-wide Wi-Fi-name cache.
        let _wifi_guard = crate::launch_monitor::mlm::wifi_current::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ctx.update_settings(|s| s.monitors.mlm2xpro.connection_mode = ConnectionMode::Wifi);

        let frames = |panel: &mut Mlm2xProPanel| {
            let state = ctx.snapshot();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 900.0),
                )),
                ..Default::default()
            };
            let _ = egui_ctx.run(input, |egui_ctx| {
                panel.windows(egui_ctx, &MonitorUiContext {
                    ctx: &ctx,
                    state: &state,
                });
            });
        };
        let ask = |panel: &mut Mlm2xProPanel| {
            let state = ctx.snapshot();
            panel.intercept_connect(
                &egui_ctx,
                &MonitorUiContext {
                    ctx: &ctx,
                    state: &state,
                },
            )
        };

        assert!(ask(&mut panel), "nothing saved: the popup opens");
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_some(), "open while needed");

        // Saved in Settings (the shared credentials): the open prompt is stale.
        ctx.update_settings(|s| {
            crate::launch_monitor::mlm::wifi_credentials::store(s, "HomeNet", "pw".into())
        });
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_none(), "a stale prompt closes");

        // A mode change does the same: reopen, switch mode, it closes.
        ctx.update_settings(|s| {
            crate::launch_monitor::mlm::wifi_credentials::store(s, "", String::new());
        });
        assert!(ask(&mut panel));
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_some());
        ctx.update_settings(|s| {
            s.monitors.mlm2xpro.connection_mode = ConnectionMode::Bluetooth;
        });
        frames(&mut panel);
        assert!(panel.wifi_prompt.is_none(), "a mode change ends the prompt");
    }
}
