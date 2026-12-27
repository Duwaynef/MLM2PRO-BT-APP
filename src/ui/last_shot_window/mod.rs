//! The **Last Shot** window: the newest shot's numbers big enough to read
//! from the hitting position, own vector drawings of what the launch
//! monitor measured, and the shot's videos looping as the Settings ask.
//!
//! It is a window of its own (not part of the Home page): opened by the
//! "Open at Start" setting or from the Home Last Shot panel. A new shot
//! replaces what it shows at once; the videos follow when they are ready.
//! Only measured values are shown or drawn — nothing is estimated, and a
//! value the unit did not measure gets no tile, no line and no label. The
//! one exception is opt-in: `Video.LastShotFlightLine` (the Customize
//! checkbox and the phone page's row, default off) draws the ball flight line
//! in the drawings — the unit's measured path when the shot carries one, its
//! estimate otherwise; the setting's text is where the estimate is said,
//! never the drawing.
//!
//! What it shows and how is the user's: the Customize panel picks the
//! values, their order and size, the arrangement of the three areas and the
//! divider ratios ([`crate::settings::LastShotLayout`]); the panel is the
//! preview, so every change shows at once.
pub(crate) mod areas;
pub(crate) mod cards;
pub(crate) mod customize;
pub(crate) mod drawings;
pub(crate) mod layout;
pub(crate) mod optimizer;

use crate::settings::{LastShotArea, ReplayLayout, VideoSettings};
use crate::shot_store::StoredShot;
use crate::state::{SharedContext, UiState};
use crate::ui::replay_player::ReplayPlayer;
use crate::ui::theme;
use crate::ui::window_place::WindowMemory;
use eframe::egui;
use std::time::Instant;

