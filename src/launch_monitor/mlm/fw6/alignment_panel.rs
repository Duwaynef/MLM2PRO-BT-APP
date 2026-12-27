//! The Alignment / Shot Replays glue both MLM panels share: one window state,
//! its toolbar buttons and nav entries, the pages inside the main window and
//! the Settings-page rows around it. Each panel owns one [`AlignmentPanel`]
//! and forwards the `MonitorUiPanel` methods through
//! [`forward_alignment_panel!`]; what differs per unit (the identity of the
//! settings, whether the Alignment tab is offered) is data, not a device gate.

use super::alignment_window::{
    self, set_alignment_gate, AlignmentWindowState, VideoTab, WindowOutcome,
};
use crate::launch_monitor::mlm::fw6;
use crate::launch_monitor::mlm::mlm2pro::Mlm2ProView as _;
use crate::launch_monitor::mlm::v3::V3Identity;
use crate::launch_monitor::{EmbeddedNav, EmbeddedPage, MonitorUiContext, SectionState};
use crate::settings::AppSettings;
use crate::state::{SharedContext, UiState};
use crate::ui::place_controls::PlaceControls;
use crate::ui::shot_videos;
use eframe::egui;

const ALIGNMENT_HOVER: &str = "Opens Alignment in its own OS window:\n\
                               line up and level the launch monitor\n\
                               and check ball placement";
const REPLAY_HOVER: &str = "Watch saved shot videos in their own OS window";

pub struct AlignmentPanel {
    pub alignment: AlignmentWindowState,
    pub show_alignment: bool,
    /// Whether the Alignment tab and page exist (the unit's mode carries
    /// video). Shot Replays always do. A unit that always has video leaves it on.
    pub alignment_offered: bool,
    /// Last `UiState::alignment_prompt_seq` that opened the window.
    last_alignment_prompt_seq: u64,
    /// The shell draws the pages inside the main window.
    embedded: bool,
    /// The tab drawn in the main window last frame, while it is.
    inline_shown: Option<VideoTab>,
    /// A page change an opener asked for, for the shell to take.
    nav: Option<EmbeddedNav>,
}

impl Default for AlignmentPanel {
    fn default() -> Self {
        Self {
            alignment: AlignmentWindowState::default(),
            show_alignment: false,
            alignment_offered: true,
            last_alignment_prompt_seq: 0,
            embedded: false,
            inline_shown: None,
            nav: None,
        }
    }
}

fn tab_of(page: EmbeddedPage) -> VideoTab {
    match page {
        EmbeddedPage::Replays => VideoTab::Replay,
        EmbeddedPage::Alignment => VideoTab::Alignment,
    }
}

impl AlignmentPanel {
    /// Stop what the page inside the main window ran: the alignment's
    /// camera streams, or the replay's playback.
    fn leave_inline(&mut self, ctx: &SharedContext) {
        match self.inline_shown.take() {
            Some(VideoTab::Alignment) => alignment_window::close(ctx, &mut self.alignment, false),
            Some(VideoTab::Replay) => self.alignment.stop_replay(),
            None => {}
        }
    }

    /// Close the Alignment viewport, stop its ffmpeg decoders and tell the
    /// device to stop pushing RTSP streams. `start_session` then arms the device.
    pub fn close_alignment(&mut self, ctx: &SharedContext, start_session: bool) {
        self.show_alignment = false;
        alignment_window::close(ctx, &mut self.alignment, start_session);
    }

    /// Show the Alignment viewport and raise it (Wayland would otherwise map it
    /// behind the main window).
    fn open_alignment(&mut self, egui_ctx: &egui::Context) {
        self.show_alignment = true;
        crate::ui::theme::focus_window(egui_ctx, alignment_window::viewport_id());
    }

