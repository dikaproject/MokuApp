//! The session log as data: `worklog.jsonl` (one closed session per line) and the checkpoint of the
//! session that is running (`worklog-run.json`). No `App`: paths and the clock are arguments, so
//! the file rules are unit-tested.
//!
//! `{"task":<id>,"title":"…","client":"…"|null,"start":<unix>,"end":<unix>}` per line, appended
//! when a session closes. The title and the client are copied in, so a report still reads right after
//! the task was renamed or deleted. A session never crosses local midnight ([`split_local_midnight`]):
//! it is closed at 23:59:59 and the next one starts at 00:00:00, so the total of a day is exact.
//!
//! A line that cannot be read (a torn last line after a crash, an edit by hand) is skipped and
//! counted, never a reason to give up the rest. The next [`append`] starts on a fresh line when the
//! file does not end in one, so a torn line never swallows the session written after it.

use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{Local, LocalResult, NaiveDate, TimeDelta, TimeZone};
use serde::{Deserialize, Serialize};

/// One closed stretch of work on a task. `start` and `end` are Unix seconds, `end >= start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub task: u64,
    #[serde(default)]
    pub title: String,
    /// The client the task had when the session closed (`null` when it had none).
    #[serde(default)]
    pub client: Option<String>,
    pub start: i64,
    pub end: i64,
}

impl Session {
    /// Seconds worked.
    pub fn secs(&self) -> i64 {
        (self.end - self.start).max(0)
    }
}

/// The checkpoint of the running session: `{"task":<id>,"start":<unix>,"seen":<unix>}`, rewritten about
/// once a minute while a task runs. `seen` is the last moment the island knew the user was working:
/// after a crash the session closes there, so at most a minute is lost and none is invented.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub task: u64,
    pub start: i64,
    pub seen: i64,
}

/// `worklog.jsonl` in the data folder.
pub fn path() -> PathBuf {
    moku_core::paths::data_file("worklog.jsonl")
}

/// `worklog-run.json` in the data folder.
pub fn run_path() -> PathBuf {
    moku_core::paths::data_file("worklog-run.json")
}

// ---- the log ----------------------------------------------------------------------------------

/// Append sessions, one line each. Starts with a `\n` when the file does not end in one (a torn last
/// line). One write, so a crash leaves at most one torn line.
pub fn append(path: &Path, s: &[Session]) -> io::Result<()> {
    if s.is_empty() {
        return Ok(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = OpenOptions::new().read(true).append(true).create(true).open(path)?;
    let len = f.metadata()?.len();
    let mut buf = Vec::with_capacity(s.len() * 128 + 1);
    if len > 0 {
        f.seek(SeekFrom::Start(len - 1))?;
        let mut last = [0u8; 1];
        f.read_exact(&mut last)?;
        if last[0] != b'\n' {
            buf.push(b'\n');
        }
    }
    for x in s {
        serde_json::to_writer(&mut buf, x)?;
        buf.push(b'\n');
    }
    f.write_all(&buf)
}

/// What the text of a log holds: the sessions that read, and how many lines did not. Pure.
pub fn parse(text: &str) -> (Vec<Session>, usize) {
    let (mut out, mut bad) = (vec![], 0);
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Session>(line) {
            Ok(s) if s.end >= s.start => out.push(s),
            _ => bad += 1,
        }
    }
    (out, bad)
}

/// Read the whole log. A missing file is an empty log; lines that cannot be read are skipped, and
/// logged once per read (never their content).
pub fn read(path: &Path) -> Vec<Session> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                log_warn!("tasks: cannot read worklog.jsonl: {e}");
            }
            return vec![];
        }
    };
    let (sessions, bad) = parse(&String::from_utf8_lossy(&bytes));
    if bad > 0 {
        log_warn!("tasks: worklog.jsonl has {bad} unreadable line(s); skipped");
    }
    sessions
}

/// The highest task id in the log (0 when empty): a new task never takes an id whose time is logged.
pub fn max_task(sessions: &[Session]) -> u64 {
    sessions.iter().map(|s| s.task).max().unwrap_or(0)
}

// ---- the checkpoint of the running session ----------------------------------------------------

/// Write the checkpoint atomically (temp file + rename), so a crash never leaves half of it.
pub fn write_run(path: &Path, run: &Run) -> io::Result<()> {
    crate::persist::write_atomic(path, &serde_json::to_vec(run)?)
}

