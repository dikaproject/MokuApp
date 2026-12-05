//! Which file query is wanted, which one is in flight, and which answer may still be shown: the
//! debounce, stale-answer and cache decisions of the file search, as plain state machines with no
//! timers and no threads in them (the launcher arms the real timer and calls these), so they are
//! tested by feeding them the sequences a typing user produces.
//!
//! Three rules:
//! * a key (see `query::key`) is asked of the index only when the user stopped typing for the
//!   debounce delay and nothing already answers it;
//! * an answer is shown only when it belongs to the *latest* request AND to the words that are
//!   typed *now*; anything else is dropped ("cancel" without being able to cancel a query that is
//!   already running in the index);
//! * the answers of the last few keys are kept for the time the launcher is open, so deleting a
//!   letter shows the earlier rows at once.

use std::collections::VecDeque;

use super::query::Hit;

/// Wait this long after the last key before asking the index. Long enough that typing a word at
/// a normal speed asks about it once or twice, short enough that the rows follow the typing.
pub const DEBOUNCE_MS: u64 = 130;

/// What an edit of the query text means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Nothing worth searching for (too short, or not a search query): drop what is pending.
    Idle,
    /// The same words as before (a trailing space, another case): nothing to do.
    Same,
    /// New words: ask for them after the debounce (unless they are cached).
    Ask(String),
}

#[derive(Debug, Default)]
pub struct Tracker {
    wanted: Option<String>,
    /// The latest request sent: its id and its key.
    in_flight: Option<(u64, String)>,
    next_id: u64,
    /// The key whose complete answer has been taken in.
    answered: Option<String>,
}

impl Tracker {
    /// The query text changed; `key` is `query::key` of it (`None`: nothing to search).
    pub fn edit(&mut self, key: Option<String>) -> Edit {
        match key {
            None => {
                self.wanted = None;
                // A late answer must not appear under a query that is not a file search any more.
                self.in_flight = None;
                self.answered = None;
                Edit::Idle
            }
            Some(k) if self.wanted.as_deref() == Some(k.as_str()) => Edit::Same,
            Some(k) => {
                self.wanted = Some(k.clone());
                Edit::Ask(k)
            }
        }
    }

    /// The answer for `key` is known without asking (it was cached).
    pub fn answered_from_cache(&mut self, key: &str) {
        if self.wanted.as_deref() == Some(key) {
            self.answered = Some(key.to_string());
            self.in_flight = None;
        }
    }

    /// The debounce timer of `key` ran. `Some(id)`: send the request with this id. `None`: the
    /// timer is stale (the user typed on, or deleted), or the key is already answered.
    pub fn fire(&mut self, key: &str) -> Option<u64> {
        if self.wanted.as_deref() != Some(key) || self.answered.as_deref() == Some(key) {
            return None;
        }
        self.next_id += 1;
        self.in_flight = Some((self.next_id, key.to_string()));
        Some(self.next_id)
    }

    /// A reply arrived for request `id`. `last`: it is the final one (the first of two is the quick pass).
    /// `Some(key)` = show it (it answers the latest request and the words typed now).
    pub fn accept(&mut self, id: u64, last: bool) -> Option<String> {
        let (cur, key) = self.in_flight.as_ref()?;
        if *cur != id || self.wanted.as_deref() != Some(key.as_str()) {
            return None;
        }
        let key = key.clone();
        if last {
            self.answered = Some(key.clone());
            self.in_flight = None;
        }
        Some(key)
    }

    /// The reply failed (the index is unreachable): stop waiting, there will be no rows.
    pub fn failed(&mut self, id: u64) -> bool {
        match &self.in_flight {
            Some((cur, key)) if *cur == id && self.wanted.as_deref() == Some(key.as_str()) => {
                self.answered = Some(key.clone());
                self.in_flight = None;
                true
            }
            _ => false,
        }
    }

    /// Words are wanted and their answer has not come yet (a "searching…" state).
    pub fn pending(&self) -> bool {
        self.wanted.is_some() && self.wanted != self.answered
    }

    pub fn wanted(&self) -> Option<&str> {
        self.wanted.as_deref()
    }

    pub fn reset(&mut self) {
        // The ids keep counting: a reply to a request of an earlier launcher session must not match a new one.
        *self = Tracker { next_id: self.next_id, ..Tracker::default() };
    }
}

/// The complete answers of the last few keys.
#[derive(Debug, Default)]
pub struct Cache {
    items: VecDeque<(String, Vec<Hit>)>,
}

const CACHE_KEYS: usize = 8;

impl Cache {
    pub fn get(&mut self, key: &str) -> Option<&Vec<Hit>> {
        let i = self.items.iter().position(|(k, _)| k == key)?;
        // Most recently used first.
        let e = self.items.remove(i)?;
        self.items.push_front(e);
        self.items.front().map(|(_, v)| v)
    }

