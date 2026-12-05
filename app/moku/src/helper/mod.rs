//! Helper-process modes of `moku.exe`. The island never loads the shell's heavy libraries
//! (Start Menu shortcut resolution, `shell:AppsFolder`, icon extraction pull in windows.storage,
//! the image factory, thumbnail handlers ...) itself: it starts itself again with one of these
//! flags, reads the small file the helper wrote, and the helper's memory goes away with it.
//!
//! * `moku.exe --launcher-index <out> [--no-store-apps] [--sample]`: resolves the Start Menu,
//!   enumerates packaged apps, extracts 48 px icons and writes the launcher's cache file
//!   ([`pack`]); `--sample` (the island passes it only with `MOKU_DEBUG=1` and
//!   `MOKU_LAUNCHER_SAMPLE=1`) writes a fixed list of invented apps instead.
//! * `moku.exe --icons <list> <out> [px]`: the shell icons of the executables / files named in `<list>`
//!   (UTF-8, one path per line) for the mixer and the launcher's Shelf files (48 px, [`run_icons`]) and
//!   for the dock (`px` 128, [`run_icons_sized`]).
//! * `moku.exe --file-search`: the launcher's file and folder search. Unlike the two above it is
//!   not one-shot: it answers queries over stdin / stdout from the Windows Search index until the
//!   island closes the pipe (`features/launcher/files/`, which also owns its start and stop).
//!
//! The helper is started below normal priority without a window, with a time limit
//! ([`run_index`], [`run_icons`] kill it when it hangs on a broken shell extension), and exits
//! when done. It shows nothing and logs nothing; the island logs the result.
//!
//! Every run is a process start, so callers decide *whether* to start one before they call: only
//! while somebody looks at the result, and never again for a path that was already asked about
//! ([`asked::Asked`] is that bookkeeping for icons, pure and tested). Nothing in the island calls
//! the helper on a timer.

pub mod asked;
pub mod icon;
pub mod pack;
pub mod sample;

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use self::pack::{IconSet, Index, MAX_ICON_PX, MIN_ICON_PX};

pub const INDEX_FLAG: &str = "--launcher-index";
pub const ICONS_FLAG: &str = "--icons";
pub const FILE_SEARCH_FLAG: &str = "--file-search";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
/// The most paths one `--icons` call looks at.
pub const MAX_ICON_PATHS: usize = 64;
/// A sized helper run that takes longer than this is killed.
const SIZED_LIMIT: Duration = Duration::from_secs(20);

/// Called first thing in `main`: run as a helper when the command line says so. `Some(exit code)`
/// means "this process was a helper, exit with that".
pub fn run_if_requested() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some(INDEX_FLAG) => Some(index_main(&args[1..])),
        Some(ICONS_FLAG) => Some(icons_main(&args[1..])),
        Some(FILE_SEARCH_FLAG) => Some(crate::features::launcher::file_search_main()),
        _ => None,
    }
}

fn index_main(args: &[String]) -> i32 {
    let Some(out) = args.first().filter(|a| !a.starts_with("--")) else { return 2 };
    let store_apps = !args.iter().any(|a| a == "--no-store-apps");
    let recs = if args.iter().any(|a| a == "--sample") { sample::recs() } else { crate::features::launcher::build_index(store_apps) };
    match pack::write_atomic(Path::new(out), &pack::encode_index(&recs)) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// `--icons <list> <out> [px]`: `px` is the size of the icons (default [`pack::ICON_PX`]; 2 when it
/// is not a number in `MIN_ICON_PX..=MAX_ICON_PX`).
fn icons_main(args: &[String]) -> i32 {
    let (Some(list), Some(out)) = (args.first(), args.get(1)) else { return 2 };
    let px = match args.get(2) {
        None => pack::ICON_PX,
        Some(p) => match p.parse::<u32>() {
            Ok(p) if (MIN_ICON_PX..=MAX_ICON_PX).contains(&p) => p,
            _ => return 2,
        },
    };
    let Ok(text) = std::fs::read_to_string(list) else { return 1 };
    let _com = icon::Com::init();
    let items: Vec<(String, Option<pack::Icon>)> = text.lines().map(str::trim).filter(|l| !l.is_empty()).take(MAX_ICON_PATHS).map(|p| (p.to_string(), icon::shell_icon(p, px))).collect();
    match pack::write_atomic(Path::new(out), &pack::encode_icons(&items, px)) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

// ---- the island's side ---------------------------------------------------------------------------

fn spawn(args: &[OsString]) -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS).spawn()
}

