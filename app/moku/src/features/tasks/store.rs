//! The task list as data: the [`Todo`] model, its file (`todo.json`) and the rules for ids, the
//! limit on open tasks, done tasks and pruning. Pure: no `App`, and the clock is an argument, so all
//! of it is unit-tested.
//!
//! `%APPDATA%\Moku\todo.json` (via `moku_core::paths`, so `MOKU_DATA_DIR` applies) is a JSON array of
//! `{id, text, done, due?, fired?, client?, estimate_min?, done_at?, created?}`. The file kept its
//! name and its first five keys from the 0.4 to-do: an old file loads, and a list nobody changed
//! writes the same bytes as before. Written atomically; a corrupted file reads as an empty list (the
//! bad file is kept next to it as `todo.corrupt.json`), never a crash.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::entry::Entry;
use crate::i18n::tr;

/// Open tasks at most (a pipe client could flood the list). Done tasks do not count.
pub const MAX_OPEN: usize = 200;
/// Done tasks kept when a file is read; far above what 30 days of use make (see [`KEEP_DONE_SECS`]).
const MAX_DONE_KEPT: usize = 1000;
pub const MAX_TODO_CHARS: usize = 300;
pub const MAX_CLIENT_CHARS: usize = 60;
/// The longest estimate: 100 hours, in minutes.
pub const MAX_ESTIMATE_MIN: u32 = 6000;
/// A done task leaves the list this long after it was finished (its time stays in the log).
pub const KEEP_DONE_SECS: i64 = 30 * 86_400;

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Todo {
    /// Stable id for the click action (assigned when missing). Never reused: time is keyed by it.
    #[serde(default)]
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub done: bool,
    /// When to remind (Unix seconds), read from the words ("rapat jam 3") or set by "Tunda".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<i64>,
    /// The reminder for `due` was shown (or dismissed): it is not raised again.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fired: bool,
    /// The one client this task is for, as first typed (compared without case where it groups).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// How long it should take, in minutes (1..=[`MAX_ESTIMATE_MIN`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_min: Option<u32>,
    /// When it was marked done (Unix seconds); cleared when it is opened again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<i64>,
    /// When it was added (Unix seconds); missing on tasks from before 0.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

/// Why a task was not added (or edited).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddError {
    /// Nothing is left to be the name.
    Empty,
    /// [`MAX_OPEN`] open tasks already.
    Full,
}

impl AddError {
    /// The reason in the island's language, for the field that keeps the typed text.
    pub fn text(self) -> &'static str {
        match self {
            AddError::Empty => tr("Nama task kosong", "Task name is empty"),
            AddError::Full => tr("Daftar penuh (200 task terbuka)", "List is full (200 open tasks)"),
        }
    }
}

// ---- the file ---------------------------------------------------------------------------------

/// Parse `todo.json` text. `None` = not usable as a list at all; individual broken entries are
/// dropped. Missing / duplicate ids are repaired, a client or estimate out of bounds is dropped, and
/// the list is cut to [`MAX_OPEN`] open and [`MAX_DONE_KEPT`] done tasks.
pub fn parse_todos(text: &str) -> Option<Vec<Todo>> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return Some(vec![]);
    }
    let serde_json::Value::Array(items) = serde_json::from_str::<serde_json::Value>(text).ok()? else { return None };
    let mut out: Vec<Todo> = items.into_iter().filter_map(|v| serde_json::from_value::<Todo>(v).ok()).filter(|t| !t.text.trim().is_empty()).collect();
    let (mut open, mut done) = (0, 0);
    out.retain(|t| {
        let (count, max) = if t.done { (&mut done, MAX_DONE_KEPT) } else { (&mut open, MAX_OPEN) };
        *count += 1;
        *count <= max
    });
    let mut next = out.iter().map(|t| t.id).max().unwrap_or(0) + 1;
    let mut seen = std::collections::HashSet::new();
    for t in &mut out {
        if t.id == 0 || !seen.insert(t.id) {
            t.id = next;
            seen.insert(next);
            next += 1;
        }
        t.client = t.client.take().and_then(|c| clean_client(&c));
        t.estimate_min = t.estimate_min.and_then(valid_estimate);
    }
    Some(out)
}

