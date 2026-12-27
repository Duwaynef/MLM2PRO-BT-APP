//! The shared layout resolution both remote surfaces draw from: the phone
//! tab (part 2) and the PC editor (part 3) show the same cards in the same
//! order at the same size, so the arrangement lives here, not in either
//! surface.
//!
//! The approved preview rules:
//!
//! - upright (portrait): the aim pad is a strip across the bottom;
//! - sideways (landscape): the aim pad is the right half;
//! - the cards fill their area while that keeps them readable; below the
//!   minimum readable row height a surface scrolls vertically instead of
//!   squeezing the cards (the row height floors, it never compresses a
//!   label away);
//! - theme colours only, icons tinted by the theme (the surfaces paint, the
//!   core only says which token a card carries).

use super::cards::ResolvedCard;
use super::defs::{SimDef, Template};
use super::settings::{DeviceSlot, RemoteSettings, ResolvedLayout};

/// The four previewed versions, in the order the surfaces show them.
pub const PREVIEW_SLOTS: [(DeviceSlot, &str); 4] = [
    (DeviceSlot::PhonePortrait, "iPhone vertical"),
    (DeviceSlot::PhoneLandscape, "iPhone horizontal"),
    (DeviceSlot::TabletPortrait, "iPad vertical"),
    (DeviceSlot::TabletLandscape, "iPad horizontal"),
];

/// Where the aim pad sits in one version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AimPlacement {
    /// Upright: a strip across the bottom.
    BottomStrip,
    /// Sideways: the right half.
    RightHalf,
}

/// The aim pad's place for a slot: portrait puts it at the bottom,
/// landscape on the right.
pub fn aim_placement(slot: DeviceSlot) -> AimPlacement {
    match slot {
        DeviceSlot::PhonePortrait | DeviceSlot::TabletPortrait => AimPlacement::BottomStrip,
        DeviceSlot::PhoneLandscape | DeviceSlot::TabletLandscape => AimPlacement::RightHalf,
    }
}

/// One band of cards (a group of the definition), in the layout's order.
pub struct PreviewGroup {
    /// The group id from the definition (`clubs`, `aim`, ...).
    pub id: String,
    /// The label the surface shows.
    pub label: String,
    /// The group's cards, in order.
    pub cards: Vec<ResolvedCard>,
    /// The aim pad: placed by [`aim_placement`], not in the flow.
    pub is_aim: bool,
}

/// The cards of one version of one layout, grouped and placed.
pub struct PreviewLayout {
    /// The groups in the layout's order, the aim group among them (the
    /// surface moves it per [`AimPlacement`]).
    pub groups: Vec<PreviewGroup>,
    /// Where the aim pad goes in this version.
    pub aim: AimPlacement,
    /// The layout's label, for the surface's heading.
    pub label: String,
}

/// The group id of the aim pad. Every definition names it `aim`.
pub const AIM_GROUP: &str = "aim";

/// Resolve the active layout for one version into grouped, placed cards.
pub fn preview(settings: &RemoteSettings, def: &SimDef, slot: DeviceSlot) -> PreviewLayout {
    let layout = settings.resolve_active(def, slot);
    PreviewLayout::from_resolved(layout, def, slot)
}

impl PreviewLayout {
    /// Group a resolved layout. The group labels come from the definition so
    /// a band shows the definition's word; an unknown group id shows its id.
    pub fn from_resolved(layout: ResolvedLayout, def: &SimDef, slot: DeviceSlot) -> PreviewLayout {
        let mut groups: Vec<PreviewGroup> = Vec::new();
        for card in &layout.cards {
            let is_aim = card.group == AIM_GROUP;
            match groups.iter_mut().find(|g| g.id == card.group) {
                Some(group) => group.cards.push(card.clone()),
                None => groups.push(PreviewGroup {
                    id: card.group.clone(),
                    label: group_label_for(def, &card.group),
                    cards: vec![card.clone()],
                    is_aim,
                }),
            }
        }
        PreviewLayout {
            groups,
            aim: aim_placement(slot),
            label: layout.label,
        }
    }

    /// The cards that are not the aim pad, in order.
    pub fn flow_cards(&self) -> impl Iterator<Item = &ResolvedCard> {
        self.groups
            .iter()
            .filter(|g| !g.is_aim)
            .flat_map(|g| g.cards.iter())
    }

