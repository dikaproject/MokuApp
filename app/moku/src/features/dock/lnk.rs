//! Moku Dock: what a `.lnk` pin points at.
//!
//! A pin made from a taskbar shortcut is a `.lnk` file. To tell which windows belong to it the dock
//! needs the link's own AppUserModelID (when it has one) and the file it starts
//! ([`LnkTarget`](super::model::LnkTarget)). Reading a link is file and COM work, so it happens on a
//! worker thread, once per link ([`LnkCache`]), and [`items`](super::model::items) only ever asks the
//! cache.

use std::collections::HashMap;
use std::path::Path;

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface};

use super::DockState;
use super::model::LnkTarget;
use super::windows::{PKEY_APPUSERMODEL_ID, store_string};
use crate::app::{App, Ui};
use crate::helper::icon::Com;

fn given(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// The AUMID an `explorer.exe shell:AppsFolder\<AUMID>` link names in its arguments.
fn aumid_in_args(args: &str) -> Option<String> {
    let lower = args.to_ascii_lowercase();
    let at = lower.find("shell:appsfolder\\")? + "shell:appsfolder\\".len();
    let rest = args.get(at..)?;
    let end = rest.find(['"', ' ', '\t']).unwrap_or(rest.len());
    Some(rest[..end].trim().to_string()).filter(|a| !a.is_empty())
}

/// Make a [`LnkTarget`] of what was read from a link: its AppUserModelID property, its target path
/// and its arguments. Blank is none. A link to `explorer.exe` that has arguments is not "File Explorer"
/// but a way to tell Explorer to open something (a folder, a packaged app by `shell:AppsFolder\...`):
/// its path is dropped (it would claim every Explorer window), and the AUMID it names, if the link
/// has none of its own, is taken from the arguments.
pub fn lnk_target(aumid: Option<&str>, path: Option<&str>, args: Option<&str>) -> LnkTarget {
    let mut aumid = given(aumid).map(String::from);
    let mut path = given(path).map(String::from);
    let args = given(args);
    let explorer = path.as_deref().is_some_and(|p| p.rsplit(['\\', '/']).next().is_some_and(|f| f.eq_ignore_ascii_case("explorer.exe")));
    if explorer && let Some(args) = args {
        // Explorer told to open something: not File Explorer, and a packaged app if it says so.
        path = None;
        if aumid.is_none() {
            aumid = aumid_in_args(args);
        }
    }
    LnkTarget { aumid, path }
}

/// File Explorer's own taskbar link names the app by its AUMID and no file, and its windows have no
/// AUMID of their own: they are told apart by `explorer.exe`. So that pin matches them, the link
/// starts `explorer` (the Windows folder's, passed in) when it says it is File Explorer.
pub fn with_explorer_path(mut t: LnkTarget, explorer: &str) -> LnkTarget {
    if t.path.is_none() && t.aumid.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(EXPLORER_AUMID)) {
        t.path = Some(explorer.to_string());
    }
    t
}

/// The AppUserModelID Windows gives File Explorer.
pub const EXPLORER_AUMID: &str = "Microsoft.Windows.Explorer";

fn text(buf: &[u16]) -> Option<String> {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim().to_string()).filter(|s| !s.is_empty())
}

/// Read a shortcut (read-only: the file is never written). Blocking, and the thread needs COM
/// ([`Com`]); `None` when the file is not a readable link.
pub fn resolve(lnk: &Path) -> Option<LnkTarget> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut path = [0u16; 1024];
        // A link to something that is not a file (a packaged app) has no path: that is fine.
        let _ = link.GetPath(&mut path, std::ptr::null_mut(), 0);
        let mut args = [0u16; 1024];
        let _ = link.GetArguments(&mut args);
        let aumid = link.cast::<IPropertyStore>().ok().and_then(|s| store_string(&s, &PKEY_APPUSERMODEL_ID));
        Some(with_explorer_path(lnk_target(aumid.as_deref(), text(&path).as_deref(), text(&args).as_deref()), &super::pins::explorer_exe()))
    }
}

