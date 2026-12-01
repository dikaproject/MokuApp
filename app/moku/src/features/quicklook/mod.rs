//! Feature `quicklook` — look at a file without opening it (v0.4).
//!
//! Select a file or folder in File Explorer, press the hotkey (`quicklook.hotkey`, Ctrl+Alt+Space)
//! and the island opens a preview: an image, the start of a text file, a folder's contents, or the
//! name, kind, size and age of anything else. The hotkey again, Esc, Space, or clicking elsewhere
//! closes it. "Buka" opens the file, "Tampilkan" selects it in Explorer, "Salin path" copies its path.
//!
//! * `explorer.rs` asks Explorer which item is selected (the shell's COM objects, nothing injected,
//!   no key sent, the clipboard untouched) and `preview.rs` reads the preview; both run on a worker
//!   thread, so a slow disk or a huge file never stalls the island. Only the start of a file is read.
//! * The UI is a core *sheet* (`App::open_sheet`) like the launcher's. A one-pixel text input takes
//!   the keyboard so Esc and Space reach the sheet.
//! * Nothing is written, run, uploaded or logged beyond a one-line reason when it fails.

mod explorer;
pub mod preview;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, WM_HOTKEY};

use moku_core::hotkey::Slot;

use crate::activity::priority;
use crate::app::{App, Redraw, Ui};
use crate::hotkeys::Outcome;
use crate::i18n::tr;
use crate::registry::*;
use crate::features::launcher::keycap;
use crate::ui::text_edit::Key;
use crate::ui::*;
use explorer::NoSelection;
use preview::{Body, Preview};

const SHEET: &str = "quicklook";
const INPUT: &str = "quicklook.keys";
const HOTKEY_ID: i32 = 122;
/// How long the "select a file first" hint stays.
const HINT_SECS: f32 = 3.0;
/// The picture is drawn inside this box (DIP), keeping its shape.
const IMAGE_BOX: (f32, f32) = (570.0, 340.0);

#[derive(Default)]
struct QuickLook {
    card: Option<Preview>,
    /// A lookup is running (a second press meanwhile does nothing).
    busy: bool,
    /// Hotkey string registered now (`None` = not registered).
    hotkey: Option<String>,
}

pub fn register(r: &mut Registry) {
    r.add_state(QuickLook::default());
    r.on_action("quicklook", on_action);
    r.on_config(|app| sync_hotkey(app, true));
    r.on_exit(on_exit);
    r.on_event(on_event);
    r.on_message(WM_HOTKEY, on_hotkey);
}

// ---- hotkey ----------------------------------------------------------------------------------

/// Registered only while enabled and the hotkeys are not let go (paused, a full-screen app).
fn wanted_hotkey(enabled: bool, released: bool, hotkey: &str) -> Option<String> {
    (enabled && !released).then(|| hotkey.to_string())
}

fn sync_hotkey(app: &mut App, announce: bool) {
    let cfg = app.config().quicklook.clone();
    if app.hit_hwnd().is_none() {
        return; // --state / --demo: no windows
    }
    let want = wanted_hotkey(cfg.enabled, app.hotkeys_released(), &cfg.hotkey);
    if app.state::<QuickLook>().hotkey == want {
        return;
    }
    unregister(app);
    if !cfg.enabled {
        close(app);
        return;
    }
    if want.is_none() {
        return;
    }
    match crate::hotkeys::register(app.main_hwnd(), HOTKEY_ID, Slot::QuickLook, &cfg.hotkey) {
        Outcome::Registered => {
            app.state_mut::<QuickLook>().hotkey = Some(cfg.hotkey.clone());
            if announce {
                crate::log_info!("quicklook: hotkey {} registered", cfg.hotkey);
            }
        }
        failed => crate::hotkeys::announce(app, Slot::QuickLook, &cfg.hotkey, failed),
    }
}

fn unregister(app: &mut App) {
    if app.state_mut::<QuickLook>().hotkey.take().is_some() {
        crate::hotkeys::unregister(app.main_hwnd(), HOTKEY_ID, Slot::QuickLook);
    }
}