#[cfg(test)]
thread_local! {
    /// The resolved arrangement of the last render_body call, for UI tests.
    static LAST_RESOLVED_ARRANGEMENT: std::cell::Cell<Option<crate::settings::LastShotArrangement>> =
        const { std::cell::Cell::new(None) };
    /// cfg(test): the drawn areas of the last render_body, slot and rect.
    static LAST_AREA_RECTS: std::cell::RefCell<Vec<(usize, egui::Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// cfg(test): the optimizer's rect when the last render_body drew it.
    static LAST_OPTIMIZER_RECT: std::cell::Cell<Option<egui::Rect>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub fn last_resolved_arrangement() -> Option<crate::settings::LastShotArrangement> {
    LAST_RESOLVED_ARRANGEMENT.get()
}

#[cfg(test)]
pub fn last_area_rects() -> Vec<(usize, egui::Rect)> {
    LAST_AREA_RECTS.with(|r| r.borrow().clone())
}

#[cfg(test)]
pub fn last_optimizer_rect() -> Option<egui::Rect> {
    LAST_OPTIMIZER_RECT.get()
}

#[cfg(test)]
pub fn last_thumb_rects() -> Vec<(crate::settings::LastShotArrangement, egui::Rect)> {
    customize::last_thumb_rects()
}

/// Everything the Last Shot window owns. Held by `AppShell`, never cloned.
pub struct LastShotWindowState {
    player: ReplayPlayer,
    /// Id of the shot the player is set up for.
    shown: Option<String>,
    /// Shot id the user browsed to with Previous/Next; `None` follows newest.
    picked: Option<String>,
    /// Newest shot id last seen while at the newest (or after clicking Latest),
    /// used to show a "New shot" cue when a newer shot arrives during browsing.
    latest_seen: Option<String>,
    /// Plays left after the one running; `None` is endless. Reset for every
    /// new shot (the first play is one of the setting's plays).
    plays_left: Option<u8>,
    /// When the videos the setting wants are still on their way: nothing moves
    /// until they are there or the wait runs out, then what there is plays.
    wait_since: Option<Instant>,
    /// Whether the window asked for full screen (the button toggles it).
    fullscreen: bool,
    /// Whether the Customize panel is open. Not saved: it is a tool, not a
    /// preference.
    pub customize: bool,
    /// The value row a reorder drag holds, across frames.
    reorder: Option<usize>,
    /// The divider ratios a drag holds, across frames; written on release.
    pending_splits: Option<[f32; 2]>,
    /// Which numbers the optimizer area compares: this shot, or the average
    /// of the session's last shots with the same club. Not saved.
    optimizer_mode: optimizer::Mode,
    /// Cached viewport title so we don't format every frame.
    title: String,
}

impl LastShotWindowState {
    /// Test hook: the video tile rectangles of the last window draw and the
    /// painted "No video" label rectangles (each with its tile's index), so
    /// the fit test can check both sit wholly inside the window and every
    /// label inside its own tile.
    #[cfg(test)]
    pub fn video_tiles_for_tests(&self) -> (Vec<egui::Rect>, Vec<(usize, egui::Rect)>) {
        self.player.tiles_and_labels_for_tests()
    }

    /// Test hook: browse `id` with a newer shot the player has not shown,
    /// the state the "New shot" pill reads.
    #[cfg(test)]
    pub fn browse_with_unseen_newer_for_test(&mut self, id: &str) {
        self.picked = Some(id.to_string());
        self.latest_seen = Some(id.to_string());
    }
}

/// The window title before the first shot arrives.
const DEFAULT_TITLE: &str = "MLM2PRO — Last Shot";

impl LastShotWindowState {
    pub fn new() -> Self {
        Self {
            player: ReplayPlayer::default(),
            shown: None,
            picked: None,
            latest_seen: None,
            plays_left: None,
            wait_since: None,
            fullscreen: false,
            customize: false,
            reorder: None,
            pending_splits: None,
            optimizer_mode: optimizer::Mode::default(),
            // Until the first shot names itself (see `show_shot`).
            title: DEFAULT_TITLE.to_string(),
        }
    }
}

impl LastShotWindowState {
    /// Stop the videos when the window goes away: the decoders close and the
    /// log says so.
    pub fn stop(&mut self, ctx: &SharedContext) {
        let had = self.shown.take();
        self.picked = None;
        self.latest_seen = None;
        self.player.close();
        if let Some(id) = had {
            ctx.logger
                .info(format!("Last Shot: closed (decoders stopped, {id})"));
        }
    }
}

impl Default for LastShotWindowState {
    fn default() -> Self {
        Self::new()
    }
}

/// The viewport id of the Last Shot window, so the app raises the one it has.
pub fn last_shot_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro-last-shot")
}

pub fn render(
    ctx: &SharedContext,
    state: &mut LastShotWindowState,
    memory: &mut Option<WindowMemory>,
    ui_state: &UiState,
    egui_ctx: &egui::Context,
) -> bool {
    const MIN_SIZE: [f32; 2] = [640.0, 480.0];
    let scale_percent = ui_state
        .settings
        .application_settings
        .clamped_ui_scale_percent();
    let title = state.title.clone();
    let window = memory.get_or_insert_with(|| {
        let saved = ui_state.settings.video.last_shot_window.clone();
        WindowMemory::open(Some(egui_ctx), saved, [1000.0, 700.0], MIN_SIZE)
    });
    let save = |changed: Option<_>| {
        if let Some(geometry) = changed {
            ctx.update_settings(|s| s.video.last_shot_window = geometry);
        }
    };
    let builder = window
        .configure(theme::viewport_builder(), egui_ctx.zoom_factor())
        .with_title(title)
        .with_min_inner_size(MIN_SIZE);
    let id = last_shot_viewport_id();
    let still_open = theme::show_window(egui_ctx, id, builder, scale_percent, |vp_ctx, ui| {
        save(window.track(vp_ctx));
        render_body(ctx, state, ui_state, vp_ctx, ui);
    });
    if !still_open {
        save(window.close());
        *memory = None;
    }
    still_open
}

/// The width the header's fixed pieces take: the nav buttons, the "New shot"
/// pill when it shows, the right-hand buttons and the gaps between them, so
/// the shot label and result can give up exactly that much and the pill
/// always stays fully inside the window. Measured from the same galleys and
/// spacing the widgets use, plus a little slack: an overestimate only
/// ellipsizes the label a few points early.
fn header_reserve(ui: &egui::Ui, browsing: bool, new_shot_arrived: bool, fullscreen: bool) -> f32 {
    let body = egui::TextStyle::Body.resolve(ui.style()).size;
    let text_w = |ui: &egui::Ui, text: &str, size: f32| -> f32 {
        ui.fonts(|f| {
            f.layout_no_wrap(
                text.to_owned(),
                egui::FontId::proportional(size),
                theme::measure_text(),
            )
            .size()
            .x
        })
    };
    let button = |ui: &egui::Ui, text: &str| -> f32 {
        text_w(ui, text, body) + 2.0 * ui.spacing().button_padding.x + 3.0
    };
    // The pill: the badge frame's 9-point side margins, no stroke.
    let pill = |ui: &egui::Ui, text: &str| -> f32 { text_w(ui, text, 14.5) + 18.0 };
    let gap = ui.spacing().item_spacing.x;
    // The space before the nav buttons, then the buttons themselves.
    let mut w = 8.0 + button(ui, "Previous") + button(ui, "Next");
    // Gaps between the row's pieces: pill|label, label|space, space|Previous,
    // Previous|Next, then one per piece the right group follows.
    let mut gaps = 4.0;
    if browsing {
        w += button(ui, "Latest");
        gaps += 1.0;
        if new_shot_arrived {
            w += pill(ui, "New shot");
            gaps += 1.0;
        }
        gaps += 1.0;
    } else {
        gaps += 1.0;
    }
    // The right group: Close, Full Screen / Windowed, Customize, Details.
    w += button(ui, "Close")
        + button(
            ui,
            if fullscreen {
                "Windowed"
            } else {
                "Full Screen"
            },
        )
        + button(ui, "Customize")
        + button(ui, "Details");
    // +3 for the gaps inside the right group, +6 slack.
    w + gap * (gaps + 3.0) + 6.0
}

/// The width the right-hand button group takes: its three buttons and the two
/// gaps between them, from the same galleys the buttons use.
fn header_right_group_width(ui: &egui::Ui, fullscreen_label: &str) -> f32 {
    let body = egui::TextStyle::Body.resolve(ui.style()).size;
    let text_w = |text: &str| -> f32 {
        ui.fonts(|f| {
            f.layout_no_wrap(
                text.to_owned(),
                egui::FontId::proportional(body),
                theme::measure_text(),
            )
            .size()
            .x
        })
    };
    let button = |text: &str| -> f32 { text_w(text) + 2.0 * ui.spacing().button_padding.x + 3.0 };
    button("Close")
        + button(fullscreen_label)
        + button("Customize")
        + button("Details")
        + 3.0 * ui.spacing().item_spacing.x
}

/// Keep the width the right-hand group took, for the next frame's fit check;
/// a change asks for one more frame.
fn remember_right_width(vp_ctx: &egui::Context, key: egui::Id, width: f32) {
    let old = vp_ctx.data(|d| d.get_temp::<f32>(key)).unwrap_or(0.0);
    if (old - width).abs() > 0.5 {
        vp_ctx.data_mut(|d| d.insert_temp(key, width));
        vp_ctx.request_repaint();
    }
}

/// The three buttons at the row's right, in draw order (Close first: it ends
/// up rightmost). Returns their rects so the tests can check the pill's painted
/// text against them.
fn header_right_group(
    ui: &mut egui::Ui,
    state: &mut LastShotWindowState,
    vp_ctx: &egui::Context,
    fullscreen_label: &str,
) -> (Vec<egui::Rect>, bool) {
    let close = ui.button("Close");
    if close.clicked() {
        vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    let (label, hover) = if state.fullscreen {
        ("Windowed", "Leave full screen")
    } else {
        (fullscreen_label, "Show full screen")
    };
    let full = ui.button(label).on_hover_text(hover);
    if full.clicked() {
        state.fullscreen = !state.fullscreen;
        vp_ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(state.fullscreen));
    }
    let customize = ui
        .button("Customize")
        .on_hover_text("Choose the values and the layout");
    if customize.clicked() {
        state.customize = !state.customize;
    }
    let details = ui
        .button("Details")
        .on_hover_text("Show the shot's extra data from the unit's zip");
    (
        vec![close.rect, full.rect, customize.rect, details.rect],
        details.clicked(),
    )
}

fn render_body(
    ctx: &SharedContext,
    state: &mut LastShotWindowState,
    ui_state: &UiState,
    vp_ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    // --- the newest shot, or the older shot the user picked with Prev/Next --
    let Some(newest) = ui_state.shot_store.first() else {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Last Shot").strong().size(16.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
        ui.add_space(16.0);
        ui.weak("No shots yet -- connect and swing!");
        return;
    };
    let current_idx = match state.picked.as_deref() {
        Some(id) => match ui_state.shot_store.iter().position(|s| s.id == id) {
            Some(0) | None => {
                state.picked = None;
                0
            }
            Some(i) => i,
        },
        None => 0,
    };
    let browsing = state.picked.is_some();
    if !browsing {
        state.latest_seen = Some(newest.id.clone());
    }
    let has_prev = current_idx + 1 < ui_state.shot_store.len();
    let has_next = current_idx > 0;
    let new_shot_arrived = browsing && state.latest_seen.as_deref() != Some(newest.id.as_str());
    let shot = &ui_state.shot_store[current_idx];
    let s = &shot.shot;
    // Set up videos and title for whichever shot is shown (newest when not
    // browsing, or the picked older shot while browsing).
    setup_for_new_shot(state, shot, &ui_state.settings.video, &ctx.shots_dir());
    release_wait(state, shot, &ui_state.settings.video, &ctx.shots_dir());

    // --- one slim header line: club chip, shot number, result, nav, buttons --
    let palette = theme::Palette::of(ui.ctx());
    let labels = &ui_state.settings.home_panels;
    let mut title = String::new();
    if labels.show_shot {
        title = format!("Shot {}", s.shot_number);
        if labels.show_date {
            if let Some(at) = chrono::DateTime::from_timestamp(shot.created_at, 0) {
                title = format!("{title} · {}", at.format("%b %d %H:%M"));
            }
        }
    }
    // Measured, not wrapped blindly: a closure widget — the pill's frame, the
    // right-hand group — cannot report its wanted width before it is added, so
    // `horizontal_wrapped` squeezes it into what is left of the row instead of
    // moving it out, and an opaque button then paints over the pill's label.
    // Decide up front, from the same galleys the widgets use, whether the right
    // group fits beside the pill; when it does not, the group takes its own row
    // and the pill keeps its full width on the first.
    let right_label = if state.fullscreen {
        "Windowed"
    } else {
        "Full Screen"
    };
    // The estimate is the floor; the width the group really took last frame
    // (under this theme and scale) raises it, so a button wider than its
    // galley guess can never be painted over the pill.
    let right_key = egui::Id::new("ls_header_right_width");
    let estimate_w = header_right_group_width(ui, right_label);
    let measured_w = vp_ctx.data(|d| d.get_temp::<f32>(right_key)).unwrap_or(0.0);
    let right_w = estimate_w.max(measured_w);
    let mut second_row = false;
    let mut details_clicked = false;
    ui.horizontal(|ui| {
        theme::pill(ui, &s.club, palette.accent);
        // The shot's own label and result are the row's slack: in a narrow
        // window they ellipsize — the result first — so the "New shot" pill
        // and the buttons keep their width and stay inside the window. With
        // neither label shown the block would only waste width, so it is
        // skipped entirely.
        let has_slack = !title.is_empty() || labels.show_result;
        if has_slack {
            let rest = ui.available_width();
            let reserve = header_reserve(ui, browsing, new_shot_arrived, state.fullscreen)
                + (right_w - estimate_w);
            ui.allocate_new_ui(
                egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                    ui.cursor().min,
                    egui::vec2((rest - reserve).max(0.0), ui.available_height()),
                )),
                |ui| {
                    ui.horizontal(|ui| {
                        if !title.is_empty() {
                            ui.add(
                                egui::Label::new(egui::RichText::new(&title).strong()).truncate(),
                            );
                        }
                        if labels.show_result {
                            ui.add(
                                egui::Label::new(egui::RichText::new(&s.result).weak()).truncate(),
                            );
                        }
                    });
                },
            );
        }
        ui.add_space(8.0);
        #[cfg(test)]
        let mut rects = vp_ctx
            .data(|d| d.get_temp::<Vec<egui::Rect>>(egui::Id::new("ls_header_rects")))
            .unwrap_or_default();
        let prev = ui
            .add_enabled(has_prev, egui::Button::new("Previous"))
            .on_hover_text("Show the previous (older) shot");
        if prev.clicked() {
            state.picked = Some(ui_state.shot_store[current_idx + 1].id.clone());
        }
        let next = ui
            .add_enabled(has_next, egui::Button::new("Next"))
            .on_hover_text("Show the next (newer) shot");
        if next.clicked() {
            state.picked = if current_idx == 1 {
                None
            } else {
                Some(ui_state.shot_store[current_idx - 1].id.clone())
            };
        }
        #[cfg(test)]
        rects.extend([prev.rect, next.rect]);
        if browsing {
            let latest = ui
                .button("Latest")
                .on_hover_text("Jump back to the newest shot");
            if latest.clicked() {
                state.picked = None;
                state.latest_seen = Some(newest.id.clone());
            }
            #[cfg(test)]
            rects.push(latest.rect);
            if new_shot_arrived {
                theme::pill(ui, "New shot", palette.accent);
            }
        }
        if ui.available_width() >= right_w {
            #[cfg(test)]
            let mut group_rects = Vec::new();
            let used = ui
                .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (group, details) = header_right_group(ui, state, vp_ctx, right_label);
                    #[cfg(test)]
                    group_rects.extend(group);
                    #[cfg(not(test))]
                    drop(group);
                    details_clicked = details;
                    ui.min_rect().width()
                })
                .inner;
            remember_right_width(vp_ctx, right_key, used);
            #[cfg(test)]
            rects.extend(group_rects);
        } else {
            second_row = true;
        }
        #[cfg(test)]
        vp_ctx.data_mut(|d| d.insert_temp(egui::Id::new("ls_header_rects"), rects));
    });
    if second_row {
        // The group did not fit beside the pill: its own row, right-aligned,
        // so nothing paints over the pill above.
        let used = ui
            .horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (rects, details) = header_right_group(ui, state, vp_ctx, right_label);
                    #[cfg(test)]
                    vp_ctx.data_mut(|d| {
                        let mut old = d
                            .get_temp::<Vec<egui::Rect>>(egui::Id::new("ls_header_rects"))
                            .unwrap_or_default();
                        old.extend(rects);
                        d.insert_temp(egui::Id::new("ls_header_rects"), old);
                    });
                    #[cfg(not(test))]
                    drop(rects);
                    details_clicked = details;
                    ui.min_rect().width()
                })
                .inner
            })
            .inner;
        remember_right_width(vp_ctx, right_key, used);
    }
    // The Details button asks the shell for the shot's details window.
    if details_clicked {
        ctx.update_ui(|ui| ui.details_request = Some(shot.id.clone()));
    }
    ui.separator();
    // Esc closes the Customize panel first, then leaves full screen, and
    // only then closes the window.
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        if state.customize {
            state.customize = false;
        } else if state.fullscreen {
            state.fullscreen = false;
            vp_ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        } else {
            vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    let tiles = crate::ui::shot_metrics::tiles(s);
    let ffmpeg_missing =
        ui_state.settings.video.last_shot_show_videos && state.player.ffmpeg_missing();
    // An area with nothing to show gives its space to the others. The video
    // area holds its space whenever the videos are on — even when this shot
    // has no video, whose frame then reads "No video" — so the layout never
    // shifts when a clip arrives or a video-less shot is shown.
    let video_present = video_area_present(ui_state.settings.video.last_shot_show_videos);
    // The pictures the shot holds: the layout's drawings minimum scales with
    // this count, so no picture is squeezed below a usable size.
    let drawings_count = drawings::drawing_count(s);

    let body_rect = ui.available_rect_before_wrap();
    let layout = ui_state.settings.video.last_shot_layout.clone();
    let splits = state.pending_splits.unwrap_or(layout.splits);
    let (main_rect, panel_rect) = if state.customize {
        // The panel keeps its width, but the areas beside it stay usable: in
        // a window narrower than the panel plus a workable strip the panel
        // takes what it can and the areas keep at least a strip, so neither
        // rect ever turns negative or empty — a degenerate rect here is what
        // left the window painting nothing at all.
        let panel_x = (body_rect.max.x - customize::PANEL_W).max(body_rect.min.x + 150.0);
        let panel_rect =
            egui::Rect::from_min_max(egui::pos2(panel_x, body_rect.min.y), body_rect.max);
        let main_right = (panel_rect.min.x - 12.0).max(body_rect.min.x + 60.0);
        let main_rect =
            egui::Rect::from_min_max(body_rect.min, egui::pos2(main_right, body_rect.max.y));
        (main_rect, Some(panel_rect))
    } else {
        (body_rect, None)
    };

    // --- the areas, in their slots ---
    // The optimizer area shows whenever the user placed it in the Customize
    // layout, regardless of the legacy `optimizer_enabled` setting.
    let optimizer_present = layout.places.contains(&LastShotArea::Optimizer);
    let resolved = layout::resolve(
        main_rect,
        &layout,
        video_present,
        drawings_count,
        optimizer_present,
        splits,
    );
    #[cfg(test)]
    LAST_RESOLVED_ARRANGEMENT.set(Some(resolved.arrangement));
    #[cfg(test)]
    LAST_AREA_RECTS.with(|r| r.borrow_mut().clear());
    #[cfg(test)]
    LAST_OPTIMIZER_RECT.set(None);
    // Every non-Auto arrangement now places all present slots (including the
    // optimizer in slot 3) without switching arrangements or dropping cards.
    // Only show the notice if a degenerate window left the optimizer unplaced
    // in a slot the arrangement shows: a place beyond the slot count is parked
    // on purpose, not out of room.
    let opt_slot = layout
        .places
        .iter()
        .position(|p| *p == LastShotArea::Optimizer);
    let no_room = optimizer_present
        && opt_slot.is_some_and(|slot| slot < layout::slot_count(resolved.arrangement))
        && !opt_slot.is_some_and(|slot| resolved.slots[slot].is_some());
    for slot in 0..4 {
        // A rect that is not finite and positive is skipped, never drawn:
        // such a rect fails the paint backend's call and takes the whole
        // window down with it (a black window, not a broken area).
        let Some(rect) = resolved.slots[slot].filter(|r| r.is_finite() && r.is_positive()) else {
            continue;
        };
        let area = layout.places[slot];
        #[cfg(test)]
        LAST_AREA_RECTS.with(|r| r.borrow_mut().push((slot, rect)));
        if matches!(area, LastShotArea::Optimizer) {
            #[cfg(test)]
            LAST_OPTIMIZER_RECT.set(Some(rect));
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        match area {
            LastShotArea::Values => {
                if tiles.is_empty() {
                    child.add_space(8.0);
                    child.weak("No measured values for this shot.");
                    if ffmpeg_missing {
                        child.add_space(6.0);
                        crate::ui::ffmpeg_notice::show(&mut child);
                    }
                } else {
                    cards::render(&mut child, &layout, &tiles);
                }
            }
            LastShotArea::Drawings => {
                if drawings_count > 0 {
                    drawings::render_area(
                        &mut child,
                        s,
                        rect,
                        ui_state.settings.video.last_shot_flight_line,
                    );
                }
            }
            LastShotArea::Optimizer => {
                optimizer::render_area(&mut child, ui_state, shot, &mut state.optimizer_mode);
            }
            LastShotArea::DistributionGrid => {
                areas::distribution(&mut child, ui_state, Some(shot.id.as_str()), rect);
            }
            LastShotArea::BigStats => areas::big_stats(
                &mut child,
                Some(s),
                rect,
                &layout,
                ui_state.settings.home_panels.auto_hide_empty,
            ),
            LastShotArea::Video => {
                if video_present && !ffmpeg_missing {
                    // Automatic, as everywhere else: the packer picks the
                    // orientation by the real clip aspects and the area's
                    // shape, so two 16:9 clips in a tall slot come out larger
                    // stacked than the old width-vs-height guess made them.
                    state.player.preload = ui_state.settings.video.preload_mode;
                    state.player.lossless = ui_state.settings.video.lossless_compression;
                    show_videos_here(ctx, state, &mut child, &rect, shot, ReplayLayout::Automatic);
                } else if ffmpeg_missing && video_present {
                    crate::ui::ffmpeg_notice::show(&mut child);
                }
            }
        }
    }
    // The one-line notice when the optimizer is on but this window has no
    // room for it: the strip the areas above gave back.
    if no_room {
        let strip = egui::Rect::from_min_max(
            egui::pos2(main_rect.min.x, main_rect.max.y - 20.0),
            egui::pos2(main_rect.max.x, main_rect.max.y),
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(strip));
        child.horizontal(|ui| {
            ui.add_space(4.0);
            ui.weak(
                egui::RichText::new("Make the Last Shot window larger to show the Shot Optimizer.")
                    .size(12.0),
            );
        });
    }
    // --- the dividers between the areas: drag them, the ratio is written on
    // release ---
    areas::dividers(
        ui,
        &resolved,
        main_rect,
        egui::Id::new("ls_divider"),
        &mut state.pending_splits,
        resolved.splits,
        |held| ctx.update_settings(|s| s.video.last_shot_layout.splits = held),
    );
    // --- the Customize panel, beside the areas, its own preview ---
    if let Some(panel_rect) = panel_rect {
        // An opaque fill: the panel sits beside the areas, and nothing
        // behind it may show through — the areas are the preview, never a
        // layer on top of it.
        let frame = egui::Frame::new()
            .fill(ui.style().visuals.panel_fill)
            .inner_margin(egui::Margin::same(6));
        let mut panel_child = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect));
        let mut close = false;
        frame.show(&mut panel_child, |ui| {
            close = customize::panel(
                ui,
                ctx,
                &layout,
                &mut state.reorder,
                resolved.arrangement,
                customize::Target::LastShotWindow,
            );
        });
        if close {
            state.customize = false;
        }
    }
}

