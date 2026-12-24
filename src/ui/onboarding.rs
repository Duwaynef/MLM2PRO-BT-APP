//! The 2.0 welcome guide: one short window for people coming from the
//! original app. It names the biggest new things, each with a button that
//! jumps to where it lives. Closing it any way — the close button, Escape,
//! "Get Started" or a jump button — marks it seen (`OnboardedV2`) and saves,
//! so its top-bar button goes away; it never opens by itself, and Help has a
//! button to open it anew.
//! Every colour comes from the theme palette and every shape from the style
//! tokens.

use super::settings::Page;
use super::{theme, ActivePage, AppShell};
use crate::launch_monitor::mlm2pro::ConnectionMode as Mlm2ProMode;
use crate::launch_monitor::mlm2xpro::mode::ConnectionMode as Mlm2xProMode;
use crate::launch_monitor::LaunchMonitorKind;
use crate::settings::{AfterEachShot, AppTheme, DesignStyle, UiLayout};
use eframe::egui;

// The window's three tabs.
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
    Jump(Page),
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
        action: Action::Jump(Page::Appearance),
    },
    Feature {
        title: "Shot Replays & Video Storage",
        text: "Watch your shot videos right in the app, and let it clean up \
               old videos for you if you like.",
        button: "Video Settings",
        action: Action::Jump(Page::Replay),
    },
    Feature {
        title: "Phone & Tablet Companion",
        text: "See your shots and control your simulator from your phone or iPad.",
        button: "Phone & Tablet",
        action: Action::Jump(Page::Phone),
    },
    Feature {
        title: "System Tray & More",
        text: "Optionally minimize or close to the tray, with a quick menu to connect.",
        button: "System Tray",
        action: Action::Jump(Page::General),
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
    if !app.ctx.get_settings().application_settings.onboarded_v2 {
        app.ctx
            .update_settings(|s| s.application_settings.onboarded_v2 = true);
    }
    if let Action::Jump(section) = action {
        let state = app.ctx.snapshot();
        app.goto_page(ActivePage::Settings, &state);
        if app.page == ActivePage::Settings {
            super::settings::show_page(egui_ctx, section);
        }
    }
}

/// Draw the window while it is open.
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
        WINDOW_SIZE,
        WINDOW_MIN_SIZE,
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

/// Default and minimum window size: wide enough that no row clips.
const WINDOW_SIZE: [f32; 2] = [720.0, 620.0];
const WINDOW_MIN_SIZE: [f32; 2] = [620.0, 520.0];
/// Height kept free below the scrolling content for the footer.
const FOOTER_H: f32 = 50.0;

/// A theme colour blended toward another.
fn blend(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    a.lerp_to_gamma(b, t)
}

/// The window's content; the action the user picked, if any.
fn body(ui: &mut egui::Ui, tab: Tab, look: Look) -> Option<Action> {
    let mut chosen = None;
    if let Some(action) = hero(ui, tab) {
        chosen = Some(action);
    }
    ui.add_space(8.0);
    let height = (ui.available_height() - FOOTER_H).max(80.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let action = match tab {
                Tab::WhatsNew => whats_new(ui),
                Tab::LookAndFeel => look_and_feel(ui, look),
                Tab::Video => video_tab(ui, look),
            };
            if action.is_some() {
                chosen = action;
            }
        });
    if let Some(action) = footer(ui, tab) {
        chosen = Some(action);
    }
    chosen
}

