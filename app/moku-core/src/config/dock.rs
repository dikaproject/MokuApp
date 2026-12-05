section! {
    /// `[dock]`: Moku Dock, the glass dock at the bottom of the screen (Mac-style, 1.0). Off by
    /// default: it is opt-in, and turning it on may also hide the Windows taskbar (`hide_taskbar`,
    /// put back when the dock goes off).
    pub struct Dock in "dock" {
        /// Show the dock.
        enabled: bool = false,
        /// Base icon size in DIP.
        icon_size: u32 = 48 => super::range(32, 80),
        /// How much the icon under the pointer grows, in percent (0 = no magnification; the default
        /// 60 makes it 1.6 times as big).
        magnification: u32 = 60 => super::range(0, 100),
        /// Hide the Windows taskbar (the official auto-hide switch) while the dock is on.
        hide_taskbar: bool = true,
    }
}

#[cfg(test)]
mod tests {
    use crate::config::Config;

    #[test]
    fn dock_config_defaults_and_ranges() {
        let c = Config::default().dock;
        assert!(!c.enabled, "opt-in");
        assert_eq!((c.icon_size, c.magnification), (48, 60));
        assert!(c.hide_taskbar);
        assert_eq!(super::Dock::SECTION, "dock");

        // The documented bounds are inclusive and valid values are taken.
        for (text, size, mag) in [("icon_size = 32\nmagnification = 0\n", 32, 0), ("icon_size = 80\nmagnification = 100\n", 80, 100)] {
            let (c, w) = Config::parse(&format!("[dock]\nenabled = true\nhide_taskbar = false\n{text}"));
            assert!(w.is_empty(), "{w:?}");
            assert!(c.dock.enabled && !c.dock.hide_taskbar);
            assert_eq!((c.dock.icon_size, c.dock.magnification), (size, mag));
        }

        // Out of range or the wrong type: the default, with one warning each, and neighbours are kept.
        let (c, w) = Config::parse("[dock]\nicon_size = 31\nmagnification = 101\nhide_taskbar = \"no\"\nenabled = true\n");
        assert_eq!(w.len(), 3, "{w:?}");
        assert_eq!((c.dock.icon_size, c.dock.magnification, c.dock.hide_taskbar), (48, 60, true));
        assert!(c.dock.enabled);
        let (c, w) = Config::parse("[dock]\nicon_size = 81\n");
        assert_eq!((w.len(), c.dock.icon_size), (1, 48), "{w:?}");
        assert!(w.iter().any(|x| x.section == "dock" && x.key == "icon_size"));

        // A save and a load give the same thing back, and a config from before the section existed
        // still reads (all defaults, no warning).
        let mut on = Config::default();
        on.dock.enabled = true;
        on.dock.icon_size = 64;
        on.dock.magnification = 25;
        on.dock.hide_taskbar = false;
        let (back, w) = Config::parse(&on.to_toml());
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back.dock, on.dock);
        let (old, w) = Config::parse("[island]\nscale = 1.0\n");
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(old.dock, Config::default().dock);
    }
}
