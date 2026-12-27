//! Shared "Remove Old MLM Pairings" troubleshooting row and confirmation modal
//! used by both the MLM2PRO and MLM2XPRO Settings panels.
//!
//! Only shown on Windows (macOS provides no API to remove pairings
//! programmatically, and Linux does not need it). The removal itself runs off
//! the UI thread via [`crate::ble::spawn_unpair_all_mlm`] under
//! `crash::guard`.

use crate::ble::{spawn_unpair_all_mlm, UnpairBatchResult};
use crate::launch_monitor::{unit_is_up, MonitorUiContext};
use crate::ui::form::{note, setting_row};
use crate::ui::theme;
use eframe::egui;
use std::sync::mpsc::Receiver;

pub const BUTTON_LABEL: &str = "Remove Old MLM Pairings";
pub const BUTTON_HOVER: &str = "Removes every paired Bluetooth device named MLM2… from \
     Windows. Use it if connecting fails after using another MLM app. Disconnect first.";
pub const DISABLED_HOVER: &str = "Disconnect first before removing old MLM pairings.";
pub const RUNNING_NOTE: &str = "Removing old MLM pairings…";

pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm_remove_old_pairings_confirm")
}

/// Whether bulk pairing removal is supported on the current OS.
pub const fn is_supported() -> bool {
    cfg!(target_os = "windows")
}

