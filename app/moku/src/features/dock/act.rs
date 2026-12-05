//! Moku Dock: what a click does to Windows (launch, activate, minimise, close), and the bounce an
//! app shows from its launch until its window appears.
//!
//! Nothing here can wait on another app. Starting something blocks, so it runs on a worker thread
//! (like the launcher's); a window is restored with `ShowWindowAsync`, brought forward with
//! `SetForegroundWindow` (the foreground belongs to whoever got the last input, and that is the
//! dock: a click on a `WS_EX_NOACTIVATE` window does not take the foreground, but it is still the
//! last input), minimised with `ShowWindowAsync` and closed with `PostMessage(WM_CLOSE)`. No
//! `SendMessage` to another process's window, ever.

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetProcessId};
use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, PostMessageW, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindowAsync, SwitchToThisWindow, WM_CLOSE};
use windows::core::{HSTRING, PCWSTR, w};

use super::DockState;
use super::model::{AppKey, Click, Item, Pin};
use crate::app::{App, Ui};
use crate::features::launcher::{Launched, Target, launch};
use crate::helper::icon::Com;

/// How long an icon bounces for an app that has not shown a window.
pub const BOUNCE_MAX: Duration = Duration::from_secs(5);

// ---- the bounce (pure) -----------------------------------------------------------------------------

/// An app that was launched and has not shown its window yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bounce {
    pub key: AppKey,
    pub since: Instant,
    /// How many windows the app had when it was launched (more than none for a new instance of a
    /// running app): the bounce ends when it has more.
    pub windows_before: usize,
}

/// The icons that are bouncing.
#[derive(Debug, Default)]
pub struct Bounces(Vec<Bounce>);

impl Bounces {
    /// `key` was launched at `now`, with `windows_before` windows. Launching it again starts again.
    pub fn start(&mut self, key: AppKey, windows_before: usize, now: Instant) {
        self.0.retain(|b| !b.key.same_app(&key));
        self.0.push(Bounce { key, since: now, windows_before });
    }

    pub fn is_bouncing(&self, key: &AppKey) -> bool {
        self.0.iter().any(|b| b.key.same_app(key))
    }

    /// Stop what has ended: the app has more windows than it had at launch (`window_count` says how
    /// many it has), or [`BOUNCE_MAX`] has passed. True when something stopped (the dock redraws).
    pub fn update(&mut self, window_count: impl Fn(&AppKey) -> usize, now: Instant) -> bool {
        let before = self.0.len();
        self.0.retain(|b| window_count(&b.key) <= b.windows_before && now.saturating_duration_since(b.since) < BOUNCE_MAX);
        self.0.len() != before
    }

    /// Stop one app's bounce (its launch failed).
    pub fn stop(&mut self, key: &AppKey) -> bool {
        let before = self.0.len();
        self.0.retain(|b| !b.key.same_app(key));
        self.0.len() != before
    }

    pub fn active(&self) -> &[Bounce] {
        &self.0
    }
}

// ---- how to launch (pure) ------------------------------------------------------------------------------

/// One way to start an app. They are tried in order until one works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// A shortcut, through the launcher's `launch` (`Target::Link`).
    Link(String),
    /// A packaged or grouped app by its AUMID, through the launcher's `launch` (`Target::App`).
    App(String),
    /// A program by its path (`ShellExecuteEx`, in its own folder): a pin the user made of an exe, or a
    /// running app that was not pinned.
    Exe(String),
}

/// The ways to start `target` (a pin's target, or what an unpinned item is keyed by: a `.lnk`, an
/// AUMID with or without `shell:AppsFolder\`, an exe path). An AUMID that cannot be started falls back
/// to the image path of the app's running process, when it has one (`exe`).
pub fn launch_steps(target: &str, exe: Option<&str>) -> Vec<Step> {
    let t = target.trim();
    if t.is_empty() {
        return vec![];
    }
    match AppKey::of_target(t) {
        AppKey::Aumid(a) => {
            let mut steps = vec![Step::App(a)];
            steps.extend(exe.map(str::trim).filter(|e| !e.is_empty()).map(|e| Step::Exe(e.to_string())));
            steps
        }
        AppKey::Path(_) if t.to_ascii_lowercase().ends_with(".lnk") => vec![Step::Link(t.trim_matches('"').to_string())],
        AppKey::Path(_) => vec![Step::Exe(t.trim_matches('"').to_string())],
    }
}

