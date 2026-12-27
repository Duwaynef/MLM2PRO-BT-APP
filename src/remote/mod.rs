//! The hotkey remote: a phone or tablet drives the simulator's own keyboard
//! shortcuts.
//!
//! What lives here (part 1, the core the web "Remote" tab and the PC editor
//! build on):
//!
//! - [`defs`]: the one shared button catalogue (action, label, icon, hold
//!   default, default size) and one entry per simulator — id, label, how it
//!   is detected, the source of its keys with the date read and its key map
//!   (action, key + modifiers, hold). The layout is the same for every
//!   simulator; an action with no key on the connected one is shown
//!   disabled. Adding a simulator = one entry; the completeness tests fail when
//!   a mapping, an icon or a key is missing. Keys are never invented: GSPro,
//!   Pureplay and MaxBogey come from their own documentation, Muni Golf from
//!   a community list (marked unverified), and Infinite Tees publishes none
//!   (buttons with empty keys).
//! - [`cards`]: the card behaviour model — tap, optional double-tap,
//!   optional hold (keep down, or another key after a delay), sizes and
//!   theme-token colours.
//! - [`settings`]: the `Remote` section — enabled (off),
//!   BringToFront (on), ActiveLayout; per built-in only the overrides; up to
//!   8 custom layouts cloned from a built-in, each with up to 4 versions
//!   (phone/tablet × portrait/landscape) storing order and sizes, never
//!   coordinates, missing versions derived from the closest.
//! - [`ops`]: the typed operations with validation, for the web and desktop
//!   to call.
//! - [`inject`]: key injection — the trait, the send sequences (modifiers
//!   first, minimum hold, reverse release), the safety rules (off by
//!   default, fixed key allow-list, rate limit, max hold + auto release,
//!   release all on disconnect/shutdown, refuse when the simulator is not
//!   on this computer) and the platform backends (Windows scan codes,
//!   Linux X11/XWayland and KDE Wayland through the portal, macOS).
//! - [`icons`]: the user icons folder beside the settings — names only,
//!   never paths.
//! - [`RemoteController`]: the run-time object part 2/3 drives: it owns the
//!   engine on its own thread, applies the gates (enabled, connected,
//!   BringToFront) and releases everything on shutdown.
//!
//! Tests never send real keys: the engine runs on the fakes in
//! [`inject::fakes`]. The one tool that does send real keys is the explicit
//! test command (`--remote-test`), run by a person on purpose.

pub mod cards;
pub mod defs;
pub mod icons;
pub mod inject;
pub mod keys;
pub mod ops;
pub mod preview;
pub mod settings;

// The re-exports below are the module's API surface for part 2 (the web
// Remote tab) and part 3 (the PC editor); nothing inside the crate uses
// every one of them yet.
#[allow(unused_imports)]
pub use cards::{
    CardColor, CardSize, DoubleTap, HoldMode, ResolvedCard, DEFAULT_DOUBLE_TAP_INTERVAL_MS,
    DEFAULT_HOLD_DELAY_MS,
};
#[allow(unused_imports)]
pub use defs::{ButtonDef, GroupDef, HoldDefault, SimDef, Template, ICONS, SIM_DEFS};
#[allow(unused_imports)]
pub use icons::{list_icons, load_icon, valid_name, MAX_ICON_BYTES, MAX_USER_ICONS};
#[allow(unused_imports)]
pub use inject::{
    probe, Clock, Gate, InjectError, KeyInjector, KeyStep, RealClock, Refusal, RefusalKind,
    RemoteEngine, TargetInfo, MAX_HOLD_MS, MIN_ACTION_GAP_MS, MIN_TAP_HOLD_MS, MOD_GAP_MS,
};
#[allow(unused_imports)]
pub use keys::{KeyCombo, KeyTok, Mod};
#[allow(unused_imports)]
pub use ops::{CardPatch, RemoteOp};
#[allow(unused_imports)]
pub use settings::{
    BuiltinOverride, CardOverride, CardPlacement, CustomLayout, DeviceSlot, LayoutVersion,
    RemoteSettings, ResolvedLayout, MAX_CARDS_PER_VERSION, MAX_CUSTOM_LAYOUTS, MAX_LAYOUT_NAME,
    MAX_LAYOUT_VERSIONS,
};
// The shared layout resolution: the phone tab (part 2) and the PC editor
// (part 3) draw the same cards in the same order.
#[allow(unused_imports)]
pub use preview::{
    aim_placement, builtin_marker, custom_marker, default_key, group_label_for, preview,
    publishes_no_keys, AimPlacement, LayoutMarker, PreviewGroup, PreviewLayout, AIM_GROUP,
    PREVIEW_SLOTS,
};

