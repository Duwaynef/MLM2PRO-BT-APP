//! Side panel of the putting window: everything about the camera, the tracking
//! and the replays.

use crate::putting_tracker::calib::{auto_pixels_per_meter, CalibMode, CalibState, CalibUnit};
use crate::putting_tracker::{
    choose_mode, suggested_radius, CameraBackend, CameraFormat, CameraMode, NativePuttingConfig,
    PuttingReplayQuality, TrackerSnapshot, PROCESSING_FPS_RANGE, UNLIMITED_FPS,
};
use crate::state::SharedContext;
use crate::ui::ball_picker::{ball_label, BallPicker};
use crate::ui::camera_controls::{CameraControlsPanel, ControlGroup};
use crate::ui::panel::{self, Row, Scale, Summary};
use crate::ui::theme;
use eframe::egui;

/// Ids of all sections.
const SECTIONS: [&str; 10] = [
    "camera",
    "exposure",
    "focus",
    "color",
    "camera_storage",
    "ball",
    "zones",
    "speed",
    "replay",
    "place",
];

/// What the panel works on.
pub struct PanelInput<'a> {
    pub ctx: &'a SharedContext,
    pub cfg: &'a mut NativePuttingConfig,
    pub controls: &'a mut CameraControlsPanel,
    pub calib_auto: &'a mut bool,
    /// The guided-calibration state; the window owns it, the panel drives it.
    pub calib: &'a mut CalibState,
    pub ball_picker: &'a mut BallPicker,
    /// "Pick Ball (Auto-Match)" is on: the window's next click in the picture
    /// is taken as the ball.
    pub pick_ball: &'a mut bool,
    /// Whether a ball-calibration job (Pick Ball or Auto-Calibrate) is running.
    pub ball_job_running: bool,
    pub snap: &'a TrackerSnapshot,
    /// Index and name of each camera, `None` while they are looked for.
    pub cameras: Option<&'a [(u32, String)]>,
    /// The window's place and size controls, as rows of this panel's own
    /// flow — inside the scroll area, never over it; `None` where a panel
    /// does not carry them.
    pub place_controls: Option<&'a mut crate::ui::place_controls::PlaceControls>,
    /// Which window's place those controls move.
    pub place_window: Option<&'static crate::ui::place_controls::WindowOptions>,
}

/// What the user wants.
#[derive(Default)]
pub struct PanelOutput {
    pub changed: bool,
    pub refresh_cameras: bool,
    pub save: bool,
    pub revert: bool,
    pub auto_calibrate: bool,
}

pub fn show(ui: &mut egui::Ui, mut input: PanelInput) -> PanelOutput {
    let mut out = PanelOutput::default();
    let before = input.cfg.clone();
    header(ui);
    footer(ui, &input, &mut out);
    egui::CentralPanel::default()
        .frame(egui::Frame::new())
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("putting_settings_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Clear of the scroll bar.
                    let frame = egui::Frame::new().inner_margin(egui::Margin {
                        right: 12,
                        ..egui::Margin::ZERO
                    });
                    frame.show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        sections(ui, &mut input, &mut out);
                    });
                });
        });
    out.changed = *input.cfg != before;
    out
}

fn header(ui: &mut egui::Ui) {
    egui::TopBottomPanel::top("putting_settings_header")
        .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 6)))
        .show_separator_line(false)
        .show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                theme::section_title(ui, "Settings");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (label, open) in [("Collapse All", false), ("Expand All", true)] {
                        let text = egui::RichText::new(label).size(13.0);
                        if ui.add(egui::Button::new(text).frame(false)).clicked() {
                            panel::set_all_open(ui.ctx(), &SECTIONS, open);
                        }
                    }
                });
            });
        });
}

/// Always visible, so that nobody has to scroll to save.
fn footer(ui: &mut egui::Ui, input: &PanelInput, out: &mut PanelOutput) {
    let unsaved = input
        .ctx
        .read_ui(|ui| ui.settings.putting.native_putting != *input.cfg);
    egui::TopBottomPanel::bottom("putting_settings_footer")
        .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 8)))
        .show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                let save = if unsaved {
                    theme::accent_button(ui.ctx(), "Save Settings")
                } else {
                    egui::Button::new("Save Settings")
                };
                let size = egui::vec2(126.0, 34.0);
                out.save = ui.add_enabled(unsaved, save.min_size(size)).clicked();
                out.revert = ui
                    .add_enabled(
                        unsaved,
                        egui::Button::new("Revert").min_size(egui::vec2(70.0, 34.0)),
                    )
                    .on_hover_text("Back to the saved settings")
                    .clicked();
                let status = if unsaved { "Unsaved changes" } else { "Saved" };
                ui.add(egui::Label::new(egui::RichText::new(status).weak()).truncate());
            });
        });
}

fn sections(ui: &mut egui::Ui, input: &mut PanelInput, out: &mut PanelOutput) {
    panel::group(ui, "Camera");
    camera(ui, input, out);
    input.controls.begin_frame(input.snap.running);
    ui.scope(|ui| input.controls.messages(ui));
    for (id, title, group) in [
        ("exposure", "Exposure", ControlGroup::Exposure),
        ("focus", "Focus & Framing", ControlGroup::Focus),
        ("color", "Color & Detail", ControlGroup::Color),
    ] {
        if input.controls.has(group) {
            let summary = input.controls.summary(group);
            panel::section(ui, id, title, summary, false, |ui| {
                input.controls.rows(ui, group, input.cfg);
            });
        } else {
            ui.skip_ahead_auto_ids(1);
        }
    }
    if input.controls.is_ready() {
        panel::section(ui, "camera_storage", "Reset & Storage", "", false, |ui| {
            input.controls.storage(ui, input.cfg);
        });
    } else {
        ui.skip_ahead_auto_ids(1);
    }

    panel::group(ui, "Tracking");
    ball_detection(ui, input, out);
    zones(ui, input.cfg);
    speed(
        ui,
        input.cfg,
        input.calib_auto,
        input.calib,
        input.ctx,
        input.snap,
    );

    panel::group(ui, "Recording");
    replay(ui, input.cfg, input.snap);
}

