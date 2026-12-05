//! Moku Dock (1.0): a Mac-style glass dock at the bottom of the screen.
//!
//! So far: the pure model ([`model`]: which icons, in what order, how they grow, what a click
//! does), the pins file ([`pins`], with the first run's import of the taskbar pins), the 128 px icon
//! cache ([`icons`]), the window tracker ([`windows`]), what a click does to Windows and the bounce
//! of a launching icon ([`act`]), the reading of `.lnk` pins ([`lnk`]) and the room the dock takes
//! with the taskbar auto-hide that Moku always puts back ([`appbar`]), and the glass dock itself
//! ([`view`], with the native right-click [`menu`]). The Dock section of the settings (Sistem) and the "Dock"
//! switch of the tray menu (`shell/tray.rs`) set `[dock] enabled`; the handlers here follow the config.
//!
//! `[dock] enabled = false` is the default, and with it off every handler of this feature returns at
//! once: nothing is tracked, hooked or drawn.

pub mod act;
pub mod appbar;
pub mod icons;
pub mod lnk;
pub mod menu;
pub mod model;
pub mod pins;
pub mod view;
pub mod windows;

use moku_core::Config;

use crate::app::{App, RunMode};
use crate::i18n::tr;
use crate::registry::*;
use icons::IconCache;
use model::{AppKey, Click, Item, Pin};

/// What the dock keeps in memory.
#[derive(Default)]
pub struct DockState {
    /// The pinned apps, in order (read from `dock.json` when the dock is turned on).
    pub pins: Vec<Pin>,
    /// The 128 px icons of the items on show ([`icons`]).
    pub icons: IconCache,
    /// The window tracker, while the dock is on.
    pub tracker: Option<windows::Tracker>,
    /// What the `.lnk` pins point at.
    pub lnks: lnk::LnkCache,
    /// The icons that are bouncing: apps that were launched and have not shown a window.
    pub bounces: act::Bounces,
    /// The room the dock takes at the bottom of the screen (its strip window is registered by the view).
    pub appbar: Option<appbar::AppBar>,
    /// The glass dock on screen, while the dock is on ([`view`]).
    pub view: Option<view::DockView>,
    /// Re-placements of the appbar that are due: a burst of messages is one.
    pub appbar_debounce: windows::Debounce,
    /// What this run has learned about the taskbar (the user undid Moku's auto-hide: not hidden again).
    pub taskbar: moku_core::taskbar::Session,
    /// The window that was in front before the menu's "Jendela baru", while that launch is on its way: it gets the
    /// foreground back if the launch fails ([`act::remember_foreground`]).
    pub foreground_back: Option<isize>,
    /// The Notepad windows there were when a debug launch began, so a debug close touches only what that
    /// launch made (and nothing at all when there was no launch).
    debug_baseline: Option<Vec<isize>>,
}

/// What the config asks of the dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
    /// The dock is on: track windows, show pins.
    pub on: bool,
}

/// The dock is on when the config says so, in a normal island (`interactive`: `--state` and `--demo` run next
/// to the real island and never touch the taskbar, the room or the windows) and not while the island is
/// `paused` from the tray (the dock is gone then, and it gives the room and the taskbar back). Pure.
pub fn wanted(cfg: &Config, interactive: bool, paused: bool) -> Wanted {
    Wanted { on: cfg.dock.enabled && interactive && !paused }
}

/// [`wanted`] for this island, now.
fn wanted_now(app: &App) -> Wanted {
    wanted(app.config(), interactive(app), app.is_paused())
}

/// A normal island (not `--state` / `--demo`).
fn interactive(app: &App) -> bool {
    app.run_mode == RunMode::Interactive
}

pub fn register(r: &mut Registry) {
    r.add_state(DockState::default());
    r.on_config(on_config);
    r.on_exit(on_exit);
    r.on_event(on_event);
    r.on_action("dock", on_action);
}

/// The icons of the dock now: the pins, then what runs and is not pinned ([`model::items`]), from the
/// tracker's windows and the `.lnk` links already read. While a link is still being read the running
/// apps wait (a pin that is a link would otherwise show up twice for a moment).
pub fn current_items(app: &App) -> Vec<Item> {
    let st = app.state::<DockState>();
    let (wins, fg) = match &st.tracker {
        Some(t) if !st.lnks.pending() => (t.windows(), t.foreground()),
        _ => (&[][..], None),
    };
    model::items(&st.pins, wins, fg, |p| st.lnks.get(p))
}

