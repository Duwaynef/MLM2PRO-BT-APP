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
use crate::settings::{AfterEachShot, AppTheme, DesignStyle, UiLayout};
use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as Mlm2xProMode;
use crate::launch_monitor::LaunchMonitorKind;
use crate::launch_monitor::mlm2pro::ConnectionMode as Mlm2ProMode;
use eframe::egui;

/// The window's two tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Tab {
    #[default]
    WhatsNew,
    LookAndFeel,
    Video,
}

impl Tab {
    pub(super) const ALL: [Self; 3] = [Self::WhatsNew, Self::LookAndFeel, Self::Video];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::WhatsNew => "What's New",
            Self::LookAndFeel => "Look & Feel",
            Self::Video => "Video",
        }
    }
}

/// The window's state: open or not, and which tab shows.
#[derive(Default)]
pub(super) struct Onboarding {
    pub(super) open: bool,
    pub(super) tab: Tab,
}

impl Onboarding {
    /// Closed at start: an unseen guide is offered by a top-bar button, never
    /// opened by itself.
    pub(super) fn for_settings(_settings: &crate::settings::AppSettings) -> Self {
        Self {
            open: false,
            tab: Tab::WhatsNew,
        }
    }
}

/// What the user chose in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    /// Close it: the close button, Escape or "Get Started".
    Close,
    /// Close it and show this Settings section.
    Jump(Section),
    /// Show this tab; the window stays open.
    Tab(Tab),
    /// Look & Feel choices: applied live, the window stays open.
    Dark(bool),
    Theme(AppTheme),
    Style(DesignStyle),
    Layout(UiLayout),
    /// Video tab choice: applied live, the window stays open.
    AfterShot(AfterEachShot),
}

/// The look settings the Look & Feel tab shows as selected.
#[derive(Clone, Copy)]
struct Look {
    dark: bool,
    theme: AppTheme,
    style: DesignStyle,
    layout: UiLayout,
    after_shot: AfterEachShot,
    /// The active monitor is in Bluetooth-only mode: no videos until Wi-Fi or USB.
    bluetooth_only: bool,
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
    // The tab and look choices keep the window open; they save through the
    // settings context, which repaints the app and this window at once.
    match action {
        Action::Tab(tab) => {
            app.onboarding.tab = tab;
            return;
        }
        Action::Dark(dark) => {
            app.ctx
                .update_settings(|s| s.application_settings.dark_theme = dark);
            return;
        }
        Action::Theme(theme) => {
            app.ctx
                .update_settings(|s| s.application_settings.theme = theme);
            return;
        }
        Action::Style(style) => {
            app.ctx
                .update_settings(|s| s.application_settings.design_style = style);
            return;
        }
        Action::Layout(layout) => {
            app.ctx
                .update_settings(|s| s.application_settings.ui_layout = layout);
            return;
        }
        Action::AfterShot(choice) => {
            app.ctx.update_settings(|s| choice.apply(&mut s.video));
            return;
        }
        Action::Close | Action::Jump(_) => {}
    }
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
    let tab = app.onboarding.tab;
    let all = app.ctx.get_settings();
    let live = &all.application_settings;
    let bluetooth_only = match all.monitors.active_monitor {
        LaunchMonitorKind::Mlm2Pro => {
            all.monitors.mlm2pro.connection_mode == Mlm2ProMode::ThirdPartyBle
        }
        LaunchMonitorKind::Mlm2xPro => {
            all.monitors.mlm2xpro.connection_mode == Mlm2xProMode::Bluetooth
        }
        _ => false,
    };
    let look = Look {
        dark: live.dark_theme,
        theme: live.theme,
        style: live.design_style,
        layout: live.ui_layout,
        after_shot: AfterEachShot::of(&all.video),
        bluetooth_only,
    };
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
            if let Some(action) = body(ui, tab, look) {
                chosen = Some(action);
            }
        },
    );
    if let Some(action) = chosen {
        apply(app, egui_ctx, action);
        if !matches!(action, Action::Close | Action::Jump(_)) {
            egui_ctx.request_repaint();
        }
    } else if !still_open {
        apply(app, egui_ctx, Action::Close);
    }
}