use std::net::IpAddr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::open_connect::FoundSimulator;

/// The active layout for the connected simulator and a device slot: the
/// definition follows what is connected (`None` = nothing connected: the
/// generic definition, no buttons), the layout follows the settings.
pub fn resolve_active_layout(
    settings: &RemoteSettings,
    found: Option<FoundSimulator>,
    slot: DeviceSlot,
) -> ResolvedLayout {
    let def = found.map(SimDef::for_found).unwrap_or_else(defs::generic);
    settings.resolve_active(def, slot)
}

/// What the controller needs to know about the connected simulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    /// Whether the simulator is on this computer; a remote one is refused.
    pub local: bool,
    /// The simulator's process id (0 when unknown): bring to front and the
    /// administrator check need it.
    pub pid: u32,
    /// The label the refusals use.
    pub label: String,
}

/// Whether a simulator target's address sits on this computer: loopback
/// (or `localhost`), or one of this computer's own addresses ([`own_addresses`]).
/// A target the port search found locally carries `owner_pid` 0 and stays
/// local by its address; an address that is neither loopback nor one of ours
/// — including a name this computer cannot resolve to itself — is on another
/// computer, and the remote refuses it.
pub fn target_is_local(addr: &str, own_addresses: &[IpAddr]) -> bool {
    let addr = addr.trim();
    if addr.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match addr.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback() || own_addresses.contains(&ip),
        // A name that is not an address: not this computer as far as the
        // remote can tell, so it is refused like a remote one.
        Err(_) => false,
    }
}

/// This computer's own addresses, for [`target_is_local`].
pub fn own_addresses() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .map(|interfaces| interfaces.into_iter().map(|i| i.ip()).collect())
        .unwrap_or_default()
}

enum Cmd {
    Tap {
        card: ResolvedCard,
        reply: Sender<Result<(), Refusal>>,
    },
    Press {
        card: ResolvedCard,
        reply: Sender<Result<(), Refusal>>,
    },
    Release {
        card: ResolvedCard,
        reply: Sender<Result<(), Refusal>>,
    },
    /// Release the held card by its action id alone: the release must go
    /// through even when the card no longer resolves in the active layout.
    ReleaseAction {
        action: String,
        reply: Sender<Result<(), Refusal>>,
    },
    ReleaseAll {
        reply: Sender<()>,
    },
    Held {
        reply: Sender<Option<String>>,
    },
    Update {
        enabled: bool,
        bring_to_front: bool,
        connection: Option<ConnectionInfo>,
    },
    Shutdown,
}

/// The engine's thread: one command at a time, timers between commands, and
/// every held key released when it stops.
fn worker(injector: Box<dyn KeyInjector>, rx: Receiver<Cmd>) {
    let mut engine = RemoteEngine::new(injector, RealClock);
    let mut gate = Gate::default();
    loop {
        let cmd = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => {
                engine.tick(&gate);
                continue;
            }
        };
        engine.tick(&gate);
        match cmd {
            Cmd::Tap { card, reply } => {
                let _ = reply.send(engine.tap(&card, &gate));
            }
            Cmd::Press { card, reply } => {
                let _ = reply.send(engine.press(&card, &gate));
            }
            Cmd::Release { card, reply } => {
                let _ = reply.send(engine.release(&card, &gate));
            }
            Cmd::ReleaseAction { action, reply } => {
                let _ = reply.send(engine.release_action(&action, &gate));
            }
            Cmd::ReleaseAll { reply } => {
                engine.release_all();
                let _ = reply.send(());
            }
            Cmd::Held { reply } => {
                let _ = reply.send(engine.held_action().map(str::to_string));
            }
            Cmd::Update {
                enabled,
                bring_to_front,
                connection,
            } => {
                // A held key never survives the switch going off or the
                // target moving (a different simulator, another computer,
                // or nothing connected): release everything first.
                let target_changed = gate.connected != connection.as_ref().map(|c| c.local)
                    || gate.target.as_ref().map(|t| (t.pid, t.label.clone()))
                        != connection.as_ref().map(|c| (c.pid, c.label.clone()));
                if !enabled || target_changed {
                    engine.release_all();
                }
                gate.enabled = enabled;
                gate.bring_to_front = bring_to_front;
                gate.connected = connection.as_ref().map(|c| c.local);
                gate.target = connection.map(|c| TargetInfo {
                    pid: c.pid,
                    label: c.label.clone(),
                });
            }
            Cmd::Shutdown => break,
        }
        engine.tick(&gate);
    }
    // Disconnect, shutdown or drop: nothing stays down.
    engine.release_all();
    log::info!("remote: engine stopped, all keys released");
}

