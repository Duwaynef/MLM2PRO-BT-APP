//! The card inspector: the right column of the editor. One card's key,
//! icon, label, looks and behaviour, each change a typed operation on the
//! settings; the key and icon pickers open over the panel.

use eframe::egui::{self, Pos2, Rect, Vec2};

use crate::remote::cards::{
    CardColor, CardSize, DoubleTap, HoldMode, ResolvedCard, DEFAULT_DOUBLE_TAP_INTERVAL_MS,
    DEFAULT_HOLD_DELAY_MS,
};
use crate::remote::defs::ICONS;
use crate::remote::keys::{KeyCombo, KeyTok, Mod};
use crate::remote::ops::{CardPatch, RemoteOp};
use crate::remote::preview::PreviewLayout;
use crate::remote::settings::{DeviceSlot, RemoteSettings};
use crate::ui::theme;

use super::glyphs;
use super::{switch_row, KeyField, Picker, RemoteEditor, Selection};

/// The pickers' fixed width, so a long key list cannot widen the window.
const PICKER_W: f32 = 300.0;

/// Draw the inspector column. `slot` is the previewed version the card is
/// edited in (a custom layout sizes per version).
#[allow(clippy::too_many_arguments)]
pub fn show(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    state: &mut RemoteEditor,
    settings: &RemoteSettings,
    selection: &Selection,
    def: &'static crate::remote::defs::SimDef,
    preview: &PreviewLayout,
    slot: DeviceSlot,
) {
    let palette = theme::Palette::of(ctx);
    let panel = ui.max_rect();
    let Some(card) = selected_card(preview, state.card.as_deref()) else {
        ui.add_space(8.0);
        ui.weak("Pick a card in the preview to edit its key, icon and behaviour.");
        return;
    };
    let layout = selection.id(settings);
    let action = card.action.clone();

    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.strong(card.label.clone());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(egui::Button::new("Reset card").small())
                .on_hover_text("Back to the definition's key, icon and looks.")
                .clicked()
            {
                state.push_op(RemoteOp::ResetCard {
                    layout: layout.clone(),
                    action: action.clone(),
                });
            }
        });
    });
    // Reset (or delete) the whole layout.
    ui.horizontal(|ui| match selection {
        Selection::Builtin { .. } => {
            if ui
                .add(egui::Button::new("Reset layout").small())
                .on_hover_text("Drop every stored change of this built-in.")
                .clicked()
            {
                state.push_op(RemoteOp::ResetLayout {
                    layout: layout.clone(),
                });
            }
        }
        Selection::Custom(id) => {
            if ui
                .add(egui::Button::new("Delete layout").small())
                .on_hover_text("Delete this layout and its changes.")
                .clicked()
            {
                state.push_op(RemoteOp::DeleteLayout { id: id.clone() });
            }
        }
    });
    ui.add_space(4.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Key: the card's own, with the definition's as the fallback.
            let default = crate::remote::preview::default_key(def, &action);
            ui.horizontal(|ui| {
                ui.label("Key");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let spec = card.key.as_ref().map(|k| k.spec()).unwrap_or_else(|| "—".into());
                    if ui
                        .add(egui::Button::new(spec).small())
                        .on_hover_text("Choose the key this card sends.")
                        .clicked()
                    {
                        state.picker = Some(Picker::Key(KeyField::CardKey, default_mods(card.key)));
                    }
                });
            });
            if let (Some(current), Some(default)) = (card.key, default) {
                if current != default {
                    ui.horizontal(|ui| {
                        ui.weak(format!("Default is {} · ", default.spec()));
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Use default").color(palette.accent),
                                )
                                .frame(false)
                                .small(),
                            )
                            .clicked()
                        {
                            state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                                key: Some(None),
                                ..Default::default()
                            }));
                        }
                    });
                }
            }
            // Icon: built-in names and the user's own.
            ui.horizontal(|ui| {
                ui.label("Icon");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(format!(" {} ", card.icon)).small())
                        .on_hover_text("Choose the icon.")
                        .clicked()
                    {
                        state.picker = Some(Picker::Icon);
                        state.user_icons = None;
                    }
                });
            });
            // Label: the definition's word, shown as the phone shows it.
            ui.horizontal(|ui| {
                ui.label("Label");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(card.label.clone());
                });
            });
            // Show label.
            let show_label = card.show_label;
            if switch_row(ui, "Show label", show_label, &palette) {
                state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                    show_label: Some(!show_label),
                    ..Default::default()
                }));
            }
            // Size.
            ui.horizontal(|ui| {
                ui.label("Size");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Right-to-left adds the right-most first: Large, Wide,
                    // Small read left-to-right like the mockup.
                    for size in [CardSize::Large, CardSize::Wide, CardSize::Small] {
                        if ui
                            .selectable_label(card.size == size, size.name())
                            .clicked()
                            && card.size != size
                        {
                            state.push_op(size_patch(
                                layout.clone(),
                                action.clone(),
                                size,
                                selection,
                                slot,
                            ));
                        }
                    }
                });
            });
            // Colour: the theme's tokens only.
            ui.horizontal(|ui| {
                ui.label("Color");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for color in CardColor::ALL.iter().rev().copied() {
                        let tint = glyphs::tint(color, &palette);
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
                        ui.painter().circle_filled(rect.center(), 8.0, tint);
                        if card.color == color {
                            ui.painter()
                                .circle_stroke(rect.center(), 9.5, egui::Stroke::new(2.0_f32, palette.text));
                        }
                        if response.clicked() && card.color != color {
                            state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                                color: Some(color),
                                ..Default::default()
                            }));
                        }
                    }
                });
            });
            ui.add_space(6.0);
            // Double tap.
            let double_on = card.double_tap.is_some();
            if switch_row(ui, "Double tap", double_on, &palette) {
                let value = if double_on {
                    Some(None)
                } else {
                    Some(Some(DoubleTap { interval_ms: DEFAULT_DOUBLE_TAP_INTERVAL_MS }))
                };
                state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                    double_tap: value,
                    ..Default::default()
                }));
            }
            if let Some(dt) = card.double_tap {
                let mut ms = dt.interval_ms as f32;
                if ui
                    .add(
                        egui::DragValue::new(&mut ms)
                            .range(50.0..=2000.0)
                            .suffix(" ms")
                            .speed(10.0),
                    )
                    .on_hover_text("Time between the two taps")
                    .changed()
                {
                    state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                        double_tap: Some(Some(DoubleTap { interval_ms: ms as u64 })),
                        ..Default::default()
                    }));
                }
                ui.weak(format!(
                    "A single tap on this card now waits {} ms to see if a second tap follows.",
                    dt.interval_ms
                ));
            }
            ui.add_space(6.0);
            // Hold.
            let hold = card.hold;
            let hold_on = !matches!(hold, HoldMode::Off);
            if switch_row(ui, "Hold", hold_on, &palette) {
                let value = if hold_on { HoldMode::Off } else { HoldMode::KeepDown };
                state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                    hold: Some(value),
                    ..Default::default()
                }));
            }
            if !matches!(hold, HoldMode::Off) {
                ui.horizontal(|ui| {
                    ui.label("When held");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Right-to-left adds the right-most first.
                        let send = matches!(hold, HoldMode::SendAfter { .. });
                        if ui.selectable_label(send, "Send a key").clicked() && !send {
                            let key = KeyCombo::parse("ctrl+m").ok();
                            state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                                hold: Some(HoldMode::SendAfter {
                                    delay_ms: DEFAULT_HOLD_DELAY_MS,
                                    key: key.unwrap_or(KeyCombo::parse("space").expect("space")),
                                }),
                                ..Default::default()
                            }));
                        }
                        let keep = matches!(hold, HoldMode::KeepDown);
                        if ui.selectable_label(keep, "Keep down").clicked() && !keep {
                            state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                                hold: Some(HoldMode::KeepDown),
                                ..Default::default()
                            }));
                        }
                    });
                });
                if let HoldMode::SendAfter { delay_ms, key } = hold {
                    ui.horizontal(|ui| {
                        ui.label("Hold key");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new(key.spec()).small())
                                .on_hover_text("The key a long hold sends.")
                                .clicked()
                            {
                                state.picker = Some(Picker::Key(KeyField::HoldKey, default_mods(Some(key))));
                            }
                        });
                    });
                    let mut ms = delay_ms as f32;
                    if ui
                        .add(
                            egui::DragValue::new(&mut ms)
                                .range(50.0..=5000.0)
                                .suffix(" ms")
                                .speed(10.0),
                        )
                        .on_hover_text("How long the hold lasts before the key goes")
                        .changed()
                    {
                        state.push_op(patch(layout.clone(), action.clone(), CardPatch {
                            hold: Some(HoldMode::SendAfter {
                                delay_ms: ms as u64,
                                key,
                            }),
                            ..Default::default()
                        }));
                    }
                    ui.weak(format!(
                        "After {} ms held the remote sends {} once; a quick release taps the card's own key.",
                        delay_ms,
                        key.spec()
                    ));
                }
            } else if !double_on {
                ui.weak(
                    "Double tap and hold are off until you turn them on. Double tap adds a \
                     short delay to single taps.",
                );
            }
        });

    // The pickers, over the panel.
    if let Some(picker) = state.picker.clone() {
        let area_rect = Rect::from_min_size(
            Pos2::new(panel.right() - PICKER_W - 8.0, panel.top() + 40.0),
            Vec2::new(PICKER_W, 420.0),
        );
        egui::Area::new(egui::Id::new("remote_picker"))
            .fixed_pos(area_rect.min)
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                let frame = egui::Frame::default()
                    .fill(palette.panel)
                    .stroke(egui::Stroke::new(1.0_f32, palette.border))
                    .corner_radius(10.0)
                    .inner_margin(10.0);
                frame.show(ui, |ui| {
                    ui.set_width(PICKER_W - 20.0);
                    match picker {
                        Picker::Key(field, _) => {
                            key_picker(ui, state, field, &card, layout);
                        }
                        Picker::Icon => icon_picker(ui, state, &card, layout),
                    }
                });
            });
    }
}