/// Load the list. Missing file → empty. Unreadable / corrupted → empty, with the bad file kept
/// as `todo.corrupt.json` so nothing is lost silently.
pub fn load_todos(path: &Path) -> Vec<Todo> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log_warn!("tasks: cannot read todo.json: {e}");
            }
            return vec![];
        }
    };
    match parse_todos(&String::from_utf8_lossy(&bytes)) {
        Some(v) => v,
        None => {
            log_warn!("tasks: todo.json is corrupted; starting with an empty list");
            let _ = std::fs::rename(path, path.with_file_name("todo.corrupt.json"));
            vec![]
        }
    }
}

/// The file's bytes.
pub fn todos_json(todos: &[Todo]) -> Vec<u8> {
    serde_json::to_vec_pretty(todos).unwrap_or_default()
}

/// Write the list atomically (temp file + rename).
pub fn save_todos(path: &Path, todos: &[Todo]) -> std::io::Result<()> {
    crate::persist::write_atomic(path, &todos_json(todos))
}

// ---- ids, limits, done ------------------------------------------------------------------------

/// A client as stored: single spaces, no edges, at most [`MAX_CLIENT_CHARS`]. `None` when nothing is left.
pub fn clean_client(name: &str) -> Option<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = name.chars().take(MAX_CLIENT_CHARS).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// An estimate as stored: 1..=[`MAX_ESTIMATE_MIN`] minutes.
pub fn valid_estimate(minutes: u32) -> Option<u32> {
    (1..=MAX_ESTIMATE_MIN).contains(&minutes).then_some(minutes)
}

/// Tasks that are not done yet.
pub fn open_count(todos: &[Todo]) -> usize {
    todos.iter().filter(|t| !t.done).count()
}

/// The id of the next task: above every id in the list and in the session log (`log_max`), so the
/// time logged for a task that is gone is never claimed by a new one.
pub fn next_id(todos: &[Todo], log_max: u64) -> u64 {
    todos.iter().map(|t| t.id).max().unwrap_or(0).max(log_max) + 1
}

/// Mark a task done (stamping `done_at`) or open again (clearing it). Done again keeps the first
/// stamp. Returns whether the task exists.
pub fn set_done(todos: &mut [Todo], id: u64, done: bool, now: i64) -> bool {
    let Some(t) = todos.iter_mut().find(|t| t.id == id) else { return false };
    t.done_at = match (done, t.done) {
        (false, _) => None,
        (true, false) => Some(now),
        (true, true) => t.done_at.or(Some(now)),
    };
    t.done = done;
    true
}

/// Flip a task's done flag (the checkbox). Returns whether it exists.
pub fn toggle_done(todos: &mut [Todo], id: u64, now: i64) -> bool {
    let Some(done) = todos.iter().find(|t| t.id == id).map(|t| t.done) else { return false };
    set_done(todos, id, !done, now)
}

/// Drop the done tasks finished more than [`KEEP_DONE_SECS`] ago and stamp the done ones that have no
/// `done_at` (a list from before 0.5) with `now`, so they leave 30 days from now, not at once.
/// Returns whether anything changed.
pub fn prune_done(todos: &mut Vec<Todo>, now: i64) -> bool {
    let before = todos.len();
    todos.retain(|t| !(t.done && t.done_at.is_some_and(|d| d < now - KEEP_DONE_SECS)));
    let mut changed = todos.len() != before;
    for t in todos.iter_mut().filter(|t| t.done && t.done_at.is_none()) {
        t.done_at = Some(now);
        changed = true;
    }
    changed
}

// ---- add, edit, delete, reminders -------------------------------------------------------------

