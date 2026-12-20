//! The Shot Data table's filters: a club choice, a shot-kind choice and
//! advanced rules over any column — including the ones the table does not
//! show. The filters change the table only: the Last Shot panel, the replay
//! windows and the saved shots never see them. They are UI state, not a
//! setting: a restart starts from "no filters".
//!
//! The logic here is pure — a [`ShotFilters`] plus a [`ShotRecord`] decide
//! one shot's place in the list — so every rule the window offers is pinned
//! by a test below.

use crate::measurement::ShotRecord;
use crate::shot_store::StoredShot;
use crate::state::UiState;
use crate::ui::{shot_metrics, theme};
use eframe::egui;

/// A shot the unit recorded with the putter: the club code is "PT", the one
/// club code in the wire's club tables that is not a full swing (and the one
/// the putting window follows). A full swing is every other shot.
pub fn is_putt(shot: &ShotRecord) -> bool {
    shot.club.trim().eq_ignore_ascii_case("PT")
}

/// The shot-kind choice: every shot, the full swings only, or the putts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShotKind {
    #[default]
    All,
    FullSwings,
    Putts,
}

impl ShotKind {
    /// The menu's entries, in order.
    pub const ALL: [ShotKind; 3] = [ShotKind::All, ShotKind::FullSwings, ShotKind::Putts];

    /// The short label the header's menu button carries.
    pub fn label(self) -> &'static str {
        match self {
            ShotKind::All => "Show: All",
            ShotKind::FullSwings => "Show: Full swings",
            ShotKind::Putts => "Show: Putts",
        }
    }

    /// The entry's full words, in the menu.
    pub fn option(self) -> &'static str {
        match self {
            ShotKind::All => "All shots",
            ShotKind::FullSwings => "Full swings only",
            ShotKind::Putts => "Putts only",
        }
    }
}

/// Which column a rule reads. The Shot and Result columns and every measured
/// value — the table's, shown or hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterColumn {
    Shot,
    Result,
    Metric(shot_metrics::MetricId),
}

impl FilterColumn {
    /// Every column a rule can read, in the menu's order.
    pub fn all() -> Vec<FilterColumn> {
        let mut cols = vec![FilterColumn::Shot, FilterColumn::Result];
        cols.extend(shot_metrics::MetricId::ALL.iter().copied().map(FilterColumn::Metric));
        cols
    }

    /// The name the column carries in the table, so the rule names what the
    /// user sees.
    pub fn label(self) -> String {
        match self {
            FilterColumn::Shot => "Shot".to_string(),
            FilterColumn::Result => "Result".to_string(),
            FilterColumn::Metric(id) => shot_metrics::table_name(id).to_string(),
        }
    }

    /// Whether the column's values carry a sign that says left or right.
    pub fn has_direction(self) -> bool {
        match self {
            FilterColumn::Metric(id) => id.left_right(),
            _ => false,
        }
    }

    /// The condition a fresh rule on this column opens with. Every numeric
    /// column — the Shot column and every measured value — opens on "at
    /// least": its default value of 0 keeps every shot the column measured,
    /// so a fresh rule narrows nothing until the user gives it a value that
    /// means something. The Result text column compares one word, so it
    /// opens on "is".
    pub fn default_condition(self) -> Condition {
        match self {
            FilterColumn::Result => Condition::Is,
            FilterColumn::Shot | FilterColumn::Metric(_) => Condition::AtLeast,
        }
    }

    /// The value a fresh rule on this column starts with.
    pub fn default_value(self) -> RuleValue {
        match self {
            FilterColumn::Result => RuleValue::Text(String::new()),
            _ => RuleValue::Number(0.0),
        }
    }
}

/// What a rule does with the value it reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Condition {
    #[default]
    Is,
    /// Text columns only.
    IsNot,
    AtLeast,
    AtMost,
    Between,
}

impl Condition {
    /// The conditions a column type offers: numbers compare, text matches.
    pub fn for_column(column: FilterColumn) -> Vec<Condition> {
        match column {
            FilterColumn::Result => vec![Condition::Is, Condition::IsNot],
            _ => vec![Condition::Is, Condition::AtLeast, Condition::AtMost, Condition::Between],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Condition::Is => "is",
            Condition::IsNot => "is not",
            Condition::AtLeast => "at least",
            Condition::AtMost => "at most",
            Condition::Between => "between",
        }
    }
}

/// Which way a signed value points: the values whose sign says left or right
/// read right-positive (see [`shot_metrics::MetricId::left_right`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftRight {
    Left,
    Right,
}

impl LeftRight {
    pub fn label(self) -> &'static str {
        match self {
            LeftRight::Left => "Left (L)",
            LeftRight::Right => "Right (R)",
        }
    }

    /// Whether a value points this way: left is negative, right is positive.
    /// Zero points neither.
    pub fn matches(self, value: f64) -> bool {
        match self {
            LeftRight::Left => value < 0.0,
            LeftRight::Right => value > 0.0,
        }
    }
}

/// What a rule compares against.
#[derive(Debug, Clone, PartialEq)]
pub enum RuleValue {
    Number(f64),
    /// Both ends; the rule keeps values between them, whichever order they
    /// were typed in.
    Range { from: f64, to: f64 },
    Text(String),
    /// For the values whose sign says left or right: the left (negative) or
    /// the right (positive) ones.
    Side(LeftRight),
}

