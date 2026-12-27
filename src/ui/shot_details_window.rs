//! The Shot Details window: one shot's extras from its RIFF zip, in the
//! app's own units — the ball at exit and where it started, the clubhead
//! detections, the impact instant on both cameras' scales and the unit's
//! own quality record — over the Impact Vision burst's frames, with the
//! ball detections drawn where the unit saw them and a marker at the
//! unit's impact frame.
//!
//! Opened from the Last Shot window's header and the replay window's shot
//! picker, both through [`UiState::details_request`](crate::state::
//! UiState::details_request), which the shell turns into this window. A
//! shot whose record carries nothing reads "No extra data for this shot":
//! the field is optional everywhere, so shots without a zip, with a zip
//! that never arrived, or saved before the field existed all read the
//! same.
//!
//! The detections the window draws are the shot's own record
//! ([`crate::shot_details::ShotDetails`]), in the GS camera's mirrored
//! logical space, mapped into the video's pixels with
//! [`impact_overlay::logical_to_video`] — the same mapping the replay's
//! sidecar overlays use — and drawn by [`impact_overlay::draw_tile`], so
//! the colours and the geometry are the overlay system's, not a second
//! copy of them.

use crate::impact_overlay::{self, BallDot, ClubPose, ImpactOverlay, OverlayFrame, Toggles};
use crate::launch_monitor::mlm2pro::riff::IMPACT_VIDEO_FPS;
use crate::measurement::{MS_TO_MPH, M_TO_YD};
use crate::settings::PreloadMode;
use crate::shot_details::ShotDetails;
use crate::shot_store::StoredShot;
use crate::state::{SharedContext, UiState};
use crate::ui::theme;
use crate::ui::video_tiles;
use crate::video::ClipFrames;
use eframe::egui;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("shot_details_window")
}

/// One section card's body: the record and the clip's stored rate.
type SectionFn = fn(&mut egui::Ui, &ShotDetails, Option<u32>);

/// What the window knows about the shot it shows. The shot itself is read
/// from the store every frame (by id), so a changed shot updates; the
/// clip's reading handle and the picture live here.
pub struct ShotDetailsWindow {
    /// The shot's id — the window closes when it leaves the store.
    shot_id: String,
    /// The Impact Vision clip's reading, keyed by the path it was opened
    /// for: a changed shot or file reopens it.
    clip_of: Option<PathBuf>,
    clip: Option<ClipFrames>,
    /// The scrubber's frame index into the burst.
    frame: usize,
    /// The shown frame's texture, uploaded only when it changed.
    tex: Option<egui::TextureHandle>,
    tex_size: [usize; 2],
    /// The section cards' rects, for the width test only.
    #[cfg(test)]
    pub(crate) section_rects: Vec<egui::Rect>,
}

impl ShotDetailsWindow {
    pub fn new(shot_id: String) -> Self {
        Self {
            shot_id,
            clip_of: None,
            clip: None,
            frame: 0,
            tex: None,
            tex_size: [0, 0],
            #[cfg(test)]
            section_rects: Vec::new(),
        }
    }

    /// Returns `false` when the window closed (or its shot left the store).
    pub fn render(
        &mut self,
        ctx: &SharedContext,
        ui_state: &UiState,
        scale_percent: u32,
        egui_ctx: &egui::Context,
    ) -> bool {
        let Some(shot) = ui_state
            .shot_store
            .iter()
            .find(|s| s.id == self.shot_id)
            .cloned()
        else {
            return false;
        };
        self.sync_clip(&shot, ctx, egui_ctx);
        theme::show_secondary_window(
            egui_ctx,
            viewport_id(),
            "Shot details",
            [760.0, 620.0],
            [640.0, 480.0],
            scale_percent,
            |_, ui| self.body(&shot, ui),
        )
    }

    /// (Re)open the shot's Impact Vision clip when its file changed. The
    /// reading wakes the window whenever a frame arrives, as the replay's
    /// does.
    fn sync_clip(&mut self, shot: &StoredShot, ctx: &SharedContext, egui_ctx: &egui::Context) {
        let path = shot
            .angle2
            .as_ref()
            .and_then(|_| crate::shot_store::shot_video_path(&ctx.shots_dir(), shot, 2));
        if self.clip_of.as_ref() == path.as_ref() {
            return;
        }
        self.tex = None;
        self.tex_size = [0, 0];
        self.frame = 0;
        self.clip_of = path.clone();
        self.clip = path.map(|path| {
            let ctx = egui_ctx.clone();
            ClipFrames::open(&path, PreloadMode::QuarterFull, false, move || {
                ctx.request_repaint();
            })
        });
    }

