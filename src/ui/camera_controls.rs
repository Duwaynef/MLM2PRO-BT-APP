//! The webcam's picture settings in the putting window's side panel.

use crate::putting_tracker::{
    CameraControl, CameraControls, ControlKind, ControlState, ControlValues, NativePuttingConfig,
    TrackerSnapshot, AUTO_EXPOSURE, EXPOSURE_MANUAL,
};
use crate::state::SharedContext;
use crate::ui::panel::{self, Row, Scale};
use eframe::egui;
use std::time::Duration;

/// How long changed settings must have worked before the camera may store them.
/// One that makes it hang would do so after every replug.
const SAVE_AFTER: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct CameraControlsPanel {
    worker: Option<CameraControls>,
    /// [`TrackerSnapshot::opened`] of the camera the worker uses.
    opened: u64,
    confirm_save: bool,
    /// What to show in this frame.
    state: Option<ControlState>,
    running: bool,
    /// [`ControlState::restart_requests`] already passed on.
    restarts_seen: u64,
}

impl CameraControlsPanel {
    /// Follow the camera: apply its saved settings when it starts. Returns
    /// whether its stream has to be restarted for a setting to take effect.
    pub fn sync(
        &mut self,
        ctx: &SharedContext,
        cfg: &mut NativePuttingConfig,
        snap: &TrackerSnapshot,
    ) -> bool {
        if !CameraControls::SUPPORTED {
            return false;
        }
        if snap.running && snap.opened != self.opened {
            self.opened = snap.opened;
            self.confirm_save = false;
            let worker = self.worker.get_or_insert_with(|| {
                let repaint = ctx.clone();
                CameraControls::logged(move || repaint.request_repaint(), ctx.logger.clone())
            });
            worker.open(snap.camera_index, cfg.camera_profiles.clone());
        }
        let Some(worker) = &self.worker else {
            return false;
        };
        let restarts = worker.state().restart_requests;
        let restart = restarts != self.restarts_seen;
        self.restarts_seen = restarts;
        let harmful = worker.take_harmful();
        if !harmful.is_empty() {
            let forget = |cfg: &mut NativePuttingConfig| {
                for (camera, key) in &harmful {
                    if let Some(profile) = cfg.camera_profiles.get_mut(camera) {
                        profile.remove(key);
                    }
                }
            };
            forget(cfg);
            ctx.update_settings(|s| forget(&mut s.putting.native_putting));
            ctx.logger
                .error(format!("Camera stopped answering, forgot {harmful:?}"));
        }
        restart && snap.running
    }

    /// Let go of the camera.
    pub fn close(&self) {
        if let Some(worker) = &self.worker {
            worker.close();
        }
    }

    /// Take the state to show this frame.
    pub fn begin_frame(&mut self, running: bool) {
        self.state = self.worker.as_ref().map(CameraControls::state);
        self.running = running;
    }

    /// The controls can be used.
    pub fn is_ready(&self) -> bool {
        self.running && !self.controls().is_empty()
    }

    fn controls(&self) -> &[CameraControl] {
        self.state.as_ref().map_or(&[], |state| &state.controls)
    }

    /// The controls of `group` in their order.
    fn in_group(&self, group: ControlGroup) -> Vec<&CameraControl> {
        let controls = self.controls().iter();
        let mut controls: Vec<_> = controls
            .filter(|c| ControlGroup::of(&c.key) == group)
            .collect();
        controls.sort_by_key(|c| group.place(&c.key));
        controls
    }

    pub fn has(&self, group: ControlGroup) -> bool {
        self.is_ready() && !self.in_group(group).is_empty()
    }

    /// Errors, whatever section they came from.
    pub fn messages(&self, ui: &mut egui::Ui) {
        if let Some(error) = self.state.as_ref().and_then(|state| state.error.as_ref()) {
            panel::error(ui, error);
        }
    }

