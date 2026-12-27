//! Typed operations on the remote: the validated changes the web page and
//! the desktop editor call into. Every operation is data — a [`RemoteOp`] —
//! with validation that runs before any change and a clear refusal when it
//! does not. The settings operations apply to a [`RemoteSettings`]; the
//! press/release/tap operations resolve against the connected simulator and
//! run on the engine (see [`crate::remote::RemoteController`]).
//!
//! Validation rules (the limits of the settings section):
//! - names: 1..=32 characters after trimming.
//! - at most [`MAX_CUSTOM_LAYOUTS`] custom layouts.
//! - a new layout clones a built-in that exists (`<template>/<simulator>`).
//! - a card change names a card the layout actually has.
//! - a double-tap interval is at least 50 ms; a hold is valid
//!   ([`HoldMode::is_valid`]).
//! - the active layout is empty (follow the simulator), a template id, or an
//!   existing custom layout id.

use serde::{Deserialize, Deserializer, Serialize};

use super::cards::{CardColor, CardSize, DoubleTap, HoldMode};
use super::defs::{SimDef, Template};
use super::inject::Refusal;
use super::keys::KeyCombo;
use super::settings::{
    CardOverride, CardPlacement, CustomLayout, DeviceSlot, LayoutVersion, RemoteSettings,
    MAX_CUSTOM_LAYOUTS, MAX_LAYOUT_NAME,
};

/// Deserialises one triple-option patch field (`Option<Option<T>>`).
///
/// Plain serde collapses both "field absent" and "field is JSON `null`" to the
/// outer `None`, so the phone's "Use default" / "double-tap off" (`{key:null}`,
/// `{double_tap:null}`) would be indistinguishable from "leave it alone" and
/// silently do nothing. This deserialiser keeps the three states apart: the
/// field-absent case is handled by `#[serde(default)]` (outer `None`, keep the
/// stored value), an explicit `null` becomes `Some(None)` (restore the
/// definition's default) and a value becomes `Some(Some(value))` (set it).
fn triple_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

/// One field of a card change: `None` keeps what is stored.
///
/// `double_tap` is the standard triple-option patch: the outer `None` leaves
/// it alone, `Some(None)` switches double-tap off, `Some(Some(..))` switches
/// it on with that interval.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardPatch {
    /// `Some(None)` restores the definition's key; `Some(Some(_))` sets one.
    #[serde(default, deserialize_with = "triple_option")]
    pub key: Option<Option<KeyCombo>>,
    /// `Some(None)` restores the definition's icon; `Some(Some(_))` sets one.
    #[serde(default, deserialize_with = "triple_option")]
    pub icon: Option<Option<String>>,
    #[serde(default)]
    pub show_label: Option<bool>,
    #[serde(default)]
    pub size: Option<CardSize>,
    #[serde(default)]
    pub color: Option<CardColor>,
    #[serde(default, deserialize_with = "triple_option")]
    pub double_tap: Option<Option<DoubleTap>>,
    #[serde(default)]
    pub hold: Option<HoldMode>,
}

/// One typed operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RemoteOp {
    /// Tap a card (its key, once — or twice for a double-tap card).
    /// `layout` names the built-in or custom layout; `""` is the active one.
    Tap {
        layout: String,
        action: String,
    },
    /// Start a card's hold.
    Press {
        layout: String,
        action: String,
    },
    /// End a card's hold.
    Release {
        layout: String,
        action: String,
    },
    /// A new custom layout cloned from a built-in (`general`).
    NewLayout {
        name: String,
        from: String,
    },
    /// A copy of an existing custom layout.
    CloneLayout {
        source: String,
        name: String,
    },
    RenameLayout {
        id: String,
        name: String,
    },
    DeleteLayout {
        id: String,
    },
    /// Change one card's look/behaviour in a layout. `slot` names the
    /// custom layout's version (device x orientation) a size change applies
    /// to — a custom layout carries its sizes per version, a built-in one
    /// has a single list.
    SetCard {
        layout: String,
        action: String,
        patch: CardPatch,
        /// `None` for a built-in (or an older page): a built-in has one list.
        #[serde(default)]
        slot: Option<DeviceSlot>,
    },
    /// Undo one card's changes (back to the definition's defaults).
    ResetCard {
        layout: String,
        action: String,
    },
    /// Undo every change of a built-in layout. Custom layouts are deleted,
    /// not reset.
    ResetLayout {
        layout: String,
    },
    /// Move a card to another position. Built-ins keep one order; custom
    /// layouts order per version, so they name the `slot`.
    MoveCard {
        layout: String,
        slot: Option<DeviceSlot>,
        action: String,
        to: usize,
    },
    /// Pick the active layout: `""` (follow the simulator), a template id,
    /// or a custom layout id.
    SetActiveLayout {
        layout: String,
    },
}

impl RemoteOp {
    /// The settings operations (everything except the runtime three).
    pub fn is_settings_op(&self) -> bool {
        !matches!(
            self,
            RemoteOp::Tap { .. } | RemoteOp::Press { .. } | RemoteOp::Release { .. }
        )
    }
}