fn on_exit(app: &mut App) {
    unregister(app);
    close(app);
}

fn on_event(app: &mut App, ev: &AppEvent) {
    match ev {
        AppEvent::Visibility(_) | AppEvent::HotkeysChanged => sync_hotkey(app, false),
        // Closed from outside (the panel, the launcher, pause): forget the card.
        AppEvent::SheetClosed(SHEET) => {
            app.state_mut::<QuickLook>().card = None;
            app.blur_input();
        }
        AppEvent::DataCleared => app.state_mut::<QuickLook>().card = None,
        _ => {}
    }
}

fn on_hotkey(app: &mut App, wp: WPARAM, _: LPARAM) {
    if wp.0 as i32 == HOTKEY_ID {
        toggle(app);
    }
}

/// The hotkey (and `mokuctl debug click quicklook.debug_hotkey`): close it when it is open, else
/// look at what Explorer has selected.
fn toggle(app: &mut App) {
    if app.sheet() == Some(SHEET) {
        close(app);
        return;
    }
    if app.state::<QuickLook>().busy || !app.config().quicklook.enabled {
        return;
    }
    // The window in front is read now, before the island takes any focus.
    let fg = unsafe { GetForegroundWindow() };
    let fg = fg.0 as isize;
    app.state_mut::<QuickLook>().busy = true;
    let spawned = std::thread::Builder::new().name("quicklook".into()).spawn(move || {
        let hwnd = windows::Win32::Foundation::HWND(fg as *mut _);
        let r = explorer::selected_path(hwnd).and_then(|p| preview::load(&p).map_err(NoSelection::Failed));
        Ui::post(move |app| finished(app, r));
    });
    if spawned.is_err() {
        app.state_mut::<QuickLook>().busy = false;
    }
}

fn finished(app: &mut App, r: Result<Preview, NoSelection>) {
    app.state_mut::<QuickLook>().busy = false;
    match r {
        Ok(p) => {
            crate::log_info!("quicklook: {} ({})", p.kind, p.size.map(preview::size_text).unwrap_or_default());
            app.state_mut::<QuickLook>().card = Some(p);
            app.input_mut(INPUT).clear();
            app.open_sheet(SHEET, sheet);
            app.focus_input(INPUT);
            app.request_redraw(Redraw::All);
        }
        Err(e) => {
            if let NoSelection::Failed(why) = &e {
                crate::log_warn!("quicklook: {why}");
            }
            hint(app, e);
        }
    }
}

fn hint(app: &mut App, why: NoSelection) {
    let (id, en) = match why {
        NoSelection::NotExplorer => ("Quick Look: buka File Explorer lalu pilih sebuah file", "Quick Look: open File Explorer and select a file"),
        NoSelection::Nothing => ("Quick Look: pilih file atau folder dulu", "Quick Look: select a file or folder first"),
        NoSelection::Failed(_) => ("Quick Look gagal membaca pilihan (lihat log)", "Quick Look could not read the selection (see the log)"),
    };
    app.alert("quicklook.hint", priority::NOTIFICATION, HINT_SECS, move |_| pill([icon(icons::EYE).color(color::ORANGE), text(tr(id, en)).semibold()]));
}

fn close(app: &mut App) {
    if app.sheet() == Some(SHEET) {
        app.close_sheet();
    }
    app.state_mut::<QuickLook>().card = None;
}

// ---- actions ---------------------------------------------------------------------------------

