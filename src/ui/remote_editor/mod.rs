//! The PC editor: one window for the whole remote setup, beside the phone
//! tab's job of carrying the same cards (part 2 draws them from the same
//! [`crate::remote::preview`] resolution).
//!
//! Three columns, each a fixed width so no row can set the window's width:
//! the layout list on the left (simulators with their changed / unverified /
//! empty markers, the templates, the user's own layouts, the three switches
//! and the safe test-keys help), the preview in the middle (the four
//! versions, drag to reorder, corner drag to resize), and the card inspector
//! on the right ([`inspector`]).
//!
//! Every change goes through the typed operations in [`crate::remote::ops`],
//! validated before they touch the settings; a refusal shows as a notice
//! instead of a silent drop.

use eframe::egui::{self, Pos2, Rect, Vec2};

#[cfg(test)]
use crate::remote::cards::CardColor;
use crate::remote::cards::{CardSize, ResolvedCard};
use crate::remote::defs::{SimDef, Template};
use crate::remote::ops::{CardPatch, RemoteOp};
use crate::remote::preview::{self, AimPlacement, PreviewLayout, PREVIEW_SLOTS};
use crate::remote::settings::{DeviceSlot, RemoteSettings, ResolvedLayout};
use crate::state::{SharedContext, UiState};
use crate::ui::theme;

mod glyphs;
mod inspector;

/// The window's id.
pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro_remote_editor")
}

/// What the left list has selected: a built-in layout (a template: one
/// layout set serves every simulator) or one of the user's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    Builtin { template: Template },
    Custom(String),
}

impl Selection {
    /// The layout id the operations name: the template id or the custom id.
    pub fn id(&self, _settings: &RemoteSettings) -> String {
        match self {
            Selection::Builtin { template } => RemoteSettings::builtin_id(*template),
            Selection::Custom(id) => id.clone(),
        }
    }

    /// Whether the selection is the active layout.
    pub fn is_active(&self, settings: &RemoteSettings) -> bool {
        // An older file stored `general/<simulator>`; it names the template.
        let active = settings.active_layout.split('/').next().unwrap_or("");
        match self {
            Selection::Builtin { .. } => active == self.id(settings),
            Selection::Custom(id) => settings.active_layout == *id,
        }
    }

    /// Resolve the selected layout for one version — the layout the left list
    /// has selected, whether or not it is the active one. The editor previews
    /// the selection; the phone surfaces preview the active layout (they show
    /// what the phone actually uses).
    pub fn resolve(
        &self,
        settings: &RemoteSettings,
        def: &SimDef,
        slot: DeviceSlot,
    ) -> ResolvedLayout {
        match self {
            Selection::Builtin { template, .. } => settings.resolve_builtin(def, *template),
            Selection::Custom(id) => settings
                .custom_layout(id)
                .map(|layout| layout.resolve(def, settings, slot))
                .unwrap_or_else(|| settings.resolve_builtin(def, Template::General)),
        }
    }
}

/// Which field the key picker edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyField {
    /// The card's own key.
    CardKey,
    /// The key a hold sends after its delay.
    HoldKey,
}

/// A popup over the window: the key picker or the icon picker.
#[derive(Debug, Clone, PartialEq)]
pub enum Picker {
    /// The key picker for a field, with the modifiers currently toggled.
    Key(KeyField, [bool; 3]),
    Icon,
}

/// A card drag or corner resize in flight.
#[derive(Debug, Clone)]
pub enum Drag {
    Move {
        action: String,
        pos: Pos2,
    },
    Resize {
        action: String,
        start: Pos2,
        current: Pos2,
    },
}

/// The editor's own state; the settings stay in the app's settings.
pub struct RemoteEditor {
    pub selection: Selection,
    /// The previewed version: an index into [`PREVIEW_SLOTS`].
    pub slot: usize,
    /// How far the flow content is scrolled up inside the frame: 0 while
    /// everything fits, up to [`PreviewBoxes::flow_overflow`] on a short
    /// surface, where the preview scrolls instead of squeezing the cards.
    pub preview_scroll: f32,
    /// The card the inspector edits.
    pub card: Option<String>,
    pub picker: Option<Picker>,
    pub help_open: bool,
    pub drag: Option<Drag>,
    /// The last refusal, shown until the next change.
    pub refusal: Option<String>,
    /// Operations collected while drawing, applied after it.
    pub ops: Vec<RemoteOp>,
    /// Decoded custom icons, uploaded once (`None`: unreadable, drawn as a
    /// glyph). Cleared on open and whenever an operation is applied.
    pub icon_textures: std::collections::HashMap<String, Option<egui::TextureHandle>>,
    /// The icon folder's listing for the picker; `None` reloads it.
    pub user_icons: Option<Vec<String>>,
    /// The (selection, card) the open picker belongs to.
    picker_for: Option<(Selection, Option<String>)>,
}

impl Default for RemoteEditor {
    fn default() -> Self {
        Self {
            selection: Selection::Builtin {
                template: Template::General,
            },
            slot: 0,
            preview_scroll: 0.0,
            card: None,
            picker: None,
            help_open: false,
            drag: None,
            refusal: None,
            ops: Vec::new(),
            icon_textures: std::collections::HashMap::new(),
            user_icons: None,
            picker_for: None,
        }
    }
}

impl RemoteEditor {
    /// Forget the cached icon textures and listing (an icon or layout changed).
    pub fn refresh_icons(&mut self) {
        self.icon_textures.clear();
        self.user_icons = None;
    }

    /// Close the picker when the selection or the card it was opened for
    /// changed.
    fn sync_picker(&mut self) {
        let now = (self.selection.clone(), self.card.clone());
        if self.picker.is_some()
            && self.picker_for.is_some()
            && self.picker_for.as_ref() != Some(&now)
        {
            self.picker = None;
        }
        self.picker_for = Some(now);
    }

    /// Queue a settings operation; a refusal replaces the notice.
    pub fn push_op(&mut self, op: RemoteOp) {
        self.ops.push(op);
    }

