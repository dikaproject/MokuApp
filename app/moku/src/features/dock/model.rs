//! Moku Dock, the pure model (no Windows API, no `App`, no clock): which icons the dock shows and
//! in what order ([`items`]), which windows count ([`eligible`]), how the icons grow under the
//! pointer ([`magnify`]) and what a click does ([`click`]). The window tracker (`windows.rs`), the
//! pins file (`pins.rs`) and the view feed it plain values, so every rule here is unit-tested.

use serde::{Deserialize, Serialize};

/// What an app is, as the dock sees it. The ladder that decides it (the first that exists wins):
/// the window's own AppUserModelID, the process's AppUserModelID, the process image path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AppKey {
    /// An AppUserModelID, as the window or the process reported it (its case is kept; two AUMIDs
    /// that differ only in case are the same app, see [`AppKey::same_app`]).
    Aumid(String),
    /// A file path: lowercased, backslashes, no `\\?\` prefix, no trailing slash ([`AppKey::path`]).
    Path(String),
}

/// A pinned app. `target` is a `.lnk` path, an AUMID (also `shell:AppsFolder\<AUMID>`) or an exe path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub name: String,
    pub target: String,
}

/// One window the tracker found (already filtered with [`eligible`]).
#[derive(Clone, Debug, PartialEq)]
pub struct WinInfo {
    pub hwnd: isize,
    pub key: AppKey,
    /// The image path of the window's process, lowercased and normalised like [`AppKey::path`]: what
    /// a pin that is an exe path (or a `.lnk` that points at one) is matched against, and what an app
    /// is relaunched from. EMPTY when the window names its own app (a UWP frame is hosted by
    /// `ApplicationFrameHost.exe`, a Chrome PWA window is not `chrome.exe`'s app): such a window is
    /// matched and relaunched by its AUMID only.
    pub exe: String,
    /// The image path of the window's process, normalised, whatever names the app (so also for a window with its
    /// own AUMID, where `exe` is empty). EMPTY when the process cannot be read. It matches no pin: it is where
    /// to look for an icon, and to relaunch from, when the AUMID gives neither ([`image_fallback`]).
    pub image: String,
    pub title: String,
    pub minimized: bool,
    pub flashing: bool,
}

/// The image path that stands in for an app keyed by an AUMID when the AUMID gives no icon and cannot be
/// started: the image of its process (a portable app, a dev build, a Chrome PWA, whose window names an AUMID
/// that `shell:AppsFolder` does not know). `None` for an app keyed by its path (that is the image), for a
/// process that could not be read, and for `ApplicationFrameHost.exe`: it hosts every UWP frame, and its
/// icon and its start are nobody's. Pure.
pub fn image_fallback(key: &AppKey, image: &str) -> Option<AppKey> {
    let image = image.trim();
    if matches!(key, AppKey::Path(_)) || image.is_empty() || image.rsplit(['\\', '/']).next().is_some_and(|f| f.eq_ignore_ascii_case("applicationframehost.exe")) {
        return None;
    }
    Some(AppKey::path(image))
}

/// The image path to relaunch an app from when its AUMID cannot be started: the window's `exe` when it has one
/// (a pin matches it), else the image of its process ([`image_fallback`]). Pure.
pub fn relaunch_image(key: &AppKey, exe: &str, image: &str) -> Option<String> {
    if !exe.trim().is_empty() {
        return Some(exe.to_string());
    }
    image_fallback(key, image).map(|k| k.parsing_name())
}

/// What a `.lnk` pin points at, as the resolver found it ([`items`] is given a function for it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LnkTarget {
    /// The link's own `System.AppUserModel.ID`, when it has one (Squirrel apps, packaged apps).
    pub aumid: Option<String>,
    /// The file the link starts.
    pub path: Option<String>,
}

/// One icon of the dock.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub key: AppKey,
    pub name: String,
    /// Index into the pins for a pinned item.
    pub pinned: Option<usize>,
    /// Its windows, in the order [`items`] was given them (most recent first).
    pub windows: Vec<isize>,
    pub foreground: bool,
    pub flashing: bool,
}

/// What a click on an icon does ([`click`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Launch,
    NewInstance,
    Activate(isize),
    Minimize(isize),
}

/// The prefix a taskbar pin or a launcher entry puts before an AUMID.
const APPS_FOLDER: &str = "shell:appsfolder\\";

impl AppKey {
    /// An AUMID (`shell:AppsFolder\` in front of it is dropped).
    pub fn aumid(s: &str) -> AppKey {
        let s = s.trim();
        AppKey::Aumid(strip_prefix_ci(s, APPS_FOLDER).unwrap_or(s).to_string())
    }

