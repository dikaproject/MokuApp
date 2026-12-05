use serde::{Deserialize, Serialize};

fn hotkey(s: &String) -> Result<(), String> {
    crate::hotkey::Hotkey::parse(s).map(|_| ())
}

/// The corner of the screen the task card is pinned to (`tasks.corner`): a corner of the work area
/// of the island's monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

section! {
    /// `[tasks]`: time-tracked tasks and the pinned glass card. The list itself is the to-do
    /// list of the Today tab; with `enabled = false` it still works, without the card, the hotkey, the
    /// idle check and the time log.
    pub struct Tasks in "tasks" {
        enabled: bool = true,
        /// The card shows itself when a task starts.
        auto_show: bool = true,
        corner: Corner = Corner::TopRight,
        /// Minutes without keyboard or mouse after which the running task pauses (0 = never).
        idle_minutes: u32 = 5 => super::range(0, 60),
        /// Shows or hides the card. Syntax as `general.hotkey_toggle` (see `hotkey.rs`).
        hotkey: String = "Ctrl+Alt+J".into() => hotkey,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::hotkey::{Hotkey, MOD_ALT, MOD_CONTROL};

    #[test]
    fn defaults() {
        let c = Config::default().tasks;
        assert!(c.enabled && c.auto_show);
        assert_eq!(c.corner, Corner::TopRight);
        assert_eq!(c.idle_minutes, 5);
        assert_eq!(c.hotkey, "Ctrl+Alt+J");
        assert_eq!(Hotkey::parse(&c.hotkey), Ok(Hotkey { modifiers: MOD_CONTROL | MOD_ALT, vk: b'J' as u32 }));
        // An absent section is the defaults, with nothing to warn about.
        let (c, w) = Config::parse("[today]\nenabled = false\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.tasks, Tasks::default());
    }

    #[test]
    fn corner_parses_from_snake_case() {
        let (c, w) = Config::parse("[tasks]\ncorner = \"bottom_left\"\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.tasks.corner, Corner::BottomLeft);
        for (word, corner) in [("top_left", Corner::TopLeft), ("top_right", Corner::TopRight), ("bottom_left", Corner::BottomLeft), ("bottom_right", Corner::BottomRight)] {
            let (c, w) = Config::parse(&format!("[tasks]\ncorner = \"{word}\"\n"));
            assert!(w.is_empty(), "{word}: {w:?}");
            assert_eq!(c.tasks.corner, corner, "{word}");
        }
        // Not a corner: the default and one warning that names the key.
        let (c, w) = Config::parse("[tasks]\ncorner = \"middle\"\n");
        assert_eq!((w.len(), c.tasks.corner), (1, Corner::TopRight), "{w:?}");
        assert_eq!((w[0].section.as_str(), w[0].key.as_str()), ("tasks", "corner"));
    }

    #[test]
    fn idle_minutes_out_of_range_warns_and_keeps_the_default() {
        // 0 (off) and 60 are the ends of the range.
        for ok in [0, 1, 60] {
            let (c, w) = Config::parse(&format!("[tasks]\nidle_minutes = {ok}\n"));
            assert!(w.is_empty(), "{ok}: {w:?}");
            assert_eq!(c.tasks.idle_minutes, ok);
        }
        // Past it: the default like every other section, and the warning says which key.
        let (c, w) = Config::parse("[tasks]\nidle_minutes = 99\nauto_show = false\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!((w[0].section.as_str(), w[0].key.as_str()), ("tasks", "idle_minutes"));
        assert_eq!(c.tasks.idle_minutes, 5);
        assert!(!c.tasks.auto_show, "the valid neighbour is still taken");
        let (c, w) = Config::parse("[tasks]\nidle_minutes = -3\n");
        assert_eq!((w.len(), c.tasks.idle_minutes), (1, 5));
    }

    #[test]
    fn hotkey_must_parse_and_the_section_round_trips() {
        let (c, w) = Config::parse("[tasks]\nhotkey = \"Nope\"\nenabled = false\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!((c.tasks.hotkey.as_str(), c.tasks.enabled), ("Ctrl+Alt+J", false));
        let mut cfg = Config::default();
        cfg.tasks = Tasks { enabled: false, auto_show: false, corner: Corner::BottomRight, idle_minutes: 0, hotkey: "Ctrl+Alt+K".into() };
        let (back, w) = Config::parse(&cfg.to_toml());
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back.tasks, cfg.tasks);
    }
}
