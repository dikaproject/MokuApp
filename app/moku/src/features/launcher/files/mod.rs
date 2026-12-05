//! File and folder search for the launcher: typing also finds files and folders *by name*, through
//! the Windows Search index that is already on the PC. Moku builds no index of its own and
//! crawls nothing; with the service off or a folder not indexed there is simply nothing to find.
//!
//! # Where the query runs, and why
//!
//! The launcher's rule (see `crate::helper`) is that the island never loads the shell's heavy
//! libraries into its own process. The search stack (the OLE DB provider of Windows Search, the
//! indexer's client libraries and the property system behind them) is one of those. The options
//! that were weighed:
//!
//! * *Query in the island* (OLE DB, `ISearchQueryHelper`): the simplest and the fastest per query,
//!   but it loads the whole stack permanently into the island, which is exactly what the rule
//!   forbids. Rejected.
//! * *A helper process per query* (like `--icons`): the island stays clean, but every query would
//!   pay the start of the executable plus the load of the search stack (measured: about 100 ms from
//!   start to the first rows in a debug build, against about 30 ms on a warm connection), and
//!   typing would be a burst of process starts. Rejected.
//! * **A helper that lives while the launcher is in use** (`moku.exe --file-search`, chosen): it is
//!   started by the first search of a launcher use, keeps one connection to the index open
//!   (opening it takes 3 ms; a query on it about 30 ms), and is let go 45 seconds after the
//!   launcher closes (or at once when the island exits: its stdin closes). The island talks to it
//!   through two pipes with one-line messages ([`proto`]) from worker threads, so the UI thread
//!   never waits. The cost: one extra process (measured in a debug build: 17 MB working set, 3 MB
//!   private; below normal priority, no window) while the launcher is used and for 45 s after, and
//!   the first search of a use waits for that process to start (the start overlaps the debounce,
//!   so it is hardly noticed).
//!
//! # Staying responsive while typing
//!
//! * **Debounce**: a query is asked 130 ms after the last key ([`track::DEBOUNCE_MS`]); words that
//!   are already answered (a trailing space, a deleted letter whose answer is cached) ask nothing.
//! * **Stale answers are dropped**: every request has an id; an answer is shown only if it belongs
//!   to the latest request *and* to the words typed now ([`track::Tracker`]). The helper itself
//!   works on the newest request only and skips the slow pass for one that is already replaced
//!   ([`proto::Latest`]).
//! * **Rows never blink**: while the answer for new words is on its way, the previous rows that
//!   still match what is typed stay ([`query::refine`]); the others go at once, so Enter never
//!   opens a file that does not match the text in the field.
//! * **Bounded**: at most 48 + 12 (+ 24) rows are read and 8 shown. A helper that does not answer
//!   within 4 s is killed and the search pauses for a few seconds. The first pass (a full-text
//!   prefix lookup) takes about 30 ms; the second (names with words glued by a hyphen, which the
//!   index cannot find) is a substring scan of 150 to 350 ms. It only runs after the first rows
//!   were shown, only for words of three letters or more that are all letters (a digit in the word
//!   makes the scan ten times slower), only when the first pass did not already fill its quota of
//!   rows, and never for a request that was replaced.
//!
//! # Privacy
//!
//! Nothing leaves the PC: the query goes to the local index over a local pipe. Only the normalised
//! words travel to the helper, never the text as typed. Neither the words nor the paths found are
//! logged, and the files opened from here are *not* written to the launcher's usage history
//! (`launcher.json`), so no file name is stored anywhere by this feature. The setting
//! `launcher.files` turns the whole thing off (no helper is ever started then).
//!
//! # What matches
//!
//! A name matches when a word of it starts with each typed word, the way Explorer's own search and
//! Spotlight do; see `query.rs` for the details and for what is left out (dependency and build
//! folders, Start Menu shortcuts that the app list already has).

mod client;
mod oledb;
pub(crate) mod proto;
pub(crate) mod query;
pub(crate) mod server;
mod track;

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use self::proto::Reply;
use self::query::Hit;
use self::track::{Cache, DEBOUNCE_MS, Edit, Tracker};
use super::Launcher;
use super::index::Launched;
use crate::app::{App, TimerId};

