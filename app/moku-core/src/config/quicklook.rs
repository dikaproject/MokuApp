fn hotkey(s: &String) -> Result<(), String> {
    crate::hotkey::Hotkey::parse(s).map(|_| ())
}

section! {
    /// `[quicklook]`: select a file in File Explorer, press the hotkey and see it on the island.
    pub struct Quicklook in "quicklook" {
        enabled: bool = true,
        /// Opens (and closes) the preview. Syntax as `general.hotkey_toggle` (see `hotkey.rs`).
        hotkey: String = "Ctrl+Alt+Space".into() => hotkey,
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::hotkey::{Hotkey, MOD_ALT, MOD_CONTROL};

    #[test]
    fn defaults_and_validation() {
        let c = Config::default();
        assert!(c.quicklook.enabled);
        assert_eq!(Hotkey::parse(&c.quicklook.hotkey), Ok(Hotkey { modifiers: MOD_CONTROL | MOD_ALT, vk: 0x20 }));
        let (c, w) = Config::parse("[quicklook]\nhotkey = \"Alt+Q\"\nenabled = false\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((c.quicklook.hotkey.as_str(), c.quicklook.enabled), ("Alt+Q", false));
        let (c, w) = Config::parse("[quicklook]\nhotkey = \"Space\"\n");
        assert_eq!((c.quicklook.hotkey.as_str(), w.len()), ("Ctrl+Alt+Space", 1));
    }
}
