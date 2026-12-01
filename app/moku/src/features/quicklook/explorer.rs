//! Which item is selected in the File Explorer window in front.
//!
//! Asked of Explorer itself through the shell's own COM objects (`IShellWindows` → the window's
//! `IShellBrowser` → its active view's selection), the same way other shell tools do it. Nothing is
//! injected into Explorer, no key is sent and the clipboard is not touched. It must run on a
//! thread of its own (it initialises COM there).
//!
//! Only a window whose top-level window is the one in front counts, and with tabs only the tab that
//! is showing. The desktop and other programs' file dialogs are not covered.

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider};
use windows::Win32::UI::Shell::{IFolderView2, IShellBrowser, IShellItemArray, IShellWindows, SID_STopLevelBrowser, SIGDN_FILESYSPATH, ShellWindows, SVGIO_SELECTION};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsWindowVisible};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface;

/// Why nothing was found (for the pill's wording and the log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoSelection {
    /// The window in front is not a File Explorer window.
    NotExplorer,
    /// It is, but nothing is selected.
    Nothing,
    /// Explorer did not answer (COM error).
    Failed(String),
}

struct ComGuard;
impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// The first selected item of the Explorer window in front (`foreground`), as a file system path.
pub fn selected_path(foreground: HWND) -> Result<PathBuf, NoSelection> {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() {
        return Err(NoSelection::Failed(format!("CoInitializeEx: {hr:?}")));
    }
    let _com = ComGuard;
    let fail = |what: &str, e: windows::core::Error| NoSelection::Failed(format!("{what}: {e}"));

    let windows: IShellWindows = unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.map_err(|e| fail("ShellWindows", e))?;
    let count = unsafe { windows.Count() }.map_err(|e| fail("GetCount", e))?;
    let root = unsafe { GetAncestor(foreground, GA_ROOT) };
    let mut saw_explorer = false;
    for i in 0..count {
        let Ok(disp) = (unsafe { windows.Item(&VARIANT::from(i)) }) else { continue };
        let Ok(sp) = disp.cast::<IServiceProvider>() else { continue };
        let Ok(browser) = (unsafe { sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) }) else { continue };
        let Ok(hwnd) = (unsafe { browser.GetWindow() }) else { continue };
        if unsafe { GetAncestor(hwnd, GA_ROOT) } != root || root.0.is_null() {
            continue;
        }
        // With tabs, every tab is a shell window under the same top-level window; only the one
        // that is showing is visible.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            continue;
        }
        saw_explorer = true;
        let view = unsafe { browser.QueryActiveShellView() }.map_err(|e| fail("QueryActiveShellView", e))?;
        let folder: IFolderView2 = view.cast().map_err(|e| fail("IFolderView2", e))?;
        let Ok(items) = (unsafe { folder.Items::<IShellItemArray>(SVGIO_SELECTION) }) else { continue };
        let n = unsafe { items.GetCount() }.unwrap_or(0);
        if n == 0 {
            continue;
        }
        let item = unsafe { items.GetItemAt(0) }.map_err(|e| fail("GetItemAt", e))?;
        let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.map_err(|e| fail("GetDisplayName", e))?;
        let path = unsafe { name.to_string() }.map_err(|e| NoSelection::Failed(format!("path: {e}")));
        unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
        return path.map(PathBuf::from);
    }
    Err(if saw_explorer { NoSelection::Nothing } else { NoSelection::NotExplorer })
}
