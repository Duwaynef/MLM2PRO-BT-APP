//! The simulator chooser window: it opens by itself while the search found
//! several simulators and waits for the user's pick. One click connects;
//! Cancel, Esc and the window's close button all cancel the search.

use crate::open_connect::SimulatorTarget;
use crate::state::{BackendCommand, SharedContext, UiState};
use crate::ui::window_place::WindowGeometry;
use crate::ui::{theme, window_place::WindowMemory};
use eframe::egui;

const TITLE: &str = "Choose a Simulator";
const WIDTH: f32 = 460.0;
const ROW_H: f32 = 36.0;
/// The window's chrome: title margins, the lead-in line, the Cancel button.
const CHROME_H: f32 = 138.0;
const MIN_SIZE: [f32; 2] = [340.0, 200.0];

/// The default height fits two to four rows; above four the rows scroll.
fn default_height(rows: usize) -> f32 {
    CHROME_H + rows.clamp(2, 4) as f32 * ROW_H
}

/// The viewport id of the chooser window (used to focus it when it opens).
pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("simulator_chooser_window")
}

/// One showing of the chooser window.
pub struct ChooserWindow {
    memory: WindowMemory,
    /// The rows in the order they were shown: an update keeps that order and
    /// appends new simulators, so rows never move under the pointer.
    shown: Vec<SimulatorTarget>,
}

impl ChooserWindow {
    pub fn open(egui_ctx: &egui::Context, saved: WindowGeometry, rows: usize) -> Self {
        let memory = WindowMemory::open(
            Some(egui_ctx),
            saved,
            [WIDTH, default_height(rows)],
            MIN_SIZE,
        );
        Self {
            memory,
            shown: Vec::new(),
        }
    }

    /// Draw the window. Returns `false` when the user cancelled it — with the
    /// Cancel button, Esc or the window's close button — and the search is to
    /// be stopped.
    pub fn render(
        &mut self,
        ctx: &SharedContext,
        state: &UiState,
        egui_ctx: &egui::Context,
    ) -> bool {
        self.shown = order_rows(&self.shown, &state.simulator_choices);

        let scale_percent = state
            .settings
            .application_settings
            .clamped_ui_scale_percent();
        let builder = self
            .memory
            .configure(theme::viewport_builder(), egui_ctx.zoom_factor())
            .with_title(TITLE)
            .with_min_inner_size(MIN_SIZE);
        let mut cancelled = false;
        let still_open = theme::show_window(
            egui_ctx,
            viewport_id(),
            builder,
            scale_percent,
            |vp_ctx, ui| {
                if let Some(geometry) = self.memory.track(vp_ctx) {
                    ctx.update_settings(|s| s.open_connect.simulator_window = geometry);
                }
                if vp_ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                    // Esc cancels, like the Cancel button.
                    cancelled = true;
                    return;
                }
                body(ctx, state, &self.shown, ui, &mut cancelled);
            },
        );
        if !still_open {
            // The window's close button cancels the search, too.
            if let Some(geometry) = self.memory.close() {
                ctx.update_settings(|s| s.open_connect.simulator_window = geometry);
            }
            cancelled = true;
        }
        !cancelled
    }
}

fn body(
    ctx: &SharedContext,
    state: &UiState,
    shown: &[SimulatorTarget],
    ui: &mut egui::Ui,
    cancelled: &mut bool,
) {
    ui.label(egui::RichText::new("Choose the simulator to connect to:").strong());
    ui.add_space(8.0);
    egui::ScrollArea::vertical()
        .id_salt("simulator_chooser_rows")
        .show(ui, |ui| {
            for target in shown {
                let width = ui.available_width();
                if ui
                    .add_sized(
                        egui::vec2(width, 36.0),
                        egui::Button::new(row_text(target)).truncate(),
                    )
                    .clicked()
                {
                    ctx.send(BackendCommand::ChooseSimulator(target.clone()));
                }
            }
        });
    ui.add_space(8.0);
    // The Search Network scan, when the user starts it here: its rows pick
    // a simulator off the computer's own networks like the rows above do.
    crate::ui::network_search::panel(ctx, state, ui);
    // While a scan or its results are on screen the panel brings its own
    // Cancel; a second identical button right below it would just confuse.
    if !state.network_search.active {
        ui.add_space(8.0);
        if ui
            .button("Cancel")
            .on_hover_text("Stop looking for a simulator")
            .clicked()
        {
            *cancelled = true;
        }
    }
}