pub use self::server::main as helper_main;

/// The helper stays this long after the launcher closed (so closing and reopening it is instant).
const LINGER: Duration = Duration::from_secs(45);
/// After the helper could not reach the index, do not try again for this long (the service may be off).
const UNAVAILABLE_FOR: Duration = Duration::from_secs(60);
/// After a hang, a shorter pause.
const HUNG_FOR: Duration = Duration::from_secs(8);
/// A request still unanswered this long after it was sent is given up on, whatever the worker says.
const GUARD: Duration = Duration::from_millis(client::QUERY_LIMIT.as_millis() as u64 + 2_000);

/// The state of the file search inside the launcher's state.
#[derive(Default)]
pub(super) struct FileSearch {
    tracker: Tracker,
    cache: Cache,
    /// The ranked rows of the last answer, and the words they answer.
    rows: Vec<Hit>,
    rows_key: String,
    session: Option<client::Session>,
    debounce: Option<TimerId>,
    linger: Option<TimerId>,
    guard: Option<TimerId>,
    /// No helper before this time (the index could not be reached).
    retry_at: Option<Instant>,
}

/// The rows to show under the apps for what is typed now: the last answer, or the part of it
/// that still matches (see the module docs).
pub(super) fn rows_for<'a>(fs: &'a FileSearch, input: &str) -> Vec<&'a Hit> {
    match query::key(input) {
        None => vec![],
        Some(k) if k == fs.rows_key => fs.rows.iter().collect(),
        Some(_) => query::refine(&fs.rows, input),
    }
}

/// Words are typed and their answer has not come yet.
pub(super) fn searching(fs: &FileSearch, input: &str) -> bool {
    query::key(input).is_some() && fs.tracker.pending()
}

/// The query text changed (or the launcher re-ran the search): `wanted` is the text when it is a
/// plain search and file search is on, else `None`.
pub(super) fn wanted_changed(app: &mut App, wanted: Option<&str>) {
    let key = wanted.and_then(query::key);
    let st = app.state_mut::<Launcher>();
    match st.files.tracker.edit(key) {
        Edit::Same => {}
        Edit::Idle => {
            st.files.rows.clear();
            st.files.rows_key.clear();
            let t = st.files.debounce.take();
            cancel(app, t);
        }
        Edit::Ask(k) => {
            if let Some(hits) = st.files.cache.get(&k).cloned() {
                st.files.rows = hits;
                st.files.rows_key = k.clone();
                st.files.tracker.answered_from_cache(&k);
                let t = st.files.debounce.take();
                cancel(app, t);
                return;
            }
            let old = st.files.debounce.take();
            cancel(app, old);
            // Start the helper now: its start overlaps the debounce.
            ensure_session(app);
            let t = app.after(Duration::from_millis(DEBOUNCE_MS), move |app| fire(app, k));
            app.state_mut::<Launcher>().files.debounce = Some(t);
        }
    }
}

fn cancel(app: &mut App, t: Option<TimerId>) {
    if let Some(t) = t {
        app.cancel_timer(t);
    }
}

/// Make sure a helper session exists (unless the index was just found unreachable).
fn ensure_session(app: &mut App) {
    let fs = &mut app.state_mut::<Launcher>().files;
    if fs.session.is_some() || fs.retry_at.is_some_and(|t| Instant::now() < t) {
        return;
    }
    fs.session = client::Session::start();
}