fn bad(reason: impl Into<String>) -> Refusal {
    Refusal::bad(reason)
}

fn valid_name(name: &str) -> Result<String, Refusal> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(bad("The name is empty."));
    }
    if trimmed.chars().count() > MAX_LAYOUT_NAME {
        return Err(bad(format!(
            "The name is longer than {MAX_LAYOUT_NAME} characters."
        )));
    }
    Ok(trimmed.to_string())
}

/// A built-in id names a template: `general` (the one layout set for every
/// simulator) or, as older pages and files wrote it, `<template>/<simulator>`
/// with a known simulator, whose simulator part no longer matters.
fn parse_builtin_id(id: &str) -> Result<Template, Refusal> {
    match id.split_once('/') {
        None => Template::parse(id).ok_or_else(|| bad(format!("\"{id}\" is not a layout id."))),
        Some((template, sim)) => {
            let template = Template::parse(template)
                .ok_or_else(|| bad(format!("\"{template}\" is not a built-in layout.")))?;
            SimDef::by_id(sim)
                .ok_or_else(|| bad(format!("\"{sim}\" is not a known simulator.")))?;
            Ok(template)
        }
    }
}

/// The operation with every built-in layout id in its canonical form (the
/// template id), so the stored overrides have one key per template whatever
/// form the page or an older client sent.
fn canonical(op: &RemoteOp, settings: &RemoteSettings) -> RemoteOp {
    let id = |layout: &String| -> String {
        if settings.custom_layout(layout).is_some() {
            return layout.clone();
        }
        parse_builtin_id(layout)
            .map(RemoteSettings::builtin_id)
            .unwrap_or_else(|_| layout.clone())
    };
    let mut op = op.clone();
    match &mut op {
        RemoteOp::NewLayout { from, .. } => *from = id(from),
        RemoteOp::SetCard { layout, .. }
        | RemoteOp::ResetCard { layout, .. }
        | RemoteOp::ResetLayout { layout }
        | RemoteOp::MoveCard { layout, .. } => *layout = id(layout),
        _ => {}
    }
    op
}

/// Validate a settings operation against the current settings.
pub fn validate(op: &RemoteOp, settings: &RemoteSettings) -> Result<(), Refusal> {
    match op {
        RemoteOp::Tap { .. } | RemoteOp::Press { .. } | RemoteOp::Release { .. } => Ok(()),
        RemoteOp::NewLayout { name, from } => {
            valid_name(name)?;
            parse_builtin_id(from)?;
            if settings.custom_layouts.len() >= MAX_CUSTOM_LAYOUTS {
                return Err(bad(format!(
                    "There are already {MAX_CUSTOM_LAYOUTS} custom layouts; delete one first."
                )));
            }
            Ok(())
        }
        RemoteOp::CloneLayout { source, name } => {
            valid_name(name)?;
            if settings.custom_layout(source).is_none() {
                return Err(bad(format!("\"{source}\" is not a custom layout.")));
            }
            if settings.custom_layouts.len() >= MAX_CUSTOM_LAYOUTS {
                return Err(bad(format!(
                    "There are already {MAX_CUSTOM_LAYOUTS} custom layouts; delete one first."
                )));
            }
            Ok(())
        }
        RemoteOp::RenameLayout { id, name } => {
            if settings.custom_layout(id).is_none() {
                return Err(bad(format!("\"{id}\" is not a custom layout.")));
            }
            valid_name(name)?;
            Ok(())
        }
        RemoteOp::DeleteLayout { id } => {
            if settings.custom_layout(id).is_none() {
                return Err(bad(format!("\"{id}\" is not a custom layout.")));
            }
            Ok(())
        }
        RemoteOp::SetCard {
            layout,
            action,
            patch,
            slot,
        } => {
            validate_target(settings, layout)?;
            validate_card_in(settings, layout, action)?;
            validate_patch(patch)?;
            // A custom layout carries its sizes per version: a size change
            // must name the slot it applies to. A built-in has one list and
            // takes no slot.
            if patch.size.is_some() && settings.custom_layout(layout).is_some() && slot.is_none() {
                return Err(bad("A custom layout sizes per version; name the slot."));
            }
            if slot.is_some() && settings.custom_layout(layout).is_none() {
                return Err(bad(
                    "A built-in layout has one list; the slot is for custom layouts.",
                ));
            }
            Ok(())
        }
        RemoteOp::ResetCard { layout, action } => {
            validate_target(settings, layout)?;
            validate_card_in(settings, layout, action)?;
            Ok(())
        }
        RemoteOp::ResetLayout { layout } => {
            parse_builtin_id(layout)?;
            if settings.custom_layout(layout).is_some() {
                return Err(bad(
                    "A custom layout is deleted, not reset. Use delete for it.",
                ));
            }
            Ok(())
        }
        RemoteOp::MoveCard {
            layout,
            slot,
            action,
            to,
        } => {
            validate_target(settings, layout)?;
            validate_card_in(settings, layout, action)?;
            match settings.custom_layout(layout) {
                Some(_) => {
                    let Some(slot) = *slot else {
                        return Err(bad("A custom layout orders per version; name the slot."));
                    };
                    let len = version_len(settings, layout, slot);
                    if *to >= len {
                        return Err(bad("That position is outside the layout."));
                    }
                    Ok(())
                }
                None => {
                    if slot.is_some() {
                        return Err(bad(
                            "A built-in layout has one order; the slot is for custom layouts.",
                        ));
                    }
                    Ok(())
                }
            }
        }
        RemoteOp::SetActiveLayout { layout } => {
            let layout = layout.trim();
            if layout.is_empty() || Template::parse(layout).is_some() {
                return Ok(());
            }
            // A full built-in id (`general/gspro`) names the same layouts
            // the rows and the desktop editor show; it is accepted and
            // normalised on apply.
            if parse_builtin_id(layout).is_ok() {
                return Ok(());
            }
            if settings.custom_layout(layout).is_some() {
                return Ok(());
            }
            Err(bad(format!("\"{layout}\" is not a layout.")))
        }
    }
}