    fn body(&mut self, shot: &StoredShot, ui: &mut egui::Ui) {
        let Some(details) = shot.details.as_ref() else {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                let palette = theme::Palette::of(ui.ctx());
                ui.label(
                    egui::RichText::new("No extra data for this shot")
                        .strong()
                        .size(17.0)
                        .color(palette.text),
                );
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(
                        "The unit's zip never arrived, or this shot was saved \
                         before the details record existed.",
                    )
                    .weak(),
                );
            });
            return;
        };
        let palette = theme::Palette::of(ui.ctx());
        egui::ScrollArea::vertical()
            .id_salt("shot_details_scroll")
            .show(ui, |ui| {
                #[cfg(test)]
                self.section_rects.clear();
                // The sections fill the window: two cards side by side while
                // the width allows them, one when it does not — never a stack
                // hugging its content with an empty half beside it.
                let cols = if ui.available_width() >= 700.0 { 2 } else { 1 };
                let sections: [(&str, SectionFn); 4] = [
                    ("Ball", ball_section),
                    ("Club", club_section),
                    ("Impact & timing", timing_section),
                    ("Quality", quality_section),
                ];
                // The rect goes to the window only under test; the closure
                // is therefore mut-carrying there only.
                #[cfg_attr(not(test), allow(unused_mut))]
                let mut draw = |ui: &mut egui::Ui, title: &str, f: SectionFn| {
                    let resp = ui.group(|ui| {
                        // The card spans the column it is in, as the settings
                        // cards do: the content takes the width, the frame
                        // wraps it.
                        let w = ui.available_width();
                        ui.set_width(w);
                        ui.set_max_width(w);
                        theme::section_title(ui, title);
                        f(ui, details, shot.angle2_clip_fps);
                    });
                    #[cfg(test)]
                    self.section_rects.push(resp.response.rect);
                    #[cfg(not(test))]
                    let _ = resp;
                    ui.add_space(8.0);
                };
                if cols == 2 {
                    ui.columns(2, |col| {
                        for (i, (title, f)) in sections.iter().enumerate() {
                            draw(&mut col[i / 2], title, *f);
                        }
                    });
                } else {
                    for (title, f) in &sections {
                        draw(ui, title, *f);
                    }
                }
                self.scrubber(ui, shot, details, &palette);
            });
    }

    /// The Impact Vision burst: the frames with the unit's own detections
    /// drawn over them and the scrubber, its marker at the unit's impact
    /// frame.
    fn scrubber(
        &mut self,
        ui: &mut egui::Ui,
        shot: &StoredShot,
        details: &ShotDetails,
        palette: &theme::Palette,
    ) {
        theme::section_title(ui, "Impact Vision frames");
        let clip = self.clip.as_ref();
        let info = clip.and_then(|c| c.info());
        let total = info.map_or(0, |info| {
            (info.duration.max(0.0) * info.fps.max(1) as f64).round() as usize
        });
        // The picture: the shot's Impact Vision clip, letterboxed, with the
        // record's detections over it.
        let picture = ui.available_height().clamp(140.0, 300.0);
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), picture),
            egui::Sense::hover(),
        );
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0_f32, palette.border),
            egui::StrokeKind::Inside,
        );
        let shown_rect = draw_picture(
            &mut self.tex,
            &mut self.tex_size,
            self.frame,
            &self.shot_id,
            ui,
            rect,
            clip,
        );
        let shown = shown_rect.is_some();
        if !shown {
            let size = (rect.height() / 12.0).clamp(11.0, 16.0);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                if shot.angle2.is_some() {
                    "Loading frames..."
                } else {
                    "No Impact Vision clip"
                },
                egui::FontId::proportional(size),
                palette.muted,
            );
        }
        // The detections overlay: the record's own, mapped into the video's
        // pixels — the same mapping the replay's sidecar carries — over the
        // letterboxed picture, not over the space around it.
        if let Some(picture_rect) = shown_rect {
            if let Some(overlay) = overlay_from(details) {
                impact_overlay::draw_tile(
                    ui.painter(),
                    picture_rect,
                    &overlay,
                    self.frame,
                    Toggles {
                        badge: false,
                        ball_tracer: true,
                        clubhead: true,
                    },
                    &theme::ImpactMarks::of(ui.ctx()),
                );
            }
        }
        ui.add_space(4.0);
        // The scrubber: one step per burst frame, the marker under the unit's
        // own impact frame.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Frame").weak());
            let max = total.saturating_sub(1);
            self.frame = self.frame.min(max);
            let slider = ui
                .add(egui::Slider::new(&mut self.frame, 0..=max.max(1)).max_decimals(0))
                .on_hover_text("Step through the Impact Vision burst");
            // The marker: a tick under the track at the impact frame's spot.
            if let Some(gs) = details
                .timing
                .as_ref()
                .and_then(|t| t.gs_impact_frame)
                .filter(|f| *f >= 0.0)
            {
                let r = slider.rect;
                let span = (r.width() - 16.0).max(0.0);
                // The marker sits at the impact frame's spot on the track:
                // the frame over the burst's own frame count.
                let t = gs / (max.max(1) as f32);
                let x = r.min.x + 8.0 + (t * span).min(span);
                ui.painter().line_segment(
                    [egui::pos2(x, r.max.y - 7.0), egui::pos2(x, r.max.y - 1.0)],
                    egui::Stroke::new(2.0_f32, palette.accent),
                );
            }
        });
        if let Some(gs) = details.timing.as_ref().and_then(|t| t.gs_impact_frame) {
            // The clip's own rate: what was probed from the file, else the
            // rate the shot stored with it, else the generation rate.
            let clip_fps = clip
                .and_then(|c| c.info())
                .map(|i| i.fps as f64)
                .or(shot.angle2_clip_fps.map(|f| f as f64))
                .unwrap_or(IMPACT_VIDEO_FPS as f64);
            let secs =
                crate::launch_monitor::mlm2pro::riff::impact_vision_secs(gs as f64, clip_fps);
            ui.label(
                egui::RichText::new(format!(
                    "Impact at frame {gs:.2} of the burst — {secs:.2} s into the clip"
                ))
                .weak(),
            );
        }
    }
}