/// The accent-tinted top band: "2.0" badge, title, subtitle and the tab bar.
fn hero(ui: &mut egui::Ui, tab: Tab) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let mut chosen = None;
    let sub = match tab {
        Tab::WhatsNew => "Everything you know is still here. These are the biggest new things.",
        Tab::LookAndFeel => "Make it yours. Every choice applies and saves at once.",
        Tab::Video => "Choose what opens after each shot. It saves at once.",
    };
    egui::Frame::new()
        .fill(blend(palette.surface, palette.accent, 0.14))
        .stroke(tokens.card_stroke)
        .corner_radius(tokens.card_radius)
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(46.0, 26.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, tokens.pill_radius.min(13.0), palette.accent);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "2.0",
                    egui::FontId::proportional(15.0),
                    palette.on_accent,
                );
                ui.label(
                    egui::RichText::new("Welcome to MLM2PRO 2.0")
                        .size(24.0)
                        .strong()
                        .color(palette.strong),
                );
            });
            ui.add_space(2.0);
            ui.label(egui::RichText::new(sub).color(palette.muted));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for candidate in Tab::ALL {
                    if theme::pill_tab_button(ui, candidate.label(), candidate == tab, 28.0)
                        .clicked()
                    {
                        chosen = Some(Action::Tab(candidate));
                    }
                }
            });
        });
    chosen
}

/// Back / Next on the left, "Get Started" on the right; always visible.
fn footer(ui: &mut egui::Ui, tab: Tab) -> Option<Action> {
    let mut chosen = None;
    let index = Tab::ALL.iter().position(|t| *t == tab).unwrap_or(0);
    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                index > 0,
                egui::Button::new("Back").min_size(egui::vec2(64.0, 28.0)),
            )
            .clicked()
        {
            chosen = Some(Action::Tab(Tab::ALL[index - 1]));
        }
        if ui
            .add_enabled(
                index + 1 < Tab::ALL.len(),
                egui::Button::new("Next").min_size(egui::vec2(64.0, 28.0)),
            )
            .clicked()
        {
            chosen = Some(Action::Tab(Tab::ALL[index + 1]));
        }
        let rest = (ui.available_width() - 2.0).max(0.0);
        ui.allocate_ui_with_layout(
            egui::vec2(rest, 28.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if ui
                    .add(
                        theme::accent_button(ui.ctx(), "Get Started")
                            .min_size(egui::vec2(120.0, 28.0)),
                    )
                    .clicked()
                {
                    chosen = Some(Action::Close);
                }
            },
        );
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
                .size(16.0)
                .strong()
                .color(palette.strong),
        );
        ui.add_space(6.0);
        add(ui);
    });
    ui.add_space(8.0);
}

/// A grid of clickable tiles filling the width; each tile's rect and response.
fn tiles(
    ui: &mut egui::Ui,
    salt: &str,
    cols: usize,
    count: usize,
    tile_h: f32,
) -> Vec<(egui::Rect, egui::Response)> {
    let gap = 8.0;
    let width = ui.available_width();
    let tile_w = (width - gap * (cols as f32 - 1.0)) / cols as f32;
    let rows = count.div_ceil(cols);
    let total = rows as f32 * tile_h + (rows as f32 - 1.0).max(0.0) * gap;
    let (outer, _) = ui.allocate_exact_size(egui::vec2(width, total), egui::Sense::hover());
    (0..count)
        .map(|i| {
            let (row, col) = (i / cols, i % cols);
            let rect = egui::Rect::from_min_size(
                outer.min + egui::vec2(col as f32 * (tile_w + gap), row as f32 * (tile_h + gap)),
                egui::vec2(tile_w, tile_h),
            );
            let response = ui
                .interact(rect, ui.id().with((salt, i)), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            (rect, response)
        })
        .collect()
}

/// Paint a tile's box: card fill, border (accent ring while selected).
fn tile_box(
    ui: &egui::Ui,
    rect: egui::Rect,
    response: &egui::Response,
    selected: bool,
) -> egui::Painter {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let painter = ui.painter().with_clip_rect(rect.expand(2.0));
    let radius = tokens.card_radius.min(12.0);
    let fill = if response.hovered() {
        blend(tokens.card_fill(&palette), palette.accent, 0.08)
    } else {
        tokens.card_fill(&palette)
    };
    painter.rect_filled(rect, radius, fill);
    let stroke = if selected {
        egui::Stroke::new(2.0_f32, palette.accent)
    } else {
        tokens.card_stroke
    };
    painter.rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
    painter
}

fn label_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    align: egui::Align2,
    text: &str,
    selected: bool,
) {
    let ctx_palette = |c: &egui::Painter| theme::Palette::of(c.ctx());
    let palette = ctx_palette(painter);
    let color = if selected {
        palette.strong
    } else {
        palette.text
    };
    painter.text(pos, align, text, egui::FontId::proportional(13.5), color);
}

