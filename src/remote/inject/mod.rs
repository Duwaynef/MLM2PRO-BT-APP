//! Key injection for the hotkey remote: the trait, the platform-independent
//! send sequences, the safety rules and the engine. The platform backends
//! live next to this file (`linux.rs`, `windows.rs`, `macos.rs`) and are
//! selected by [`probe`].
//!
//! The rules (the approved safety list):
//! - **Off by default**: the remote does nothing until `Enabled` is on; the
//!   engine refuses with a reason.
//! - **Fixed key allow-list**: only [`KeyCombo`]s built from the closed
//!   [`KeyTok`]/[`Mod`] enums reach an injector — never free text.
//! - **Rate limit**: at most one key-sending action per
//!   [`MIN_ACTION_GAP_MS`]; releases always go through (a refused release
//!   would strand a key).
//! - **Max hold + auto release**: a held key is released by itself after
//!   [`MAX_HOLD_MS`], and every held key is released on disconnect, on
//!   shutdown and when the engine is dropped.
//! - **Local only**: a simulator that is not on this computer is refused
//!   with a reason — the remote injects on the machine running the app.
//! - **Bring to front** (the `BringToFront` toggle, on by default): with it
//!   on, the simulator window is brought to the front and verified before
//!   sending, where the platform allows it; when that fails or the window is
//!   not found, nothing is sent and a clear reason comes back. With it off,
//!   keys go to whatever is focused. There is no "only when already in
//!   front" mode.
//! - **Games poll**: every tap holds the key down for at least
//!   [`MIN_TAP_HOLD_MS`] (one constant), modifiers are pressed first with a
//!   small gap and released in reverse order. No synthetic auto-repeat is
//!   ever sent for a hold — the simulator's own repeat does the walking
//!   (the reserved per-simulator flag lives in
//!   [`SimDef::auto_repeat`](crate::remote::defs::SimDef::auto_repeat)).
//! - **Tests never send real keys**: everything here is exercised through
//!   the [`KeyInjector`] trait with the fakes in [`fakes`].
//!
//! The backends: Windows sends scan codes through `SendInput`
//! (`windows.rs`), Linux X11/XWayland and KDE Wayland (portal/libei) go
//! through enigo (`linux.rs`), macOS through enigo's CGEvent (`macos.rs`).

use std::fmt;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::cards::{HoldMode, ResolvedCard};
use super::keys::{KeyCombo, KeyTok, Mod};

#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// The platform backend for this session, or a refusal with a clear reason.
pub fn probe() -> Result<Box<dyn KeyInjector>, Refusal> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::probe()
    }
    #[cfg(target_os = "macos")]
    {
        macos::probe()
    }
    #[cfg(windows)]
    {
        windows::probe()
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(Refusal::platform(
            "This platform cannot inject keys for the hotkey remote.",
        ))
    }
}

/// One key event of a combo: a modifier on its own, or the key itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStep {
    Mod(Mod),
    Key(KeyTok),
}

/// Why a send was refused, and the sentence that says so to the user. The
/// kind is for logic and tests; the reason is what the UI shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub kind: RefusalKind,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    /// The value or the card is not usable.
    Bad,
    /// The remote is switched off.
    Off,
    /// Nothing is connected.
    NotConnected,
    /// The connected simulator is on another computer.
    NotLocal,
    /// The simulator publishes no key for this card.
    NoKey,
    /// Too fast: the rate limit.
    RateLimited,
    /// The hold limit was reached and the key was released.
    MaxHold,
    /// The simulator window could not be brought to the front.
    BringToFront,
    /// The simulator runs elevated and this app does not (Windows).
    Admin,
    /// This platform or session cannot inject.
    Platform,
    /// The backend failed to send.
    Injection,
}

impl Refusal {
    pub fn new(kind: RefusalKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }

    /// A refusal of the value or the card.
    pub fn bad(reason: impl Into<String>) -> Self {
        Self::new(RefusalKind::Bad, reason)
    }

    pub fn platform(reason: impl Into<String>) -> Self {
        Self::new(RefusalKind::Platform, reason)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for Refusal {}

/// A backend failure to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectError {
    pub reason: String,
}

impl InjectError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for InjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for InjectError {}

impl From<InjectError> for Refusal {
    fn from(e: InjectError) -> Self {
        Refusal::new(RefusalKind::Injection, e.reason)
    }
}

/// What the engine needs to know about the connected simulator: its process
/// (0 when unknown) and the label the reasons use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetInfo {
    pub pid: u32,
    pub label: String,
}

/// A key injector: one platform backend. The engine owns it and calls it
/// from its own thread only; [`Send`] is what lets the box move to that
/// thread. The methods take `&mut self` because the backends track what
/// they hold down (enigo releases held keys when it is dropped).
pub trait KeyInjector: Send {
    /// The backend's name, for logs and refusals.
    fn name(&self) -> &'static str;