/// Format the outcome of a manual removal run for both the inline result line
/// and the snackbar.
pub fn format_result_message(result: &UnpairBatchResult) -> String {
    let removed = result.removed_count();
    let failures: Vec<String> = result
        .failed_entries()
        .map(|(name, reason)| format!("{name}: {reason}"))
        .collect();
    let mut parts = Vec::new();
    if removed > 0 {
        parts.push(format!("Removed {removed} pairing(s)"));
    }
    if !failures.is_empty() {
        parts.push(format!("Failed to remove: {}", failures.join("; ")));
    }
    if parts.is_empty() {
        if let Some(err) = &result.enumeration_error {
            return format!("Could not check Bluetooth pairings: {err}");
        }
        return "No MLM pairings found".to_string();
    }
    if let Some(err) = &result.enumeration_error {
        parts.push(format!("Warning: {err}"));
    }
    parts.join(". ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModalChoice {
    Remove,
    Cancel,
}

/// UI state for the shared "Remove Old MLM Pairings" button, confirm modal,
/// background run, and result message.
#[derive(Default)]
pub struct OldPairingsUi {
    confirm_open: bool,
    pending: Option<Receiver<UnpairBatchResult>>,
    /// `(message, is_error)` of the most recent completed run.
    last_result: Option<(String, bool)>,
}

impl OldPairingsUi {
    /// Draw the button row and inline result line. Hidden on non-Windows OSes.
    pub fn show(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        self.poll(cx);
        self.show_with_support(ui, cx, is_supported());
    }

    fn show_with_support(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>, supported: bool) {
        if !supported {
            return;
        }
        let connected_or_connecting = unit_is_up(cx.ctx);
        let running = self.pending.is_some();
        let enabled = !connected_or_connecting && !running;
        let disabled_reason = if running {
            RUNNING_NOTE
        } else {
            DISABLED_HOVER
        };

        ui.add_space(6.0);
        setting_row(ui, "", |ui| {
            let resp = ui
                .add_enabled(enabled, egui::Button::new(BUTTON_LABEL))
                .on_hover_text(BUTTON_HOVER)
                .on_disabled_hover_text(disabled_reason);
            if resp.clicked() {
                self.confirm_open = true;
                theme::focus_window(ui.ctx(), viewport_id());
            }
        });
        if running {
            note(ui, RUNNING_NOTE);
        } else if let Some((msg, is_error)) = &self.last_result {
            let palette = theme::Palette::of(ui.ctx());
            let color = if *is_error {
                palette.readable(palette.error)
            } else {
                palette.muted
            };
            ui.add(egui::Label::new(egui::RichText::new(msg).size(13.0).color(color)).wrap());
        }
    }

    /// Draw the confirmation modal via [`theme::show_secondary_window`] while
    /// open.
    pub fn window(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        self.poll(cx);
        if !self.confirm_open {
            return;
        }
        let scale_percent = cx
            .state
            .settings
            .application_settings
            .clamped_ui_scale_percent();
        let mut choice = None;
        let still_open = theme::show_secondary_window(
            egui_ctx,
            viewport_id(),
            "Remove Old MLM Pairings",
            [440.0, 260.0],
            [380.0, 220.0],
            scale_percent,
            |_, ui| {
                choice = self.modal_content(ui);
            },
        );
        match choice {
            Some(ModalChoice::Remove) => {
                self.confirm_open = false;
                self.start_removal(egui_ctx, cx);
            }
            Some(ModalChoice::Cancel) => {
                self.confirm_open = false;
            }
            None if !still_open => {
                self.confirm_open = false;
            }
            None => {}
        }
    }

    fn modal_content(&self, ui: &mut egui::Ui) -> Option<ModalChoice> {
        theme::section_title(ui, "Remove Old MLM Pairings?");
        ui.add_space(6.0);
        ui.label("This will:");
        ui.add_space(4.0);
        ui.label("• Find paired Bluetooth LE and classic devices whose name starts with MLM2 (such as MLM2_BT_…, MLM2-…, MLM2XPRO…).");
        ui.label("• Remove each matching pairing from Windows.");
        ui.label("• Leave all other Bluetooth devices untouched.");
        ui.label("• Log each removal by device name only (never its address).");
        ui.add_space(10.0);

        let mut choice = None;
        ui.horizontal(|ui| {
            let remove = ui.add(
                egui::Button::new(
                    egui::RichText::new("Remove")
                        .color(theme::on_status(ui.ctx(), theme::error(ui.ctx())))
                        .strong(),
                )
                .fill(theme::error(ui.ctx())),
            );
            if remove.clicked() {
                choice = Some(ModalChoice::Remove);
            }
            if ui.button("Cancel").clicked() {
                choice = Some(ModalChoice::Cancel);
            }
        });
        choice
    }

    fn start_removal(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        if self.pending.is_some() {
            return;
        }
        self.last_result = None;
        let repaint = egui_ctx.clone();
        let rx = spawn_unpair_all_mlm(cx.ctx.logger.clone(), move || {
            repaint.request_repaint();
        });
        self.pending = Some(rx);
    }

    fn poll(&mut self, cx: &MonitorUiContext<'_>) {
        let Some(rx) = &self.pending else { return };
        match rx.try_recv() {
            Ok(result) => {
                self.pending = None;
                let msg = format_result_message(&result);
                let is_error =
                    result.enumeration_error.is_some() || result.failed_entries().next().is_some();
                self.last_result = Some((msg.clone(), is_error));
                cx.ctx.show_snackbar(&msg, 4);
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                let msg =
                    "Could not remove Bluetooth pairings: background task stopped".to_string();
                self.last_result = Some((msg.clone(), true));
                cx.ctx.show_snackbar(&msg, 4);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ble::UnpairEntry;
    use crate::launch_monitor::{MonitorLinkState, MonitorStatus};
    use crate::state::SharedContext;
    use tokio::sync::mpsc;

    fn test_ctx(tag: &str) -> (crate::testdirs::TempDirGuard, SharedContext) {
        let dir = crate::testdirs::TempDirGuard::new(tag);
        let (tx, _rx) = mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.path().to_path_buf(), tx);
        (dir, ctx)
    }

    fn click_label(
        egui_ctx: &egui::Context,
        label: &str,
        mut draw: impl FnMut(&mut egui::Ui),
    ) -> bool {
        let mut frame = |events: Vec<egui::Event>| {
            let out = egui_ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| draw(ui));
                },
            );
            let mut found = None;
            fn find(shape: &egui::Shape, target: &str, found: &mut Option<egui::Pos2>) {
                match shape {
                    egui::Shape::Text(t) if t.galley.text() == target => {
                        *found = Some(t.pos + t.galley.rect.center().to_vec2());
                    }
                    egui::Shape::Vec(shapes) => {
                        for s in shapes {
                            find(s, target, found);
                        }
                    }
                    _ => {}
                }
            }
            for s in &out.shapes {
                find(&s.shape, label, &mut found);
            }
            found
        };
        let Some(pos) = frame(vec![]) else {
            return false;
        };
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }]);
        frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }]);
        true
    }

    #[test]
    fn result_message_formatting_covers_all_cases() {
        assert_eq!(
            format_result_message(&UnpairBatchResult::default()),
            "No MLM pairings found"
        );
        assert_eq!(
            format_result_message(&UnpairBatchResult {
                entries: vec![UnpairEntry {
                    name: "MLM2-ABC".into(),
                    outcome: Ok(()),
                }],
                enumeration_error: None,
            }),
            "Removed 1 pairing(s)"
        );
        assert_eq!(
            format_result_message(&UnpairBatchResult {
                entries: vec![
                    UnpairEntry {
                        name: "MLM2-ABC".into(),
                        outcome: Ok(()),
                    },
                    UnpairEntry {
                        name: "MLM2_BT_9".into(),
                        outcome: Err("timed out".into()),
                    },
                ],
                enumeration_error: None,
            }),
            "Removed 1 pairing(s). Failed to remove: MLM2_BT_9: timed out"
        );
        assert_eq!(
            format_result_message(&UnpairBatchResult {
                entries: vec![],
                enumeration_error: Some("radio off".into()),
            }),
            "Could not check Bluetooth pairings: radio off"
        );
    }

    #[test]
    fn button_is_disabled_while_connected_or_connecting() {
        use crate::launch_monitor::{
            mock_monitor, ArmIntent, LaunchMonitor, LaunchMonitorKind, MonitorCapabilities,
            MonitorFuture, MonitorHandle,
        };
        use std::any::Any;
        use std::sync::{Arc, Mutex};

        struct StubMonitor(Arc<Mutex<MonitorLinkState>>);

        impl LaunchMonitor for StubMonitor {
            fn kind(&self) -> LaunchMonitorKind {
                LaunchMonitorKind::Mock
            }
            fn capabilities(&self) -> &'static MonitorCapabilities {
                &mock_monitor::CAPS
            }
            fn status(&self) -> MonitorStatus {
                MonitorStatus {
                    link: *self.0.lock().unwrap(),
                    ..Default::default()
                }
            }
            fn start_background_tasks(&self) {}
            fn connect(&self) -> MonitorFuture {
                Box::pin(std::future::ready(()))
            }
            fn disconnect(&self) -> MonitorFuture {
                Box::pin(std::future::ready(()))
            }
            fn arm(&self, _intent: ArmIntent) -> MonitorFuture {
                Box::pin(std::future::ready(()))
            }
            fn disarm(&self) -> MonitorFuture {
                Box::pin(std::future::ready(()))
            }
            fn resubscribe(&self) -> MonitorFuture {
                Box::pin(std::future::ready(()))
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let (_dir, ctx) = test_ctx("old-pairings-disabled");
        let link = Arc::new(Mutex::new(MonitorLinkState::Disconnected));
        let monitor: MonitorHandle = Arc::new(StubMonitor(Arc::clone(&link)));
        ctx.set_active_monitor(&monitor);

        let egui_ctx = egui::Context::default();
        let mut ui_state_panel = OldPairingsUi::default();

        for active_link in [MonitorLinkState::Connected, MonitorLinkState::Connecting] {
            *link.lock().unwrap() = active_link;
            let state = ctx.snapshot();
            let cx = MonitorUiContext {
                ctx: &ctx,
                state: &state,
            };
            assert!(click_label(&egui_ctx, BUTTON_LABEL, |ui| {
                ui_state_panel.show_with_support(ui, &cx, true);
            }));
            assert!(
                !ui_state_panel.confirm_open,
                "modal must not open while {active_link:?}"
            );
        }

        // Disconnected: clicking opens the confirm modal.
        *link.lock().unwrap() = MonitorLinkState::Disconnected;
        let state = ctx.snapshot();
        let cx = MonitorUiContext {
            ctx: &ctx,
            state: &state,
        };
        assert!(click_label(&egui_ctx, BUTTON_LABEL, |ui| {
            ui_state_panel.show_with_support(ui, &cx, true);
        }));
        assert!(ui_state_panel.confirm_open);
    }

    #[test]
    fn confirm_modal_cancel_and_remove_flow() {
        let (_dir, ctx) = test_ctx("old-pairings-modal");
        let egui_ctx = egui::Context::default();
        let mut panel = OldPairingsUi {
            confirm_open: true,
            ..Default::default()
        };

        // Cancel closes without starting work.
        let mut choice = None;
        assert!(click_label(&egui_ctx, "Cancel", |ui| {
            choice = panel.modal_content(ui);
        }));
        assert_eq!(choice, Some(ModalChoice::Cancel));
        if matches!(choice, Some(ModalChoice::Cancel)) {
            panel.confirm_open = false;
        }
        assert!(!panel.confirm_open);
        assert!(panel.pending.is_none());

        // Remove yields ModalChoice::Remove and completes via poll().
        panel.confirm_open = true;
        let mut choice = None;
        assert!(click_label(&egui_ctx, "Remove", |ui| {
            choice = panel.modal_content(ui);
        }));
        assert_eq!(choice, Some(ModalChoice::Remove));

        let (tx, rx) = std::sync::mpsc::channel();
        panel.confirm_open = false;
        panel.pending = Some(rx);
        tx.send(UnpairBatchResult {
            entries: vec![UnpairEntry {
                name: "MLM2_BT_123".into(),
                outcome: Ok(()),
            }],
            enumeration_error: None,
        })
        .unwrap();
        let state = ctx.snapshot();
        let cx = MonitorUiContext {
            ctx: &ctx,
            state: &state,
        };
        panel.poll(&cx);
        assert!(panel.pending.is_none());
        assert_eq!(
            panel.last_result.as_ref().map(|(m, e)| (m.as_str(), *e)),
            Some(("Removed 1 pairing(s)", false))
        );
    }
}
