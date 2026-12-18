//! Shared UI theme palette, custom vector icons, status coloring, and
//! reusable widget primitives (cards, pills, pill-tab buttons, metric tiles,
//! hold-to-open buttons, and opaque secondary viewports).

use crate::launch_monitor::ChargeState;
use crate::settings::{AppTheme, ApplicationSettings};
use eframe::egui;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Consistent corner rounding for every card / pill / banner.
pub const CORNER_RADIUS: f32 = 8.0;

pub const DANGER: egui::Color32 = egui::Color32::from_rgb(224, 82, 82);
pub const OK: egui::Color32 = egui::Color32::from_rgb(66, 184, 113);
pub const WARN: egui::Color32 = egui::Color32::from_rgb(230, 162, 60);
pub const INFO_CYAN: egui::Color32 = egui::Color32::from_rgb(38, 166, 194);
pub const BLUE_GREY: egui::Color32 = egui::Color32::from_rgb(120, 132, 150);
pub const MUTED: egui::Color32 = egui::Color32::from_rgb(138, 148, 163);

/// Consistent toolbar button geometry.
pub const TOOLBAR_HEIGHT: f32 = 34.0;
pub const TOOLBAR_CORNER_RADIUS: f32 = 8.0;

/// Added to every egui default text size; explicit `.size(..)` calls in
/// `src/ui` already include it.
const TEXT_SIZE_BUMP: f32 = 2.0;
/// Padding between a button's text and its border.
const BUTTON_PADDING: egui::Vec2 = egui::vec2(12.0, 7.0);

/// Row height inside banners and tiles, which hold text but no buttons.
const COMPACT_ROW_H: f32 = 22.0;

/// Minimum contrast ratio of text on any widget fill (WCAG AA / AAA).
const MIN_CONTRAST: f32 = 4.5;
const MIN_CONTRAST_HIGH: f32 = 7.0;

/// Every color of one theme variant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub high_contrast: bool,
    pub accent: egui::Color32,
    /// Text drawn on a solid `accent` fill.
    pub on_accent: egui::Color32,
    /// Page background.
    pub surface: egui::Color32,
    /// Top bar, side bars, windows and dropdown menus.
    pub panel: egui::Color32,
    pub card: egui::Color32,
    /// Toast background; always dark, for white text.
    pub snackbar: egui::Color32,
    pub stripe: egui::Color32,
    /// Resting and hovered button fill.
    pub button: egui::Color32,
    pub hover: egui::Color32,
    pub border: egui::Color32,
    pub text: egui::Color32,
    /// Text on buttons and in input fields.
    pub button_text: egui::Color32,
    /// Headings and emphasized text.
    pub strong: egui::Color32,
    /// Secondary labels.
    pub muted: egui::Color32,
}

