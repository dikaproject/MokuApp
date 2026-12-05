//! Moku Dock: the right-click menu of an icon. The entries are decided here (pure, tested); the
//! native menu (`TrackPopupMenuEx`) is the thin part at the bottom.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetForegroundWindow, IsWindow, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_CENTERALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_NULL,
};
use windows::core::HSTRING;

use super::model::Item;
use crate::i18n::tr;

/// Most window titles the menu lists.
pub const MAX_WINDOWS: usize = 10;
/// Longest title shown in the menu (characters); longer ones end in an ellipsis.
pub const MAX_TITLE: usize = 60;

/// One line of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A window of the app (a click brings it forward).
    Window { hwnd: isize, title: String },
    Separator,
    /// "Jendela baru": a new window (or the app itself, when it does not run).
    NewWindow,
    /// "Sematkan di Dock": the running app is not pinned.
    Pin,
    /// "Lepas dari Dock": the app is pinned.
    Unpin,
    /// "Tutup": every window of the app is asked to close.
    Close,
}

/// What a click on a menu line does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cmd {
    Window(isize),
    NewWindow,
    Pin,
    Unpin,
    Close,
}

/// The lines of the menu of `item`. `titles` are the titles of its windows, in the order of
/// `item.windows`. First the windows (up to [`MAX_WINDOWS`]), then a separator when there are any, then
/// "Jendela baru", pin or unpin, and, when something runs, "Tutup".
pub fn entries(item: &Item, titles: &[(isize, String)]) -> Vec<Entry> {
    let mut out: Vec<Entry> = item
        .windows
        .iter()
        .take(MAX_WINDOWS)
        .map(|h| Entry::Window { hwnd: *h, title: titles.iter().find(|(t, _)| t == h).map(|(_, s)| s.clone()).unwrap_or_default() })
        .collect();
    if !out.is_empty() {
        out.push(Entry::Separator);
    }
    out.push(Entry::NewWindow);
    out.push(if item.pinned.is_some() { Entry::Unpin } else { Entry::Pin });
    if !item.windows.is_empty() {
        out.push(Entry::Close);
    }
    out
}

/// A title for the menu: one line, no longer than [`MAX_TITLE`] characters.
pub fn menu_title(title: &str) -> String {
    let one: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= MAX_TITLE {
        return one;
    }
    let mut short: String = one.chars().take(MAX_TITLE - 1).collect();
    short.push('\u{2026}');
    short
}

/// The command a menu line stands for.
pub fn cmd_of(entry: &Entry) -> Option<Cmd> {
    match entry {
        Entry::Window { hwnd, .. } => Some(Cmd::Window(*hwnd)),
        Entry::Separator => None,
        Entry::NewWindow => Some(Cmd::NewWindow),
        Entry::Pin => Some(Cmd::Pin),
        Entry::Unpin => Some(Cmd::Unpin),
        Entry::Close => Some(Cmd::Close),
    }
}

// ---- the native menu -----------------------------------------------------------------------------------------

/// What a line says.
fn label_of(entry: &Entry) -> String {
    match entry {
        Entry::Window { title, .. } => {
            let t = menu_title(title);
            // `&` in a title would underline the next letter.
            if t.is_empty() { tr("(tanpa judul)", "(untitled)").to_string() } else { t.replace('&', "&&") }
        }
        Entry::Separator => String::new(),
        Entry::NewWindow => tr("Jendela baru", "New window").to_string(),
        Entry::Pin => tr("Sematkan di Dock", "Pin to Dock").to_string(),
        Entry::Unpin => tr("Lepas dari Dock", "Unpin from Dock").to_string(),
        Entry::Close => tr("Tutup", "Close").to_string(),
    }
}

/// Does this choice leave the foreground to the app it starts or raises (so it is not given back)?
fn takes_foreground(cmd: &Option<Cmd>) -> bool {
    matches!(cmd, Some(Cmd::Window(_) | Cmd::NewWindow))
}

/// What the menu ended with: the choice, and the window that was in front before it (`0`: none).
pub struct Chosen {
    pub cmd: Option<Cmd>,
    pub before: isize,
}