/// Whether the Last Shot window holds the video area's space: whenever the
/// videos are on — the shot may have no video at all, or one that will never
/// come, and the area is held either way, its frame reading "No video" — so
/// the layout never reflows when a clip arrives or a video-less shot is
/// shown. With the videos off the area gives its space to the others, as it
/// always has.
fn video_area_present(show_videos: bool) -> bool {
    show_videos
}

/// The shot's videos in `rect`, looping as the settings ask.
fn show_videos_here(
    ctx: &SharedContext,
    state: &mut LastShotWindowState,
    ui: &mut egui::Ui,
    rect: &egui::Rect,
    shot: &StoredShot,
    layout: ReplayLayout,
) {
    if rect.height() < 60.0 {
        return;
    }
    let shots_dir = ctx.shots_dir();
    state
        .player
        .set_overlays(ctx.get_settings().video.overlay_toggles());
    state.player.show_bare(
        ui, *rect, shot, &shots_dir, layout,
        // The held space reads as video space: a soft frame while a pane
        // has no picture, and "No video" in every pane when the shot has
        // none at all — the same rectangles loading and loaded lay. No
        // label above any pane: the picture gets the whole space.
        true,
    );
    // Loop: the setting's plays, endless when it says 0.
    if state.player.has_ended() && loop_again(&mut state.plays_left) {
        state.player.restart_from_zero(shot, &shots_dir);
    }
}

