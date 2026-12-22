use crate::open_connect::{BallData, ClubData, OpenConnectApiMessage};
use crate::state::{BackendCommand, UiState};
use crate::ui::{theme, AppShell};
use eframe::egui;

pub struct AdvancedTestShotState {
    pub ball_speed: f64,
    pub spin_axis: f64,
    pub total_spin: f64,
    pub back_spin: f64,
    pub side_spin: f64,
    pub hla: f64,
    pub vla: f64,
    pub club_speed: f64,
}

impl Default for AdvancedTestShotState {
    fn default() -> Self {
        Self {
            ball_speed: 145.0,
            spin_axis: 0.0,
            total_spin: 5000.0,
            back_spin: 5000.0,
            side_spin: 0.0,
            hla: 0.0,
            vla: 16.0,
            club_speed: 105.0,
        }
    }
}

impl AdvancedTestShotState {
    fn apply_preset(&mut self, spec: ShotPreset) {
        self.ball_speed = spec.0;
        self.spin_axis = spec.1;
        self.total_spin = spec.2;
        self.back_spin = spec.3;
        self.side_spin = spec.4;
        self.hla = spec.5;
        self.vla = spec.6;
        self.club_speed = spec.7;
    }

    fn send(&self, app: &AppShell, pretend_sgo: bool) {
        let shot_number = app.ctx.next_shot_number();
        let msg = OpenConnectApiMessage::new_shot(
            shot_number,
            pretend_sgo,
            BallData {
                speed: self.ball_speed,
                spin_axis: self.spin_axis,
                total_spin: self.total_spin,
                back_spin: self.back_spin,
                side_spin: self.side_spin,
                hla: self.hla,
                vla: self.vla,
            },
            Some(ClubData::from_speed(self.club_speed)),
            true,
        )
        // Made up, like every test shot: a tournament round must not take it.
        .with_made_up();
        app.ctx.send(BackendCommand::SendShot(Box::new(msg)));
    }
}

type ShotPreset = (f64, f64, f64, f64, f64, f64, f64, f64);

const CLUB_SPECS: &[(&str, ShotPreset)] = &[
    (
        "Driver",
        (160.0, 0.0, 2500.0, 2500.0, 0.0, 0.0, 15.0, 115.0),
    ),
    (
        "3 Wood",
        (150.0, 0.0, 3500.0, 3500.0, 0.0, 0.0, 16.0, 110.0),
    ),
    (
        "5 Wood",
        (145.0, 0.0, 4000.0, 4000.0, 0.0, 0.0, 17.0, 105.0),
    ),
    ("5 Iron", (125.0, 0.0, 6500.0, 6500.0, 0.0, 0.0, 19.0, 90.0)),
    ("6 Iron", (122.0, 0.0, 6800.0, 6800.0, 0.0, 0.0, 20.0, 88.0)),
    ("7 Iron", (118.0, 0.0, 7100.0, 7100.0, 0.0, 0.0, 21.0, 85.0)),
    ("8 Iron", (115.0, 0.0, 7400.0, 7400.0, 0.0, 0.0, 22.0, 82.0)),
    ("9 Iron", (110.0, 0.0, 7800.0, 7800.0, 0.0, 0.0, 24.0, 80.0)),
    ("PW", (105.0, 0.0, 8500.0, 8500.0, 0.0, 0.0, 28.0, 75.0)),
    ("SW", (92.0, 0.0, 10000.0, 10000.0, 0.0, 0.0, 32.0, 65.0)),
    ("LW", (88.0, 0.0, 11000.0, 11000.0, 0.0, 0.0, 35.0, 60.0)),
];

const DISTANCE_SPECS: &[(&str, ShotPreset)] = &[
    ("20 Yard", (30.0, 0.0, 3000.0, 3000.0, 0.0, 0.0, 35.0, 45.0)),
    ("30 Yard", (39.0, 0.0, 4500.0, 4500.0, 0.0, 0.0, 32.0, 55.0)),
    ("40 Yard", (46.0, 0.0, 6000.0, 6000.0, 0.0, 0.0, 28.0, 65.0)),
    ("50 Yard", (56.0, 0.0, 7000.0, 7000.0, 0.0, 0.0, 25.0, 75.0)),
];

