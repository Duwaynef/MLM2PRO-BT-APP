//! The Last Shot window's value cards: each measured value on a rounded
//! card, slightly lighter than the window, with its group's colour as a thin
//! accent, a small muted label on top, the number large and the unit small
//! on the same baseline. The big values get their own first rows; the rest
//! follow. A value the unit did not measure gets no card — or a dim dash
//! when "keep a place for missing values" is on.
use crate::settings::LastShotValuePick;
use crate::ui::shot_metrics::{label_of, MetricGroup, MetricId, ShotMetric};
use crate::ui::theme;
use eframe::egui;

/// The group accent of a value card, from the theme's metric-group colours.
pub fn group_color(group: MetricGroup, palette: &theme::Palette) -> egui::Color32 {
    theme::metric_group_color(group, palette)
}

/// One value as the window shows it, everywhere: the number on its own, the
/// degree sign that belongs to it at the number's size, the left/right letter
/// for a direction value, and the rest of the unit. The cards and the
/// drawings' legend both read from this, so one value never reads two ways in
/// one window.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueParts {
    pub number: String,
    /// The unit is a degree sign: drawn at the number's size.
    pub degree: bool,
    pub side: Option<Side>,
    /// What is left of the unit (mph, rpm, yd, in), at the small size.
    pub unit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    L,
    R,
}

/// The sign conventions come from the drawings: the top view draws Launch H,
/// Club Path and Face Angle positive to the right and the spin view a
/// positive spin axis tilted right; a negative value reads "L", zero carries
/// no letter. Side Spin and Side Carry keep their sign, their direction not
/// being defined anywhere in the code.
pub fn value_parts(id: MetricId, value: &str, unit: &str) -> ValueParts {
    let mut parts = ValueParts {
        number: value.to_string(),
        degree: unit.starts_with('°'),
        side: None,
        unit: String::new(),
    };
    let rest = unit.trim_start_matches('°').trim_start();
    if !id.left_right() {
        parts.unit = rest.to_string();
        return parts;
    }
    let Ok(number) = value.parse::<f64>() else {
        parts.unit = rest.to_string();
        return parts;
    };
    let decimals = value.split('.').nth(1).map(|f| f.len()).unwrap_or(0);
    parts.number = format!("{:.*}", decimals, number.abs());
    parts.side = if number < -0.05 {
        Some(Side::L)
    } else if number > 0.05 {
        Some(Side::R)
    } else {
        None
    };
    parts.unit = rest.to_string();
    parts
}

/// The one text of a value: "1.2° L", "265 yd", "—".
pub fn format_value(parts: &ValueParts) -> String {
    let mut text = parts.number.clone();
    if parts.degree {
        text.push('°');
    }
    if !parts.unit.is_empty() {
        text.push(' ');
        text.push_str(&parts.unit);
    }
    if let Some(side) = parts.side {
        text.push(' ');
        text.push(if side == Side::L { 'L' } else { 'R' });
    }
    text
}

/// The gap between every pair of cards, horizontal and vertical.
pub const GAP: f32 = 10.0;

/// The text inset left of the accent stripe. It grows with the font so a
/// big card breathes like a small one; the top and bottom insets are the
/// 10 px floor of the height cap plus the centring's even slack.
pub fn pad_left(font: f32) -> f32 {
    (font * 0.24).clamp(22.0, 48.0)
}

/// The label and the unit sizes: at least a third of the number and never
/// under 13 px, so they stay readable from the hitting position.
pub fn small_size(font: f32) -> f32 {
    (font * 0.32).max(13.0)
}
/// The left/right letter: bold, about three fifths of the number.
pub fn side_size(font: f32) -> f32 {
    font * 0.6
}

/// How one card is dressed beyond its fonts: the text inset left of the
/// stripe, the inset above and below the text, and whether the label reads
/// in the clear label colour ([`label_color`]) or in the soft muted one the
/// replay windows keep. The Home Last Shot tiles' per-size table
/// ([`TileLook`]) fills it; [`CardStyle::plain`] is the cards' old look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardStyle {
    pub font: f32,
    /// The unit's size.
    pub small: f32,
    /// The label's size: `None` is `small`.
    pub label: Option<f32>,
    /// `None`: [`pad_left`] of the font.
    pub pad_x: Option<f32>,
    pub pad_y: f32,
    pub clear_label: bool,
}

impl CardStyle {
    /// The look every card had before the Home tiles got their own table.
    pub fn plain(font: f32, small: f32) -> Self {
        Self {
            font,
            small,
            label: None,
            pad_x: None,
            pad_y: 10.0,
            clear_label: false,
        }
    }
    /// The text inset left of the stripe.
    /// The text inset right of the content.
    pub fn right(&self) -> f32 {
        self.pad_x.map_or(10.0, |x| (x * 0.6).max(10.0))
    }
    pub fn label_size(&self) -> f32 {
        self.label.unwrap_or(self.small)
    }
    pub fn left(&self) -> f32 {
        self.pad_x.unwrap_or_else(|| pad_left(self.font))
    }
}

/// The Home Last Shot tiles' metrics, one row per size — the only place the
/// sizes are defined: the value (the focus, large), the label above it and
/// the unit beside it, the insets, and the gap between tiles all change
/// together, in the full tiles and in the slim one-row ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileLook {
    pub value: f32,
    pub label: f32,
    pub unit: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub gap: f32,
    pub slim_value: f32,
    pub slim_label: f32,
    pub slim_unit: f32,
    pub slim_pad_y: f32,
}

impl TileLook {
    pub fn of(density: crate::settings::HomeDensity) -> Self {
        use crate::settings::HomeDensity as D;
        match density {
            D::Compact => Self {
                value: 26.0,
                label: 14.0,
                unit: 14.0,
                pad_x: 14.0,
                pad_y: 6.0,
                gap: 6.0,
                slim_value: 18.0,
                slim_label: 13.0,
                slim_unit: 13.0,
                slim_pad_y: 5.0,
            },
            D::Comfortable => Self {
                value: 34.0,
                label: 16.0,
                unit: 17.0,
                pad_x: 18.0,
                pad_y: 9.0,
                gap: 9.0,
                slim_value: 22.0,
                slim_label: 14.0,
                slim_unit: 15.0,
                slim_pad_y: 7.0,
            },
            D::Spacious => Self {
                value: 44.0,
                label: 18.0,
                unit: 22.0,
                pad_x: 24.0,
                pad_y: 13.0,
                gap: 14.0,
                slim_value: 28.0,
                slim_label: 16.0,
                slim_unit: 18.0,
                slim_pad_y: 9.0,
            },
        }
    }
    /// The card style of the full tile or the slim one-row tile.
    pub fn style(&self, slim: bool) -> CardStyle {
        CardStyle {
            font: if slim { self.slim_value } else { self.value },
            small: if slim { self.slim_unit } else { self.unit },
            label: Some(if slim { self.slim_label } else { self.label }),
            pad_x: Some(self.pad_x),
            pad_y: if slim { self.slim_pad_y } else { self.pad_y },
            clear_label: true,
        }
    }