    /// The platform checks before sending (Windows: the simulator runs
    /// elevated and this app does not — the events would be dropped
    /// silently). `Ok(())` when sending can work.
    fn prepare(&mut self, target: &TargetInfo) -> Result<(), Refusal> {
        let _ = target;
        Ok(())
    }

    /// Bring the simulator window to the front and verify it, where the
    /// platform allows it. `Err` with a clear reason when it cannot be done
    /// — with `BringToFront` on, the engine then sends nothing.
    fn bring_to_front(&mut self, target: &TargetInfo) -> Result<(), Refusal>;

    /// Press one step of a combo.
    fn press(&mut self, step: KeyStep) -> Result<(), InjectError>;

    /// Release one step of a combo.
    fn release(&mut self, step: KeyStep) -> Result<(), InjectError>;
}

/// The clock the engine and the sequences work with: real time in the app,
/// a hand-cranked fake in the tests.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
    fn sleep_ms(&self, ms: u64);
}

/// The real clock: milliseconds since the first use.
pub struct RealClock;

static BOOT: OnceLock<Instant> = OnceLock::new();

impl Clock for RealClock {
    fn now_ms(&self) -> u64 {
        BOOT.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

// The safety constants. One minimum-hold constant for every tap (games
// poll); the rest are the safety envelope.
/// Every tap holds the key down at least this long.
pub const MIN_TAP_HOLD_MS: u64 = 50;
/// The small gap between modifier presses and the key press.
pub const MOD_GAP_MS: u64 = 15;
/// At most one key-sending action per this interval (releases exempt).
pub const MIN_ACTION_GAP_MS: u64 = 50;
/// A held key is released by itself after this long.
pub const MAX_HOLD_MS: u64 = 30_000;

/// The steps of a combo in send order: modifiers first (Ctrl, Alt, Shift),
/// the key last.
pub fn steps_of(combo: &KeyCombo) -> Vec<KeyStep> {
    let mut steps: Vec<KeyStep> = combo.mod_list().into_iter().map(KeyStep::Mod).collect();
    steps.push(KeyStep::Key(combo.key));
    steps
}

/// Press a combo: modifiers first with a small gap, the key last. On a
/// failure the steps already pressed are released again before the error
/// comes back — a combo never leaves a key stuck.
pub fn press_combo(
    inj: &mut dyn KeyInjector,
    clock: &dyn Clock,
    combo: &KeyCombo,
) -> Result<(), InjectError> {
    let steps = steps_of(combo);
    for i in 0..steps.len() {
        if let Err(e) = inj.press(steps[i]) {
            // Unwind what went down already, best effort.
            for done in steps[..i].iter().rev() {
                let _ = inj.release(*done);
            }
            return Err(e);
        }
        if i + 1 < steps.len() {
            clock.sleep_ms(MOD_GAP_MS);
        }
    }
    Ok(())
}

/// Release a combo: the key first, then the modifiers in reverse order.
/// Every step is tried even when one fails; the first error comes back.
pub fn release_combo(
    inj: &mut dyn KeyInjector,
    clock: &dyn Clock,
    combo: &KeyCombo,
) -> Result<(), InjectError> {
    let steps = steps_of(combo);
    let mut first_err: Option<InjectError> = None;
    for (i, step) in steps.iter().rev().enumerate() {
        if let Err(e) = inj.release(*step) {
            first_err.get_or_insert(e);
        }
        if i + 1 < steps.len() {
            clock.sleep_ms(MOD_GAP_MS);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Tap a combo: press, hold at least [`MIN_TAP_HOLD_MS`] so polling games
/// see the key, release.
pub fn tap_combo(
    inj: &mut dyn KeyInjector,
    clock: &dyn Clock,
    combo: &KeyCombo,
) -> Result<(), InjectError> {
    press_combo(inj, clock, combo)?;
    clock.sleep_ms(MIN_TAP_HOLD_MS);
    release_combo(inj, clock, combo)
}

/// Tap a combo twice, the two key presses [`interval_ms`] apart — the
/// double-tap card behaviour (off by default; for the rare game action that
/// is a double keypress). The interval is measured press-to-press.
pub fn tap_combo_double(
    inj: &mut dyn KeyInjector,
    clock: &dyn Clock,
    combo: &KeyCombo,
    interval_ms: u64,
) -> Result<(), InjectError> {
    let start = clock.now_ms();
    tap_combo(inj, clock, combo)?;
    let waited = interval_ms.saturating_sub(clock.now_ms().saturating_sub(start));
    if waited > 0 {
        clock.sleep_ms(waited);
    }
    tap_combo(inj, clock, combo)
}

/// The engine: the safety rules and the hold/tap state machine over any
/// injector and clock. Tests drive it synchronously with the fakes; the app
/// runs it on its engine thread.
pub struct RemoteEngine<C: Clock> {
    inj: Box<dyn KeyInjector>,
    clock: C,
    /// The card whose key is down (a KeepDown hold) or waiting for its
    /// release (an `Off`/`SendAfter` hold).
    held: Option<Held>,
    /// A SendAfter hold's delay and other key.
    pending_after: Option<PendingAfter>,
    /// Actions are rate limited by this; releases exempt. `None` until
    /// the first action, so a fresh engine is never rate limited.
    last_action_ms: Option<u64>,
    /// A held key is released by itself after this long; [`MAX_HOLD_MS`]
    /// unless the test tool shortens it.
    pub max_hold_ms: u64,
    /// Set when the max-hold rule released a key by itself; for the log
    /// and the UI.
    pub auto_released: bool,
}

struct Held {
    action: String,
    combo: KeyCombo,
    started_ms: u64,
    mode: HoldState,
    /// Waiting: the release tapped (or the delay fired and the other key
    /// went out).
    fired: bool,
}

#[derive(PartialEq, Eq)]
enum HoldState {
    /// The key is down while the card is held.
    KeepDown,
    /// Nothing is down yet: a quick release taps, or the SendAfter delay
    /// sends the other key.
    Waiting,
}

struct PendingAfter {
    delay_ms: u64,
    key: KeyCombo,
}

/// The per-send context the engine checks before touching the injector.
#[derive(Debug, Clone, Default)]
pub struct Gate {
    pub enabled: bool,
    /// `Some` when a simulator is connected; the value says whether it is
    /// on this computer.
    pub connected: Option<bool>,
    pub bring_to_front: bool,
    pub target: Option<TargetInfo>,
}

impl Gate {
    fn base_refusal(&self) -> Result<(), Refusal> {
        if !self.enabled {
            return Err(Refusal::new(
                RefusalKind::Off,
                "The hotkey remote is off. Turn it on in the app's settings.",
            ));
        }
        match self.connected {
            None => {
                return Err(Refusal::new(
                    RefusalKind::NotConnected,
                    "No simulator is connected.",
                ))
            }
            Some(false) => {
                return Err(Refusal::new(
                    RefusalKind::NotLocal,
                    "The connected simulator is not on this computer; the remote injects keys only on the computer running the app.",
                ))
            }
            Some(true) => {}
        }
        Ok(())
    }

    /// Bring-to-front and the platform checks before sending. With the
    /// toggle on, a failure here refuses the send — nothing goes out.
    fn before_send(&self, inj: &mut dyn KeyInjector) -> Result<(), Refusal> {
        self.base_refusal()?;
        let Some(target) = self.target.as_ref() else {
            // Connected but the process is unknown: nothing to verify
            // against. With BringToFront on that is a refusal; with it off
            // the keys go to whatever is focused.
            if self.bring_to_front {
                return Err(Refusal::new(
                    RefusalKind::BringToFront,
                    "The simulator's window could not be identified, so it cannot be brought to the front. Turn Bring to front off to send keys to whatever is focused.",
                ));
            }
            return Ok(());
        };
        inj.prepare(target)?;
        if self.bring_to_front {
            inj.bring_to_front(target)?;
        }
        Ok(())
    }
}

impl<C: Clock> RemoteEngine<C> {
    pub fn new(inj: Box<dyn KeyInjector>, clock: C) -> Self {
        Self {
            inj,
            clock,
            held: None,
            pending_after: None,
            last_action_ms: None,
            max_hold_ms: MAX_HOLD_MS,
            auto_released: false,
        }
    }

    /// The action id of the held card, if any.
    pub fn held_action(&self) -> Option<&str> {
        self.held.as_ref().map(|h| h.action.as_str())
    }

    fn rate_limited(&self) -> Result<(), Refusal> {
        let now = self.clock.now_ms();
        if self
            .last_action_ms
            .is_some_and(|last| now.saturating_sub(last) < MIN_ACTION_GAP_MS)
        {
            return Err(Refusal::new(
                RefusalKind::RateLimited,
                "The remote is rate-limited; wait a moment before the next key.",
            ));
        }
        Ok(())
    }

    fn card_key(card: &ResolvedCard) -> Result<KeyCombo, Refusal> {
        match card.key {
            Some(key) if key.is_allowed() => Ok(key),
            _ => Err(Refusal::new(
                RefusalKind::NoKey,
                format!(
                    "\"{}\" has no key assigned — the simulator publishes no keyboard shortcut for it.",
                    card.label
                ),
            )),
        }
    }

    /// Release a held key that passed the max-hold limit. Returns the
    /// action when it did.
    fn expire(&mut self) -> Option<String> {
        let held = self.held.as_ref()?;
        if self.clock.now_ms().saturating_sub(held.started_ms) <= self.max_hold_ms {
            return None;
        }
        let combo = held.combo;
        let action = held.action.clone();
        let was_down = held.mode == HoldState::KeepDown;
        self.held = None;
        self.pending_after = None;
        if !was_down {
            // A Waiting hold has no key down; its Release was lost, so it
            // only ends here instead of wedging the next press forever.
            log::warn!("remote: waiting hold of {action} expired");
            return Some(action);
        }
        // Best effort: the key must not stay down even if the release
        // fails; the failure is logged, not thrown.
        if release_combo(self.inj.as_mut(), &self.clock, &combo).is_err() {
            log::error!("remote: auto-release of {action} failed");
        }
        self.auto_released = true;
        Some(action)
    }

    /// Tap a card: one key press (twice for a double-tap card), held at
    /// least [`MIN_TAP_HOLD_MS`].
    pub fn tap(&mut self, card: &ResolvedCard, gate: &Gate) -> Result<(), Refusal> {
        gate.before_send(self.inj.as_mut())?;
        if let Some(action) = self.expire() {
            return Err(Refusal::new(
                RefusalKind::MaxHold,
                format!(
                    "\"{action}\" was held past its limit and has been released. Press it again."
                ),
            ));
        }
        let combo = Self::card_key(card)?;
        if self.held.is_some() {
            return Err(Refusal::new(
                RefusalKind::Bad,
                "A card is held; release it first.",
            ));
        }
        self.rate_limited()?;
        self.last_action_ms = Some(self.clock.now_ms());
        match card.double_tap {
            Some(dt) if dt.is_valid() => {
                tap_combo_double(self.inj.as_mut(), &self.clock, &combo, dt.interval_ms)
            }
            _ => tap_combo(self.inj.as_mut(), &self.clock, &combo),
        }
        .map_err(Refusal::from)
    }

    /// Start a card's hold. `KeepDown` presses the key now (a tap is one
    /// step, the hold keeps it moving); `Off`/`SendAfter` wait for the
    /// release — a quick release taps, and a SendAfter hold sends its other
    /// key once the delay has passed (see [`Self::tick`]). The max-hold
    /// rule releases a KeepDown key by itself after [`MAX_HOLD_MS`].
    pub fn press(&mut self, card: &ResolvedCard, gate: &Gate) -> Result<(), Refusal> {
        gate.before_send(self.inj.as_mut())?;
        if let Some(action) = self.expire() {
            return Err(Refusal::new(
                RefusalKind::MaxHold,
                format!(
                    "\"{action}\" was held past its limit and has been released. Press it again."
                ),
            ));
        }
        let combo = Self::card_key(card)?;
        if self.held.is_some() {
            return Err(Refusal::new(
                RefusalKind::Bad,
                "A card is already held; release it first.",
            ));
        }
        self.rate_limited()?;
        self.last_action_ms = Some(self.clock.now_ms());
        let started = self.clock.now_ms();
        if card.hold == HoldMode::KeepDown {
            press_combo(self.inj.as_mut(), &self.clock, &combo).map_err(Refusal::from)?;
        }
        let after = match card.hold {
            HoldMode::SendAfter { delay_ms, key } => Some(PendingAfter { delay_ms, key }),
            _ => None,
        };
        self.held = Some(Held {
            action: card.action.clone(),
            combo,
            started_ms: started,
            mode: if after.is_none() && card.hold == HoldMode::KeepDown {
                HoldState::KeepDown
            } else {
                HoldState::Waiting
            },
            fired: false,
        });
        self.pending_after = after;
        Ok(())
    }

    /// End a card's hold: a KeepDown key is released; an `Off`/`SendAfter`
    /// card taps now when its other key has not gone out yet. The gate is
    /// re-checked before that tap so it cannot land in another window the
    /// user tabbed to mid-hold; a release of a KeepDown key always goes out.
    pub fn release(&mut self, card: &ResolvedCard, gate: &Gate) -> Result<(), Refusal> {
        self.release_action(&card.action, gate)
    }

    /// End a held card by its action id alone: the release must go through
    /// even when the card no longer resolves in the active layout (the
    /// layout changed or the simulator went away while the card was held),
    /// so the caller never has to resolve the card first. An action nothing
    /// holds is not an error — and not a silent success for a key that is
    /// down either: there is no such key.
    pub fn release_action(&mut self, action: &str, gate: &Gate) -> Result<(), Refusal> {
        let matches = self.held.as_ref().is_some_and(|h| h.action == action);
        if !matches {
            return Ok(());
        }
        let held = self.held.take().expect("checked above");
        self.pending_after = None;
        self.last_action_ms = Some(self.clock.now_ms());
        match held.mode {
            HoldState::KeepDown => release_combo(self.inj.as_mut(), &self.clock, &held.combo),
            HoldState::Waiting if held.fired => Ok(()),
            HoldState::Waiting => {
                // The quick-release tap is a send: run it through the gate so
                // the simulator is prepared and brought to the front first.
                gate.before_send(self.inj.as_mut())?;
                tap_combo(self.inj.as_mut(), &self.clock, &held.combo)
            }
        }
        .map_err(Refusal::from)
    }

    /// The timers: auto-release a held key past [`MAX_HOLD_MS`], and send a
    /// SendAfter card's other key once its delay has passed. Run after
    /// every command and periodically while holds are open. The gate is
    /// re-checked before that key goes out, so it cannot land in another
    /// window the user tabbed to mid-hold.
    pub fn tick(&mut self, gate: &Gate) {
        self.expire();
        let now = self.clock.now_ms();
        let Some(held) = self.held.as_ref() else {
            return;
        };
        if held.mode == HoldState::Waiting
            && !held.fired
            && self
                .pending_after
                .as_ref()
                .is_some_and(|after| now.saturating_sub(held.started_ms) >= after.delay_ms)
        {
            let key = self.pending_after.as_ref().expect("checked above").key;
            // Best effort; the engine keeps going either way. The gate check
            // comes first: a refused send logs and skips, never lands in the
            // wrong window.
            if let Err(e) = gate.before_send(self.inj.as_mut()) {
                log::warn!("remote: hold key not sent: {e}");
                // Decided: the key is skipped, not retried every tick (each
                // retry would bring the simulator to the front again).
                if let Some(h) = self.held.as_mut() {
                    h.fired = true;
                }
                self.pending_after = None;
                return;
            }
            if let Some(h) = self.held.as_mut() {
                h.fired = true;
            }
            self.last_action_ms = Some(now);
            if tap_combo(self.inj.as_mut(), &self.clock, &key).is_err() {
                log::error!("remote: hold key send failed");
            }
        }
    }

    /// Release every held key (disconnect, shutdown, drop).
    pub fn release_all(&mut self) {
        self.pending_after = None;
        if let Some(held) = self
            .held
            .take()
            .filter(|held| held.mode == HoldState::KeepDown)
        {
            if release_combo(self.inj.as_mut(), &self.clock, &held.combo).is_err() {
                log::error!("remote: release-all of {} failed", held.action);
            }
        }
    }
}

impl<C: Clock> Drop for RemoteEngine<C> {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// The fakes the tests run on: a recording injector and a hand-cranked
/// clock. Nothing here ever sends a real key.
#[cfg(test)]
pub mod fakes {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// The recorded events, sharable so a test can keep inspecting them
    /// after the injector moved into an engine.
    #[derive(Clone)]
    pub struct FakeEvents(Arc<Mutex<Vec<(u64, KeyStep, bool)>>>);

    impl FakeEvents {
        /// The recorded steps as `(step, is release?)`.
        pub fn steps(&self) -> Vec<(KeyStep, bool)> {
            self.0
                .lock()
                .expect("fake")
                .iter()
                .map(|(_, s, up)| (*s, *up))
                .collect()
        }

        /// The recorded steps with their clock times.
        pub fn timed(&self) -> Vec<(u64, KeyStep, bool)> {
            self.0.lock().expect("fake").clone()
        }
    }

    /// The fake injector: records every step with the clock time, never
    /// sends anything real.
    #[derive(Default)]
    pub struct FakeInjector {
        pub clock: FakeClock,
        events: Arc<Mutex<Vec<(u64, KeyStep, bool)>>>, // (ms, step, is release?)
        pub fail_on: Arc<Mutex<Option<KeyStep>>>,
        pub front_fail: Arc<Mutex<bool>>,
    }

    impl FakeInjector {
        pub fn new(clock: FakeClock) -> Self {
            Self {
                clock,
                events: Arc::new(Mutex::new(Vec::new())),
                fail_on: Arc::new(Mutex::new(None)),
                front_fail: Arc::new(Mutex::new(false)),
            }
        }

        /// A handle to the recorded events, kept after the injector moved.
        pub fn events(&self) -> FakeEvents {
            FakeEvents(self.events.clone())
        }
    }

    impl KeyInjector for FakeInjector {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn bring_to_front(&mut self, _target: &TargetInfo) -> Result<(), Refusal> {
            if *self.front_fail.lock().expect("fake") {
                return Err(Refusal::new(
                    RefusalKind::BringToFront,
                    "fake: the window was not found",
                ));
            }
            Ok(())
        }
        fn press(&mut self, step: KeyStep) -> Result<(), InjectError> {
            self.record(step, false)
        }
        fn release(&mut self, step: KeyStep) -> Result<(), InjectError> {
            self.record(step, true)
        }
    }

    impl FakeInjector {
        fn record(&self, step: KeyStep, up: bool) -> Result<(), InjectError> {
            if self
                .fail_on
                .lock()
                .expect("fake")
                .as_ref()
                .is_some_and(|f| *f == step)
            {
                return Err(InjectError::new("fake failure"));
            }
            let now = self.clock.now_ms();
            self.events.lock().expect("fake").push((now, step, up));
            Ok(())
        }
    }

    /// The fake clock: time only moves when the engine sleeps.
    #[derive(Clone, Default)]
    pub struct FakeClock(Arc<Mutex<u64>>);

    impl FakeClock {
        pub fn at(&self, ms: u64) {
            *self.0.lock().expect("fake") = ms;
        }
        pub fn get(&self) -> u64 {
            *self.0.lock().expect("fake")
        }
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            *self.0.lock().expect("fake")
        }
        fn sleep_ms(&self, ms: u64) {
            *self.0.lock().expect("fake") += ms;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::{FakeClock, FakeInjector};
    use super::*;
    use crate::remote::cards::{CardColor, CardSize, DoubleTap};

    fn card(action: &str, key: Option<&str>, hold: HoldMode) -> ResolvedCard {
        ResolvedCard {
            action: action.to_string(),
            group: "g".to_string(),
            label: action.to_string(),
            icon: "mulligan".to_string(),
            show_label: true,
            size: CardSize::Small,
            color: CardColor::None,
            key: key.map(|k| KeyCombo::parse(k).expect("key")),
            double_tap: None,
            hold,
            changed: false,
        }
    }

    fn base_gate() -> Gate {
        Gate {
            enabled: true,
            connected: Some(true),
            bring_to_front: false,
            target: Some(TargetInfo {
                pid: 42,
                label: "GSPro".to_string(),
            }),
        }
    }

    #[test]
    fn a_tap_presses_modifiers_first_holds_and_releases_in_reverse() {
        let clock = FakeClock::default();
        clock.at(1000);
        let mut inj = FakeInjector::new(clock.clone());
        let combo = KeyCombo::parse("ctrl+m").unwrap();
        tap_combo(&mut inj, &clock, &combo).unwrap();
        // Ctrl down, gap, M down, min hold, M up, gap, Ctrl up.
        assert_eq!(
            inj.events().steps(),
            vec![
                (KeyStep::Mod(Mod::Control), false),
                (KeyStep::Key(KeyTok::M), false),
                (KeyStep::Key(KeyTok::M), true),
                (KeyStep::Mod(Mod::Control), true),
            ]
        );
        let times = inj.events().timed();
        // The key is held at least MIN_TAP_HOLD_MS: games poll.
        assert!(times[2].0 - times[1].0 >= MIN_TAP_HOLD_MS);
        // The modifier gap is the small constant.
        assert_eq!(times[1].0 - times[0].0, MOD_GAP_MS);
    }

    #[test]
    fn a_failed_press_releases_what_already_went_down() {
        let clock = FakeClock::default();
        let mut inj = FakeInjector::new(clock.clone());
        *inj.fail_on.lock().unwrap() = Some(KeyStep::Key(KeyTok::M));
        let combo = KeyCombo::parse("ctrl+m").unwrap();
        let err = tap_combo(&mut inj, &clock, &combo).unwrap_err();
        assert_eq!(err.reason, "fake failure");
        // Ctrl went down, M failed, Ctrl was released again: nothing stuck.
        assert_eq!(
            inj.events().steps(),
            vec![
                (KeyStep::Mod(Mod::Control), false),
                (KeyStep::Mod(Mod::Control), true),
            ]
        );
    }

    #[test]
    fn double_tap_spaces_the_two_presses_by_the_interval() {
        let clock = FakeClock::default();
        clock.at(0);
        let mut inj = FakeInjector::new(clock.clone());
        let combo = KeyCombo::parse("a").unwrap();
        tap_combo_double(&mut inj, &clock, &combo, 300).unwrap();
        let presses: Vec<u64> = inj
            .events()
            .timed()
            .into_iter()
            .filter(|(_, s, up)| !*up && *s == KeyStep::Key(KeyTok::A))
            .map(|(t, _, _)| t)
            .collect();
        assert_eq!(presses.len(), 2);
        assert_eq!(presses[1] - presses[0], 300);
    }

    #[test]
    fn the_engine_refuses_when_off_disconnected_or_remote() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let c = card("mulligan", Some("ctrl+m"), HoldMode::Off);
        // Off.
        let mut gate = base_gate();
        gate.enabled = false;
        let e = engine.tap(&c, &gate).unwrap_err();
        assert_eq!(e.kind, RefusalKind::Off);
        // Nothing connected.
        let mut gate = base_gate();
        gate.connected = None;
        let e = engine.tap(&c, &gate).unwrap_err();
        assert_eq!(e.kind, RefusalKind::NotConnected);
        // Not on this computer.
        let mut gate = base_gate();
        gate.connected = Some(false);
        let e = engine.tap(&c, &gate).unwrap_err();
        assert_eq!(e.kind, RefusalKind::NotLocal);
        // No key assigned (Infinite Tees).
        let no_key = card("club_up", None, HoldMode::Off);
        let e = engine.tap(&no_key, &base_gate()).unwrap_err();
        assert_eq!(e.kind, RefusalKind::NoKey);
    }

    #[test]
    fn bring_to_front_failure_sends_nothing() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        *inj.front_fail.lock().unwrap() = true;
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let mut gate = base_gate();
        gate.bring_to_front = true;
        let c = card("mulligan", Some("ctrl+m"), HoldMode::Off);
        let e = engine.tap(&c, &gate).unwrap_err();
        assert_eq!(e.kind, RefusalKind::BringToFront);
        // With the toggle off the keys go to whatever is focused.
        let mut gate = base_gate();
        gate.bring_to_front = false;
        engine.tap(&c, &gate).unwrap();
    }

    #[test]
    fn the_rate_limit_refuses_fast_actions_but_never_a_release() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        // A KeepDown press of a single key sends one step and consumes no
        // clock time, so the next action lands inside the rate window.
        let hold = card("fast_forward", Some("space"), HoldMode::KeepDown);
        let tap = card("mulligan", Some("ctrl+m"), HoldMode::Off);
        engine.press(&hold, &base_gate()).unwrap();
        // The release is exempt and ends the hold.
        engine.release(&hold, &base_gate()).unwrap();
        // Immediately after: refused.
        let e = engine.press(&tap, &base_gate()).unwrap_err();
        assert_eq!(e.kind, RefusalKind::RateLimited);
        // After the gap: fine.
        clock.sleep_ms(MIN_ACTION_GAP_MS + 1);
        engine.press(&tap, &base_gate()).unwrap();
        engine.release(&tap, &base_gate()).unwrap();
    }

    #[test]
    fn a_keepdown_hold_presses_and_releases_and_auto_releases() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let c = card("fast_forward", Some("space"), HoldMode::KeepDown);
        engine.press(&c, &base_gate()).unwrap();
        assert_eq!(engine.held_action(), Some("fast_forward"));
        // The key is down.
        assert_eq!(events.steps(), vec![(KeyStep::Key(KeyTok::Space), false)]);
        // Past the max hold, the tick releases it by itself.
        clock.sleep_ms(MAX_HOLD_MS + 1);
        engine.tick(&base_gate());
        assert_eq!(engine.held_action(), None);
        assert!(engine.auto_released);
        assert_eq!(
            events.steps(),
            vec![
                (KeyStep::Key(KeyTok::Space), false),
                (KeyStep::Key(KeyTok::Space), true),
            ]
        );
        // A release after the auto-release does nothing.
        engine.release(&c, &base_gate()).unwrap();
    }

    #[test]
    fn a_past_max_hold_press_is_refused_with_a_reason() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let c = card("fast_forward", Some("space"), HoldMode::KeepDown);
        engine.press(&c, &base_gate()).unwrap();
        clock.sleep_ms(MAX_HOLD_MS + 1);
        // The next hold attempt finds the old one expired and says so.
        let e = engine.press(&c, &base_gate()).unwrap_err();
        assert_eq!(e.kind, RefusalKind::MaxHold);
        // And the old key is down no more.
        assert_eq!(engine.held_action(), None);
        assert_eq!(events.steps().iter().filter(|(_, up)| *up).count(), 1);
    }

    #[test]
    fn a_waiting_hold_with_a_lost_release_expires() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let c = card("scorecard", Some("t"), HoldMode::Off);
        engine.press(&c, &base_gate()).unwrap();
        assert!(engine.held_action().is_some());
        clock.sleep_ms(MAX_HOLD_MS + 1);
        engine.tick(&base_gate());
        assert_eq!(
            engine.held_action(),
            None,
            "the lost release no longer wedges"
        );
        engine.press(&c, &base_gate()).unwrap();
    }

    #[test]
    fn a_quick_release_taps_and_sendafter_waits_its_delay() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        // Off card: a quick press+release taps once.
        let c = card("scorecard", Some("t"), HoldMode::Off);
        engine.press(&c, &base_gate()).unwrap();
        assert!(engine.held_action().is_some());
        engine.release(&c, &base_gate()).unwrap();
        assert_eq!(
            events.steps(),
            vec![
                (KeyStep::Key(KeyTok::T), false),
                (KeyStep::Key(KeyTok::T), true)
            ]
        );

        // SendAfter: quick release taps the card's key; a long hold sends
        // the other key once the delay passed.
        clock.sleep_ms(MIN_ACTION_GAP_MS + 1);
        let send = card(
            "aim",
            Some("up"),
            HoldMode::SendAfter {
                delay_ms: 500,
                key: KeyCombo::parse("down").unwrap(),
            },
        );
        engine.press(&send, &base_gate()).unwrap();
        clock.sleep_ms(200);
        engine.tick(&base_gate());
        assert_eq!(events.steps().len(), 2, "the delay has not passed");
        clock.sleep_ms(400);
        engine.tick(&base_gate());
        // The other key went out on its own; the card's own key never did.
        assert_eq!(
            events.steps(),
            vec![
                (KeyStep::Key(KeyTok::T), false),
                (KeyStep::Key(KeyTok::T), true),
                (KeyStep::Key(KeyTok::Down), false),
                (KeyStep::Key(KeyTok::Down), true),
            ]
        );
        // The release after the fire sends nothing more.
        engine.release(&send, &base_gate()).unwrap();
        assert_eq!(events.steps().len(), 4);
    }