/// What to start for `item`: its pin's target as the user wrote it, or what its key says.
pub fn target_of(item: &Item, pins: &[Pin]) -> String {
    item.pinned.and_then(|i| pins.get(i)).map_or_else(|| item.key.parsing_name(), |p| p.target.clone())
}

// ---- running a click -----------------------------------------------------------------------------------

/// Is this click to be ignored because the app is being launched already? A double click on an app that is
/// not running yet would start it twice: the second click still sees no window. Only a plain launch waits
/// for the first: Shift or the middle button asks for another instance on purpose. Pure.
pub fn ignored_while_launching(click: Click, bouncing: bool) -> bool {
    bouncing && click == Click::Launch
}

/// Do what a click on `item` decided ([`click`](super::model::click)). A launch returns the key to
/// bounce (the bounce is also recorded, and ends by itself); the rest return `None`.
pub fn run(app: &mut App, item: &Item, click: Click) -> Option<AppKey> {
    if ignored_while_launching(click, app.state::<DockState>().bounces.is_bouncing(&item.key)) {
        log_info!("dock: the app is being launched already; the click is ignored");
        return None;
    }
    match click {
        Click::Launch | Click::NewInstance => {
            start_launch(app, item);
            Some(item.key.clone())
        }
        Click::Activate(h) => {
            activate(h);
            None
        }
        Click::Minimize(h) => {
            minimize(h);
            None
        }
    }
}

/// Is `h` a window of this process (the island, the dock, their helpers)? The dock never acts on those.
fn is_ours(h: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid == unsafe { GetCurrentProcessId() }
}

fn live_window(hwnd: isize) -> Option<HWND> {
    let h = HWND(hwnd as _);
    (unsafe { IsWindow(Some(h)).as_bool() } && !is_ours(h)).then_some(h)
}

/// Bring a window forward: restore it when it is minimised, then make it the foreground window.
/// Everything here is asynchronous or queued by Windows, so a window that does not answer (hung,
/// busy) cannot hold the dock.
pub fn activate(hwnd: isize) -> bool {
    let Some(h) = live_window(hwnd) else { return false };
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if SetForegroundWindow(h).as_bool() {
            return true;
        }
        // The foreground lock said no (the last input was not ours after all): the system's own
        // way in, which the Alt+Tab switcher uses, brings the window up (or flashes its button).
        SwitchToThisWindow(h, true);
    }
    log_info!("dock: SetForegroundWindow was refused; asked the system to switch instead");
    true
}

/// Minimise a window (the only window of the app, in front: the Windows habit).
pub fn minimize(hwnd: isize) -> bool {
    let Some(h) = live_window(hwnd) else { return false };
    unsafe { ShowWindowAsync(h, SW_MINIMIZE).as_bool() }
}

/// Ask a window to close, politely (`WM_CLOSE`, posted: the app may ask to save).
pub fn close_window(hwnd: isize) -> bool {
    let Some(h) = live_window(hwnd) else { return false };
    unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() }
}

/// Ask every window of the app to close. Returns how many were asked.
pub fn close(item: &Item) -> usize {
    item.windows.iter().filter(|&&h| close_window(h)).count()
}

