//! The binding layer: [`Form`] (the struct declared in `ui/form.slint`, one field per control)
//! to and from [`moku_core::Config`]. No window is needed, so it is fully unit-tested.
//!
//! `from_config` fills the form from a loaded config. `apply_to` writes the form's values onto a
//! config (usually a fresh read of `config.toml`, so keys the UI does not manage survive) and
//! reports values it could not use; those leave the config field unchanged.

use moku_core::Config;
use moku_core::color::Rgb;
use moku_core::config::{Animations, Corner, CornerAction, IslandStyle, Language, Material, OpenOn, Units};
use moku_core::hotkey::{self, Hotkey, Slot};
use slint::SharedString;

use crate::{Form, Problems};

/// Split a comma / semicolon / newline separated list ("KeePassXC.exe, 1Password.exe").
pub fn parse_list(s: &str) -> Vec<String> {
    s.split([',', ';', '\n']).map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()
}

/// The inverse of [`parse_list`] for display.
pub fn join_list(v: &[String]) -> String {
    v.join(", ")
}

/// "Alt+M" -> ["Alt", "M"] for the keycap chips.
pub fn hotkey_parts(s: &str) -> Vec<String> {
    s.split('+').map(str::trim).filter(|p| !p.is_empty()).map(String::from).collect()
}

fn clamp(v: i32, lo: u32, hi: u32) -> u32 {
    v.clamp(lo as i32, hi as i32) as u32
}

fn pick<T: Copy>(idx: i32, all: &[T], keep: T) -> T {
    usize::try_from(idx).ok().and_then(|i| all.get(i).copied()).unwrap_or(keep)
}

fn index_of<T: PartialEq>(all: &[T], v: &T) -> i32 {
    all.iter().position(|x| x == v).unwrap_or(0) as i32
}

const LANGS: [Language; 2] = [Language::Id, Language::En];
const STYLES: [IslandStyle; 2] = [IslandStyle::Dynamic, IslandStyle::Notch];
const OPEN_ON: [OpenOn; 2] = [OpenOn::Hover, OpenOn::Click];
const MATERIALS: [Material; 2] = [Material::Dark, Material::Black];
const ANIMATIONS: [Animations; 3] = [Animations::Full, Animations::Reduced, Animations::Off];
const UNITS: [Units; 2] = [Units::Metric, Units::Imperial];
const CORNERS: [CornerAction; 5] = CornerAction::ALL;
/// The picker of the task card's corner: the order of `tasks-corner` (the little screen's pads, top row first).
const TASK_CORNERS: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];
/// `tasks.idle_minutes` is 0..=60 (0 = off).
const TASKS_IDLE_MAX: i32 = 60;
/// The Dock's ranges, the same as `[dock]` in the core: `icon_size` 32..=80 (DIP) and `magnification` 0..=100 (%).
const DOCK_ICON_MIN: u32 = 32;
const DOCK_ICON_MAX: u32 = 80;
const DOCK_MAGNIFICATION_MAX: u32 = 100;

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