/// The modes of the chosen camera, as far as they are known.
fn known_modes<'a>(cfg: &NativePuttingConfig, snap: &'a TrackerSnapshot) -> &'a [CameraMode] {
    if snap.camera_index == cfg.camera_index {
        &snap.modes
    } else {
        &[]
    }
}

fn chosen_mode(cfg: &NativePuttingConfig, snap: &TrackerSnapshot) -> Option<CameraMode> {
    let size = (cfg.camera_width, cfg.camera_height);
    choose_mode(known_modes(cfg, snap), size, cfg.camera_fps)
}

fn camera(ui: &mut egui::Ui, input: &mut PanelInput, out: &mut PanelOutput) {
    let (cfg, snap) = (&mut *input.cfg, input.snap);
    let mode = chosen_mode(cfg, snap);
    let slow = rate_warning(snap).filter(|_| mode == snap.mode);
    let summary = match (&slow, mode) {
        (_, None) => Summary::default(),
        (Some(slow), Some(mode)) => Summary {
            text: format!("{:.0} of {} fps", snap.tracked_fps.min(snap.fps), mode.fps),
            warning: Some(slow.clone()),
        },
        (None, Some(mode)) => format!("{}p, {} fps", mode.height, mode.fps).into(),
    };
    panel::section(ui, "camera", "Camera & Video", summary, true, |ui| {
        Row::new("Camera").show(ui, |ui| {
            // From the right, so that the list gets exactly what is left.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                out.refresh_cameras = ui
                    .add_enabled(input.cameras.is_some(), egui::Button::new("Refresh"))
                    .on_hover_text("Look for cameras again")
                    .clicked();
                let size = egui::vec2(ui.available_width(), 28.0);
                match input.cameras {
                    None => {
                        ui.add_sized(size, egui::Label::new("Looking..."));
                    }
                    Some([]) => {
                        ui.add_sized(size, egui::Label::new("None found"));
                    }
                    Some(cameras) => {
                        egui::ComboBox::from_id_salt("putting_camera_combo")
                            .width(size.x)
                            .truncate()
                            .selected_text(camera_display(cameras, cfg.camera_index))
                            .show_ui(ui, |ui| {
                                for (index, name) in cameras {
                                    ui.selectable_value(&mut cfg.camera_index, *index, name);
                                }
                            });
                    }
                }
            });
        });

        let backend_hover = if cfg!(target_os = "windows") {
            "The Windows camera interface. Automatic uses Media Foundation, and DirectShow \
             when the camera only offers a high frame rate there. A different choice \
             reopens the camera."
        } else {
            "Only Windows has more than one camera interface; here the choice changes nothing."
        };
        let current = cfg.camera_backend.label();
        Row::new("Backend").hover(backend_hover).combo(
            ui,
            "putting_backend_combo",
            current,
            |ui| {
                for backend in CameraBackend::ALL {
                    ui.selectable_value(&mut cfg.camera_backend, backend, backend.label());
                }
            },
        );

        let modes = known_modes(cfg, snap);
        let mut size = (cfg.camera_width, cfg.camera_height);
        let current = size_label(size, modes);
        Row::new("Resolution").combo(ui, "putting_resolution_combo", &current, |ui| {
            ui.selectable_value(&mut size, (0, 0), "Automatic");
            for option in offered_sizes(modes) {
                ui.selectable_value(&mut size, option, size_label(option, modes));
            }
        });
        if size != (cfg.camera_width, cfg.camera_height) {
            (cfg.camera_width, cfg.camera_height) = size;
            // Not a rate this resolution does not have.
            if !frame_rate_options(modes, size).contains(&cfg.camera_fps) {
                cfg.camera_fps = 0;
            }
        }
        let current = rate_label(cfg.camera_fps);
        Row::new("Frame Rate").combo(ui, "putting_fps_combo", &current, |ui| {
            for fps in frame_rate_options(modes, size) {
                ui.selectable_value(&mut cfg.camera_fps, fps, rate_label(fps));
            }
        });
        let current = cfg.camera_format.label();
        Row::new("Format")
            .hover(
                "MJPEG is compressed and usually the only way to reach high frame rates. \
                 Uncompressed is sharper but needs more USB bandwidth. A different choice \
                 reopens the camera.",
            )
            .combo(ui, "putting_format_combo", current, |ui| {
                for format in CameraFormat::ALL {
                    ui.selectable_value(&mut cfg.camera_format, format, format.label());
                }
            });
        processing_limit(ui, cfg);
        panel::note(ui, rates_line(snap, cfg));
        if cfg!(target_os = "linux") {
            Row::new("Keep Frame Rate in Low Light")
                .hover(
                    "Asks the camera not to slow down for a brighter picture. The picture gets \
                     darker instead, which may need new color settings. Not every camera obeys.",
                )
                .toggle(ui, &mut cfg.keep_frame_rate);
        }
        match chosen_mode(cfg, snap) {
            Some(mode) => panel::note(
                ui,
                format!(
                    "Uses {} x {} at {} fps. Check the zones after changing the resolution.",
                    mode.width, mode.height, mode.fps
                ),
            ),
            None => panel::note(ui, "Start the camera to see what it offers."),
        }
    });

    // The video popup's place and size, as rows of this panel's own flow —
    // the same controls the Settings page's Putting section carries, in the
    // panel's row style, inside the scroll area.
    let place = input.place_controls.as_deref_mut();
    let place_window = input.place_window;
    if let (Some(controls), Some(window)) = (place, place_window) {
        let live = input.ctx.snapshot();
        panel::section(ui, "place", "Video Popup", "", false, |ui| {
            panel::note(
                ui,
                "Where the borderless video-only popup opens when your \
                 simulator selects the putter.",
            );
            controls.show_in_panel(ui, input.ctx, &live, window);
        });
    }
}