/// Uploads and paints the frame at `frame_index` into `rect`; the
/// letterboxed picture rect when a picture is up now, `None` otherwise.
fn draw_picture(
    tex: &mut Option<egui::TextureHandle>,
    tex_size: &mut [usize; 2],
    frame_index: usize,
    shot_id: &str,
    ui: &mut egui::Ui,
    rect: egui::Rect,
    clip: Option<&ClipFrames>,
) -> Option<egui::Rect> {
    let clip = clip?;
    let frame = clip.frame(frame_index)?;
    let id = format!("shot_details_{shot_id}");
    if !video_tiles::upload_texture(ui.ctx(), &id, tex, tex_size, &frame) {
        return None;
    }
    let tex = tex.as_ref()?;
    let [w, h] = tex.size();
    let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    let fit = video_tiles::fit_aspect_inside(rect, w as f32 / h.max(1) as f32);
    ui.painter().image(tex.id(), fit, uv, theme::image_tint());
    Some(fit)
}

/// The record's detections as an overlay, in the video's pixel space: the
/// ball dots and clubhead keypoints mapped with
/// [`impact_overlay::logical_to_video`], merged by frame. `None` when the
/// record carries no detections to draw.
fn overlay_from(details: &ShotDetails) -> Option<ImpactOverlay> {
    let quality = details.quality.as_ref()?;
    if quality.gs_detections.is_empty() && quality.club_detections.is_empty() {
        return None;
    }
    let mut by_frame: BTreeMap<u32, OverlayFrame> = BTreeMap::new();
    for d in &quality.gs_detections {
        let [u, v] = impact_overlay::logical_to_video(d.x as f64, d.y as f64);
        by_frame.entry(d.frame).or_default().ball = Some(BallDot { u, v, r: d.r });
    }
    for d in &quality.club_detections {
        let pose = ClubPose {
            head: two(d.head_x, d.head_y),
            toe: two(d.toe_x, d.toe_y),
            joint: two(d.joint_x, d.joint_y),
            // The record carries the keypoints only — the contour is bulk
            // and lives in the sidecar; draw_tile skips it when empty.
            contour: Vec::new(),
        };
        if pose.head.is_none() && pose.toe.is_none() && pose.joint.is_none() {
            continue;
        }
        by_frame.entry(d.frame).or_default().club = Some(pose);
    }
    // The map's key is the frame; the value's own field starts at zero and
    // must carry it — draw_tile filters its trail by it.
    let frames: Vec<OverlayFrame> = by_frame
        .into_iter()
        .map(|(frame, mut f)| {
            f.frame = frame;
            f
        })
        .collect();
    Some(ImpactOverlay {
        version: impact_overlay::VERSION,
        radar_interfered: None,
        spin_confident: None,
        frames,
    })
}

