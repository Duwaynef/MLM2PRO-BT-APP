//! Browser for the stored shot clips: pick a shot, play it in a
//! [`ReplayPlayer`]. Embedded by windows of launch monitors that record video.

use crate::shot_store::StoredShot;
use crate::state::UiState;
use crate::ui::ffmpeg_notice;
use crate::ui::replay_player::{ReplayAngle, ReplayPlayer};
use eframe::egui;
use std::path::Path;

#[derive(Default)]
pub struct ReplayBrowser {
    /// Id of the selected shot.
    shot: Option<String>,
    player: ReplayPlayer,
    /// The shot the Compare control has picked, while comparing.
    compare_with: Option<String>,
    /// The stats band's own state: its Customize popup and its drag, held
    /// here so the host window's top bar and the band share one popup.
    stats_controls: crate::ui::replay_stats::StatsControls,
    /// The top bar's picker chose another shot: the next [`Self::ui`] points
    /// the player at it.
    switch_pending: bool,
    /// The shot whose "Shot details" window the picker's Details button asked
    /// for; the host window takes it and raises the request to the shell.
    details_request: Option<String>,
}

impl ReplayBrowser {
    /// Show shot `id` (the next [`ReplayBrowser::ui`] points the player at it
    /// and plays it from the start); `None`, or an id with no clips, shows
    /// the newest shot with clips.
    pub fn select(&mut self, id: Option<&str>) {
        self.shot = id.map(str::to_string);
        self.switch_pending = true;
    }

    /// Id of the shot the page shows (or will show on the next frame).
    pub fn selected(&self) -> Option<&str> {
        self.shot.as_deref()
    }

    /// Play the shown shot as soon as it is on the screen.
    pub fn autoplay(&mut self) {
        self.player.autoplay();
    }

    /// See [`ReplayPlayer::take_picked`].
    pub fn take_picked(&mut self) -> Option<ReplayAngle> {
        self.player.take_picked()
    }

    /// The shot the picker's Details button asked about, taken once. The
    /// host window turns it into [`UiState::details_request`](crate::state::
    /// UiState::details_request).
    pub fn take_details_request(&mut self) -> Option<String> {
        self.details_request.take()
    }

    /// Whether the page is comparing two shots.
    pub fn comparing(&self) -> bool {
        self.player.comparing()
    }

    /// The host window's top bar controls for this page, left side: the shot
    /// picker with Older / Newer and "n of m", then the "Saved in" link. A
    /// pick is applied by the next [`ReplayBrowser::ui`].
    #[cfg(test)]
    pub fn render_shot_controls(
        &mut self,
        ui: &mut egui::Ui,
        ui_state: &UiState,
        shots_dir: &Path,
    ) {
        self.render_shot_picker(ui, ui_state);
        saved_in_link(ui, shots_dir);
    }

    /// The shot picker with Older / Newer, "n of m" and Details, without the
    /// "Saved in" link: a host whose top bar wraps places the link on its own
    /// ([`ReplayBrowser::render_saved_in`]).
    pub fn render_shot_picker(&mut self, ui: &mut egui::Ui, ui_state: &UiState) {
        let candidates: Vec<&StoredShot> = ui_state
            .shot_store
            .iter()
            .filter(|s| s.video_count() > 0)
            .collect();
        if !candidates.is_empty() {
            let selected = self.shot.as_deref();
            let current = candidates
                .iter()
                .position(|s| Some(s.id.as_str()) == selected)
                .unwrap_or(0);
            let picked = shot_picker(ui, &candidates, current);
            if picked != current {
                self.shot = Some(candidates[picked].id.clone());
                self.switch_pending = true;
            }
            // The shot on screen — the pick, else the newest one the player
            // shows — and its Details button, which asks the host window for
            // the shot's details window.
            let target = self
                .shot
                .as_deref()
                .unwrap_or(candidates[current].id.as_str());
            if ui
                .button("Details")
                .on_hover_text("Show this shot's extra data from the unit's zip")
                .clicked()
            {
                self.details_request = Some(target.to_string());
            }
        }
    }

    /// The "Saved in" link of the top bar.
    pub fn render_saved_in(&mut self, ui: &mut egui::Ui, shots_dir: &Path) {
        saved_in_link(ui, shots_dir);
    }

    /// The playback hamburger menu (video RAM / scrub preload, Lossless) for
    /// the host window's top bar.
    pub fn render_playback_menu(&mut self, ui: &mut egui::Ui) {
        self.player
            .render_playback_menu(ui, "playback_menu_shot_replays");
    }

