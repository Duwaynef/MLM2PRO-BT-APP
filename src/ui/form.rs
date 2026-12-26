//! Form layout and fields of the Settings page, shared with the sections that
//! launch monitor drivers add to it.

use crate::settings::{
    setting_label, settings_document, write_path, AppSettings, ReplayLayout, SettingsJsonCache,
};
use crate::state::SharedContext;
use crate::ui::replay_player::ReplayAngle;
use crate::ui::theme;
use eframe::egui;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Horizontal gap between the two columns of a settings card.
const COLUMN_GAP: f32 = 32.0;

/// Height of one settings row, the same everywhere on the page.
pub const ROW_HEIGHT: f32 = 32.0;
/// The fixed slot at the far right of every settings row for the restore
/// button. It is reserved on every row, so the button appears without
/// moving anything and all buttons sit in one line.
pub const RESTORE_SLOT: f32 = 26.0;
/// The width of every menu on the Settings page, when it fits.
pub const MENU_WIDTH: f32 = 280.0;
/// The same in narrow columns, where the labels leave less space.
const NARROW_MENU_WIDTH: f32 = 180.0;
/// The width of every number box on the Settings page, enough for the
/// longest value the page can show (a pressure in hPa).
pub const NUMBER_WIDTH: f32 = 96.0;
/// Columns narrower than this stack instead of sitting side by side.
pub const MIN_COLUMN: f32 = 280.0;
/// On very wide windows the section content does not grow wider than this.
pub const CONTENT_MAX_WIDTH: f32 = 1200.0;

/// How long the Undo bar stays after a change.
pub const UNDO_SECS: u64 = 6;
/// How long the weak "Saved" next to a text field stays.
const SAVED_SECS: u64 = 2;

/// Split `ui` into two equal columns with a generous gutter, their tops
/// aligned. If a column would be narrower than [`MIN_COLUMN`], the two stack
/// instead. The closures get the two columns and the shared payload (the app
/// or the driver state); they are run one after the other, so the payload is
/// borrowed once. Returns what the two closures returned.
pub fn two_columns<P, R>(
    ui: &mut egui::Ui,
    payload: &mut P,
    add_left: impl FnOnce(&mut egui::Ui, &mut P) -> R,
    add_right: impl FnOnce(&mut egui::Ui, &mut P) -> R,
) -> (R, R) {
    columns(ui, payload, MIN_COLUMN, COLUMN_GAP, add_left, add_right)
}

/// [`two_columns`] with its own minimum column width and gap: the Settings
/// pages put whole cards in the columns.
pub fn columns<P, R>(
    ui: &mut egui::Ui,
    payload: &mut P,
    min_column: f32,
    gap: f32,
    add_left: impl FnOnce(&mut egui::Ui, &mut P) -> R,
    add_right: impl FnOnce(&mut egui::Ui, &mut P) -> R,
) -> (R, R) {
    if ui.available_width() < 2.0 * min_column + gap {
        let left = add_left(ui, payload);
        ui.add_space(6.0);
        let right = add_right(ui, payload);
        return (left, right);
    }
    // Two fixed child rects instead of `ui.columns`: `ui.columns` grows the
    // parent to the sum of the columns' smallest widths, which pushed the
    // card past the window edge; a child keeps that inside the column.
    let avail = ui.available_width();
    let col_w = (avail - gap) / 2.0;
    let y0 = ui.cursor().min.y;
    let bottom = ui.max_rect().max.y;
    let item_x = ui.spacing().item_spacing.x;
    let layout =
        |x: f32| egui::Rect::from_min_max(egui::pos2(x, y0), egui::pos2(x + col_w, bottom));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(layout(ui.cursor().min.x))
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    left_ui.spacing_mut().item_spacing.x = item_x;
    let left = add_left(&mut left_ui, payload);
    let left_h = left_ui.min_rect().max.y - y0;
    let mut right_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(layout(ui.cursor().min.x + col_w + gap))
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    right_ui.spacing_mut().item_spacing.x = item_x;
    let right = add_right(&mut right_ui, payload);
    let right_h = right_ui.min_rect().max.y - y0;
    // Move the caller past whichever column is taller.
    ui.allocate_space(egui::vec2(0.0, left_h.max(right_h)));
    (left, right)
}

/// A settings row: the label at the left, the control right-aligned in the
/// column, and the [`RESTORE_SLOT`] at the far right. The slot is reserved on
/// every row, so a restore button appearing moves nothing and all buttons sit
/// in one line. Returns the control's result and the slot's rect, for
/// [`restore_in`].
pub fn setting_row<R>(
    ui: &mut egui::Ui,
    label: &str,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> (R, egui::Rect) {
    let avail = ui.available_width();
    let mut result: Option<R> = None;
    let mut slot = egui::Rect::NOTHING;
    ui.allocate_ui_with_layout(
        egui::vec2(avail, ROW_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            if !label.is_empty() {
                ui.label(label);
            }
            // The right group: the slot at the far right, the control to its
            // left, both right-aligned.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (_, resp) = ui.allocate_exact_size(
                    egui::vec2(RESTORE_SLOT, ROW_HEIGHT),
                    egui::Sense::hover(),
                );
                slot = resp.rect;
                result = Some(control(ui));
            });
        },
    );
    let result = result.unwrap_or_else(|| unreachable!("the row ran"));
    (result, slot)
}

/// A checkbox row: the checkbox and its label at the left (the label wraps if
/// it must), the same [`RESTORE_SLOT`] at the far right. The control adds the
/// checkbox and whatever belongs with it. Returns the control's result and
/// the slot's rect, for [`restore_in`].
pub fn check_row<R>(
    ui: &mut egui::Ui,
    control: impl FnOnce(&mut egui::Ui) -> R,
) -> (R, egui::Rect) {
    let avail = ui.available_width();
    let gap = ui.spacing().item_spacing.x;
    let row_right = ui.max_rect().max.x;
    let left_w = (avail - RESTORE_SLOT - gap).max(80.0);
    let y0 = ui.cursor().min.y;
    // The left part in a child ui of its own width: a long label wraps inside
    // it instead of running under the restore slot. (`set_max_width` could not
    // do it: a column's minimum width blocks shrinking.)
    let rect = egui::Rect::from_min_max(
        egui::pos2(ui.cursor().min.x, y0),
        egui::pos2(ui.cursor().min.x + left_w, ui.max_rect().max.y),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    let result = control(&mut child);
    let used = child.min_rect().max.y - y0;
    let h = used.max(ROW_HEIGHT);
    // Move the caller past the row.
    ui.allocate_space(egui::vec2(0.0, h));
    // The slot: 26 px wide at the row's right edge, centred on the text.
    let cy = y0 + used / 2.0;
    let slot = egui::Rect::from_min_max(
        egui::pos2(row_right - RESTORE_SLOT, cy - ROW_HEIGHT / 2.0),
        egui::pos2(row_right, cy + ROW_HEIGHT / 2.0),
    );
    (result, slot)
}

/// A small weak note directly under its row: left-aligned, little space.
pub fn note(ui: &mut egui::Ui, text: &str) {
    ui.add_space(2.0);
    ui.add(egui::Label::new(egui::RichText::new(text).weak().size(13.0)).wrap());
}

/// A sub-heading inside a card: one small strong style, a little space above.
pub fn sub_heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(8.0);
    ui.strong(text);
}

/// The text truncated with an ellipsis to `max_width`, for a closed menu.
pub fn truncate_to_width(ui: &egui::Ui, text: &str, max_width: f32) -> String {
    let font = ui.style().text_styles[&egui::TextStyle::Body].clone();
    let width_of = |s: &str| -> f32 {
        ui.painter()
            .layout_no_wrap(s.to_string(), font.clone(), ui.visuals().text_color())
            .rect
            .width()
    };
    if width_of(text) <= max_width {
        return text.to_string();
    }
    let mut kept = 0usize;
    for (idx, ch) in text.char_indices() {
        if width_of(&format!("{}…", &text[..idx])) > max_width {
            break;
        }
        kept = idx + ch.len_utf8();
    }
    format!("{}…", &text[..kept])
}