/// The layout target exists (a built-in pair or a custom layout id).
fn validate_target(settings: &RemoteSettings, layout: &str) -> Result<(), Refusal> {
    if layout.trim().is_empty() {
        return Err(bad(
            "Name the layout (\"\" is the active one at run time, not here).",
        ));
    }
    if settings.custom_layout(layout).is_some() {
        return Ok(());
    }
    parse_builtin_id(layout)?;
    Ok(())
}

/// The action is a card the layout has.
fn validate_card_in(settings: &RemoteSettings, layout: &str, action: &str) -> Result<(), Refusal> {
    if action.trim().is_empty() {
        return Err(bad("The card has no action."));
    }
    if let Some(custom) = settings.custom_layout(layout) {
        // A card is in the layout when one of its versions lists it.
        if custom
            .versions
            .iter()
            .any(|v| v.cards.iter().any(|c| c.action == action))
        {
            return Ok(());
        }
        return Err(bad(format!("\"{action}\" is not a card of this layout.")));
    }
    parse_builtin_id(layout)?;
    if super::defs::generic().buttons().any(|b| b.action == action) {
        return Ok(());
    }
    Err(bad(format!("\"{action}\" is not a card of this layout.")))
}

fn validate_patch(patch: &CardPatch) -> Result<(), Refusal> {
    if let Some(Some(icon)) = &patch.icon {
        let icon = icon.trim();
        if icon.is_empty() {
            return Err(bad("The icon name is empty."));
        }
        // One form is written: a built-in id or a bare user icon name. The
        // `user/` prefix the phone page used to write is accepted here and
        // dropped on apply, so both forms read.
        let name = icon.strip_prefix("user/").unwrap_or(icon);
        if !super::defs::ICONS.contains(&name) && !super::icons::valid_name(name) {
            return Err(bad(format!(
                "\"{icon}\" is not an icon: pick one of the built-in names or a valid user icon name."
            )));
        }
    }
    if let Some(Some(dt)) = &patch.double_tap {
        if !dt.is_valid() {
            return Err(bad("The double-tap interval is too short."));
        }
    }
    if let Some(hold) = &patch.hold {
        if !hold.is_valid() {
            return Err(bad("That hold is not valid: the delay must be at least 50 ms and the key must be on the list."));
        }
    }
    Ok(())
}

/// How many cards the layout's version for `slot` has (stored or derived).
fn version_len(settings: &RemoteSettings, layout_id: &str, slot: DeviceSlot) -> usize {
    let Some(layout) = settings.custom_layout(layout_id) else {
        return 0;
    };
    let version = layout.version_for(settings, slot);
    version.cards.len()
}

