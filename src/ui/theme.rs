//! Shared UI theme palette, custom vector icons, status coloring, and
//! reusable widget primitives (cards, pills, pill-tab buttons, metric tiles,
//! hold-to-open buttons, and opaque secondary viewports).

use crate::launch_monitor::ChargeState;
use crate::settings::{AppTheme, ApplicationSettings, DesignStyle};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Consistent corner rounding for every card / pill / banner.
pub const CORNER_RADIUS: f32 = 8.0;

pub const DANGER: egui::Color32 = egui::Color32::from_rgb(224, 82, 82);
pub const OK: egui::Color32 = egui::Color32::from_rgb(66, 184, 113);
pub const WARN: egui::Color32 = egui::Color32::from_rgb(230, 162, 60);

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
    /// The contrast level this palette was built for; the state colours and
    /// the floors [`state_text`] holds follow it.
    pub level: ContrastLevel,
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
    /// The theme's state colours: a built-in's are [`OK`], [`WARN`] and
    /// [`DANGER`], a custom theme's are the colours the user picked. Every
    /// consumer draws its good/bad/warn state from these, so the custom
    /// theme really drives them.
    pub good: egui::Color32,
    pub warning: egui::Color32,
    pub error: egui::Color32,
    /// Windows 11-style caption button fills (top-right Minimize/Maximize/Close).
    pub caption_hover: egui::Color32,
    pub caption_pressed: egui::Color32,
    pub caption_close_hover: egui::Color32,
    pub caption_close_pressed: egui::Color32,
    /// Glyph colour on `caption_close_hover` / `caption_close_pressed`.
    pub on_caption_close: egui::Color32,
}

/// Windows 11 close-button hover red (#C42B1C).
const CAPTION_CLOSE_RED: egui::Color32 = rgb(0xC42B1C);

fn caption_tokens(
    dark: bool,
    high_contrast: bool,
    panel: egui::Color32,
    strong: egui::Color32,
    hover: egui::Color32,
    accent: egui::Color32,
    error: egui::Color32,
) -> (
    egui::Color32,
    egui::Color32,
    egui::Color32,
    egui::Color32,
    egui::Color32,
) {
    let caption_hover = if high_contrast {
        hover
    } else {
        mix(panel, strong, 0.09)
    };
    let caption_pressed = if high_contrast {
        accent
    } else {
        mix(panel, strong, 0.16)
    };
    let caption_close_hover = if high_contrast {
        error
    } else {
        mix(CAPTION_CLOSE_RED, error, 0.15)
    };
    let caption_close_pressed = if high_contrast {
        mix(
            error,
            if dark {
                egui::Color32::WHITE
            } else {
                egui::Color32::BLACK
            },
            0.22,
        )
    } else if dark {
        mix(caption_close_hover, panel, 0.20)
    } else {
        mix(caption_close_hover, egui::Color32::BLACK, 0.14)
    };
    let on_caption_close = text_on(caption_close_hover);
    (
        caption_hover,
        caption_pressed,
        caption_close_hover,
        caption_close_pressed,
        on_caption_close,
    )
}

const fn rgb(hex: u32) -> egui::Color32 {
    egui::Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Palette {
    /// The palette a theme variant shows at a contrast level: the theme's
    /// own colours at Standard, the level transform at the middle levels, and
    /// the pure black/white High Contrast look at High. Custom themes do not
    /// come through here — [`Palette::from_custom`] builds theirs, because
    /// their colours are data, not a variant name.
    ///
    /// [`Palette::from_custom`]: Palette::from_custom
    pub fn new(theme: AppTheme, dark: bool, level: ContrastLevel) -> Self {
        assert!(
            theme.is_builtin(),
            "a custom theme resolves to its colours before the palette is built"
        );
        if level == ContrastLevel::High {
            return Self::high_contrast(theme, dark);
        }
        level_palette(&Self::base(theme, dark), theme, level)
    }

    /// The palette a custom colour set produces at a contrast level: its own
    /// colours at Standard, the level transform at the middle levels, and the
    /// pure black/white High Contrast look keeping the custom accent at High.
    pub fn from_custom(colors: &BaseColors, level: ContrastLevel) -> Self {
        if level == ContrastLevel::High {
            return Self::custom_high_contrast(colors);
        }
        let mut out = colors.palette();
        out.level = level;
        levelize(&mut out, level);
        out
    }

    /// Custom High: the built-ins' pure black/white surfaces and full-strength
    /// text, but the custom theme keeps its own accent on them.
    fn custom_high_contrast(colors: &BaseColors) -> Self {
        let dark = colors.dark();
        let pick = |on_dark, on_light| rgb(if dark { on_dark } else { on_light });
        let (bg, fg) = (pick(0x000000, 0xFFFFFF), pick(0xFFFFFF, 0x000000));
        Self {
            dark,
            high_contrast: true,
            level: ContrastLevel::High,
            accent: colors.accent,
            on_accent: text_on(colors.accent),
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
            good: colors.good,
            warning: colors.warning,
            error: colors.error,
            caption_hover: egui::Color32::TRANSPARENT,
            caption_pressed: egui::Color32::TRANSPARENT,
            caption_close_hover: egui::Color32::TRANSPARENT,
            caption_close_pressed: egui::Color32::TRANSPARENT,
            on_caption_close: egui::Color32::WHITE,
        }
        .with_caption_tokens()
    }

    /// The theme's own colours, exactly as the theme defines them.
    fn base(theme: AppTheme, dark: bool) -> Self {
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
            (AppTheme::Glacier, true) => [
                0x88C0D0, 0x1B222C, 0x2A303C, 0x303743, 0x3B4252, 0x414A5B, 0x434C5E, 0x4C566A,
                0x56617A, 0xD8DEE9, 0xFFFFFF, 0xA9B4C6,
            ],
            (AppTheme::Glacier, false) => [
                0x3F6C94, 0xFFFFFF, 0xE5E9F0, 0xECEFF4, 0xF8F9FB, 0xEDF0F5, 0xE6EAF1, 0xD8DEE9,
                0xC5CEDC, 0x2E3440, 0x10141B, 0x56617A,
            ],
            (AppTheme::Midnight, true) => [
                0x9F8CFF, 0x120826, 0x0E1220, 0x141A2C, 0x1A2138, 0x202944, 0x232C4A, 0x2C3658,
                0x333E63, 0xC7CCE0, 0xFFFFFF, 0x8E96B4,
            ],
            (AppTheme::Midnight, false) => [
                0x5B4BC4, 0xFFFFFF, 0xEDEFF7, 0xF4F6FB, 0xFFFFFF, 0xE4E8F4, 0xE7EAF6, 0xDDE2F2,
                0xC9CFE4, 0x3A3F55, 0x14162A, 0x596076,
            ],
            (AppTheme::Graphite, true) => [
                0xE0A33E, 0x241A05, 0x141517, 0x1B1D20, 0x232629, 0x2A2D31, 0x2E3236, 0x383D42,
                0x40454B, 0xC9CDD2, 0xFFFFFF, 0x92989F,
            ],
            (AppTheme::Graphite, false) => [
                0xB07714, 0xFFFFFF, 0xEEF0F2, 0xF5F7F9, 0xFFFFFF, 0xE3E7EA, 0xE8EBEE, 0xDDE2E6,
                0xC6CCD2, 0x33383D, 0x101317, 0x4F555C,
            ],
            (AppTheme::Sand, true) => [
                0xC89A6A, 0x241A10, 0x171310, 0x1E1915, 0x27211B, 0x2E2822, 0x332C25, 0x3D352C,
                0x463D33, 0xD8CFC2, 0xFFF8EE, 0xA89A88,
            ],
            (AppTheme::Sand, false) => [
                0x8A5A2B, 0xFFFFFF, 0xF3EEE6, 0xF9F5EE, 0xFFFCF6, 0xECE4D8, 0xEFE7DA, 0xE5DACA,
                0xD3C6B2, 0x40382C, 0x1C160D, 0x57493C,
            ],
            (AppTheme::Orchid, true) => [
                0xD678C8, 0x2A0A26, 0x170F1A, 0x1E1422, 0x281B2D, 0x2F2235, 0x34273B, 0x3E3046,
                0x473851, 0xD9CCDD, 0xFFF6FF, 0xA795AC,
            ],
            (AppTheme::Orchid, false) => [
                0xA83A96, 0xFFFFFF, 0xF5EEF5, 0xFAF5FA, 0xFFFFFF, 0xEEE3EE, 0xF1E8F1, 0xE8DAE8,
                0xD8C4D8, 0x433448, 0x200A22, 0x5F4B66,
            ],
            (AppTheme::Custom1 | AppTheme::Custom2 | AppTheme::Custom3, _) => {
                unreachable!("custom themes are built by Palette::from_custom")
            }
        };
        // `Default` keeps egui's slightly stronger button text.
        let button_text = match (theme, dark) {
            (AppTheme::Default, true) => 0xB4B4B4,
            (AppTheme::Default, false) => 0x3C3C3C,
            _ => c[9],
        };
        Self {
            dark,
            high_contrast: false,
            level: ContrastLevel::Standard,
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
            // The built-in themes' state colours are the app's own.
            good: OK,
            warning: WARN,
            error: DANGER,
            caption_hover: egui::Color32::TRANSPARENT,
            caption_pressed: egui::Color32::TRANSPARENT,
            caption_close_hover: egui::Color32::TRANSPARENT,
            caption_close_pressed: egui::Color32::TRANSPARENT,
            on_caption_close: egui::Color32::WHITE,
        }
        .with_caption_tokens()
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
            (AppTheme::Glacier, true) => 0x8FE3F5,
            (AppTheme::Glacier, false) => 0x1B4668,
            (AppTheme::Midnight, true) => 0xB9A8FF,
            (AppTheme::Midnight, false) => 0x3A2A8C,
            (AppTheme::Graphite, true) => 0xFFC65E,
            (AppTheme::Graphite, false) => 0x6E4A00,
            (AppTheme::Sand, true) => 0xE8B87E,
            (AppTheme::Sand, false) => 0x5E3A12,
            (AppTheme::Orchid, true) => 0xF09AE4,
            (AppTheme::Orchid, false) => 0x7A1F6E,
            (AppTheme::Custom1 | AppTheme::Custom2 | AppTheme::Custom3, _) => {
                unreachable!("custom themes are built by Palette::from_custom")
            }
        });
        let pick = |on_dark, on_light| rgb(if dark { on_dark } else { on_light });
        let (bg, fg) = (pick(0x000000, 0xFFFFFF), pick(0xFFFFFF, 0x000000));
        Self {
            dark,
            high_contrast: true,
            level: ContrastLevel::High,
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
            good: OK,
            warning: WARN,
            error: DANGER,
            caption_hover: egui::Color32::TRANSPARENT,
            caption_pressed: egui::Color32::TRANSPARENT,
            caption_close_hover: egui::Color32::TRANSPARENT,
            caption_close_pressed: egui::Color32::TRANSPARENT,
            on_caption_close: egui::Color32::WHITE,
        }
        .with_caption_tokens()
    }

    fn with_caption_tokens(mut self) -> Self {
        let (hover, pressed, close_hover, close_pressed, on_close) = caption_tokens(
            self.dark,
            self.high_contrast,
            self.panel,
            self.strong,
            self.hover,
            self.accent,
            self.error,
        );
        self.caption_hover = hover;
        self.caption_pressed = pressed;
        self.caption_close_hover = close_hover;
        self.caption_close_pressed = close_pressed;
        self.on_caption_close = on_close;
        self
    }

    /// The palette installed by [`apply`].
    pub fn of(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp(palette_id()))
            .unwrap_or_else(|| Self::new(AppTheme::Default, is_dark(ctx), ContrastLevel::Standard))
    }

    pub fn border_stroke(&self) -> egui::Stroke {
        // High draws the thickest outlines and Strong a step between Standard
        // and High — Strong thickens only because High thickens at all.
        let width: f32 = match self.level {
            ContrastLevel::High => 2.0,
            ContrastLevel::Strong => 1.5,
            _ => 1.0,
        };
        egui::Stroke::new(width, self.border)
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

    /// `color` used as text on this palette at its contrast level: state
    /// colours are held to the level's floor (see [`state_text`]).
    pub fn readable(&self, color: egui::Color32) -> egui::Color32 {
        state_text(self, self.level, color)
    }
}

fn palette_id() -> egui::Id {
    egui::Id::new("mlm2pro_palette")
}