    /// Automatic or manual, for the closed section.
    pub fn summary(&self, group: ControlGroup) -> &'static str {
        let switch = match group {
            ControlGroup::Exposure => AUTO_EXPOSURE,
            ControlGroup::Focus => "focus_automatic_continuous",
            ControlGroup::Color => "white_balance_automatic",
        };
        let control = self.controls().iter().find(|c| c.key == switch);
        let Some(value) = control.and_then(|c| c.value) else {
            return "";
        };
        let manual = if group == ControlGroup::Exposure {
            value == EXPOSURE_MANUAL
        } else {
            value == 0
        };
        if manual {
            "Manual"
        } else {
            "Automatic"
        }
    }

    pub fn rows(&self, ui: &mut egui::Ui, group: ControlGroup, cfg: &mut NativePuttingConfig) {
        let (Some(worker), Some(state)) = (&self.worker, &self.state) else {
            return;
        };
        let saved = cfg.camera_profiles.get(&state.identity);
        let mut profile = saved.cloned().unwrap_or_default();
        let mut changed = false;
        for control in self.in_group(group) {
            // The choice, as the camera may take a moment to follow. In automatic
            // mode the camera decides, so show what it does.
            let chosen = profile.get(&control.key).copied();
            let shown = chosen.filter(|_| control.active).or(control.value);
            if let Some(value) = control_row(ui, control, shown) {
                worker.set(&control.key, value);
                profile.insert(control.key.clone(), value);
                changed = true;
            }
            if control.key == AUTO_EXPOSURE && state.model.is_some() {
                panel::note(
                    ui,
                    "Manual exposure is not tested with this camera and may make it stop until \
                     it is replugged. The app then goes back to automatic.",
                );
            }
        }
        if changed {
            cfg.camera_profiles.insert(state.identity.clone(), profile);
        }
    }

    /// Reset, and what the camera stores itself.
    pub fn storage(&mut self, ui: &mut egui::Ui, cfg: &mut NativePuttingConfig) {
        let (Some(worker), Some(state)) = (&self.worker, &self.state) else {
            return;
        };
        panel::note(
            ui,
            "Changes apply at once. Save Settings keeps them for this camera and applies them \
             whenever it starts.",
        );
        if ui
            .button("Reset Camera Controls")
            .on_hover_text(
                "Back to the camera's own defaults. Settings without a known default stay as \
                 they are until the camera is replugged.",
            )
            .clicked()
        {
            worker.reset();
            cfg.camera_profiles.remove(&state.identity);
        }
        if state.model.is_some() {
            save_row(ui, worker, state, &mut self.confirm_save);
        }
    }

    /// Bring the camera from the settings in `draft` back to those in `saved`.
    pub fn revert(&self, draft: &NativePuttingConfig, saved: &NativePuttingConfig) {
        let (Some(worker), Some(state)) = (&self.worker, &self.state) else {
            return;
        };
        let profile = |cfg: &NativePuttingConfig| {
            let profile = cfg.camera_profiles.get(&state.identity);
            profile.cloned().unwrap_or_default()
        };
        let controls = state.controls.iter();
        let controls = controls.map(|c| (c.key.as_str(), c.default));
        for (key, value) in changes_back(controls, &profile(draft), &profile(saved)) {
            worker.set(key, value);
        }
    }
}

/// What to set so that the choices in `draft` become those in `saved`. One that
/// was not saved goes back to its default, if that is known.
fn changes_back<'a>(
    controls: impl Iterator<Item = (&'a str, Option<i64>)>,
    draft: &ControlValues,
    saved: &ControlValues,
) -> Vec<(&'a str, i64)> {
    let changed = controls.filter(|(key, _)| draft.get(*key) != saved.get(*key));
    changed
        .filter_map(|(key, default)| Some((key, saved.get(key).copied().or(default)?)))
        .collect()
}

/// Section a control is shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlGroup {
    Exposure,
    Focus,
    Color,
}