impl Form {
    pub fn from_config(c: &Config) -> Form {
        Form {
            general_language: index_of(&LANGS, &c.general.language),
            general_autostart: c.general.autostart,
            general_hotkey_toggle: ss(&c.general.hotkey_toggle),
            general_hotkey_quit: ss(&c.general.hotkey_quit),

            island_style: index_of(&STYLES, &c.island.style),
            island_scale: (c.island.scale * 100.0).round() as i32,
            island_open_on: index_of(&OPEN_ON, &c.island.open_on),
            island_hover_delay: c.island.hover_delay_ms as i32,
            island_hide_fullscreen: c.island.hide_fullscreen,

            appearance_material: index_of(&MATERIALS, &c.appearance.material),
            appearance_accent: ss(c.appearance.accent_rgb().to_hex()),
            appearance_follow_album: c.appearance.follow_album_color,
            appearance_animations: index_of(&ANIMATIONS, &c.appearance.animations),

            media_enabled: c.media.enabled,
            media_lyrics: c.media.lyrics,
            media_lyrics_in_pill: c.media.lyrics_in_pill,
            media_lyrics_word_highlight: c.media.lyrics_word_highlight,
            volume_osd_enabled: c.volume_osd.enabled,
            quicklook_enabled: c.quicklook.enabled,
            quicklook_hotkey: ss(&c.quicklook.hotkey),
            hot_corners_enabled: c.hot_corners.enabled,
            hot_corners_top_left: index_of(&CORNERS, &c.hot_corners.top_left),
            hot_corners_top_right: index_of(&CORNERS, &c.hot_corners.top_right),
            hot_corners_bottom_left: index_of(&CORNERS, &c.hot_corners.bottom_left),
            hot_corners_bottom_right: index_of(&CORNERS, &c.hot_corners.bottom_right),
            control_enabled: c.control.enabled,
            today_enabled: c.today.enabled,
            today_weather: c.today.weather,
            today_city: ss(&c.today.city),
            today_units: index_of(&UNITS, &c.today.units),
            timer_enabled: c.timer.enabled,
            timer_focus: c.timer.focus_minutes as i32,
            timer_break: c.timer.break_minutes as i32,
            timer_hold: c.timer.hold_notifications_in_focus,
            clipboard_enabled: c.clipboard.enabled,
            clipboard_keep_days: c.clipboard.keep_days as i32,
            clipboard_max_items: c.clipboard.max_items as i32,
            clipboard_ignore: ss(join_list(&c.clipboard.ignore_apps)),
            capture_enabled: c.capture.enabled,
            capture_save_dir: ss(&c.capture.save_dir),
            capture_copy: c.capture.copy_to_clipboard,
            shelf_enabled: c.shelf.enabled,
            monitor_enabled: c.monitor.enabled,

            tasks_enabled: c.tasks.enabled,
            tasks_auto_show: c.tasks.auto_show,
            tasks_corner: index_of(&TASK_CORNERS, &c.tasks.corner),
            tasks_idle_minutes: c.tasks.idle_minutes as i32,
            tasks_hotkey: ss(&c.tasks.hotkey),

            dock_enabled: c.dock.enabled,
            dock_icon_size: c.dock.icon_size as i32,
            dock_magnification: c.dock.magnification as i32,
            dock_hide_taskbar: c.dock.hide_taskbar,

            system_battery: c.system.battery,
            system_caps_lock: c.system.caps_lock,
            system_network: c.system.network,
            system_privacy_dots: c.system.privacy_dots,
            system_meeting_mode: c.system.meeting_mode,

            reminders_water: c.reminders.water,
            reminders_water_interval: c.reminders.water_interval_min as i32,
            reminders_water_target: c.reminders.water_target as i32,
            reminders_eye: c.reminders.eye_break,
            reminders_eye_interval: c.reminders.eye_interval_min as i32,
            prayer_enabled: c.prayer.enabled,
            prayer_city: ss(&c.prayer.city),
            prayer_lat: ss(c.prayer.latitude.to_string()),
            prayer_lon: ss(c.prayer.longitude.to_string()),
            prayer_minutes_before: c.prayer.minutes_before as i32,

            ipc_enabled: c.ipc.enabled,
            ipc_ai_cards: c.ipc.ai_cards,
            ipc_max_notifications: c.ipc.max_notifications as i32,
            privacy_hide_body: c.privacy.hide_notification_body_in_meetings,
        }
    }