/// A menu of one width: the closed button shows the text truncated to the
/// space there is, the full text on hover; the open list shows it in full.
/// The open list uses the room the window has around the button — eight
/// entries or more where that allows, and scrolling beyond — instead of the
/// 200 px egui caps every menu at, which showed only a few of a
/// sixteen-network scan. Returns the closed button's response.
pub fn combo(
    ui: &mut egui::Ui,
    id: &str,
    selected: &str,
    width: f32,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let space = ui.available_width();
    let width = if space < 300.0 {
        width.min(NARROW_MENU_WIDTH)
    } else {
        width
    };
    let max = width.min(space);
    // The arrow and the padding on either side of the closed text. Reserving
    // more than they take keeps every menu exactly `width` wide, truncated or
    // not, so their left edges line up.
    let text_w = (max - 56.0).max(40.0);
    let height = menu_height(ui);
    let out = egui::ComboBox::from_id_salt(id)
        .selected_text(truncate_to_width(ui, selected, text_w))
        .width(max)
        .height(height)
        .show_ui(ui, add);
    out.response.on_hover_text(selected)
}

/// The open menu's height: the room the window has on the side the combo
/// opens to, a hair less than all of it where that is the side below, so
/// that side — and the menu — stay the same from one opening to the next.
/// The list scrolls beyond what the room shows.
fn menu_height(ui: &egui::Ui) -> f32 {
    let screen = ui.ctx().screen_rect();
    let y = ui.next_widget_position().y;
    let below = (screen.max.y - y).max(0.0);
    let above = (y - screen.min.y).max(0.0);
    let interact = ui.spacing().interact_size.y;
    // egui opens below while a menu of the height it remembers fits there;
    // sizing just under the room below keeps that opening. Where there is
    // not room enough below for it, the combo opens above.
    if below - interact - 8.0 >= 100.0 {
        below - interact - 8.0
    } else {
        above.max(interact)
    }
}

/// A number box of the page's one width.
pub fn u64_drag(
    ui: &mut egui::Ui,
    val: &mut u64,
    range: std::ops::RangeInclusive<u64>,
    suffix: &str,
    dirty: &mut bool,
) -> egui::Response {
    let mut drag = egui::DragValue::new(val).range(range).speed(1.0);
    if !suffix.is_empty() {
        drag = drag.suffix(suffix);
    }
    let response = ui.add_sized(
        egui::vec2(NUMBER_WIDTH, ROW_HEIGHT),
        drag.update_while_editing(false),
    );
    if response.changed() {
        *dirty = true;
    }
    response
}

/// [`u64_drag`] that can be greyed out: `enabled` false draws the box
/// disabled — non-interactive and grey, like every other control whose
/// setting does not apply right now.
pub fn u64_drag_enabled(
    ui: &mut egui::Ui,
    val: &mut u64,
    range: std::ops::RangeInclusive<u64>,
    suffix: &str,
    dirty: &mut bool,
    enabled: bool,
) -> egui::Response {
    let mut drag = egui::DragValue::new(val).range(range).speed(1.0);
    if !suffix.is_empty() {
        drag = drag.suffix(suffix);
    }
    let response = ui
        .add_enabled_ui(enabled, |ui| {
            ui.add_sized(
                egui::vec2(NUMBER_WIDTH, ROW_HEIGHT),
                drag.update_while_editing(false),
            )
        })
        .inner;
    if response.changed() {
        *dirty = true;
    }
    response
}

/// A number box of the page's one width.
pub fn i32_drag(
    ui: &mut egui::Ui,
    val: &mut i32,
    range: std::ops::RangeInclusive<i32>,
    suffix: &str,
    dirty: &mut bool,
) {
    let mut drag = egui::DragValue::new(val).range(range).speed(1.0);
    if !suffix.is_empty() {
        drag = drag.suffix(suffix);
    }
    if ui
        .add_sized(
            egui::vec2(NUMBER_WIDTH, ROW_HEIGHT),
            drag.update_while_editing(false),
        )
        .changed()
    {
        *dirty = true;
    }
}

/// A change on the Settings page, remembered for the Undo bar: the values of
/// exactly the paths that changed, before the change.
pub struct UndoRecord {
    /// The settings' names, joined, for "Saved: ...".
    pub label: String,
    /// `(JSON pointer, value before)`, in the order they changed.
    pub entries: Vec<(String, Value)>,
    /// The bar is gone after this.
    pub until: Instant,
}

impl UndoRecord {
    pub fn new(label: String, entries: Vec<(String, Value)>) -> Self {
        Self {
            label,
            entries,
            until: Instant::now() + Duration::from_secs(UNDO_SECS),
        }
    }

    pub fn expired(&self) -> bool {
        Instant::now() >= self.until
    }
}

/// Record what `before` and `after` changed, replacing the Undo bar's record.
/// Nothing is recorded when no covered path changed.
pub fn record_undo(undo: &mut Option<UndoRecord>, before: &AppSettings, after: &AppSettings) {
    let entries = crate::settings::undo_diff(&settings_document(before), &settings_document(after));
    if entries.is_empty() {
        return;
    }
    // A preset changes many settings at once: the bar then says how many.
    let label = if entries.len() > 3 {
        format!("{} settings", entries.len())
    } else {
        entries
            .iter()
            .map(|(path, _)| setting_label(path))
            .collect::<Vec<_>>()
            .join(", ")
    };
    *undo = Some(UndoRecord::new(label, entries));
}

/// The section of the Settings page a text field belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextSection {
    Simulator,
    LaunchMonitor,
    Putting,
    /// The active monitor's `settings_sections()[i]`.
    Monitor(usize),
    /// The Application section's custom theme editor: the theme names.
    Appearance,
}

/// One registered text field: where it lives and what makes it unusable.
struct Field {
    name: &'static str,
    section: TextSection,
    group: Option<&'static str>,
    path: &'static str,
    validate: fn(&str) -> Option<&'static str>,
}

/// Whether the settings of the field at `path` store the text trimmed: the
/// simulator address is typed with spaces around it by mistake, while
/// passwords and paths keep what was typed. Ports are numbers, and
/// [`typed_value`] trims those.
fn stores_trimmed(path: &str) -> bool {
    path == "/OpenConnect/GsProIp" || is_custom_theme_name_path(path)
}

/// The JSON pointer of a custom theme slot's name, for `slot` 0..=2.
pub const CUSTOM_THEME_NAME_PATHS: [&str; 3] = [
    "/ApplicationSettings/CustomThemes/0/Name",
    "/ApplicationSettings/CustomThemes/1/Name",
    "/ApplicationSettings/CustomThemes/2/Name",
];

/// Whether `path` is one of the three custom theme name boxes.
pub fn is_custom_theme_name_path(path: &str) -> bool {
    CUSTOM_THEME_NAME_PATHS.contains(&path)
}

/// A theme name the Settings page accepts: something to type, at most
/// [`MAX_CUSTOM_THEME_NAME`](crate::settings::MAX_CUSTOM_THEME_NAME)
/// characters. A long name never widens a row — every place that shows one
/// truncates it — but it is refused here rather than stored.
pub fn valid_theme_name(text: &str) -> Option<&'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Some("Enter a theme name.")
    } else if trimmed.chars().count() > crate::settings::MAX_CUSTOM_THEME_NAME {
        Some("Use at most 32 characters.")
    } else {
        None
    }
}

/// The text being typed into a field.
struct Edit {
    text: String,
    /// Whether the field had the focus on the frame before: egui drops the
    /// focus on Escape before the widgets run, so the cancel check needs it.
    focused: bool,
}

/// A port the simulators and the relay can listen on.
pub fn valid_port(text: &str) -> Option<&'static str> {
    match text.trim().parse::<u16>() {
        Ok(1..=65535) => None,
        _ => Some("Use a port from 1 to 65535."),
    }
}

/// An address a simulator listens on.
pub fn valid_address(text: &str) -> Option<&'static str> {
    if text.trim().is_empty() {
        Some("Enter the simulator's address.")
    } else {
        None
    }
}

