//! Per-shot **Replay** window: one persisted shot
//! ([`crate::shot_store::StoredShot`]) in a [`ReplayPlayer`].

use crate::shot_store::StoredShot;
use crate::state::{SharedContext, UiState};
use crate::ui::replay_player::{ReplayAngle, ReplayPlayer};
use crate::ui::theme;
use crate::ui::window_place::WindowMemory;
use eframe::egui;
use std::time::Instant;

/// Everything the standalone replay window owns. Held by `AppShell`, never cloned.
pub struct ShotReplayWindowState {
    /// Id of the persisted shot being replayed.
    pub shot_id: String,
    /// Cached viewport title so we don't format every frame.
    title: String,
    player: ReplayPlayer,
    /// The shot the Compare control has picked, while comparing.
    compare_with: Option<String>,
    /// The stats band's own state: its Customize popup and its drag, held
    /// here so the window's top bar and the band share one popup.
    stats_controls: crate::ui::replay_stats::StatsControls,
    /// When it was asked for, and whether it was drawn since.
    requested: Instant,
    drawn: bool,
}

impl ShotReplayWindowState {
    /// Open the window for one stored shot, with the videos of `view` if it has
    /// them.
    pub fn open(shot: &StoredShot, view: ReplayAngle) -> Self {
        let mut player = ReplayPlayer::new(shot.clip_fps, view);
        player.prefer(view, shot);
        Self {
            shot_id: shot.id.clone(),
            title: format!("MLM2PRO — Shot Replay · {}", shot.id),
            player,
            compare_with: None,
            stats_controls: crate::ui::replay_stats::StatsControls::default(),
            requested: Instant::now(),
            drawn: false,
        }
    }

    /// Play the shot as soon as it is on the screen.
    pub fn autoplay(&mut self) {
        self.player.autoplay();
    }

    /// Stop both decoders (window close / app exit).
    pub fn stop_all(&mut self, ctx: &SharedContext) {
        let started = Instant::now();
        self.player.close();
        ctx.logger.info(format!(
            "Shot Replay: closed {} (decoders stopped in {} ms)",
            self.shot_id,
            started.elapsed().as_millis()
        ));
    }

    /// The stored shot this window was opened for (still in the store?).
    fn shot<'a>(&self, ui_state: &'a UiState) -> Option<&'a StoredShot> {
        ui_state.shot_store.iter().find(|s| s.id == self.shot_id)
    }
}

/// The viewport id of the per-shot replay window (used to focus it on open).
pub fn replay_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("mlm2pro_shot_replay_window")
}

/// Render the replay window as a separate native OS viewport. Returns `false`
/// when the user closed it. `memory` outlives the shots shown in the window
/// while it stays open.
pub fn render(
    ctx: &SharedContext,
    state: &mut ShotReplayWindowState,
    memory: &mut Option<WindowMemory>,
    ui_state: &UiState,
    egui_ctx: &egui::Context,
) -> bool {
    const MIN_SIZE: [f32; 2] = [640.0, 500.0];
    let scale_percent = ui_state
        .settings
        .application_settings
        .clamped_ui_scale_percent();
    let title = state.title.clone();
    let first = !std::mem::replace(&mut state.drawn, true);
    if first {
        ctx.logger
            .info(format!("Shot Replay: opening {}", state.shot_id));
    }

    let window = memory.get_or_insert_with(|| {
        let saved = ui_state.settings.video.replay_window.clone();
        WindowMemory::open(Some(egui_ctx), saved, [1080.0, 720.0], MIN_SIZE)
    });
    let save = |changed: Option<_>| {
        if let Some(geometry) = changed {
            ctx.update_settings(|s| s.video.replay_window = geometry);
        }
    };
    let builder = window
        .configure(theme::viewport_builder(), egui_ctx.zoom_factor())
        .with_title(title)
        .with_min_inner_size(MIN_SIZE);
    let id = replay_viewport_id();
    let still_open = theme::show_window(egui_ctx, id, builder, scale_percent, |vp_ctx, ui| {
        save(window.track(vp_ctx));
        render_body(ctx, state, ui_state, vp_ctx, ui);
    });
    if !still_open {
        save(window.close());
        *memory = None;
    }
    if let Some(angle) = state.player.take_picked() {
        ctx.update_settings(|s| s.video.replay_view = angle);
    }
    if let Some(mode) = state.player.take_picked_preload() {
        ctx.update_settings(|s| s.video.preload_mode = mode);
    }
    if let Some(lossless) = state.player.take_picked_lossless() {
        ctx.update_settings(|s| s.video.lossless_compression = lossless);
    }
    if still_open {
        // The Customize popup is its own opaque window over this one.
        if let Some(stats) = crate::ui::replay_stats::show_customize_window(
            egui_ctx,
            egui::ViewportId::from_hash_of("mlm2pro_replay_stats_customize_replay"),
            &ui_state.settings.video.replay_stats,
            &mut state.stats_controls,
            scale_percent,
        ) {
            ctx.update_settings(|s| s.video.replay_stats = stats);
        }
    }
    if first && still_open {
        ctx.logger.info(format!(
            "Shot Replay: {} is on screen, {} ms after it was asked for",
            state.shot_id,
            state.requested.elapsed().as_millis()
        ));
    }
    still_open
}