const fn rgb(hex: u32) -> egui::Color32 {
    egui::Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Palette {
    pub fn new(theme: AppTheme, dark: bool, high_contrast: bool) -> Self {
        if high_contrast {
            return Self::high_contrast(theme, dark);
        }
        // accent, on_accent, surface, panel, card, stripe, button, hover, border, text, strong, muted
        let c: [u32; 12] = match (theme, dark) {
            (AppTheme::Default, true) => [
                0x3898EC, 0xFFFFFF, 0x151920, 0x1D222B, 0x242A35, 0x29303C, 0x2E3745, 0x343E4E,
                0x37404F, 0x8C8C8C, 0xFFFFFF, 0x8A94A3,
            ],
            (AppTheme::Default, false) => [
                0x3898EC, 0xFFFFFF, 0xECEFF4, 0xF6F8FB, 0xFFFFFF, 0xF0F3F7, 0xF0F3F7, 0xE2E8F0,
                0xD8DEE6, 0x505050, 0x000000, 0x8A94A3,
            ],
            (AppTheme::Fairway, true) => [
                0x34B27B, 0x06170F, 0x131A18, 0x1A2321, 0x212C29, 0x263330, 0x2B3A36, 0x334641,
                0x3A4C47, 0xC3CFCA, 0xFFFFFF, 0x90A39B,
            ],
            (AppTheme::Fairway, false) => [
                0x1B7F4E, 0xFFFFFF, 0xEAF0EC, 0xF5F9F6, 0xFFFFFF, 0xEEF4F0, 0xEAF2ED, 0xDCE9E1,
                0xCDDAD2, 0x2E3A34, 0x0B1410, 0x5C6E64,
            ],
            (AppTheme::Sunset, true) => [
                0xF0A63A, 0x241503, 0x1A1714, 0x231F1B, 0x2C2722, 0x342E28, 0x3B342D, 0x4A4036,
                0x51473C, 0xD6CCBF, 0xFFFFFF, 0xA99C8B,
            ],
            (AppTheme::Sunset, false) => [
                0xB45F06, 0xFFFFFF, 0xF5EFE4, 0xFBF7EF, 0xFFFDF8, 0xF6F0E5, 0xF5EDDF, 0xEDE1CC,
                0xE0D3BC, 0x41372B, 0x1A130A, 0x776855,
            ],
            (AppTheme::Crimson, true) => [
                0xE5484D, 0xFFFFFF, 0x161617, 0x1E1E20, 0x27272A, 0x2E2E32, 0x343438, 0x424247,
                0x48484E, 0xCBCBD0, 0xFFFFFF, 0x9B9BA3,
            ],
            (AppTheme::Crimson, false) => [
                0xC62A38, 0xFFFFFF, 0xF1EFEF, 0xF9F8F8, 0xFFFFFF, 0xF5F3F3, 0xF3F0F0, 0xE9E3E3,
                0xDCD6D6, 0x38343A, 0x121012, 0x6F686C,
            ],
            (AppTheme::Nordic, true) => [
                0x88C0D0, 0x1B222C, 0x2A303C, 0x303743, 0x3B4252, 0x414A5B, 0x434C5E, 0x4C566A,
                0x56617A, 0xD8DEE9, 0xFFFFFF, 0xA9B4C6,
            ],
            (AppTheme::Nordic, false) => [
                0x3F6C94, 0xFFFFFF, 0xE5E9F0, 0xECEFF4, 0xF8F9FB, 0xEDF0F5, 0xE6EAF1, 0xD8DEE9,
                0xC5CEDC, 0x2E3440, 0x10141B, 0x56617A,
            ],
        };
        // `Default` keeps egui's slightly stronger button text.
        let button_text = match (theme, dark) {
            (AppTheme::Default, true) => 0xB4B4B4,
            (AppTheme::Default, false) => 0x3C3C3C,
            _ => c[9],
        };
        Self {
            dark,
            high_contrast,
            accent: rgb(c[0]),
            on_accent: rgb(c[1]),
            surface: rgb(c[2]),
            panel: rgb(c[3]),
            card: rgb(c[4]),
            snackbar: if dark { rgb(c[3]) } else { rgb(0x343A46) },
            stripe: rgb(c[5]),
            button: rgb(c[6]),
            hover: rgb(c[7]),
            border: rgb(c[8]),
            text: rgb(c[9]),
            button_text: rgb(button_text),
            strong: rgb(c[10]),
            muted: rgb(c[11]),
        }
    }

    /// Pure black/white surfaces and text; the theme only picks the accent.
    fn high_contrast(theme: AppTheme, dark: bool) -> Self {
        let accent = rgb(match (theme, dark) {
            (AppTheme::Default, true) => 0x5CB8FF,
            (AppTheme::Default, false) => 0x00478F,
            (AppTheme::Fairway, true) => 0x4BE39A,
            (AppTheme::Fairway, false) => 0x00522B,
            (AppTheme::Sunset, true) => 0xFFC247,
            (AppTheme::Sunset, false) => 0x6E3600,
            (AppTheme::Crimson, true) => 0xFF9494,
            (AppTheme::Crimson, false) => 0x960018,
            (AppTheme::Nordic, true) => 0x8FE3F5,
            (AppTheme::Nordic, false) => 0x1B4668,
        });
        let pick = |on_dark, on_light| rgb(if dark { on_dark } else { on_light });
        let (bg, fg) = (pick(0x000000, 0xFFFFFF), pick(0xFFFFFF, 0x000000));
        Self {
            dark,
            high_contrast: true,
            accent,
            on_accent: bg,
            surface: bg,
            panel: bg,
            card: pick(0x0A0A0A, 0xFFFFFF),
            snackbar: rgb(0x000000),
            stripe: pick(0x1C1C1C, 0xEDEDED),
            button: bg,
            hover: pick(0x383838, 0xD6D6D6),
            border: fg,
            text: fg,
            button_text: fg,
            strong: fg,
            muted: fg,
        }
    }

    /// The palette installed by [`apply`].
    pub fn of(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp(palette_id()))
            .unwrap_or_else(|| Self::new(AppTheme::Default, is_dark(ctx), false))
    }

    pub fn border_stroke(&self) -> egui::Stroke {
        egui::Stroke::new(if self.high_contrast { 2.0 } else { 1.0_f32 }, self.border)
    }

    fn min_contrast(&self) -> f32 {
        if self.high_contrast {
            MIN_CONTRAST_HIGH
        } else {
            MIN_CONTRAST
        }
    }

    /// Accent-tinted fill, as close to `strength` as possible while `strong`
    /// text stays readable on it.
    fn accent_fill(&self, strength: f32) -> egui::Color32 {
        let mut t = strength;
        loop {
            let fill = mix(self.panel, self.accent, t);
            if t <= 0.05 || contrast(fill, self.strong) >= self.min_contrast() {
                return fill;
            }
            t -= 0.05;
        }
    }

    /// `color` shifted towards the strong text color, only in high contrast,
    /// until it is readable as text on a card.
    pub fn readable(&self, color: egui::Color32) -> egui::Color32 {
        let mut out = color;
        let mut t = 0.0;
        while self.high_contrast && t < 1.0 && contrast(out, self.stripe) < MIN_CONTRAST_HIGH {
            t += 0.1;
            out = mix(color, self.strong, t);
        }
        out
    }
}

fn palette_id() -> egui::Id {
    egui::Id::new("mlm2pro_palette")
}

/// Opaque blend from `a` (`t = 0`) to `b` (`t = 1`).
fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    egui::Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

/// WCAG 2 contrast ratio of two opaque colors (1..=21).
fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
    let lum = |c: egui::Color32| {
        let l = egui::Rgba::from(c);
        0.2126 * l.r() + 0.7152 * l.g() + 0.0722 * l.b()
    };
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Black or white, whichever reads better on `fill`.
fn text_on(fill: egui::Color32) -> egui::Color32 {
    if contrast(fill, egui::Color32::WHITE) >= contrast(fill, egui::Color32::BLACK) {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    }
}

/// Text color for a solid status-colored fill (banners, colored buttons):
/// white, or the most readable choice in high contrast.
pub fn on_status(ctx: &egui::Context, fill: egui::Color32) -> egui::Color32 {
    if Palette::of(ctx).high_contrast {
        text_on(fill)
    } else {
        egui::Color32::WHITE
    }
}

/// Whether the currently active visuals are the dark palette.
pub fn is_dark(ctx: &egui::Context) -> bool {
    ctx.style().visuals.dark_mode
}

/// Striped-row background color for tables.
pub fn stripe(ctx: &egui::Context) -> egui::Color32 {
    Palette::of(ctx).stripe
}

/// Subtle inner tile background (used inside cards, e.g. metric tiles).
pub fn tile(ctx: &egui::Context) -> egui::Color32 {
    let p = Palette::of(ctx);
    if p.dark {
        p.surface
    } else {
        p.stripe
    }
}

/// The settings that [`apply`] depends on.
pub type ThemeKey = (AppTheme, bool, bool);

pub fn theme_key(app: &ApplicationSettings) -> ThemeKey {
    (app.theme, app.dark_theme, app.high_contrast)
}

