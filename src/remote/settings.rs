//! The `Remote` section of `Settings.json` for the hotkey remote.
//!
//! PascalCase keys, like every section:
//!
//! - `Enabled` (off by default), `BringToFront` (on by
//!   default — the user toggle to test whether it is needed), `ActiveLayout`
//!   (`""` = the General built-in, `general`/`putting`/`minimal` = that
//!   built-in template — one layout set for every simulator, the connected
//!   simulator's key map says what each button sends; an older
//!   `<template>/<simulator>` id still names its template; anything else
//!   = a custom layout id).
//! - `Overrides`: per built-in layout, **only the changes**. A built-in is
//!   a template (`general`), resolved from the shared catalogue at run time; the stored entry holds the hidden cards,
//!   the order and the per-card changes. Because only deltas are stored, an
//!   upstream default change or a new button keeps the user's edits, "changed
//!   from default" stays derivable, and the default key always comes from
//!   the definition. Reset card / reset layout remove entries.
//! - `CustomLayouts`: up to 8, each cloned from a built-in. A layout carries
//!   its own per-card look/behaviour (`cards`) and up to 4 **versions** —
//!   one per `PhonePortrait`/`PhoneLandscape`/`TabletPortrait`/
//!   `TabletLandscape` slot. A version stores the order and the sizes only,
//!   never coordinates; a missing version is derived from the closest stored
//!   one (same orientation first, then the same device, then any, and last
//!   the built-in it was cloned from).
//!
//! Lenient like the rest of the file: a malformed map entry or list item is
//! dropped alone, a wrong-typed value takes its default, and `normalize`
//! clamps the limits after a parse so a hand-edited file cannot overflow the
//! caps.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use super::cards::{
    CardColor, CardSize, DoubleTap, HoldMode, ResolvedCard, MAX_DOUBLE_TAP_INTERVAL_MS,
    MAX_HOLD_DELAY_MS,
};
use super::defs::{SimDef, Template};
use super::keys::KeyCombo;

/// The most custom layouts.
pub const MAX_CUSTOM_LAYOUTS: usize = 8;
/// The most versions a custom layout can store (the four slots).
pub const MAX_LAYOUT_VERSIONS: usize = 4;
/// The longest a custom layout name can be.
pub const MAX_LAYOUT_NAME: usize = 32;
/// The most cards one version can list.
pub const MAX_CARDS_PER_VERSION: usize = 64;

/// The four stored slots of a custom layout version: the device and the
/// orientation it was arranged for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceSlot {
    PhonePortrait,
    PhoneLandscape,
    TabletPortrait,
    TabletLandscape,
}

impl DeviceSlot {
    pub const ALL: [Self; 4] = [
        Self::PhonePortrait,
        Self::PhoneLandscape,
        Self::TabletPortrait,
        Self::TabletLandscape,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::PhonePortrait => "PhonePortrait",
            Self::PhoneLandscape => "PhoneLandscape",
            Self::TabletPortrait => "TabletPortrait",
            Self::TabletLandscape => "TabletLandscape",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == text.trim())
    }

    /// The other device's slot with the same orientation.
    fn same_orientation(self) -> Self {
        match self {
            Self::PhonePortrait => Self::TabletPortrait,
            Self::PhoneLandscape => Self::TabletLandscape,
            Self::TabletPortrait => Self::PhonePortrait,
            Self::TabletLandscape => Self::PhoneLandscape,
        }
    }

    /// The other orientation of the same device.
    fn same_device(self) -> Self {
        match self {
            Self::PhonePortrait | Self::PhoneLandscape => {
                if self == Self::PhonePortrait {
                    Self::PhoneLandscape
                } else {
                    Self::PhonePortrait
                }
            }
            Self::TabletPortrait | Self::TabletLandscape => {
                if self == Self::TabletPortrait {
                    Self::TabletLandscape
                } else {
                    Self::TabletPortrait
                }
            }
        }
    }
}

/// One card's stored changes on a built-in (or on a custom layout, where
/// `size` is unused — the versions carry the sizes). Every field is a delta:
/// `None` keeps the definition's default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CardOverride {
    /// The action id the changes belong to.
    pub action: String,
    /// The key the card sends, in place of the definition's (`None` keeps
    /// the default).
    #[serde(default)]
    pub key: Option<KeyCombo>,
    /// The icon name, in place of the definition's (`None` keeps the
    /// default).
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub show_label: Option<bool>,
    #[serde(default)]
    pub size: Option<CardSize>,
    #[serde(default)]
    pub color: Option<CardColor>,
    #[serde(default)]
    pub double_tap: Option<DoubleTap>,
    #[serde(default)]
    pub hold: Option<HoldMode>,
}

