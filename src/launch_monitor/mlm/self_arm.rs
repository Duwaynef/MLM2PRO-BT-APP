//! FW 6 units arm themselves (live 2026-12-26, MLM2PRO FW 6.0.9): over
//! 3rd-party BLE at the CONFIG accept (EVENT 5/0 twice, then about every
//! 10 s), over V3 Wi-Fi at session start (2008, 2008, 2007, 2008 ...). The
//! app wants the unit DISARMED until the user clicks ARM or the simulator
//! reports ready, so a unit that arms itself gets a Disarm.
//!
//! This is the one rule both transports share, kept apart from the sessions
//! so it can be tested alone: never more than one Disarm per [`MIN_GAP`],
//! never more than [`MAX_IN_A_ROW`] in a row without the unit staying
//! disarmed for [`STAY_DISARMED`]; then one warning and silence until the
//! next user/simulator intent or a reconnect ([`SelfArmGuard::reset`]). That
//! bound is what prevents the 2026-12-24 ARM loop. Never used while armed
//! is wanted, and never for FW 4.x (its periodic 5/0 is not an arm).

use std::time::{Duration, Instant};

/// At most one Disarm per this long.
pub const MIN_GAP: Duration = Duration::from_secs(5);
/// Disarms in a row (the unit armed itself again each time) before giving up.
pub const MAX_IN_A_ROW: u8 = 5;
/// A unit that stayed disarmed this long starts the count again.
pub const STAY_DISARMED: Duration = Duration::from_secs(30);

/// What to do about a unit that reports itself armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelfArmAction {
    /// Send one Disarm now (and report it with [`SelfArmGuard::note_sent`]).
    Disarm,
    /// A Disarm went out less than [`MIN_GAP`] ago: do nothing yet.
    Wait,
    /// The cap was reached just now: log one warning, send nothing.
    GiveUp,
    /// Already gave up (or nothing to do): stay quiet.
    Quiet,
}

#[derive(Debug, Default, Clone)]
pub struct SelfArmGuard {
    sent: u8,
    last_sent: Option<Instant>,
    disarmed_since: Option<Instant>,
    gave_up: bool,
}

impl SelfArmGuard {
    /// A user or simulator intent, or a new link: the count starts again.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A Disarm went out, whatever the reason (a disarm click, the
    /// start-of-session rule, or the answer to a self-arm): it counts
    /// against the cap and the gap. The caller reports it when it is sent.
    pub fn note_sent(&mut self, now: Instant) {
        self.sent = self.sent.saturating_add(1);
        self.last_sent = Some(now);
        self.disarmed_since = None;
    }

    /// The unit reported itself disarmed (the confirmation of our Disarm).
    pub fn unit_disarmed(&mut self, now: Instant) {
        self.disarmed_since.get_or_insert(now);
    }

    /// The unit reported itself armed while disarmed is wanted.
    pub fn unit_armed_itself(&mut self, now: Instant) -> SelfArmAction {
        if self.gave_up {
            return SelfArmAction::Quiet;
        }
        if self
            .disarmed_since
            .is_some_and(|since| now.saturating_duration_since(since) >= STAY_DISARMED)
        {
            self.sent = 0;
        }
        self.disarmed_since = None;
        if self.sent >= MAX_IN_A_ROW {
            self.gave_up = true;
            return SelfArmAction::GiveUp;
        }
        if self
            .last_sent
            .is_some_and(|at| now.saturating_duration_since(at) < MIN_GAP)
        {
            return SelfArmAction::Wait;
        }
        SelfArmAction::Disarm
    }

    /// Disarms counted in the current run.
    #[cfg(test)]
    pub fn sent(&self) -> u8 {
        self.sent
    }
}

/// The warning text both transports log once when the cap is reached.
pub const GIVE_UP_WARNING: &str = "unit keeps arming itself; leaving it";

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(base: Instant, s: u64) -> Instant {
        base + Duration::from_secs(s)
    }

    #[test]
    fn the_first_self_arm_gets_one_disarm_and_a_quick_repeat_waits() {
        let t0 = Instant::now();
        let mut g = SelfArmGuard::default();
        assert_eq!(g.unit_armed_itself(t0), SelfArmAction::Disarm);
        g.note_sent(t0);
        g.unit_disarmed(secs(t0, 0));
        assert_eq!(g.unit_armed_itself(secs(t0, 2)), SelfArmAction::Wait);
        assert_eq!(g.unit_armed_itself(secs(t0, 5)), SelfArmAction::Disarm);
    }

    #[test]
    fn a_unit_that_keeps_arming_stops_at_the_cap_with_one_warning() {
        let t0 = Instant::now();
        let mut g = SelfArmGuard::default();
        for i in 0..u64::from(MAX_IN_A_ROW) {
            assert_eq!(g.unit_armed_itself(secs(t0, i * 6)), SelfArmAction::Disarm);
            g.note_sent(secs(t0, i * 6));
            g.unit_disarmed(secs(t0, i * 6));
        }
        assert_eq!(g.unit_armed_itself(secs(t0, 40)), SelfArmAction::GiveUp);
        for i in 0..20 {
            assert_eq!(
                g.unit_armed_itself(secs(t0, 50 + i * 6)),
                SelfArmAction::Quiet
            );
        }
        g.reset();
        assert_eq!(g.unit_armed_itself(secs(t0, 500)), SelfArmAction::Disarm);
    }

    #[test]
    fn a_unit_that_stayed_disarmed_starts_the_count_again() {
        let t0 = Instant::now();
        let mut g = SelfArmGuard::default();
        for i in 0..4 {
            assert_eq!(g.unit_armed_itself(secs(t0, i * 6)), SelfArmAction::Disarm);
            g.note_sent(secs(t0, i * 6));
            g.unit_disarmed(secs(t0, i * 6));
        }
        g.unit_disarmed(secs(t0, 20));
        assert_eq!(g.unit_armed_itself(secs(t0, 100)), SelfArmAction::Disarm);
        assert_eq!(g.sent(), 0, "the count started again");
    }
}