/// The Look & Feel tab: brightness, colour scheme, design style and layout.
fn look_and_feel(ui: &mut egui::Ui, look: Look) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let mut chosen = None;
    group(ui, "Design", |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Brightness").color(palette.text));
            for (label, dark) in [("Dark", true), ("Light", false)] {
                if choice(ui, label, look.dark == dark) {
                    chosen = Some(Action::Dark(dark));
                }
            }
        });
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new("Color Scheme")
                .strong()
                .color(palette.strong),
        );
        ui.add_space(2.0);
        for (i, (rect, response)) in tiles(ui, "theme", 5, AppTheme::ALL.len(), 32.0)
            .into_iter()
            .enumerate()
        {
            let option = AppTheme::ALL[i];
            let selected = look.theme == option;
            let swatch = theme::Palette::new(option, look.dark, theme::ContrastLevel::Standard);
            let painter = tile_box(ui, rect, &response, selected);
            let mini = egui::Rect::from_min_size(
                rect.min + egui::vec2(6.0, 6.0),
                egui::vec2(38.0, rect.height() - 12.0),
            );
            painter.rect_filled(mini, 4.0, swatch.surface);
            let inner = mini.shrink(4.0);
            let card = egui::Rect::from_min_size(
                inner.min,
                egui::vec2(inner.width(), inner.height() * 0.55),
            );
            painter.rect_filled(card, 2.0, swatch.card);
            let bar =
                egui::Rect::from_min_max(egui::pos2(inner.min.x, card.max.y + 3.0), inner.max);
            painter.rect_filled(bar, 2.0, swatch.accent);
            painter.rect_stroke(
                mini,
                4.0,
                egui::Stroke::new(1.0_f32, swatch.border),
                egui::StrokeKind::Inside,
            );
            label_text(
                &painter,
                egui::pos2(mini.max.x + 10.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                option.name(),
                selected,
            );
            if response.clicked() {
                chosen = Some(Action::Theme(option));
            }
        }
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Design Style")
                .strong()
                .color(palette.strong),
        );
        ui.add_space(2.0);
        for (i, (rect, response)) in tiles(ui, "style", 3, DesignStyle::ALL.len(), 30.0)
            .into_iter()
            .enumerate()
        {
            let option = DesignStyle::ALL[i];
            let selected = look.style == option;
            let tokens = theme::StyleTokens::new(option, &palette);
            let painter = tile_box(ui, rect, &response, selected);
            let mini = egui::Rect::from_min_size(
                rect.min + egui::vec2(6.0, 6.0),
                egui::vec2(30.0, rect.height() - 12.0),
            );
            painter.rect_filled(
                mini,
                tokens.card_radius.min(12.0) * 0.7,
                tokens.card_fill(&palette),
            );
            painter.rect_stroke(
                mini,
                tokens.card_radius.min(12.0) * 0.7,
                egui::Stroke::new(tokens.card_stroke.width.max(1.0) * 1.2, palette.accent),
                egui::StrokeKind::Inside,
            );
            label_text(
                &painter,
                egui::pos2(mini.max.x + 10.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                option.label(),
                selected,
            );
            if response.clicked() {
                chosen = Some(Action::Style(option));
            }
        }
    });
    group(ui, "Layout", |ui| {
        for (i, (rect, response)) in tiles(ui, "layout", 4, UiLayout::ALL.len(), 72.0)
            .into_iter()
            .enumerate()
        {
            let option = UiLayout::ALL[i];
            let selected = look.layout == option;
            let painter = tile_box(ui, rect, &response, selected);
            let thumb = egui::Rect::from_min_max(
                rect.min + egui::vec2(8.0, 8.0),
                egui::pos2(rect.max.x - 8.0, rect.max.y - 21.0),
            );
            layout_wireframe(&painter, thumb, option, &palette);
            label_text(
                &painter,
                egui::pos2(rect.center().x, rect.max.y - 11.0),
                egui::Align2::CENTER_CENTER,
                option.label(),
                selected,
            );
            if response.clicked() {
                chosen = Some(Action::Layout(option));
            }
        }
    });
    chosen
}