/// Set the player up for `shot` when it is a new one: the angle follows the
/// setting also while the window stays on one shot, the new shot starts its
/// videos by itself — once the videos the setting wants are there, or the
/// wait runs out — and its plays start over.
fn setup_for_new_shot(
    state: &mut LastShotWindowState,
    shot: &StoredShot,
    settings: &VideoSettings,
    shots_dir: &std::path::Path,
) {
    state.player.prefer(settings.last_shot_video, shot);
    if state.shown.as_deref() == Some(shot.id.as_str()) {
        return;
    }
    // The window opens on its first shot and follows the newest one while
    // it stays open: both endings are logged, with the shot's id.
    match state.shown.as_deref() {
        Some(was) => {
            crate::crash::log_info(&format!("Last Shot: switched to {} (was {})", shot.id, was))
        }
        None => crate::crash::log_info(&format!("Last Shot: opening {}", shot.id)),
    }
    state.shown = Some(shot.id.clone());
    state.title = format!("MLM2PRO — Last Shot · {}", shot.id);
    state.player.configure_for_shot(shot);
    // 0 plays means endless; otherwise the first play is one of them.
    state.plays_left = if settings.last_shot_loops == 0 {
        None
    } else {
        Some(settings.last_shot_loops - 1)
    };
    // Wait for Both Videos counts here too: nothing moves until the wanted
    // videos are there, and the wait is the prompt path's, to the letter.
    if settings.last_shot_show_videos
        && !crate::ui::has_wanted_videos(
            shot,
            settings.last_shot_video,
            settings.replay_wait_for_both,
            Some(shots_dir),
        )
    {
        state.wait_since = Some(Instant::now());
        return;
    }
    state.wait_since = None;
    if settings.last_shot_show_videos {
        state.player.autoplay();
    }
}

