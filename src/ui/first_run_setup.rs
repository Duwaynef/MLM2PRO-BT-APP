//! First-time setup window: lets the user pick their launch monitor brand,
//! model and (for Rapsodo) connection mode once on startup.
//!
//! Saving writes the chosen settings through the same commit/switch path as
//! the Settings page and marks `FirstRunSetupDone`. Closing the window via X
//! marks only `FirstRunSetupDone` and leaves every other setting untouched.
//! Every colour comes from the theme palette and every shape from the style
//! tokens.

use super::{settings, theme, AppShell};
use crate::launch_monitor::mlm2pro::ConnectionMode as Mlm2ProMode;
use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as Mlm2xProMode;
use crate::launch_monitor::sgo::settings::ModelSelection as SgoModel;
use crate::launch_monitor::{LaunchMonitorKind, SwitchPick};
use crate::settings::{AppSettings, RapsodoModel};
use eframe::egui;

/// Title of the dialog.
pub(super) const TITLE: &str = "First-Time Setup";

/// Widest and tallest the dialog gets; both shrink with the main window.
const MAX_W: f32 = 520.0;
const MAX_H: f32 = 460.0;
/// Space kept free around the dialog inside the main window.
const SCREEN_MARGIN: f32 = 24.0;
/// The dialog frame's inner margin (see `dialog_frame`).
const FRAME_MARGIN: f32 = 18.0;
/// Height of the header row and of the footer (separator and Save).
const HEADER_H: f32 = 28.0;
const FOOTER_H: f32 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Brand {
    Rapsodo,
    SquareGolf,
}

impl Brand {
    const ALL: [Self; 2] = [Self::Rapsodo, Self::SquareGolf];

    fn label(self) -> &'static str {
        match self {
            Self::Rapsodo => "Rapsodo",
            Self::SquareGolf => "Square Golf",
        }
    }

    fn of(kind: LaunchMonitorKind) -> Self {
        if matches!(
            kind,
            LaunchMonitorKind::Mlm2Pro | LaunchMonitorKind::Mlm2xPro
        ) {
            Self::Rapsodo
        } else {
            Self::SquareGolf
        }
    }
}

/// The dialog's state, pre-filled from the current settings at startup.
pub(super) struct FirstRunSetup {
    pub(super) open: bool,
    brand: Brand,
    rapsodo_model: RapsodoModel,
    sgo_model: SgoModel,
    mlm2pro_mode: Mlm2ProMode,
    mlm2xpro_mode: Mlm2xProMode,
}