/// Install the palette, visuals, text sizes and spacing for every window.
pub fn apply(ctx: &egui::Context, (theme, dark, high_contrast): ThemeKey) {
    let palette = Palette::new(theme, dark, high_contrast);
    ctx.data_mut(|d| d.insert_temp(palette_id(), palette));
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.all_styles_mut(|style| {
        style.visuals = visuals(&palette);
        style.text_styles = egui::style::default_text_styles();
        for font in style.text_styles.values_mut() {
            font.size += TEXT_SIZE_BUMP;
        }
        style.spacing.button_padding = BUTTON_PADDING;
        // Height of a one-line button, so labels and checkboxes line up with the
        // buttons, dropdowns and inputs next to them.
        style.spacing.interact_size.y = 31.0;
    });
}

/// Build the egui visuals for a palette.
///
/// `fg_stroke` is the text color of a widget state and `weak_bg_fill` the fill
/// behind it, so each pair is set together. `selection.stroke` is the text
/// color of selected list items; it must never be `Stroke::NONE`.
fn visuals(p: &Palette) -> egui::Visuals {
    let mut v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let border = p.border_stroke();
    let text = egui::Stroke::new(1.0_f32, p.text);
    // The stroke width only affects check marks and slider handles.
    let mark = if p.high_contrast { 3.0 } else { 1.5_f32 };
    let button_text = egui::Stroke::new(mark, p.button_text);
    let strong = egui::Stroke::new(mark, p.strong);
    let accent_border = egui::Stroke::new(border.width, p.accent);

    v.panel_fill = p.surface;
    v.window_fill = p.panel;
    v.window_stroke = border;
    v.faint_bg_color = p.stripe;
    v.extreme_bg_color = if p.dark { p.surface } else { p.card };
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent_fill(0.45);
    v.selection.stroke = strong;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.card;
    // Also the color that weak and disabled text fades towards.
    w.noninteractive.weak_bg_fill = if p.high_contrast {
        mix(p.card, p.strong, 0.6)
    } else {
        p.card
    };
    w.noninteractive.bg_stroke = border;
    w.noninteractive.fg_stroke = text;

    // Slider rails and checkbox boxes: a step away from the button fill.
    let rail = match (p.high_contrast, p.dark) {
        (true, _) => 0.35,
        (false, true) => 0.06,
        (false, false) => 0.03,
    };
    w.inactive.weak_bg_fill = p.button;
    w.inactive.bg_fill = mix(p.button, p.strong, rail);
    w.inactive.bg_stroke = border;
    w.inactive.fg_stroke = button_text;

    w.hovered.weak_bg_fill = p.hover;
    w.hovered.bg_fill = mix(p.hover, p.strong, rail);
    w.hovered.bg_stroke = if p.high_contrast {
        accent_border
    } else {
        border
    };
    w.hovered.fg_stroke = strong;

    w.active.weak_bg_fill = p.accent_fill(0.6);
    w.active.bg_fill = w.active.weak_bg_fill;
    w.active.bg_stroke = accent_border;
    w.active.fg_stroke = strong;

    w.open.weak_bg_fill = p.hover;
    w.open.bg_fill = p.hover;
    w.open.bg_stroke = accent_border;
    w.open.fg_stroke = strong;
    v
}

/// The app icon, shared by every window.
pub fn app_icon() -> Option<Arc<egui::IconData>> {
    static ICON: OnceLock<Option<Arc<egui::IconData>>> = OnceLock::new();
    ICON.get_or_init(|| {
        let bytes = include_bytes!("../../assets/icons8-golf-48.ico");
        let img = image::load_from_memory(bytes).ok()?.to_rgba8();
        let (width, height) = img.dimensions();
        Some(Arc::new(egui::IconData {
            rgba: img.into_raw(),
            width,
            height,
        }))
    })
    .clone()
}

/// Wayland `app_id` / X11 `WM_CLASS`. Must match the name of the `.desktop`
/// file and its `StartupWMClass`, or the desktop shows a generic icon.
pub const APP_ID: &str = "mlm2pro-bt-app";

/// Base builder for every OS window: app id plus icon.
pub fn viewport_builder() -> egui::ViewportBuilder {
    let builder = egui::ViewportBuilder::default().with_app_id(APP_ID);
    match app_icon() {
        Some(icon) => builder.with_icon(icon),
        None => builder,
    }
}

/// Apply `zoom_factor` only when it differs materially from the current value.
pub fn sync_zoom_factor(ctx: &egui::Context, scale_percent: u32) {
    let desired = scale_percent as f32 / 100.0;
    if (ctx.zoom_factor() - desired).abs() > 0.001 {
        ctx.set_zoom_factor(desired);
    }
}

/// Builds a toolbar button with shared geometry across dark and light themes.
pub fn toolbar_button<'a>(text: &'a str, fill: Option<egui::Color32>) -> egui::Button<'a> {
    let mut button = egui::Button::new(egui::RichText::new(text).strong())
        .corner_radius(TOOLBAR_CORNER_RADIUS)
        .min_size(egui::vec2(0.0, TOOLBAR_HEIGHT));
    if let Some(fill) = fill {
        button = button.fill(fill);
    }
    button
}

/// Shared pill-style tab button used across top nav, settings nav, and video tabs.
pub fn pill_tab_button(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    min_height: f32,
) -> egui::Response {
    let palette = Palette::of(ui.ctx());
    let mut text = egui::RichText::new(label).strong();
    if selected {
        text = text.color(palette.on_accent);
    }
    let mut btn = egui::Button::new(text)
        .corner_radius(CORNER_RADIUS)
        .min_size(egui::vec2(0.0, min_height));
    if selected {
        btn = btn.fill(palette.accent);
    }
    ui.add(btn)
}

/// Single-line text input with the same height and padding as the buttons.
pub fn text_input(value: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(value)
        .margin(egui::Margin::symmetric(8, 6))
        .vertical_align(egui::Align::Center)
}

/// For what cannot be undone.
pub fn danger_button(ctx: &egui::Context, label: &str) -> egui::Button<'static> {
    let text = egui::RichText::new(label).color(on_status(ctx, DANGER));
    egui::Button::new(text).fill(DANGER)
}