/// What the dock's inputs (windows, pins, links, icons, bounces, the room) just did: ask for the icons
/// that are missing and draw the dock again.
pub fn changed(app: &mut App) {
    let items = current_items(app);
    let running = items.iter().filter(|i| !i.windows.is_empty()).count();
    log_info!("dock: {} icon(s), {} running", items.len(), running);
    let asks = icon_asks(app, &items);
    IconCache::request(app, &asks);
    view::update(app, &items);
}

/// What the icon cache is asked for: each item's key, and, for an app keyed by an AUMID that is running, the
/// image of its process to look at when the AUMID gives no icon ([`model::image_fallback`]).
fn icon_asks(app: &App, items: &[Item]) -> Vec<icons::Ask> {
    let wins = app.state::<DockState>().tracker.as_ref().map_or(&[][..], |t| t.windows());
    items
        .iter()
        .map(|it| icons::Ask { key: it.key.clone(), fallback: it.windows.iter().find_map(|h| wins.iter().find(|w| w.hwnd == *h)).and_then(|w| model::image_fallback(&it.key, &w.image)) })
        .collect()
}

/// Turn the dock on: the pins (the first time, the taskbar's), then the window tracker. The view comes
/// after the taskbar was brought in line ([`on_config`]).
fn start(app: &mut App) {
    load_pins(app);
    windows::start(app);
}

fn stop(app: &mut App) {
    // The room first, then the taskbar (the caller's `sync_taskbar`): it never comes up under a strip that
    // is still reserved. The strip window is the view's, so the view goes with it.
    view::teardown(app);
    appbar::detach(app);
    windows::stop(app);
    app.state_mut::<DockState>().bounces = act::Bounces::default();
}

/// The pins of a dock turned on for the first time (no `dock.json` yet): the taskbar's pinned apps,
/// read-only; none: File Explorer.
fn first_run_pins() -> Vec<Pin> {
    let lnks = pins::taskbar_pins_dir().map(|d| pins::read_taskbar_lnks(&d)).unwrap_or_default();
    pins::import(lnks, tr("Penjelajah File", "File Explorer"), &pins::explorer_exe())
}

/// The pins after "Hapus semua data": a dock that is `on` starts over like a first run (`first_run`: the taskbar's
/// pins, or File Explorer); one that is off holds none (it reads them when it is turned on). Pure.
fn pins_after_reset(on: bool, first_run: impl FnOnce() -> Vec<Pin>) -> Vec<Pin> {
    if on { first_run() } else { vec![] }
}

/// Read `dock.json`, or, when there is none (the first run), import the taskbar's pins and write the file.
fn load_pins(app: &mut App) {
    let f = pins::file();
    let list = if f.exists() {
        pins::load(&f)
    } else {
        let list = first_run_pins();
        match pins::save(&f, &list) {
            Ok(()) => log_info!("dock: first run, {} pin(s) imported from the taskbar", list.len()),
            Err(e) => log_warn!("dock: cannot write dock.json: {e}"),
        }
        list
    };
    app.state_mut::<DockState>().pins = list;
    refresh_lnks(app);
}

/// Read the `.lnk` pins (on a worker) that have not been read.
pub fn refresh_lnks(app: &mut App) {
    let lnks: Vec<String> = app.state::<DockState>().pins.iter().filter(|p| p.target.trim().to_ascii_lowercase().ends_with(".lnk")).map(|p| p.target.clone()).collect();
    lnk::LnkCache::request(app, &lnks);
}

fn on_config(app: &mut App) {
    // `--state` / `--demo`: the real island owns the taskbar and the room; this one never touches them.
    if !interactive(app) {
        return;
    }
    let on = wanted_now(app).on;
    let running = app.state::<DockState>().tracker.is_some();
    match (on, running) {
        (true, false) => start(app),
        (false, true) => stop(app),
        _ => {}
    }
    // The taskbar follows the config: hidden while the dock is on and asks for it, put back otherwise (also
    // what a crashed run left behind, found in the record).
    appbar::sync_taskbar(app);
    // The glass dock, after the taskbar: its room is asked for in the right place the first time. A change of
    // the icon size or the animation setting builds it again; the magnification is read live.
    if on {
        view::ensure(app);
    }
}