/// The name as stored: single spaces, at most [`MAX_TODO_CHARS`].
pub fn name_of(e: &Entry) -> String {
    e.title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_TODO_CHARS).collect()
}

/// Append a task read from the words. `log_max` is the highest id in the session log (see
/// [`next_id`]), `now` Unix seconds. Returns its id, or why it was refused.
pub fn add(todos: &mut Vec<Todo>, log_max: u64, e: &Entry, now: i64) -> Result<u64, AddError> {
    let text = name_of(e);
    if text.is_empty() {
        return Err(AddError::Empty);
    }
    if open_count(todos) >= MAX_OPEN {
        return Err(AddError::Full);
    }
    let id = next_id(todos, log_max);
    todos.push(Todo {
        id,
        text,
        due: e.due,
        client: e.client.as_deref().and_then(clean_client),
        estimate_min: e.estimate_min.and_then(valid_estimate),
        created: Some(now),
        ..Todo::default()
    });
    Ok(id)
}

/// Replace a task's name from the words; a due time in them replaces the old one (and arms the
/// reminder again), a client or an estimate in them replaces the old one, and none keeps it.
/// Returns whether the task exists.
pub fn edit(todos: &mut [Todo], id: u64, e: &Entry) -> Result<bool, AddError> {
    let text = name_of(e);
    if text.is_empty() {
        return Err(AddError::Empty);
    }
    let Some(t) = todos.iter_mut().find(|t| t.id == id) else { return Ok(false) };
    t.text = text;
    if let Some(d) = e.due {
        t.due = Some(d);
        t.fired = false;
    }
    if let Some(c) = e.client.as_deref().and_then(clean_client) {
        t.client = Some(c);
    }
    if let Some(m) = e.estimate_min.and_then(valid_estimate) {
        t.estimate_min = Some(m);
    }
    Ok(true)
}

/// Remove a task. Returns whether it existed.
pub fn delete(todos: &mut Vec<Todo>, id: u64) -> bool {
    let n = todos.len();
    todos.retain(|t| t.id != id);
    todos.len() != n
}

/// Forget a task's due time.
pub fn clear_due(todos: &mut [Todo], id: u64) -> bool {
    match todos.iter_mut().find(|t| t.id == id) {
        Some(t) => {
            t.due = None;
            t.fired = false;
            true
        }
        None => false,
    }
}

/// "Tunda": remind again `minutes` from `now`.
pub fn snooze(todos: &mut [Todo], id: u64, now: i64, minutes: i64) -> bool {
    match todos.iter_mut().find(|t| t.id == id) {
        Some(t) => {
            t.due = Some(now + minutes * 60);
            t.fired = false;
            true
        }
        None => false,
    }
}

