//! Choice of the ball color, and the user's own ones.

use crate::putting_tracker::{preset_names, NativePuttingConfig};
use crate::state::SharedContext;
use crate::ui::panel::{self, Row};
use crate::ui::theme;
use eframe::egui;

/// What is being asked below the choice.
#[derive(Default, Debug, Clone, PartialEq)]
pub enum BallPicker {
    #[default]
    Idle,
    /// Name of a new ball, and what is wrong with it.
    Naming { name: String, problem: String },
    /// Whether to delete the ball with this name.
    Deleting(String),
}

/// What is chosen, as shown to the user.
pub fn ball_label(cfg: &NativePuttingConfig) -> String {
    if cfg.is_custom_ball() {
        return "Custom".to_string();
    }
    name_label(&cfg.color_preset)
}

/// `orange2` as `Orange 2`. The user's names stay as they are.
fn name_label(name: &str) -> String {
    if !preset_names().contains(&name) {
        return name.to_string();
    }
    let digits = name.trim_start_matches(|c: char| !c.is_ascii_digit());
    let word = &name[..name.len() - digits.len()];
    let mut letters = word.chars();
    let first = letters.next().map(|c| c.to_ascii_uppercase());
    let word: String = first.into_iter().chain(letters).collect();
    format!("{word} {digits}").trim().to_string()
}

/// Own balls are kept at once, unlike the rest of the panel: "Save" was clicked.
fn keep(ctx: &SharedContext, cfg: &NativePuttingConfig, message: String) {
    ctx.update_settings(|s| s.putting.native_putting.copy_balls_from(cfg));
    ctx.show_snackbar(message, 3);
}