/// The stored changes of one built-in layout.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BuiltinOverride {
    /// Action ids removed from the layout.
    #[serde(default, deserialize_with = "lenient_list")]
    pub hidden: Vec<String>,
    /// The order: listed actions first, in this order; the rest keep the
    /// definition's order after them. Unknown actions are ignored.
    #[serde(default, deserialize_with = "lenient_list")]
    pub order: Vec<String>,
    /// The per-card changes, one entry per changed action.
    #[serde(default, deserialize_with = "lenient_list")]
    pub cards: Vec<CardOverride>,
}

impl BuiltinOverride {
    /// Whether the entry changes anything at all.
    pub fn is_empty(&self) -> bool {
        self.hidden.is_empty() && self.order.is_empty() && self.cards.is_empty()
    }
}

/// One card position of a custom layout version: order and size only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CardPlacement {
    pub action: String,
    #[serde(default)]
    pub size: CardSize,
}

/// One stored version of a custom layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LayoutVersion {
    pub slot: DeviceSlot,
    pub cards: Vec<CardPlacement>,
}

/// A custom layout, cloned from a built-in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CustomLayout {
    /// Stable id (`cl-` plus hex); renaming changes `name`, never `id`.
    pub id: String,
    pub name: String,
    /// The built-in it was cloned from (`<template>/<simulator>`).
    pub from: String,
    /// Per-card look/behaviour changes (the clone snapshots the built-in's
    /// resolved cards into these).
    #[serde(default, deserialize_with = "lenient_list")]
    pub cards: Vec<CardOverride>,
    /// Up to [`MAX_LAYOUT_VERSIONS`] stored versions; the rest derive.
    #[serde(default, deserialize_with = "lenient_list")]
    pub versions: Vec<LayoutVersion>,
}

/// The `Remote` section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RemoteSettings {
    /// The master switch: off until the user turns it on.
    #[serde(default)]
    pub enabled: bool,
    /// Bring the simulator window to the front (and verify it) before
    /// sending; on by default. Off: keys go to whatever is focused.
    #[serde(default = "default_true")]
    pub bring_to_front: bool,
    /// `""` (follow the connected simulator), a template id, or a custom
    /// layout id.
    #[serde(default, deserialize_with = "lenient_string")]
    pub active_layout: String,
    /// Per built-in layout, only the changes.
    #[serde(default, deserialize_with = "lenient_map")]
    pub overrides: BTreeMap<String, BuiltinOverride>,
    /// Up to [`MAX_CUSTOM_LAYOUTS`].
    #[serde(default, deserialize_with = "lenient_list")]
    pub custom_layouts: Vec<CustomLayout>,
}

fn default_true() -> bool {
    true
}

impl Default for RemoteSettings {
    /// The derive would give `bring_to_front: false`; the section is on by
    /// default (bring to front) and the master switch is off.
    fn default() -> Self {
        Self {
            enabled: false,
            bring_to_front: true,
            active_layout: String::new(),
            overrides: BTreeMap::new(),
            custom_layouts: Vec::new(),
        }
    }
}

/// A string that falls back to the default instead of refusing the whole
/// section when the file holds the wrong type.
fn lenient_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(serde_json::Value::deserialize(deserializer)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default())
}

/// A map whose unusable entries drop alone instead of the whole map.
fn lenient_map<'de, D, V>(deserializer: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: serde::de::DeserializeOwned,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    let mut out = BTreeMap::new();
    if let Some(object) = raw.as_object() {
        for (key, value) in object {
            if let Ok(parsed) = serde_json::from_value::<V>(value.clone()) {
                out.insert(key.clone(), parsed);
            }
        }
    }
    Ok(out)
}

/// A list whose unusable items drop alone instead of the whole list.
fn lenient_list<'de, D, V>(deserializer: D) -> Result<Vec<V>, D::Error>
where
    D: Deserializer<'de>,
    V: serde::de::DeserializeOwned,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    let mut out = Vec::new();
    if let Some(array) = raw.as_array() {
        for value in array {
            if let Ok(parsed) = serde_json::from_value::<V>(value.clone()) {
                out.push(parsed);
            }
        }
    }
    Ok(out)
}

/// Clamp one card override's timings to the accepted bounds, so a hand-edited
/// file cannot park the worker (and the exit join) with an enormous double-tap
/// interval or hold delay.
fn clamp_card_override(card: &mut CardOverride) {
    if let Some(dt) = card.double_tap.as_mut() {
        dt.interval_ms = dt.interval_ms.clamp(50, MAX_DOUBLE_TAP_INTERVAL_MS);
    }
    if let Some(HoldMode::SendAfter { delay_ms, .. }) = card.hold.as_mut() {
        *delay_ms = (*delay_ms).clamp(50, MAX_HOLD_DELAY_MS);
    }
}

