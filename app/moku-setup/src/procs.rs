//! Stop the Moku processes that run **from the program folder**, and nothing else: a process is
//! matched by the full path of its image, never by name, so a development build or a portable
//! copy elsewhere keeps running. This process is never stopped.
//!
//! Gentle first: `WM_CLOSE` to the island's own window (class `MokuIsland`; its window procedure
//! then quits cleanly and flushes pending saves) and to the visible, titled, non-tool top-level
//! windows of the other exes (the settings window; see [`wants_close`] for why not simply "every
//! visible window"). Whatever is still running after the timeout is terminated.
//! Then the folder is looked at once more after a short wait, and whatever started or was still
//! shutting down in the meantime (the island that launched an `/update` quits itself right after
//! launching it, and may have started helpers of its own) gets the same treatment.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use moku_core::install::path_is_within;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};
use windows::core::{BOOL, PWSTR};

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A running process whose image lies inside the folder.
pub struct Found {
    pub pid: u32,
    pub path: PathBuf,
    handle: Handle,
}

fn image_path(h: HANDLE) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

/// Is a process with this id running right now? (A process we may not open, another user's or an
/// elevated one, still counts as running.)
pub fn is_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
    if pid == 0 {
        return false;
    }
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(h) => {
            let h = Handle(h);
            // Still running: the process object is not signalled yet.
            unsafe { WaitForSingleObject(h.0, 0) == WAIT_TIMEOUT }
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

/// Every process (other than this one) whose exe is inside `dir`.
pub fn find_within(dir: &Path) -> Vec<Found> {
    let me = std::process::id();
    let mut out = vec![];
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return out };
    let snap = Handle(snap);
    let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut ok = unsafe { Process32FirstW(snap.0, &mut e) }.is_ok();
    while ok {
        let pid = e.th32ProcessID;
        if pid != me && pid != 0 {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) } {
                let h = Handle(h);
                // An exited process stays listed while somebody still holds a handle to it.
                let exited = unsafe { WaitForSingleObject(h.0, 0) } == WAIT_OBJECT_0;
                if let Some(path) = image_path(h.0).filter(|_| !exited) {
                    if path_is_within(&path, dir) {
                        out.push(Found { pid, path, handle: h });
                    }
                }
            }
        }
        ok = unsafe { Process32NextW(snap.0, &mut e) }.is_ok();
    }
    out
}

struct CloseCtx {
    pids: Vec<u32>,
}

/// What the installer needs to know about a top-level window to decide whether to ask it to close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowFacts {
    pub class: String,
    pub visible: bool,
    /// `WS_EX_TOOLWINDOW`: a helper or palette window, not the app's main window.
    pub tool_window: bool,
    /// The window has a title.
    pub titled: bool,
}

/// Should the installer post `WM_CLOSE` to this window?
///
/// The island: only its main window (its hit and tray windows go with it). Anything else: the
/// windows a person sees and could close themselves, so a visible window with a title that is not
/// a tool window.
///
/// The last two conditions matter. Slint's winit backend gives every GUI process, the settings
/// window included, a second top-level window of class `Winit Thread Event Target`: a tiny layered
/// tool window with no title that **is** `WS_VISIBLE`, so `IsWindowVisible` says yes. Nothing is
/// ever drawn in it; it is where the event loop's wake-up messages (and so "quit the loop") are
/// posted. Its window procedure leaves `WM_CLOSE` to `DefWindowProc`, which destroys the window.
/// Closing the settings by posting `WM_CLOSE` to both windows therefore hid the settings window
/// and destroyed the event loop's mailbox in the same breath: the loop's quit request had nowhere
/// to go, the process lived on without a window, and the installer waited its full timeout before
/// terminating it (10 s in the real update logs).
pub fn wants_close(w: &WindowFacts) -> bool {
    if w.class.starts_with("MokuIsland") || w.class == "MokuTray" {
        return w.class == "MokuIsland";
    }
    w.visible && w.titled && !w.tool_window
}