/// The debounce timer of `key` ran: ask the helper.
fn fire(app: &mut App, key: String) {
    let st = app.state_mut::<Launcher>();
    st.files.debounce = None;
    let Some(id) = st.files.tracker.fire(&key) else { return };
    if st.files.retry_at.is_some_and(|t| Instant::now() < t) {
        // The index was just found unreachable: no rows, and no new process for it yet.
        st.files.tracker.failed(id);
        super::refresh_files(app);
        return;
    }
    ensure_session(app);
    let fs = &mut app.state_mut::<Launcher>().files;
    let mut sent = false;
    // A session whose helper has gone is replaced once.
    for _ in 0..2 {
        match &fs.session {
            Some(s) if s.ask(id, key.clone()) => {
                sent = true;
                break;
            }
            _ => fs.session = client::Session::start(),
        }
    }
    if !sent {
        fs.session = None;
        fs.retry_at = Some(Instant::now() + HUNG_FOR);
        fs.tracker.failed(id);
        super::refresh_files(app);
        return;
    }
    let old = fs.guard.take();
    cancel(app, old);
    let g = app.after(GUARD, move |app| given_up(app, id));
    app.state_mut::<Launcher>().files.guard = Some(g);
}

/// A request was never answered: stop waiting for it and let the helper go.
fn given_up(app: &mut App, id: u64) {
    let fs = &mut app.state_mut::<Launcher>().files;
    fs.guard = None;
    if fs.tracker.failed(id) {
        fs.session = None;
        fs.retry_at = Some(Instant::now() + HUNG_FOR);
        super::refresh_files(app);
    }
}

/// A reply from the helper's reader thread (posted to the UI thread).
pub(super) fn on_reply(app: &mut App, reply: Reply) {
    let fs = &mut app.state_mut::<Launcher>().files;
    if let Some(why) = &reply.failure {
        if fs.tracker.failed(reply.id) {
            // The helper could not reach the index, or is gone: pause, and start afresh later.
            fs.session = None;
            fs.retry_at = Some(Instant::now() + if why.starts_with("search") { UNAVAILABLE_FOR } else { HUNG_FOR });
            log_warn!("launcher: file search paused: {why}");
            super::refresh_files(app);
        }
        return;
    }
    let Some(key) = fs.tracker.accept(reply.id, reply.last) else { return };
    let hits: Vec<Hit> = reply.rows.iter().enumerate().filter_map(|(i, r)| query::hit_from_row(&r.url, &r.kind, r.modified, i)).collect();
    let ranked = query::rank(hits, &key, chrono::Utc::now().timestamp());
    if crate::app::debug_enabled() && reply.last {
        // Counts and time only: never the words or a path.
        log_info!("launcher: file search: {} rows in {} ms", ranked.len(), reply.ms);
    }
    fs.rows = ranked.clone();
    fs.rows_key = key.clone();
    fs.retry_at = None;
    if reply.last {
        fs.cache.put(key, ranked);
    }
    super::refresh_files(app);
}

/// The launcher opened: keep a helper that is still around.
pub(super) fn opened(app: &mut App) {
    let t = app.state_mut::<Launcher>().files.linger.take();
    cancel(app, t);
}

/// The launcher closed: forget the query and the rows, let the helper go after a while.
pub(super) fn closed(app: &mut App) {
    let fs = &mut app.state_mut::<Launcher>().files;
    fs.tracker.reset();
    fs.cache.clear();
    fs.rows = Vec::new();
    fs.rows_key.clear();
    let (a, b, c) = (fs.debounce.take(), fs.guard.take(), fs.linger.take());
    for t in [a, b, c] {
        cancel(app, t);
    }
    let t = app.after(LINGER, release);
    app.state_mut::<Launcher>().files.linger = Some(t);
}

/// Let the helper go now (idle for a while, or the feature was switched off).
pub(super) fn release(app: &mut App) {
    let fs = &mut app.state_mut::<Launcher>().files;
    fs.linger = None;
    // Dropping the session closes the helper's stdin: it ends by itself.
    fs.session = None;
}

// ---- show in folder ---------------------------------------------------------------------------

/// The argument that makes Explorer open the folder with `path` selected, or `None` for a path that
/// cannot be quoted safely (a Windows path never holds these characters).
pub(super) fn select_arg(path: &str) -> Option<String> {
    (!path.is_empty() && !path.contains(['"', '\r', '\n', '\0'])).then(|| format!("/select,\"{path}\""))
}

