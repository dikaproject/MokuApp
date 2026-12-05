//! Moku Dock: the windows the dock shows, and how it learns about them.
//!
//! * [`snapshot`] lists the windows the taskbar would list ([`eligible`](super::model::eligible), plus
//!   the rules that keep the dock's own and the shell's windows out) and says which app each one
//!   is: the AppUserModelID of the window, else of its process, else the image path ([`identity`]).
//! * [`Tracker`] keeps that list current without polling: the shell hook (`RegisterShellHookWindow`)
//!   and the cloak hook (`EVENT_OBJECT_CLOAKED..UNCLOAKED`: another virtual desktop, a UWP
//!   window going to sleep) wake it, and a burst of events becomes one snapshot, 100 ms later
//!   ([`Debounce`]). `HSHELL_FLASH` marks a window as flashing until it is activated ([`Flash`]).
//! * [`Order`] keeps the list stable: apps in the order they first appeared (the icons do not
//!   shuffle when a window is raised), the windows of one app most recent first.
//!
//! Everything that decides something is plain code with unit tests; the Windows calls around it are
//! the thin part. None of them can block on another app: a window is only ever asked what it looks
//! like (styles, title, cloak, property store), never sent a message.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, LRESULT, PROPERTYKEY, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmGetWindowAttribute};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DestroyWindow, EnumWindows, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_MESSAGE, InternalGetWindowText, IsIconic, IsWindowVisible, OBJID_WINDOW, RegisterClassW, RegisterShellHookWindow, RegisterWindowMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT,
    WM_CLOSE, WNDCLASSW, WS_EX_NOACTIVATE,
};
use windows::core::{BOOL, GUID, PWSTR, w};

use super::DockState;
use super::model::{AppKey, WS_EX_APPWINDOW, WinInfo, eligible, norm_path};
use crate::app::{App, TimerId, with_app_or_defer};

/// A burst of window events becomes one snapshot this long after the first of them.
pub const DEBOUNCE: Duration = Duration::from_millis(100);

// ---- shell hook events -----------------------------------------------------------------------

pub const HSHELL_WINDOWCREATED: u32 = 1;
pub const HSHELL_WINDOWDESTROYED: u32 = 2;
pub const HSHELL_WINDOWACTIVATED: u32 = 4;
pub const HSHELL_REDRAW: u32 = 6;
pub const HSHELL_WINDOWREPLACED: u32 = 13;
pub const HSHELL_WINDOWREPLACING: u32 = 14;
pub const HSHELL_MONITORCHANGED: u32 = 16;
/// `HSHELL_RUDEAPPACTIVATED`: `HSHELL_WINDOWACTIVATED | HSHELL_HIGHBIT`.
pub const HSHELL_RUDEAPPACTIVATED: u32 = 0x8004;
/// `HSHELL_FLASH`: `HSHELL_REDRAW | HSHELL_HIGHBIT`, a window asks for attention.
pub const HSHELL_FLASH: u32 = 0x8006;

/// Does this shell-hook event change what the dock shows? (Not the minimise animation's rectangle,
/// the keyboard layout, the system menu, a task-manager key ...: those would only cost snapshots.)
pub fn wants_snapshot(code: u32) -> bool {
    matches!(code, HSHELL_WINDOWCREATED | HSHELL_WINDOWDESTROYED | HSHELL_WINDOWACTIVATED | HSHELL_REDRAW | HSHELL_WINDOWREPLACED | HSHELL_WINDOWREPLACING | HSHELL_MONITORCHANGED | HSHELL_RUDEAPPACTIVATED | HSHELL_FLASH)
}

// ---- pure: debounce, flash, order, identity, eligibility ---------------------------------------

/// "Take a snapshot soon", without taking one per event: the first event of a burst asks the scheduler
/// for a snapshot; the rest of the burst joins it. When the snapshot runs ([`Debounce::due`]) the next
/// event schedules the next one. The scheduler is passed in, so the rule is tested without timers.
#[derive(Debug, Default)]
pub struct Debounce {
    pending: bool,
}

impl Debounce {
    /// An event arrived. `schedule` runs only when no snapshot is already due.
    pub fn poke(&mut self, schedule: impl FnOnce()) {
        if !self.pending {
            self.pending = true;
            schedule();
        }
    }

