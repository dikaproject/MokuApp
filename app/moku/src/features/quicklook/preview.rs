//! What Quick Look shows for a path: read on a worker thread, never on the UI thread.
//!
//! Only the start of a file is read (an image up to [`MAX_IMAGE_BYTES`], text the first
//! [`TEXT_BYTES`]), so previewing a huge log or video costs nothing. A folder lists its first
//! [`MAX_ENTRIES`] entries. Nothing is written, run or sent anywhere.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::ui::Image;

/// Largest image file that is decoded.
pub const MAX_IMAGE_BYTES: u64 = 40 * 1024 * 1024;
/// The longest side an image is scaled down to.
pub const MAX_IMAGE_PX: u32 = 1100;
/// How much of a text file is read.
pub const TEXT_BYTES: usize = 8 * 1024;
pub const MAX_LINES: usize = 22;
pub const MAX_LINE_CHARS: usize = 110;
pub const MAX_ENTRIES: usize = 14;

const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", "jfif", "heic", "avif"];
const TEXT_EXT: &[&str] = &[
    "txt", "md", "markdown", "json", "toml", "yaml", "yml", "xml", "csv", "tsv", "log", "ini", "cfg", "conf", "rs", "py", "js", "ts", "tsx", "jsx", "html", "htm", "css", "scss", "c", "h", "cpp", "hpp", "cs", "java", "kt", "go",
    "rb", "php", "sh", "ps1", "bat", "cmd", "sql", "slint", "lua", "swift", "srt", "lrc", "gitignore", "env",
];

pub enum Body {
    Image(Image),
    /// The first lines; `more` = the file goes on.
    Text { lines: Vec<String>, more: bool },
    /// Folder entries (name, is a folder) and how many there are in all.
    Folder { entries: Vec<(String, bool)>, total: usize },
    /// Nothing to draw: the name, kind and size are the preview.
    None,
}

pub struct Preview {
    pub path: PathBuf,
    pub name: String,
    /// "Gambar PNG", "Folder", "Teks", "Berkas ZIP" ...
    pub kind: String,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    /// Pixel size of an image as stored (before scaling down for display).
    pub dims: Option<(u32, u32)>,
    pub body: Body,
}

fn ext_of(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// "Gambar PNG", "Teks", "Folder", "Berkas ZIP", "Berkas".
pub fn kind_label(path: &Path, is_dir: bool, is_text: bool) -> String {
    let ext = ext_of(path);
    if is_dir {
        "Folder".into()
    } else if IMAGE_EXT.contains(&ext.as_str()) {
        format!("Gambar {}", ext.to_uppercase())
    } else if is_text {
        if ext.is_empty() { "Teks".into() } else { format!("Teks {}", ext.to_uppercase()) }
    } else if ext.is_empty() {
        "Berkas".into()
    } else {
        format!("Berkas {}", ext.to_uppercase())
    }
}

/// "812 B", "4,2 KB", "30 MB", "1,3 GB" (Indonesian decimal comma).
pub fn size_text(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    let (v, unit) = if b < K {
        return format!("{bytes} B");
    } else if b < K * K {
        (b / K, "KB")
    } else if b < K * K * K {
        (b / (K * K), "MB")
    } else {
        (b / (K * K * K), "GB")
    };
    if v >= 10.0 { format!("{} {unit}", v.round() as u64) } else { format!("{v:.1} {unit}").replace('.', ",") }
}

/// "baru saja", "3 menit lalu", "2 jam lalu", "4 hari lalu", "5 bulan lalu", "2 tahun lalu".
pub fn ago_text(secs: u64) -> String {
    match secs {
        0..=59 => "baru saja".into(),
        60..=3599 => format!("{} menit lalu", secs / 60),
        3600..=86_399 => format!("{} jam lalu", secs / 3600),
        86_400..=2_591_999 => format!("{} hari lalu", secs / 86_400),
        2_592_000..=31_535_999 => format!("{} bulan lalu", secs / 2_592_000),
        _ => format!("{} tahun lalu", secs / 31_536_000),
    }
}

/// Is `bytes` (the start of a file) text? No NUL bytes and valid UTF-8, allowing a character cut
/// off at the end (the file was only read up to a limit).
pub fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.contains(&0) {
        return false;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        // `error_len() == None`: the input ends in the middle of a character: still text.
        Err(e) => e.error_len().is_none(),
    }
}

