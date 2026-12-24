//! Whose unit the V3 engine runs.
//!
//! The V3 transports (Bluetooth, the Wi-Fi join plus the LAN data plane, and
//! USB) are the same for every unit that speaks V3. Two drivers run them:
//!
//! * the MLM2XPRO driver for an MLM2XPRO (`MLM2-M2X...`);
//! * the MLM2PRO driver for an MLM2PRO on the V3 firmware (`MLM2-M2P...`, FW
//!   6.0.9 and later). That unit IS an MLM2PRO: the app keeps calling it one,
//!   keeps its Alignment and Shot Replays buttons, its connection mode, its
//!   Wi-Fi and — above all — its link cache, whose licence the unit already
//!   holds from the MLM2PRO's earlier CoAP exchange (the 2026-12-21 log: the
//!   MLM2XPRO cache's freshly minted profile drew `10001` code 4 "license not
//!   recovered", while the MLM2PRO cache for the same serial had
//!   `CoapSent: true`).
//!
//! [`V3Identity`] is the one place that tells the engine which driver's
//! settings it reads and writes.

use super::ball::BallType;
use super::mode::ConnectionMode;
use crate::launch_monitor::mlm::auto;
use crate::launch_monitor::mlm::profile::LinkProfile;
use crate::launch_monitor::mlm2pro::settings::BallType as ProBallType;
use crate::settings::AppSettings;
use std::collections::BTreeMap;

/// Whose unit the V3 engine runs (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum V3Identity {
    /// An MLM2XPRO, run by its own driver with its own settings.
    #[default]
    Mlm2xPro,
    /// An MLM2PRO on the V3 firmware, run inside the MLM2PRO driver with the
    /// MLM2PRO's settings.
    Mlm2Pro,
}

impl V3Identity {
    /// The driver this engine runs for.
    pub fn kind(self) -> crate::launch_monitor::LaunchMonitorKind {
        use crate::launch_monitor::LaunchMonitorKind;
        match self {
            Self::Mlm2xPro => LaunchMonitorKind::Mlm2xPro,
            Self::Mlm2Pro => LaunchMonitorKind::Mlm2Pro,
        }
    }

    /// The engine's lines and notices are written for the MLM2XPRO; for an
    /// MLM2PRO the model name in them is the MLM2PRO's.
    pub fn brand(self, text: &str) -> String {
        match self {
            Self::Mlm2xPro => text.to_string(),
            Self::Mlm2Pro => text.replace("MLM2XPRO", "MLM2PRO"),
        }
    }

