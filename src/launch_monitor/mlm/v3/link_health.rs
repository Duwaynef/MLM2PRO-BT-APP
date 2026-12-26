//! Link-health log for the V3 CurveZMQ link (USB and Wi-Fi): logging only.
//!
//! The LAN run loop feeds this accumulator (PING round trips from the
//! dealer, command reply times, inter-frame gaps, the unit's own
//! `LinkQuality` block of event 2006) and gets back one Debug line every
//! [`WINDOW`] plus a session summary at the end. It owns no locks and sends
//! nothing; every line is built only when the caller asks for it.

use crate::launch_monitor::mlm::curvezmq::PingSamples;
use std::time::{Duration, Instant};

/// How often the Debug line is due.
pub const WINDOW: Duration = Duration::from_secs(10);
/// Most PING round trips kept for the session percentiles (about 14 hours at
/// one PING per second); the max is still tracked beyond that.
const MAX_SESSION_RTTS: usize = 50_000;

/// The unit's own link block from a `2006 DeviceParams` event.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UnitLink {
    pub drops_60s: Option<i64>,
    pub heartbeat_gap_ms: Option<i64>,
}

impl UnitLink {
    /// Read `Data.LinkQuality.Links[0]` of a decoded event; `None` when the
    /// firmware sends no such block.
    pub fn from_event(value: &serde_json::Value) -> Option<Self> {
        let link = value
            .get("Data")?
            .get("LinkQuality")?
            .get("Links")?
            .as_array()?
            .first()?;
        let gap = link.get("HeartbeatGapMs");
        Some(Self {
            drops_60s: link.get("Drops60s").and_then(serde_json::Value::as_i64),
            heartbeat_gap_ms: gap.and_then(serde_json::Value::as_i64).or_else(|| {
                // The unit may send a fractional gap.
                gap.and_then(serde_json::Value::as_f64)
                    .map(|v| v.round() as i64)
            }),
        })
    }
}

/// Host-side interface error counters (Linux sysfs).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NetCounters {
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_dropped: u64,
}

impl NetCounters {
    /// `/sys/class/net/<iface>/statistics`; `None` off Linux or when the
    /// files are unreadable.
    pub fn read(iface: &str) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            Self::read_from(std::path::Path::new("/sys/class/net"), iface)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = iface;
            None
        }
    }

    #[cfg(any(target_os = "linux", test))]
    fn read_from(root: &std::path::Path, iface: &str) -> Option<Self> {
        // An interface name is a single path component.
        if iface.is_empty() || iface.contains('/') || iface == ".." {
            return None;
        }
        let dir = root.join(iface).join("statistics");
        let value = |name: &str| -> Option<u64> {
            std::fs::read_to_string(dir.join(name))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        Some(Self {
            rx_errors: value("rx_errors")?,
            tx_errors: value("tx_errors")?,
            rx_dropped: value("rx_dropped")?,
        })
    }

    /// What grew since `earlier`; `None` when nothing did.
    fn growth(self, earlier: Self) -> Option<String> {
        let rx = self.rx_errors.saturating_sub(earlier.rx_errors);
        let tx = self.tx_errors.saturating_sub(earlier.tx_errors);
        let dropped = self.rx_dropped.saturating_sub(earlier.rx_dropped);
        if rx == 0 && tx == 0 && dropped == 0 {
            return None;
        }
        Some(format!("host rx_err +{rx} tx_err +{tx} rx_drop +{dropped}"))
    }
}

/// What one 10 s window collected.
#[derive(Debug, Default)]
struct Window {
    rtts_us: Vec<u32>,
    pings_sent: u32,
    pings_missed: u32,
    cmd_rtts_ms: Vec<u32>,
    frames: u32,
    max_gap: Duration,
}

/// The accumulator.
#[derive(Debug)]
pub struct LinkHealth {
    label: &'static str,
    iface: Option<String>,
    started: Instant,
    window_start: Instant,
    window: Window,
    last_frame: Instant,
    unit: Option<UnitLink>,
    net_base: Option<NetCounters>,
    // Session totals.
    session_rtts_us: Vec<u32>,
    session_max_rtt_us: u32,
    session_pings: u32,
    session_missed: u32,
    session_max_gap: Duration,
    session_frames: u64,
    unit_drops_max: i64,
}

