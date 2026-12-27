//! Screen, position and size controls for a window on the Settings page,
//! applied at once: the setting is saved as soon as it changes.

use crate::settings::AppSettings;
use crate::state::{SharedContext, UiState};
use crate::ui::form::{combo, setting_row};
use crate::ui::window_place::{can_place_windows, parse_scale, Corner, SavedPlace, ScreenList};
use crate::ui::{form, theme};
use eframe::egui;

/// A window whose place and size are on the Settings page.
pub struct WindowOptions {
    /// As in its title.
    pub name: &'static str,
    /// The place the window has now.
    pub get: fn(&AppSettings) -> &SavedPlace,
    /// The place the controls change.
    pub get_mut: fn(&mut AppSettings) -> &mut SavedPlace,
}

impl WindowOptions {
    fn saved(&self, state: &UiState) -> SavedPlace {
        (self.get)(&state.settings).clone()
    }

    fn update(&self, ctx: &SharedContext, change: impl FnOnce(&mut SavedPlace)) {
        ctx.update_settings(|s| change((self.get_mut)(s)));
    }
}

/// The screen, position and size controls of one window.
#[derive(Default)]
pub struct PlaceControls {
    screens: ScreenList,
    /// Window scales being entered; not applied yet.
    entering: Option<String>,
}

/// How the three rows are drawn: the Settings page's labelled rows, or a
/// side panel's plain rows — the label left without a colon and the combo
/// at the page's width — so a panel can carry them inside its own scroll
/// flow, in the same style as its other rows.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum RowStyle {
    /// The Settings page: "Screen:" and friends, as its own rows are.
    #[default]
    Settings,
    /// A side panel's rows: the label without a colon.
    Panel,
}

impl PlaceControls {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &SharedContext,
        state: &UiState,
        window: &WindowOptions,
    ) {
        self.show_with(ui, ctx, state, window, RowStyle::Settings);
    }

    /// The same controls in a side panel's own row style.
    pub fn show_in_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &SharedContext,
        state: &UiState,
        window: &WindowOptions,
    ) {
        self.show_with(ui, ctx, state, window, RowStyle::Panel);
    }

    fn show_with(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &SharedContext,
        state: &UiState,
        window: &WindowOptions,
        style: RowStyle,
    ) {
        let Self { screens, entering } = self;
        window_place(ui, ctx, state, window, screens, style);
        window_size(ui, ctx, state, window, entering, style);
    }
}

