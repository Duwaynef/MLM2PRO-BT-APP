//! One wording and one colour for the three status bars — the Simulator, the
//! launch monitor and Putting on the Home cards — on the desktop banners and
//! on the phone page alike.
//!
//! Both surfaces ask the same typed state (the driver's link and armed, the
//! simulator's phase, the putting bar's own enum) and get the same fixed
//! phrase and the same tone back. Nothing here reads a driver's free text:
//! the phrases are a closed list of safe words, so no serial, address, SSID
//! or log line can ever travel in them, and a state that is still in
//! progress reads as such instead of falling through to "not connected".

use egui::Color32;

/// The banner's colour family, the same three the desktop banners already
/// use: good for a working link, warning for a lost one, idle grey for
/// everything else — connecting, choosing, turned off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warning,
    Idle,
}

impl Tone {
    /// The wire key, for the phone page's colour class.
    pub fn key(self) -> &'static str {
        match self {
            Tone::Good => "good",
            Tone::Warning => "warning",
            Tone::Idle => "idle",
        }
    }

    /// The banner's background, from the palette the desktop already uses.
    pub fn color(self, ctx: &egui::Context) -> Color32 {
        let palette = crate::ui::theme::Palette::of(ctx);
        match self {
            Tone::Good => palette.good,
            Tone::Warning => palette.warning,
            Tone::Idle => crate::ui::theme::BLUE_GREY,
        }
    }
}

/// The launch monitor's bar. The driver's own link state and armed flag
/// decide, never its status text: a driver joining a hotspot or looking for
/// its device reports [`MonitorLinkState::Connecting`], and that reads as
/// connecting on both surfaces, never as lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorBar {
    /// No link, and nothing on its way.
    NotConnected,
    /// Looking, joining, provisioning, handshaking: something is under way.
    Connecting,
    /// Linked and unarmed.
    Connected,
    /// Linked and armed.
    Armed,
    /// Linked, but an ARM went out and the unit never confirmed it: the
    /// driver's ack window expired without an answer. A restart warning,
    /// never read as connected-and-working.
    ArmUnconfirmed,
}

impl MonitorBar {
    pub fn from(
        link: Option<crate::launch_monitor::MonitorLinkState>,
        armed: bool,
        arm_unconfirmed: bool,
    ) -> Self {
        use crate::launch_monitor::MonitorLinkState;
        match link {
            Some(MonitorLinkState::Connected) => {
                if arm_unconfirmed {
                    // The flag is only set when the unit never answered
                    // the ARM, and every confirmation clears it, so it
                    // outranks the plain states: a stuck unit must never
                    // read as working.
                    MonitorBar::ArmUnconfirmed
                } else if armed {
                    MonitorBar::Armed
                } else {
                    MonitorBar::Connected
                }
            }
            Some(MonitorLinkState::Connecting) => MonitorBar::Connecting,
            Some(MonitorLinkState::Disconnected) | None => MonitorBar::NotConnected,
        }
    }

    /// The fixed, safe words. The phone shows these; the desktop banner
    /// shows these, with the driver's own text in the hover.
    pub fn phrase(self) -> &'static str {
        match self {
            MonitorBar::NotConnected => "NOT CONNECTED",
            MonitorBar::Connecting => "CONNECTING",
            MonitorBar::Connected => "CONNECTED",
            MonitorBar::Armed => "ARMED",
            MonitorBar::ArmUnconfirmed => "ARM NOT CONFIRMED, RESTART THE MLM2PRO",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            MonitorBar::NotConnected | MonitorBar::ArmUnconfirmed => Tone::Warning,
            MonitorBar::Connecting => Tone::Idle,
            MonitorBar::Connected | MonitorBar::Armed => Tone::Good,
        }
    }
}

/// The simulator's bar, from the phase the connection code already keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimulatorBar {
    NotConnected,
    Looking,
    Choosing,
    Connecting,
    Connected,
}

