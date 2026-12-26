//! Platform-neutral link-quality monitor for USB and Wi-Fi connections.
//!
//! Tracks unexpected drops, file-transfer chunk timeouts, USB adapter
//! re-enumerations, and degraded USB link speeds (Full/Low). Verdicts are
//! tracked separately per mode (Bluetooth has none).

use super::usb_link_info::UsbSpeed;
use super::v3::mode::ConnectionMode;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Sliding window for drop and chunk-timeout counts.
pub const WINDOW: Duration = Duration::from_secs(10 * 60);
/// Unexpected drops inside [`WINDOW`] that trigger a warning.
pub const DROP_THRESHOLD: usize = 3;
/// File-transfer chunk timeouts inside [`WINDOW`] that trigger a warning.
pub const CHUNK_TIMEOUT_THRESHOLD: usize = 3;

/// Transports that have link-quality verdicts. Bluetooth has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkTransport {
    Usb,
    Wifi,
}

impl LinkTransport {
    pub fn from_mode(mode: ConnectionMode) -> Option<Self> {
        match mode {
            ConnectionMode::Usb => Some(Self::Usb),
            ConnectionMode::Wifi => Some(Self::Wifi),
            ConnectionMode::Bluetooth => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Usb => "usb",
            Self::Wifi => "wifi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::Wifi => "Wi-Fi",
        }
    }
}

/// An unstable-connection verdict with the numbers behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnstableVerdict {
    pub transport: LinkTransport,
    pub reason: String,
    pub drops: usize,
    pub chunk_timeouts: usize,
    pub usb_reenumerations: usize,
    pub degraded_speed: Option<UsbSpeed>,
}

impl UnstableVerdict {
    /// Plain-English notice text shown on desktop and phone/tablet.
    pub fn notice_text(&self) -> String {
        match self.transport {
            LinkTransport::Usb => format!(
                "USB connection unstable: {}. Try a different USB port or cable, and avoid hubs or extension cables.",
                self.reason
            ),
            LinkTransport::Wifi => format!(
                "Wi-Fi connection unstable: {}. Move the unit closer to the router or check the Wi-Fi signal.",
                self.reason
            ),
        }
    }

    /// One plain-English log line with the verdict and counts.
    pub fn log_line(&self) -> String {
        let speed = self
            .degraded_speed
            .map(|s| s.label())
            .unwrap_or("ok/unknown");
        format!(
            "Link quality warning ({}): {} (drops={}/10m, chunk_timeouts={}/10m, usb_reenums={}, usb_speed={})",
            self.transport.label(),
            self.reason,
            self.drops,
            self.chunk_timeouts,
            self.usb_reenumerations,
            speed
        )
    }
}

#[derive(Debug, Default)]
struct ModeStats {
    drops: VecDeque<Instant>,
    chunk_timeouts: VecDeque<Instant>,
    usb_reenumerations: usize,
    degraded_speed: Option<UsbSpeed>,
    degraded_speed_mbps: Option<String>,
    warned_this_session: bool,
}

impl ModeStats {
    fn prune(&mut self, now: Instant) {
        while self
            .drops
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > WINDOW)
        {
            self.drops.pop_front();
        }
        while self
            .chunk_timeouts
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > WINDOW)
        {
            self.chunk_timeouts.pop_front();
        }
    }

    fn evaluate(&mut self, transport: LinkTransport, now: Instant) -> Option<UnstableVerdict> {
        self.prune(now);
        let drops = self.drops.len();
        let chunk_timeouts = self.chunk_timeouts.len();
        let usb_reenumerations = if transport == LinkTransport::Usb {
            self.usb_reenumerations
        } else {
            0
        };
        let degraded_speed = if transport == LinkTransport::Usb {
            self.degraded_speed
        } else {
            None
        };

        let reason = if usb_reenumerations >= 1 {
            "USB adapter re-enumerated".to_string()
        } else if let Some(speed) = degraded_speed {
            match self
                .degraded_speed_mbps
                .as_deref()
                .or_else(|| speed.typical_mbps_text())
            {
                Some(mbps) => format!("negotiated at {} ({mbps} Mbit/s)", speed.label()),
                None => format!("negotiated at {}", speed.label()),
            }
        } else if drops >= DROP_THRESHOLD {
            format!("{drops} drops in 10 minutes")
        } else if chunk_timeouts >= CHUNK_TIMEOUT_THRESHOLD {
            format!("{chunk_timeouts} chunk timeouts in 10 minutes")
        } else {
            return None;
        };

        Some(UnstableVerdict {
            transport,
            reason,
            drops,
            chunk_timeouts,
            usb_reenumerations,
            degraded_speed,
        })
    }
}

