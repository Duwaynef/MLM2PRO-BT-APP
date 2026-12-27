//! The system tray icon and its right-click menu.
//!
//! The menu: Show Window, Connect/Disconnect Launch Monitor, Connect/
//! Disconnect Simulator, Quit. The labels follow the live link states
//! ([`TrayView`]); a click becomes a [`TrayAction`] that the shell turns into
//! the same backend commands the Home cards send ([`effect_for`]).
//!
//! Backends: Linux speaks the StatusNotifierItem protocol over D-Bus with
//! `ksni` (pure Rust, no libappindicator/GTK package); Windows and macOS use
//! `tray-icon`. Where no tray exists (no StatusNotifier host, a headless or
//! virtual session) [`Tray::start`] returns `None` or the tray stays
//! inactive, the reason goes to the log, and the app runs as if the tray
//! were off: closing and minimizing then behave normally, so a window can
//! never be hidden with no way back.
//!
//! The decisions (labels, click to action, action to command, when the
//! window hides instead of closing) are plain functions with unit tests; only
//! the thin platform layer at the bottom needs a desktop.

use crate::launch_monitor::MonitorCommand;
use crate::settings::ApplicationSettings;
use crate::state::{BackendCommand, SimulatorPhase};
use crate::status::MonitorBar;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

/// A menu entry as the platform layer reports a click on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItemId {
    Show,
    Monitor,
    Simulator,
    Quit,
}

/// What a click means right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ConnectMonitor,
    DisconnectMonitor,
    ConnectSimulator,
    DisconnectSimulator,
    /// The simulator search or connect attempt is running: stop it.
    CancelSimulator,
    Quit,
}

/// The two link states the menu labels follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayView {
    pub monitor: MonitorBar,
    pub simulator: SimulatorPhase,
}

impl Default for TrayView {
    fn default() -> Self {
        Self {
            monitor: MonitorBar::NotConnected,
            simulator: SimulatorPhase::Idle,
        }
    }
}

/// One menu row's text and whether it can be clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLabel {
    pub text: &'static str,
    pub enabled: bool,
}

pub const SHOW_LABEL: &str = "Show Window";
pub const QUIT_LABEL: &str = "Quit";

/// The launch monitor row for the current link.
pub fn monitor_label(view: &TrayView) -> ItemLabel {
    match view.monitor {
        MonitorBar::NotConnected => ItemLabel {
            text: "Connect Launch Monitor",
            enabled: true,
        },
        MonitorBar::Connecting => ItemLabel {
            text: "Connecting Launch Monitor…",
            enabled: false,
        },
        MonitorBar::Connected | MonitorBar::Armed | MonitorBar::ArmUnconfirmed => ItemLabel {
            text: "Disconnect Launch Monitor",
            enabled: true,
        },
    }
}

/// The simulator row for the current phase.
pub fn simulator_label(view: &TrayView) -> ItemLabel {
    match view.simulator {
        SimulatorPhase::Idle => ItemLabel {
            text: "Connect Simulator",
            enabled: true,
        },
        SimulatorPhase::Connected => ItemLabel {
            text: "Disconnect Simulator",
            enabled: true,
        },
        SimulatorPhase::Looking | SimulatorPhase::Connecting | SimulatorPhase::Choosing => {
            ItemLabel {
                text: "Cancel Simulator Search",
                enabled: true,
            }
        }
    }
}

/// What a click on `item` does with the labels `view` shows; `None` for a
/// disabled row.
pub fn resolve(item: MenuItemId, view: &TrayView) -> Option<TrayAction> {
    match item {
        MenuItemId::Show => Some(TrayAction::ShowWindow),
        MenuItemId::Quit => Some(TrayAction::Quit),
        MenuItemId::Monitor => match view.monitor {
            MonitorBar::NotConnected => Some(TrayAction::ConnectMonitor),
            MonitorBar::Connecting => None,
            MonitorBar::Connected | MonitorBar::Armed | MonitorBar::ArmUnconfirmed => {
                Some(TrayAction::DisconnectMonitor)
            }
        },
        MenuItemId::Simulator => Some(match view.simulator {
            SimulatorPhase::Idle => TrayAction::ConnectSimulator,
            SimulatorPhase::Connected => TrayAction::DisconnectSimulator,
            SimulatorPhase::Looking | SimulatorPhase::Connecting | SimulatorPhase::Choosing => {
                TrayAction::CancelSimulator
            }
        }),
    }
}