fn two(x: Option<f32>, y: Option<f32>) -> Option<[f32; 2]> {
    match (x, y) {
        (Some(x), Some(y)) => Some(impact_overlay::logical_to_video(x as f64, y as f64)),
        _ => None,
    }
}

/// One label: value row of a section: the two cells of the grid's row.
/// Missing values read "—".
fn row(ui: &mut egui::Ui, label: &str, value: String) {
    ui.label(egui::RichText::new(label).weak());
    ui.label(value);
    ui.end_row();
}

fn opt_f32(v: Option<f32>, fmt: impl FnOnce(f32) -> String) -> String {
    v.map_or_else(|| "—".to_string(), fmt)
}

fn mph(v: Option<f32>) -> String {
    opt_f32(v, |v| format!("{:.1} mph", v as f64 * MS_TO_MPH))
}

fn yards(v: Option<f32>) -> String {
    opt_f32(v, |v| format!("{:.2} yd", v as f64 * M_TO_YD))
}

fn ball_section(ui: &mut egui::Ui, details: &ShotDetails, _clip_fps: Option<u32>) {
    let grid = egui::Grid::new("details_ball")
        .num_columns(2)
        .spacing([16.0, 4.0]);
    grid.show(ui, |ui| {
        let b = details.ball.as_ref();
        // The vector's length is the ball speed (the struct's own note).
        let speed = b.and_then(|b| match (b.vx, b.vy, b.vz) {
            (Some(x), Some(y), Some(z)) => Some((x * x + y * y + z * z).sqrt()),
            _ => None,
        });
        row(
            ui,
            "Ball speed",
            speed.map_or_else(
                || "—".into(),
                |v| format!("{:.1} mph", v as f64 * MS_TO_MPH),
            ),
        );
        row(ui, "Lateral (x)", mph(b.and_then(|b| b.vx)));
        row(ui, "Vertical (y)", mph(b.and_then(|b| b.vy)));
        row(ui, "Downrange (z)", mph(b.and_then(|b| b.vz)));
        row(
            ui,
            "Chip shot",
            match b.and_then(|b| b.is_chip_shot) {
                Some(true) => "Yes (the unit's own call)".into(),
                Some(false) => "No".into(),
                None => "—".into(),
            },
        );
        row(
            ui,
            "Distance to ball",
            yards(b.and_then(|b| b.golf_init_dist)),
        );
        row(
            ui,
            "Ball at address",
            match (b.and_then(|b| b.init_ball_x), b.and_then(|b| b.init_ball_y)) {
                (Some(x), Some(y)) => format!("{x:.0}, {y:.0} px"),
                _ => "—".into(),
            },
        );
        row(
            ui,
            "Landing point",
            match b.and_then(|b| b.roll_start_xz_end_xz) {
                Some(r) => format!(
                    "{:.2}, {:.2} yd",
                    r[0] as f64 * M_TO_YD,
                    r[1] as f64 * M_TO_YD
                ),
                None => "—".into(),
            },
        );
        row(
            ui,
            "Roll end",
            match b.and_then(|b| b.roll_start_xz_end_xz) {
                Some(r) => format!(
                    "{:.2}, {:.2} yd",
                    r[2] as f64 * M_TO_YD,
                    r[3] as f64 * M_TO_YD
                ),
                None => "—".into(),
            },
        );
        row(
            ui,
            "Launch direction offset",
            opt_f32(b.and_then(|b| b.zero_launch_direction_angle), |v| {
                format!("{v:.1}°")
            }),
        );
    });
}