    /// Write the form onto `cfg`. Text that is not valid (hotkey, colour, coordinates) is
    /// reported in the returned [`Problems`] and the config keeps its current value for it.
    pub fn apply_to(&self, cfg: &mut Config) -> Problems {
        let mut p = Problems::default();

        // --- general
        cfg.general.language = pick(self.general_language, &LANGS, cfg.general.language);
        cfg.general.autostart = self.general_autostart;
        let toggle = Hotkey::parse(self.general_hotkey_toggle.trim());
        let quit = Hotkey::parse(self.general_hotkey_quit.trim());
        match (&toggle, &quit) {
            (Err(e), _) => p.hotkey_toggle = ss(e),
            (_, Err(e)) => p.hotkey_quit = ss(e),
            (Ok(a), Ok(b)) if a == b => p.hotkey_quit = ss("Sama dengan tombol buka/tutup"),
            _ => {}
        }
        // Neither may be a key another feature (launcher, OCR, Tanya AI) already uses.
        if toggle.is_ok()
            && p.hotkey_toggle.is_empty()
            && let Some(other) = hotkey::clash(cfg, Slot::Panel, self.general_hotkey_toggle.trim())
        {
            p.hotkey_toggle = ss(&hotkey::clash_message(other));
        }
        if quit.is_ok()
            && p.hotkey_quit.is_empty()
            && let Some(other) = hotkey::clash(cfg, Slot::Quit, self.general_hotkey_quit.trim())
        {
            p.hotkey_quit = ss(&hotkey::clash_message(other));
        }
        if toggle.is_ok() && p.hotkey_toggle.is_empty() {
            cfg.general.hotkey_toggle = self.general_hotkey_toggle.trim().to_string();
        }
        if quit.is_ok() && p.hotkey_quit.is_empty() {
            cfg.general.hotkey_quit = self.general_hotkey_quit.trim().to_string();
        }

        // --- Quick Look: its own hotkey, also not one another feature uses
        cfg.quicklook.enabled = self.quicklook_enabled;
        let ql = self.quicklook_hotkey.trim();
        match Hotkey::parse(ql) {
            Err(e) => p.quicklook_hotkey = ss(e),
            Ok(_) => match hotkey::clash(cfg, Slot::QuickLook, ql) {
                Some(other) => p.quicklook_hotkey = ss(&hotkey::clash_message(other)),
                None => cfg.quicklook.hotkey = ql.to_string(),
            },
        }

        // --- Mode tugas: the card, its corner, the idle pause, and its own hotkey (not one another feature uses)
        cfg.tasks.enabled = self.tasks_enabled;
        cfg.tasks.auto_show = self.tasks_auto_show;
        cfg.tasks.corner = pick(self.tasks_corner, &TASK_CORNERS, cfg.tasks.corner);
        // Not clamped: 0 means "off", so a number the box should never have produced is no reason to guess one.
        if (0..=TASKS_IDLE_MAX).contains(&self.tasks_idle_minutes) {
            cfg.tasks.idle_minutes = self.tasks_idle_minutes as u32;
        } else {
            p.tasks_idle_minutes = ss(format!("Antara 0 dan {TASKS_IDLE_MAX} menit (0 = mati)"));
        }
        let tk = self.tasks_hotkey.trim();
        match Hotkey::parse(tk) {
            Err(e) => p.tasks_hotkey = ss(e),
            Ok(_) => match hotkey::clash(cfg, Slot::Tasks, tk) {
                Some(other) => p.tasks_hotkey = ss(&hotkey::clash_message(other)),
                None => cfg.tasks.hotkey = tk.to_string(),
            },
        }

        // --- Dock: the switch, "Sembunyikan taskbar Windows", and the two sliders (clamped to the config's ranges)
        cfg.dock.enabled = self.dock_enabled;
        cfg.dock.icon_size = clamp(self.dock_icon_size, DOCK_ICON_MIN, DOCK_ICON_MAX);
        cfg.dock.magnification = clamp(self.dock_magnification, 0, DOCK_MAGNIFICATION_MAX);
        cfg.dock.hide_taskbar = self.dock_hide_taskbar;

        // --- island
        cfg.island.style = pick(self.island_style, &STYLES, cfg.island.style);
        cfg.island.scale = self.island_scale.clamp(75, 130) as f32 / 100.0;
        cfg.island.open_on = pick(self.island_open_on, &OPEN_ON, cfg.island.open_on);
        cfg.island.hover_delay_ms = clamp(self.island_hover_delay, 0, 3000);
        cfg.island.hide_fullscreen = self.island_hide_fullscreen;

        // --- appearance
        cfg.appearance.material = pick(self.appearance_material, &MATERIALS, cfg.appearance.material);
        match Rgb::parse(&self.appearance_accent) {
            Some(rgb) => cfg.appearance.accent = rgb.to_hex(),
            None => p.accent = ss("Pakai format #RRGGBB, mis. #0A84FF"),
        }
        cfg.appearance.follow_album_color = self.appearance_follow_album;
        cfg.appearance.animations = pick(self.appearance_animations, &ANIMATIONS, cfg.appearance.animations);

        // --- features
        cfg.media.enabled = self.media_enabled;
        cfg.media.lyrics = self.media_lyrics;
        cfg.media.lyrics_in_pill = self.media_lyrics_in_pill;
        cfg.media.lyrics_word_highlight = self.media_lyrics_word_highlight;
        cfg.volume_osd.enabled = self.volume_osd_enabled;
        cfg.hot_corners.enabled = self.hot_corners_enabled;
        cfg.hot_corners.top_left = pick(self.hot_corners_top_left, &CORNERS, cfg.hot_corners.top_left);
        cfg.hot_corners.top_right = pick(self.hot_corners_top_right, &CORNERS, cfg.hot_corners.top_right);
        cfg.hot_corners.bottom_left = pick(self.hot_corners_bottom_left, &CORNERS, cfg.hot_corners.bottom_left);
        cfg.hot_corners.bottom_right = pick(self.hot_corners_bottom_right, &CORNERS, cfg.hot_corners.bottom_right);
        cfg.control.enabled = self.control_enabled;
        cfg.today.enabled = self.today_enabled;
        cfg.today.weather = self.today_weather;
        let city = self.today_city.trim();
        // An empty box means "still typing": keep the old city. A new city invalidates the
        // coordinates the island geocoded for the old one, so it looks the new one up.
        if !city.is_empty() && city != cfg.today.city {
            cfg.today.city = city.to_string();
            cfg.today.latitude = None;
            cfg.today.longitude = None;
        }
        cfg.today.units = pick(self.today_units, &UNITS, cfg.today.units);
        cfg.timer.enabled = self.timer_enabled;
        cfg.timer.focus_minutes = clamp(self.timer_focus, 1, 180);
        cfg.timer.break_minutes = clamp(self.timer_break, 1, 60);
        cfg.timer.hold_notifications_in_focus = self.timer_hold;
        cfg.clipboard.enabled = self.clipboard_enabled;
        cfg.clipboard.keep_days = clamp(self.clipboard_keep_days, 1, 365);
        cfg.clipboard.max_items = clamp(self.clipboard_max_items, 5, 500);
        cfg.clipboard.ignore_apps = parse_list(&self.clipboard_ignore);
        cfg.capture.enabled = self.capture_enabled;
        cfg.capture.save_dir = self.capture_save_dir.trim().to_string();
        cfg.capture.copy_to_clipboard = self.capture_copy;
        cfg.shelf.enabled = self.shelf_enabled;
        cfg.monitor.enabled = self.monitor_enabled;

        // --- system pills
        cfg.system.battery = self.system_battery;
        cfg.system.caps_lock = self.system_caps_lock;
        cfg.system.network = self.system_network;
        cfg.system.privacy_dots = self.system_privacy_dots;
        cfg.system.meeting_mode = self.system_meeting_mode;

        // --- reminders + prayer
        cfg.reminders.water = self.reminders_water;
        cfg.reminders.water_interval_min = clamp(self.reminders_water_interval, 5, 480);
        cfg.reminders.water_target = clamp(self.reminders_water_target, 1, 30);
        cfg.reminders.eye_break = self.reminders_eye;
        cfg.reminders.eye_interval_min = clamp(self.reminders_eye_interval, 5, 240);
        cfg.prayer.enabled = self.prayer_enabled;
        let pcity = self.prayer_city.trim();
        if !pcity.is_empty() {
            cfg.prayer.city = pcity.to_string();
        }
        match parse_coord(&self.prayer_lat, 90.0) {
            Ok(v) => cfg.prayer.latitude = v,
            Err(m) => p.prayer_lat = ss(m),
        }
        match parse_coord(&self.prayer_lon, 180.0) {
            Ok(v) => cfg.prayer.longitude = v,
            Err(m) => p.prayer_lon = ss(m),
        }
        cfg.prayer.minutes_before = clamp(self.prayer_minutes_before, 0, 120);

        // --- ipc + privacy
        cfg.ipc.enabled = self.ipc_enabled;
        cfg.ipc.ai_cards = self.ipc_ai_cards;
        cfg.ipc.max_notifications = clamp(self.ipc_max_notifications, 1, 500);
        cfg.privacy.hide_notification_body_in_meetings = self.privacy_hide_body;
        p
    }
}