    /// Apply the queued operations through the shared context; the first
    /// refusal wins and the rest are dropped, so a bad change cannot cascade.
    pub fn apply_ops(&mut self, ctx: &SharedContext) {
        let ops = std::mem::take(&mut self.ops);
        if ops.is_empty() {
            // Nothing was queued: do not touch the settings. `update_settings`
            // writes Settings.json, bumps the revision, syncs the remote and
            // repaints unconditionally, so calling it every idle frame would
            // drive a self-sustaining repaint loop and constant disk writes
            // while this window is open.
            return;
        }
        let mut refusal = None;
        let mut deleted: Vec<String> = Vec::new();
        ctx.update_settings(|s| {
            for op in &ops {
                match crate::remote::ops::apply(op, &mut s.remote) {
                    Ok(_) => {
                        if let RemoteOp::DeleteLayout { id } = op {
                            deleted.push(id.clone());
                        }
                    }
                    Err(e) => {
                        refusal = Some(e.to_string());
                        break;
                    }
                }
            }
        });
        // A success clears the last refusal.
        self.refusal = refusal;
        self.refresh_icons();
        if matches!(&self.selection, Selection::Custom(id) if deleted.contains(id)) {
            self.selection = Selection::Builtin {
                template: Template::General,
            };
            self.card = None;
            self.picker = None;
            self.drag = None;
        }
    }
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

const MIN_SIZE: [f32; 2] = [960.0, 620.0];
const LEFT_W: f32 = 250.0;
const RIGHT_W: f32 = 330.0;

/// Draw the window; `false` once it closed.
pub fn render(
    ctx: &SharedContext,
    state: &mut RemoteEditor,
    ui_state: &UiState,
    scale_percent: u32,
    egui_ctx: &egui::Context,
) -> bool {
    let builder = theme::viewport_builder()
        .with_title("Remote layouts")
        .with_min_inner_size(MIN_SIZE)
        .with_inner_size([1200.0, 780.0]);
    let settings = &ui_state.settings.remote;
    state.sync_picker();
    let selection = state.selection.clone();
    // The keys shown are the connected simulator's (GSPro's with none).
    let def = ui_state
        .simulator
        .as_ref()
        .map(|t| SimDef::for_found(t.simulator))
        .filter(|d| !d.is_generic())
        .unwrap_or_else(crate::remote::defs::gspro);
    let slot = PREVIEW_SLOTS[state.slot.min(PREVIEW_SLOTS.len() - 1)].0;
    // Preview the selected layout, not the active one: the editor edits the
    // selection, so showing the active layout would preview the wrong cards.
    let preview = PreviewLayout::from_resolved(selection.resolve(settings, def, slot), def, slot);

    let still_open = theme::show_window(
        egui_ctx,
        viewport_id(),
        builder,
        scale_percent,
        |vp_ctx, ui| {
            // The window's own surface comes from theme::show_window; the two
            // rails take the panel token, as every other rail and tree in the app
            // does — on the page surface they made the whole window read as one
            // darker sheet with no surface hierarchy.
            let rail = egui::Frame::new()
                .fill(theme::Palette::of(vp_ctx).panel)
                .inner_margin(egui::Margin::same(10));
            egui::SidePanel::left("remote_editor_left")
                .resizable(false)
                .default_width(LEFT_W)
                .frame(rail)
                .show_inside(ui, |ui| {
                    left_panel(ctx, vp_ctx, ui, state, settings, &selection, def);
                });
            egui::SidePanel::right("remote_editor_right")
                .resizable(false)
                .default_width(RIGHT_W)
                .frame(rail)
                .show_inside(ui, |ui| {
                    inspector::show(vp_ctx, ui, state, settings, &selection, def, &preview, slot);
                });
            egui::CentralPanel::default().show_inside(ui, |ui| {
                center_panel(vp_ctx, ui, state, settings, slot, &preview, &selection);
            });
        },
    );
    state.sync_picker();
    state.apply_ops(ctx);
    still_open
}

// ---------------------------------------------------------------------------
// The left list
// ---------------------------------------------------------------------------

fn left_panel(
    shared: &SharedContext,
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut RemoteEditor,
    settings: &RemoteSettings,
    selection: &Selection,
    def: &SimDef,
) {
    let palette = theme::Palette::of(ctx);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.strong("Remote layouts");
            });
            ui.weak("One layout for every simulator: the keys come from the connected one.");
            section_head(ui, "Layouts");
            for template in Template::ALL {
                let selected =
                    matches!(selection, Selection::Builtin { template: t } if *t == template);
                let marker = if template == Template::General {
                    preview::builtin_marker(settings, def).label()
                } else {
                    ""
                };
                list_row(ui, &palette, template.label(), marker, selected, || {
                    state.selection = Selection::Builtin { template };
                    state.card = None;
                });
            }
            section_head(
                ui,
                &format!(
                    "My layouts · {} of {}",
                    settings.custom_layouts.len(),
                    crate::remote::settings::MAX_CUSTOM_LAYOUTS
                ),
            );
            for layout in &settings.custom_layouts {
                let marker = preview::custom_marker(settings, &layout.id);
                let selected = matches!(selection, Selection::Custom(id) if *id == layout.id);
                list_row(ui, &palette, &layout.name, marker.label(), selected, || {
                    state.selection = Selection::Custom(layout.id.clone());
                    state.card = None;
                });
            }
            ui.add_space(6.0);
            let full = settings.custom_layouts.len() >= crate::remote::settings::MAX_CUSTOM_LAYOUTS;
            let builtin_id = match selection {
                Selection::Builtin { .. } => selection.id(settings),
                // On a custom layout the copy starts from the General built-in.
                Selection::Custom(_) => Selection::Builtin {
                    template: Template::General,
                }
                .id(settings),
            };
            if ui
                .add_enabled(!full, egui::Button::new("+ New layout"))
                .on_hover_text(if full {
                    "Eight layouts is the limit."
                } else {
                    "A copy of the selected built-in to edit as your own."
                })
                .clicked()
            {
                let name = unique_name(settings, "New layout");
                state.push_op(RemoteOp::NewLayout {
                    name,
                    from: builtin_id.clone(),
                });
            }
            if let Selection::Custom(id) = selection {
                let name = settings
                    .custom_layout(id)
                    .map(|l| l.name.clone())
                    .unwrap_or_default();
                if ui
                    .add_enabled(!full, egui::Button::new(format!("Clone {name}")))
                    .on_hover_text("A copy of this layout.")
                    .clicked()
                {
                    let clone_name = unique_name(settings, &name);
                    state.push_op(RemoteOp::CloneLayout {
                        source: id.clone(),
                        name: clone_name,
                    });
                }
            }
            ui.add_space(4.0);
            let active = selection.is_active(settings);
            if ui
                .add_enabled(!active, egui::Button::new("Use as active layout"))
                .on_hover_text("The phone uses the active layout.")
                .clicked()
            {
                state.push_op(RemoteOp::SetActiveLayout {
                    layout: selection.id(settings),
                });
            }
            if active {
                ui.weak("The phone uses this layout.");
            }
            ui.add_space(8.0);
            section_head(ui, "Remote");
            // The three switches write straight to the section: they are the
            // section's own fields, not card changes.
            let enabled = settings.enabled;
            if switch_row(ui, "Enabled", enabled, &palette) {
                update_remote(shared, |s| s.enabled = !enabled);
            }
            let front = settings.bring_to_front;
            if switch_row(ui, "Bring simulator to front", front, &palette) {
                update_remote(shared, |s| s.bring_to_front = !front);
            }
            ui.weak("Left-handed is a phone setting, not here.");
            ui.separator();
            let header = egui::CollapsingHeader::new("Test keys").open(Some(state.help_open));
            if header
                .show(ui, |ui| {
                    ui.label(
                        "The safe way to check a key: with the simulator window focused, run \
                         mlm2pro-bt-app --remote-test <keys> from a terminal. It sends real \
                         keys only when you run it on purpose, one combination at a time, \
                         behind the rate limit and the maximum hold. Everything else in the \
                         app is covered by tests that never send a key.",
                    );
                })
                .header_response
                .clicked()
            {
                state.help_open = !state.help_open;
            }
        });
}