/// Opaque blend from `a` (`t = 0`) to `b` (`t = 1`).
pub(crate) fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    egui::Color32::from_rgb(ch(a.r(), b.r()), ch(a.g(), b.g()), ch(a.b(), b.b()))
}

/// WCAG 2 contrast ratio of two opaque colors (1..=21).
pub fn contrast(a: egui::Color32, b: egui::Color32) -> f32 {
    let lum = |c: egui::Color32| {
        let l = egui::Rgba::from(c);
        0.2126 * l.r() + 0.7152 * l.g() + 0.0722 * l.b()
    };
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Black or white, whichever reads better on `fill`.
pub fn text_on(fill: egui::Color32) -> egui::Color32 {
    if contrast(fill, egui::Color32::WHITE) >= contrast(fill, egui::Color32::BLACK) {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    }
}

/// Text color for a solid status-colored fill (banners, colored buttons):
/// whichever of black and white reads better on it, at every level (white
/// on a mid-grey idle fill is only 2-4:1).
pub fn on_status(_ctx: &egui::Context, fill: egui::Color32) -> egui::Color32 {
    text_on(fill)
}

/// Whether the currently active visuals are the dark palette.
pub fn is_dark(ctx: &egui::Context) -> bool {
    ctx.style().visuals.dark_mode
}

/// Striped-row background color for tables.
pub fn stripe(ctx: &egui::Context) -> egui::Color32 {
    Palette::of(ctx).stripe
}

/// What the app draws with: a built-in variant, or a custom slot's colour
/// set. The custom form carries the colours themselves, so editing one
/// repaints every window while the picker is dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThemeSource {
    Builtin { theme: AppTheme, dark: bool },
    Custom(BaseColors),
}

/// The settings that [`apply`] depends on.
pub type ThemeKey = (ThemeSource, ContrastLevel, DesignStyle);

pub fn theme_key(app: &ApplicationSettings) -> ThemeKey {
    let source = match app.theme.custom_slot() {
        Some(slot) => app
            .custom_theme(slot)
            .map(|slot| ThemeSource::Custom(slot.base_colors()))
            // A settings that carries no such slot (a file never normalized)
            // cannot happen in the app; fall back rather than panic.
            .unwrap_or(ThemeSource::Builtin {
                theme: AppTheme::Default,
                dark: true,
            }),
        None => ThemeSource::Builtin {
            theme: app.theme,
            dark: app.dark_theme,
        },
    };
    (source, app.contrast_level, app.design_style)
}

/// Install the palette, visuals, text sizes and spacing for every window.
pub fn apply(ctx: &egui::Context, (source, level, design): ThemeKey) {
    let palette = match source {
        ThemeSource::Builtin { theme, dark } => Palette::new(theme, dark, level),
        ThemeSource::Custom(colors) => Palette::from_custom(&colors, level),
    };
    let tokens = StyleTokens::new(design, &palette);
    ctx.data_mut(|d| {
        d.insert_temp(palette_id(), palette);
        d.insert_temp(style_id(), tokens);
    });
    ctx.set_theme(if palette.dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    ctx.all_styles_mut(|style| {
        style.visuals = visuals(&palette);
        tokens.shape_visuals(&mut style.visuals);
        style.text_styles = egui::style::default_text_styles();
        for font in style.text_styles.values_mut() {
            font.size += TEXT_SIZE_BUMP;
        }
        style.spacing.button_padding = BUTTON_PADDING;
        style.spacing.item_spacing = egui::Spacing::default().item_spacing;
        if tokens.compact_density_scale != 1.0 {
            style.spacing.button_padding.x *= tokens.compact_density_scale;
            style.spacing.item_spacing.x *= tokens.compact_density_scale;
        }
        // Height of a one-line button, so labels and checkboxes line up with the
        // buttons, dropdowns and inputs next to them.
        style.spacing.interact_size.y = 31.0;
        // Slightly bigger scroll bars than egui's 2 / 6: the thin (hidden)
        // bar and the one that expands under the pointer.
        style.spacing.scroll.floating_width = 4.0;
        style.spacing.scroll.bar_width = 9.0;
    });
}

/// The palette the custom theme editor draws with: the live palette while
/// its label pairs hold the contrast floor — the editor then looks like every
/// other settings card — and otherwise a fixed dark or light fallback, on the
/// side the live palette is on, whose labels are lifted to the floor. The
/// editor only becomes a fixed card when the colours being picked would make
/// its own labels unreadable (an all-black set, say).
pub fn editor_palette(live: &Palette) -> Palette {
    if editor_readable(live) {
        return *live;
    }
    let mut p = Palette::new(AppTheme::Default, live.dark, ContrastLevel::Standard);
    p.text = lift_to_floor(p.text, p.card, MIN_CONTRAST);
    p.strong = lift_to_floor(p.strong, p.card, MIN_CONTRAST);
    p.muted = lift_to_floor(p.muted, p.card, 3.0);
    p
}

/// Whether the editor's labels read on a palette's card: the heading and the
/// row labels at the text floor, the secondary ones at the weaker floor.
pub fn editor_readable(p: &Palette) -> bool {
    contrast(p.strong, p.card) >= MIN_CONTRAST
        && contrast(p.text, p.card) >= MIN_CONTRAST
        && contrast(p.muted, p.card) >= 3.0
}

/// `color` towards white or black — whichever reads better on `card` — until
/// it holds `floor` on `card`. Pure white or black always does.
fn lift_to_floor(color: egui::Color32, card: egui::Color32, floor: f32) -> egui::Color32 {
    let toward = if contrast(card, egui::Color32::WHITE) >= contrast(card, egui::Color32::BLACK) {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    };
    let mut out = color;
    for t in (0..=20).map(|i| i as f32 / 20.0) {
        out = mix(color, toward, t);
        if contrast(out, card) >= floor {
            break;
        }
    }
    out
}

/// The visuals [`editor_palette`]'s result paints the widgets with. In follow
/// mode the page's own visuals already are them, so the swap the editor makes
/// with them only happens for a fallback.
pub fn editor_visuals(p: &Palette) -> egui::Visuals {
    visuals(p)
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

/// The six contrast levels. Standard is the theme as it is today; High is
/// today's High Contrast; the others hold contrast floors while moving glare
/// toward the background (Softer, Soft) or pushing it up (Enhanced, Strong).
/// Computed here in Rust so desktop and phone share one source of truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ContrastLevel {
    Softer,
    Soft,
    #[default]
    Standard,
    Enhanced,
    Strong,
    High,
}

impl ContrastLevel {
    pub const ALL: [Self; 6] = [
        Self::Softer,
        Self::Soft,
        Self::Standard,
        Self::Enhanced,
        Self::Strong,
        Self::High,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Softer => "Softer",
            Self::Soft => "Soft",
            Self::Standard => "Standard",
            Self::Enhanced => "Enhanced",
            Self::Strong => "Strong",
            Self::High => "High",
        }
    }
}

/// WCAG relative luminance of an opaque colour.
pub fn luminance(c: egui::Color32) -> f32 {
    let l = egui::Rgba::from(c);
    0.2126 * l.r() + 0.7152 * l.g() + 0.0722 * l.b()
}

/// Move `color` toward `target` until it reaches `floor` contrast against
/// `bg`, or `target` is reached. Never past what the floor needs.
pub fn to_floor(
    color: egui::Color32,
    target: egui::Color32,
    bg: egui::Color32,
    floor: f32,
) -> egui::Color32 {
    let mut out = color;
    let mut t = 0.0;
    while t < 1.0 && contrast(out, bg) < floor {
        t += 0.05;
        out = mix(color, target, t);
    }
    out
}

/// `color` as a solid read on `bg` at the palette's own direction: moved
/// toward white (dark palettes) or black (light) until it reaches `floor`
/// contrast against `bg`, never past what the floor needs. A colour that
/// already reads is returned unchanged. Used where a state colour paints a
/// fill or a mark that must stay legible on the theme's own surfaces.
pub fn readable_on(
    p: &Palette,
    color: egui::Color32,
    bg: egui::Color32,
    floor: f32,
) -> egui::Color32 {
    let target = if p.dark {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    };
    to_floor(color, target, bg, floor)
}

/// Move `color` toward the background `bg` until it reaches `floor` contrast
/// against `card`, then stop — the glare-down half of the middle levels. A
/// colour the theme already keeps at or below the floor is left alone: the
/// soft levels lower glare, they never raise readability past what the theme
/// has, and never lower it past the floor. The last mix still above the floor
/// is returned, so the floor always holds.
fn to_soft_floor(
    color: egui::Color32,
    bg: egui::Color32,
    card: egui::Color32,
    floor: f32,
) -> egui::Color32 {
    if contrast(color, card) <= floor {
        return color;
    }
    let mut best = color;
    let mut t = 0.0;
    while t < 1.0 {
        t += 0.05;
        let next = mix(color, bg, t);
        if contrast(next, card) <= floor {
            break;
        }
        best = next;
    }
    best
}

/// The palette a contrast level produces from the finished palette `p`.
/// Standard returns `p` unchanged; High is today's High Contrast (the theme's
/// accent on pure black/white); the others move the text and structure
/// colours — text, strong, button text, muted and the border — to their
/// floors: Softer and Soft tone glare toward the background and stop,
/// Enhanced pushes every text colour up, Strong moves the surfaces halfway to
/// High's black/white and pushes the text further.
pub fn level_palette(p: &Palette, theme: AppTheme, level: ContrastLevel) -> Palette {
    if level == ContrastLevel::High {
        return Palette::new(theme, p.dark, level);
    }
    let mut out = *p;
    out.level = level;
    levelize(&mut out, level);
    out
}

/// The contrast floors of a level: primary text (text, strong, button text),
/// secondary text (muted) and the border, each against the card.
const fn level_floors(level: ContrastLevel) -> Option<(f32, f32, f32)> {
    match level {
        ContrastLevel::Softer => Some((4.5, 3.0, 1.15)),
        ContrastLevel::Soft => Some((7.0, 4.5, 1.30)),
        ContrastLevel::Enhanced => Some((7.0, 7.0, 3.0)),
        ContrastLevel::Strong => Some((10.0, 10.0, 4.5)),
        ContrastLevel::Standard | ContrastLevel::High => None,
    }
}

/// How far Strong's surfaces move toward High's pure black/white, keeping the
/// theme's tint: halfway.
const STRONG_SURFACE_STEP: f32 = 0.5;

/// Move a palette's text and structure colours to a level's floors.
fn levelize(p: &mut Palette, level: ContrastLevel) {
    let Some((pf, sf, bf)) = level_floors(level) else {
        return;
    };
    let target = if p.dark {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    };
    match level {
        ContrastLevel::Softer | ContrastLevel::Soft => {
            // Tone the glare down: every colour toward the background,
            // stopping at the floor.
            let bg = p.surface;
            p.text = to_soft_floor(p.text, bg, p.card, pf);
            p.strong = to_soft_floor(p.strong, bg, p.card, pf);
            p.button_text = to_soft_floor(p.button_text, bg, p.card, pf);
            p.muted = to_soft_floor(p.muted, bg, p.card, sf);
            p.border = to_soft_floor(p.border, bg, p.card, bf);
        }
        ContrastLevel::Enhanced => {
            // Push every text colour up to the floor and make the border
            // visible, so Enhanced reads differently from Standard on every
            // theme.
            p.text = to_floor(p.text, target, p.card, pf);
            p.strong = to_floor(p.strong, target, p.card, pf);
            p.button_text = to_floor(p.button_text, target, p.card, pf);
            p.muted = to_floor(p.muted, target, p.card, sf);
            p.border = to_floor(p.border, target, p.card, bf);
        }
        ContrastLevel::Strong => {
            // The surfaces part of the way to High's pure black/white while
            // the theme keeps its tint, then every text colour to 10:1 and
            // the border to 4.5:1 on the new surfaces.
            let pure = if p.dark {
                egui::Color32::BLACK
            } else {
                egui::Color32::WHITE
            };
            p.surface = mix(p.surface, pure, STRONG_SURFACE_STEP);
            p.panel = mix(p.panel, pure, STRONG_SURFACE_STEP);
            p.card = mix(p.card, pure, STRONG_SURFACE_STEP);
            p.stripe = mix(p.stripe, pure, STRONG_SURFACE_STEP);
            p.button = mix(p.button, pure, STRONG_SURFACE_STEP);
            p.hover = mix(p.hover, pure, STRONG_SURFACE_STEP);
            p.text = to_floor(p.text, target, p.card, pf);
            p.strong = to_floor(p.strong, target, p.card, pf);
            p.button_text = to_floor(p.button_text, target, p.card, pf);
            p.muted = to_floor(p.muted, target, p.card, sf);
            p.border = to_floor(p.border, target, p.card, bf);
        }
        ContrastLevel::Standard | ContrastLevel::High => {}
    }
    *p = p.with_caption_tokens();
}