impl ControlGroup {
    const EXPOSURE: [&str; 11] = [
        AUTO_EXPOSURE,
        "kiyo_ultra_shutter",
        "kiyo_ultra_iso",
        "exposure_time_absolute",
        "gain",
        "kiyo_ultra_metering",
        "kiyo_ultra_compensation",
        "kiyo_ultra_hdr",
        "kiyo_ultra_hdr_room",
        "backlight_compensation",
        "power_line_frequency",
    ];
    const FOCUS: [&str; 10] = [
        "focus_automatic_continuous",
        "focus_absolute",
        "kiyo_ultra_focus_mode",
        "kiyo_ultra_focus_lighting",
        "kiyo_ultra_focus_tracking",
        "zoom_absolute",
        "pan_absolute",
        "tilt_absolute",
        "kiyo_ultra_mirror",
        "kiyo_ultra_lens_correction",
    ];
    const COLOR: [&str; 10] = [
        "white_balance_automatic",
        "white_balance_temperature",
        "brightness",
        "contrast",
        "saturation",
        "sharpness",
        "kiyo_ultra_noise_3d",
        "kiyo_ultra_noise_2d",
        "kiyo_ultra_quality_mode",
        "kiyo_ultra_quality",
    ];

    /// Also finds a place for controls this app never heard of.
    fn of(key: &str) -> Self {
        let has = |words: &[&str]| words.iter().any(|word| key.contains(word));
        if Self::EXPOSURE.contains(&key) || has(&["exposure", "iris", "iso", "dynamic_range"]) {
            Self::Exposure
        } else if Self::FOCUS.contains(&key)
            || has(&["focus", "zoom", "pan_", "tilt", "flip", "rotat"])
        {
            Self::Focus
        } else {
            Self::Color
        }
    }

    fn place(self, key: &str) -> usize {
        let order: &[&str] = match self {
            Self::Exposure => &Self::EXPOSURE,
            Self::Focus => &Self::FOCUS,
            Self::Color => &Self::COLOR,
        };
        let place = order.iter().position(|k| *k == key);
        place.unwrap_or(order.len())
    }
}

/// Returns the new value if it was changed.
fn control_row(ui: &mut egui::Ui, control: &CameraControl, shown: Option<i64>) -> Option<i64> {
    let value = shown.or(control.default).unwrap_or_default();
    let row = Row::new(&control.label)
        .hover(control.hover)
        .enabled(control.active);
    match &control.kind {
        ControlKind::Toggle => {
            let mut on = value != 0;
            row.toggle(ui, &mut on).then_some(i64::from(on))
        }
        ControlKind::Slider { min, max, step } => {
            let scale = Scale::new(*min as f64..=*max as f64, *step as f64);
            let scale = match control.key.as_str() {
                // Counted in tenths of a millisecond.
                "exposure_time_absolute" => Scale {
                    factor: 0.1,
                    decimals: 1,
                    suffix: " ms",
                    ..scale
                },
                "kiyo_ultra_compensation" => Scale {
                    factor: 0.1,
                    decimals: 1,
                    suffix: " EV",
                    signed: true,
                    ..scale
                },
                "white_balance_temperature" => Scale {
                    suffix: " K",
                    ..scale
                },
                _ => scale,
            };
            let mut new = value as f64;
            row.slider(ui, &mut new, &scale)
                .then_some(new.round() as i64)
                .filter(|new| *new != value)
        }
        ControlKind::Menu(items) => {
            let current = items.iter().find(|(v, _)| Some(*v) == shown);
            let current = current.map_or("Not set", |(_, label)| label.as_str());
            let mut picked = None;
            row.combo(ui, ("camera_control", &control.key), current, |ui| {
                for (option, label) in items {
                    let selected = Some(*option) == shown;
                    if ui.selectable_label(selected, label).clicked() && !selected {
                        picked = Some(*option);
                    }
                }
            });
            picked
        }
    }
}

