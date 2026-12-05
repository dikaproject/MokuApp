//! Moku Dock: the room it takes at the bottom of the screen, and the taskbar's auto-hide that goes with
//! it.
//!
//! * [`AppBar`] registers a window as an appbar on the bottom edge of the primary monitor
//!   (`ABM_NEW`, `ABM_QUERYPOS`, `ABM_SETPOS`), so maximised windows stop above it. Measured on
//!   Windows 11: with the taskbar visible the system stacks the dock directly above it; with the taskbar
//!   auto-hidden the request ends 2 px above the screen edge ([`REVEAL_STRIP`]), which is granted as
//!   asked and leaves the taskbar's reveal strip free (the two are never on top of each other).
//! * Whatever moves the room (another appbar, the taskbar hiding or showing, a display or DPI change)
//!   arrives as a burst of messages ([`event`]); [`handle_message`] makes one re-placement of it, 100 ms
//!   later, and then compares the taskbar with Moku's record: a change from outside is the user's choice.
//! * [`sync_taskbar`] drives the official auto-hide through `moku_core::taskbar` (record first, restore
//!   always) and, when it does not work on this Windows, opens `ms-settings:taskbar` with a hint.
//!
//! The decisions (where to ask, which message means what, when to hint) are plain code with unit tests;
//! the live part is covered by the ignored test at the bottom (it briefly takes room on the real
//! screen; it never switches the taskbar).

use moku_core::taskbar::{self, Outcome, Step};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SetWindowPos, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE};

use super::DockState;
use super::windows::DEBOUNCE;
use crate::activity::{HEADS_UP_SECS, priority};
use crate::app::{App, WM_APP_APPBAR};
use crate::i18n::tr;
use crate::shell::monitors::IRect;
use crate::ui::*;

/// The callback message of the dock's appbar (the island's own full-screen appbar has `WM_APP_APPBAR`).
pub const WM_DOCK_APPBAR: u32 = WM_APP_APPBAR + 1;

/// The strip of the screen edge the auto-hidden taskbar keeps for itself (it slides up from there when the
/// pointer touches it). The dock stays clear of it.
pub const REVEAL_STRIP: i32 = 2;

/// `SPI_SETWORKAREA`: what `WM_SETTINGCHANGE` carries when the work area changed.
const SPI_SETWORKAREA: usize = 0x2F;

/// What to ask the system for: the bottom strip of `mon`, `h` tall. With the taskbar auto-hidden the
/// strip ends [`REVEAL_STRIP`] above the edge; with it visible it ends at the edge, and the system clips
/// the request to above the taskbar (`ABM_QUERYPOS`).
pub fn request_rect(mon: IRect, h: i32, taskbar_hidden: bool) -> IRect {
    let bottom = if taskbar_hidden { mon.b - REVEAL_STRIP } else { mon.b };
    IRect::new(mon.l, bottom - h, mon.r, bottom)
}

/// What the system granted, with the height asked for: it keeps the edge it granted (`bottom`) and the
/// width, and the strip is `h` tall again (the system may have cut it).
pub fn refit(granted: IRect, h: i32) -> IRect {
    IRect::new(granted.l, granted.b - h, granted.r, granted.b)
}

/// What a window message means for the dock's room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The room may have changed (another appbar, the taskbar hid or showed, the work area, the display
    /// or the DPI changed): place again, once for the whole burst.
    Replace,
    /// A full-screen app took the monitor (`true`) or left it (`false`): the dock hides, or comes back.
    Fullscreen(bool),
}

/// What the message `msg` (`wp`, `lp`), as the appbar window got it, means. Anything else is `None`.
pub fn event(msg: u32, wp: usize, lp: isize) -> Option<Event> {
    match msg {
        WM_DOCK_APPBAR => match wp as u32 {
            ABN_POSCHANGED => Some(Event::Replace),
            ABN_FULLSCREENAPP => Some(Event::Fullscreen(lp != 0)),
            _ => None,
        },
        WM_SETTINGCHANGE if wp == SPI_SETWORKAREA => Some(Event::Replace),
        WM_DISPLAYCHANGE | WM_DPICHANGED => Some(Event::Replace),
        _ => None,
    }
}