/// What the session summary needs from the end of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthSummary {
    pub label: &'static str,
    pub duration: Duration,
    pub rtt_median_us: Option<u32>,
    pub rtt_p95_us: Option<u32>,
    pub rtt_max_us: Option<u32>,
    pub pings: u32,
    pub missed: u32,
    pub worst_gap: Duration,
    pub frames: u64,
    pub unit_drops_max: Option<i64>,
}

impl LinkHealth {
    pub fn new(label: &'static str, iface: Option<String>, now: Instant) -> Self {
        Self {
            label,
            iface,
            started: now,
            window_start: now,
            window: Window::default(),
            last_frame: now,
            unit: None,
            net_base: None,
            session_rtts_us: Vec::new(),
            session_max_rtt_us: 0,
            session_pings: 0,
            session_missed: 0,
            session_max_gap: Duration::ZERO,
            session_frames: 0,
            unit_drops_max: -1,
        }
    }

    pub fn iface(&self) -> Option<&str> {
        self.iface.as_deref()
    }

    /// The PING samples the dealer collected since the last call.
    pub fn on_ping_samples(&mut self, samples: PingSamples) {
        self.window.pings_sent += samples.sent;
        self.window.pings_missed += samples.missed;
        self.session_pings = self.session_pings.saturating_add(samples.sent);
        self.session_missed = self.session_missed.saturating_add(samples.missed);
        for rtt in samples.rtts {
            let us = u32::try_from(rtt.as_micros()).unwrap_or(u32::MAX);
            self.window.rtts_us.push(us);
            self.session_max_rtt_us = self.session_max_rtt_us.max(us);
            if self.session_rtts_us.len() < MAX_SESSION_RTTS {
                self.session_rtts_us.push(us);
            }
        }
    }

    /// One batch of application frames left the dealer at `at`.
    pub fn on_frames(&mut self, count: usize, at: Instant) {
        let gap = at.saturating_duration_since(self.last_frame);
        self.last_frame = at;
        self.window.max_gap = self.window.max_gap.max(gap);
        self.session_max_gap = self.session_max_gap.max(gap);
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        self.window.frames = self.window.frames.saturating_add(count);
        self.session_frames = self.session_frames.saturating_add(u64::from(count));
    }

    /// How long a command waited for its `10100` answer.
    pub fn on_command_reply(&mut self, ms: u128) {
        let ms = u32::try_from(ms).unwrap_or(u32::MAX);
        if self.window.cmd_rtts_ms.len() < 1024 {
            self.window.cmd_rtts_ms.push(ms);
        }
    }

    /// The unit's own link block of a `2006` event.
    pub fn on_unit_link(&mut self, link: UnitLink) {
        if let Some(drops) = link.drops_60s {
            self.unit_drops_max = self.unit_drops_max.max(drops);
        }
        self.unit = Some(link);
    }