/// Apply a validated settings operation.
pub fn apply(op: &RemoteOp, settings: &mut RemoteSettings) -> Result<(), Refusal> {
    validate(op, settings)?;
    let op = &canonical(op, settings);
    match op {
        RemoteOp::NewLayout { name, from } => {
            let template = parse_builtin_id(from)?;
            // The clone snapshots the layout, not a simulator's keys: the
            // generic definition has none, which is what a clone stores.
            let builtin = settings.resolve_builtin(super::defs::generic(), template);
            // The clone snapshots the built-in's resolved cards: its own
            // copy to edit, independent of later upstream changes.
            let cards: Vec<CardOverride> = builtin
                .cards
                .iter()
                .map(|card| CardOverride {
                    action: card.action.clone(),
                    // The clone starts at the definition's key and icon:
                    // editing them later stores an override, and the
                    // definition can change underneath without the clone
                    // freezing the old words.
                    key: None,
                    icon: None,
                    show_label: Some(card.show_label),
                    size: None,
                    color: Some(card.color),
                    double_tap: card.double_tap,
                    hold: Some(card.hold),
                })
                .collect();
            let placements: Vec<CardPlacement> = builtin
                .cards
                .iter()
                .map(|card| CardPlacement {
                    action: card.action.clone(),
                    size: card.size,
                })
                .collect();
            let layout = CustomLayout {
                id: new_layout_id(settings),
                name: valid_name(name)?,
                from: from.clone(),
                cards,
                versions: vec![LayoutVersion {
                    slot: DeviceSlot::PhonePortrait,
                    cards: placements,
                }],
            };
            settings.custom_layouts.push(layout);
        }
        RemoteOp::CloneLayout { source, name } => {
            let source_layout = settings
                .custom_layout(source)
                .cloned()
                .ok_or_else(|| bad(format!("\"{source}\" is not a custom layout.")))?;
            let copy = CustomLayout {
                id: new_layout_id(settings),
                name: valid_name(name)?,
                from: source_layout.from.clone(),
                cards: source_layout.cards.clone(),
                versions: source_layout.versions.clone(),
            };
            settings.custom_layouts.push(copy);
        }
        RemoteOp::RenameLayout { id, name } => {
            let name = valid_name(name)?;
            if let Some(layout) = settings.custom_layout_mut(id) {
                layout.name = name;
            }
        }
        RemoteOp::DeleteLayout { id } => {
            settings.custom_layouts.retain(|layout| layout.id != *id);
            if settings.active_layout == *id {
                settings.active_layout = String::new();
            }
        }
        RemoteOp::SetCard {
            layout,
            action,
            patch,
            slot,
        } => {
            if settings.custom_layout(layout).is_some() {
                // A custom layout's size lives in the version's placement,
                // not in the card entry: the size change lands in the slot's
                // version (stored or derived), the way a move materialises
                // one.
                if let (Some(size), Some(slot)) = (patch.size, *slot) {
                    set_placement_size(settings, layout, slot, action, size);
                }
                if let Some(custom) = settings.custom_layout_mut(layout) {
                    apply_patch_to_cards(&mut custom.cards, action, patch);
                }
            } else {
                let builtin_id = layout.clone();
                let entry = settings.overrides.entry(builtin_id).or_default();
                apply_patch_to_cards(&mut entry.cards, action, patch);
                // Setting a card means showing it.
                entry.hidden.retain(|a| a != action);
            }
        }
        RemoteOp::ResetCard { layout, action } => {
            if let Some(custom) = settings.custom_layout_mut(layout) {
                custom.cards.retain(|card| card.action != *action);
            } else if let Some(entry) = settings.overrides.get_mut(layout) {
                entry.cards.retain(|card| card.action != *action);
                entry.hidden.retain(|a| a != action);
                if entry.is_empty() {
                    settings.overrides.remove(layout);
                }
            }
        }
        RemoteOp::ResetLayout { layout } => {
            settings.overrides.remove(layout);
        }
        RemoteOp::MoveCard {
            layout,
            slot,
            action,
            to,
        } => {
            if settings.custom_layout(layout).is_some() {
                let Some(slot) = *slot else {
                    return Err(bad("A custom layout orders per version; name the slot."));
                };
                // The version for the slot, stored or derived (a move
                // materialises what the user sees). Derived first, while
                // the borrow is shared, then stored.
                let version = {
                    let custom = settings.custom_layout(layout).expect("checked above");
                    custom.version_for(settings, slot)
                };
                let mut cards = version.cards;
                move_matching(&mut cards, |card| card.action == *action, *to);
                let custom = settings.custom_layout_mut(layout).expect("checked above");
                if let Some(existing) = custom.versions.iter_mut().find(|v| v.slot == slot) {
                    existing.cards = cards;
                } else {
                    custom.versions.push(LayoutVersion { slot, cards });
                }
            } else {
                let template = parse_builtin_id(layout)?;
                // The current order (definition order with the stored order
                // applied), moved, stored back — or dropped when it equals
                // the default again.
                let builtin = settings.resolve_builtin(super::defs::generic(), template);
                let mut actions: Vec<String> =
                    builtin.cards.iter().map(|c| c.action.clone()).collect();
                move_matching(&mut actions, |a| a == action, *to);
                let entry = settings.overrides.entry(layout.clone()).or_default();
                entry.order = actions;
                if entry.is_empty() {
                    settings.overrides.remove(layout);
                }
            }
        }
        RemoteOp::SetActiveLayout { layout } => {
            // Normalise to the canonical form the rows and the desktop
            // editor match on: an older `<template>/<simulator>` id becomes
            // its template's id, a custom layout id keeps its own.
            let layout = layout.trim();
            let normalized = if let Some(template) = Template::parse(layout) {
                template.id().to_string()
            } else if let Ok(template) = parse_builtin_id(layout) {
                RemoteSettings::builtin_id(template)
            } else {
                layout.to_string()
            };
            settings.active_layout = normalized;
        }
        // The runtime operations never reach here.
        RemoteOp::Tap { .. } | RemoteOp::Press { .. } | RemoteOp::Release { .. } => {
            return Err(bad("That is a run-time operation."))
        }
    }
    settings.normalize();
    Ok(())
}