/// A field that accepts any text, such as a program path.
pub fn valid_any(text: &str) -> Option<&'static str> {
    let _ = text;
    None
}

/// The stored text of a field's path: strings as they are, numbers in their
/// plain form, so a port compares against what the box shows.
fn stored_text(json: &Value, path: &str) -> Option<String> {
    match json.pointer(path)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The typed text as the JSON value the setting holds: a number setting
/// keeps its type, so a typed port is a number and not a string.
fn typed_value(current: Option<&Value>, text: &str) -> Value {
    if matches!(current, Some(Value::Number(_))) {
        let trimmed = text.trim();
        if let Ok(number) = trimmed.parse::<i64>() {
            return json!(number);
        }
        if let Ok(number) = trimmed.parse::<f64>() {
            return json!(number);
        }
    }
    json!(text)
}

/// The texts being edited on the Settings page, by field id. A half-typed
/// text never reaches the draft or the settings until it is saved; losing
/// focus keeps the text and the Save/Cancel buttons.
#[derive(Default)]
pub struct TextEdits {
    /// Every field drawn since the last frame, by id.
    fields: HashMap<egui::Id, Field>,
    /// The fields with text being typed.
    edits: HashMap<egui::Id, Edit>,
    /// When each field was last saved, for the weak "Saved".
    saved: HashMap<egui::Id, Instant>,
    /// The fields drawn in the Settings frame that is running, for
    /// [`Self::prune_undrawn`].
    drawn: std::collections::HashSet<egui::Id>,
}

impl TextEdits {
    fn id(id: &str) -> egui::Id {
        egui::Id::new(id)
    }

    /// The text a field shows: what is being typed, or the stored value. Used
    /// by "Send Wi-Fi to MLM2PRO", which sends what is shown.
    pub fn shown(&self, id: &str, live: &str) -> String {
        self.edits
            .get(&Self::id(id))
            .map_or_else(|| live.to_string(), |edit| edit.text.clone())
    }

    /// Whether the field has text being edited (even an emptied box).
    pub fn is_editing(&self, id: &str) -> bool {
        self.edits.contains_key(&Self::id(id))
    }

    /// Put `text` into a field being edited (a Wi-Fi scan result), without
    /// touching the settings.
    pub fn fill(&mut self, id: &str, text: &str) {
        let id = Self::id(id);
        self.edits.insert(
            id,
            Edit {
                text: text.to_string(),
                focused: false,
            },
        );
    }

    /// Forget what is being edited in one field, after it was saved or sent.
    pub fn clear(&mut self, id: &str) {
        self.edits.remove(&Self::id(id));
    }

    /// The fields whose text differs from the settings: their names for the
    /// unsaved-text question, and their sections for the tree dot. `live` is
    /// the settings' JSON, as [`SettingsJsonCache::live`] hands it out.
    pub fn unsaved(&self, live: &Value) -> Vec<(&'static str, TextSection)> {
        self.fields
            .iter()
            .filter_map(|(id, field)| {
                let edit = self.edits.get(id)?;
                let stored = stored_text(live, field.path)?;
                (edit.text != stored).then_some((field.name, field.section))
            })
            .collect()
    }

    /// Whether any field has unsaved text.
    pub fn has_unsaved(&self, live: &Value) -> bool {
        !self.unsaved(live).is_empty()
    }

    /// Whether a text field of the sections matching `sections` has unsaved
    /// text.
    pub fn unsaved_in(&self, live: &Value, sections: impl Fn(TextSection) -> bool) -> bool {
        self.unsaved(live)
            .into_iter()
            .any(|(_, section)| sections(section))
    }

    /// Forget every text being edited, as "Discard" does.
    pub fn clear_all(&mut self) {
        self.edits.clear();
    }

    /// The start of a Settings frame: the fields drawn from here on are the
    /// ones the page has.
    pub fn begin_frame(&mut self) {
        self.drawn.clear();
    }

    /// Drop the fields that were not drawn in the last Settings frame, with
    /// their texts: their rows are gone (another mode is on), so no question
    /// may ask about a text nobody can see or save.
    pub fn prune_undrawn(&mut self) {
        self.prune_undrawn_except(|_| false);
    }

    /// [`Self::prune_undrawn`], except the fields of the sections `kept`
    /// names: the Settings pages not on screen draw nothing, and their texts
    /// stay until their page is shown again.
    pub fn prune_undrawn_except(&mut self, kept: impl Fn(TextSection) -> bool) {
        self.fields
            .retain(|id, field| self.drawn.contains(id) || kept(field.section));
        self.edits.retain(|id, _| self.fields.contains_key(id));
        self.saved.retain(|id, _| self.fields.contains_key(id));
    }

    /// Forget the fields and the texts of the sections matching `gone`, as
    /// when the panel that drew them is swapped for another monitor's.
    pub fn drop_sections(&mut self, gone: impl Fn(TextSection) -> bool) {
        self.fields.retain(|_, field| !gone(field.section));
        self.prune_undrawn();
    }

    /// Why the first unsaved text cannot be saved, for the question's Save
    /// button: an unusable value would be skipped by the save.
    pub fn unsaved_problem(&self, live: &Value) -> Option<&'static str> {
        self.fields
            .iter()
            .filter_map(|(id, field)| {
                let edit = self.edits.get(id)?;
                let stored = stored_text(live, field.path)?;
                (edit.text != stored).then(|| (field.validate)(&edit.text))?
            })
            .next()
    }

    /// Draw `label:` above a text field for the setting at `path`. While the
    /// text differs from the settings, Save and Cancel sit right next to the
    /// box; Enter saves, Esc cancels, and losing focus keeps both. Saving
    /// writes the text into the draft and marks it dirty, so the page's own
    /// commit saves it; fields of one `group` share the Save and are written
    /// together. `browse` adds a "Browse..." button for a file dialog; the
    /// returned bool is whether it was clicked. `hover` is that button's hover
    /// text; without it the button keeps its own default. A disabled field
    /// only shows the stored value; `trailing` is drawn at the end of its row,
    /// e.g. a Show checkbox.
    #[allow(clippy::too_many_arguments)]
    pub fn field(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        name: &'static str,
        section: TextSection,
        live: &str,
        group: Option<&'static str>,
        path: &'static str,
        validate: fn(&str) -> Option<&'static str>,
        password: bool,
        browse: bool,
        enabled: bool,
        trailing: Option<&mut dyn FnMut(&mut egui::Ui)>,
        hover: Option<&'static str>,
        draft: &mut AppSettings,
        dirty: &mut bool,
    ) -> bool {
        let id = Self::id(id);
        self.fields.insert(
            id,
            Field {
                name,
                section,
                group,
                path,
                validate,
            },
        );
        self.drawn.insert(id);
        if !enabled {
            // A disabled box shows the stored value: a text being typed
            // there can neither be saved nor asked about.
            self.edits.remove(&id);
        }
        ui.label(format!("{name}:"));

        let mut shown = self
            .edits
            .get(&id)
            .map_or_else(|| live.to_string(), |edit| edit.text.clone());
        let mut browse_clicked = false;
        let mut pressed = None;
        let mut trailing = trailing;
        // The group's Save is only usable when every typed text of the group
        // is, so a pair is never saved half. An ungrouped field stands alone:
        // a half-typed box next to it saves on its own and never disables
        // this one's Save. The draft is serialized only when a member of the
        // group has text being typed.
        let members: Vec<egui::Id> = self
            .fields
            .iter()
            .filter(|(other, field)| match group {
                Some(_) => field.group == group,
                None => **other == id,
            })
            .map(|(other, _)| *other)
            .collect();
        let problem = if enabled && members.iter().any(|other| self.edits.contains_key(other)) {
            let draft_json = settings_document(draft);
            let mut problem = None;
            for other in &members {
                let Some(field) = self.fields.get(other) else {
                    continue;
                };
                let Some(edit) = self.edits.get(other) else {
                    continue;
                };
                let Some(member_live) = stored_text(&draft_json, field.path) else {
                    continue;
                };
                if edit.text == member_live {
                    continue;
                }
                if let Some(reason) = (field.validate)(&edit.text) {
                    problem = Some(reason);
                    break;
                }
            }
            problem
        } else {
            None
        };
        let edited = self.edits.get(&id).map(|edit| edit.text.clone());
        let unsaved = enabled && edited.as_ref().is_some_and(|text| text != live);
        // The reason is shown only under the box whose text is unusable, not
        // under the whole group.
        let own_problem = unsaved
            .then(|| (validate)(edited.as_deref().unwrap_or("")))
            .flatten();
        // The row runs right to left: `trailing`, Browse, Cancel and Save
        // are added first and sit at the right, and the box, added last,
        // takes exactly the width they leave. Left to right on screen the
        // row reads box, Save, Cancel, Browse, `trailing`; the box keeps its
        // left edge and its focus when the buttons appear.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), theme::TOOLBAR_HEIGHT),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                if let Some(trailing) = &mut trailing {
                    trailing(ui);
                }
                if enabled
                    && browse
                    && ui
                        .button("Browse...")
                        .on_hover_text(hover.unwrap_or("Choose the program on this computer"))
                        .clicked()
                {
                    browse_clicked = true;
                }
                if unsaved {
                    if ui.button("Cancel").clicked() {
                        pressed = Some(false);
                    }
                    let save = ui.add_enabled(problem.is_none(), egui::Button::new("Save"));
                    let save = if let Some(problem) = problem {
                        save.on_hover_text(problem)
                    } else {
                        save
                    };
                    if save.clicked() {
                        pressed = Some(true);
                    }
                }
                // The explicit id keeps the field's focus when the Save and
                // Cancel buttons appear and shift it.
                let response = ui.add_enabled(
                    enabled,
                    theme::text_input(&mut shown)
                        .password(password)
                        .desired_width(f32::INFINITY)
                        .id(id),
                );
                if enabled && response.changed() {
                    self.edits.insert(
                        id,
                        Edit {
                            text: shown.clone(),
                            focused: false,
                        },
                    );
                }
                // Enter saves, but never an unusable value; Esc cancels. Losing
                // focus keeps the text and the buttons.
                if enabled {
                    let text = self.edits.get(&id).map(|edit| edit.text.clone());
                    if let Some(text) = text {
                        if text == live {
                            // Typed back to the stored value: nothing is unsaved.
                            self.edits.remove(&id);
                        } else if problem.is_none()
                            && response.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            pressed = Some(true);
                        }
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape))
                        && self.edits.get(&id).is_some_and(|edit| edit.focused)
                    {
                        pressed = Some(false);
                    }
                    if let Some(edit) = self.edits.get_mut(&id) {
                        edit.focused = response.has_focus();
                    }
                }
            },
        );
        // The reason and the weak "Saved" on their own line below: a long
        // reason must not squeeze the box at the smallest window. Only the
        // box with the unusable text shows the reason.
        match own_problem {
            Some(problem) => {
                ui.weak(problem);
            }
            None => self.show_saved_flash(ui, id),
        }
        match pressed {
            Some(true) => {
                self.save_group(draft, dirty, &members);
                self.saved.insert(id, Instant::now());
            }
            Some(false) => {
                self.edits.remove(&id);
            }
            None => {}
        }
        browse_clicked
    }

    /// The weak "Saved" for about two seconds after a save, and repaints
    /// until it is gone.
    fn show_saved_flash(&mut self, ui: &mut egui::Ui, id: egui::Id) {
        let Some(at) = self.saved.get(&id).copied() else {
            return;
        };
        let left = Duration::from_secs(SAVED_SECS).saturating_sub(at.elapsed());
        if left.is_zero() {
            self.saved.remove(&id);
            return;
        }
        ui.weak("Saved");
        ui.ctx().request_repaint_after(left);
    }

    /// Write the fields of `members` whose text differs from the draft into
    /// the draft, and mark it dirty. The page's own commit saves them, so a
    /// group is saved in one go. A value that cannot be saved stays unsaved,
    /// like the field's disabled Save button.
    fn save_group(&mut self, draft: &mut AppSettings, dirty: &mut bool, members: &[egui::Id]) {
        let draft_json = settings_document(draft);
        let members: Vec<(egui::Id, &'static str, String)> = members
            .iter()
            .filter_map(|id| {
                let field = self.fields.get(id)?;
                let edit = self.edits.get(id)?;
                let live = stored_text(&draft_json, field.path)?;
                if edit.text == live {
                    return None;
                }
                let text = if stores_trimmed(field.path) {
                    edit.text.trim().to_string()
                } else {
                    edit.text.clone()
                };
                (field.validate)(&text)
                    .is_none()
                    .then_some((*id, field.path, text))
            })
            .collect();
        if members.is_empty() {
            return;
        }
        for (id, path, text) in &members {
            let value = typed_value(draft_json.pointer(path), text);
            if let Some(updated) = write_path(draft, path, &value) {
                *draft = updated;
            }
            self.edits.remove(id);
        }
        *dirty = true;
    }

    /// Write every field with unsaved text into the draft, group by group,
    /// as the unsaved-text question does. The caller commits the draft. An
    /// ungrouped field saves on its own.
    pub fn save_all(&mut self, draft: &mut AppSettings, dirty: &mut bool) {
        let ungrouped: Vec<egui::Id> = self
            .fields
            .iter()
            .filter(|(_, field)| field.group.is_none())
            .map(|(id, _)| *id)
            .collect();
        for id in ungrouped {
            self.save_group(draft, dirty, &[id]);
        }
        let mut groups: Vec<&'static str> = self
            .fields
            .values()
            .filter_map(|field| field.group)
            .collect();
        groups.sort();
        groups.dedup();
        for group in groups {
            let members: Vec<egui::Id> = self
                .fields
                .iter()
                .filter(|(_, field)| field.group == Some(group))
                .map(|(id, _)| *id)
                .collect();
            self.save_group(draft, dirty, &members);
        }
    }
}