/// A state colour used as text at a contrast level, held to its floor: 3:1 at
/// Softer and Soft, 4.5:1 at Enhanced, 7:1 at Strong and High, untouched at
/// Standard. Every consumer that draws a state colour as text goes through
/// [`Palette::readable`], which applies this at the palette's own level.
pub fn state_text(p: &Palette, level: ContrastLevel, color: egui::Color32) -> egui::Color32 {
    let floor = match level {
        ContrastLevel::Softer | ContrastLevel::Soft => 3.0,
        ContrastLevel::Enhanced => 4.5,
        ContrastLevel::Strong | ContrastLevel::High => MIN_CONTRAST_HIGH,
        ContrastLevel::Standard => 0.0,
    };
    if floor <= 0.0 {
        return color;
    }
    let target = if p.dark {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    };
    to_floor(color, target, p.card, floor)
}

/// The eight colours a custom theme is built from. The full palette is
/// derived from these so one set drives the whole app; dark or light follows
/// the background's luminance. `good`, `warning` and `error` are the state
/// colours every consumer draws from, so a custom theme really drives them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaseColors {
    pub background: egui::Color32,
    pub card: egui::Color32,
    pub text: egui::Color32,
    pub secondary: egui::Color32,
    pub accent: egui::Color32,
    pub good: egui::Color32,
    pub warning: egui::Color32,
    pub error: egui::Color32,
}

/// A stored colour as `#rrggbb`; the form [`BaseColors::from_stored`] reads.
fn color_hex(c: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// `#rrggbb` or `rrggbb` as a colour; anything else is `None`, and the reader
/// falls back on its own colour alone.
fn parse_hex(text: &str) -> Option<egui::Color32> {
    let text = text.trim();
    let text = text.strip_prefix('#').unwrap_or(text);
    if text.len() != 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(text, 16).ok()?;
    Some(egui::Color32::from_rgb(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ))
}

impl BaseColors {
    pub fn dark(&self) -> bool {
        luminance(self.background) < 0.5
    }

    /// The eight colours of a built-in variant: where a custom slot starts
    /// when it copies one, and what "Reset to the copied theme" restores. The
    /// state colours are the app's own good/warning/error.
    pub fn from_builtin(theme: AppTheme, dark: bool) -> Self {
        let p = Palette::base(theme, dark);
        Self {
            background: p.surface,
            card: p.card,
            text: p.text,
            secondary: p.muted,
            accent: p.accent,
            good: p.good,
            warning: p.warning,
            error: p.error,
        }
    }

    /// A custom slot's colours as the app draws them: every colour that is
    /// stored unusable (missing, wrong type, not hex) falls back to the
    /// copied variant's own colour, alone — the rest of the slot and the rest
    /// of the file are untouched.
    pub fn from_stored(slot: &crate::settings::CustomTheme) -> Self {
        let builtin = Self::from_builtin(slot.copied.theme, slot.copied.dark);
        let c = &slot.colors;
        Self {
            background: parse_hex(&c.background).unwrap_or(builtin.background),
            card: parse_hex(&c.card).unwrap_or(builtin.card),
            text: parse_hex(&c.text).unwrap_or(builtin.text),
            secondary: parse_hex(&c.secondary).unwrap_or(builtin.secondary),
            accent: parse_hex(&c.accent).unwrap_or(builtin.accent),
            good: parse_hex(&c.good).unwrap_or(builtin.good),
            warning: parse_hex(&c.warning).unwrap_or(builtin.warning),
            error: parse_hex(&c.error).unwrap_or(builtin.error),
        }
    }

    /// The eight colours as `#rrggbb` text for the settings file.
    pub fn to_stored(self) -> crate::settings::CustomColors {
        crate::settings::CustomColors {
            background: color_hex(self.background),
            card: color_hex(self.card),
            text: color_hex(self.text),
            secondary: color_hex(self.secondary),
            accent: color_hex(self.accent),
            good: color_hex(self.good),
            warning: color_hex(self.warning),
            error: color_hex(self.error),
        }
    }

    /// The full palette this colour set produces, every other shade derived.
    pub fn palette(&self) -> Palette {
        let dark = self.dark();
        let bg = self.background;
        let card = self.card;
        let panel = mix(bg, card, 0.5);
        let stripe = mix(card, self.text, if dark { 0.07 } else { 0.05 });
        let button = mix(card, self.text, if dark { 0.08 } else { 0.05 });
        let hover = mix(button, self.text, if dark { 0.10 } else { 0.07 });
        let border = mix(card, self.text, if dark { 0.28 } else { 0.24 });
        Palette {
            dark,
            high_contrast: false,
            level: ContrastLevel::Standard,
            accent: self.accent,
            on_accent: text_on(self.accent),
            surface: bg,
            panel,
            card,
            snackbar: panel,
            stripe,
            button,
            hover,
            border,
            text: self.text,
            button_text: text_on(button),
            strong: self.text,
            muted: self.secondary,
            good: self.good,
            warning: self.warning,
            error: self.error,
            caption_hover: egui::Color32::TRANSPARENT,
            caption_pressed: egui::Color32::TRANSPARENT,
            caption_close_hover: egui::Color32::TRANSPARENT,
            caption_close_pressed: egui::Color32::TRANSPARENT,
            on_caption_close: egui::Color32::WHITE,
        }
        .with_caption_tokens()
    }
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

/// The family the real bold face is registered under, for [`bold_font`].
pub const BOLD_FAMILY: &str = "Bold";

/// The font definitions the app draws with: egui's defaults — the bundled
/// Ubuntu-Light proportional face and its emoji fallbacks — plus a real bold
/// weight.
///
/// egui's `.strong()` only picks the strong colour: none of the bundled fonts
/// is bold. The Shot Data table's bold columns therefore register Ubuntu
/// Bold, the matching face of Ubuntu-Light (same family, same Ubuntu Font
/// Licence 1.0 — see `assets/fonts/UFL.txt`), under [`BOLD_FAMILY`]. Its
/// fallbacks are Proportional's, so a character the bold face lacks still
/// finds the emoji fonts.
pub fn font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Ubuntu-Bold".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../assets/fonts/Ubuntu-Bold.ttf"
        ))),
    );
    fonts.families.insert(
        egui::FontFamily::Name(BOLD_FAMILY.into()),
        vec![
            "Ubuntu-Bold".to_owned(),
            "NotoEmoji-Regular".to_owned(),
            "emoji-icon-font".to_owned(),
        ],
    );
    fonts
}

/// Give `ctx` the app's fonts: the defaults plus the bold family. Called once
/// per egui context when it is created; every window shares its context, so
/// one call covers them all.
pub fn install_fonts(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
}

/// The real bold face at `size`: the [`BOLD_FAMILY`] family [`install_fonts`]
/// registers. For text that must read as bold — `.strong()` alone only
/// changes the colour.
pub fn bold_font(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name(BOLD_FAMILY.into()))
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
        .corner_radius(StyleTokens::of(ui.ctx()).button_corner())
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

/// For what cannot be undone, in the active theme's error colour.
pub fn danger_button(ctx: &egui::Context, label: &str) -> egui::Button<'static> {
    let fill = Palette::of(ctx).error;
    let text = egui::RichText::new(label).color(on_status(ctx, fill));
    egui::Button::new(text).fill(fill)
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

/// Draws the hamburger — three lines — centred in `rect`, like the other
/// `draw_*` icons: the egui font has no such glyph.
pub fn draw_menu_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let c = rect.center();
    // A fixed size, so the icon is the same crisp 14 px mark in every button
    // whatever its height; the y positions snap to whole pixels so the three
    // lines stay sharp.
    let half_w = 7.0_f32;
    let stroke = egui::Stroke::new(1.8_f32, color);
    for dy in [-4.5_f32, 0.0, 4.5] {
        let y = (c.y + dy).round();
        painter.line_segment(
            [egui::pos2(c.x - half_w, y), egui::pos2(c.x + half_w, y)],
            stroke,
        );
    }
}

/// The play triangle of the round play button, centred in `rect`.
pub fn draw_play_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let c = rect.center();
    let r = rect.height() * 0.26;
    // Nudged a little right, so the triangle looks centred in the circle.
    let pts = vec![
        c + egui::vec2(-r * 0.7 + r * 0.15, -r),
        c + egui::vec2(-r * 0.7 + r * 0.15, r),
        c + egui::vec2(r + r * 0.15, 0.0),
    ];
    painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
}

/// The two pause bars of the round play button, centred in `rect`.
pub fn draw_pause_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let c = rect.center();
    let bar_w = rect.height() * 0.12;
    let bar_h = rect.height() * 0.32;
    let gap = rect.height() * 0.10;
    for sign in [-1.0, 1.0] {
        let center = c + egui::vec2(sign * (bar_w + gap) / 2.0, 0.0);
        painter.rect_filled(
            egui::Rect::from_center_size(center, egui::vec2(bar_w, bar_h)),
            1.0,
            color,
        );
    }
}

/// The loop arrow of the round loop toggle, centred in `rect`: an arc with a
/// gap, closed by a filled head pointing along the clockwise tangent — the
/// egui font has no such glyph.
pub fn draw_loop_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let c = rect.center();
    let r = rect.height() * 0.22;
    let stroke = egui::Stroke::new(1.8_f32, color);
    // The arc, clockwise (the angle increases; the y axis points down), from
    // just past the gap around to just before it.
    let gap = std::f32::consts::FRAC_PI_3;
    let start = -std::f32::consts::FRAC_PI_4 + gap * 0.5;
    let end = start + (std::f32::consts::TAU - gap);
    const STEPS: usize = 28;
    let mut prev = egui::pos2(c.x + r * start.cos(), c.y + r * start.sin());
    for i in 1..=STEPS {
        let a = start + (end - start) * (i as f32 / STEPS as f32);
        let cur = egui::pos2(c.x + r * a.cos(), c.y + r * a.sin());
        painter.line_segment([prev, cur], stroke);
        prev = cur;
    }
    // The filled head at the end of the arc, pointing along the tangent of
    // the increasing angle.
    let dir = egui::vec2(-end.sin(), end.cos());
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

/// Card frame: the active style's surface, themed border, rounding and
/// padding (see [`StyleTokens::card_frame`]).
pub fn card(ui: &egui::Ui) -> egui::Frame {
    StyleTokens::of(ui.ctx()).card_frame(&Palette::of(ui.ctx()))
}

/// Width a [`card`] adds around its content (padding and border, both sides).
pub fn card_chrome(ctx: &egui::Context) -> f32 {
    let tokens = StyleTokens::of(ctx);
    2.0 * (tokens.card_margin as f32 + tokens.card_stroke.width)
}

fn style_id() -> egui::Id {
    egui::Id::new("mlm2pro_style_tokens")
}

/// The shape language of one [`DesignStyle`]: radii, border weight, padding
/// and how far the card surface sits from the page. Colours stay the
/// palette's; the style only reshapes and re-weights them, so every theme and
/// contrast level keeps its floors. [`apply`] installs it beside the palette
/// and [`card`], the pills, the banners and every widget read it from there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StyleTokens {
    pub style: DesignStyle,
    pub card_radius: f32,
    pub button_radius: f32,
    pub pill_radius: f32,
    pub toolbar_radius: f32,
    /// Card padding between the border and the content.
    pub card_margin: i8,
    /// The border width as a multiple of the contrast level's own width.
    pub border_width: f32,
    /// The card border: the palette's border colour at the style's width.
    pub card_stroke: egui::Stroke,
    /// How far the card fill moves from the palette's: positive toward the
    /// strong colour (more contrast against the page), negative toward the
    /// page. Ignored at High, which stays pure.
    pub card_lift: f32,
    /// 1.0 is the normal density; below 1.0 tightens horizontal padding and
    /// spacing, above loosens them.
    pub compact_density_scale: f32,
}

