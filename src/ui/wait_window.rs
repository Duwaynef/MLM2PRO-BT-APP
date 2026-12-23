//! The open/close rules of a window that opens by itself while a launch
//! monitor waits for the ball: the Square Golf ball position window and the
//! MLM2PRO's ball position video follow the same rules.

/// How long the window stays after the ball became ready.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Linger {
    Secs(f64),
    /// Until the unit stops waiting (a shot, disarm or disconnect).
    UntilNotWaiting,
}

#[derive(Debug, Default)]
pub struct WaitWindowRules {
    /// Opened with a button: only the user closes it.
    pub(crate) pinned: bool,
    /// The user closed a window that had opened by itself: not again until
    /// the ball was ready once.
    pub(crate) dismissed: bool,
    /// The unit waits for the ball to be placed, or did until just now.
    pub(crate) placing: bool,
    /// When the ball became ready.
    pub(crate) ready_at: Option<f64>,
}

impl WaitWindowRules {
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// The pin button. Unpinning also means: not again for this ball.
    pub fn toggle_pin(&mut self) {
        self.pinned = !self.pinned;
        self.dismissed = !self.pinned;
    }

    /// The user closed the window.
    pub fn user_closed(&mut self) {
        self.pinned = false;
        self.dismissed = true;
    }

    /// Whether the window is open now. `waiting`: armed and not busy with a
    /// shot; `ready`: the ball is ready; `auto`: it may open by itself.
    pub fn is_open(
        &mut self,
        waiting: bool,
        ready: bool,
        auto: bool,
        now: f64,
        linger: Linger,
    ) -> bool {
        if waiting && ready {
            self.dismissed = false;
            let ready_at = *self.ready_at.get_or_insert(now);
            if let Linger::Secs(secs) = linger {
                self.placing &= now - ready_at < secs;
            }
        } else {
            self.placing = waiting;
            self.ready_at = None;
        }
        self.pinned || (auto && self.placing && !self.dismissed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINGER: Linger = Linger::Secs(1.5);

    #[test]
    fn it_opens_while_placing_and_closes_after_the_linger() {
        let mut rules = WaitWindowRules::default();
        assert!(!rules.is_open(false, false, true, 0.0, LINGER));
        assert!(rules.is_open(true, false, true, 1.0, LINGER));
        assert!(rules.is_open(true, true, true, 2.0, LINGER));
        assert!(rules.is_open(true, true, true, 3.4, LINGER));
        assert!(!rules.is_open(true, true, true, 3.6, LINGER));
    }

    #[test]
    fn a_zero_linger_closes_at_once_and_stay_open_waits_for_the_shot() {
        let mut rules = WaitWindowRules::default();
        assert!(rules.is_open(true, false, true, 0.0, Linger::Secs(0.0)));
        assert!(!rules.is_open(true, true, true, 1.0, Linger::Secs(0.0)));
        let mut rules = WaitWindowRules::default();
        assert!(rules.is_open(true, false, true, 0.0, Linger::UntilNotWaiting));
        assert!(rules.is_open(true, true, true, 100.0, Linger::UntilNotWaiting));
        // The shot: the unit stops waiting.
        assert!(!rules.is_open(false, false, true, 101.0, Linger::UntilNotWaiting));
    }

    #[test]
    fn a_window_the_user_closed_stays_shut_until_the_ball_was_ready() {
        let mut rules = WaitWindowRules::default();
        assert!(rules.is_open(true, false, true, 0.0, LINGER));
        rules.user_closed();
        assert!(!rules.is_open(true, false, true, 1.0, LINGER));
        assert!(!rules.is_open(true, false, true, 2.0, LINGER));
        // Ready once: the next ball opens it again.
        assert!(rules.is_open(true, true, true, 3.0, LINGER));
        assert!(rules.is_open(true, false, true, 4.0, LINGER));
    }

    #[test]
    fn a_pinned_window_stays_open_and_off_means_it_never_opens_by_itself() {
        let mut rules = WaitWindowRules::default();
        assert!(!rules.is_open(true, false, false, 0.0, LINGER));
        rules.toggle_pin();
        assert!(rules.pinned());
        assert!(rules.is_open(true, true, false, 50.0, LINGER));
        rules.toggle_pin();
        assert!(!rules.is_open(true, false, false, 51.0, LINGER));
    }
}