/// Write one of the section's own switches.
fn update_remote(ctx: &SharedContext, f: impl FnOnce(&mut RemoteSettings)) {
    ctx.update_settings(|s| f(&mut s.remote));
}

fn section_head(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.weak(text.to_uppercase());
}

fn list_row(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    label: &str,
    marker: &str,
    selected: bool,
    onclick: impl FnOnce(),
) {
    ui.horizontal(|ui| {
        let response = ui.selectable_label(selected, label);
        if !marker.is_empty() {
            ui.colored_label(
                if marker == "changed" {
                    palette.warning
                } else {
                    palette.muted
                },
                marker,
            );
        }
        if response.clicked() {
            onclick();
        }
    });
}

fn unique_name(settings: &RemoteSettings, base: &str) -> String {
    let mut name = base.to_string();
    let mut n = 2;
    while settings.custom_layouts.iter().any(|l| l.name == name) {
        name = format!("{base} {n}");
        n += 1;
    }
    name
}

// ---------------------------------------------------------------------------
// The middle preview
// ---------------------------------------------------------------------------

fn center_panel(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut RemoteEditor,
    settings: &RemoteSettings,
    slot: DeviceSlot,
    preview: &PreviewLayout,
    selection: &Selection,
) {
    let _ = settings;
    // The four versions as a segmented row.
    ui.horizontal(|ui| {
        for (i, (s, label)) in PREVIEW_SLOTS.iter().enumerate() {
            let selected = *s == slot;
            if ui
                .add(egui::Button::new(if selected {
                    egui::RichText::new(*label).strong()
                } else {
                    egui::RichText::new(*label)
                }))
                .clicked()
            {
                state.slot = i;
            }
        }
    });
    if let Some(refusal) = state.refusal.clone() {
        ui.colored_label(theme::Palette::of(ctx).warning, refusal);
    }
    ui.add_space(4.0);
    // The frame: the device's proportions, as large as fits, with room for
    // the drag hint below it.
    let available = ui.available_size();
    let avail_rect = ui.available_rect_before_wrap();
    let (aw, ah) = frame_aspect(slot);
    let hint_h = 24.0;
    let scale = (available.x / aw)
        .min(((available.y - hint_h).max(0.0)) / ah)
        .min(1.6);
    // A preview needs a minimum of room: in a narrower window the side
    // panels leave the middle with garbage geometry (or none), so say so
    // instead of laying cards out around (or outside) the frame.
    let usable = available.x >= 240.0
        && available.y >= 240.0
        && scale.is_finite()
        && scale > 0.0
        && aw * scale >= 60.0
        && ah * scale >= 80.0;
    if !usable {
        ui.add_space(8.0);
        ui.label("The editor is too small to preview the device.");
        return;
    }
    let frame = Rect::from_center_size(
        Pos2::new(
            avail_rect.center().x,
            avail_rect.min.y + (avail_rect.height() - hint_h) / 2.0,
        ),
        Vec2::new(aw * scale, ah * scale),
    );
    let boxes = layout_preview(preview, frame);
    // A short surface scrolls the flow content instead of squeezing the
    // cards below their readable size: the row height floors at
    // [`MIN_ROW_H`] and the overflow is what this state moves.
    let overflow = boxes.flow_overflow.max(0.0);
    state.preview_scroll = state.preview_scroll.clamp(0.0, overflow);
    let over_frame = ui
        .interact(frame, ui.id().with("preview_scroll"), egui::Sense::hover())
        .hovered();
    if over_frame {
        let wheel = ui.input(|i| i.raw_scroll_delta.y);
        state.preview_scroll = (state.preview_scroll - wheel).clamp(0.0, overflow);
    }
    let off = Vec2::new(0.0, state.preview_scroll);
    let shift = |r: &Rect| Rect::from_min_max(r.min - off, r.max - off);
    let painter = ui.painter();
    let palette = theme::Palette::of(ctx);
    // The device frame.
    painter.add(egui::Shape::rect_stroke(
        frame,
        18.0,
        egui::Stroke::new(3.0_f32, palette.border),
        egui::StrokeKind::Middle,
    ));
    // The flow content, clipped to its area and lifted by the scroll.
    let flow_painter = ui.painter().with_clip_rect(boxes.flow_area);
    for band in &boxes.bands {
        let group = &preview.groups[band.group];
        let rect = shift(&band.rect);
        flow_painter.text(
            Pos2::new(rect.left() + 2.0, rect.top()),
            egui::Align2::LEFT_TOP,
            group.label.to_uppercase(),
            egui::FontId::proportional(10.0),
            palette.muted,
        );
    }
    // The cards, then the hit handling over them.
    let mut placed: Vec<(String, Rect)> = Vec::new();
    for card in boxes.flow_cards.iter() {
        let rect = shift(&card.rect);
        placed.push((card.action.clone(), rect));
        draw_card(
            ui,
            &flow_painter,
            &mut state.icon_textures,
            &palette,
            rect,
            &card.card,
            state.card.as_deref() == Some(card.action.as_str()),
        );
    }
    for card in boxes.aim_cells.iter() {
        placed.push((card.action.clone(), card.rect));
        draw_card(
            ui,
            painter,
            &mut state.icon_textures,
            &palette,
            card.rect,
            &card.card,
            state.card.as_deref() == Some(card.action.as_str()),
        );
    }
    if overflow > 0.0 {
        draw_scrollbar(
            &flow_painter,
            boxes.flow_area,
            overflow,
            state.preview_scroll,
            &palette,
        );
    }
    // The hint sits below the frame, centred like the mockup, never over it.
    painter.text(
        Pos2::new(frame.center().x, frame.max.y + 8.0),
        egui::Align2::CENTER_TOP,
        "Drag cards to move them. Drag a corner to resize.",
        egui::FontId::proportional(11.0),
        palette.muted,
    );
    let space = PreviewSpace {
        boxes: &boxes,
        scroll: state.preview_scroll,
    };
    handle_drags(ui, state, &space, preview, selection, settings, slot);
}