enum Slot {
    Pending,
    /// The answer; `None` when the file is not a readable link (an answer too: not asked again).
    Done(Option<LnkTarget>),
}

/// The links read so far, by the pin's target string.
#[derive(Default)]
pub struct LnkCache {
    slots: HashMap<String, Slot>,
}

impl LnkCache {
    /// What `lnk` points at, once it has been read.
    pub fn get(&self, lnk: &str) -> Option<LnkTarget> {
        match self.slots.get(lnk) {
            Some(Slot::Done(t)) => t.clone(),
            _ => None,
        }
    }

    /// Is any of the links being read right now?
    pub fn pending(&self) -> bool {
        self.slots.values().any(|s| matches!(s, Slot::Pending))
    }

    /// Which of `lnks` have to be read: those that are neither read nor being read, each once, in the
    /// order given; they become pending. Links that are no longer wanted (`lnks` is the whole list of
    /// the pins that are links) are forgotten, so a link that is pinned again later is read again
    /// (the file may have changed).
    pub fn begin(&mut self, lnks: &[String]) -> Vec<String> {
        self.slots.retain(|k, _| lnks.contains(k));
        let mut ask = vec![];
        for l in lnks {
            if !self.slots.contains_key(l) {
                self.slots.insert(l.clone(), Slot::Pending);
                ask.push(l.clone());
            }
        }
        ask
    }

    /// The worker's answers. An answer for a link that was dropped meanwhile is ignored.
    pub fn finish(&mut self, results: Vec<(String, Option<LnkTarget>)>) {
        for (l, t) in results {
            if matches!(self.slots.get(&l), Some(Slot::Pending)) {
                self.slots.insert(l, Slot::Done(t));
            }
        }
    }