    /// The between-size of two looks: every metric half-way, so a step down
    /// never jumps a whole size.
    pub fn between(a: &TileLook, b: &TileLook) -> TileLook {
        let mid = |x: f32, y: f32| (x + y) / 2.0;
        TileLook {
            value: mid(a.value, b.value),
            label: mid(a.label, b.label),
            unit: mid(a.unit, b.unit),
            pad_x: mid(a.pad_x, b.pad_x),
            pad_y: mid(a.pad_y, b.pad_y),
            gap: mid(a.gap, b.gap),
            slim_value: mid(a.slim_value, b.slim_value),
            slim_label: mid(a.slim_label, b.slim_label),
            slim_unit: mid(a.slim_unit, b.slim_unit),
            slim_pad_y: mid(a.slim_pad_y, b.slim_pad_y),
        }
    }
}

/// The drawn ladder of a chosen size: the chosen look first, then one step at
/// a time down to the floor. Spacious may step through the between-size to
/// Comfortable and never below; Comfortable steps toward Compact and stops
/// there; Compact is its own floor. The settings keep the chosen size — only
/// the drawn metrics walk this ladder while the band needs two rows.
pub fn tile_ladder(density: crate::settings::HomeDensity) -> Vec<TileLook> {
    use crate::settings::HomeDensity as D;
    let of = |d: D| TileLook::of(d);
    match density {
        D::Compact => vec![of(D::Compact)],
        D::Comfortable => vec![
            of(D::Comfortable),
            TileLook::between(&of(D::Comfortable), &of(D::Compact)),
            of(D::Compact),
        ],
        D::Spacious => vec![
            of(D::Spacious),
            TileLook::between(&of(D::Spacious), &of(D::Comfortable)),
            of(D::Comfortable),
        ],
    }
}

/// The contrast the label holds against the card.
pub const LABEL_CONTRAST: f32 = 4.5;

/// The label colour of the Home tiles: the theme's body-text token (`text`,
/// one step under the value's `strong`), lifted toward the theme's own
/// direction until it holds [`LABEL_CONTRAST`] on the card — so it reads at
/// every contrast level and in every custom theme, never the soft `muted`.
pub fn label_color(palette: &theme::Palette) -> egui::Color32 {
    theme::readable_on(palette, palette.text, palette.card, LABEL_CONTRAST)
}

/// The pieces of a card's value. With the metric's id the sign letters and
/// the unit split follow [`value_parts`]; a row that is not a measurement
/// (no id — the replay player's Result and Club) keeps its value as it is:
/// no letter, and the unit only split off a degree sign.
fn value_parts_of(id: Option<MetricId>, value: &str, unit: &str) -> ValueParts {
    match id {
        Some(id) => value_parts(id, value, unit),
        None => ValueParts {
            number: value.to_string(),
            degree: unit.starts_with('°'),
            side: None,
            unit: unit.trim_start_matches('°').trim_start().to_string(),
        },
    }
}

/// One card: the accent stripe inside the rounded card, the label on top,
/// the number with its degree sign at the number's size, the letter and the
/// unit beside it. `None` is the dim dash of a value that was not measured.
/// `id` is `None` for the rows that are not measurements: they get no letter
/// and the theme's own accent as their stripe, since no group colours them.
pub fn card(
    ui: &mut egui::Ui,
    metric: Option<&ShotMetric>,
    id: Option<MetricId>,
    rect: egui::Rect,
    font: f32,
) -> egui::Response {
    card_sized(ui, metric, id, rect, font, small_size(font))
}

/// The gap the compare cards leave between the two sides' values and the
/// difference, and between a side's letter and its value.
const COMPARE_GAP: f32 = 12.0;
const MARK_GAP: f32 = 4.0;

/// The letter that marks one side of a compare card's value.
fn mark(text: &str, font: f32) -> egui::RichText {
    egui::RichText::new(text).size(font).strong()
}

/// The card's own chrome: the fill, the stroke and the group accent stripe,
/// with the name of what the card shows taken as given. Shared by
/// [`card_sized`], [`card_row`] and the compare cards, so every card in the
/// app is built the same way. `present` says whether the card carries a
/// value at all: without one the text reads in the muted colour.
fn chrome(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    rect: egui::Rect,
    present: bool,
) -> (egui::Response, theme::Palette, egui::Color32) {
    let palette = theme::Palette::of(ui.ctx());
    let response = ui.allocate_rect(rect, egui::Sense::hover());
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(theme::CORNER_RADIUS.round() as u8),
        palette.card,
        theme::tile_stroke(&palette),
        egui::StrokeKind::Middle,
    );
    // The group accent: a thin stripe inside the rounded card's left edge.
    let stripe = egui::Rect::from_min_size(
        egui::pos2(rect.min.x + 5.0, rect.min.y + 6.0),
        egui::vec2(3.0, (rect.height() - 12.0).max(4.0)),
    );
    #[cfg(test)]
    CARDS.with(|cards| cards.borrow_mut().push((rect, stripe)));
    let accent = id.map_or(palette.accent, |id| group_color(id.group(), &palette));
    ui.painter()
        .rect_filled(stripe, egui::CornerRadius::same(2), accent);
    let strong = if present {
        palette.strong
    } else {
        palette.muted
    };
    (response, palette, strong)
}

/// [`chrome`] plus the value's pieces, for the one-value cards: `None` is
/// the dim dash of a value that was not measured; `id` `None` is the rows
/// that are not measurements.
fn chrome_metric(
    ui: &mut egui::Ui,
    metric: Option<&ShotMetric>,
    id: Option<MetricId>,
    rect: egui::Rect,
) -> (
    egui::Response,
    String,
    ValueParts,
    theme::Palette,
    egui::Color32,
) {
    let (response, palette, strong) = chrome(ui, id, rect, metric.is_some());
    let (label, parts) = match metric {
        Some(m) => (m.label.to_string(), value_parts_of(id, &m.value, m.unit)),
        // A value that was not measured keeps its place and its name: the
        // dash says the number is missing, the label says of what.
        None => (
            id.map(label_of).unwrap_or("").to_string(),
            ValueParts {
                number: "—".into(),
                degree: false,
                side: None,
                unit: String::new(),
            },
        ),
    };
    (response, label, parts, palette, strong)
}

