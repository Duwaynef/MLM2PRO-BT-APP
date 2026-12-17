//! Known launch monitors and how to create a driver for each.

use super::{
    mlm2pro, mlm2xpro, sgo, MonitorCapabilities, MonitorHandle, MonitorServices,
    MonitorUiPanel,
};
use crate::settings::AppSettings;
use serde::{Deserialize, Serialize};

/// Stable identity of a supported product. The variant name is what gets
/// serialized, so renaming one breaks saved settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LaunchMonitorKind {
    #[default]
    Mlm2Pro,
    /// Home and Omni.
    #[serde(rename = "SquareGolf")]
    Sgo,
    /// MLM2XPRO, a different protocol from the MLM2PRO's.
    Mlm2xPro,
    /// Exists only under `cargo test`: a stand-in for a second product,
    /// proving a driver can be registered and driven without touching shared
    /// code (see `crate::launch_monitor::mock_monitor`). Never in a release.
    #[cfg(test)]
    Mock,
}

#[derive(Debug, Clone, Copy)]
pub struct MonitorDescriptor {
    pub kind: LaunchMonitorKind,
    pub vendor: &'static str,
    pub display_name: &'static str,
    /// Name where space is tight, e.g. the title of the Home page's card.
    pub short_name: &'static str,
    /// One entry per operating mode.
    pub profiles: &'static [&'static MonitorCapabilities],
    /// The profile a driver created with these settings starts in.
    pub capabilities: fn(&AppSettings) -> &'static MonitorCapabilities,
    /// Must be called from within a Tokio runtime.
    pub create: fn(MonitorServices) -> MonitorHandle,
    /// The driver's part of the GUI. Never called in `--headless` runs.
    pub ui_panel: fn() -> Box<dyn MonitorUiPanel>,
}

impl MonitorDescriptor {
    /// Whether the monitor has a capability in any of its modes.
    pub fn supports(&self, capability: fn(&MonitorCapabilities) -> bool) -> bool {
        self.profiles.iter().any(|profile| capability(profile))
    }
}

#[derive(Debug, Default)]
pub struct MonitorRegistry {
    entries: Vec<MonitorDescriptor>,
}

impl MonitorRegistry {
    /// Registry holding every built-in driver.
    pub fn with_defaults() -> Self {
        let mut registry = Self::default();
        registry.register(mlm2pro::DESCRIPTOR);
        registry.register(sgo::DESCRIPTOR);
        registry.register(mlm2xpro::DESCRIPTOR);
        registry
    }

    /// Add a driver, replacing any earlier one of the same kind.
    pub fn register(&mut self, descriptor: MonitorDescriptor) {
        self.entries.retain(|d| d.kind != descriptor.kind);
        self.entries.push(descriptor);
    }

    pub fn descriptors(&self) -> &[MonitorDescriptor] {
        &self.entries
    }

    pub fn descriptor(&self, kind: LaunchMonitorKind) -> Option<&MonitorDescriptor> {
        self.entries.iter().find(|d| d.kind == kind)
    }

    /// Create the driver for `kind`, or `None` if none is registered.
    pub fn create(
        &self,
        kind: LaunchMonitorKind,
        services: MonitorServices,
    ) -> Option<MonitorHandle> {
        self.descriptor(kind).map(|d| (d.create)(services))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_registered_once() {
        let mut registry = MonitorRegistry::with_defaults();
        registry.register(mlm2pro::DESCRIPTOR);
        assert_eq!(registry.descriptors().len(), 3);
        assert!(registry.descriptor(LaunchMonitorKind::Sgo).is_some());
        let descriptor = registry.descriptor(LaunchMonitorKind::default()).unwrap();
        assert_eq!(descriptor.display_name, "Rapsodo MLM2PRO");
        assert!(MonitorRegistry::default()
            .descriptor(LaunchMonitorKind::Mlm2Pro)
            .is_none());
    }

    #[test]
    fn kind_serializes_as_its_stable_name() {
        for (kind, name) in [
            (LaunchMonitorKind::Mlm2Pro, r#""Mlm2Pro""#),
            (LaunchMonitorKind::Sgo, r#""SquareGolf""#),
            (LaunchMonitorKind::Mlm2xPro, r#""Mlm2xPro""#),
        ] {
            assert_eq!(serde_json::to_string(&kind).unwrap(), name);
            let parsed: LaunchMonitorKind = serde_json::from_str(name).unwrap();
            assert_eq!(parsed, kind);
        }
    }
}