    /// The per-frame part of `update`: follow the camera link and open the
    /// window (or the page) when a session waits for its alignment.
    pub fn update(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        use crate::launch_monitor::mlm::mlm2pro::Mlm2ProView;
        self.alignment
            .sync_connection(cx.state.mlm2pro().camera_link_connected());
        if self.alignment_offered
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

    /// The one action behind both the bar's buttons and the rail's nav
    /// entries: opening the tab switches the window to it, pressing the open
    /// one closes it.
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
            if tab == VideoTab::Alignment {
                let fw6 = shared.read_ui(|ui| ui.mlm2pro().camera_while_armed_ok());
                self.alignment.prepare_open(fw6);
            }
            self.open_alignment(egui_ctx);
        }
    }

    /// Top-bar button for one tab of the Alignment window: opens the window
    /// there, switches an open one to it, or closes it if it is already shown.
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

    /// One navigation-rail entry: the shell's nav-item grammar (icon + text,
    /// one height, the shared selected and hover states) around the tab the
    /// bar's button opens.
    fn nav_tab_button(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        tab: VideoTab,
        label: &str,
        hover: &str,
        wide: bool,
    ) {
        // Each tab carries its own nav icon, as the shell's pages do.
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

    pub fn toolbar(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        // The bar is right-to-left: the first button added sits furthest
        // right, so the bar reads Alignment, then Shot Replays.
        self.tab_button(ui, cx.ctx, VideoTab::Replay, "Shot Replays", REPLAY_HOVER);
        if self.alignment_offered {
            self.tab_button(
                ui,
                cx.ctx,
                VideoTab::Alignment,
                "Alignment",
                ALIGNMENT_HOVER,
            );
        }
    }

    pub fn nav_toolbar(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>, wide: bool) {
        // The same entries the bar carries, in the rail's order (the bar is
        // right-to-left, the rail reads top-down).
        self.nav_tab_button(ui, cx, VideoTab::Replay, "Shot Replays", REPLAY_HOVER, wide);
        if self.alignment_offered {
            self.nav_tab_button(
                ui,
                cx,
                VideoTab::Alignment,
                "Alignment",
                ALIGNMENT_HOVER,
                wide,
            );
        }
    }

    pub fn embedded_pages(&self) -> &'static [EmbeddedPage] {
        if self.alignment_offered {
            &[EmbeddedPage::Replays, EmbeddedPage::Alignment]
        } else {
            &[EmbeddedPage::Replays]
        }
    }

    pub fn set_embedded(&mut self, on: bool) {
        self.embedded = on;
    }

    /// One window holds both tabs and one state: while it is open, both
    /// pages show the placeholder, never a second live instance.
    pub fn embedded_popped_out(&self, _page: EmbeddedPage) -> bool {
        self.show_alignment
    }

    /// The content (and its decoders) moves as it is: no stop, no restart.
    pub fn embedded_pop_out(&mut self, egui_ctx: &egui::Context, page: EmbeddedPage) {
        self.inline_shown = None;
        self.alignment.show_tab(tab_of(page));
        self.open_alignment(egui_ctx);
    }

    pub fn embedded_bring_back(&mut self, cx: &MonitorUiContext<'_>) {
        self.close_alignment(cx.ctx, false);
    }

    pub fn draw_embedded(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        page: EmbeddedPage,
    ) {
        let tab = tab_of(page);
        if self.inline_shown != Some(tab) {
            // Another page of this driver was on screen (or none): stop what
            // it ran, then start this one from a clean state.
            self.leave_inline(cx.ctx);
            self.alignment.show_tab(tab);
            if tab == VideoTab::Alignment {
                self.alignment
                    .prepare_open(cx.state.mlm2pro().camera_while_armed_ok());
            }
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

    pub fn embedded_left(&mut self, cx: &MonitorUiContext<'_>) {
        if !self.show_alignment {
            self.leave_inline(cx.ctx);
        }
    }

    pub fn take_embedded_nav(&mut self) -> Option<EmbeddedNav> {
        self.nav.take()
    }

    /// The same effect as the gate checkbox on the Settings page: the gate
    /// may release a session that waits for its alignment.
    pub fn settings_side_effect(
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

    pub fn open_replays(
        &mut self,
        egui_ctx: &egui::Context,
        shot: Option<&str>,
        autoplay: bool,
    ) -> bool {
        self.alignment.select_replay(shot, autoplay);
        if self.embedded && !self.show_alignment {
            // The page is in the main window: show it there, on that shot.
            self.nav = Some(EmbeddedNav::To(EmbeddedPage::Replays));
            return true;
        }
        self.open_alignment(egui_ctx);
        true
    }

    pub fn replays_open(&self) -> bool {
        let shown = self.show_alignment || self.inline_shown.is_some();
        shown && self.alignment.tab == VideoTab::Replay
    }

    pub fn replays_shot(&self) -> Option<&str> {
        let shown = self.replays_open();
        shown.then(|| self.alignment.selected_replay()).flatten()
    }

    /// The Alignment window itself, drawn while it is open.
    pub fn render_window(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        if !self.show_alignment {
            return;
        }
        match alignment_window::render(cx.ctx, &mut self.alignment, cx.state, egui_ctx) {
            WindowOutcome::Open => {}
            WindowOutcome::Closed => self.close_alignment(cx.ctx, false),
            WindowOutcome::SessionStarted => self.close_alignment(cx.ctx, true),
        }
    }

    /// The "Shot Videos" section: the rows the generic Video page used to
    /// draw for an MLM unit — the video download (both the Shot Vision
    /// and the Impact Vision clip follow it), the ball position video, the
    /// alignment gate with its camera quality, and the level sensor.
    pub fn shot_videos_rows(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        identity: V3Identity,
        ball_video_place: &mut PlaceControls,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        let mut dirty = shot_videos::common_rows(ui, cx, draft, edit);
        dirty |= fw6::ball_video::settings_rows(ui, cx, identity, ball_video_place, draft, edit);
        if fw6::settings_ui::alignment_gate_row(ui, cx, &mut self.alignment, draft, edit) {
            self.close_alignment(cx.ctx, false);
        }
        dirty |= fw6::settings_ui::level_sensor_option(ui, cx, draft, edit);
        dirty |= shot_videos::reduce_live_video_row(ui, cx, draft, edit);
        dirty
    }
}

/// The `MonitorUiPanel` methods that only hand over to the panel's
/// [`AlignmentPanel`] field `align`, so each unit lists them once.
#[macro_export]
macro_rules! forward_alignment_panel {
    () => {
        fn embedded_pages(&self) -> &'static [$crate::launch_monitor::EmbeddedPage] {
            self.align.embedded_pages()
        }

        fn set_embedded(&mut self, on: bool) {
            self.align.set_embedded(on);
        }

        fn embedded_popped_out(&self, page: $crate::launch_monitor::EmbeddedPage) -> bool {
            self.align.embedded_popped_out(page)
        }

        fn embedded_pop_out(
            &mut self,
            egui_ctx: &eframe::egui::Context,
            page: $crate::launch_monitor::EmbeddedPage,
        ) {
            self.align.embedded_pop_out(egui_ctx, page);
        }

        fn embedded_bring_back(&mut self, cx: &$crate::launch_monitor::MonitorUiContext<'_>) {
            self.align.embedded_bring_back(cx);
        }

        fn draw_embedded(
            &mut self,
            ui: &mut eframe::egui::Ui,
            cx: &$crate::launch_monitor::MonitorUiContext<'_>,
            page: $crate::launch_monitor::EmbeddedPage,
        ) {
            self.align.draw_embedded(ui, cx, page);
        }

        fn embedded_left(&mut self, cx: &$crate::launch_monitor::MonitorUiContext<'_>) {
            self.align.embedded_left(cx);
        }

        fn take_embedded_nav(&mut self) -> Option<$crate::launch_monitor::EmbeddedNav> {
            self.align.take_embedded_nav()
        }

        fn settings_side_effect(
            &mut self,
            ctx: &$crate::state::SharedContext,
            path: &str,
            value: &serde_json::Value,
            ui_state: &$crate::state::UiState,
        ) {
            self.align.settings_side_effect(ctx, path, value, ui_state);
        }

        fn open_replays(
            &mut self,
            egui_ctx: &eframe::egui::Context,
            shot: Option<&str>,
            autoplay: bool,
        ) -> bool {
            self.align.open_replays(egui_ctx, shot, autoplay)
        }

        fn replays_open(&self) -> bool {
            self.align.replays_open()
        }

        fn replays_shot(&self) -> Option<&str> {
            self.align.replays_shot()
        }

        fn toolbar(
            &mut self,
            ui: &mut eframe::egui::Ui,
            cx: &$crate::launch_monitor::MonitorUiContext<'_>,
        ) {
            self.align.toolbar(ui, cx);
        }

        fn nav_toolbar(
            &mut self,
            ui: &mut eframe::egui::Ui,
            cx: &$crate::launch_monitor::MonitorUiContext<'_>,
            wide: bool,
        ) {
            self.align.nav_toolbar(ui, cx, wide);
        }
    };
}