/// A latitude / longitude typed by hand ("-6.2088", "106,8456").
fn parse_coord(s: &str, limit: f64) -> Result<f64, String> {
    let v: f64 = s.trim().replace(',', ".").parse().map_err(|_| "Bukan angka".to_string())?;
    if !v.is_finite() || v.abs() > limit {
        return Err(format!("Harus antara -{limit} dan {limit}"));
    }
    Ok(v)
}

impl Problems {
    /// True when nothing was rejected.
    pub fn is_clear(&self) -> bool {
        self.hotkey_toggle.is_empty()
            && self.hotkey_quit.is_empty()
            && self.quicklook_hotkey.is_empty()
            && self.tasks_hotkey.is_empty()
            && self.tasks_idle_minutes.is_empty()
            && self.accent.is_empty()
            && self.prayer_lat.is_empty()
            && self.prayer_lon.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moku_core::config::{Dock, Tasks};

    #[test]
    fn form_from_default_config_applies_back_unchanged() {
        let c = Config::default();
        let mut back = Config::default();
        let p = Form::from_config(&c).apply_to(&mut back);
        assert!(p.is_clear());
        assert_eq!(back, c);
    }

    #[test]
    fn form_maps_every_control_to_its_config_field() {
        let mut f = Form::from_config(&Config::default());
        f.general_language = 1;
        f.general_autostart = false;
        f.general_hotkey_toggle = " Ctrl+Alt+K ".into();
        f.general_hotkey_quit = "Ctrl+Alt+Shift+X".into();
        f.island_style = 1;
        f.island_scale = 115;
        f.island_open_on = 1;
        f.island_hover_delay = 900;
        f.island_hide_fullscreen = false;
        f.appearance_material = 1;
        f.appearance_accent = "#bf5af2".into();
        f.appearance_follow_album = false;
        f.appearance_animations = 2;
        f.media_enabled = false;
        f.media_lyrics = false;
        f.media_lyrics_in_pill = true;
        f.media_lyrics_word_highlight = false;
        f.volume_osd_enabled = false;
        f.quicklook_enabled = false;
        f.quicklook_hotkey = "Ctrl+Alt+Q".into();
        f.hot_corners_enabled = true;
        f.hot_corners_top_left = 4;
        f.hot_corners_top_right = 3;
        f.hot_corners_bottom_left = 0;
        f.hot_corners_bottom_right = 99; // out of range: the config keeps what it had
        f.control_enabled = false;
        f.today_enabled = false;
        f.today_weather = false;
        f.today_city = "Bandung".into();
        f.today_units = 1;
        f.timer_enabled = false;
        f.timer_focus = 50;
        f.timer_break = 10;
        f.timer_hold = false;
        f.clipboard_enabled = false;
        f.clipboard_keep_days = 30;
        f.clipboard_max_items = 120;
        f.clipboard_ignore = "KeePassXC.exe; Foo.exe,\nBar.exe ,".into();
        f.capture_enabled = false;
        f.capture_save_dir = r" D:\Shots ".into();
        f.capture_copy = false;
        f.shelf_enabled = false;
        f.monitor_enabled = true;
        f.system_battery = false;
        f.system_caps_lock = false;
        f.system_network = false;
        f.system_privacy_dots = false;
        f.system_meeting_mode = false;
        f.reminders_water = true;
        f.reminders_water_interval = 45;
        f.reminders_water_target = 10;
        f.reminders_eye = true;
        f.reminders_eye_interval = 30;
        f.prayer_enabled = true;
        f.prayer_city = "Makassar".into();
        f.prayer_lat = "-5,1477".into();
        f.prayer_lon = "119.4327".into();
        f.prayer_minutes_before = 15;
        f.ipc_enabled = false;
        f.ipc_ai_cards = false;
        f.ipc_max_notifications = 80;
        f.privacy_hide_body = false;

        let mut c = Config::default();
        let p = f.apply_to(&mut c);
        assert!(p.is_clear());

        assert_eq!(c.general.language, Language::En);
        assert!(!c.general.autostart);
        assert_eq!(c.general.hotkey_toggle, "Ctrl+Alt+K");
        assert_eq!(c.general.hotkey_quit, "Ctrl+Alt+Shift+X");
        assert_eq!(c.island.style, IslandStyle::Notch);
        assert_eq!(c.island.scale, 1.15);
        assert_eq!(c.island.open_on, OpenOn::Click);
        assert_eq!(c.island.hover_delay_ms, 900);
        assert!(!c.island.hide_fullscreen);
        assert_eq!(c.appearance.material, Material::Black);
        assert_eq!(c.appearance.accent, "#BF5AF2");
        assert!(!c.appearance.follow_album_color);
        assert_eq!(c.appearance.animations, Animations::Off);
        assert!(!c.media.enabled && !c.media.lyrics && c.media.lyrics_in_pill && !c.media.lyrics_word_highlight);
        assert!(!c.volume_osd.enabled && !c.control.enabled);
        assert!(!c.quicklook.enabled);
        assert_eq!(c.quicklook.hotkey, "Ctrl+Alt+Q");
        assert!(c.hot_corners.enabled);
        assert_eq!((c.hot_corners.top_left, c.hot_corners.top_right, c.hot_corners.bottom_left), (CornerAction::Launcher, CornerAction::Notifications, CornerAction::Off));
        assert_eq!(c.hot_corners.bottom_right, CornerAction::Desktop, "an index that is not a choice changes nothing");
        assert!(!c.today.enabled && !c.today.weather);
        assert_eq!(c.today.city, "Bandung");
        assert_eq!(c.today.units, Units::Imperial);
        assert!(!c.timer.enabled && !c.timer.hold_notifications_in_focus);
        assert_eq!((c.timer.focus_minutes, c.timer.break_minutes), (50, 10));
        assert!(!c.clipboard.enabled);
        assert_eq!((c.clipboard.keep_days, c.clipboard.max_items), (30, 120));
        assert_eq!(c.clipboard.ignore_apps, vec!["KeePassXC.exe", "Foo.exe", "Bar.exe"]);
        assert!(!c.capture.enabled && !c.capture.copy_to_clipboard);
        assert_eq!(c.capture.save_dir, r"D:\Shots");
        assert!(!c.shelf.enabled && c.monitor.enabled);
        assert!(!c.system.battery && !c.system.caps_lock && !c.system.network && !c.system.privacy_dots && !c.system.meeting_mode);
        assert!(c.reminders.water && c.reminders.eye_break);
        assert_eq!((c.reminders.water_interval_min, c.reminders.water_target, c.reminders.eye_interval_min), (45, 10, 30));
        assert!(c.prayer.enabled);
        assert_eq!(c.prayer.city, "Makassar");
        assert_eq!((c.prayer.latitude, c.prayer.longitude, c.prayer.minutes_before), (-5.1477, 119.4327, 15));
        assert!(!c.ipc.enabled && !c.ipc.ai_cards);
        assert_eq!(c.ipc.max_notifications, 80);
        assert!(!c.privacy.hide_notification_body_in_meetings);

        // And back: the form built from that config shows the same values (accent normalised).
        let f2 = Form::from_config(&c);
        assert_eq!(f2.appearance_accent, "#BF5AF2");
        assert_eq!(f2.island_scale, 115);
        assert_eq!(f2.prayer_lat, "-5.1477");
        assert_eq!(f2.clipboard_ignore, "KeePassXC.exe, Foo.exe, Bar.exe");
        let mut again = Config::default();
        assert!(f2.apply_to(&mut again).is_clear());
        assert_eq!(again, c);
    }

    #[test]
    fn a_key_another_feature_uses_is_refused_for_the_panel_and_quit_hotkeys() {
        let mut c = Config::default();
        let mut f = Form::from_config(&c);
        f.general_hotkey_toggle = "alt+space".into();
        f.general_hotkey_quit = "Ctrl+Alt+T".into();
        let p = f.apply_to(&mut c);
        assert_eq!(p.hotkey_toggle.as_str(), "Sudah dipakai peluncur");
        assert_eq!(p.hotkey_quit.as_str(), "Sudah dipakai OCR");
        assert_eq!((c.general.hotkey_toggle.as_str(), c.general.hotkey_quit.as_str()), ("Alt+M", "Ctrl+Alt+Shift+Q"), "nothing is saved");
        // A switched-off feature holds no key.
        c.ocr.enabled = false;
        let p = f.apply_to(&mut c);
        assert!(p.hotkey_quit.is_empty());
        assert_eq!(c.general.hotkey_quit, "Ctrl+Alt+T");
    }

    #[test]
    fn form_keeps_old_value_and_reports_a_problem_for_bad_text() {
        let mut c = Config::default();
        let mut f = Form::from_config(&c);
        f.general_hotkey_toggle = "Alt+Nope".into();
        f.appearance_accent = "blue".into();
        f.prayer_lat = "abc".into();
        f.prayer_lon = "200".into();
        let p = f.apply_to(&mut c);
        assert!(!p.hotkey_toggle.is_empty() && !p.accent.is_empty() && !p.prayer_lat.is_empty() && !p.prayer_lon.is_empty());
        assert!(p.hotkey_quit.is_empty());
        assert_eq!(c.general.hotkey_toggle, "Alt+M");
        assert_eq!(c.appearance.accent, "#0A84FF");
        assert_eq!(c.prayer.latitude, -6.2088);
        assert_eq!(c.prayer.longitude, 106.8456);

        // Two identical hotkeys: the second one is refused.
        let mut f = Form::from_config(&Config::default());
        f.general_hotkey_quit = "alt+m".into();
        let mut c = Config::default();
        let p = f.apply_to(&mut c);
        assert!(!p.hotkey_quit.is_empty());
        assert_eq!(c.general.hotkey_quit, "Ctrl+Alt+Shift+Q");
    }

    #[test]
    fn form_clamps_numbers_into_the_config_ranges() {
        let mut f = Form::from_config(&Config::default());
        f.island_scale = 500;
        f.island_hover_delay = -5;
        f.timer_focus = 0;
        f.clipboard_max_items = 100_000;
        f.reminders_water_interval = 1;
        f.island_style = 99; // unknown index: keep the current style
        let mut c = Config::default();
        f.apply_to(&mut c);
        assert_eq!(c.island.scale, 1.3);
        assert_eq!(c.island.hover_delay_ms, 0);
        assert_eq!(c.timer.focus_minutes, 1);
        assert_eq!(c.clipboard.max_items, 500);
        assert_eq!(c.reminders.water_interval_min, 5);
        assert_eq!(c.island.style, IslandStyle::Dynamic);
        // The result still survives the core loader without warnings.
        let (back, w) = Config::parse(&c.to_toml());
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back, c);
    }