fn render_body(
    ctx: &SharedContext,
    state: &mut ShotReplayWindowState,
    ui_state: &UiState,
    vp_ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    let Some(shot) = state.shot(ui_state).cloned() else {
        ui.label(
            egui::RichText::new(format!(
                "Shot {} is no longer in the shots/ folder (deleted?).",
                state.shot_id
            ))
            .weak(),
        );
        if ui.button("Close").clicked() {
            vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        return;
    };

    let shots_dir = ctx.shots_dir();

    // --- header -------------------------------------------------------------
    // The stats controls live in this top bar, right-aligned just left of
    // Close, with the Compare control beside them; the title gives up width
    // before they do (truncated, never pushed). The "+N" is measured at the
    // band's full width, the same width the band below packs at — the
    // compare band's while comparing.
    let overflow = if state.player.comparing() {
        crate::ui::replay_stats::compare_overflow(
            ui,
            &ui_state.settings.video.replay_stats,
        )
    } else {
        crate::ui::replay_stats::overflow(ui, &ui_state.settings.video.replay_stats)
    };
    // The row is the toolbar's own height on every page and size, so the
    // title, the controls and everything below them never move.
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), theme::TOOLBAR_HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            let row_w = ui.available_width();
            let title_max = (row_w - 560.0).max(60.0);
            let title = crate::ui::video_tiles::truncate_label(
                &format!("Shot replay · {}", shot.id),
                title_max,
            );
            ui.label(egui::RichText::new(title).strong().size(18.0));
            crate::ui::replay_browser::saved_in_link(ui, &shots_dir);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    vp_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                // Video RAM / scrub preload and Lossless live in the menu.
                state.player.render_playback_menu(ui, "playback_menu_replay_window");
                if let Some(stats) = crate::ui::replay_stats::render_controls(
                    ui,
                    &ui_state.settings.video.replay_stats,
                    &mut state.stats_controls,
                    overflow,
                ) {
                    ctx.update_settings(|s| s.video.replay_stats = stats);
                }
            });
        },
    );
    ui.separator();

    state.player.preload = ui_state.settings.video.preload_mode;
    state.player.lossless = ui_state.settings.video.lossless_compression;
    // The shot compared against, resolved fresh every frame: a shot that
    // was deleted ends the comparing, as does the Stop button.
    let compare_b = state
        .compare_with
        .as_deref()
        .and_then(|id| ui_state.shot_store.iter().find(|s| s.id == id));
    state.player.set_compare_shot(compare_b);
    if state.compare_with.is_some() && !state.player.comparing() {
        state.compare_with = None;
    }
    state.player.set_overlays(ui_state.settings.video.overlay_toggles());
    // The Compare control sits at the right end of the angle row: every
    // saved shot with clips beside this one.
    let candidates: Vec<&StoredShot> = ui_state
        .shot_store
        .iter()
        .filter(|s| s.video_count() > 0 && s.id != shot.id)
        .collect();
    let mut compare_with = state.compare_with.clone();
    let mut compare_ui = |ui: &mut egui::Ui| {
        match crate::ui::replay_player::render_compare_button(
            ui,
            &candidates,
            compare_with.as_deref(),
            "compare_menu_replay_window",
        ) {
            crate::ui::replay_player::ComparePick::Start(id) => compare_with = Some(id),
            crate::ui::replay_player::ComparePick::Stop => compare_with = None,
            crate::ui::replay_player::ComparePick::None => {}
        }
    };
    state.player.show_with(
        ui,
        &shot,
        &shots_dir,
        "standalone_replay",
        &ui_state.settings.video.replay_stats,
        Some(&mut compare_ui),
    );
    state.compare_with = compare_with;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measurement::ShotRecord;
    use std::time::SystemTime;

    fn sample_shot(id: &str, angles: usize) -> StoredShot {
        let mut shot = StoredShot::new(
            id.to_string(),
            SystemTime::UNIX_EPOCH,
            ShotRecord {
                shot_number: 1,
                result: "Good".into(),
                club: "7I".into(),
                smash_factor: 1.38,
                club_speed: 85.0,
                ball_speed: 117.3,
                spin_axis: 0.0,
                spin_rate: 6500.0,
                hla: 0.5,
                vla: 18.0,
                back_spin: 6500.0,
                side_spin: 0.0,
                attack_angle: None,
                club_path: None,
                ..Default::default()
            },
        );
        if angles >= 1 {
            shot.angle1 = Some("angle_1.mp4".to_string());
        }
        if angles >= 2 {
            shot.angle2 = Some("angle_2.mp4".to_string());
        }
        shot
    }

    #[test]
    fn open_caches_title_and_picks_angle_from_clip_count() {
        let one = sample_shot("shot-0001-1", 1);
        let both = ReplayAngle::SideBySide;
        let st1 = ShotReplayWindowState::open(&one, both);
        assert_eq!(st1.title, "MLM2PRO — Shot Replay · shot-0001-1");
        assert_eq!(st1.player.angle, ReplayAngle::Angle1);

        let two = sample_shot("shot-0002-2", 2);
        let st2 = ShotReplayWindowState::open(&two, both);
        assert_eq!(st2.title, "MLM2PRO — Shot Replay · shot-0002-2");
        assert_eq!(st2.player.angle, ReplayAngle::SideBySide);
        let only = ShotReplayWindowState::open(&two, ReplayAngle::Angle2);
        assert_eq!(only.player.angle, ReplayAngle::Angle2, "as chosen");

        // The swing video failed or is still on its way: show what there is.
        let mut impact = sample_shot("shot-0003-3", 2);
        impact.angle1 = None;
        let st3 = ShotReplayWindowState::open(&impact, both);
        assert_eq!(st3.player.angle, ReplayAngle::Angle2);
        assert!(!ReplayAngle::Angle1.available(&impact, None));
        assert!(!ReplayAngle::SideBySide.available(&impact, None));
    }
}
