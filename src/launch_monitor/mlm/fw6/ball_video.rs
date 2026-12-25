//! The ball position video. While a FW 6 unit (MLM2PRO or MLM2XPRO, over
//! Wi-Fi or USB) is armed and waits for a ball, a small window shows the
//! impact camera live with the hitting area, the vertical centre line and a
//! pill that says whether the ball is found, out of the area, or ready.
//!
//! Safety catch: the camera stops and the window closes at once on a shot
//! (processing), a disarm and a disconnect, whatever the settings say. On by
//! default. The popup is borderless, like the other video windows: drag the
//! picture to move it, the x in its corner closes it, and its edges and
//! corners resize it. It carries no configuration buttons of its own: its
//! place, close delay and stay-open come from the Settings page.

use crate::launch_monitor::mlm::fw6::alignment_window::overlay::{paint_gs_overlay, TileOverlay};
use crate::launch_monitor::mlm::fw6::alignment_window::pumps::{stream_dims, CameraStartGate};
use crate::launch_monitor::mlm::fw6::paths;
use crate::launch_monitor::mlm::mlm2pro::alignment::{
    BallPositionSample, CAMERA_GS, GS_SENSOR_H, GS_SENSOR_W,
};
use crate::launch_monitor::mlm::mlm2pro::{Mlm2ProCommand, Mlm2ProView};
use crate::launch_monitor::mlm::v3::V3Identity;
use crate::launch_monitor::{BallState, MonitorCommand, MonitorUiContext, SectionState};
use crate::settings::AppSettings;
use crate::ui::form::{check_row, note, restore, restore_in, setting_row, sub_heading};
use crate::ui::place_controls::{PlaceControls, WindowOptions};
use crate::ui::theme;
use crate::ui::video_tiles::{fit_aspect_inside, upload_texture};
use crate::ui::wait_window::{Linger, WaitWindowRules};
use crate::ui::window_place::PlacedWindow;
use crate::video::{FramePump, RtspTransport};
use eframe::egui;
use std::time::Instant;

const TITLE: &str = "Ball Position Video";
/// Portrait, like the impact camera (480x640).
const WINDOW_SIZE: [f32; 2] = [270.0, 360.0];
const MIN_WINDOW_SIZE: [f32; 2] = [90.0, 120.0];
/// Narrower windows show the picture alone, as text would not be readable.
const MIN_PILL_WIDTH: f32 = 110.0;

const MLM2PRO_WINDOW_OPTIONS: WindowOptions = WindowOptions {
    name: TITLE,
    get: |settings| &settings.monitors.mlm2pro.fw6.ball_video_window,
    get_mut: |settings| &mut settings.monitors.mlm2pro.fw6.ball_video_window,
};

const MLM2XPRO_WINDOW_OPTIONS: WindowOptions = WindowOptions {
    name: TITLE,
    get: |settings| &settings.monitors.mlm2xpro.fw6.ball_video_window,
    get_mut: |settings| &mut settings.monitors.mlm2xpro.fw6.ball_video_window,
};

/// Window placement metadata for `identity`'s ball position video window.
pub fn window_options(identity: V3Identity) -> &'static WindowOptions {
    match identity {
        V3Identity::Mlm2Pro => &MLM2PRO_WINDOW_OPTIONS,
        V3Identity::Mlm2xPro => &MLM2XPRO_WINDOW_OPTIONS,
    }
}

/// The four Settings rows for the ball position video, reading and writing
/// `identity`'s per-device keys. Shown on the Settings page "Replay & Videos"
/// tab for both FW 6 devices.
pub fn settings_rows(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    identity: V3Identity,
    place: &mut PlaceControls,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    let row = paths(identity);

    ui.add_space(12.0);
    sub_heading(ui, "Ball Position Video");
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                identity.show_ball_position_video_mut(draft),
                "Show Ball Position Video While Placing the Ball",
            )
            .on_hover_text(
                "Opens a live view of the impact camera while the unit waits for the \
                 ball, with the hitting area and whether the ball is found. FW 6 over \
                 Wi-Fi or USB only. It closes on a shot, a disarm or a disconnect.",
            )
            .changed()
        {
            dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &[row.show_video],
        "",
    );
    place.show(ui, cx.ctx, cx.state, window_options(identity));
    restore(
        ui,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &[row.video_window],
        "",
    );
    let stay = identity.ball_video_stay_open(draft);
    let (_, slot) = setting_row(ui, "Close after ready:", |ui| {
        ui.add_enabled_ui(!stay, |ui| {
            let drag = egui::DragValue::new(identity.ball_video_close_delay_mut(draft))
                .range(0.0..=crate::launch_monitor::mlm::fw6::settings::MAX_BALL_VIDEO_CLOSE_DELAY)
                .speed(0.1)
                .max_decimals(1)
                .suffix(" s");
            if ui.add(drag.update_while_editing(false)).changed() {
                dirty = true;
            }
        });
    });
    restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &[row.video_delay],
        "",
    );
    let (_, slot) = check_row(ui, |ui| {
        if ui
            .checkbox(
                identity.ball_video_stay_open_mut(draft),
                "Stay Open After the Ball Is Ready",
            )
            .on_hover_text("Closes only on a shot, a disarm or a disconnect.")
            .changed()
        {
            dirty = true;
        }
    });
    restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &[row.video_stay],
        "",
    );
    note(
        ui,
        "On by default. Opens while the unit waits for the ball and closes on a shot, disarm or disconnect.",
    );
    dirty
}