impl StyleTokens {
    pub fn new(style: DesignStyle, palette: &Palette) -> Self {
        // (card, button, pill, toolbar radius, margin, border multiple, lift, density)
        let (card, button, pill, toolbar, margin, border, lift, density) = match style {
            // Today's look: the reference every other style is measured from.
            DesignStyle::LiquidSlate => (
                CORNER_RADIUS,
                2.0,
                11.0,
                TOOLBAR_CORNER_RADIUS,
                14,
                1.0,
                0.0,
                1.0,
            ),
            DesignStyle::NordicPrecision => (4.0, 2.0, 6.0, 4.0, 12, 1.0, -0.15, 1.0),
            DesignStyle::TourBroadcast => (2.0, 1.0, 4.0, 2.0, 16, 1.5, 0.12, 1.0),
            DesignStyle::ObsidianGlass => (14.0, 8.0, 14.0, 12.0, 16, 0.75, 0.08, 1.0),
            DesignStyle::SoftStudio => (12.0, 8.0, 12.0, 10.0, 18, 0.75, -0.3, 1.1),
            DesignStyle::TacticalPro => (0.0, 0.0, 2.0, 0.0, 10, 1.25, 0.18, 0.85),
        };
        let level_width = palette.border_stroke().width;
        // High keeps its full width so the outlines stay unmistakable.
        let width = if palette.level == ContrastLevel::High {
            level_width.max(border * 1.0)
        } else {
            (level_width * border).max(0.75)
        };
        Self {
            style,
            card_radius: card,
            button_radius: button,
            pill_radius: pill,
            toolbar_radius: toolbar,
            card_margin: margin,
            border_width: border,
            card_stroke: egui::Stroke::new(width, palette.border),
            card_lift: if palette.high_contrast { 0.0 } else { lift },
            compact_density_scale: density,
        }
    }

    /// The tokens [`apply`] installed; the default style's before one is.
    pub fn of(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp(style_id()))
            .unwrap_or_else(|| Self::new(DesignStyle::default(), &Palette::of(ctx)))
    }

    pub fn button_corner(&self) -> egui::CornerRadius {
        egui::CornerRadius::same(self.button_radius.round() as u8)
    }

    /// The card fill of the style: the palette's card moved by `card_lift`.
    pub fn card_fill(&self, palette: &Palette) -> egui::Color32 {
        if self.card_lift >= 0.0 {
            mix(palette.card, palette.strong, self.card_lift)
        } else {
            mix(palette.card, palette.surface, -self.card_lift)
        }
    }

    pub fn card_frame(&self, palette: &Palette) -> egui::Frame {
        egui::Frame::new()
            .fill(self.card_fill(palette))
            .stroke(self.card_stroke)
            .corner_radius(self.card_radius)
            .inner_margin(egui::Margin::same(self.card_margin))
    }

    /// Frame of popups, menus and floating bars: the panel colour, the
    /// style's border and card rounding, a little less padding than a card.
    pub fn popup_frame(&self, palette: &Palette) -> egui::Frame {
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(self.card_stroke)
            .corner_radius(self.card_radius)
            .inner_margin(egui::Margin::same((self.card_margin - 4).max(4)))
    }

    /// Widget rounding and the window frame, applied on top of [`visuals`].
    fn shape_visuals(&self, v: &mut egui::Visuals) {
        let r = self.button_corner();
        let w = &mut v.widgets;
        for state in [
            &mut w.noninteractive,
            &mut w.inactive,
            &mut w.hovered,
            &mut w.active,
            &mut w.open,
        ] {
            state.corner_radius = r;
        }
        // egui's own window rounding is 6, two under today's card radius.
        v.window_corner_radius =
            egui::CornerRadius::same((self.card_radius - 2.0).max(0.0).round() as u8);
        v.menu_corner_radius = v.window_corner_radius;
        v.window_stroke.width = self.card_stroke.width;
    }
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
    let preferred = text_on(banner_bg);
    let other = if preferred == egui::Color32::WHITE {
        egui::Color32::BLACK
    } else {
        egui::Color32::WHITE
    };
    // The banner's own choice keeps the ring off the banner; when that
    // leaves the ring too close to its fill (a mid-grey banner), the other
    // pole is used if it still reaches 4.5:1 on the banner.
    let ring = if contrast(preferred, fill) >= RING_FILL_FLOOR
        || contrast(other, banner_bg) < MIN_CONTRAST
        || contrast(other, fill) <= contrast(preferred, fill)
    {
        preferred
    } else {
        other
    };
    (fill, text_on(fill), ring)
}

/// The least contrast the thin ring keeps against its own badge fill.
const RING_FILL_FLOOR: f32 = 2.5;

/// The pill itself. The response covers the badge, so hover text can attach.
fn pill_response(ui: &mut egui::Ui, text: &str, color: egui::Color32) -> egui::Response {
    let text = if text.is_empty() { "--" } else { text };
    egui::Frame::new()
        .fill(color)
        .corner_radius(StyleTokens::of(ui.ctx()).pill_radius)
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
                egui::pos2(
                    bolt.left() + p[0] * bolt.width(),
                    bolt.top() + p[1] * bolt.height(),
                )
            });
            ui.painter().add(egui::Shape::convex_polygon(
                points.to_vec(),
                ink,
                egui::Stroke::NONE,
            ));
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

/// Compact metric card tile used in Last Shot summary and Shot Replay metrics.
/// Returns the tile's response, so callers can put a hover text over the
/// Reusable state for "hold button for N seconds to open hidden panel".
#[derive(Debug, Default)]
pub struct HoldButtonState {
    start: Option<Instant>,
    triggered: bool,
}

impl HoldButtonState {
    /// Update hold state from a button response; returns `true` on the frame
    /// the hold threshold is crossed.
    ///
    /// "Held" is the response's pointer-down flag *or* the pointer being
    /// down over the button: egui sets that flag in its post-pass, after the
    /// widget code has run, so on the frame a press lands the flag is still
    /// false — and a perfectly still press would then start no hold at all,
    /// because nothing would ask for the next frame. The pressed-over state
    /// starts the chain; [`Self::update`]'s repaint request carries it.
    pub fn update(&mut self, resp: &egui::Response, hold_duration: Duration) -> bool {
        // egui forgets a press as a click once it lasts longer than
        // `max_click_duration` (0.8 s): the response then reports neither
        // "pointer down on" nor "hovered" although the button is still held
        // on the widget, so a hold of seconds cannot lean on those flags.
        // Once a hold has started it lasts while the primary button is down
        // and the pointer is inside the button's rectangle (it may move
        // there); leaving the rectangle or letting go ends it.
        let (down, pressed, pos) = resp.ctx.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.primary_pressed(),
                i.pointer.latest_pos(),
            )
        });
        let inside = pos.is_some_and(|p| resp.rect.contains(p));
        let held = if self.start.is_some() {
            down && inside
        } else {
            resp.is_pointer_button_down_on() || (down && inside && (pressed || resp.hovered()))
        };
        if held {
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
            if self.first {
                "creating it"
            } else {
                "preparing"
            },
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
    let already_frameless = builder.decorations == Some(false);
    let title = builder.title.clone().unwrap_or_default();

    let first = is_first_frame(parent_ctx, viewport_id);
    let hide_title_bar = if already_frameless {
        false
    } else {
        super::window_chrome::sub_window_hide_title_bar(parent_ctx, viewport_id, first)
    };
    super::window_chrome::mark_sub_window_shown(parent_ctx, viewport_id);
    let builder =
        super::window_chrome::main_viewport(builder, hide_title_bar).with_transparent(false);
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
                if hide_title_bar
                    && super::window_chrome::sub_window_title_bar(vp_ctx, viewport_id, &title)
                {
                    still_open = false;
                    return;
                }
                let bg = Palette::of(vp_ctx).surface;
                egui::CentralPanel::default()
                    .frame(egui::Frame::central_panel(&vp_ctx.style()).fill(bg))
                    .show(vp_ctx, |ui| {
                        body(vp_ctx, ui);
                    });
                if hide_title_bar && super::window_chrome::draws_window_buttons() {
                    super::window_chrome::draw_window_border(vp_ctx);
                    super::window_chrome::edge_resize_zones(vp_ctx);
                }
            });
            content += content_started.elapsed();
        });
    });

    if !still_open {
        super::window_chrome::clear_sub_window_hide_title_bar(parent_ctx, viewport_id);
    }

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

/// The active theme's state colours, as its own palette holds them: a
/// built-in's are [`OK`], [`WARN`] and [`DANGER`], a custom theme's are the
/// colours the user picked.
pub fn good(ctx: &egui::Context) -> egui::Color32 {
    Palette::of(ctx).good
}
pub fn warn(ctx: &egui::Context) -> egui::Color32 {
    Palette::of(ctx).warning
}
pub fn error(ctx: &egui::Context) -> egui::Color32 {
    Palette::of(ctx).error
}

/// The idle grey of a status bar or channel pill: the palette's muted text
/// colour blended 70% into the panel, the same formula as the phone page's
/// `--idle`.
///
/// A mid-grey between about 3.8:1 and 4.5:1 against black leaves no ring
/// colour that clears both the banner (4.5:1) and a bright badge fill (2.5:1),
/// so a darker result is lifted toward white until it reaches 4.6:1 against
/// black; the ring on this banner is then black.
///
/// In a high-contrast palette the grey is pushed to the palette's own end of
/// the scale (lighter in dark, darker in light) until [`on_idle`] reads on it
/// at [`MIN_CONTRAST_HIGH`].
pub fn idle(p: &Palette) -> egui::Color32 {
    let base = mix(p.panel, p.muted, 0.7);
    let (white, black) = (egui::Color32::WHITE, egui::Color32::BLACK);
    if p.high_contrast {
        return if p.dark {
            to_floor(base, white, black, MIN_CONTRAST_HIGH)
        } else {
            to_floor(base, black, white, MIN_CONTRAST_HIGH)
        };
    }
    to_floor(base, white, black, 4.6)
}

/// Text on the idle grey: the web page's `--on-idle`.
pub fn on_idle(p: &Palette) -> egui::Color32 {
    text_on(idle(p))
}

/// Text on the `error` fill: the web page's `--on-danger`.
pub fn on_danger(p: &Palette) -> egui::Color32 {
    text_on(p.error)
}

/// The mid band of the RSSI and battery colours: the theme's warning colour,
/// never the accent (which can equal the error or the good colour).
fn mid_band(p: &Palette) -> egui::Color32 {
    p.warning
}

/// The settings list's category squares, in the page's order: name, fill and
/// ink. The fill is the old CSS mix of the palette's own colours, nudged
/// (darker under white ink, lighter under black) until its ink reads at the
/// level's floor; the glyph is drawn in that ink.
pub const CATEGORY_TILES: [&str; 10] = [
    "device", "monitor", "sim", "putt", "replay", "lastshot", "home", "storage", "app", "adv",
];

pub fn category_tiles(p: &Palette) -> [(egui::Color32, egui::Color32); 10] {
    let floor = p.min_contrast();
    let bases = [
        mix(p.panel, p.muted, 0.7),
        p.accent,
        mix(p.accent, p.error, 0.4),
        p.good,
        p.error,
        mix(p.warning, p.error, 0.3),
        mix(p.accent, p.good, 0.5),
        mix(p.accent, p.muted, 0.35),
        mix(p.panel, p.muted, 0.7),
        mix(p.panel, p.muted, 0.7),
    ];
    bases.map(|base| {
        let (white, black) = (egui::Color32::WHITE, egui::Color32::BLACK);
        let ink = text_on(base);
        let fill = if ink == white {
            to_floor(base, black, ink, floor)
        } else {
            to_floor(base, white, ink, floor)
        };
        (fill, ink)
    })
}

/// Color a BLE RSSI value in dBm (the theme's good, accent and error).
pub fn rssi_color(ctx: &egui::Context, rssi_text: &str) -> egui::Color32 {
    let palette = Palette::of(ctx);
    let Ok(val) = rssi_text.trim().parse::<i32>() else {
        return idle(&palette);
    };
    if val <= -80 {
        palette.error
    } else if val <= -55 {
        mid_band(&palette)
    } else {
        palette.good
    }
}