impl RemoteSettings {
    /// Clamp everything to the limits after a parse, so a hand-edited file
    /// cannot overflow the caps: at most [`MAX_CUSTOM_LAYOUTS`] layouts with
    /// unique ids and usable names, at most [`MAX_LAYOUT_VERSIONS`] versions
    /// with one entry per slot, and bounded card lists.
    pub fn normalize(&mut self) {
        // Overrides: drop empty action ids, dedupe card entries by action
        // (the last one wins) and order entries.
        let mut overrides = std::mem::take(&mut self.overrides);
        for override_entry in overrides.values_mut() {
            override_entry
                .hidden
                .retain(|action| !action.trim().is_empty());
            override_entry.hidden.sort();
            override_entry.hidden.dedup();
            override_entry
                .order
                .retain(|action| !action.trim().is_empty());
            override_entry.order.dedup();
            let mut cards: Vec<CardOverride> = std::mem::take(&mut override_entry.cards);
            cards.retain(|card| !card.action.trim().is_empty());
            // Last entry per action wins; keep the first-seen order.
            let mut seen: Vec<String> = Vec::new();
            let mut deduped: Vec<CardOverride> = Vec::new();
            for card in cards {
                match seen.iter().position(|a| *a == card.action) {
                    Some(at) => deduped[at] = card,
                    None => {
                        seen.push(card.action.clone());
                        deduped.push(card);
                    }
                }
            }
            override_entry.cards = deduped;
            override_entry
                .cards
                .iter_mut()
                .for_each(clamp_card_override);
        }
        overrides.retain(|_, value| !value.is_empty());
        self.overrides = overrides;

        // Custom layouts: the cap, unique ids, usable names, versions.
        if self.custom_layouts.len() > MAX_CUSTOM_LAYOUTS {
            self.custom_layouts.truncate(MAX_CUSTOM_LAYOUTS);
        }
        let mut seen_ids: Vec<String> = Vec::new();
        self.custom_layouts.retain(|layout| {
            let id = layout.id.trim();
            if id.is_empty() || seen_ids.iter().any(|seen| seen == id) {
                return false;
            }
            seen_ids.push(id.to_string());
            true
        });
        for layout in self.custom_layouts.iter_mut() {
            layout.id = layout.id.trim().to_string();
            let name = layout.name.trim();
            layout.name = if name.is_empty() {
                "Layout".to_string()
            } else {
                name.chars().take(MAX_LAYOUT_NAME).collect()
            };
            layout.from = layout.from.trim().to_string();
            // Versions: one per slot, the cap, bounded card lists.
            if layout.versions.len() > MAX_LAYOUT_VERSIONS {
                layout.versions.truncate(MAX_LAYOUT_VERSIONS);
            }
            let mut seen_slots: Vec<DeviceSlot> = Vec::new();
            layout.versions.retain(|version| {
                if seen_slots.contains(&version.slot) {
                    return false;
                }
                seen_slots.push(version.slot);
                true
            });
            for version in layout.versions.iter_mut() {
                if version.cards.len() > MAX_CARDS_PER_VERSION {
                    version.cards.truncate(MAX_CARDS_PER_VERSION);
                }
                version.cards.retain(|card| !card.action.trim().is_empty());
                let mut seen_actions: Vec<String> = Vec::new();
                version.cards.retain(|card| {
                    if seen_actions.contains(&card.action) {
                        return false;
                    }
                    seen_actions.push(card.action.clone());
                    true
                });
            }
            // Card overrides: drop empty actions, dedupe by action.
            layout.cards.retain(|card| !card.action.trim().is_empty());
            let mut seen_actions: Vec<String> = Vec::new();
            layout.cards.retain(|card| {
                if seen_actions.contains(&card.action) {
                    return false;
                }
                seen_actions.push(card.action.clone());
                true
            });
            layout.cards.iter_mut().for_each(clamp_card_override);
        }
        self.active_layout = self.active_layout.trim().to_string();
    }

    /// The built-in id of a template (`general`): one layout set for every
    /// simulator. Files of older versions stored `general/<simulator>`; the
    /// settings upgrade merges those, and the ids still parse (the simulator
    /// part is ignored).
    pub fn builtin_id(template: Template) -> String {
        template.id().to_string()
    }

    /// Whether the built-in has stored changes.
    pub fn builtin_changed(&self, template: Template) -> bool {
        self.overrides
            .get(&Self::builtin_id(template))
            .is_some_and(|entry| !entry.is_empty())
    }