/// What the pill on top of the video says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PillTone {
    Error,
    Warning,
    Good,
}

/// The pill for the unit's ball state; nothing while the unit cannot tell.
pub(crate) fn pill_for(ball: BallState) -> Option<(&'static str, PillTone)> {
    match ball {
        BallState::Unknown => None,
        BallState::Missing => Some(("BALL NOT FOUND", PillTone::Error)),
        BallState::Found => Some(("OUT OF HITTING AREA", PillTone::Warning)),
        BallState::Locked => Some(("READY", PillTone::Good)),
    }
}

/// What to draw over the video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverlayPlan {
    /// The dashed hitting-area rings and the centre line.
    pub rings: bool,
    /// Fill the area: a ball is found, but outside it.
    pub fill: bool,
    /// The ball, only when its spot lies inside the picture.
    pub dot: Option<(i32, i32)>,
}

/// Whether a `9053` sample may be drawn: every corner of its hitting area
/// lies inside the 480x640 picture (a unit being moved sends values far
/// outside, even negative ones).
pub(crate) fn sample_in_picture(sample: &BallPositionSample) -> bool {
    let inside =
        |(x, y): (i32, i32)| (0..=GS_SENSOR_W).contains(&x) && (0..=GS_SENSOR_H).contains(&y);
    sample.gs.is_some_and(|quad| quad.into_iter().all(inside))
}

pub(crate) fn overlay_plan(
    sample: Option<&BallPositionSample>,
    ball: BallState,
    spot: Option<(i32, i32)>,
) -> OverlayPlan {
    let usable = sample.is_some_and(sample_in_picture);
    OverlayPlan {
        rings: usable,
        fill: usable && ball == BallState::Found,
        // UNVERIFIED: `ballOfInterest` is assumed to be in the impact
        // camera's pixels. Drawn only when it lies inside the picture.
        dot: spot.filter(|&(x, y)| {
            usable
                && ball != BallState::Missing
                && (0..=GS_SENSOR_W).contains(&x)
                && (0..=GS_SENSOR_H).contains(&y)
        }),
    }
}

pub struct BallVideo {
    identity: V3Identity,
    rules: WaitWindowRules,
    window: Option<PlacedWindow>,
    pump: FramePump,
    gate: CameraStartGate,
    tex: Option<egui::TextureHandle>,
    size: [usize; 2],
    last_url: Option<String>,
    started: (u32, u32, u32),
    was_failed: bool,
    /// The camera was asked for and not yet told to stop.
    camera_on: bool,
    /// The popup was open at the last decision, and when it last closed.
    was_open: bool,
    closed_at: Option<f64>,
    /// The last open/close decision, for the log line when it flips.
    last_open: bool,
}

impl Default for BallVideo {
    fn default() -> Self {
        Self::for_identity(V3Identity::Mlm2Pro)
    }
}

/// Everything the open/close decision reads.
pub(crate) struct Wants {
    pub enabled: bool,
    pub lan_v3: bool,
    /// The session wants the unit disarmed, or gave up disarming it.
    pub blocked: bool,
    pub waiting: bool,
    pub ready: bool,
    pub alignment_open: bool,
    pub linger: Linger,
}

/// The popup does not open again within this long of closing.
const REOPEN_DEBOUNCE_SECS: f64 = 2.0;