/// Color a battery percentage (`< 15%` error, `< 50%` accent, `>= 50%` good).
/// Crucially, `0%` renders as the error colour, never the good one.
pub fn battery_color(ctx: &egui::Context, battery_text: &str) -> egui::Color32 {
    let palette = Palette::of(ctx);
    let trimmed = battery_text.trim().trim_end_matches('%');
    let Ok(val) = trimmed.parse::<i32>() else {
        return idle(&palette);
    };
    if val < 15 {
        palette.error
    } else if val < 50 {
        mid_band(&palette)
    } else {
        palette.good
    }
}

#[cfg(test)]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Color a textual connection/device status string (no per-frame allocation),
/// in the active theme's state colours.
#[cfg(test)]
pub fn status_color(ctx: &egui::Context, status: &str) -> egui::Color32 {
    let trimmed = status.trim();
    if trimmed.ends_with('%') {
        return battery_color(ctx, trimmed);
    }
    if let Ok(val) = trimmed.parse::<i32>() {
        return if val < 0 {
            rssi_color(ctx, trimmed)
        } else {
            battery_color(ctx, trimmed)
        };
    }

    let palette = Palette::of(ctx);
    if contains_ascii_ci(trimmed, "failed")
        || contains_ascii_ci(trimmed, "error")
        || contains_ascii_ci(trimmed, "expired")
    {
        palette.error
    } else if contains_ascii_ci(trimmed, "disconnected")
        || contains_ascii_ci(trimmed, "not connected")
    {
        palette.warning
    } else if contains_ascii_ci(trimmed, "connected") || contains_ascii_ci(trimmed, "success") {
        palette.good
    } else {
        idle(&palette)
    }
}

/// The same banner, coloured from a [`crate::status::Tone`] instead of the
/// text: the three status bars pass the tone of the state they show, so the
/// desktop banner and the phone page colour it from one table. `text` is the
/// fixed phrase both surfaces show; `hover` carries the driver's own words
/// on the desktop, where they stay, and never travels to the phone.
pub fn status_banner_toned(
    ui: &mut egui::Ui,
    text: &str,
    tone: crate::status::Tone,
    size: f32,
    badges: impl FnOnce(&mut egui::Ui, egui::Color32),
    hover: &str,
) {
    banner_on_bg(ui, text, size, badges, tone.color(ui.ctx()), hover);
}

fn banner_on_bg(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    badges: impl FnOnce(&mut egui::Ui, egui::Color32),
    bg: egui::Color32,
    hover: &str,
) {
    let fg = on_status(ui.ctx(), bg);
    let frame = egui::Frame::new()
        .fill(bg)
        .corner_radius(StyleTokens::of(ui.ctx()).card_radius)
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
            .on_hover_text(if hover.is_empty() { display } else { hover });
        });
    });
}

/// Brand colours: the few that belong to someone else and are not themed.
pub mod brand {
    /// Ko-fi's blue, the support button's fill.
    pub const KOFI_BLUE: eframe::egui::Color32 = eframe::egui::Color32::from_rgb(41, 171, 226);
}

/// The one letterbox colour behind every video and camera preview: the
/// page colour pushed almost to black (pure black at High), so a frame's
/// own picture stands out and every window agrees.
pub fn video_bg(palette: &Palette) -> egui::Color32 {
    if palette.high_contrast {
        egui::Color32::BLACK
    } else {
        mix(palette.surface, egui::Color32::BLACK, 0.85)
    }
}

/// A black scrim over video footage at the given alpha (0..=255): the
/// overlays' label plates and the replay popup's panes sit on it.
pub fn video_scrim(alpha: u8) -> egui::Color32 {
    egui::Color32::from_black_alpha(alpha)
}

/// Text and strokes over video footage: light whatever the theme, so they
/// read on any picture the camera or the replay delivers.
pub fn video_text() -> egui::Color32 {
    egui::Color32::WHITE
}

/// The tint of a painted camera or replay picture: white multiplies nothing,
/// the picture's own colours come through.
pub fn image_tint() -> egui::Color32 {
    egui::Color32::WHITE
}

// CONTENT_COLOR: the marks the putting tracker and the Impact Vision overlay
// paint over camera and clip footage. They are derived from the palette (so
// they follow the theme and its dark/light and contrast level) and then
// lifted toward white until they read on dark footage.

/// Contrast every mark over footage must reach against black.
const FOOTAGE_FLOOR: f32 = 4.5;

/// `color` as a mark over video footage: lifted toward white until it
/// reaches [`FOOTAGE_FLOOR`] against black; at High, pushed to 7:1.
fn footage_ink(p: &Palette, color: egui::Color32) -> egui::Color32 {
    let floor = if p.high_contrast {
        MIN_CONTRAST_HIGH
    } else {
        FOOTAGE_FLOOR
    };
    to_floor(color, video_text(), egui::Color32::BLACK, floor)
}

/// The marks the putting tracker paints over the camera picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PuttingMarks {
    /// A ball the tracker ignores on purpose: its ring and label.
    pub ignored_ball: egui::Color32,
    /// The guided-calibration marks.
    pub calib: egui::Color32,
    /// The start zone outline (and, faint, its fill).
    pub start_zone: egui::Color32,
    /// The tracking zone outline.
    pub track_zone: egui::Color32,
    /// The trail behind the ball.
    pub trail: egui::Color32,
    /// The ring around the detected ball.
    pub ball_ring: egui::Color32,
    /// The crosshair through the detected ball.
    pub ball_cross: egui::Color32,
}

impl PuttingMarks {
    pub fn new(p: &Palette) -> Self {
        let white = video_text();
        Self {
            ignored_ball: footage_ink(p, mix(p.warning, p.error, 0.4)),
            calib: footage_ink(p, mix(p.error, white, 0.45)),
            start_zone: footage_ink(p, p.good),
            track_zone: footage_ink(p, mix(p.accent, white, 0.4)),
            trail: footage_ink(p, p.warning),
            ball_ring: footage_ink(p, mix(p.good, white, 0.5)),
            ball_cross: footage_ink(p, p.error),
        }
    }

    pub fn of(ctx: &egui::Context) -> Self {
        Self::new(&Palette::of(ctx))
    }

    /// The fill of the start zone: its outline colour at a low alpha.
    pub fn start_zone_fill(&self) -> egui::Color32 {
        let c = self.start_zone;
        egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 28)
    }
}

/// The Impact Vision overlay's marks over the clip (see `impact_overlay`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImpactMarks {
    /// The ball trail's circles and crosshair.
    pub ball: egui::Color32,
    /// The clubhead contour.
    pub contour: egui::Color32,
    /// The head centre.
    pub head: egui::Color32,
    /// The toe keypoint.
    pub toe: egui::Color32,
    /// The shaft-head joint.
    pub joint: egui::Color32,
}

impl ImpactMarks {
    pub fn new(p: &Palette) -> Self {
        let white = video_text();
        Self {
            ball: footage_ink(p, p.good),
            contour: footage_ink(p, mix(p.error, white, 0.5)),
            head: footage_ink(p, p.error),
            toe: footage_ink(p, p.warning),
            joint: footage_ink(p, mix(p.accent, white, 0.7)),
        }
    }

    pub fn of(ctx: &egui::Context) -> Self {
        Self::new(&Palette::of(ctx))
    }

    /// The ball trail's line: the ball colour, see-through enough to read as
    /// a path.
    pub fn trail(&self) -> egui::Color32 {
        let c = self.ball;
        egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 150)
    }
}

/// Dim status text over the video window ("Camera stopped", a pump's
/// status): grey, so it sits behind the picture's own colours.
pub fn video_dim_text() -> egui::Color32 {
    egui::Color32::GRAY
}

/// Text on the always-dark snackbar toast: the palette's own `snackbar`
/// doc says "always dark, for white text", in every theme.
pub fn snackbar_text() -> egui::Color32 {
    egui::Color32::WHITE
}

/// The colour of a galley used only for measuring text width: the width
/// does not depend on the colour, and painted text always uses its own
/// semantic token.
pub fn measure_text() -> egui::Color32 {
    egui::Color32::WHITE
}

/// "No fill": the transparent sentinel, for the places that compare a
/// rect's fill or leave one unset.
pub fn transparent() -> egui::Color32 {
    egui::Color32::TRANSPARENT
}

/// The QR code's two colours: a machine reads the code, so high-contrast
/// black on white in every theme, never the page colours.
pub const QR_BACKGROUND: egui::Color32 = egui::Color32::WHITE;
pub const QR_MODULE: egui::Color32 = egui::Color32::BLACK;

/// The optimizer marker's core: pure white on a dark card, pure black on
/// a light one, so the marker reads on the band and the track in every
/// theme.
pub fn marker_core(p: &Palette) -> egui::Color32 {
    if p.dark {
        egui::Color32::WHITE
    } else {
        egui::Color32::BLACK
    }
}

/// Pass-throughs for the driver's protocol colour constants, which are
/// stored as raw bytes next to the protocol they come from: they build a
/// `Color32` without inventing a theme colour of their own.
pub fn from_rgb_bytes(c: [u8; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(c[0], c[1], c[2])
}

pub fn from_rgba_bytes(c: [u8; 3], a: u8) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], a)
}

/// The accent of a Ball, Club or Flight value card: the theme's accent, good
/// and warning (warmed 30% toward error so it stays apart from an orange
/// accent) colours; the phone page's monitor, putting and last-shot
/// category squares use the same three, held to 3:1 against the card so the
/// stripe reads at every contrast level; the label always names the value,
/// so the colour is never the only cue.
pub fn metric_group_color(
    group: crate::ui::shot_metrics::MetricGroup,
    palette: &Palette,
) -> egui::Color32 {
    use crate::ui::shot_metrics::MetricGroup;
    let base = match group {
        MetricGroup::Ball => palette.accent,
        MetricGroup::Club => palette.good,
        MetricGroup::Flight => mix(palette.warning, palette.error, 0.3),
    };
    readable_on(palette, base, palette.card, 3.0)
}

