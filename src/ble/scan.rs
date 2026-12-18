//! Best-candidate selection while scanning, and ranking of known peripherals.

use super::{DeviceFilter, MatchStrength};
use btleplug::api::Peripheral as _;
use btleplug::platform::Peripheral;
use tokio::time::{Duration, Instant};

const PROPS_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// After a name-only match, how much longer to look for a known or
/// service-UUID device before settling for it.
pub(crate) const NAME_MATCH_GRACE: Duration = Duration::from_secs(2);

/// Keeps the best candidate seen during one scan and decides when to stop.
pub struct ScanCandidates<T> {
    best: Option<(MatchStrength, T)>,
    deadline: Instant,
}

impl<T> ScanCandidates<T> {
    pub fn new(now: Instant, window: Duration) -> Self {
        Self {
            best: None,
            deadline: now + window,
        }
    }

    /// Record a candidate. The first one of a given strength wins.
    pub fn offer(&mut self, now: Instant, strength: MatchStrength, device: T) {
        if self
            .best
            .as_ref()
            .is_some_and(|(best, _)| *best >= strength)
        {
            return;
        }
        if strength.is_conclusive() {
            self.deadline = now;
        } else if strength.is_confident() {
            self.deadline = self.deadline.min(now + NAME_MATCH_GRACE);
        }
        self.best = Some((strength, device));
    }

    pub fn is_done(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub fn into_best(self) -> Option<(MatchStrength, T)> {
        self.best
    }
}

/// Classify a list of already-known peripherals, strongest match first.
pub async fn rank_known_peripherals(
    filter: &DeviceFilter,
    peripherals: Vec<Peripheral>,
) -> Vec<(MatchStrength, Peripheral)> {
    let mut ranked = Vec::new();
    for p in peripherals {
        let props = tokio::time::timeout(PROPS_READ_TIMEOUT, p.properties()).await;
        let Ok(Ok(Some(props))) = props else { continue };
        if let Some(strength) = filter.classify(&props, &p.id().to_string()) {
            ranked.push((strength, p));
        }
    }
    ranked.sort_by_key(|(strength, _)| std::cmp::Reverse(*strength));
    ranked
}

/// Returns the peripheral's advertised local name if available.
pub async fn peripheral_local_name(p: &Peripheral) -> Option<String> {
    tokio::time::timeout(PROPS_READ_TIMEOUT, p.properties())
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .and_then(|props| props.local_name)
}

/// Returns the peripheral's advertised local name, falling back to its platform ID.
pub async fn peripheral_name(p: &Peripheral) -> String {
    peripheral_local_name(p)
        .await
        .unwrap_or_else(|| p.id().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluez_name_is_used_only_when_the_scan_found_nothing_else() {
        let t0 = Instant::now();
        let window = Duration::from_secs(12);
        let mut scan = ScanCandidates::new(t0, window);
        scan.offer(t0, MatchStrength::PlatformFallback, "BlueZ 5.50");
        assert!(!scan.is_done(t0 + window - Duration::from_millis(1)));
        assert!(scan.is_done(t0 + window));
        assert_eq!(
            scan.into_best(),
            Some((MatchStrength::PlatformFallback, "BlueZ 5.50"))
        );
    }

    #[test]
    fn known_or_service_match_ends_the_scan_at_once() {
        let t0 = Instant::now();
        for strength in [MatchStrength::KnownId, MatchStrength::ServiceUuid] {
            let mut scan = ScanCandidates::new(t0, Duration::from_secs(12));
            scan.offer(t0, MatchStrength::VendorName, "neighbour");
            scan.offer(t0, strength, "ours");
            assert!(scan.is_done(t0));
            assert_eq!(scan.into_best(), Some((strength, "ours")));
        }
    }
}
