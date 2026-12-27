//! Picture settings of the webcam: exposure, focus, white balance and whatever
//! else it offers. Only on Linux so far.
//!
//! The standard settings are listed by the camera itself, so they work for any
//! webcam. Settings only one model has come from a module of its own (`kiyo`).
//!
//! Everything runs on a worker thread: a camera that stopped answering blocks
//! each request for seconds. After the first such request nothing more is sent,
//! and the value that caused it is taken out of the saved ones, or the camera
//! would hang again at every start.

#[cfg(any(target_os = "linux", test))]
mod kiyo;
#[cfg(test)]
pub(crate) use kiyo::controls as kiyo_controls;
#[cfg(target_os = "linux")]
mod linux;

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::logger::AppLogger;

/// Chosen values by [`CameraControl::key`].
pub type ControlValues = BTreeMap<String, i64>;

/// Switches to manual or automatic, which decide what else can be set. The last
/// ones are the Kiyo Pro Ultra's (`kiyo::SWITCHES`).
const MODE_SWITCHES: [&str; 5] = [
    AUTO_EXPOSURE,
    "focus_automatic_continuous",
    "white_balance_automatic",
    "kiyo_ultra_hdr",
    "kiyo_ultra_quality_mode",
];
pub const AUTO_EXPOSURE: &str = "auto_exposure";
/// [`AUTO_EXPOSURE`] value for manual.
pub const EXPOSURE_MANUAL: i64 = 1;

#[derive(Debug, Clone, PartialEq)]
pub enum ControlKind {
    Toggle,
    Slider { min: i64, max: i64, step: i64 },
    Menu(Vec<(i64, String)>),
}

