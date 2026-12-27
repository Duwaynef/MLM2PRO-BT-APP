//! What the tracker looks for: the built-in ball colors and the user's own.

use super::{preset_hsv_range, preset_names, NativePuttingConfig};
use serde::{Deserialize, Serialize};

/// Name in `color_preset` of values that belong to no ball.
pub const CUSTOM: &str = "custom";
const MAX_NAME_CHARS: usize = 30;

/// Everything that tells a ball from the rest of the picture.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Ball {
    pub name: String,
    pub hsv_min: [u8; 3],
    pub hsv_max: [u8; 3],
    pub min_radius_px: f32,
    pub max_radius_px: f32,
}

impl Default for Ball {
    fn default() -> Self {
        Self::built_in("yellow")
    }
}

impl Ball {
    fn built_in(name: &str) -> Self {
        let (hsv_min, hsv_max) = preset_hsv_range(name);
        Self {
            name: name.to_string(),
            hsv_min,
            hsv_max,
            min_radius_px: 8.0,
            max_radius_px: 60.0,
        }
    }
}

/// `Orange 2` and `orange2` are the same.
fn key(name: &str) -> String {
    let chars = name.chars().filter(|c| !c.is_whitespace());
    chars.flat_map(char::to_lowercase).collect()
}

/// Smallest and largest radius for a ball that was measured with `radius_px`, with
/// room for light, blur, and its way across the picture.
pub fn suggested_radius(radius_px: f32) -> (f32, f32) {
    let limit = |radius: f32| radius.clamp(1.0, 400.0);
    (
        limit((radius_px * 0.6).floor()),
        limit((radius_px * 1.6).ceil()),
    )
}

impl NativePuttingConfig {
    /// The current values, as a ball with that name.
    fn current_ball(&self, name: &str) -> Ball {
        Ball {
            name: name.to_string(),
            hsv_min: self.hsv_min,
            hsv_max: self.hsv_max,
            min_radius_px: self.min_radius_px,
            max_radius_px: self.max_radius_px,
        }
    }

    /// The ball that was chosen last, with its own values. `None` if there is no
    /// such ball (any more).
    ///
    /// The built-in ones are only colors. How large a ball looks depends on the
    /// camera's height, so they go with any radius.
    pub fn chosen_ball(&self) -> Option<Ball> {
        let name = self.color_preset.as_str();
        if preset_names().contains(&name) {
            return Some(Ball {
                min_radius_px: self.min_radius_px,
                max_radius_px: self.max_radius_px,
                ..Ball::built_in(name)
            });
        }
        self.saved_ball().cloned()
    }

    /// The chosen ball, if it is one of the user's own.
    pub fn saved_ball(&self) -> Option<&Ball> {
        self.my_balls.iter().find(|b| b.name == self.color_preset)
    }

    /// Whether the current values are not those of the chosen ball.
    pub fn is_custom_ball(&self) -> bool {
        self.chosen_ball()
            .is_none_or(|ball| ball != self.current_ball(&ball.name))
    }

    /// Choose a ball, which sets all of its values. Built-in ones have no radius.
    pub fn choose_ball(&mut self, name: &str) {
        let before = std::mem::replace(&mut self.color_preset, name.to_string());
        match self.chosen_ball() {
            Some(ball) => {
                (self.hsv_min, self.hsv_max) = (ball.hsv_min, ball.hsv_max);
                (self.min_radius_px, self.max_radius_px) = (ball.min_radius_px, ball.max_radius_px);
            }
            None => self.color_preset = before,
        }
    }

    /// Set the radius limits to [`suggested_radius`].
    pub fn fit_radius(&mut self, radius_px: f32) {
        (self.min_radius_px, self.max_radius_px) = suggested_radius(radius_px);
    }

    /// Keep the current values as a new ball and choose it.
    pub fn add_ball(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        let wanted = key(name);
        if wanted.is_empty() {
            return Err("Enter a name.".to_string());
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(format!("Use at most {MAX_NAME_CHARS} characters."));
        }
        if wanted == CUSTOM || preset_names().contains(&wanted.as_str()) {
            return Err(format!("\"{name}\" is a built-in name."));
        }
        if self.my_balls.iter().any(|b| key(&b.name) == wanted) {
            return Err(format!("You already have a ball named \"{name}\"."));
        }
        self.my_balls.push(self.current_ball(name));
        self.my_balls.sort_by_key(|b| key(&b.name));
        self.color_preset = name.to_string();
        Ok(())
    }