/// Explorer with `path` selected, started as a separate process (nothing of the shell is loaded
/// into the island). The returned pid is the process that was started; Explorer usually hands the
/// work to the running shell and exits, so it is only a best effort for the foreground.
/// Blocking only for the process start: a worker thread's job.
pub(super) fn reveal(path: &str) -> Launched {
    let Some(arg) = select_arg(path) else { return Launched { ok: false, pid: None } };
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    match Command::new(root.join("explorer.exe")).raw_arg(arg).spawn() {
        Ok(child) => Launched { ok: true, pid: Some(child.id()) },
        Err(_) => Launched { ok: false, pid: None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_is_asked_to_select_the_path_with_the_path_quoted() {
        assert_eq!(select_arg(r"C:\Users\Dika\My Docs\a,b.txt").as_deref(), Some(r#"/select,"C:\Users\Dika\My Docs\a,b.txt""#));
        assert_eq!(select_arg(r"C:\x").as_deref(), Some(r#"/select,"C:\x""#));
        for bad in ["", "C:\\a\"b", "C:\\a\nb", "C:\\a\0b"] {
            assert_eq!(select_arg(bad), None, "{bad:?}");
        }
    }

    fn hit(name: &str) -> Hit {
        Hit { path: format!(r"C:\docs\{name}"), name: name.into(), folder: false, modified: 0, order: 0 }
    }

    #[test]
    fn rows_for_what_is_typed_now() {
        let fs = FileSearch { rows: vec![hit("report.pdf"), hit("repo-notes.txt")], rows_key: "rep".into(), ..FileSearch::default() };
        assert_eq!(rows_for(&fs, "REP ").len(), 2, "the same words: all rows");
        let names: Vec<&str> = rows_for(&fs, "repor").iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["report.pdf"], "other words: only the rows that still match");
        assert!(rows_for(&fs, "x").is_empty() && rows_for(&fs, "").is_empty(), "too short: no rows");
        assert!(rows_for(&fs, "zzz").is_empty());
    }

    #[test]
    fn searching_means_words_are_typed_and_not_answered() {
        let mut fs = FileSearch::default();
        assert!(!searching(&fs, "report"), "nothing wanted yet");
        fs.tracker.edit(query::key("report"));
        assert!(searching(&fs, "report"));
        assert!(!searching(&fs, "r"), "one letter is not a search");
        fs.tracker.answered_from_cache("report");
        assert!(!searching(&fs, "report"));
    }

    /// The real Windows Search index on this PC (`cargo test -- --ignored`): read-only, prints only
    /// counts and timings, never a name or a path. Checks that the statements run (including with
    /// hostile text and with words the full-text index treats as noise), that the rows read back
    /// are paths, and how long a query takes on a warm connection.
    #[test]
    #[ignore = "queries the real Windows Search index of this PC"]
    fn the_real_index_answers_the_statements() {
        use std::time::Instant;
        let _com = crate::helper::icon::Com::init();
        let t = Instant::now();
        let session = oledb::Session::open().expect("the Windows Search service has to be running for this test");
        println!("connect: {} ms", t.elapsed().as_millis());
        let inputs = ["report", "doc", "laporan keuangan", "the", "and", "of", "di", "yang", "2026", "re", "foo'; DROP TABLE SystemIndex; --", "%_[a]", "名前", "a_b-c.d"];
        for input in inputs {
            let mut total = 0;
            let mut ms = vec![];
            let mut steps = query::fast_steps(input);
            steps.extend(query::joined_step(input));
            for step in &steps {
                let t = Instant::now();
                let rows = session.query(&step.sql, step.rows).unwrap_or_else(|e| panic!("the statement failed ({e}) for a {}-char input", input.chars().count()));
                ms.push(t.elapsed().as_millis());
                assert!(rows.len() <= step.rows);
                total += rows.len();
                for r in &rows {
                    let h = query::hit_from_row(&r.url, &r.kind, r.modified, 0);
                    assert!(r.url.starts_with("file:"), "only files and folders are in the scope");
                    if let Some(h) = h {
                        assert!(h.path.len() > 3 && !h.name.is_empty());
                    }
                }
            }
            println!("{:>2}-char input: {} statements, {total} rows, {ms:?} ms", input.chars().count(), steps.len());
        }
    }
}