    /// The scheduled snapshot is running now.
    pub fn due(&mut self) {
        self.pending = false;
    }

    pub fn pending(&self) -> bool {
        self.pending
    }
}

/// Which windows are asking for attention (`HSHELL_FLASH`) and have not been activated since.
#[derive(Debug, Default)]
pub struct Flash {
    set: HashSet<isize>,
}

impl Flash {
    /// `hwnd` flashes. The window in front (`fg`) does not: Windows flashes the buttons of windows
    /// that are in the background.
    pub fn flash(&mut self, hwnd: isize, fg: Option<isize>) {
        if fg != Some(hwnd) {
            self.set.insert(hwnd);
        }
    }

    /// `hwnd` was activated (or is in front): it has the user's attention now.
    pub fn activated(&mut self, hwnd: isize) {
        self.set.remove(&hwnd);
    }

    pub fn contains(&self, hwnd: isize) -> bool {
        self.set.contains(&hwnd)
    }

    /// Forget windows that are gone (a handle can be reused by a later window).
    pub fn retain_live(&mut self, live: &[isize]) {
        self.set.retain(|h| live.contains(h));
    }
}

/// The order the dock lists windows in: apps in the order they first appeared (and they keep their
/// place while they live, however the windows come and go), the windows of one app most recent
/// first (the one a click activates). [`items`](super::model::items) relies on both.
#[derive(Debug, Default)]
pub struct Order {
    apps: Vec<AppKey>,
    mru: Vec<isize>,
}

impl Order {
    /// `raw` is a snapshot in z-order (top first), `fg` the window in front.
    pub fn arrange(&mut self, raw: Vec<WinInfo>, fg: Option<isize>) -> Vec<WinInfo> {
        let live: HashSet<isize> = raw.iter().map(|w| w.hwnd).collect();
        self.mru.retain(|h| live.contains(h));
        if let Some(f) = fg.filter(|f| live.contains(f)) {
            self.mru.retain(|h| *h != f);
            self.mru.insert(0, f);
        }
        for w in &raw {
            if !self.apps.iter().any(|a| a.same_app(&w.key)) {
                self.apps.push(w.key.clone());
            }
        }
        self.apps.retain(|a| raw.iter().any(|w| a.same_app(&w.key)));
        // The most recently active first; windows nobody activated keep the z-order they came in (the sort is stable).
        let rank = |h: isize| self.mru.iter().position(|m| *m == h).unwrap_or(usize::MAX);
        let mut out = Vec::with_capacity(raw.len());
        for a in &self.apps {
            let mut mine: Vec<&WinInfo> = raw.iter().filter(|w| a.same_app(&w.key)).collect();
            mine.sort_by_key(|w| rank(w.hwnd));
            out.extend(mine.into_iter().cloned());
        }
        out
    }
}

fn given(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// Which app a window is, and the image path to match pins against and to relaunch from. The ladder:
/// the window's own AppUserModelID (property store), else its process's, else the image path. A
/// window that names its own app has no `exe` (a UWP frame is hosted by `ApplicationFrameHost.exe`
/// and a Chrome PWA window is not `chrome.exe`'s window: they match pins by AUMID only). A process
/// that cannot be read still gets an icon, of its own (`pid:<n>`).
pub fn identity(window_aumid: Option<&str>, process_aumid: Option<&str>, image: Option<&str>, pid: u32) -> (AppKey, String) {
    let exe = given(image).map(norm_path).unwrap_or_default();
    if let Some(a) = given(window_aumid) {
        (AppKey::aumid(a), String::new())
    } else if let Some(a) = given(process_aumid) {
        (AppKey::aumid(a), exe)
    } else if !exe.is_empty() {
        (AppKey::Path(exe.clone()), exe)
    } else {
        (AppKey::Aumid(format!("pid:{pid}")), String::new())
    }
}

/// The taskbar's rule ([`eligible`]), and its rule for windows that never activate: a
/// `WS_EX_NOACTIVATE` window is not on the taskbar unless it says `WS_EX_APPWINDOW` (that also keeps
/// the island's and the dock's own windows out).
pub fn taskbar_window(style: u32, ex_style: u32, owned: bool, cloaked: bool, visible: bool, title_len: usize) -> bool {
    eligible(style, ex_style, owned, cloaked, visible, title_len) && (ex_style & WS_EX_NOACTIVATE.0 == 0 || ex_style & WS_EX_APPWINDOW != 0)
}

/// How many windows, in how many apps.
pub fn counts(wins: &[WinInfo]) -> (usize, usize) {
    let mut apps: Vec<&AppKey> = vec![];
    for w in wins {
        if !apps.iter().any(|a| a.same_app(&w.key)) {
            apps.push(&w.key);
        }
    }
    (wins.len(), apps.len())
}

// ---- the snapshot ------------------------------------------------------------------------------

/// What one enumeration saw, for the log (counts only: never a title or a name).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub top_level: usize,
    pub visible: usize,
    /// Left out although the taskbar would list them: the island's and the dock's own process, and
    /// the desktop and the taskbar itself.
    pub excluded: usize,
    pub listed: usize,
    pub micros: u128,
}