/// A small block: filled, with a hairline border.
fn block(painter: &egui::Painter, rect: egui::Rect, fill: egui::Color32, border: egui::Color32) {
    painter.rect_filled(rect, 2.0, fill);
    painter.rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(0.8_f32, border),
        egui::StrokeKind::Inside,
    );
}

/// A wireframe of one layout's real structure inside `thumb`.
fn layout_wireframe(
    painter: &egui::Painter,
    thumb: egui::Rect,
    layout: UiLayout,
    palette: &theme::Palette,
) {
    let page = palette.surface;
    let panel = palette.panel;
    let card = palette.card;
    let line = palette.border;
    let accent = palette.accent;
    painter.rect_filled(thumb, 3.0, page);
    painter.rect_stroke(
        thumb,
        3.0,
        egui::Stroke::new(1.0_f32, line),
        egui::StrokeKind::Inside,
    );
    let area = thumb.shrink(4.0);
    let at = |x: f32, y: f32, w: f32, h: f32| {
        egui::Rect::from_min_size(
            area.min + egui::vec2(area.width() * x, area.height() * y),
            egui::vec2(area.width() * w, area.height() * h),
        )
    };
    match layout {
        UiLayout::Classic => {
            block(painter, at(0.0, 0.0, 1.0, 0.16), panel, line);
            block(painter, at(0.0, 0.22, 1.0, 0.24), card, line);
            block(painter, at(0.0, 0.52, 1.0, 0.24), card, line);
            block(painter, at(0.0, 0.82, 1.0, 0.18), card, line);
        }
        UiLayout::Cockpit => {
            block(painter, at(0.0, 0.0, 0.16, 1.0), panel, line);
            block(painter, at(0.0, 0.0, 0.16, 0.2), accent, line);
            block(painter, at(0.2, 0.0, 0.38, 1.0), card, line);
            block(painter, at(0.62, 0.0, 0.38, 1.0), card, line);
        }
        UiLayout::Canvas => {
            block(painter, at(0.0, 0.0, 0.49, 0.38), card, line);
            block(painter, at(0.51, 0.0, 0.49, 0.38), card, line);
            block(painter, at(0.0, 0.42, 0.49, 0.38), card, line);
            block(painter, at(0.51, 0.42, 0.49, 0.38), card, line);
            block(painter, at(0.25, 0.86, 0.5, 0.14), accent, line);
        }
        UiLayout::RangeHud => {
            block(painter, at(0.0, 0.0, 1.0, 0.1), panel, line);
            block(painter, at(0.0, 0.15, 0.82, 0.85), card, line);
            block(painter, at(0.3, 0.4, 0.22, 0.3), accent, line);
            block(painter, at(0.86, 0.15, 0.14, 0.85), panel, line);
        }
    }
}

/// The Video tab: three picture cards for what opens after each shot.
fn video_tab(ui: &mut egui::Ui, look: Look) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let mut chosen = None;
    group(ui, "After Each Shot", |ui| {
        for (i, (rect, response)) in tiles(ui, "after", 3, AfterEachShot::ALL.len(), 150.0)
            .into_iter()
            .enumerate()
        {
            let option = AfterEachShot::ALL[i];
            let selected = look.after_shot == option;
            let painter = tile_box(ui, rect, &response, selected);
            let thumb = egui::Rect::from_min_max(
                rect.min + egui::vec2(10.0, 10.0),
                egui::pos2(rect.max.x - 10.0, rect.max.y - 36.0),
            );
            video_wireframe(&painter, thumb, option, &palette);
            label_text(
                &painter,
                egui::pos2(rect.center().x, rect.max.y - 18.0),
                egui::Align2::CENTER_CENTER,
                option.label(),
                selected,
            );
            if response.clicked() {
                chosen = Some(Action::AfterShot(option));
            }
        }
    });
    egui::Frame::new()
        .fill(blend(palette.surface, palette.accent, 0.12))
        .stroke(tokens.card_stroke)
        .corner_radius(tokens.card_radius)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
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
        });
    chosen
}