    /// See [`ReplayPlayer::take_picked_preload`].
    pub fn take_picked_preload(&mut self) -> Option<crate::settings::PreloadMode> {
        self.player.take_picked_preload()
    }

    /// See [`ReplayPlayer::take_picked_lossless`].
    pub fn take_picked_lossless(&mut self) -> Option<bool> {
        self.player.take_picked_lossless()
    }

    /// The stats band's state, for the host window's top-bar controls.
    pub fn stats_controls_mut(&mut self) -> &mut crate::ui::replay_stats::StatsControls {
        &mut self.stats_controls
    }

    pub fn pause(&mut self) {
        self.player.pause();
    }

    pub fn stop(&mut self) {
        self.player.close();
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, ui_state: &UiState, shots_dir: &Path) {
        let candidates: Vec<&StoredShot> = ui_state
            .shot_store
            .iter()
            .filter(|s| s.video_count() > 0)
            .collect();

        if candidates.is_empty() {
            self.shot = None;
            self.player.close();
            ui.add_space(8.0);
            ui.label(egui::RichText::new("No shot replays yet.").strong());
            // Better known before the first shot than after it.
            if self.player.ffmpeg_missing() {
                ui.separator();
                ffmpeg_notice::show(ui);
            }
            return;
        }

        // Default the selection to the newest shot with clips (or re-select if
        // the previous shot was pruned). The decoders start lazily until the user
        // picks a shot or clicks Play / Replay.
        let needs_default = match self.shot.as_deref() {
            None => true,
            Some(selected) => !candidates.iter().any(|s| s.id == selected),
        };
        if needs_default {
            let first = candidates[0];
            self.shot = Some(first.id.clone());
            let preferred = ui_state.settings.video.replay_view;
            self.player.prefer(preferred, first);
            self.player.configure_for_shot(first);
        }
        self.player.preload = ui_state.settings.video.preload_mode;
        self.player.lossless = ui_state.settings.video.lossless_compression;
        let selected = self.shot.as_deref();
        let current = candidates
            .iter()
            .position(|s| Some(s.id.as_str()) == selected);
        let current = current.unwrap_or(0);
        let shot = candidates[current];
        // The top bar's picker chose it (it already set `self.shot`).
        if std::mem::take(&mut self.switch_pending) {
            self.player.configure_for_shot(shot);
            self.player.restart_from_zero(shot, shots_dir);
        }
        // The shot compared against, resolved fresh every frame: a shot
        // that was deleted ends the comparing, as does the Stop button.
        let compare_b = self
            .compare_with
            .as_deref()
            .and_then(|id| ui_state.shot_store.iter().find(|s| s.id == id));
        self.player.set_compare_shot(compare_b);
        if self.compare_with.is_some() && !self.player.comparing() {
            self.compare_with = None;
        }
        self.player
            .set_overlays(ui_state.settings.video.overlay_toggles());
        // The Compare control sits at the right end of the angle row: every
        // saved shot with clips beside the shown one.
        let others: Vec<&StoredShot> = candidates
            .iter()
            .copied()
            .filter(|s| s.id != shot.id)
            .collect();
        let mut compare_with = self.compare_with.clone();
        let mut compare_ui =
            |ui: &mut egui::Ui| match crate::ui::replay_player::render_compare_button(
                ui,
                &others,
                compare_with.as_deref(),
                "compare_menu_shot_replays",
            ) {
                crate::ui::replay_player::ComparePick::Start(id) => compare_with = Some(id),
                crate::ui::replay_player::ComparePick::Stop => compare_with = None,
                crate::ui::replay_player::ComparePick::None => {}
            };
        self.player.show_with(
            ui,
            shot,
            shots_dir,
            "inline_replay",
            &ui_state.settings.video.replay_stats,
            Some(&mut compare_ui),
        );
        self.compare_with = compare_with;
    }
}