impl SimulatorBar {
    pub fn from(phase: crate::state::SimulatorPhase) -> Self {
        match phase {
            crate::state::SimulatorPhase::Idle => SimulatorBar::NotConnected,
            crate::state::SimulatorPhase::Looking => SimulatorBar::Looking,
            crate::state::SimulatorPhase::Choosing => SimulatorBar::Choosing,
            crate::state::SimulatorPhase::Connecting => SimulatorBar::Connecting,
            crate::state::SimulatorPhase::Connected => SimulatorBar::Connected,
        }
    }

    pub fn phrase(self) -> &'static str {
        match self {
            SimulatorBar::NotConnected => "NOT CONNECTED",
            SimulatorBar::Looking => "LOOKING",
            SimulatorBar::Choosing => "CHOOSE A SIMULATOR",
            SimulatorBar::Connecting => "CONNECTING",
            SimulatorBar::Connected => "CONNECTED",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            SimulatorBar::NotConnected => Tone::Warning,
            SimulatorBar::Looking | SimulatorBar::Choosing | SimulatorBar::Connecting => Tone::Idle,
            SimulatorBar::Connected => Tone::Good,
        }
    }
}

/// The putting bar. Every state the putting code can set, as one closed list
/// of fixed phrases: no free text reaches a banner or the phone from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PuttingBar {
    /// Nothing has been said yet: the banner stays empty, as before.
    #[default]
    None,
    Off,
    Disconnected,
    Connected,
    Ready,
    PutterNotSelected,
    ProgramMissing,
    PuttReceived,
    ShotSent,
}

impl PuttingBar {
    /// What the banner shows: with Enable Webcam Putting (the master switch)
    /// off the bar always says so, whatever was said before, so it is never
    /// an empty bar on the desktop or the phone.
    pub fn shown(self, master_enabled: bool) -> PuttingBar {
        if master_enabled {
            self
        } else {
            PuttingBar::Off
        }
    }