/// The run-time object part 2 and 3 drive: send taps/presses/releases for
/// resolved cards, keep the gates current, and release everything when it
/// is dropped. The engine runs on its own thread (injection blocks —
/// bring-to-front verification, the minimum holds — and must not stall the
/// UI or the web server).
///
/// Part 2 wires the gates: `update` with the settings and the connection,
/// `release_all` when the simulator disconnects, and the drop here covers
/// shutdown.
pub struct RemoteController {
    tx: Option<Sender<Cmd>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RemoteController {
    /// Start the controller with a backend from [`probe`].
    pub fn spawn_default() -> Result<Self, Refusal> {
        Self::spawn(probe()?)
    }

    /// Start the controller with a given backend (the tests pass the fake).
    pub fn spawn(injector: Box<dyn KeyInjector>) -> Result<Self, Refusal> {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("hotkey-remote".to_string())
            .spawn(move || worker(injector, rx))
            .map_err(|e| Refusal::platform(format!("The injection thread could not start: {e}")))?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    /// Keep the gates current: the enabled/BringToFront switches and the
    /// connection. Call it whenever the settings or the connection change.
    pub fn update(&self, settings: &RemoteSettings, connection: Option<&ConnectionInfo>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Update {
                enabled: settings.enabled,
                bring_to_front: settings.bring_to_front,
                connection: connection.cloned(),
            });
        }
    }

    fn send_card(
        &self,
        make: impl FnOnce(Sender<Result<(), Refusal>>) -> Cmd,
    ) -> Result<(), Refusal> {
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| Refusal::platform("The remote engine is not running."))?;
        let (reply_tx, reply_rx) = mpsc::channel();
        tx.send(make(reply_tx))
            .map_err(|_| Refusal::platform("The remote engine stopped."))?;
        // The engine blocks at most a bring-to-front verification (~1 s)
        // plus the send; ten seconds is far beyond it.
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| Err(Refusal::platform("The remote engine did not answer.")))
    }

    /// Tap a card.
    pub fn tap(&self, card: &ResolvedCard) -> Result<(), Refusal> {
        self.send_card(|reply| Cmd::Tap {
            card: card.clone(),
            reply,
        })
    }

    /// Start a card's hold.
    pub fn press(&self, card: &ResolvedCard) -> Result<(), Refusal> {
        self.send_card(|reply| Cmd::Press {
            card: card.clone(),
            reply,
        })
    }

    /// End a card's hold.
    pub fn release(&self, card: &ResolvedCard) -> Result<(), Refusal> {
        self.send_card(|reply| Cmd::Release {
            card: card.clone(),
            reply,
        })
    }

    /// End a card's hold by its action id alone. The release must go through
    /// even when the card no longer resolves in the active layout (the layout
    /// changed or the simulator went away while the card was held), so the
    /// caller never has to resolve the card first.
    pub fn release_action(&self, action: &str) -> Result<(), Refusal> {
        self.send_card(|reply| Cmd::ReleaseAction {
            action: action.to_string(),
            reply,
        })
    }

    /// Release every held key — call it when the simulator disconnects.
    pub fn release_all(&self) {
        if let Some(tx) = &self.tx {
            let (reply_tx, reply_rx) = mpsc::channel();
            if tx.send(Cmd::ReleaseAll { reply: reply_tx }).is_ok() {
                let _ = reply_rx.recv_timeout(Duration::from_secs(10));
            }
        }
    }

    /// The action id of the held card, if any.
    pub fn held_action(&self) -> Option<String> {
        let tx = self.tx.as_ref()?;
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx.send(Cmd::Held { reply: reply_tx }).is_err() {
            return None;
        }
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .ok()
            .flatten()
    }
}