/// What the dock needs to know about a process. Looked up once per snapshot and process.
#[derive(Clone, Debug, Default)]
struct Proc {
    image: Option<String>,
    aumid: Option<String>,
}

/// `System.AppUserModel.ID`.
pub(super) const PKEY_APPUSERMODEL_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
/// `DWMWA_CLOAKED`.
const DWMWA_CLOAKED: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(14);

fn is_cloaked(h: HWND) -> bool {
    let mut v = 0u32;
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut u32 as *mut c_void, size_of::<u32>() as u32).is_ok() && v != 0 }
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The classes of the shell's own windows: the desktop, and the taskbar of each monitor.
fn is_shell_class(class: &str) -> bool {
    crate::shell::is_desktop_class(class) || matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// A string property of a property store (window or shortcut), trimmed; blank is none.
pub(super) fn store_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let mut pv = store.GetValue(key).ok()?;
        let s = PropVariantToStringAlloc(&pv).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            s
        });
        let _ = PropVariantClear(&mut pv);
        s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

/// The window's own AppUserModelID, if it set one (a UWP frame, a Chrome PWA, an app that groups its
/// windows by hand).
fn window_aumid(h: HWND) -> Option<String> {
    let store: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(h) }.ok()?;
    store_string(&store, &PKEY_APPUSERMODEL_ID)
}

fn process_info(pid: u32) -> Proc {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return Proc::default() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let image = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok().map(|_| String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]));
        let mut abuf = [0u16; 256];
        let mut alen = abuf.len() as u32;
        let aumid = (GetApplicationUserModelId(h, &mut alen, Some(PWSTR(abuf.as_mut_ptr()))) == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&abuf[..(alen as usize).saturating_sub(1).min(abuf.len())]));
        let _ = CloseHandle(h);
        Proc { image: image.filter(|i| !i.trim().is_empty()), aumid: aumid.map(|a| a.trim().to_string()).filter(|a| !a.is_empty()) }
    }
}

unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
    v.push(h);
    BOOL(1)
}

/// One top-level window, if the taskbar would list it.
fn probe(h: HWND, own_pid: u32, procs: &mut HashMap<u32, Proc>, st: &mut Stats) -> Option<WinInfo> {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return None;
        }
        st.visible += 1;
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let owned = GetWindow(h, GW_OWNER).is_ok();
        let mut title = [0u16; 256];
        // `InternalGetWindowText` reads the title the window manager keeps: it never sends a message.
        let title_len = InternalGetWindowText(h, &mut title).max(0) as usize;
        if !taskbar_window(style, ex, owned, is_cloaked(h), true, title_len) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == own_pid || is_shell_class(&class_name(h)) {
            st.excluded += 1;
            return None;
        }
        let proc = procs.entry(pid).or_insert_with(|| process_info(pid));
        let (key, exe) = identity(window_aumid(h).as_deref(), proc.aumid.as_deref(), proc.image.as_deref(), pid);
        // The image path is kept even when the window names its own app (`exe` is empty then): it is the icon's and
        // the relaunch's fallback, and matches no pin.
        let image = given(proc.image.as_deref()).map(norm_path).unwrap_or_default();
        Some(WinInfo { hwnd: h.0 as isize, key, exe, image, title: String::from_utf16_lossy(&title[..title_len.min(title.len())]), minimized: IsIconic(h).as_bool(), flashing: false })
    }
}