fn save_row(ui: &mut egui::Ui, worker: &CameraControls, state: &ControlState, confirm: &mut bool) {
    if state.saved_to_camera {
        *confirm = false;
        ui.weak("Saved to the camera.");
        return;
    }
    let Some(changed_at) = state.changed_at else {
        return;
    };
    let left = SAVE_AFTER.saturating_sub(changed_at.elapsed());
    if !left.is_zero() {
        *confirm = false;
        ui.add_enabled(false, egui::Button::new("Save to Camera..."))
            .on_disabled_hover_text(format!(
                "Available once the changes have worked for a minute ({} s left)",
                left.as_secs() + 1
            ));
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        return;
    }
    if !*confirm {
        *confirm = ui
            .button("Save to Camera...")
            .on_hover_text(
                "Stores the settings of this model in the camera itself, for other programs \
                 and computers. This app does not need it.",
            )
            .clicked();
        return;
    }
    ui.add(
        egui::Label::new(
            "The camera will start with these settings everywhere. They cannot be read back, \
             and unplugging no longer undoes them. Razer does not document this function.",
        )
        .wrap(),
    );
    ui.horizontal(|ui| {
        if ui.button("Save to Camera").clicked() {
            worker.save_to_camera();
            *confirm = false;
        }
        if ui.button("Cancel").clicked() {
            *confirm = false;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_control_has_a_sensible_section() {
        use ControlGroup::{Color, Exposure, Focus};
        for (key, group) in [
            ("exposure_time_absolute", Exposure),
            ("iris_absolute", Exposure),
            ("kiyo_ultra_iso", Exposure),
            ("focus_absolute", Focus),
            ("pan_absolute", Focus),
            ("horizontal_flip", Focus),
            ("kiyo_ultra_mirror", Focus),
            ("kiyo_ultra_focus_lighting", Focus),
            ("kiyo_ultra_lens_correction", Focus),
            ("white_balance_automatic", Color),
            ("sharpness", Color),
            ("hue", Color),
            ("something_new", Color),
        ] {
            assert_eq!(ControlGroup::of(key), group, "{key}");
        }
        for group in [Exposure, Focus, Color] {
            let order: &[&str] = match group {
                Exposure => &ControlGroup::EXPOSURE,
                Focus => &ControlGroup::FOCUS,
                Color => &ControlGroup::COLOR,
            };
            for key in order {
                assert_eq!(ControlGroup::of(key), group, "{key}");
            }
        }
    }

    /// Opens a Kiyo Pro Ultra control's menu and picks `option` by clicking.
    fn click_kiyo_option(key: &str, option: &str) -> Option<i64> {
        let controls = crate::putting_tracker::kiyo_controls(&ControlValues::new(), false);
        let control = controls.iter().find(|c| c.key == key).expect("the control");
        let ctx = egui::Context::default();
        let mut picked = None;
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    picked = picked.or(control_row(ui, control, None));
                });
            })
        };
        let text_pos = |output: &egui::FullOutput, text: &str| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        fn click(
            frame: &mut impl FnMut(Vec<egui::Event>) -> egui::FullOutput,
            pos: egui::Pos2,
        ) -> egui::FullOutput {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
            frame(Vec::new())
        }
        let shown = frame(Vec::new());
        let open = click(&mut frame, text_pos(&shown, "Not set").expect("the menu"));
        click(&mut frame, text_pos(&open, option).expect("the option"));
        drop(frame);
        picked
    }

    #[test]
    fn the_new_kiyo_settings_can_be_picked() {
        assert_eq!(
            click_kiyo_option("kiyo_ultra_focus_lighting", "Stylized"),
            Some(1)
        );
        assert_eq!(
            click_kiyo_option("kiyo_ultra_focus_lighting", "Standard"),
            Some(0)
        );
        assert_eq!(
            click_kiyo_option("kiyo_ultra_lens_correction", "On"),
            Some(1)
        );
        assert_eq!(
            click_kiyo_option("kiyo_ultra_lens_correction", "Off"),
            Some(0)
        );
    }

    #[test]
    fn revert_undoes_only_what_was_changed() {
        let values = |values: &[(&str, i64)]| -> ControlValues {
            values.iter().map(|(k, v)| (k.to_string(), *v)).collect()
        };
        let controls = [
            ("auto_exposure", Some(3)),
            ("gain", Some(0)),
            ("sharpness", Some(128)),
            ("kiyo_ultra_noise_3d", None),
        ];
        let draft = values(&[
            ("auto_exposure", 1),
            ("gain", 50),
            ("sharpness", 90),
            ("kiyo_ultra_noise_3d", 1),
        ]);
        let saved = values(&[("gain", 50), ("sharpness", 100)]);
        assert_eq!(
            changes_back(controls.into_iter(), &draft, &saved),
            [("auto_exposure", 3), ("sharpness", 100)]
        );
    }
}