    #[test]
    fn changing_the_city_clears_geocoded_coordinates_but_other_edits_keep_them() {
        let mut c = Config::default();
        c.today.latitude = Some(-6.2);
        c.today.longitude = Some(106.8);
        let mut f = Form::from_config(&c);
        f.media_lyrics = false;
        f.apply_to(&mut c);
        assert_eq!((c.today.latitude, c.today.longitude), (Some(-6.2), Some(106.8)));

        f.today_city = "Surabaya".into();
        f.apply_to(&mut c);
        assert_eq!(c.today.city, "Surabaya");
        assert_eq!((c.today.latitude, c.today.longitude), (None, None));

        // An emptied box (mid-typing) changes nothing.
        f.today_city = "  ".into();
        f.apply_to(&mut c);
        assert_eq!(c.today.city, "Surabaya");
    }

    // ---- Mode tugas ([tasks]) ---------------------------------------------------------------------

    #[test]
    fn tasks_round_trip() {
        // The defaults come back as they were (a key the form does not touch would show up here).
        let c = Config::default();
        let f = Form::from_config(&c);
        assert_eq!((f.tasks_enabled, f.tasks_auto_show, f.tasks_corner, f.tasks_idle_minutes), (true, true, 1, 5));
        assert_eq!(f.tasks_hotkey.as_str(), "Ctrl+Alt+J");

        // Every key away from its default: load -> form -> save keeps all of them, for every corner.
        for (i, corner) in [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight].into_iter().enumerate() {
            let mut loaded = Config::default();
            loaded.tasks = Tasks { enabled: false, auto_show: false, corner, idle_minutes: 0, hotkey: "Ctrl+Alt+Shift+J".into() };
            let form = Form::from_config(&loaded);
            assert_eq!(form.tasks_corner, i as i32, "{corner:?}: the picker's index is the corner's place in the list");
            let mut saved = Config::default();
            assert!(form.apply_to(&mut saved).is_clear());
            assert_eq!(saved.tasks, loaded.tasks, "{corner:?}");
            // ... and through the file the island reads.
            let (back, warnings) = Config::parse(&saved.to_toml());
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(back.tasks, loaded.tasks, "{corner:?}");
        }

        // The ends of the range, and a hotkey typed with spaces and in lower case (stored as typed, trimmed).
        let mut f = Form::from_config(&Config::default());
        f.tasks_idle_minutes = 60;
        f.tasks_hotkey = " ctrl+alt+shift+j ".into();
        let mut c = Config::default();
        let p = f.apply_to(&mut c);
        assert!(p.is_clear());
        assert_eq!((c.tasks.idle_minutes, c.tasks.hotkey.as_str()), (60, "ctrl+alt+shift+j"));

        // A corner index that is not a choice changes nothing.
        let mut f = Form::from_config(&Config::default());
        f.tasks_corner = 9;
        let mut c = Config::default();
        c.tasks.corner = Corner::BottomLeft;
        f.apply_to(&mut c);
        assert_eq!(c.tasks.corner, Corner::BottomLeft);
    }

