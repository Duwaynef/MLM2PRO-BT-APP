//! Hook through which a driver adds its own UI to the generic app shell.

use super::{LaunchMonitorKind, MonitorCommand};
use crate::settings::AppSettings;
use crate::state::{SharedContext, UiState};
use eframe::egui;

/// Read-only app state for one frame; commands go through `ctx`.
pub struct MonitorUiContext<'a> {
    pub ctx: &'a SharedContext,
    pub state: &'a UiState,
}

/// A device-specific button on the Home page.
pub struct MonitorAction {
    pub label: &'static str,
    pub hover: &'static str,
    pub command: fn() -> MonitorCommand,
}

/// A settings section that belongs to one driver alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorSettingsSection {
    pub title: &'static str,
    pub placement: SectionPlacement,
}

/// Where the Settings page lists a [`MonitorSettingsSection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionPlacement {
    AfterLaunchMonitor,
    AfterVideo,
}

/// Places for extra rows in the two columns of the "Launch Monitor" settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionSlot {
    /// Left column, below "Auto-Connect".
    AfterAutoConnect,
    /// Right column, above "Reconnect Wait Time".
    BeforeReconnectWait,
}

/// Driver-specific UI of the active launch monitor, created whenever it becomes
/// active by [`MonitorDescriptor::ui_panel`](super::MonitorDescriptor::ui_panel).
///
/// Every hook defaults to adding nothing. Hooks that edit `draft`, the unsaved
/// state of the Settings page, return whether they changed it.
pub trait MonitorUiPanel {
    fn kind(&self) -> LaunchMonitorKind;

    /// Called every frame before anything is drawn, whichever page is open.
    fn update(&mut self, _egui_ctx: &egui::Context, _cx: &MonitorUiContext<'_>) {}

    /// Buttons for the app's top bar, laid out right to left.
    fn toolbar(&mut self, _ui: &mut egui::Ui, _cx: &MonitorUiContext<'_>) {}

    /// Status pills for the header of the Home page's device card, next to the
    /// battery and signal, laid out right to left.
    fn home_pills(&self, _ui: &mut egui::Ui, _cx: &MonitorUiContext<'_>) {}

    /// Buttons for the Home page's device card.
    fn home_actions(&self) -> &'static [MonitorAction] {
        &[]
    }

    /// The user clicked "Connect" on the Home page. Return `true` to hold the
    /// command back, e.g. to ask for missing settings first. The panel then
    /// sends it itself once it can work.
    fn intercept_connect(
        &mut self,
        _egui_ctx: &egui::Context,
        _cx: &MonitorUiContext<'_>,
    ) -> bool {
        false
    }

    /// Called every frame: take over into the Settings page's `draft` what the
    /// panel has saved by itself since the last call, or the page would undo it.
    fn sync_draft(&mut self, _draft: &mut AppSettings, _saved: &AppSettings) {}

    /// Top of the "Launch Monitor" settings, e.g. a transport selector.
    fn connection_mode(
        &mut self,
        _ui: &mut egui::Ui,
        _cx: &MonitorUiContext<'_>,
        _draft: &mut AppSettings,
    ) -> bool {
        false
    }

    /// Extra rows among the generic "Launch Monitor" settings. Called once per
    /// [`ConnectionSlot`].
    fn connection_options(
        &mut self,
        _slot: ConnectionSlot,
        _ui: &mut egui::Ui,
        _draft: &mut AppSettings,
    ) -> bool {
        false
    }

    /// Further rows below the generic "Launch Monitor" settings.
    fn connection_extras(
        &mut self,
        _ui: &mut egui::Ui,
        _cx: &MonitorUiContext<'_>,
        _draft: &mut AppSettings,
    ) -> bool {
        false
    }

    /// Top of the video settings.
    fn video_settings(
        &mut self,
        _ui: &mut egui::Ui,
        _cx: &MonitorUiContext<'_>,
        _draft: &mut AppSettings,
    ) -> bool {
        false
    }

    /// Extra rows among the generic video settings, below the shot video
    /// download option.
    fn video_options(&mut self, _ui: &mut egui::Ui, _draft: &mut AppSettings) -> bool {
        false
    }

    /// Settings sections that belong to this driver alone.
    fn settings_sections(&self) -> &'static [MonitorSettingsSection] {
        &[]
    }

    /// Render the content of `settings_sections()[index]`.
    fn settings_section(
        &mut self,
        _index: usize,
        _ui: &mut egui::Ui,
        _cx: &MonitorUiContext<'_>,
        _draft: &mut AppSettings,
    ) -> bool {
        false
    }

    /// Whether the driver's "Advanced Debug" window is open, for the shell to
    /// change. `None` if the driver has no such window.
    fn debug_tool_open(&mut self) -> Option<&mut bool> {
        None
    }

    /// Render the window behind [`debug_tool_open`](Self::debug_tool_open), if
    /// it is open.
    fn debug_window(&mut self, _egui_ctx: &egui::Context, _cx: &MonitorUiContext<'_>) {}

    /// Render the driver's other OS windows, if any are open.
    fn windows(&mut self, _egui_ctx: &egui::Context, _cx: &MonitorUiContext<'_>) {}

    /// The app is exiting or another monitor takes over: stop decoders and the
    /// like.
    fn on_exit(&mut self) {}
}