    /// The V3 transport: the MLM2XPRO's own setting, or the one the user
    /// chose for the MLM2PRO (Wi-Fi stays Wi-Fi).
    pub fn mode(self, settings: &AppSettings) -> ConnectionMode {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.connection_mode,
            Self::Mlm2Pro => auto::v3_mode_for(settings.monitors.mlm2pro.connection_mode),
        }
    }

    /// The ball the unit is told, in the V3 codes.
    pub fn ball_type(self, settings: &AppSettings) -> BallType {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.ball_type,
            Self::Mlm2Pro => v3_ball(settings.monitors.mlm2pro.ball_type),
        }
    }

    /// The Tracking Mode the unit is told: Indoor (0) or Outdoor (1).
    /// MLM2PRO reads `AlgoMode`; MLM2XPRO reads its own `TrackingMode`.
    pub fn tracking_mode(self, settings: &AppSettings) -> i32 {
        use crate::launch_monitor::mlm2pro::settings::tracking_mode as clamp;
        match self {
            Self::Mlm2xPro => clamp(settings.monitors.mlm2xpro.tracking_mode),
            Self::Mlm2Pro => clamp(settings.monitors.mlm2pro.native_wifi.algo_mode),
        }
    }

    /// Mutable reference to the Tracking Mode setting for this identity.
    pub fn tracking_mode_mut(self, settings: &mut AppSettings) -> &mut i32 {
        match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.tracking_mode,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.native_wifi.algo_mode,
        }
    }

    /// The per-serial link profiles this driver keeps.
    pub fn link_cache(self, settings: &AppSettings) -> BTreeMap<String, LinkProfile> {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.link_cache.clone(),
            Self::Mlm2Pro => settings.monitors.mlm2pro.native_wifi.link_cache.clone(),
        }
    }

    /// Save what an attempt learned about a unit's link. The MLM2PRO's
    /// cache keeps its CoAP state: a profile the unit already took stays
    /// marked as sent.
    pub fn save_profile(self, settings: &mut AppSettings, serial: &str, profile: LinkProfile) {
        let cache = match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.link_cache,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.native_wifi.link_cache,
        };
        let mut profile = profile;
        if let Some(old) = cache.get(serial) {
            if old.same_keys(&profile) {
                profile.coap_sent |= old.coap_sent;
            }
        }
        cache.insert(serial.to_string(), profile);
    }

    /// Remember where an already cached unit was found, keys untouched. A
    /// unit with no cache entry has nothing to keep it in: an unproven
    /// profile is never created for the sake of an address.
    pub fn save_address(self, settings: &mut AppSettings, serial: &str, ip: &str) {
        let cache = match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.link_cache,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.native_wifi.link_cache,
        };
        if let Some(entry) = cache.get_mut(serial) {
            entry.last_known_ip = ip.to_string();
        }
    }

    /// The Bluetooth scan filter: each device's own name prefixes with the
    /// V3 characteristics every unit must offer.
    pub fn scan_filter(self, name: &str, auto_scan: bool) -> crate::ble::DeviceFilter {
        use crate::launch_monitor::mlm::{mlm2pro, mlm2xpro};
        match self {
            Self::Mlm2Pro => mlm2pro::filter::mlm2pro_v3_filter(),
            Self::Mlm2xPro if auto_scan => mlm2xpro::filter::auto_filter(name),
            Self::Mlm2xPro => mlm2xpro::filter::filter(name),
        }
    }

    /// The JSON pointer prefix for this identity's settings section.
    pub fn settings_prefix(self) -> &'static str {
        match self {
            Self::Mlm2xPro => "/Monitors/Mlm2xPro",
            Self::Mlm2Pro => "/Monitors/Mlm2Pro",
        }
    }

    /// Alignment hold status banner text for this identity.
    pub fn align_status(self) -> &'static str {
        match self {
            Self::Mlm2Pro => "CONNECTED, ALIGN YOUR MLM2PRO",
            Self::Mlm2xPro => "CONNECTED, ALIGN YOUR MLM2XPRO",
        }
    }

    /// Seconds until the unit sleeps and switches off; zero for either
    /// leaves the unit's own times.
    pub fn sleep_seconds(self, settings: &AppSettings) -> (u32, u32) {
        match self {
            Self::Mlm2xPro => (
                settings.monitors.mlm2xpro.sleep_seconds,
                settings.monitors.mlm2xpro.turn_off_seconds,
            ),
            Self::Mlm2Pro => (
                settings.monitors.mlm2pro.sleep_seconds,
                settings.monitors.mlm2pro.turn_off_seconds,
            ),
        }
    }

    /// Mutable references to `(sleep_seconds, turn_off_seconds)`.
    pub fn sleep_seconds_mut(self, settings: &mut AppSettings) -> (&mut u32, &mut u32) {
        match self {
            Self::Mlm2xPro => (
                &mut settings.monitors.mlm2xpro.sleep_seconds,
                &mut settings.monitors.mlm2xpro.turn_off_seconds,
            ),
            Self::Mlm2Pro => (
                &mut settings.monitors.mlm2pro.sleep_seconds,
                &mut settings.monitors.mlm2pro.turn_off_seconds,
            ),
        }
    }

    /// Whether the unit hears the simulator's club.
    pub fn send_club_selection(self, settings: &AppSettings) -> bool {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.send_club_selection,
            Self::Mlm2Pro => settings.monitors.mlm2pro.send_club_selection,
        }
    }

    /// Mutable reference to `send_club_selection`.
    pub fn send_club_selection_mut(self, settings: &mut AppSettings) -> &mut bool {
        match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.send_club_selection,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.send_club_selection,
        }
    }

    /// Air pressure (hPa) and temperature (°C) for the session info.
    pub fn air(self, settings: &AppSettings) -> (f64, f64) {
        match self {
            Self::Mlm2xPro => (
                settings.monitors.mlm2xpro.barometer,
                settings.monitors.mlm2xpro.temperature,
            ),
            Self::Mlm2Pro => (
                settings.monitors.mlm2pro.barometer,
                settings.monitors.mlm2pro.temperature,
            ),
        }
    }

    /// Mutable references to `(barometer, temperature)`.
    pub fn air_mut(self, settings: &mut AppSettings) -> (&mut f64, &mut f64) {
        match self {
            Self::Mlm2xPro => (
                &mut settings.monitors.mlm2xpro.barometer,
                &mut settings.monitors.mlm2xpro.temperature,
            ),
            Self::Mlm2Pro => (
                &mut settings.monitors.mlm2pro.barometer,
                &mut settings.monitors.mlm2pro.temperature,
            ),
        }
    }

    /// Whether the experimental ball position video window is enabled.
    pub fn show_ball_position_video(self, settings: &AppSettings) -> bool {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.show_ball_position_video,
            Self::Mlm2Pro => settings.monitors.mlm2pro.show_ball_position_video,
        }
    }

    /// Mutable reference to `show_ball_position_video`.
    pub fn show_ball_position_video_mut(self, settings: &mut AppSettings) -> &mut bool {
        match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.show_ball_position_video,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.show_ball_position_video,
        }
    }

    /// Saved placement for the ball position video window.
    pub fn ball_video_window(self, settings: &AppSettings) -> &crate::ui::window_place::SavedPlace {
        match self {
            Self::Mlm2xPro => &settings.monitors.mlm2xpro.ball_video_window,
            Self::Mlm2Pro => &settings.monitors.mlm2pro.ball_video_window,
        }
    }

    /// Mutable reference to the saved placement for the ball position video window.
    pub fn ball_video_window_mut(
        self,
        settings: &mut AppSettings,
    ) -> &mut crate::ui::window_place::SavedPlace {
        match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.ball_video_window,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.ball_video_window,
        }
    }

    /// Clamped close delay (seconds) for the ball position video window.
    pub fn ball_video_close_delay(self, settings: &AppSettings) -> f64 {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.ball_video_close_delay(),
            Self::Mlm2Pro => settings.monitors.mlm2pro.ball_video_close_delay(),
        }
    }

    /// Mutable reference to `ball_video_close_delay`.
    pub fn ball_video_close_delay_mut(self, settings: &mut AppSettings) -> &mut f64 {
        match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.ball_video_close_delay,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.ball_video_close_delay,
        }
    }

    /// Whether the ball position video stays open after the ball is ready.
    pub fn ball_video_stay_open(self, settings: &AppSettings) -> bool {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.ball_video_stay_open,
            Self::Mlm2Pro => settings.monitors.mlm2pro.ball_video_stay_open,
        }
    }

    /// Mutable reference to `ball_video_stay_open`.
    pub fn ball_video_stay_open_mut(self, settings: &mut AppSettings) -> &mut bool {
        match self {
            Self::Mlm2xPro => &mut settings.monitors.mlm2xpro.ball_video_stay_open,
            Self::Mlm2Pro => &mut settings.monitors.mlm2pro.ball_video_stay_open,
        }
    }

    /// The file name prefix of a downloaded shot clip.
    pub fn clip_prefix(self) -> &'static str {
        match self {
            Self::Mlm2xPro => "mlm2xpro-shot-",
            Self::Mlm2Pro => "mlm2pro-shot-",
        }
    }

    /// The user's extra name filter for the Bluetooth scan.
    pub fn name_filter(self, settings: &AppSettings) -> String {
        match self {
            Self::Mlm2xPro => settings.monitors.mlm2xpro.device_name_filter.clone(),
            // The MLM2PRO's own "MLM2-" default would match an MLM2XPRO too;
            // the MLM2PRO filter's name prefixes pick the unit instead.
            Self::Mlm2Pro => String::new(),
        }
    }
}

