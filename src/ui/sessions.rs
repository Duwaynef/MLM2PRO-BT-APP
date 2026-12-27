//! Stored sessions: the picker above the shot table and the window that lists
//! them with their size and longest shots.

use crate::shot_store::{LongHit, SessionSummary};
use crate::state::{BackendCommand, SharedContext, UiState};
use crate::ui::theme;
use eframe::egui;
use egui_extras::{Column, TableBuilder};

/// Picker that loads an earlier session into the shot table.
pub fn picker(ui: &mut egui::Ui, ctx: &SharedContext, state: &UiState) {
    let shown = state.shown_session.as_deref();
    let label = |id: &str| {
        let session = state.sessions.iter().find(|s| s.id == id);
        session.map_or(id, |s| s.label.as_str()).to_string()
    };
    let mut pick = None;
    let combo = egui::ComboBox::from_id_salt("session_picker")
        .width(210.0)
        .selected_text(shown.map_or("Load session...".to_string(), label))
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(shown.is_none(), "Current shots")
                .clicked()
            {
                pick = Some(None);
            }
            for session in state.sessions.iter() {
                let text = format!("{}  -  {}", session.label, count(session.shots, "shot"));
                let selected = shown == Some(session.id.as_str());
                if ui.selectable_label(selected, text).clicked() {
                    pick = Some(Some(session.id.clone()));
                }
            }
        });
    if combo.response.clicked() {
        ctx.send(BackendCommand::RefreshSessions);
    }
    combo
        .response
        .on_hover_text("Show the shots of an earlier session");
    if let Some(id) = pick {
        ctx.send(BackendCommand::ShowSession(id));
    }
}

pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("sessions_window")
}

/// Remembers how much room the sessions table last had, so it can drop its
/// stored column widths when the window changes size.
fn room_id() -> egui::Id {
    egui::Id::new("sessions_table_room")
}

/// What the window knows about the last list it asked for.
#[derive(Default)]
pub struct SessionsWindow {
    /// Shots recorded by then. More of them means the list is out of date.
    listed_at: Option<i32>,
    /// "Delete" was pressed for this session and waits for a confirmation. If it
    /// changes meanwhile, the question is withdrawn.
    deleting: Option<SessionSummary>,
}

impl SessionsWindow {
    /// Returns `false` when the user closed it.
    pub fn render(
        &mut self,
        ctx: &SharedContext,
        state: &UiState,
        scale_percent: u32,
        egui_ctx: &egui::Context,
    ) -> bool {
        let newest = state.shots.first().map(|s| s.shot_number);
        if self.listed_at.is_none() || newest.is_some_and(|n| self.listed_at != Some(n)) {
            self.listed_at = Some(newest.unwrap_or(0));
            ctx.send(BackendCommand::RefreshSessions);
        }
        theme::show_secondary_window(
            egui_ctx,
            viewport_id(),
            "Sessions",
            [980.0, 520.0],
            [800.0, 300.0],
            scale_percent,
            |_, ui| {
                body(ctx, state, &mut self.deleting, ui);
                confirm_delete(ctx, state, &mut self.deleting, ui.ctx());
            },
        )
    }
}