fn club_section(ui: &mut egui::Ui, details: &ShotDetails, _clip_fps: Option<u32>) {
    let grid = egui::Grid::new("details_club")
        .num_columns(2)
        .spacing([16.0, 4.0]);
    grid.show(ui, |ui| {
        let dets: &[crate::shot_details::DetailsClubDetection] = details
            .quality
            .as_ref()
            .map(|q| q.club_detections.as_slice())
            .unwrap_or(&[]);
        let n = dets.len();
        row(
            ui,
            "Clubhead detections",
            if n == 0 { "—".into() } else { n.to_string() },
        );
        if n > 0 {
            let first = dets.first().unwrap().frame;
            let last = dets.last().unwrap().frame;
            row(ui, "Frames covered", format!("{first}–{last} of the burst"));
            let head = dets.iter().filter(|d| d.head_x.is_some()).count();
            let toe = dets.iter().filter(|d| d.toe_x.is_some()).count();
            let joint = dets.iter().filter(|d| d.joint_x.is_some()).count();
            row(
                ui,
                "Keypoints seen",
                format!("head {head}, toe {toe}, joint {joint} (of {n})"),
            );
        }
    });
}

fn timing_section(ui: &mut egui::Ui, details: &ShotDetails, clip_fps: Option<u32>) {
    let grid = egui::Grid::new("details_timing")
        .num_columns(2)
        .spacing([16.0, 4.0]);
    grid.show(ui, |ui| {
        let t = details.timing.as_ref();
        row(
            ui,
            "Impact frame (unit)",
            opt_f32(t.and_then(|t| t.gs_impact_frame), |v| {
                // What the number is: a frame of the burst the clip
                // plays, on the camera's own rate — not a rate of the
                // clip, which the row below turns into seconds.
                let n = t
                    .map(|t| t.gs_frame_ts_us.len())
                    .filter(|n| *n > 0)
                    .unwrap_or(30);
                let fps = t.and_then(|t| t.gs_fps).unwrap_or(240.0);
                format!("frame {v:.2} of {n} ({fps:.0} fps camera)")
            }),
        );
        row(
            ui,
            "Impact in clip",
            t.and_then(|t| t.gs_impact_frame).map_or_else(
                || "—".into(),
                |v| {
                    // The clip's stored rate, the generation rate standing in
                    // while nothing is known — the one helper.
                    let fps = clip_fps
                        .map(|f| f as f64)
                        .unwrap_or(IMPACT_VIDEO_FPS as f64);
                    format!(
                        "{:.2} s into the clip",
                        crate::launch_monitor::mlm2pro::riff::impact_vision_secs(v as f64, fps)
                    )
                },
            ),
        );
        row(
            ui,
            "GS camera rate",
            opt_f32(t.and_then(|t| t.gs_fps), |v| format!("{v:.0} fps")),
        );
        row(
            ui,
            "RS camera rate",
            opt_f32(t.and_then(|t| t.rs_fps), |v| format!("{v:.0} fps")),
        );
        let ts: Vec<i32> = t.map(|t| t.gs_frame_ts_us.clone()).unwrap_or_default();
        row(
            ui,
            "Frame times",
            if ts.is_empty() {
                "—".into()
            } else {
                let ms = |us: i32| format!("{:.2} ms", us as f64 / 1000.0);
                format!(
                    "{} frames, {} – {}",
                    ts.len(),
                    ms(ts[0]),
                    ms(*ts.last().unwrap())
                )
            },
        );
        row(
            ui,
            "Trace start frame",
            t.and_then(|t| t.trace_starting_frame)
                .map_or_else(|| "—".into(), |v| v.to_string()),
        );
        row(
            ui,
            "Trace last index",
            t.and_then(|t| t.trace_last_index)
                .map_or_else(|| "—".into(), |v| v.to_string()),
        );
        row(
            ui,
            "Ball lost",
            match (
                t.and_then(|t| t.ball_lost_frame),
                t.and_then(|t| t.ball_lost_ts_us),
            ) {
                (Some(f), Some(us)) => format!("frame {f} at {:.1} ms", us as f64 / 1000.0),
                (Some(f), None) => format!("frame {f}"),
                (None, _) => "—".into(),
            },
        );
        if let Some(p) = t.and_then(|t| t.pipeline.as_ref()) {
            let ms = |v: Option<i64>| {
                v.map_or_else(
                    || "—".to_string(),
                    |v| format!("{:+.2} ms", v as f64 / 1000.0),
                )
            };
            row(ui, "GS camera start", ms(p.start_gs_cam));
            row(ui, "Capture began", ms(p.before_capture));
            row(ui, "Capture ended", ms(p.after_capture));
            row(
                ui,
                "Radar processing",
                format!("{} → {}", ms(p.radar_proc_start), ms(p.radar_proc_done)),
            );
            row(ui, "Shot done", ms(p.done_time));
            row(ui, "Results fetched", ms(p.before_fetch));
        }
    });
}