/// One rule: a column, a condition and a value.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub column: FilterColumn,
    pub condition: Condition,
    pub value: RuleValue,
}

impl Rule {
    /// A fresh rule: the Shot column, "at least", zero — the condition and
    /// value the column opens with.
    pub fn new() -> Self {
        Self {
            column: FilterColumn::Shot,
            condition: FilterColumn::Shot.default_condition(),
            value: FilterColumn::Shot.default_value(),
        }
    }

    /// Whether the rule actually filters: it has a value that means
    /// something. An inactive rule changes nothing and is not counted.
    pub fn is_active(&self) -> bool {
        match &self.value {
            RuleValue::Number(v) => v.is_finite(),
            RuleValue::Range { from, to } => from.is_finite() && to.is_finite(),
            RuleValue::Text(t) => !t.trim().is_empty(),
            RuleValue::Side(_) => true,
        }
    }

    /// The shot's value for this column: the number or text a rule reads.
    /// `None` is "not measured" — a rule never matches it.
    fn column_value(&self, shot: &ShotRecord) -> Option<ColumnValue> {
        match self.column {
            FilterColumn::Shot => Some(ColumnValue::Number(shot.shot_number as f64)),
            FilterColumn::Result => Some(ColumnValue::Text(shot.result.clone())),
            FilterColumn::Metric(id) => shot_metrics::value(id, shot).map(ColumnValue::Number),
        }
    }

    /// Whether the shot passes this rule.
    pub fn matches(&self, shot: &ShotRecord) -> bool {
        if !self.is_active() {
            // Not a filter yet: it keeps every shot.
            return true;
        }
        let Some(value) = self.column_value(shot) else {
            // The column was not measured for this shot: no rule matches.
            return false;
        };
        match (&value, &self.value) {
            (ColumnValue::Number(v), RuleValue::Side(side)) => {
                self.condition == Condition::Is
                    && self.column.has_direction()
                    && side.matches(*v)
            }
            (ColumnValue::Number(v), RuleValue::Number(n)) => match self.condition {
                Condition::Is => close(*v, *n),
                Condition::AtLeast => *v >= *n - 1e-9,
                Condition::AtMost => *v <= *n + 1e-9,
                Condition::Between => {
                    let (lo, hi) = match &self.value {
                        RuleValue::Range { from, to } => (from.min(*to), from.max(*to)),
                        _ => return false,
                    };
                    *v >= lo - 1e-9 && *v <= hi + 1e-9
                }
                Condition::IsNot => false,
            },
            (ColumnValue::Number(_), RuleValue::Range { .. }) => {
                self.condition == Condition::Between
                    && match &self.value {
                        RuleValue::Range { from, to } => {
                            let v = match &value {
                                ColumnValue::Number(v) => *v,
                                _ => return false,
                            };
                            v >= from.min(*to) - 1e-9 && v <= from.max(*to) + 1e-9
                        }
                        _ => false,
                    }
            }
            (ColumnValue::Number(_), RuleValue::Text(_)) => false,
            (ColumnValue::Text(t), RuleValue::Text(want)) => match self.condition {
                Condition::Is => t.eq_ignore_ascii_case(want),
                Condition::IsNot => !t.eq_ignore_ascii_case(want),
                _ => false,
            },
            (ColumnValue::Text(_), _) => false,
        }
    }
}

/// A shot's value for one column, as a rule reads it.
enum ColumnValue {
    Number(f64),
    Text(String),
}

/// Equality that does not hinge on the last binary bit: the values are
/// measured numbers, not algebra.
fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(1.0)
}

/// The table's filters. Empty means "no filters": every shot shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShotFilters {
    /// The club the list is narrowed to; empty is "All".
    pub club: String,
    /// Full swings, putts, or both.
    pub kind: ShotKind,
    /// The advanced rules; every one of them must match.
    pub rules: Vec<Rule>,
}

impl ShotFilters {
    /// How many rules actually filter (have a value that means something).
    pub fn active_rules(&self) -> usize {
        self.rules.iter().filter(|rule| rule.is_active()).count()
    }

    /// Whether anything narrows the list: a club, a kind, or a live rule.
    pub fn is_filtering(&self) -> bool {
        !self.club.is_empty() || self.kind != ShotKind::All || self.active_rules() > 0
    }

    /// Back to "no filters".
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether the shot stays in the filtered list.
    pub fn matches(&self, shot: &ShotRecord) -> bool {
        if !self.club.is_empty() && shot.club != self.club {
            return false;
        }
        let putt = is_putt(shot);
        match self.kind {
            ShotKind::All => {}
            ShotKind::Putts if !putt => return false,
            ShotKind::FullSwings if putt => return false,
            ShotKind::FullSwings | ShotKind::Putts => {}
        }
        self.rules.iter().all(|rule| rule.matches(shot))
    }
}

/// The clubs in the current list, unique and sorted: the club menu's entries.
/// An empty club stays one, for the shots that carry none.
pub fn clubs_in(store: &[StoredShot]) -> Vec<String> {
    let mut clubs: Vec<String> = store.iter().map(|s| s.shot.club.clone()).collect();
    clubs.sort();
    clubs.dedup();
    clubs
}