/// Start `item`'s app on a worker thread and bounce its icon until a window appears.
fn start_launch(app: &mut App, item: &Item) {
    let (steps, key) = {
        let st = app.state_mut::<DockState>();
        // Where to start it from when its AUMID cannot be started: the window's exe, else its process's image.
        let exe = item.windows.iter().find_map(|h| st.tracker.as_ref()?.windows().iter().find(|w| w.hwnd == *h)).and_then(|w| super::model::relaunch_image(&item.key, &w.exe, &w.image));
        let steps = launch_steps(&target_of(item, &st.pins), exe.as_deref());
        st.bounces.start(item.key.clone(), item.windows.len(), Instant::now());
        (steps, item.key.clone())
    };
    log_info!("dock: launching an app ({} step(s)), its icon bounces", steps.len());
    // The bounce ends by itself even when no window ever comes: no polling, one timer.
    app.after(BOUNCE_MAX + Duration::from_millis(50), update_bounces);
    super::changed(app);
    if steps.is_empty() {
        end_failed(app, &key);
        return;
    }
    let worker_key = key.clone();
    let spawned = std::thread::Builder::new().name("dock-launch".into()).spawn(move || {
        let r = run_steps(&steps);
        Ui::post(move |app| match r {
            Launched { ok: true, pid } => {
                if let Some(pid) = pid {
                    app.allow_foreground_for(pid);
                }
                // It started: the app brings itself up, nothing to give back.
                app.state_mut::<DockState>().foreground_back = None;
            }
            Launched { ok: false, .. } => end_failed(app, &worker_key),
        });
    });
    if let Err(e) = spawned {
        log_warn!("dock: cannot start the launch thread: {e}");
        end_failed(app, &key);
    }
}

fn end_failed(app: &mut App, key: &AppKey) {
    log_warn!("dock: could not start the app");
    if app.state_mut::<DockState>().bounces.stop(key) {
        super::changed(app);
    }
    give_foreground_back(app);
}

/// A launch that the menu began failed: the window that was in front before the menu ([`remember_foreground`])
/// gets the foreground back if it was left on the dock's own hidden window (a launch that works brings its
/// app up itself, which is why the menu does not give it back at once).
fn give_foreground_back(app: &mut App) {
    let Some(before) = app.state_mut::<DockState>().foreground_back.take() else { return };
    let (b, fg) = (HWND(before as _), unsafe { GetForegroundWindow() });
    // SAFETY: plain getters, and a `SetForegroundWindow` on a window we checked is alive.
    unsafe {
        let alive = IsWindow(Some(b)).as_bool();
        if gives_foreground_back(!fg.is_invalid() && is_ours(fg), alive, alive && is_ours(b)) {
            let _ = SetForegroundWindow(b);
        }
    }
}

/// Is the foreground to be given back after a failed launch? `fg_is_ours`: the foreground window is the dock's
/// (the menu's owner); `before_alive` / `before_is_ours`: the window that was in front before the menu. Pure.
pub fn gives_foreground_back(fg_is_ours: bool, before_alive: bool, before_is_ours: bool) -> bool {
    fg_is_ours && before_alive && !before_is_ours
}

/// The menu's "Jendela baru" is about to launch something: remember the window that was in front before the
/// menu, for [`give_foreground_back`] if the launch fails. `0` (none) is not remembered.
pub fn remember_foreground(app: &mut App, before: isize) {
    app.state_mut::<DockState>().foreground_back = (before != 0).then_some(before);
}

/// The dock's model has new windows or the clock passed [`BOUNCE_MAX`]: end the bounces that are over.
pub fn update_bounces(app: &mut App) {
    if app.state::<DockState>().bounces.active().is_empty() {
        return;
    }
    let items = super::current_items(app);
    let count = |k: &AppKey| items.iter().find(|i| i.key.same_app(k)).map_or(0, |i| i.windows.len());
    if app.state_mut::<DockState>().bounces.update(count, Instant::now()) {
        log_info!("dock: a bounce ended ({} still bouncing)", app.state::<DockState>().bounces.active().len());
        super::changed(app);
    }
}

/// Open a Windows Settings page or another URI the shell knows (`ms-settings:taskbar`), on a worker thread.
pub fn open_uri(uri: &str) {
    let target = Target::File(uri.to_string());
    let spawned = std::thread::Builder::new().name("dock-open".into()).spawn(move || {
        if !launch(&target).ok {
            log_warn!("dock: could not open a Windows Settings page");
        }
    });
    if let Err(e) = spawned {
        log_warn!("dock: cannot start the thread that opens a Windows Settings page: {e}");
    }
}

/// Run the steps until one starts the app. Blocking: a worker thread.
fn run_steps(steps: &[Step]) -> Launched {
    for s in steps {
        let r = match s {
            Step::Link(p) => launch(&Target::Link(p.into())),
            Step::App(a) => launch(&Target::App(a.clone())),
            Step::Exe(p) => open_exe(p),
        };
        if r.ok {
            return r;
        }
    }
    Launched { ok: false, pid: None }
}