fn ball_detection(ui: &mut egui::Ui, input: &mut PanelInput, out: &mut PanelOutput) {
    let (ctx, cfg, picker) = (input.ctx, &mut *input.cfg, &mut *input.ball_picker);
    let seen = seen_ball(ui.ctx(), input.snap);
    let summary = match seen {
        Some(ball) if ball.wrong_size => Summary {
            text: "Ball ignored: wrong size".to_string(),
            warning: Some(
                "The color finds a ball, but your Ball Radius does not fit it. Click Set From \
                 Ball, or change the radius yourself."
                    .to_string(),
            ),
        },
        _ => ball_label(cfg).into(),
    };
    panel::section(ui, "ball", "Ball Detection", summary, true, |ui| {
        // Its rows come and go, see `panel::section`.
        ui.scope(|ui| picker.show(ui, ctx, cfg));
        let pick = &mut *input.pick_ball;
        let pick_text = if *pick {
            "Cancel Picking"
        } else {
            "Pick Ball (Auto-Match)"
        };
        let pick_button = if *pick {
            theme::accent_button(ui.ctx(), pick_text)
        } else {
            egui::Button::new(pick_text)
        };
        let gap = ui.spacing().item_spacing.x;
        let btn_w = ((ui.available_width() - gap) / 2.0).max(0.0);
        let btn_size = egui::vec2(btn_w, 28.0);
        let auto_enabled = input.snap.running && !input.ball_job_running;
        let auto_disabled_reason = if !input.snap.running {
            "Start the camera first"
        } else {
            "Measuring the ball…"
        };
        ui.horizontal(|ui| {
            if ui
                .add_sized(btn_size, pick_button.truncate())
                .on_hover_text("Then click directly on the ball in the camera view: color and size are set from it.")
                .clicked()
            {
                *pick = !*pick;
            }
            let auto_resp = ui
                .add_enabled_ui(auto_enabled, |ui| {
                    ui.add_sized(btn_size, egui::Button::new("Auto-Calibrate").truncate())
                })
                .inner
                .on_hover_text(
                    "Finds the ball by itself — no click needed. Works best with one ball in view.",
                )
                .on_disabled_hover_text(auto_disabled_reason);
            if auto_resp.clicked() {
                out.auto_calibrate = true;
            }
        });
        if input.ball_job_running {
            panel::note(ui, "Measuring the ball…");
        } else if *pick {
            panel::note(ui, "Click directly on the ball in the camera view");
        }
        for (i, label, max, hover) in [
            (
                0,
                "Hue",
                180.0,
                "The color itself. Red wraps around, so its first number is the larger one.",
            ),
            (
                1,
                "Saturation",
                255.0,
                "How strong the color is. Lower the first number for pale balls.",
            ),
            (
                2,
                "Brightness",
                255.0,
                "Lower the first number if the ball is in shadow",
            ),
        ] {
            let mut low = f64::from(cfg.hsv_min[i]);
            let mut high = f64::from(cfg.hsv_max[i]);
            let scale = Scale::new(0.0..=max, 1.0);
            if Row::new(label)
                .hover(hover)
                .limits(ui, (&mut low, &mut high), &scale)
            {
                (cfg.hsv_min[i], cfg.hsv_max[i]) = (low as u8, high as u8);
            }
        }
        let mut low = f64::from(cfg.min_radius_px);
        let mut high = f64::from(cfg.max_radius_px);
        let scale = Scale {
            suffix: " px",
            ..Scale::new(1.0..=400.0, 1.0)
        };
        Row::limit_names(ui, "Smallest", "Largest");
        if Row::new("Ball Radius")
            .hover("Anything smaller or larger is not a ball. Leave some room on both sides of your ball's size.")
            .limits(ui, (&mut low, &mut high), &scale)
        {
            (cfg.min_radius_px, cfg.max_radius_px) = (low as f32, high as f32);
        }
        // Comes and goes, see `panel::section`.
        ui.scope(|ui| ball_size(ui, cfg, seen));
        Row::new("Show Detection View")
            .hover("Shows what counts as ball in white, to fine-tune the color")
            .toggle(ui, &mut cfg.show_mask);
    });
}

fn zones(ui: &mut egui::Ui, cfg: &mut NativePuttingConfig) {
    panel::section(ui, "zones", "Zones", "", false, |ui| {
        panel::subheading(
            ui,
            "Starting Zone",
            Some(theme::PuttingMarks::of(ui.ctx()).start_zone),
        );
        edge(ui, "Left Edge", &mut cfg.start_zone_x_min);
        edge(ui, "Right Edge", &mut cfg.start_zone_x_max);
        panel::subheading(
            ui,
            "Tracking Zone",
            Some(theme::PuttingMarks::of(ui.ctx()).track_zone),
        );
        edge(ui, "Left Edge", &mut cfg.track_zone_x_min);
        edge(ui, "Right Edge", &mut cfg.track_zone_x_max);
        panel::subheading(ui, "Height of Both", None);
        edge(ui, "Top Edge", &mut cfg.roi_y_min);
        edge(ui, "Bottom Edge", &mut cfg.roi_y_max);
        panel::note(
            ui,
            "Place the ball in the starting zone. The putt is measured in the tracking zone.",
        );
    });
}

/// Edge of a zone, as a share of the picture.
fn edge(ui: &mut egui::Ui, label: &str, value: &mut f32) {
    let scale = Scale {
        factor: 100.0,
        suffix: " %",
        ..Scale::new(0.0..=1.0, 0.01)
    };
    let mut shown = f64::from(*value);
    if Row::new(label).slider(ui, &mut shown, &scale) {
        *value = shown as f32;
    }
}