    /// Read what has to be read, on a worker thread, and tell the dock when it is done.
    pub fn request(app: &mut App, lnks: &[String]) {
        let ask = app.state_mut::<DockState>().lnks.begin(lnks);
        if ask.is_empty() {
            return;
        }
        let batch = ask.clone();
        let spawned = std::thread::Builder::new().name("dock-lnk".into()).spawn(move || {
            let _com = Com::init();
            let results: Vec<(String, Option<LnkTarget>)> = batch.into_iter().map(|l| (l.clone(), resolve(Path::new(&l)))).collect();
            Ui::post(move |app| {
                app.state_mut::<DockState>().lnks.finish(results);
                super::changed(app);
            });
        });
        if spawned.is_err() {
            // Nothing could be read: not an endless wait; the links are answers of "unreadable".
            let results = ask.into_iter().map(|l| (l, None)).collect();
            app.state_mut::<DockState>().lnks.finish(results);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(aumid: Option<&str>, path: Option<&str>) -> LnkTarget {
        LnkTarget { aumid: aumid.map(String::from), path: path.map(String::from) }
    }

    #[test]
    fn a_link_is_what_it_says_except_when_it_is_only_a_way_to_tell_explorer() {
        // Plain: both are kept, trimmed.
        assert_eq!(lnk_target(Some(" com.squirrel.Slack.slack "), Some(r"C:\Apps\Slack\slack.exe"), None), t(Some("com.squirrel.Slack.slack"), Some(r"C:\Apps\Slack\slack.exe")));
        assert_eq!(lnk_target(None, Some(r"C:\Program Files\Microsoft VS Code\Code.exe"), Some("")), t(None, Some(r"C:\Program Files\Microsoft VS Code\Code.exe")));
        // Blank is none; a link that says nothing says nothing.
        assert_eq!(lnk_target(Some("  "), Some(""), None), LnkTarget::default());
        // File Explorer's own link: explorer.exe, no arguments: it IS the explorer pin.
        assert_eq!(lnk_target(None, Some(r"C:\Windows\explorer.exe"), None), t(None, Some(r"C:\Windows\explorer.exe")));
        // Explorer told to open a folder or an app: not File Explorer. Its path would claim every Explorer window.
        assert_eq!(lnk_target(None, Some(r"C:\Windows\explorer.exe"), Some(r"D:\Projects")), t(None, None));
        assert_eq!(lnk_target(None, Some(r"C:\WINDOWS\Explorer.EXE"), Some(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")), t(Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None));
        assert_eq!(lnk_target(None, Some(r"C:\Windows\explorer.exe"), Some(r#""shell:appsfolder\Some.App_abc!Main" /x"#)), t(Some("Some.App_abc!Main"), None));
        // The link's own AUMID wins over the one in the arguments.
        assert_eq!(lnk_target(Some("Own.Id"), Some(r"C:\Windows\explorer.exe"), Some(r"shell:AppsFolder\Other.Id!App")), t(Some("Own.Id"), None));
        // Arguments of any other program are its business.
        assert_eq!(lnk_target(None, Some(r"C:\Apps\tool.exe"), Some("--profile work")), t(None, Some(r"C:\Apps\tool.exe")));
        assert_eq!(lnk_target(None, None, Some(r"shell:AppsFolder\X.Y!App")), t(None, None), "arguments are only read for explorer.exe");
    }

    #[test]
    fn the_file_explorer_link_starts_explorer() {
        let explorer = r"C:\Windows\explorer.exe";
        // The taskbar's own File Explorer link: an AUMID and no file.
        assert_eq!(with_explorer_path(t(Some("Microsoft.Windows.Explorer"), None), explorer), t(Some("Microsoft.Windows.Explorer"), Some(explorer)));
        assert_eq!(with_explorer_path(t(Some("microsoft.windows.explorer"), None), explorer).path.as_deref(), Some(explorer), "whatever its case");
        // Anything else is left alone: another app, a link that has its own file, a link that says nothing.
        assert_eq!(with_explorer_path(t(Some("Chrome"), None), explorer), t(Some("Chrome"), None));
        assert_eq!(with_explorer_path(t(Some("Microsoft.Windows.Explorer"), Some(r"D:\x\files.exe")), explorer).path.as_deref(), Some(r"D:\x\files.exe"));
        assert_eq!(with_explorer_path(LnkTarget::default(), explorer), LnkTarget::default());
    }

    #[test]
    fn the_cache_reads_each_link_once_and_follows_the_pins() {
        let mut c = LnkCache::default();
        let (a, b) = (r"C:\p\a.lnk".to_string(), r"C:\p\b.lnk".to_string());
        assert!(!c.pending());
        assert_eq!(c.begin(&[a.clone(), b.clone(), a.clone()]), vec![a.clone(), b.clone()], "once each, in order");
        assert!(c.pending());
        assert!(c.begin(&[a.clone(), b.clone()]).is_empty(), "while they are being read they are not asked again");
        assert_eq!(c.get(&a), None, "not read yet");
        c.finish(vec![(a.clone(), Some(t(Some("A.App"), None))), (b.clone(), None)]);
        assert!(!c.pending());
        assert_eq!(c.get(&a), Some(t(Some("A.App"), None)));
        assert_eq!(c.get(&b), None, "an unreadable link is an answer: not asked again");
        assert!(c.begin(&[a.clone(), b.clone()]).is_empty());
        // A new pin is read alone.
        let d = r"C:\p\d.lnk".to_string();
        assert_eq!(c.begin(&[a.clone(), b.clone(), d.clone()]), vec![d.clone()]);
        // A link that is no longer pinned is forgotten; pinned again, it is read again.
        c.finish(vec![(d.clone(), Some(t(None, Some(r"C:\d.exe"))))]);
        assert!(c.begin(&[a.clone()]).is_empty());
        assert_eq!(c.get(&d), None);
        assert_eq!(c.begin(&[a.clone(), d.clone()]), vec![d.clone()]);
        // An answer nobody waits for (dropped meanwhile) is ignored.
        c.finish(vec![(r"C:\p\stranger.lnk".into(), Some(t(Some("X"), None)))]);
        assert_eq!(c.get(r"C:\p\stranger.lnk"), None);
        assert!(c.begin(&[]).is_empty());
    }
}