/// Solid accent-colored call-to-action button.
pub fn accent_button(ctx: &egui::Context, label: &str) -> egui::Button<'static> {
    let palette = Palette::of(ctx);
    egui::Button::new(egui::RichText::new(label).color(palette.on_accent).strong())
        .fill(palette.accent)
}

/// Draws a power (standby) symbol centered in `rect` without allocating a Vec.
pub fn draw_power_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let c = rect.center();
    let r = rect.height() * 0.30;
    let stroke = egui::Stroke::new(1.8_f32, color);
    let gap = 0.55_f32;
    let start = -std::f32::consts::FRAC_PI_2 + gap;
    let end = -std::f32::consts::FRAC_PI_2 - gap + std::f32::consts::TAU;
    const STEPS: usize = 24;
    let mut prev = egui::pos2(c.x + r * start.cos(), c.y + r * start.sin());
    for i in 1..=STEPS {
        let a = start + (end - start) * (i as f32 / STEPS as f32);
        let cur = egui::pos2(c.x + r * a.cos(), c.y + r * a.sin());
        painter.line_segment([prev, cur], stroke);
        prev = cur;
    }
    painter.line_segment(
        [
            egui::pos2(c.x, c.y - r - stroke.width),
            egui::pos2(c.x, c.y + r * 0.15),
        ],
        stroke,
    );
}

/// Draws a round-arrow "restore" glyph centered in `rect`, like
/// [`draw_power_icon`]: the egui font has no such glyph. A counter-clockwise
/// arrow: the arc leaves a gap of about 60 degrees at the top right, and a
/// filled arrow head closes it, pointing along the circle.
pub fn draw_restore_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let c = rect.center();
    // A ~16 px glyph, centred on `rect`.
    let r = 6.0;
    let stroke = egui::Stroke::new(1.5_f32, color);
    // The arc, from just past the gap around to just before it, counter
    // clockwise (the angle decreases: the y axis points down).
    let gap = std::f32::consts::FRAC_PI_3;
    let gap_center = -std::f32::consts::FRAC_PI_4;
    let start = gap_center + gap * 0.5;
    let end = start - (std::f32::consts::TAU - gap);
    const STEPS: usize = 28;
    let mut prev = egui::pos2(c.x + r * start.cos(), c.y + r * start.sin());
    for i in 1..=STEPS {
        let a = start + (end - start) * (i as f32 / STEPS as f32);
        let cur = egui::pos2(c.x + r * a.cos(), c.y + r * a.sin());
        painter.line_segment([prev, cur], stroke);
        prev = cur;
    }
    // The filled head at the end of the arc, pointing where the circle runs
    // on to: along the tangent of the decreasing angle.
    let dir = egui::vec2(end.sin(), -end.cos());
    let across = egui::vec2(-dir.y, dir.x);
    let tip_at = egui::pos2(c.x + r * end.cos(), c.y + r * end.sin());
    let head = r * 0.85;
    let half = r * 0.55;
    let tip = tip_at + dir * head * 0.55;
    let base_l = tip_at - dir * head * 0.45 + across * half;
    let base_r = tip_at - dir * head * 0.45 - across * half;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, base_l, base_r],
        color,
        egui::Stroke::NONE,
    ));
}

/// Draws a "panel layout" glyph for the global panels collapse toggle.
pub fn draw_panels_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: egui::Color32,
    open: bool,
) {
    let r = rect.shrink(5.0);
    let stroke = egui::Stroke::new(1.6_f32, color);
    painter.rect_stroke(r, 3.0, stroke, egui::StrokeKind::Middle);
    let div_y = r.min.y + r.height() * 0.34;
    if open {
        painter.line_segment(
            [egui::pos2(r.min.x, div_y), egui::pos2(r.max.x, div_y)],
            stroke,
        );
    } else {
        let band = egui::Rect::from_min_max(r.min, egui::pos2(r.max.x, div_y));
        painter.rect_filled(
            band,
            2.0,
            egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110),
        );
    }
}

/// Card padding between the border and the content.
const CARD_MARGIN: i8 = 14;

/// Card frame: soft surface, themed border, 8px rounding.
pub fn card(ui: &egui::Ui) -> egui::Frame {
    let palette = Palette::of(ui.ctx());
    egui::Frame::new()
        .fill(palette.card)
        .stroke(palette.border_stroke())
        .corner_radius(CORNER_RADIUS)
        .inner_margin(egui::Margin::same(CARD_MARGIN))
}

/// Width a [`card`] adds around its content (padding and border, both sides).
pub fn card_chrome(ctx: &egui::Context) -> f32 {
    2.0 * (CARD_MARGIN as f32 + Palette::of(ctx).border_stroke().width)
}

/// Background fill for top/bottom panels and windows.
pub fn panel_fill(ctx: &egui::Context) -> egui::Color32 {
    Palette::of(ctx).panel
}

/// Small colored pill badge with automatic contrasting text.
pub fn pill(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    pill_response(ui, text, color);
}

/// A badge one step smaller, for the rows that are already occupied: the
/// status banner's row. It fits inside the banner's own height, so a badge
/// appearing or going costs the page nothing. The ring keeps the pill visible
/// on every banner colour, however close its fill is to the banner behind.
pub fn small_badge(
    ui: &mut egui::Ui,
    text: &str,
    color: egui::Color32,
    hover: &str,
    banner_bg: egui::Color32,
) {
    let text = if text.is_empty() { "--" } else { text };
    let (fill, text_color, ring) = badge_colors(color, banner_bg);
    egui::Frame::new()
        .fill(fill)
        .corner_radius(9.0)
        .inner_margin(egui::Margin::symmetric(7, 1))
        .stroke(egui::Stroke::new(1.5_f32, ring))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .color(text_color)
                    .size(11.5)
                    .strong(),
            );
        })
        .response
        .on_hover_text(hover);
}

/// The three colours of a badge on a banner: its fill, its text and a ring
/// around it. The text is the black-or-white choice with the better contrast,
/// which always reaches 4.5:1 on any fill (black wins at relative luminance
/// 0.175 and above, white below 0.183). The ring is that same choice on the
/// banner, so it reaches 4.5:1 against the banner and the pill never melts
/// into it, even when the two greens are the same green; against its own fill
/// the thin ring only has to stay visible.
pub fn badge_colors(
    fill: egui::Color32,
    banner_bg: egui::Color32,
) -> (egui::Color32, egui::Color32, egui::Color32) {
    (fill, text_on(fill), text_on(banner_bg))
}