fn apply_patch_to_cards(cards: &mut Vec<CardOverride>, action: &str, patch: &CardPatch) {
    if !cards.iter().any(|card| card.action == action) {
        cards.push(CardOverride {
            action: action.to_string(),
            key: None,
            icon: None,
            show_label: None,
            size: None,
            color: None,
            double_tap: None,
            hold: None,
        });
    }
    let entry = cards
        .iter_mut()
        .find(|card| card.action == action)
        .expect("the entry exists");
    if let Some(key) = &patch.key {
        entry.key = *key;
    }
    if let Some(icon) = &patch.icon {
        // One form is stored: the bare user icon name. The `user/` prefix
        // the phone page used to write reads the same icon and drops here.
        entry.icon = icon.clone().map(|icon| {
            let icon = icon.trim().to_string();
            icon.strip_prefix("user/")
                .map(str::to_string)
                .unwrap_or(icon)
        });
    }
    if let Some(show_label) = patch.show_label {
        entry.show_label = Some(show_label);
    }
    if let Some(size) = patch.size {
        entry.size = Some(size);
    }
    if let Some(color) = patch.color {
        entry.color = Some(color);
    }
    if let Some(double_tap) = &patch.double_tap {
        entry.double_tap = *double_tap;
    }
    if let Some(hold) = &patch.hold {
        entry.hold = Some(*hold);
    }
}

/// Set one card's size in a custom layout's version for `slot`: the stored
/// version or the closest derived one, materialised and stored back — the
/// way a move materialises an order. A custom layout's sizes live in the
/// version's placements, never in the card entry.
fn set_placement_size(
    settings: &mut RemoteSettings,
    layout: &str,
    slot: DeviceSlot,
    action: &str,
    size: CardSize,
) {
    let version = {
        let custom = settings.custom_layout(layout).expect("checked above");
        custom.version_for(settings, slot)
    };
    let mut cards = version.cards;
    if let Some(placement) = cards.iter_mut().find(|card| card.action == action) {
        placement.size = size;
    }
    let custom = settings.custom_layout_mut(layout).expect("checked above");
    if let Some(existing) = custom.versions.iter_mut().find(|v| v.slot == slot) {
        existing.cards = cards;
    } else {
        custom.versions.push(LayoutVersion { slot, cards });
    }
}

fn move_matching<T>(items: &mut Vec<T>, matches: impl Fn(&T) -> bool, to: usize) {
    if let Some(from) = items.iter().position(matches) {
        let item = items.remove(from);
        let to = to.min(items.len());
        items.insert(to, item);
    }
}

/// A new, unique layout id.
fn new_layout_id(settings: &RemoteSettings) -> String {
    use rand::RngCore;
    loop {
        let mut bytes = [0u8; 4];
        rand::thread_rng().fill_bytes(&mut bytes);
        let id = format!("cl-{}", hex::encode(bytes));
        if settings.custom_layout(&id).is_none() {
            return id;
        }
    }
}

/// `CustomLayout::custom_layout_mut` helper on the settings (the section
/// module keeps the lookup here so the operation code reads plainly).
trait CustomLayoutMut {
    fn custom_layout_mut(&mut self, id: &str) -> Option<&mut CustomLayout>;
}

