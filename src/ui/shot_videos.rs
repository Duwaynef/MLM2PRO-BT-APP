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
                &mut draft.video.save_impact_zip,
                "Save the Impact Zip with Each Shot",
            )
            .on_hover_text(
                "Keeps the unit's impact data zip next to the shot's videos. \
                 Off saves space; on, each shot downloads one more file after its videos.",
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
        &["/Video/SaveImpactZip"],
        "",
    );
    // The one "After Each Shot" choice lives on the Video page, next to the
    // replay options; this section must not carry a second switch for the
    // same keys.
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