    /// Resolve one built-in layout: the shared catalogue's buttons for the
    /// template, minus the hidden, in the stored order, with the stored
    /// per-card changes applied. The key a card sends comes from `def`'s key
    /// map (none: the card is disabled) unless the card has a key of its own;
    /// the default key always comes from the key map, never from an override.
    pub fn resolve_builtin(&self, def: &SimDef, template: Template) -> ResolvedLayout {
        let builtin_id = Self::builtin_id(template);
        let override_entry = self.overrides.get(&builtin_id);
        let mut cards: Vec<ResolvedCard> = Vec::new();
        for (group, buttons) in def.buttons_for(template) {
            for button in buttons {
                if override_entry.is_some_and(|o| o.hidden.iter().any(|a| a == button.action)) {
                    continue;
                }
                let change =
                    override_entry.and_then(|o| o.cards.iter().find(|c| c.action == button.action));
                let key: Option<KeyCombo> = change
                    .and_then(|c| c.key)
                    .or_else(|| def.key_for(button.action));
                let icon = change
                    .and_then(|c| c.icon.as_deref())
                    .unwrap_or(button.icon)
                    .to_string();
                cards.push(ResolvedCard {
                    action: button.action.to_string(),
                    group: group.id.to_string(),
                    label: button.label.to_string(),
                    icon,
                    show_label: change.and_then(|c| c.show_label).unwrap_or(true),
                    size: change.and_then(|c| c.size).unwrap_or(button.default_size),
                    color: change
                        .and_then(|c| c.color)
                        .unwrap_or_else(|| crate::remote::defs::default_color(button.icon)),
                    key,
                    double_tap: change.and_then(|c| c.double_tap),
                    hold: change
                        .and_then(|c| c.hold)
                        .unwrap_or_else(|| def.hold_for(button).hold_mode()),
                    changed: change.is_some(),
                });
            }
        }
        // The stored order: listed actions first, the rest keep the order.
        if let Some(entry) = override_entry.filter(|o| !o.order.is_empty()) {
            let mut ordered: Vec<ResolvedCard> = Vec::with_capacity(cards.len());
            for action in &entry.order {
                if let Some(at) = cards.iter().position(|c| &c.action == action) {
                    ordered.push(cards.remove(at));
                }
            }
            ordered.extend(cards);
            cards = ordered;
        }
        let changed = override_entry.is_some_and(|o| !o.is_empty());
        ResolvedLayout {
            cards,
            builtin_id: Some(builtin_id),
            custom_id: None,
            label: template.label().to_string(),
            changed,
        }
    }

    /// Resolve the active layout for a slot: the built-in or custom layout
    /// [`Self::active_layout`] names, with the connected simulator's keys.
    /// `""` and unknown ids fall back to the General built-in.
    pub fn resolve_active(&self, def: &SimDef, slot: DeviceSlot) -> ResolvedLayout {
        let active = self.active_layout.trim();
        if let Some(template) = Template::parse(active) {
            return self.resolve_builtin(def, template);
        }
        if let Some((template_id, sim_id)) = active.split_once('/') {
            // An older built-in id (`general/gspro`): it names the template;
            // the simulator part no longer matters, the layout is one set.
            if let (Some(template), Some(_)) = (Template::parse(template_id), SimDef::by_id(sim_id))
            {
                return self.resolve_builtin(def, template);
            }
        }
        if !active.is_empty() {
            if let Some(layout) = self
                .custom_layouts
                .iter()
                .find(|layout| layout.id == active)
            {
                return layout.resolve(def, self, slot);
            }
        }
        self.resolve_builtin(def, Template::General)
    }

    /// A custom layout by id.
    pub fn custom_layout(&self, id: &str) -> Option<&CustomLayout> {
        self.custom_layouts.iter().find(|layout| layout.id == id)
    }
}

/// The resolved cards of one layout, ready to draw and to send.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLayout {
    pub cards: Vec<ResolvedCard>,
    /// `Some` for a built-in (`general/gspro`).
    pub builtin_id: Option<String>,
    /// `Some` for a custom layout.
    pub custom_id: Option<String>,
    /// The label the UI shows.
    pub label: String,
    /// Whether anything is stored against this layout's defaults.
    pub changed: bool,
}

impl CustomLayout {
    /// Resolve this layout against a simulator's definition: the version for
    /// `slot` (stored, or derived from the closest), its cards looked up in
    /// the definition, this layout's own per-card changes applied and the
    /// version's sizes. Actions the definition does not have are skipped —
    /// a clone of one simulator keeps the cards it shares with another.
    pub fn resolve(
        &self,
        def: &SimDef,
        settings: &RemoteSettings,
        slot: DeviceSlot,
    ) -> ResolvedLayout {
        let version = self.version_for(settings, slot);
        let mut cards: Vec<ResolvedCard> = Vec::new();
        for placement in &version.cards {
            let found = super::defs::CATALOGUE.iter().find_map(|g| {
                g.buttons
                    .iter()
                    .find(|b| b.action == placement.action)
                    .map(|b| (g.id, b))
            });
            let Some((group_id, button)) = found else {
                continue;
            };
            let change = self.cards.iter().find(|c| c.action == placement.action);
            cards.push(ResolvedCard {
                action: button.action.to_string(),
                group: group_id.to_string(),
                label: button.label.to_string(),
                icon: change
                    .and_then(|c| c.icon.as_deref())
                    .unwrap_or(button.icon)
                    .to_string(),
                show_label: change.and_then(|c| c.show_label).unwrap_or(true),
                size: placement.size,
                color: change
                    .and_then(|c| c.color)
                    .unwrap_or_else(|| crate::remote::defs::default_color(button.icon)),
                key: change
                    .and_then(|c| c.key)
                    .or_else(|| def.key_for(button.action)),
                double_tap: change.and_then(|c| c.double_tap),
                hold: change
                    .and_then(|c| c.hold)
                    .unwrap_or_else(|| def.hold_for(button).hold_mode()),
                changed: change.is_some(),
            });
        }
        ResolvedLayout {
            cards,
            builtin_id: None,
            custom_id: Some(self.id.clone()),
            label: self.name.clone(),
            changed: !self.cards.is_empty() || !self.versions.is_empty(),
        }
    }