/// Start a program by its path, in its own folder (`ShellExecuteEx`, no error box). Blocking.
fn open_exe(path: &str) -> Launched {
    let _com = Com::init();
    let file = HSTRING::from(path);
    let dir = Path::new(path).parent().map(|d| HSTRING::from(d.as_os_str()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let ok = ShellExecuteExW(&mut info).is_ok();
        let mut pid = None;
        if !info.hProcess.is_invalid() {
            pid = Some(GetProcessId(info.hProcess)).filter(|p| *p != 0);
            let _ = CloseHandle(info.hProcess);
        }
        Launched { ok, pid }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn k(p: &str) -> AppKey {
        AppKey::path(p)
    }

    #[test]
    fn a_failed_launch_from_the_menu_gives_the_foreground_back_only_when_it_was_left_on_the_dock() {
        // The window that was in front before the menu is alive and the foreground is still the dock's hidden window.
        assert!(gives_foreground_back(true, true, false));
        // The new app (or anything else) took the foreground: leave it alone.
        assert!(!gives_foreground_back(false, true, false));
        // The window that was in front is gone, or it is one of ours: nothing to give back to.
        assert!(!gives_foreground_back(true, false, false));
        assert!(!gives_foreground_back(true, true, true));
    }

    #[test]
    fn a_second_click_on_an_app_that_is_still_launching_does_not_launch_it_again() {
        let t0 = Instant::now();
        let calc = k(r"c:\windows\calc.exe");
        let mut b = Bounces::default();
        // Not launching: every click does what it decided.
        for click in [Click::Launch, Click::NewInstance, Click::Activate(3), Click::Minimize(3)] {
            assert!(!ignored_while_launching(click, b.is_bouncing(&calc)), "{click:?}");
        }
        // The first click launched it: the icon bounces, and the second click of a double click is ignored ...
        b.start(calc.clone(), 0, t0);
        assert!(ignored_while_launching(Click::Launch, b.is_bouncing(&calc)));
        // ... but Shift or the middle button asks for another instance on purpose, and the rest never launch.
        for click in [Click::NewInstance, Click::Activate(3), Click::Minimize(3)] {
            assert!(!ignored_while_launching(click, b.is_bouncing(&calc)), "{click:?}");
        }
        // The window came (or 5 s passed): the bounce is over, so a click launches again.
        assert!(b.update(|_| 1, t0 + secs(1)));
        assert!(!ignored_while_launching(Click::Launch, b.is_bouncing(&calc)));
    }

    #[test]
    fn bounce_stops_when_matching_window_appears_or_after_5s() {
        let t0 = Instant::now();
        let (notepad, calc) = (AppKey::aumid("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"), k(r"c:\windows\calc.exe"));
        let mut b = Bounces::default();
        assert!(!b.is_bouncing(&notepad) && b.active().is_empty());
        b.start(notepad.clone(), 0, t0);
        b.start(calc.clone(), 0, t0 + secs(1));
        assert!(b.is_bouncing(&notepad) && b.is_bouncing(&calc));
        // Nothing has a window yet: both go on.
        let none = |_: &AppKey| 0;
        assert!(!b.update(none, t0 + secs(2)));
        assert!(b.is_bouncing(&notepad) && b.is_bouncing(&calc));
        // A window appears for the notepad (its AUMID in another case still matches): it stops, the other goes on.
        let one_notepad = |key: &AppKey| usize::from(key.same_app(&AppKey::aumid("microsoft.windowsnotepad_8wekyb3d8bbwe!app")));
        assert!(b.update(one_notepad, t0 + secs(3)));
        assert!(!b.is_bouncing(&notepad) && b.is_bouncing(&calc));
        assert!(!b.update(one_notepad, t0 + secs(3)), "nothing more to stop");
        // The calc never shows a window: it bounces for 5 s from its own start, not a moment longer.
        assert!(!b.update(none, t0 + secs(1) + BOUNCE_MAX - Duration::from_millis(1)));
        assert!(b.is_bouncing(&calc));
        assert!(b.update(none, t0 + secs(1) + BOUNCE_MAX));
        assert!(!b.is_bouncing(&calc) && b.active().is_empty());
        // A new instance of an app that already runs (2 windows): the bounce ends with a third window, not before.
        let mut b = Bounces::default();
        b.start(calc.clone(), 2, t0);
        assert!(!b.update(|_| 2, t0 + secs(1)), "the windows it already had do not count");
        assert!(!b.update(|_| 1, t0 + secs(2)), "a window closed meanwhile does not end it either");
        assert!(b.update(|_| 3, t0 + secs(2)));
        assert!(!b.is_bouncing(&calc));
        // Launching again while it bounces starts again from the new time, with the new count; it is one bounce.
        let mut b = Bounces::default();
        b.start(calc.clone(), 0, t0);
        b.start(calc.clone(), 0, t0 + secs(4));
        assert_eq!(b.active().len(), 1);
        assert!(!b.update(none, t0 + secs(6)), "5 s from the second launch, not the first");
        assert!(b.update(none, t0 + secs(9)));
        // A failed launch stops it at once, and stopping what is not bouncing says so.
        b.start(calc.clone(), 0, t0);
        assert!(b.stop(&calc) && !b.stop(&calc));
        assert!(!b.is_bouncing(&calc));
    }

    #[test]
    fn launch_steps_pick_the_launcher_for_links_and_aumids_and_the_shell_for_exes() {
        let lnk = r"C:\Users\me\AppData\Roaming\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\Visual Studio Code.lnk";
        assert_eq!(launch_steps(lnk, None), [Step::Link(lnk.into())]);
        assert_eq!(launch_steps(lnk, Some(r"c:\x\code.exe")), [Step::Link(lnk.into())], "a link starts what it says, never the exe by guess");
        // An AUMID, with or without the AppsFolder prefix; the image path of the running app is the fallback.
        let calc = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        assert_eq!(launch_steps(calc, None), [Step::App(calc.into())]);
        assert_eq!(launch_steps(&format!(r"shell:AppsFolder\{calc}"), None), [Step::App(calc.into())]);
        assert_eq!(launch_steps(&format!(r"shell:appsfolder\{calc}"), Some(r"c:\apps\calc.exe")), [Step::App(calc.into()), Step::Exe(r"c:\apps\calc.exe".into())]);
        assert_eq!(launch_steps("Chrome", Some("")), [Step::App("Chrome".into())], "an empty image path is no fallback");
        // An exe path, as pinned or as a running app is keyed.
        assert_eq!(launch_steps(r"C:\Windows\System32\notepad.exe", None), [Step::Exe(r"C:\Windows\System32\notepad.exe".into())]);
        assert_eq!(launch_steps(r"c:\apps\tool.exe", Some(r"c:\other.exe")), [Step::Exe(r"c:\apps\tool.exe".into())]);
        // Nothing to start.
        assert!(launch_steps("  ", None).is_empty());
    }

    #[test]
    fn what_to_start_is_the_pin_as_written_else_the_key() {
        let pins = vec![Pin { name: "Code".into(), target: r"C:\Users\Me\Start Menu\Code.lnk".into() }, Pin { name: "Calc".into(), target: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into() }];
        let item = |key: AppKey, pinned: Option<usize>| Item { key, name: "x".into(), pinned, windows: vec![], foreground: false, flashing: false };
        // A pinned item starts its pin, in the case the user's file has (the key is lowercase).
        assert_eq!(target_of(&item(pins[0].key(), Some(0)), &pins), r"C:\Users\Me\Start Menu\Code.lnk");
        assert_eq!(target_of(&item(pins[1].key(), Some(1)), &pins), "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        // A pin that is gone (an index that is no longer there) falls back to the key.
        assert_eq!(target_of(&item(k(r"c:\a\b.exe"), Some(7)), &pins), r"c:\a\b.exe");
        // An unpinned app: what its key says.
        assert_eq!(target_of(&item(k(r"c:\a\b.exe"), None), &pins), r"c:\a\b.exe");
        assert_eq!(target_of(&item(AppKey::aumid("Chrome"), None), &pins), r"shell:AppsFolder\Chrome");
    }
}