fn speed(
    ui: &mut egui::Ui,
    cfg: &mut NativePuttingConfig,
    calib_auto: &mut bool,
    calib: &mut CalibState,
    ctx: &SharedContext,
    snap: &TrackerSnapshot,
) {
    let direction = |right_to_left: bool| {
        if right_to_left {
            "Right to Left"
        } else {
            "Left to Right"
        }
    };
    let current = direction(cfg.direction_right_to_left);
    panel::section(ui, "speed", "Direction & Speed", current, false, |ui| {
        Row::new("Putt Direction").combo(ui, "putting_dir_combo", current, |ui| {
            for right_to_left in [true, false] {
                let selected = cfg.direction_right_to_left == right_to_left;
                let label = direction(right_to_left);
                if ui.selectable_label(selected, label).clicked() {
                    cfg.set_direction_right_to_left(right_to_left);
                }
            }
        });
        Row::new("Invert Push / Pull (Flip HLA)")
            .hover(
                "Only if pushes show up as pulls in the simulator, for example with a mirrored \
                 or upside-down camera",
            )
            .toggle(ui, &mut cfg.flip_hla);
        if Row::new("Auto Calibration")
            .hover("Works out distances from the size of the golf ball")
            .toggle(ui, calib_auto)
        {
            if *calib_auto {
                cfg.pixels_per_meter = 0.0;
            } else if cfg.pixels_per_meter <= 0.0 {
                cfg.pixels_per_meter = 1000.0;
            }
        }
        if !*calib_auto {
            Row::new("Manual Scale")
                .hover("How many pixels of a 480 pixels high picture one meter takes")
                .show(ui, |ui| {
                    let size = egui::vec2(ui.available_width(), 28.0);
                    let value = egui::DragValue::new(&mut cfg.pixels_per_meter);
                    let value = value.range(1.0..=20000.0).speed(10.0).suffix(" px/m");
                    ui.add_sized(size, value);
                });
        }
        // Guided calibration: two marks in the picture and the real distance
        // between them. The marks are clicked in the window (the picture is
        // there); every control lives here.
        ui.add_space(2.0);
        match calib.mode {
            CalibMode::Off => {
                let ready = snap.running;
                let button = ui
                    .add_enabled(ready, egui::Button::new("Calibrate from Two Marks..."))
                    .on_hover_text(if ready {
                        "Click two marks a known distance apart in the picture; \
                         the app works out the scale from them"
                    } else {
                        "Start the camera first"
                    });
                if button.clicked() {
                    calib.begin();
                }
            }
            CalibMode::PickA => {
                ui.weak("Click the first mark in the picture.");
                if ui.small_button("Cancel").clicked() {
                    calib.reset();
                }
            }
            CalibMode::PickB => {
                ui.weak("Click the second mark in the picture.");
                if ui.small_button("Cancel").clicked() {
                    calib.reset();
                }
            }
            CalibMode::Enter => {
                ui.weak("Marks set — enter the real distance between them:");
                Row::new("Real Distance").show(ui, |ui| {
                    ui.add(
                        egui::DragValue::new(&mut calib.distance)
                            .range(1.0..=1000.0)
                            .speed(1.0)
                            .suffix(calib.unit.label()),
                    );
                });
                Row::new("Distance Unit").combo(ui, "calib_unit_combo", calib.unit.label(), |ui| {
                    for unit in [CalibUnit::Cm, CalibUnit::Inch] {
                        if ui
                            .selectable_label(calib.unit == unit, unit.label())
                            .clicked()
                        {
                            calib.unit = unit;
                        }
                    }
                });
                match (calib.mark_distance_px(), calib.pixels_per_meter()) {
                    (Some(px), Some(ppm)) => {
                        ui.label(format!(
                            "{px:.0} px = {:.1} {} → {ppm:.0} px/m",
                            calib.distance,
                            calib.unit.label()
                        ));
                        let auto = snap
                            .detected_ball
                            .as_ref()
                            .and_then(|b| auto_pixels_per_meter(b.radius_px));
                        match auto {
                            Some(a) => ui.weak(format!(
                                "Automatic calibration would give {a:.0} px/m (from the ball)."
                            )),
                            None => ui.weak("Automatic calibration needs a detected ball."),
                        };
                        // The cross-check: the marks and the ball-size scale
                        // should agree; more than 15% apart means one of the
                        // two is off, so say so before the marks are applied.
                        if let Some(a) = auto {
                            let off = (ppm - a).abs() / a;
                            if off > 0.15 {
                                ui.colored_label(
                                    theme::warn(ui.ctx()),
                                    format!(
                                        "Warning: the marks give {ppm:.0} px/m but the automatic \
                                         value would give {a:.0} px/m — they differ by {:.0}%. \
                                         Check the marks or the entered distance.",
                                        off * 100.0
                                    ),
                                );
                            }
                        }
                        if ui.button("Apply").clicked() {
                            cfg.pixels_per_meter = ppm;
                            *calib_auto = false;
                            calib.mode = CalibMode::Off;
                            ctx.update_settings(|s| s.putting.native_putting = cfg.clone());
                            ctx.show_snackbar(format!("Putting scale: {ppm:.0} px/m."), 3);
                        }
                    }
                    _ => {
                        ui.weak("The marks are too close together — click them again.");
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        calib.reset();
                    }
                    if ui.button("Back to Automatic").clicked() {
                        cfg.pixels_per_meter = 0.0;
                        *calib_auto = true;
                        calib.reset();
                        ctx.update_settings(|s| s.putting.native_putting = cfg.clone());
                        ctx.show_snackbar("Back to automatic calibration.", 3);
                    }
                });
            }
        }
        // While a Pureplay simulator is active the multiplier is locked to
        // 1.0: the field shows the effective value greyed out, and the
        // tracker uses 1.0 whatever the saved value is, so the speed counts
        // as measured and the putt is sent. The saved value is never
        // overwritten — it comes back for every other simulator.
        let pureplay = ctx.pureplay_simulator_active();
        let mut multiplier = f64::from(cfg.effective_speed_multiplier(pureplay));
        let scale = Scale {
            decimals: 2,
            suffix: " x",
            ..Scale::new(0.5..=2.0, 0.01)
        };
        if pureplay {
            Row::new("Speed Multiplier")
                .hover(
                    "Raise it if putts come up short in the simulator, lower it if they run long",
                )
                .enabled(false)
                .slider(ui, &mut multiplier, &scale);
            ui.weak(crate::web::specs::PUREPLAY_LOCK_NOTE);
        } else {
            if Row::new("Speed Multiplier")
                .hover(
                    "Raise it if putts come up short in the simulator, lower it if they run long",
                )
                .slider(ui, &mut multiplier, &scale)
            {
                cfg.speed_multiplier = multiplier as f32;
            }
            ui.weak("Pureplay (OpenConnect) and recorded Pureplay rounds only take putts at 1.0.");
        }
        Row::new("Allow Test Putts Without Putter")
            .hover("Sends putts to the simulator whatever club is selected")
            .toggle(ui, &mut cfg.send_without_pt_club);
    });
}