/// The first lines of `bytes` for display: tabs as 4 spaces, long lines cut with an ellipsis, at
/// most [`MAX_LINES`]. `more` tells that there was more than shown (more lines, or the read was cut).
pub fn text_lines(bytes: &[u8], file_was_cut: bool) -> (Vec<String>, bool) {
    let s = String::from_utf8_lossy(bytes);
    let mut lines: Vec<String> = Vec::new();
    let mut more = file_was_cut;
    for (i, l) in s.lines().enumerate() {
        if i >= MAX_LINES {
            more = true;
            break;
        }
        let l = l.replace('\t', "    ");
        lines.push(if l.chars().count() > MAX_LINE_CHARS { l.chars().take(MAX_LINE_CHARS - 1).collect::<String>() + "…" } else { l });
    }
    // The last line of a cut read may be half a line: it is still shown, `more` marks the cut.
    (lines, more)
}

fn folder_entries(path: &Path) -> (Vec<(String, bool)>, usize) {
    let mut all: Vec<(String, bool)> = std::fs::read_dir(path)
        .map(|rd| {
            rd.flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().map(|t| t.is_dir()).unwrap_or(false)))
                .filter(|(n, _)| !n.starts_with('.') || n.len() > 1)
                .collect()
        })
        .unwrap_or_default();
    // Folders first, then by name without regard to case.
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    let total = all.len();
    all.truncate(MAX_ENTRIES);
    (all, total)
}