/// The selected card, from the flow or the aim pad.
fn selected_card(preview: &PreviewLayout, action: Option<&str>) -> Option<ResolvedCard> {
    let action = action?;
    preview
        .groups
        .iter()
        .flat_map(|g| g.cards.iter())
        .find(|c| c.action == action)
        .cloned()
}

fn patch(layout: String, action: String, p: CardPatch) -> RemoteOp {
    RemoteOp::SetCard {
        layout,
        action,
        patch: p,
        slot: None,
    }
}

/// A size change: a custom layout carries its sizes per version, so it names
/// the previewed version; a built-in has one list and no slot.
fn size_patch(
    layout: String,
    action: String,
    size: CardSize,
    selection: &Selection,
    slot: DeviceSlot,
) -> RemoteOp {
    RemoteOp::SetCard {
        layout,
        action,
        patch: CardPatch {
            size: Some(size),
            ..Default::default()
        },
        slot: matches!(selection, Selection::Custom(_)).then_some(slot),
    }
}

/// The modifiers of a combo as toggle state.
fn default_mods(key: Option<KeyCombo>) -> [bool; 3] {
    let mut mods = [false; 3];
    if let Some(key) = key {
        for m in key.mod_list() {
            match m {
                Mod::Control => mods[0] = true,
                Mod::Alt => mods[1] = true,
                Mod::Shift => mods[2] = true,
            }
        }
    }
    mods
}