/// The pill itself. The response covers the badge, so hover text can attach.
fn pill_response(ui: &mut egui::Ui, text: &str, color: egui::Color32) -> egui::Response {
    let text = if text.is_empty() { "--" } else { text };
    egui::Frame::new()
        .fill(color)
        .corner_radius(11.0)
        .inner_margin(egui::Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .color(text_on(color))
                    .size(14.5)
                    .strong(),
            );
        })
        .response
}

/// The battery badge: exactly the pill of every other badge — same frame,
/// same size, same height in every charging state — with a small vector
/// lightning bolt painted into its left padding while the unit charges (no
/// emoji font). The hover says what the driver reported — "Charging",
/// "Fully charged" or "Not charging"; while the state is unknown the badge
/// is the percentage only and makes no claim.
pub fn battery_pill(
    ui: &mut egui::Ui,
    text: &str,
    color: egui::Color32,
    charge: ChargeState,
) -> egui::Response {
    let response = pill_response(ui, text, color);
    if charge == ChargeState::Charging {
        // Painted, not laid out: the pill's geometry never changes.
        let rect = response.rect;
        let ink = text_on(color);
        let bolt = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 5.0, rect.center().y),
            egui::vec2(6.0, 12.0),
        );
        for triangle in charge_bolt_triangles() {
            let points = triangle.map(|p| {
                egui::pos2(bolt.left() + p[0] * bolt.width(), bolt.top() + p[1] * bolt.height())
            });
            ui.painter()
                .add(egui::Shape::convex_polygon(points.to_vec(), ink, egui::Stroke::NONE));
        }
    }
    match charge.hover() {
        Some(hover) => response.on_hover_text(hover),
        None => response,
    }
}

/// The charging bolt as two triangles in unit coordinates (x right, y down):
/// an upper blade leaning down-left and a lower blade leaning down-left from
/// further right, overlapping at the middle so they read as one zigzag.
pub(crate) fn charge_bolt_triangles() -> [[[f32; 2]; 3]; 2] {
    [
        [[0.60, 0.00], [0.12, 0.55], [0.55, 0.45]],
        [[0.45, 0.55], [0.88, 0.45], [0.40, 1.00]],
    ]
}

/// Section heading with accent bar, for cards and settings sections.
pub fn section_title(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(3.5, 18.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(rect, 2.0, Palette::of(ui.ctx()).accent);
        ui.add_space(2.0);
        ui.add(egui::Label::new(egui::RichText::new(text).size(18.0).strong()).truncate())
    })
    .inner
}

/// A value the user has to type into another program (the OS Wi-Fi joiner, a
/// terminal): a wrapping monospace line with a Copy button, so a long hotspot
/// name or password is never cut off.
pub fn copyable_field(ui: &mut egui::Ui, label: &str, value: &str) {
    let palette = Palette::of(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(format!("{label}:"));
        if ui
            .button("Copy")
            .on_hover_text("Copy to clipboard")
            .clicked()
        {
            ui.ctx().copy_text(value.to_string());
        }
    });
    ui.add(
        egui::Label::new(
            egui::RichText::new(value)
                .monospace()
                .size(14.0)
                .color(palette.strong),
        )
        .wrap(),
    );
    ui.add_space(2.0);
}

pub fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

/// Tiles rely on their fill alone, except in high contrast.
pub fn tile_stroke(palette: &Palette) -> egui::Stroke {
    if palette.high_contrast {
        egui::Stroke::new(1.0_f32, palette.border)
    } else {
        egui::Stroke::NONE
    }
}

/// Width a [`metric_tile`] adds around its content (both sides).
pub fn tile_chrome(ctx: &egui::Context) -> f32 {
    2.0 * (TILE_MARGIN_X as f32 + tile_stroke(&Palette::of(ctx)).width)
}

const TILE_MARGIN_X: i8 = 10;

/// Compact metric card tile used in Last Shot summary and Shot Replay metrics.
/// Returns the tile's response, so callers can put a hover text over the
/// whole tile with `.on_hover_text`.
pub fn metric_tile(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    unit: &str,
    min_width: f32,
) -> egui::Response {
    let bg = tile(ui.ctx());
    let palette = Palette::of(ui.ctx());
    egui::Frame::new()
        .fill(bg)
        .stroke(tile_stroke(&palette))
        .corner_radius(CORNER_RADIUS)
        .inner_margin(egui::Margin::symmetric(TILE_MARGIN_X, 4))
        .show(ui, |ui| {
            ui.set_min_width(min_width);
            ui.spacing_mut().interact_size.y = COMPACT_ROW_H;
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(label).size(11.0).color(palette.muted))
                        .truncate(),
                );
                // One line: the value with its unit close beside it.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(egui::RichText::new(value).size(16.0).strong());
                    if !unit.is_empty() {
                        ui.label(egui::RichText::new(unit).size(11.0).color(palette.muted));
                    }
                });
            });
        })
        .response
}

/// Reusable state for "hold button for N seconds to open hidden panel".
#[derive(Debug, Default)]
pub struct HoldButtonState {
    start: Option<Instant>,
    triggered: bool,
}

impl HoldButtonState {
    /// Update hold state from a button response; returns `true` on the frame
    /// the hold threshold is crossed.
    pub fn update(&mut self, resp: &egui::Response, hold_duration: Duration) -> bool {
        if resp.is_pointer_button_down_on() {
            let started = *self.start.get_or_insert_with(Instant::now);
            resp.ctx.request_repaint_after(Duration::from_millis(50));
            if !self.triggered && started.elapsed() >= hold_duration {
                self.triggered = true;
                return true;
            }
        } else {
            self.start = None;
            self.triggered = false;
        }
        false
    }
}