    pub fn put(&mut self, key: String, hits: Vec<Hit>) {
        self.items.retain(|(k, _)| *k != key);
        self.items.push_front((key, hits));
        self.items.truncate(CACHE_KEYS);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    fn hit(name: &str) -> Hit {
        Hit { path: format!(r"C:\{name}"), name: name.into(), folder: false, modified: 0, order: 0 }
    }

    /// Type a word one letter at a time: only the timer of the last key is allowed to ask.
    #[test]
    fn typing_a_word_asks_about_the_last_state_only() {
        let mut t = Tracker::default();
        let mut asked = vec![];
        for key in ["re", "rep", "repo", "repor", "report"] {
            assert_eq!(t.edit(k(key)), Edit::Ask(key.into()));
        }
        // The debounce timers of the first four were cancelled; even if one still ran, it is stale.
        for stale in ["re", "rep", "repo", "repor"] {
            assert_eq!(t.fire(stale), None, "a timer of {stale} must not ask");
        }
        asked.extend(t.fire("report"));
        assert_eq!(asked, [1]);
        assert!(t.pending());
    }

    #[test]
    fn a_trailing_space_or_another_case_is_the_same_search() {
        let mut t = Tracker::default();
        assert_eq!(t.edit(k("report")), Edit::Ask("report".into()));
        assert_eq!(t.edit(k("report")), Edit::Same);
        let id = t.fire("report").unwrap();
        assert_eq!(t.edit(k("report")), Edit::Same, "still the same while the request is out");
        assert_eq!(t.accept(id, true).as_deref(), Some("report"));
        assert_eq!(t.edit(k("report")), Edit::Same, "and after the answer: nothing is asked twice");
        assert_eq!(t.fire("report"), None, "an answered key is not asked again");
        assert!(!t.pending());
    }

    #[test]
    fn an_answer_for_older_words_is_dropped() {
        let mut t = Tracker::default();
        t.edit(k("rep"));
        let old = t.fire("rep").unwrap();
        // The user types on before the first answer comes back.
        assert_eq!(t.edit(k("repo")), Edit::Ask("repo".into()));
        assert_eq!(t.accept(old, true), None, "the answer for `rep` is not shown under `repo`");
        assert!(t.pending());
        let new = t.fire("repo").unwrap();
        assert_ne!(old, new);
        assert_eq!(t.accept(old, true), None, "a late answer of the older request stays dropped");
        assert_eq!(t.accept(new, true).as_deref(), Some("repo"));
        assert!(!t.pending());
    }

    #[test]
    fn a_reply_with_an_unknown_id_is_dropped() {
        let mut t = Tracker::default();
        t.edit(k("rep"));
        assert_eq!(t.accept(1, true), None, "nothing was asked yet");
        let id = t.fire("rep").unwrap();
        assert_eq!(t.accept(id + 1, true), None);
        assert_eq!(t.accept(id, false).as_deref(), Some("rep"), "the quick pass is shown");
        assert!(t.pending(), "but the answer is not complete yet");
        assert_eq!(t.accept(id, true).as_deref(), Some("rep"), "and so is the final one, which completes it");
        assert_eq!(t.accept(id, true), None, "it counts once");
    }

    #[test]
    fn deleting_the_query_forgets_what_was_in_flight() {
        let mut t = Tracker::default();
        t.edit(k("report"));
        let id = t.fire("report").unwrap();
        assert_eq!(t.edit(None), Edit::Idle);
        assert!(!t.pending(), "nothing is wanted any more");
        assert_eq!(t.accept(id, true), None, "an answer that arrives after the field was cleared is not shown");
        // Typing again asks again, with a new id.
        assert_eq!(t.edit(k("report")), Edit::Ask("report".into()));
        assert!(t.fire("report").unwrap() > id);
    }

    #[test]
    fn a_failed_index_ends_the_wait() {
        let mut t = Tracker::default();
        t.edit(k("report"));
        let id = t.fire("report").unwrap();
        assert!(!t.failed(id + 7), "a failure of another request is not ours");
        assert!(t.pending());
        assert!(t.failed(id));
        assert!(!t.pending(), "no endless 'searching…'");
        assert_eq!(t.fire("report"), None, "and the same words are not hammered at a dead index");
    }

    #[test]
    fn a_cached_answer_needs_no_request() {
        let mut t = Tracker::default();
        t.edit(k("report"));
        t.answered_from_cache("report");
        assert!(!t.pending());
        assert_eq!(t.fire("report"), None);
        // Cache for words that are not the wanted ones is ignored.
        t.edit(k("repo"));
        t.answered_from_cache("report");
        assert!(t.pending());
    }

    #[test]
    fn closing_the_launcher_resets_but_ids_keep_counting() {
        let mut t = Tracker::default();
        t.edit(k("report"));
        let first = t.fire("report").unwrap();
        t.reset();
        assert!(!t.pending() && t.wanted().is_none());
        t.edit(k("report"));
        let second = t.fire("report").unwrap();
        assert!(second > first, "a reply from the earlier session can not match the new request");
        assert_eq!(t.accept(first, true), None);
    }

    #[test]
    fn the_cache_keeps_the_last_few_answers() {
        let mut c = Cache::default();
        assert!(c.get("a").is_none());
        for i in 0..CACHE_KEYS + 3 {
            c.put(format!("key{i}"), vec![hit("x")]);
        }
        assert_eq!(c.len(), CACHE_KEYS, "bounded");
        assert!(c.get("key0").is_none(), "the oldest went first");
        assert!(c.get(&format!("key{}", CACHE_KEYS + 2)).is_some());
        // Reading refreshes; writing again replaces.
        c.put("key5".into(), vec![hit("new")]);
        assert_eq!(c.get("key5").unwrap()[0].name, "new");
        assert_eq!(c.len(), CACHE_KEYS);
        c.clear();
        assert_eq!(c.len(), 0);
    }
}