/// Which of `shots` (newest first) to show. Returns its index.
fn shot_picker(ui: &mut egui::Ui, shots: &[&StoredShot], current: usize) -> usize {
    let mut picked = current;
    ui.horizontal(|ui| {
        // The row carries the Details button beside it; on a narrow bar the
        // combo gives up what the button takes, so the row never overflows
        // the window's own width.
        // The row carries the Details button beside it; on a narrow bar the
        // combo keeps the shot number only — its button is sized to its
        // text — so the row never pushes past the window's own width. The
        // popup keeps the full label.
        let narrow = ui.available_width() < 700.0;
        let width = if narrow { 105.0 } else { 170.0 };
        let text = if narrow {
            format!("#{}", shots[current].shot.shot_number)
        } else {
            shots[current].label()
        };
        egui::ComboBox::from_id_salt("inline_replay_shot_picker")
            .selected_text(text)
            .width(width)
            .show_ui(ui, |ui| {
                for (i, shot) in shots.iter().enumerate() {
                    let label = ui.selectable_label(i == current, shot.label());
                    if label.on_hover_text(&shot.id).clicked() {
                        picked = i;
                    }
                }
            });
        let older = current + 1 < shots.len();
        if ui.add_enabled(older, egui::Button::new("Older")).clicked() {
            picked = current + 1;
        }
        let newer = current > 0;
        if ui.add_enabled(newer, egui::Button::new("Newer")).clicked() {
            picked = current - 1;
        }
        ui.weak(format!("{} of {}", current + 1, shots.len()));
    });
    picked
}