/// The rows for the next draw: the order they were shown in, new simulators
/// appended, gone ones dropped. Rows never move under the pointer when the
/// list updates.
fn order_rows(shown: &[SimulatorTarget], choices: &[SimulatorTarget]) -> Vec<SimulatorTarget> {
    let mut ordered = Vec::with_capacity(choices.len());
    for target in shown {
        if choices.contains(target) {
            ordered.push(target.clone());
        }
    }
    for target in choices {
        if !ordered.contains(target) {
            ordered.push(target.clone());
        }
    }
    ordered
}

/// One row's text: the label and the port; the address only when it is not
/// loopback, because loopback is this computer. A listener we could not name
/// carries its port in the label already, so the row does not say it twice.
fn row_text(target: &SimulatorTarget) -> String {
    let addr = target.addr.trim();
    let loopback = addr.eq_ignore_ascii_case("localhost") || addr == "127.0.0.1" || addr == "::1";
    let port_in_label = target.label.ends_with(&format!(" (port {})", target.port));
    if loopback {
        if port_in_label {
            target.label.clone()
        } else {
            format!("{} (port {})", target.label, target.port)
        }
    } else if port_in_label {
        format!("{} ({addr})", target.label)
    } else {
        format!("{} ({addr}:{})", target.label, target.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_connect::FoundSimulator;

    fn target(addr: &str, port: u16, label: &str) -> SimulatorTarget {
        SimulatorTarget {
            simulator: FoundSimulator::GsPro,
            label: label.to_string(),
            addr: addr.to_string(),
            port,
            owner_pid: 0,
        }
    }

    #[test]
    fn rows_show_the_port_and_the_address_only_off_loopback() {
        assert_eq!(
            row_text(&target("127.0.0.1", 921, "GSPro")),
            "GSPro (port 921)"
        );
        assert_eq!(row_text(&target("::1", 921, "GSPro")), "GSPro (port 921)");
        assert_eq!(
            row_text(&target("localhost", 999, "Infinite Tees")),
            "Infinite Tees (port 999)"
        );
        assert_eq!(
            row_text(&target("192.168.1.50", 921, "GSPro")),
            "GSPro (192.168.1.50:921)"
        );
        // A listener we could not name carries its port in the label already;
        // the row must not say it twice.
        assert_eq!(
            row_text(&target("127.0.0.1", 9210, "Muni Golf (port 9210)")),
            "Muni Golf (port 9210)"
        );
        assert_eq!(
            row_text(&target("192.168.1.50", 9760, "Pureplay (port 9760)")),
            "Pureplay (port 9760) (192.168.1.50)"
        );
    }

    /// The default height fits two to four rows; above four it stays and the
    /// rows scroll.
    #[test]
    fn the_default_height_fits_two_to_four_rows() {
        // One row or none still gets the two-row height: nothing collapses.
        assert_eq!(default_height(0), default_height(2));
        assert_eq!(default_height(1), default_height(2));
        assert!(default_height(2) < default_height(3));
        assert!(default_height(3) < default_height(4));
        assert_eq!(default_height(4), default_height(6));
        assert!(default_height(0) >= 200.0);
        // Two rows leave no dead space and four rows still scroll when more
        // arrive: the window never grows past four rows' worth.
        assert!(default_height(4) - default_height(2) <= 2.0 * ROW_H + 0.5);
    }

    /// The rows keep their order when the list updates: new simulators are
    /// appended, gone ones are dropped, nothing moves under the pointer.
    #[test]
    fn rows_keep_their_order_and_append_new_ones() {
        let a = target("127.0.0.1", 1500, "A");
        let b = target("127.0.0.1", 1501, "B");
        let c = target("127.0.0.1", 1502, "C");
        // The first draw shows the list as it comes.
        assert_eq!(
            order_rows(&[], &[b.clone(), a.clone()]),
            vec![b.clone(), a.clone()]
        );
        // An update keeps the relative order and appends the new one; a row
        // whose simulator is gone is dropped.
        assert_eq!(
            order_rows(&[b.clone(), a.clone()], &[a.clone(), c.clone()]),
            vec![a.clone(), c.clone()]
        );
        // A gone row is dropped; the rest stay.
        assert_eq!(
            order_rows(&[b.clone(), a.clone(), c.clone()], &[c.clone(), b.clone()]),
            vec![b.clone(), c.clone()]
        );
    }
}