/// Does a full-screen app hold the monitor, as far as the dock hides for it? `hint` is what the appbar API
/// said (`ABN_FULLSCREENAPP`), or what the dock still holds of it; `ruled_out` is the island's own filter
/// (`shell::foreground_rules_out_fullscreen`): the desktop (Win+D, a click on it) and an ordinary window
/// with a title bar are not full-screen apps, whatever the shell hints. The hint is asked again when a
/// window comes to the front, so a stale one ends with the next foreground change, as the island's does.
pub fn fullscreen_holds(hint: bool, ruled_out: bool) -> bool {
    hint && !ruled_out
}

/// Does the strip have to be set again (`ABM_SETPOS`)? Not when it is the one the system already has for us: a
/// re-placement that changes nothing says nothing, so the notification it would cause (to every appbar)
/// cannot feed itself.
pub fn needs_setpos(placed: Option<IRect>, granted: IRect) -> bool {
    placed != Some(granted)
}

/// Did the taskbar reconcile change the taskbar's state, so that the room has to be asked for again?
pub fn changes_room(outcome: Outcome) -> bool {
    matches!(outcome, Outcome::Hidden | Outcome::Restored | Outcome::UserChoice)
}

/// Is the user to be told to switch auto-hide on by hand? The switch was just turned on and the taskbar
/// would not hide.
pub fn needs_hint(outcome: Outcome, step: Step) -> bool {
    outcome == Outcome::Failed && step.want_hidden && step.switched_on
}

// ---- the appbar --------------------------------------------------------------------------------------------------

/// The primary monitor's rectangle (physical px): the dock lives there only.
fn primary_monitor() -> Option<IRect> {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(mon, &mut info).as_bool().then(|| IRect::from_rect(info.rcMonitor))
    }
}

/// A window registered as the appbar of the bottom edge. Removed when dropped.
pub struct AppBar {
    hwnd: HWND,
    registered: bool,
    height: i32,
    placed: Option<IRect>,
}

impl AppBar {
    fn data(&self) -> APPBARDATA {
        APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, uCallbackMessage: WM_DOCK_APPBAR, uEdge: ABE_BOTTOM, ..Default::default() }
    }

    /// Register `hwnd` (`ABM_NEW`) and take `height_px` (physical px) at the bottom of the primary monitor
    /// ([`AppBar::place`]). `None` when Explorer refuses. The window is moved to the strip it is granted, so
    /// it should be the window that stands for the room (full width), not a window that floats in it.
    pub fn register(hwnd: HWND, height_px: i32) -> Option<AppBar> {
        let mut bar = AppBar { hwnd, registered: false, height: height_px, placed: None };
        // Harmless when Explorer does not know the window; makes ABM_NEW succeed when it still does (a
        // dock that was not removed, an Explorer that was not told).
        let mut abd = bar.data();
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
            if SHAppBarMessage(ABM_NEW, &mut abd) == 0 {
                log_warn!("dock: appbar registration was refused");
                return None;
            }
        }
        bar.registered = true;
        bar.place(height_px)?;
        Some(bar)
    }

    /// Ask for the strip and move the window onto what is granted: `ABM_QUERYPOS` (the system clips the
    /// request to what is free), the height asked for again, `ABM_SETPOS`, then the window topmost without
    /// activating it. Returns the strip. Called again whenever [`Event::Replace`] comes.
    pub fn place(&mut self, height_px: i32) -> Option<IRect> {
        if !self.registered {
            return None;
        }
        let mon = primary_monitor()?;
        let hidden = taskbar::current() & taskbar::ABS_AUTOHIDE != 0;
        let mut abd = self.data();
        abd.rc = request_rect(mon, height_px, hidden).to_rect();
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc = refit(IRect::from_rect(abd.rc), height_px).to_rect();
            let r = IRect::from_rect(abd.rc);
            if needs_setpos(self.placed, r) {
                SHAppBarMessage(ABM_SETPOS, &mut abd);
            }
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.l, r.t, r.w(), r.h(), SWP_NOACTIVATE);
            self.height = height_px;
            self.placed = Some(r);
            Some(r)
        }
    }

    /// The strip the system granted last (physical px).
    pub fn rect(&self) -> Option<IRect> {
        self.placed
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Explorer restarted (`TaskbarCreated`) and has forgotten the appbar: register and place it again.
    pub fn reregister(&mut self) -> bool {
        self.registered = false;
        self.placed = None;
        let mut abd = self.data();
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
            self.registered = SHAppBarMessage(ABM_NEW, &mut abd) != 0;
        }
        self.registered && self.place(self.height).is_some()
    }

    /// Give the room back (`ABM_REMOVE`; maximised windows grow into it at once). Harmless when called again.
    pub fn remove(&mut self) {
        if !self.registered {
            return;
        }
        self.registered = false;
        self.placed = None;
        let mut abd = self.data();
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
    }
}