/// The window's content; the action the user picked, if any.
fn body(ui: &mut egui::Ui, tab: Tab, look: Look) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let mut chosen = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        for candidate in Tab::ALL {
            if theme::pill_tab_button(ui, candidate.label(), candidate == tab, 28.0).clicked() {
                chosen = Some(Action::Tab(candidate));
            }
        }
    });
    ui.add_space(4.0);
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
                let sub = match tab {
                    Tab::WhatsNew => {
                        "Everything you know is still here. These are the biggest new things."
                    }
                    Tab::LookAndFeel => "Make it yours. Every choice applies and saves at once.",
                    Tab::Video => "Choose what opens after each shot. It saves at once.",
                };
                ui.label(egui::RichText::new(sub).color(palette.muted));
            });
            ui.add_space(12.0);
            match tab {
                Tab::WhatsNew => {
                    if let Some(action) = whats_new(ui) {
                        chosen = Some(action);
                    }
                }
                Tab::LookAndFeel => {
                    if let Some(action) = look_and_feel(ui, look) {
                        chosen = Some(action);
                    }
                }
                Tab::Video => {
                    if let Some(action) = video_tab(ui, look) {
                        chosen = Some(action);
                    }
                }
            }
        });
    chosen
}

/// One labelled choice button; filled with the accent while selected.
fn choice(ui: &mut egui::Ui, label: &str, selected: bool) -> bool {
    theme::pill_tab_button(ui, label, selected, 26.0).clicked()
}

fn group(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    tokens.card_frame(&palette).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            egui::RichText::new(title)
                .size(17.0)
                .strong()
                .color(palette.strong),
        );
        ui.add_space(6.0);
        ui.horizontal_wrapped(add);
    });
    ui.add_space(8.0);
}

/// The Look & Feel tab: brightness, colour scheme, design style and layout.
fn look_and_feel(ui: &mut egui::Ui, look: Look) -> Option<Action> {
    let mut chosen = None;
    group(ui, "Brightness", |ui| {
        for (label, dark) in [("Dark", true), ("Light", false)] {
            if choice(ui, label, look.dark == dark) {
                chosen = Some(Action::Dark(dark));
            }
        }
    });
    group(ui, "Color Scheme", |ui| {
        for option in AppTheme::ALL {
            let swatch = theme::Palette::new(option, look.dark, theme::ContrastLevel::Standard);
            if theme_button(ui, option, look.theme == option, &swatch) {
                chosen = Some(Action::Theme(option));
            }
        }
    });
    group(ui, "Design Style", |ui| {
        for option in DesignStyle::ALL {
            if choice(ui, option.label(), look.style == option) {
                chosen = Some(Action::Style(option));
            }
        }
    });
    group(ui, "Layout", |ui| {
        for option in UiLayout::ALL {
            if choice(ui, option.label(), look.layout == option) {
                chosen = Some(Action::Layout(option));
            }
        }
    });
    ui.vertical_centered(|ui| {
        if ui
            .add(theme::accent_button(ui.ctx(), "Get Started"))
            .clicked()
        {
            chosen = Some(Action::Close);
        }
    });
    chosen
}

/// The Video tab: what opens after each shot.
fn video_tab(ui: &mut egui::Ui, look: Look) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let mut chosen = None;
    group(ui, "After Each Shot", |ui| {
        for option in AfterEachShot::ALL {
            if choice(ui, option.label(), look.after_shot == option) {
                chosen = Some(Action::AfterShot(option));
            }
        }
    });
    ui.label(
        egui::RichText::new(
            "Shot videos come from your launch monitor over Wi-Fi or a USB cable.",
        )
        .color(palette.text),
    );
    if look.bluetooth_only {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "Your monitor is on Bluetooth only right now, so no videos arrive yet. \
                 Your choice is saved and starts working once you connect over Wi-Fi or USB.",
            )
            .color(palette.muted),
        );
    }
    ui.add_space(12.0);
    ui.vertical_centered(|ui| {
        if ui
            .add(theme::accent_button(ui.ctx(), "Get Started"))
            .clicked()
        {
            chosen = Some(Action::Close);
        }
    });
    chosen
}

/// A theme button with three small swatches of that theme's own palette.
fn theme_button(
    ui: &mut egui::Ui,
    option: AppTheme,
    selected: bool,
    swatch: &theme::Palette,
) -> bool {
    let clicked = ui
        .horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(36.0, 14.0), egui::Sense::hover());
            let painter = ui.painter();
            let part = rect.width() / 3.0;
            for (i, color) in [swatch.surface, swatch.card, swatch.accent]
                .into_iter()
                .enumerate()
            {
                let cell = egui::Rect::from_min_size(
                    rect.min + egui::vec2(part * i as f32, 0.0),
                    egui::vec2(part, rect.height()),
                );
                painter.rect_filled(cell, 0.0, color);
            }
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.0_f32, swatch.border),
                egui::StrokeKind::Inside,
            );
            choice(ui, option.name(), selected)
        })
        .inner;
    clicked
}

/// The What's New tab: the four feature cards.
fn whats_new(ui: &mut egui::Ui) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let mut chosen = None;
    {
        {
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
        }
    }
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