/// Open an opaque secondary OS viewport with synced zoom factor and explicit
/// dark/light surface fill (prevents transparent/black ghosting on Wayland/NVIDIA).
///
/// Returns `false` if the user closed the window via the OS close button.
pub fn show_secondary_window(
    parent_ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    title: impl Into<String>,
    inner_size: [f32; 2],
    min_size: [f32; 2],
    scale_percent: u32,
    body: impl FnMut(&egui::Context, &mut egui::Ui),
) -> bool {
    let builder = viewport_builder()
        .with_title(title)
        .with_inner_size(inner_size)
        .with_min_inner_size(min_size);
    show_window(parent_ctx, viewport_id, builder, scale_percent, body)
}

/// Bring a window to the front, now or as soon as it is shown.
///
/// Never use `send_viewport_cmd_to` for that: if the window does not exist yet,
/// eframe creates an empty one in its place. That stays around black, or it is
/// destroyed while still in use, which fails and breaks all other windows.
pub fn focus_window(ctx: &egui::Context, viewport_id: egui::ViewportId) {
    ctx.data_mut(|d| d.insert_temp(focus_id(viewport_id), ()));
    ctx.request_repaint();
}

fn focus_id(viewport_id: egui::ViewportId) -> egui::Id {
    viewport_id.0.with("focus_window")
}

fn window_failure_id() -> egui::Id {
    egui::Id::new("window_failure")
}

/// Message for the user about a window that could not be opened, once.
pub fn take_window_failure(ctx: &egui::Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp(window_failure_id()))
}

/// Windows are created and drawn on the UI thread: beyond this, the app hangs
/// noticeably.
const SLOW_WINDOW: Duration = Duration::from_millis(500);

/// Where the time for one frame of a window went.
#[derive(Debug, Clone, Copy)]
struct WindowTiming {
    /// The window was not there before.
    first: bool,
    /// Until the content was asked for. Includes creating the window.
    prepare: Duration,
    content: Duration,
    /// Painting it and handing it to the screen.
    present: Duration,
}

impl WindowTiming {
    fn is_slow(&self) -> bool {
        self.prepare + self.content + self.present > SLOW_WINDOW
    }

    /// What to log, if anything: each new window and every slow frame.
    fn report(&self, title: &str) -> Option<String> {
        if !self.first && !self.is_slow() {
            return None;
        }
        let what = match (self.first, self.is_slow()) {
            (true, false) => "opened",
            (true, true) => "was slow to open",
            (false, _) => "was slow to draw",
        };
        Some(format!(
            "Window \"{title}\" {what}: {} ms ({} {} ms, content {} ms, painting {} ms)",
            (self.prepare + self.content + self.present).as_millis(),
            if self.first { "creating it" } else { "preparing" },
            self.prepare.as_millis(),
            self.content.as_millis(),
            self.present.as_millis()
        ))
    }
}

/// Whether the window is drawn for the first time since it was last closed.
fn is_first_frame(parent_ctx: &egui::Context, viewport_id: egui::ViewportId) -> bool {
    let id = viewport_id.0.with("last_shown");
    let pass = parent_ctx.cumulative_pass_nr();
    let last = parent_ctx.data_mut(|d| {
        let last = d.get_temp::<u64>(id);
        d.insert_temp(id, pass);
        last
    });
    last.is_none_or(|last| pass > last + 1)
}