impl CustomLayoutMut for RemoteSettings {
    fn custom_layout_mut(&mut self, id: &str) -> Option<&mut CustomLayout> {
        self.custom_layouts
            .iter_mut()
            .find(|layout| layout.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::super::defs::{gspro, maxbogey};
    use super::*;

    fn settings() -> RemoteSettings {
        RemoteSettings::default()
    }

    #[test]
    fn a_new_layout_clones_the_built_in_and_gets_its_own_id() {
        let mut s = settings();
        apply(
            &RemoteOp::NewLayout {
                name: "My round".into(),
                from: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.custom_layouts.len(), 1);
        let layout = &s.custom_layouts[0];
        assert!(layout.id.starts_with("cl-"));
        assert_eq!(layout.name, "My round");
        assert_eq!(
            layout.from, "general",
            "an older id is stored as its template"
        );
        // The snapshot carries the built-in's cards, one version stored.
        assert_eq!(layout.versions.len(), 1);
        assert_eq!(layout.versions[0].slot, DeviceSlot::PhonePortrait);
        assert!(layout.versions[0]
            .cards
            .iter()
            .any(|c| c.action == "mulligan"));
    }

    #[test]
    fn the_limits_are_enforced() {
        let mut s = settings();
        for i in 0..MAX_CUSTOM_LAYOUTS {
            apply(
                &RemoteOp::NewLayout {
                    name: format!("L{i}"),
                    from: "general/gspro".into(),
                },
                &mut s,
            )
            .unwrap();
        }
        let e = apply(
            &RemoteOp::NewLayout {
                name: "one too many".into(),
                from: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap_err();
        assert_eq!(
            e.reason,
            format!("There are already {MAX_CUSTOM_LAYOUTS} custom layouts; delete one first.")
        );
        // An unknown built-in to clone from is refused.
        let e = apply(
            &RemoteOp::NewLayout {
                name: "x".into(),
                from: "general/nosuchsim".into(),
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("not a known simulator"));
        // An empty name is refused.
        let e = apply(
            &RemoteOp::NewLayout {
                name: "   ".into(),
                from: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("empty"));
    }

    #[test]
    fn rename_delete_and_the_active_layout() {
        let mut s = settings();
        apply(
            &RemoteOp::NewLayout {
                name: "old".into(),
                from: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        let id = s.custom_layouts[0].id.clone();
        s.active_layout = id.clone();
        apply(
            &RemoteOp::RenameLayout {
                id: id.clone(),
                name: "new".into(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.custom_layout(&id).unwrap().name, "new");
        apply(&RemoteOp::DeleteLayout { id: id.clone() }, &mut s).unwrap();
        assert!(s.custom_layouts.is_empty());
        // Deleting the active layout falls back to following the simulator.
        assert_eq!(s.active_layout, "");
    }

    #[test]
    fn card_changes_merge_and_reset() {
        let mut s = settings();
        let patch = CardPatch {
            key: None,
            icon: None,
            show_label: Some(false),
            size: Some(CardSize::Large),
            color: Some(CardColor::Warn),
            double_tap: Some(Some(DoubleTap { interval_ms: 300 })),
            hold: Some(HoldMode::KeepDown),
        };
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch,
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        let entry = s.overrides.get("general").unwrap();
        assert_eq!(entry.cards.len(), 1);
        assert_eq!(entry.cards[0].show_label, Some(false));
        // A second change merges into the same entry.
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    color: Some(CardColor::Danger),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.overrides.get("general").unwrap().cards.len(), 1);
        assert_eq!(
            s.overrides.get("general").unwrap().cards[0].color,
            Some(CardColor::Danger)
        );
        // Reset card removes the entry.
        apply(
            &RemoteOp::ResetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
            },
            &mut s,
        )
        .unwrap();
        assert!(s.overrides.is_empty());
        // An unknown card is refused.
        let e = apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "nope".into(),
                patch: CardPatch::default(),
                slot: None,
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("not a card"));
    }

    #[test]
    fn move_orders_a_built_in_and_a_version() {
        let mut s = settings();
        apply(
            &RemoteOp::MoveCard {
                layout: "general/gspro".into(),
                slot: None,
                action: "aim_reset".into(),
                to: 0,
            },
            &mut s,
        )
        .unwrap();
        let entry = s.overrides.get("general").unwrap();
        assert_eq!(entry.order[0], "aim_reset");
        // Out of range is refused.
        let e = apply(
            &RemoteOp::MoveCard {
                layout: "general/gspro".into(),
                slot: None,
                action: "aim_reset".into(),
                to: 999,
            },
            &mut s,
        );
        // `to` is clamped into the layout, not refused: the card lands last.
        assert!(e.is_ok());

        // A custom layout needs the slot and materialises the version.
        apply(
            &RemoteOp::NewLayout {
                name: "c".into(),
                from: "general/maxbogey".into(),
            },
            &mut s,
        )
        .unwrap();
        let id = s.custom_layouts[0].id.clone();
        let e = apply(
            &RemoteOp::MoveCard {
                layout: id.clone(),
                slot: None,
                action: "mulligan".into(),
                to: 0,
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("name the slot"));
        apply(
            &RemoteOp::MoveCard {
                layout: id.clone(),
                slot: Some(DeviceSlot::TabletLandscape),
                action: "mulligan".into(),
                to: 1,
            },
            &mut s,
        )
        .unwrap();
        let layout = s.custom_layout(&id).unwrap();
        let version = layout
            .versions
            .iter()
            .find(|v| v.slot == DeviceSlot::TabletLandscape)
            .unwrap();
        assert_eq!(version.cards[1].action, "mulligan");
    }

    #[test]
    fn the_active_layout_is_validated() {
        let mut s = settings();
        apply(
            &RemoteOp::SetActiveLayout {
                layout: "putting".into(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.active_layout, "putting");
        apply(
            &RemoteOp::SetActiveLayout {
                layout: String::new(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.active_layout, "");
        let e = apply(
            &RemoteOp::SetActiveLayout {
                layout: "nosuch".into(),
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("not a layout"));
    }

    #[test]
    fn a_full_builtin_id_is_accepted_and_normalised() {
        let mut s = settings();
        // The rows and the desktop editor name the full built-in id; it is
        // accepted and stored in the canonical form the rows match on.
        apply(
            &RemoteOp::SetActiveLayout {
                layout: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.active_layout, "general");
        apply(
            &RemoteOp::SetActiveLayout {
                layout: "PUTTING/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.active_layout, "putting");
        // A bare template keeps working, normalised to its lowercase id.
        apply(
            &RemoteOp::SetActiveLayout {
                layout: "General".into(),
            },
            &mut s,
        )
        .unwrap();
        assert_eq!(s.active_layout, "general");
        // A pair that is not a real built-in is refused.
        let e = apply(
            &RemoteOp::SetActiveLayout {
                layout: "general/nosuchsim".into(),
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("not a layout"));
        // The stored value still picks the right resolution.
        apply(
            &RemoteOp::SetActiveLayout {
                layout: "putting/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_active(gspro(), DeviceSlot::PhonePortrait);
        assert_eq!(resolved.builtin_id.as_deref(), Some("putting"));
    }

    #[test]
    fn a_custom_layout_size_lands_in_the_slots_version() {
        let mut s = settings();
        apply(
            &RemoteOp::NewLayout {
                name: "Mine".into(),
                from: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        let id = s.custom_layouts[0].id.clone();
        // Without the slot, a size on a custom layout is refused — the
        // layouts size per version, so the slot has to be named.
        let e = apply(
            &RemoteOp::SetCard {
                layout: id.clone(),
                action: "mulligan".into(),
                patch: CardPatch {
                    size: Some(CardSize::Large),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("name the slot"));
        // With the slot, the size lands in that version's placement and the
        // resolved layout shows it.
        apply(
            &RemoteOp::SetCard {
                layout: id.clone(),
                action: "mulligan".into(),
                patch: CardPatch {
                    size: Some(CardSize::Large),
                    ..Default::default()
                },
                slot: Some(DeviceSlot::PhonePortrait),
            },
            &mut s,
        )
        .unwrap();
        let resolved =
            s.custom_layout(&id)
                .unwrap()
                .resolve(gspro(), &s, DeviceSlot::PhonePortrait);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.size, CardSize::Large);
        // Another version derives from the stored one and keeps the size.
        let derived =
            s.custom_layout(&id)
                .unwrap()
                .resolve(gspro(), &s, DeviceSlot::TabletPortrait);
        assert_eq!(
            derived
                .cards
                .iter()
                .find(|c| c.action == "mulligan")
                .unwrap()
                .size,
            CardSize::Large
        );
        // A size with a slot on a built-in layout is refused.
        let e = apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    size: Some(CardSize::Large),
                    ..Default::default()
                },
                slot: Some(DeviceSlot::PhonePortrait),
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("slot"));
        // On a built-in the size still lands in the card override.
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    size: Some(CardSize::Large),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        assert_eq!(
            resolved
                .cards
                .iter()
                .find(|c| c.action == "mulligan")
                .unwrap()
                .size,
            CardSize::Large
        );
    }

    #[test]
    fn hold_and_double_tap_values_are_validated() {
        let mut s = settings();
        let e = apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    double_tap: Some(Some(DoubleTap { interval_ms: 5 })),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("interval"));
        let e = apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    hold: Some(HoldMode::SendAfter {
                        delay_ms: 10,
                        key: super::super::keys::KeyCombo::parse("m").unwrap(),
                    }),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap_err();
        assert!(e.reason.contains("hold"));
    }

    #[test]
    fn the_definition_stays_untouched_by_the_operations() {
        // The operations write settings only; the definitions are the
        // upstream defaults. (Pinned by the compile-time `const`/`static`
        // definitions and this walk.)
        let mut s = settings();
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch::default(),
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        let def = gspro();
        assert!(def.buttons().any(|b| b.action == "mulligan"));
        let max = maxbogey();
        assert!(max.buttons().any(|b| b.action == "hit_shot"));
    }
    #[test]
    fn a_key_override_replaces_the_definition_and_resets_back() {
        let mut s = settings();
        // The default key is the definition's.
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.key.unwrap().spec(), "ctrl+m");
        // A patch sets the card's own key.
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    key: Some(Some(KeyCombo::parse("shift+ctrl+m").unwrap())),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.key.unwrap().spec(), "ctrl+shift+m");
        // Resetting the card brings the definition's key back.
        apply(
            &RemoteOp::ResetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
            },
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.key.unwrap().spec(), "ctrl+m");
        assert!(!mulligan.changed);
    }

    #[test]
    fn an_icon_override_replaces_the_definition_and_some_none_clears_it() {
        let mut s = settings();
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    icon: Some(Some("my-flag.png".into())),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.icon, "my-flag.png");
        // Some(None) restores the definition's icon without dropping the
        // entry's other changes.
        apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    icon: Some(None),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.icon, "mulligan");
        // An empty icon name is refused.
        let err = apply(
            &RemoteOp::SetCard {
                layout: "general/gspro".into(),
                action: "mulligan".into(),
                patch: CardPatch {
                    icon: Some(Some("   ".into())),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap_err();
        assert!(err.to_string().contains("icon"));
    }

    #[test]
    fn an_explicit_null_patch_restores_the_default_over_the_json_path() {
        // The phone's "Use default" / "double-tap off" post an explicit null.
        // Over the JSON path these must read as Some(None) (restore the
        // definition's default / switch off) and not as the outer None (leave
        // it alone), which is what plain serde collapses them into.
        let json = serde_json::json!({
            "SetCard": {
                "layout": "general/gspro",
                "action": "mulligan",
                "patch": { "key": null, "icon": null, "double_tap": null },
                "slot": null,
            }
        });
        let op: RemoteOp = serde_json::from_value(json).unwrap();
        match op {
            RemoteOp::SetCard { patch, .. } => {
                assert_eq!(patch.key, Some(None), "null key -> restore default");
                assert_eq!(patch.icon, Some(None), "null icon -> restore default");
                assert_eq!(
                    patch.double_tap,
                    Some(None),
                    "null double_tap -> switch off"
                );
            }
            other => panic!("expected SetCard, got {other:?}"),
        }

        // An absent field stays the outer None: keep what is stored.
        let json = serde_json::json!({
            "SetCard": {
                "layout": "general/gspro",
                "action": "mulligan",
                "patch": {},
                "slot": null,
            }
        });
        let op: RemoteOp = serde_json::from_value(json).unwrap();
        match op {
            RemoteOp::SetCard { patch, .. } => {
                assert_eq!(patch.key, None, "absent key -> leave alone");
                assert_eq!(patch.icon, None, "absent icon -> leave alone");
                assert_eq!(patch.double_tap, None, "absent double_tap -> leave alone");
            }
            other => panic!("expected SetCard, got {other:?}"),
        }

        // End to end: a stored custom key is restored by a null patch that
        // came over the wire, and double-tap is switched off the same way.
        let mut s = settings();
        let set_key = serde_json::json!({
            "SetCard": {
                "layout": "general/gspro",
                "action": "mulligan",
                "patch": { "key": "ctrl+shift+m", "double_tap": { "interval_ms": 300 } },
                "slot": null,
            }
        });
        apply(
            &serde_json::from_value::<RemoteOp>(set_key).unwrap(),
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let card = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(card.key.unwrap().spec(), "ctrl+shift+m");
        assert!(card.double_tap.is_some());

        let restore = serde_json::json!({
            "SetCard": {
                "layout": "general/gspro",
                "action": "mulligan",
                "patch": { "key": null, "double_tap": null },
                "slot": null,
            }
        });
        apply(
            &serde_json::from_value::<RemoteOp>(restore).unwrap(),
            &mut s,
        )
        .unwrap();
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let card = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(
            card.key.unwrap().spec(),
            "ctrl+m",
            "the null patch restored the default key"
        );
        assert!(
            card.double_tap.is_none(),
            "the null patch switched double-tap off"
        );
    }

    #[test]
    fn the_icon_is_validated_and_stored_in_one_form() {
        let mut s = settings();
        // A built-in id is an icon; so is a valid user icon name.
        for good in ["mulligan", "my-flag.png", "user/my-flag.png"] {
            apply(
                &RemoteOp::SetCard {
                    layout: "general/gspro".into(),
                    action: "mulligan".into(),
                    patch: CardPatch {
                        icon: Some(Some(good.into())),
                        ..Default::default()
                    },
                    slot: None,
                },
                &mut s,
            )
            .unwrap_or_else(|e| panic!("{good} should be accepted: {e}"));
        }
        // The `user/` prefix the phone page used to write reads the same
        // icon: accepted, and stored in the one form (the bare name).
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        let mulligan = resolved
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.icon, "my-flag.png");
        // Anything else is refused: not a built-in, not a valid user name.
        for bad_icon in [
            "../evil.png",
            "sub/dir.png",
            "space name.png",
            "icon.exe",
            "my-flag",
        ] {
            let err = apply(
                &RemoteOp::SetCard {
                    layout: "general/gspro".into(),
                    action: "mulligan".into(),
                    patch: CardPatch {
                        icon: Some(Some(bad_icon.into())),
                        ..Default::default()
                    },
                    slot: None,
                },
                &mut s,
            )
            .unwrap_err();
            assert!(err.to_string().contains("not an icon"), "{bad_icon}: {err}");
        }
        // The stored icon is still the last valid one.
        let resolved = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        assert_eq!(
            resolved
                .cards
                .iter()
                .find(|c| c.action == "mulligan")
                .unwrap()
                .icon,
            "my-flag.png"
        );
    }

    #[test]
    fn a_key_stores_as_its_spec_and_refuses_an_off_list_key() {
        let combo = KeyCombo::parse("ctrl+m").unwrap();
        let json = serde_json::to_value(combo).unwrap();
        assert_eq!(json, serde_json::json!("ctrl+m"));
        let back: KeyCombo = serde_json::from_value(json).unwrap();
        assert_eq!(back, combo);
        assert!(serde_json::from_value::<KeyCombo>(serde_json::json!("nope")).is_err());
    }

    #[test]
    fn a_custom_layout_keeps_its_key_override_per_its_own_copy() {
        let mut s = settings();
        apply(
            &RemoteOp::NewLayout {
                name: "Mine".into(),
                from: "general/gspro".into(),
            },
            &mut s,
        )
        .unwrap();
        let id = s.custom_layouts[0].id.clone();
        apply(
            &RemoteOp::SetCard {
                layout: id.clone(),
                action: "mulligan".into(),
                patch: CardPatch {
                    key: Some(Some(KeyCombo::parse("m").unwrap())),
                    ..Default::default()
                },
                slot: None,
            },
            &mut s,
        )
        .unwrap();
        // The clone's copy is independent of the built-in's.
        let builtin = s.resolve_builtin(gspro(), super::super::defs::Template::General);
        assert_eq!(
            builtin
                .cards
                .iter()
                .find(|c| c.action == "mulligan")
                .unwrap()
                .key
                .unwrap()
                .spec(),
            "ctrl+m"
        );
        let custom = s.custom_layout(&id).unwrap();
        let resolved = custom.resolve(
            gspro(),
            &s,
            super::super::settings::DeviceSlot::PhonePortrait,
        );
        assert_eq!(
            resolved
                .cards
                .iter()
                .find(|c| c.action == "mulligan")
                .unwrap()
                .key
                .unwrap()
                .spec(),
            "m"
        );
    }
}
