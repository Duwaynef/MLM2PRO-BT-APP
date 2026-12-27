//! "Export Logs for Support": asks what to include, then where to save the zip.

use super::settings::open_dialog;
use super::AppShell;
use crate::log_export::export_logs;
use crate::ui::theme;
use chrono::{DateTime, Local};
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Default)]
pub(super) struct LogExport {
    pub(super) open: bool,
    include_settings: bool,
    /// File dialog, while it is open.
    chosen: Option<Receiver<Option<PathBuf>>>,
}

fn export_name(now: DateTime<Local>) -> String {
    format!("MLM2PRO-BT-APP-Logs-{}.zip", now.format("%Y-%m-%d-%H%M%S"))
}

pub(super) fn button(app: &mut AppShell, ui: &mut egui::Ui) {
    let idle = app.log_export.chosen.is_none();
    if ui
        .add_enabled(idle, egui::Button::new("Export Logs for Support..."))
        .on_hover_text("Saves the log files as one zip file that you can send for support.")
        .clicked()
    {
        app.log_export.open = true;
        theme::focus_window(ui.ctx(), viewport_id());
    }
}

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("log_export_window")
}

/// Draw the window while it is open, and act on a finished file dialog.
pub(super) fn update(app: &mut AppShell, egui_ctx: &egui::Context, scale_percent: u32) {
    poll(app);
    if !app.log_export.open {
        return;
    }
    let mut save = false;
    let mut cancel = false;
    let include_settings = &mut app.log_export.include_settings;
    let still_open = theme::show_secondary_window(
        egui_ctx,
        viewport_id(),
        "Export Logs for Support",
        [480.0, 250.0],
        [360.0, 200.0],
        scale_percent,
        |_vp_ctx, ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label("Saves appLog.log and the logs folder as a zip file.");
                ui.add_space(8.0);
                ui.checkbox(include_settings, "Include settings");
                // The same weak, muted line the other dialogs' notes are
                // written in, at the theme's body size.
                ui.weak(
                    "Settings hold your Wi-Fi password and account keys, and their \
                     encryption does not protect them from someone who has the file.",
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    save = ui.button("Save...").clicked();
                    cancel = ui.button("Cancel").clicked();
                });
            });
        },
    );
    if save {
        let chosen = open_dialog(egui_ctx, || {
            rfd::FileDialog::new()
                .set_title("Export Logs")
                .add_filter("Zip", &["zip"])
                .set_file_name(export_name(Local::now()))
                .save_file()
        });
        if chosen.is_none() {
            app.ctx.show_snackbar("Could not open a file dialog.", 4);
        }
        app.log_export.chosen = chosen;
    }
    if save || cancel || !still_open {
        app.log_export.open = false;
    }
}

fn poll(app: &mut AppShell) {
    let Some(chosen) = &app.log_export.chosen else {
        return;
    };
    let path = match chosen.try_recv() {
        Err(TryRecvError::Empty) => return,
        Ok(path) => path,
        Err(TryRecvError::Disconnected) => None,
    };
    app.log_export.chosen = None;
    let Some(mut path) = path else {
        return;
    };
    // Not every dialog adds the extension, and then it has not asked about
    // overwriting the file with it.
    if path.extension().is_none() {
        path.set_extension("zip");
        if path.exists() {
            let text = format!("Not exported: {} exists already", path.display());
            app.ctx.show_snackbar(text, 6);
            return;
        }
    }
    match export_logs(&app.ctx.data_dir, &path, app.log_export.include_settings) {
        Ok(_) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            app.ctx
                .show_snackbar(format!("Logs exported to {name}."), 5);
        }
        Err(e) => app.ctx.show_snackbar(format!("Not exported: {e:#}"), 6),
    }
}
