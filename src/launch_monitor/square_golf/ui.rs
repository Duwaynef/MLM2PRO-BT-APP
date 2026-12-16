//! The Square Golf part of the Settings page.

use super::align_view::AlignView;
use super::ball_view::{self, BallView};
use super::protocol::SpinMode;
use super::settings::{ModelSelection, SpinSource, SquareGolfSettings};
use super::state::{ConnectedUnit, SquareGolfState};
use crate::launch_monitor::{ConnectionSlot, LaunchMonitorKind, MonitorUiContext, MonitorUiPanel};
use crate::settings::AppSettings;
use crate::ui::form::two_columns;
use crate::ui::theme;
use crate::ui::window_place::{can_place_windows, parse_scale, Corner, SavedPlace, ScreenList};
use eframe::egui;

#[derive(Default)]
pub struct SquareGolfPanel {
    ball_view: BallView,
    align_view: AlignView,
    screens: ScreenList,
    /// Window scales being entered; not applied yet.
    ball_scale: Option<String>,
    alignment_scale: Option<String>,
}

/// A window whose place and size are on the Settings page.
struct WindowOptions {
    /// As in its title.
    name: &'static str,
    place: fn(&mut SquareGolfSettings) -> &mut SavedPlace,
}

const BALL_WINDOW: WindowOptions = WindowOptions {
    name: "Ball Position",
    place: |settings| &mut settings.ball_window,
};
const ALIGNMENT_WINDOW: WindowOptions = WindowOptions {
    name: "Alignment",
    place: |settings| &mut settings.alignment_window,
};

impl WindowOptions {
    fn saved(&self, cx: &MonitorUiContext<'_>) -> SavedPlace {
        (self.place)(&mut cx.state.settings.monitors.square_golf.clone()).clone()
    }

    fn update(&self, cx: &MonitorUiContext<'_>, change: impl FnOnce(&mut SavedPlace)) {
        cx.ctx
            .update_settings(|s| change((self.place)(&mut s.monitors.square_golf)));
    }
}

impl MonitorUiPanel for SquareGolfPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::SquareGolf
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        self.ball_view.button(ui);
        self.align_view.button(ui, cx, connected(cx));
    }

    fn home_pills(&self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        let (text, color) = ball_view::indicator(connected(cx));
        theme::pill(ui, text, color);
    }

    fn windows(&mut self, egui_ctx: &egui::Context, cx: &MonitorUiContext<'_>) {
        self.ball_view.show(egui_ctx, cx, connected(cx));
        self.align_view.show(egui_ctx, cx, connected(cx));
    }

    fn connection_mode(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
    ) -> bool {
        let draft = &mut draft.monitors.square_golf;
        let before = draft.clone();
        two_columns(ui, |left, right| {
            left.horizontal(|ui| {
                ui.label("Model:");
                egui::ComboBox::from_id_salt("square_golf_model")
                    .selected_text(draft.model.label())
                    .show_ui(ui, |ui| {
                        for model in ModelSelection::ALL {
                            ui.selectable_value(&mut draft.model, model, model.label());
                        }
                    });
            });
            right.horizontal(|ui| {
                ui.label("Spin:");
                egui::ComboBox::from_id_salt("square_golf_spin")
                    .selected_text(draft.spin_source.label())
                    .show_ui(ui, |ui| {
                        for source in SpinSource::ALL {
                            ui.selectable_value(&mut draft.spin_source, source, source.label());
                        }
                    })
                    .response
                    .on_hover_text(
                        "Measured spin needs a unit with OS version 1.1 or newer. \
                         Older ones always calculate it.",
                    );
            });
        });
        if draft.model != cx.state.settings.monitors.square_golf.model {
            ui.weak("A new model setting applies the next time you connect.");
        }
        connected_unit(ui, cx, draft.spin_source);
        *draft != before
    }

    fn connection_options(
        &mut self,
        slot: ConnectionSlot,
        ui: &mut egui::Ui,
        draft: &mut AppSettings,
    ) -> bool {
        connection_options(slot, ui, &mut draft.monitors.square_golf)
    }

    fn connection_extras(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
    ) -> bool {
        ui.add_space(12.0);
        two_columns(ui, |left, right| {
            for (ui, window, entering) in [
                (&mut *left, &BALL_WINDOW, &mut self.ball_scale),
                (right, &ALIGNMENT_WINDOW, &mut self.alignment_scale),
            ] {
                ui.strong(format!("{} Window", window.name));
                egui::Grid::new((window.name, "options"))
                    .num_columns(2)
                    .show(ui, |ui| {
                        window_place(ui, cx, window, &mut self.screens);
                        window_size(ui, cx, window, entering);
                    });
            }
            left.checkbox(
                &mut draft.monitors.square_golf.show_ball_position,
                "Show Ball Position While Placing the Ball",
            )
            .on_hover_text(
                "Opens the window while the unit waits for the ball, and closes it once the \
                 ball is ready.",
            )
            .changed()
        })
    }
}

