//! The MLM2XPRO driver: its descriptor, name filter, settings and settings
//! page. Everything on the wire is the shared V3 engine ([`super::v3`]),
//! which the MLM2PRO driver runs too on the V3 firmware.

pub(crate) mod filter;
pub mod settings;
mod ui;

pub use super::v3::mode;
use super::v3::monitor::{mode_capabilities, V3Monitor};
use crate::launch_monitor::{LaunchMonitorKind, MonitorDescriptor};
use std::sync::Arc;

pub use ui::Mlm2xProPanel;

pub const DESCRIPTOR: MonitorDescriptor = MonitorDescriptor {
    kind: LaunchMonitorKind::Mlm2xPro,
    vendor: "Rapsodo",
    display_name: "Rapsodo MLM2XPRO",
    short_name: "MLM2XPRO",
    capabilities: |settings| mode_capabilities(settings.monitors.mlm2xpro.connection_mode),
    create: |services| Arc::new(V3Monitor::new(services)),
    ui_panel: || Box::new(Mlm2xProPanel::default()),
};