/// What the shell does for an action.
#[derive(Debug, Clone)]
pub enum TrayEffect {
    ShowWindow,
    /// The real shutdown: the window closes through the normal exit path,
    /// whose `on_exit` sends `BackendCommand::Shutdown` (the backend disarms
    /// an armed unit before it goes).
    Quit,
    Monitor(MonitorCommand),
    Backend(BackendCommand),
}

/// The command each action sends: the Home cards' own commands.
pub fn effect_for(action: TrayAction) -> TrayEffect {
    match action {
        TrayAction::ShowWindow => TrayEffect::ShowWindow,
        TrayAction::Quit => TrayEffect::Quit,
        TrayAction::ConnectMonitor => TrayEffect::Monitor(MonitorCommand::Connect),
        TrayAction::DisconnectMonitor => TrayEffect::Monitor(MonitorCommand::Disconnect),
        TrayAction::ConnectSimulator => TrayEffect::Backend(BackendCommand::ConnectGsPro),
        TrayAction::DisconnectSimulator => TrayEffect::Backend(BackendCommand::DisconnectGsPro),
        TrayAction::CancelSimulator => TrayEffect::Backend(BackendCommand::CancelSimulatorChoice),
    }
}

/// Whether the window's close and minimize buttons hide it to the tray: both
/// switches on and a tray that is really there.
pub fn hides_to_tray(settings: &ApplicationSettings, tray_active: bool) -> bool {
    settings.tray_enabled && settings.minimize_to_tray && tray_active
}

/// What a close request does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Goes on as it always did (unsaved-text question, then close).
    Normal,
    /// Cancel the close and hide the window.
    HideToTray,
}

/// A close request hides to the tray unless the app is really leaving
/// (Quit in the tray menu, an update installation, a requested exit).
pub fn close_decision(hides: bool, forced_exit: bool) -> CloseDecision {
    if hides && !forced_exit {
        CloseDecision::HideToTray
    } else {
        CloseDecision::Normal
    }
}

/// Brings the window back from the tray or the taskbar. Safe from any
/// thread: the menu's callback thread calls it directly, because a hidden
/// window may not run `update` until it is shown again.
pub fn show_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    ctx.request_repaint();
}