/// The preview's drawn geometry and how far its flow content is scrolled:
/// what the drag handling needs to map the pointer onto the cards.
pub struct PreviewSpace<'a> {
    pub boxes: &'a PreviewBoxes,
    pub scroll: f32,
}

/// The flow area's own scrollbar while its content is taller than it: the
/// thumb's size is the visible fraction, its place the scroll's.
fn draw_scrollbar(
    painter: &egui::Painter,
    area: Rect,
    overflow: f32,
    scroll: f32,
    palette: &theme::Palette,
) {
    let track = Rect::from_min_max(
        Pos2::new(area.max.x - 7.0, area.min.y + 2.0),
        Pos2::new(area.max.x - 3.0, area.max.y - 2.0),
    );
    painter.add(egui::Shape::rect_filled(track, 2.0, palette.border));
    let view = area.height();
    let thumb_h = (track.height() * (view / (view + overflow)))
        .max(20.0)
        .min(track.height());
    let y = track.min.y + (track.height() - thumb_h) * (scroll / overflow);
    painter.add(egui::Shape::rect_filled(
        Rect::from_min_size(Pos2::new(track.min.x, y), Vec2::new(track.width(), thumb_h)),
        2.0,
        palette.muted,
    ));
}

/// The device's proportions in points, for the frame.
pub fn frame_aspect(slot: DeviceSlot) -> (f32, f32) {
    match slot {
        DeviceSlot::PhonePortrait => (390.0, 844.0),
        DeviceSlot::PhoneLandscape => (844.0, 390.0),
        DeviceSlot::TabletPortrait => (834.0, 1194.0),
        DeviceSlot::TabletLandscape => (1194.0, 834.0),
    }
}

/// One placed card: its rect and where it came from.
pub struct PlacedCard {
    pub action: String,
    pub card: ResolvedCard,
    pub rect: Rect,
}

/// A group's band in the frame.
pub struct Band {
    pub group: usize,
    pub rect: Rect,
}

/// Where every card lands in one version of the frame.
pub struct PreviewBoxes {
    pub bands: Vec<Band>,
    pub flow_cards: Vec<PlacedCard>,
    pub aim_cells: Vec<PlacedCard>,
    /// The area the flow groups lay out in: the clip the surface scrolls
    /// inside when the content is taller than it.
    pub flow_area: Rect,
    /// How far the flow content is taller than [`Self::flow_area`]: 0 while
    /// the rows scale to fit, the overflow to scroll on a short surface.
    pub flow_overflow: f32,
}

/// The columns of the card grid.
pub const COLS: usize = 4;

/// The smallest a card row may get before the surface scrolls instead of
/// squeezing: below this the icon and the label run into each other, so
/// the row height floors here and the flow content grows taller than the
/// frame instead of the cards shrinking unreadably.
pub const MIN_ROW_H: f32 = 44.0;

/// The columns a size spans.
pub fn col_span(size: CardSize) -> usize {
    match size {
        CardSize::Small => 1,
        CardSize::Wide | CardSize::Large => 2,
    }
}