    /// Give the chosen ball of the user the current values.
    pub fn update_ball(&mut self) {
        let ball = self.current_ball(&self.color_preset);
        if let Some(saved) = self.my_balls.iter_mut().find(|b| b.name == ball.name) {
            *saved = ball;
        }
    }

    /// Delete one of the user's balls. Its values stay in use if it is chosen.
    pub fn delete_ball(&mut self, name: &str) {
        self.my_balls.retain(|b| b.name != name);
        if self.color_preset == name {
            self.color_preset = CUSTOM.to_string();
        }
    }

    /// Take over the balls of `other`, and which one is in use.
    pub fn copy_balls_from(&mut self, other: &Self) {
        self.my_balls.clone_from(&other.my_balls);
        self.color_preset.clone_from(&other.color_preset);
        (self.hsv_min, self.hsv_max) = (other.hsv_min, other.hsv_max);
        (self.min_radius_px, self.max_radius_px) = (other.min_radius_px, other.max_radius_px);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_balls_are_colors_for_any_radius() {
        let mut cfg = NativePuttingConfig::default();
        assert!(!cfg.is_custom_ball());
        cfg.min_radius_px = 15.0;
        assert!(!cfg.is_custom_ball());
        cfg.choose_ball("red");
        assert!(!cfg.is_custom_ball());
        assert_eq!((cfg.min_radius_px, cfg.max_radius_px), (15.0, 60.0));
        assert_eq!((cfg.hsv_min, cfg.hsv_max), preset_hsv_range("red"));

        let changes: [fn(&mut NativePuttingConfig); 2] =
            [|c| c.hsv_min[0] = 160, |c| c.hsv_max[2] = 250];
        for change in changes {
            let mut cfg = cfg.clone();
            change(&mut cfg);
            assert!(cfg.is_custom_ball());
            cfg.choose_ball("red");
            assert!(!cfg.is_custom_ball());
        }
        // Not a ball: nothing happens.
        let before = cfg.clone();
        cfg.choose_ball("nope");
        assert_eq!(cfg, before);
    }

    #[test]
    fn the_radius_fits_the_ball() {
        let mut cfg = NativePuttingConfig::default();
        for radius in [5.0, 20.7, 90.0] {
            cfg.fit_radius(radius);
            assert!(cfg.min_radius_px < radius * 0.7 && cfg.max_radius_px > radius * 1.5);
        }
    }

    #[test]
    fn own_balls_are_added_updated_and_deleted() {
        let mut cfg = NativePuttingConfig::default();
        cfg.choose_ball("red");
        cfg.min_radius_px = 15.0;
        cfg.add_ball("  Range Ball ").unwrap();
        assert_eq!(cfg.color_preset, "Range Ball");
        assert!(!cfg.is_custom_ball());
        cfg.hsv_min[1] = 90;
        cfg.add_ball("Garage").unwrap();
        let names: Vec<_> = cfg.my_balls.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Garage", "Range Ball"]);

        cfg.choose_ball("Range Ball");
        assert_eq!((cfg.hsv_min[1], cfg.min_radius_px), (110, 15.0));
        cfg.max_radius_px = 30.0;
        assert!(cfg.is_custom_ball() && cfg.saved_ball().is_some());
        cfg.update_ball();
        assert!(!cfg.is_custom_ball());
        cfg.choose_ball("Garage");
        cfg.choose_ball("Range Ball");
        assert_eq!(cfg.max_radius_px, 30.0);

        // Survives the settings file.
        let json = serde_json::to_string(&cfg).unwrap();
        let back: NativePuttingConfig = serde_json::from_str(&json).unwrap();
        assert!(back == cfg && !back.is_custom_ball());

        cfg.delete_ball("Range Ball");
        assert!(cfg.is_custom_ball() && cfg.chosen_ball().is_none());
        assert_eq!(cfg.max_radius_px, 30.0, "still in use");
        assert_eq!(cfg.my_balls.len(), 1);
    }

    #[test]
    fn names_must_be_new() {
        let mut cfg = NativePuttingConfig::default();
        cfg.add_ball("Mine").unwrap();
        for name in ["", "  ", "Custom", "Orange 2", "YELLOW", "mine", "M ine"] {
            assert!(cfg.add_ball(name).is_err(), "{name:?}");
        }
        assert!(cfg.add_ball(&"x".repeat(31)).is_err());
        assert_eq!(cfg.my_balls.len(), 1);
    }
}