fn play_glyph(painter: &egui::Painter, center: egui::Pos2, size: f32, color: egui::Color32) {
    painter.add(egui::Shape::convex_polygon(
        vec![
            center + egui::vec2(-size * 0.4, -size * 0.5),
            center + egui::vec2(-size * 0.4, size * 0.5),
            center + egui::vec2(size * 0.55, 0.0),
        ],
        color,
        egui::Stroke::NONE,
    ));
}

/// A mini window drawing of one "after each shot" choice.
fn video_wireframe(
    painter: &egui::Painter,
    thumb: egui::Rect,
    choice: AfterEachShot,
    palette: &theme::Palette,
) {
    let line = palette.border;
    painter.rect_filled(thumb, 4.0, palette.surface);
    painter.rect_stroke(
        thumb,
        4.0,
        egui::Stroke::new(1.0_f32, line),
        egui::StrokeKind::Inside,
    );
    let area = thumb.shrink(5.0);
    let at = |x: f32, y: f32, w: f32, h: f32| {
        egui::Rect::from_min_size(
            area.min + egui::vec2(area.width() * x, area.height() * y),
            egui::vec2(area.width() * w, area.height() * h),
        )
    };
    block(painter, at(0.0, 0.0, 1.0, 0.14), palette.panel, line);
    match choice {
        AfterEachShot::Popup => {
            block(painter, at(0.0, 0.2, 0.55, 0.8), palette.card, line);
            let pop = at(0.38, 0.38, 0.58, 0.58);
            painter.rect_filled(pop.translate(egui::vec2(2.0, 2.0)), 3.0, palette.border);
            block(painter, pop, palette.panel, palette.accent);
            play_glyph(painter, pop.center(), 14.0, palette.accent);
        }
        AfterEachShot::ReplayWindow => {
            let left = at(0.0, 0.2, 0.49, 0.58);
            let right = at(0.51, 0.2, 0.49, 0.58);
            for pane in [left, right] {
                block(painter, pane, palette.card, line);
                play_glyph(painter, pane.center(), 11.0, palette.accent);
            }
            block(painter, at(0.0, 0.84, 1.0, 0.16), palette.panel, line);
            painter.rect_filled(at(0.02, 0.89, 0.4, 0.06), 2.0, palette.accent);
        }
        AfterEachShot::DontShow => {
            for (i, w) in [0.9_f32, 0.7, 0.8, 0.6].into_iter().enumerate() {
                let row = at(0.0, 0.22 + 0.2 * i as f32, w, 0.13);
                block(painter, row, palette.card, line);
                painter.rect_filled(
                    egui::Rect::from_min_size(
                        row.min + egui::vec2(4.0, 3.0),
                        egui::vec2(row.width() * 0.3, (row.height() - 6.0).max(2.0)),
                    ),
                    1.0,
                    palette.muted,
                );
            }
        }
    }
}