/// [`card`] with the label and unit size spelled out: the Last Shot cards
/// draw at [`small_size`], while the replay windows' compact band shrinks
/// the label when its cells are tight. A number never shrinks below 12 px.
pub fn card_sized(
    ui: &mut egui::Ui,
    metric: Option<&ShotMetric>,
    id: Option<MetricId>,
    rect: egui::Rect,
    font: f32,
    small: f32,
) -> egui::Response {
    card_styled(ui, metric, id, rect, CardStyle::plain(font, small))
}

/// [`card_sized`] with the whole [`CardStyle`]: the value shrinks only when
/// the text block would not fit the card's height between its insets, down
/// to a floor of 12 px.
pub fn card_styled(
    ui: &mut egui::Ui,
    metric: Option<&ShotMetric>,
    id: Option<MetricId>,
    rect: egui::Rect,
    style: CardStyle,
) -> egui::Response {
    let (font, small) = (style.font, style.small);
    let (response, label, parts, palette, strong) = chrome_metric(ui, metric, id, rect);
    let label_color = if style.clear_label {
        label_color(&palette)
    } else {
        palette.muted
    };
    // The galleys first, so the two rows are laid out from the heights they
    // really take: the number row is taller than its font size. The size
    // estimate can drift from the font's real metrics, so a block taller
    // than the card allows shrinks its number — the 10 px insets hold.
    let avail = (rect.height() - 2.0 * style.pad_y).max(8.0);
    let mut font = font;
    let mut small = small;
    let built = loop {
        // The unit never outgrows the card's own ratio: a shrinking number
        // takes its unit with it, and a fixed small (the compact band's)
        // stays. A tile with its own table keeps its label size.
        if style.label.is_none() {
            small = small.min(small_size(font));
        }
        let g = value_galleys_l(
            ui,
            &label,
            &parts,
            font,
            small,
            style.label.unwrap_or(small),
        );
        if g.block_h() <= avail || font <= 12.0 {
            break g;
        }
        font -= 1.0;
    };
    let g = built;
    let text_x = rect.min.x + style.pad_x.unwrap_or_else(|| pad_left(font));
    let top = rect.center().y - g.block_h() / 2.0;
    let label_h = g.label.size().y;
    ui.painter()
        .galley(egui::pos2(text_x, top), g.label.clone(), label_color);
    paint_value_row(
        ui,
        &g,
        text_x,
        top + label_h + 4.0,
        strong,
        if style.clear_label {
            label_color
        } else {
            palette.muted
        },
    );
    response
}

/// [`card_row`] with the whole [`CardStyle`] (its `pad_y` only matters to
/// the height the caller allots).
pub fn card_row_styled(
    ui: &mut egui::Ui,
    metric: Option<&ShotMetric>,
    id: Option<MetricId>,
    rect: egui::Rect,
    style: CardStyle,
) -> egui::Response {
    let (response, label, parts, palette, strong) = chrome_metric(ui, metric, id, rect);
    let g = value_galleys_l(
        ui,
        &label,
        &parts,
        style.font,
        style.small,
        style.label_size(),
    );
    let label_color = if style.clear_label {
        label_color(&palette)
    } else {
        palette.muted
    };
    let text_x = rect.min.x + style.left();
    // One baseline line for the whole tile: the number row's bottom edge is
    // the line the label and the unit sit on, and the block centres in the
    // tile, so nothing inside sits high or low beside the number. The number
    // never descends, so the bottom of its glyphs IS the baseline; the label
    // and the unit are placed on that same line (their own descenders hang
    // below it, as in any text).
    let num_top = rect.center().y - g.num.size().y / 2.0;
    let label_top = num_top + g.num.size().y - g.label.size().y;
    #[cfg(test)]
    crate::ui::last_shot_window::cards::record_tile_baseline(num_top + g.num.mesh_bounds.max.y);
    ui.painter()
        .galley(egui::pos2(text_x, label_top), g.label.clone(), label_color);
    paint_value_row(
        ui,
        &g,
        text_x + g.label.size().x + 8.0,
        num_top,
        strong,
        if style.clear_label {
            label_color
        } else {
            palette.muted
        },
    );
    response
}

/// [`row_card_size`] at a whole [`CardStyle`]: the insets are its own.
pub fn row_card_size_styled(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    label: &str,
    value: &str,
    unit: &str,
    style: CardStyle,
) -> (f32, f32) {
    let parts = value_parts_of(id, value, unit);
    let g = value_galleys_l(
        ui,
        label,
        &parts,
        style.font,
        style.small,
        style.label_size(),
    );
    (
        style.left() + g.label.size().x + 8.0 + g.row_w() + style.right(),
        g.line_h() + 2.0 * style.pad_y,
    )
}

/// The galleys of one compare card's value row: the two sides' value pieces
/// with their side marks and the difference. A side without a value is the
/// dim dash; the difference without one is the dash of a difference that
/// cannot be computed.
struct CompareGalleys {
    label: std::sync::Arc<egui::Galley>,
    a: ValueGalleys,
    b: ValueGalleys,
    mark_a: std::sync::Arc<egui::Galley>,
    mark_b: std::sync::Arc<egui::Galley>,
    diff: Option<std::sync::Arc<egui::Galley>>,
}

impl CompareGalleys {
    /// The width of the value row with the gaps the compare cards draw
    /// between the marks, the two values and the difference.
    fn row_w(&self) -> f32 {
        let mut row = self.mark_a.size().x
            + MARK_GAP
            + self.a.row_w()
            + COMPARE_GAP
            + self.mark_b.size().x
            + MARK_GAP
            + self.b.row_w();
        if let Some(diff) = &self.diff {
            row += COMPARE_GAP + diff.size().x;
        }
        row
    }
    /// The height of the two stacked rows as [`card_compare`] draws them.
    fn block_h(&self) -> f32 {
        self.label.size().y + 4.0 + self.a.num.size().y.max(self.b.num.size().y)
    }
    /// The height of the one line as [`card_compare_row`] draws them.
    fn line_h(&self) -> f32 {
        self.label
            .size()
            .y
            .max(self.a.num.size().y)
            .max(self.b.num.size().y)
    }
}

/// One side of a compare card's value row; a side that was not measured
/// keeps its place as the dim dash.
fn compare_side(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    v: Option<(&str, &str)>,
    font: f32,
    small: f32,
) -> ValueGalleys {
    let (value, unit) = v.unwrap_or(("—", ""));
    value_galleys(ui, "", &value_parts_of(id, value, unit), font, small)
}