    #[test]
    fn tasks_hotkey_conflict_with_ocr_is_reported() {
        let mut c = Config::default();
        let mut f = Form::from_config(&c);
        f.tasks_hotkey = "ctrl+alt+t".into();
        let p = f.apply_to(&mut c);
        assert_eq!(p.tasks_hotkey.as_str(), "Sudah dipakai OCR");
        assert!(!p.is_clear());
        assert_eq!(c.tasks.hotkey, "Ctrl+Alt+J", "nothing is saved");
        // A switched-off feature holds no key.
        c.ocr.enabled = false;
        let p = f.apply_to(&mut c);
        assert!(p.tasks_hotkey.is_empty());
        assert_eq!(c.tasks.hotkey, "ctrl+alt+t");

        // Not a hotkey at all: reported, the old one stays.
        let mut c = Config::default();
        let mut f = Form::from_config(&c);
        f.tasks_hotkey = "Alt+Nope".into();
        let p = f.apply_to(&mut c);
        assert!(!p.tasks_hotkey.is_empty() && !p.is_clear());
        assert_eq!(c.tasks.hotkey, "Ctrl+Alt+J");
    }

    #[test]
    fn the_other_hotkey_fields_know_the_task_cards_key() {
        // Quick Look and the panel / quit keys may not take Ctrl+Alt+J while Mode tugas is on ...
        let mut c = Config::default();
        let mut f = Form::from_config(&c);
        f.quicklook_hotkey = "Ctrl+Alt+J".into();
        f.general_hotkey_quit = "ctrl+alt+j".into();
        let p = f.apply_to(&mut c);
        assert_eq!(p.quicklook_hotkey.as_str(), "Sudah dipakai kartu tugas");
        assert_eq!(p.hotkey_quit.as_str(), "Sudah dipakai kartu tugas");
        assert_eq!((c.quicklook.hotkey.as_str(), c.general.hotkey_quit.as_str()), ("Ctrl+Alt+Space", "Ctrl+Alt+Shift+Q"), "nothing is saved");
        // ... and take it once it is off (the card's own key moves out of the way, or it would clash in turn).
        c.tasks.enabled = false;
        f.tasks_enabled = false;
        f.tasks_hotkey = "Ctrl+Alt+Shift+J".into();
        f.general_hotkey_quit = "Ctrl+Alt+Shift+Q".into();
        let p = f.apply_to(&mut c);
        assert!(p.is_clear(), "{:?} {:?} {:?}", p.quicklook_hotkey, p.hotkey_quit, p.tasks_hotkey);
        assert_eq!(c.quicklook.hotkey, "Ctrl+Alt+J");
    }