/// The windows the taskbar would list, in z-order (top first), with what the pass saw.
pub fn snapshot_with_stats() -> (Vec<WinInfo>, Stats) {
    let t0 = Instant::now();
    let mut handles: Vec<HWND> = Vec::with_capacity(256);
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut Vec<HWND> as isize));
    }
    let mut st = Stats { top_level: handles.len(), ..Stats::default() };
    let own = unsafe { GetCurrentProcessId() };
    let mut procs = HashMap::new();
    let wins: Vec<WinInfo> = handles.into_iter().filter_map(|h| probe(h, own, &mut procs, &mut st)).collect();
    st.listed = wins.len();
    st.micros = t0.elapsed().as_micros();
    (wins, st)
}

/// The windows the taskbar would list, in z-order (top first).
pub fn snapshot() -> Vec<WinInfo> {
    snapshot_with_stats().0
}

/// The window in front as the dock counts it: itself, or the window that owns it (a dialog in front
/// is its owner's: the app is in front), if that is one of `live`.
fn foreground_in(live: &[isize]) -> Option<isize> {
    unsafe {
        let f = GetForegroundWindow();
        if f.is_invalid() {
            return None;
        }
        [f.0 as isize, GetAncestor(f, GA_ROOTOWNER).0 as isize].into_iter().find(|h| live.contains(h))
    }
}

// ---- the tracker ---------------------------------------------------------------------------------

/// The registered window message `SHELLHOOK`.
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);

/// Keeps the list of windows current. Lives in [`DockState`] while the dock is on.
pub struct Tracker {
    hwnd: HWND,
    cloak_hook: Option<HWINEVENTHOOK>,
    debounce: Debounce,
    timer: Option<TimerId>,
    flash: Flash,
    order: Order,
    wins: Vec<WinInfo>,
    fg: Option<isize>,
    shown: (usize, usize),
}

impl Tracker {
    /// The windows, in the order [`items`](super::model::items) wants (see [`Order`]).
    pub fn windows(&self) -> &[WinInfo] {
        &self.wins
    }

    /// The window in front, when it is one of [`Tracker::windows`].
    pub fn foreground(&self) -> Option<isize> {
        self.fg
    }

    /// Take a snapshot now. True when something the dock shows changed.
    fn recompute(&mut self) -> (bool, Stats) {
        let (raw, stats) = snapshot_with_stats();
        let live: Vec<isize> = raw.iter().map(|w| w.hwnd).collect();
        let fg = foreground_in(&live);
        self.flash.retain_live(&live);
        if let Some(f) = fg {
            self.flash.activated(f);
        }
        let mut wins = self.order.arrange(raw, fg);
        for w in &mut wins {
            w.flashing = self.flash.contains(w.hwnd);
        }
        let changed = wins != self.wins || fg != self.fg;
        self.wins = wins;
        self.fg = fg;
        (changed, stats)
    }
}

/// Start tracking: the hidden window, the hooks, the first snapshot. False when it is already running
/// or the window cannot be made (the dock then shows pins only).
pub fn start(app: &mut App) -> bool {
    if app.state::<DockState>().tracker.is_some() {
        return false;
    }
    let Some(hwnd) = create_window() else {
        log_warn!("dock: the window tracker's window could not be created");
        return false;
    };
    unsafe {
        let msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        SHELL_MSG.store(msg, Ordering::Relaxed);
        if !RegisterShellHookWindow(hwnd).as_bool() {
            log_warn!("dock: RegisterShellHookWindow failed; only cloak events will refresh the dock");
        }
    }
    let hook = unsafe { SetWinEventHook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_cloak), 0, 0, WINEVENT_OUTOFCONTEXT) };
    let cloak_hook = (!hook.is_invalid()).then_some(hook);
    if cloak_hook.is_none() {
        log_warn!("dock: the cloak hook could not be set; virtual-desktop switches will refresh the dock late");
    }
    let mut t = Tracker { hwnd, cloak_hook, debounce: Debounce::default(), timer: None, flash: Flash::default(), order: Order::default(), wins: vec![], fg: None, shown: (0, 0) };
    let (_, stats) = t.recompute();
    t.shown = counts(&t.wins);
    log_info!("dock: tracking windows ({} of {} visible top-level windows listed, {} excluded, {} us)", stats.listed, stats.visible, stats.excluded, stats.micros);
    app.state_mut::<DockState>().tracker = Some(t);
    super::changed(app);
    true
}