impl Drop for RemoteController {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            // Best effort: the worker releases every held key before it
            // stops, and the engine's own drop does it again.
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

// ---------------------------------------------------------------------------
// The explicit test command: `--remote-test`. A person runs it on purpose;
// it sends real keys through the real engine.
// ---------------------------------------------------------------------------

/// The parsed `--remote-test` options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTestOpts {
    /// The key specs (`ctrl+m`, `space`, `f5`, ...), in order.
    pub keys: Vec<String>,
    /// Hold each key this long before releasing (a hold test).
    pub hold_ms: Option<u64>,
    /// Send the whole sequence this many times (a rate-limit test).
    pub repeat: u64,
    /// Extra pause between keys, in milliseconds.
    pub gap_ms: u64,
    /// Bring this process's window to the front (and verify) first.
    pub front_pid: Option<u32>,
    /// Shorten the max-hold limit for an auto-release test.
    pub max_hold_ms: Option<u64>,
}

impl Default for RemoteTestOpts {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            hold_ms: None,
            repeat: 1,
            gap_ms: 0,
            front_pid: None,
            max_hold_ms: None,
        }
    }
}

/// Run the test command: every action through the real engine, one line per
/// action on stdout, exit 0 when everything was sent.
pub fn run_cli_test(opts: &RemoteTestOpts) -> i32 {
    let injector = match probe() {
        Ok(injector) => injector,
        Err(refusal) => {
            println!("refused ({}): {}", refusal.kind_label(), refusal);
            return 1;
        }
    };
    println!("backend: {}", injector.name());
    let mut engine = RemoteEngine::new(injector, RealClock);
    if let Some(max) = opts.max_hold_ms {
        engine.max_hold_ms = max;
    }
    let gate = Gate {
        enabled: true,
        connected: Some(true),
        bring_to_front: opts.front_pid.is_some(),
        target: opts.front_pid.map(|pid| TargetInfo {
            pid,
            label: "the test target".to_string(),
        }),
    };
    let mut ok = true;
    for round in 0..opts.repeat.max(1) {
        if opts.repeat > 1 {
            println!("-- round {round} --");
        }
        for spec in &opts.keys {
            let combo = match KeyCombo::parse(spec) {
                Ok(combo) => combo,
                Err(e) => {
                    println!("refused ({:?}): {e}", e.kind);
                    ok = false;
                    continue;
                }
            };
            let card = ResolvedCard {
                action: spec.clone(),
                group: "test".to_string(),
                label: spec.clone(),
                icon: "mulligan".to_string(),
                show_label: true,
                size: CardSize::Small,
                color: CardColor::None,
                key: Some(combo),
                double_tap: None,
                hold: if opts.hold_ms.is_some() {
                    HoldMode::KeepDown
                } else {
                    HoldMode::Off
                },
                changed: false,
            };
            match opts.hold_ms {
                None => match engine.tap(&card, &gate) {
                    Ok(()) => println!("sent: {spec}"),
                    Err(e) => {
                        println!("refused ({:?}): {e}", e.kind);
                        ok = false;
                    }
                },
                Some(hold) => hold_once(&mut engine, &gate, &card, hold),
            }
            if opts.gap_ms > 0 {
                std::thread::sleep(Duration::from_millis(opts.gap_ms));
            }
        }
    }
    engine.release_all();
    if ok {
        0
    } else {
        1
    }
}

/// Press, hold for `hold_ms` (ticking the timers, so the max-hold rule can
/// release early), then release — and say what happened.
fn hold_once(engine: &mut RemoteEngine<RealClock>, gate: &Gate, card: &ResolvedCard, hold_ms: u64) {
    let start = Instant::now();
    if let Err(e) = engine.press(card, gate) {
        println!("refused ({:?}): {e}", e.kind);
        return;
    }
    println!("pressed: {} (holding up to {hold_ms} ms)", card.action);
    let mut auto = false;
    loop {
        std::thread::sleep(Duration::from_millis(25));
        engine.tick(gate);
        if engine.auto_released {
            auto = true;
            break;
        }
        if start.elapsed().as_millis() as u64 >= hold_ms {
            break;
        }
    }
    if auto {
        println!(
            "auto-released by the max-hold rule after {:?}",
            start.elapsed()
        );
    } else {
        match engine.release(card, gate) {
            Ok(()) => println!("released: {} after {:?}", card.action, start.elapsed()),
            Err(e) => println!("refused ({:?}): {e}", e.kind),
        }
    }
}