    /// A file path, normalised so that two spellings of one file are one key: no quotes, no `\\?\`,
    /// backslashes, no doubled or trailing backslash (a drive root keeps its one), lowercase.
    pub fn path(p: &str) -> AppKey {
        let p = p.trim().trim_matches('"').trim();
        let p = p.strip_prefix(r"\\?\").unwrap_or(p);
        let unc = p.starts_with(r"\\") || p.starts_with("//");
        let mut out = String::with_capacity(p.len());
        let mut last_sep = false;
        for c in p.chars() {
            let sep = c == '\\' || c == '/';
            if sep && last_sep {
                continue;
            }
            out.push(if sep { '\\' } else { c });
            last_sep = sep;
        }
        if unc && !out.starts_with(r"\\") {
            out.insert(0, '\\');
        }
        while out.len() > 3 && out.ends_with('\\') {
            out.pop();
        }
        AppKey::Path(out.to_lowercase())
    }

    /// The key of what a pin's `target` (or a resolved `.lnk`) names: a path when it looks like
    /// one (a drive or UNC path, a slash, `.lnk` / `.exe`), else an AUMID.
    pub fn of_target(target: &str) -> AppKey {
        let t = target.trim();
        if strip_prefix_ci(t, APPS_FOLDER).is_some() {
            return AppKey::aumid(t);
        }
        let lower = t.to_ascii_lowercase();
        let drive = t.len() >= 2 && t.as_bytes()[1] == b':' && t.as_bytes()[0].is_ascii_alphabetic();
        if drive || t.contains(['\\', '/']) || lower.ends_with(".lnk") || lower.ends_with(".exe") { AppKey::path(t) } else { AppKey::aumid(t) }
    }

    /// Are these the same app? AUMIDs are compared without case; paths are already normalised.
    pub fn same_app(&self, other: &AppKey) -> bool {
        match (self, other) {
            (AppKey::Aumid(a), AppKey::Aumid(b)) => a.eq_ignore_ascii_case(b),
            (AppKey::Path(a), AppKey::Path(b)) => a == b,
            _ => false,
        }
    }

    /// What to hand the shell to get this app's icon or to start it: the path, or
    /// `shell:AppsFolder\<AUMID>`.
    pub fn parsing_name(&self) -> String {
        match self {
            AppKey::Aumid(a) => format!(r"shell:AppsFolder\{a}"),
            AppKey::Path(p) => p.clone(),
        }
    }
}

/// The spelling of a file path every comparison uses ([`AppKey::path`]'s), as a plain string.
pub fn norm_path(p: &str) -> String {
    match AppKey::path(p) {
        AppKey::Path(s) => s,
        AppKey::Aumid(_) => String::new(),
    }
}
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

impl Pin {
    /// The pin's identity: what a window has to be to belong to it, and what its icon is made from.
    pub fn key(&self) -> AppKey {
        AppKey::of_target(&self.target)
    }
}

/// A readable name for an app that is running but not pinned: the exe's name for a path
/// (`chrome.exe` is "Chrome"), the last word of the package name for an AUMID
/// (`Microsoft.WindowsCalculator_8wekyb3d8bbwe!App` is "Windows Calculator").
fn display_name(key: &AppKey) -> String {
    let raw = match key {
        AppKey::Path(p) => {
            let file = p.rsplit('\\').next().unwrap_or(p);
            file.rsplit_once('.').map_or(file, |(stem, _)| stem).to_string()
        }
        AppKey::Aumid(a) => {
            let package = a.split('!').next().unwrap_or(a);
            // `Name_<13 characters of publisher id>`
            let package = match package.rsplit_once('_') {
                Some((name, id)) if id.len() == 13 && id.chars().all(|c| c.is_ascii_alphanumeric()) => name,
                _ => package,
            };
            package.rsplit('.').find(|s| !s.is_empty()).unwrap_or(package).to_string()
        }
    };
    let mut out = String::with_capacity(raw.len() + 2);
    let mut prev: Option<char> = None;
    for c in raw.chars() {
        // "WindowsCalculator" -> "Windows Calculator"; "chrome" -> "Chrome".
        if c.is_uppercase() && prev.is_some_and(|p| p.is_lowercase() || p.is_ascii_digit()) {
            out.push(' ');
        }
        if out.is_empty() {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        prev = Some(c);
    }
    if out.trim().is_empty() {
        match key {
            AppKey::Aumid(s) | AppKey::Path(s) => s.clone(),
        }
    } else {
        out
    }
}

pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const WS_EX_APPWINDOW: u32 = 0x0004_0000;

/// Does this window get an icon? The taskbar's rule: visible, not cloaked (another virtual desktop,
/// or the hidden twin of a UWP window), a title, and either no owner and not a tool window, or
/// `WS_EX_APPWINDOW`, which says "I am a taskbar window" whatever the owner and the tool bit say.
/// `visible` is `IsWindowVisible`; a window with `WS_CHILD` is never a taskbar window.
pub fn eligible(style: u32, ex_style: u32, owned: bool, cloaked: bool, visible: bool, title_len: usize) -> bool {
    if !visible || cloaked || title_len == 0 || style & WS_CHILD != 0 {
        return false;
    }
    ex_style & WS_EX_APPWINDOW != 0 || (!owned && ex_style & WS_EX_TOOLWINDOW == 0)
}

/// Does the window belong to what `identity` names? The same app by key (AUMID, or path), or an exe
/// path that is the window's own `exe`: an Electron app has only the process's AUMID for a key, and
/// its pin is the exe. A window without an `exe` matches by key only.
fn belongs(identity: &AppKey, w: &WinInfo) -> bool {
    identity.same_app(&w.key) || matches!(identity, AppKey::Path(p) if !w.exe.is_empty() && *p == w.exe)
}

/// The icons of the dock: one per pin (in pin order, running or not), then one per running app that
/// is not pinned, in the order its first window comes in `wins`. [`separator_at`] is where the
/// pins end.
///
/// * `wins` is the tracker's list. The order matters: apps appear in the order of their first
///   window, so the tracker keeps that order stable (never the z-order, or the icons would
///   shuffle on every click), and the windows of one app keep their order in `wins`, most recent
///   first, which is what [`click`] activates.
/// * A window belongs to the first pin it matches: the pin's AUMID is the window's, or the pin's exe
///   path is the window's `exe` (see [`WinInfo::exe`]). For a `.lnk` pin that is its AUMID, if it has
///   one, and the path it starts, as `resolve_lnk` says. `resolve_lnk` is only asked about `.lnk`
///   pins and only when something runs; it reads the file system, so the caller caches it.
/// * A pinned item is keyed and named after its pin, so its icon is the pin's (a `.lnk`'s icon is
///   the app's real icon); an unpinned one is keyed by what its windows report.
pub fn items(pins: &[Pin], wins: &[WinInfo], fg: Option<isize>, resolve_lnk: impl Fn(&str) -> Option<LnkTarget>) -> Vec<Item> {
    let mut out: Vec<Item> = pins.iter().enumerate().map(|(i, p)| Item { key: p.key(), name: p.name.clone(), pinned: Some(i), windows: vec![], foreground: false, flashing: false }).collect();
    // What each pin is: its own key, and for a `.lnk` its AUMID and the file it starts.
    let identities: Vec<Vec<AppKey>> = if wins.is_empty() {
        vec![]
    } else {
        pins.iter()
            .zip(&out)
            .map(|(p, it)| {
                let mut ids = vec![it.key.clone()];
                if p.target.trim().to_ascii_lowercase().ends_with(".lnk")
                    && let Some(t) = resolve_lnk(&p.target)
                {
                    ids.extend(t.aumid.filter(|a| !a.trim().is_empty()).map(|a| AppKey::aumid(&a)));
                    ids.extend(t.path.filter(|f| !f.trim().is_empty()).map(|f| AppKey::path(&f)));
                }
                ids
            })
            .collect()
    };
    let boundary = pins.len();
    for w in wins {
        let slot = identities
            .iter()
            .position(|ids| ids.iter().any(|k| belongs(k, w)))
            .or_else(|| out[boundary..].iter().position(|it| it.key.same_app(&w.key)).map(|j| boundary + j));
        let idx = slot.unwrap_or_else(|| {
            out.push(Item { key: w.key.clone(), name: display_name(&w.key), pinned: None, windows: vec![], foreground: false, flashing: false });
            out.len() - 1
        });
        let it = &mut out[idx];
        it.windows.push(w.hwnd);
        it.flashing |= w.flashing;
    }
    for it in &mut out {
        it.foreground = fg.is_some_and(|f| it.windows.contains(&f));
    }
    out
}

/// Where the thin separator goes: the number of pinned items at the front of `items`.
pub fn separator_at(items: &[Item]) -> usize {
    items.iter().take_while(|i| i.pinned.is_some()).count()
}

/// How far from the pointer an icon still grows, in icon widths (cosine falloff).
pub const REACH_ICONS: f32 = 2.5;

/// Mac-style magnification. `n` icons of slot width `base` sit edge to edge; the pointer is at
/// `pointer_x`, measured from the left edge of the strip as it is without magnification (`None`:
/// the pointer is not on the dock). Each icon is the pair `(x, scale)`: its left edge in that same
/// space, and its scale, which falls off as a cosine from `1 + amount / 100` under the pointer to 1
/// at [`REACH_ICONS`] icon widths away. The scaled strip is wider than `n * base` and stays centred
/// on it, so its first `x` goes negative while the pointer is near. `amount` is the setting, 0 to
/// 100; 0, no pointer, or a pointer out of reach leave everything at scale 1.
pub fn magnify(n: usize, base: f32, pointer_x: Option<f32>, amount: f32) -> Vec<(f32, f32)> {
    let base = if base.is_finite() { base.max(0.0) } else { 0.0 };
    let peak = 1.0 + if amount.is_finite() { amount.clamp(0.0, 100.0) } else { 0.0 } / 100.0;
    let reach = REACH_ICONS * base;
    let pointer = pointer_x.filter(|p| p.is_finite() && peak > 1.0 && reach > 0.0);
    let scales: Vec<f32> = (0..n)
        .map(|i| {
            let Some(p) = pointer else { return 1.0 };
            let d = (p - (i as f32 + 0.5) * base).abs();
            if d >= reach { 1.0 } else { 1.0 + (peak - 1.0) * 0.5 * (1.0 + (std::f32::consts::PI * d / reach).cos()) }
        })
        .collect();
    let total: f32 = scales.iter().map(|s| s * base).sum();
    let mut x = (n as f32 * base - total) / 2.0;
    scales
        .into_iter()
        .map(|s| {
            let at = x;
            x += s * base;
            (at, s)
        })
        .collect()
}

/// What a click on `item` does. `fg` is the foreground window; `shift` is Shift or the middle button.
/// A new instance on request; a launch when nothing of it runs; when one of its windows is in front,
/// the only one is minimised (the Windows habit) and with several the next one comes forward (in
/// window-handle order, which no raise changes, so repeated clicks visit all of them); otherwise the
/// most recent window, which is the first of `item.windows`.
pub fn click(item: &Item, fg: Option<isize>, shift: bool) -> Click {
    if shift {
        return Click::NewInstance;
    }
    let Some(&first) = item.windows.first() else { return Click::Launch };
    let Some(front) = fg.filter(|f| item.windows.contains(f)) else { return Click::Activate(first) };
    if item.windows.len() == 1 {
        return Click::Minimize(front);
    }
    let next = item.windows.iter().copied().filter(|&h| h > front).min().or_else(|| item.windows.iter().copied().min());
    Click::Activate(next.unwrap_or(first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_lnk(_: &str) -> Option<LnkTarget> {
        None
    }

    fn win(hwnd: isize, key: AppKey, title: &str) -> WinInfo {
        WinInfo { hwnd, key, exe: String::new(), image: String::new(), title: title.into(), minimized: false, flashing: false }
    }

    /// A window that also says which exe it belongs to (what the tracker reports for a window whose
    /// AUMID is the process's, or for a plain exe).
    fn win_exe(hwnd: isize, key: AppKey, exe: &str, title: &str) -> WinInfo {
        WinInfo { exe: norm_path(exe), ..win(hwnd, key, title) }
    }

    fn pin(name: &str, target: &str) -> Pin {
        Pin { name: name.into(), target: target.into() }
    }

    fn item(windows: &[isize]) -> Item {
        Item { key: AppKey::path(r"c:\a.exe"), name: "A".into(), pinned: None, windows: windows.to_vec(), foreground: false, flashing: false }
    }

    #[test]
    fn items_puts_pins_first_then_running() {
        let pins = vec![pin("Notepad", r"C:\Windows\notepad.exe"), pin("Chrome", r"C:\Apps\chrome.exe"), pin("Never run", r"C:\Apps\idle.exe")];
        let wins = vec![
            win(1, AppKey::path(r"C:\Apps\Zed.exe"), "z"),
            win(2, AppKey::path(r"c:\apps\CHROME.exe"), "c"),
            win(3, AppKey::path(r"C:\Apps\Alpha.exe"), "a"),
            win(4, AppKey::path(r"C:\Apps\Zed.exe"), "z2"),
        ];
        let it = items(&pins, &wins, Some(2), no_lnk);
        let names: Vec<&str> = it.iter().map(|i| i.name.as_str()).collect();
        // Pins in pin order (running or not), then what runs, in the order it was first seen.
        assert_eq!(names, ["Notepad", "Chrome", "Never run", "Zed", "Alpha"]);
        assert_eq!(it.iter().map(|i| i.pinned).collect::<Vec<_>>(), [Some(0), Some(1), Some(2), None, None]);
        assert_eq!(separator_at(&it), 3);
        assert!(it[0].windows.is_empty() && it[2].windows.is_empty(), "pinned but not running");
        assert_eq!(it[1].windows, [2]);
        assert_eq!(it[3].windows, [1, 4], "one icon per app, windows in the order given");
        // Only the app that owns the foreground window is foreground.
        assert_eq!(it.iter().map(|i| i.foreground).collect::<Vec<_>>(), [false, true, false, false, false]);
        // Nothing pinned and nothing running is an empty dock with the separator at 0.
        let none = items(&[], &[], None, no_lnk);
        assert!(none.is_empty());
        assert_eq!(separator_at(&none), 0);
        // Only pins: they all show, none running.
        let only = items(&pins, &[], None, no_lnk);
        assert_eq!((only.len(), separator_at(&only)), (3, 3));
        // An unpinned app gets a readable name.
        assert_eq!(items(&[], &wins[2..3], None, no_lnk)[0].name, "Alpha");
    }

    #[test]
    fn pin_matches_window_by_aumid_and_by_path_and_by_lnk() {
        let calc = "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        let lnk = r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Visual Studio Code.lnk";
        let pins = vec![
            pin("Calculator", calc),
            pin("Notepad", r"C:\Windows\System32\Notepad.EXE"),
            pin("VS Code", lnk),
            pin("Squirrel app", r"C:\Users\me\Desktop\Squirrel App.lnk"),
            pin("Photos", r"shell:AppsFolder\Microsoft.Windows.Photos_8wekyb3d8bbwe!App"),
            pin("Unresolvable", r"C:\Users\me\Desktop\Broken.lnk"),
        ];
        let resolve = |t: &str| match t {
            t if t == lnk => Some(LnkTarget { aumid: None, path: Some(r"C:\Program Files\Microsoft VS Code\Code.exe".to_string()) }),
            r"C:\Users\me\Desktop\Squirrel App.lnk" => Some(LnkTarget { aumid: Some("com.squirrel.SquirrelApp.app".to_string()), path: Some(r"C:\Users\me\AppData\Local\SquirrelApp\Update.exe".to_string()) }),
            _ => None,
        };
        let wins = vec![
            win(10, AppKey::aumid("microsoft.windowscalculator_8wekyb3d8bbwe!app"), "Calculator"),
            win(11, AppKey::path(r"C:\Windows\System32\notepad.exe"), "Untitled"),
            win(12, AppKey::path(r"C:\Program Files\Microsoft VS Code\Code.exe"), "main.rs"),
            win(13, AppKey::aumid("com.squirrel.SquirrelApp.app"), "Squirrel"),
            win(14, AppKey::aumid("Microsoft.Windows.Photos_8wekyb3d8bbwe!App"), "Photos"),
            win(15, AppKey::path(r"C:\Apps\stranger.exe"), "Stranger"),
        ];
        let it = items(&pins, &wins, None, resolve);
        assert_eq!(it.len(), 7, "six pins and one stranger: {it:?}");
        let by_aumid = &it[0];
        assert_eq!((by_aumid.pinned, by_aumid.windows.as_slice()), (Some(0), &[10][..]), "AUMID, whatever its case");
        assert_eq!(it[1].windows, [11], "exe path, whatever its case");
        assert_eq!(it[2].windows, [12], "a .lnk, through where it points");
        assert_eq!(it[3].windows, [13], "a .lnk that resolves to an AUMID");
        assert_eq!(it[4].windows, [14], "shell:AppsFolder\\<AUMID>");
        assert!(it[5].windows.is_empty(), "a .lnk that does not resolve matches nothing");
        assert_eq!((it[6].pinned, it[6].windows.as_slice()), (None, &[15][..]));
        // A pinned item is named after the pin and keyed by the pin's target, so its icon is the pin's icon.
        assert_eq!(it[2].name, "VS Code");
        assert_eq!(it[2].key, AppKey::path(lnk));
        assert_eq!(it[4].key, AppKey::aumid("Microsoft.Windows.Photos_8wekyb3d8bbwe!App"));
        // The resolver is only asked about .lnk pins.
        let asked = std::cell::RefCell::new(vec![]);
        let spy = |t: &str| {
            asked.borrow_mut().push(t.to_string());
            None
        };
        items(&pins, &wins, None, spy);
        assert!(asked.borrow().iter().all(|t| t.to_lowercase().ends_with(".lnk")), "{:?}", asked.borrow());
        // And not at all when nothing runs.
        asked.borrow_mut().clear();
        items(&pins, &[], None, |t: &str| {
            asked.borrow_mut().push(t.to_string());
            None
        });
        assert!(asked.borrow().is_empty());
    }

    /// Ruling 1: a pin matches a window by its AUMID or by its path against the window's `exe`.
    #[test]
    fn pin_matches_window_by_the_image_path_when_the_aumid_differs() {
        let claude_exe = r"C:\Users\me\AppData\Local\AnthropicClaude\app-1.0\claude.exe";
        let chrome_exe = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let lnk = r"C:\Users\me\Desktop\Claude.lnk";
        let pins = vec![pin("Claude", claude_exe), pin("Chrome", chrome_exe), pin("Via link", lnk), pin("Explorer", r"C:\Windows\explorer.exe")];
        let resolve = |t: &str| (t == lnk).then(|| LnkTarget { aumid: Some("com.example.Linked".into()), path: Some(r"C:\Apps\Linked\linked.exe".into()) });
        let wins = vec![
            // An Electron app: only the process has an AUMID, so the key is that, and the exe says which pin it is.
            win_exe(1, AppKey::aumid("com.squirrel.AnthropicClaude.claude"), claude_exe, "Claude"),
            // A Chrome window with the process AUMID of the browser itself: Chrome's pin.
            win_exe(2, AppKey::aumid("Chrome"), chrome_exe, "Docs"),
            // A Chrome PWA names its own app: it is not Chrome's window, so it does not fold into the pin.
            win(3, AppKey::aumid("Chrome._crx_nkbihfbeogaeaoehlefnkodbefgpgknn"), "A web app"),
            // A UWP frame: AUMID only (ApplicationFrameHost is not its exe).
            win(4, AppKey::aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "Calculator"),
            // A plain Win32 app: key and exe are both the path.
            win_exe(5, AppKey::path(r"C:\Windows\Explorer.exe"), r"C:\Windows\Explorer.exe", "Documents"),
            // The two ways to a link: its target path, and its own AUMID.
            win_exe(6, AppKey::path(r"C:\Apps\Linked\linked.exe"), r"C:\Apps\Linked\linked.exe", "Linked"),
            win(7, AppKey::aumid("COM.EXAMPLE.LINKED"), "Linked, the packaged way"),
        ];
        let it = items(&pins, &wins, None, resolve);
        assert_eq!(it[0].windows, [1], "Electron: the pin's path against the window's exe");
        assert_eq!(it[1].windows, [2]);
        assert_eq!(it[3].windows, [5]);
        assert_eq!(it[2].windows, [6, 7], "a link by the path it starts and by its AUMID, whatever its case");
        assert_eq!(it.len(), 6, "the PWA and the calculator are icons of their own: {it:?}");
        assert_eq!(it.iter().take(4).map(|i| i.name.as_str()).collect::<Vec<_>>(), ["Claude", "Chrome", "Via link", "Explorer"]);
        assert!(it[4].pinned.is_none() && it[4].windows == [3] && it[5].windows == [4]);
        // A window with no exe (unreadable process, UWP) never matches a path pin, not even by an empty path.
        let nameless = vec![WinInfo { exe: String::new(), ..win(9, AppKey::aumid("Some.Package!App"), "x") }];
        assert!(items(&[pin("Empty", "")], &nameless, None, no_lnk)[0].windows.is_empty());
        // `norm_path` is the key's own spelling.
        assert_eq!(norm_path(r#" "C:\Program Files\Foo\Foo.EXE" "#), r"c:\program files\foo\foo.exe");
    }

    #[test]
    fn chrome_windows_group_into_one_item() {
        let chrome = AppKey::aumid("Chrome");
        let mut flashing = win(22, chrome.clone(), "Docs");
        flashing.flashing = true;
        let wins = vec![win(21, chrome.clone(), "Mail"), flashing, win(30, AppKey::path(r"C:\x\other.exe"), "Other"), win(23, chrome.clone(), "News")];
        let it = items(&[], &wins, Some(23), no_lnk);
        assert_eq!(it.len(), 2, "{it:?}");
        assert_eq!((it[0].key.clone(), it[0].windows.clone()), (chrome, vec![21, 22, 23]));
        assert!(it[0].foreground && it[0].flashing, "foreground and flashing follow any of the windows");
        assert!(!it[1].foreground && !it[1].flashing);
        assert_eq!(it[0].name, "Chrome");
    }

    #[test]
    fn eligible_follows_taskbar_rules() {
        let ok = |style, ex, owned, cloaked, visible, title| eligible(style, ex, owned, cloaked, visible, title);
        assert!(ok(0, 0, false, false, true, 5), "a plain visible window with a title");
        assert!(!ok(0, WS_EX_TOOLWINDOW, false, false, true, 5), "a tool window is not on the taskbar");
        assert!(ok(0, WS_EX_TOOLWINDOW | WS_EX_APPWINDOW, false, false, true, 5), "unless it asks to be");
        assert!(!ok(0, 0, true, false, true, 5), "an owned window belongs to its owner");
        assert!(ok(0, WS_EX_APPWINDOW, true, false, true, 5), "an owned app window is on the taskbar");
        assert!(!ok(0, 0, false, true, true, 5), "cloaked: another virtual desktop, or a UWP duplicate");
        assert!(!ok(0, WS_EX_APPWINDOW, false, true, true, 5), "cloaked even when it is an app window");
        assert!(!ok(0, 0, false, false, false, 5), "invisible");
        assert!(!ok(0, 0, false, false, true, 0), "no title");
        assert!(!ok(0, WS_EX_APPWINDOW, false, false, true, 0), "no title, not even an app window");
        assert!(!ok(WS_CHILD, 0, false, false, true, 5), "a child window is not a top-level window");
        assert!(ok(0x16CF_0000, 0x0000_0100, false, false, true, 12), "ordinary overlapped-window bits change nothing");
    }

    #[test]
    fn magnify_peaks_under_pointer_and_is_symmetric() {
        let base = 48.0;
        // Five icons, the pointer on the middle one, the default 60 %.
        let m = magnify(5, base, Some(2.5 * base), 60.0);
        assert_eq!(m.len(), 5);
        let s: Vec<f32> = m.iter().map(|p| p.1).collect();
        assert!((s[2] - 1.6).abs() < 1e-4, "peak is 1 + amount/100: {s:?}");
        assert!((s[1] - s[3]).abs() < 1e-4 && (s[0] - s[4]).abs() < 1e-4, "symmetric: {s:?}");
        assert!(s[2] > s[1] && s[1] > s[0] && s[0] >= 1.0, "falls off with distance: {s:?}");
        // Cosine over 2.5 icon widths: one icon away is cos(pi * 1 / 2.5): 0.5 + 0.5 * cos(72 deg) of the 0.6.
        let expect = 1.0 + 0.6 * (0.5 + 0.5 * (std::f32::consts::PI / 2.5).cos());
        assert!((s[1] - expect).abs() < 1e-4, "{} vs {expect}", s[1]);
        // The strip widens and stays centred: it is as far out on the left as on the right.
        let total: f32 = s.iter().map(|k| k * base).sum();
        let left = m[0].0;
        let right = 5.0 * base - (m[4].0 + m[4].1 * base);
        assert!(left < 0.0 && (left - right).abs() < 1e-3, "{left} {right}");
        assert!((m[4].0 + m[4].1 * base - left - total).abs() < 1e-3, "icons sit edge to edge");
        for w in m.windows(2) {
            assert!((w[1].0 - (w[0].0 + w[0].1 * base)).abs() < 1e-3, "no gaps: {m:?}");
        }
        // Between two icons both grow equally; a bigger amount grows more.
        let mid = magnify(4, base, Some(2.0 * base), 60.0);
        assert!((mid[1].1 - mid[2].1).abs() < 1e-4);
        assert!((magnify(5, base, Some(2.5 * base), 100.0)[2].1 - 2.0).abs() < 1e-4);
        assert!((magnify(5, base, Some(2.5 * base), 25.0)[2].1 - 1.25).abs() < 1e-4);
        assert!(magnify(0, base, Some(10.0), 60.0).is_empty());
    }

    #[test]
    fn magnify_off_when_amount_zero_or_pointer_away() {
        let base = 48.0;
        let flat = |m: &[(f32, f32)]| m.iter().enumerate().all(|(i, &(x, s))| s == 1.0 && (x - i as f32 * base).abs() < 1e-4);
        assert!(flat(&magnify(6, base, Some(3.0 * base), 0.0)), "amount 0");
        assert!(flat(&magnify(6, base, None, 60.0)), "no pointer");
        assert!(flat(&magnify(6, base, Some(5000.0), 60.0)), "pointer far to the right");
        assert!(flat(&magnify(6, base, Some(-5000.0), 60.0)), "pointer far to the left");
        assert!(flat(&magnify(6, base, Some(f32::NAN), 60.0)), "a pointer that is not a number is no pointer");
        // An amount outside 0..=100 is held to it.
        assert!((magnify(3, base, Some(1.5 * base), 400.0)[1].1 - 2.0).abs() < 1e-4);
        assert!(flat(&magnify(3, base, Some(1.5 * base), -30.0)));
        // Just inside the reach (2.5 icons) there is a hair of growth, just outside none.
        let edge = magnify(1, base, Some(0.5 * base + 2.4 * base), 60.0)[0].1;
        assert!(edge > 1.0 && edge < 1.01, "{edge}");
        assert_eq!(magnify(1, base, Some(0.5 * base + 2.6 * base), 60.0)[0].1, 1.0);
    }

    #[test]
    fn click_minimizes_single_foreground_window() {
        let one = item(&[7]);
        assert_eq!(click(&one, Some(7), false), Click::Minimize(7), "the only window is in front: Windows habit");
        // Not in front: bring it forward (also when it is minimised: that is the caller's restore).
        assert_eq!(click(&one, Some(99), false), Click::Activate(7));
        assert_eq!(click(&one, None, false), Click::Activate(7));
    }

    #[test]
    fn click_cycles_multiple_windows() {
        // Most recent first. Not in front yet: the most recent one.
        let it = item(&[30, 10, 20]);
        assert_eq!(click(&it, Some(99), false), Click::Activate(30));
        assert_eq!(click(&it, None, false), Click::Activate(30));
        // In front: the next one, in a fixed order, round and round; a raise reorders the list, the cycle does not care.
        assert_eq!(click(&item(&[10, 20, 30]), Some(10), false), Click::Activate(20));
        assert_eq!(click(&item(&[20, 10, 30]), Some(20), false), Click::Activate(30));
        assert_eq!(click(&item(&[30, 20, 10]), Some(30), false), Click::Activate(10), "after the last comes the first");
        // Following the clicks through the reordering visits every window before it repeats.
        let (mut order, mut seen) = (vec![11, 12, 13, 14], vec![]);
        let mut fg = 11;
        for _ in 0..4 {
            let Click::Activate(h) = click(&item(&order), Some(fg), false) else { panic!("a cycle activates") };
            seen.push(h);
            order.retain(|&w| w != h);
            order.insert(0, h);
            fg = h;
        }
        seen.sort();
        assert_eq!(seen, [11, 12, 13, 14], "four clicks, four different windows (the last is the one we began with)");
        // A foreground window that is not one of ours does not start a cycle.
        assert_eq!(click(&it, Some(5), false), Click::Activate(30));
    }

    #[test]
    fn app_keys_normalise_paths_tell_targets_apart_and_name_apps() {
        let path = |s: &str| AppKey::Path(s.to_string());
        assert_eq!(AppKey::path(r#" "C:\Program Files\Foo\Foo.EXE" "#), path(r"c:\program files\foo\foo.exe"));
        assert_eq!(AppKey::path(r"\\?\C:\Foo/Bar\\baz.exe"), path(r"c:\foo\bar\baz.exe"));
        assert_eq!(AppKey::path(r"C:\Foo\"), path(r"c:\foo"));
        assert_eq!(AppKey::path(r"C:\"), path(r"c:\"), "a drive root keeps its backslash");
        assert_eq!(AppKey::path(r"\\Server\Share\A.exe"), path(r"\\server\share\a.exe"));
        assert_eq!(AppKey::path("//Server/Share/A.exe"), path(r"\\server\share\a.exe"));
        // What a pin's target is.
        assert!(matches!(AppKey::of_target("Microsoft.Windows.Photos_8wekyb3d8bbwe!App"), AppKey::Aumid(_)));
        assert!(matches!(AppKey::of_target("Chrome"), AppKey::Aumid(_)), "an AUMID need not have a '!'");
        assert!(matches!(AppKey::of_target(r"C:\a\b.lnk"), AppKey::Path(_)));
        assert!(matches!(AppKey::of_target("notepad.exe"), AppKey::Path(_)));
        assert!(matches!(AppKey::of_target("D:file"), AppKey::Path(_)));
        assert_eq!(AppKey::of_target(r"Shell:AppsFolder\Foo.Bar!App"), AppKey::Aumid("Foo.Bar!App".into()));
        // What the shell is handed for the icon.
        assert_eq!(AppKey::aumid("Foo.Bar!App").parsing_name(), r"shell:AppsFolder\Foo.Bar!App");
        assert_eq!(AppKey::path(r"C:\X\Y.exe").parsing_name(), r"c:\x\y.exe");
        assert!(!AppKey::aumid("Chrome").same_app(&AppKey::path("chrome")), "an AUMID is never a path");
        assert!(AppKey::aumid("Chrome").same_app(&AppKey::aumid("CHROME")));
        // Names of apps nobody pinned.
        for (key, name) in [
            (AppKey::path(r"c:\program files\google\chrome\application\chrome.exe"), "Chrome"),
            (AppKey::path(r"c:\windows\explorer.exe"), "Explorer"),
            (AppKey::aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), "Windows Calculator"),
            (AppKey::aumid("Chrome"), "Chrome"),
            (AppKey::aumid("com.squirrel.AnthropicClaude.claude"), "Claude"),
        ] {
            assert_eq!(display_name(&key), name, "{key:?}");
        }
    }

    #[test]
    fn an_app_keyed_by_an_aumid_falls_back_to_its_process_image_for_the_icon_and_a_relaunch() {
        let aumid = AppKey::aumid("portable.app");
        // The process's image, normalised like any path key.
        assert_eq!(image_fallback(&aumid, r"C:\Apps\Portable\Portable.EXE"), Some(AppKey::path(r"c:\apps\portable\portable.exe")));
        // A window with its own AUMID has no `exe` (it matches no pin by path) but does have an image.
        let w = WinInfo { image: norm_path(r"C:\Program Files\Google\Chrome\Application\chrome.exe"), ..win(3, AppKey::aumid("Chrome._crx_abc"), "PWA") };
        assert!(w.exe.is_empty() && !w.image.is_empty());
        assert_eq!(image_fallback(&w.key, &w.image), Some(AppKey::path(r"c:\program files\google\chrome\application\chrome.exe")));
        // An app keyed by its path is the image already; an unreadable process has none.
        assert_eq!(image_fallback(&AppKey::path(r"c:\x.exe"), r"c:\x.exe"), None);
        assert_eq!(image_fallback(&aumid, ""), None);
        assert_eq!(image_fallback(&aumid, "   "), None);
        assert_eq!(image_fallback(&AppKey::Aumid("pid:42".into()), ""), None);
        // The host of the UWP frames is nobody's icon and nobody's launch.
        assert_eq!(image_fallback(&aumid, r"C:\Windows\System32\ApplicationFrameHost.exe"), None);
        assert_eq!(image_fallback(&aumid, "applicationframehost.exe"), None);
        // A relaunch: the window's `exe` first (as before), else the image; a window that names its own app now has one.
        assert_eq!(relaunch_image(&aumid, r"c:\apps\a.exe", r"c:\apps\other.exe"), Some(r"c:\apps\a.exe".into()));
        assert_eq!(relaunch_image(&aumid, "", r"C:\Apps\Portable.exe"), Some(r"c:\apps\portable.exe".into()));
        assert_eq!(relaunch_image(&aumid, "", ""), None);
        assert_eq!(relaunch_image(&aumid, "", r"c:\windows\system32\applicationframehost.exe"), None);
    }

    #[test]
    fn click_launches_when_not_running() {
        let idle = item(&[]);
        assert_eq!(click(&idle, None, false), Click::Launch);
        assert_eq!(click(&idle, Some(3), false), Click::Launch);
        // Shift (the caller maps the middle button to it too) is a new instance, running or not.
        assert_eq!(click(&idle, None, true), Click::NewInstance);
        assert_eq!(click(&item(&[1, 2]), Some(1), true), Click::NewInstance);
        assert_eq!(click(&item(&[1]), Some(9), true), Click::NewInstance);
    }
}