    /// The aim pad's cards, in order.
    pub fn aim_cards(&self) -> Option<&Vec<ResolvedCard>> {
        self.groups.iter().find(|g| g.is_aim).map(|g| &g.cards)
    }
}

/// What the left list marks one layout with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMarker {
    /// Nothing stored against the definition's defaults.
    None,
    /// Changes are stored (overrides or a custom layout's edits).
    Changed,
    /// The keys come from a community list, not the vendor.
    Unverified,
    /// The simulator publishes no keys at all.
    Empty,
}

impl LayoutMarker {
    /// The word the list shows ("" for [`LayoutMarker::None`]).
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Changed => "changed",
            Self::Unverified => "unverified",
            Self::Empty => "empty",
        }
    }
}

/// The marker for a simulator's General built-in: changed first (something
/// is stored against it), then unverified (community keys), then empty (the
/// simulator publishes no keys at all).
pub fn builtin_marker(settings: &RemoteSettings, def: &SimDef) -> LayoutMarker {
    if settings.builtin_changed(Template::General) {
        return LayoutMarker::Changed;
    }
    if !def.verified {
        return LayoutMarker::Unverified;
    }
    if publishes_no_keys(def) {
        return LayoutMarker::Empty;
    }
    LayoutMarker::None
}

/// Whether a definition carries no key at all.
pub fn publishes_no_keys(def: &SimDef) -> bool {
    def.keys.iter().all(|b| b.key.is_none())
}

/// A custom layout's marker: changed when any stored change differs from the
/// built-in it was cloned from (the clone snapshots, so a fresh clone is
/// "changed" against nothing — the surfaces compare the stored overrides of
/// its source instead).
pub fn custom_marker(settings: &RemoteSettings, custom_id: &str) -> LayoutMarker {
    let Some(layout) = settings.custom_layout(custom_id) else {
        return LayoutMarker::None;
    };
    let Some(template) = Template::parse(layout.from.split('/').next().unwrap_or("")) else {
        return LayoutMarker::None;
    };
    if settings.builtin_changed(template) {
        return LayoutMarker::Changed;
    }
    LayoutMarker::None
}

/// The definition's label for a group id ("" when unknown).
pub fn group_label_for(def: &SimDef, group_id: &str) -> String {
    def.groups()
        .iter()
        .find(|g| g.id == group_id)
        .map(|g| g.label.to_string())
        .unwrap_or_else(|| group_id.to_string())
}

/// The default key of one action in a definition (for the inspector's
/// "Use default").
pub fn default_key(def: &SimDef, action: &str) -> Option<super::keys::KeyCombo> {
    def.key_for(action)
}

/// Why a card is disabled — what its tooltip says — or `None` when it can
/// send a key. `def` is the connected simulator (`None`: nothing is
/// connected). A card with a key of its own is enabled whatever the
/// simulator.
pub fn disabled_reason(def: Option<&SimDef>, card: &super::cards::ResolvedCard) -> Option<String> {
    if card.has_key() {
        return None;
    }
    Some(match def {
        None => "Connect a simulator to use this button.".to_string(),
        Some(def) if def.is_generic() => {
            "This simulator is not one the remote has keys for.".to_string()
        }
        Some(def) if publishes_no_keys(def) => {
            format!("{} publishes no keyboard shortcuts.", def.label)
        }
        Some(def) => format!("{} has no keyboard shortcut for this button.", def.label),
    })
}

#[cfg(test)]
mod tests {
    use super::super::defs::{gspro, infinite_tees, muni_golf, pureplay};
    use super::super::settings::BuiltinOverride;
    use super::*;

