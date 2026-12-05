fn hotkey(s: &String) -> Result<(), String> {
    crate::hotkey::Hotkey::parse(s).map(|_| ())
}

section! {
    /// `[launcher]`: search apps, calculate, add to-dos, start timers from the island.
    pub struct Launcher in "launcher" {
        enabled: bool = true,
        /// Opens the launcher. Syntax as `general.hotkey_toggle` (see `hotkey.rs`).
        hotkey: String = "Alt+Space".into() => hotkey,
        /// Include packaged (Store) apps from `shell:AppsFolder`.
        store_apps: bool = true,
        /// Include recent Shelf files.
        shelf_files: bool = true,
        /// Search files and folders by name through the Windows Search index (v0.5): nothing is indexed
        /// by Moku, nothing leaves the PC, and no helper process runs while this is off.
        files: bool = true,
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::hotkey::{Hotkey, MOD_ALT, MOD_CONTROL};

    #[test]
    fn launcher_hotkey_config_parse() {
        let c = Config::default();
        assert!(c.launcher.enabled);
        assert!(c.launcher.files, "file search is on by default");
        assert_eq!(Hotkey::parse(&c.launcher.hotkey), Ok(Hotkey { modifiers: MOD_ALT, vk: 0x20 }));
        let (c, w) = Config::parse("[launcher]\nhotkey = \"Ctrl+Alt+K\"\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(Hotkey::parse(&c.launcher.hotkey), Ok(Hotkey { modifiers: MOD_CONTROL | MOD_ALT, vk: b'K' as u32 }));
        // An invalid hotkey falls back to the default with a warning; the rest is kept.
        let (c, w) = Config::parse("[launcher]\nhotkey = \"Space\"\nstore_apps = false\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!((c.launcher.hotkey.as_str(), c.launcher.store_apps), ("Alt+Space", false));
        let (c, w) = Config::parse("[launcher]\nhotkey = \"Alt+Nope\"\n");
        assert_eq!((c.launcher.hotkey.as_str(), w.len()), ("Alt+Space", 1));
    }

    #[test]
    fn file_search_can_be_switched_off_and_survives_a_round_trip() {
        let (c, w) = Config::parse("[launcher]\nfiles = false\nshelf_files = true\n");
        assert!(w.is_empty(), "{w:?}");
        assert!(!c.launcher.files && c.launcher.shelf_files, "the two switches are independent");
        let (back, w) = Config::parse(&c.to_toml());
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back, c);
        // An old config.toml without the key gets the default (on).
        assert!(Config::parse("[launcher]\nenabled = true\n").0.launcher.files);
        // A wrong type falls back to the default with a warning.
        let (c, w) = Config::parse("[launcher]\nfiles = \"no\"\n");
        assert!(c.launcher.files && w.len() == 1, "{w:?}");
    }
}