impl ControlKind {
    /// The closest value the camera takes, `None` if there is none.
    fn accept(&self, value: i64) -> Option<i64> {
        match self {
            Self::Toggle => Some(value.clamp(0, 1)),
            Self::Slider { min, max, step } => {
                let step = (*step).max(1);
                let value = value.clamp(*min, *max);
                Some(min + (value - min) / step * step)
            }
            Self::Menu(items) => items.iter().any(|(v, _)| *v == value).then_some(value),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CameraControl {
    /// Stable name, as `v4l2-ctl` shows it.
    pub key: String,
    pub label: String,
    pub hover: &'static str,
    pub kind: ControlKind,
    pub default: Option<i64>,
    /// `None` if the camera cannot tell and it was not set yet.
    pub value: Option<i64>,
    /// Can be changed in the current mode.
    pub active: bool,
    /// Only this camera model has it.
    pub model_only: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlError {
    /// This value or control does not work, the camera does.
    Refused(String),
    /// The camera does not answer any more.
    NotResponding(String),
}

/// A camera whose settings can be changed, also while it streams.
trait ControlDevice: Send {
    /// Tells camera models apart, across restarts and USB ports.
    fn identity(&self) -> String;
    /// Name of the model if it has settings of its own.
    fn model(&self) -> Option<&'static str>;
    fn read(&mut self) -> Result<Vec<CameraControl>, ControlError>;
    /// Whether any command went to the camera: a setting that depends on a
    /// switch that is off sends nothing and changes nothing in the stream.
    fn set(&mut self, key: &str, value: i64) -> Result<bool, ControlError>;
    /// Store the model's own settings in the camera.
    fn save_to_camera(&mut self) -> Result<(), ControlError>;
    /// Tells this plug-in of the camera from the next one: a replugged camera
    /// forgets what it was sent. Empty if unknown.
    fn connection(&self) -> String {
        String::new()
    }
    /// A setting the camera only uses from the next start of its stream.
    fn restarts_stream(&self, _key: &str) -> bool {
        false
    }
    /// The camera already has `value` for `key`: count it as sent.
    fn assume(&mut self, _key: &str, _value: i64) {}
}

#[cfg(target_os = "linux")]
fn open_device(index: u32) -> Result<Box<dyn ControlDevice>, ControlError> {
    Ok(Box::new(linux::V4lDevice::open(index)?))
}

#[cfg(not(target_os = "linux"))]
fn open_device(_: u32) -> Result<Box<dyn ControlDevice>, ControlError> {
    Err(ControlError::Refused("not supported here".to_string()))
}

/// What the settings panel shows.
#[derive(Debug, Clone, Default)]
pub struct ControlState {
    /// See [`ControlDevice::identity`]. Empty while no camera is open.
    pub identity: String,
    pub model: Option<&'static str>,
    pub controls: Vec<CameraControl>,
    /// What went wrong last.
    pub error: Option<String>,
    /// The camera stopped answering. Nothing is sent until it is opened again.
    pub lost: bool,
    /// Values that made it stop, as (identity, key). They must be forgotten.
    pub harmful: Vec<(String, String)>,
    /// When something was last sent.
    pub changed_at: Option<Instant>,
    pub saved_to_camera: bool,
    /// Counts the changes that need a restart of the stream
    /// ([`ControlDevice::restarts_stream`]). Kept across cameras.
    pub restart_requests: u64,
}

enum Command {
    Open {
        index: u32,
        profiles: BTreeMap<String, ControlValues>,
    },
    Set(String, i64),
    Reset,
    SaveToCamera,
    Close,
}

/// Handle of the worker thread. It ends when this is dropped.
pub struct CameraControls {
    commands: Sender<Command>,
    state: Arc<Mutex<ControlState>>,
}

impl CameraControls {
    pub const SUPPORTED: bool = cfg!(target_os = "linux");

    /// `repaint` is called when the state changed.
    pub fn new(repaint: impl Fn() + Send + 'static) -> Self {
        Self::with_devices(open_device, repaint, None)
    }

    /// Like [`Self::new`], and writes every request and failure to `logger`.
    pub fn logged(repaint: impl Fn() + Send + 'static, logger: AppLogger) -> Self {
        Self::with_devices(open_device, repaint, Some(logger))
    }

    fn with_devices(
        open: impl Fn(u32) -> Result<Box<dyn ControlDevice>, ControlError> + Send + 'static,
        repaint: impl Fn() + Send + 'static,
        logger: Option<AppLogger>,
    ) -> Self {
        let (commands, received) = mpsc::channel();
        let state = Arc::new(Mutex::new(ControlState::default()));
        let worker = Worker {
            state: state.clone(),
            device: None,
            last_set: None,
            in_stream: (String::new(), ControlValues::new()),
            logger,
        };
        let spawned = std::thread::Builder::new()
            .name("camera-controls".into())
            .spawn(move || worker.run(&received, &open, &repaint));
        if let Err(e) = spawned {
            lock(&state).error = Some(e.to_string());
        }
        Self { commands, state }
    }

    pub fn state(&self) -> ControlState {
        lock(&self.state).clone()
    }

    /// The values that have to be forgotten, once.
    pub fn take_harmful(&self) -> Vec<(String, String)> {
        std::mem::take(&mut lock(&self.state).harmful)
    }

    /// Use the camera that just started, and apply its values in `profiles`.
    pub fn open(&self, index: u32, profiles: BTreeMap<String, ControlValues>) {
        self.send(Command::Open { index, profiles });
    }

    pub fn set(&self, key: &str, value: i64) {
        self.send(Command::Set(key.to_string(), value));
    }

    /// Back to the camera's own defaults.
    pub fn reset(&self) {
        self.send(Command::Reset);
    }

    pub fn save_to_camera(&self) {
        self.send(Command::SaveToCamera);
    }

    pub fn close(&self) {
        self.send(Command::Close);
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

fn lock(state: &Mutex<ControlState>) -> MutexGuard<'_, ControlState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Only the last of several values for the same control in a row matters, for
/// example while a slider is dragged.
fn skip_outdated(commands: Vec<Command>) -> Vec<Command> {
    let mut out: Vec<Command> = Vec::new();
    for command in commands {
        if let (Some(Command::Set(last, _)), Command::Set(key, _)) = (out.last(), &command) {
            if last == key {
                out.pop();
            }
        }
        out.push(command);
    }
    out
}

struct Worker {
    state: Arc<Mutex<ControlState>>,
    device: Option<Box<dyn ControlDevice>>,
    /// Last control set since the camera was opened. A camera may accept a value
    /// and only then hang, so that the next request fails, whatever it is.
    last_set: Option<String>,
    /// [`ControlDevice::connection`] and the values of settings that restart the
    /// stream which the camera already has, so that reopening it after the
    /// restart does not send them again (and restart again).
    in_stream: (String, ControlValues),
    logger: Option<AppLogger>,
}

impl Worker {
    fn run(
        mut self,
        commands: &Receiver<Command>,
        open: &dyn Fn(u32) -> Result<Box<dyn ControlDevice>, ControlError>,
        repaint: &dyn Fn(),
    ) {
        while let Ok(first) = commands.recv() {
            let waiting = std::iter::once(first).chain(commands.try_iter()).collect();
            for command in skip_outdated(waiting) {
                self.handle(command, open);
            }
            repaint();
        }
    }

    fn handle(
        &mut self,
        command: Command,
        open: &dyn Fn(u32) -> Result<Box<dyn ControlDevice>, ControlError>,
    ) {
        match command {
            Command::Open { index, profiles } => {
                self.device = None;
                self.last_set = None;
                {
                    let mut state = lock(&self.state);
                    *state = ControlState {
                        harmful: std::mem::take(&mut state.harmful),
                        restart_requests: state.restart_requests,
                        ..ControlState::default()
                    };
                }
                match open(index) {
                    Ok(device) => {
                        let identity = device.identity();
                        let mut connection = device.connection();
                        if connection.is_empty() {
                            // A camera that cannot tell its plug-ins apart is
                            // told by its model, so the restart is not asked
                            // for again on every open.
                            connection.clone_from(&identity);
                        }
                        if connection != self.in_stream.0 {
                            self.in_stream = (connection, ControlValues::new());
                        }
                        let values = profiles.get(&identity).cloned().unwrap_or_default();
                        self.log(format!(
                            "Camera controls: opened camera {index} ({identity}), {} saved \
                             setting(s) to apply",
                            values.len()
                        ));
                        {
                            let mut state = lock(&self.state);
                            state.identity.clone_from(&identity);
                            state.model = device.model();
                        }
                        self.device = Some(device);
                        self.apply(&values);
                        self.refresh();
                    }
                    Err(e) => self.report(None, e),
                }
            }
            Command::Set(key, value) => {
                let known = lock(&self.state).controls.iter().any(|c| c.key == key);
                if known && self.send(&key, value) {
                    self.refresh();
                }
            }
            Command::Reset => {
                let controls = lock(&self.state).controls.clone();
                let defaults = controls.into_iter();
                let defaults = defaults.filter_map(|c| Some((c.key, c.default?)));
                self.apply(&defaults.collect());
                self.refresh();
            }
            Command::SaveToCamera => {
                let Some(device) = &mut self.device else {
                    return;
                };
                match device.save_to_camera() {
                    Ok(()) => {
                        lock(&self.state).saved_to_camera = true;
                        self.log("Camera controls: saved in the camera".to_string());
                    }
                    Err(e) => self.report(None, e),
                }
            }
            Command::Close => {
                self.device = None;
                let mut state = lock(&self.state);
                // Why it was lost is still worth reading.
                if !state.lost {
                    let harmful = std::mem::take(&mut state.harmful);
                    *state = ControlState {
                        harmful,
                        ..ControlState::default()
                    };
                }
            }
        }
    }

    /// Sets everything in `values` that differs. The switches between manual and
    /// automatic come first, since they decide what else the camera takes.
    fn apply(&mut self, values: &ControlValues) {
        let is_switch = |key: &str| MODE_SWITCHES.contains(&key);
        for switches in [true, false] {
            let Some(device) = &mut self.device else {
                return;
            };
            let controls = match device.read() {
                Ok(controls) => controls,
                Err(e) => return self.report(None, e),
            };
            for control in controls {
                if is_switch(&control.key) != switches || !control.active {
                    continue;
                }
                let Some(value) = values
                    .get(&control.key)
                    .and_then(|value| control.kind.accept(*value))
                else {
                    continue;
                };
                // Already in effect since the last restart of the stream.
                if let Some(device) = self.device.as_mut() {
                    if device.restarts_stream(&control.key)
                        && self.in_stream.1.get(&control.key) == Some(&value)
                    {
                        device.assume(&control.key, value);
                        continue;
                    }
                }
                if control.value != Some(value)
                    && !self.send(&control.key, value)
                    && self.device.is_none()
                {
                    return;
                }
            }
        }
    }

    /// Returns whether it worked.
    fn send(&mut self, key: &str, value: i64) -> bool {
        let Some(device) = &mut self.device else {
            return false;
        };
        match device.set(key, value) {
            Ok(sent) => {
                if sent {
                    let restart = device.restarts_stream(key);
                    self.last_set = Some(key.to_string());
                    {
                        let mut state = lock(&self.state);
                        state.error = None;
                        state.changed_at = Some(Instant::now());
                        state.saved_to_camera = false;
                        if restart {
                            state.restart_requests += 1;
                        }
                    }
                    if restart {
                        self.in_stream.1.insert(key.to_string(), value);
                    }
                    let then = if restart {
                        ", restarting the stream"
                    } else {
                        ""
                    };
                    self.log(format!("Camera controls: set {key} = {value}{then}"));
                }
                sent
            }
            Err(e) => {
                self.report(Some(key), e);
                false
            }
        }
    }

    fn refresh(&mut self) {
        let Some(device) = &mut self.device else {
            return;
        };
        match device.read() {
            Ok(controls) => lock(&self.state).controls = controls,
            Err(e) => self.report(None, e),
        }
    }

    fn log(&self, text: String) {
        if let Some(logger) = &self.logger {
            logger.info(text);
        }
    }

    fn report(&mut self, key: Option<&str>, error: ControlError) {
        if let Some(logger) = &self.logger {
            let what = key.map_or(String::new(), |key| format!(" ({key})"));
            logger.error(format!("Camera controls{what}: {error:?}"));
        }
        let mut state = lock(&self.state);
        match error {
            ControlError::Refused(e) => {
                state.error = Some(match key {
                    Some(key) => format!("The camera refused {key}: {e}"),
                    None => e,
                });
            }
            ControlError::NotResponding(e) => {
                self.device = None;
                let key = key.or(self.last_set.as_deref());
                state.lost = true;
                state.controls.clear();
                let cause = key.map_or(String::new(), |key| format!(" after changing {key}"));
                state.error = Some(format!(
                    "The camera stopped answering{cause} ({e}). Unplug it, plug it in again \
                     and start it."
                ));
                if let Some(key) = key {
                    let harmful = (state.identity.clone(), key.to_string());
                    state.harmful.push(harmful);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Values by key, and everything that was set.
    #[derive(Default)]
    struct Fake {
        values: ControlValues,
        log: Vec<(String, i64)>,
        hangs_on: Option<&'static str>,
        /// Accepts this one, but answers nothing afterwards.
        hangs_after: Option<&'static str>,
        saves: usize,
        /// See [`ControlDevice::connection`].
        connection: String,
        assumed: Vec<(String, i64)>,
    }

    /// The fake's setting that needs a restart of the stream.
    const HDR: &str = "hdr";

    struct FakeDevice(Arc<Mutex<Fake>>);

    fn control(key: &str, kind: ControlKind, default: i64, fake: &Fake) -> CameraControl {
        CameraControl {
            key: key.to_string(),
            label: key.to_string(),
            hover: "",
            kind,
            default: Some(default),
            value: fake.values.get(key).copied().or(Some(default)),
            active: true,
            model_only: false,
        }
    }

    impl ControlDevice for FakeDevice {
        fn identity(&self) -> String {
            "cam".to_string()
        }

        fn model(&self) -> Option<&'static str> {
            None
        }

        fn read(&mut self) -> Result<Vec<CameraControl>, ControlError> {
            let fake = self.0.lock().unwrap();
            let last = fake.log.last().map(|(key, _)| key.as_str());
            if last.is_some() && last == fake.hangs_after {
                return Err(ControlError::NotResponding("timeout".to_string()));
            }
            let range = |max| ControlKind::Slider {
                min: 0,
                max,
                step: 5,
            };
            let focus_auto = control(MODE_SWITCHES[1], ControlKind::Toggle, 1, &fake);
            let mut focus = control("focus_absolute", range(100), 0, &fake);
            focus.active = focus_auto.value == Some(0);
            // Listed before the switch on purpose.
            Ok(vec![
                focus,
                control("brightness", range(255), 100, &fake),
                focus_auto,
                control(HDR, ControlKind::Toggle, 0, &fake),
            ])
        }

        fn set(&mut self, key: &str, value: i64) -> Result<bool, ControlError> {
            let mut fake = self.0.lock().unwrap();
            fake.log.push((key.to_string(), value));
            if fake.hangs_on == Some(key) {
                return Err(ControlError::NotResponding("timeout".to_string()));
            }
            fake.values.insert(key.to_string(), value);
            Ok(true)
        }

        fn save_to_camera(&mut self) -> Result<(), ControlError> {
            self.0.lock().unwrap().saves += 1;
            Ok(())
        }

        fn connection(&self) -> String {
            self.0.lock().unwrap().connection.clone()
        }

        fn restarts_stream(&self, key: &str) -> bool {
            key == HDR
        }

        fn assume(&mut self, key: &str, value: i64) {
            let mut fake = self.0.lock().unwrap();
            fake.assumed.push((key.to_string(), value));
            // The camera has it.
            fake.values.insert(key.to_string(), value);
        }
    }

    fn fake_controls(fake: &Arc<Mutex<Fake>>) -> CameraControls {
        let fake = fake.clone();
        CameraControls::with_devices(move |_| Ok(Box::new(FakeDevice(fake.clone()))), || {}, None)
    }

    fn wait(controls: &CameraControls, done: impl Fn(&ControlState) -> bool) -> ControlState {
        for _ in 0..500 {
            let state = controls.state();
            if done(&state) {
                return state;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("never happened: {:?}", controls.state());
    }

    fn profile(values: &[(&str, i64)]) -> BTreeMap<String, ControlValues> {
        let values = values.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        BTreeMap::from([("cam".to_string(), values)])
    }

    #[test]
    fn saved_values_are_applied_with_the_switches_first() {
        let fake = Arc::new(Mutex::new(Fake::default()));
        let controls = fake_controls(&fake);
        let saved = [
            ("focus_absolute", 42),
            ("focus_automatic_continuous", 0),
            ("brightness", 100),
            ("from_another_version", 1),
        ];
        controls.open(0, profile(&saved));
        let state = wait(&controls, |s| !s.controls.is_empty());
        let log = fake.lock().unwrap().log.clone();
        let sent: Vec<(&str, i64)> = log.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        // The focus on its step, and nothing for the unchanged brightness.
        assert_eq!(
            sent,
            [("focus_automatic_continuous", 0), ("focus_absolute", 40)]
        );
        assert!(state.controls.iter().all(|c| c.active) && state.error.is_none());

        controls.reset();
        wait(&controls, |s| s.controls[2].value == Some(1));
        assert!(!controls.state().controls[0].active, "automatic again");
    }

    #[test]
    fn a_hanging_camera_is_left_alone_and_the_cause_forgotten() {
        let fake = Arc::new(Mutex::new(Fake {
            hangs_on: Some("brightness"),
            ..Fake::default()
        }));
        let controls = fake_controls(&fake);
        controls.open(0, profile(&[("brightness", 50), ("focus_absolute", 5)]));
        let state = wait(&controls, |s| s.lost);
        assert!(state.error.unwrap().contains("brightness"));
        let cause = ("cam".to_string(), "brightness".to_string());
        assert_eq!(controls.take_harmful(), [cause]);
        assert!(controls.take_harmful().is_empty());

        controls.set("focus_automatic_continuous", 0);
        controls.save_to_camera();
        controls.close();
        // Opening it again is what makes it usable.
        controls.open(0, BTreeMap::new());
        wait(&controls, |s| !s.lost && !s.controls.is_empty());
        let fake = fake.lock().unwrap();
        assert_eq!((fake.log.len(), fake.saves), (1, 0));
    }

    #[test]
    fn a_value_is_blamed_for_the_request_after_it() {
        let fake = Arc::new(Mutex::new(Fake {
            hangs_after: Some("focus_automatic_continuous"),
            ..Fake::default()
        }));
        let controls = fake_controls(&fake);
        controls.open(0, profile(&[("focus_automatic_continuous", 0)]));
        wait(&controls, |s| s.lost);
        let cause = "focus_automatic_continuous".to_string();
        assert_eq!(controls.take_harmful(), [("cam".to_string(), cause)]);
    }

    #[test]
    fn a_setting_for_the_next_stream_asks_once_for_a_restart() {
        let fake = Arc::new(Mutex::new(Fake {
            connection: "3-6".to_string(),
            ..Fake::default()
        }));
        let controls = fake_controls(&fake);
        controls.open(0, BTreeMap::new());
        wait(&controls, |s| !s.controls.is_empty());
        assert_eq!(controls.state().restart_requests, 0);
        controls.set(HDR, 1);
        wait(&controls, |s| s.restart_requests == 1);
        controls.set("brightness", 50);
        wait(&controls, |s| s.controls[1].value == Some(50));
        assert_eq!(controls.state().restart_requests, 1, "only for HDR");

        // The restarted stream: a fresh device that does not know what was sent.
        let forget = |fake: &Arc<Mutex<Fake>>| {
            let mut fake = fake.lock().unwrap();
            fake.values.clear();
            fake.log.clear();
        };
        forget(&fake);
        controls.open(0, profile(&[(HDR, 1)]));
        for _ in 0..500 {
            if !fake.lock().unwrap().assumed.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let state = wait(&controls, |s| !s.controls.is_empty());
        assert_eq!(
            state.restart_requests, 1,
            "the count survives and nothing restarts"
        );
        let fake_now = fake.lock().unwrap();
        assert!(fake_now.log.is_empty(), "{:?}", fake_now.log);
        assert_eq!(fake_now.assumed, [(HDR.to_string(), 1)]);
        drop(fake_now);

        // Replugged: the camera forgot it, so it is sent and restarted again.
        forget(&fake);
        fake.lock().unwrap().connection = "3-7".to_string();
        controls.open(0, profile(&[(HDR, 1)]));
        wait(&controls, |s| s.restart_requests == 2);
        assert_eq!(fake.lock().unwrap().log, [(HDR.to_string(), 1)]);
    }

    #[test]
    fn only_the_last_position_of_a_slider_is_sent() {
        let set = |key: &str, value| Command::Set(key.to_string(), value);
        let commands = vec![
            set("a", 1),
            set("a", 2),
            set("b", 3),
            set("a", 4),
            set("a", 5),
        ];
        let left: Vec<i64> = skip_outdated(commands)
            .iter()
            .map(|c| match c {
                Command::Set(_, value) => *value,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(left, [2, 3, 5]);
    }

    #[test]
    fn values_are_fitted_to_the_control() {
        let slider = ControlKind::Slider {
            min: 2800,
            max: 7500,
            step: 10,
        };
        assert_eq!(slider.accept(4004), Some(4000));
        assert_eq!(slider.accept(0), Some(2800));
        let menu = ControlKind::Menu(vec![(1, "Manual".into()), (3, "Auto".into())]);
        assert_eq!(menu.accept(3), Some(3));
        assert_eq!(menu.accept(2), None);
    }
}