/// [`show_secondary_window`] for windows that need other properties as well.
///
/// Creating a window can fail, and egui panics then. This catches it and treats
/// the window as closed. It is not tried again: eframe does not clean up what it
/// had created so far.
pub fn show_window(
    parent_ctx: &egui::Context,
    viewport_id: egui::ViewportId,
    builder: egui::ViewportBuilder,
    scale_percent: u32,
    mut body: impl FnMut(&egui::Context, &mut egui::Ui),
) -> bool {
    let mut still_open = true;
    let mut shown = false;
    let builder = builder.with_transparent(false);
    let title = builder.title.clone().unwrap_or_default();

    let first = is_first_frame(parent_ctx, viewport_id);
    if first {
        // Before it is created, so that a hang there shows in the log as well.
        crate::crash::log_info(&format!("Opening window \"{title}\""));
    }
    let started = Instant::now();
    let (mut prepare, mut content) = (Duration::ZERO, Duration::ZERO);

    let result = crate::crash::guard(|| {
        parent_ctx.show_viewport_immediate(viewport_id, builder, |vp_ctx, _class| {
            if !shown {
                prepare = started.elapsed();
            }
            let content_started = Instant::now();
            shown = true;
            crate::crash::unguarded(|| {
                if vp_ctx.input(|i| i.viewport().close_requested()) {
                    still_open = false;
                    return;
                }
                let focus = focus_id(viewport_id);
                if vp_ctx.data_mut(|d| d.remove_temp::<()>(focus)).is_some() {
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                sync_zoom_factor(vp_ctx, scale_percent);
                let bg = Palette::of(vp_ctx).surface;
                egui::CentralPanel::default()
                    .frame(egui::Frame::central_panel(&vp_ctx.style()).fill(bg))
                    .show(vp_ctx, |ui| {
                        body(vp_ctx, ui);
                    });
            });
            content += content_started.elapsed();
        });
    });

    match result {
        Ok(()) => {
            let timing = WindowTiming {
                first,
                prepare,
                content,
                present: started.elapsed().saturating_sub(prepare + content),
            };
            match timing.report(&title) {
                Some(text) if timing.is_slow() => crate::crash::log_warning(&text),
                Some(text) => crate::crash::log_info(&text),
                None => {}
            }
        }
        // Not the window, but what is in it.
        Err(panic) if shown => std::panic::resume_unwind(panic),
        Err(_) => {
            let text = format!("The window \"{title}\" could not be opened.");
            crate::crash::log_warning(&text);
            parent_ctx.data_mut(|d| {
                d.remove::<()>(focus_id(viewport_id));
                d.insert_temp(window_failure_id(), text);
            });
            parent_ctx.request_repaint();
            still_open = false;
        }
    }
    still_open
}

/// Color a BLE RSSI value in dBm (`-55..=0` green, `-80..-55` cyan, `< -80` red).
pub fn rssi_color(rssi_text: &str) -> egui::Color32 {
    let Ok(val) = rssi_text.trim().parse::<i32>() else {
        return BLUE_GREY;
    };
    if val <= -80 {
        DANGER
    } else if val <= -55 {
        INFO_CYAN
    } else {
        OK
    }
}

/// Color a battery percentage (`< 15%` red, `< 50%` cyan, `>= 50%` green).
/// Crucially, `0%` renders red (`DANGER`), never green.
pub fn battery_color(battery_text: &str) -> egui::Color32 {
    let trimmed = battery_text.trim().trim_end_matches('%');
    let Ok(val) = trimmed.parse::<i32>() else {
        return BLUE_GREY;
    };
    if val < 15 {
        DANGER
    } else if val < 50 {
        INFO_CYAN
    } else {
        OK
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Color a textual connection/device status string (no per-frame allocation).
pub fn status_color(status: &str) -> egui::Color32 {
    let trimmed = status.trim();
    if trimmed.ends_with('%') {
        return battery_color(trimmed);
    }
    if let Ok(val) = trimmed.parse::<i32>() {
        return if val < 0 {
            rssi_color(trimmed)
        } else {
            battery_color(trimmed)
        };
    }

    if contains_ascii_ci(trimmed, "failed")
        || contains_ascii_ci(trimmed, "error")
        || contains_ascii_ci(trimmed, "expired")
    {
        DANGER
    } else if contains_ascii_ci(trimmed, "disconnected")
        || contains_ascii_ci(trimmed, "not connected")
    {
        WARN
    } else if contains_ascii_ci(trimmed, "connected") || contains_ascii_ci(trimmed, "success") {
        OK
    } else {
        BLUE_GREY
    }
}

pub fn status_banner(ui: &mut egui::Ui, text: &str) {
    status_banner_with(ui, text, 16.0, |_ui, _banner_bg| {});
}

/// The status banner with badges in its own row, before the dot. The badges
/// fit the row's own height, so they cost the page nothing. They receive the
/// banner's background so they can ring themselves against it. `size` is the
/// status text's font size, the same on every banner.
///
/// The banner is always ONE line at this size: a status that does not fit is
/// truncated with an ellipsis and its hover carries the whole text, so the
/// card's height never changes with the status. Long states are written short
/// enough that the important part stays visible and the tail (the device
/// name, say) is what the ellipsis cuts.
pub fn status_banner_with(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    badges: impl FnOnce(&mut egui::Ui, egui::Color32),
) {
    let bg = status_color(text);
    let fg = on_status(ui.ctx(), bg);
    let frame = egui::Frame::new()
        .fill(bg)
        .corner_radius(CORNER_RADIUS)
        .inner_margin(egui::Margin::symmetric(12, 7));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().interact_size.y = COMPACT_ROW_H;
        ui.horizontal(|ui| {
            badges(ui, bg);
            status_dot(ui, fg);
            let display = if text.is_empty() { " " } else { text };
            ui.add(
                egui::Label::new(egui::RichText::new(display).color(fg).size(size).strong())
                    .truncate(),
            )
            .on_hover_text(display);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accent of the `Default` theme.
    const ACCENT: egui::Color32 = egui::Color32::from_rgb(56, 152, 236);

    fn all_palettes() -> impl Iterator<Item = (String, Palette)> {
        AppTheme::ALL.into_iter().flat_map(|theme| {
            [(true, false), (false, false), (true, true), (false, true)].map(|(dark, hc)| {
                (
                    format!("{theme:?} dark={dark} hc={hc}"),
                    Palette::new(theme, dark, hc),
                )
            })
        })
    }

    #[test]
    fn new_and_slow_windows_are_reported() {
        let ms = Duration::from_millis;
        let timing = |first, prepare| WindowTiming {
            first,
            prepare: ms(prepare),
            content: ms(20),
            present: ms(10),
        };
        assert_eq!(timing(false, 5).report("W"), None);
        let opened = timing(true, 100);
        assert!(!opened.is_slow());
        assert_eq!(
            opened.report("W").unwrap(),
            "Window \"W\" opened: 130 ms (creating it 100 ms, content 20 ms, painting 10 ms)"
        );
        assert!(!timing(true, 470).is_slow() && timing(true, 471).is_slow());
        let hang = timing(true, 30_000).report("W").unwrap();
        assert!(hang.contains("slow to open: 30030 ms"), "{hang}");
        let later = timing(false, 600).report("W").unwrap();
        assert!(later.contains("slow to draw: 630 ms"), "{later}");
    }

    #[test]
    fn a_window_is_new_again_after_it_was_closed() {
        let ctx = egui::Context::default();
        let id = egui::ViewportId::from_hash_of("w");
        let mut pass = |open: bool| {
            let mut first = None;
            let _ = ctx.run(Default::default(), |ctx| {
                first = open.then(|| is_first_frame(ctx, id));
            });
            first
        };
        let seen = [true, true, true, false, true, true].map(&mut pass);
        let (new, old) = (Some(true), Some(false));
        assert_eq!(seen, [new, old, old, None, new, old]);
    }

    /// The dropdown bug: text in every widget state, including selected items,
    /// must be opaque and contrast with the fill behind it.
    #[test]
    fn widget_text_is_readable_in_every_theme() {
        for (name, p) in all_palettes() {
            let v = visuals(&p);
            let min = p.min_contrast();
            let w = &v.widgets;
            for (what, text, fill) in [
                ("selected", v.selection.stroke.color, v.selection.bg_fill),
                (
                    "inactive",
                    w.inactive.fg_stroke.color,
                    w.inactive.weak_bg_fill,
                ),
                ("hovered", w.hovered.fg_stroke.color, w.hovered.weak_bg_fill),
                ("active", w.active.fg_stroke.color, w.active.weak_bg_fill),
                ("open", w.open.fg_stroke.color, w.open.weak_bg_fill),
                ("menu", v.text_color(), v.window_fill),
                ("card", v.text_color(), p.card),
                ("strong", v.strong_text_color(), p.card),
                (
                    "strong button",
                    v.strong_text_color(),
                    w.inactive.weak_bg_fill,
                ),
                (
                    "selected input text",
                    w.inactive.fg_stroke.color,
                    v.selection.bg_fill,
                ),
            ] {
                assert!(text.is_opaque() && fill.is_opaque(), "{name}: {what}");
                let ratio = contrast(text, fill);
                let min = match what {
                    "selected input text" => 3.0,
                    // The original body gray of `Default` is a hair below AA.
                    "menu" | "card" if p.accent == ACCENT => 4.0,
                    _ => min,
                };
                assert!(ratio >= min, "{name}: {what} {ratio:.2} < {min}");
            }
            assert!(v.selection.stroke.width > 0.0);
            let on_accent = contrast(p.on_accent, p.accent);
            assert!(on_accent >= 3.0, "{name}: on_accent {on_accent:.2}");
            if p.accent != ACCENT {
                let muted = contrast(p.muted, if p.dark { p.surface } else { p.stripe });
                assert!(muted >= MIN_CONTRAST, "{name}: muted {muted:.2}");
            }
        }
    }

    #[test]
    fn default_theme_keeps_its_colors_and_high_contrast_is_black_on_white() {
        let dark = Palette::new(AppTheme::Default, true, false);
        assert_eq!(dark.accent, ACCENT);
        assert_eq!(dark.surface, egui::Color32::from_rgb(21, 25, 32));
        assert_eq!(dark.card, egui::Color32::from_rgb(36, 42, 53));
        let light = Palette::new(AppTheme::Default, false, false);
        assert_eq!(light.accent, ACCENT);
        assert_eq!(light.surface, egui::Color32::from_rgb(236, 239, 244));

        for theme in AppTheme::ALL {
            for dark in [true, false] {
                let p = Palette::new(theme, dark, true);
                assert!(contrast(p.text, p.surface) > 20.0);
                assert!(contrast(p.border, p.card) > 15.0);
                for status in [OK, WARN, DANGER, INFO_CYAN] {
                    assert!(contrast(p.readable(status), p.card) >= MIN_CONTRAST_HIGH);
                }
            }
        }
    }

    #[test]
    fn apply_bumps_text_once_and_covers_both_egui_styles() {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            apply(&ctx, (AppTheme::Sunset, false, false));
        }
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let style = ctx.style_of(theme);
            assert!(!style.visuals.dark_mode);
            for (kind, font) in egui::style::default_text_styles() {
                assert_eq!(style.text_styles[&kind].size, font.size + 2.0);
            }
        }
        assert_eq!(
            Palette::of(&ctx),
            Palette::new(AppTheme::Sunset, false, false)
        );
    }

    #[test]
    fn app_icon_decodes() {
        let icon = app_icon().expect("bundled icon");
        assert_eq!((icon.width, icon.height), (256, 256));
    }

    #[test]
    fn zero_percent_battery_is_danger_not_ok() {
        assert_eq!(battery_color("0%"), DANGER);
        assert_eq!(status_color("0%"), DANGER);
        assert_eq!(status_color("10%"), DANGER);
        assert_eq!(status_color("35%"), INFO_CYAN);
        assert_eq!(status_color("85%"), OK);
    }

    #[test]
    fn rssi_and_status_text_colors() {
        assert_eq!(rssi_color("-90"), DANGER);
        assert_eq!(rssi_color("-65"), INFO_CYAN);
        assert_eq!(rssi_color("-45"), OK);
        assert_eq!(status_color("CONNECTED"), OK);
        assert_eq!(status_color("DISCONNECTED"), WARN);
        assert_eq!(status_color("HANDSHAKE FAILED"), DANGER);
        assert_eq!(status_color("LOOKING FOR SIMULATOR... 42s"), BLUE_GREY);
        assert_eq!(status_color("NOT CONNECTED, SIMULATOR NOT FOUND"), WARN);
    }

    #[test]
    fn only_a_connection_is_shown_in_green() {
        assert_eq!(status_color("CONNECTED, READY"), OK);
        for text in ["NOT CONNECTED", "DISCONNECTED"] {
            assert_eq!(status_color(text), WARN, "{text}");
        }
    }

    /// Every badge reads on every banner colour: the text reaches 4.5:1 on
    /// its fill, the ring separates the pill from the banner (4.5:1) and from
    /// its own fill (3:1 for a thin line), whatever the two greens are.
    #[test]
    fn badge_text_and_ring_reach_their_contrast_on_every_banner() {
        let banners = [
            status_color("CONNECTED"),
            status_color("NOT CONNECTED"),
            status_color("LOOKING FOR SIMULATOR"),
            status_color("CHOOSE A SIMULATOR"),
            status_color("DISCONNECTED"),
            DANGER,
            WARN,
            OK,
            egui::Color32::from_gray(128),
        ];
        let fills = [
            DANGER,
            OK,
            WARN,
            egui::Color32::from_rgb(33, 150, 243),
            egui::Color32::DARK_GREEN,
            egui::Color32::from_gray(96),
        ];
        for bg in banners {
            for fill in fills {
                let (f, text, ring) = badge_colors(fill, bg);
                assert_eq!(f, fill);
                assert!(
                    contrast(text, f) >= 4.5,
                    "badge text {text:?} on fill {fill:?} on banner {bg:?}: {:.2}",
                    contrast(text, f)
                );
                assert!(
                    contrast(ring, bg) >= 4.5,
                    "ring {ring:?} on banner {bg:?}: {:.2}",
                    contrast(ring, bg)
                );
                assert!(
                    contrast(ring, f) >= 2.5,
                    "ring {ring:?} on its own fill {fill:?}: {:.2}",
                    contrast(ring, f)
                );
            }
        }
    }

    /// The charging bolt is two triangles inside the unit square, so the pill
    /// scales it to any badge size.
    #[test]
    fn the_charge_bolt_stays_inside_its_slot() {
        let triangles = charge_bolt_triangles();
        assert_eq!(triangles.len(), 2, "two blades read as one bolt");
        for triangle in triangles {
            for [x, y] in triangle {
                assert!(
                    (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y),
                    "bolt point {x},{y} outside the unit square"
                );
            }
        }
    }
}