/// Greedy row packing of the flow cards: each takes its size's columns,
/// wrapping when it does not fit; returns the rows of card indices.
pub fn pack_rows(cards: &[ResolvedCard]) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut row: Vec<usize> = Vec::new();
    let mut used = 0;
    for (i, card) in cards.iter().enumerate() {
        let span = col_span(card.size).min(COLS);
        if used + span > COLS {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        row.push(i);
        used += span;
        if used >= COLS {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// The dpad cell a card lands in: 0 top, 1 left, 2 middle, 3 right, 4
/// bottom. Direction words first, anything else in the middle.
pub fn dpad_cell(action: &str) -> usize {
    let a = action.to_ascii_lowercase();
    if a.contains("up") || a.contains("forward") {
        0
    } else if a.contains("down") || a.contains("back") {
        4
    } else if a.contains("left") {
        1
    } else if a.contains("right") {
        3
    } else {
        2
    }
}

/// Lay the preview out inside `frame`: the flow groups stacked (or in the
/// left half when sideways), the aim pad as the bottom strip (or the right
/// half). Pure, so the tests pin the geometry.
pub fn layout_preview(preview: &PreviewLayout, frame: Rect) -> PreviewBoxes {
    let sideways = matches!(preview.aim, AimPlacement::RightHalf);
    let aim = preview.aim_cards();
    let flow_groups: Vec<usize> = preview
        .groups
        .iter()
        .enumerate()
        .filter(|(_, g)| !g.is_aim)
        .map(|(i, _)| i)
        .collect();
    let aim_group = preview.groups.iter().position(|g| g.is_aim);

    // The flow area: the whole frame, or the left half when sideways with
    // an aim pad.
    let pad = 10.0;
    let flow_area = if sideways && aim.is_some() {
        Rect::from_two_pos(
            frame.min,
            Pos2::new(frame.center().x - pad / 2.0, frame.max.y),
        )
    } else {
        Rect::from_two_pos(
            frame.min + Vec2::new(pad, pad),
            frame.max - Vec2::new(pad, pad),
        )
    };
    // The aim strip: the bottom band upright, the right half sideways.
    let aim_area = match (&preview.aim, aim.is_some(), sideways) {
        (AimPlacement::BottomStrip, true, false) => {
            let h = (frame.height() * 0.34).min(flow_area.height() * 0.5);
            Rect::from_two_pos(
                Pos2::new(flow_area.left(), flow_area.max.y - h),
                Pos2::new(flow_area.right(), flow_area.max.y),
            )
        }
        (AimPlacement::RightHalf, true, true) => Rect::from_two_pos(
            Pos2::new(frame.center().x + pad / 2.0, flow_area.top()),
            Pos2::new(frame.right() - pad, frame.bottom() - pad),
        ),
        _ => Rect::ZERO,
    };
    // Upright: the flow stops above the aim strip.
    let flow_area = if matches!(preview.aim, AimPlacement::BottomStrip) && aim.is_some() {
        Rect::from_two_pos(
            flow_area.min,
            Pos2::new(flow_area.right(), aim_area.top() - 4.0),
        )
    } else {
        flow_area
    };

    // The flow groups: rows packed, band heights by row count.
    let mut bands = Vec::new();
    let mut flow_cards = Vec::new();
    let rows_per_group: Vec<Vec<Vec<usize>>> = flow_groups
        .iter()
        .map(|&g| pack_rows(&preview.groups[g].cards))
        .collect();
    let total_rows: usize = rows_per_group.iter().map(|r| r.len()).sum();
    let gap = 6.0;
    let head_h = 14.0;
    let avail_h = (flow_area.height()
        - gap * flow_groups.len().max(1) as f32
        - head_h * flow_groups.len() as f32)
        .max(0.0);
    let row_h = if total_rows == 0 {
        0.0
    } else {
        (avail_h / total_rows as f32).max(MIN_ROW_H)
    };
    let col_w = flow_area.width() / COLS as f32;
    let mut y = flow_area.top();
    for (bi, &g) in flow_groups.iter().enumerate() {
        let rows = &rows_per_group[bi];
        let band_h = rows.len() as f32 * row_h;
        let band = Rect::from_two_pos(
            Pos2::new(flow_area.left(), y),
            Pos2::new(flow_area.right(), y + head_h + band_h),
        );
        y += band_h + gap + head_h;
        bands.push(Band {
            group: g,
            rect: band,
        });
        // The cards within the band.
        let mut row_y = band.top() + head_h;
        for row in rows {
            // The row always fills the band's width: the card spans scale so
            // the row's units add up to the whole grid, so no row ever shows
            // an empty cell (a full 4-unit row is untouched, the mockup's).
            let sum: usize = row
                .iter()
                .map(|&i| col_span(preview.groups[g].cards[i].size).min(COLS))
                .sum();
            let factor = if sum == 0 {
                1.0
            } else {
                COLS as f32 / sum as f32
            };
            let mut x = band.left();
            for &i in row {
                let card = &preview.groups[g].cards[i];
                let span = col_span(card.size).min(COLS) as f32 * factor;
                let r = Rect::from_two_pos(
                    Pos2::new(x + 1.0, row_y + 1.0),
                    Pos2::new(x + span * col_w - 1.0, row_y + row_h - 1.0),
                );
                flow_cards.push(PlacedCard {
                    action: card.action.clone(),
                    card: card.clone(),
                    rect: r,
                });
                x += span * col_w;
            }
            row_y += row_h;
        }
    }

    // The aim pad: five cells in a 3x3 grid (top, left, middle, right,
    // bottom), the extras left in the flow order below.
    let mut aim_cells = Vec::new();
    let has_aim = aim.is_some() && aim_group.is_some();
    if has_aim {
        let g = aim_group.expect("checked");
        let cw = aim_area.width() / 3.0;
        let ch = aim_area.height() / 3.0;
        let cell_rect = |cell: usize| -> Rect {
            let (col, row) = match cell {
                0 => (1, 0),
                1 => (0, 1),
                2 => (1, 1),
                3 => (2, 1),
                _ => (1, 2),
            };
            Rect::from_two_pos(
                Pos2::new(
                    aim_area.left() + col as f32 * cw + 1.0,
                    aim_area.top() + row as f32 * ch + 1.0,
                ),
                Pos2::new(
                    aim_area.left() + (col as f32 + 1.0) * cw - 1.0,
                    aim_area.top() + (row as f32 + 1.0) * ch - 1.0,
                ),
            )
        };
        let cards = &preview.groups[g].cards;
        let mut taken = [false; 5];
        for card in cards {
            let cell = dpad_cell(&card.action);
            if taken[cell] {
                continue;
            }
            taken[cell] = true;
            aim_cells.push(PlacedCard {
                action: card.action.clone(),
                card: card.clone(),
                rect: cell_rect(cell),
            });
        }
    }

    // The flow content's own bottom: where the last band ended, before the
    // gap and header the loop moved past it.
    let flow_bottom = if flow_groups.is_empty() {
        flow_area.top()
    } else {
        y - gap
    };
    let flow_overflow = (flow_bottom - flow_area.top() - flow_area.height()).max(0.0);

    PreviewBoxes {
        bands,
        flow_cards,
        aim_cells,
        flow_area,
        flow_overflow,
    }
}

/// One settings row in the mockup's style: label at the left, an
/// iOS-style switch at the right (accent track when on, card track with a
/// border when off, the theme's text colour as the knob). Returns whether
/// the user flipped the switch; the caller writes the new value.
pub fn switch_row(ui: &mut egui::Ui, label: &str, on: bool, palette: &theme::Palette) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.label(label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // The phone mockup's 47x28 switch, scaled to the column.
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(40.0, 22.0), egui::Sense::click());
            let track = if on { palette.accent } else { palette.card };
            ui.painter().rect_filled(rect, 11.0, track);
            if !on {
                ui.painter().rect_stroke(
                    rect,
                    11.0,
                    egui::Stroke::new(1.0_f32, palette.border),
                    egui::StrokeKind::Middle,
                );
            }
            let cx = if on {
                rect.right() - 11.0
            } else {
                rect.left() + 11.0
            };
            ui.painter()
                .circle_filled(egui::pos2(cx, rect.center().y), 9.0, palette.strong);
            clicked = response.clicked();
        });
    });
    clicked
}