fn quality_section(ui: &mut egui::Ui, details: &ShotDetails, _clip_fps: Option<u32>) {
    let grid = egui::Grid::new("details_quality")
        .num_columns(2)
        .spacing([16.0, 4.0]);
    grid.show(ui, |ui| {
        let q = details.quality.as_ref();
        row(
            ui,
            "Ball detections",
            q.map_or_else(
                || "—".into(),
                |q| {
                    if q.gs_detections.is_empty() {
                        "—".into()
                    } else {
                        q.gs_detections.len().to_string()
                    }
                },
            ),
        );
        let e = q.and_then(|q| q.exposure.as_ref());
        row(
            ui,
            "GS exposure / gain",
            match (
                e.and_then(|e| e.gs_exposure_manual),
                e.and_then(|e| e.gs_gain_manual),
            ) {
                (Some(x), Some(g)) => format!("{x} / {g}"),
                _ => "—".into(),
            },
        );
        row(
            ui,
            "RS exposure / gain",
            match (e.and_then(|e| e.rs_exposure_s), e.and_then(|e| e.rs_gain)) {
                (Some(x), Some(g)) => format!("{:.1} ms / {g:.1}", x * 1000.0),
                _ => "—".into(),
            },
        );
        row(
            ui,
            "Club observations",
            opt_f32(q.and_then(|q| q.club_data_num_gs_obs), |v| {
                format!("{v:.0}")
            }),
        );
        row(
            ui,
            "Club fit error",
            opt_f32(q.and_then(|q| q.club_data_proj_error), |v| {
                format!("{v:.3}")
            }),
        );
        let temp = |v: Option<f32>| opt_f32(v, |v| format!("{v:.1} °C"));
        row(ui, "Battery temp", temp(q.and_then(|q| q.battery_temp_c)));
        row(ui, "CPU temp", temp(q.and_then(|q| q.cpu_temp_c)));
        row(ui, "NPU temp", temp(q.and_then(|q| q.npu_temp_c)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record's detections become an overlay that keeps each one on
    /// its own frame: [`impact_overlay::draw_tile`] filters its trail by
    /// the frame field, and a zeroed field would draw the whole trail at
    /// every playhead — the bug this pins.
    #[test]
    fn the_overlay_keeps_each_detection_on_its_own_frame() {
        use crate::shot_details::{DetailsBallDetection, DetailsClubDetection, DetailsQuality};
        let d = ShotDetails {
            quality: Some(DetailsQuality {
                gs_detections: vec![
                    DetailsBallDetection {
                        frame: 3,
                        x: 300.0,
                        y: 240.0,
                        r: 6.0,
                    },
                    DetailsBallDetection {
                        frame: 9,
                        x: 320.0,
                        y: 250.0,
                        r: 5.0,
                    },
                ],
                club_detections: vec![DetailsClubDetection {
                    frame: 4,
                    time_s: -0.01,
                    head_x: Some(310.0),
                    head_y: Some(245.0),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let o = overlay_from(&d).expect("an overlay");
        let frames: Vec<u32> = o.frames.iter().map(|f| f.frame).collect();
        assert_eq!(frames, vec![3, 4, 9]);
        let [u, v] = impact_overlay::logical_to_video(300.0, 240.0);
        let f3 = o.frames.iter().find(|f| f.frame == 3).unwrap();
        assert_eq!(f3.ball, Some(BallDot { u, v, r: 6.0 }));
        let f4 = o.frames.iter().find(|f| f.frame == 4).unwrap();
        assert!(f4.club.as_ref().unwrap().head.is_some());
        let f9 = o.frames.iter().find(|f| f.frame == 9).unwrap();
        assert!(f9.ball.is_some() && f9.club.is_none());
    }
}