fn replay(ui: &mut egui::Ui, cfg: &mut NativePuttingConfig, snap: &TrackerSnapshot) {
    let summary = if cfg.save_replays {
        format!("{} quality", cfg.replay_quality.label())
    } else {
        "Off".to_string()
    };
    panel::section(ui, "replay", "Putt Replays", summary, false, |ui| {
        Row::new("Save Putt Replays")
            .hover(
                "Saves a short video of every putt with its stats, shown in the Replay Browser \
                 (needs ffmpeg)",
            )
            .toggle(ui, &mut cfg.save_replays);
        let current = cfg.replay_quality.label();
        Row::new("Video Quality").enabled(cfg.save_replays).combo(
            ui,
            "putting_replay_quality_combo",
            current,
            |ui| {
                for quality in PuttingReplayQuality::ALL {
                    ui.selectable_value(&mut cfg.replay_quality, quality, quality.label());
                }
            },
        );
        let size = chosen_mode(cfg, snap).map(|mode| cfg.replay_quality.estimated_megabytes(mode));
        if let Some((from, to)) = size.filter(|_| cfg.save_replays) {
            let (from, to) = (from.ceil().max(1.0), to.ceil().max(2.0));
            panel::note(
                ui,
                format!(
                    "About {from} to {to} MB per putt, in the camera's resolution and frame rate."
                ),
            );
        }
    });
}

/// The ball in the picture.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SeenBall {
    radius: f32,
    /// Only its size keeps it from being detected.
    wrong_size: bool,
}

/// What the camera sees, calmed down so that messages and numbers do not flicker.
fn seen_ball(ctx: &egui::Context, snap: &TrackerSnapshot) -> Option<SeenBall> {
    /// Until a wrong size is reported, in seconds.
    const WAIT: f64 = 0.4;
    /// How long a ball stays known that is out of sight.
    const HOLD: f64 = 0.6;
    /// How much a new measurement counts.
    const WEIGHT: f32 = 0.1;

    #[derive(Clone, Copy)]
    struct Memory {
        ball: SeenBall,
        since: f64,
        last: f64,
    }

    let id = egui::Id::new("putting_seen_ball");
    let now = ctx.input(|i| i.time);
    let before = ctx.data(|d| d.get_temp::<Memory>(id));
    let before = before.filter(|m| snap.running && now - m.last < HOLD);
    let ignored = snap.ignored_ball.as_ref().filter(|b| b.wrong_size);
    let found = match (&snap.detected_ball, ignored) {
        _ if !snap.running => None,
        // A streak does not tell the size well.
        (Some(ball), _) => (!ball.blurred).then_some((ball.radius_px, false)),
        (None, ignored) => ignored.map(|ball| (ball.radius_px, true)),
    };
    let memory = match found {
        None => before,
        Some((radius, wrong_size)) => {
            let same = before.filter(|m| (m.ball.radius - radius).abs() < m.ball.radius * 0.2);
            let radius = same.map_or(radius, |m| {
                m.ball.radius + (radius - m.ball.radius) * WEIGHT
            });
            let since = before.filter(|m| m.ball.wrong_size == wrong_size);
            Some(Memory {
                ball: SeenBall { radius, wrong_size },
                since: since.map_or(now, |m| m.since),
                last: now,
            })
        }
    };
    ctx.data_mut(|d| match memory {
        Some(memory) => d.insert_temp(id, memory),
        None => d.remove::<Memory>(id),
    });
    memory.map(|m| SeenBall {
        wrong_size: m.ball.wrong_size && now - m.since >= WAIT,
        ..m.ball
    })
}

/// Below the radius limits: the size of the ball, and buttons to set them. Always
/// takes the same room, whatever is seen.
fn ball_size(ui: &mut egui::Ui, cfg: &mut NativePuttingConfig, seen: Option<SeenBall>) {
    let wrong_size = seen.is_some_and(|ball| ball.wrong_size);
    let (measured, suggested) = match seen {
        None => ("Not seen".to_string(), "–".to_string()),
        Some(SeenBall { radius, .. }) => {
            let verdict = match wrong_size {
                false => "",
                true if radius < cfg.min_radius_px => ", too small",
                true => ", too large",
            };
            let (low, high) = suggested_radius(radius);
            (
                format!("{radius:.0} px{verdict}"),
                format!("{low:.0} – {high:.0} px"),
            )
        }
    };
    let mut measured = egui::RichText::new(measured);
    if wrong_size {
        let palette = theme::Palette::of(ui.ctx());
        measured = measured.color(palette.readable(palette.warning));
    }
    for (label, text, hover) in [
        (
            "Your Ball",
            measured,
            "The measured radius of the ball in the picture. It has to lie in a zone and match \
             the color.",
        ),
        (
            "Suggested",
            suggested.into(),
            "Limits with some room for changes in light and distance",
        ),
    ] {
        Row::new(label).hover(hover).show(ui, |ui| {
            ui.add(egui::Label::new(text).truncate());
        });
    }
    let text = "Set From Ball";
    let button = if wrong_size {
        theme::accent_button(ui.ctx(), text)
    } else {
        egui::Button::new(text)
    };
    let size = egui::vec2(ui.available_width(), 28.0);
    let button = ui
        .add_enabled_ui(seen.is_some(), |ui| ui.add_sized(size, button))
        .inner
        .on_hover_text("Sets both limits to the suggested ones. Check that the circle in the picture is around your ball.")
        .on_disabled_hover_text("No ball in the zones that matches the color");
    if let (true, Some(ball)) = (button.clicked(), seen) {
        cfg.fit_radius(ball.radius);
    }
    let usual = NativePuttingConfig::default();
    let usual = (usual.min_radius_px, usual.max_radius_px);
    // Own balls have "Back to ..." for theirs.
    if cfg.saved_ball().is_none() && (cfg.min_radius_px, cfg.max_radius_px) != usual {
        let text = format!("Reset to {:.0} – {:.0} px", usual.0, usual.1);
        if Row::new("").show(ui, |ui| ui.button(text).clicked()) {
            (cfg.min_radius_px, cfg.max_radius_px) = usual;
        }
    }
}

/// Every resolution once, largest first like `modes`.
fn offered_sizes(modes: &[CameraMode]) -> Vec<(u32, u32)> {
    let mut sizes: Vec<_> = modes.iter().map(|m| m.size()).collect();
    sizes.dedup();
    sizes
}