/// Draw one card: the frame, the glyph tinted by its colour, the label, the
/// tags and the marks.
fn draw_card(
    ui: &egui::Ui,
    painter: &egui::Painter,
    textures: &mut std::collections::HashMap<String, Option<egui::TextureHandle>>,
    palette: &theme::Palette,
    rect: Rect,
    card: &ResolvedCard,
    selected: bool,
) {
    let fill = if selected {
        palette.hover
    } else {
        palette.card
    };
    painter.add(egui::Shape::rect_filled(rect, 10.0, fill));
    let stroke = if selected {
        egui::Stroke::new(2.0_f32, palette.accent)
    } else {
        egui::Stroke::new(1.0_f32, palette.border)
    };
    painter.add(egui::Shape::rect_stroke(
        rect,
        10.0,
        stroke,
        egui::StrokeKind::Middle,
    ));
    let tint = glyphs::tint(card.color, palette);
    let icon_size = rect.height().min(26.0);
    let label_space = if card.show_label { 12.0 } else { 0.0 };
    let glyph_rect = Rect::from_center_size(
        rect.center() - Vec2::new(0.0, label_space / 2.0),
        Vec2::splat(icon_size),
    );
    // The user's own icons come from the folder; a name this build cannot
    // draw falls back to the glyph letter.
    let custom = !crate::remote::defs::ICONS.contains(&card.icon.as_str());
    let texture = if custom {
        textures
            .entry(card.icon.clone())
            .or_insert_with(|| {
                let bytes = crate::remote::icons::load_icon(&card.icon)?;
                let rgba = image::load_from_memory(&bytes).ok()?.to_rgba8();
                Some(ui.ctx().load_texture(
                    format!("remote_editor_icon/{}", card.icon),
                    egui::ColorImage::from_rgba_unmultiplied(
                        [rgba.width() as usize, rgba.height() as usize],
                        rgba.as_raw(),
                    ),
                    egui::TextureOptions::LINEAR,
                ))
            })
            .as_ref()
    } else {
        None
    };
    match texture {
        Some(texture) => {
            painter.image(
                texture.id(),
                glyph_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                tint,
            );
        }
        None => glyphs::glyph(painter, &card.icon, tint, icon_size, glyph_rect),
    }
    if card.show_label {
        // The label never runs past its card: at preview scales the card can
        // be narrower than the word, and the galley is truncated to the
        // card with an ellipsis rather than painted over the neighbour.
        let mut label = card.label.clone();
        let mut g = ui.painter().layout_no_wrap(
            label.clone(),
            egui::FontId::proportional(10.0),
            theme::measure_text(),
        );
        let max_w = (rect.width() - 4.0).max(8.0);
        while g.size().x > max_w && label.chars().count() > 1 {
            label.pop();
            g = ui.painter().layout_no_wrap(
                format!("{label}…"),
                egui::FontId::proportional(10.0),
                theme::measure_text(),
            );
        }
        if g.size().x > max_w {
            label = format!("{}…", label.chars().next().unwrap_or(' '));
        }
        painter.text(
            Pos2::new(rect.center().x, rect.bottom() - 9.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(10.0),
            palette.strong,
        );
    }
    if !matches!(card.hold, crate::remote::cards::HoldMode::Off) {
        painter.text(
            Pos2::new(rect.right() - 4.0, rect.top() + 7.0),
            egui::Align2::RIGHT_TOP,
            "HOLD",
            egui::FontId::proportional(8.0),
            palette.muted,
        );
    }
    if card.double_tap.is_some() {
        painter.text(
            Pos2::new(rect.right() - 4.0, rect.top() + 15.0),
            egui::Align2::RIGHT_TOP,
            "x2",
            egui::FontId::proportional(8.0),
            palette.muted,
        );
    }
    if card.changed {
        painter.add(egui::Shape::circle_filled(
            Pos2::new(rect.left() + 7.0, rect.top() + 7.0),
            3.0,
            palette.warning,
        ));
    }
    if selected {
        // The corner handle the resize drag starts from.
        let corner = Pos2::new(rect.right() - 3.0, rect.bottom() - 3.0);
        let stroke = egui::Stroke::new(2.0_f32, palette.muted);
        painter.add(egui::Shape::line_segment(
            [Pos2::new(corner.x - 8.0, corner.y), corner],
            stroke,
        ));
        painter.add(egui::Shape::line_segment(
            [corner, Pos2::new(corner.x, corner.y - 8.0)],
            stroke,
        ));
    }
}

/// Clicks select, drags reorder, corner drags resize. `flow_scroll` is how
/// far the flow content is lifted: the pointer and the flow cards' drawn
/// rects live in different spaces, the cards' in the content's.
fn handle_drags(
    ui: &egui::Ui,
    state: &mut RemoteEditor,
    space: &PreviewSpace,
    preview: &PreviewLayout,
    selection: &Selection,
    settings: &RemoteSettings,
    slot: DeviceSlot,
) {
    let screen_pointer = ui.ctx().pointer_interact_pos().unwrap_or(Pos2::ZERO);
    let pointer = screen_pointer + Vec2::new(0.0, space.scroll);
    let released = ui.input(|i| i.pointer.primary_released());
    if let Some(Drag::Move { pos, .. }) = &mut state.drag {
        *pos = pointer;
    }
    if let Some(Drag::Resize { current, .. }) = &mut state.drag {
        *current = pointer;
    }
    let off = Vec2::new(0.0, space.scroll);
    // Each card with the area it may be hit in: the flow cards only inside
    // the flow area (the clip they are drawn in), the aim cells anywhere.
    let placed: Vec<(String, Rect, Rect)> = space
        .boxes
        .flow_cards
        .iter()
        .map(|c| {
            (
                c.action.clone(),
                Rect::from_min_max(c.rect.min - off, c.rect.max - off),
                space.boxes.flow_area,
            )
        })
        .chain(
            space
                .boxes
                .aim_cells
                .iter()
                .map(|c| (c.action.clone(), c.rect, Rect::EVERYTHING)),
        )
        .collect();
    for (action, rect, area) in placed {
        let id = egui::Id::new("remote_card").with(action.as_str());
        let corner = Rect::from_min_size(
            Pos2::new(rect.right() - 12.0, rect.bottom() - 12.0),
            Vec2::splat(12.0),
        )
        .intersect(area);
        let visible = rect.intersect(area);
        if visible.width() <= 0.0 || visible.height() <= 0.0 {
            continue;
        }
        let body = ui.interact(visible, id, egui::Sense::click_and_drag());
        if body.clicked() {
            state.card = Some(action.clone());
        }
        let corner_drag_started = corner.width() > 0.0
            && corner.height() > 0.0
            && ui
                .interact(corner, id.with("corner"), egui::Sense::drag())
                .drag_started();
        if corner_drag_started {
            state.drag = Some(Drag::Resize {
                action: action.clone(),
                start: pointer,
                current: pointer,
            });
        } else if body.drag_started() {
            state.drag = Some(Drag::Move {
                action: action.clone(),
                pos: pointer,
            });
        }
    }
    // The drag in flight finishes when the pointer is released: the move
    // drops where the pointer is, the resize steps the size by the drag's
    // diagonal.
    let Some(drag) = state.drag.take() else {
        return;
    };
    if !released {
        state.drag = Some(drag);
        return;
    }
    let layout = selection.id(settings);
    let custom = matches!(selection, Selection::Custom(_));
    let version_slot = if custom { Some(slot) } else { None };
    match drag {
        Drag::Move { action, .. } => {
            if let Some(to) = drop_target(space.boxes, preview, screen_pointer, space.scroll) {
                state.push_op(RemoteOp::MoveCard {
                    layout,
                    slot: version_slot,
                    action,
                    to,
                });
            }
        }
        Drag::Resize {
            action,
            start,
            current,
        } => {
            let diagonal = (current.x - start.x) + (current.y - start.y);
            let step = if diagonal > 8.0 {
                1
            } else if diagonal < -8.0 {
                -1
            } else {
                0
            };
            if step != 0 {
                if let Some(size) = step_size(preview, &action, step) {
                    // A custom layout sizes per version: the resize lands in
                    // the previewed version's placement.
                    state.push_op(RemoteOp::SetCard {
                        layout,
                        action,
                        patch: CardPatch {
                            size: Some(size),
                            ..Default::default()
                        },
                        slot: version_slot,
                    });
                }
            }
        }
    }
}

/// Step one card's size up or down through the three sizes.
pub fn step_size(preview: &PreviewLayout, action: &str, step: i32) -> Option<CardSize> {
    let order = [CardSize::Small, CardSize::Wide, CardSize::Large];
    let current = preview
        .groups
        .iter()
        .flat_map(|g| g.cards.iter())
        .find(|c| c.action == action)?
        .size;
    let at = order.iter().position(|s| *s == current)? as i32;
    order.get((at + step).clamp(0, 2) as usize).copied()
}

/// Where a dropped card lands: the full-list index under the pointer (the
/// group band it is over, then the place within that group by position).
/// `pointer` is in screen space; the flow content is lifted by `scroll`, so
/// the flow tests use the pointer moved into the content's space.
pub fn drop_target(
    boxes: &PreviewBoxes,
    preview: &PreviewLayout,
    pointer: Pos2,
    scroll: f32,
) -> Option<usize> {
    // The aim pad: dropping on a cell puts the card at the pad's end.
    let aim_group = preview.groups.iter().position(|g| g.is_aim);
    if let (Some(aim), Some(g)) = (preview.aim_cards(), aim_group) {
        let on_pad = boxes
            .aim_cells
            .iter()
            .any(|cell| cell.rect.contains(pointer));
        if on_pad {
            let offset: usize = preview.groups[..g].iter().map(|gr| gr.cards.len()).sum();
            return Some(offset + aim.len());
        }
    }
    if !boxes.flow_area.contains(pointer) {
        return None;
    }
    let pointer = pointer + Vec2::new(0.0, scroll);
    for band in &boxes.bands {
        if !band.rect.contains(pointer) {
            continue;
        }
        let g = band.group;
        let offset: usize = preview.groups[..g].iter().map(|gr| gr.cards.len()).sum();
        // The place within the group, in reading order: the cards in the rows
        // above the pointer, and those left of it in its own row, come first.
        let mut idx = 0;
        for cell in boxes.flow_cards.iter().filter(|c| {
            preview.groups[g]
                .cards
                .iter()
                .any(|card| card.action == c.action)
        }) {
            let row_above = cell.rect.bottom() <= pointer.y;
            let same_row = cell.rect.top() <= pointer.y && pointer.y < cell.rect.bottom();
            if row_above || (same_row && cell.rect.center().x < pointer.x) {
                idx += 1;
            }
        }
        return Some(offset + idx.min(preview.groups[g].cards.len()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_keeps_the_devices_proportions() {
        for slot in [
            DeviceSlot::PhonePortrait,
            DeviceSlot::PhoneLandscape,
            DeviceSlot::TabletPortrait,
            DeviceSlot::TabletLandscape,
        ] {
            let (w, h) = frame_aspect(slot);
            assert!(w > 0.0 && h > 0.0);
        }
        // Upright is taller than wide, sideways wider than tall.
        assert!(
            frame_aspect(DeviceSlot::PhonePortrait).1 > frame_aspect(DeviceSlot::PhonePortrait).0
        );
        assert!(
            frame_aspect(DeviceSlot::PhoneLandscape).0 > frame_aspect(DeviceSlot::PhoneLandscape).1
        );
    }

    #[test]
    fn a_short_surface_keeps_readable_rows_and_offers_scroll() {
        // The built-in layout's cards in a frame too short for them.
        let settings = RemoteSettings::default();
        let def = crate::remote::defs::gspro();
        let slot = DeviceSlot::PhonePortrait;
        let preview = PreviewLayout::from_resolved(settings.resolve_active(def, slot), def, slot);
        let (aw, ah) = frame_aspect(slot);
        let boxes = layout_preview(
            &preview,
            Rect::from_center_size(Pos2::ZERO, Vec2::new(aw, 300.0)),
        );
        assert!(
            boxes.flow_overflow > 0.0,
            "a short surface must offer scroll, not squeeze"
        );
        for card in &boxes.flow_cards {
            assert!(
                card.rect.height() >= MIN_ROW_H - 2.5,
                "the card row squeezed below the readable floor: {}",
                card.rect.height()
            );
        }
        // A tall frame scales the rows to fit and offers nothing to scroll.
        let boxes = layout_preview(
            &preview,
            Rect::from_center_size(Pos2::ZERO, Vec2::new(aw, ah * 2.5)),
        );
        assert_eq!(boxes.flow_overflow, 0.0, "a fitting surface keeps scaling");
        for card in &boxes.flow_cards {
            assert!(card.rect.height() > MIN_ROW_H - 2.5);
        }
    }

    #[test]
    fn packing_wraps_when_a_card_does_not_fit() {
        let card = |size: CardSize| ResolvedCard {
            action: "x".into(),
            group: "g".into(),
            label: String::new(),
            icon: String::new(),
            show_label: true,
            size,
            color: CardColor::None,
            key: None,
            double_tap: None,
            hold: crate::remote::cards::HoldMode::Off,
            changed: false,
        };
        let cards = vec![card(CardSize::Small); 4];
        assert_eq!(pack_rows(&cards), vec![vec![0, 1, 2, 3]]);
        let cards = vec![
            card(CardSize::Small),
            card(CardSize::Wide),
            card(CardSize::Wide),
        ];
        // Small(1) + Wide(2) = 3; the second Wide(2) does not fit: a new row.
        assert_eq!(pack_rows(&cards), vec![vec![0, 1], vec![2]]);
        let cards: Vec<ResolvedCard> = Vec::new();
        assert!(pack_rows(&cards).is_empty());
    }

    #[test]
    fn the_dpad_cells_follow_the_direction_words() {
        assert_eq!(dpad_cell("aim_up"), 0);
        assert_eq!(dpad_cell("aim_forward"), 0);
        assert_eq!(dpad_cell("aim_left"), 1);
        assert_eq!(dpad_cell("aim_reset"), 2);
        assert_eq!(dpad_cell("aim_point"), 2);
        assert_eq!(dpad_cell("aim_right"), 3);
        assert_eq!(dpad_cell("aim_down"), 4);
        assert_eq!(dpad_cell("aim_back"), 4);
    }

    #[test]
    fn the_active_check_matches_the_stored_full_builtin_id() {
        // The rows and "Use as active layout" name the full built-in id;
        // after the pick, exactly that row is the active one.
        let mut settings = RemoteSettings::default();
        let general = Selection::Builtin {
            template: Template::General,
        };
        let putting = Selection::Builtin {
            template: Template::Putting,
        };
        assert!(!general.is_active(&settings), "nothing is active at first");
        settings.active_layout = "general".to_string();
        assert!(general.is_active(&settings));
        assert!(!putting.is_active(&settings));
        // An older file's `general/gspro` names the same template.
        settings.active_layout = "general/gspro".to_string();
        assert!(general.is_active(&settings));
        // A custom layout matches its own id.
        let custom = Selection::Custom("cl-x".to_string());
        assert!(!custom.is_active(&settings));
        settings.active_layout = "cl-x".to_string();
        assert!(custom.is_active(&settings));
        assert!(!general.is_active(&settings));
    }

    #[test]
    fn the_preview_follows_the_selection_not_the_active_layout() {
        use crate::remote::settings::{CardPlacement, CustomLayout, LayoutVersion};
        let mut settings = RemoteSettings::default();
        let def = crate::remote::defs::gspro();
        // A custom layout whose stored version carries a single, distinct card.
        let layout = CustomLayout {
            id: "cl-x".to_string(),
            name: "mine".to_string(),
            from: "general/gspro".to_string(),
            cards: Vec::new(),
            versions: vec![LayoutVersion {
                slot: DeviceSlot::PhonePortrait,
                cards: vec![CardPlacement {
                    action: "mulligan".to_string(),
                    size: CardSize::Small,
                }],
            }],
        };
        settings.custom_layouts.push(layout);
        // The active layout is the gspro built-in, not the custom selection.
        settings.active_layout = "general/gspro".to_string();

        let selected = Selection::Custom("cl-x".to_string());
        let resolved = selected.resolve(&settings, def, DeviceSlot::PhonePortrait);
        let actions: Vec<&str> = resolved.cards.iter().map(|c| c.action.as_str()).collect();
        assert_eq!(
            actions,
            ["mulligan"],
            "the editor previews the selected layout"
        );

        // The active layout (what the phone shows) is still the full built-in.
        let active = settings.resolve_active(def, DeviceSlot::PhonePortrait);
        assert!(active.cards.len() > 1, "the active built-in is untouched");
    }

    #[test]
    fn the_layout_puts_the_aim_pad_where_the_version_says() {
        let settings = RemoteSettings::default();
        let def = crate::remote::defs::gspro();
        let frame = Rect::from_center_size(Pos2::new(200.0, 400.0), Vec2::new(390.0, 844.0));
        let upright = preview::preview(&settings, def, DeviceSlot::PhonePortrait);
        let boxes = layout_preview(&upright, frame);
        assert!(!boxes.aim_cells.is_empty());
        for cell in &boxes.aim_cells {
            assert!(
                cell.rect.bottom() > frame.center().y,
                "upright aim sits at the bottom"
            );
        }
        // At the phone's own size the built-in's rows floor at the readable
        // height: the flow scrolls instead of squeezing above the aim pad.
        assert!(boxes.flow_overflow > 0.0, "the phone's own frame scrolls");
        let tall = Rect::from_center_size(Pos2::new(200.0, 800.0), Vec2::new(390.0, 1600.0));
        let boxes = layout_preview(&upright, tall);
        for band in &boxes.bands {
            assert!(band.rect.bottom() <= boxes.aim_cells[0].rect.top() + 6.0);
        }
        let sideways = preview::preview(&settings, def, DeviceSlot::PhoneLandscape);
        let sframe = Rect::from_center_size(Pos2::new(400.0, 200.0), Vec2::new(844.0, 390.0));
        let boxes = layout_preview(&sideways, sframe);
        for cell in &boxes.aim_cells {
            assert!(
                cell.rect.left() >= sframe.center().x,
                "sideways aim sits on the right"
            );
        }
        for band in &boxes.bands {
            assert!(band.rect.right() <= sframe.center().x + 6.0);
        }
        // Every card of the layout is placed exactly once.
        let placed = boxes.flow_cards.len() + boxes.aim_cells.len();
        let total: usize = upright.groups.iter().map(|g| g.cards.len()).sum();
        assert_eq!(placed, total);
    }

    #[test]
    fn a_layout_without_an_aim_pad_fills_the_frame() {
        // Hiding every aim action leaves no aim group at all.
        let mut settings = RemoteSettings::default();
        settings.overrides.insert(
            "general".to_string(),
            crate::remote::settings::BuiltinOverride {
                hidden: vec![
                    "aim_left".to_string(),
                    "aim_right".to_string(),
                    "aim_up".to_string(),
                    "aim_down".to_string(),
                    "aim_reset".to_string(),
                ],
                ..Default::default()
            },
        );
        let def = crate::remote::defs::gspro();
        let frame = Rect::from_center_size(Pos2::new(200.0, 400.0), Vec2::new(390.0, 844.0));
        let p = preview::preview(&settings, def, DeviceSlot::PhonePortrait);
        let boxes = layout_preview(&p, frame);
        assert!(boxes.aim_cells.is_empty());
        let placed = boxes.flow_cards.len();
        let total: usize = p.groups.iter().map(|g| g.cards.len()).sum();
        assert_eq!(placed, total);
    }

    #[test]
    fn the_last_row_is_inside_the_flow_area_and_drops_follow_reading_order() {
        let settings = RemoteSettings::default();
        let def = crate::remote::defs::gspro();
        let slot = DeviceSlot::PhonePortrait;
        let preview = PreviewLayout::from_resolved(settings.resolve_active(def, slot), def, slot);
        let (aw, ah) = frame_aspect(slot);
        let frame = Rect::from_center_size(Pos2::ZERO, Vec2::new(aw, ah));
        let boxes = layout_preview(&preview, frame);
        // Every flow card sits inside its band and, with no overflow, the
        // flow area; the content's bottom is the last card's bottom.
        for band in &boxes.bands {
            for c in boxes.flow_cards.iter().filter(|c| {
                preview.groups[band.group]
                    .cards
                    .iter()
                    .any(|k| k.action == c.action)
            }) {
                assert!(c.rect.bottom() <= band.rect.bottom() + 0.01);
            }
        }
        let last = boxes
            .flow_cards
            .iter()
            .map(|c| c.rect.bottom())
            .fold(f32::MIN, f32::max);
        assert!(boxes.flow_overflow > 0.0 || last <= boxes.flow_area.bottom() + 0.01);
        // A pointer in the second row of the first group lands after every
        // card of the first row, wherever its x is.
        let first = &preview.groups[boxes.bands[0].group];
        let rows = pack_rows(&first.cards);
        if rows.len() > 1 {
            let cell = boxes
                .flow_cards
                .iter()
                .find(|c| c.action == first.cards[rows[1][0]].action)
                .unwrap();
            let p = Pos2::new(boxes.flow_area.left() + 1.0, cell.rect.center().y);
            let to = drop_target(&boxes, &preview, p, 0.0).unwrap();
            let offset: usize = preview.groups[..boxes.bands[0].group]
                .iter()
                .map(|g| g.cards.len())
                .sum();
            assert_eq!(to, offset + rows[0].len());
        }
    }
}