/// Toggle one modifier in the open key picker's own state. The picker
/// redraws from [`RemoteEditor::picker`] every frame, so a toggle that only
/// lived in a local copy was lost on the next frame — the toggles never
/// stuck. They live here, and nowhere else.
fn toggle_picker_mod(state: &mut RemoteEditor, index: usize) {
    if let Some(Picker::Key(_, mods)) = &mut state.picker {
        mods[index] = !mods[index];
    }
}

/// The modifiers the open key picker has toggled (all off when none is open).
fn picker_mods(state: &RemoteEditor) -> [bool; 3] {
    match &state.picker {
        Some(Picker::Key(_, mods)) => *mods,
        _ => [false; 3],
    }
}

/// The key picker: the modifiers, then the allow-listed keys. A key click
/// sends the combination and closes.
fn key_picker(
    ui: &mut egui::Ui,
    state: &mut RemoteEditor,
    field: KeyField,
    card: &ResolvedCard,
    layout: String,
) {
    ui.horizontal(|ui| {
        ui.strong(match field {
            KeyField::CardKey => format!("Key · {}", card.label),
            KeyField::HoldKey => format!("Hold key · {}", card.label),
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(egui::Button::new("✕").small()).clicked() {
                state.picker = None;
            }
        });
    });
    ui.horizontal(|ui| {
        for (i, m) in [Mod::Control, Mod::Alt, Mod::Shift].iter().enumerate() {
            if ui
                .selectable_label(picker_mods(state)[i], m.name())
                .clicked()
            {
                toggle_picker_mod(state, i);
            }
        }
    });
    let chosen: Vec<Mod> = [Mod::Control, Mod::Alt, Mod::Shift]
        .iter()
        .zip(picker_mods(state))
        .filter(|(_, on)| *on)
        .map(|(m, _)| *m)
        .collect();
    ui.add_space(4.0);
    egui::ScrollArea::vertical()
        .max_height(320.0)
        .show(ui, |ui| {
            for (head, keys) in key_groups() {
                ui.weak(head);
                ui.horizontal_wrapped(|ui| {
                    for tok in keys {
                        if ui.add(egui::Button::new(tok.name()).small()).clicked() {
                            if let Ok(combo) = KeyCombo::new(&chosen, *tok) {
                                let op = match field {
                                    KeyField::CardKey => patch(
                                        layout.clone(),
                                        card.action.clone(),
                                        CardPatch {
                                            key: Some(Some(combo)),
                                            ..Default::default()
                                        },
                                    ),
                                    KeyField::HoldKey => {
                                        let delay = match card.hold {
                                            HoldMode::SendAfter { delay_ms, .. } => delay_ms,
                                            _ => DEFAULT_HOLD_DELAY_MS,
                                        };
                                        patch(
                                            layout.clone(),
                                            card.action.clone(),
                                            CardPatch {
                                                hold: Some(HoldMode::SendAfter {
                                                    delay_ms: delay,
                                                    key: combo,
                                                }),
                                                ..Default::default()
                                            },
                                        )
                                    }
                                };
                                state.push_op(op);
                                state.picker = None;
                            }
                        }
                    }
                });
            }
        });
}

