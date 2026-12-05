//! The helper-process modes of the real `moku.exe`: they must write their file and exit without
//! starting an island (no window, no single-instance mutex, no pipe).

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

fn moku() -> Command {
    Command::new(env!("CARGO_BIN_EXE_moku"))
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("moku-helper-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_to_end(mut cmd: Command) -> (Option<i32>, Duration) {
    let t = Instant::now();
    let mut child = cmd.spawn().expect("start moku.exe");
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return (st.code(), t.elapsed());
        }
        if t.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            panic!("the helper did not exit within 60 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn launcher_index_sample_writes_a_cache_and_exits() {
    let dir = scratch("sample");
    let out = dir.join("sub").join("launcher-index.bin");
    let mut c = moku();
    c.args(["--launcher-index", out.to_str().unwrap(), "--sample"]);
    let (code, took) = run_to_end(c);
    assert_eq!(code, Some(0), "exit code");
    assert!(took < Duration::from_secs(10), "{took:?}");
    let bytes = std::fs::read(&out).expect("cache file");
    assert_eq!(&bytes[..4], b"MKIX");
    assert_eq!(&bytes[bytes.len() - 4..], b"END.");
    assert!(bytes.len() > 10_000, "icons are in it: {} bytes", bytes.len());
    assert!(!out.with_extension("bin.tmp").exists(), "no temporary file is left");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn launcher_index_needs_an_output_path() {
    let mut c = moku();
    c.arg("--launcher-index");
    assert_eq!(run_to_end(c).0, Some(2));
    let mut c = moku();
    c.args(["--launcher-index", "--sample"]);
    assert_eq!(run_to_end(c).0, Some(2), "a flag is not an output path");
}

#[test]
fn icons_mode_writes_the_icons_of_the_listed_files() {
    let dir = scratch("icons");
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let list = dir.join("paths.lst");
    std::fs::write(&list, format!("{sys}\\System32\\notepad.exe\n\n{sys}\\no-such-file-{}.exe\n", std::process::id())).unwrap();
    let out = dir.join("icons.bin");
    let mut c = moku();
    c.args(["--icons", list.to_str().unwrap(), out.to_str().unwrap()]);
    let (code, _) = run_to_end(c);
    assert_eq!(code, Some(0));
    let bytes = std::fs::read(&out).expect("icons file");
    assert_eq!(&bytes[..4], b"MKIC");
    assert_eq!(&bytes[bytes.len() - 4..], b"END.");
    // Missing list file: a failure exit code, no output file.
    let mut c = moku();
    c.args(["--icons", dir.join("nope.lst").to_str().unwrap(), dir.join("none.bin").to_str().unwrap()]);
    assert_eq!(run_to_end(c).0, Some(1));
    assert!(!dir.join("none.bin").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The real Start Menu and Store apps of this PC (reads only). Not run by default:
/// `cargo test -p moku --test helper_process real_start_menu -- --ignored --nocapture`.
#[test]
#[ignore = "enumerates this PC's Start Menu (takes seconds)"]
fn real_start_menu() {
    let dir = scratch("real");
    let out = dir.join("launcher-index.bin");
    let mut c = moku();
    c.args(["--launcher-index", out.to_str().unwrap()]);
    let (code, took) = run_to_end(c);
    println!("exit {code:?} after {took:?}, {} bytes", std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0));
    assert_eq!(code, Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The icons file the helper wrote, read by the documented layout (`helper/pack.rs`): the
/// integration tests cannot reach the island's own decoder, and an independent reader checks the format too.
struct Pack {
    version: u16,
    px: u16,
    /// `(path, w, h, bgra)`; `(0, 0)` is "no icon".
    items: Vec<(String, u16, u16, Vec<u8>)>,
}

fn read_pack(b: &[u8]) -> Pack {
    assert_eq!(&b[..4], b"MKIC");
    assert_eq!(&b[b.len() - 4..], b"END.");
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let (version, px) = (u16_at(4), u16_at(6));
    let count = u32::from_le_bytes([b[8], b[9], b[10], b[11]]);
    let mut pos = 12;
    let mut items = vec![];
    for _ in 0..count {
        let n = u16_at(pos) as usize;
        let path = String::from_utf8(b[pos + 2..pos + 2 + n].to_vec()).unwrap();
        pos += 2 + n;
        let (w, h) = (u16_at(pos), u16_at(pos + 2));
        pos += 4;
        let len = w as usize * h as usize * 4;
        items.push((path, w, h, b[pos..pos + len].to_vec()));
        pos += len;
    }
    assert_eq!(pos, b.len() - 4, "the records fill the file up to the trailer");
    Pack { version, px, items }
}

#[test]
fn icons_mode_makes_128_px_premultiplied_icons_for_the_dock_and_48_px_by_default() {
    let dir = scratch("icons-sized");
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let explorer = format!(r"{sys}\explorer.exe");
    let missing = format!(r"{sys}\no-such-file-{}.exe", std::process::id());
    let list = dir.join("paths.lst");
    std::fs::write(&list, format!("{explorer}\n{missing}\n")).unwrap();

    // The dock: `--icons <list> <out> 128`.
    let out = dir.join("dock.bin");
    let mut c = moku();
    c.args(["--icons", list.to_str().unwrap(), out.to_str().unwrap(), "128"]);
    assert_eq!(run_to_end(c).0, Some(0));
    let pack = read_pack(&std::fs::read(&out).expect("icons file"));
    assert_eq!((pack.version, pack.px), (2, 128), "the sized pack");
    assert_eq!(pack.items.len(), 2);
    let (path, w, h, bgra) = &pack.items[0];
    assert_eq!((path.as_str(), *w, *h), (explorer.as_str(), 128, 128));
    assert!(bgra.chunks_exact(4).any(|p| p[3] > 0), "something to see");
    assert!(bgra.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "premultiplied by the helper: no colour is brighter than its alpha");
    assert_eq!((pack.items[1].1, pack.items[1].2), (0, 0), "no icon for a file that is not there");

    // The launcher and the mixer: no size on the command line, 48 px as before.
    let out = dir.join("launcher.bin");
    let mut c = moku();
    c.args(["--icons", list.to_str().unwrap(), out.to_str().unwrap()]);
    assert_eq!(run_to_end(c).0, Some(0));
    let pack = read_pack(&std::fs::read(&out).expect("icons file"));
    assert_eq!(pack.px, 48);
    assert!(pack.items[0].1 <= 48 && pack.items[0].1 > 0 && pack.items[0].1 == pack.items[0].2, "{}x{}", pack.items[0].1, pack.items[0].2);

    // A size that is not a number in 16..=128 is a usage error: exit 2, no file.
    for bad in ["abc", "0", "15", "129", "-5", "", "128px"] {
        let out = dir.join(format!("bad-{}.bin", bad.len()));
        let mut c = moku();
        c.args(["--icons", list.to_str().unwrap(), out.to_str().unwrap(), bad]);
        assert_eq!(run_to_end(c).0, Some(2), "px {bad:?}");
        assert!(!out.exists());
    }
    let _ = std::fs::remove_dir_all(&dir);
}