    #[test]
    fn the_four_versions_are_the_two_devices_in_both_orientations() {
        let labels: Vec<&str> = PREVIEW_SLOTS.iter().map(|(_, l)| *l).collect();
        assert_eq!(
            labels,
            [
                "iPhone vertical",
                "iPhone horizontal",
                "iPad vertical",
                "iPad horizontal"
            ]
        );
        let slots: Vec<DeviceSlot> = PREVIEW_SLOTS.iter().map(|(s, _)| *s).collect();
        assert_eq!(slots.len(), 4, "every slot previewed once");
        for (i, a) in slots.iter().enumerate() {
            for b in &slots[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn upright_puts_the_aim_pad_at_the_bottom_and_sideways_on_the_right() {
        assert_eq!(
            aim_placement(DeviceSlot::PhonePortrait),
            AimPlacement::BottomStrip
        );
        assert_eq!(
            aim_placement(DeviceSlot::TabletPortrait),
            AimPlacement::BottomStrip
        );
        assert_eq!(
            aim_placement(DeviceSlot::PhoneLandscape),
            AimPlacement::RightHalf
        );
        assert_eq!(
            aim_placement(DeviceSlot::TabletLandscape),
            AimPlacement::RightHalf
        );
    }

    #[test]
    fn the_preview_groups_the_cards_and_keeps_the_order() {
        let settings = RemoteSettings::default();
        let p = preview(&settings, gspro(), DeviceSlot::PhonePortrait);
        assert_eq!(p.aim, AimPlacement::BottomStrip);
        let ids: Vec<&str> = p.groups.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(
            ids,
            ["clubs", "shot", "camera", "view", "menus", "aim", "other", "monitor"]
        );
        assert_eq!(
            p.groups.iter().find(|g| g.is_aim).unwrap().cards.len(),
            5,
            "the aim pad"
        );
        // The flow cards are everything but the aim pad, in order.
        let flow: Vec<&str> = p.flow_cards().map(|c| c.action.as_str()).collect();
        assert_eq!(flow.first().copied(), Some("club_up"));
        assert!(!flow.contains(&"aim_left"));
        // The labels come from the definition.
        assert_eq!(p.groups[0].label, "Clubs");
    }

    #[test]
    fn a_landscape_version_moves_only_the_placement() {
        let settings = RemoteSettings::default();
        let v = preview(&settings, gspro(), DeviceSlot::PhoneLandscape);
        assert_eq!(v.aim, AimPlacement::RightHalf);
        let ids: Vec<&str> = v.groups.iter().map(|g| g.id.as_str()).collect();
        assert!(ids.contains(&"aim"));
    }

    #[test]
    fn the_markers_follow_the_stored_changes_and_the_source() {
        let mut settings = RemoteSettings::default();
        assert_eq!(builtin_marker(&settings, gspro()), LayoutMarker::None);
        assert_eq!(
            builtin_marker(&settings, muni_golf()),
            LayoutMarker::Unverified
        );
        assert_eq!(
            builtin_marker(&settings, infinite_tees()),
            LayoutMarker::Empty
        );
        // A stored change makes it changed, even on an unverified one.
        settings.overrides.insert(
            "general".to_string(),
            BuiltinOverride {
                hidden: vec!["mulligan".to_string()],
                ..Default::default()
            },
        );
        assert_eq!(
            builtin_marker(&settings, muni_golf()),
            LayoutMarker::Changed
        );
        assert_eq!(LayoutMarker::Changed.label(), "changed");
        assert_eq!(LayoutMarker::None.label(), "");
    }

    #[test]
    fn a_custom_layout_marks_changed_only_through_its_source() {
        use super::super::settings::CustomLayout;
        let mut settings = RemoteSettings::default();
        let layout = CustomLayout {
            id: "cl-01".to_string(),
            name: "mine".to_string(),
            from: "general/gspro".to_string(),
            cards: Vec::new(),
            versions: Vec::new(),
        };
        settings.custom_layouts.push(layout);
        assert_eq!(custom_marker(&settings, "cl-01"), LayoutMarker::None);
        settings.overrides.insert(
            "general".to_string(),
            BuiltinOverride {
                order: vec!["mulligan".to_string()],
                ..Default::default()
            },
        );
        assert_eq!(custom_marker(&settings, "cl-01"), LayoutMarker::Changed);
        assert_eq!(custom_marker(&settings, "cl-missing"), LayoutMarker::None);
    }

    #[test]
    fn the_default_key_comes_from_the_definition() {
        assert!(default_key(gspro(), "mulligan").is_some());
        assert_eq!(default_key(gspro(), "mulligan").unwrap().spec(), "ctrl+m");
        assert_eq!(default_key(infinite_tees(), "club_up"), None);
        assert_eq!(default_key(gspro(), "no_such_action"), None);
    }

    #[test]
    fn pureplays_camera_group_is_its_own_band() {
        let settings = RemoteSettings::default();
        let p = preview(&settings, pureplay(), DeviceSlot::TabletPortrait);
        let ids: Vec<&str> = p.groups.iter().map(|g| g.id.as_str()).collect();
        assert!(ids.contains(&"camera"));
    }
}