/// The frame rates of a resolution, or all for the automatic one, fastest first.
fn offered_rates(modes: &[CameraMode], size: (u32, u32)) -> Vec<u32> {
    let any = size == (0, 0);
    let fitting = modes.iter().filter(|m| any || m.size() == size);
    let mut rates: Vec<u32> = fitting.map(|m| m.fps).collect();
    rates.sort_unstable_by(|a, b| b.cmp(a));
    rates.dedup();
    rates
}

fn size_label((width, height): (u32, u32), modes: &[CameraMode]) -> String {
    if (width, height) == (0, 0) {
        return "Automatic".to_string();
    }
    let name = match height {
        2160 => " (4K)",
        1440 => " (1440p)",
        1080 => " (1080p)",
        720 => " (720p)",
        _ => "",
    };
    let fastest = offered_rates(modes, (width, height)).first().copied();
    let fastest = fastest.map_or(String::new(), |fps| format!(", up to {fps} fps"));
    format!("{width} x {height}{name}{fastest}")
}

/// What the Frame Rate list offers: Automatic, Unlimited, then the rates the
/// camera reports for the size, fastest first.
fn frame_rate_options(modes: &[CameraMode], size: (u32, u32)) -> Vec<u32> {
    let mut options = vec![0, UNLIMITED_FPS];
    options.extend(offered_rates(modes, size));
    options
}

/// The two rows of the processing limit: the switch, and the slider that only
/// works while it is on. The value stays when the switch goes off.
fn processing_limit(ui: &mut egui::Ui, cfg: &mut NativePuttingConfig) {
    Row::new("Limit FPS for Processing")
        .hover(
            "Looks at no more than this many frames a second, however fast the camera runs. \
             Saves processor time. The camera itself is not changed, and replays keep every frame.",
        )
        .toggle(ui, &mut cfg.limit_processing_fps);
    let range = *PROCESSING_FPS_RANGE.start()..=*PROCESSING_FPS_RANGE.end();
    let scale = Scale {
        suffix: " fps",
        ..Scale::new(f64::from(*range.start())..=f64::from(*range.end()), 1.0)
    };
    cfg.processing_fps_limit = cfg.processing_fps_limit.clamp(*range.start(), *range.end());
    let mut value = f64::from(cfg.processing_fps_limit);
    if Row::new("Processing Limit")
        .enabled(cfg.limit_processing_fps)
        .slider(ui, &mut value, &scale)
    {
        cfg.processing_fps_limit = value.round() as u32;
    }
}

/// "Camera 120 fps" or "Camera 120 fps · processing 60 fps", from the live
/// rates; only the settings while the camera is not running.
fn rates_line(snap: &TrackerSnapshot, cfg: &NativePuttingConfig) -> String {
    if !snap.running || snap.fps < 0.5 {
        return match cfg.processing_limit() {
            Some(limit) => format!("Processing is limited to {limit} fps."),
            None => "Start the camera to see its live frame rate.".to_string(),
        };
    }
    let camera = format!("Camera {:.0} fps", snap.fps);
    if cfg.processing_limit().is_some() {
        format!("{camera} · processing {:.0} fps", snap.tracked_fps)
    } else {
        camera
    }
}

fn rate_label(fps: u32) -> String {
    if fps == 0 {
        "Automatic".to_string()
    } else if fps == UNLIMITED_FPS {
        "Unlimited".to_string()
    } else {
        format!("{fps} fps")
    }
}

/// Why the camera or the tracking is slower than the chosen frame rate.
fn rate_warning(snap: &TrackerSnapshot) -> Option<String> {
    const WARM_UP_FRAMES: u64 = 90;
    let wanted = snap.mode?.fps as f32;
    if !snap.running || snap.error.is_some() || snap.frame_seq < WARM_UP_FRAMES {
        return None;
    }
    if snap.fps < wanted * 0.85 {
        return Some(format!(
            "The camera only delivers {:.0} of {wanted:.0} fps. Its automatic exposure \
             may be holding it back: try more light, and check that Anti-Flicker matches your \
             mains power.",
            snap.fps
        ));
    }
    (snap.tracked_fps < snap.fps * 0.85).then(|| {
        format!(
            "This computer only tracks {:.0} of {:.0} fps. Choose a lower resolution or frame \
             rate. Replays still get every frame.",
            snap.tracked_fps, snap.fps
        )
    })
}