/// The checkpoint a previous run left. A file that is not one reads as none (and is logged).
pub fn read_run(path: &Path) -> Option<Run> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                log_warn!("tasks: cannot read worklog-run.json: {e}");
            }
            return None;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    match serde_json::from_str::<Run>(text.trim_start_matches('\u{feff}').trim()) {
        Ok(r) => Some(r),
        Err(_) => {
            log_warn!("tasks: worklog-run.json is not readable; ignored");
            None
        }
    }
}

/// Remove the checkpoint (the session closed). Nothing to remove is fine.
pub fn clear_run(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        log_warn!("tasks: cannot remove worklog-run.json: {e}");
    }
}

// ---- writing in the order that keeps time safe ------------------------------------------------

/// The writer of both files. A session is appended to the log *before* the checkpoint that covered it
/// is rewritten or removed; that order only protects the time when the append worked. A failed
/// append (a virus scanner or the indexer holding the file for a moment) is tried once more, and when
/// it still fails the sessions wait here, the checkpoint is left as it is (the next start recovers
/// from it, see `track::recover`, which does not count a session twice), and the next append, or
/// [`Journal::retry`], writes them first.
#[derive(Debug, Default)]
pub struct Journal {
    unwritten: Vec<Session>,
}

impl Journal {
    /// Append sessions (after any that are still waiting).
    pub fn append(&mut self, path: &Path, parts: Vec<Session>) {
        self.unwritten.extend(parts);
        self.flush(path);
    }

    /// Try again for sessions that are still waiting (nothing to do when none are).
    pub fn retry(&mut self, path: &Path) {
        if !self.unwritten.is_empty() {
            self.flush(path);
        }
    }

    /// Sessions that could not be written yet.
    pub fn unwritten(&self) -> usize {
        self.unwritten.len()
    }

    /// Write the checkpoint, unless a session is waiting: the old checkpoint is what still covers it.
    pub fn write_run(&self, path: &Path, run: &Run) {
        if !self.unwritten.is_empty() {
            return;
        }
        if let Err(e) = write_run(path, run) {
            log_warn!("tasks: cannot write worklog-run.json: {e}");
        }
    }

    /// Remove the checkpoint, unless a session is waiting (see [`Journal::write_run`]).
    pub fn clear_run(&self, path: &Path) {
        if self.unwritten.is_empty() {
            clear_run(path);
        }
    }

    fn flush(&mut self, path: &Path) {
        for attempt in 1..=2 {
            match append(path, &self.unwritten) {
                Ok(()) => {
                    self.unwritten.clear();
                    return;
                }
                Err(e) if attempt == 2 => log_warn!("tasks: cannot write worklog.jsonl ({} session(s) wait): {e}", self.unwritten.len()),
                Err(_) => {}
            }
        }
    }
}

// ---- local midnight ---------------------------------------------------------------------------

/// The Unix second at which `day` starts in local time. A midnight that does not exist (a clock that
/// jumps over it) is the first minute that does; one that happens twice is its first.
pub fn local_midnight(day: NaiveDate) -> Option<i64> {
    let start = day.and_hms_opt(0, 0, 0)?;
    for minutes in 0..=180 {
        match Local.from_local_datetime(&(start + TimeDelta::minutes(minutes))) {
            LocalResult::Single(d) => return Some(d.timestamp()),
            LocalResult::Ambiguous(first, _) => return Some(first.timestamp()),
            LocalResult::None => {}
        }
    }
    None
}

/// The first local midnight after `t`.
fn next_local_midnight(t: i64) -> Option<i64> {
    let day = Local.timestamp_opt(t, 0).single()?.date_naive().succ_opt()?;
    local_midnight(day)
}

/// Cut `start..end` where it crosses a midnight (`next` gives the first one after a second): every
/// piece but the last ends one second before it, the next one starts on it. Pieces without length
/// are dropped. Only Unix seconds are added up, so a day of 23 or 25 hours is no special case.
fn split_by(task: u64, title: &str, client: Option<&str>, start: i64, end: i64, next: impl Fn(i64) -> Option<i64>) -> Vec<Session> {
    let piece = |from: i64, to: i64| Session { task, title: title.to_string(), client: client.map(str::to_string), start: from, end: to };
    let mut out = vec![];
    let mut from = start;
    while from < end {
        match next(from) {
            Some(midnight) if midnight > from && midnight < end => {
                if midnight - 1 > from {
                    out.push(piece(from, midnight - 1));
                }
                from = midnight;
            }
            _ => {
                out.push(piece(from, end));
                break;
            }
        }
    }
    out
}

