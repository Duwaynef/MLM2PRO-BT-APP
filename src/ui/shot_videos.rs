//! The "Shot Videos" settings section of the Rapsodo drivers: the rows that
//! moved here from the generic Video page, because only a Rapsodo unit makes
//! shot videos and alignment cameras. Keys, labels, hovers and restore
//! buttons are the ones the Video page drew; nothing is renamed.

use super::form;
use crate::launch_monitor::{MonitorUiContext, SectionState};
use crate::settings::AppSettings;
use eframe::egui;

/// The rows every unit with shot videos has: the download gate — both the
/// Shot Vision and the Impact Vision clip follow it — and the replay opening
/// after each shot. Returns whether the draft changed.
pub(crate) fn common_rows(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    let (_, slot) = form::check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut draft.video.auto_download_shot_videos,
                "Automatically Download Shot Videos",
            )
            .on_hover_text(
                "Automatically save each shot's video clip from the launch monitor so \
                 you can watch it in Shot Replay. Both the Shot Vision and the Impact \
                 Vision clip follow this setting.",
            )
            .changed()
        {
            dirty = true;
        }
    });
    form::restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &["/Video/AutoDownloadShotVideos"],
        "",
    );

    let (_, slot) = form::check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut draft.video.auto_open_shot_replay,
                "Open Shot Replay After Each Shot",
            )
            .on_hover_text(
                "Open the Shot Replay window automatically when a new shot video has been \
                 downloaded, with Angle 1 (Down-The-Line) and Angle 2 (Impact) switches \
                 when both exist.",
            )
            .changed()
        {
            dirty = true;
        }
    });
    form::restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &["/Video/AutoOpenShotReplay"],
        "",
    );
    dirty
}

/// The alignment cameras' quality row — only a Rapsodo unit has cameras.
pub(crate) fn reduce_live_video_row(
    ui: &mut egui::Ui,
    cx: &MonitorUiContext<'_>,
    draft: &mut AppSettings,
    edit: &mut SectionState<'_>,
) -> bool {
    let mut dirty = false;
    let (_, slot) = form::check_row(ui, |ui| {
        if ui
            .checkbox(
                &mut draft.video.reduce_live_video,
                "Reduce Live Video Quality (Slow Computers)",
            )
            .on_hover_text(
                "Shows the alignment cameras smaller and with fewer pictures per \
                 second. Shot replays are not affected.",
            )
            .changed()
        {
            dirty = true;
        }
    });
    form::restore_in(
        ui,
        slot,
        cx.ctx,
        &cx.state.settings,
        edit.json,
        draft,
        edit.undo,
        &["/Video/ReduceLiveVideo"],
        "",
    );
    dirty
}