/// The waited-for videos are here, or the wait is over: start the shot, with
/// what there is once the wait ran out.
fn release_wait(
    state: &mut LastShotWindowState,
    shot: &StoredShot,
    settings: &VideoSettings,
    shots_dir: &std::path::Path,
) {
    let Some(since) = state.wait_since else {
        return;
    };
    let ready = crate::ui::has_wanted_videos(
        shot,
        settings.last_shot_video,
        settings.replay_wait_for_both,
        Some(shots_dir),
    );
    if ready || since.elapsed() >= crate::ui::video_wait() {
        state.wait_since = None;
        state.player.autoplay();
    }
}

/// Whether the videos play again after one ended: endless while `plays_left`
/// is `None`, otherwise it counts the plays left after the running one.
fn loop_again(plays_left: &mut Option<u8>) -> bool {
    match plays_left {
        None => true,
        Some(0) => false,
        Some(left) => {
            *left -= 1;
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Before the first shot the window still carries a name, never an
    /// empty title.
    #[test]
    fn the_last_shot_window_has_a_title_before_the_first_shot() {
        let state = LastShotWindowState::new();
        assert_eq!(state.title, DEFAULT_TITLE);
        assert!(!state.title.is_empty());
    }

    /// A shot whose wanted second clip is still on its way: nothing moves in
    /// the window until it is there, and then the shot starts with both —
    /// Wait for Both Videos counts here too, to the letter.
    #[test]
    fn the_last_shot_window_waits_for_both_before_moving() {
        let guard = crate::testdirs::TempDirGuard::new("last-shot-wait");
        let dir = guard.path().to_path_buf();
        let shot_dir = dir.join("shot-1");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut shot = StoredShot::new(
            "shot-1".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        shot.angle1 = Some("angle_1.mp4".into());
        let settings = VideoSettings {
            replay_wait_for_both: true,
            ..VideoSettings::default()
        };
        let mut state = LastShotWindowState::new();
        setup_for_new_shot(&mut state, &shot, &settings, &dir);
        assert!(
            state.wait_since.is_some(),
            "the second clip is still on its way"
        );
        assert!(!state.player.needs_repaint(), "nothing moves yet");
        std::fs::write(shot_dir.join("angle_2.mp4"), b"clip").unwrap();
        shot.angle2 = Some("angle_2.mp4".into());
        release_wait(&mut state, &shot, &settings, &dir);
        assert!(state.wait_since.is_none());
        assert!(state.player.needs_repaint(), "both start together");
    }

    /// A single video choice waits for that video even with Wait for Both off:
    /// the window shows its no-video state, never the other clip, until the
    /// picked one is there or the wait runs out.
    /// The Last Shot window logs what it does with a shot, with the shot's
    /// id: opening on its first shot, switching when a newer one arrives,
    /// and closing when the window goes away.
    #[test]
    fn the_last_shot_window_logs_opening_switching_and_closing() {
        let _capture = crate::crash::capture_logs_for_tests();
        let mut state = LastShotWindowState::new();
        // No videos to show: the setup only lays the shot out, so the test
        // starts no decoder.
        let settings = VideoSettings {
            last_shot_show_videos: false,
            ..VideoSettings::default()
        };
        let dir = std::path::Path::new("/tmp");
        let first = StoredShot::new(
            "last-shot-log-one".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        let second = StoredShot::new(
            "last-shot-log-two".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        setup_for_new_shot(&mut state, &first, &settings, dir);
        setup_for_new_shot(&mut state, &second, &settings, dir);
        // The same shot again changes nothing.
        setup_for_new_shot(&mut state, &second, &settings, dir);
        let lines = crate::crash::captured_lines();
        assert!(
            lines
                .iter()
                .any(|line| line == "Last Shot: opening last-shot-log-one"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line
                    == "Last Shot: switched to last-shot-log-two (was last-shot-log-one)"),
            "{lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains("last-shot-log-two"))
                .count(),
            1,
            "a repeated shot is not logged again: {lines:?}"
        );

        // Closing goes through the app logger, with the shot's id.
        let temp_guard = crate::testdirs::TempDirGuard::new("last-shot-log");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = crate::state::SharedContext::new_in_dir(temp_guard.path().to_path_buf(), tx);
        state.stop(&ctx);
        let logged = ctx.logger.snapshot_arc().to_string();
        assert!(
            logged.contains("Last Shot: closed (decoders stopped, last-shot-log-two)"),
            "{logged}"
        );
    }

    #[test]
    fn the_last_shot_single_choice_waits_for_its_own_video() {
        let guard = crate::testdirs::TempDirGuard::new("last-shot-single");
        let dir = guard.path().to_path_buf();
        let shot_dir = dir.join("shot-1");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut shot = StoredShot::new(
            "shot-1".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        shot.angle1 = Some("angle_1.mp4".into());
        let settings = VideoSettings {
            last_shot_video: crate::ui::replay_player::ReplayAngle::Angle2,
            replay_wait_for_both: false,
            ..VideoSettings::default()
        };
        let mut state = LastShotWindowState::new();
        setup_for_new_shot(&mut state, &shot, &settings, &dir);
        assert!(state.wait_since.is_some(), "its video is not there yet");
        assert!(!state.player.needs_repaint(), "nothing moves, no stand-in");
    }

    /// The wait is the prompt path's: once it runs out the shot plays with
    /// what there is, and never waits for a clip that will not come.
    #[test]
    fn the_last_shot_wait_gives_up_and_plays_what_there_is() {
        let _wait = crate::ui::shorten_video_wait_for_tests(std::time::Duration::from_millis(10));
        let guard = crate::testdirs::TempDirGuard::new("last-shot-give-up");
        let dir = guard.path().to_path_buf();
        let shot_dir = dir.join("shot-1");
        std::fs::create_dir_all(&shot_dir).unwrap();
        std::fs::write(shot_dir.join("angle_1.mp4"), b"clip").unwrap();
        let mut shot = StoredShot::new(
            "shot-1".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        shot.angle1 = Some("angle_1.mp4".into());
        let settings = VideoSettings {
            replay_wait_for_both: true,
            ..VideoSettings::default()
        };
        let mut state = LastShotWindowState::new();
        setup_for_new_shot(&mut state, &shot, &settings, &dir);
        std::thread::sleep(std::time::Duration::from_millis(40));
        release_wait(&mut state, &shot, &settings, &dir);
        assert!(state.wait_since.is_none(), "the wait ran out");
        assert!(state.player.needs_repaint(), "what there is plays");
    }

    /// 0 is endless; N plays leave N-1 after the running one; the default is
    /// one play, which leaves none.
    #[test]
    fn the_first_play_is_one_of_the_setting_s_plays() {
        let mut endless = None;
        assert!(loop_again(&mut endless), "endless loops");
        assert!(loop_again(&mut endless), "and keeps going");
        let next = StoredShot::new(
            "shot-10".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        let mut saved_endless = LastShotWindowState::new();
        setup_for_new_shot(
            &mut saved_endless,
            &next,
            &VideoSettings {
                last_shot_loops: 0,
                ..VideoSettings::default()
            },
            std::path::Path::new("/no-shots-here"),
        );
        assert_eq!(saved_endless.plays_left, None, "a saved 0 stays endless");
        let mut state = LastShotWindowState::new();
        setup_for_new_shot(
            &mut state,
            &next,
            &VideoSettings::default(),
            std::path::Path::new("/no-shots-here"),
        );
        assert_eq!(state.plays_left, Some(0), "the default is one play");
        assert_eq!(state.shown.as_deref(), Some("shot-10"));
    }

    /// The "New shot" pill stays fully inside the window and unoverlapped at
    /// the small sizes: the shot label and result give up their width first,
    /// and a window too narrow for the fixed pieces wraps the right-hand
    /// buttons instead of pushing the pill off the edge.
    #[test]
    fn the_header_keeps_the_new_shot_pill_inside_the_window() {
        // Both label configurations the window runs with: the shot label and
        // result shown, and the real app's settings with neither shown.
        for (w, h) in (640..=1300).step_by(20).map(|w| (w as f32, 640.0)) {
            for (show_shot, show_result, club) in [
                (true, true, "7I"),
                (false, false, "3 Wood"),
                (true, true, "Driver"),
            ] {
                let guard = crate::testdirs::TempDirGuard::new("lastshot-pill-header");
                let dir = guard.path().to_path_buf();
                std::fs::create_dir_all(&dir).unwrap();
                let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                let ctx = SharedContext::new_in_dir(dir.clone(), tx);
                ctx.update_settings(|s| {
                    s.video.auto_load_shot_history = true;
                    s.home_panels.show_shot = show_shot;
                    s.home_panels.show_result = show_result;
                    s.home_panels.show_date = club == "Driver";
                });
                for (id, number, result) in [("pill-new", 2, "Good"), ("pill-old", 1, "Short")] {
                    let at = std::time::UNIX_EPOCH
                        + std::time::Duration::from_secs(1_700_000_000 + number);
                    let shot = crate::measurement::ShotRecord {
                        shot_number: number as i32,
                        result: result.into(),
                        club: club.into(),
                        ball_speed: 148.0,
                        ..Default::default()
                    };
                    crate::shot_store::save_shot(
                        &ctx.shots_dir(),
                        &crate::shot_store::StoredShot::new(id.into(), at, shot),
                    )
                    .unwrap();
                }
                ctx.load_shot_store();
                let ids: Vec<String> = ctx
                    .snapshot()
                    .shot_store
                    .iter()
                    .map(|s| s.id.clone())
                    .collect();
                assert_eq!(ids.len(), 2);
                let ui_state = ctx.snapshot();
                let mut state = LastShotWindowState::new();
                // Browse the older shot with a newer one unseen: the pill shows.
                state.browse_with_unseen_newer_for_test(&ids[1]);

                let egui_ctx = egui::Context::default();
                crate::ui::theme::install_fonts(&egui_ctx);
                // The real window runs under the app's theme: its button
                // padding, text sizes and spacing are what make the row tight.
                let key = crate::ui::theme::theme_key(&ctx.get_settings().application_settings);
                crate::ui::theme::apply(&egui_ctx, key);
                let mut texts = Vec::new();
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(w, h),
                    )),
                    ..Default::default()
                };
                // Three frames: the header remembers the width its right-hand
                // group took and uses it from the next frame on.
                let mut output = egui::FullOutput::default();
                for _ in 0..3 {
                    output = egui_ctx.run(input.clone(), |run_ctx| {
                        egui::CentralPanel::default().show(run_ctx, |ui| {
                            render_body(&ctx, &mut state, &ui_state, run_ctx, ui);
                        });
                    });
                }
                let mut collect = |shapes: &[egui::epaint::ClippedShape]| {
                    for cs in shapes {
                        match &cs.shape {
                            egui::Shape::Text(t) => {
                                texts.push((t.galley.text().to_string(), t.visual_bounding_rect()));
                            }
                            egui::Shape::Vec(vs) => {
                                for s in vs {
                                    if let egui::Shape::Text(t) = s {
                                        texts.push((
                                            t.galley.text().to_string(),
                                            t.visual_bounding_rect(),
                                        ));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                };
                collect(&output.shapes);
                let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
                let pill = texts
                    .iter()
                    .find(|(t, _)| t == "New shot")
                    .unwrap_or_else(|| panic!("{w}x{h} labels={show_shot}: the pill is drawn"))
                    .1
                    // The pill's own frame: the badge's 9-point side margins
                    // and a little height around the text.
                    .expand2(egui::vec2(9.0, 2.0));
                assert!(
                    window.contains_rect(pill),
                    "{w}x{h} labels={show_shot}: the pill {pill:?} leaves the window"
                );
                for (text, rect) in texts.iter().filter(|(t, _)| t != "New shot") {
                    assert!(
                        !pill.intersects(*rect),
                        "{w}x{h} labels={show_shot}: the pill overlaps {text:?}"
                    );
                }
                // The painted text must also stay clear of the other widgets:
                // an opaque button drawn over it hides it even while its rect
                // stays inside the window. The header records the rects of the
                // nav buttons and the right-hand group for exactly this check.
                let rects = egui_ctx
                    .data(|d| d.get_temp::<Vec<egui::Rect>>(egui::Id::new("ls_header_rects")))
                    .unwrap_or_default();
                assert!(!rects.is_empty(), "{w}x{h}: the header recorded no rects");
                for rect in &rects {
                    assert!(
                        !pill.intersects(*rect),
                        "{w}x{h} labels={show_shot}: the pill {pill:?} is painted under a header widget {rect:?}"
                    );
                }
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    /// A new shot is the one the player has not shown yet.
    #[test]
    fn a_new_shot_is_the_one_the_player_has_not_shown() {
        let mut state = LastShotWindowState::new();
        let first = StoredShot::new(
            "shot-1".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        setup_for_new_shot(
            &mut state,
            &first,
            &VideoSettings::default(),
            std::path::Path::new("/no-shots-here"),
        );
        assert_eq!(state.shown.as_deref(), Some("shot-1"));
        // The same shot again changes nothing.
        let before = state.shown.clone();
        setup_for_new_shot(
            &mut state,
            &first,
            &VideoSettings::default(),
            std::path::Path::new("/no-shots-here"),
        );
        assert_eq!(state.shown, before);
        let second = StoredShot::new(
            "shot-2".into(),
            std::time::UNIX_EPOCH,
            crate::measurement::ShotRecord::default(),
        );
        setup_for_new_shot(
            &mut state,
            &second,
            &VideoSettings::default(),
            std::path::Path::new("/no-shots-here"),
        );
        assert_eq!(state.shown.as_deref(), Some("shot-2"));
    }

    /// The video area is held from the first frame whenever the videos are
    /// on — a shot with no video at all keeps its space, the frame reading
    /// "No video" — so the layout never reflows when a clip arrives; with
    /// the setting off the space is given back to the others.
    #[test]
    fn the_video_area_is_reserved_from_the_start() {
        // On: always held, whatever the shot's video state is.
        assert!(video_area_present(true));
        // The setting off: the space goes to the other areas.
        assert!(!video_area_present(false));
    }
}