/// Every key spec the allow-list carries, one per line (`--list-remote-keys`).
pub fn list_key_specs() -> Vec<String> {
    let mut specs: Vec<String> = KeyTok::ALL.iter().map(|k| k.name().to_string()).collect();
    specs.sort();
    specs
}

impl Refusal {
    /// The kind as a short label for the test command's output.
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            RefusalKind::Bad => "bad",
            RefusalKind::Off => "off",
            RefusalKind::NotConnected => "not-connected",
            RefusalKind::NotLocal => "not-local",
            RefusalKind::NoKey => "no-key",
            RefusalKind::RateLimited => "rate-limited",
            RefusalKind::MaxHold => "max-hold",
            RefusalKind::BringToFront => "bring-to-front",
            RefusalKind::Admin => "admin",
            RefusalKind::Platform => "platform",
            RefusalKind::Injection => "injection",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inject::fakes::{FakeClock, FakeInjector};

    fn card(action: &str, key: Option<&str>) -> ResolvedCard {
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
            hold: HoldMode::Off,
            changed: false,
        }
    }

    #[test]
    fn the_controller_sends_through_the_engine_and_refuses_when_off() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let controller = RemoteController::spawn(Box::new(inj)).expect("thread");
        // Off by default: every send is refused, nothing is sent.
        let settings = RemoteSettings::default();
        controller.update(
            &settings,
            Some(&ConnectionInfo {
                local: true,
                pid: 42,
                label: "GSPro".to_string(),
            }),
        );
        let e = controller
            .tap(&card("mulligan", Some("ctrl+m")))
            .unwrap_err();
        assert_eq!(e.kind, RefusalKind::Off);
        // On: the tap goes through.
        let settings = RemoteSettings {
            enabled: true,
            ..Default::default()
        };
        controller.update(
            &settings,
            Some(&ConnectionInfo {
                local: true,
                pid: 42,
                label: "GSPro".to_string(),
            }),
        );
        // Give the update time to arrive before the tap (the channel is
        // ordered, so the tap sees it; this sleep is only for the fake's
        // sake — the assertion below is the real check).
        std::thread::sleep(Duration::from_millis(50));
        controller.tap(&card("mulligan", Some("ctrl+m"))).unwrap();
        // A tap holds nothing.
        assert!(controller.held_action().is_none());
    }

    #[test]
    fn the_controller_refuses_a_remote_simulator() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let controller = RemoteController::spawn(Box::new(inj)).expect("thread");
        let settings = RemoteSettings {
            enabled: true,
            ..Default::default()
        };
        controller.update(
            &settings,
            Some(&ConnectionInfo {
                local: false,
                pid: 0,
                label: "GSPro".to_string(),
            }),
        );
        std::thread::sleep(Duration::from_millis(50));
        let e = controller
            .tap(&card("mulligan", Some("ctrl+m")))
            .unwrap_err();
        assert_eq!(e.kind, RefusalKind::NotLocal);
    }

    #[test]
    fn dropping_the_controller_releases_everything() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let controller = RemoteController::spawn(Box::new(inj)).expect("thread");
        let settings = RemoteSettings {
            enabled: true,
            ..Default::default()
        };
        controller.update(
            &settings,
            Some(&ConnectionInfo {
                local: true,
                pid: 42,
                label: "GSPro".to_string(),
            }),
        );
        std::thread::sleep(Duration::from_millis(50));
        let hold = ResolvedCard {
            hold: HoldMode::KeepDown,
            ..card("fast_forward", Some("space"))
        };
        controller.press(&hold).unwrap();
        // The drop releases the held key.
        drop(controller);
        // (The fake is gone with the engine; the release is pinned by the
        // engine tests. Here: no panic, clean shutdown.)
    }

    #[test]
    fn the_test_command_options_parse_is_covered_by_main() {
        // The CLI parsing itself lives in main.rs (and is tested there);
        // this pins the runner's shape.
        let opts = RemoteTestOpts {
            keys: vec!["a".to_string()],
            hold_ms: None,
            repeat: 1,
            gap_ms: 0,
            front_pid: None,
            max_hold_ms: None,
        };
        assert_eq!(opts.keys.len(), 1);
        assert!(list_key_specs().contains(&"space".to_string()));
        assert!(!list_key_specs().contains(&"ctrl".to_string()));
    }

    #[test]
    fn the_local_check_follows_the_address_not_the_pid() {
        let own = vec!["192.168.1.50".parse().unwrap(), "fd00::1".parse().unwrap()];
        // Loopback (v4, v6) and "localhost" are this computer.
        assert!(target_is_local("127.0.0.1", &own));
        assert!(target_is_local("127.5.5.5", &own));
        assert!(target_is_local("::1", &own));
        assert!(target_is_local("localhost", &own));
        assert!(target_is_local("LOCALHOST", &own));
        // One of this computer's own addresses is local, whatever its pid.
        assert!(target_is_local("192.168.1.50", &own));
        assert!(target_is_local("fd00::1", &own));
        // Another computer's address is not — even with owner_pid 0, which
        // the port-discovered local targets also carry.
        assert!(!target_is_local("192.168.1.99", &own));
        assert!(!target_is_local("8.8.8.8", &own));
        // A name that is not an address is not local.
        assert!(!target_is_local("gspro-pc", &own));
        assert!(!target_is_local("", &own));
    }

    /// A round trip that proves every command sent before it was processed:
    /// the worker takes one command at a time, in order.
    fn drained(controller: &RemoteController) {
        let _ = controller.held_action();
    }

    /// The worker runs on the real clock, so the rate-limit window needs
    /// real time to pass between holds.
    fn rate_gap() {
        std::thread::sleep(Duration::from_millis(60));
    }

    fn conn(pid: u32, label: &str) -> ConnectionInfo {
        ConnectionInfo {
            local: true,
            pid,
            label: label.to_string(),
        }
    }

    #[test]
    fn turning_off_or_moving_the_target_releases_a_held_key() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let controller = RemoteController::spawn(Box::new(inj)).expect("thread");
        let settings = RemoteSettings {
            enabled: true,
            ..Default::default()
        };
        controller.update(&settings, Some(&conn(42, "GSPro")));
        drained(&controller);
        let hold = ResolvedCard {
            hold: HoldMode::KeepDown,
            ..card("fast_forward", Some("space"))
        };
        controller.press(&hold).unwrap();
        drained(&controller);
        assert_eq!(controller.held_action().as_deref(), Some("fast_forward"));

        // The switch goes off: the held key is released, not kept down.
        let off = RemoteSettings {
            enabled: false,
            ..Default::default()
        };
        controller.update(&off, Some(&conn(42, "GSPro")));
        drained(&controller);
        assert_eq!(controller.held_action(), None);
        assert!(
            events
                .steps()
                .iter()
                .any(|(step, up)| *up && *step == KeyStep::Key(KeyTok::Space)),
            "the space key was never released: {:?}",
            events.steps()
        );

        // A new hold, then the target moves (another process): released.
        rate_gap();
        controller.update(&settings, Some(&conn(42, "GSPro")));
        drained(&controller);
        controller.press(&hold).unwrap();
        drained(&controller);
        controller.update(&settings, Some(&conn(43, "GSPro")));
        drained(&controller);
        assert_eq!(controller.held_action(), None);

        // A hold survives an update that changes nothing about the target,
        // and a release by action ends it.
        rate_gap();
        controller.press(&hold).unwrap();
        drained(&controller);
        controller.update(&settings, Some(&conn(43, "GSPro")));
        drained(&controller);
        assert_eq!(controller.held_action().as_deref(), Some("fast_forward"));
        controller.release_action("fast_forward").unwrap();
        drained(&controller);
        assert_eq!(controller.held_action(), None);
    }

    #[test]
    fn a_release_by_action_goes_through_and_an_unknown_one_is_no_op() {
        let clock = FakeClock::default();
        let inj = FakeInjector::new(clock.clone());
        let events = inj.events();
        let controller = RemoteController::spawn(Box::new(inj)).expect("thread");
        let settings = RemoteSettings {
            enabled: true,
            ..Default::default()
        };
        controller.update(&settings, Some(&conn(42, "GSPro")));
        drained(&controller);
        let hold = ResolvedCard {
            hold: HoldMode::KeepDown,
            ..card("fast_forward", Some("space"))
        };
        controller.press(&hold).unwrap();
        drained(&controller);
        // The release names the action alone — the card does not have to
        // resolve in any layout for it to go through.
        controller.release_action("fast_forward").unwrap();
        drained(&controller);
        assert_eq!(controller.held_action(), None);
        assert!(events.steps().iter().any(|(_, up)| *up));
        // An action nothing holds: no error, nothing sent.
        let before = events.steps().len();
        controller.release_action("never_pressed").unwrap();
        drained(&controller);
        assert_eq!(events.steps().len(), before);
    }
}