    #[test]
    fn idle_minutes_out_of_range_is_a_problem() {
        for bad in [-1, 61, 500] {
            let mut c = Config::default();
            c.tasks.idle_minutes = 12;
            let mut f = Form::from_config(&c);
            f.tasks_idle_minutes = bad;
            let p = f.apply_to(&mut c);
            assert!(!p.tasks_idle_minutes.is_empty(), "{bad}");
            assert!(!p.is_clear(), "{bad}");
            assert_eq!(c.tasks.idle_minutes, 12, "{bad}: the config keeps what it had");
        }
        // 0 (off) and 60 are fine.
        for ok in [0, 1, 60] {
            let mut c = Config::default();
            let mut f = Form::from_config(&c);
            f.tasks_idle_minutes = ok;
            assert!(f.apply_to(&mut c).is_clear(), "{ok}");
            assert_eq!(c.tasks.idle_minutes, ok as u32);
        }
        // The other keys of the section are still taken next to the bad one.
        let mut c = Config::default();
        let mut f = Form::from_config(&c);
        f.tasks_idle_minutes = 99;
        f.tasks_auto_show = false;
        f.apply_to(&mut c);
        assert!(!c.tasks.auto_show);
    }

    // ---- Dock ([dock]) ----------------------------------------------------------------------------

