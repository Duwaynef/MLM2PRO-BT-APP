//! State of the single Alignment screen: camera tab, Ball Placement toggle and
//! Ball/Club Data ring selection.

use super::geometry::BoxUIState;
use super::protocol::CAMERA_GS;

/// Alignment screen state for one connection.
#[derive(Clone, Debug)]
pub struct AlignmentWizard {
    /// Ball Placement mode: draw the hitting-area overlay over the video.
    /// Independent of `camera`, so toggling it never switches the view.
    pub ball_placement: bool,
    /// Ball/Club Data ring selection. Kept with the state the wizard names,
    /// but nothing paints it any more, so only the tests read it.
    #[allow(dead_code)]
    pub box_state: BoxUIState,
    /// Active camera tab (`CAMERA_GS` Impact Vision / `CAMERA_RS` Shot Vision).
    pub camera: u8,
}

impl Default for AlignmentWizard {
    fn default() -> Self {
        Self {
            ball_placement: false,
            box_state: BoxUIState::default(),
            camera: CAMERA_GS,
        }
    }
}

impl AlignmentWizard {
    /// Switch Ball Placement mode on or off for the current camera view.
    pub fn toggle_ball_placement(&mut self) {
        self.ball_placement = !self.ball_placement;
    }

    /// Update the Ball/Club Data ring selection. Only the tests still move it:
    /// the two round toggles are gone and nothing paints the selection, so
    /// nothing in the app has a reason to change it.
    #[cfg(test)]
    pub fn set_box_state(&mut self, state: BoxUIState) {
        self.box_state = state;
    }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::CAMERA_RS;
    use super::*;

    #[test]
    fn defaults_to_a_clean_impact_vision_view() {
        let w = AlignmentWizard::default();
        assert_eq!(w.camera, CAMERA_GS);
        assert!(!w.ball_placement);
        assert_eq!(w.box_state, BoxUIState::BallAreaActive);
    }

    #[test]
    fn ball_placement_toggle_keeps_the_camera_and_ring_selection() {
        for camera in [CAMERA_GS, CAMERA_RS] {
            let mut w = AlignmentWizard {
                camera,
                ..Default::default()
            };
            w.set_box_state(BoxUIState::ClubAreaActive);
            w.toggle_ball_placement();
            assert!(w.ball_placement);
            assert_eq!(w.camera, camera);
            w.toggle_ball_placement();
            assert!(!w.ball_placement);
            assert_eq!(w.camera, camera);
            assert_eq!(w.box_state, BoxUIState::ClubAreaActive);
        }
    }
}