impl BallVideo {
    /// A ball position video window bound to `identity`'s per-device settings.
    pub fn for_identity(identity: V3Identity) -> Self {
        Self {
            identity,
            rules: WaitWindowRules::default(),
            window: None,
            pump: FramePump::default(),
            gate: CameraStartGate::default(),
            tex: None,
            size: [0, 0],
            last_url: None,
            started: (0, 0, 0),
            was_failed: false,
            camera_on: false,
            was_open: false,
            closed_at: None,
            last_open: false,
        }
    }

    /// Whether the window is open now. The safety catch: only while the unit
    /// is armed and not processing, over a V3 LAN link, and not while the
    /// Alignment window has the impact camera (one decoder at a time).
    pub(crate) fn wants_open(&mut self, wants: &Wants, now: f64) -> bool {
        let by_rules = self.rules.is_open(
            wants.waiting && wants.lan_v3,
            wants.ready,
            wants.enabled,
            now,
            wants.linger,
        );
        let mut open =
            by_rules && wants.lan_v3 && wants.waiting && !wants.blocked && !wants.alignment_open;
        // Debounce: a popup that just closed stays shut for a moment, so a
        // unit that arms and disarms in quick turns never makes it churn.
        if open
            && !self.was_open
            && self
                .closed_at
                .is_some_and(|t| now - t < REOPEN_DEBOUNCE_SECS)
        {
            open = false;
        }
        if self.was_open && !open {
            self.closed_at = Some(now);
        }
        self.was_open = open;
        open
    }

    /// The log line for a flipped open/close decision, with its four inputs;
    /// `None` while the decision is the same as last time (so a frame loop
    /// logs once per change, never every frame).
    pub(crate) fn decision_line(&mut self, open: bool, wants: &Wants) -> Option<String> {
        if open == self.last_open {
            return None;
        }
        self.last_open = open;
        Some(format!(
            "ball video popup: open={open} (enabled={} waiting={} lan={} alignment_open={})",
            wants.enabled, wants.waiting, wants.lan_v3, wants.alignment_open
        ))
    }