#[allow(clippy::too_many_arguments)]
fn compare_galleys(
    ui: &mut egui::Ui,
    label: &str,
    id: Option<MetricId>,
    a: Option<(&str, &str)>,
    b: Option<(&str, &str)>,
    diff: Option<&str>,
    font: f32,
    small: f32,
) -> CompareGalleys {
    let a = compare_side(ui, id, a, font, small);
    let b = compare_side(ui, id, b, font, small);
    CompareGalleys {
        label: galley(ui, egui::RichText::new(label).size(small)),
        mark_a: galley(ui, mark("A", small)),
        a,
        mark_b: galley(ui, mark("B", small)),
        b,
        diff: diff.map(|d| galley(ui, egui::RichText::new(d).size(font).strong())),
    }
}

/// One compare card, the full card's shape: the label on top, then shot A's
/// value, shot B's value and their difference on one row — each side marked
/// with its letter, the difference in the muted text. The same chrome,
/// stripe, fonts and value pieces as [`card_sized`]; `None` values are the
/// dim dash.
#[allow(clippy::too_many_arguments)]
pub fn card_compare(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    rect: egui::Rect,
    label: &str,
    a: Option<(&str, &str)>,
    b: Option<(&str, &str)>,
    diff: Option<&str>,
    font: f32,
    small: f32,
) -> egui::Response {
    let (response, palette, strong) = chrome(ui, id, rect, a.is_some() || b.is_some());
    // The galleys first, and a block taller than the card allows shrinks its
    // number — the 10 px insets hold, as in [`card_sized`].
    let avail = (rect.height() - 20.0).max(8.0);
    let mut font = font;
    let mut small = small;
    let g = loop {
        small = small.min(small_size(font));
        let g = compare_galleys(ui, label, id, a, b, diff, font, small);
        if g.block_h() <= avail || font <= 12.0 {
            break g;
        }
        font -= 1.0;
    };
    let text_x = rect.min.x + pad_left(font);
    let top = rect.center().y - g.block_h() / 2.0;
    ui.painter()
        .galley(egui::pos2(text_x, top), g.label.clone(), palette.muted);
    let y = top + g.label.size().y + 4.0;
    paint_compare_row(ui, &g, text_x, y, strong, palette);
    response
}

/// One compare card on one line — the Slim size's shape: the label, then
/// shot A's value, shot B's value and their difference, side by side like
/// [`card_row`].
#[allow(clippy::too_many_arguments)]
pub fn card_compare_row(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    rect: egui::Rect,
    label: &str,
    a: Option<(&str, &str)>,
    b: Option<(&str, &str)>,
    diff: Option<&str>,
    font: f32,
    small: f32,
) -> egui::Response {
    let (response, palette, strong) = chrome(ui, id, rect, a.is_some() || b.is_some());
    let g = compare_galleys(ui, label, id, a, b, diff, font, small);
    let text_x = rect.min.x + pad_left(font);
    let cy = rect.center().y;
    let label_w = g.label.size().x;
    ui.painter().galley(
        egui::pos2(text_x, cy - g.label.size().y / 2.0),
        g.label.clone(),
        palette.muted,
    );
    let row_h = g.a.num.size().y.max(g.b.num.size().y);
    paint_compare_row(
        ui,
        &g,
        text_x + label_w + 8.0,
        cy - row_h / 2.0,
        strong,
        palette,
    );
    response
}

/// The value row of a compare card at `x`, `y`: the A mark and value, the B
/// mark and value, and the difference, bottom-aligned to the number row the
/// way [`paint_value_row`] aligns the pieces of one value.
fn paint_compare_row(
    ui: &mut egui::Ui,
    g: &CompareGalleys,
    mut x: f32,
    y: f32,
    strong: egui::Color32,
    palette: theme::Palette,
) {
    let num_h = g.a.num.size().y.max(g.b.num.size().y);
    for (mark, side) in [(&g.mark_a, &g.a), (&g.mark_b, &g.b)] {
        ui.painter().galley(
            egui::pos2(x, y + num_h - mark.size().y),
            mark.clone(),
            palette.muted,
        );
        x += mark.size().x + MARK_GAP;
        paint_value_row(ui, side, x, y, strong, palette.muted);
        x += side.row_w() + COMPARE_GAP;
    }
    if let Some(diff) = &g.diff {
        ui.painter().galley(
            egui::pos2(x, y + num_h - diff.size().y),
            diff.clone(),
            palette.muted,
        );
    }
}

/// What a full compare card wants at the size's fonts: the width of the two
/// sides' values with their marks and the difference at the widest values
/// the sides can carry, and the height of the two stacked rows.
#[allow(clippy::too_many_arguments)]
pub fn compare_card_size(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    label: &str,
    a: Option<(&str, &str)>,
    b: Option<(&str, &str)>,
    diff: Option<&str>,
    font: f32,
    small: f32,
) -> (f32, f32) {
    let g = compare_galleys(ui, label, id, a, b, diff, font, small);
    (pad_left(font) + g.row_w() + 10.0, g.block_h() + 20.0)
}

/// What a slim compare card wants at its sizes: the one-line width with the
/// label beside the values, and the height of the one line.
#[allow(clippy::too_many_arguments)]
pub fn compare_row_card_size(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    label: &str,
    a: Option<(&str, &str)>,
    b: Option<(&str, &str)>,
    diff: Option<&str>,
    font: f32,
    small: f32,
) -> (f32, f32) {
    let g = compare_galleys(ui, label, id, a, b, diff, font, small);
    (
        pad_left(font) + g.label.size().x + 8.0 + g.row_w() + 10.0,
        g.line_h() + 14.0,
    )
}

/// The number row at `y`: number, degree sign, unit and letter with the gaps
/// the cards draw between them, the last pieces bottom-aligned to the number.
fn paint_value_row(
    ui: &mut egui::Ui,
    g: &ValueGalleys,
    mut x: f32,
    y: f32,
    strong: egui::Color32,
    muted: egui::Color32,
) {
    let num_h = g.num.size().y;
    ui.painter().galley(egui::pos2(x, y), g.num.clone(), strong);
    x += g.num.size().x + 2.0;
    if let Some(deg) = &g.deg {
        ui.painter()
            .galley(egui::pos2(x, y + num_h - deg.size().y), deg.clone(), strong);
        x += deg.size().x + 1.0;
    }
    if let Some(unit) = &g.unit {
        ui.painter().galley(
            egui::pos2(x, y + num_h - unit.size().y),
            unit.clone(),
            muted,
        );
        x += unit.size().x + 3.0;
    }
    if let Some(side) = &g.side {
        ui.painter().galley(
            egui::pos2(x, y + num_h - side.size().y),
            side.clone(),
            strong,
        );
    }
}