/// Applied at once instead of with "Save Settings": the window moves there, and
/// it changes the same setting when the user moves it.
fn window_place(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    window: &WindowOptions,
    screens: &mut ScreenList,
) {
    const AUTOMATIC: &str = "Automatic (main screen)";
    let place = window.saved(cx);
    let custom = place.position.is_some();
    let mut picked_screen = None;
    let mut picked_corner = None;
    let can_place = can_place_windows();
    if can_place {
        screens.refresh(ui.input(|i| i.time));
    }
    ui.label("Screen:");
    ui.add_enabled_ui(can_place, |ui| {
        let current = match &place.screen {
            None => AUTOMATIC.to_string(),
            Some(id) if screens.is_connected(id) => id.label().to_string(),
            Some(id) => format!("{} (not connected)", id.label()),
        };
        egui::ComboBox::from_id_salt((window.name, "screen"))
            .width(OPTION_WIDTH)
            .truncate()
            .selected_text(current)
            .show_ui(ui, |ui| {
                let automatic = place.screen.is_none();
                if ui.selectable_label(automatic, AUTOMATIC).clicked() {
                    picked_screen = Some(None);
                }
                for (id, text) in screens.entries() {
                    let selected = place.screen.as_ref() == Some(id);
                    if ui.selectable_label(selected, text).clicked() {
                        picked_screen = Some(Some(id.clone()));
                    }
                }
            })
            .response
            .on_hover_text(format!(
                "The screen on which the {} window opens. While it is not \
                     connected, the window opens on the main screen.",
                window.name
            ))
            .on_disabled_hover_text("Your desktop decides where windows open.");
    });
    ui.end_row();
    ui.label("Position:");
    ui.add_enabled_ui(can_place, |ui| {
        egui::ComboBox::from_id_salt((window.name, "corner"))
            .width(OPTION_WIDTH)
            .selected_text(if custom {
                "Custom"
            } else {
                place.corner.label()
            })
            .show_ui(ui, |ui| {
                for corner in Corner::ALL {
                    let selected = !custom && corner == place.corner;
                    if ui.selectable_label(selected, corner.label()).clicked() {
                        picked_corner = Some(corner);
                    }
                }
            })
            .response
            .on_hover_text(
                "The place on that screen. Move the window to keep it anywhere else; \
                     this then shows Custom, until you pick a screen or place again.",
            )
            .on_disabled_hover_text("Your desktop decides where windows open.");
    });
    ui.end_row();
    if picked_screen.is_some() || picked_corner.is_some() {
        window.update(cx, |place| {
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

/// Of the drop-downs, so that they line up.
const OPTION_WIDTH: f32 = 230.0;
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
    cx: &MonitorUiContext<'_>,
    window: &WindowOptions,
    entering: &mut Option<String>,
) {
    let place = window.saved(cx);
    let by_hand = place.size.is_some();
    let scale = place.scale();
    let preset = WINDOW_SCALES.iter().find(|(value, _)| *value == scale);
    let preset = preset.filter(|_| !by_hand && entering.is_none());
    let mut picked = None;
    ui.label("Size:");
    let current = match preset {
        Some((_, label)) => label,
        None if by_hand && entering.is_none() => "Resized by Hand",
        None => "Custom",
    };
    egui::ComboBox::from_id_salt((window.name, "size"))
        .width(OPTION_WIDTH)
        .selected_text(current)
        .show_ui(ui, |ui| {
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
        .response
        .on_hover_text(format!(
            "Size of the {} window. You can also resize the window itself; \
                 pick a size here to undo that.",
            window.name
        ));
    ui.end_row();
    if current == "Custom" && picked.is_none() {
        ui.label("");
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
        ui.end_row();
    }
    if let Some(scale) = picked {
        window.update(cx, |place| {
            place.scale = scale;
            place.size = None;
        });
    }
}

fn connection_options(
    slot: ConnectionSlot,
    ui: &mut egui::Ui,
    draft: &mut SquareGolfSettings,
) -> bool {
    match slot {
        ConnectionSlot::AfterAutoConnect => ui
            .checkbox(
                &mut draft.send_club_selection,
                "Send Selected Club to Launch Monitor",
            )
            .on_hover_text(
                "Tells the unit which club and hand the simulator has selected. Turn this off \
                 if shots are not detected with some clubs.",
            )
            .changed(),
        ConnectionSlot::BeforeReconnectWait => ui
            .checkbox(
                &mut draft.discard_shots_without_spin,
                "Ignore Full Shots Without Spin",
            )
            .on_hover_text(
                "A shot that comes without spin is usually a misread and flies far too long. \
                 Putts are always sent.",
            )
            .changed(),
    }
}

fn connected<'a>(cx: &MonitorUiContext<'a>) -> Option<&'a ConnectedUnit> {
    let state = cx.state.monitor_state.get::<SquareGolfState>();
    state.and_then(|s| s.unit.as_ref())
}

/// What is connected, and which spin mode it really uses.
fn connected_unit(ui: &mut egui::Ui, cx: &MonitorUiContext<'_>, wanted: SpinSource) {
    let Some(unit) = connected(cx) else {
        return;
    };
    let mut text = format!("Connected: {}", unit.model.name());
    for (label, version) in [("firmware", &unit.firmware), ("OS", &unit.os_version)] {
        if !version.is_empty() {
            text.push_str(&format!(", {label} {version}"));
        }
    }
    text.push_str(match unit.spin {
        SpinMode::Measured => ", measured spin",
        SpinMode::Calculated => ", calculated spin",
    });
    ui.weak(text);
    if wanted == SpinSource::Measured && unit.spin == SpinMode::Calculated {
        ui.weak("This unit has not reported an OS version that can measure spin.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SharedContext;

    /// Runs the size controls with real keyboard input.
    struct Page {
        dir: std::path::PathBuf,
        ctx: SharedContext,
        egui: egui::Context,
        entering: Option<String>,
    }

    impl Page {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ball-window-ui-{}", std::process::id()));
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
            let cx = MonitorUiContext {
                ctx: &self.ctx,
                state: &state,
            };
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = self.egui.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    window_size(ui, &cx, &ALIGNMENT_WINDOW, &mut self.entering)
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
            settings.monitors.square_golf.alignment_window.scale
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