/// Read what is needed to preview `path`.
pub fn load(path: &Path) -> Result<Preview, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let modified = meta.modified().ok();
    let mut p = Preview { path: path.to_path_buf(), name, kind: String::new(), size: None, modified, dims: None, body: Body::None };

    if meta.is_dir() {
        let (entries, total) = folder_entries(path);
        p.kind = kind_label(path, true, false);
        p.body = Body::Folder { entries, total };
        return Ok(p);
    }
    p.size = Some(meta.len());
    let ext = ext_of(path);

    if IMAGE_EXT.contains(&ext.as_str()) && meta.len() <= MAX_IMAGE_BYTES {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(img) = crate::imaging::decode(&bytes, MAX_IMAGE_PX) {
                p.kind = kind_label(path, false, false);
                // The real size is not known after the downscale; the file's own header is read by
                // the decoder only, so the scaled size stands for the shape (aspect ratio).
                p.dims = Some((img.0.width, img.0.height));
                p.body = Body::Image(img);
                return Ok(p);
            }
        }
    }

    // The start of the file: text or not.
    let mut head = vec![0u8; TEXT_BYTES];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    head.truncate(n);
    let is_text = TEXT_EXT.contains(&ext.as_str()) || ext.is_empty() || looks_like_text(&head);
    if is_text && looks_like_text(&head) {
        let (lines, more) = text_lines(&head, meta.len() > n as u64);
        p.kind = kind_label(path, false, true);
        p.body = Body::Text { lines, more };
    } else {
        p.kind = kind_label(path, false, false);
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("moku-quicklook-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sizes_and_ages_are_said_plainly() {
        assert_eq!(size_text(0), "0 B");
        assert_eq!(size_text(812), "812 B");
        assert_eq!(size_text(4300), "4,2 KB");
        assert_eq!(size_text(31_457_280), "30 MB");
        assert_eq!(size_text(1_400_000_000), "1,3 GB");
        assert_eq!(ago_text(5), "baru saja");
        assert_eq!(ago_text(130), "2 menit lalu");
        assert_eq!(ago_text(7200), "2 jam lalu");
        assert_eq!(ago_text(3 * 86_400), "3 hari lalu");
        assert_eq!(ago_text(70 * 86_400), "2 bulan lalu");
        assert_eq!(ago_text(800 * 86_400), "2 tahun lalu");
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_label(Path::new("a/b.PNG"), false, false), "Gambar PNG");
        assert_eq!(kind_label(Path::new("a/b.rs"), false, true), "Teks RS");
        assert_eq!(kind_label(Path::new("README"), false, true), "Teks");
        assert_eq!(kind_label(Path::new("a/b.zip"), false, false), "Berkas ZIP");
        assert_eq!(kind_label(Path::new("noext"), false, false), "Berkas");
        assert_eq!(kind_label(Path::new("a/dir"), true, false), "Folder");
    }

    #[test]
    fn text_is_told_from_binary() {
        assert!(looks_like_text("halo dunia\nbaris dua".as_bytes()));
        assert!(looks_like_text("日本語".as_bytes()));
        assert!(!looks_like_text(b""));
        assert!(!looks_like_text(b"MZ\x90\x00\x03"), "a NUL byte means binary");
        assert!(!looks_like_text(&[0xff, 0xfe, 0x41, 0x42]), "not UTF-8");
        // A multi-byte character cut by the read limit is still text.
        let cut = &"é".as_bytes()[..1];
        assert!(looks_like_text([b"abc".as_slice(), cut].concat().as_slice()));
    }

    #[test]
    fn lines_are_shortened_and_limited() {
        let (l, more) = text_lines(b"a\n\tb\n", false);
        assert_eq!((l, more), (vec!["a".to_string(), "    b".to_string()], false));
        let long = "x".repeat(300);
        let (l, _) = text_lines(long.as_bytes(), false);
        assert_eq!(l[0].chars().count(), MAX_LINE_CHARS);
        assert!(l[0].ends_with('…'));
        let many = (0..100).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
        let (l, more) = text_lines(many.as_bytes(), false);
        assert_eq!((l.len(), more), (MAX_LINES, true));
        let (_, more) = text_lines(b"short", true);
        assert!(more, "the read was cut");
    }

    #[test]
    fn a_text_file_shows_its_start_and_never_more_than_the_limit() {
        let d = tmp("text");
        let p = d.join("note.txt");
        std::fs::write(&p, "satu\ndua\ntiga\n").unwrap();
        let pv = load(&p).unwrap();
        assert_eq!((pv.name.as_str(), pv.kind.as_str(), pv.size), ("note.txt", "Teks TXT", Some(14)));
        match pv.body {
            Body::Text { lines, more } => assert_eq!((lines, more), (vec!["satu".to_string(), "dua".into(), "tiga".into()], false)),
            _ => panic!("text expected"),
        }
        // A big file: only the start is read and `more` says so.
        let big = d.join("big.log");
        std::fs::write(&big, "baris\n".repeat(50_000)).unwrap();
        match load(&big).unwrap().body {
            Body::Text { lines, more } => assert_eq!((lines.len(), more), (MAX_LINES, true)),
            _ => panic!("text expected"),
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_binary_file_shows_only_its_facts() {
        let d = tmp("bin");
        let p = d.join("data.bin");
        std::fs::write(&p, [0u8, 1, 2, 3, 0, 255]).unwrap();
        let pv = load(&p).unwrap();
        assert_eq!((pv.kind.as_str(), pv.size), ("Berkas BIN", Some(6)));
        assert!(matches!(pv.body, Body::None));
        // A "text" extension on binary content is not shown as text.
        let fake = d.join("fake.txt");
        std::fs::write(&fake, [0u8, 0, 0, 7]).unwrap();
        assert!(matches!(load(&fake).unwrap().body, Body::None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_lists_folders_first_and_counts_the_rest() {
        let d = tmp("dir");
        std::fs::create_dir(d.join("Zeta")).unwrap();
        std::fs::create_dir(d.join("alpha")).unwrap();
        for i in 0..20 {
            std::fs::write(d.join(format!("f{i:02}.txt")), "x").unwrap();
        }
        let pv = load(&d).unwrap();
        assert_eq!((pv.kind.as_str(), pv.size), ("Folder", None));
        match pv.body {
            Body::Folder { entries, total } => {
                assert_eq!(total, 22);
                assert_eq!(entries.len(), MAX_ENTRIES);
                assert_eq!(&entries[0], &("alpha".to_string(), true));
                assert_eq!(&entries[1], &("Zeta".to_string(), true), "folders first, ignoring case");
                assert_eq!(&entries[2], &("f00.txt".to_string(), false));
            }
            _ => panic!("folder expected"),
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_path_is_an_error_not_a_panic() {
        assert!(load(Path::new(r"C:\definitely\not\here.txt")).is_err());
    }
}