    #[test]
    fn the_sendafter_key_is_gated_so_it_cannot_land_in_another_window() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let front_fail = inj.front_fail.clone();
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let send = card(
            "aim",
            Some("up"),
            HoldMode::SendAfter {
                delay_ms: 500,
                key: KeyCombo::parse("down").unwrap(),
            },
        );
        // The press goes through with a healthy gate.
        engine.press(&send, &base_gate()).unwrap();
        // Past the delay, but the user tabbed to another window mid-hold: the
        // gate now refuses because the simulator cannot be brought to front.
        *front_fail.lock().unwrap() = true;
        let mut gated = base_gate();
        gated.bring_to_front = true;
        clock.sleep_ms(600);
        engine.tick(&gated);
        // The SendAfter key was not sent: the gate refused before the send.
        assert!(
            !events
                .steps()
                .iter()
                .any(|(s, _)| *s == KeyStep::Key(KeyTok::Down)),
            "the gated SendAfter key went out anyway"
        );
    }

    #[test]
    fn the_quick_release_tap_is_gated_too() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let front_fail = inj.front_fail.clone();
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let c = card("scorecard", Some("t"), HoldMode::Off);
        engine.press(&c, &base_gate()).unwrap();
        // The user tabbed away: the gate now refuses bring-to-front.
        *front_fail.lock().unwrap() = true;
        let mut gated = base_gate();
        gated.bring_to_front = true;
        let e = engine.release(&c, &gated).unwrap_err();
        assert_eq!(e.kind, RefusalKind::BringToFront);
        // The quick-release tap never went out.
        assert!(
            !events
                .steps()
                .iter()
                .any(|(s, up)| *s == KeyStep::Key(KeyTok::T) && !*up),
            "the gated release tap went out anyway"
        );
    }

    #[test]
    fn release_all_lets_no_key_stay_down() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let c = card("fast_forward", Some("space"), HoldMode::KeepDown);
        engine.press(&c, &base_gate()).unwrap();
        engine.release_all();
        assert_eq!(engine.held_action(), None);
        assert_eq!(
            events.steps(),
            vec![
                (KeyStep::Key(KeyTok::Space), false),
                (KeyStep::Key(KeyTok::Space), true),
            ]
        );
    }

    #[test]
    fn a_release_by_action_ends_the_hold_even_when_the_card_is_gone() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let hold = card("fast_forward", Some("space"), HoldMode::KeepDown);
        engine.press(&hold, &base_gate()).unwrap();
        // The card the engine holds under this action is gone from the
        // active layout; the release names the held action alone and must
        // still lift the key.
        engine.release_action("fast_forward", &base_gate()).unwrap();
        assert_eq!(engine.held_action(), None);
        assert_eq!(
            events.steps(),
            vec![
                (KeyStep::Key(KeyTok::Space), false),
                (KeyStep::Key(KeyTok::Space), true),
            ]
        );
        // An action nothing holds: not an error, nothing sent.
        let before = events.steps().len();
        engine
            .release_action("never_pressed", &base_gate())
            .unwrap();
        assert_eq!(events.steps().len(), before);
        // After the max-hold rule released the key by itself, a release by
        // action still reports no key down.
        clock.sleep_ms(MIN_ACTION_GAP_MS + 1);
        engine.press(&hold, &base_gate()).unwrap();
        clock.sleep_ms(MAX_HOLD_MS + 1);
        engine.tick(&base_gate());
        engine.release_action("fast_forward", &base_gate()).unwrap();
        assert_eq!(engine.held_action(), None);
    }

    #[test]
    fn a_double_tap_card_sends_its_key_twice() {
        let clock = FakeClock::default();
        clock.at(0);
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let mut engine = RemoteEngine::new(Box::new(inj), clock.clone());
        let mut c = card("toggle", Some("escape"), HoldMode::Off);
        c.double_tap = Some(DoubleTap { interval_ms: 300 });
        engine.tap(&c, &base_gate()).unwrap();
        let downs = events.steps().iter().filter(|(_, up)| !*up).count();
        assert_eq!(downs, 2);
    }
}
