//! The SGO part of the Settings page.

use super::align_view::AlignView;
use super::ball_view::{self, BallView};
use super::protocol::SpinMode;
use super::settings::{HandSelection, ModelSelection, SpinSource};
use super::state::{ConnectedUnit, SgoState};
use crate::launch_monitor::{
    ConnectionSlot, LaunchMonitorKind, MonitorUiContext, MonitorUiPanel, SectionState,
};
use crate::settings::AppSettings;
use crate::ui::form::{
    self, check_row, combo, note, restore, restore_in, setting_row, sub_heading, two_columns,
};
use crate::ui::place_controls::{PlaceControls, WindowOptions};
use crate::ui::theme;
use eframe::egui;

#[derive(Default)]
pub struct SgoPanel {
    ball_view: BallView,
    align_view: AlignView,
    ball: PlaceControls,
    alignment: PlaceControls,
}

const BALL_WINDOW: WindowOptions = WindowOptions {
    name: "Ball Position",
    get: |settings| &settings.monitors.sgo.ball_window,
    get_mut: |settings| &mut settings.monitors.sgo.ball_window,
};
const ALIGNMENT_WINDOW: WindowOptions = WindowOptions {
    name: "Alignment",
    get: |settings| &settings.monitors.sgo.alignment_window,
    get_mut: |settings| &mut settings.monitors.sgo.alignment_window,
};

impl MonitorUiPanel for SgoPanel {
    fn kind(&self) -> LaunchMonitorKind {
        LaunchMonitorKind::Sgo
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        self.ball_view.button(ui);
        self.align_view.button(ui, cx, connected(cx));
    }

    fn home_pills(&self, ui: &mut egui::Ui, cx: &MonitorUiContext<'_>) {
        let (text, color) = ball_view::indicator(connected(cx), &theme::Palette::of(ui.ctx()));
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
        edit: &mut SectionState<'_>,
    ) -> bool {
        let before = draft.monitors.sgo.clone();
        let model_label = draft.monitors.sgo.model.label().to_string();
        setting_row(ui, "Model:", |ui| {
            combo(ui, "sgo_model", &model_label, form::MENU_WIDTH, |ui| {
                for model in ModelSelection::ALL {
                    ui.selectable_value(&mut draft.monitors.sgo.model, model, model.label());
                }
            });
        });
        let spin_label = draft.monitors.sgo.spin_source.label().to_string();
        let (_, slot) = setting_row(ui, "Spin:", |ui| {
            combo(ui, "sgo_spin", &spin_label, form::MENU_WIDTH, |ui| {
                for source in SpinSource::ALL {
                    ui.selectable_value(
                        &mut draft.monitors.sgo.spin_source,
                        source,
                        source.label(),
                    );
                }
            })
            .on_hover_text(
                "Measured spin needs a unit with OS version 1.1 or newer. \
                 Older ones always calculate it.",
            );
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &["/Monitors/SquareGolf/SpinSource"],
            "",
        );
        let hand_label = draft.monitors.sgo.hand.label().to_string();
        let (_, slot) = setting_row(ui, "Hand:", |ui| {
            combo(ui, "sgo_hand", &hand_label, form::MENU_WIDTH, |ui| {
                for hand in HandSelection::ALL {
                    ui.selectable_value(&mut draft.monitors.sgo.hand, hand, hand.label());
                }
            })
            .on_hover_text(
                "Right or Left overrides the hand the simulator reports, for \
                 everything the app sends the unit: the club and the alignment \
                 stick.",
            );
        });
        restore_in(
            ui,
            slot,
            cx.ctx,
            &cx.state.settings,
            edit.json,
            draft,
            edit.undo,
            &["/Monitors/SquareGolf/Hand"],
            "",
        );
        if draft.monitors.sgo.model != before.model {
            note(ui, "A new model setting applies the next time you connect.");
        }
        connected_unit(ui, cx, draft.monitors.sgo.spin_source);
        draft.monitors.sgo != before
    }

    fn connection_restore(&self) -> &'static [&'static str] {
        &[
            "/Monitors/SquareGolf/SpinSource",
            "/Monitors/SquareGolf/Hand",
            "/Monitors/SquareGolf/SendClubSelection",
            "/Monitors/SquareGolf/DiscardShotsWithoutSpin",
            "/Monitors/SquareGolf/ShowBallPosition",
            "/Monitors/SquareGolf/BallWindow",
            "/Monitors/SquareGolf/AlignmentWindow",
        ]
    }