/// What the platform callbacks do for a click, on their own thread: Show and
/// Quit act at once (a hidden window may not be updating), and every click is
/// queued for the shell, which owns the state the other rows need.
fn on_click(
    ctx: &egui::Context,
    quit: &AtomicBool,
    tx: &mpsc::Sender<MenuItemId>,
    item: MenuItemId,
) {
    match item {
        MenuItemId::Show => show_window(ctx),
        MenuItemId::Quit => {
            quit.store(true, Ordering::SeqCst);
            // The close request meets `forced_exit` in the shell's update,
            // which discards unsaved text and lets the close through; the
            // exit then runs `on_exit` and the backend's disarm.
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        MenuItemId::Monitor | MenuItemId::Simulator => {}
    }
    let _ = tx.send(item);
    ctx.request_repaint();
}

/// The running tray.
pub struct Tray {
    imp: imp::Imp,
    rx: mpsc::Receiver<MenuItemId>,
    quit: Arc<AtomicBool>,
    view: TrayView,
}

impl Tray {
    /// Starts the tray; `None` (logged) when this system cannot show one.
    pub fn start(ctx: &egui::Context) -> Option<Self> {
        // Test workers are not the main thread; macOS AppKit menus panic there.
        if cfg!(test) {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let quit = Arc::new(AtomicBool::new(false));
        let view = TrayView::default();
        let imp = imp::Imp::start(ctx.clone(), tx, quit.clone(), view)?;
        Some(Self {
            imp,
            rx,
            quit,
            view,
        })
    }

    /// Whether an icon is really shown (on Linux known a moment after
    /// `start`, when the desktop's tray host has answered).
    pub fn is_active(&self) -> bool {
        self.imp.is_active()
    }

    /// Quit was clicked: the app is leaving, nothing hides to the tray.
    pub fn quit_requested(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }

    /// The menu rows follow `view`; only a change touches the platform.
    pub fn set_view(&mut self, view: TrayView) {
        if view != self.view {
            self.view = view;
            self.imp.set_view(view);
        }
    }

    /// The clicks since the last call, resolved against the labels shown.
    pub fn drain(&self) -> Vec<TrayAction> {
        self.rx
            .try_iter()
            .filter_map(|item| resolve(item, &self.view))
            .collect()
    }
}

/// The app icon as RGBA, for the tray.
fn icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let icon = crate::ui::theme::app_icon()?;
    Some((icon.rgba.clone(), icon.width, icon.height))
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    struct Sni {
        view: TrayView,
        tx: mpsc::Sender<MenuItemId>,
        ctx: egui::Context,
        quit: Arc<AtomicBool>,
        icon: Vec<ksni::Icon>,
    }

    impl Sni {
        fn item(&self, label: ItemLabel, id: MenuItemId) -> ksni::MenuItem<Self> {
            ksni::menu::StandardItem {
                label: label.text.into(),
                enabled: label.enabled,
                activate: Box::new(move |this: &mut Self| {
                    on_click(&this.ctx, &this.quit, &this.tx, id)
                }),
                ..Default::default()
            }
            .into()
        }
    }

    impl ksni::Tray for Sni {
        fn id(&self) -> String {
            "mlm2pro-bt-app".into()
        }
        fn title(&self) -> String {
            "MLM2PRO Bluetooth Connector".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            self.icon.clone()
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            on_click(&self.ctx, &self.quit, &self.tx, MenuItemId::Show);
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            vec![
                self.item(
                    ItemLabel {
                        text: SHOW_LABEL,
                        enabled: true,
                    },
                    MenuItemId::Show,
                ),
                ksni::MenuItem::Separator,
                self.item(monitor_label(&self.view), MenuItemId::Monitor),
                self.item(simulator_label(&self.view), MenuItemId::Simulator),
                ksni::MenuItem::Separator,
                self.item(
                    ItemLabel {
                        text: QUIT_LABEL,
                        enabled: true,
                    },
                    MenuItemId::Quit,
                ),
            ]
        }
    }

    pub struct Imp {
        views: tokio::sync::mpsc::UnboundedSender<TrayView>,
        active: Arc<AtomicBool>,
    }

    impl Imp {
        pub fn start(
            ctx: egui::Context,
            tx: mpsc::Sender<MenuItemId>,
            quit: Arc<AtomicBool>,
            view: TrayView,
        ) -> Option<Self> {
            use ksni::TrayMethods;
            let (views, mut views_rx) = tokio::sync::mpsc::unbounded_channel::<TrayView>();
            let active = Arc::new(AtomicBool::new(false));
            let active_thread = active.clone();
            // ksni is async: its own small runtime on its own thread, so the
            // UI thread never waits for D-Bus (a missing session bus or tray
            // host answers after a delay, or never).
            let spawned = std::thread::Builder::new()
                .name("tray".into())
                .spawn(move || {
                    let runtime = match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(rt) => rt,
                        Err(e) => {
                            log_note(&format!("system tray unavailable: runtime: {e}"));
                            return;
                        }
                    };
                    runtime.block_on(async move {
                        let icon = icon_rgba()
                            .map(|(rgba, w, h)| vec![argb_icon(&rgba, w, h)])
                            .unwrap_or_default();
                        let tray = Sni {
                            view,
                            tx,
                            ctx,
                            quit,
                            icon,
                        };
                        let handle = match tray.spawn().await {
                            Ok(handle) => handle,
                            Err(e) => {
                                log_note(&format!(
                                    "system tray unavailable on this desktop ({e}); \
                                     close and minimize behave normally"
                                ));
                                return;
                            }
                        };
                        active_thread.store(true, Ordering::SeqCst);
                        while let Some(view) = views_rx.recv().await {
                            if handle.update(|t| t.view = view).await.is_none() {
                                break;
                            }
                        }
                        // The shell dropped the tray (setting turned off).
                        active_thread.store(false, Ordering::SeqCst);
                        let _ = handle.shutdown().await;
                    });
                });
            if spawned.is_err() {
                log_note("system tray unavailable: could not start its thread");
                return None;
            }
            Some(Self { views, active })
        }

        pub fn is_active(&self) -> bool {
            self.active.load(Ordering::SeqCst)
        }

        pub fn set_view(&mut self, view: TrayView) {
            let _ = self.views.send(view);
        }
    }

    /// RGBA to the protocol's ARGB32, network byte order.
    pub(super) fn argb_icon(rgba: &[u8], width: u32, height: u32) -> ksni::Icon {
        let mut data = Vec::with_capacity(rgba.len());
        let (pixels, _) = rgba.as_chunks::<4>();
        for [r, g, b, a] in pixels {
            data.extend_from_slice(&[*a, *r, *g, *b]);
        }
        ksni::Icon {
            width: width as i32,
            height: height as i32,
            data,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn rgba_becomes_argb_in_network_order() {
            let icon = argb_icon(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1);
            assert_eq!((icon.width, icon.height), (2, 1));
            assert_eq!(icon.data, vec![4, 1, 2, 3, 8, 5, 6, 7]);
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod imp {
    use super::*;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    const ID_SHOW: &str = "tray-show";
    const ID_MONITOR: &str = "tray-monitor";
    const ID_SIMULATOR: &str = "tray-simulator";
    const ID_QUIT: &str = "tray-quit";

    pub struct Imp {
        _icon: TrayIcon,
        monitor: MenuItem,
        simulator: MenuItem,
    }

    fn menu_item(id: &str, label: ItemLabel) -> MenuItem {
        MenuItem::with_id(id, label.text, label.enabled, None)
    }

    impl Imp {
        /// Must run on the thread that owns the event loop (the shell's
        /// `update` does): both platforms need the icon created there.
        pub fn start(
            ctx: egui::Context,
            tx: mpsc::Sender<MenuItemId>,
            quit: Arc<AtomicBool>,
            view: TrayView,
        ) -> Option<Self> {
            let show = menu_item(
                ID_SHOW,
                ItemLabel {
                    text: SHOW_LABEL,
                    enabled: true,
                },
            );
            let monitor = menu_item(ID_MONITOR, monitor_label(&view));
            let simulator = menu_item(ID_SIMULATOR, simulator_label(&view));
            let quit_item = menu_item(
                ID_QUIT,
                ItemLabel {
                    text: QUIT_LABEL,
                    enabled: true,
                },
            );
            let menu = Menu::new();
            let built = menu.append_items(&[
                &show,
                &PredefinedMenuItem::separator(),
                &monitor,
                &simulator,
                &PredefinedMenuItem::separator(),
                &quit_item,
            ]);
            if let Err(e) = built {
                log_note(&format!("system tray unavailable: menu: {e}"));
                return None;
            }
            let mut builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("MLM2PRO Bluetooth Connector");
            if let Some((rgba, w, h)) = icon_rgba() {
                if let Ok(icon) = tray_icon::Icon::from_rgba(rgba, w, h) {
                    builder = builder.with_icon(icon);
                }
            }
            let icon = match builder.build() {
                Ok(icon) => icon,
                Err(e) => {
                    log_note(&format!(
                        "system tray unavailable ({e}); close and minimize behave normally"
                    ));
                    return None;
                }
            };
            let (menu_ctx, menu_tx, menu_quit) = (ctx.clone(), tx.clone(), quit.clone());
            MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
                let item = match event.id.0.as_str() {
                    ID_SHOW => MenuItemId::Show,
                    ID_MONITOR => MenuItemId::Monitor,
                    ID_SIMULATOR => MenuItemId::Simulator,
                    ID_QUIT => MenuItemId::Quit,
                    _ => return,
                };
                on_click(&menu_ctx, &menu_quit, &menu_tx, item);
            }));
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    on_click(&ctx, &quit, &tx, MenuItemId::Show);
                }
            }));
            Some(Self {
                _icon: icon,
                monitor,
                simulator,
            })
        }

        pub fn is_active(&self) -> bool {
            true
        }

        pub fn set_view(&mut self, view: TrayView) {
            let m = monitor_label(&view);
            self.monitor.set_text(m.text);
            self.monitor.set_enabled(m.enabled);
            let s = simulator_label(&view);
            self.simulator.set_text(s.text);
            self.simulator.set_enabled(s.enabled);
        }
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod imp {
    use super::*;

    pub struct Imp;

    impl Imp {
        pub fn start(
            _ctx: egui::Context,
            _tx: mpsc::Sender<MenuItemId>,
            _quit: Arc<AtomicBool>,
            _view: TrayView,
        ) -> Option<Self> {
            log_note("system tray is not supported on this platform");
            None
        }
        pub fn is_active(&self) -> bool {
            false
        }
        pub fn set_view(&mut self, _view: TrayView) {}
    }
}