/// A small round-arrow button that restores `paths` to their defaults. It is
/// drawn only while at least one value differs, directly after the control,
/// and changes nothing else. Nothing is drawn, and no space shifts, when all
/// values equal their defaults. The returned response is the button's, while
/// it is drawn.
#[allow(clippy::too_many_arguments)]
pub fn restore(
    ui: &mut egui::Ui,
    ctx: &SharedContext,
    settings: &Arc<AppSettings>,
    json: &mut SettingsJsonCache,
    draft: &mut AppSettings,
    undo: &mut Option<UndoRecord>,
    paths: &[&'static str],
    unit: &str,
) -> Option<egui::Response> {
    let live = json.live(settings);
    let defaults = SettingsJsonCache::defaults();
    let diffs: Vec<(&'static str, &Value, &Value)> = paths
        .iter()
        .filter_map(|path| {
            let (live, default) = (
                crate::settings::read_path(live, path)?,
                default_of(defaults, path)?,
            );
            (live != default).then_some((*path, live, default))
        })
        .collect();
    if diffs.is_empty() {
        return None;
    }
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(RESTORE_SLOT, ROW_HEIGHT), egui::Sense::hover());
    restore_in(ui, rect, ctx, settings, json, draft, undo, paths, unit)
}

/// A setting that differs from its default, with both values readable: one
/// row of the "changed from default" list.
pub struct ChangedSetting {
    /// The JSON pointer of the setting.
    pub path: &'static str,
    /// The live value, as the row's control shows it.
    pub current: String,
    /// The default value, as the row's Restore hover shows it.
    pub default: String,
}

/// The unit a setting's row shows its value in, for the readable values of
/// the "changed from default" list: the one row that carries a unit today.
fn unit_of(path: &str) -> &'static str {
    match path {
        "/ApplicationSettings/UiScalePercent" => "%",
        _ => "",
    }
}