/// Wait for the helper, at most `limit`; a helper that takes longer is killed. True = it exited
/// with code 0.
fn wait_bounded(child: &mut Child, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Start the indexing helper and wait for it (a worker thread's job). `Err` says why not.
pub fn run_index(out: &Path, store_apps: bool, sample: bool, limit: Duration) -> Result<(), String> {
    let mut args: Vec<OsString> = vec![INDEX_FLAG.into(), out.as_os_str().to_owned()];
    if !store_apps {
        args.push("--no-store-apps".into());
    }
    if sample {
        args.push("--sample".into());
    }
    let mut child = spawn(&args).map_err(|e| format!("cannot start the helper: {e}"))?;
    if wait_bounded(&mut child, limit) { Ok(()) } else { Err("the helper failed or took too long".into()) }
}

/// Read a cache file written by [`run_index`]; `None` when it is missing or damaged.
pub fn read_index(path: &Path) -> Option<Index> {
    Index::decode(std::fs::read(path).ok()?)
}

static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Shell icons for `paths` through a helper process (a worker thread's job). Paths the shell
/// has no icon for come back with `None`; the whole call is `None` when the helper fails.
pub fn run_icons(paths: &[String], limit: Duration) -> Option<IconSet> {
    run_icons_px(paths, pack::ICON_PX, limit)
}

/// [`run_icons`] at `px` pixels (`MIN_ICON_PX..=MAX_ICON_PX`).
fn run_icons_px(paths: &[String], px: u32, limit: Duration) -> Option<IconSet> {
    if paths.is_empty() {
        return None;
    }
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let base: PathBuf = std::env::temp_dir().join(format!("moku-icons-{}-{n}", std::process::id()));
    let (list, out) = (base.with_extension("lst"), base.with_extension("bin"));
    let text: String = paths.iter().take(MAX_ICON_PATHS).filter(|p| !p.contains(['\n', '\r'])).map(|p| format!("{p}\n")).collect();
    let result = (|| {
        std::fs::write(&list, text).ok()?;
        let mut child = spawn(&[ICONS_FLAG.into(), list.as_os_str().to_owned(), out.as_os_str().to_owned(), px.to_string().into()]).ok()?;
        if !wait_bounded(&mut child, limit) {
            return None;
        }
        IconSet::decode(std::fs::read(&out).ok()?)
    })();
    let _ = std::fs::remove_file(&list);
    let _ = std::fs::remove_file(&out);
    result
}

/// The icons the helper made, in the order `paths` asked for them: `None` where the shell has no
/// icon (or the helper skipped the path). A path asked for twice gets its icon twice.
fn match_icons(paths: &[String], set: &IconSet) -> Vec<Option<pack::Icon>> {
    // The helper echoes each path (trimmed) with its icon.
    let found: HashMap<&str, &pack::IconRef> = set.items.iter().filter_map(|(p, r)| Some((p.as_str(), r.as_ref()?))).collect();
    paths.iter().map(|p| found.get(p.trim()).map(|r| pack::Icon { w: r.w, h: r.h, bgra: set.bgra(r).to_vec() })).collect()
}

/// What the helper said about one path ([`run_icons_sized`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Icon(pack::Icon),
    /// The shell has no icon for it (or it cannot be asked for): an answer, asking again changes nothing.
    NoIcon,
    /// The helper run that was to answer for it failed (killed, too slow, no output): nothing is known, and it
    /// is worth asking again later.
    Failed,
}

/// Put what one helper run said (`set`, `None`: the run failed) into `out`, for the paths `batch` that sit at
/// `chunk` in the list that was asked. Pure.
fn answer_chunk(chunk: &[usize], batch: &[String], set: Option<&IconSet>, out: &mut [Reply]) {
    match set {
        None => {
            for &i in chunk {
                out[i] = Reply::Failed;
            }
        }
        Some(set) => {
            for (&i, icon) in chunk.iter().zip(match_icons(batch, set)) {
                out[i] = icon.map_or(Reply::NoIcon, Reply::Icon);
            }
        }
    }
}

/// Shell icons for `paths`, `px` pixels square, through a helper process: one process per
/// [`MAX_ICON_PATHS`] paths, a bounded wait for each. **Blocking: call it on a worker, never on the
/// UI thread.** The answer has one entry per path, in order: the icon, [`Reply::NoIcon`] where the shell has
/// none, [`Reply::Failed`] for every path of a run that failed (which is worth asking again later; an app
/// without an icon is not a failure, whatever else is in the batch). Icons are premultiplied BGRA, `px` by
/// `px` ([`icon::fit_icon`]).
pub fn run_icons_sized(paths: &[String], px: u32) -> Vec<Reply> {
    let px = px.clamp(MIN_ICON_PX, MAX_ICON_PX);
    // A path with a line break cannot be told to the helper (one path per line) and has no icon.
    let mut out: Vec<Reply> = vec![Reply::NoIcon; paths.len()];
    let askable: Vec<usize> = (0..paths.len()).filter(|&i| !paths[i].trim().is_empty() && !paths[i].contains(['\n', '\r'])).collect();
    for chunk in askable.chunks(MAX_ICON_PATHS) {
        let batch: Vec<String> = chunk.iter().map(|&i| paths[i].clone()).collect();
        let set = run_icons_px(&batch, px, SIZED_LIMIT);
        answer_chunk(chunk, &batch, set.as_ref(), &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::pack::{Icon, encode_icons};
    use super::*;

    fn icon(v: u8) -> Icon {
        Icon { w: 2, h: 2, bgra: vec![v; 16] }
    }

    fn s(p: &str) -> String {
        p.to_string()
    }

    #[test]
    fn icons_come_back_in_the_order_asked_with_none_for_what_was_skipped() {
        let set = IconSet::decode(encode_icons(&[(s(r"c:\a.exe"), Some(icon(1))), (s(r"c:\b.exe"), None), (s(r"shell:AppsFolder\Pkg!App"), Some(icon(3)))], 128)).expect("decodes");
        let asked = vec![s(r"shell:AppsFolder\Pkg!App"), s(r"c:\a.exe"), s(r"c:\b.exe"), s(r"c:\a.exe"), s(r"c:\missing.exe"), s(r"  c:\a.exe ")];
        let got = match_icons(&asked, &set);
        assert_eq!(got, vec![Some(icon(3)), Some(icon(1)), None, Some(icon(1)), None, Some(icon(1))]);
        assert!(match_icons(&[], &set).is_empty());
    }

    /// Nothing to ask means no helper is started (these never reach `spawn`).
    #[test]
    fn nothing_askable_starts_no_helper() {
        assert!(run_icons_sized(&[], 128).is_empty());
        // Empty paths and paths with a line break cannot be listed for the helper: no icon, no process.
        assert_eq!(run_icons_sized(&[s(""), s("   "), s("a\nb"), s("c\r")], 128), vec![Reply::NoIcon, Reply::NoIcon, Reply::NoIcon, Reply::NoIcon]);
        assert!(run_icons(&[], Duration::from_secs(1)).is_none());
    }

    /// An app the shell has no icon for is an answer; a helper that did not run is not. They are told apart by
    /// what the run gave, never by the icons being empty.
    #[test]
    fn a_helper_that_failed_is_not_the_same_as_no_icon() {
        let paths = vec![s(r"c:\a.exe"), s(r"c:\none.exe"), s(r"c:\b.exe")];
        // The run worked and the shell had no icon for the one: that one alone is `NoIcon`.
        let set = IconSet::decode(encode_icons(&[(s(r"c:\a.exe"), Some(icon(1))), (s(r"c:\none.exe"), None), (s(r"c:\b.exe"), Some(icon(2)))], 128)).expect("decodes");
        let mut out = vec![Reply::NoIcon; 3];
        answer_chunk(&[0, 1, 2], &paths, Some(&set), &mut out);
        assert_eq!(out, vec![Reply::Icon(icon(1)), Reply::NoIcon, Reply::Icon(icon(2))]);
        // A batch that is only such an app is still an answer, not a failure.
        let only = IconSet::decode(encode_icons(&[(s(r"c:\none.exe"), None)], 128)).expect("decodes");
        let mut out = vec![Reply::NoIcon; 1];
        answer_chunk(&[0], &paths[1..2], Some(&only), &mut out);
        assert_eq!(out, vec![Reply::NoIcon]);
        // The run itself failed (killed, timed out, no output): every path of it is `Failed`, others are left alone.
        let mut out = vec![Reply::NoIcon; 4];
        answer_chunk(&[1, 3], &[s("x"), s("y")], None, &mut out);
        assert_eq!(out, vec![Reply::NoIcon, Reply::Failed, Reply::NoIcon, Reply::Failed]);
    }
}