/// The reminder was shown or dismissed: do not raise it again for this due time.
pub fn mark_fired(todos: &mut [Todo], id: u64) -> bool {
    match todos.iter_mut().find(|t| t.id == id) {
        Some(t) => {
            t.fired = true;
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};

    use super::super::entry;
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("moku-tasks-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Wednesday 2026-11-25 10:00.
    fn now() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 11, 25).unwrap().and_hms_opt(10, 0, 0).unwrap()
    }

    const T0: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    /// What the three entry points do: read the words, then add.
    fn add_text(l: &mut Vec<Todo>, text: &str) -> Result<u64, AddError> {
        add(l, 0, &entry::parse(text, now()), T0)
    }

    fn todo(id: u64) -> Todo {
        Todo { id, text: format!("t{id}"), ..Todo::default() }
    }

    fn done_todo(id: u64, done_at: Option<i64>) -> Todo {
        Todo { done: true, done_at, ..todo(id) }
    }

    fn due_of(t: &Todo) -> String {
        Local.timestamp_opt(t.due.expect("a due time"), 0).single().unwrap().naive_local().to_string()
    }

    // ---- the file ---------------------------------------------------------------------------

    /// What 0.4 wrote for this list (`serde_json::to_vec_pretty` of `{id, text, done, due?, fired?}`).
    const FILE_0_4: &str = r#"[
  {
    "id": 1,
    "text": "Bayar tagihan internet",
    "done": false
  },
  {
    "id": 2,
    "text": "Rapat tim produk",
    "done": false,
    "due": 1780000000,
    "fired": true
  },
  {
    "id": 5,
    "text": "Review PR #214",
    "done": true
  }
]"#;

    #[test]
    fn old_file_loads_and_saves_byte_identical() {
        let dir = temp_dir("byte-identical");
        let (old, new) = (dir.join("todo.json"), dir.join("again.json"));
        std::fs::write(&old, FILE_0_4).unwrap();
        let l = load_todos(&old);
        assert_eq!(l.len(), 3);
        assert!(l.iter().all(|t| t.client.is_none() && t.estimate_min.is_none() && t.done_at.is_none() && t.created.is_none()));
        assert_eq!((l[1].due, l[1].fired, l[2].done), (Some(1_780_000_000), true, true));
        save_todos(&new, &l).unwrap();
        assert_eq!(std::fs::read(&new).unwrap(), FILE_0_4.as_bytes(), "an unchanged list writes the same bytes as 0.4");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_new_fields_round_trip_and_stay_out_of_the_file_when_unset() {
        let dir = temp_dir("new-fields");
        let path = dir.join("todo.json");
        let mut l = vec![todo(1), todo(2)];
        l[1].client = Some("Studio Rana".into());
        l[1].estimate_min = Some(180);
        l[1].created = Some(T0);
        l[1].done = true;
        l[1].done_at = Some(T0 + 60);
        save_todos(&path, &l).unwrap();
        assert_eq!(load_todos(&path), l);
        let text = std::fs::read_to_string(&path).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        for key in ["client", "estimate_min", "done_at", "created", "due", "fired"] {
            assert!(v[0].get(key).is_none(), "{key} is not written for a task that has none: {text}");
        }
        assert_eq!((v[1]["client"].as_str(), v[1]["estimate_min"].as_u64(), v[1]["done_at"].as_i64(), v[1]["created"].as_i64()), (Some("Studio Rana"), Some(180), Some(T0 + 60), Some(T0)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_v0_2_file_still_loads() {
        let dir = temp_dir("old-file");
        let path = dir.join("todo.json");
        std::fs::write(&path, r#"[{"id":1,"text":"Bayar tagihan","done":false},{"id":2,"text":"Review PR","done":true}]"#).unwrap();
        let l = load_todos(&path);
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|t| t.due.is_none() && !t.fired));
        assert!(l[1].done);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn todo_roundtrip() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("todo.json");
        assert!(load_todos(&path).is_empty(), "no file = empty list");

        let mut list = vec![];
        let a = add_text(&mut list, "  Bayar   tagihan\tinternet ").unwrap();
        let b = add_text(&mut list, "Review PR #214").unwrap();
        assert_eq!(list[0].text, "Bayar tagihan internet", "whitespace is normalised");
        assert_ne!(a, b);
        assert!(toggle_done(&mut list, a, T0));
        assert!(!toggle_done(&mut list, 999, T0));
        save_todos(&path, &list).unwrap();
        assert!(!path.with_extension("json.tmp").exists(), "temp file is renamed away");

        let back = load_todos(&path);
        assert_eq!(back, list);
        assert!(back[0].done && !back[1].done);

        // Toggling twice restores; a new item's id is the highest id + 1.
        let mut back = back;
        toggle_done(&mut back, a, T0);
        assert!(!back[0].done);
        back.retain(|t| t.id != b);
        assert_eq!(add_text(&mut back, "baru").unwrap(), a + 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupted_todo_file_is_an_empty_list_not_a_crash() {
        let dir = temp_dir("corrupt");
        let path = dir.join("todo.json");
        std::fs::write(&path, "{ this is not json ]").unwrap();
        assert!(load_todos(&path).is_empty());
        assert!(dir.join("todo.corrupt.json").exists(), "the bad file is kept aside");
        assert!(!path.exists());
        // The list works again afterwards.
        let mut l = vec![];
        add_text(&mut l, "ok").unwrap();
        save_todos(&path, &l).unwrap();
        assert_eq!(load_todos(&path).len(), 1);

        // Wrong shape, binary junk, BOM, empty file.
        std::fs::write(&path, r#"{"items": []}"#).unwrap();
        assert!(load_todos(&path).is_empty());
        std::fs::write(&path, [0xffu8, 0xfe, 0x00, 0x12]).unwrap();
        assert!(load_todos(&path).is_empty());
        std::fs::write(&path, "\u{feff}[]").unwrap();
        assert_eq!(load_todos(&path), vec![]);
        std::fs::write(&path, "").unwrap();
        assert_eq!(load_todos(&path), vec![]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn todo_file_with_bad_entries_keeps_the_good_ones_and_repairs_ids() {
        let parsed = parse_todos(r#"[{"text":"a","done":true,"id":4}, 7, {"text":""}, {"nope":1}, {"text":"b"}, {"text":"c","id":4}]"#).unwrap();
        assert_eq!(parsed.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert!(parsed[0].done);
        let ids: std::collections::HashSet<u64> = parsed.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 3, "ids are unique: {parsed:?}");
        assert!(ids.iter().all(|i| *i > 0));
    }

    #[test]
    fn a_file_with_more_than_the_limit_keeps_every_open_task() {
        // 200 open tasks and some done ones (the limit counts open tasks only): none of the open ones is lost.
        let mut l: Vec<Todo> = (1..=MAX_OPEN as u64).map(todo).collect();
        l.extend((1..=50u64).map(|i| done_todo(1000 + i, Some(T0))));
        let back = parse_todos(&String::from_utf8(todos_json(&l)).unwrap()).unwrap();
        assert_eq!(open_count(&back), MAX_OPEN);
        assert_eq!(back.len(), MAX_OPEN + 50);
        // Past the limit (a hand-edited file) the extra open tasks are dropped, as the old cap did.
        l.extend((2000..2010u64).map(todo));
        let back = parse_todos(&String::from_utf8(todos_json(&l)).unwrap()).unwrap();
        assert_eq!(open_count(&back), MAX_OPEN);
        assert_eq!(back.iter().filter(|t| t.done).count(), 50);
        // Done tasks are bounded too.
        let many: Vec<Todo> = (1..=(MAX_DONE_KEPT as u64 + 20)).map(|i| done_todo(i, Some(T0))).collect();
        let back = parse_todos(&String::from_utf8(todos_json(&many)).unwrap()).unwrap();
        assert_eq!(back.len(), MAX_DONE_KEPT);
    }

    // ---- ids, open count, done, prune -------------------------------------------------------

    #[test]
    fn ids_never_reused() {
        assert_eq!(next_id(&[todo(3)], 7), 8, "the session log remembers a higher id than the list");
        assert_eq!(next_id(&[todo(9)], 7), 10, "the list remembers a higher id than the log");
        assert_eq!(next_id(&[], 0), 1);
        assert_eq!(next_id(&[], 4), 5, "even with nothing left in the list");
        // A task deleted after it was tracked does not give its id away.
        let mut l = vec![];
        let a = add(&mut l, 0, &entry::parse("a", now()), T0).unwrap();
        assert!(delete(&mut l, a));
        let b = add(&mut l, a, &entry::parse("b", now()), T0).unwrap();
        assert_eq!(b, a + 1);
    }

    #[test]
    fn prune_drops_old_done_only() {
        let now = T0;
        let mut l = vec![
            done_todo(1, Some(now - 31 * DAY)),               // finished a month ago: gone
            done_todo(2, Some(now - 30 * DAY)),               // exactly 30 days: still there
            done_todo(3, Some(now - 2 * DAY)),                // recent: stays
            todo(4),                                          // open: stays, however old
            Todo { done_at: Some(now - 90 * DAY), ..todo(5) }, // open with a stale stamp: stays
            done_todo(6, Some(now + 60)),                     // a clock that went back: stays
        ];
        assert!(prune_done(&mut l, now));
        assert_eq!(l.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3, 4, 5, 6]);
        assert!(!prune_done(&mut l, now), "nothing more to do: not changed");
        // Time passes: the 30-day-old one goes.
        assert!(prune_done(&mut l, now + 1));
        assert_eq!(l.iter().map(|t| t.id).collect::<Vec<_>>(), [3, 4, 5, 6]);
    }

    #[test]
    fn prune_stamps_missing_done_at() {
        let now = T0;
        let mut l = vec![done_todo(1, None), todo(2), done_todo(3, Some(now - DAY))];
        assert!(prune_done(&mut l, now));
        assert_eq!(l[0].done_at, Some(now), "an old file's done task leaves 30 days from now, not at once");
        assert_eq!(l[1].done_at, None, "an open task has no stamp");
        assert_eq!(l[2].done_at, Some(now - DAY), "a stamp that exists is kept");
        assert_eq!(l.len(), 3);
        assert!(!prune_done(&mut l, now));
        // The stamp counts from now: 29 days on both done tasks are still there, 31 days on they are gone.
        let mut later = l.clone();
        assert!(!prune_done(&mut later, now + 29 * DAY));
        assert_eq!(later.len(), 3);
        assert!(prune_done(&mut later, now + 31 * DAY));
        assert_eq!(later.iter().map(|t| t.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn done_sets_and_clears_done_at() {
        let mut l = vec![todo(1), todo(2)];
        assert!(set_done(&mut l, 1, true, T0));
        assert_eq!((l[0].done, l[0].done_at), (true, Some(T0)));
        // Done again later: the first time stays.
        assert!(set_done(&mut l, 1, true, T0 + 500));
        assert_eq!(l[0].done_at, Some(T0));
        assert!(set_done(&mut l, 1, false, T0 + 900));
        assert_eq!((l[0].done, l[0].done_at), (false, None));
        assert!(!set_done(&mut l, 99, true, T0), "no such task");
        // The toggle the Today tab uses.
        assert!(toggle_done(&mut l, 2, T0 + 5));
        assert_eq!((l[1].done, l[1].done_at), (true, Some(T0 + 5)));
        assert!(toggle_done(&mut l, 2, T0 + 6));
        assert_eq!((l[1].done, l[1].done_at), (false, None));
    }

    #[test]
    fn full_counts_open_only() {
        // 200 done tasks do not stop a new one.
        let mut l: Vec<Todo> = (1..=MAX_OPEN as u64).map(|i| done_todo(i, Some(T0))).collect();
        assert_eq!(open_count(&l), 0);
        assert!(add_text(&mut l, "masih bisa").is_ok());
        assert_eq!(open_count(&l), 1);
        // 200 open tasks do.
        let mut l: Vec<Todo> = (1..=MAX_OPEN as u64).map(todo).collect();
        assert_eq!(open_count(&l), MAX_OPEN);
        assert_eq!(add_text(&mut l, "satu lagi"), Err(AddError::Full));
        assert_eq!(l.len(), MAX_OPEN, "nothing was added");
        // Finishing one makes room.
        set_done(&mut l, 7, true, T0);
        assert!(add_text(&mut l, "satu lagi").is_ok());
    }

    #[test]
    fn the_reasons_are_written_out_in_both_languages() {
        // The words follow the island's language; whichever it is, each reason says what is wrong.
        let (empty, full) = (AddError::Empty.text(), AddError::Full.text());
        assert!(["Nama task kosong", "Task name is empty"].contains(&empty), "{empty}");
        assert!(["Daftar penuh (200 task terbuka)", "List is full (200 open tasks)"].contains(&full), "{full}");
    }

    // ---- add, edit, delete, snooze ----------------------------------------------------------

    #[test]
    fn adding_reads_the_due_time_out_of_the_words() {
        let mut l = vec![];
        let a = add_text(&mut l, "rapat jam 3").unwrap();
        let b = add_text(&mut l, "kirim laporan besok 09:00").unwrap();
        let c = add_text(&mut l, "beli kopi").unwrap();
        assert_eq!(l.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["rapat", "kirim laporan", "beli kopi"]);
        assert_eq!(due_of(&l[0]), "2026-11-25 15:00:00");
        assert_eq!(due_of(&l[1]), "2026-11-26 09:00:00");
        assert_eq!(l[2].due, None);
        assert!(l.iter().all(|t| !t.done && !t.fired && t.done_at.is_none()));
        assert!(a != b && b != c);
        // Whitespace is normalised and an empty text is refused, as before.
        assert_eq!(add_text(&mut l, "   "), Err(AddError::Empty));
        assert!(add_text(&mut l, "jam 3").is_ok(), "only a time: the text stays");
        assert_eq!(l[3].text, "jam 3");
        // Bounded like the plain add.
        let long = format!("{} jam 3", "x".repeat(10_000));
        add_text(&mut l, &long).unwrap();
        assert!(l.last().unwrap().text.chars().count() <= MAX_TODO_CHARS);
    }

    #[test]
    fn adding_keeps_the_client_the_estimate_and_when_it_was_made() {
        let mut l = vec![];
        let id = add_text(&mut l, "Revisi landing page @Studio_Rana ~3j").unwrap();
        let t = &l[0];
        assert_eq!((t.id, t.text.as_str()), (id, "Revisi landing page"));
        assert_eq!((t.client.as_deref(), t.estimate_min, t.created), (Some("Studio Rana"), Some(180), Some(T0)));
        let id2 = add_text(&mut l, "tanpa apa-apa").unwrap();
        let t = l.iter().find(|t| t.id == id2).unwrap();
        assert_eq!((t.client.as_deref(), t.estimate_min), (None, None));
        // Only a client and an estimate, no name: refused (the caller keeps the text).
        assert_eq!(add_text(&mut l, "@Studio_Rana ~3j"), Err(AddError::Empty));
        assert_eq!(l.len(), 2);
        // The model keeps its own limits even for an entry it did not parse itself.
        let wild = entry::Entry { title: "x".into(), client: Some(format!("  {}  ", "k".repeat(100))), estimate_min: Some(100_000), due: None };
        add(&mut l, 0, &wild, T0).unwrap();
        let t = l.last().unwrap();
        assert_eq!(t.client.as_deref().map(|c| c.chars().count()), Some(MAX_CLIENT_CHARS));
        assert_eq!(t.estimate_min, None, "an estimate above 6000 minutes is not one");
        let blank = entry::Entry { title: "y".into(), client: Some("   ".into()), estimate_min: Some(0), due: None };
        add(&mut l, 0, &blank, T0).unwrap();
        assert_eq!((l.last().unwrap().client.clone(), l.last().unwrap().estimate_min), (None, None));
    }

    #[test]
    fn todo_add_is_bounded() {
        let mut l = vec![];
        assert!(add_text(&mut l, "   ").is_err());
        let long = "x".repeat(10_000);
        add_text(&mut l, &long).unwrap();
        assert_eq!(l[0].text.chars().count(), MAX_TODO_CHARS);
        for i in 0..MAX_OPEN {
            let _ = add_text(&mut l, &format!("t{i}"));
        }
        assert_eq!(open_count(&l), MAX_OPEN);
        assert!(add_text(&mut l, "one too many").is_err());
    }

    #[test]
    fn editing_changes_the_text_and_maybe_the_time() {
        let words = |t: &str| entry::parse(t, now());
        let mut l = vec![];
        let id = add_text(&mut l, "rapat jam 3").unwrap();
        l[0].fired = true;
        // New words without a time: the text changes, the time and the "already reminded" stay.
        assert_eq!(edit(&mut l, id, &words("rapat tim produk")), Ok(true));
        assert_eq!(l[0].text, "rapat tim produk");
        assert_eq!(due_of(&l[0]), "2026-11-25 15:00:00");
        assert!(l[0].fired);
        // A new time replaces the old one and arms the reminder again.
        assert_eq!(edit(&mut l, id, &words("rapat tim produk besok 09:00")), Ok(true));
        assert_eq!(l[0].text, "rapat tim produk");
        assert_eq!(due_of(&l[0]), "2026-11-26 09:00:00");
        assert!(!l[0].fired);
        // Nothing to edit, or nothing typed.
        assert_eq!(edit(&mut l, 999, &words("x")), Ok(false));
        assert_eq!(edit(&mut l, id, &words("   ")), Err(AddError::Empty));
        assert_eq!(l[0].text, "rapat tim produk", "an empty edit changes nothing");
        // A client or an estimate typed in the edit is set; none typed keeps the old ones.
        assert_eq!(edit(&mut l, id, &words("rapat tim produk @Kopi_Senja ~1j")), Ok(true));
        assert_eq!((l[0].client.as_deref(), l[0].estimate_min), (Some("Kopi Senja"), Some(60)));
        assert_eq!(edit(&mut l, id, &words("rapat tim")), Ok(true));
        assert_eq!((l[0].text.as_str(), l[0].client.as_deref(), l[0].estimate_min), ("rapat tim", Some("Kopi Senja"), Some(60)));
        // Removing the time.
        assert!(clear_due(&mut l, id));
        assert_eq!(l[0].due, None);
        assert!(!clear_due(&mut l, 999));
    }

    #[test]
    fn deleting_and_snoozing() {
        let mut l = vec![];
        let a = add_text(&mut l, "a jam 3").unwrap();
        let b = add_text(&mut l, "b").unwrap();
        assert!(delete(&mut l, a));
        assert!(!delete(&mut l, a), "already gone");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].id, b);
        // Ids are not reused while others exist: the next is the highest + 1.
        let c = add_text(&mut l, "c").unwrap();
        assert_eq!(c, b + 1);
        // Snooze: 10 minutes from now, and the reminder is armed again.
        l[0].fired = true;
        assert!(snooze(&mut l, b, 1_000_000, 10));
        assert_eq!((l[0].due, l[0].fired), (Some(1_000_600), false));
        assert!(!snooze(&mut l, 999, 1_000_000, 10));
        assert!(mark_fired(&mut l, b) && l[0].fired);
        assert!(!mark_fired(&mut l, 999));
    }

    #[test]
    fn due_times_and_reminder_state_persist() {
        let dir = temp_dir("persist");
        let path = dir.join("todo.json");
        let mut l = vec![];
        add_text(&mut l, "rapat jam 3").unwrap();
        add_text(&mut l, "beli kopi").unwrap();
        l[0].fired = true;
        save_todos(&path, &l).unwrap();
        let back = load_todos(&path);
        assert_eq!(back, l);
        assert!(back[0].due.is_some() && back[0].fired);
        // A to-do with no due time writes no due / fired keys: the file stays what v0.2 wrote.
        let text = std::fs::read_to_string(&path).unwrap();
        let second: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(second[1].get("due").is_none() && second[1].get("fired").is_none(), "{text}");
        // Edits and deletes survive a reload too.
        let mut back = back;
        let (first, second_id) = (back[0].id, back[1].id);
        edit(&mut back, second_id, &entry::parse("beli kopi susu", now())).unwrap();
        delete(&mut back, first);
        save_todos(&path, &back).unwrap();
        let again = load_todos(&path);
        assert_eq!(again.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["beli kopi susu"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