fn on_action(app: &mut App, ev: &ActionEvent) {
    match (ev.name(), ev.kind) {
        // Esc closes; Enter opens the file. Anything typed (Space too) closes, like Quick Look.
        ("keys", ActionKind::Key(k)) => match k.key {
            Key::Escape => close(app),
            Key::Enter => open_file(app),
            _ => {}
        },
        ("keys", ActionKind::Edited) => {
            app.input_mut(INPUT).clear();
            close(app);
        }
        ("keys", ActionKind::Blur) => {
            if app.sheet() == Some(SHEET) {
                close(app);
            }
        }
        ("close", ActionKind::Click) => close(app),
        ("open", ActionKind::Click) => open_file(app),
        ("reveal", ActionKind::Click) => reveal(app),
        ("copy", ActionKind::Click) => copy_path(app),
        ("debug_hotkey", ActionKind::Click) => toggle(app),
        // `mokuctl debug click quicklook.debug_path:<path>` (MOKU_DEBUG=1): preview a path without
        // File Explorer, for screenshots and tests.
        ("debug_path", ActionKind::Click) => {
            let Some(path) = ev.arg().map(std::path::PathBuf::from) else { return };
            std::thread::spawn(move || {
                let r = preview::load(&path).map_err(NoSelection::Failed);
                Ui::post(move |app| finished(app, r));
            });
        }
        _ => {}
    }
}

fn card_path(app: &App) -> Option<std::path::PathBuf> {
    app.state::<QuickLook>().card.as_ref().map(|c| c.path.clone())
}

fn open_file(app: &mut App) {
    let Some(p) = card_path(app) else { return };
    close(app);
    app.run_outside(move || {
        crate::features::quicklook::shell_open(&p);
    });
}

fn reveal(app: &mut App) {
    let Some(p) = card_path(app) else { return };
    close(app);
    app.run_outside(move || {
        // `explorer.exe /select,<path>`: the folder opens with the item selected.
        let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", p.display())).spawn();
    });
}

fn copy_path(app: &mut App) {
    let Some(p) = card_path(app) else { return };
    let ok = app.set_clipboard_text(&p.display().to_string());
    crate::log_info!("quicklook: path copied: {ok}");
    close(app);
}

/// Open `path` with its default program.
pub(crate) fn shell_open(path: &std::path::Path) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// ---- the sheet -------------------------------------------------------------------------------

/// The size an image is drawn at inside [`IMAGE_BOX`], keeping its shape (never enlarged past 2x).
fn fit_box(w: u32, h: u32, bx: (f32, f32)) -> (f32, f32) {
    if w == 0 || h == 0 {
        return (0.0, 0.0);
    }
    let s = (bx.0 / w as f32).min(bx.1 / h as f32).min(2.0);
    ((w as f32 * s).round().max(1.0), (h as f32 * s).round().max(1.0))
}

/// "Gambar PNG · 4,2 MB · diubah 3 hari lalu · 1920 × 1080".
fn facts(p: &Preview, now: std::time::SystemTime) -> String {
    let mut parts = vec![p.kind.clone()];
    if let Some(s) = p.size {
        parts.push(preview::size_text(s));
    }
    if let Body::Folder { total, .. } = &p.body {
        parts.push(format!("{total} item"));
    }
    if let Some(m) = p.modified {
        let secs = now.duration_since(m).map(|d| d.as_secs()).unwrap_or(0);
        parts.push(format!("diubah {}", preview::ago_text(secs)));
    }
    if let (Some((w, h)), Body::Image(_)) = (p.dims, &p.body) {
        parts.push(format!("{w} × {h}"));
    }
    parts.join(" · ")
}

