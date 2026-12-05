//! The two pipes between the island and the file-search helper: one line per message, fields
//! separated by tabs (a Windows file name can contain neither a tab nor a line break, so a path
//! is always one field of one line). Pure, so the island's reader and the helper's loop are
//! tested without a process.
//!
//! ```text
//! island -> helper   Q <id> <words>                     ask (words = the normalised key, letters and digits)
//! helper -> island   R <id> <kind> <modified> <url>     one row of the index
//!                    P <id>                             quick pass done: the rows so far can be shown
//!                    E <id> <ms>                        all done
//!                    X <id> <reason>                    the index could not be queried
//! ```
//! Only the words of a query travel through the pipe, never the text as typed.

use std::sync::{Condvar, Mutex};

/// One row as the helper read it from the index.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub kind: String,
    pub modified: i64,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: u64,
    pub words: String,
}

pub fn encode_request(id: u64, words: &str) -> String {
    format!("Q\t{id}\t{}\n", clean_field(words))
}

pub fn parse_request(line: &str) -> Option<Request> {
    let mut f = line.trim_end_matches(['\r', '\n']).splitn(3, '\t');
    (f.next()? == "Q").then_some(())?;
    Some(Request { id: f.next()?.parse().ok()?, words: f.next()?.to_string() })
}

/// A field with no tab or line break in it (they would end the field or the message).
fn clean_field(s: &str) -> String {
    s.chars().map(|c| if c == '\t' || c == '\r' || c == '\n' || c == '\0' { ' ' } else { c }).collect()
}

pub fn encode_row(id: u64, row: &Row) -> String {
    format!("R\t{id}\t{}\t{}\t{}\n", clean_field(&row.kind), row.modified, clean_field(&row.url))
}

pub fn encode_partial(id: u64) -> String {
    format!("P\t{id}\n")
}

pub fn encode_end(id: u64, ms: u128) -> String {
    format!("E\t{id}\t{ms}\n")
}

pub fn encode_failure(id: u64, reason: &str) -> String {
    format!("X\t{id}\t{}\n", clean_field(reason))
}

/// What the island learns from the helper.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub id: u64,
    /// Every row of the request so far (not just the new ones).
    pub rows: Vec<Row>,
    /// The final reply of the request (the quick pass alone is not).
    pub last: bool,
    pub ms: u64,
    pub failure: Option<String>,
}

/// Collects the rows of one request and turns the control lines into [`Reply`]s.
#[derive(Debug, Default)]
pub struct Assembler {
    id: u64,
    rows: Vec<Row>,
}

/// More rows than a query asks for are not read (a damaged or hostile stream must not grow memory).
const MAX_ROWS: usize = 200;

impl Assembler {
    /// Feed one line; `Some` when it completes a reply. Lines that are not understood are skipped.
    pub fn feed(&mut self, line: &str) -> Option<Reply> {
        let mut f = line.trim_end_matches(['\r', '\n']).split('\t');
        let tag = f.next()?;
        let id: u64 = f.next()?.parse().ok()?;
        if id != self.id {
            self.id = id;
            self.rows.clear();
        }
        match tag {
            "R" => {
                let (kind, modified, url) = (f.next()?, f.next()?.parse().ok()?, f.next()?);
                if self.rows.len() < MAX_ROWS {
                    self.rows.push(Row { kind: kind.to_string(), modified, url: url.to_string() });
                }
                None
            }
            "P" => Some(Reply { id, rows: self.rows.clone(), last: false, ms: 0, failure: None }),
            "E" => Some(Reply { id, rows: std::mem::take(&mut self.rows), last: true, ms: f.next().and_then(|m| m.parse().ok()).unwrap_or(0), failure: None }),
            "X" => Some(Reply { id, rows: vec![], last: true, ms: 0, failure: Some(f.next().unwrap_or("").to_string()) }),
            _ => None,
        }
    }
}

/// A mailbox of one: the helper works on the newest request and drops the ones it never got to
/// (the user typed on). `take` blocks until there is one, or the stream ended.
pub struct Latest<T> {
    state: Mutex<(Option<T>, bool)>,
    ready: Condvar,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Latest { state: Mutex::new((None, false)), ready: Condvar::new() }
    }
}

impl<T> Latest<T> {
    pub fn put(&self, v: T) {
        if let Ok(mut s) = self.state.lock() {
            s.0 = Some(v);
        }
        self.ready.notify_one();
    }