impl BallPicker {
    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &SharedContext, cfg: &mut NativePuttingConfig) {
        self.choice(ui, cfg);
        self.buttons(ui, ctx, cfg);
        match std::mem::take(self) {
            Self::Idle => {}
            Self::Naming { name, problem } => self.naming(ui, ctx, cfg, name, problem),
            Self::Deleting(name) => self.deleting(ui, ctx, cfg, name),
        }
    }

    fn choice(&mut self, ui: &mut egui::Ui, cfg: &mut NativePuttingConfig) {
        let custom = cfg.is_custom_ball();
        let mut chosen = None;
        Row::new("Ball Color")
            .hover("Sets the color below, and the radius as well for your own balls. Changing those makes it Custom.")
            .combo(ui, "putting_preset_combo", &ball_label(cfg), |ui| {
                let mut option = |ui: &mut egui::Ui, name: &str| {
                    let selected = !custom && cfg.color_preset == name;
                    if ui.selectable_label(selected, name_label(name)).clicked() {
                        chosen = Some(name.to_string());
                    }
                };
                if !cfg.my_balls.is_empty() {
                    ui.weak("My Balls");
                    for ball in &cfg.my_balls {
                        option(ui, &ball.name);
                    }
                    ui.separator();
                    ui.weak("Built-in");
                }
                for name in preset_names() {
                    option(ui, name);
                }
            });
        if let Some(name) = chosen {
            cfg.choose_ball(&name);
            *self = Self::Idle;
        }
    }

    fn buttons(&mut self, ui: &mut egui::Ui, ctx: &SharedContext, cfg: &mut NativePuttingConfig) {
        let custom = cfg.is_custom_ball();
        let saved = cfg.saved_ball().map(|b| b.name.clone());
        // All of the same width, across the whole card.
        ui.horizontal(|ui| {
            let gaps = 2.0 * ui.spacing().item_spacing.x;
            let size = egui::vec2((ui.available_width() - gaps) / 3.0, 28.0);
            let add = |ui: &mut egui::Ui, enabled: bool, text: &str| {
                ui.add_enabled(enabled, egui::Button::new(text).min_size(size))
            };
            if add(ui, true, "New...")
                .on_hover_text("Keep the values below as a ball of your own")
                .clicked()
            {
                *self = Self::Naming {
                    name: String::new(),
                    problem: String::new(),
                };
            }
            let update = add(ui, custom && saved.is_some(), "Update");
            let update = match &saved {
                Some(name) => update
                    .on_hover_text(format!("Save the changed values in \"{name}\""))
                    .on_disabled_hover_text(format!("\"{name}\" has no changes")),
                None => update.on_disabled_hover_text("Choose one of your own balls first"),
            };
            if update.clicked() {
                cfg.update_ball();
                keep(ctx, cfg, format!("\"{}\" updated.", cfg.color_preset));
                *self = Self::Idle;
            }
            let delete = add(ui, saved.is_some(), "Delete")
                .on_disabled_hover_text("Choose one of your own balls first");
            if let (true, Some(name)) = (delete.clicked(), &saved) {
                *self = Self::Deleting(name.clone());
            }
        });
        if let Some(ball) = cfg.chosen_ball().filter(|_| custom) {
            Row::new("").show(ui, |ui| {
                let label = format!("Back to {}", name_label(&ball.name));
                let size = egui::vec2(ui.available_width(), 28.0);
                if ui
                    .add_sized(size, egui::Button::new(label).truncate())
                    .on_hover_text("Undo the changes")
                    .clicked()
                {
                    cfg.choose_ball(&ball.name);
                }
            });
        }
    }

    fn naming(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &SharedContext,
        cfg: &mut NativePuttingConfig,
        mut name: String,
        mut problem: String,
    ) {
        let mut save = false;
        Row::new("Name").show(ui, |ui| {
            let edit = egui::TextEdit::singleline(&mut name)
                .id_salt("new_ball_name")
                .hint_text("For example Range Ball")
                .desired_width(ui.available_width() - 10.0);
            let edit = ui.add(edit);
            if edit.changed() {
                problem.clear();
            }
            save = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        let mut cancel = false;
        Row::new("").show(ui, |ui| {
            save |= ui.add(theme::accent_button(ui.ctx(), "Save")).clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if save {
            match cfg.add_ball(&name) {
                Ok(()) => {
                    keep(ctx, cfg, format!("\"{}\" saved.", cfg.color_preset));
                    return;
                }
                Err(e) => problem = e,
            }
        }
        if !problem.is_empty() {
            panel::warning(ui, problem.as_str());
        }
        if !cancel {
            *self = Self::Naming { name, problem };
        }
    }

    fn deleting(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &SharedContext,
        cfg: &mut NativePuttingConfig,
        name: String,
    ) {
        panel::warning(ui, format!("Delete \"{name}\"? This cannot be undone."));
        let (mut delete, mut cancel) = (false, false);
        Row::new("").show(ui, |ui| {
            delete = ui.button("Delete Ball").clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if delete {
            cfg.delete_ball(&name);
            // Only the ball goes: what else is in use may not be saved yet.
            ctx.update_settings(|s| s.putting.native_putting.delete_ball(&name));
            ctx.show_snackbar(format!("\"{name}\" deleted."), 3);
        } else if !cancel {
            *self = Self::Deleting(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balls_have_readable_names() {
        assert_eq!(name_label("yellow"), "Yellow");
        assert_eq!(name_label("orange3"), "Orange 3");
        assert_eq!(name_label("my ball 2"), "my ball 2");
        let mut cfg = NativePuttingConfig::default();
        assert_eq!(ball_label(&cfg), "Yellow");
        cfg.max_radius_px = 119.0;
        assert_eq!(ball_label(&cfg), "Yellow");
        cfg.hsv_max[0] = 40;
        assert_eq!(ball_label(&cfg), "Custom");
    }

    #[test]
    fn own_balls_are_kept_without_the_other_changes() {
        let temp_guard = crate::testdirs::TempDirGuard::new("balls");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let mut cfg = ctx.get_settings().putting.native_putting;
        cfg.speed_multiplier = 1.5;
        cfg.choose_ball("red");
        cfg.add_ball("Mine").unwrap();
        keep(&ctx, &cfg, String::new());
        let saved = ctx.get_settings().putting.native_putting;
        assert_eq!(
            (saved.color_preset.as_str(), saved.hsv_min[0]),
            ("Mine", 170)
        );
        assert_eq!(saved.my_balls, cfg.my_balls);
        assert_eq!(saved.speed_multiplier, 1.0, "that was not saved yet");

        // After a restart.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let restarted = SharedContext::new_in_dir(dir.clone(), tx);
        let loaded = restarted.get_settings().putting.native_putting;
        assert_eq!(loaded, saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