/// Stop tracking: deregister the shell hook, remove the cloak hook, destroy the window.
pub fn stop(app: &mut App) {
    let Some(t) = app.state_mut::<DockState>().tracker.take() else { return };
    if let Some(id) = t.timer {
        app.cancel_timer(id);
    }
    unsafe {
        let _ = DeregisterShellHookWindow(t.hwnd);
        if let Some(h) = t.cloak_hook {
            let _ = UnhookWinEvent(h);
        }
        let _ = DestroyWindow(t.hwnd);
    }
    log_info!("dock: window tracking stopped");
}

/// Re-snapshot now and tell the dock if something changed. Also what the debounce runs.
pub fn refresh(app: &mut App) {
    let Some(mut t) = app.state_mut::<DockState>().tracker.take() else { return };
    t.debounce.due();
    t.timer = None;
    let (changed, stats) = t.recompute();
    let n = counts(&t.wins);
    let moved = n != t.shown;
    t.shown = n;
    if moved {
        log_info!("dock: {} window(s) in {} app(s) ({} us)", n.0, n.1, stats.micros);
    }
    app.state_mut::<DockState>().tracker = Some(t);
    // A launched app's window may just have appeared (the bounce stops), whatever else changed.
    super::act::update_bounces(app);
    // A window came to the front: a stale "full screen" hint (the desktop) ends.
    super::view::foreground_changed(app);
    if changed {
        super::changed(app);
    }
}

/// Something happened to a window: snapshot once soon.
fn poke(app: &mut App) {
    let mut schedule = false;
    {
        let Some(t) = app.state_mut::<DockState>().tracker.as_mut() else { return };
        t.debounce.poke(|| schedule = true);
    }
    if schedule {
        let id = app.after(DEBOUNCE, refresh);
        if let Some(t) = app.state_mut::<DockState>().tracker.as_mut() {
            t.timer = Some(id);
        }
    }
}

fn on_shell_event(app: &mut App, code: u32, hwnd: isize) {
    let root = |h: isize| unsafe {
        let r = GetAncestor(HWND(h as _), GA_ROOTOWNER);
        if r.is_invalid() { h } else { r.0 as isize }
    };
    {
        let Some(t) = app.state_mut::<DockState>().tracker.as_mut() else { return };
        match code {
            HSHELL_FLASH => {
                let fg = unsafe { GetForegroundWindow() };
                let fg = (!fg.is_invalid()).then(|| root(fg.0 as isize));
                t.flash.flash(root(hwnd), fg);
            }
            HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED => t.flash.activated(root(hwnd)),
            _ => {}
        }
    }
    if wants_snapshot(code) {
        poke(app);
    }
}

extern "system" fn on_cloak(_: HWINEVENTHOOK, _: u32, _: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    // Only the window itself (not a child object).
    if id_object == OBJID_WINDOW.0 && id_child == 0 {
        with_app_or_defer(poke);
    }
}