fn body(
    ctx: &SharedContext,
    state: &UiState,
    deleting: &mut Option<SessionSummary>,
    ui: &mut egui::Ui,
) {
    let shots: usize = state.sessions.iter().map(|s| s.shots).sum();
    let bytes = state.sessions.iter().map(|s| s.bytes).sum();
    ui.horizontal(|ui| {
        theme::section_title(ui, "Sessions");
        ui.weak(format!(
            "{}, {}, {}",
            count(state.sessions.len(), "session"),
            count(shots, "shot"),
            format_bytes(bytes)
        ));
    });
    ui.weak("Distances are estimated from ball speed, launch angle and spin.");
    ui.add_space(6.0);
    if state.sessions.is_empty() {
        ui.label("No saved sessions yet.");
        return;
    }
    ui.visuals_mut().faint_bg_color = theme::stripe(ui.ctx());
    // A resizable table keeps its column widths in UI state. When the window
    // gives it new room, clear the old widths (the same the Home shot table
    // does), or they linger and push the action buttons past the window edge.
    let room = ui.available_width();
    let refit = ui
        .data(|d| d.get_temp::<f32>(room_id()))
        .is_none_or(|last| (last - room).abs() > 0.5);
    ui.data_mut(|d| d.insert_temp(room_id(), room));
    let table = TableBuilder::new(ui)
        .id_salt("sessions_table")
        .striped(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
    if refit {
        table.reset();
    }
    table
        .column(Column::initial(170.0).at_least(120.0))
        .column(Column::initial(60.0))
        .column(Column::initial(60.0))
        .column(Column::initial(80.0))
        .column(Column::remainder().at_least(120.0).clip(true))
        .column(Column::exact(280.0))
        .header(28.0, |mut header| {
            for title in ["Session", "Shots", "Videos", "Size", "Longest Hits", ""] {
                header.col(|ui| {
                    ui.strong(title);
                });
            }
        })
        .body(|body| {
            body.rows(34.0, state.sessions.len(), |mut row| {
                let session = &state.sessions[row.index()];
                let shown = state.shown_session.as_ref() == Some(&session.id);
                row.set_selected(shown);
                for text in [
                    session.label.clone(),
                    session.shots.to_string(),
                    session.videos.to_string(),
                    format_bytes(session.bytes),
                    longest_text(&session.longest),
                ] {
                    row.col(|ui| {
                        ui.label(text);
                    });
                }
                row.col(|ui| actions(ctx, session, shown, deleting, ui));
            });
        });
}

fn actions(
    ctx: &SharedContext,
    session: &SessionSummary,
    shown: bool,
    deleting: &mut Option<SessionSummary>,
    ui: &mut egui::Ui,
) {
    ui.spacing_mut().button_padding.y = 3.0;
    let (label, target) = if shown {
        ("Close", None)
    } else {
        ("Load", Some(session.id.clone()))
    };
    if ui
        .button(label)
        .on_hover_text("Show its shots and replays in the shot table")
        .clicked()
    {
        ctx.send(BackendCommand::ShowSession(target));
    }
    if ui
        .button("Open Folder")
        .on_hover_text(session.folder.display().to_string())
        .clicked()
    {
        if let Err(e) = crate::external::open_path(Some(&ctx.logger), &session.folder) {
            ctx.show_snackbar(format!("Cannot open the folder: {e}"), 3);
        }
    }
    if ui
        .button("Delete...")
        .on_hover_text("Delete this session from disk")
        .clicked()
    {
        *deleting = Some(session.clone());
    }
}

/// Ask before a session is deleted. Blocks the rest of the window.
fn confirm_delete(
    ctx: &SharedContext,
    state: &UiState,
    deleting: &mut Option<SessionSummary>,
    egui_ctx: &egui::Context,
) {
    if deleting
        .as_ref()
        .is_some_and(|session| !state.sessions.contains(session))
    {
        *deleting = None;
    }
    let Some(session) = deleting.clone() else {
        return;
    };
    let mut done = false;
    let modal = egui::Modal::new(egui::Id::new("delete_session")).show(egui_ctx, |ui| {
        ui.set_width(400.0);
        theme::section_title(ui, "Delete Session?");
        ui.add_space(6.0);
        ui.strong(&session.label);
        ui.label(format!(
            "{} and {} ({}) will be deleted from disk for good.",
            count(session.shots, "shot"),
            count(session.videos, "video"),
            format_bytes(session.bytes)
        ));
        if ctx.is_current_session(&session.id) {
            let palette = theme::Palette::of(ui.ctx());
            let color = palette.readable(palette.warning);
            ui.colored_label(color, "This is the session you are playing now.");
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui
                .add(theme::danger_button(ui.ctx(), "Delete Session"))
                .clicked()
            {
                ctx.send(BackendCommand::DeleteSession {
                    id: session.id.clone(),
                    shots: session.shots,
                });
                done = true;
            }
            done |= ui.button("Cancel").clicked();
        });
    });
    if done || modal.should_close() {
        *deleting = None;
    }
}

fn longest_text(longest: &[LongHit]) -> String {
    if longest.is_empty() {
        return "-".to_string();
    }
    let hits = longest.iter().map(|hit| {
        let club = if hit.club.is_empty() { "?" } else { &hit.club };
        format!("{club} {:.0} yd", hit.carry_yards)
    });
    hits.collect::<Vec<_>>().join(", ")
}