/// Quit (tray, hotkey, logoff): the room and the taskbar are given back, whatever the config says.
fn on_exit(app: &mut App) {
    if !interactive(app) {
        return;
    }
    stop(app);
    appbar::restore_taskbar(app);
}

fn on_event(app: &mut App, ev: &AppEvent) {
    if !interactive(app) {
        return;
    }
    match ev {
        // Paused from the tray (or resumed): the dock is gone and gives the room and the taskbar back, or it
        // comes back and takes them again. The same turn as a change of the config.
        AppEvent::Paused(_) => on_config(app),
        AppEvent::DataCleared => {
            // The reset deletes `dock-taskbar.json`: the taskbar goes back first.
            appbar::restore_taskbar(app);
            app.cancel_save("dock");
            // The dock that stays on is not left empty: it shows what a restart would (`dock.json` is deleted right
            // after this event, so reading it would bring the old pins back; the first run's import does not).
            let list = pins_after_reset(wanted_now(app).on, first_run_pins);
            let st = app.state_mut::<DockState>();
            st.pins = list;
            st.lnks = lnk::LnkCache::default();
            st.bounces = act::Bounces::default();
            refresh_lnks(app);
            changed(app);
        }
        // The island is shown or hidden (a full-screen app, a pause, a capture): so is the dock.
        AppEvent::Visibility(_) => view::sync_visibility(app),
        // The display or the DPI changed: the dock lives on the primary monitor, at its scale.
        AppEvent::DisplayChanged => view::on_display_changed(app),
        _ => {}
    }
}

// ---- debug actions (MOKU_DEBUG=1 only): live checks of the tracker and of act ---------------------------------

/// Notepad, as a packaged app (the shell's AppsFolder entry of this Windows).
const NOTEPAD_AUMID: &str = "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App";