/// The icon picker: the built-in names, the user's own, and the folder.
fn icon_picker(ui: &mut egui::Ui, state: &mut RemoteEditor, card: &ResolvedCard, layout: String) {
    ui.horizontal(|ui| {
        ui.strong("Choose icon");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(egui::Button::new("✕").small()).clicked() {
                state.picker = None;
            }
        });
    });
    egui::ScrollArea::vertical()
        .max_height(360.0)
        .show(ui, |ui| {
            ui.weak("Built in");
            ui.horizontal_wrapped(|ui| {
                for name in ICONS {
                    if icon_button(ui, state, card, &layout, name) {
                        return;
                    }
                }
            });
            let user = state
                .user_icons
                .get_or_insert_with(crate::remote::icons::list_icons)
                .clone();
            ui.weak("Your icons");
            ui.horizontal_wrapped(|ui| {
                if user.is_empty() {
                    ui.weak("None yet.");
                }
                for name in &user {
                    if icon_button(ui, state, card, &layout, name) {
                        return;
                    }
                }
            });
            ui.add_space(6.0);
            if ui
                .add(egui::Button::new("Open icons folder").small())
                .on_hover_text("Add PNG or SVG files there; transparent ones follow your theme.")
                .clicked()
            {
                let _ = crate::external::open_path(None, &crate::remote::icons::icons_dir());
            }
            ui.weak(
                "Add PNG or SVG files to the icons folder on the computer. Transparent ones \
                 follow your theme colors.",
            );
        });
}

/// One icon button; `true` once a pick was made (the loop stops).
fn icon_button(
    ui: &mut egui::Ui,
    state: &mut RemoteEditor,
    card: &ResolvedCard,
    layout: &str,
    name: &str,
) -> bool {
    if ui.add(egui::Button::new(name).small()).clicked() {
        state.push_op(patch(
            layout.to_string(),
            card.action.clone(),
            CardPatch {
                icon: Some(Some(name.to_string())),
                ..Default::default()
            },
        ));
        state.picker = None;
        return true;
    }
    false
}

/// The key groups of the picker: letters, digits, the function keys, the
/// navigation keys and the symbols — every name on the allow-list.
fn key_groups() -> [(&'static str, &'static [KeyTok]); 5] {
    [
        ("Letters", KeyTok::letters()),
        ("Digits", KeyTok::digits()),
        ("Function", KeyTok::function()),
        ("Navigation", KeyTok::navigation()),
        ("Symbols", KeyTok::symbols()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picker_groups_partition_the_allow_list() {
        let groups = key_groups();
        let mut seen = Vec::new();
        for (_, keys) in groups {
            for tok in keys.iter() {
                assert!(!seen.contains(tok), "{} twice", tok.name());
                seen.push(*tok);
            }
        }
        assert_eq!(seen.len(), KeyTok::ALL.len());
        for tok in KeyTok::ALL {
            assert!(seen.contains(&tok), "{} missing", tok.name());
        }
    }

    #[test]
    fn a_combo_round_trips_through_its_spec() {
        let combo = KeyCombo::parse("shift+ctrl+f5").unwrap();
        assert_eq!(combo.spec(), "ctrl+shift+f5");
        assert_eq!(KeyCombo::parse(&combo.spec()).unwrap(), combo);
    }

    #[test]
    fn the_key_pickers_modifiers_stick_in_its_own_state() {
        // The picker redraws from `state.picker` every frame: a toggle has
        // to land there, or the next frame drops it (the copy the picker
        // used to edit never stuck).
        let mut state = RemoteEditor {
            picker: Some(Picker::Key(KeyField::CardKey, [true, false, false])),
            ..Default::default()
        };
        assert_eq!(picker_mods(&state), [true, false, false]);
        toggle_picker_mod(&mut state, 1);
        assert_eq!(
            state.picker,
            Some(Picker::Key(KeyField::CardKey, [true, true, false]))
        );
        assert_eq!(picker_mods(&state), [true, true, false]);
        toggle_picker_mod(&mut state, 0);
        toggle_picker_mod(&mut state, 0);
        assert_eq!(picker_mods(&state), [true, true, false]);
        // With no picker open there is nothing to toggle.
        state.picker = None;
        toggle_picker_mod(&mut state, 0);
        assert_eq!(state.picker, None);
        assert_eq!(picker_mods(&state), [false, false, false]);
    }
}