fn galley(ui: &mut egui::Ui, text: egui::RichText) -> std::sync::Arc<egui::Galley> {
    egui::WidgetText::from(text).into_galley(ui, None, f32::INFINITY, egui::FontSelection::Default)
}

/// [`text_sizes`] at a whole [`CardStyle`] (its label size too).
pub fn text_sizes_styled(
    ui: &mut egui::Ui,
    id: Option<MetricId>,
    label: &str,
    value: &str,
    unit: &str,
    style: CardStyle,
) -> (f32, f32, f32) {
    let parts = value_parts_of(id, value, unit);
    let g = value_galleys_l(
        ui,
        label,
        &parts,
        style.font,
        style.small,
        style.label_size(),
    );
    (g.row_w(), g.label.size().x, g.block_h())
}

/// The galleys of one value's two texts at their sizes: the label, and the
/// number row (number, degree sign, unit, letter) as [`card_sized`] and
/// [`card_row`] draw them.
#[derive(Clone)]
struct ValueGalleys {
    label: std::sync::Arc<egui::Galley>,
    num: std::sync::Arc<egui::Galley>,
    deg: Option<std::sync::Arc<egui::Galley>>,
    unit: Option<std::sync::Arc<egui::Galley>>,
    side: Option<std::sync::Arc<egui::Galley>>,
}

impl ValueGalleys {
    /// The width of the number row with the gaps [`paint_value_row`] draws
    /// between the pieces.
    fn row_w(&self) -> f32 {
        let mut row = self.num.size().x + 2.0;
        if let Some(deg) = &self.deg {
            row += deg.size().x + 1.0;
        }
        if let Some(unit) = &self.unit {
            row += unit.size().x + 3.0;
        }
        if let Some(side) = &self.side {
            row += side.size().x;
        }
        row
    }
    /// The height of the two stacked rows as [`card_sized`] draws them.
    fn block_h(&self) -> f32 {
        self.label.size().y + 4.0 + self.num.size().y
    }
    /// The height of the one line as [`card_row`] draws them.
    fn line_h(&self) -> f32 {
        self.label.size().y.max(self.num.size().y)
    }
}

fn value_galleys(
    ui: &mut egui::Ui,
    label: &str,
    parts: &ValueParts,
    font: f32,
    small: f32,
) -> ValueGalleys {
    value_galleys_l(ui, label, parts, font, small, small)
}

/// [`value_galleys`] with the label's own size.
fn value_galleys_l(
    ui: &mut egui::Ui,
    label: &str,
    parts: &ValueParts,
    font: f32,
    small: f32,
    label_size: f32,
) -> ValueGalleys {
    ValueGalleys {
        label: galley(ui, egui::RichText::new(label).size(label_size)),
        num: galley(ui, egui::RichText::new(&parts.number).size(font).strong()),
        deg: parts
            .degree
            .then(|| galley(ui, egui::RichText::new("°").size(font).strong())),
        unit: (!parts.unit.is_empty())
            .then(|| galley(ui, egui::RichText::new(&parts.unit).size(small))),
        side: parts.side.map(|side| {
            let letter = if side == Side::L { "L" } else { "R" };
            galley(
                ui,
                egui::RichText::new(letter).size(side_size(font)).strong(),
            )
        }),
    }
}