    pub fn show(
        &mut self,
        egui_ctx: &egui::Context,
        cx: &MonitorUiContext<'_>,
        alignment_open: bool,
    ) {
        let state = cx.state;
        let identity = self.identity;
        let wait = state.ball_wait;
        let now = egui_ctx.input(|i| i.time);
        let linger = if identity.ball_video_stay_open(&state.settings) {
            Linger::UntilNotWaiting
        } else {
            Linger::Secs(identity.ball_video_close_delay(&state.settings))
        };
        // A GUI-verification knob, and nothing else: with MLM2PRO_FAKE_BALL_VIDEO
        // set the popup behaves as an armed FW 6 unit over the V3 LAN link
        // waiting for a ball, so the window itself can be checked without the
        // unit. There is no camera stream behind it — the pump's status
        // stands in for the picture — and no camera is ever asked for.
        let fake = std::env::var_os("MLM2PRO_FAKE_BALL_VIDEO").is_some();
        let wants = Wants {
            enabled: identity.show_ball_position_video(&state.settings),
            lan_v3: state.mlm2pro().v3_lan_connected || fake,
            blocked: state.mlm2pro().v3_popup_blocked,
            waiting: wait.waiting() || fake,
            ready: wait.ball == BallState::Locked,
            alignment_open,
            linger: if fake {
                Linger::UntilNotWaiting
            } else {
                linger
            },
        };
        let open = self.wants_open(&wants, now);
        if let Some(line) = self.decision_line(open, &wants) {
            cx.ctx.logger.info(line);
        }
        self.sync_camera(cx, open);
        let save = |place: Option<crate::ui::window_place::SavedPlace>| {
            if let Some(place) = place {
                cx.ctx
                    .update_settings(|s| *identity.ball_video_window_mut(s) = place);
            }
        };
        let mut place = identity.ball_video_window(&state.settings).clone();
        if !open {
            if let Some(mut old) = self.window.take() {
                save(old.close());
            }
            return;
        }
        self.window.take_if(|window| !window.follows(&place));
        let window = self.window.get_or_insert_with(|| {
            PlacedWindow::open_borderless(
                egui_ctx,
                TITLE,
                false,
                std::mem::take(&mut place),
                WINDOW_SIZE,
                MIN_WINDOW_SIZE,
            )
        });
        egui_ctx.request_repaint_after(std::time::Duration::from_millis(100));
        let settings = &state.settings;
        let scale_percent = settings.application_settings.clamped_ui_scale_percent();
        let builder = window
            .configure(theme::viewport_builder())
            .with_min_inner_size(MIN_WINDOW_SIZE);
        let vp_key = match identity {
            V3Identity::Mlm2Pro => "mlm2pro_ball_video",
            V3Identity::Mlm2xPro => "mlm2xpro_ball_video",
        };
        let id = egui::ViewportId::from_hash_of(vp_key);
        let plan = overlay_plan(state.mlm2pro().ball_position.as_ref(), wait.ball, wait.spot);
        let pill = pill_for(wait.ball);
        let sample = state.mlm2pro().ball_position.clone();
        let error = state
            .mlm2pro()
            .camera_stream_errors
            .get(usize::from(CAMERA_GS))
            .and_then(Option::as_deref)
            .map(str::to_string);
        let Self {
            pump, tex, size, ..
        } = self;
        let still_open = theme::show_window(egui_ctx, id, builder, scale_percent, |ctx, ui| {
            save(window.track(ctx));
            // Up to the edges of the window, past the margin of its panel: the
            // picture fills the borderless window, as the other video popups
            // do.
            let area = ctx.screen_rect();
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(area));
            ui.set_clip_rect(area);
            let palette = theme::Palette::of(ctx);
            ui.painter()
                .rect_filled(area, 0.0, theme::video_bg(&palette));
            if let Some(frame) = pump.next_frame() {
                upload_texture(ctx, vp_key, tex, size, &frame);
            }
            let stage = fit_aspect_inside(area, GS_SENSOR_W as f32 / GS_SENSOR_H as f32);
            ui.allocate_rect(area, egui::Sense::hover());
            match tex.as_ref() {
                Some(tex) => {
                    ui.painter().image(
                        tex.id(),
                        stage,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        theme::image_tint(),
                    );
                    if let Some(sample) = sample.as_ref() {
                        paint_overlay(
                            &ui.painter().with_clip_rect(stage),
                            stage,
                            sample,
                            &plan,
                            &palette,
                        );
                    }
                }
                None => {
                    let text = error.clone().unwrap_or_else(|| pump.status().label());
                    ui.painter().text(
                        area.center(),
                        egui::Align2::CENTER_CENTER,
                        text,
                        egui::FontId::proportional(14.0),
                        palette.muted,
                    );
                }
            }
            // The pill sits on top of the video, near its top edge.
            if let Some((text, tone)) = pill.filter(|_| stage.width() >= MIN_PILL_WIDTH) {
                paint_pill(&ui, stage, text, tone, &palette);
            }
            // The borderless chrome, as the shot video popup's: drag the
            // picture to move the window, the x in its corner closes it, and
            // the edges and corners resize it. No configuration controls.
            let body = ui.interact(area, ui.id().with("move"), egui::Sense::drag());
            let size = egui::Vec2::splat(26.0);
            let close_rect = egui::Rect::from_min_size(
                egui::pos2(area.right() - size.x - 6.0, area.top() + 6.0),
                size,
            );
            let close = ui.interact(close_rect, ui.id().with("close"), egui::Sense::click());
            if body.hovered() && !ui.rect_contains_pointer(close_rect) {
                ctx.set_cursor_icon(egui::CursorIcon::Move);
            }
            let press_over_close = ui
                .input(|i| i.pointer.press_origin())
                .is_some_and(|at| close_rect.contains(at));
            if body.drag_started_by(egui::PointerButton::Primary) && !press_over_close {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            let painter = ui.painter();
            painter.rect_filled(close_rect, 6.0, theme::video_scrim(170));
            let cross = close_rect.shrink(8.0);
            let stroke = egui::Stroke::new(2.0_f32, theme::video_text());
            painter.line_segment([cross.left_top(), cross.right_bottom()], stroke);
            painter.line_segment([cross.right_top(), cross.left_bottom()], stroke);
            if close.clicked() {
                // Closing from inside the viewport's own pass is what makes
                // the native window go.
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            crate::ui::window_chrome::edge_resize_zones(ctx);
        });
        if !still_open {
            if let Some(mut closed) = self.window.take() {
                save(closed.close());
            }
            self.rules.user_closed();
        }
    }

    /// Ask for the impact camera while the window is open, stop it once it is
    /// not, and keep the decoder in step with the stream.
    fn sync_camera(&mut self, cx: &MonitorUiContext<'_>, open: bool) {
        // The GUI-verification knob never asks for a camera: there is no
        // stream behind it, and the pump's status stands in for the picture.
        if std::env::var_os("MLM2PRO_FAKE_BALL_VIDEO").is_some() {
            self.stop_decoder();
            return;
        }
        if open && !self.camera_on {
            self.camera_on = true;
            cx.ctx
                .send(MonitorCommand::from(Mlm2ProCommand::BallViewCamera {
                    start: true,
                }));
        } else if !open && self.camera_on {
            self.camera_on = false;
            cx.ctx
                .send(MonitorCommand::from(Mlm2ProCommand::BallViewCamera {
                    start: false,
                }));
        }
        if !open {
            self.stop_decoder();
            return;
        }
        let state = cx.state;
        let info = state
            .mlm2pro()
            .camera_streams
            .get(usize::from(CAMERA_GS))
            .and_then(Option::as_ref);
        let url = info.map(|i| i.url.clone());
        if url != self.last_url {
            self.last_url = url.clone();
            self.gate.reset();
        }
        let Some(url) = url else {
            self.pump.stop();
            return;
        };
        let (w, h, fps) = stream_dims(CAMERA_GS, info, state.settings.video.reduce_live_video);
        let want = (w, h, fps);
        if self.pump.is_running() && self.started != want {
            self.pump.stop();
        }
        let now = Instant::now();
        self.pump.fail_if_silent_start(now);
        if !self.pump.is_running() && self.gate.allow(now) {
            self.was_failed = false;
            let _ = self
                .pump
                .start_live_with(&url, w, h, fps, RtspTransport::Tcp);
            self.started = want;
        } else if self.pump.produced() > 0 {
            self.gate.reset();
        }
        let failed = matches!(self.pump.status(), crate::video::PumpStatus::Failed(_));
        if failed && !self.was_failed {
            self.gate.note_failure(now);
        }
        self.was_failed = failed;
    }

    pub fn stop_decoder(&mut self) {
        self.pump.stop();
        self.gate.reset();
        self.tex = None;
        self.size = [0, 0];
        self.last_url = None;
        self.started = (0, 0, 0);
        self.was_failed = false;
    }

    #[cfg(test)]
    pub(crate) fn camera_on(&self) -> bool {
        self.camera_on
    }

    #[cfg(test)]
    pub(crate) fn decoder_running(&self) -> bool {
        self.pump.is_running()
    }
}

fn paint_overlay(
    painter: &egui::Painter,
    stage: egui::Rect,
    sample: &BallPositionSample,
    plan: &OverlayPlan,
    palette: &theme::Palette,
) {
    let to_view = |(x, y): (i32, i32)| {
        egui::pos2(
            stage.min.x + x as f32 / GS_SENSOR_W as f32 * stage.width(),
            stage.min.y + y as f32 / GS_SENSOR_H as f32 * stage.height(),
        )
    };
    if plan.fill {
        if let Some(quad) = sample.gs {
            // The ring runs r3, r4, r1, r2.
            let points = [quad[2], quad[3], quad[0], quad[1]].map(to_view).to_vec();
            painter.add(egui::Shape::convex_polygon(
                points,
                palette.good.gamma_multiply(0.35),
                egui::Stroke::NONE,
            ));
        }
    }
    if plan.rings {
        let overlay = TileOverlay {
            sample,
            camera: CAMERA_GS,
            center_line: true,
            ball_placement: true,
        };
        paint_gs_overlay(painter, stage, &overlay);
    }
    if let Some(spot) = plan.dot {
        let at = to_view(spot);
        painter.circle_filled(at, 5.0, palette.text);
        painter.circle_stroke(at, 5.0, egui::Stroke::new(1.5_f32, palette.accent));
    }
}

fn paint_pill(
    ui: &egui::Ui,
    stage: egui::Rect,
    text: &str,
    tone: PillTone,
    palette: &theme::Palette,
) {
    let fill = match tone {
        PillTone::Error => palette.error,
        PillTone::Warning => palette.warning,
        PillTone::Good => palette.good,
    };
    // Grows with the window, to be readable from the tee.
    let font = (stage.width() * 0.07).clamp(11.0, 40.0);
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        egui::FontId::proportional(font),
        theme::text_on(fill),
    );
    let pad = egui::vec2(font * 0.8, font * 0.35);
    let rect = egui::Rect::from_center_size(
        egui::pos2(
            stage.center().x,
            stage.top() + pad.y + galley.size().y * 0.5 + font * 0.4,
        ),
        galley.size() + pad * 2.0,
    );
    ui.painter().rect_filled(rect, rect.height() * 0.5, fill);
    ui.painter().galley(
        rect.center() - galley.size() * 0.5,
        galley,
        theme::text_on(fill),
    );
}

#[cfg(test)]
#[path = "ball_video_tests.rs"]
mod tests;