pub fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let kb = bytes as f64 / KB;
    if kb < KB {
        format!("{kb:.0} KB")
    } else if kb < KB * KB {
        format!("{:.1} MB", kb / KB)
    } else {
        format!("{:.2} GB", kb / KB / KB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clicks through the window like a user would.
    #[test]
    fn deleting_takes_a_confirmation() {
        let temp_guard = crate::testdirs::TempDirGuard::new("sessions");
        let dir = temp_guard.path().to_path_buf();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let session = |id: &str, shots| SessionSummary {
            id: id.into(),
            label: format!("label {id}"),
            shots,
            videos: 1,
            bytes: 5000,
            longest: Vec::new(),
            folder: dir.clone(),
        };
        let mut state = app_ctx.snapshot();
        state.sessions = vec![session("a", 3), session("b", 7)].into();
        let ctx = egui::Context::default();
        // The real text sizes, to notice buttons that are cut off.
        theme::apply(&ctx, theme::theme_key(&state.settings.application_settings));
        let mut deleting = None;
        // Draws until everything is in place, then finds the texts.
        let mut draw = |state: &UiState, events: Vec<egui::Event>| {
            let mut texts = Vec::new();
            for events in [events, Vec::new(), Vec::new()] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 500.0),
                    )),
                    events,
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        body(&app_ctx, state, &mut deleting, ui);
                        confirm_delete(&app_ctx, state, &mut deleting, ui.ctx());
                    });
                });
                texts = output
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) if !t.galley.elided => Some((
                            t.galley.text().to_string(),
                            t.visual_bounding_rect().center(),
                        )),
                        _ => None,
                    })
                    .collect();
            }
            texts
        };
        let find = |texts: &[(String, egui::Pos2)], what: &str, nth: usize| {
            let mut found = texts.iter().filter(|(t, _)| t == what);
            found.nth(nth).map(|(_, at)| *at)
        };
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };

        let texts = draw(&state, Vec::new());
        let second = find(&texts, "Delete...", 1).expect("a button per session");
        assert!(second.x < 790.0, "inside the smallest window");

        // Cancel, Escape, and a change of the session: nothing is deleted.
        let texts = draw(&state, click(second));
        assert!(texts
            .iter()
            .any(|(t, _)| t.starts_with("7 shots and 1 video")));
        let cancel = find(&texts, "Cancel", 0).unwrap();
        assert!(find(&draw(&state, click(cancel)), "Cancel", 0).is_none());
        assert!(find(&draw(&state, click(second)), "Cancel", 0).is_some());
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        assert!(find(&draw(&state, vec![escape]), "Cancel", 0).is_none());
        draw(&state, click(second));
        let mut changed = state.clone();
        changed.sessions = vec![session("a", 3), session("b", 8)].into();
        assert!(find(&draw(&changed, Vec::new()), "Cancel", 0).is_none());
        assert!(rx.try_recv().is_err());

        let texts = draw(&state, click(second));
        let delete = find(&texts, "Delete Session", 0).unwrap();
        assert!(find(&draw(&state, click(delete)), "Cancel", 0).is_none());
        match rx.try_recv() {
            Ok(BackendCommand::DeleteSession { id, shots }) => {
                assert_eq!((id.as_str(), shots), ("b", 7));
            }
            _ => panic!("the confirmed session is deleted"),
        }
        assert!(rx.try_recv().is_err(), "only once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numbers_are_readable() {
        assert_eq!(format_bytes(900), "1 KB");
        assert_eq!(format_bytes(2_500_000), "2.4 MB");
        assert_eq!(format_bytes(3 << 30), "3.00 GB");
        assert_eq!(count(1, "shot"), "1 shot");
        assert_eq!(count(0, "shot"), "0 shots");
        let hit = |club: &str, carry_yards| LongHit {
            club: club.into(),
            carry_yards,
        };
        assert_eq!(longest_text(&[]), "-");
        assert_eq!(
            longest_text(&[hit("DR", 251.4), hit("", 180.0)]),
            "DR 251 yd, ? 180 yd"
        );
    }
}