/// Separate link-quality trackers for USB and Wi-Fi.
#[derive(Debug, Default)]
pub struct LinkQualityMonitor {
    usb: ModeStats,
    wifi: ModeStats,
    /// True once a USB link has been seen in this session.
    usb_seen: bool,
    /// True if the USB link disappeared after having been seen.
    usb_went_missing: bool,
}

impl LinkQualityMonitor {
    fn stats_mut(&mut self, transport: LinkTransport) -> &mut ModeStats {
        match transport {
            LinkTransport::Usb => &mut self.usb,
            LinkTransport::Wifi => &mut self.wifi,
        }
    }

    /// Unexpected drops of `transport` inside [`WINDOW`], read-only.
    pub fn drops_in_window(&self, transport: LinkTransport, now: Instant) -> usize {
        let stats = match transport {
            LinkTransport::Usb => &self.usb,
            LinkTransport::Wifi => &self.wifi,
        };
        stats
            .drops
            .iter()
            .filter(|at| now.saturating_duration_since(**at) <= WINDOW)
            .count()
    }

    pub fn record_drop(
        &mut self,
        transport: LinkTransport,
        now: Instant,
    ) -> Option<UnstableVerdict> {
        let stats = self.stats_mut(transport);
        stats.drops.push_back(now);
        stats.evaluate(transport, now)
    }

    pub fn record_chunk_timeout(
        &mut self,
        transport: LinkTransport,
        now: Instant,
    ) -> Option<UnstableVerdict> {
        let stats = self.stats_mut(transport);
        stats.chunk_timeouts.push_back(now);
        stats.evaluate(transport, now)
    }

    /// Record the negotiated USB speed. Only Full or Low triggers a verdict.
    pub fn record_usb_speed(
        &mut self,
        speed: UsbSpeed,
        speed_mbps: Option<&str>,
        now: Instant,
    ) -> Option<UnstableVerdict> {
        if speed.is_degraded() {
            self.usb.degraded_speed = Some(speed);
            self.usb.degraded_speed_mbps = speed_mbps.map(str::to_string);
        } else if speed != UsbSpeed::Unknown {
            self.usb.degraded_speed = None;
            self.usb.degraded_speed_mbps = None;
        }
        self.usb.evaluate(LinkTransport::Usb, now)
    }

    /// Note that the USB probe did not find a link on this attempt.
    pub fn record_usb_probe_missing(&mut self) {
        if self.usb_seen {
            self.usb_went_missing = true;
        }
    }

    /// Note that the USB probe found a link. Counts as a re-enumeration if the
    /// adapter disappeared and returned or if its interface/address changed.
    pub fn record_usb_probe_found(
        &mut self,
        adapter_changed: bool,
        now: Instant,
    ) -> Option<UnstableVerdict> {
        if self.usb_seen && (self.usb_went_missing || adapter_changed) {
            self.usb.usb_reenumerations = self.usb.usb_reenumerations.saturating_add(1);
        }
        self.usb_seen = true;
        self.usb_went_missing = false;
        self.usb.evaluate(LinkTransport::Usb, now)
    }