    /// No more requests will come (the island closed the pipe).
    pub fn close(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.1 = true;
        }
        self.ready.notify_all();
    }

    /// Whether a newer request is waiting (so the slow pass of the current one can be skipped).
    pub fn has_pending(&self) -> bool {
        self.state.lock().map(|s| s.0.is_some()).unwrap_or(false)
    }

    pub fn take(&self) -> Option<T> {
        let mut s = self.state.lock().ok()?;
        loop {
            if let Some(v) = s.0.take() {
                return Some(v);
            }
            if s.1 {
                return None;
            }
            s = self.ready.wait(s).ok()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_round_trips_and_carries_no_tab_or_newline() {
        let line = encode_request(7, "laporan keuangan");
        assert_eq!(line, "Q\t7\tlaporan keuangan\n");
        assert_eq!(parse_request(&line), Some(Request { id: 7, words: "laporan keuangan".into() }));
        // Whatever the words hold, the message stays one line of three fields.
        let evil = encode_request(1, "a\tb\r\nQ\t2\tinjected");
        assert_eq!(evil.matches('\n').count(), 1, "{evil:?}");
        assert_eq!(parse_request(&evil).unwrap().id, 1);
        assert_eq!(evil.split('\t').count(), 3);
    }

    #[test]
    fn requests_that_are_not_requests_are_ignored() {
        for bad in ["", "Q", "Q\t", "Q\tx\twords", "R\t1\tF\t0\tfile:C:/a", "hello", "Q\t-1\tx", "\t\t"] {
            assert_eq!(parse_request(bad), None, "{bad:?}");
        }
        assert_eq!(parse_request("Q\t3\t\n"), Some(Request { id: 3, words: String::new() }), "empty words parse (the helper answers them with nothing)");
    }

    fn row(url: &str) -> Row {
        Row { kind: ".pdf".into(), modified: 1_700_000_000, url: url.into() }
    }

    #[test]
    fn rows_are_collected_until_the_quick_pass_and_the_end() {
        let mut a = Assembler::default();
        assert_eq!(a.feed(&encode_row(4, &row("file:C:/a.pdf"))), None);
        assert_eq!(a.feed(&encode_row(4, &row("file:C:/b.pdf"))), None);
        let quick = a.feed(&encode_partial(4)).expect("the quick pass is a reply");
        assert_eq!((quick.id, quick.last, quick.rows.len()), (4, false, 2));
        assert_eq!(a.feed(&encode_row(4, &row("file:C:/c.pdf"))), None);
        let last = a.feed(&encode_end(4, 87)).expect("the end is a reply");
        assert_eq!((last.id, last.last, last.rows.len(), last.ms), (4, true, 3, 87), "the final reply carries every row");
        assert_eq!(last.rows[2].url, "file:C:/c.pdf");
        assert_eq!(last.rows[0], row("file:C:/a.pdf"));
    }

    #[test]
    fn a_new_request_starts_with_no_rows() {
        let mut a = Assembler::default();
        a.feed(&encode_row(1, &row("file:C:/old.pdf")));
        // The helper dropped request 1 (a newer one came) and never sent its end.
        a.feed(&encode_row(2, &row("file:C:/new.pdf")));
        let r = a.feed(&encode_end(2, 5)).unwrap();
        assert_eq!(r.rows.len(), 1);
        assert_eq!(r.rows[0].url, "file:C:/new.pdf");
    }

    #[test]
    fn a_failure_is_a_final_reply_without_rows() {
        let mut a = Assembler::default();
        a.feed(&encode_row(9, &row("file:C:/a.pdf")));
        let r = a.feed(&encode_failure(9, "search provider: not registered")).unwrap();
        assert!(r.last && r.rows.is_empty());
        assert_eq!(r.failure.as_deref(), Some("search provider: not registered"));
    }

    #[test]
    fn damaged_lines_are_skipped_and_the_row_count_is_bounded() {
        let mut a = Assembler::default();
        for bad in ["", "R", "R\t1", "R\tx\t.pdf\t1\tfile:C:/a", "R\t1\t.pdf\tnot-a-number\tfile:C:/a", "Z\t1\tfoo", "E", "garbage\twith\ttabs"] {
            assert_eq!(a.feed(bad), None, "{bad:?}");
        }
        for i in 0..(MAX_ROWS + 50) {
            a.feed(&encode_row(3, &row(&format!("file:C:/{i}.pdf"))));
        }
        assert_eq!(a.feed(&encode_end(3, 1)).unwrap().rows.len(), MAX_ROWS);
    }

    #[test]
    fn a_url_with_odd_characters_stays_one_field() {
        let mut a = Assembler::default();
        a.feed(&encode_row(1, &row("file:C:/Dokumen Saya/Laporan (final) [2026] & lainnya #1.pdf")));
        let r = a.feed(&encode_end(1, 0)).unwrap();
        assert_eq!(r.rows[0].url, "file:C:/Dokumen Saya/Laporan (final) [2026] & lainnya #1.pdf");
    }

    #[test]
    fn the_helper_works_on_the_newest_request_only() {
        let m: Latest<u32> = Latest::default();
        m.put(1);
        m.put(2);
        m.put(3);
        assert!(m.has_pending());
        assert_eq!(m.take(), Some(3), "1 and 2 were never worked on");
        assert!(!m.has_pending());
        m.put(4);
        m.close();
        assert_eq!(m.take(), Some(4), "what was queued before the close is still served");
        assert_eq!(m.take(), None, "then the helper ends");
    }

    #[test]
    fn take_waits_for_a_request_and_ends_when_the_pipe_closes() {
        use std::sync::Arc;
        let m = Arc::new(Latest::<u32>::default());
        let worker = {
            let m = m.clone();
            std::thread::spawn(move || {
                let mut got = vec![];
                while let Some(v) = m.take() {
                    got.push(v);
                }
                got
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(30));
        m.put(10);
        std::thread::sleep(std::time::Duration::from_millis(30));
        m.put(11);
        std::thread::sleep(std::time::Duration::from_millis(30));
        m.close();
        let got = worker.join().unwrap();
        // A slow machine may let 10 be replaced by 11 before the worker looks: the newest always arrives.
        assert_eq!(got.last(), Some(&11), "{got:?}");
        assert!(got.len() <= 2 && got.iter().all(|v| *v == 10 || *v == 11), "{got:?}");
    }
}
