//! The 2.0 welcome guide: one short window for people coming from the
//! original app. It names the biggest new things, each with a button that
//! jumps to where it lives. Closing it any way — the close button, Escape,
//! "Get Started" or a jump button — marks it seen (`OnboardedV2`) and saves,
//! so its top-bar button goes away; it never opens by itself, and Help has a
//! button to open it anew.
//! Every colour comes from the theme palette and every shape from the style
//! tokens.

use super::settings::Section;
use super::{theme, ActivePage, AppShell};
use eframe::egui;

/// The window's state: open or not.
#[derive(Default)]
pub(super) struct Onboarding {
    pub(super) open: bool,
}

impl Onboarding {
    /// Closed at start: an unseen guide is offered by a top-bar button, never
    /// opened by itself.
    pub(super) fn for_settings(_settings: &crate::settings::AppSettings) -> Self {
        Self { open: false }
    }
}

/// What the user chose in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    /// Close it: the close button, Escape or "Get Started".
    Close,
    /// Close it and show this Settings section.
    Jump(Section),
}

/// One feature the guide names.
pub(super) struct Feature {
    pub(super) title: &'static str,
    pub(super) text: &'static str,
    pub(super) button: &'static str,
    pub(super) action: Action,
}

pub(super) const FEATURES: [Feature; 4] = [
    Feature {
        title: "Styles, Themes & Layouts",
        text: "Pick from 6 visual styles, Dark or Light themes, and 4 layouts: \
               Classic, Cockpit, Canvas and Range HUD.",
        button: "Appearance Settings",
        action: Action::Jump(Section::Application),
    },
    Feature {
        title: "Shot Replays & Video Storage",
        text: "Watch your shot videos right in the app, and let it clean up \
               old videos for you if you like.",
        button: "Video Settings",
        action: Action::Jump(Section::Video),
    },
    Feature {
        title: "Phone & Tablet Companion",
        text: "See your shots and control your simulator from your phone or iPad.",
        button: "Phone & Tablet",
        action: Action::Jump(Section::Tablet),
    },
    Feature {
        title: "System Tray & More",
        text: "Optionally minimize or close to the tray, with a quick menu to connect.",
        button: "Get Started",
        action: Action::Close,
    },
];

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("onboarding_window")
}

/// Title of the window.
pub(super) const TITLE: &str = "Welcome to MLM2PRO-BT-APP 2.0";

/// Open the guide again (About's button).
pub(super) fn open(app: &mut AppShell, egui_ctx: &egui::Context) {
    app.onboarding.open = true;
    theme::focus_window(egui_ctx, viewport_id());
}

/// Close the guide, remember it was seen and, for a jump, show the section.
pub(super) fn apply(app: &mut AppShell, egui_ctx: &egui::Context, action: Action) {
    app.onboarding.open = false;
    // Persists Settings.json; a no-op write is skipped.
    if !app
        .ctx
        .get_settings()
        .application_settings
        .onboarded_v2
    {
        app.ctx
            .update_settings(|s| s.application_settings.onboarded_v2 = true);
    }
    if let Action::Jump(section) = action {
        let state = app.ctx.snapshot();
        app.goto_page(ActivePage::Settings, &state);
        if app.page == ActivePage::Settings {
            super::settings::show_section(app, egui_ctx, &section);
        }
    }
}

/// Draw the window while it is open.
pub(super) fn update(app: &mut AppShell, egui_ctx: &egui::Context, scale_percent: u32) {
    if !app.onboarding.open {
        return;
    }
    let mut chosen: Option<Action> = None;
    let still_open = theme::show_secondary_window(
        egui_ctx,
        viewport_id(),
        TITLE,
        [560.0, 600.0],
        [420.0, 420.0],
        scale_percent,
        |vp_ctx, ui| {
            if vp_ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                chosen = Some(Action::Close);
            }
            if let Some(action) = body(ui) {
                chosen = Some(action);
            }
        },
    );
    if let Some(action) = chosen {
        apply(app, egui_ctx, action);
    } else if !still_open {
        apply(app, egui_ctx, Action::Close);
    }
}

/// The window's content; the action the user picked, if any.
fn body(ui: &mut egui::Ui) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let mut chosen = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("Welcome to 2.0")
                        .size(28.0)
                        .strong()
                        .color(palette.strong),
                );
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(
                        "Everything you know is still here. These are the biggest new things.",
                    )
                    .color(palette.muted),
                );
            });
            ui.add_space(12.0);
            for feature in &FEATURES {
                tokens.card_frame(&palette).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        egui::RichText::new(feature.title)
                            .size(17.0)
                            .strong()
                            .color(palette.strong),
                    );
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(feature.text).color(palette.text));
                    ui.add_space(8.0);
                    let button = if feature.action == Action::Close {
                        theme::accent_button(ui.ctx(), feature.button)
                    } else {
                        egui::Button::new(feature.button)
                    };
                    if ui.add(button).clicked() {
                        chosen = Some(feature.action);
                    }
                });
                ui.add_space(8.0);
            }
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("You can open this guide again from Help.")
                        .small()
                        .color(palette.muted),
                );
            });
        });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;

    #[test]
    fn opens_only_for_a_file_that_has_not_seen_it() {
        let mut settings = AppSettings::default();
        assert!(!Onboarding::for_settings(&settings).open);
        settings.application_settings.onboarded_v2 = true;
        assert!(!Onboarding::for_settings(&settings).open);
    }

    #[test]
    fn the_four_features_jump_to_their_sections() {
        let actions: Vec<_> = FEATURES.iter().map(|f| f.action).collect();
        assert_eq!(
            actions,
            [
                Action::Jump(Section::Application),
                Action::Jump(Section::Video),
                Action::Jump(Section::Tablet),
                Action::Close,
            ]
        );
        assert_eq!(FEATURES[3].button, "Get Started");
    }

    #[test]
    fn restoring_defaults_keeps_the_seen_flag() {
        let mut settings = AppSettings::default();
        settings.application_settings.onboarded_v2 = true;
        assert!(
            settings
                .restored_defaults()
                .application_settings
                .onboarded_v2
        );
    }
}