/// Notepad as the classic program (its path), the other way a click can come to start it.
fn notepad_exe_key() -> AppKey {
    AppKey::path(&format!(r"{}\System32\notepad.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())))
}

/// The dock's item for Notepad: the running one, or one made for the occasion.
fn notepad_item(app: &App, by_exe: bool) -> Item {
    let key = if by_exe { notepad_exe_key() } else { AppKey::aumid(NOTEPAD_AUMID) };
    current_items(app).into_iter().find(|i| i.key.same_app(&key)).unwrap_or(Item { key, name: "Notepad".into(), pinned: None, windows: vec![], foreground: false, flashing: false })
}

/// Every Notepad window the dock sees, whichever way it is keyed.
fn notepad_windows(app: &App) -> Vec<isize> {
    let keys = [AppKey::aumid(NOTEPAD_AUMID), notepad_exe_key()];
    current_items(app).into_iter().filter(|i| keys.iter().any(|k| k.same_app(&i.key))).flat_map(|i| i.windows).collect()
}

fn on_action(app: &mut App, ev: &ActionEvent) {
    match ev.name() {
        "debug_snapshot" => {
            let (wins, st) = windows::snapshot_with_stats();
            let (n, apps) = windows::counts(&wins);
            let items = current_items(app);
            let running = items.iter().filter(|i| !i.windows.is_empty()).count();
            let tracked = app.state::<DockState>().tracker.as_ref().map(|t| windows::counts(t.windows()));
            log_info!(
                "dock debug: snapshot: {n} window(s) in {apps} app(s); {} top-level, {} visible, {} excluded, {} us; tracker {tracked:?}; items {} ({running} running); bouncing {}",
                st.top_level,
                st.visible,
                st.excluded,
                st.micros,
                items.len(),
                app.state::<DockState>().bounces.active().len()
            );
        }
        // What the model made of the pins and the windows: counts and the kind of each key (never a title).
        "debug_items" => {
            let st = app.state::<DockState>();
            let kind = |k: &AppKey| match k {
                AppKey::Aumid(_) => "aumid",
                AppKey::Path(p) if p.ends_with(".lnk") => "lnk",
                AppKey::Path(_) => "path",
            };
            let stem = |k: &AppKey| match k {
                AppKey::Path(p) => p.rsplit('\\').next().unwrap_or("").to_string(),
                AppKey::Aumid(a) => a.split('!').next().unwrap_or("").to_string(),
            };
            for (i, p) in st.pins.iter().enumerate() {
                let r = st.lnks.get(&p.target);
                log_info!("dock debug: pin {i}: {} {}", kind(&p.key()), match &r {
                    Some(t) => format!("-> aumid {} path {} ({})", t.aumid.is_some(), t.path.is_some(), t.path.as_deref().map(|f| stem(&AppKey::path(f))).unwrap_or_default()),
                    None => "unresolved".to_string(),
                });
            }
            for it in current_items(app) {
                log_info!("dock debug: item {} {} pinned={:?} windows={}", kind(&it.key), stem(&it.key), it.pinned, it.windows.len());
            }
        }
        // Launch Notepad through `act` (the only app the live checks may start). `:exe` goes by its path.
        "debug_notepad_open" => {
            let item = notepad_item(app, ev.arg() == Some("exe"));
            let before = notepad_windows(app);
            app.state_mut::<DockState>().debug_baseline = Some(before);
            let bounce = act::run(app, &item, if item.windows.is_empty() { Click::Launch } else { Click::NewInstance });
            log_info!("dock debug: notepad launch asked ({} window(s) before), bounce {}", item.windows.len(), if bounce.is_some() { "started" } else { "not started" });
        }
        // Close the Notepad windows that were not there when `debug_notepad_open` ran (never an older one).
        "debug_notepad_close" => {
            let Some(baseline) = app.state::<DockState>().debug_baseline.clone() else {
                log_info!("dock debug: no notepad launch to close");
                return;
            };
            let mut closed = 0;
            for key in [AppKey::aumid(NOTEPAD_AUMID), notepad_exe_key()] {
                if let Some(mut item) = current_items(app).into_iter().find(|i| i.key.same_app(&key)) {
                    item.windows.retain(|h| !baseline.contains(h));
                    closed += act::close(&item);
                }
            }
            log_info!("dock debug: notepad close asked for {closed} new window(s)");
        }
        // The view's: hover, click, drag, menu, scale ... played through the dock's own code path.
        name => {
            view::debug(app, name, ev.arg());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::TypeId;

    /// Registering the dock adds its state and the handlers that turn it on and off: no service, tab,
    /// IPC handler or window message. With `[dock] enabled = false` (the default) every handler
    /// returns at once, so nothing in the island changes.
    #[test]
    fn registering_the_dock_adds_state_and_handlers_but_no_service_tab_or_message() {
        let mut r = Registry::default();
        register(&mut r);
        assert!(r.states.contains_key(&TypeId::of::<DockState>()));
        assert_eq!(r.states.len(), 1);
        assert!(r.tabs.is_empty() && r.ipc.is_empty() && r.messages.is_empty() && r.services.is_empty());
        assert!(r.start.is_empty() && r.flush.is_empty());
        assert_eq!((r.config.len(), r.exit.len(), r.events.len()), (1, 1, 1));
        assert_eq!(r.actions.keys().collect::<Vec<_>>(), ["dock"]);
        let cfg = moku_core::Config::default();
        assert!(!cfg.dock.enabled);
        assert_eq!(wanted(&cfg, true, false), Wanted { on: false });
        let mut on = cfg;
        on.dock.enabled = true;
        assert_eq!(wanted(&on, true, false), Wanted { on: true });
    }

    /// After a data reset a dock that stays on starts over from the taskbar's pins instead of staying empty; one that
    /// is off holds none and reads nothing.
    #[test]
    fn after_a_data_reset_a_dock_that_stays_on_is_not_left_empty() {
        let first = || vec![Pin { name: "Explorer".into(), target: r"C:\Windows\explorer.exe".into() }];
        assert_eq!(pins_after_reset(true, first).len(), 1);
        let mut asked = false;
        assert!(
            pins_after_reset(false, || {
                asked = true;
                first()
            })
            .is_empty()
        );
        assert!(!asked, "an off dock does not even read the taskbar's folder");
    }

    /// The dock is on only for a normal island that is not paused: `--state` / `--demo` never touch the taskbar,
    /// and a tray pause gives the room and the taskbar back.
    #[test]
    fn the_dock_is_wanted_only_in_a_normal_island_that_is_not_paused() {
        let mut cfg = moku_core::Config::default();
        for (enabled, interactive, paused, want) in [
            (true, true, false, true),
            (true, true, true, false),
            (true, false, false, false),
            (true, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            (false, false, false, false),
        ] {
            cfg.dock.enabled = enabled;
            assert_eq!(wanted(&cfg, interactive, paused).on, want, "enabled {enabled} interactive {interactive} paused {paused}");
        }
    }
}