impl Drop for AppBar {
    fn drop(&mut self) {
        self.remove();
    }
}

// ---- the dock's side of it (on the UI thread) ---------------------------------------------------------------------

/// Register `hwnd` as the dock's appbar with `height_px`, replacing the one there was. Turn the taskbar
/// hiding on first ([`sync_taskbar`]) so that the strip is asked for in the right place the first time.
pub fn attach(app: &mut App, hwnd: HWND, height_px: i32) -> Option<IRect> {
    detach(app);
    let bar = AppBar::register(hwnd, height_px)?;
    let r = bar.rect();
    app.state_mut::<DockState>().appbar = Some(bar);
    r
}

/// Give the room back. Do it before [`sync_taskbar`] puts the taskbar back, so the taskbar never comes up
/// under a strip that is still reserved.
pub fn detach(app: &mut App) {
    let st = app.state_mut::<DockState>();
    st.appbar_debounce.due();
    if let Some(mut bar) = st.appbar.take() {
        bar.remove();
    }
}

/// A window message of the appbar's window (its callback message, `WM_SETTINGCHANGE`, `WM_DISPLAYCHANGE`,
/// `WM_DPICHANGED`). A burst that moves the room becomes one re-placement 100 ms later. Returns what the
/// message meant, so the dock can hide for a full-screen app.
pub fn handle_message(app: &mut App, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Event> {
    let ev = event(msg, wp.0, lp.0)?;
    if ev == Event::Replace {
        let mut schedule = false;
        {
            let st = app.state_mut::<DockState>();
            if st.appbar.is_none() {
                return Some(ev);
            }
            st.appbar_debounce.poke(|| schedule = true);
        }
        if schedule {
            app.after(DEBOUNCE, replace);
        }
    }
    Some(ev)
}

/// The room may have changed: check the taskbar against the record (an outside change is the user's
/// choice) and ask for the strip again.
fn replace(app: &mut App) {
    app.state_mut::<DockState>().appbar_debounce.due();
    reconcile_now(app);
    place_now(app);
}

fn place_now(app: &mut App) {
    let moved = {
        let Some(bar) = app.state_mut::<DockState>().appbar.as_mut() else { return };
        let h = bar.height();
        bar.place(h).is_some()
    };
    if moved {
        super::changed(app);
    }
}

/// Bring the taskbar in line with the config and the record. `step` and the outcome are for the caller. The
/// dock is "on" as [`super::wanted`] says (enabled, a normal island); paused from the tray the taskbar is given
/// back ([`taskbar::Session::set_paused`]: not a switch the user flipped).
fn reconcile_now(app: &mut App) -> (Outcome, Step) {
    let on = super::wanted(app.config(), super::interactive(app), false).on;
    let (hide, paused) = (app.config().dock.hide_taskbar, app.is_paused());
    let session = &mut app.state_mut::<DockState>().taskbar;
    session.set_paused(paused);
    // The first turn of a run drops a record left by a run that died ([`taskbar::drop_stale_record`]).
    let (outcome, step) = session.sync(&taskbar::System, &taskbar::file(), on, hide);
    match outcome {
        Outcome::Hidden => log_info!("dock: the taskbar is hidden (auto-hide), to be put back"),
        Outcome::Restored => log_info!("dock: the taskbar is back as it was"),
        Outcome::UserChoice => log_info!("dock: the taskbar's auto-hide was changed from outside; left as the user has it"),
        Outcome::AlreadyHidden => log_info!("dock: the taskbar hides itself already; not touched"),
        Outcome::Failed => log_warn!("dock: the taskbar could not be switched (wanted hidden: {})", step.want_hidden),
        Outcome::Unchanged => {}
    }
    if needs_hint(outcome, step) {
        hint(app);
    }
    (outcome, step)
}

/// This Windows would not hide the taskbar: show where to do it by hand.
fn hint(app: &mut App) {
    super::act::open_uri("ms-settings:taskbar");
    app.alert("dock.taskbar", priority::HEADS_UP, HEADS_UP_SECS, |_| {
        pill([icon(icons::INFO).color(color::ORANGE), text(tr("Nyalakan 'Sembunyikan taskbar otomatis' di Pengaturan Windows", "Turn on 'Automatically hide the taskbar' in Windows Settings")).semibold()])
    });
}

/// Put the taskbar where the config wants it: hidden while the dock is on and "hide the taskbar" is on
/// (unless the user took it back during this run), as it was otherwise. Call it at start, on every config
/// change, and after the appbar was removed. Moves the strip when the taskbar moved.
pub fn sync_taskbar(app: &mut App) {
    let (outcome, _) = reconcile_now(app);
    if changes_room(outcome) {
        place_now(app);
    }
}

/// `TaskbarCreated`: Explorer was restarted, or it re-created its taskbar (a DPI change). After a restart the
/// new taskbar knows nothing of what Moku did to the old one (the auto-hide was never saved), so the record
/// of it is stale and the user did not undo anything; but the same Explorer still has the auto-hide Moku set,
/// and its record must stay or nothing could put it back. The taskbar is read first
/// ([`taskbar::drop_stale_record`]); the record goes only when it does not read hidden. Then forget what
/// this run knew of the user, register the room again and bring the taskbar in line with the config. The
/// dock's window calls this when it gets the registered message.
pub fn on_taskbar_created(app: &mut App) {
    if taskbar::drop_stale_record(&taskbar::System, &taskbar::file()) {
        log_info!("dock: Explorer has a new taskbar; the record of the old one is dropped");
    }
    app.state_mut::<DockState>().taskbar.forget();
    if let Some(bar) = app.state_mut::<DockState>().appbar.as_mut()
        && !bar.reregister()
    {
        log_warn!("dock: the appbar could not be registered again after Explorer restarted");
    }
    sync_taskbar(app);
}

/// Put the taskbar back if Moku changed it, now and whatever the config says (a normal exit, a data
/// reset). The taskbar stays as it is for the rest of the run: the dock does not hide it again unless it
/// is turned off and on.
pub fn restore_taskbar(app: &mut App) {
    let outcome = taskbar::restore(&taskbar::System, &taskbar::file());
    app.state_mut::<DockState>().taskbar.note(Outcome::UserChoice);
    log_info!("dock: restoring the taskbar: {outcome:?}");
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: IRect = IRect::new(0, 0, 1920, 1080);

    #[test]
    fn the_room_is_asked_for_at_the_bottom_and_clear_of_the_reveal_strip() {
        // Taskbar visible: the bottom strip of the monitor; the system clips it to above the taskbar.
        assert_eq!(request_rect(MON, 80, false), IRect::new(0, 1000, 1920, 1080));
        // Taskbar auto-hidden: 2 px short of the edge, so the pointer can still reach the taskbar's strip.
        assert_eq!(request_rect(MON, 80, true), IRect::new(0, 998, 1920, 1078));
        assert_eq!(REVEAL_STRIP, 2);
        // A monitor that does not start at the origin (the primary one need not).
        assert_eq!(request_rect(IRect::new(-1920, -200, 0, 880), 64, true), IRect::new(-1920, 814, 0, 878));
        // Whatever the height, the strip is that tall.
        for h in [1, 48, 120, 400] {
            assert_eq!(request_rect(MON, h, false).h(), h);
            assert_eq!(request_rect(MON, h, true).h(), h);
        }
    }

    #[test]
    fn the_height_is_fitted_again_after_the_system_cut_the_request() {
        // Visible taskbar (48 px): the system cut the bottom of the request off at the taskbar and left the
        // top where it was; the dock still wants its 80 px, directly above the taskbar.
        let granted = IRect::new(0, 1000, 1920, 1032);
        assert_eq!(refit(granted, 80), IRect::new(0, 952, 1920, 1032));
        // Granted as asked (auto-hidden taskbar): unchanged.
        assert_eq!(refit(IRect::new(0, 998, 1920, 1078), 80), IRect::new(0, 998, 1920, 1078));
        // The width the system granted is kept.
        assert_eq!(refit(IRect::new(10, 900, 1900, 1032), 50), IRect::new(10, 982, 1900, 1032));
    }

    #[test]
    fn the_dock_hides_for_a_full_screen_app_but_not_for_the_desktop_or_an_ordinary_window() {
        // (hint, the foreground rules it out) -> the dock hides
        assert!(fullscreen_holds(true, false), "a game, a video, a slide show: hide");
        assert!(!fullscreen_holds(true, true), "Win+D or a click on the desktop: the shell hints full screen, the desktop is no such app");
        assert!(!fullscreen_holds(false, false) && !fullscreen_holds(false, true), "no hint, no hiding");
        // The same rule is what a foreground change applies to a hint held from before.
        let mut held = fullscreen_holds(true, false);
        assert!(held);
        held = fullscreen_holds(held, true);
        assert!(!held, "the desktop came to the front: the stale hint ends");
        held = fullscreen_holds(held, false);
        assert!(!held, "and it does not come back by itself: only the shell's next hint can bring it");
    }

    #[test]
    fn a_strip_that_did_not_move_is_not_set_again() {
        let r = IRect::new(0, 942, 1920, 1032);
        assert!(needs_setpos(None, r), "the first time");
        assert!(!needs_setpos(Some(r), r), "the same strip: nothing to say");
        assert!(needs_setpos(Some(IRect::new(0, 998, 1920, 1078)), r), "the taskbar showed: the strip moved");
        assert!(needs_setpos(Some(IRect::new(0, 942, 1920, 1032)), IRect::new(0, 942, 1600, 1032)), "the width changed (a display change)");
    }

    #[test]
    fn a_burst_of_messages_that_move_the_room_means_place_again_and_a_full_screen_app_means_hide() {
        // The callback: the position changed (a burst of 2 to 5 of these arrives at once).
        assert_eq!(event(WM_DOCK_APPBAR, ABN_POSCHANGED as usize, 0), Some(Event::Replace));
        assert_eq!(event(WM_DOCK_APPBAR, ABN_FULLSCREENAPP as usize, 1), Some(Event::Fullscreen(true)));
        assert_eq!(event(WM_DOCK_APPBAR, ABN_FULLSCREENAPP as usize, 0), Some(Event::Fullscreen(false)));
        // Another notification of the appbar API (state change, window arrange) is not ours to act on.
        assert_eq!(event(WM_DOCK_APPBAR, 0, 0), None);
        assert_eq!(event(WM_DOCK_APPBAR, 3, 0), None);
        // The work area changed (wParam 0x2F), the display changed, the DPI changed.
        assert_eq!(event(WM_SETTINGCHANGE, 0x2F, 0), Some(Event::Replace));
        assert_eq!(event(WM_DISPLAYCHANGE, 32, 0), Some(Event::Replace));
        assert_eq!(event(WM_DPICHANGED, 0, 0), Some(Event::Replace));
        // Any other setting that changed (the theme, the locale ...), and unrelated messages, are nothing.
        assert_eq!(event(WM_SETTINGCHANGE, 0x2A, 0), None);
        assert_eq!(event(WM_SETTINGCHANGE, 0, 0), None);
        assert_eq!(event(0x0001, ABN_POSCHANGED as usize, 0), None);
        assert_eq!(event(WM_APP_APPBAR, ABN_POSCHANGED as usize, 0), None, "the island's own appbar is another message");
        assert_ne!(WM_DOCK_APPBAR, WM_APP_APPBAR);
    }

    #[test]
    fn the_room_is_asked_again_only_when_the_taskbar_moved_and_the_user_is_told_only_when_they_switched_it_on() {
        for o in [Outcome::Hidden, Outcome::Restored, Outcome::UserChoice] {
            assert!(changes_room(o), "{o:?}");
        }
        for o in [Outcome::Unchanged, Outcome::AlreadyHidden, Outcome::Failed] {
            assert!(!changes_room(o), "{o:?}");
        }
        let at_start = Step { want_hidden: true, switched_on: false, first: true };
        let switched = Step { want_hidden: true, switched_on: true, first: false };
        // It did not work: a hint, when the user had just asked for it; silently at start-up.
        assert!(needs_hint(Outcome::Failed, switched));
        assert!(!needs_hint(Outcome::Failed, at_start), "never at every start");
        // A restore that failed is not a switch the user is waiting on; a success needs no hint.
        assert!(!needs_hint(Outcome::Failed, Step { want_hidden: false, switched_on: false, first: false }));
        assert!(!needs_hint(Outcome::Failed, Step { want_hidden: false, switched_on: true, first: false }));
        for o in [Outcome::Hidden, Outcome::Unchanged, Outcome::AlreadyHidden, Outcome::Restored, Outcome::UserChoice] {
            assert!(!needs_hint(o, switched), "{o:?}");
        }
    }

    /// LIVE (run by hand with `--ignored`): the appbar takes room from the work area of the primary monitor
    /// and gives all of it back. The taskbar is left visible and never switched; the room is held for well
    /// under a second.
    #[test]
    #[ignore = "live: briefly shrinks the work area of the primary monitor"]
    fn live_appbar_reserves_room_and_gives_all_of_it_back() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, RegisterClassW, SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };
        use windows::core::w;

        fn work_area() -> RECT {
            let mut r = RECT::default();
            unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut r as *mut RECT as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).unwrap() };
            r
        }

        let before = work_area();
        let taskbar_state = taskbar::current();
        const H: i32 = 90;
        let (reserved, hwnd) = unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let wc = WNDCLASSW { lpfnWndProc: Some(probe_proc), hInstance: inst.into(), lpszClassName: w!("MokuDockAppbarProbe"), ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, w!("MokuDockAppbarProbe"), w!("probe"), WS_POPUP, 0, 0, 10, 10, None, None, Some(inst.into()), None).unwrap();
            let mut bar = AppBar::register(hwnd, H).expect("the appbar registers");
            let placed = bar.rect().expect("a strip was granted");
            let during = work_area();
            // Give it back through the explicit path first (a second remove is harmless), then drop.
            bar.remove();
            bar.remove();
            drop(bar);
            ((placed, during), hwnd)
        };
        let (placed, during) = reserved;
        let after = work_area();
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        println!("live appbar: work area (l,t,r,b) before ({},{},{},{}), during ({},{},{},{}), after ({},{},{},{}); strip {placed:?}; taskbar state {taskbar_state}", before.left, before.top, before.right, before.bottom, during.left, during.top, during.right, during.bottom, after.left, after.top, after.right, after.bottom);
        assert_eq!(after, before, "the work area is exactly what it was");
        assert_eq!(taskbar::current(), taskbar_state, "the taskbar was never touched");
        assert_eq!(placed.h(), H, "the strip is as tall as asked: {placed:?}");
        assert_eq!(during.bottom, placed.t, "the work area ends where the strip begins: {during:?} vs {placed:?}");
        assert!(during.bottom < before.bottom, "the work area shrank: {before:?} -> {during:?}");
        assert_eq!(before.bottom - during.bottom, H, "by the height of the strip (the taskbar is visible, so the strip sits directly above it)");
    }

    extern "system" fn probe_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> windows::Win32::Foundation::LRESULT {
        unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wp, lp) }
    }
}