    pub fn window_due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.window_start) >= WINDOW
    }

    /// Close the window: the Debug line (`None` when nothing was sampled)
    /// and a fresh window. `net` is the host counter reading, if the caller
    /// took one. The line is only built when `build` is true, so a log
    /// level that drops it costs the reset and nothing else.
    pub fn close_window(
        &mut self,
        now: Instant,
        net: Option<NetCounters>,
        build: bool,
    ) -> Option<String> {
        // The gap still open at the end counts too.
        let open_gap = now.saturating_duration_since(self.last_frame);
        self.session_max_gap = self.session_max_gap.max(open_gap);
        let mut window = std::mem::take(&mut self.window);
        window.max_gap = window.max_gap.max(open_gap);
        self.window_start = now;
        let net_note = match (net, self.net_base) {
            (Some(current), Some(base)) => current.growth(base),
            _ => None,
        };
        if net.is_some() {
            self.net_base = net;
        }
        if !build {
            return None;
        }
        let sampled = window.pings_sent > 0
            || !window.rtts_us.is_empty()
            || !window.cmd_rtts_ms.is_empty()
            || window.frames > 0;
        if !sampled {
            return None;
        }
        let mut line = format!("Link health ({}): ", self.label);
        if window.rtts_us.is_empty() {
            line.push_str(&format!(
                "ping rtt none (n=0, missed {})",
                window.pings_missed
            ));
        } else {
            let mut sorted = window.rtts_us.clone();
            sorted.sort_unstable();
            line.push_str(&format!(
                "ping rtt min/med/max={}/{}/{} ms (n={}, missed {})",
                fmt_ms(sorted[0]),
                fmt_ms(median(&sorted)),
                fmt_ms(sorted[sorted.len() - 1]),
                sorted.len(),
                window.pings_missed
            ));
        }
        if let Some(max) = window.cmd_rtts_ms.iter().max() {
            line.push_str(&format!(", cmd rtt max {max} ms"));
        }
        line.push_str(&format!(
            ", frames {}, max gap {} ms",
            window.frames,
            window.max_gap.as_millis()
        ));
        if let Some(unit) = self.unit {
            if let Some(drops) = unit.drops_60s {
                line.push_str(&format!(", unit drops60s={drops}"));
            }
            if let Some(gap) = unit.heartbeat_gap_ms {
                line.push_str(&format!(" hb gap={gap} ms"));
            }
        }
        if let Some(note) = net_note {
            line.push_str(", ");
            line.push_str(&note);
        }
        Some(line)
    }

    /// The session totals.
    pub fn summary(&self, now: Instant) -> HealthSummary {
        let mut sorted = self.session_rtts_us.clone();
        sorted.sort_unstable();
        let open_gap = now.saturating_duration_since(self.last_frame);
        HealthSummary {
            label: self.label,
            duration: now.saturating_duration_since(self.started),
            rtt_median_us: (!sorted.is_empty()).then(|| median(&sorted)),
            rtt_p95_us: (!sorted.is_empty()).then(|| percentile(&sorted, 95)),
            rtt_max_us: (!sorted.is_empty()).then_some(self.session_max_rtt_us),
            pings: self.session_pings,
            missed: self.session_missed,
            worst_gap: self.session_max_gap.max(open_gap),
            frames: self.session_frames,
            unit_drops_max: (self.unit_drops_max >= 0).then_some(self.unit_drops_max),
        }
    }
}

impl HealthSummary {
    /// The Info line; `app_drops` and `reconnect_attempts` come from the
    /// driver's own counters, read-only.
    pub fn line(&self, app_drops: usize, reconnect_attempts: u64) -> String {
        let rtt = match (self.rtt_median_us, self.rtt_p95_us, self.rtt_max_us) {
            (Some(med), Some(p95), Some(max)) => format!(
                "ping rtt median/p95/max={}/{}/{} ms (n={}, missed {})",
                fmt_ms(med),
                fmt_ms(p95),
                fmt_ms(max),
                self.pings.saturating_sub(self.missed),
                self.missed
            ),
            _ => format!(
                "ping rtt none (sent {}, missed {})",
                self.pings, self.missed
            ),
        };
        let unit = self
            .unit_drops_max
            .map_or(String::new(), |d| format!(", unit drops60s max {d}"));
        format!(
            "Link health summary ({}): {} s, {rtt}, worst frame gap {} ms, frames {}, app drops {app_drops} (last 10 min){unit}, reconnect attempts {reconnect_attempts}",
            self.label,
            self.duration.as_secs(),
            self.worst_gap.as_millis(),
            self.frames
        )
    }
}

fn median(sorted: &[u32]) -> u32 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        ((u64::from(sorted[n / 2 - 1]) + u64::from(sorted[n / 2])) / 2) as u32
    }
}