    /// Returns `true` the first time a warning is shown for `transport` in
    /// this app session, and `false` on subsequent calls.
    pub fn take_session_warning_slot(&mut self, transport: LinkTransport) -> bool {
        let stats = self.stats_mut(transport);
        if stats.warned_this_session {
            false
        } else {
            stats.warned_this_session = true;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_drops_within_ten_minutes_warn_and_older_drops_expire() {
        let t0 = Instant::now();
        let mut m = LinkQualityMonitor::default();
        assert!(m.record_drop(LinkTransport::Wifi, t0).is_none());
        assert!(m
            .record_drop(LinkTransport::Wifi, t0 + Duration::from_secs(60))
            .is_none());
        let v = m
            .record_drop(LinkTransport::Wifi, t0 + Duration::from_secs(120))
            .expect("3 drops should warn");
        assert_eq!(v.transport, LinkTransport::Wifi);
        assert_eq!(v.drops, 3);
        assert!(v
            .notice_text()
            .contains("Wi-Fi connection unstable: 3 drops in 10 minutes."));
        assert!(v
            .notice_text()
            .contains("Move the unit closer to the router"));
        assert!(v.log_line().contains("drops=3/10m"));

        // Drops outside the 10-minute window expire.
        let mut m2 = LinkQualityMonitor::default();
        assert!(m2.record_drop(LinkTransport::Wifi, t0).is_none());
        assert!(m2
            .record_drop(LinkTransport::Wifi, t0 + Duration::from_secs(60))
            .is_none());
        assert!(m2
            .record_drop(LinkTransport::Wifi, t0 + WINDOW + Duration::from_secs(1))
            .is_none());
    }

    #[test]
    fn usb_and_wifi_verdicts_are_separate() {
        let t0 = Instant::now();
        let mut m = LinkQualityMonitor::default();
        assert!(m.record_drop(LinkTransport::Usb, t0).is_none());
        assert!(m.record_drop(LinkTransport::Usb, t0).is_none());
        assert!(m.record_drop(LinkTransport::Wifi, t0).is_none());
        assert!(m.record_drop(LinkTransport::Wifi, t0).is_none());
        let v = m
            .record_drop(LinkTransport::Usb, t0)
            .expect("USB hits 3 drops");
        assert_eq!(v.transport, LinkTransport::Usb);
        assert!(v.notice_text().contains("USB connection unstable"));
        assert!(v.notice_text().contains("avoid hubs or extension cables"));

        // Session warning slot is also per transport.
        assert!(m.take_session_warning_slot(LinkTransport::Usb));
        assert!(!m.take_session_warning_slot(LinkTransport::Usb));
        assert!(m.take_session_warning_slot(LinkTransport::Wifi));
    }

    #[test]
    fn usb_reenumeration_and_degraded_speed_trigger_immediately() {
        let t0 = Instant::now();
        let mut m = LinkQualityMonitor::default();
        assert!(m.record_usb_probe_found(false, t0).is_none());
        m.record_usb_probe_missing();
        let v = m
            .record_usb_probe_found(false, t0 + Duration::from_secs(5))
            .expect("disappear + return warns");
        assert_eq!(v.usb_reenumerations, 1);
        assert!(v.reason.contains("re-enumerated"));

        let mut m2 = LinkQualityMonitor::default();
        assert!(m2
            .record_usb_speed(UsbSpeed::High, Some("480"), t0)
            .is_none());
        let v2 = m2
            .record_usb_speed(UsbSpeed::Full, Some("12"), t0 + Duration::from_secs(1))
            .expect("Full Speed warns");
        assert_eq!(v2.degraded_speed, Some(UsbSpeed::Full));
        assert!(v2.reason.contains("Full Speed"));

        let mut m3 = LinkQualityMonitor::default();
        let v3 = m3
            .record_usb_speed(UsbSpeed::Low, Some("1.5"), t0)
            .expect("Low Speed warns");
        assert_eq!(v3.degraded_speed, Some(UsbSpeed::Low));
    }

    #[test]
    fn three_chunk_timeouts_in_ten_minutes_warn() {
        let t0 = Instant::now();
        let mut m = LinkQualityMonitor::default();
        assert!(m.record_chunk_timeout(LinkTransport::Wifi, t0).is_none());
        assert!(m
            .record_chunk_timeout(LinkTransport::Wifi, t0 + Duration::from_secs(30))
            .is_none());
        let v = m
            .record_chunk_timeout(LinkTransport::Wifi, t0 + Duration::from_secs(60))
            .expect("3 chunk timeouts should warn");
        assert_eq!(v.chunk_timeouts, 3);
        assert!(v.reason.contains("3 chunk timeouts in 10 minutes"));
    }
}