impl FirstRunSetup {
    /// Open when `FirstRunSetupDone` is `false`; fields always pre-fill from
    /// the current settings so existing users can confirm with one click.
    pub(super) fn for_settings(settings: &AppSettings) -> Self {
        Self {
            open: !settings.application_settings.first_run_setup_done,
            brand: Brand::of(settings.monitors.active_monitor),
            rapsodo_model: settings.monitors.rapsodo_model,
            sgo_model: settings.monitors.sgo.model,
            mlm2pro_mode: settings.monitors.mlm2pro.connection_mode,
            mlm2xpro_mode: settings.monitors.mlm2xpro.connection_mode,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Close,
}

/// Map the shared MLM2PRO Auto connection list onto the MLM2XPRO mode enum.
fn mlm2xpro_from_mlm2pro(mode: Mlm2ProMode) -> Mlm2xProMode {
    match mode {
        Mlm2ProMode::ThirdPartyBle => Mlm2xProMode::Bluetooth,
        Mlm2ProMode::NativeWifi => Mlm2xProMode::Wifi,
        Mlm2ProMode::Usb => Mlm2xProMode::Usb,
    }
}

/// Persist the user's selections and mark first-time setup done, without a
/// "Switch now?" confirm dialog.
fn apply_save(app: &mut AppShell, egui_ctx: &egui::Context) {
    let before = app.ctx.get_settings().monitors.active_monitor;
    let state = &app.first_run_setup;
    let wanted = match state.brand {
        Brand::Rapsodo => settings::rapsodo_driver_wanted(state.rapsodo_model, before),
        Brand::SquareGolf => LaunchMonitorKind::Sgo,
    };
    let brand = state.brand;
    let rapsodo_model = state.rapsodo_model;
    let sgo_model = state.sgo_model;
    let mlm2pro_mode = state.mlm2pro_mode;
    let mlm2xpro_mode = state.mlm2xpro_mode;

    match brand {
        Brand::Rapsodo => {
            app.settings_draft.monitors.rapsodo_model = rapsodo_model;
            match rapsodo_model {
                RapsodoModel::Auto => {
                    app.settings_draft.monitors.mlm2pro.connection_mode = mlm2pro_mode;
                    app.settings_draft.monitors.mlm2xpro.connection_mode =
                        mlm2xpro_from_mlm2pro(mlm2pro_mode);
                }
                RapsodoModel::Mlm2Pro => {
                    app.settings_draft.monitors.mlm2pro.connection_mode = mlm2pro_mode;
                }
                RapsodoModel::Mlm2xPro => {
                    app.settings_draft.monitors.mlm2xpro.connection_mode = mlm2xpro_mode;
                }
            }
        }
        Brand::SquareGolf => {
            app.settings_draft.monitors.sgo.model = sgo_model;
        }
    }
    app.settings_dirty = true;
    settings::commit_draft(app, egui_ctx, true);

    if wanted != before {
        app.write_switch(SwitchPick {
            path: "/Monitors/ActiveMonitor",
            value: serde_json::json!(wanted),
        });
    }

    mark_done(app);
}

/// Closing with the window X persists only `FirstRunSetupDone = true`.
fn apply_close_only(app: &mut AppShell) {
    mark_done(app);
}

fn mark_done(app: &mut AppShell) {
    app.first_run_setup.open = false;
    app.settings_draft.application_settings.first_run_setup_done = true;
    if !app
        .ctx
        .get_settings()
        .application_settings
        .first_run_setup_done
    {
        app.ctx
            .update_settings(|s| s.application_settings.first_run_setup_done = true);
    }
}

/// Dialog width and height for a main window of `screen`: never set by the
/// content, clamped to [`MAX_W`] x [`MAX_H`] and kept inside the window.
fn dialog_size(screen: egui::Vec2) -> egui::Vec2 {
    egui::vec2(
        MAX_W.min(screen.x - 2.0 * SCREEN_MARGIN).max(200.0),
        MAX_H.min(screen.y - 2.0 * SCREEN_MARGIN).max(200.0),
    )
}

/// Draw the dialog over a dimmed backdrop while it is open. Call it last in
/// the main window's frame so it sits above everything else.
pub(super) fn update(app: &mut AppShell, egui_ctx: &egui::Context) {
    if !app.first_run_setup.open {
        return;
    }
    let size = dialog_size(egui_ctx.screen_rect().size());
    let mut chosen: Option<Action> = None;
    // The same in-window modal the "Switch now?" question uses: the backdrop
    // dims the page and takes every click.
    let modal = egui::Modal::new(egui::Id::new("first_run_setup_dialog"))
        .frame(egui::Frame::new())
        .show(egui_ctx, |ui| {
            super::dialog_frame(egui_ctx, ui, size.x - 2.0 * FRAME_MARGIN, |ui| {
                chosen = body(ui, &mut app.first_run_setup, size.y - 2.0 * FRAME_MARGIN);
            });
        });
    // Escape is the same as the X; a click on the backdrop is not.
    let escape = modal.should_close() && !modal.backdrop_response.clicked();
    match chosen {
        Some(Action::Save) => apply_save(app, egui_ctx),
        Some(Action::Close) => apply_close_only(app),
        None if escape => apply_close_only(app),
        None => {}
    }
}

fn body(ui: &mut egui::Ui, state: &mut FirstRunSetup, height: f32) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let mut chosen = None;

    // Header: the title and the dialog's own X, in a fresh child row.
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), HEADER_H),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            if ui.small_button("×").on_hover_text("Close").clicked() {
                chosen = Some(Action::Close);
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.label(
                    egui::RichText::new(TITLE)
                        .size(20.0)
                        .strong()
                        .color(palette.strong),
                );
            });
        },
    );
    ui.add_space(4.0);

    // The body scrolls when the main window is short; Save stays visible.
    egui::ScrollArea::vertical()
        .max_height((height - HEADER_H - FOOTER_H - 4.0).max(60.0))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Choose your launch monitor so we can configure defaults for you. \
                         You can change any of these later in Settings.",
                    )
                    .color(palette.muted),
                )
                .wrap(),
            );
            ui.add_space(12.0);

            tokens.card_frame(&palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let combo_w = (ui.available_width() - 120.0).clamp(160.0, 280.0);

                // 1. Brand
                field_row(ui, "Brand", |ui| {
                    egui::ComboBox::from_id_salt("first_run_brand")
                        .width(combo_w)
                        .selected_text(state.brand.label())
                        .show_ui(ui, |ui| {
                            for candidate in Brand::ALL {
                                ui.selectable_value(&mut state.brand, candidate, candidate.label());
                            }
                        });
                });

                ui.add_space(8.0);

                // 2. Model
                match state.brand {
                    Brand::Rapsodo => {
                        field_row(ui, "Model", |ui| {
                            egui::ComboBox::from_id_salt("first_run_rapsodo_model")
                                .width(combo_w)
                                .selected_text(state.rapsodo_model.label())
                                .show_ui(ui, |ui| {
                                    for candidate in RapsodoModel::ALL {
                                        ui.selectable_value(
                                            &mut state.rapsodo_model,
                                            candidate,
                                            candidate.label(),
                                        );
                                    }
                                });
                        });
                    }
                    Brand::SquareGolf => {
                        field_row(ui, "Model", |ui| {
                            egui::ComboBox::from_id_salt("first_run_sgo_model")
                                .width(combo_w)
                                .selected_text(state.sgo_model.label())
                                .show_ui(ui, |ui| {
                                    for candidate in SgoModel::ALL {
                                        ui.selectable_value(
                                            &mut state.sgo_model,
                                            candidate,
                                            candidate.label(),
                                        );
                                    }
                                });
                        });
                    }
                }

                // 3. Connection type (Rapsodo only; Square Golf is BLE only)
                if state.brand == Brand::Rapsodo {
                    ui.add_space(8.0);
                    let hint = match state.rapsodo_model {
                        RapsodoModel::Auto | RapsodoModel::Mlm2Pro => {
                            field_row(ui, "Connection", |ui| {
                                egui::ComboBox::from_id_salt("first_run_mlm2pro_mode")
                                    .width(combo_w)
                                    .selected_text(state.mlm2pro_mode.label())
                                    .show_ui(ui, |ui| {
                                        for candidate in Mlm2ProMode::ALL {
                                            ui.selectable_value(
                                                &mut state.mlm2pro_mode,
                                                candidate,
                                                candidate.label(),
                                            );
                                        }
                                    });
                            });
                            state.mlm2pro_mode.hint()
                        }
                        RapsodoModel::Mlm2xPro => {
                            field_row(ui, "Connection", |ui| {
                                egui::ComboBox::from_id_salt("first_run_mlm2xpro_mode")
                                    .width(combo_w)
                                    .selected_text(state.mlm2xpro_mode.label())
                                    .show_ui(ui, |ui| {
                                        for candidate in Mlm2xProMode::ALL {
                                            ui.selectable_value(
                                                &mut state.mlm2xpro_mode,
                                                candidate,
                                                candidate.label(),
                                            );
                                        }
                                    });
                            });
                            state.mlm2xpro_mode.hint()
                        }
                    };
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(egui::RichText::new(hint).small().color(palette.muted))
                            .wrap(),
                    );
                }
            });
        });

    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui
            .add(theme::accent_button(ui.ctx(), "Save").min_size(egui::vec2(100.0, 28.0)))
            .clicked()
        {
            chosen = Some(Action::Save);
        }
    });

    chosen
}