fn camera_display(cameras: &[(u32, String)], index: u32) -> String {
    cameras
        .iter()
        .find(|(i, _)| *i == index)
        .map(|(_, n)| n.clone())
        .unwrap_or_else(|| format!("Camera {index}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODES: [CameraMode; 4] = [
        mode(3840, 2160, 30),
        mode(1920, 1080, 120),
        mode(1920, 1080, 60),
        mode(640, 480, 60),
    ];

    const fn mode(width: u32, height: u32, fps: u32) -> CameraMode {
        CameraMode { width, height, fps }
    }

    #[test]
    fn the_frame_rate_list_is_automatic_unlimited_and_the_reported_rates() {
        assert_eq!(
            frame_rate_options(&MODES, (1920, 1080)),
            [0, UNLIMITED_FPS, 120, 60]
        );
        assert_eq!(
            frame_rate_options(&MODES, (3840, 2160)),
            [0, UNLIMITED_FPS, 30]
        );
        // Automatic size: every rate once.
        assert_eq!(
            frame_rate_options(&MODES, (0, 0)),
            [0, UNLIMITED_FPS, 120, 60, 30]
        );
        assert_eq!(frame_rate_options(&[], (0, 0)), [0, UNLIMITED_FPS]);
        assert_eq!(rate_label(UNLIMITED_FPS), "Unlimited");
        assert_eq!(rate_label(0), "Automatic");
    }

    #[test]
    fn choices_are_what_the_camera_offers() {
        let sizes = offered_sizes(&MODES);
        assert_eq!(sizes, [(3840, 2160), (1920, 1080), (640, 480)]);
        assert_eq!(offered_rates(&MODES, (3840, 2160)), [30]);
        assert_eq!(offered_rates(&MODES, (1920, 1080)), [120, 60]);
        assert_eq!(offered_rates(&MODES, (0, 0)), [120, 60, 30]);
        let label = |size| size_label(size, &MODES);
        assert_eq!(label((3840, 2160)), "3840 x 2160 (4K), up to 30 fps");
        assert_eq!(label((640, 480)), "640 x 480, up to 60 fps");
        assert_eq!(label((0, 0)), "Automatic");
        // Saved for a camera that is not running yet.
        assert_eq!(size_label((1280, 720), &[]), "1280 x 720 (720p)");
    }

    /// Right edge of everything painted in the panel, with all sections open.
    #[test]
    fn nothing_sticks_out_of_the_panel() {
        let temp_guard = crate::testdirs::TempDirGuard::new("panel");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let ctx = egui::Context::default();
        panel::set_all_open(&ctx, &SECTIONS, true);
        let mut cfg = NativePuttingConfig {
            pixels_per_meter: 500.0,
            ..NativePuttingConfig::default()
        };
        let mut controls = CameraControlsPanel::default();
        let mut calib_state = CalibState::new();
        let snap = TrackerSnapshot {
            mode: Some(MODES[2]),
            modes: std::sync::Arc::new(MODES.to_vec()),
            running: true,
            frame_seq: 1000,
            fps: 30.0,
            tracked_fps: 30.0,
            ..TrackerSnapshot::default()
        };
        let cameras = [(
            0,
            "A webcam with a remarkably long name by its maker".to_string(),
        )];
        cfg.add_ball("A ball with quite a long name").unwrap();
        cfg.min_radius_px = 9.0;
        let questions = [
            BallPicker::Idle,
            BallPicker::Naming {
                name: "A ball with quite a long name".to_string(),
                problem: "You already have a ball with that name.".to_string(),
            },
            BallPicker::Deleting("A ball with quite a long name".to_string()),
        ];
        let cases = questions.iter().flat_map(|q| [(q, 320.0), (q, 400.0)]);
        for (question, width) in cases {
            let mut picker = question.clone();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 2500.0));
            let mut widest = 0.0f32;
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::new())
                        .show(ctx, |ui| {
                            let input = PanelInput {
                                ctx: &app_ctx,
                                cfg: &mut cfg,
                                controls: &mut controls,
                                calib_auto: &mut false,
                                calib: &mut calib_state,
                                ball_picker: &mut picker,
                                pick_ball: &mut false,
                                ball_job_running: false,
                                snap: &snap,
                                cameras: Some(&cameras),
                                place_controls: None,
                                place_window: None,
                            };
                            let out = show(ui, input);
                            assert!(!out.changed && !out.save);
                        });
                });
                let shapes = output.shapes.iter();
                let right = shapes.filter_map(|s| match &s.shape {
                    egui::Shape::Rect(rect) if rect.rect.is_finite() => Some(rect.rect.right()),
                    _ => None,
                });
                widest = right.fold(0.0, f32::max);
            }
            assert!(
                widest <= width + 0.5,
                "{widest} > {width} with {question:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Changing a value makes the ball custom, which adds a row above. That used
    /// to hand the drag over to the next box.
    #[test]
    fn dragging_a_number_changes_no_other() {
        let temp_guard = crate::testdirs::TempDirGuard::new("drag");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let ctx = egui::Context::default();
        let mut cfg = NativePuttingConfig::default();
        // Only own balls become custom by their radius.
        cfg.add_ball("Mine").unwrap();
        let before = cfg.clone();
        let mut controls = CameraControlsPanel::default();
        let mut calib_state = CalibState::new();
        let mut picker = BallPicker::default();
        // Returns where the smallest radius is.
        let mut draw = |cfg: &mut NativePuttingConfig, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 2500.0),
                )),
                events,
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let input = PanelInput {
                        ctx: &app_ctx,
                        cfg: &mut *cfg,
                        controls: &mut controls,
                        calib_auto: &mut true,
                        calib: &mut calib_state,
                        ball_picker: &mut picker,
                        pick_ball: &mut false,
                        ball_job_running: false,
                        snap: &TrackerSnapshot::default(),
                        cameras: Some(&[]),
                        place_controls: None,
                        place_window: None,
                    };
                    show(ui, input);
                });
            });
            output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(text) if text.galley.text() == "8 px" => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
        };
        draw(&mut cfg, Vec::new());
        let at = draw(&mut cfg, Vec::new()).expect("the radius box");
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        draw(&mut cfg, vec![egui::Event::PointerMoved(at)]);
        draw(&mut cfg, vec![button(at, true)]);
        let mut to = at;
        for _ in 0..20 {
            to.x += 5.0;
            draw(&mut cfg, vec![egui::Event::PointerMoved(to)]);
        }
        draw(&mut cfg, vec![button(to, false)]);
        assert!(cfg.min_radius_px > 15.0, "{}", cfg.min_radius_px);
        assert!(cfg.is_custom_ball(), "which added a row");
        cfg.min_radius_px = before.min_radius_px;
        assert_eq!(cfg, before, "nothing else changed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ball_of_the_wrong_size_is_reported_until_it_is_detected() {
        use crate::putting_tracker::{DetectedBall, IgnoredBall};
        let ctx = egui::Context::default();
        let ignored = |wrong_size| TrackerSnapshot {
            running: true,
            ignored_ball: Some(IgnoredBall {
                cx: 0.0,
                cy: 0.0,
                radius_px: 20.0,
                reason: String::new(),
                wrong_size,
            }),
            ..TrackerSnapshot::default()
        };
        let nothing = TrackerSnapshot {
            running: true,
            ..TrackerSnapshot::default()
        };
        let detected = TrackerSnapshot {
            detected_ball: Some(DetectedBall {
                cx: 0.0,
                cy: 0.0,
                radius_px: 20.0,
                area: 1256,
                blurred: false,
            }),
            ..nothing.clone()
        };
        let at = |time, snap: &TrackerSnapshot| {
            let input = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut seen = None;
            let _ = ctx.run(input, |ctx| seen = seen_ball(ctx, snap));
            seen.map(|ball| (ball.radius, ball.wrong_size))
        };
        let (good, wrong) = (Some((20.0, false)), Some((20.0, true)));
        assert_eq!(at(1.0, &ignored(true)), good, "no warning for one frame");
        assert_eq!(at(1.5, &ignored(true)), wrong);
        assert_eq!(at(1.7, &nothing), wrong, "does not flicker");
        assert_eq!(at(1.8, &detected), good);
        let mut other = detected.clone();
        let ball = other.detected_ball.as_mut().unwrap();
        ball.radius_px = 22.0;
        let (radius, _) = at(1.9, &other).unwrap();
        assert!(radius > 20.0 && radius < 21.0, "calm: {radius}");
        // A blurred ball does not tell its size, a much larger one is another.
        let ball = other.detected_ball.as_mut().unwrap();
        (ball.radius_px, ball.blurred) = (40.0, true);
        assert_eq!(at(2.0, &other), Some((radius, false)));
        other.detected_ball.as_mut().unwrap().blurred = false;
        assert_eq!(at(2.1, &other), Some((40.0, false)));
        assert_eq!(at(3.0, &ignored(false)), None, "that is no ball");
        assert_eq!(at(3.1, &detected), good);
        assert_eq!(at(3.2, &TrackerSnapshot::default()), None, "stopped");
    }

    /// Warnings come and go while the camera runs.
    #[test]
    fn warnings_do_not_move_the_settings() {
        use crate::putting_tracker::IgnoredBall;
        let temp_guard = crate::testdirs::TempDirGuard::new("jump");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let ctx = egui::Context::default();
        let mut cfg = NativePuttingConfig::default();
        let mut controls = CameraControlsPanel::default();
        let mut calib_state = CalibState::new();
        let mut time = 0.0;
        // All texts, and how far down the last section is.
        let mut draw = |snap: &TrackerSnapshot| {
            let mut result = (Vec::new(), 0.0);
            for _ in 0..4 {
                time += 0.3;
                let input = egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(340.0, 2500.0),
                    )),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let input = PanelInput {
                            ctx: &app_ctx,
                            cfg: &mut cfg,
                            controls: &mut controls,
                            calib_auto: &mut true,
                            calib: &mut calib_state,
                            ball_picker: &mut BallPicker::default(),
                            pick_ball: &mut false,
                            ball_job_running: false,
                            snap,
                            cameras: Some(&[]),
                            place_controls: None,
                            place_window: None,
                        };
                        show(ui, input);
                    });
                });
                result = (Vec::new(), 0.0);
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        if text.galley.text() == "Putt Replays" {
                            result.1 = text.pos.y;
                        }
                        result.0.push(text.galley.text().to_string());
                    }
                }
            }
            result
        };
        let fine = TrackerSnapshot {
            mode: Some(MODES[2]),
            modes: std::sync::Arc::new(vec![MODES[2]]),
            running: true,
            frame_seq: 1000,
            fps: 60.0,
            tracked_fps: 60.0,
            ..TrackerSnapshot::default()
        };
        let trouble = TrackerSnapshot {
            fps: 30.0,
            tracked_fps: 30.0,
            ignored_ball: Some(IgnoredBall {
                cx: 0.0,
                cy: 0.0,
                radius_px: 100.0,
                reason: String::new(),
                wrong_size: true,
            }),
            ..fine.clone()
        };
        let (_, before) = draw(&fine);
        let (texts, after) = draw(&trouble);
        for text in [
            "30 of 60 fps",
            "Ball ignored: wrong size",
            "100 px, too large",
        ] {
            assert!(texts.iter().any(|t| t == text), "{text}: {texts:?}");
        }
        assert!(before > 100.0);
        assert_eq!(before, after);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slow_frame_rates_are_explained() {
        let snap = |fps, tracked_fps| TrackerSnapshot {
            mode: Some(MODES[2]),
            running: true,
            frame_seq: 1000,
            fps,
            tracked_fps,
            ..TrackerSnapshot::default()
        };
        assert_eq!(rate_warning(&snap(59.0, 58.0)), None);
        assert!(rate_warning(&snap(25.0, 25.0))
            .unwrap()
            .contains("25 of 60"));
        assert!(rate_warning(&snap(60.0, 31.0))
            .unwrap()
            .contains("31 of 60"));
        let starting = TrackerSnapshot {
            frame_seq: 5,
            ..snap(3.0, 3.0)
        };
        assert_eq!(rate_warning(&starting), None);
    }

    #[test]
    fn auto_calibrate_button_respects_camera_and_job_state() {
        let temp_guard = crate::testdirs::TempDirGuard::new("auto-calib-btn");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let app_ctx = SharedContext::new_in_dir(dir.clone(), tx);
        let ctx = egui::Context::default();
        panel::set_all_open(&ctx, &["ball"], true);
        let mut cfg = NativePuttingConfig::default();
        let mut controls = CameraControlsPanel::default();
        let mut calib_state = CalibState::new();
        let mut picker = BallPicker::default();
        let mut pick_ball = false;
        let mut run = |running: bool, job_running: bool, events: Vec<egui::Event>| {
            let snap = TrackerSnapshot {
                running,
                ..TrackerSnapshot::default()
            };
            let mut auto_clicked = false;
            let mut btn_pos = None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 900.0),
                )),
                events,
                ..Default::default()
            };
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let input = PanelInput {
                        ctx: &app_ctx,
                        cfg: &mut cfg,
                        controls: &mut controls,
                        calib_auto: &mut true,
                        calib: &mut calib_state,
                        ball_picker: &mut picker,
                        pick_ball: &mut pick_ball,
                        ball_job_running: job_running,
                        snap: &snap,
                        cameras: Some(&[]),
                        place_controls: None,
                        place_window: None,
                    };
                    let out = show(ui, input);
                    auto_clicked = out.auto_calibrate;
                });
            });
            for s in &output.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    if t.galley.text() == "Auto-Calibrate" {
                        btn_pos = Some(t.visual_bounding_rect().center());
                    }
                }
            }
            (auto_clicked, btn_pos.expect("Auto-Calibrate button"))
        };
        let click = |pos| {
            [
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ]
        };

        // Disabled when camera is off.
        let (_, pos) = run(false, false, Vec::new());
        let (clicked, _) = run(false, false, click(pos).to_vec());
        assert!(!clicked, "must ignore clicks while camera is off");

        // Disabled while a ball job is already running.
        let (clicked, _) = run(true, true, click(pos).to_vec());
        assert!(!clicked, "must ignore clicks while a job is running");

        // Enabled when camera runs and no job runs.
        let (_, pos) = run(true, false, Vec::new());
        let (clicked, _) = run(true, false, click(pos).to_vec());
        assert!(
            clicked,
            "clicking enabled Auto-Calibrate fires out.auto_calibrate"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