fn sheet(app: &App) -> Node {
    let st = app.state::<QuickLook>();
    let Some(p) = st.card.as_ref() else { return col([text(tr("Tidak ada pratinjau", "No preview"))]) };
    let lead = match &p.body {
        Body::Image(_) => icons::PHOTO,
        Body::Folder { .. } => icons::FOLDER,
        Body::Text { .. } => icons::DOCUMENT,
        Body::None => icons::DOCUMENT,
    };
    let header = row([
        icon(lead).font_size(18.0).color(app.base_accent()),
        col([text(p.name.clone()).semibold().lines(1), caption(facts(p, std::time::SystemTime::now()))]).gap(1.0).grow(1.0),
        keycap("Esc", false),
        icon_button(icons::CLOSE, "quicklook.close").name(tr("Tutup", "Close")),
    ])
    .gap(12.0)
    .fill_w();

    let body = match &p.body {
        Body::Image(img) => {
            let (w, h) = fit_box(img.0.width, img.0.height, IMAGE_BOX);
            row([image(img, 12.0).size(w, h)]).center().fill_w()
        }
        Body::Text { lines, more } => {
            let mut rows: Vec<Node> = lines.iter().map(|l| text(if l.is_empty() { " ".to_string() } else { l.clone() }).font_size(12.0).mono().lines(1)).collect();
            if *more {
                rows.push(caption(tr("… ada lanjutannya", "… there is more")));
            }
            col(rows).gap(2.0).pad_xy(14.0, 10.0).fill_w().bg(color::FILL).radius(14.0)
        }
        Body::Folder { entries, total } => {
            let mut rows: Vec<Node> = entries
                .iter()
                .map(|(n, dir)| row([icon(if *dir { icons::FOLDER } else { icons::DOCUMENT }).color(if *dir { app.base_accent() } else { color::TEXT2 }), text(n.clone()).lines(1).grow(1.0)]).gap(10.0).fill_w())
                .collect();
            if *total == 0 {
                rows.push(caption(tr("Folder kosong", "Empty folder")));
            } else if *total > entries.len() {
                rows.push(caption(format!("+ {} lainnya", total - entries.len())));
            }
            col(rows).gap(6.0).pad_xy(14.0, 10.0).fill_w().bg(color::FILL).radius(14.0)
        }
        Body::None => col([caption(tr("Tidak ada pratinjau untuk jenis berkas ini", "No preview for this kind of file"))]).pad_xy(14.0, 14.0).fill_w().bg(color::FILL).radius(14.0),
    };

    let footer = row([
        button_primary(tr("Buka", "Open"), "quicklook.open"),
        button(tr("Tampilkan di folder", "Show in folder"), "quicklook.reveal"),
        button(tr("Salin path", "Copy path"), "quicklook.copy"),
        spacer(),
        caption(tr("Spasi atau Esc menutup", "Space or Esc closes")),
    ])
    .gap(8.0)
    .fill_w();

    // The text input that takes the keyboard: one pixel, invisible.
    let keys = text_input(INPUT, app.input(INPUT)).h(1.0).opacity(0.0);
    col([header, body, footer, keys]).gap(14.0).pad(16.0).fill_w()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_picture_keeps_its_shape_inside_the_box() {
        assert_eq!(fit_box(1000, 500, (570.0, 340.0)), (570.0, 285.0));
        assert_eq!(fit_box(500, 1000, (570.0, 340.0)), (170.0, 340.0));
        assert_eq!(fit_box(100, 50, (570.0, 340.0)), (200.0, 100.0), "small pictures grow at most 2x");
        assert_eq!(fit_box(0, 10, (570.0, 340.0)), (0.0, 0.0));
        assert_eq!(fit_box(1, 5000, (570.0, 340.0)).0, 1.0, "never a zero-width picture");
    }

    #[test]
    fn the_hotkey_is_wanted_only_while_enabled_and_not_let_go() {
        assert_eq!(wanted_hotkey(true, false, "Ctrl+Alt+Space").as_deref(), Some("Ctrl+Alt+Space"));
        assert_eq!(wanted_hotkey(false, false, "Ctrl+Alt+Space"), None);
        assert_eq!(wanted_hotkey(true, true, "Ctrl+Alt+Space"), None, "a full-screen app keeps its keys");
    }

    #[test]
    fn the_facts_line() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let mut p = Preview { path: "C:/a.png".into(), name: "a.png".into(), kind: "Gambar PNG".into(), size: Some(4300), modified: Some(now - Duration::from_secs(3 * 86_400)), dims: None, body: Body::None };
        assert_eq!(facts(&p, now), "Gambar PNG · 4,2 KB · diubah 3 hari lalu");
        p.size = None;
        p.modified = None;
        p.kind = "Folder".into();
        p.body = Body::Folder { entries: vec![], total: 7 };
        assert_eq!(facts(&p, now), "Folder · 7 item");
        // A file modified "in the future" (clock set back) reads as just now.
        p.modified = Some(now + Duration::from_secs(500));
        assert!(facts(&p, now).ends_with("diubah baru saja"));
    }
}