#[cfg(test)]
thread_local! {
    /// Every card and its stripe of the last values draw, for the padding
    /// test: the text must sit inside the insets, clear of the stripe.
    static CARDS: std::cell::RefCell<Vec<(egui::Rect, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub fn clear_card_rects() {
    CARDS.with(|cards| cards.borrow_mut().clear());
}

#[cfg(test)]
pub fn last_card_rects() -> Vec<(egui::Rect, egui::Rect)> {
    CARDS.with(|cards| cards.borrow().clone())
}

#[cfg(test)]
thread_local! {
    /// The baseline y of every one-line tile of the last draw, in the order
    /// the tiles were drawn — the line the label, the number and the unit
    /// share. The number never descends, so its glyph bottom IS the
    /// baseline; the tests read it to check the whole tile sits on it.
    static TILE_BASELINES: std::cell::RefCell<Vec<f32>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub fn record_tile_baseline(y: f32) {
    TILE_BASELINES.with(|b| b.borrow_mut().push(y));
}

#[cfg(test)]
pub fn clear_tile_baselines() {
    TILE_BASELINES.with(|b| b.borrow_mut().clear());
}

#[cfg(test)]
pub fn last_tile_baselines() -> Vec<f32> {
    TILE_BASELINES.with(|b| b.borrow().clone())
}

#[cfg(test)]
thread_local! {
    /// The sizes of the last values draw, for the size tests.
    static SIZES: std::cell::Cell<Option<ValueSizes>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn last_sizes() -> Option<ValueSizes> {
    SIZES.get()
}

/// What the values area decided: the two column counts, the two number
/// sizes, the two row heights and the cell widths. Pure, so the arrangement
/// scorer and the tests read the same numbers the window draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueSizes {
    pub big_cols: usize,
    pub cols: usize,
    pub big_font: f32,
    pub font: f32,
    pub big_h: f32,
    pub h: f32,
    pub big_cell_w: f32,
    pub cell_w: f32,
    pub rows_big: usize,
    pub rows_norm: usize,
    pub content_h: f32,
    pub needs_bar: bool,
}

/// One arrangement's sizing outcome while the best is chosen.
#[derive(Clone, Copy)]
struct Candidate {
    /// The score: the normal number held to the 1.6 ratio, then the number
    /// itself, then fewer rows.
    key: (f32, f32, f32),
    font: f32,
    big_font: f32,
    big_cols: usize,
    cols: usize,
    h: f32,
    big_h: f32,
}

/// The em weights of the number row's parts, as the card draws them: the
/// number and its degree sign at the number's size, the letter at three
/// fifths, the unit at a third — so the estimate is the width the card
/// really wants, not a worst case.
const NUM_EM: f32 = 0.58;
const DEGREE_EM: f32 = 0.55;
const SIDE_EM: f32 = 0.35;
const UNIT_EM: f32 = 0.19;
const LABEL_EM: f32 = 0.20;

/// The em width of one value's number row: its pieces at their own sizes.
pub fn num_row_em(parts: &ValueParts) -> f32 {
    let mut em = parts.number.chars().count() as f32 * NUM_EM;
    if parts.degree {
        em += DEGREE_EM;
    }
    if parts.side.is_some() {
        em += SIDE_EM;
    }
    em += parts.unit.chars().count() as f32 * UNIT_EM;
    em
}

/// The width one card's text wants at `font`: the number row with its
/// degree, letter and unit, or the label — plus the insets.
fn need_w(num_em: f32, label_chars: f32, font: f32) -> f32 {
    // The label sits above the number at the small size, so it constrains
    // the font far less than a full-size line would: holding it to the full
    // size left dead space above and below every number.
    let small = (font * 0.32).max(13.0);
    (num_em * font).max(label_chars * LABEL_EM * small) + pad_left(font) + 10.0
}

/// The sizes that fill `available_w` x `available_h` with `big_n` big and
/// `normal_n` normal cards: the column counts that give the LARGEST number
/// size, the rows as tall as the height allows (a big row about 1.6 times a
/// normal one), no card taller than about 45% of the area — only very few
/// values leave space, and then the block centres.
pub fn size_values(
    available_w: f32,
    available_h: f32,
    big_n: usize,
    normal_n: usize,
    num_em: f32,
    label_chars: f32,
) -> ValueSizes {
    let cap = available_h * 0.45;
    let width_font = |cols: usize| -> f32 {
        let cell = ((available_w - GAP * (cols as f32 - 1.0)) / cols as f32).max(40.0);
        let mut f = 200.0;
        while f > 12.0 && need_w(num_em, label_chars, f) > cell {
            f -= 1.0;
        }
        f.max(12.0)
    };
    let mut cands: Vec<Candidate> = Vec::new();
    for big_cols in 2..=big_n.clamp(2, 8).min(4) {
        if big_cols > big_n.max(2) {
            continue;
        }
        for cols in 2..=normal_n.clamp(2, 8).min(8) {
            if cols > normal_n.max(2) && normal_n > 0 {
                continue;
            }
            let rows_big = if big_n == 0 {
                0
            } else {
                big_n.div_ceil(big_cols)
            };
            let rows_norm = if normal_n == 0 {
                0
            } else {
                normal_n.div_ceil(cols)
            };
            let rows = rows_big + rows_norm;
            if rows == 0 {
                continue;
            }
            let gaps = (rows as f32 - 1.0) * GAP;
            // One big row over one normal row fills the height at 1.6 : 1.
            let cap = if rows_big == 1 && rows_norm == 1 {
                available_h * 0.62
            } else {
                cap
            };
            // A big row is 1.6 times a normal one; the budget divides what
            // is left between them, and no card takes more than the cap.
            let budget = (available_h - gaps) / (rows_big as f32 * 1.6 + rows_norm as f32);
            let h = budget.min(cap / 1.6).max(44.0);
            let big_h = (h * 1.6).min(cap);
            // The rows' height budget, exactly as the card draws it: the
            // galleys measure 1.15 of their size, the block is the label
            // (1.15 of the small size), 4 px and the number (1.15 of the
            // font), with 10 px insets top and bottom. A short row shrinks
            // its number before it eats the insets.
            let fits = |row_h: f32| -> f32 {
                // small = 0.32 * font until the 13 px floor takes over at
                // font 40.6, so the block is piecewise in the font.
                if row_h >= 85.6 {
                    ((row_h - 24.0) / 1.518).max(12.0)
                } else {
                    ((row_h - 39.0) / 1.15).max(12.0)
                }
            };
            let font = width_font(cols).min(fits(h));
            let big_font = width_font(big_cols).min(fits(big_h));
            // A big row that ends up with smaller numbers than the normal
            // ones is not doing its job: those candidates are out.
            if big_n > 0 && big_font < font {
                continue;
            }
            // The largest normal number the big row can stand wins; the
            // effective size is the normal number held to the 1.6 ratio, so
            // a few columns of giants cannot beat a balanced grid.
            let key = (font.min(big_font / 1.6), font, -(rows as f32));
            let candidate = Candidate {
                key,
                font,
                big_font,
                big_cols,
                cols,
                h,
                big_h,
            };
            cands.push(candidate);
        }
    }
    // A column count that divides the values leaves no hole in the last
    // row; it wins when its numbers are within ten per cent of the best.
    let best_font = cands.iter().map(|c| c.font).fold(0.0, f32::max);
    let divides = |c: &Candidate| normal_n > 0 && normal_n.is_multiple_of(c.cols);
    let mut best: Option<Candidate> = cands
        .iter()
        .filter(|c| divides(c) && c.font >= 0.9 * best_font)
        .max_by(|a, b| {
            a.key
                .partial_cmp(&b.key)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .copied();
    if best.is_none() {
        best = cands
            .iter()
            .max_by(|a, b| {
                a.key
                    .partial_cmp(&b.key)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .copied();
    }
    let Candidate {
        font,
        big_font,
        big_cols,
        cols,
        h,
        big_h,
        ..
    } = best.unwrap_or(Candidate {
        key: (12.0, 12.0, 0.0),
        font: 12.0,
        big_font: 12.0,
        big_cols: 2,
        cols: 2,
        h: 44.0,
        big_h: 70.0,
    });
    let rows_big = if big_n == 0 {
        0
    } else {
        big_n.div_ceil(big_cols)
    };
    let rows_norm = if normal_n == 0 {
        0
    } else {
        normal_n.div_ceil(cols)
    };
    let content_h = rows_big as f32 * big_h
        + rows_norm as f32 * h
        + ((rows_big + rows_norm) as f32 - 1.0).max(0.0) * GAP;
    // Too tall even at the smallest font is the scroll's job; so is a
    // number that can only reach the floor — 12 px is not readable from the
    // hitting position, and the bar says the rest is there to scroll to.
    let needs_bar = content_h > available_h + 4.0
        || (normal_n > 0 && font <= 12.0)
        || (big_n > 0 && big_font <= 12.0);
    ValueSizes {
        big_cols,
        cols,
        big_font,
        font,
        big_h,
        h,
        big_cell_w: ((available_w - GAP * (big_cols as f32 - 1.0)) / big_cols as f32).max(40.0),
        cell_w: ((available_w - GAP * (cols as f32 - 1.0)) / cols as f32).max(40.0),
        rows_big,
        rows_norm,
        content_h,
        needs_bar,
    }
}

/// The values area: the picked values in their order, the big ones first in
/// their own rows, filling the area's width and height, scrolling with a
/// visible bar only when even the smallest font overflows.
pub fn render(ui: &mut egui::Ui, layout: &crate::settings::LastShotLayout, tiles: &[ShotMetric]) {
    let available_w = ui.available_width();
    let available_h = ui.available_height();
    #[cfg(test)]
    CARDS.with(|cards| cards.borrow_mut().clear());
    if layout.values.is_empty() {
        ui.add_space(8.0);
        ui.weak("No values picked -- open Customize to choose some.");
        return;
    }
    let big: Vec<&LastShotValuePick> = layout.values.iter().filter(|v| v.big).collect();
    let normal: Vec<&LastShotValuePick> = layout.values.iter().filter(|v| !v.big).collect();
    let shown = |pick: &&LastShotValuePick| -> bool {
        tiles.iter().any(|t| t.id == Some(pick.id)) || layout.keep_missing
    };
    // The widest text of the shown picks: the number row in em at its own
    // part sizes, the label in characters.
    let chars_of = |group: &Vec<&LastShotValuePick>| -> (f32, f32) {
        let mut num = 0.0f32;
        let mut label = 0.0f32;
        for pick in group.iter().filter(|p| shown(p)) {
            if let Some(m) = tiles.iter().find(|t| t.id == Some(pick.id)) {
                let parts = value_parts(pick.id, &m.value, m.unit);
                num = num.max(num_row_em(&parts));
                label = label.max(m.label.chars().count() as f32);
            }
        }
        (num.max(2.0), label.max(4.0))
    };
    let (big_num, big_label) = chars_of(&big);
    let (norm_num, norm_label) = chars_of(&normal);
    let big_size = if big.is_empty() {
        ValueSizes {
            big_font: 12.0,
            big_h: 44.0,
            big_cols: 2,
            rows_big: 0,
            ..size_values(available_w, available_h, 0, 0, 4.0, 4.0)
        }
    } else {
        size_values(available_w, available_h, big.len(), 0, big_num, big_label)
    };
    let sizes = if normal.is_empty() {
        ValueSizes {
            font: 12.0,
            h: 44.0,
            cols: 2,
            rows_norm: 0,
            ..big_size
        }
    } else {
        size_values(
            available_w,
            available_h,
            big.len(),
            normal.len(),
            big_num.max(norm_num),
            big_label.max(norm_label),
        )
    };
    let _ = big_size;
    #[cfg(test)]
    SIZES.set(Some(sizes));
    let scroll = egui::ScrollArea::vertical()
        .id_salt("ls_values")
        .auto_shrink([false, true])
        .max_height(available_h)
        // While the cards overflow, the bar shows that they do and gives a
        // handle to reach the rest.
        .scroll_bar_visibility(if sizes.needs_bar {
            egui::containers::scroll_area::ScrollBarVisibility::AlwaysVisible
        } else {
            egui::containers::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
        })
        .show(ui, |ui| {
            // With room to spare — only very few values leave any — the
            // block sits centred instead of pinned to the top.
            // The rows' gaps are the explicit spaces between them: egui's
            // own item spacing would add to them, not replace them.
            ui.spacing_mut().item_spacing.y = 0.0;
            if !sizes.needs_bar && sizes.content_h < available_h - 4.0 {
                ui.add_space(((available_h - sizes.content_h) / 2.0).max(0.0));
            }
            let mut first = true;
            for (group, cols, cell_w, font, row_h) in [
                (
                    &big,
                    sizes.big_cols,
                    sizes.big_cell_w,
                    sizes.big_font,
                    sizes.big_h,
                ),
                (&normal, sizes.cols, sizes.cell_w, sizes.font, sizes.h),
            ] {
                let picks: Vec<&LastShotValuePick> =
                    group.iter().copied().filter(|p| shown(p)).collect();
                if picks.is_empty() {
                    continue;
                }
                let row_w = cols as f32 * cell_w + (cols as f32 - 1.0) * GAP;
                for (ci, chunk) in picks.chunks(cols).enumerate() {
                    if !first || ci > 0 {
                        ui.add_space(GAP);
                    }
                    first = false;
                    // The last row's cards stretch to fill the width
                    // instead of leaving holes beside them.
                    let n = chunk.len() as f32;
                    let cw = if chunk.len() == cols {
                        cell_w
                    } else {
                        (row_w - (n - 1.0) * GAP) / n
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        for pick in chunk {
                            let metric = tiles.iter().find(|t| t.id == Some(pick.id));
                            let (rect, _) =
                                ui.allocate_at_least(egui::vec2(cw, row_h), egui::Sense::hover());
                            let rect = egui::Rect::from_min_size(rect.min, egui::vec2(cw, row_h));
                            let response = card(ui, metric, Some(pick.id), rect, font);
                            if let Some(hover) = metric.and_then(|m| m.hover) {
                                response.on_hover_text(hover);
                            }
                        }
                    });
                }
            }
        });
    let _ = scroll;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every tile's label and the missing-value lookup are one list: a dash
    /// card names its value exactly as a measured card does.
    #[test]
    fn the_missing_card_names_its_value_like_the_tile() {
        let max = crate::measurement::ShotRecord {
            shot_number: 1,
            result: "Good".into(),
            club: "Driver".into(),
            smash_factor: 1.48,
            club_speed: 115.2,
            ball_speed: 170.5,
            spin_axis: -2.5,
            spin_rate: 2600.0,
            hla: 1.2,
            vla: 12.4,
            back_spin: 2590.0,
            side_spin: -150.0,
            attack_angle: Some(2.5),
            club_path: Some(-1.2),
            carry: Some(265.0),
            total: Some(285.4),
            side_carry: Some(-8.2),
            apex: Some(85.3),
            descent_angle: Some(38.6),
            face_angle: Some(0.5),
            dynamic_loft: Some(11.8),
            impact_horizontal: Some(0.42),
            impact_vertical: Some(-0.31),
            flight_path: None,
            club_est_type: None,
            club_num_gs_obs: None,
            club_proj_error: None,
        };
        let tiles = crate::ui::shot_metrics::tiles(&max);
        assert_eq!(tiles.len(), 20);
        for t in &tiles {
            let id = t.id.expect("a tile carries its id");
            assert_eq!(t.label, label_of(id), "{id:?} labels differ");
        }
    }

    /// A left/right value reads with its letter, zero without one, and every
    /// other value keeps its sign: the letters come from the drawings' own
    /// convention (positive to the right). The legend of the drawings reads
    /// the same pieces, so one value never reads two ways in one window.
    #[test]
    fn left_right_formatting_follows_the_drawings() {
        let p = value_parts(MetricId::LaunchH, "-2.5", "°");
        assert_eq!(p.number, "2.5");
        assert!(p.degree);
        assert_eq!(p.side, Some(Side::L));
        assert_eq!(format_value(&p), "2.5° L");
        let p = value_parts(MetricId::SpinAxis, "3.0", "°");
        assert_eq!(p.side, Some(Side::R));
        assert_eq!(format_value(&p), "3.0° R");
        let p = value_parts(MetricId::FaceAngle, "0.0", "°");
        assert_eq!(p.side, None);
        assert_eq!(format_value(&p), "0.0°");
        // Side Spin reads left/right on proof: both connectors compute it
        // as spin rate x sin(spin axis), so its sign always follows the
        // axis's. Side Carry keeps its sign: the unit's own value.
        let p = value_parts(MetricId::SideSpin, "-150", "rpm");
        assert_eq!(p.number, "150");
        assert_eq!(p.side, Some(Side::L));
        assert_eq!(format_value(&p), "150 rpm L");
        let p = value_parts(MetricId::SideCarry, "-8.2", "yd");
        assert_eq!(p.number, "-8.2");
        assert_eq!(p.side, None);
        assert_eq!(format_value(&p), "-8.2 yd");
        let p = value_parts(MetricId::BallSpeed, "133.0", "mph");
        assert_eq!(format_value(&p), "133.0 mph");
    }
}

/// The bar logic: a window too small for every value at any column count —
/// the numbers can only reach the floor — scrolls with a visible bar instead
/// of shrinking into unreadability; a roomy window fills and shows all.
#[test]
fn the_smallest_window_scrolls_with_a_visible_bar() {
    let tiny = size_values(320.0, 240.0, 4, 16, 2.9, 13.0);
    assert!(
        tiny.needs_bar,
        "320x240 with 20 values must scroll: {tiny:?}"
    );
    let roomy = size_values(944.0, 493.0, 4, 16, 2.9, 13.0);
    assert!(!roomy.needs_bar, "944x493 with 20 values fits: {roomy:?}");
}

/// The number-size goals from the hitting position: with the twelve default
/// values the big numbers reach at least 90 px in a 1920x1080 window's values
/// area and 52 px in a 1280x720 one, the normal ones 52 and 32.
#[test]
fn the_numbers_reach_their_goals_at_the_review_sizes() {
    // The areas the window's own scorer gives the values at the two sizes,
    // with the twelve default values and the video and drawings on.
    let area_big = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1912.0, 1004.0));
    let r = crate::ui::last_shot_window::layout::resolve(
        area_big,
        &crate::settings::LastShotLayout::default(),
        true,
        3,
        false,
        crate::settings::LastShotLayout::default().splits,
    );
    let v = r.slots[0].expect("the values always have a slot");
    let s = size_values(v.width(), v.height(), 4, 8, 2.9, 13.0);
    assert!(s.big_font >= 90.0, "1920x1080 big number only {s:?}");
    assert!(s.font >= 52.0, "1920x1080 normal number only {s:?}");
    let area_small = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1272.0, 628.0));
    let r = crate::ui::last_shot_window::layout::resolve(
        area_small,
        &crate::settings::LastShotLayout::default(),
        true,
        3,
        false,
        crate::settings::LastShotLayout::default().splits,
    );
    let v = r.slots[0].expect("the values always have a slot");
    let s = size_values(v.width(), v.height(), 4, 8, 2.9, 13.0);
    assert!(s.big_font >= 52.0, "1280x720 big number only {s:?}");
    assert!(s.font >= 32.0, "1280x720 normal number only {s:?}");
}

/// The insets: the text starts at least 14 px right of the stripe and 10 px
/// below the card's top, at every font the window can pick; the stripe stays
/// inside the rounded card.
#[test]
fn the_text_insets_hold_at_every_font() {
    for font in [12.0, 16.0, 24.0, 40.0, 60.0, 90.0, 120.0] {
        let left = pad_left(font);
        // The stripe occupies min.x+5 .. min.x+8; the text clears it by 14.
        assert!(left >= 22.0, "font {font}: left inset only {left}");
    }
    // The stripe inside the rounded card at every card height.
    for h in [44.0_f32, 80.0, 160.0, 300.0] {
        let stripe =
            egui::Rect::from_min_size(egui::pos2(5.0, 6.0), egui::vec2(3.0, (h - 12.0).max(4.0)));
        let card = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, h));
        assert!(
            card.contains_rect(stripe),
            "the stripe stays inside the card"
        );
    }
}