fn facts_of(hwnd: HWND) -> WindowFacts {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, GetWindowTextLengthW, WS_EX_TOOLWINDOW};
    let mut cls = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut cls) }.max(0) as usize;
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    WindowFacts {
        class: String::from_utf16_lossy(&cls[..n]),
        visible: unsafe { IsWindowVisible(hwnd) }.as_bool(),
        tool_window: ex & WS_EX_TOOLWINDOW.0 != 0,
        titled: unsafe { GetWindowTextLengthW(hwnd) } > 0,
    }
}

unsafe extern "system" fn close_windows(hwnd: HWND, lp: LPARAM) -> BOOL {
    let ctx = unsafe { &*(lp.0 as *const CloseCtx) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if ctx.pids.contains(&pid) && wants_close(&facts_of(hwnd)) {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    BOOL(1)
}

/// How long a process other than the island gets to close after its window was asked to. The
/// island needs the full `timeout` (it finishes writes); the settings window saves one small file
/// and exits, so one that is still there after this is not going to leave by itself.
const OTHERS_GRACE: Duration = Duration::from_secs(3);

/// The time `exe` gets to exit after `WM_CLOSE`, out of the caller's `timeout`.
pub fn grace_for(exe: &Path, timeout: Duration) -> Duration {
    let island = exe.file_name().is_some_and(|n| n.eq_ignore_ascii_case("moku.exe"));
    if island { timeout } else { timeout.min(OTHERS_GRACE) }
}

/// How long to wait before looking at the folder again after a round of stopping.
const SETTLE: Duration = Duration::from_millis(300);
/// Rounds of stop-wait-look-again before it is left to the swap (a program that restarts itself).
const MAX_ROUNDS: u32 = 4;

/// Stop every process running from `dir`. Returns how many were running (in all rounds).
pub fn stop_within(dir: &Path, timeout: Duration) -> Result<usize, String> {
    let mut found = find_within(dir);
    if found.is_empty() {
        return Ok(0);
    }
    let mut total = 0;
    for round in 1..=MAX_ROUNDS {
        total += stop_found(&found, timeout)?;
        std::thread::sleep(SETTLE);
        found = find_within(dir);
        if found.is_empty() {
            return Ok(total);
        }
        let list: Vec<String> = found.iter().map(|f| format!("pid {} {}", f.pid, f.path.display())).collect();
        crate::log(&format!("round {round}: still or again running from the folder: {}", list.join(", ")));
    }
    crate::log("something keeps running from the folder; leaving it to the swap");
    Ok(total)
}

/// Post `WM_CLOSE` to the windows of these processes that [`wants_close`] picks.
fn ask_to_close(pids: &[u32]) {
    let ctx = CloseCtx { pids: pids.to_vec() };
    unsafe {
        let _ = EnumWindows(Some(close_windows), LPARAM(&ctx as *const CloseCtx as isize));
    }
}

/// Close, wait for and if need be terminate these processes. Returns how many there were.
fn stop_found(found: &[Found], timeout: Duration) -> Result<usize, String> {
    ask_to_close(&found.iter().map(|f| f.pid).collect::<Vec<_>>());
    let asked = Instant::now();
    let mut stubborn = vec![];
    for f in found {
        let left = (asked + grace_for(&f.path, timeout)).saturating_duration_since(Instant::now()).as_millis() as u32;
        if unsafe { WaitForSingleObject(f.handle.0, left) } != WAIT_OBJECT_0 {
            stubborn.push(f);
        }
    }
    for f in stubborn {
        crate::log(&format!("terminating pid {} ({})", f.pid, f.path.display()));
        unsafe {
            let _ = TerminateProcess(f.handle.0, 1);
            if WaitForSingleObject(f.handle.0, 5000) != WAIT_OBJECT_0 {
                return Err(format!("{} (pid {}) did not stop", f.path.display(), f.pid));
            }
        }
    }
    Ok(found.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, IsWindow, MSG, PM_REMOVE, PeekMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    /// What `EnumWindows` showed for the settings process while its window was open (a real
    /// `moku-settings.exe` of 0.4.1, read off the live process).
    fn settings_window() -> WindowFacts {
        WindowFacts { class: "Window Class".into(), visible: true, tool_window: false, titled: true }
    }

    /// The same process's second top-level window: Slint's winit backend creates it for the event
    /// loop. Visible by its style, a 14 x 14 layered tool window, no title.
    fn winit_event_target() -> WindowFacts {
        WindowFacts { class: "Winit Thread Event Target".into(), visible: true, tool_window: true, titled: false }
    }

    fn facts(class: &str, visible: bool, tool_window: bool, titled: bool) -> WindowFacts {
        WindowFacts { class: class.into(), visible, tool_window, titled }
    }

    #[test]
    fn the_settings_window_is_asked_to_close() {
        assert!(wants_close(&settings_window()));
    }

    /// The bug behind "the settings process did not exit within 10 s and was terminated": the old
    /// rule was "visible", and the event loop's helper window is visible. Closing it destroyed the
    /// mailbox the loop's quit request is posted to.
    #[test]
    fn winits_event_loop_helper_window_is_left_alone() {
        assert!(!wants_close(&winit_event_target()));
    }

    #[test]
    fn only_a_visible_titled_non_tool_window_counts() {
        assert!(wants_close(&facts("Anything", true, false, true)));
        assert!(!wants_close(&facts("Anything", false, false, true)), "hidden: nobody sees it");
        assert!(!wants_close(&facts("Anything", true, true, true)), "a tool window is not the app's window");
        assert!(!wants_close(&facts("Anything", true, false, false)), "no title: not a window a person closes");
    }

    #[test]
    fn the_island_gets_only_its_main_window_closed() {
        assert!(wants_close(&facts("MokuIsland", true, false, true)));
        assert!(wants_close(&facts("MokuIsland", false, false, false)), "its own window procedure decides what to do");
        assert!(!wants_close(&facts("MokuIslandHit", true, false, true)));
        assert!(!wants_close(&facts("MokuTray", true, false, true)));
    }

    #[test]
    fn the_island_gets_the_whole_timeout_and_the_others_a_short_one() {
        let ten = Duration::from_secs(10);
        let island = PathBuf::from(r"C:\Users\x\AppData\Local\Programs\Moku\moku.exe");
        let settings = PathBuf::from(r"C:\Users\x\AppData\Local\Programs\Moku\moku-settings.exe");
        assert_eq!(grace_for(&island, ten), ten);
        assert_eq!(grace_for(&PathBuf::from(r"C:\Moku\MOKU.EXE"), ten), ten, "case does not matter");
        assert_eq!(grace_for(&settings, ten), OTHERS_GRACE);
        assert_eq!(grace_for(&settings, Duration::from_millis(500)), Duration::from_millis(500), "never longer than the caller's timeout");
    }

    /// A window made like the real ones, with a stock class (no registration, nothing painted: a
    /// layered window without alpha is not drawn). `owner` keeps it off the taskbar.
    fn make_window(ex: WINDOW_EX_STYLE, title: PCWSTR, owner: Option<HWND>) -> HWND {
        unsafe { CreateWindowExW(ex | WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT, w!("STATIC"), title, WINDOW_STYLE(WS_POPUP.0 | WS_VISIBLE.0), 0, 0, 14, 14, owner, None, None, None) }.expect("a test window")
    }

    fn pump(ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut msg = MSG::default();
        while Instant::now() < end {
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The real thing on real windows of this test process: one like the settings window, one like
    /// winit's helper. Asking this process's windows to close takes the first and spares the second.
    #[test]
    fn asking_a_process_to_close_spares_the_event_loops_helper_window() {
        let owner = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None) }.expect("an owner");
        let main = make_window(WINDOW_EX_STYLE(0), w!("Moku - Pengaturan (test)"), Some(owner));
        let helper = make_window(WS_EX_TOOLWINDOW, w!(""), Some(owner));

        // What the installer reads off them is what the facts above say.
        let (m, h) = (facts_of(main), facts_of(helper));
        assert!(m.visible && m.titled && !m.tool_window, "{m:?}");
        assert!(h.visible && !h.titled && h.tool_window, "{h:?}");

        ask_to_close(&[std::process::id()]);
        pump(300);
        assert!(!unsafe { IsWindow(Some(main)) }.as_bool(), "the window with a title was closed");
        assert!(unsafe { IsWindow(Some(helper)) }.as_bool(), "the helper window is still there to receive the loop's messages");
        unsafe {
            let _ = DestroyWindow(helper);
            let _ = DestroyWindow(owner);
        }
    }
}