/// The tray's own log line. The tray threads have no logger handle, so the
/// message goes to the standard `log` facade the app's logger also reads.
fn log_note(message: &str) {
    log::info!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(monitor: MonitorBar, simulator: SimulatorPhase) -> TrayView {
        TrayView { monitor, simulator }
    }

    #[test]
    fn labels_follow_the_link_states() {
        let idle = TrayView::default();
        assert_eq!(monitor_label(&idle).text, "Connect Launch Monitor");
        assert_eq!(simulator_label(&idle).text, "Connect Simulator");
        let up = view(MonitorBar::Armed, SimulatorPhase::Connected);
        assert_eq!(monitor_label(&up).text, "Disconnect Launch Monitor");
        assert_eq!(simulator_label(&up).text, "Disconnect Simulator");
        let busy = view(MonitorBar::Connecting, SimulatorPhase::Looking);
        assert!(!monitor_label(&busy).enabled);
        assert_eq!(simulator_label(&busy).text, "Cancel Simulator Search");
    }

    #[test]
    fn clicks_resolve_against_the_labels_shown() {
        let idle = TrayView::default();
        let up = view(MonitorBar::Connected, SimulatorPhase::Connected);
        assert_eq!(
            resolve(MenuItemId::Show, &idle),
            Some(TrayAction::ShowWindow)
        );
        assert_eq!(resolve(MenuItemId::Quit, &up), Some(TrayAction::Quit));
        assert_eq!(
            resolve(MenuItemId::Monitor, &idle),
            Some(TrayAction::ConnectMonitor)
        );
        assert_eq!(
            resolve(MenuItemId::Monitor, &up),
            Some(TrayAction::DisconnectMonitor)
        );
        assert_eq!(
            resolve(MenuItemId::Simulator, &idle),
            Some(TrayAction::ConnectSimulator)
        );
        assert_eq!(
            resolve(MenuItemId::Simulator, &up),
            Some(TrayAction::DisconnectSimulator)
        );
        let connecting = view(MonitorBar::Connecting, SimulatorPhase::Connecting);
        assert_eq!(resolve(MenuItemId::Monitor, &connecting), None);
        assert_eq!(
            resolve(MenuItemId::Simulator, &connecting),
            Some(TrayAction::CancelSimulator)
        );
    }

    #[test]
    fn actions_send_the_home_cards_commands() {
        assert!(matches!(
            effect_for(TrayAction::ConnectMonitor),
            TrayEffect::Monitor(MonitorCommand::Connect)
        ));
        assert!(matches!(
            effect_for(TrayAction::DisconnectMonitor),
            TrayEffect::Monitor(MonitorCommand::Disconnect)
        ));
        assert!(matches!(
            effect_for(TrayAction::ConnectSimulator),
            TrayEffect::Backend(BackendCommand::ConnectGsPro)
        ));
        assert!(matches!(
            effect_for(TrayAction::DisconnectSimulator),
            TrayEffect::Backend(BackendCommand::DisconnectGsPro)
        ));
        assert!(matches!(
            effect_for(TrayAction::CancelSimulator),
            TrayEffect::Backend(BackendCommand::CancelSimulatorChoice)
        ));
        assert!(matches!(
            effect_for(TrayAction::ShowWindow),
            TrayEffect::ShowWindow
        ));
        // Quit is the real exit, never a shutdown command of its own: the
        // shell closes the window and `on_exit` sends the one Shutdown that
        // disarms an armed unit.
        assert!(matches!(effect_for(TrayAction::Quit), TrayEffect::Quit));
    }

    #[test]
    fn close_hides_only_with_both_switches_and_a_live_tray() {
        let mut s = ApplicationSettings::default();
        assert!(!hides_to_tray(&s, true), "off by default");
        s.tray_enabled = true;
        assert!(!hides_to_tray(&s, true), "tray alone does not hide");
        s.minimize_to_tray = true;
        assert!(hides_to_tray(&s, true));
        assert!(!hides_to_tray(&s, false), "no tray host: normal close");
        s.tray_enabled = false;
        assert!(!hides_to_tray(&s, true), "tray off: normal close");
    }

    #[test]
    fn a_real_exit_is_never_turned_into_a_hide() {
        assert_eq!(close_decision(true, false), CloseDecision::HideToTray);
        assert_eq!(close_decision(true, true), CloseDecision::Normal);
        assert_eq!(close_decision(false, false), CloseDecision::Normal);
    }

    #[test]
    fn tray_settings_default_off_and_round_trip() {
        let d = ApplicationSettings::default();
        assert!(!d.tray_enabled && !d.minimize_to_tray);
        let on = ApplicationSettings {
            tray_enabled: true,
            minimize_to_tray: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&on).unwrap();
        assert!(json.contains("\"TrayEnabled\":true"));
        assert!(json.contains("\"MinimizeToTray\":true"));
        let back: ApplicationSettings = serde_json::from_str(&json).unwrap();
        assert!(back.tray_enabled && back.minimize_to_tray);
        let old: ApplicationSettings = serde_json::from_str("{}").unwrap();
        assert!(!old.tray_enabled && !old.minimize_to_tray);
    }

    #[test]
    fn show_and_quit_clicks_act_at_once_and_queue() {
        let ctx = egui::Context::default();
        let quit = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        on_click(&ctx, &quit, &tx, MenuItemId::Monitor);
        assert!(!quit.load(Ordering::SeqCst));
        on_click(&ctx, &quit, &tx, MenuItemId::Quit);
        assert!(quit.load(Ordering::SeqCst));
        let queued: Vec<_> = rx.try_iter().collect();
        assert_eq!(queued, vec![MenuItemId::Monitor, MenuItemId::Quit]);
    }
}