    /// The version for `slot`: the stored one, or the closest — same
    /// orientation on the other device, then the other orientation of the
    /// same device, then any stored version, and last the built-in it was
    /// cloned from (its order and the definition's default sizes).
    pub fn version_for(&self, settings: &RemoteSettings, slot: DeviceSlot) -> LayoutVersion {
        if let Some(version) = self.versions.iter().find(|v| v.slot == slot) {
            return version.clone();
        }
        for candidate in [
            slot.same_orientation(),
            slot.same_device(),
            DeviceSlot::PhonePortrait,
            DeviceSlot::PhoneLandscape,
            DeviceSlot::TabletPortrait,
            DeviceSlot::TabletLandscape,
        ] {
            if let Some(version) = self.versions.iter().find(|v| v.slot == candidate) {
                return version.clone();
            }
        }
        // Nothing stored: the built-in it was cloned from, in its order and
        // with the definition's default sizes.
        let template = Template::parse(self.from.split('/').next().unwrap_or(""));
        if let Some(template) = template {
            let builtin = settings.resolve_builtin(super::defs::generic(), template);
            return builtin.to_version(slot);
        }
        LayoutVersion {
            slot,
            cards: Vec::new(),
        }
    }
}

impl ResolvedLayout {
    /// The layout as one stored version: its order and sizes.
    fn to_version(&self, slot: DeviceSlot) -> LayoutVersion {
        LayoutVersion {
            slot,
            cards: self
                .cards
                .iter()
                .map(|card| CardPlacement {
                    action: card.action.clone(),
                    size: card.size,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::defs::{gspro, maxbogey};
    use super::*;

    fn settings_with(mut f: impl FnMut(&mut RemoteSettings)) -> RemoteSettings {
        let mut settings = RemoteSettings::default();
        f(&mut settings);
        settings.normalize();
        settings
    }

    #[test]
    fn defaults_are_off_with_bring_to_front_on() {
        let settings = RemoteSettings::default();
        assert!(!settings.enabled);
        assert!(settings.bring_to_front);
        assert_eq!(settings.active_layout, "");
        assert!(settings.overrides.is_empty());
        assert!(settings.custom_layouts.is_empty());
    }

    #[test]
    fn builtin_resolution_follows_the_definition_and_applies_only_changes() {
        let def = gspro();
        let settings = RemoteSettings::default();
        let layout = settings.resolve_builtin(def, Template::General);
        assert_eq!(layout.builtin_id.as_deref(), Some("general"));
        // The one shared order for every simulator: clubs first, then shot,
        // camera, view, menus, aim, other, the launch monitor.
        let actions: Vec<&str> = layout.cards.iter().map(|c| c.action.as_str()).collect();
        assert_eq!(
            actions,
            [
                "club_up",
                "club_down",
                "putter",
                "mulligan",
                "fast_forward",
                "skip",
                "hit_shot",
                "unplayable",
                "replay",
                "shot_preview",
                "aim_point",
                "cam_to_ball",
                "fly_to_aim",
                "first_person",
                "camera_address",
                "camera_behind",
                "camera_green",
                "camera_overhead",
                "look_target",
                "flyover",
                "heat_map",
                "green_grid",
                "rangefinder",
                "contours",
                "trails",
                "weather",
                "free_camera",
                "scorecard",
                "hide_ui",
                "tee_mode",
                "aim_left",
                "aim_right",
                "aim_up",
                "aim_down",
                "aim_reset",
                "switch_hand",
                "fullscreen",
                "skip_flyover",
                "rearm",
            ]
        );
        // The aim arrows keep their held default; the fast forward too.
        let fast = layout
            .cards
            .iter()
            .find(|c| c.action == "fast_forward")
            .unwrap();
        assert_eq!(fast.hold, HoldMode::KeepDown);
        assert!(!layout.changed);

        // One stored change: hide the scorecard and recolour mulligan.
        let settings = settings_with(|s| {
            let mut entry = BuiltinOverride::default();
            entry.hidden.push("scorecard".to_string());
            entry.cards.push(CardOverride {
                key: None,
                icon: None,
                action: "mulligan".to_string(),
                show_label: None,
                size: None,
                color: Some(CardColor::Danger),
                double_tap: None,
                hold: None,
            });
            s.overrides.insert("general".to_string(), entry);
        });
        let layout = settings.resolve_builtin(def, Template::General);
        assert!(layout.changed);
        assert!(!layout.cards.iter().any(|c| c.action == "scorecard"));
        let mulligan = layout
            .cards
            .iter()
            .find(|c| c.action == "mulligan")
            .unwrap();
        assert_eq!(mulligan.color, CardColor::Danger);
        assert!(mulligan.changed);
        // The default key stays derivable from the definition.
        assert_eq!(mulligan.key.map(|k| k.spec()), Some("ctrl+m".to_string()));
    }

    #[test]
    fn builtin_order_lists_first_then_the_rest() {
        let settings = settings_with(|s| {
            let entry = BuiltinOverride {
                order: vec!["rearm".to_string(), "mulligan".to_string()],
                ..Default::default()
            };
            s.overrides.insert("general".to_string(), entry);
        });
        let layout = settings.resolve_builtin(maxbogey(), Template::General);
        let actions: Vec<&str> = layout.cards.iter().map(|c| c.action.as_str()).collect();
        assert_eq!(actions[0], "rearm");
        assert_eq!(actions[1], "mulligan");
        // The rest keep the definition's order.
        assert_eq!(actions[2], "club_up");
    }

    #[test]
    fn custom_layouts_store_order_and_sizes_not_coordinates() {
        let layout = CustomLayout {
            id: "cl-000001".to_string(),
            name: "My round".to_string(),
            from: "general/gspro".to_string(),
            cards: Vec::new(),
            versions: vec![LayoutVersion {
                slot: DeviceSlot::PhonePortrait,
                cards: vec![
                    CardPlacement {
                        action: "mulligan".to_string(),
                        size: CardSize::Large,
                    },
                    CardPlacement {
                        action: "club_up".to_string(),
                        size: CardSize::Small,
                    },
                ],
            }],
        };
        let settings = settings_with(|s| s.custom_layouts.push(layout.clone()));
        assert_eq!(settings.custom_layouts.len(), 1);
        // A missing version derives from the closest stored one (here the
        // only one, same orientation on the other device).
        let version = layout.version_for(&settings, DeviceSlot::TabletPortrait);
        assert_eq!(version.cards.len(), 2);
        assert_eq!(version.cards[0].action, "mulligan");
        assert_eq!(version.cards[0].size, CardSize::Large);
        // And the landscape slot, with nothing stored for it, still derives.
        let version = layout.version_for(&settings, DeviceSlot::PhoneLandscape);
        assert_eq!(version.cards.len(), 2);
    }

    #[test]
    fn derive_ladder_is_orientation_then_device_then_any_then_builtin() {
        let layout = CustomLayout {
            id: "cl-x".to_string(),
            name: "x".to_string(),
            from: "general/pureplay".to_string(),
            cards: Vec::new(),
            versions: vec![LayoutVersion {
                slot: DeviceSlot::TabletLandscape,
                cards: vec![CardPlacement {
                    action: "mulligan".to_string(),
                    size: CardSize::Small,
                }],
            }],
        };
        let settings = settings_with(|s| s.custom_layouts.push(layout.clone()));
        // Same orientation (landscape) on the other device wins over the
        // same device's other orientation.
        let version = layout.version_for(&settings, DeviceSlot::PhoneLandscape);
        assert_eq!(version.cards.len(), 1);
        // Nothing specific matches portrait: any stored version (here the
        // tablet landscape one) still wins over the built-in.
        let version = layout.version_for(&settings, DeviceSlot::PhonePortrait);
        assert_eq!(version.cards.len(), 1);
        assert_eq!(version.cards[0].action, "mulligan");
        // With nothing stored at all, the built-in it was cloned from.
        let bare = CustomLayout {
            id: "cl-bare".to_string(),
            name: "bare".to_string(),
            from: "general/pureplay".to_string(),
            cards: Vec::new(),
            versions: Vec::new(),
        };
        let version = bare.version_for(&settings, DeviceSlot::PhonePortrait);
        assert!(version.cards.len() > 1);
        assert_eq!(version.cards[0].action, "club_up");
    }

    /// A custom layout is the same whichever simulator connects: the cards
    /// stay, only the keys they send change.
    #[test]
    fn a_custom_layout_is_used_whichever_simulator_is_connected() {
        let layout = CustomLayout {
            id: "cl-y".to_string(),
            name: "mine".to_string(),
            from: "general".to_string(),
            cards: Vec::new(),
            versions: vec![LayoutVersion {
                slot: DeviceSlot::PhonePortrait,
                cards: vec![
                    CardPlacement {
                        action: "mulligan".to_string(),
                        size: CardSize::Small,
                    },
                    CardPlacement {
                        action: "club_up".to_string(),
                        size: CardSize::Small,
                    },
                ],
            }],
        };
        let settings = settings_with(|s| {
            s.custom_layouts.push(layout.clone());
            s.active_layout = "cl-y".to_string();
        });
        let keys = |def: &SimDef| -> Vec<(String, Option<String>)> {
            let resolved = settings.resolve_active(def, DeviceSlot::PhonePortrait);
            assert_eq!(resolved.custom_id.as_deref(), Some("cl-y"));
            resolved
                .cards
                .iter()
                .map(|c| (c.action.clone(), c.key.map(|k| k.spec())))
                .collect()
        };
        let on_gspro = keys(gspro());
        assert_eq!(
            on_gspro[0],
            ("mulligan".to_string(), Some("ctrl+m".to_string()))
        );
        let on_maxbogey = keys(maxbogey());
        assert_eq!(
            on_maxbogey[0],
            ("mulligan".to_string(), Some("m".to_string()))
        );
        // MaxBogey has no club keys: the same card, disabled.
        assert_eq!(on_maxbogey[1], ("club_up".to_string(), None));
        assert_eq!(on_gspro.len(), on_maxbogey.len());
    }

    #[test]
    fn active_layout_picks_templates_and_falls_back() {
        let settings = settings_with(|s| s.active_layout = "putting".to_string());
        let resolved = settings.resolve_active(gspro(), DeviceSlot::PhonePortrait);
        assert_eq!(resolved.builtin_id.as_deref(), Some("putting"));
        assert!(resolved.cards.iter().any(|c| c.action == "putter"));
        assert!(resolved.cards.iter().all(|c| c.group == "aim"
            || ["putter", "hit_shot", "heat_map", "green_grid", "contours"]
                .contains(&c.action.as_str())));
        // An unknown custom id falls back to General.
        let settings = settings_with(|s| s.active_layout = "cl-nope".to_string());
        let resolved = settings.resolve_active(gspro(), DeviceSlot::PhonePortrait);
        assert_eq!(resolved.builtin_id.as_deref(), Some("general"));
    }

    #[test]
    fn a_full_builtin_id_resolves_like_its_template() {
        // The rows store the full id; it resolves against the connected
        // simulator like the template it names.
        let settings = settings_with(|s| s.active_layout = "putting/gspro".to_string());
        let resolved = settings.resolve_active(gspro(), DeviceSlot::PhonePortrait);
        assert_eq!(resolved.builtin_id.as_deref(), Some("putting"));
        // Another simulator connected: the same template, its own keys.
        let resolved = settings.resolve_active(maxbogey(), DeviceSlot::PhonePortrait);
        assert_eq!(resolved.builtin_id.as_deref(), Some("putting"));
        // A pair that is not a real built-in falls back to General.
        let settings = settings_with(|s| s.active_layout = "putting/nosuchsim".to_string());
        let resolved = settings.resolve_active(gspro(), DeviceSlot::PhonePortrait);
        assert_eq!(resolved.builtin_id.as_deref(), Some("general"));
    }

    #[test]
    fn normalize_clamps_the_limits_and_drops_unusable_entries() {
        let mut settings = RemoteSettings::default();
        // More layouts than the cap, duplicate ids, empty ids.
        for i in 0..(MAX_CUSTOM_LAYOUTS + 3) {
            settings.custom_layouts.push(CustomLayout {
                id: format!("cl-{i:06}"),
                name: format!("Layout {i}"),
                from: "general/gspro".to_string(),
                cards: Vec::new(),
                versions: Vec::new(),
            });
        }
        settings.custom_layouts.push(CustomLayout {
            id: "cl-000000".to_string(),
            name: "dup".to_string(),
            from: "general/gspro".to_string(),
            cards: Vec::new(),
            versions: Vec::new(),
        });
        // A version with two slots' worth and duplicate actions.
        settings.custom_layouts[0].versions = vec![
            LayoutVersion {
                slot: DeviceSlot::PhonePortrait,
                cards: vec![
                    CardPlacement {
                        action: "mulligan".to_string(),
                        size: CardSize::Small,
                    },
                    CardPlacement {
                        action: "mulligan".to_string(),
                        size: CardSize::Large,
                    },
                    CardPlacement {
                        action: String::new(),
                        size: CardSize::Small,
                    },
                ],
            },
            LayoutVersion {
                slot: DeviceSlot::PhonePortrait,
                cards: Vec::new(),
            },
        ];
        settings.normalize();
        assert_eq!(settings.custom_layouts.len(), MAX_CUSTOM_LAYOUTS);
        assert_eq!(settings.custom_layouts[0].versions.len(), 1);
        let actions: Vec<&str> = settings.custom_layouts[0].versions[0]
            .cards
            .iter()
            .map(|c| c.action.as_str())
            .collect();
        assert_eq!(actions, ["mulligan"]);
        // Names are clamped and never empty.
        settings.custom_layouts[1].name = "   ".to_string();
        settings.normalize();
        assert_eq!(settings.custom_layouts[1].name, "Layout");
    }

    #[test]
    fn normalize_clamps_double_tap_and_hold_delays() {
        // A hand-edited file must not be able to park the worker with an
        // enormous interval or delay: normalize clamps both to their bounds.
        let mut settings = RemoteSettings::default();
        let huge = DoubleTap {
            interval_ms: u64::MAX,
        };
        let long_hold = HoldMode::SendAfter {
            delay_ms: u64::MAX,
            key: super::super::keys::KeyCombo::parse("m").unwrap(),
        };
        settings.overrides.insert(
            "general/gspro".to_string(),
            BuiltinOverride {
                cards: vec![CardOverride {
                    action: "mulligan".to_string(),
                    key: None,
                    icon: None,
                    show_label: None,
                    size: None,
                    color: None,
                    double_tap: Some(huge),
                    hold: Some(long_hold),
                }],
                ..Default::default()
            },
        );
        settings.custom_layouts.push(CustomLayout {
            id: "cl-x".to_string(),
            name: "x".to_string(),
            from: "general/gspro".to_string(),
            cards: vec![CardOverride {
                action: "mulligan".to_string(),
                key: None,
                icon: None,
                show_label: None,
                size: None,
                color: None,
                double_tap: Some(DoubleTap {
                    interval_ms: MAX_DOUBLE_TAP_INTERVAL_MS + 1,
                }),
                hold: None,
            }],
            versions: Vec::new(),
        });
        settings.normalize();
        let entry = settings.overrides.get("general/gspro").unwrap();
        let card = &entry.cards[0];
        assert_eq!(
            card.double_tap.unwrap().interval_ms,
            MAX_DOUBLE_TAP_INTERVAL_MS
        );
        match card.hold.unwrap() {
            HoldMode::SendAfter { delay_ms, .. } => {
                assert_eq!(delay_ms, MAX_HOLD_DELAY_MS);
            }
            other => panic!("expected SendAfter, got {other:?}"),
        }
        let custom_card = &settings.custom_layouts[0].cards[0];
        assert_eq!(
            custom_card.double_tap.unwrap().interval_ms,
            MAX_DOUBLE_TAP_INTERVAL_MS
        );
    }

    #[test]
    fn malformed_entries_drop_alone() {
        let json = serde_json::json!({
            "Enabled": true,
            "BringToFront": false,
            "ActiveLayout": 42,
            "Overrides": {
                "general/gspro": { "Hidden": ["mulligan"], "Cards": "not a list" },
                "general/nope": 7
            },
            "CustomLayouts": [
                { "Id": "cl-ok", "Name": "ok", "From": "general/gspro" },
                "garbage",
                { "Id": "", "Name": "no id" }
            ]
        });
        let settings: RemoteSettings = serde_json::from_value(json).unwrap();
        // Enabled/BringToFront took; ActiveLayout (a number) fell back.
        assert!(settings.enabled);
        assert!(!settings.bring_to_front);
        assert_eq!(settings.active_layout, "");
        // The good override entry survived with its hidden list; the "Cards"
        // string dropped alone.
        let entry = settings.overrides.get("general/gspro").unwrap();
        assert_eq!(entry.hidden, ["mulligan"]);
        assert!(entry.cards.is_empty());
        // The good custom layout survived; garbage and the empty id go.
        assert_eq!(settings.custom_layouts.len(), 1);
        assert_eq!(settings.custom_layouts[0].id, "cl-ok");
    }

    #[test]
    fn serialize_round_trips_through_json() {
        let settings = settings_with(|s| {
            s.enabled = true;
            s.active_layout = "general".to_string();
            s.overrides.insert(
                "general/gspro".to_string(),
                BuiltinOverride {
                    hidden: vec!["scorecard".to_string()],
                    order: Vec::new(),
                    cards: vec![CardOverride {
                        key: None,
                        icon: None,
                        action: "mulligan".to_string(),
                        show_label: Some(false),
                        size: Some(CardSize::Wide),
                        color: Some(CardColor::Accent),
                        double_tap: Some(DoubleTap { interval_ms: 300 }),
                        hold: Some(HoldMode::KeepDown),
                    }],
                },
            );
        });
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["Enabled"], true);
        assert_eq!(json["BringToFront"], true);
        assert_eq!(json["Overrides"]["general/gspro"]["Hidden"][0], "scorecard");
        let back: RemoteSettings = serde_json::from_value(json).unwrap();
        assert_eq!(back, settings);
    }
}