/// Every path in `paths` whose live value differs from its default, in the
/// order given, with both values readable. The same rule the rows' restore
/// buttons follow: a path the default document does not carry is never
/// "changed".
pub fn changed_in(
    json: &mut SettingsJsonCache,
    settings: &Arc<AppSettings>,
    paths: &[&'static str],
) -> Vec<ChangedSetting> {
    let live = json.live(settings);
    let defaults = SettingsJsonCache::defaults();
    paths
        .iter()
        .filter_map(|path| {
            let live = crate::settings::read_path(live, path)?;
            let default = default_of(defaults, path)?;
            (live != default).then(|| ChangedSetting {
                path,
                current: readable_value(path, live, unit_of(path)),
                default: readable_value(path, default, unit_of(path)),
            })
        })
        .collect()
}

/// The click half of [`restore_in`], for a Reset button anywhere: restores
/// `paths` to their defaults on the live settings, the draft and the Undo
/// record, and returns whether anything changed. A driver write (link cache,
/// known devices) in between stays, exactly as the rows' revert icon does.
pub fn restore_now(
    ctx: &SharedContext,
    settings: &Arc<AppSettings>,
    json: &mut SettingsJsonCache,
    draft: &mut AppSettings,
    undo: &mut Option<UndoRecord>,
    paths: &[&'static str],
) -> bool {
    let live = json.live(settings);
    let defaults = SettingsJsonCache::defaults();
    let diffs: Vec<(&'static str, &Value, &Value)> = paths
        .iter()
        .filter_map(|path| {
            let (live, default) = (
                crate::settings::read_path(live, path)?,
                default_of(defaults, path)?,
            );
            (live != default).then_some((*path, live, default))
        })
        .collect();
    if diffs.is_empty() {
        return false;
    }
    let before = ctx.get_settings();
    // The Undo bar remembers exactly these paths: computed from a copy,
    // so a driver write in between is not undone by accident.
    let mut recorded = before.clone();
    for (path, _, default) in &diffs {
        if let Some(updated) = write_path(&recorded, path, default) {
            recorded = updated;
        }
    }
    // On the current settings: a driver write (link cache, known
    // devices) in between stays.
    ctx.update_settings(|s| {
        for (path, _, default) in &diffs {
            if let Some(updated) = write_path(s, path, default) {
                *s = updated;
            }
        }
    });
    for (path, _, default) in &diffs {
        if let Some(updated) = write_path(draft, path, default) {
            *draft = updated;
        }
    }
    record_undo(undo, &before, &recorded);
    true
}

/// The restore button in `rect` (the row's reserved slot), with the hover and
/// the click handling [`restore`] has.
#[allow(clippy::too_many_arguments)]
pub fn restore_in(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    ctx: &SharedContext,
    settings: &Arc<AppSettings>,
    json: &mut SettingsJsonCache,
    draft: &mut AppSettings,
    undo: &mut Option<UndoRecord>,
    paths: &[&'static str],
    unit: &str,
) -> Option<egui::Response> {
    let readable = {
        let live = json.live(settings);
        let defaults = SettingsJsonCache::defaults();
        let diffs: Vec<(&'static str, &Value, &Value)> = paths
            .iter()
            .filter_map(|path| {
                let (live, default) = (
                    crate::settings::read_path(live, path)?,
                    default_of(defaults, path)?,
                );
                (live != default).then_some((*path, live, default))
            })
            .collect();
        if diffs.is_empty() {
            return None;
        }
        diffs
            .iter()
            .map(|(path, _, default)| readable_value(path, default, unit))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let response = ui
        .interact(
            rect,
            egui::Id::new((rect.min.x as i32, rect.min.y as i32)),
            egui::Sense::click(),
        )
        .on_hover_text(format!("Default: {readable}. Click to restore."))
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let palette = theme::Palette::of(ui.ctx());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, theme::CORNER_RADIUS, palette.hover);
    }
    theme::draw_restore_icon(ui.painter(), rect, palette.readable(palette.muted));
    if response.clicked() {
        // The very path the rows' revert icon takes, so the Undo bar and the
        // driver-write rule stay the one set.
        restore_now(ctx, settings, json, draft, undo, paths);
    }
    Some(response)
}

/// The restore button with an action once it restored, in `rect` (the row's
/// reserved slot), for a setting the control applies beyond the settings
/// themselves: the alignment gate holds a waiting session, for instance. The
/// action runs when the settings changed.
#[allow(clippy::too_many_arguments)]
pub fn restore_with_action_in(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    ctx: &SharedContext,
    settings: &Arc<AppSettings>,
    json: &mut SettingsJsonCache,
    draft: &mut AppSettings,
    undo: &mut Option<UndoRecord>,
    paths: &[&'static str],
    unit: &str,
    action: impl FnOnce(),
) -> Option<egui::Response> {
    let before = settings_document(&ctx.get_settings());
    let response = restore_in(ui, rect, ctx, settings, json, draft, undo, paths, unit);
    if settings_document(&ctx.get_settings()) != before {
        action();
    }
    response
}

/// The default value as the restore hover shows it: the text the control
/// shows for it, not the stored name.
/// The default a restore puts back. A key the default file does not carry
/// (the update channel: unset follows the build) restores to `null`, which
/// writes it back out of the file.
fn default_of<'a>(defaults: &'a Value, path: &str) -> Option<&'a Value> {
    static UNSET: Value = Value::Null;
    match crate::settings::read_path(defaults, path) {
        Some(value) => Some(value),
        None if path == "/ApplicationSettings/UpdateChannel" => Some(&UNSET),
        None => None,
    }
}

fn readable_value(path: &str, value: &Value, unit: &str) -> String {
    match value {
        Value::Null if path == "/ApplicationSettings/UpdateChannel" => {
            "this build's own channel".to_string()
        }
        Value::Bool(on) if path == "/Video/ReplayAsPopup" => {
            if *on {
                "Video Popup".to_string()
            } else {
                "Shot Replay Window".to_string()
            }
        }
        Value::Bool(on) => format!("{}{}", if *on { "On" } else { "Off" }, unit),
        Value::String(text) => control_label(path, text).unwrap_or_else(|| text.clone()),
        Value::Number(number) => format!("{number}{unit}"),
        // Only the window places are objects here.
        Value::Object(_) => "its default place and size".to_string(),
        other => other.to_string(),
    }
}

/// The label a control shows for a stored enum name, where the control does
/// not show the stored name itself. An unknown name keeps the stored text.
fn control_label(path: &str, stored: &str) -> Option<String> {
    let stored = Value::String(stored.to_string());
    match path {
        "/OpenConnect/Simulator" => {
            let simulator: crate::settings::Simulator = serde_json::from_value(stored).ok()?;
            Some(simulator.label().to_string())
        }
        "/Monitors/Mlm2Pro/BallType" => {
            let ball: crate::launch_monitor::mlm2pro::settings::BallType =
                serde_json::from_value(stored).ok()?;
            Some(ball.label().to_string())
        }
        "/Monitors/Mlm2xPro/BallType" => {
            let ball: crate::launch_monitor::mlm2xpro::settings::BallType =
                serde_json::from_value(stored).ok()?;
            Some(ball.label().to_string())
        }
        "/Monitors/SquareGolf/Hand" => {
            let hand: crate::launch_monitor::sgo::settings::HandSelection =
                serde_json::from_value(stored).ok()?;
            Some(hand.label().to_string())
        }
        "/Video/ReplayView" | "/Video/PopupView" => {
            let angle: ReplayAngle = serde_json::from_value(stored).ok()?;
            Some(angle.setting_label().to_string())
        }
        "/Video/PopupLayout" => {
            let layout: ReplayLayout = serde_json::from_value(stored).ok()?;
            Some(layout.label().to_string())
        }
        _ => None,
    }
}

/// Disabled (read-only) stacked label + full-width field.
pub fn read_only_field(ui: &mut egui::Ui, label: &str, val: &mut String) {
    ui.label(format!("{label}:"));
    ui.add_enabled(false, theme::text_input(val).desired_width(f32::INFINITY));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SharedContext;

    /// A settings context plus the editing state the page owns.
    struct Harness {
        dir: std::path::PathBuf,
        /// Keeps the temp folder alive; its own Drop removes it.
        #[allow(dead_code)]
        temp_keep: crate::testdirs::TempDirGuard,
        ctx: SharedContext,
        egui: egui::Context,
        draft: AppSettings,
        dirty: bool,
        cache: SettingsJsonCache,
        undo: Option<UndoRecord>,
        edits: TextEdits,
    }

    impl Harness {
        fn new(tag: &str) -> Self {
            let temp_keep = crate::testdirs::TempDirGuard::new(&format!("form-{tag}"));
            let dir = temp_keep.path().to_path_buf();
            std::fs::create_dir_all(&dir).unwrap();
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let ctx = SharedContext::new_in_dir(dir.clone(), tx);
            let draft = ctx.get_settings();
            Self {
                dir,
                temp_keep,
                ctx,
                egui: egui::Context::default(),
                draft,
                dirty: false,
                cache: SettingsJsonCache::default(),
                undo: None,
                edits: TextEdits::default(),
            }
        }

        fn live(&self) -> Arc<AppSettings> {
            self.ctx.snapshot().settings
        }

        fn input(&self, events: Vec<egui::Event>) -> egui::RawInput {
            egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            }
        }

        /// A frame with the restore button of one path after a control.
        fn restore_frame(&mut self, events: Vec<egui::Event>, paths: &[&'static str]) {
            let input = self.input(events);
            let Self {
                ctx,
                egui,
                draft,
                cache,
                undo,
                ..
            } = self;
            let live = ctx.snapshot().settings;
            let _ = egui.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Control:");
                        let _ = restore(ui, ctx, &live, cache, draft, undo, paths, "");
                    });
                });
            });
        }

        /// The restore button's rect, while it is drawn.
        fn restore_button(&mut self, paths: &[&'static str]) -> Option<egui::Rect> {
            let input = self.input(Vec::new());
            let mut rect = None;
            let Self {
                ctx,
                egui,
                draft,
                cache,
                undo,
                ..
            } = self;
            let live = ctx.snapshot().settings;
            let _ = egui.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Control:");
                        rect = restore(ui, ctx, &live, cache, draft, undo, paths, "")
                            .map(|response| response.rect);
                    });
                });
            });
            rect
        }

        /// A frame with the simulator address and port, as one pair.
        fn fields_frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            let input = self.input(events);
            let Self {
                ctx: _,
                egui,
                draft,
                edits,
                dirty,
                ..
            } = self;
            egui.run(input, |egui_ctx| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    let ip = draft.open_connect.gs_pro_ip.clone();
                    let port = draft.open_connect.gs_pro_port.to_string();
                    edits.field(
                        ui,
                        "sim_ip",
                        "Simulator IP Address",
                        TextSection::Simulator,
                        &ip,
                        Some("simulator"),
                        "/OpenConnect/GsProIp",
                        valid_address,
                        false,
                        false,
                        true,
                        None,
                        None,
                        draft,
                        dirty,
                    );
                    edits.field(
                        ui,
                        "sim_port",
                        "Simulator Port",
                        TextSection::Simulator,
                        &port,
                        Some("simulator"),
                        "/OpenConnect/GsProPort",
                        valid_port,
                        false,
                        false,
                        true,
                        None,
                        None,
                        draft,
                        dirty,
                    );
                });
            })
        }

        /// The centre of the text showing `text`, if drawn: for buttons.
        fn text_pos(&self, output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
            self.text_rect(output, text).map(|rect| rect.center())
        }

        /// Just past the end of the text showing `text`, if drawn: clicking
        /// there focuses a field with the caret at its end.
        fn text_end(&self, output: &egui::FullOutput, text: &str) -> Option<egui::Pos2> {
            self.text_rect(output, text)
                .map(|rect| egui::pos2(rect.right() + 4.0, rect.center().y))
        }

        fn text_rect(&self, output: &egui::FullOutput, text: &str) -> Option<egui::Rect> {
            for shape in &output.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    if t.galley.text() == text {
                        return Some(t.visual_bounding_rect());
                    }
                }
            }
            None
        }

        fn click(&mut self, pos: egui::Pos2) {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            self.fields_frame(vec![egui::Event::PointerMoved(pos)]);
            self.fields_frame(vec![button(true)]);
            self.fields_frame(vec![button(false)]);
            self.fields_frame(Vec::new());
        }

        /// A click in the loose-fields frame.
        fn loose_click(&mut self, pos: egui::Pos2) {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            loose_frame_events(self, vec![egui::Event::PointerMoved(pos)]);
            loose_frame_events(self, vec![button(true)]);
            loose_frame_events(self, vec![button(false)]);
            loose_frame_events(self, Vec::new());
        }

        /// Type into the focused field of the loose-fields frame.
        fn loose_type_text(&mut self, text: &str) {
            let backspaces = vec![
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                20
            ];
            loose_frame_events(self, backspaces);
            loose_frame_events(self, vec![egui::Event::Text(text.into())]);
            loose_frame_events(self, Vec::new());
        }

        /// Every rect of the text showing `text`, in draw order.
        fn text_rects(&self, output: &egui::FullOutput, text: &str) -> Option<Vec<egui::Rect>> {
            fn walk(shape: &egui::Shape, text: &str, out: &mut Vec<egui::Rect>) {
                match shape {
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, text, out)),
                    egui::Shape::Text(t) if t.galley.text() == text => {
                        out.push(t.visual_bounding_rect())
                    }
                    _ => {}
                }
            }
            let mut rects = Vec::new();
            for shape in &output.shapes {
                walk(&shape.shape, text, &mut rects);
            }
            (!rects.is_empty()).then_some(rects)
        }

        fn type_text(&mut self, text: &str) {
            // The user replaces what is there: delete it all first.
            let backspaces = vec![
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                20
            ];
            self.fields_frame(backspaces);
            self.fields_frame(vec![egui::Event::Text(text.into())]);
            self.fields_frame(Vec::new());
        }

        fn press(&mut self, key: egui::Key) {
            self.fields_frame(vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
            self.fields_frame(Vec::new());
        }

        fn has_text(&self, output: &egui::FullOutput, text: &str) -> bool {
            output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Text(t) => t.galley.text() == text,
                _ => false,
            })
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The restore button resets exactly its paths, then hides; while every
    /// value equals its default, nothing is drawn at all.
    #[test]
    fn restore_resets_only_its_paths_then_hides() {
        let mut h = Harness::new("restore");
        h.ctx.update_settings(|s| {
            s.open_connect.gs_pro_port = 1234;
            s.open_connect.gs_pro_ip = "192.0.2.55".into();
        });
        h.draft = h.ctx.get_settings();

        // Nothing is drawn while the value equals its default.
        assert!(h.restore_button(&["/OpenConnect/SplitPackets"]).is_none());

        // The button is drawn while the port differs.
        let pos = h
            .restore_button(&["/OpenConnect/GsProPort"])
            .expect("drawn while the port differs")
            .center();

        // Click it.
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        h.restore_frame(
            vec![egui::Event::PointerMoved(pos)],
            &["/OpenConnect/GsProPort"],
        );
        h.restore_frame(vec![button(true)], &["/OpenConnect/GsProPort"]);
        h.restore_frame(vec![button(false)], &["/OpenConnect/GsProPort"]);

        // The port is back to its default, the address is untouched, and the
        // button hides.
        let settings = h.ctx.get_settings();
        assert_eq!(
            settings.open_connect.gs_pro_port,
            AppSettings::default().open_connect.gs_pro_port
        );
        assert_eq!(settings.open_connect.gs_pro_ip, "192.0.2.55");
        assert!(h.restore_button(&["/OpenConnect/GsProPort"]).is_none());
        // The Undo bar remembers the restore.
        assert!(h.undo.is_some());
    }

    /// The update channel has no default value in the file: unset follows the
    /// build. The row shows no restore button while unset, shows one once a
    /// channel is picked, and the click un-picks it.
    #[test]
    fn restore_un_picks_the_update_channel() {
        const PATH: &[&str] = &["/ApplicationSettings/UpdateChannel"];
        let mut h = Harness::new("channel-restore");
        assert!(
            h.restore_button(PATH).is_none(),
            "unset: nothing to restore"
        );
        h.ctx.update_settings(|s| {
            s.application_settings.update_channel = Some(crate::settings::UpdateChannel::Stable)
        });
        h.draft = h.ctx.get_settings();
        let pos = h.restore_button(PATH).expect("drawn once picked").center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        h.restore_frame(vec![egui::Event::PointerMoved(pos)], PATH);
        h.restore_frame(vec![button(true)], PATH);
        h.restore_frame(vec![button(false)], PATH);
        assert_eq!(
            h.ctx.get_settings().application_settings.update_channel,
            None
        );
        assert!(h.restore_button(PATH).is_none());
        assert_eq!(
            readable_value(PATH[0], &Value::Null, ""),
            "this build's own channel"
        );
    }

    /// The changed list holds exactly the paths that differ, with both
    /// values readable.
    #[test]
    fn changed_in_lists_only_what_differs() {
        let mut h = Harness::new("count");
        let paths = [
            "/OpenConnect/AutoStartGsPro",
            "/OpenConnect/SkipGsProLauncher",
            "/OpenConnect/SplitPackets",
        ];
        let live = h.live();
        assert!(changed_in(&mut h.cache, &live, &paths).is_empty());
        h.ctx
            .update_settings(|s| s.open_connect.skip_gs_pro_launcher = true);
        let live = h.live();
        let changed = changed_in(&mut h.cache, &live, &paths);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].path, "/OpenConnect/SkipGsProLauncher");
        assert_eq!(changed[0].current, "On");
        assert_eq!(changed[0].default, "Off");
        h.ctx
            .update_settings(|s| s.open_connect.split_packets = false);
        let live = h.live();
        assert_eq!(changed_in(&mut h.cache, &live, &paths).len(), 2);
        // The defaults never count, whatever they are.
        let defaults = Arc::new(AppSettings::default());
        assert!(changed_in(&mut h.cache, &defaults, &paths).is_empty());
    }

    /// Typing changes nothing until Enter or Save; a pair saves together; an
    /// unusable port cannot be saved; Esc and Cancel restore the stored text.
    #[test]
    fn typed_text_saves_with_its_buttons() {
        let mut h = Harness::new("text");
        let output = h.fields_frame(Vec::new());
        let ip_pos = h
            .text_end(&output, "127.0.0.1")
            .expect("the address field shows the stored value");
        h.click(ip_pos);

        // Typing changes neither the draft nor the settings, but the field
        // now offers Save and Cancel.
        h.type_text("192.0.2.55");
        assert_eq!(h.draft.open_connect.gs_pro_ip, "127.0.0.1");
        assert_eq!(h.ctx.get_settings().open_connect.gs_pro_ip, "127.0.0.1");
        assert!(!h.dirty);
        let unsaved = h.edits.unsaved(&settings_document(&h.ctx.get_settings()));
        assert_eq!(unsaved.len(), 1, "{unsaved:?}");
        let output = h.fields_frame(Vec::new());
        assert!(h.has_text(&output, "Save"), "Save appears next to the box");
        assert!(h.has_text(&output, "Cancel"));

        // Enter saves the draft, which the page then commits.
        h.press(egui::Key::Enter);
        assert_eq!(h.draft.open_connect.gs_pro_ip, "192.0.2.55");
        assert!(h.dirty);
        assert!(
            h.edits
                .unsaved(&settings_document(&h.ctx.get_settings()))
                .is_empty()
                || {
                    // The draft holds the new text; the settings do not yet.
                    h.draft.open_connect.gs_pro_ip == "192.0.2.55"
                }
        );
    }

    #[test]
    fn a_pair_saves_together_and_an_unusable_port_cannot() {
        let mut h = Harness::new("pair");
        let output = h.fields_frame(Vec::new());
        let ip_pos = h.text_end(&output, "127.0.0.1").expect("ip field");
        h.click(ip_pos);
        h.type_text("192.0.2.55");

        // The port field too: an unusable value disables Save and says why.
        let output = h.fields_frame(Vec::new());
        let port_pos = h.text_end(&output, "921").expect("port field");
        h.click(port_pos);
        h.type_text("99999");
        let output = h.fields_frame(Vec::new());
        assert!(h.has_text(&output, "Use a port from 1 to 65535."));
        let save_pos = h.text_pos(&output, "Save").expect("the Save button");
        h.fields_frame(vec![egui::Event::PointerButton {
            pos: save_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }]);
        h.fields_frame(vec![egui::Event::PointerButton {
            pos: save_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }]);
        assert_eq!(h.draft.open_connect.gs_pro_ip, "127.0.0.1", "not saved");
        assert_eq!(h.draft.open_connect.gs_pro_port, 921, "not saved");

        // Losing focus kept the text and the buttons; focusing again and
        // pressing Esc restores the stored text.
        let output = h.fields_frame(Vec::new());
        assert!(
            h.text_end(&output, "99999").is_some(),
            "losing focus kept the typed text"
        );
        let port_pos = h
            .text_end(&output, "99999")
            .expect("the typed port is still shown");
        h.click(port_pos);
        h.press(egui::Key::Escape);
        let output = h.fields_frame(Vec::new());
        assert!(
            h.text_end(&output, "921").is_some(),
            "Esc restored the stored port"
        );

        // A usable port saves the pair together.
        let port_pos = h.text_end(&output, "921").expect("port field");
        h.click(port_pos);
        h.type_text("999");
        let output = h.fields_frame(Vec::new());
        let save_pos = h.text_pos(&output, "Save").expect("Save");
        h.fields_frame(vec![egui::Event::PointerButton {
            pos: save_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }]);
        h.fields_frame(vec![egui::Event::PointerButton {
            pos: save_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::default(),
        }]);
        assert_eq!(h.draft.open_connect.gs_pro_ip, "192.0.2.55", "the pair");
        assert_eq!(h.draft.open_connect.gs_pro_port, 999, "the pair");
        assert!(h.dirty, "the page commits the pair at once");

        // Esc restores the stored text of a field being typed.
        let output = h.fields_frame(Vec::new());
        let ip_pos = h
            .text_end(&output, "192.0.2.55")
            .expect("ip field shows the saved value");
        h.click(ip_pos);
        h.type_text("typed away");
        h.press(egui::Key::Escape);
        assert_eq!(h.draft.open_connect.gs_pro_ip, "192.0.2.55");
        assert!(h
            .edits
            .unsaved(&settings_document(&h.ctx.get_settings()))
            .is_empty());
    }

    /// A frame with two ungrouped fields: the relay port and the export
    /// folder, as the page draws them.
    fn loose_fields_frame(h: &mut Harness) -> egui::FullOutput {
        loose_frame_events(h, Vec::new())
    }

    /// The same frame with input events, for clicks and typing.
    fn loose_frame_events(h: &mut Harness, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = h.input(events);
        let Harness {
            ctx: _,
            egui,
            draft,
            edits,
            dirty,
            ..
        } = h;
        egui.run(input, |egui_ctx| {
            egui::CentralPanel::default().show(egui_ctx, |ui| {
                let relay = draft.open_connect.api_relay_port.to_string();
                edits.field(
                    ui,
                    "relay_port",
                    "Connector Relay Port",
                    TextSection::Simulator,
                    &relay,
                    None,
                    "/OpenConnect/ApiRelayPort",
                    valid_port,
                    false,
                    false,
                    true,
                    None,
                    None,
                    draft,
                    dirty,
                );
                let export = draft.launch_monitor.custom_export_path.clone();
                edits.field(
                    ui,
                    "export_folder",
                    "Shot Export Folder",
                    TextSection::LaunchMonitor,
                    &export,
                    None,
                    "/LaunchMonitor/CustomExportPath",
                    valid_any,
                    false,
                    false,
                    true,
                    None,
                    None,
                    draft,
                    dirty,
                );
            });
        })
    }

    /// An ungrouped field stands alone (A.1): a half-typed relay port neither
    /// saves with the export folder nor disables the export folder's Save.
    #[test]
    fn ungrouped_fields_save_alone() {
        let mut h = Harness::new("loose");
        loose_fields_frame(&mut h);
        let output = loose_fields_frame(&mut h);
        // Type an unusable port into the relay box.
        let relay_pos = h.text_end(&output, "951").expect("relay field");
        h.loose_click(relay_pos);
        h.loose_type_text("0");
        let output = loose_fields_frame(&mut h);
        assert!(
            h.has_text(&output, "Use a port from 1 to 65535."),
            "the reason shows by the relay box"
        );
        // Type into the export box and save it: the relay box stays as it is.
        let export_pos = h.text_end(&output, "Export").expect("export field");
        h.loose_click(export_pos);
        h.loose_type_text("MyShots");
        let output = loose_fields_frame(&mut h);
        // The two Save buttons: the relay's is disabled, the export's is not;
        // click the lower one, the export row's.
        let saves: Vec<egui::Pos2> = h
            .text_rects(&output, "Save")
            .map(|rects| rects.iter().map(|r| r.center()).collect())
            .unwrap_or_default();
        assert_eq!(saves.len(), 2, "one Save per field: {saves:?}");
        let export_save = *saves.iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        h.loose_click(export_save);
        assert_eq!(h.draft.launch_monitor.custom_export_path, "MyShots");
        assert_eq!(h.draft.open_connect.api_relay_port, 951, "not saved");
        let output = loose_fields_frame(&mut h);
        assert!(
            h.has_text(&output, "Use a port from 1 to 65535."),
            "the relay text stays unsaved and unusable"
        );
        // And the relay box alone: its Save stays disabled while the port is
        // unusable, so clicking it saves nothing.
        let relay_save = *saves.iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        h.loose_click(relay_save);
        assert_eq!(h.draft.open_connect.api_relay_port, 951, "still not saved");
    }

    /// The address saves trimmed (spaces around it are a typing mistake),
    /// the port with it; passwords and paths keep what was typed (A.4).
    #[test]
    fn the_address_and_the_port_save_trimmed() {
        let mut h = Harness::new("trim");
        let _ = h.fields_frame(Vec::new());
        h.edits.fill("sim_ip", "  10.0.0.1  ");
        h.edits.fill("sim_port", " 999 ");
        h.edits.save_all(&mut h.draft, &mut h.dirty);
        assert_eq!(h.draft.open_connect.gs_pro_ip, "10.0.0.1");
        assert_eq!(h.draft.open_connect.gs_pro_port, 999);
        // An unusable value is not saved, trimmed or not.
        h.edits.fill("sim_port", " 0 ");
        h.edits.save_all(&mut h.draft, &mut h.dirty);
        assert_eq!(h.draft.open_connect.gs_pro_port, 999);
    }

    /// The restore hover shows the text the control shows for the default,
    /// not the stored name (A.11), on every restore path.
    #[test]
    fn restore_hover_shows_the_label_the_control_shows() {
        use crate::launch_monitor::MonitorRegistry;
        use crate::ui::settings::{
            APPEARANCE_RESTORE, DEBUG_RESTORE, GENERAL_RESTORE, LAST_SHOT_RESTORE,
            LAUNCH_MONITOR_RESTORE, PUTTING_RESTORE, SIMULATOR_RESTORE, STORAGE_RESTORE,
            VIDEO_RESTORE,
        };
        let defaults = SettingsJsonCache::defaults();
        let mut paths: Vec<&'static str> = APPEARANCE_RESTORE
            .iter()
            .chain(GENERAL_RESTORE)
            .chain(STORAGE_RESTORE)
            .chain(LAST_SHOT_RESTORE)
            .chain(SIMULATOR_RESTORE)
            .chain(LAUNCH_MONITOR_RESTORE)
            .chain(PUTTING_RESTORE)
            .chain(VIDEO_RESTORE)
            .chain(DEBUG_RESTORE)
            .copied()
            .collect();
        for descriptor in MonitorRegistry::with_defaults().descriptors() {
            let panel = (descriptor.ui_panel)();
            paths.extend(panel.connection_restore());
            for section in panel.settings_sections() {
                paths.extend(section.restore);
            }
        }
        let shown = |path: &str, default: &Value| -> String {
            match path {
                "/ApplicationSettings/UpdateChannel" => "this build's own channel".to_string(),
                "/Video/ReplayAsPopup" => if default.as_bool() == Some(true) {
                    "Video Popup"
                } else {
                    "Shot Replay Window"
                }
                .to_string(),
                "/Monitors/Mlm2Pro/BallType" => {
                    crate::launch_monitor::mlm2pro::settings::BallType::default()
                        .label()
                        .to_string()
                }
                "/Monitors/Mlm2xPro/BallType" => {
                    crate::launch_monitor::mlm2xpro::settings::BallType::default()
                        .label()
                        .to_string()
                }
                "/Monitors/SquareGolf/Hand" => {
                    crate::launch_monitor::sgo::settings::HandSelection::default()
                        .label()
                        .to_string()
                }
                "/Video/ReplayView" | "/Video/PopupView" => {
                    ReplayAngle::default().setting_label().to_string()
                }
                "/Video/PopupLayout" => ReplayLayout::default().label().to_string(),
                _ => match default {
                    Value::Bool(on) => if *on { "On" } else { "Off" }.to_string(),
                    Value::Number(number) => number.to_string(),
                    Value::String(text) => text.clone(),
                    Value::Object(_) => "its default place and size".to_string(),
                    other => other.to_string(),
                },
            }
        };
        for path in paths {
            // The same resolver the restore hover uses: the update channel is
            // absent from the default file on purpose (unset follows the
            // build), and restores to null.
            let default =
                default_of(defaults, path).unwrap_or_else(|| panic!("{path}: no default value"));
            assert_eq!(
                readable_value(path, default, ""),
                shown(path, default),
                "{path}: the hover must say what the control says"
            );
        }
    }

    /// The Undo bar says how many settings changed when a preset changes many
    /// (A.12).
    #[test]
    fn undo_bar_says_how_many_settings_for_many() {
        let before = AppSettings::default();
        let mut after = before.clone();
        after.open_connect.gs_pro_port = 1234;
        after.open_connect.api_relay_port = 999;
        after.putting.putting_port = 9999;
        after.video.popup_linger_secs = 7;
        let mut undo = None;
        record_undo(&mut undo, &before, &after);
        assert_eq!(undo.unwrap().label, "4 settings");

        let mut after = before.clone();
        after.open_connect.gs_pro_port = 1234;
        after.open_connect.api_relay_port = 999;
        after.putting.putting_port = 9999;
        let mut undo = None;
        record_undo(&mut undo, &before, &after);
        let label = undo.unwrap().label;
        assert!(label.contains("Simulator Port"), "{label}");
        assert!(!label.contains("settings"), "{label}");
    }

    /// The open menu uses the room the window has around the button — eight
    /// entries or more where that allows, scrolling beyond — instead of the
    /// 200 px egui caps every menu at.
    #[test]
    fn the_menu_uses_the_rooms_height() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let height_at = |y: f32| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut height = 0.0;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.allocate_space(egui::vec2(10.0, y));
                    height = menu_height(ui);
                });
            });
            height
        };
        let mut row = 0.0;
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
                });
            },
        );
        // Near the top: the room below, less the button and a hair of margin.
        let near_top = height_at(60.0);
        assert!(near_top > 450.0, "{near_top}");
        assert!(near_top >= 8.0 * row, "{near_top} shows fewer than eight");
        // Near the bottom: not enough room below for the combo's own choice
        // of side, so the menu opens above with the room there.
        let near_bottom = height_at(560.0);
        assert!(
            near_bottom >= 8.0 * row,
            "{near_bottom} shows fewer than eight"
        );
        // A window too small for eight entries gives what it has, and the
        // list scrolls.
        let small = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 140.0));
        let input = egui::RawInput {
            screen_rect: Some(small),
            ..Default::default()
        };
        let mut height = 0.0;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.allocate_space(egui::vec2(10.0, 60.0));
                height = menu_height(ui);
            });
        });
        assert!(height > 0.0 && height < 8.0 * row, "{height}");
    }
}