/// Nearest-rank percentile of a non-empty sorted slice.
fn percentile(sorted: &[u32], pct: usize) -> u32 {
    let rank = (pct * sorted.len()).div_ceil(100).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

/// Microseconds as milliseconds: whole from 10 ms up, one decimal below.
fn fmt_ms(us: u32) -> String {
    if us >= 10_000 {
        format!("{}", (u64::from(us) + 500) / 1000)
    } else {
        format!("{:.1}", f64::from(us) / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn samples(sent: u32, missed: u32, rtts_ms: &[u64]) -> PingSamples {
        PingSamples {
            sent,
            missed,
            rtts: rtts_ms.iter().map(|m| Duration::from_millis(*m)).collect(),
        }
    }

    fn health(t0: Instant) -> LinkHealth {
        LinkHealth::new("USB", None, t0)
    }

    #[test]
    fn the_window_line_has_the_documented_shape() {
        let t0 = Instant::now();
        let mut h = health(t0);
        h.on_ping_samples(samples(10, 0, &[2, 3, 4, 4, 4, 5, 6, 7, 9, 31]));
        h.on_command_reply(24);
        h.on_command_reply(9);
        for i in 1..=14 {
            h.on_frames(1, t0 + Duration::from_millis(i * 700));
        }
        h.on_frames(1, t0 + Duration::from_millis(9800 + 1180));
        h.on_unit_link(UnitLink {
            drops_60s: Some(0),
            heartbeat_gap_ms: Some(1000),
        });
        let line = h
            .close_window(t0 + WINDOW + Duration::from_millis(990), None, true)
            .expect("line");
        assert_eq!(
            line,
            "Link health (USB): ping rtt min/med/max=2.0/4.5/31 ms (n=10, missed 0), cmd rtt max 24 ms, frames 15, max gap 1180 ms, unit drops60s=0 hb gap=1000 ms"
        );
    }

    #[test]
    fn a_window_with_nothing_sampled_has_no_line_and_resets() {
        let t0 = Instant::now();
        let mut h = health(t0);
        assert_eq!(h.close_window(t0 + WINDOW, None, true), None);
        h.on_frames(2, t0 + WINDOW + Duration::from_millis(100));
        let line = h
            .close_window(t0 + WINDOW * 2, None, true)
            .expect("frames alone are a sample");
        assert!(line.contains("ping rtt none (n=0, missed 0)"), "{line}");
        assert!(line.contains("frames 2"), "{line}");
        // The next window starts empty again.
        assert_eq!(h.close_window(t0 + WINDOW * 2, None, true), None);
    }

    #[test]
    fn a_silent_link_shows_the_gap_that_is_still_open() {
        let t0 = Instant::now();
        let mut h = health(t0);
        h.on_ping_samples(samples(10, 10, &[]));
        let line = h.close_window(t0 + WINDOW, None, true).expect("line");
        assert!(line.contains("missed 10"), "{line}");
        assert!(line.contains("frames 0, max gap 10000 ms"), "{line}");
    }

    #[test]
    fn building_the_line_is_skipped_when_the_level_is_off() {
        let t0 = Instant::now();
        let mut h = health(t0);
        h.on_ping_samples(samples(1, 0, &[3]));
        assert_eq!(h.close_window(t0 + WINDOW, None, false), None);
        // The session totals survive the skipped line.
        assert_eq!(h.summary(t0 + WINDOW).pings, 1);
    }

    #[test]
    fn window_due_follows_the_interval() {
        let t0 = Instant::now();
        let h = health(t0);
        assert!(!h.window_due(t0 + Duration::from_millis(9_999)));
        assert!(h.window_due(t0 + WINDOW));
    }

    #[test]
    fn the_summary_has_median_p95_max_and_worst_gap() {
        let t0 = Instant::now();
        let mut h = health(t0);
        let rtts: Vec<u64> = (1..=100).collect();
        h.on_ping_samples(samples(100, 2, &rtts));
        h.on_frames(1, t0 + Duration::from_millis(2500));
        h.on_unit_link(UnitLink {
            drops_60s: Some(3),
            heartbeat_gap_ms: None,
        });
        h.on_unit_link(UnitLink {
            drops_60s: Some(1),
            heartbeat_gap_ms: None,
        });
        let s = h.summary(t0 + Duration::from_secs(60));
        assert_eq!(s.rtt_median_us, Some(50_500));
        assert_eq!(s.rtt_p95_us, Some(95_000));
        assert_eq!(s.rtt_max_us, Some(100_000));
        assert_eq!(s.worst_gap, Duration::from_millis(57_500));
        assert_eq!(s.unit_drops_max, Some(3));
        assert_eq!(
            s.line(1, 4),
            "Link health summary (USB): 60 s, ping rtt median/p95/max=51/95/100 ms (n=98, missed 2), worst frame gap 57500 ms, frames 1, app drops 1 (last 10 min), unit drops60s max 3, reconnect attempts 4"
        );
    }

    #[test]
    fn an_empty_session_summary_says_so() {
        let t0 = Instant::now();
        let s = health(t0).summary(t0 + Duration::from_secs(5));
        assert!(s.line(0, 0).contains("ping rtt none (sent 0, missed 0)"));
    }

    #[test]
    fn percentile_and_median_edge_cases() {
        assert_eq!(median(&[7]), 7);
        assert_eq!(median(&[2, 4]), 3);
        assert_eq!(percentile(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95), 10);
        assert_eq!(percentile(&[5], 95), 5);
        assert_eq!(fmt_ms(0), "0.0");
        assert_eq!(fmt_ms(9_949), "9.9");
        assert_eq!(fmt_ms(10_000), "10");
        assert_eq!(fmt_ms(31_400), "31");
    }

    #[test]
    fn the_unit_block_of_a_2006_event_is_read() {
        let v = json!({"Data": {"LinkQuality": {"Links": [
            {"Drops60s": 2, "HeartbeatGapMs": 1004, "RssiDbm": null,
             "TransferBps": null, "Transport": "Cable"}]}}});
        assert_eq!(
            UnitLink::from_event(&v),
            Some(UnitLink {
                drops_60s: Some(2),
                heartbeat_gap_ms: Some(1004)
            })
        );
        let nulls = json!({"Data": {"LinkQuality": {"Links": [
            {"Drops60s": 0, "HeartbeatGapMs": null}]}}});
        assert_eq!(
            UnitLink::from_event(&nulls),
            Some(UnitLink {
                drops_60s: Some(0),
                heartbeat_gap_ms: None
            })
        );
        assert_eq!(UnitLink::from_event(&json!({"Data": {}})), None);
        assert_eq!(
            UnitLink::from_event(&json!({"Data": {"LinkQuality": {"Links": 3}}})),
            None
        );
    }

    #[test]
    fn host_counters_report_only_what_grew() {
        let a = NetCounters::default();
        assert_eq!(a.growth(a), None);
        let b = NetCounters {
            rx_errors: 2,
            tx_errors: 0,
            rx_dropped: 5,
        };
        assert_eq!(
            b.growth(a).as_deref(),
            Some("host rx_err +2 tx_err +0 rx_drop +5")
        );
        // A counter that went backwards (interface reset) is not growth.
        assert_eq!(a.growth(b), None);
    }

    #[test]
    fn the_net_note_appears_in_the_debug_line_only_when_nonzero() {
        let t0 = Instant::now();
        let mut h = health(t0);
        h.on_frames(1, t0 + Duration::from_secs(1));
        let base = NetCounters::default();
        let first = h.close_window(t0 + WINDOW, Some(base), true).expect("line");
        assert!(!first.contains("host"), "{first}");
        h.on_frames(1, t0 + WINDOW + Duration::from_secs(1));
        let grown = NetCounters {
            rx_errors: 1,
            ..base
        };
        let second = h
            .close_window(t0 + WINDOW * 2, Some(grown), true)
            .expect("line");
        assert!(
            second.ends_with(", host rx_err +1 tx_err +0 rx_drop +0"),
            "{second}"
        );
    }

    #[test]
    fn counters_are_read_from_a_sysfs_like_tree() {
        let dir = std::env::temp_dir().join(format!("link-health-net-{}", std::process::id()));
        let stats = dir.join("usb0").join("statistics");
        std::fs::create_dir_all(&stats).unwrap();
        std::fs::write(stats.join("rx_errors"), "3\n").unwrap();
        std::fs::write(stats.join("tx_errors"), "0\n").unwrap();
        std::fs::write(stats.join("rx_dropped"), "7\n").unwrap();
        assert_eq!(
            NetCounters::read_from(&dir, "usb0"),
            Some(NetCounters {
                rx_errors: 3,
                tx_errors: 0,
                rx_dropped: 7
            })
        );
        assert_eq!(NetCounters::read_from(&dir, "missing"), None);
        assert_eq!(NetCounters::read_from(&dir, "../usb0"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
