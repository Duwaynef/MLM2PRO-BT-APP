//! Shared FW 6 UI layer used by both the MLM2PRO (when on FW 6 / V3) and
//! MLM2XPRO panels. Each device keeps its own settings keys, selected through
//! [`crate::launch_monitor::mlm::v3::V3Identity`]. The macOS USB bridge prompt
//! (`usb_bridge_prompt`) is shared too, but is not FW 6-only: the MLM2PRO uses
//! it on any firmware, with one saved choice.

pub mod alignment_panel;
pub mod alignment_window;
pub mod ball_video;
pub mod old_pairings;
pub mod settings;
pub mod settings_ui;
pub mod usb_bridge_prompt;

use crate::launch_monitor::mlm::v3::V3Identity;
use crate::launch_monitor::{MonitorSettingsSection, SectionPlacement};

/// The JSON pointers of the shared FW 6 settings rows, per device. The rows
/// read and write through [`V3Identity`]'s accessors; the Restore buttons and
/// the Undo record name the keys here, and `restore`/`restore_in` need
/// `'static` pointers, so the two devices' pointers are constants instead of
/// built at runtime.
pub struct RowPaths {
    pub send_club: &'static str,
    pub barometer: &'static str,
    pub temperature: &'static str,
    pub sleep: &'static str,
    pub turn_off: &'static str,
    pub show_video: &'static str,
    pub video_window: &'static str,
    pub video_delay: &'static str,
    pub video_stay: &'static str,
}

const MLM2PRO: RowPaths = RowPaths {
    send_club: "/Monitors/Mlm2Pro/SendClubSelection",
    barometer: "/Monitors/Mlm2Pro/Barometer",
    temperature: "/Monitors/Mlm2Pro/Temperature",
    sleep: "/Monitors/Mlm2Pro/SleepSeconds",
    turn_off: "/Monitors/Mlm2Pro/TurnOffSeconds",
    show_video: "/Monitors/Mlm2Pro/ShowBallPositionVideo",
    video_window: "/Monitors/Mlm2Pro/BallVideoWindow",
    video_delay: "/Monitors/Mlm2Pro/BallVideoCloseDelay",
    video_stay: "/Monitors/Mlm2Pro/BallVideoStayOpen",
};

const MLM2XPRO: RowPaths = RowPaths {
    send_club: "/Monitors/Mlm2xPro/SendClubSelection",
    barometer: "/Monitors/Mlm2xPro/Barometer",
    temperature: "/Monitors/Mlm2xPro/Temperature",
    sleep: "/Monitors/Mlm2xPro/SleepSeconds",
    turn_off: "/Monitors/Mlm2xPro/TurnOffSeconds",
    show_video: "/Monitors/Mlm2xPro/ShowBallPositionVideo",
    video_window: "/Monitors/Mlm2xPro/BallVideoWindow",
    video_delay: "/Monitors/Mlm2xPro/BallVideoCloseDelay",
    video_stay: "/Monitors/Mlm2xPro/BallVideoStayOpen",
};

/// The "Shot Videos" section's Restore paths: the shared Video keys and the
/// unit's own ball-video keys.
const fn shot_videos_restore(p: &RowPaths) -> [&'static str; 8] {
    [
        "/Video/AutoDownloadShotVideos",
        p.show_video,
        p.video_window,
        p.video_delay,
        p.video_stay,
        "/Video/ReduceLiveVideo",
        "/Video/AlignmentGateEnabled",
        "/Video/AutoResumeTiltStream",
    ]
}

const SHOT_VIDEOS_RESTORE_MLM2PRO: [&str; 8] = shot_videos_restore(&MLM2PRO);
const SHOT_VIDEOS_RESTORE_MLM2XPRO: [&str; 8] = shot_videos_restore(&MLM2XPRO);

/// The "Shot Videos" Settings section of each unit: the rows the generic
/// Video page used to draw, under the same keys and labels.
pub const SHOT_VIDEOS_SECTION_MLM2PRO: MonitorSettingsSection = MonitorSettingsSection {
    title: "Shot Videos",
    placement: SectionPlacement::AfterVideo,
    restore: &SHOT_VIDEOS_RESTORE_MLM2PRO,
};
pub const SHOT_VIDEOS_SECTION_MLM2XPRO: MonitorSettingsSection = MonitorSettingsSection {
    title: "Shot Videos",
    placement: SectionPlacement::AfterVideo,
    restore: &SHOT_VIDEOS_RESTORE_MLM2XPRO,
};

/// The row paths of `identity`'s device section.
pub fn paths(identity: V3Identity) -> &'static RowPaths {
    match identity {
        V3Identity::Mlm2Pro => &MLM2PRO,
        V3Identity::Mlm2xPro => &MLM2XPRO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;

    /// Every path in the table reads from a fresh settings document: a typo
    /// would silently kill a row's Restore button and its Undo entry.
    #[test]
    fn every_row_path_reads_from_the_settings_document() {
        let document = serde_json::to_value(AppSettings::default()).unwrap();
        for identity in [V3Identity::Mlm2Pro, V3Identity::Mlm2xPro] {
            let paths = paths(identity);
            for path in [
                paths.send_club,
                paths.barometer,
                paths.temperature,
                paths.sleep,
                paths.turn_off,
                paths.show_video,
                paths.video_window,
                paths.video_delay,
                paths.video_stay,
            ] {
                assert!(
                    crate::settings::read_path(&document, path).is_some(),
                    "{identity:?}: {path} does not read from the settings document"
                );
            }
        }
    }
}