fn field_row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    let palette = theme::Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(100.0, 24.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.label(egui::RichText::new(label).strong().color(palette.strong));
            },
        );
        add(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ApplicationSettings;
    use crate::state::SharedContext;

    fn make_shell(
        tag: &str,
        init: impl FnOnce(&mut AppSettings),
    ) -> (AppShell, egui::Context, crate::testdirs::TempDirGuard) {
        let guard = crate::testdirs::TempDirGuard::new(tag);
        let dir = guard.path().to_path_buf();
        let _ = std::fs::create_dir_all(&dir);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = SharedContext::new_in_dir(dir, tx);
        ctx.update_settings(init);
        let egui_ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(egui_ctx.clone());
        let app = AppShell::new(&cc, ctx);
        (app, egui_ctx, guard)
    }

    /// One frame of the real app path: `AppShell::update` draws the Home page
    /// and the dialog over it at `screen`, and applies what its buttons asked
    /// for. The texts drawn are collected so a test can find a button and
    /// click it, the way `click_at` does in `ui/mod.rs`.
    fn frame(
        app: &mut AppShell,
        egui_ctx: &egui::Context,
        screen: egui::Vec2,
        events: Vec<egui::Event>,
        texts: &mut Vec<(String, egui::Rect)>,
    ) {
        texts.clear();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
            events,
            ..Default::default()
        };
        let mut eframe_frame = eframe::Frame::_new_kittest();
        let out = egui_ctx.run(raw, |ctx| {
            eframe::App::update(app, ctx, &mut eframe_frame);
        });
        fn collect(shape: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    out.push((t.galley.text().to_string(), t.visual_bounding_rect()))
                }
                egui::Shape::Vec(vs) => vs.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        out.shapes.iter().for_each(|s| collect(&s.shape, texts));
    }

    const SCREEN: egui::Vec2 = egui::vec2(1280.0, 720.0);

    /// A full click at `pos` through the real app path.
    fn click_pos(
        app: &mut AppShell,
        egui_ctx: &egui::Context,
        screen: egui::Vec2,
        pos: egui::Pos2,
    ) {
        let mut texts = Vec::new();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        frame(
            app,
            egui_ctx,
            screen,
            vec![egui::Event::PointerMoved(pos)],
            &mut texts,
        );
        frame(app, egui_ctx, screen, vec![button(true)], &mut texts);
        frame(app, egui_ctx, screen, vec![button(false)], &mut texts);
        frame(app, egui_ctx, screen, Vec::new(), &mut texts);
    }

    /// A full click on the centre of the control whose text is `needle`.
    fn click(app: &mut AppShell, egui_ctx: &egui::Context, needle: &str) {
        let pos = find(app, egui_ctx, SCREEN, needle).center();
        click_pos(app, egui_ctx, SCREEN, pos);
    }

    /// Where the text `needle` is drawn (after a settling frame).
    fn find(
        app: &mut AppShell,
        egui_ctx: &egui::Context,
        screen: egui::Vec2,
        needle: &str,
    ) -> egui::Rect {
        let mut texts = Vec::new();
        frame(app, egui_ctx, screen, Vec::new(), &mut texts);
        frame(app, egui_ctx, screen, Vec::new(), &mut texts);
        texts
            .iter()
            .find(|(text, _)| text == needle)
            .map(|(_, rect)| *rect)
            .unwrap_or_else(|| panic!("\"{needle}\" is drawn"))
    }

    fn open_shell(tag: &str) -> (AppShell, egui::Context, crate::testdirs::TempDirGuard) {
        make_shell(tag, |s| {
            s.application_settings.first_run_setup_done = false;
            s.application_settings.onboarded_v2 = true;
        })
    }

    #[test]
    fn missing_key_parses_as_false() {
        let parsed: ApplicationSettings = serde_json::from_str("{}").unwrap();
        assert!(!parsed.first_run_setup_done);
    }

    #[test]
    fn restore_defaults_keeps_flag() {
        let settings = AppSettings {
            application_settings: ApplicationSettings {
                first_run_setup_done: true,
                ..ApplicationSettings::default()
            },
            ..AppSettings::default()
        };
        assert!(
            settings
                .restored_defaults()
                .application_settings
                .first_run_setup_done
        );
    }

    #[test]
    fn not_opened_when_flag_true() {
        let mut settings = AppSettings::default();
        assert!(FirstRunSetup::for_settings(&settings).open);
        settings.application_settings.first_run_setup_done = true;
        assert!(!FirstRunSetup::for_settings(&settings).open);
    }

    #[test]
    fn save_rapsodo_auto_usb_writes_both_modes_and_sets_flag() {
        let (mut app, egui_ctx, _guard) = make_shell("frs-rapsodo-auto-usb", |s| {
            s.application_settings.first_run_setup_done = false;
            s.application_settings.onboarded_v2 = true;
            s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
            s.monitors.rapsodo_model = RapsodoModel::Auto;
            s.monitors.mlm2pro.connection_mode = Mlm2ProMode::ThirdPartyBle;
            s.monitors.mlm2xpro.connection_mode = Mlm2xProMode::Bluetooth;
        });
        // The user's picks in the window, as the dropdowns would leave them.
        app.first_run_setup.brand = Brand::Rapsodo;
        app.first_run_setup.rapsodo_model = RapsodoModel::Auto;
        app.first_run_setup.mlm2pro_mode = Mlm2ProMode::Usb;

        // The real click on the dialog's Save button applies everything.
        click(&mut app, &egui_ctx, "Save");

        let saved = app.ctx.get_settings();
        assert!(!app.first_run_setup.open, "the dialog closed");
        assert!(saved.application_settings.first_run_setup_done);
        assert_eq!(saved.monitors.rapsodo_model, RapsodoModel::Auto);
        assert_eq!(saved.monitors.mlm2pro.connection_mode, Mlm2ProMode::Usb);
        assert_eq!(saved.monitors.mlm2xpro.connection_mode, Mlm2xProMode::Usb);
    }

    #[test]
    fn save_square_omni_sets_active_and_model_leaves_modes_untouched() {
        let (mut app, egui_ctx, _guard) = make_shell("frs-sgo-omni", |s| {
            s.application_settings.first_run_setup_done = false;
            s.application_settings.onboarded_v2 = true;
            s.monitors.active_monitor = LaunchMonitorKind::Mlm2Pro;
            s.monitors.mlm2pro.connection_mode = Mlm2ProMode::NativeWifi;
            s.monitors.mlm2xpro.connection_mode = Mlm2xProMode::Wifi;
        });
        app.first_run_setup.brand = Brand::SquareGolf;
        app.first_run_setup.sgo_model = SgoModel::Omni;

        click(&mut app, &egui_ctx, "Save");

        let saved = app.ctx.get_settings();
        assert!(!app.first_run_setup.open, "the dialog closed");
        assert!(saved.application_settings.first_run_setup_done);
        assert_eq!(saved.monitors.active_monitor, LaunchMonitorKind::Sgo);
        assert_eq!(saved.monitors.sgo.model, SgoModel::Omni);
        assert_eq!(
            saved.monitors.mlm2pro.connection_mode,
            Mlm2ProMode::NativeWifi
        );
        assert_eq!(saved.monitors.mlm2xpro.connection_mode, Mlm2xProMode::Wifi);
    }

    #[test]
    fn close_x_sets_only_flag() {
        let (mut app, egui_ctx, _guard) = make_shell("frs-close-x", |s| {
            s.application_settings.first_run_setup_done = false;
            s.application_settings.onboarded_v2 = true;
            s.monitors.active_monitor = LaunchMonitorKind::Mlm2xPro;
            s.monitors.rapsodo_model = RapsodoModel::Mlm2xPro;
            s.monitors.mlm2pro.connection_mode = Mlm2ProMode::NativeWifi;
            s.monitors.mlm2xpro.connection_mode = Mlm2xProMode::Usb;
            s.monitors.sgo.model = SgoModel::Home;
        });
        let mut expected = app.ctx.get_settings();
        expected.application_settings.first_run_setup_done = true;
        let mut expected_draft = app.settings_draft.clone();
        expected_draft.application_settings.first_run_setup_done = true;

        // Picks the user made but did not save: X must write them nowhere.
        app.first_run_setup.brand = Brand::SquareGolf;
        app.first_run_setup.sgo_model = SgoModel::Omni;
        app.first_run_setup.mlm2pro_mode = Mlm2ProMode::ThirdPartyBle;

        // The dialog's own X, clicked for real: it writes the flag only and
        // never commits the draft.
        click(&mut app, &egui_ctx, "×");

        let after = app.ctx.get_settings();
        assert!(!app.first_run_setup.open);
        assert_eq!(after, expected, "only the flag changed");
        assert_eq!(
            app.settings_draft, expected_draft,
            "the draft was not committed"
        );
    }

    #[test]
    fn escape_is_the_same_as_the_x() {
        let (mut app, egui_ctx, _guard) = open_shell("frs-escape");
        let mut expected = app.ctx.get_settings();
        expected.application_settings.first_run_setup_done = true;
        let mut texts = Vec::new();
        frame(&mut app, &egui_ctx, SCREEN, Vec::new(), &mut texts);
        assert!(app.first_run_setup.open);
        let esc = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut app, &egui_ctx, SCREEN, vec![esc], &mut texts);
        assert!(!app.first_run_setup.open);
        assert_eq!(app.ctx.get_settings(), expected, "only the flag changed");
    }

    #[test]
    fn a_click_on_the_page_behind_the_dialog_does_nothing() {
        let (mut app, egui_ctx, _guard) = open_shell("frs-backdrop");
        let before = app.ctx.get_settings();
        // The far bottom-left corner is Home page, well outside the dialog.
        click_pos(
            &mut app,
            &egui_ctx,
            SCREEN,
            egui::pos2(12.0, SCREEN.y - 12.0),
        );
        assert!(app.first_run_setup.open, "the backdrop does not close it");
        assert_eq!(app.ctx.get_settings(), before, "nothing was written");
        // A click on a Home control behind the dialog (the top bar) neither.
        click_pos(
            &mut app,
            &egui_ctx,
            SCREEN,
            egui::pos2(SCREEN.x - 30.0, 20.0),
        );
        assert!(app.first_run_setup.open);
        assert_eq!(app.page, super::super::ActivePage::Home);
        assert_eq!(app.ctx.get_settings(), before);
    }

    #[test]
    fn the_dialog_fits_the_main_window_at_every_size() {
        let (mut app, egui_ctx, _guard) = open_shell("frs-fit");
        let min: egui::Vec2 = super::super::MIN_MAIN_SIZE.into();
        for screen in [min, egui::vec2(1280.0, 720.0), egui::vec2(2560.0, 1440.0)] {
            let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, screen);
            let size = dialog_size(screen);
            assert!(size.x <= MAX_W && size.y <= MAX_H, "{screen:?}");
            for rapsodo in [true, false] {
                app.first_run_setup.brand = if rapsodo {
                    Brand::Rapsodo
                } else {
                    Brand::SquareGolf
                };
                let save = find(&mut app, &egui_ctx, screen, "Save");
                let close = find(&mut app, &egui_ctx, screen, "×");
                assert!(
                    screen_rect.contains_rect(save),
                    "Save at {screen:?}: {save:?}"
                );
                assert!(
                    screen_rect.contains_rect(close),
                    "X at {screen:?}: {close:?}"
                );
                let centre = screen_rect.center();
                assert!(
                    (save.center().x - centre.x).abs() < size.x / 2.0,
                    "Save inside the dialog's width at {screen:?}"
                );
            }
        }
    }

    #[test]
    fn escape_with_a_dropdown_open_closes_only_the_dropdown() {
        let (mut app, egui_ctx, _guard) = open_shell("frs-esc-combo");
        // The Model row: its label, then the combo 140 px to the right.
        let row = find(&mut app, &egui_ctx, SCREEN, "Model");
        let pos = egui::pos2(row.min.x + 140.0, row.center().y);
        click_pos(&mut app, &egui_ctx, SCREEN, pos);
        assert!(
            egui_ctx.memory(|m| m.any_popup_open()),
            "the Model dropdown is open"
        );
        let esc = || egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut texts = Vec::new();
        frame(&mut app, &egui_ctx, SCREEN, vec![esc()], &mut texts);
        frame(&mut app, &egui_ctx, SCREEN, Vec::new(), &mut texts);
        assert!(app.first_run_setup.open, "the dialog stays");
        assert!(
            !app.ctx
                .get_settings()
                .application_settings
                .first_run_setup_done,
            "the flag is not written"
        );
        assert!(
            !egui_ctx.memory(|m| m.any_popup_open()),
            "the dropdown closed"
        );
        frame(&mut app, &egui_ctx, SCREEN, vec![esc()], &mut texts);
        assert!(!app.first_run_setup.open, "a second Escape closes it");
    }
}