/// Show the menu at `at` (screen px, the bottom centre of the menu) and wait for a choice: a modal loop, so
/// call it with the app free. `owner` is the dock's hidden strip window: Win32 wants the menu's owner to be
/// the foreground window while the menu is up, or the menu does not close when the user clicks elsewhere. The
/// window that was in front is given back when the menu closes without a choice that brings another one up;
/// after one that does ("Jendela baru" starts an app) it is handed to the caller, to give back if the launch fails.
pub fn track(owner: HWND, entries: &[Entry], at: (i32, i32)) -> Chosen {
    // SAFETY: plain Win32 menu calls on this thread; the strings outlive their calls.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return Chosen { cmd: None, before: 0 } };
        for (i, e) in entries.iter().enumerate() {
            let _ = match e {
                Entry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None),
                _ => AppendMenuW(menu, MF_STRING, i + 1, &HSTRING::from(label_of(e))),
            };
        }
        let before = GetForegroundWindow();
        let _ = SetForegroundWindow(owner);
        let id = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_CENTERALIGN).0, at.0, at.1, owner, None).0 as usize;
        // The documented companion of `SetForegroundWindow` for menus.
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let cmd = id.checked_sub(1).and_then(|i| entries.get(i)).and_then(cmd_of);
        if !takes_foreground(&cmd) && !before.is_invalid() && before != owner && IsWindow(Some(before)).as_bool() {
            let _ = SetForegroundWindow(before);
        }
        Chosen { cmd, before: if before.is_invalid() || before == owner { 0 } else { before.0 as isize } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::dock::model::AppKey;

    fn item(pinned: Option<usize>, windows: &[isize]) -> Item {
        Item { key: AppKey::path(r"c:\apps\tool.exe"), name: "Tool".into(), pinned, windows: windows.to_vec(), foreground: false, flashing: false }
    }

    fn titles(hs: &[isize]) -> Vec<(isize, String)> {
        hs.iter().map(|h| (*h, format!("Window {h}"))).collect()
    }

    #[test]
    fn menu_items_for_pinned_running_item() {
        let it = item(Some(0), &[7, 8]);
        let e = entries(&it, &titles(&[7, 8]));
        assert_eq!(
            e,
            vec![
                Entry::Window { hwnd: 7, title: "Window 7".into() },
                Entry::Window { hwnd: 8, title: "Window 8".into() },
                Entry::Separator,
                Entry::NewWindow,
                Entry::Unpin,
                Entry::Close,
            ]
        );
        // A running app that is not pinned offers to pin it.
        let e = entries(&item(None, &[7]), &titles(&[7]));
        assert_eq!(e[1..], [Entry::Separator, Entry::NewWindow, Entry::Pin, Entry::Close]);
        // A pinned app that does not run: no windows, no separator, nothing to close.
        let e = entries(&item(Some(2), &[]), &[]);
        assert_eq!(e, vec![Entry::NewWindow, Entry::Unpin]);
        // Many windows: ten at most, the most recent first (the order given).
        let hs: Vec<isize> = (1..=14).collect();
        let e = entries(&item(None, &hs), &titles(&hs));
        let wins: Vec<isize> = e.iter().filter_map(|x| if let Entry::Window { hwnd, .. } = x { Some(*hwnd) } else { None }).collect();
        assert_eq!(wins, (1..=10).collect::<Vec<isize>>());
        assert_eq!(e.len(), 10 + 1 + 3, "windows, a separator, new window, pin, close");
        // A window whose title is not known still gets a line (its handle is all that is needed).
        let e = entries(&item(None, &[9]), &[]);
        assert_eq!(e[0], Entry::Window { hwnd: 9, title: String::new() }, "an unknown title is empty here; the menu says 'untitled'");
        // Titles are one line, and short.
        assert_eq!(menu_title("Catatan\r\nbaru"), "Catatan baru");
        assert_eq!(menu_title("  spaced   out  "), "spaced out");
        let long = "x".repeat(100);
        let t = menu_title(&long);
        assert_eq!(t.chars().count(), MAX_TITLE);
        assert!(t.ends_with('\u{2026}'));
        assert_eq!(menu_title("Dokumen \u{1F600} akhir"), "Dokumen \u{1F600} akhir", "characters, not bytes");
        // Every line has a command, but the separator.
        assert_eq!(cmd_of(&Entry::Separator), None);
        assert_eq!(cmd_of(&Entry::Window { hwnd: 3, title: "a".into() }), Some(Cmd::Window(3)));
        assert_eq!(cmd_of(&Entry::NewWindow), Some(Cmd::NewWindow));
        assert_eq!(cmd_of(&Entry::Pin), Some(Cmd::Pin));
        assert_eq!(cmd_of(&Entry::Unpin), Some(Cmd::Unpin));
        assert_eq!(cmd_of(&Entry::Close), Some(Cmd::Close));
    }
}