/// A session `start..end` as the sessions the log gets: one, or one per local day it touches. A
/// session that ends exactly on a midnight stays whole (it ends where the day does).
pub fn split_local_midnight(task: u64, title: &str, client: Option<&str>, start: i64, end: i64) -> Vec<Session> {
    split_by(task, title, client, start, end, next_local_midnight)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("moku-tasks-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        Local.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap().timestamp()
    }

    fn session(task: u64, start: i64, end: i64) -> Session {
        Session { task, title: format!("Task {task}"), client: None, start, end }
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir("round-trip");
        let path = dir.join("worklog.jsonl");
        let a = Session { task: 3, title: "Revisi landing page".into(), client: Some("Studio Rana".into()), start: 1_800_000_000, end: 1_800_001_800 };
        let b = Session { task: 4, title: "Kirim \"laporan\"\tmingguan".into(), client: None, start: 1_800_002_000, end: 1_800_002_060 };
        append(&path, &[a.clone()]).unwrap();
        append(&path, &[b.clone()]).unwrap();
        assert_eq!(read(&path), vec![a, b.clone()]);
        // One object per line, the keys in the documented order, `client` null when there is none.
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.ends_with('\n'));
        assert_eq!(text.lines().nth(1).unwrap(), r#"{"task":4,"title":"Kirim \"laporan\"\tmingguan","client":null,"start":1800002000,"end":1800002060}"#);
        assert_eq!(max_task(&read(&path)), 4);
        // No file is an empty log.
        assert!(read(&dir.join("missing.jsonl")).is_empty());
        assert_eq!(max_task(&[]), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn torn_last_line_is_skipped_and_next_append_is_clean() {
        let dir = temp_dir("torn");
        let path = dir.join("worklog.jsonl");
        append(&path, &[session(1, 100, 200)]).unwrap();
        // The island died in the middle of a line.
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(br#"{"task":2,"title":"Ra"#).unwrap();
        drop(f);
        assert_eq!(read(&path), vec![session(1, 100, 200)], "the torn line is skipped, the rest is read");
        // The next session starts on its own line instead of being glued to the torn one.
        append(&path, &[session(3, 300, 400)]).unwrap();
        assert_eq!(read(&path), vec![session(1, 100, 200), session(3, 300, 400)]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3, "good, torn, good");
        // A clean file gets no blank line.
        append(&path, &[session(4, 500, 600)]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bad_lines_are_counted_and_skipped() {
        let text = "\u{feff}{\"task\":1,\"title\":\"a\",\"client\":null,\"start\":10,\"end\":20}\n\
                    not json\n\
                    \n\
                    {\"task\":2,\"title\":\"b\",\"start\":30,\"end\":25}\n\
                    {\"task\":3,\"start\":40,\"end\":50}\n\
                    [1,2,3]\n";
        let (s, bad) = parse(text);
        // Line 2 and the array are not sessions, one ends before it starts; a missing title and client are fine.
        assert_eq!(bad, 3);
        assert_eq!(s.iter().map(|x| x.task).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(s[1].title, "");
        assert_eq!(s[1].client, None);
    }

    #[test]
    fn run_file_round_trip_and_clear() {
        let dir = temp_dir("run");
        let path = dir.join("worklog-run.json");
        assert_eq!(read_run(&path), None);
        let r = Run { task: 7, start: 1_800_000_000, seen: 1_800_000_600 };
        write_run(&path, &r).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"task":7,"start":1800000000,"seen":1800000600}"#);
        assert_eq!(read_run(&path), Some(r));
        let r2 = Run { seen: r.seen + 60, ..r };
        write_run(&path, &r2).unwrap();
        assert_eq!(read_run(&path), Some(r2));
        std::fs::write(&path, "{\"task\":").unwrap();
        assert_eq!(read_run(&path), None, "a file that is not a checkpoint is none");
        clear_run(&path);
        assert!(!path.exists());
        clear_run(&path); // nothing to remove is fine
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_append_keeps_the_checkpoint_and_the_session_is_written_later() {
        let dir = temp_dir("journal");
        let (log_path, run_path) = (dir.join("worklog.jsonl"), dir.join("worklog-run.json"));
        let first = Run { task: 1, start: 100, seen: 400 };
        write_run(&run_path, &first).unwrap();
        // The log cannot be opened (here: a folder is in its place), as when a scanner holds the file.
        std::fs::create_dir(&log_path).unwrap();
        let mut j = Journal::default();
        j.append(&log_path, vec![session(1, 100, 400)]);
        assert_eq!(j.unwritten(), 1);
        // What the order would do next, ClearRun after a pause or WriteRun of the next run after a
        // switch, is held back: the checkpoint still covers the session that is not in the log.
        j.clear_run(&run_path);
        assert_eq!(read_run(&run_path), Some(first));
        j.write_run(&run_path, &Run { task: 2, start: 400, seen: 400 });
        assert_eq!(read_run(&run_path), Some(first));
        j.retry(&log_path);
        assert_eq!(j.unwritten(), 1, "still failing: the session waits");
        // The file is available again: the waiting session goes first, then the new one, once each.
        std::fs::remove_dir(&log_path).unwrap();
        j.append(&log_path, vec![session(2, 400, 700)]);
        assert_eq!(j.unwritten(), 0);
        assert_eq!(read(&log_path), vec![session(1, 100, 400), session(2, 400, 700)]);
        // Now the checkpoint may move on and go.
        let second = Run { task: 2, start: 700, seen: 700 };
        j.write_run(&run_path, &second);
        assert_eq!(read_run(&run_path), Some(second));
        j.clear_run(&run_path);
        assert!(!run_path.exists());
        // Nothing waiting: retry is a no-op.
        j.retry(&log_path);
        assert_eq!(read(&log_path).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn split_at_local_midnight() {
        // 23:30 to 00:45 the next day: two sessions, cut on the midnight.
        let (start, end) = (at(2026, 11, 25, 23, 30, 0), at(2026, 11, 26, 0, 45, 0));
        let s = split_local_midnight(9, "Laporan", Some("Studio Rana"), start, end);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].start, s[0].end), (start, at(2026, 11, 25, 23, 59, 59)));
        assert_eq!((s[1].start, s[1].end), (at(2026, 11, 26, 0, 0, 0), end));
        assert!(s.iter().all(|x| x.task == 9 && x.title == "Laporan" && x.client.as_deref() == Some("Studio Rana")));
        // Inside one day: untouched. Ending on the midnight: untouched. Nothing worked: nothing.
        let (a, b) = (at(2026, 11, 25, 9, 0, 0), at(2026, 11, 25, 17, 0, 0));
        assert_eq!(split_local_midnight(1, "x", None, a, b), vec![Session { task: 1, title: "x".into(), client: None, start: a, end: b }]);
        let m = at(2026, 11, 26, 0, 0, 0);
        assert_eq!(split_local_midnight(1, "x", None, at(2026, 11, 25, 22, 0, 0), m).len(), 1);
        assert!(split_local_midnight(1, "x", None, b, b).is_empty());
        assert!(split_local_midnight(1, "x", None, b, b - 5).is_empty());
        // Three days: a piece per day, the middle one whole.
        let s = split_local_midnight(1, "x", None, at(2026, 11, 25, 22, 0, 0), at(2026, 11, 27, 1, 0, 0));
        assert_eq!(s.len(), 3);
        assert_eq!((s[1].start, s[1].end), (at(2026, 11, 26, 0, 0, 0), at(2026, 11, 26, 23, 59, 59)));
    }

    #[test]
    fn dst_free_unix_math() {
        // Midnights of a 25 hour day and then a 23 hour day (the clock went back, then forward): the
        // pieces are measured in Unix seconds, never in clock time.
        const H: i64 = 3600;
        let midnights = [0, 25 * H, 48 * H, 100 * H];
        let next = |t: i64| midnights.iter().copied().find(|&m| m > t);
        let s = split_by(1, "x", None, 20 * H, 50 * H, next);
        let spans: Vec<(i64, i64)> = s.iter().map(|x| (x.start, x.end)).collect();
        assert_eq!(spans, vec![(20 * H, 25 * H - 1), (25 * H, 48 * H - 1), (48 * H, 50 * H)]);
        // Every second is in a piece but the one before each cut.
        let total: i64 = s.iter().map(Session::secs).sum();
        assert_eq!(total, 30 * H - 2);
        assert_eq!(s[1].secs(), 23 * H - 1);
        // The real clock: a session over a real midnight adds up to its length minus that one second.
        let (a, b) = (at(2026, 11, 25, 22, 0, 0), at(2026, 11, 26, 3, 0, 0));
        let real: i64 = split_local_midnight(1, "x", None, a, b).iter().map(Session::secs).sum();
        assert_eq!(real, b - a - 1);
    }
}