/// The store's rows that pass the filters, in the store's order (newest
/// first), as indexes into the store.
pub fn matching(store: &[StoredShot], filters: &ShotFilters) -> Vec<usize> {
    store
        .iter()
        .enumerate()
        .filter(|(_, stored)| filters.matches(&stored.shot))
        .map(|(index, _)| index)
        .collect()
}

/// What "Export CSV" does with filters on: nothing to ask (no filters, or an
/// empty list — the export runs straight away as today), or the question
/// between the filtered list and the whole one, with the counts it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportChoice {
    Direct,
    Question { filtered: usize, all: usize },
}

pub fn export_choice(store: &[StoredShot], filters: &ShotFilters) -> ExportChoice {
    if store.is_empty() || !filters.is_filtering() {
        return ExportChoice::Direct;
    }
    ExportChoice::Question {
        filtered: matching(store, filters).len(),
        all: store.len(),
    }
}

/// The advanced rules window's viewport.
pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("shot_filters_window")
}

/// The advanced rules window: "column, condition, value" rows, every one of
/// them having to match. A real OS window — the app's secondary-window
/// pattern: the table it filters scrolls, and an in-viewport popup would
/// draw under its content. Returns `false` when the user closed it.
pub fn render_window(
    filters: &mut ShotFilters,
    state: &UiState,
    scale_percent: u32,
    egui_ctx: &egui::Context,
) -> bool {
    let before = filters.clone();
    let open = theme::show_secondary_window(
        egui_ctx,
        viewport_id(),
        "Advanced Shot Filters",
        [640.0, 480.0],
        [520.0, 320.0],
        scale_percent,
        |_, ui| body(filters, state, ui),
    );
    if *filters != before {
        // The table behind the window follows every edit at once.
        egui_ctx.request_repaint();
    }
    open
}

fn body(filters: &mut ShotFilters, state: &UiState, ui: &mut egui::Ui) {
    ui.weak("Rules read the shot's own values, like the table's — every column, shown or hidden.");
    ui.weak("All rules must match. The table changes live; the Last Shot and the saved shots never do.");
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.button("Add rule").clicked() {
            filters.rules.push(Rule::new());
        }
        if ui
            .add_enabled(!filters.rules.is_empty(), egui::Button::new("Clear rules"))
            .on_hover_text("Remove every rule; the club and the Show choice stay")
            .clicked()
        {
            filters.rules.clear();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.weak(format!(
                "{} of {} shots match",
                matching(&state.shot_store, filters).len(),
                state.shot_store.len()
            ));
        });
    });
    ui.add_space(6.0);
    if filters.rules.is_empty() {
        ui.weak("No rules yet: add one to filter by a column's value.");
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("shot_filter_rules")
        .show(ui, |ui| {
            let mut remove: Option<usize> = None;
            for (i, rule) in filters.rules.iter_mut().enumerate() {
                rule_row(ui, i, rule, &mut remove);
                ui.add_space(4.0);
            }
            if let Some(i) = remove {
                if i < filters.rules.len() {
                    filters.rules.remove(i);
                }
            }
        });
}

/// The value a rule keeps when its condition changes — and the shape the
/// value editor reads: the shape the condition reads. "between" wants two
/// ends and the number it had becomes both, so nothing typed is lost;
/// leaving "between" keeps the range's lower end as the number the
/// comparison reads; a direction only reads under "is" on a directional
/// column and becomes the column's own number for the others. A shape the
/// condition cannot read at all starts from the column's default. Without
/// this, leaving "between" left the two ends behind and a rule under "is"
/// with a range value matched nothing — it silently filtered every shot
/// out.
fn value_for_condition(
    column: FilterColumn,
    condition: Condition,
    value: &RuleValue,
) -> RuleValue {
    match condition {
        Condition::Between => match value {
            // "between" wants two ends: the number it had becomes both.
            RuleValue::Number(n) => RuleValue::Range { from: *n, to: *n },
            RuleValue::Range { .. } => value.clone(),
            // A direction or text has no ends: the column's own number, as
            // both of them.
            _ => match column.default_value() {
                RuleValue::Number(n) => RuleValue::Range { from: n, to: n },
                _ => RuleValue::Range { from: 0.0, to: 0.0 },
            },
        },
        Condition::Is | Condition::AtLeast | Condition::AtMost => match value {
            // Leaving "between" keeps its lower end, the number the
            // comparison reads.
            RuleValue::Range { from, .. } => RuleValue::Number(*from),
            // A direction has no number to compare with; the column's own
            // number starts the comparison.
            RuleValue::Side(_) if condition != Condition::Is => column.default_value(),
            // A text value reads no numeric condition.
            RuleValue::Text(_) => column.default_value(),
            other => other.clone(),
        },
        // Text-only: a numeric column never offers it, and a text column
        // keeps its text.
        Condition::IsNot => value.clone(),
    }
}

