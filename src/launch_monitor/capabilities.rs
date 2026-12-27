//! What a launch monitor can do, so generic code never has to ask which one it is.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Ble,
    Wifi,
    /// A USB network link (e.g. the MLM2PRO's RNDIS gadget).
    Usb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorCapabilities {
    pub transports: &'static [TransportKind],
    /// The app can put the device on a Wi-Fi network.
    pub wifi_provisioning: bool,
    /// Live camera streams while connected.
    pub live_video: bool,
    /// Clips of a shot can be downloaded afterwards.
    pub shot_video_download: bool,
    /// Camera angles recorded per shot.
    pub shot_video_angles: u8,
    /// The unit is levelled/aligned in the app before a session.
    pub alignment: bool,
    /// The device wants to know the player's club and handedness.
    pub player_sync: bool,
    /// The simulator may arm the device.
    pub remote_arm: bool,
    /// The driver reports a ball state (`BallWait::ball`) while it waits for
    /// a shot: the floating ball pill and its Settings rows need it.
    pub ball_status: bool,
}

impl MonitorCapabilities {
    /// Nothing at all, e.g. when no driver is known.
    pub const NONE: Self = Self {
        transports: &[],
        wifi_provisioning: false,
        live_video: false,
        shot_video_download: false,
        shot_video_angles: 0,
        alignment: false,
        player_sync: false,
        remote_arm: false,
        ball_status: false,
    };
}
