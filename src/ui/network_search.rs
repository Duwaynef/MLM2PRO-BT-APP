//! Search Network: the button and the results panel, shared by the
//! Simulator settings section and the chooser window. The scan itself
//! lives in [`crate::open_connect::network_search`] and the backend owns
//! it: only a click starts it, only a click on a row connects, and a
//! chosen row's address becomes the fixed address.

use crate::state::{BackendCommand, SharedContext, UiState};
use eframe::egui;

/// The "Search Network" button, and the panel while a scan runs or its
/// rows wait for a pick.
pub fn panel(ctx: &SharedContext, state: &UiState, ui: &mut egui::Ui) {
    let search = &state.network_search;
    if ui
        .button("Search Network")
        .on_hover_text("Look for simulators on the computer's own networks")
        .clicked()
    {
        ctx.send(BackendCommand::SearchNetworkStart);
    }
    if !search.active {
        return;
    }
    ui.add_space(6.0);
    if !search.finished {
        match search.progress {
            Some((done, total)) if total > 0 => {
                ui.label(
                    egui::RichText::new(format!("Scanning the network: {done}/{total}")).weak(),
                );
                ui.add(
                    egui::ProgressBar::new(done as f32 / total as f32)
                        .desired_width(ui.available_width().min(240.0)),
                );
            }
            _ => {
                ui.label(egui::RichText::new("Scanning the network…").weak());
            }
        }
    } else if search.results.is_empty() {
        ui.label(egui::RichText::new("No simulators answered.").weak());
    }
    for row in &search.results {
        // "DeviceName (192.168.x.x) — Simulator on port 921", or the
        // address alone when no name came back.
        let text = format!("{} — {}", row.display, row.label);
        if ui
            .add(egui::Button::new(egui::RichText::new(text.clone())).truncate())
            .on_hover_text(
                "Connect on the connection the search kept and store it as the fixed address",
            )
            .clicked()
        {
            ctx.send(BackendCommand::SearchNetworkChoose {
                addr: row.addr.clone(),
                port: row.port,
                label: text,
            });
        }
    }
    if ui
        .button("Cancel")
        .on_hover_text("Stop the search and close the results")
        .clicked()
    {
        ctx.send(BackendCommand::SearchNetworkCancel);
    }
}
