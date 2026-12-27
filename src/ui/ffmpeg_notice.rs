//! Explains how to get FFmpeg, in place of shot videos that cannot be played
//! without it. The releases bundle it, but it can get lost.

use crate::ui::theme;
use eframe::egui;
use std::time::{Duration, Instant};

/// How often to look again while the notice is shown.
const CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Whether FFmpeg is missing. Looks for it again now and then while it is, so
/// that the videos appear once it is installed, without a restart.
#[derive(Default)]
pub(crate) struct FfmpegCheck {
    last: Option<(Instant, bool)>,
    /// Tests must not depend on what the computer has installed.
    #[cfg(test)]
    pub missing_in_test: bool,
}

impl FfmpegCheck {
    pub fn missing(&mut self) -> bool {
        match self.last {
            Some((_, false)) => return false,
            Some((at, true)) if at.elapsed() < CHECK_INTERVAL => return true,
            _ => {}
        }
        let missing = self.look();
        self.last = Some((Instant::now(), missing));
        missing
    }

    #[cfg(not(test))]
    fn look(&self) -> bool {
        crate::video::find_ffmpeg_for_host().is_none()
    }

    #[cfg(test)]
    fn look(&self) -> bool {
        self.missing_in_test
    }

    /// Look again right away.
    #[cfg(test)]
    pub fn recheck(&mut self) {
        self.last = None;
    }
}

/// How to get FFmpeg on one operating system.
struct Guide {
    why: &'static str,
    /// What to do, with a command to copy.
    steps: &'static [(&'static str, &'static str)],
    link: (&'static str, &'static str),
}

/// `os` as in [`std::env::consts::OS`].
fn guide(os: &str) -> Guide {
    match os {
        "macos" => Guide {
            why: "FFmpeg normally comes with this app, but it is missing. Download the app \
                  again and replace the one you have. Or install FFmpeg with Homebrew, a free \
                  installer for Mac programs from brew.sh: open Terminal and run:",
            steps: &[("Install", "brew install ffmpeg")],
            link: (
                "Mac guide",
                "https://github.com/Duwaynef/MLM2PRO-BT-APP/blob/mlm2pro-linux/docs/install-macos.md",
            ),
        },
        "windows" => Guide {
            why: "FFmpeg normally comes with this app, but ffmpeg.exe is missing. Unpack the \
                  whole downloaded zip again and keep ffmpeg.exe in the same folder as the \
                  app. Or open the Windows Terminal and install it yourself:",
            steps: &[("Install", "winget install Gyan.FFmpeg")],
            link: (
                "Windows guide",
                "https://github.com/Duwaynef/MLM2PRO-BT-APP/blob/mlm2pro-linux/docs/install-windows.md",
            ),
        },
        _ => Guide {
            why: "FFmpeg normally comes with this app, but the file \"ffmpeg\" is missing. \
                  Unpack the whole downloaded archive again and keep it in the same folder as \
                  the app. Or install it with your system's package manager:",
            steps: &[
                ("Ubuntu, Debian, Mint", "sudo apt install ffmpeg"),
                ("Arch, CachyOS, Manjaro", "sudo pacman -S ffmpeg"),
                ("Fedora", "sudo dnf install ffmpeg"),
            ],
            link: (
                "Linux guide",
                "https://github.com/Duwaynef/MLM2PRO-BT-APP/blob/mlm2pro-linux/docs/install-linux.md",
            ),
        },
    }
}

/// The notice for this computer, in the space that is left.
pub(crate) fn show(ui: &mut egui::Ui) {
    show_for(ui, std::env::consts::OS);
    ui.ctx().request_repaint_after(CHECK_INTERVAL);
}

fn show_for(ui: &mut egui::Ui, os: &str) {
    let guide = guide(os);
    egui::ScrollArea::vertical()
        .id_salt("ffmpeg_notice")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(8.0);
            theme::section_title(ui, "Shot videos need FFmpeg");
            ui.add_space(4.0);
            ui.label(
                "FFmpeg is a free video program. Without it this app cannot play shot videos. \
                 Everything else works.",
            );
            ui.add_space(6.0);
            ui.label(guide.why);
            ui.add_space(6.0);
            for (label, command) in guide.steps {
                theme::copyable_field(ui, label, command);
            }
            ui.add_space(4.0);
            ui.label("The videos appear here by themselves once FFmpeg is installed.");
            ui.horizontal_wrapped(|ui| {
                ui.hyperlink_to(guide.link.0, guide.link.1);
                if os == "macos" {
                    ui.hyperlink_to("brew.sh", "https://brew.sh");
                }
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_gets_its_own_steps() {
        let command = |os| guide(os).steps[0].1;
        assert_eq!(command("macos"), "brew install ffmpeg");
        assert_eq!(command("windows"), "winget install Gyan.FFmpeg");
        assert_eq!(command("linux"), "sudo apt install ffmpeg");
    }

    #[test]
    fn it_is_only_looked_for_again_while_missing() {
        let mut check = FfmpegCheck {
            missing_in_test: true,
            ..Default::default()
        };
        assert!(check.missing());
        check.missing_in_test = false;
        assert!(check.missing(), "not on every frame");
        check.recheck();
        assert!(!check.missing());
        check.missing_in_test = true;
        assert!(!check.missing());
    }

    /// Nothing sticks out at the sides of the smallest replay window.
    #[test]
    fn the_notice_fits_a_narrow_window() {
        for os in ["macos", "windows", "linux"] {
            let ctx = egui::Context::default();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 600.0));
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let output = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| show_for(ui, os));
                });
                for shape in &output.shapes {
                    if let egui::Shape::Text(text) = &shape.shape {
                        let rect = text.visual_bounding_rect();
                        assert!(
                            !rect.is_positive() || rect.right() <= screen.right(),
                            "{os}: {:?} {rect:?}",
                            text.galley.text()
                        );
                    }
                }
            }
        }
    }
}