/// Where shot replay videos are saved: "Saved in" and a folder icon, the
/// location on hover, a click opens the folder.
pub(crate) fn saved_in_link(ui: &mut egui::Ui, shots_dir: &Path) -> egui::Response {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().weak_text_color();
    let galley = ui
        .painter()
        .layout_no_wrap("Saved in".to_string(), font, color);
    let icon_w = 16.0;
    let size = egui::vec2(icon_w + 4.0 + galley.size().x, galley.size().y.max(16.0));
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let color = if resp.hovered() {
        ui.visuals().strong_text_color()
    } else {
        color
    };
    // A small folder: a tab on top of a body, after the text.
    let icon = egui::Rect::from_center_size(
        egui::pos2(rect.max.x - icon_w / 2.0, rect.center().y),
        egui::vec2(icon_w, 11.0),
    );
    let painter = ui.painter();
    painter.rect_filled(
        egui::Rect::from_min_size(icon.min - egui::vec2(0.0, 2.0), egui::vec2(6.0, 3.0)),
        1.0,
        color,
    );
    painter.rect_stroke(
        icon,
        1.5,
        egui::Stroke::new(1.5_f32, color),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        egui::pos2(rect.min.x, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!(
            "Shot videos are saved in {}\nClick to open the folder",
            shots_dir.display()
        ));
    if resp.clicked() {
        let _ = crate::external::open_path(None, shots_dir);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measurement::ShotRecord;
    use crate::shot_store;
    use crate::state::SharedContext;
    use std::time::{Duration, SystemTime};

    fn stored(number: i32, clips: usize) -> StoredShot {
        let record = ShotRecord {
            shot_number: number,
            result: "Good".into(),
            club: "7I".into(),
            smash_factor: 1.38,
            club_speed: 85.0,
            ball_speed: 110.0 + f64::from(number),
            spin_axis: 2.5,
            spin_rate: 6500.0,
            hla: 0.5,
            vla: 18.0,
            back_spin: 6500.0,
            side_spin: 0.0,
            attack_angle: None,
            club_path: None,
            ..Default::default()
        };
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut shot = StoredShot::new(format!("shot-{number}"), at, record);
        shot.angle1 = (clips > 0).then(|| "angle_1.mp4".to_string());
        shot.angle2 = (clips > 1).then(|| "angle_2.mp4".to_string());
        shot
    }

    /// Write the clip files a record lists, so a listed clip is really there.
    fn put_clip_files(shots: &[crate::shot_store::StoredShot], root: &std::path::Path) {
        for shot in shots {
            for name in [&shot.angle1, &shot.angle2].into_iter().flatten() {
                let dir = root.join(&shot.id);
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join(name), b"clip");
            }
        }
    }

    /// The tab has what the window of a single shot has, for every shot.
    #[test]
    fn shots_are_browsed_with_their_numbers() {
        let temp_guard = crate::testdirs::TempDirGuard::new("browser");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = SharedContext::new_in_dir(dir.clone(), tx).snapshot();
        // Newest first; 4 has no video, so it is skipped.
        state.shot_store = vec![stored(4, 0), stored(3, 1), stored(2, 2), stored(1, 2)].into();
        // The band draws every turned-on stat, so the test can look for the
        // shot's own values rather than only the first row's.
        let mut settings = (*state.settings).clone();
        settings.video.replay_stats.size = crate::settings::ReplayStatsSize::Expanded;
        state.settings = std::sync::Arc::new(settings);
        put_clip_files(&state.shot_store, &dir);
        let ctx = egui::Context::default();
        let mut browser = ReplayBrowser::default();
        let draw = |browser: &mut ReplayBrowser, state: &UiState, click: Option<&str>| {
            let mut texts: Vec<(String, egui::Pos2)> = Vec::new();
            for pass in 0..4 {
                let target = click.filter(|_| pass == 1);
                let at = target.map(|label| {
                    let found = texts.iter().find(|(t, _)| t == label);
                    found.unwrap_or_else(|| panic!("no {label}")).1
                });
                let button = |pos, pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                let events = at.map_or(Vec::new(), |at| {
                    vec![
                        egui::Event::PointerMoved(at),
                        button(at, true),
                        button(at, false),
                    ]
                });
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1080.0, 760.0),
                    )),
                    events,
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        // The host's top bar carries the shot controls.
                        browser.render_shot_controls(ui, state, &dir);
                        browser.ui(ui, state, &dir);
                    });
                });
                let shapes = output.shapes.iter();
                texts = shapes
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some((
                            t.galley.text().to_string(),
                            t.visual_bounding_rect().center(),
                        )),
                        _ => None,
                    })
                    .collect();
            }
            texts.into_iter().map(|(t, _)| t).collect::<Vec<_>>()
        };
        let has = |texts: &[String], wanted: &[&str]| {
            for text in wanted {
                assert!(texts.iter().any(|t| t == text), "{text}: {texts:?}");
            }
        };

        let texts = draw(&mut browser, &state, None);
        has(
            &texts,
            &["Ball Speed", "113.0", "Spin Rate", "6500", "1 of 3"],
        );
        has(&texts, &["-1f", "+1f", "Stop", "Both", "0.25×"]);
        assert_eq!(browser.player.angle, ReplayAngle::Angle1);

        // There is a second angle now, so both are shown.
        has(&draw(&mut browser, &state, Some("Older")), &["112.0"]);
        assert_eq!(browser.player.angle, ReplayAngle::SideBySide);
        // The user's own choice is kept.
        draw(&mut browser, &state, Some("Impact Vision"));
        let texts = draw(&mut browser, &state, Some("Older"));
        has(&texts, &["111.0", "3 of 3"]);
        assert_eq!(browser.player.angle, ReplayAngle::Angle2);
        // Nothing older than that.
        has(&draw(&mut browser, &state, Some("Older")), &["111.0"]);
        has(&draw(&mut browser, &state, Some("Newer")), &["112.0"]);

        // One clip only: the Impact Vision choice stays on its own video —
        // the shot does not have it, so the window shows that choice's
        // no-video state instead of the video the user did not pick.
        draw(&mut browser, &state, Some("Impact Vision"));
        draw(&mut browser, &state, Some("Newer"));
        assert_eq!(browser.player.angle, ReplayAngle::Angle2);
        draw(&mut browser, &state, Some("Impact Vision"));
        assert_eq!(browser.player.angle, ReplayAngle::Angle2);

        // The shown shot was deleted.
        state.shot_store = vec![stored(1, 2)].into();
        has(&draw(&mut browser, &state, None), &["111.0", "1 of 1"]);

        // Without FFmpeg: the numbers and how to get it, instead of the controls.
        let notice = "Shot videos need FFmpeg";
        browser.player.set_ffmpeg_missing(true);
        let texts = draw(&mut browser, &state, None);
        has(&texts, &["111.0", notice]);
        assert!(!texts.iter().any(|t| t == "-1f"), "{texts:?}");
        browser.player.set_ffmpeg_missing(false);
        let texts = draw(&mut browser, &state, None);
        has(&texts, &["-1f"]);
        assert!(!texts.iter().any(|t| t == notice), "{texts:?}");
        // Also before there is any shot.
        state.shot_store = Vec::new().into();
        browser.player.set_ffmpeg_missing(true);
        has(
            &draw(&mut browser, &state, None),
            &["No shot replays yet.", notice],
        );
        browser.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The tab in its window's smallest size (less the tabs above it), larger ones
    /// and back: everything stays in the window.
    #[test]
    fn resizing_keeps_everything_in_the_window() {
        let temp_guard = crate::testdirs::TempDirGuard::new("browse-size");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = SharedContext::new_in_dir(dir.clone(), tx).snapshot();
        state.shot_store = vec![stored(2, 2), stored(1, 2)].into();
        put_clip_files(&state.shot_store, &dir);
        let ctx = egui::Context::default();
        let app = &state.settings.application_settings;
        crate::ui::theme::apply(&ctx, crate::ui::theme::theme_key(app));
        let long_path = dir.join("a-rather-long-folder-name".repeat(6));
        let mut browser = ReplayBrowser::default();
        let smallest = egui::vec2(640.0, 508.0);
        for size in [
            egui::vec2(1080.0, 708.0),
            smallest,
            egui::vec2(2560.0, 1300.0),
            egui::vec2(1400.0, smallest.y),
            egui::vec2(smallest.x, 1300.0),
            smallest,
        ] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let mut shapes = Vec::new();
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .show(ctx, |ui| browser.ui(ui, &state, &long_path));
                });
                shapes = output.shapes;
            }
            let mut found = 0;
            for shape in &shapes {
                let egui::Shape::Text(text) = &shape.shape else {
                    continue;
                };
                let (label, rect) = (text.galley.text(), text.visual_bounding_rect());
                // "Result" is the band's first card: the probe for the band
                // staying in the window (the other three are the transport
                // and the video's own labels).
                found += usize::from(["-1f", "Impact Vision", "Result", "0.25×"].contains(&label));
                assert!(
                    !rect.is_positive() || screen.contains_rect(rect),
                    "{label:?} {rect:?} at {size:?}"
                );
            }
            // "Impact Vision" is the segment only: no label text above the
            // video any more.
            assert_eq!(found, 4, "at {size:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The top bar's Compare control: it opens the saved shots with clips
    /// beside the selected one, the pick compares the two — the band shows
    /// both shots' values and their difference, the angle bar names the
    /// sides — and "Stop comparing" returns to the one shot.
    #[test]
    fn the_compare_control_picks_a_second_shot_and_stops() {
        let temp_guard = crate::testdirs::TempDirGuard::new("browser-compare");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = SharedContext::new_in_dir(dir.clone(), tx).snapshot();
        state.shot_store = vec![stored(2, 2), stored(1, 2)].into();
        put_clip_files(&state.shot_store, &dir);
        let ctx = egui::Context::default();
        let app = &state.settings.application_settings;
        crate::ui::theme::apply(&ctx, crate::ui::theme::theme_key(app));
        let mut browser = ReplayBrowser::default();

        // Draws frames of the page with its host's top bar control. The
        // list under the button is an Area whose content reaches the output
        // one frame after it opens, so the clicks land on odd frames: the
        // first on `targets[0]`, the next on `targets[1]`, and so on.
        // Returns the last frame's texts.
        let flow =
            |browser: &mut ReplayBrowser, state: &UiState, targets: &[&str]| -> Vec<String> {
                let mut texts: Vec<(String, egui::Pos2)> = Vec::new();
                for pass in 0..6 {
                    let target = (pass >= 1 && pass % 2 == 1)
                        .then(|| targets.get((pass - 1) / 2).copied())
                        .flatten();
                    let at = target.and_then(|label| {
                        texts
                            .iter()
                            .find(|(t, _)| t.contains(label))
                            .map(|(_, p)| *p)
                    });
                    let button = |pos, pressed| egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    };
                    let events = at.map_or(Vec::new(), |at| {
                        vec![
                            egui::Event::PointerMoved(at),
                            button(at, true),
                            button(at, false),
                        ]
                    });
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1080.0, 760.0),
                        )),
                        events,
                        ..Default::default()
                    };
                    let output = ctx.run(input, |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            browser.ui(ui, state, &dir);
                        });
                    });
                    texts = output
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) => Some((
                                t.galley.text().to_string(),
                                t.visual_bounding_rect().center(),
                            )),
                            _ => None,
                        })
                        .collect();
                }
                texts.into_iter().map(|(t, _)| t).collect()
            };
        let has = |texts: &[String], wanted: &[&str]| {
            for text in wanted {
                assert!(texts.iter().any(|t| t == text), "{text}: {texts:?}");
            }
        };

        // Compare, then the second shot's row in the list.
        let texts = flow(&mut browser, &state, &["Compare", "#1 7I"]);
        assert!(browser.comparing(), "the pick compares the two shots");
        has(&texts, &["Stop comparing", "A #2 7I 112 · B #1 7I 111"]);
        // The band shows both shots' ball speeds and their difference.
        has(&texts, &["112.0", "111.0", "+1.0"]);

        // Stopping returns to the one shot.
        let texts = flow(&mut browser, &state, &["Stop comparing"]);
        assert!(!browser.comparing());
        has(&texts, &["Compare"]);
        assert!(!texts.iter().any(|t| t == "Stop comparing"), "{texts:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The layout of the page and its host's top bar: the shot picker, Older
    /// / Newer and the "Saved in" link are top bar controls; Compare sits on
    /// the angle row; Lossless and the video RAM choice are not on the page
    /// but in the hamburger menu.
    #[test]
    fn the_replay_layout_moves_the_controls_to_the_top_bar_and_menu() {
        let temp_guard = crate::testdirs::TempDirGuard::new("browser-layout");
        let dir = temp_guard.path().to_path_buf();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = SharedContext::new_in_dir(dir.clone(), tx).snapshot();
        state.shot_store = vec![stored(2, 2), stored(1, 2)].into();
        put_clip_files(&state.shot_store, &dir);
        let ctx = egui::Context::default();
        let app = &state.settings.application_settings;
        crate::ui::theme::apply(&ctx, crate::ui::theme::theme_key(app));
        let mut browser = ReplayBrowser::default();
        let run = |browser: &mut ReplayBrowser, menu: bool| {
            let mut out: Vec<String> = Vec::new();
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1080.0, 760.0),
                    )),
                    ..Default::default()
                };
                let texts_of = |shapes: &[egui::epaint::ClippedShape]| -> Vec<String> {
                    shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                            _ => None,
                        })
                        .collect()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        browser.render_shot_controls(ui, &state, &dir);
                        if menu {
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(
                                    egui::Id::new("playback_menu_shot_replays"),
                                    egui::Rect::from_min_size(
                                        egui::pos2(900.0, 10.0),
                                        egui::vec2(34.0, 20.0),
                                    ),
                                )
                            });
                            browser.render_playback_menu(ui);
                        }
                        browser.ui(ui, &state, &dir);
                    });
                });
                out = texts_of(&output.shapes);
            }
            out
        };
        let all = run(&mut browser, false);
        for wanted in [
            "Older",
            "Newer",
            "1 of 2",
            "Saved in",
            "Compare",
            "Shot Vision",
        ] {
            assert!(all.iter().any(|t| t == wanted), "{wanted}: {all:?}");
        }
        for gone in ["Lossless", "Saved in:", "Shot:"] {
            assert!(
                !all.iter().any(|t| t == gone),
                "{gone} is not on the page: {all:?}"
            );
        }
        // The hamburger menu carries them.
        let open = run(&mut browser, true);
        for wanted in ["Lossless", "Video memory (scrub preload)"] {
            assert!(open.iter().any(|t| t == wanted), "{wanted}: {open:?}");
        }
        browser.stop();
    }

    #[test]
    fn inline_replay_resolves_clips_under_shots_dir_not_data_dir() {
        let temp_guard = crate::testdirs::TempDirGuard::new("inline-replay-shots-dir");
        let base = temp_guard.path().join(format!(
            "mlm2pro-inline-replay-shots-dir-{}",
            std::process::id()
        ));
        let shots = shot_store::shots_dir(&base);
        let shot_folder = shot_store::shot_dir(&shots, "shot-0001-1");
        std::fs::create_dir_all(&shot_folder).unwrap();
        let a1 = shot_folder.join("angle_1.mp4");
        let a2 = shot_folder.join("angle_2.mp4");
        std::fs::write(&a1, b"mp4-1").unwrap();
        std::fs::write(&a2, b"mp4-2").unwrap();

        let mut stored = StoredShot::new(
            "shot-0001-1".to_string(),
            SystemTime::UNIX_EPOCH,
            ShotRecord {
                shot_number: 1,
                result: "Good".into(),
                club: "7I".into(),
                smash_factor: 1.35,
                club_speed: 85.0,
                ball_speed: 115.0,
                spin_axis: 0.0,
                spin_rate: 6000.0,
                hla: 0.0,
                vla: 18.0,
                back_spin: 6000.0,
                side_spin: 0.0,
                attack_angle: None,
                club_path: None,
                ..Default::default()
            },
        );
        stored.angle1 = Some("angle_1.mp4".to_string());
        stored.angle2 = Some("angle_2.mp4".to_string());

        // Passing `data_dir` directly fails to find the clips (the old bug).
        assert!(shot_store::shot_video_path(&base, &stored, 1).is_none());
        // Passing `shots_dir` resolves both angles cleanly.
        assert_eq!(shot_store::shot_video_path(&shots, &stored, 1), Some(a1));
        assert_eq!(shot_store::shot_video_path(&shots, &stored, 2), Some(a2));

        let _ = std::fs::remove_dir_all(&base);
    }
}