    fn connection_options(
        &mut self,
        slot: ConnectionSlot,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        connection_options(slot, ui, cx, draft, edit)
    }

    fn connection_extras(
        &mut self,
        ui: &mut egui::Ui,
        cx: &MonitorUiContext<'_>,
        draft: &mut AppSettings,
        edit: &mut SectionState<'_>,
    ) -> bool {
        ui.add_space(12.0);
        let mut payload = (draft, edit, self);
        let mut dirty = false;
        two_columns(
            ui,
            &mut payload,
            |left, p| {
                let (draft, edit, this) = p;
                sub_heading(left, &format!("{} Window", BALL_WINDOW.name));
                this.ball.show(left, cx.ctx, cx.state, &BALL_WINDOW);
                // One button for the whole place group: screen, position and
                // size.
                restore(
                    left,
                    cx.ctx,
                    &cx.state.settings,
                    edit.json,
                    draft,
                    edit.undo,
                    &["/Monitors/SquareGolf/BallWindow"],
                    "",
                );
                let (_, slot) = check_row(left, |ui| {
                    if ui
                        .checkbox(
                            &mut draft.monitors.sgo.show_ball_position,
                            "Show Ball Position While Placing the Ball",
                        )
                        .on_hover_text(
                            "Opens the window while the unit waits for the ball, and closes \
                             it once the ball is ready.",
                        )
                        .changed()
                    {
                        dirty = true;
                    }
                });
                restore_in(
                    left,
                    slot,
                    cx.ctx,
                    &cx.state.settings,
                    edit.json,
                    draft,
                    edit.undo,
                    &["/Monitors/SquareGolf/ShowBallPosition"],
                    "",
                );
            },
            |right, p| {
                let (draft, edit, this) = p;
                sub_heading(right, &format!("{} Window", ALIGNMENT_WINDOW.name));
                this.alignment
                    .show(right, cx.ctx, cx.state, &ALIGNMENT_WINDOW);
                restore(
                    right,
                    cx.ctx,
                    &cx.state.settings,
                    edit.json,
                    draft,
                    edit.undo,
                    &["/Monitors/SquareGolf/AlignmentWindow"],
                    "",
                );
            },
        );
        dirty
    }
}

fn connection_options(
    slot: ConnectionSlot,
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    match slot {
        ConnectionSlot::AfterAutoConnect => {
            let (_, slot) = check_row(ui, |ui| {
                if ui
                    .checkbox(
                        &mut draft.monitors.sgo.send_club_selection,
                        "Send Selected Club to Launch Monitor",
                    )
                    .on_hover_text(
                        "Tells the unit which club and hand the simulator has selected. Turn \
                         this off if shots are not detected with some clubs.",
                    )
                    .changed()
                {
                    dirty = true;
                }
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/SquareGolf/SendClubSelection"],
                "",
            );
        }
        ConnectionSlot::BeforeReconnectWait => {
            let (_, slot) = check_row(ui, |ui| {
                if ui
                    .checkbox(
                        &mut draft.monitors.sgo.discard_shots_without_spin,
                        "Ignore Full Shots Without Spin",
                    )
                    .on_hover_text(
                        "A shot that comes without spin is usually a misread and flies far too \
                         long. Putts are always sent.",
                    )
                    .changed()
                {
                    dirty = true;
                }
            });
            restore_in(
                ui,
                slot,
                cx.ctx,
                &cx.state.settings,
                edit.json,
                draft,
                edit.undo,
                &["/Monitors/SquareGolf/DiscardShotsWithoutSpin"],
                "",
            );
        }
    }
    dirty
}

fn connected<'a>(cx: &MonitorUiContext<'a>) -> Option<&'a ConnectedUnit> {
    let state = cx.state.monitor_state.get::<SgoState>();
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