extern "system" fn tracker_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let shell = SHELL_MSG.load(Ordering::Relaxed);
    if shell != 0 && msg == shell {
        let (code, h) = (wp.0 as u32, lp.0);
        with_app_or_defer(move |app| on_shell_event(app, code, h));
        return LRESULT(0);
    }
    // Closed from outside it would be destroyed under the `Tracker`: only `stop` destroys it.
    if msg == WM_CLOSE {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The message-only window the shell posts its hook messages to.
fn create_window() -> Option<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let class = w!("MokuDockTracker");
        let wc = WNDCLASSW { lpfnWndProc: Some(tracker_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc); // fails harmlessly when it is already registered
        CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("MokuDockTracker"), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn w(hwnd: isize, key: &AppKey) -> WinInfo {
        WinInfo { hwnd, key: key.clone(), exe: String::new(), image: String::new(), title: String::new(), minimized: false, flashing: false }
    }

    fn handles(v: &[WinInfo]) -> Vec<isize> {
        v.iter().map(|w| w.hwnd).collect()
    }

    #[test]
    fn debounce_coalesces_bursts() {
        let scheduled = Cell::new(0);
        let mut d = Debounce::default();
        assert!(!d.pending());
        for _ in 0..50 {
            d.poke(|| scheduled.set(scheduled.get() + 1));
        }
        assert_eq!(scheduled.get(), 1, "a burst of 50 events asks for one snapshot");
        assert!(d.pending());
        // The snapshot runs; the next event starts the next one, and a burst after it is again one.
        d.due();
        assert!(!d.pending());
        for _ in 0..3 {
            d.poke(|| scheduled.set(scheduled.get() + 1));
        }
        assert_eq!(scheduled.get(), 2);
        // `due` without a pending snapshot is harmless.
        d.due();
        d.due();
        d.poke(|| scheduled.set(scheduled.get() + 1));
        assert_eq!(scheduled.get(), 3);
    }

    #[test]
    fn flash_state_clears_on_activation() {
        let mut f = Flash::default();
        f.flash(10, Some(99));
        f.flash(11, Some(99));
        assert!(f.contains(10) && f.contains(11));
        // Activating a window clears its flash, and only its own.
        f.activated(10);
        assert!(!f.contains(10) && f.contains(11));
        f.activated(55);
        assert!(f.contains(11), "activating a window that was not flashing changes nothing");
        // The window in front does not flash.
        f.flash(99, Some(99));
        assert!(!f.contains(99));
        // A flash goes on across snapshots for as long as the window lives, and ends with it:
        // a handle that is reused later does not come back flashing.
        f.retain_live(&[11, 12]);
        assert!(f.contains(11));
        f.retain_live(&[12]);
        assert!(!f.contains(11));
        f.retain_live(&[11, 12]);
        assert!(!f.contains(11));
        // Flashing twice is one flash; one activation ends it.
        f.flash(12, None);
        f.flash(12, None);
        f.activated(12);
        assert!(!f.contains(12));
    }

    #[test]
    fn apps_keep_their_place_and_their_windows_go_most_recent_first() {
        let (a, b, c) = (AppKey::path(r"c:\a.exe"), AppKey::aumid("B.App"), AppKey::path(r"c:\c.exe"));
        let mut o = Order::default();
        // The first snapshot is in z-order: b is on top.
        let first = o.arrange(vec![w(1, &b), w(2, &a), w(3, &a)], Some(1));
        assert_eq!(handles(&first), [1, 2, 3], "b first (it came first), then a with its windows as they were");
        // The user raises a's second window: the apps stay where they were, a's windows are most recent first.
        let second = o.arrange(vec![w(3, &a), w(1, &b), w(2, &a)], Some(3));
        assert_eq!(handles(&second), [1, 3, 2]);
        // Raise b, then a's other window: still b, a.
        let third = o.arrange(vec![w(1, &b), w(3, &a), w(2, &a)], Some(1));
        assert_eq!(handles(&third), [1, 3, 2], "a's windows keep their recency, b is in front now");
        let fourth = o.arrange(vec![w(2, &a), w(1, &b), w(3, &a)], Some(2));
        assert_eq!(handles(&fourth), [1, 2, 3]);
        // A new app joins at the end, whatever its place in the z-order.
        let fifth = o.arrange(vec![w(9, &c), w(2, &a), w(1, &b), w(3, &a)], Some(9));
        assert_eq!(handles(&fifth), [1, 2, 3, 9]);
        // Closing the window an app was first seen with does not move the app.
        let sixth = o.arrange(vec![w(9, &c), w(2, &a), w(3, &a)], Some(9));
        assert_eq!(handles(&sixth), [2, 3, 9], "b is gone; a stays before c");
        let seventh = o.arrange(vec![w(9, &c), w(3, &a)], Some(9));
        assert_eq!(handles(&seventh), [3, 9]);
        // An app that closed and comes back is a new arrival: at the end.
        let eighth = o.arrange(vec![w(20, &b), w(9, &c), w(3, &a)], Some(20));
        assert_eq!(handles(&eighth), [3, 9, 20]);
        // Windows nobody activated keep the z-order they came in; a foreground window that is not ours changes nothing.
        let mut fresh = Order::default();
        let v = fresh.arrange(vec![w(5, &a), w(6, &a), w(7, &a)], None);
        assert_eq!(handles(&v), [5, 6, 7]);
        let v = fresh.arrange(vec![w(5, &a), w(6, &a), w(7, &a)], Some(1234));
        assert_eq!(handles(&v), [5, 6, 7]);
        // Nothing at all is nothing.
        assert!(fresh.arrange(vec![], None).is_empty());
        // The AUMID of an app may come in another case: still one app.
        let mut o = Order::default();
        let v = o.arrange(vec![w(1, &AppKey::aumid("Chrome")), w(2, &AppKey::aumid("CHROME")), w(3, &a)], None);
        assert_eq!(handles(&v), [1, 2, 3]);
        assert_eq!(counts(&v), (3, 2));
    }

    #[test]
    fn identity_follows_the_ladder_window_then_process_then_path() {
        let exe = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        // A window that names its own app (a PWA, a UWP frame): its AUMID, and no exe to match pins by.
        assert_eq!(identity(Some("Chrome._crx_abc"), Some("Chrome"), Some(exe), 7), (AppKey::aumid("Chrome._crx_abc"), String::new()));
        assert_eq!(identity(Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None, Some(r"C:\Windows\System32\ApplicationFrameHost.exe"), 7), (AppKey::aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), String::new()));
        // Only the process has one (Electron, MSIX): the AUMID is the key, the image path stays for pins.
        assert_eq!(identity(None, Some("com.squirrel.AnthropicClaude.claude"), Some(r"C:\Users\Me\AppData\Local\Claude\claude.exe"), 7), (AppKey::aumid("com.squirrel.AnthropicClaude.claude"), r"c:\users\me\appdata\local\claude\claude.exe".to_string()));
        // Neither (Explorer, plain Win32 apps): the image path, in the spelling of a key.
        let (key, e) = identity(None, None, Some(r"C:\Windows\Explorer.EXE"), 7);
        assert_eq!((key, e.as_str()), (AppKey::path(r"c:\windows\explorer.exe"), r"c:\windows\explorer.exe"));
        // Blank is none.
        assert_eq!(identity(Some("  "), Some(""), Some(r"C:\a.exe"), 7).0, AppKey::path(r"c:\a.exe"));
        // A process that cannot be read: an icon of its own, never lost, never folded into another.
        assert_eq!(identity(None, None, None, 4242), (AppKey::aumid("pid:4242"), String::new()));
        assert_eq!(identity(Some(""), None, Some("   "), 9), (AppKey::aumid("pid:9"), String::new()));
    }

    #[test]
    fn taskbar_windows_are_the_taskbars_rule_without_windows_that_never_activate() {
        const NOACTIVATE: u32 = WS_EX_NOACTIVATE.0;
        assert!(taskbar_window(0, 0, false, false, true, 4));
        assert!(!taskbar_window(0, 0, false, true, true, 4), "cloaked");
        assert!(!taskbar_window(0, NOACTIVATE, false, false, true, 4), "an overlay, a floating bar: not on the taskbar");
        assert!(taskbar_window(0, NOACTIVATE | WS_EX_APPWINDOW, false, false, true, 4), "unless it says it is");
        assert!(!taskbar_window(0, 0, false, false, false, 4) && !taskbar_window(0, 0, false, false, true, 0));
    }

    #[test]
    fn only_events_that_change_the_list_ask_for_a_snapshot() {
        for code in [HSHELL_WINDOWCREATED, HSHELL_WINDOWDESTROYED, HSHELL_WINDOWACTIVATED, HSHELL_RUDEAPPACTIVATED, HSHELL_REDRAW, HSHELL_FLASH, HSHELL_WINDOWREPLACED] {
            assert!(wants_snapshot(code), "{code:#x}");
        }
        // The minimise animation's rectangle (5), the keyboard layout (8), the system menu (9),
        // the task-manager key (7), app commands (12): none changes the list.
        for code in [0, 3, 5, 7, 8, 9, 10, 11, 12, 0x8005, 0xFFFF] {
            assert!(!wants_snapshot(code), "{code:#x}");
        }
    }
}