/// One rule's row: the column, the condition its column offers, the value,
/// and the button that removes it.
fn rule_row(ui: &mut egui::Ui, i: usize, rule: &mut Rule, remove: &mut Option<usize>) {
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(("filter_col", i))
            .width(150.0)
            .selected_text(rule.column.label())
            .show_ui(ui, |ui| {
                for column in FilterColumn::all() {
                    if ui
                        .selectable_value(&mut rule.column, column, column.label())
                        .changed()
                    {
                        // A new column brings its own kind of value and the
                        // condition a fresh rule on it opens with: "at least"
                        // for every numeric column, "is" for the Result text.
                        rule.value = column.default_value();
                        rule.condition = column.default_condition();
                    }
                }
            })
            .response
            .on_hover_text("The column the rule reads");
        egui::ComboBox::from_id_salt(("filter_cond", i))
            .width(100.0)
            .selected_text(rule.condition.label())
            .show_ui(ui, |ui| {
                for condition in Condition::for_column(rule.column) {
                    if ui
                        .selectable_value(&mut rule.condition, condition, condition.label())
                        .changed()
                    {
                        // The value takes the shape the new condition
                        // reads: "between"'s two ends or the number the
                        // comparisons read. A left-over shape would silently
                        // filter every shot out.
                        rule.value =
                            value_for_condition(rule.column, condition, &rule.value);
                    }
                }
            });
        value_editor(ui, i, rule);
        if ui
            .button("X")
            .on_hover_text("Remove this rule")
            .clicked()
        {
            *remove = Some(i);
        }
    });
}

/// The value's editor: a number, two numbers, a text, or — for the values
/// whose sign says left or right, under "is" — the direction L or R, or a
/// number. It follows the condition, not only the value's shape: a value of
/// another shape than the condition reads — an old file's "is" with two
/// ends, say — takes the shape the condition reads first, so the rule keeps
/// filtering by what it shows.
fn value_editor(ui: &mut egui::Ui, i: usize, rule: &mut Rule) {
    match rule.column {
        FilterColumn::Result => {
            // The result is one of the values the app's own code produces —
            // a drop-down of exactly that set, never free typing.
            if !matches!(rule.value, RuleValue::Text(_)) {
                rule.value = FilterColumn::Result.default_value();
            }
            let current = match &rule.value {
                RuleValue::Text(t) => t.clone(),
                _ => String::new(),
            };
            let label = if current.trim().is_empty() {
                "value".to_string()
            } else {
                current.clone()
            };
            egui::ComboBox::from_id_salt(("filter_result", i))
                .width(160.0)
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for option in crate::open_connect::RESULT_VALUES {
                        let selected = current.eq_ignore_ascii_case(option);
                        if ui.selectable_label(selected, option).clicked() {
                            rule.value = RuleValue::Text(option.to_string());
                        }
                    }
                })
                .response
                .on_hover_text("The result a shot must have; the app only ever produces these");
        }
        _ => {
            rule.value = value_for_condition(rule.column, rule.condition, &rule.value);
            if rule.column.has_direction() && rule.condition == Condition::Is {
                direction_picker(ui, i, rule);
                return;
            }
            match &mut rule.value {
                RuleValue::Range { from, to } => {
                    ui.add(egui::DragValue::new(from).speed(0.5));
                    ui.label("and");
                    ui.add(egui::DragValue::new(to).speed(0.5));
                }
                RuleValue::Number(v) => {
                    ui.add(egui::DragValue::new(v).speed(0.5));
                }
                _ => {}
            }
        }
    }
}