/// The MLM2PRO's ball in the V3 codes.
pub fn v3_ball(ball: ProBallType) -> BallType {
    match ball {
        ProBallType::Premium => BallType::Premium,
        ProBallType::Range => BallType::Range,
        ProBallType::ChromeSoftX => BallType::CallawayChromeSoftX,
        ProBallType::ProV1 => BallType::TitleistProV1,
        ProBallType::ProV1x => BallType::TitleistProV1X,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::mlm2pro::ConnectionMode as Pro;

    #[test]
    fn the_mlm2pro_identity_reads_the_mlm2pro_settings() {
        let mut s = AppSettings::default();
        s.monitors.mlm2pro.connection_mode = Pro::NativeWifi;
        s.monitors.mlm2xpro.connection_mode = ConnectionMode::Bluetooth;
        s.monitors.mlm2pro.ball_type = ProBallType::ProV1x;
        let profile = LinkProfile {
            comm_seed: "pro".into(),
            coap_sent: true,
            ..LinkProfile::default()
        };
        s.monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .insert("S1".into(), profile.clone());
        s.monitors.mlm2xpro.link_cache.insert(
            "S1".into(),
            LinkProfile {
                comm_seed: "xpro".into(),
                ..LinkProfile::default()
            },
        );

        let pro = V3Identity::Mlm2Pro;
        assert_eq!(pro.mode(&s), ConnectionMode::Wifi, "Wi-Fi stays Wi-Fi");
        assert_eq!(pro.ball_type(&s), BallType::TitleistProV1X);
        assert_eq!(
            pro.link_cache(&s).get("S1"),
            Some(&profile),
            "the licence the unit holds"
        );
        assert_eq!(
            pro.brand("The MLM2XPRO answered nothing"),
            "The MLM2PRO answered nothing"
        );
        assert!(pro.name_filter(&s).is_empty());

        // Each identity reads its own per-device settings; MLM2PRO defaults
        // match its previous fixed values (sleep 0/0, club true, air 1013.25/21).
        s.monitors.mlm2xpro.sleep_seconds = 600;
        s.monitors.mlm2xpro.turn_off_seconds = 900;
        s.monitors.mlm2xpro.send_club_selection = false;
        s.monitors.mlm2xpro.barometer = 990.0;
        s.monitors.mlm2xpro.temperature = 5.0;
        assert_eq!(
            pro.sleep_seconds(&s),
            (0, 0),
            "MLM2PRO default keeps the unit's own times"
        );
        assert!(
            pro.send_club_selection(&s),
            "MLM2PRO default sends club selection"
        );
        assert_eq!(
            pro.air(&s),
            (1013.25, 21.0),
            "MLM2PRO default matches V2 air"
        );
        assert_eq!(pro.clip_prefix(), "mlm2pro-shot-");

        // Changing MLM2PRO's own keys reaches MLM2PRO without affecting MLM2XPRO.
        s.monitors.mlm2pro.sleep_seconds = 120;
        s.monitors.mlm2pro.turn_off_seconds = 240;
        s.monitors.mlm2pro.send_club_selection = false;
        s.monitors.mlm2pro.barometer = 1005.0;
        s.monitors.mlm2pro.temperature = 18.0;
        assert_eq!(pro.sleep_seconds(&s), (120, 240));
        assert!(!pro.send_club_selection(&s));
        assert_eq!(pro.air(&s), (1005.0, 18.0));

        let xpro = V3Identity::Mlm2xPro;
        assert_eq!(xpro.sleep_seconds(&s), (600, 900));
        assert!(!xpro.send_club_selection(&s));
        assert_eq!(xpro.air(&s), (990.0, 5.0));
        assert_eq!(xpro.clip_prefix(), "mlm2xpro-shot-");
        assert_eq!(xpro.mode(&s), ConnectionMode::Bluetooth);
        assert_eq!(
            xpro.link_cache(&s).get("S1").map(|p| p.comm_seed.as_str()),
            Some("xpro")
        );
        assert_eq!(xpro.brand("MLM2XPRO: x"), "MLM2XPRO: x");
    }

    #[test]
    fn saving_keeps_the_coap_state_of_the_same_keys() {
        let mut s = AppSettings::default();
        let held = LinkProfile {
            comm_seed: "k".into(),
            session_seed_a: "a".into(),
            coap_sent: true,
            ..LinkProfile::default()
        };
        s.monitors
            .mlm2pro
            .native_wifi
            .link_cache
            .insert("S1".into(), held.clone());
        let again = LinkProfile {
            coap_sent: false,
            last_known_ip: "10.0.0.2".into(),
            ..held.clone()
        };
        V3Identity::Mlm2Pro.save_profile(&mut s, "S1", again);
        let saved = &s.monitors.mlm2pro.native_wifi.link_cache["S1"];
        assert!(saved.coap_sent, "the same keys stay marked as sent");
        assert_eq!(saved.last_known_ip, "10.0.0.2");
        // New keys are a new licence: not sent until the exchange runs.
        let fresh = LinkProfile {
            comm_seed: "other".into(),
            ..LinkProfile::default()
        };
        V3Identity::Mlm2Pro.save_profile(&mut s, "S1", fresh);
        assert!(!s.monitors.mlm2pro.native_wifi.link_cache["S1"].coap_sent);
        assert!(
            s.monitors.mlm2xpro.link_cache.is_empty(),
            "the MLM2XPRO cache is untouched"
        );
    }

    #[test]
    fn every_mlm2pro_ball_has_its_v3_code() {
        for ball in ProBallType::ALL {
            assert_eq!(v3_ball(ball).is_rpt(), ball.is_rpt(), "{ball:?}");
        }
    }
}