/// One row in the given style: the label carries no colon in a panel.
fn row(
    ui: &mut egui::Ui,
    label: &str,
    style: RowStyle,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Rect {
    let label = match style {
        RowStyle::Settings => label.to_string(),
        RowStyle::Panel => label.trim_end_matches(':').to_string(),
    };
    setting_row(ui, &label, add).1
}

/// Applied at once: the window moves there, and it changes the same setting
/// when the user moves it.
fn window_place(
    ui: &mut egui::Ui,
    ctx: &SharedContext,
    state: &UiState,
    window: &WindowOptions,
    screens: &mut ScreenList,
    style: RowStyle,
) {
    const AUTOMATIC: &str = "Automatic (main screen)";
    let place = window.saved(state);
    let custom = place.position.is_some();
    let mut picked_screen = None;
    let mut picked_corner = None;
    let can_place = can_place_windows();
    if can_place {
        screens.refresh(ui.input(|i| i.time));
    }
    let screen_id = format!("{}_screen", window.name);
    let screen_hover = format!(
        "The screen on which the {} window opens. While it is not connected, \
         the window opens on the main screen.",
        window.name
    );
    let current = match &place.screen {
        None => AUTOMATIC.to_string(),
        Some(id) if screens.is_connected(id) => id.label().to_string(),
        Some(id) => format!("{} (not connected)", id.label()),
    };
    let place_screen = &place;
    let screens_ref = screens;
    row(ui, "Screen:", style, |ui| {
        ui.add_enabled_ui(can_place, |ui| {
            combo(ui, &screen_id, &current, form::MENU_WIDTH, |ui| {
                let automatic = place_screen.screen.is_none();
                if ui.selectable_label(automatic, AUTOMATIC).clicked() {
                    picked_screen = Some(None);
                }
                for (id, text) in screens_ref.entries() {
                    let selected = place_screen.screen.as_ref() == Some(id);
                    if ui.selectable_label(selected, text).clicked() {
                        picked_screen = Some(Some(id.clone()));
                    }
                }
            })
            .on_hover_text(screen_hover)
            .on_disabled_hover_text("Your desktop decides where windows open.");
        });
    });
    let corner_id = format!("{}_corner", window.name);
    let corner_label = if custom {
        "Custom".to_string()
    } else {
        place.corner.label().to_string()
    };
    row(ui, "Position:", style, |ui| {
        ui.add_enabled_ui(can_place, |ui| {
            combo(ui, &corner_id, &corner_label, form::MENU_WIDTH, |ui| {
                for corner in Corner::ALL {
                    let selected = !custom && corner == place.corner;
                    if ui.selectable_label(selected, corner.label()).clicked() {
                        picked_corner = Some(corner);
                    }
                }
            })
            .on_hover_text(
                "The place on that screen. Move the window to keep it anywhere else; \
                 this then shows Custom, until you pick a screen or place again.",
            )
            .on_disabled_hover_text("Your desktop decides where windows open.");
        });
    });
    if picked_screen.is_some() || picked_corner.is_some() {
        window.update(ctx, |place| {
            if let Some(screen) = picked_screen {
                place.screen = screen;
            }
            if let Some(corner) = picked_corner {
                place.corner = corner;
            }
            place.position = None;
        });
    }
}

const SLIDER_SCALES: std::ops::RangeInclusive<f32> = 0.5..=4.0;
const WINDOW_SCALES: [(f32, &str); 5] = [
    (0.5, "Extra Small (0.5x)"),
    (0.75, "Small (0.75x)"),
    (1.0, "Default (1x)"),
    (1.5, "Large (1.5x)"),
    (2.0, "Extra Large (2x)"),
];

/// Applied at once, like [`window_place`]. `entering` is the custom scale
/// while the user edits it.
fn window_size(
    ui: &mut egui::Ui,
    ctx: &SharedContext,
    state: &UiState,
    window: &WindowOptions,
    entering: &mut Option<String>,
    style: RowStyle,
) {
    let place = window.saved(state);
    let by_hand = place.size.is_some();
    let scale = place.scale();
    let preset = WINDOW_SCALES.iter().find(|(value, _)| *value == scale);
    let preset = preset.filter(|_| !by_hand && entering.is_none());
    let mut picked = None;
    let current = match preset {
        Some((_, label)) => *label,
        None if by_hand && entering.is_none() => "Resized by Hand",
        None => "Custom",
    };
    let size_id = format!("{}_size", window.name);
    let size_hover = format!(
        "Size of the {} window. You can also resize the window itself; \
         pick a size here to undo that.",
        window.name
    );
    row(ui, "Size:", style, |ui| {
        combo(ui, &size_id, current, form::MENU_WIDTH, |ui| {
            for (value, label) in WINDOW_SCALES {
                let selected = preset.is_some_and(|(current, _)| *current == value);
                if ui.selectable_label(selected, label).clicked() {
                    picked = Some(value);
                    *entering = None;
                }
            }
            if ui.selectable_label(current == "Custom", "Custom").clicked() {
                *entering = Some(scale.to_string());
            }
        })
        .on_hover_text(size_hover);
    });
    if current == "Custom" && picked.is_none() {
        row(ui, "", style, |ui| {
            ui.horizontal(|ui| {
                let text = entering.get_or_insert_with(|| scale.to_string());
                let mut value = parse_scale(text).unwrap_or(scale);
                let slider = ui.add(
                    egui::Slider::new(&mut value, SLIDER_SCALES)
                        .step_by(0.05)
                        // A typed value may be outside.
                        .clamping(egui::SliderClamping::Edits)
                        .show_value(false),
                );
                if slider.changed() {
                    *text = ((value * 100.0).round() / 100.0).to_string();
                }
                let field = ui
                    .add(theme::text_input(text).desired_width(50.0))
                    .on_hover_text(
                        "Type any scale and press Enter, such as 1.35. It can be smaller or larger \
                         than what the slider offers; the window never gets larger than the screen.",
                    );
                ui.label("x");
                // Not with every step, as each one moves the window.
                let slid = slider.drag_stopped() || (slider.changed() && !slider.dragged());
                if slid || field.lost_focus() {
                    let value = parse_scale(text).unwrap_or(scale);
                    // Keeps the field although the value may equal a preset, and
                    // shows what was made of the input.
                    *text = value.to_string();
                    picked = (value != scale || by_hand).then_some(value);
                }
            });
        });
    }
    if let Some(scale) = picked {
        window.update(ctx, |place| {
            place.scale = scale;
            place.size = None;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Alignment window, as the driver's settings page shows it.
    const ALIGNMENT_WINDOW: WindowOptions = WindowOptions {
        name: "Alignment",
        get: |settings| &settings.monitors.sgo.alignment_window,
        get_mut: |settings| &mut settings.monitors.sgo.alignment_window,
    };

    /// Runs the size controls with real keyboard input.
    struct Page {
        dir: std::path::PathBuf,
        ctx: SharedContext,
        egui: egui::Context,
        entering: Option<String>,
    }

    impl Page {
        fn new() -> Self {
            let temp_guard = crate::testdirs::TempDirGuard::new("ball-window-ui");
            let dir = temp_guard.path().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let (tx, _) = tokio::sync::mpsc::unbounded_channel();
            Self {
                ctx: SharedContext::new_in_dir(dir.clone(), tx),
                dir,
                egui: egui::Context::default(),
                entering: None,
            }
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let state = self.ctx.snapshot();
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = self.egui.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    window_size(
                        ui,
                        &self.ctx,
                        &state,
                        &ALIGNMENT_WINDOW,
                        &mut self.entering,
                        RowStyle::Settings,
                    )
                });
            });
        }

        fn press(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
            self.frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }]);
        }

        fn enter(&mut self, text: &str) {
            self.press(egui::Key::A, egui::Modifiers::COMMAND);
            self.frame(vec![egui::Event::Text(text.into())]);
            self.press(egui::Key::Enter, egui::Modifiers::NONE);
            self.frame(Vec::new());
        }

        fn scale(&self) -> f32 {
            let settings = self.ctx.get_settings();
            settings.monitors.sgo.alignment_window.scale
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn any_window_scale_can_be_typed() {
        let mut page = Page::new();
        page.entering = Some("1".into());
        for (typed, scale) in [("0.3", 0.3), ("6,25x", 6.25), ("1", 1.0), ("huge", 1.0)] {
            page.frame(Vec::new());
            // Past the drop-down and the slider.
            for _ in 0..3 {
                page.press(egui::Key::Tab, egui::Modifiers::NONE);
                page.frame(Vec::new());
            }
            page.enter(typed);
            assert_eq!(page.scale(), scale, "{typed}");
            assert_eq!(page.entering, Some(scale.to_string()), "still shown");
            page.egui.memory_mut(|m| *m = egui::Memory::default());
        }
    }
}