fn direction_picker(ui: &mut egui::Ui, i: usize, rule: &mut Rule) {
    let selected = match &rule.value {
        RuleValue::Side(LeftRight::Left) => LeftRight::Left.label(),
        RuleValue::Side(LeftRight::Right) => LeftRight::Right.label(),
        _ => "a number",
    };
    egui::ComboBox::from_id_salt(("filter_dir", i))
        .width(120.0)
        .selected_text(selected)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(
                    matches!(rule.value, RuleValue::Side(LeftRight::Left)),
                    LeftRight::Left.label(),
                )
                .clicked()
            {
                rule.value = RuleValue::Side(LeftRight::Left);
            }
            if ui
                .selectable_label(
                    matches!(rule.value, RuleValue::Side(LeftRight::Right)),
                    LeftRight::Right.label(),
                )
                .clicked()
            {
                rule.value = RuleValue::Side(LeftRight::Right);
            }
            if ui
                .selectable_label(!matches!(rule.value, RuleValue::Side(_)), "a number")
                .clicked()
            {
                rule.value = RuleValue::Number(0.0);
            }
        });
    // "a number" picked: the number box comes beside the menu.
    if !matches!(rule.value, RuleValue::Side(_)) {
        if let RuleValue::Number(v) = &mut rule.value {
            ui.add(egui::DragValue::new(v).speed(0.5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn shot(club: &str, result: &str, number: i32) -> ShotRecord {
        ShotRecord {
            shot_number: number,
            result: result.into(),
            club: club.into(),
            ..Default::default()
        }
    }

    fn stored(club: &str, result: &str, number: i32) -> StoredShot {
        StoredShot::new(format!("shot-{number}"), UNIX_EPOCH, shot(club, result, number))
    }

    fn with_rules(rules: Vec<Rule>) -> ShotFilters {
        ShotFilters {
            rules,
            ..Default::default()
        }
    }

    fn number_rule(column: FilterColumn, condition: Condition, value: RuleValue) -> Rule {
        Rule {
            column,
            condition,
            value,
        }
    }

    /// No filters keep every shot, and nothing counts as filtering.
    #[test]
    fn no_filters_keep_every_shot() {
        let filters = ShotFilters::default();
        assert!(!filters.is_filtering());
        assert_eq!(filters.active_rules(), 0);
        for club in ["7I", "PT", ""] {
            assert!(filters.matches(&shot(club, "Good", 1)));
        }
    }

    /// The club filter keeps exactly one club: "All" keeps everything, a
    /// club keeps its own shots only — the empty club is one of them.
    #[test]
    fn club_filter_keeps_one_club() {
        let all = ShotFilters::default();
        assert!(all.matches(&shot("7I", "Good", 1)));

        let seven = ShotFilters {
            club: "7I".into(),
            ..Default::default()
        };
        assert!(seven.is_filtering());
        assert!(seven.matches(&shot("7I", "Good", 1)));
        assert!(seven.matches(&shot("7I", "Bad", 2)));
        assert!(!seven.matches(&shot("PT", "Good", 3)));
        assert!(!seven.matches(&shot("DR", "Good", 4)));
        assert!(!seven.matches(&shot("", "Good", 5)));
        // The club is matched as stored, not as typed.
        assert!(!seven.matches(&shot("7i", "Good", 6)));

        let none = ShotFilters {
            club: String::new(),
            ..Default::default()
        };
        assert!(none.matches(&shot("", "Good", 7)));
    }

    /// A putt is the "PT" club, however it is cased or padded; every other
    /// shot is a full swing. The Show choice splits the list by it.
    #[test]
    fn kind_filter_splits_putts_from_full_swings() {
        for club in ["PT", "pt", " Pt "] {
            assert!(is_putt(&shot(club, "Good", 1)), "{club:?} is a putt");
        }
        for club in ["7I", "DR", "PW", ""] {
            assert!(!is_putt(&shot(club, "Good", 2)), "{club:?} is not a putt");
        }

        let putts = ShotFilters {
            kind: ShotKind::Putts,
            ..Default::default()
        };
        assert!(putts.is_filtering());
        assert!(putts.matches(&shot("PT", "Good", 1)));
        assert!(!putts.matches(&shot("7I", "Good", 2)));

        let swings = ShotFilters {
            kind: ShotKind::FullSwings,
            ..Default::default()
        };
        assert!(swings.is_filtering());
        assert!(!swings.matches(&shot("PT", "Good", 1)));
        assert!(swings.matches(&shot("7I", "Good", 2)));

        // The menu carries the agreed words.
        assert_eq!(ShotKind::All.option(), "All shots");
        assert_eq!(ShotKind::FullSwings.option(), "Full swings only");
        assert_eq!(ShotKind::Putts.option(), "Putts only");
    }

    /// The number conditions on a numeric column: "is" with a hair of
    /// tolerance, the ends of "at least", "at most" and "between" included,
    /// and "between" whichever order its ends were typed in.
    #[test]
    fn number_conditions_compare_with_their_ends() {
        let s = shot("7I", "Good", 40);
        let col = FilterColumn::Shot;
        let cases = [
            (number_rule(col, Condition::Is, RuleValue::Number(40.0)), true),
            (number_rule(col, Condition::Is, RuleValue::Number(40.0000000001)), true),
            (number_rule(col, Condition::Is, RuleValue::Number(39.0)), false),
            (number_rule(col, Condition::AtLeast, RuleValue::Number(40.0)), true),
            (number_rule(col, Condition::AtLeast, RuleValue::Number(41.0)), false),
            (number_rule(col, Condition::AtMost, RuleValue::Number(40.0)), true),
            (number_rule(col, Condition::AtMost, RuleValue::Number(39.0)), false),
            (
                number_rule(
                    col,
                    Condition::Between,
                    RuleValue::Range {
                        from: 30.0,
                        to: 50.0,
                    },
                ),
                true,
            ),
            (
                number_rule(
                    col,
                    Condition::Between,
                    RuleValue::Range {
                        from: 50.0,
                        to: 30.0,
                    },
                ),
                true,
            ),
            (
                number_rule(
                    col,
                    Condition::Between,
                    RuleValue::Range {
                        from: 41.0,
                        to: 50.0,
                    },
                ),
                false,
            ),
            // A text condition never applies to a number.
            (
                number_rule(col, Condition::IsNot, RuleValue::Text("x".into())),
                false,
            ),
        ];
        for (rule, want) in cases {
            assert_eq!(
                rule.matches(&s),
                want,
                "{:?} {:?} {:?}",
                rule.column, rule.condition, rule.value
            );
        }
    }

    /// C5-5: changing the condition takes the value's shape with it. Before
    /// the fix, leaving "between" left the two ends behind while "is" read a
    /// single number — the mismatched pair matched nothing, so the rule
    /// silently filtered every shot out. The conversion keeps the shape the
    /// condition reads: "between" gains two ends from the number, and leaving
    /// it keeps the range's lower end as the number the comparison reads.
    #[test]
    fn a_condition_change_takes_the_values_shape_with_it() {
        let col = FilterColumn::Shot;
        let range = RuleValue::Range {
            from: 30.0,
            to: 50.0,
        };
        // Into "between": the number becomes both ends.
        assert_eq!(
            value_for_condition(col, Condition::Between, &RuleValue::Number(40.0)),
            RuleValue::Range {
                from: 40.0,
                to: 40.0
            }
        );
        // Out of "between": the lower end stays, the number the comparison
        // reads.
        assert_eq!(
            value_for_condition(col, Condition::Is, &range),
            RuleValue::Number(30.0)
        );
        assert_eq!(
            value_for_condition(col, Condition::AtLeast, &range),
            RuleValue::Number(30.0)
        );
        // The converted rule reads as a number under "is": shot 30 matches,
        // shot 40 does not.
        let s30 = shot("7I", "Good", 30);
        let s40 = shot("7I", "Good", 40);
        let is_30 = number_rule(
            col,
            Condition::Is,
            value_for_condition(col, Condition::Is, &range),
        );
        assert!(is_30.matches(&s30), "the converted rule matches its end");
        assert!(!is_30.matches(&s40));
        // The old stuck shape — "is" holding a range — matched nothing at
        // all: every shot fell out, however close to the ends.
        let stuck = number_rule(col, Condition::Is, range);
        assert!(
            !stuck.matches(&s30),
            "the mismatched pair filtered everything out"
        );
        // A direction has no number to compare with: leaving "is" for a
        // numeric condition starts from the column's own number.
        let dir = FilterColumn::Metric(shot_metrics::MetricId::LaunchH);
        assert_eq!(
            value_for_condition(dir, Condition::AtLeast, &RuleValue::Side(LeftRight::Right)),
            RuleValue::Number(0.0)
        );
        // Under "is" the direction itself stays — it reads there.
        assert_eq!(
            value_for_condition(dir, Condition::Is, &RuleValue::Side(LeftRight::Left)),
            RuleValue::Side(LeftRight::Left)
        );
    }

    /// The metric columns read the shot's own numbers, the table's values:
    /// a measured 0 is a value, an unmeasured one is not.
    #[test]
    fn metric_columns_read_the_tables_values() {
        let mut s = shot("7I", "Good", 1);
        s.carry = Some(240.6);
        s.ball_speed = 0.0; // the unit measured nothing: the table shows its
        // 0, and the filter reads the 0 too.
        let carry = FilterColumn::Metric(shot_metrics::MetricId::Carry);
        let ball = FilterColumn::Metric(shot_metrics::MetricId::BallSpeed);
        assert!(number_rule(carry, Condition::Is, RuleValue::Number(240.6)).matches(&s));
        assert!(number_rule(carry, Condition::AtLeast, RuleValue::Number(240.6)).matches(&s));
        assert!(number_rule(ball, Condition::Is, RuleValue::Number(0.0)).matches(&s));
        assert!(!number_rule(ball, Condition::AtLeast, RuleValue::Number(0.5)).matches(&s));
    }

    /// A value the unit did not measure never matches a rule: "is", "at
    /// least", "at most" and "between" all refuse it, even at zero.
    #[test]
    fn missing_values_match_no_rule() {
        let s = shot("7I", "Good", 1); // no carry, no attack, no impact
        for column in [
            FilterColumn::Metric(shot_metrics::MetricId::Carry),
            FilterColumn::Metric(shot_metrics::MetricId::Attack),
            FilterColumn::Metric(shot_metrics::MetricId::ImpactH),
        ] {
            assert!(!number_rule(column, Condition::Is, RuleValue::Number(0.0)).matches(&s));
            assert!(!number_rule(column, Condition::AtLeast, RuleValue::Number(0.0)).matches(&s));
            assert!(!number_rule(
                column,
                Condition::AtMost,
                RuleValue::Number(1000.0)
            )
            .matches(&s));
            assert!(!number_rule(
                column,
                Condition::Between,
                RuleValue::Range {
                    from: -100.0,
                    to: 100.0,
                }
            )
            .matches(&s));
        }
    }

    /// The text column matches and excludes by word, without caring about
    /// case.
    #[test]
    fn text_conditions_match_the_result() {
        let s = shot("7I", "Good", 1);
        let col = FilterColumn::Result;
        assert!(number_rule(col, Condition::Is, RuleValue::Text("Good".into())).matches(&s));
        assert!(number_rule(col, Condition::Is, RuleValue::Text("good".into())).matches(&s));
        assert!(!number_rule(col, Condition::Is, RuleValue::Text("Bad".into())).matches(&s));
        assert!(number_rule(col, Condition::IsNot, RuleValue::Text("Bad".into())).matches(&s));
        assert!(!number_rule(col, Condition::IsNot, RuleValue::Text("Good".into())).matches(&s));
        // A number condition never applies to the text.
        assert!(!number_rule(col, Condition::AtLeast, RuleValue::Number(0.0)).matches(&s));
    }

    /// The Result drop-down offers exactly the results the app produces, and
    /// a rule built from that drop-down matches the shots carrying those
    /// results — and only those.
    #[test]
    fn result_drop_down_offers_the_produced_results() {
        use crate::open_connect::RESULT_VALUES;
        for value in RESULT_VALUES {
            let s = shot("7I", value, 1);
            let rule = number_rule(
                FilterColumn::Result,
                Condition::Is,
                RuleValue::Text(value.to_string()),
            );
            assert!(rule.matches(&s), "a {value} rule matches a {value} shot");
            let other = if value == crate::open_connect::RESULT_SUCCESS {
                crate::open_connect::RESULT_FAIL
            } else {
                crate::open_connect::RESULT_SUCCESS
            };
            assert!(
                !rule.matches(&shot("7I", other, 2)),
                "a {value} rule does not match {other}"
            );
        }
    }

    /// A fresh rule — and a rule whose column was changed — opens on "at
    /// least" for every numeric column, the Shot column included; the Result
    /// text column keeps "is" and stays inactive until a result is picked.
    /// Existing rules keep their condition, and the value's shape follows
    /// every change.
    #[test]
    fn fresh_rules_and_column_changes_open_on_at_least() {
        // A fresh rule: the Shot column, "at least", zero.
        let rule = Rule::new();
        assert_eq!(rule.column, FilterColumn::Shot);
        assert_eq!(rule.condition, Condition::AtLeast);
        assert_eq!(rule.value, RuleValue::Number(0.0));
        // "at least 0" keeps every numbered shot: a fresh rule narrows
        // nothing until the user gives it a value that means something.
        assert!(rule.matches(&shot("7I", "Good", 1)));
        assert!(rule.matches(&shot("DR", "Good", 999)));

        // Every numeric column — the Shot column included — opens on "at
        // least"; the Result text column keeps "is".
        for column in FilterColumn::all() {
            let want = match column {
                FilterColumn::Result => Condition::Is,
                _ => Condition::AtLeast,
            };
            assert_eq!(column.default_condition(), want, "{column:?}");
        }

        // The column-change reset: the value takes the new column's shape
        // and the condition the column opens with — Result to Shot and
        // back.
        let mut rule = number_rule(
            FilterColumn::Result,
            Condition::IsNot,
            RuleValue::Text("Bad".into()),
        );
        rule.column = FilterColumn::Shot;
        rule.value = FilterColumn::Shot.default_value();
        rule.condition = FilterColumn::Shot.default_condition();
        assert_eq!(rule.value, RuleValue::Number(0.0));
        assert_eq!(rule.condition, Condition::AtLeast);
        assert!(rule.matches(&shot("7I", "Bad", 1)));
        rule.column = FilterColumn::Result;
        rule.value = FilterColumn::Result.default_value();
        rule.condition = FilterColumn::Result.default_condition();
        assert_eq!(rule.value, RuleValue::Text(String::new()));
        assert_eq!(rule.condition, Condition::Is);
        assert!(!rule.is_active(), "a fresh Result rule filters nothing yet");

        // The condition's own conversion keeps the shapes true: a text value
        // under a numeric column's "at least" becomes the column's number.
        assert_eq!(
            value_for_condition(
                FilterColumn::Shot,
                Condition::AtLeast,
                &RuleValue::Text("x".into())
            ),
            RuleValue::Number(0.0)
        );

        // Existing rules keep what they were: an "is" rule still compares
        // equal, and a directional column still reads its side under "is".
        let is_40 = number_rule(
            FilterColumn::Shot,
            Condition::Is,
            RuleValue::Number(40.0),
        );
        assert!(is_40.matches(&shot("7I", "Good", 40)));
        assert!(!is_40.matches(&shot("7I", "Good", 41)));
        let mut s = shot("7I", "Good", 1);
        s.hla = -2.5;
        let left = number_rule(
            FilterColumn::Metric(shot_metrics::MetricId::LaunchH),
            Condition::Is,
            RuleValue::Side(LeftRight::Left),
        );
        assert!(left.matches(&s));
        // Under "at least" the directional column reads its number: the
        // side becomes the column's own number when the condition changes.
        assert_eq!(
            value_for_condition(
                FilterColumn::Metric(shot_metrics::MetricId::LaunchH),
                Condition::AtLeast,
                &RuleValue::Side(LeftRight::Right)
            ),
            RuleValue::Number(0.0)
        );
    }

    /// The direction values: "is L" keeps the negative (left) ones, "is R"
    /// the positive (right) ones, and zero is neither. Only the values whose
    /// sign says left or right carry directions, and only under "is".
    #[test]
    fn direction_values_pick_left_or_right() {
        let mut s = shot("7I", "Good", 1);
        s.hla = -2.5; // left
        s.spin_axis = 0.0;
        s.side_spin = 120.0; // right
        let launch = FilterColumn::Metric(shot_metrics::MetricId::LaunchH);
        let axis = FilterColumn::Metric(shot_metrics::MetricId::SpinAxis);
        let side = FilterColumn::Metric(shot_metrics::MetricId::SideSpin);
        let path = FilterColumn::Metric(shot_metrics::MetricId::ClubPath);

        let left = number_rule(launch, Condition::Is, RuleValue::Side(LeftRight::Left));
        let right = number_rule(launch, Condition::Is, RuleValue::Side(LeftRight::Right));
        assert!(left.matches(&s));
        assert!(!right.matches(&s));

        // Zero points neither way.
        let zero = ShotRecord {
            hla: 0.0,
            ..shot("7I", "Good", 2)
        };
        assert!(!left.matches(&zero));
        assert!(!right.matches(&zero));

        // Every directional value reads its own sign. The axis is 0 here:
        // it points neither way.
        assert!(!number_rule(
            axis,
            Condition::Is,
            RuleValue::Side(LeftRight::Left)
        )
        .matches(&s));
        assert!(number_rule(
            side,
            Condition::Is,
            RuleValue::Side(LeftRight::Right)
        )
        .matches(&s));

        // A direction is only a choice under "is", and only on the values
        // whose sign says left or right.
        assert!(!number_rule(
            launch,
            Condition::AtLeast,
            RuleValue::Side(LeftRight::Left)
        )
        .matches(&s));
        assert!(!number_rule(path, Condition::Is, RuleValue::Side(LeftRight::Left)).matches(&s));
        assert!(!FilterColumn::Shot.has_direction());
        assert!(!FilterColumn::Result.has_direction());
        assert!(launch.has_direction() && axis.has_direction() && side.has_direction());
        assert!(!path.has_direction());
    }

    /// A rule without a meaning-ful value is not a filter: it keeps every
    /// shot and is not counted.
    #[test]
    fn inactive_rules_do_not_filter() {
        let s = shot("7I", "Good", 1);
        let empty_text = number_rule(
            FilterColumn::Result,
            Condition::Is,
            RuleValue::Text("  ".into()),
        );
        assert!(!empty_text.is_active());
        assert!(empty_text.matches(&s));

        let nan = number_rule(
            FilterColumn::Shot,
            Condition::Is,
            RuleValue::Number(f64::NAN),
        );
        assert!(!nan.is_active());
        assert!(nan.matches(&s));

        let bad_range = number_rule(
            FilterColumn::Shot,
            Condition::Between,
            RuleValue::Range {
                from: f64::NAN,
                to: 1.0,
            },
        );
        assert!(!bad_range.is_active());

        let filters = with_rules(vec![empty_text, nan, bad_range]);
        assert_eq!(filters.active_rules(), 0);
        assert!(!filters.is_filtering());
        assert!(filters.matches(&s));
    }

    /// Several rules: every one of them has to match.
    #[test]
    fn all_rules_must_match() {
        let a = stored("7I", "Good", 1);
        let b = stored("7I", "Bad", 2);
        let store = [a, b];
        let rules = vec![
            number_rule(
                FilterColumn::Result,
                Condition::Is,
                RuleValue::Text("Good".into()),
            ),
            number_rule(FilterColumn::Shot, Condition::AtLeast, RuleValue::Number(2.0)),
        ];
        let filters = with_rules(rules);
        assert_eq!(filters.active_rules(), 2);
        assert!(filters.is_filtering());
        // Shot 2 is at least 2 but not Good; shot 1 is Good but not at least 2.
        assert_eq!(matching(&store, &filters), Vec::<usize>::new());

        let one = with_rules(vec![number_rule(
            FilterColumn::Result,
            Condition::IsNot,
            RuleValue::Text("Bad".into()),
        )]);
        assert_eq!(matching(&store, &one), vec![0]);
    }

    /// The matching keeps the store's order (newest first) and its indexes.
    #[test]
    fn matching_keeps_the_stores_order() {
        let store = [
            stored("7I", "Good", 3),
            stored("PT", "Good", 2),
            stored("7I", "Bad", 1),
        ];
        let filters = ShotFilters {
            club: "7I".into(),
            ..Default::default()
        };
        assert_eq!(matching(&store, &filters), vec![0, 2]);
        let all = ShotFilters::default();
        assert_eq!(matching(&store, &all), vec![0, 1, 2]);
    }

    /// The club menu lists the clubs of the current list: unique, sorted,
    /// the empty one included.
    #[test]
    fn clubs_in_is_unique_and_sorted() {
        let store = [
            stored("7I", "Good", 1),
            stored("PT", "Good", 2),
            stored("7I", "Bad", 3),
            stored("", "Good", 4),
            stored("DR", "Good", 5),
        ];
        assert_eq!(clubs_in(&store), vec!["", "7I", "DR", "PT"]);
        assert_eq!(clubs_in(&[]), Vec::<String>::new());
    }

    /// The export question: nothing to ask without filters or with an empty
    /// list; the counts of the two lists with filters on.
    #[test]
    fn export_choice_asks_only_with_filters_on() {
        let store = [
            stored("7I", "Good", 1),
            stored("PT", "Good", 2),
            stored("7I", "Bad", 3),
        ];
        let none = ShotFilters::default();
        assert_eq!(export_choice(&store, &none), ExportChoice::Direct);

        let club = ShotFilters {
            club: "7I".into(),
            ..Default::default()
        };
        assert_eq!(
            export_choice(&store, &club),
            ExportChoice::Question {
                filtered: 2,
                all: 3
            }
        );

        // An empty list exports as today, filters or not.
        assert_eq!(export_choice(&[], &club), ExportChoice::Direct);
        assert_eq!(export_choice(&[], &none), ExportChoice::Direct);
    }

    /// Clear goes back to no filters, whatever was on.
    #[test]
    fn clear_resets_everything() {
        let mut filters = ShotFilters {
            club: "7I".into(),
            kind: ShotKind::Putts,
            rules: vec![number_rule(
                FilterColumn::Shot,
                Condition::Is,
                RuleValue::Number(1.0),
            )],
        };
        assert!(filters.is_filtering());
        filters.clear();
        assert_eq!(filters, ShotFilters::default());
        assert!(!filters.is_filtering());
    }
}
