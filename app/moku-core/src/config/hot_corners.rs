use serde::{Deserialize, Serialize};

/// What pushing the pointer into a screen corner does (`hot_corners.<corner>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CornerAction {
    /// Nothing.
    Off,
    /// Task View: every window at once (Win+Tab), like Exposé.
    Tasks,
    /// Show the desktop (Win+D); the same corner again brings the windows back.
    Desktop,
    /// The notification centre and calendar (Win+N).
    Notifications,
    /// Moku's launcher (the `launcher.hotkey` panel).
    Launcher,
}

impl CornerAction {
    /// Every choice, in the order the settings app cycles through them.
    pub const ALL: [CornerAction; 5] = [CornerAction::Off, CornerAction::Tasks, CornerAction::Desktop, CornerAction::Notifications, CornerAction::Launcher];
}

section! {
    /// `[hot_corners]`: the pointer rests in a screen corner for `dwell_ms` and the chosen action runs.
    /// Off by default (a corner is easy to touch by accident).
    pub struct HotCorners in "hot_corners" {
        enabled: bool = false,
        top_left: CornerAction = CornerAction::Tasks,
        /// The corner where a maximised window's close button sits: off unless you choose it.
        top_right: CornerAction = CornerAction::Off,
        bottom_left: CornerAction = CornerAction::Off,
        bottom_right: CornerAction = CornerAction::Desktop,
        /// How long the pointer must rest in the corner (milliseconds).
        dwell_ms: u32 = 300 => super::range(100, 2000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn off_by_default_with_sensible_corners() {
        let c = Config::default().hot_corners;
        assert!(!c.enabled);
        assert_eq!((c.top_left, c.top_right, c.bottom_left, c.bottom_right), (CornerAction::Tasks, CornerAction::Off, CornerAction::Off, CornerAction::Desktop));
        assert_eq!(c.dwell_ms, 300);
    }

    #[test]
    fn reads_and_validates() {
        let (c, w) = Config::parse("[hot_corners]\nenabled = true\ntop_right = \"launcher\"\ndwell_ms = 500\n");
        assert!(w.is_empty(), "{w:?}");
        assert!(c.hot_corners.enabled);
        assert_eq!((c.hot_corners.top_right, c.hot_corners.dwell_ms), (CornerAction::Launcher, 500));
        // Unknown action and out-of-range dwell: defaults, with a warning each.
        let (c, w) = Config::parse("[hot_corners]\ntop_left = \"reboot\"\ndwell_ms = 5\n");
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!((c.hot_corners.top_left, c.hot_corners.dwell_ms), (CornerAction::Tasks, 300));
    }
}