/// Text on a solid warning fill, drawn dark or light by the fill itself.
pub fn on_warn(fill: egui::Color32) -> egui::Color32 {
    text_on(fill)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every style has its own shape: no two share the whole token set, the
    /// default is today's look, and the card frame follows the tokens.
    #[test]
    fn style_tokens_differ_between_all_six_styles() {
        for level in ContrastLevel::ALL {
            let p = Palette::new(AppTheme::Default, true, level);
            let all: Vec<StyleTokens> = DesignStyle::ALL
                .iter()
                .map(|s| StyleTokens::new(*s, &p))
                .collect();
            for (i, a) in all.iter().enumerate() {
                for b in &all[i + 1..] {
                    assert_ne!(a, b, "{level:?}: {:?} vs {:?}", a.style, b.style);
                    if level != ContrastLevel::High {
                        let shape = |t: &StyleTokens| {
                            (t.card_radius as i32, t.card_margin, t.pill_radius as i32)
                        };
                        assert_ne!(shape(a), shape(b), "{:?} vs {:?}", a.style, b.style);
                    }
                }
            }
        }
        let p = Palette::new(AppTheme::Default, true, ContrastLevel::Standard);
        let base = StyleTokens::new(DesignStyle::LiquidSlate, &p);
        assert_eq!(base.card_radius, CORNER_RADIUS);
        assert_eq!(base.card_margin, 14);
        assert_eq!(base.card_stroke, p.border_stroke());
        assert_eq!(base.card_fill(&p), p.card);
        assert_eq!(base.compact_density_scale, 1.0);
    }

    /// Applying a style installs its tokens: cards and widgets change shape at
    /// once, and High keeps its pure surfaces.
    #[test]
    fn apply_installs_the_style_tokens() {
        let ctx = egui::Context::default();
        let source = ThemeSource::Builtin {
            theme: AppTheme::Default,
            dark: true,
        };
        let mut chromes = Vec::new();
        for style in DesignStyle::ALL {
            apply(&ctx, (source, ContrastLevel::Standard, style));
            assert_eq!(StyleTokens::of(&ctx).style, style);
            chromes.push(card_chrome(&ctx) as i32);
            assert_eq!(
                ctx.style().visuals.widgets.inactive.corner_radius,
                StyleTokens::of(&ctx).button_corner()
            );
        }
        chromes.sort_unstable();
        chromes.dedup();
        assert!(
            chromes.len() >= 4,
            "styles pad cards differently: {chromes:?}"
        );
        apply(&ctx, (source, ContrastLevel::High, DesignStyle::SoftStudio));
        let p = Palette::of(&ctx);
        assert_eq!(
            StyleTokens::of(&ctx).card_fill(&p),
            p.card,
            "High stays pure"
        );
    }

    /// The shared video background and the group colours come from the palette.
    #[test]
    fn video_background_and_metric_colors_are_tokens() {
        let dark = Palette::new(AppTheme::Default, true, ContrastLevel::Standard);
        let high = Palette::new(AppTheme::Default, true, ContrastLevel::High);
        assert!(luminance(video_bg(&dark)) < 0.02);
        assert_eq!(video_bg(&high), egui::Color32::BLACK);
        use crate::ui::shot_metrics::MetricGroup;
        let light = Palette::new(AppTheme::Default, false, ContrastLevel::Standard);
        for p in [dark, light] {
            let colors = [MetricGroup::Ball, MetricGroup::Club, MetricGroup::Flight]
                .map(|g| metric_group_color(g, &p));
            assert!(colors[0] != colors[1] && colors[1] != colors[2] && colors[0] != colors[2]);
        }
    }

    fn dist(a: egui::Color32, b: egui::Color32) -> i32 {
        (a.r() as i32 - b.r() as i32).abs()
            + (a.g() as i32 - b.g() as i32).abs()
            + (a.b() as i32 - b.b() as i32).abs()
    }

    fn all_distinct(name: &str, colors: &[egui::Color32], min: i32) {
        for (i, a) in colors.iter().enumerate() {
            for (j, b) in colors.iter().enumerate().skip(i + 1) {
                assert!(
                    dist(*a, *b) >= min,
                    "{name}: marks {i} and {j}: {a:?} {b:?}"
                );
            }
        }
    }

    /// The overlay, putting and metric-group colours come from the palette:
    /// they differ between themes, stay apart from each other and keep their
    /// contrast floors.
    #[test]
    fn derived_marks_follow_the_palette_and_keep_their_floors() {
        use crate::ui::shot_metrics::MetricGroup;
        let levels = [
            ContrastLevel::Standard,
            ContrastLevel::Enhanced,
            ContrastLevel::High,
        ];
        let mut impact_seen = Vec::new();
        let mut putting_seen = Vec::new();
        let mut group_seen = Vec::new();
        let mut idle_seen = Vec::new();
        for theme in AppTheme::ALL {
            for dark in [true, false] {
                for level in levels {
                    let p = Palette::new(theme, dark, level);
                    let name = format!("{theme:?} dark={dark} {level:?}");
                    let floor = if level == ContrastLevel::High {
                        MIN_CONTRAST_HIGH
                    } else {
                        FOOTAGE_FLOOR
                    };
                    let im = ImpactMarks::new(&p);
                    let impact = [im.ball, im.contour, im.head, im.toe, im.joint];
                    let pm = PuttingMarks::new(&p);
                    let putting = [
                        pm.start_zone,
                        pm.track_zone,
                        pm.trail,
                        pm.ball_ring,
                        pm.ball_cross,
                        pm.ignored_ball,
                        pm.calib,
                    ];
                    for c in impact.iter().chain(putting.iter()) {
                        assert!(
                            contrast(*c, egui::Color32::BLACK) >= floor - 0.05,
                            "{name}: {c:?} over footage"
                        );
                    }
                    all_distinct(&name, &impact, 25);
                    // The ring is the start zone's lighter sibling on purpose.
                    all_distinct(&name, &putting[1..], 25);
                    let groups = [MetricGroup::Ball, MetricGroup::Club, MetricGroup::Flight]
                        .map(|g| metric_group_color(g, &p));
                    for g in groups {
                        assert!(contrast(g, p.card) >= 3.0 - 0.05, "{name}: group {g:?}");
                    }
                    all_distinct(&name, &groups, 25);
                    if level == ContrastLevel::Standard {
                        impact_seen.push(impact);
                        putting_seen.push(putting);
                        group_seen.push(groups);
                        idle_seen.push(idle(&p));
                    }
                }
            }
        }
        assert!(impact_seen.windows(2).any(|w| w[0] != w[1]), "impact marks");
        assert!(
            putting_seen.windows(2).any(|w| w[0] != w[1]),
            "putting marks"
        );
        assert!(group_seen.windows(2).any(|w| w[0] != w[1]), "metric groups");
        assert!(idle_seen.windows(2).any(|w| w[0] != w[1]), "idle grey");
        let dark = Palette::new(AppTheme::Default, true, ContrastLevel::Standard);
        let light = Palette::new(AppTheme::Default, false, ContrastLevel::Standard);
        assert_ne!(idle(&dark), idle(&light));
        let sunset = Palette::new(AppTheme::Sunset, true, ContrastLevel::Standard);
        assert_ne!(ImpactMarks::new(&dark), ImpactMarks::new(&sunset));
        assert_ne!(PuttingMarks::new(&dark), PuttingMarks::new(&sunset));
        assert_ne!(
            metric_group_color(crate::ui::shot_metrics::MetricGroup::Ball, &dark),
            metric_group_color(crate::ui::shot_metrics::MetricGroup::Ball, &sunset)
        );
    }

    /// Accent of the `Default` theme.
    const ACCENT: egui::Color32 = egui::Color32::from_rgb(56, 152, 236);

    fn all_palettes() -> impl Iterator<Item = (String, Palette)> {
        AppTheme::ALL.into_iter().flat_map(|theme| {
            [
                (true, ContrastLevel::Standard),
                (false, ContrastLevel::Standard),
                (true, ContrastLevel::High),
                (false, ContrastLevel::High),
            ]
            .map(|(dark, level)| {
                (
                    format!("{theme:?} dark={dark} level={level:?}"),
                    Palette::new(theme, dark, level),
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

    /// Every level holds its floors on every theme and variant: primary and
    /// secondary text, button text and borders reach the ratio the level
    /// promises — or the theme already kept them below it, which the soft
    /// levels never raise — Standard is the theme untouched, High is the pure
    /// black/white look, and Enhanced, Strong and High are each visibly
    /// different from the level before them.
    #[test]
    fn contrast_levels_meet_their_floors() {
        for theme in AppTheme::ALL {
            for dark in [true, false] {
                let base = Palette::new(theme, dark, ContrastLevel::Standard);
                let name = format!("{} dark={dark}", theme.name());
                let std = level_palette(&base, theme, ContrastLevel::Standard);
                assert_eq!(std, base, "{name}: Standard must be the theme untouched");
                let high = level_palette(&base, theme, ContrastLevel::High);
                assert!(
                    high.high_contrast && high.level == ContrastLevel::High,
                    "{name}: High is the high-contrast look"
                );
                // Softer and Soft tone glare toward the background and stop at
                // their floors; a colour the theme already keeps below a floor
                // is left alone, never raised.
                for (level, pf, sf, bf) in [
                    (ContrastLevel::Softer, 4.5, 3.0, 1.15),
                    (ContrastLevel::Soft, 7.0, 4.5, 1.30),
                ] {
                    let p = level_palette(&base, theme, level);
                    assert_eq!(p.level, level, "{name} {level:?}");
                    for (what, out, std_c, floor) in [
                        (
                            "text",
                            contrast(p.text, p.card),
                            contrast(base.text, p.card),
                            pf,
                        ),
                        (
                            "strong",
                            contrast(p.strong, p.card),
                            contrast(base.strong, p.card),
                            pf,
                        ),
                        (
                            "button_text",
                            contrast(p.button_text, p.card),
                            contrast(base.button_text, p.card),
                            pf,
                        ),
                        (
                            "muted",
                            contrast(p.muted, p.card),
                            contrast(base.muted, p.card),
                            sf,
                        ),
                        (
                            "border",
                            contrast(p.border, p.card),
                            contrast(base.border, p.card),
                            bf,
                        ),
                    ] {
                        if std_c >= floor {
                            assert!(
                                out >= floor - 0.01,
                                "{name} {level:?}: {what} {out:.2} < {floor}"
                            );
                            assert!(out <= std_c + 0.01, "{name} {level:?}: {what} was raised");
                        } else {
                            assert!(
                                (out - std_c).abs() < 0.01,
                                "{name} {level:?}: {what} below its floor was changed"
                            );
                        }
                    }
                }
                // Enhanced and Strong push every text colour up to their
                // floors and make the border visible.
                for (level, tf, bf) in [
                    (ContrastLevel::Enhanced, 7.0, 3.0),
                    (ContrastLevel::Strong, 10.0, 4.5),
                ] {
                    let p = level_palette(&base, theme, level);
                    assert_eq!(p.level, level, "{name} {level:?}");
                    for (what, c) in [
                        ("text", p.text),
                        ("strong", p.strong),
                        ("button_text", p.button_text),
                        ("muted", p.muted),
                    ] {
                        let ratio = contrast(c, p.card);
                        assert!(
                            ratio >= tf - 0.01,
                            "{name} {level:?}: {what} {ratio:.2} < {tf}"
                        );
                    }
                    let b = contrast(p.border, p.card);
                    assert!(b >= bf - 0.01, "{name} {level:?}: border {b:.2} < {bf}");
                    assert_ne!(
                        p, base,
                        "{name}: {level:?} must be visibly different from Standard"
                    );
                }
                let enh = level_palette(&base, theme, ContrastLevel::Enhanced);
                let strong = level_palette(&base, theme, ContrastLevel::Strong);
                assert_ne!(
                    strong, enh,
                    "{name}: Strong must be visibly different from Enhanced"
                );
                assert_ne!(
                    high, strong,
                    "{name}: High must be visibly different from Strong"
                );
                // State colours used as text reach their level's floor.
                for status in [OK, WARN, DANGER] {
                    assert!(
                        contrast(state_text(&enh, ContrastLevel::Enhanced, status), enh.card)
                            >= 4.5 - 0.01,
                        "{name}: Enhanced state {status:?}"
                    );
                    assert!(
                        contrast(
                            state_text(&strong, ContrastLevel::Strong, status),
                            strong.card
                        ) >= 7.0 - 0.01,
                        "{name}: Strong state {status:?}"
                    );
                    assert!(
                        contrast(state_text(&high, ContrastLevel::High, status), high.card)
                            >= 7.0 - 0.01,
                        "{name}: High state {status:?}"
                    );
                }
                // Strong's border is thicker than Standard's but thinner than
                // High's; High alone is fully thick.
                assert_eq!(base.border_stroke().width, 1.0, "{name}");
                assert_eq!(strong.border_stroke().width, 1.5, "{name}");
                assert_eq!(high.border_stroke().width, 2.0, "{name}");
            }
        }
    }

    /// The mean WCAG contrast of the five text and structure colours on the
    /// card: the level's overall contrast, whatever the theme.
    fn level_score(p: &Palette) -> f32 {
        (contrast(p.text, p.card)
            + contrast(p.strong, p.card)
            + contrast(p.button_text, p.card)
            + contrast(p.muted, p.card)
            + contrast(p.border, p.card))
            / 5.0
    }

    /// The levels are strictly ordered in contrast on every built-in theme,
    /// dark and light: no text or structure colour loses contrast from one
    /// level to the next, and the level score rises measurably at every step.
    #[test]
    fn contrast_levels_are_strictly_ordered_on_every_builtin_theme() {
        let eps = 0.02;
        for theme in AppTheme::ALL {
            for dark in [true, false] {
                let base = Palette::new(theme, dark, ContrastLevel::Standard);
                let name = format!("{} dark={dark}", theme.name());
                let mut prev: Option<Palette> = None;
                let mut prev_score = 0.0;
                for level in ContrastLevel::ALL {
                    let p = level_palette(&base, theme, level);
                    let score = level_score(&p);
                    if let Some(q) = prev {
                        for (what, a, b) in [
                            ("text", contrast(p.text, p.card), contrast(q.text, q.card)),
                            (
                                "strong",
                                contrast(p.strong, p.card),
                                contrast(q.strong, q.card),
                            ),
                            (
                                "button_text",
                                contrast(p.button_text, p.card),
                                contrast(q.button_text, q.card),
                            ),
                            (
                                "muted",
                                contrast(p.muted, p.card),
                                contrast(q.muted, q.card),
                            ),
                            (
                                "border",
                                contrast(p.border, p.card),
                                contrast(q.border, q.card),
                            ),
                        ] {
                            assert!(
                                a >= b - eps,
                                "{name}: {level:?} {what} {a:.2} is under the previous level's {b:.2}"
                            );
                        }
                        assert!(
                            score >= prev_score + 0.2,
                            "{name}: {level:?} score {score:.2} not above {prev_score:.2}"
                        );
                    }
                    prev = Some(p);
                    prev_score = score;
                }
            }
        }
    }

    /// A custom colour set derives a palette whose text, secondary and accent
    /// are readable in both its dark and light forms.
    #[test]
    fn custom_colors_derive_a_readable_palette() {
        for dark in [true, false] {
            let (bg, card, text) = if dark {
                (
                    egui::Color32::from_rgb(0x10, 0x14, 0x1C),
                    egui::Color32::from_rgb(0x1A, 0x20, 0x2A),
                    egui::Color32::from_rgb(0xE6, 0xE6, 0xE6),
                )
            } else {
                (
                    egui::Color32::from_rgb(0xF4, 0xF4, 0xF6),
                    egui::Color32::from_rgb(0xFF, 0xFF, 0xFF),
                    egui::Color32::from_rgb(0x22, 0x22, 0x26),
                )
            };
            let p = BaseColors {
                background: bg,
                card,
                text,
                secondary: if dark {
                    egui::Color32::from_rgb(0x9A, 0xA0, 0xAC)
                } else {
                    egui::Color32::from_rgb(0x5A, 0x60, 0x6A)
                },
                accent: egui::Color32::from_rgb(0x40, 0x80, 0xE0),
                good: egui::Color32::from_rgb(0x20, 0x90, 0x40),
                warning: egui::Color32::from_rgb(0xC0, 0x80, 0x20),
                error: egui::Color32::from_rgb(0xC0, 0x30, 0x30),
            }
            .palette();
            assert_eq!(p.dark, dark);
            assert!(contrast(p.text, p.card) >= 4.5);
            assert!(contrast(p.muted, p.card) >= 3.0);
            assert!(contrast(p.on_accent, p.accent) >= 3.0);
        }
    }

    /// A sensible custom set stays readable at every one of the six levels,
    /// in both its dark and light forms: the floors of the middle levels hold
    /// like they do on every built-in theme.
    #[test]
    fn custom_theme_meets_every_levels_floors() {
        for dark in [true, false] {
            let base = BaseColors {
                background: if dark {
                    egui::Color32::from_rgb(0x12, 0x16, 0x1E)
                } else {
                    egui::Color32::from_rgb(0xF2, 0xF4, 0xF8)
                },
                card: if dark {
                    egui::Color32::from_rgb(0x1C, 0x22, 0x2C)
                } else {
                    egui::Color32::from_rgb(0xFF, 0xFF, 0xFF)
                },
                text: if dark {
                    egui::Color32::from_rgb(0xE8, 0xE8, 0xEC)
                } else {
                    egui::Color32::from_rgb(0x20, 0x24, 0x2A)
                },
                secondary: if dark {
                    egui::Color32::from_rgb(0x9C, 0xA4, 0xB0)
                } else {
                    egui::Color32::from_rgb(0x58, 0x60, 0x6C)
                },
                accent: egui::Color32::from_rgb(0x3E, 0x7F, 0xD8),
                good: egui::Color32::from_rgb(0x2E, 0x9E, 0x5B),
                warning: egui::Color32::from_rgb(0xD9, 0x9A, 0x2B),
                error: egui::Color32::from_rgb(0xD0, 0x45, 0x45),
            };
            let name = format!("custom dark={dark}");
            let std = Palette::from_custom(&base, ContrastLevel::Standard);
            assert_eq!(std.dark, dark, "{name}: dark follows the background");
            // The soft levels tone glare down and stop at their floors: a
            // colour the set already keeps below a floor is left alone.
            for (level, pf, sf) in [
                (ContrastLevel::Softer, 4.5, 3.0),
                (ContrastLevel::Soft, 7.0, 4.5),
            ] {
                let p = Palette::from_custom(&base, level);
                assert_eq!(p.level, level, "{name} {level:?}");
                for (what, out, std_c, floor) in [
                    (
                        "text",
                        contrast(p.text, p.card),
                        contrast(std.text, std.card),
                        pf,
                    ),
                    (
                        "muted",
                        contrast(p.muted, p.card),
                        contrast(std.muted, std.card),
                        sf,
                    ),
                ] {
                    if std_c >= floor {
                        assert!(
                            out >= floor - 0.01,
                            "{name} {level:?}: {what} {out:.2} < {floor}"
                        );
                        assert!(out <= std_c + 0.01, "{name} {level:?}: {what} was raised");
                    } else {
                        assert!(
                            (out - std_c).abs() < 0.01,
                            "{name} {level:?}: {what} below its floor was changed"
                        );
                    }
                }
            }
            for (level, tf) in [
                (ContrastLevel::Enhanced, 7.0),
                (ContrastLevel::Strong, 10.0),
            ] {
                let p = Palette::from_custom(&base, level);
                assert_eq!(p.level, level, "{name} {level:?}");
                for what in [
                    contrast(p.text, p.card),
                    contrast(p.strong, p.card),
                    contrast(p.button_text, p.card),
                    contrast(p.muted, p.card),
                ] {
                    assert!(
                        what >= tf - 0.01,
                        "{name} {level:?}: text colour {what:.2} < {tf}"
                    );
                }
            }
            // High keeps the custom accent on pure black or white.
            let high = Palette::from_custom(&base, ContrastLevel::High);
            assert!(high.high_contrast && high.level == ContrastLevel::High);
            assert_eq!(high.accent, base.accent, "{name}: High keeps the accent");
            let (bg, fg) = if dark {
                (egui::Color32::BLACK, egui::Color32::WHITE)
            } else {
                (egui::Color32::WHITE, egui::Color32::BLACK)
            };
            assert_eq!(high.surface, bg, "{name}: High surfaces are pure");
            assert_eq!(high.text, fg);
            assert_eq!(high.border, fg);
            assert!(contrast(high.text, high.surface) > 20.0);
            // The state colours keep their level's floor as text.
            for status in [high.good, high.warning, high.error] {
                assert!(
                    contrast(state_text(&high, ContrastLevel::High, status), high.card)
                        >= MIN_CONTRAST_HIGH
                );
            }
        }
    }

    /// The copied variant is where a damaged slot falls back to, one colour
    /// at a time: a bad stored colour never touches its neighbours.
    #[test]
    fn a_bad_stored_colour_falls_back_alone() {
        let mut slot = crate::settings::CustomTheme {
            name: "Broken".into(),
            copied: crate::settings::CopiedVariant {
                theme: AppTheme::Fairway,
                dark: true,
            },
            colors: crate::settings::CustomColors {
                background: "#101820".into(),
                card: "not a colour".into(),
                text: "#E6E6E6".into(),
                secondary: String::new(),
                accent: "#GGGGGG".into(),
                good: "#209040".into(),
                warning: "#C08020".into(),
                error: "#C03030".into(),
            },
        };
        let builtin = BaseColors::from_builtin(AppTheme::Fairway, true);
        let c = BaseColors::from_stored(&slot);
        assert_eq!(c.background, egui::Color32::from_rgb(0x10, 0x18, 0x20));
        assert_eq!(c.card, builtin.card, "bad card falls back alone");
        assert_eq!(c.text, egui::Color32::from_rgb(0xE6, 0xE6, 0xE6));
        assert_eq!(c.secondary, builtin.secondary, "empty falls back alone");
        assert_eq!(c.accent, builtin.accent, "wrong type falls back alone");
        assert_eq!(c.good, egui::Color32::from_rgb(0x20, 0x90, 0x40));
        // Writing back repairs the whole slot.
        slot.store_colors(&c);
        for stored in [
            &slot.colors.background,
            &slot.colors.card,
            &slot.colors.text,
            &slot.colors.secondary,
            &slot.colors.accent,
            &slot.colors.good,
            &slot.colors.warning,
            &slot.colors.error,
        ] {
            assert!(parse_hex(stored).is_some(), "{stored} is not hex");
        }
        assert_eq!(slot.name, "Broken", "the name is not the colours' business");
    }

    #[test]
    fn default_theme_keeps_its_colors_and_high_contrast_is_black_on_white() {
        let dark = Palette::new(AppTheme::Default, true, ContrastLevel::Standard);
        assert_eq!(dark.accent, ACCENT);
        assert_eq!(dark.surface, egui::Color32::from_rgb(21, 25, 32));
        assert_eq!(dark.card, egui::Color32::from_rgb(36, 42, 53));
        let light = Palette::new(AppTheme::Default, false, ContrastLevel::Standard);
        assert_eq!(light.accent, ACCENT);
        assert_eq!(light.surface, egui::Color32::from_rgb(236, 239, 244));

        for theme in AppTheme::ALL {
            for dark in [true, false] {
                let p = Palette::new(theme, dark, ContrastLevel::High);
                assert!(contrast(p.text, p.surface) > 20.0);
                assert!(contrast(p.border, p.card) > 15.0);
                for status in [OK, WARN, DANGER] {
                    assert!(contrast(p.readable(status), p.card) >= MIN_CONTRAST_HIGH);
                }
            }
        }
    }

    #[test]
    fn apply_bumps_text_once_and_covers_both_egui_styles() {
        let ctx = egui::Context::default();
        let key = (
            ThemeSource::Builtin {
                theme: AppTheme::Sunset,
                dark: false,
            },
            ContrastLevel::Standard,
            DesignStyle::default(),
        );
        for _ in 0..3 {
            apply(&ctx, key);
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
            Palette::new(AppTheme::Sunset, false, ContrastLevel::Standard)
        );
    }

    /// The editor's labels on its own card for the four custom sets: a light
    /// and a dark one that read, and the two that collapse (all-black,
    /// all-white). The editor follows the live palette while its labels read,
    /// and falls back to a fixed card — the side the set is on — whose labels
    /// are lifted to the floor otherwise; either way every label reaches its
    /// floor, and the fixed dark's own body grey (4.26:1, below the floor)
    /// is lifted in the fallback.
    #[test]
    fn editor_labels_reach_the_floor_on_every_custom() {
        let set = |background: u32, card: u32, text: u32, secondary: u32| BaseColors {
            background: rgb(background),
            card: rgb(card),
            text: rgb(text),
            secondary: rgb(secondary),
            accent: rgb(0x3E7FD8),
            good: OK,
            warning: WARN,
            error: DANGER,
        };
        let customs = [
            (
                "light readable",
                set(0xF4F6FA, 0xFFFFFF, 0x23262B, 0x5A626D),
            ),
            ("dark readable", set(0x101418, 0x181E26, 0xE6E6E6, 0x9AA0AC)),
            ("all black", set(0x000000, 0x000000, 0x000000, 0x000000)),
            ("all white", set(0xFFFFFF, 0xFFFFFF, 0xFFFFFF, 0xFFFFFF)),
        ];
        for (name, colors) in customs {
            let live = Palette::from_custom(&colors, ContrastLevel::Standard);
            let ed = editor_palette(&live);
            for (what, a, b, floor) in [
                ("heading", ed.strong, ed.card, MIN_CONTRAST),
                ("row label", ed.text, ed.card, MIN_CONTRAST),
                ("secondary", ed.muted, ed.card, 3.0),
            ] {
                let ratio = contrast(a, b);
                assert!(ratio >= floor, "{name}: editor {what} {ratio:.2} < {floor}");
            }
            if editor_readable(&live) {
                assert_eq!(ed, live, "{name}: a look that reads is followed");
            } else {
                assert_ne!(ed, live, "{name}: a collapsed set must fall back");
                assert_eq!(ed.dark, live.dark, "{name}: the fallback keeps the side");
                assert_eq!(
                    ed.level,
                    ContrastLevel::Standard,
                    "{name}: the fallback is Standard"
                );
            }
        }
        // The fallback is what lifts the fixed dark's below-floor body grey.
        let dark = Palette::new(AppTheme::Default, true, ContrastLevel::Standard);
        assert!(contrast(dark.text, dark.card) < MIN_CONTRAST);
        let ed = editor_palette(&dark);
        assert!(contrast(ed.text, ed.card) >= MIN_CONTRAST);
    }

    #[test]
    fn app_icon_decodes() {
        let icon = app_icon().expect("bundled icon");
        assert_eq!((icon.width, icon.height), (256, 256));
    }

    #[test]
    fn zero_percent_battery_is_danger_not_ok() {
        let ctx = egui::Context::default();
        assert_eq!(battery_color(&ctx, "0%"), DANGER);
        assert_eq!(status_color(&ctx, "0%"), DANGER);
        assert_eq!(status_color(&ctx, "10%"), DANGER);
        assert_eq!(status_color(&ctx, "35%"), Palette::of(&ctx).warning);
        assert_eq!(status_color(&ctx, "85%"), OK);
    }

    #[test]
    fn rssi_and_status_text_colors() {
        let ctx = egui::Context::default();
        assert_eq!(rssi_color(&ctx, "-90"), DANGER);
        assert_eq!(rssi_color(&ctx, "-65"), Palette::of(&ctx).warning);
        assert_eq!(rssi_color(&ctx, "-45"), OK);
        assert_eq!(status_color(&ctx, "CONNECTED"), OK);
        assert_eq!(status_color(&ctx, "DISCONNECTED"), WARN);
        assert_eq!(status_color(&ctx, "HANDSHAKE FAILED"), DANGER);
        assert_eq!(
            status_color(&ctx, "LOOKING FOR SIMULATOR... 42s"),
            idle(&Palette::of(&ctx))
        );
        assert_eq!(
            status_color(&ctx, "NOT CONNECTED, SIMULATOR NOT FOUND"),
            WARN
        );
    }

    /// The custom theme's state colours really drive the state colors: with a
    /// custom palette installed, the status helpers return its own good,
    /// warning and error.
    #[test]
    fn custom_theme_state_colors_drive_the_status_helpers() {
        let ctx = egui::Context::default();
        let colors = BaseColors {
            background: egui::Color32::from_rgb(0x10, 0x14, 0x1C),
            card: egui::Color32::from_rgb(0x1A, 0x20, 0x2A),
            text: egui::Color32::from_rgb(0xE6, 0xE6, 0xE6),
            secondary: egui::Color32::from_rgb(0x9A, 0xA0, 0xAC),
            accent: egui::Color32::from_rgb(0x40, 0x80, 0xE0),
            good: egui::Color32::from_rgb(0x11, 0x22, 0x33),
            warning: egui::Color32::from_rgb(0x44, 0x55, 0x66),
            error: egui::Color32::from_rgb(0x77, 0x88, 0x99),
        };
        apply(
            &ctx,
            (
                ThemeSource::Custom(colors),
                ContrastLevel::Standard,
                DesignStyle::default(),
            ),
        );
        assert_eq!(status_color(&ctx, "CONNECTED"), colors.good);
        assert_eq!(status_color(&ctx, "DISCONNECTED"), colors.warning);
        assert_eq!(status_color(&ctx, "FAILED"), colors.error);
        assert_eq!(battery_color(&ctx, "5%"), colors.error);
        assert_eq!(battery_color(&ctx, "80%"), colors.good);
        assert_eq!(rssi_color(&ctx, "-90"), colors.error);
        // The built-in constants are untouched by this.
        assert_eq!(DANGER, egui::Color32::from_rgb(224, 82, 82));
    }

    #[test]
    fn only_a_connection_is_shown_in_green() {
        let ctx = egui::Context::default();
        assert_eq!(status_color(&ctx, "CONNECTED, READY"), OK);
        for text in ["NOT CONNECTED", "DISCONNECTED"] {
            assert_eq!(status_color(&ctx, text), WARN, "{text}");
        }
    }

    /// Every badge reads on every banner colour: the text reaches 4.5:1 on
    /// its fill, the ring separates the pill from the banner (4.5:1) and from
    /// its own fill (2:1 floor: a near-black/near-white high-contrast idle
    /// banner leaves no better ring for a light badge), whatever the two
    /// greens are.
    #[test]
    fn badge_text_and_ring_reach_their_contrast_on_every_banner() {
        let ctx = egui::Context::default();
        let banners = [
            status_color(&ctx, "CONNECTED"),
            status_color(&ctx, "NOT CONNECTED"),
            status_color(&ctx, "LOOKING FOR SIMULATOR"),
            status_color(&ctx, "CHOOSE A SIMULATOR"),
            status_color(&ctx, "DISCONNECTED"),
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
        let mut banners = banners.to_vec();
        // The live idle banner of every built-in theme, dark and light, at
        // every contrast level.
        for level in ContrastLevel::ALL {
            for theme in AppTheme::ALL {
                for dark in [true, false] {
                    banners.push(idle(&Palette::new(theme, dark, level)));
                }
            }
        }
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
                // A 7:1 high-contrast idle banner is near black or near white,
                // so a light badge on it can only keep about 2:1 to its ring.
                assert!(
                    contrast(ring, f) >= 2.0,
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

    /// The app's font definitions carry the real bold face under [`BOLD_FAMILY`],
    /// with the same fallbacks as the proportional family, and a context that
    /// takes them knows the family and can lay text out with it.
    #[test]
    fn the_bold_family_is_registered_with_a_real_bold_face() {
        let defs = font_definitions();
        assert!(
            defs.font_data.contains_key("Ubuntu-Bold"),
            "the bold face is bundled"
        );
        let bold = egui::FontFamily::Name(BOLD_FAMILY.into());
        let family = defs
            .families
            .get(&bold)
            .expect("the Bold family is registered");
        assert_eq!(family.first().map(String::as_str), Some("Ubuntu-Bold"));
        let proportional = &defs.families[&egui::FontFamily::Proportional];
        assert_eq!(
            &family[1..],
            &proportional[1..],
            "the bold family keeps the proportional fallbacks"
        );

        let ctx = egui::Context::default();
        install_fonts(&ctx);
        // One empty frame builds the font cache from the definitions; only
        // then does the context know its families.
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        assert!(
            ctx.fonts(|f| f.families()).contains(&bold),
            "the context knows the Bold family"
        );
        ctx.fonts(|f| {
            let bold_id = bold_font(14.0);
            assert!(f.has_glyph(&bold_id, 'A'), "the face has a capital A");
            assert_ne!(
                f.glyph_width(&bold_id, 'A'),
                f.glyph_width(&egui::FontId::proportional(14.0), 'A'),
                "the bold face is not the proportional one"
            );
        });
    }

    /// Every `Color32::` literal outside this file must live in a theme
    /// token: scan every UI file — the desktop `src/ui` and every driver
    /// `ui/` folder under `src/launch_monitor` — and fail on a literal in
    /// production code. Test code (`#[cfg(test)]` items, brace-matched)
    /// and files named `tests.rs` are excluded.
    #[test]
    fn colour_literals_live_only_in_theme_rs() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut roots = vec![src.join("ui")];
        find_ui_dirs(&src.join("launch_monitor"), &mut roots);
        let mut files = Vec::new();
        for root in &roots {
            collect_ui_sources(root, &mut files);
        }
        files.sort();
        let mut bad = Vec::new();
        for file in &files {
            if file.file_name().and_then(|s| s.to_str()) == Some("theme.rs") {
                continue; // the one home colours are allowed to have
            }
            let text = std::fs::read_to_string(file).unwrap_or_default();
            let kept = strip_cfg_test_items(&text);
            for (n, line) in &kept {
                if line.contains("Color32::") {
                    bad.push(format!("{}:{}: {}", file.display(), n, line.trim()));
                }
            }
        }
        assert!(
            bad.is_empty(),
            "hardcoded colours outside src/ui/theme.rs — give them a theme token:\n{}",
            bad.join("\n")
        );
    }

    /// Every directory named `ui` under `dir`.
    fn find_ui_dirs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if !p.is_dir() {
                continue;
            }
            if p.file_name().and_then(|s| s.to_str()) == Some("ui") {
                out.push(p);
            } else {
                find_ui_dirs(&p, out);
            }
        }
    }

    /// Every `.rs` file under `dir` except ones named `tests.rs`.
    fn collect_ui_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                collect_ui_sources(&p, out);
            } else if p.extension().and_then(|s| s.to_str()) == Some("rs")
                && p.file_name().and_then(|s| s.to_str()) != Some("tests.rs")
            {
                out.push(p);
            }
        }
    }

    /// The file's lines with every `#[cfg(test)]` item removed: the item
    /// (mod, fn, …) is brace-matched; a bare `#[cfg(test)] use …;` loses
    /// only its line. Braces inside strings and line comments do not count.
    fn strip_cfg_test_items(text: &str) -> Vec<(usize, String)> {
        let lines: Vec<&str> = text.lines().collect();
        let mut out: Vec<(usize, String)> = Vec::with_capacity(lines.len());
        let mut skip = 0;
        let mut i = 0;
        while i < lines.len() {
            if skip > 0 {
                skip += code_scan(lines[i]).0;
                i += 1;
                continue;
            }
            let trimmed = lines[i].trim_start();
            if let Some(rest) = trimmed.strip_prefix("#[cfg(test)]") {
                let rest = rest.trim_start();
                let item_line = if rest.is_empty() {
                    // The item starts on a later line: skip attributes/blanks.
                    let mut j = i + 1;
                    while j < lines.len() {
                        let t = lines[j].trim_start();
                        if t.is_empty() || t.starts_with("#[") {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    j
                } else {
                    i // `#[cfg(test)] mod tests {` on one line
                };
                // The item's body brace: the first '{' at or after item_line.
                let mut b = item_line;
                while b < lines.len() && !code_scan(lines[b]).1 {
                    b += 1;
                }
                if b < lines.len() && code_scan(lines[b]).1 {
                    skip = code_scan(lines[b]).0;
                    i = b + 1;
                    continue;
                }
                // No body: an attribute-only item (`use`, `const`, …); drop
                // up to and including its terminating ';'.
                let mut j = item_line;
                while j < lines.len() && !lines[j].contains(';') {
                    j += 1;
                }
                i = (j + 1).min(lines.len());
                continue;
            }
            out.push((i + 1, lines[i].to_string()));
            i += 1;
        }
        out
    }

    /// `(braces { minus }, whether a brace appears)` for one line of code,
    /// ignoring line comments, string literals, char literals and lifetimes.
    fn code_scan(line: &str) -> (i32, bool) {
        let mut depth = 0;
        let mut seen = false;
        let mut in_str: Option<char> = None;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match in_str {
                Some(q) => {
                    if c == '\\' {
                        chars.next();
                    } else if c == q {
                        in_str = None;
                    }
                }
                None => {
                    if c == '/' && chars.peek() == Some(&'/') {
                        break;
                    } else if c == '"' {
                        in_str = Some(c);
                    } else if c == '\'' {
                        // A char literal or a lifetime: skip it without
                        // treating its contents as code.
                        match chars.peek() {
                            Some('\\') => {
                                chars.next();
                                chars.next();
                                chars.next();
                            }
                            Some(n) if n.is_alphanumeric() || *n == '_' => {
                                while let Some(n) = chars.peek() {
                                    if n.is_alphanumeric() || *n == '_' {
                                        chars.next();
                                    } else {
                                        break;
                                    }
                                }
                                if chars.peek() == Some(&'\'') {
                                    chars.next();
                                }
                            }
                            _ => {
                                chars.next();
                                if chars.peek() == Some(&'\'') {
                                    chars.next();
                                }
                            }
                        }
                    } else if c == '{' {
                        depth += 1;
                        seen = true;
                    } else if c == '}' {
                        depth -= 1;
                        seen = true;
                    }
                }
            }
        }
        (depth, seen)
    }

    /// Idle fill, its ink, the category tiles and their glyphs, and the mid
    /// band hold the level's contrast floor in every built-in theme.
    #[test]
    fn status_idle_tiles_and_mid_band_hold_the_contrast_floors() {
        for theme in AppTheme::ALL {
            for dark in [true, false] {
                for level in ContrastLevel::ALL {
                    let p = Palette::new(theme, dark, level);
                    let name = format!("{theme:?} dark={dark} {level:?}");
                    let floor = if p.high_contrast {
                        MIN_CONTRAST_HIGH
                    } else {
                        MIN_CONTRAST
                    };
                    let idle_fill = idle(&p);
                    assert!(
                        contrast(on_idle(&p), idle_fill) >= floor,
                        "{name}: idle ink {:.2}",
                        contrast(on_idle(&p), idle_fill)
                    );
                    for (i, (fill, ink)) in category_tiles(&p).into_iter().enumerate() {
                        assert!(
                            contrast(ink, fill) >= floor,
                            "{name}: tile {i} {:.2}",
                            contrast(ink, fill)
                        );
                    }
                    // The banner ink is the best of black and white.
                    for fill in [p.good, p.warning, p.error, idle_fill] {
                        assert!(contrast(text_on(fill), fill) >= MIN_CONTRAST, "{name}");
                    }
                    assert_eq!(mid_band(&p), p.warning, "{name}");
                }
            }
        }
    }
}