    pub fn phrase(self) -> &'static str {
        match self {
            PuttingBar::None => "",
            PuttingBar::Off => "PUTTING OFF",
            PuttingBar::Disconnected => "DISCONNECTED",
            PuttingBar::Connected => "CONNECTED",
            PuttingBar::Ready => "CONNECTED, READY",
            PuttingBar::PutterNotSelected => "CONNECTED, PUTTER NOT SELECTED",
            PuttingBar::ProgramMissing => "PUTTING PROGRAM NOT FOUND",
            PuttingBar::PuttReceived => "PUTT RECEIVED",
            PuttingBar::ShotSent => "SHOT SENT",
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            PuttingBar::Disconnected => Tone::Warning,
            PuttingBar::Connected | PuttingBar::Ready | PuttingBar::PutterNotSelected => Tone::Good,
            PuttingBar::None
            | PuttingBar::Off
            | PuttingBar::ProgramMissing
            | PuttingBar::PuttReceived
            | PuttingBar::ShotSent => Tone::Idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch_monitor::MonitorLinkState;
    use crate::state::SimulatorPhase;

    /// Every state each bar can hold, with its words and its colour: the
    /// table both surfaces show. An in-progress state never reads as lost.
    #[test]
    fn the_three_bars_have_one_closed_table_of_words_and_colours() {
        let monitor = [
            (
                MonitorBar::from(Some(MonitorLinkState::Disconnected), false, false),
                "NOT CONNECTED",
                Tone::Warning,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Disconnected), true, false),
                "NOT CONNECTED",
                Tone::Warning,
            ),
            (
                MonitorBar::from(None, false, false),
                "NOT CONNECTED",
                Tone::Warning,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Connecting), false, false),
                "CONNECTING",
                Tone::Idle,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Connecting), true, false),
                "CONNECTING",
                Tone::Idle,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Connected), false, false),
                "CONNECTED",
                Tone::Good,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Connected), true, false),
                "ARMED",
                Tone::Good,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Connected), false, true),
                "ARM NOT CONFIRMED, RESTART THE MLM2PRO",
                Tone::Warning,
            ),
            (
                MonitorBar::from(Some(MonitorLinkState::Connected), true, true),
                "ARM NOT CONFIRMED, RESTART THE MLM2PRO",
                Tone::Warning,
            ),
            // Without a link the warning has nothing to warn about.
            (
                MonitorBar::from(Some(MonitorLinkState::Disconnected), false, true),
                "NOT CONNECTED",
                Tone::Warning,
            ),
            (
                MonitorBar::from(None, false, true),
                "NOT CONNECTED",
                Tone::Warning,
            ),
        ];
        for (bar, phrase, tone) in monitor {
            assert_eq!(bar.phrase(), phrase);
            assert_eq!(bar.tone(), tone);
        }
        let simulator = [
            (
                SimulatorBar::from(SimulatorPhase::Idle),
                "NOT CONNECTED",
                Tone::Warning,
            ),
            (
                SimulatorBar::from(SimulatorPhase::Looking),
                "LOOKING",
                Tone::Idle,
            ),
            (
                SimulatorBar::from(SimulatorPhase::Choosing),
                "CHOOSE A SIMULATOR",
                Tone::Idle,
            ),
            (
                SimulatorBar::from(SimulatorPhase::Connecting),
                "CONNECTING",
                Tone::Idle,
            ),
            (
                SimulatorBar::from(SimulatorPhase::Connected),
                "CONNECTED",
                Tone::Good,
            ),
        ];
        for (bar, phrase, tone) in simulator {
            assert_eq!(bar.phrase(), phrase);
            assert_eq!(bar.tone(), tone);
        }
        let putting = [
            (PuttingBar::None, "", Tone::Idle),
            (PuttingBar::Off, "PUTTING OFF", Tone::Idle),
            (PuttingBar::Disconnected, "DISCONNECTED", Tone::Warning),
            (PuttingBar::Connected, "CONNECTED", Tone::Good),
            (PuttingBar::Ready, "CONNECTED, READY", Tone::Good),
            (
                PuttingBar::PutterNotSelected,
                "CONNECTED, PUTTER NOT SELECTED",
                Tone::Good,
            ),
            (
                PuttingBar::ProgramMissing,
                "PUTTING PROGRAM NOT FOUND",
                Tone::Idle,
            ),
            (PuttingBar::PuttReceived, "PUTT RECEIVED", Tone::Idle),
            (PuttingBar::ShotSent, "SHOT SENT", Tone::Idle),
        ];
        for (bar, phrase, tone) in putting {
            assert_eq!(bar.phrase(), phrase);
            assert_eq!(bar.tone(), tone);
        }
        // In progress reads as in progress, on every bar.
        assert_ne!(
            MonitorBar::from(Some(MonitorLinkState::Connecting), false, false).phrase(),
            "NOT CONNECTED"
        );
        assert_ne!(
            SimulatorBar::from(SimulatorPhase::Looking).phrase(),
            "NOT CONNECTED"
        );
        assert_ne!(
            SimulatorBar::from(SimulatorPhase::Connecting).phrase(),
            "NOT CONNECTED"
        );
        // The wire keys are the closed set the phone's CSS knows.
        for tone in [Tone::Good, Tone::Warning, Tone::Idle] {
            assert!(matches!(tone.key(), "good" | "warning" | "idle"));
        }
    }

    /// With Enable Webcam Putting off the bar always says so (never an empty
    /// bar), whatever was said before; with it on the bar is untouched.
    #[test]
    fn the_putting_bar_says_off_when_the_master_switch_is_off() {
        for bar in [PuttingBar::None, PuttingBar::Ready, PuttingBar::ShotSent] {
            assert_eq!(bar.shown(false), PuttingBar::Off);
            assert_eq!(bar.shown(false).phrase(), "PUTTING OFF");
            assert_eq!(bar.shown(true), bar);
        }
    }
}
