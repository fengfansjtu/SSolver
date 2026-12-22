//! Lets a window height set by hand win over the automatic one that follows the content.

use std::collections::VecDeque;

/// Rounding between logical and physical pixels must not look like a resize.
const TOLERANCE: f64 = 3.0;
/// Resize events arrive late and may skip steps, so a few earlier heights still count as ours.
const REMEMBERED: usize = 8;

/// Tells automatic height changes from the user's own. All heights are in logical pixels, so
/// moving the window to a monitor with another scale factor changes nothing.
#[derive(Debug, Default)]
pub struct AutoHeight {
    /// Heights the window had or was given while it was sized automatically.
    ours: VecDeque<f64>,
    manual: bool,
}

impl AutoHeight {
    /// Announces an automatic resize from `current` to `target`. Returns false when the user has
    /// taken over the height, in which case the window must be left alone.
    pub fn begin_resize(&mut self, current: f64, target: f64) -> bool {
        if self.manual {
            return false;
        }
        for height in [current, target] {
            if self.ours.len() == REMEMBERED {
                self.ours.pop_front();
            }
            self.ours.push_back(height);
        }
        true
    }

    /// Handles a resize event. Returns true when it shows that the user just took over.
    pub fn on_resized(&mut self, height: f64) -> bool {
        // Before the first automatic resize the window is still settling, and Windows reports a
        // height of zero for a minimized window.
        if self.manual || self.ours.is_empty() || height <= 0.0 {
            return false;
        }
        self.manual = self.ours.iter().all(|h| (h - height).abs() > TOLERANCE);
        self.manual
    }

    /// Goes back to sizing the window automatically.
    pub fn resume(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resize_by_hand_stops_the_automatic_one_until_resumed() {
        let mut auto = AutoHeight::default();
        assert!(auto.begin_resize(260.0, 400.0));
        assert!(auto.on_resized(520.0));
        assert!(!auto.begin_resize(520.0, 300.0));
        assert!(!auto.on_resized(530.0), "only reported once");

        auto.resume();
        assert!(auto.begin_resize(530.0, 300.0));
        assert!(!auto.on_resized(530.0), "the height it resumed from");
        assert!(!auto.on_resized(300.0));
    }

    #[test]
    fn automatic_resizes_are_not_mistaken_for_the_user() {
        let mut auto = AutoHeight::default();
        assert!(!auto.on_resized(260.0), "nothing sized yet");
        assert!(auto.begin_resize(260.0, 400.0));
        assert!(auto.begin_resize(260.0, 450.0));
        // Late, rounded and superseded events, and a minimized window.
        for height in [260.0, 401.2, 449.6, 0.0, 450.0] {
            assert!(!auto.on_resized(height), "{height}");
        }
        assert!(auto.begin_resize(450.0, 455.0));
    }
}
