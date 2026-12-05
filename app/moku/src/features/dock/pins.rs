//! The dock's pins (`dock.json` in the data folder): an ordered JSON list of `{name, target}`.
//! Written atomically; a missing file is an empty dock (the first run imports the taskbar's pins,
//! see the feature), a file that cannot be read is an empty dock with a log warning.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::model::Pin;

/// `dock.json` (also listed in `moku_core::paths::DATA_FILES`).
pub fn file() -> PathBuf {
    moku_core::paths::data_file("dock.json")
}

/// The pins in `bytes`, or `None` when it is not a JSON list at all. A list entry that is not a
/// pin, or has no target, is skipped, and so is a second pin for the same app: one bad entry does
/// not cost the rest.
fn parse(bytes: &[u8]) -> Option<Vec<Pin>> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let serde_json::Value::Array(entries) = serde_json::from_slice(bytes).ok()? else { return None };
    let mut out: Vec<Pin> = vec![];
    for e in entries {
        if let Ok(p) = serde_json::from_value::<Pin>(e)
            && !p.target.trim().is_empty()
        {
            pin(&mut out, p);
        }
    }
    Some(out)
}

/// Read the pins. A missing file is an empty list (a first run); a file that cannot be read or is
/// not a list is an empty list with a warning in the log (the next save replaces it).
pub fn load(path: &Path) -> Vec<Pin> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return vec![],
        Err(e) => {
            log_warn!("dock: cannot read dock.json: {e}; starting with an empty dock");
            return vec![];
        }
    };
    parse(&bytes).unwrap_or_else(|| {
        log_warn!("dock: dock.json is damaged; starting with an empty dock");
        vec![]
    })
}

/// Write the pins atomically (temp file + rename).
pub fn save(path: &Path, pins: &[Pin]) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(pins).map_err(io::Error::other)?;
    crate::persist::write_atomic(path, &json)
}

// ---- the first run: the taskbar's own pins --------------------------------------------------------------

/// Where Windows keeps the shortcuts of the pinned taskbar apps. Read-only for the dock.
pub fn taskbar_pins_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|a| !a.is_empty())?;
    Some(PathBuf::from(appdata).join("Microsoft").join("Internet Explorer").join("Quick Launch").join("User Pinned").join("TaskBar"))
}