    #[test]
    fn form_roundtrips_dock_fields() {
        // The defaults come back as they were (opt-in, 48 px, 60 %, taskbar hidden once the dock is on).
        let f = Form::from_config(&Config::default());
        assert_eq!((f.dock_enabled, f.dock_icon_size, f.dock_magnification, f.dock_hide_taskbar), (false, 48, 60, true));

        // Every key away from its default, and both ends of both ranges: load -> form -> save keeps all of them,
        // also through the file the island reads.
        for (enabled, icon_size, magnification, hide_taskbar) in [(true, 64, 25, false), (true, 32, 0, true), (false, 80, 100, false)] {
            let mut loaded = Config::default();
            loaded.dock = Dock { enabled, icon_size, magnification, hide_taskbar };
            let form = Form::from_config(&loaded);
            assert_eq!((form.dock_enabled, form.dock_icon_size, form.dock_magnification, form.dock_hide_taskbar), (enabled, icon_size as i32, magnification as i32, hide_taskbar));
            let mut saved = Config::default();
            assert!(form.apply_to(&mut saved).is_clear());
            assert_eq!(saved.dock, loaded.dock);
            let (back, warnings) = Config::parse(&saved.to_toml());
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(back.dock, loaded.dock);
        }

        // The sliders cannot be dragged out of range, but a number that is clamped to the config's bounds is
        // better than one the core loader would throw away (with a warning) for its default.
        for (size, mag, want_size, want_mag) in [(10, -5, 32, 0), (31, 101, 32, 100), (81, 400, 80, 100), (-1, 0, 32, 0), (100_000, 100, 80, 100)] {
            let mut f = Form::from_config(&Config::default());
            f.dock_icon_size = size;
            f.dock_magnification = mag;
            let mut c = Config::default();
            assert!(f.apply_to(&mut c).is_clear(), "{size} {mag}");
            assert_eq!((c.dock.icon_size, c.dock.magnification), (want_size, want_mag), "{size} {mag}");
            let (back, warnings) = Config::parse(&c.to_toml());
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(back.dock, c.dock);
        }

        // The dock keys do not disturb the neighbours: a form of a config with only the dock changed writes back
        // that config and nothing else.
        let mut loaded = Config::default();
        loaded.dock.enabled = true;
        loaded.dock.hide_taskbar = false;
        let mut saved = Config::default();
        assert!(Form::from_config(&loaded).apply_to(&mut saved).is_clear());
        assert_eq!(saved, loaded);
    }

    #[test]
    fn list_and_hotkey_helpers() {
        assert_eq!(parse_list(" a.exe ,, b.exe;c.exe\n"), vec!["a.exe", "b.exe", "c.exe"]);
        assert_eq!(parse_list("   "), Vec::<String>::new());
        assert_eq!(join_list(&["a".into(), "b".into()]), "a, b");
        assert_eq!(hotkey_parts("Ctrl+Alt+Shift+Q"), vec!["Ctrl", "Alt", "Shift", "Q"]);
        assert_eq!(hotkey_parts(""), Vec::<String>::new());
    }
}