pub fn render(app: &mut AppShell, egui_ctx: &egui::Context, ui_state: &UiState) {
    let mut open = app.show_advanced_test_shot;
    let mut close_requested = false;
    let mut pretend_sgo = ui_state.settings.open_connect.pretend_sgo;
    // Test shots are off while Tournament Mode is on, and under Pureplay's
    // written permission whatever the mode says: the dialog's sends go grey
    // with it. The backend refuses them as well.
    let tournament_on = ui_state.tournament.active();
    let pureplay = ui_state.pureplay_simulator_active();

    egui::Window::new("Advanced Test Shot")
        .open(&mut open)
        .default_size([860.0, 620.0])
        .resizable(true)
        .show(egui_ctx, |ui| {
            if tournament_on {
                let palette = theme::Palette::of(ui.ctx());
                ui.colored_label(
                    palette.readable(palette.error),
                    "Test shots are off in Tournament Mode. Turn it off in Settings, \
                     Simulator section.",
                );
                ui.add_space(6.0);
            } else if pureplay {
                let palette = theme::Palette::of(ui.ctx());
                ui.colored_label(
                    palette.readable(palette.error),
                    "Test shots are not sent to Pureplay.",
                );
                ui.add_space(6.0);
            }
            theme::card(ui).show(ui, |ui| {
                theme::section_title(ui, "Club Selection");
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (name, spec) in CLUB_SPECS {
                        if ui
                            .add_enabled(
                                !tournament_on && !pureplay,
                                egui::Button::new(*name),
                            )
                            .clicked()
                        {
                            app.adv_test_shot.apply_preset(*spec);
                            app.adv_test_shot.send(app, pretend_sgo);
                        }
                    }
                });
            });

            ui.add_space(8.0);
            theme::card(ui).show(ui, |ui| {
                theme::section_title(ui, "Distance Shots");
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (name, spec) in DISTANCE_SPECS {
                        if ui
                            .add_enabled(
                                !tournament_on && !pureplay,
                                egui::Button::new(*name),
                            )
                            .clicked()
                        {
                            app.adv_test_shot.apply_preset(*spec);
                            app.adv_test_shot.send(app, pretend_sgo);
                        }
                    }
                });
            });

            ui.add_space(8.0);
            theme::card(ui).show(ui, |ui| {
                theme::section_title(ui, "Custom Shot Configuration");
                ui.add_space(4.0);
                let s = &mut app.adv_test_shot;
                slider_row(ui, "Ball Speed (MPH)", &mut s.ball_speed, 0.0..=200.0);
                slider_row(ui, "Spin Axis", &mut s.spin_axis, -45.0..=45.0);
                slider_row(ui, "Total Spin (RPM)", &mut s.total_spin, 0.0..=13000.0);
                slider_row(ui, "Back Spin (RPM)", &mut s.back_spin, 0.0..=13000.0);
                slider_row(ui, "Side Spin (RPM)", &mut s.side_spin, -5000.0..=5000.0);
                slider_row(ui, "HLA", &mut s.hla, -40.0..=40.0);
                slider_row(ui, "VLA", &mut s.vla, 0.0..=40.0);
                slider_row(ui, "Club Speed (MPH)", &mut s.club_speed, 0.0..=150.0);
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    if ui
                        .checkbox(&mut pretend_sgo, "Pretend to be SquareGolf")
                        .changed()
                    {
                        app.settings_draft.open_connect.pretend_sgo = pretend_sgo;
                        app.ctx.update_settings(|s| {
                            s.open_connect.pretend_sgo = pretend_sgo;
                        });
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_sized(egui::vec2(96.0, 36.0), egui::Button::new("Cancel"))
                        .clicked()
                    {
                        close_requested = true;
                    }
                    if ui
                        .add_enabled(
                            !tournament_on && !pureplay,
                            theme::accent_button(ui.ctx(), "Send"),
                        )
                        .on_disabled_hover_text(if tournament_on {
                            "Test shots are off in Tournament Mode. Turn it off in Settings, \
                             Simulator section."
                        } else {
                            "Not sent to Pureplay."
                        })
                        .clicked()
                    {
                        app.adv_test_shot.send(app, pretend_sgo);
                    }
                });
            });
        });

    if close_requested {
        open = false;
    }
    app.show_advanced_test_shot = open;
}

fn slider_row(ui: &mut egui::Ui, label: &str, val: &mut f64, range: std::ops::RangeInclusive<f64>) {
    ui.horizontal(|ui| {
        ui.add_sized(egui::vec2(160.0, 24.0), egui::Label::new(label));
        ui.add(egui::Slider::new(val, range));
    });
}