/// The `.lnk` files directly in `dir` with the time each was created (the order the apps were pinned in).
/// A missing or unreadable folder is no shortcuts. Nothing is written.
pub fn read_taskbar_lnks(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    rd.flatten()
        .filter_map(|e| {
            let path = e.path();
            let is_lnk = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"));
            let md = e.metadata().ok().filter(|m| m.is_file())?;
            // Created, the order the apps were pinned in; a file system without it: when it was last written.
            is_lnk.then(|| (path, md.created().or_else(|_| md.modified()).unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect()
}

/// File Explorer, for a dock that has nothing else to start with: `explorer.exe` in the Windows folder.
pub fn explorer_exe() -> String {
    let root = std::env::var("SystemRoot").ok().filter(|r| !r.trim().is_empty()).unwrap_or_else(|| r"C:\Windows".into());
    format!(r"{}\explorer.exe", root.trim_end_matches(['\\', '/']))
}

/// The pins of a dock that is turned on for the first time: the taskbar's pinned shortcuts in the order
/// they were created (ties by name), named after the file; none of them: File Explorer (`explorer_name`
/// is its name in the user's language, `explorer_path` where it is).
pub fn import(mut lnks: Vec<(PathBuf, SystemTime)>, explorer_name: &str, explorer_path: &str) -> Vec<Pin> {
    lnks.retain(|(p, _)| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")));
    lnks.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.file_name().cmp(&b.0.file_name())));
    let mut out: Vec<Pin> = vec![];
    for (path, _) in lnks {
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        pin(&mut out, Pin { name, target: path.to_string_lossy().into_owned() });
    }
    if out.is_empty() {
        out.push(Pin { name: explorer_name.to_string(), target: explorer_path.to_string() });
    }
    out
}

/// Move the pin at `from` so that it ends up at index `to`.
pub fn reorder(pins: &mut Vec<Pin>, from: usize, to: usize) {
    if from >= pins.len() {
        return;
    }
    let moved = pins.remove(from);
    pins.insert(to.min(pins.len()), moved);
}

/// Pin an app. False (and nothing changes) when the dock already has a pin for it.
pub fn pin(pins: &mut Vec<Pin>, p: Pin) -> bool {
    let key = p.key();
    if pins.iter().any(|q| q.key().same_app(&key)) {
        return false;
    }
    pins.push(p);
    true
}

/// Remove the pin at `idx`.
pub fn unpin(pins: &mut Vec<Pin>, idx: usize) -> Option<Pin> {
    (idx < pins.len()).then(|| pins.remove(idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("moku-dock-pins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn p(name: &str, target: &str) -> Pin {
        Pin { name: name.into(), target: target.into() }
    }

    fn names(v: &[Pin]) -> Vec<&str> {
        v.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn pins_roundtrip_and_garbled_file_is_empty() {
        let d = temp_dir("roundtrip");
        let f = d.join("sub").join("dock.json");
        // Missing file: an empty dock.
        assert!(load(&f).is_empty());
        let pins = vec![p("Penjelajah File", r"C:\Windows\explorer.exe"), p("Kalkulator 計算機", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), p("VS Code", r"C:\Users\me\Start Menu\Code.lnk")];
        save(&f, &pins).unwrap();
        assert_eq!(load(&f), pins, "the order and the text survive");
        assert!(!d.join("sub").join("dock.json.tmp").exists(), "the write was atomic: no temporary file is left");
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("\"name\"") && text.contains("\"target\""), "{text}");
        // An empty list is a valid file too.
        save(&f, &[]).unwrap();
        assert!(load(&f).is_empty());

        // Garbled, truncated, the wrong shape, binary: an empty list, never a panic.
        for bad in ["{ this is not json ]", "[{\"name\":\"x\",\"target\":", "{\"name\":\"x\",\"target\":\"y\"}", "\"text\"", "", "\u{0}\u{1}\u{2}"] {
            std::fs::write(&f, bad).unwrap();
            assert!(load(&f).is_empty(), "{bad:?}");
        }
        std::fs::write(&f, [0xffu8, 0xfe, 0x00, 0x9f, 0x92]).unwrap();
        assert!(load(&f).is_empty(), "bytes that are not UTF-8");
        // The dock works again after a bad file: saving replaces it.
        save(&f, &pins[..1]).unwrap();
        assert_eq!(load(&f), pins[..1]);

        // A BOM (Notepad), an entry that is not a pin and one without a target do not cost the others;
        // the same app twice is one pin.
        let mixed = "\u{feff}[{\"name\":\"A\",\"target\":\"C:\\\\a.exe\"},7,{\"name\":\"no target\"},{\"name\":\"B\",\"target\":\"\"},{\"name\":\"A again\",\"target\":\"c:/A.EXE\"},{\"name\":\"C\",\"target\":\"C:\\\\c.exe\"}]";
        std::fs::write(&f, mixed).unwrap();
        assert_eq!(names(&load(&f)), ["A", "C"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn pin_does_not_duplicate_and_unpin_removes() {
        let mut v = vec![];
        assert!(pin(&mut v, p("Notepad", r"C:\Windows\notepad.exe")));
        assert!(pin(&mut v, p("Calc", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")));
        // The same target by another spelling is the same pin (case, slashes, the AppsFolder prefix).
        assert!(!pin(&mut v, p("Notepad 2", "c:/windows/NOTEPAD.exe")));
        assert!(!pin(&mut v, p("Calc 2", r"shell:AppsFolder\microsoft.windowscalculator_8wekyb3d8bbwe!app")));
        assert_eq!(names(&v), ["Notepad", "Calc"]);
        assert_eq!(unpin(&mut v, 0), Some(p("Notepad", r"C:\Windows\notepad.exe")));
        assert_eq!(names(&v), ["Calc"]);
        assert_eq!(unpin(&mut v, 5), None, "out of range is nothing");
        assert_eq!(names(&v), ["Calc"]);
        assert!(pin(&mut v, p("Notepad", r"C:\Windows\notepad.exe")), "a pin that was removed can come back");
    }

    #[test]
    fn reorder_moves_a_pin_to_the_index() {
        let mk = || vec![p("a", "a1"), p("b", "b1"), p("c", "c1"), p("d", "d1")];
        let mut v = mk();
        reorder(&mut v, 0, 2);
        assert_eq!(names(&v), ["b", "c", "a", "d"]);
        let mut v = mk();
        reorder(&mut v, 3, 0);
        assert_eq!(names(&v), ["d", "a", "b", "c"]);
        let mut v = mk();
        reorder(&mut v, 1, 1);
        assert_eq!(names(&v), ["a", "b", "c", "d"], "to itself");
        let mut v = mk();
        reorder(&mut v, 1, 99);
        assert_eq!(names(&v), ["a", "c", "d", "b"], "past the end is the end");
        let mut v = mk();
        reorder(&mut v, 9, 0);
        assert_eq!(names(&v), ["a", "b", "c", "d"], "a pin that does not exist does not move");
        let mut v: Vec<Pin> = vec![];
        reorder(&mut v, 0, 0);
        assert!(v.is_empty());
    }

    #[test]
    fn first_run_imports_taskbar_pins_in_creation_order_and_falls_back_to_explorer() {
        use std::time::Duration;
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let at = |s: u64| t0 + Duration::from_secs(s);
        let lnk = |n: &str| PathBuf::from(format!(r"C:\Users\me\AppData\Roaming\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\{n}"));
        let found = vec![
            (lnk("Google Chrome.lnk"), at(30)),
            (lnk("File Explorer.lnk"), at(10)),
            (lnk("desktop.ini"), at(1)),
            (lnk("Visual Studio Code.LNK"), at(50)),
            (lnk("Microsoft Edge.lnk"), at(30)),
        ];
        let pins = import(found, "Penjelajah File", r"C:\Windows\explorer.exe");
        let names: Vec<&str> = pins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["File Explorer", "Google Chrome", "Microsoft Edge", "Visual Studio Code"], "oldest first, equal times by name, no desktop.ini");
        assert_eq!(pins[0].target, lnk("File Explorer.lnk").to_string_lossy(), "the target is the shortcut itself (the dock reads it)");
        // Nothing pinned (or nothing readable): File Explorer, in the user's language.
        for none in [vec![], vec![(lnk("desktop.ini"), at(1))]] {
            assert_eq!(import(none, "Penjelajah File", r"C:\Windows\explorer.exe"), vec![Pin { name: "Penjelajah File".into(), target: r"C:\Windows\explorer.exe".into() }]);
        }
        // The same shortcut twice (two spellings) is one pin.
        let twice = import(vec![(lnk("A.lnk"), at(1)), (PathBuf::from(lnk("A.lnk").to_string_lossy().to_uppercase()), at(2))], "x", "y");
        assert_eq!(twice.len(), 1);
    }

    #[test]
    fn the_taskbar_folder_is_read_not_written_and_a_missing_one_is_empty() {
        let d = temp_dir("taskbar");
        assert!(read_taskbar_lnks(&d.join("missing")).is_empty());
        std::fs::write(d.join("One.lnk"), b"x").unwrap();
        std::fs::write(d.join("Two.LNK"), b"x").unwrap();
        std::fs::write(d.join("desktop.ini"), b"x").unwrap();
        std::fs::create_dir_all(d.join("ImplicitAppShortcuts")).unwrap();
        std::fs::write(d.join("ImplicitAppShortcuts").join("Nested.lnk"), b"x").unwrap();
        std::fs::create_dir_all(d.join("Folder.lnk")).unwrap();
        let mut found: Vec<String> = read_taskbar_lnks(&d).into_iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        found.sort();
        assert_eq!(found, ["One.lnk", "Two.LNK"], "files with the .lnk extension directly in the folder, nothing nested, no folder");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 5, "nothing was added or removed");
        assert!(explorer_exe().to_lowercase().ends_with(r"\explorer.exe"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