/// Equal gaps: the columns and their gaps fill the width exactly, and the
/// rows and their gaps fill the content height — 10 px everywhere.
#[test]
fn the_gaps_are_equal_and_the_area_is_filled() {
    for (w, h) in [(1171.0, 990.0), (780.0, 630.0), (560.0, 420.0)] {
        let s = size_values(w, h, 4, 8, 2.9, 13.0);
        let width_used = s.cell_w * s.cols as f32 + GAP * (s.cols as f32 - 1.0);
        assert!(
            (width_used - w).abs() < 0.5,
            "cols fill the width: {width_used} vs {w}"
        );
        let big_width = s.big_cell_w * s.big_cols as f32 + GAP * (s.big_cols as f32 - 1.0);
        assert!(
            (big_width - w).abs() < 0.5,
            "big cols fill the width: {big_width} vs {w}"
        );
        let rows = s.rows_big + s.rows_norm;
        let content =
            s.rows_big as f32 * s.big_h + s.rows_norm as f32 * s.h + (rows as f32 - 1.0) * GAP;
        assert!(
            (content - s.content_h).abs() < 0.5,
            "rows and gaps fill the content"
        );
    }
}

/// The ladder a chosen size walks when the band cannot show two rows:
/// chosen first, then one step at a time down to the floor — Spacious
/// through the between-size to Comfortable and never below, Comfortable
/// toward Compact, Compact alone. Every metric of a step lies between the
/// two sizes it stands in for.
#[test]
fn the_size_ladder_steps_down_to_its_floor() {
    use crate::settings::HomeDensity as D;
    let spacious = tile_ladder(D::Spacious);
    assert_eq!(spacious.len(), 3);
    assert_eq!(spacious[0], TileLook::of(D::Spacious));
    assert_eq!(spacious[2], TileLook::of(D::Comfortable));
    let comfortable = tile_ladder(D::Comfortable);
    assert_eq!(comfortable.len(), 3);
    assert_eq!(comfortable[0], TileLook::of(D::Comfortable));
    assert_eq!(comfortable[2], TileLook::of(D::Compact));
    assert_eq!(tile_ladder(D::Compact), vec![TileLook::of(D::Compact)]);
    for (a, b, mid) in [
        (spacious[0], spacious[2], spacious[1]),
        (comfortable[0], comfortable[2], comfortable[1]),
    ] {
        assert!(mid.value < a.value && mid.value > b.value, "value steps");
        assert!(mid.label < a.label && mid.label > b.label, "label steps");
        assert!(mid.pad_y < a.pad_y && mid.pad_y > b.pad_y, "pad steps");
        assert!(mid.gap < a.gap && mid.gap > b.gap, "gap steps");
    }
}
