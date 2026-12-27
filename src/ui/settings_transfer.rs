//! Saving all settings to a file of the user's choice, and taking them over
//! from one.

use super::settings::open_dialog;
use super::AppShell;
use crate::settings::{read_exported_settings, save_settings, AppSettings};
use crate::state::SharedContext;
use crate::ui::theme;
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Export,
    Import,
}

pub(super) struct Transfer {
    direction: Direction,
    chosen: Receiver<Option<PathBuf>>,
}

/// The folder the last export or import used, for the next dialog (this run).
static LAST_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Where the file dialog starts: the folder last used, else the user's
/// Documents, else the home folder; never the app's working folder.
fn start_dir(
    last: Option<std::path::PathBuf>,
    documents: Option<std::path::PathBuf>,
    home: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    [last, documents, home]
        .into_iter()
        .flatten()
        .find(|dir| dir.is_dir())
}

fn default_dir() -> Option<std::path::PathBuf> {
    let last = LAST_DIR.lock().ok().and_then(|g| g.clone());
    start_dir(last, dirs::document_dir(), dirs::home_dir())
}

fn export_name(now: DateTime<Local>) -> String {
    format!("MLM2PRO-BT-APP-Settings-{}.json", now.format("%Y-%m-%d"))
}

pub(super) fn buttons(app: &mut AppShell, ui: &mut egui::Ui) {
    let mut start = None;
    ui.add_enabled_ui(app.settings_transfer.is_none(), |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Export Settings...")
                .on_hover_text(
                    "Saves all settings to a file, for a backup or another computer. Keep it \
                     private: it contains your Wi-Fi password and account keys, and their \
                     encryption does not protect them from someone who has the file.",
                )
                .clicked()
            {
                start = Some(Direction::Export);
            }
            if ui
                .button("Import Settings...")
                .on_hover_text(
                    "Replaces all settings with those from an exported file. The current ones \
                     are kept as a backup next to Settings.json.",
                )
                .clicked()
            {
                start = Some(Direction::Import);
            }
        });
    });
    let Some(direction) = start else {
        return;
    };
    let chosen = open_dialog(ui.ctx(), move || {
        let mut dialog = rfd::FileDialog::new().add_filter("Settings", &["json"]);
        if let Some(dir) = default_dir() {
            dialog = dialog.set_directory(dir);
        }
        match direction {
            Direction::Export => dialog
                .set_title("Export Settings")
                .set_file_name(export_name(Local::now()))
                .save_file(),
            Direction::Import => dialog.set_title("Import Settings").pick_file(),
        }
    });
    match chosen {
        Some(chosen) => app.settings_transfer = Some(Transfer { direction, chosen }),
        None => app.ctx.show_snackbar("Could not open a file dialog.", 4),
    }
}

/// Act on the file dialog result, if it has finished.
pub(super) fn poll(app: &mut AppShell, egui_ctx: &egui::Context) {
    let Some(transfer) = &app.settings_transfer else {
        return;
    };
    let direction = transfer.direction;
    let path = match transfer.chosen.try_recv() {
        Err(TryRecvError::Empty) => return,
        Ok(path) => path,
        Err(TryRecvError::Disconnected) => None,
    };
    app.settings_transfer = None;
    let Some(path) = path else {
        return;
    };
    if let (Some(dir), Ok(mut last)) = (path.parent(), LAST_DIR.lock()) {
        *last = Some(dir.to_path_buf());
    }
    match direction {
        Direction::Export => match export(&app.ctx, path) {
            Ok(path) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let unsaved = if app.settings_dirty {
                    " Your unsaved changes are not included."
                } else {
                    ""
                };
                app.ctx
                    .show_snackbar(format!("Settings exported to {name}.{unsaved}"), 5);
            }
            Err(e) => app.ctx.show_snackbar(format!("Not exported: {e:#}"), 6),
        },
        Direction::Import => match import(&app.ctx, &path) {
            Ok((imported, note)) => {
                let scale = imported.application_settings.clamped_ui_scale_percent();
                theme::sync_zoom_factor(egui_ctx, scale);
                app.settings_draft = imported;
                app.settings_dirty = false;
                let note = note.map_or(String::new(), |note| format!(" {note}"));
                app.ctx.show_snackbar(
                    format!("Settings imported. Restart the app to apply all of them.{note}"),
                    8,
                );
            }
            Err(e) => app
                .ctx
                .show_snackbar(format!("Nothing was imported: {e:#}"), 6),
        },
    }
}