/// Paint one feature's icon inside a 36x36 theme-tinted box.
fn feature_icon(ui: &mut egui::Ui, index: usize) {
    let palette = theme::Palette::of(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 9.0, blend(palette.card, palette.accent, 0.22));
    let c = rect.center();
    let stroke = egui::Stroke::new(1.8_f32, palette.accent);
    match index {
        // Palette / layout: a window with a sidebar and two cards.
        0 => {
            let r = egui::Rect::from_center_size(c, egui::vec2(22.0, 18.0));
            painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    r.left_top() + egui::vec2(7.0, 0.0),
                    r.left_bottom() + egui::vec2(7.0, 0.0),
                ],
                stroke,
            );
            painter.circle_filled(c + egui::vec2(3.0, -3.0), 2.5, palette.accent);
            painter.circle_filled(c + egui::vec2(3.0, 3.5), 2.5, palette.accent);
            painter.circle_filled(c + egui::vec2(8.0, 0.5), 2.0, palette.accent);
        }
        // Play / replay: a rounded screen with a play triangle.
        1 => {
            let r = egui::Rect::from_center_size(c, egui::vec2(22.0, 17.0));
            painter.rect_stroke(r, 4.0, stroke, egui::StrokeKind::Inside);
            play_glyph(painter, c, 9.0, palette.accent);
        }
        // Phone / remote.
        2 => {
            let r = egui::Rect::from_center_size(c, egui::vec2(13.0, 22.0));
            painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Inside);
            painter.circle_filled(c + egui::vec2(0.0, 7.0), 1.4, palette.accent);
            painter.line_segment(
                [c + egui::vec2(-2.5, -8.0), c + egui::vec2(2.5, -8.0)],
                stroke,
            );
        }
        // Tray / window: a window with a bar of dots along the bottom.
        _ => {
            let r = egui::Rect::from_center_size(c, egui::vec2(23.0, 18.0));
            painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    r.left_bottom() + egui::vec2(0.0, -5.0),
                    r.right_bottom() + egui::vec2(0.0, -5.0),
                ],
                stroke,
            );
            for dx in [-6.0_f32, 0.0, 6.0] {
                painter.circle_filled(c + egui::vec2(dx, 5.0), 1.3, palette.accent);
            }
        }
    }
}

/// The What's New tab: the four feature cards in a 2x2 grid.
fn whats_new(ui: &mut egui::Ui) -> Option<Action> {
    let palette = theme::Palette::of(ui.ctx());
    let tokens = theme::StyleTokens::of(ui.ctx());
    let mut chosen = None;
    let gap = 10.0;
    let col_w = ((ui.available_width() - gap) / 2.0).floor();
    let card_h = 168.0;
    let frame = tokens.card_frame(&palette);
    let inset = frame.total_margin().sum();
    for (chunk, pair) in FEATURES.chunks(2).enumerate() {
        let first = chunk * 2;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (offset, feature) in pair.iter().enumerate() {
                ui.allocate_ui_with_layout(
                    egui::vec2(col_w, card_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_width(col_w);
                        ui.set_max_width(col_w);
                        frame.show(ui, |ui| {
                            ui.set_width(col_w - inset.x);
                            ui.set_height(card_h - inset.y);
                            ui.horizontal(|ui| {
                                feature_icon(ui, first + offset);
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(feature.title)
                                            .size(15.0)
                                            .strong()
                                            .color(palette.strong),
                                    )
                                    .wrap(),
                                );
                            });
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(feature.text).color(palette.text),
                                )
                                .wrap(),
                            );
                            ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                                if ui.add(egui::Button::new(feature.button)).clicked() {
                                    chosen = Some(feature.action);
                                }
                            });
                        });
                    },
                );
            }
        });
        ui.add_space(gap);
    }
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new("You can open this guide again from Help.")
                .small()
                .color(palette.muted),
        );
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
                Action::Jump(Page::Appearance),
                Action::Jump(Page::Replay),
                Action::Jump(Page::Phone),
                Action::Jump(Page::General),
            ]
        );
        assert_eq!(FEATURES[3].button, "System Tray");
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

    #[test]
    fn look_and_feel_fits_the_default_window() {
        let ctx = egui::Context::default();
        let look = Look {
            dark: true,
            theme: AppTheme::ALL[0],
            style: DesignStyle::ALL[0],
            layout: UiLayout::ALL[0],
            after_shot: AfterEachShot::of(&AppSettings::default().video),
            bluetooth_only: false,
        };
        let mut content = 0.0;
        let mut room = 0.0;
        for _ in 0..2 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(WINDOW_SIZE[0], WINDOW_SIZE[1]),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        hero(ui, Tab::LookAndFeel);
                        ui.add_space(8.0);
                        room = ui.available_height() - FOOTER_H;
                        let top = ui.cursor().min.y;
                        look_and_feel(ui, look);
                        content = ui.cursor().min.y - top;
                    });
                },
            );
        }
        assert!(content <= room, "content {content} > room {room}");
    }
}