/// Returns the path with its extension. Not every dialog adds it.
fn export(ctx: &SharedContext, mut path: PathBuf) -> Result<PathBuf> {
    if path.extension().is_none() {
        path.set_extension("json");
        // The dialog has only asked about the name without it.
        anyhow::ensure!(!path.exists(), "{} exists already", path.display());
    }
    save_settings(&path, &ctx.get_settings())?;
    Ok(path)
}

fn import(ctx: &SharedContext, path: &Path) -> Result<(AppSettings, Option<String>)> {
    let (imported, note) = read_exported_settings(path)?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let backup = ctx
        .settings_path
        .with_file_name(format!("Settings.json.before-import-{stamp}"));
    save_settings(&backup, &ctx.get_settings())
        .context("the current settings were not backed up")?;
    ctx.update_settings(|s| *s = imported.clone());
    Ok((imported, note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::load_settings;
    use chrono::TimeZone;

    #[test]
    fn the_dialog_starts_in_last_used_then_documents_then_home() {
        let guard = crate::testdirs::TempDirGuard::new("transfer-start-dir");
        let base = guard.path().to_path_buf();
        let (last, docs, home) = (base.join("last"), base.join("docs"), base.join("home"));
        for d in [&last, &docs, &home] {
            std::fs::create_dir_all(d).unwrap();
        }
        let some = |p: &std::path::Path| Some(p.to_path_buf());
        assert_eq!(
            start_dir(some(&last), some(&docs), some(&home)),
            some(&last)
        );
        assert_eq!(start_dir(None, some(&docs), some(&home)), some(&docs));
        // A missing folder is skipped.
        assert_eq!(
            start_dir(
                some(&base.join("gone")),
                some(&base.join("none")),
                some(&home)
            ),
            some(&home)
        );
        assert_eq!(start_dir(None, None, None), None);
    }

    #[test]
    fn exports_are_named_and_dated() {
        let day = Local.with_ymd_and_hms(2026, 3, 9, 8, 5, 0).unwrap();
        assert_eq!(export_name(day), "MLM2PRO-BT-APP-Settings-2026-03-09.json");
    }

    #[test]
    fn settings_survive_export_and_import() {
        let guard = crate::testdirs::TempDirGuard::new("settings-transfer");
        let dir = guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        ctx.update_settings(|s| s.open_connect.gs_pro_port = 1111);
        let path = export(&ctx, dir.join("mine")).unwrap();
        assert_eq!(path, dir.join("mine.json"));
        assert!(
            export(&ctx, dir.join("mine")).is_err(),
            "no silent overwrite"
        );

        ctx.update_settings(|s| s.open_connect.gs_pro_port = 2222);
        std::fs::write(dir.join("bad.json"), "{}").unwrap();
        assert!(import(&ctx, &dir.join("bad.json")).is_err());
        assert_eq!(ctx.get_settings().open_connect.gs_pro_port, 2222);

        import(&ctx, &path).unwrap();
        assert_eq!(ctx.get_settings().open_connect.gs_pro_port, 1111);
        let on_disk = load_settings(&ctx.settings_path);
        assert_eq!(on_disk.open_connect.gs_pro_port, 1111);
        let backup = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .find(|p| p.to_string_lossy().contains("before-import"))
            .expect("a backup");
        assert_eq!(load_settings(&backup).open_connect.gs_pro_port, 2222);
        // The guard removes the folder, pass or fail.
    }
}
