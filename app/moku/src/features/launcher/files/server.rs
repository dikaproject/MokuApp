//! The helper process of the file search (`moku.exe --file-search`): reads requests from stdin,
//! asks the Windows Search index, writes rows to stdout, and exits when the island closes the pipe.
//!
//! It stays alive between requests on purpose: opening the index costs a few milliseconds, but
//! loading the search stack into a fresh process takes much longer, and a query on a warm
//! connection is about 30 ms. It is the island's job to start it when the launcher is used and to
//! let it go a little after (see `client.rs`); nothing here keeps it alive on its own, and when
//! the island dies the closed stdin ends it.
//!
//! The loop is written against a small [`Index`] trait so the order of the passes, the skipping
//! of work for a request that a newer one already replaced, and the handling of an unreachable
//! index are tested with a fake index.

use std::io::{BufRead, BufWriter, Write};
use std::sync::Arc;
use std::time::Instant;

use super::oledb::{Raw, Session};
use super::proto::{self, Latest, Request, Row};
use super::query;

/// What the helper asks queries of.
pub trait Index {
    fn query(&mut self, sql: &str, rows: usize) -> Result<Vec<Raw>, String>;
}

/// The real index, connected on first use and again after an error (the Windows Search service
/// may have been restarted).
struct Windows {
    session: Option<Session>,
}

impl Index for Windows {
    fn query(&mut self, sql: &str, rows: usize) -> Result<Vec<Raw>, String> {
        if self.session.is_none() {
            self.session = Some(Session::open()?);
        }
        let r = self.session.as_ref().map(|s| s.query(sql, rows)).unwrap_or_else(|| Err("no session".into()));
        if r.is_err() {
            self.session = None;
        }
        r
    }
}

fn write_rows(out: &mut impl Write, id: u64, rows: Vec<Raw>) -> std::io::Result<()> {
    for r in rows {
        out.write_all(proto::encode_row(id, &Row { kind: r.kind, modified: r.modified, url: r.url }).as_bytes())?;
    }
    Ok(())
}

/// Answer one request: the quick pass (then `P`), the hyphen pass unless a newer request is
/// already waiting, then `E`. An unreachable index is `X`.
pub fn serve(req: &Request, index: &mut impl Index, newer_pending: impl Fn() -> bool, out: &mut impl Write) -> std::io::Result<()> {
    let started = Instant::now();
    let fast = query::fast_steps(&req.words);
    if fast.is_empty() {
        out.write_all(proto::encode_end(req.id, 0).as_bytes())?;
        return out.flush();
    }
    // Did the first query fill its quota? Then the words match plenty of names already.
    let mut plenty = false;
    for (n, step) in fast.iter().enumerate() {
        match index.query(&step.sql, step.rows) {
            Ok(rows) => {
                plenty |= n == 0 && rows.len() >= step.rows;
                write_rows(out, req.id, rows)?
            }
            Err(e) => {
                out.write_all(proto::encode_failure(req.id, &e).as_bytes())?;
                return out.flush();
            }
        }
    }
    out.write_all(proto::encode_partial(req.id).as_bytes())?;
    out.flush()?;
    // The second pass is a substring scan of about 150 ms. It is for words that match few names (where one
    // glued by a hyphen may be missing), not for words that already fill the list, and not worth running
    // for words that are already stale.
    if !plenty && !newer_pending() {
        if let Some(step) = query::joined_step(&req.words) {
            if let Ok(rows) = index.query(&step.sql, step.rows) {
                write_rows(out, req.id, rows)?;
            }
        }
    }
    out.write_all(proto::encode_end(req.id, started.elapsed().as_millis()).as_bytes())?;
    out.flush()
}

/// `moku.exe --file-search`: the helper's whole life. Exit code 0.
pub fn main() -> i32 {
    let _com = crate::helper::icon::Com::init();
    let latest: Arc<Latest<Request>> = Arc::new(Latest::default());
    {
        let latest = latest.clone();
        let spawned = std::thread::Builder::new().name("file-search-stdin".into()).spawn(move || {
            for line in std::io::stdin().lock().lines() {
                match line {
                    Ok(l) => {
                        if let Some(r) = proto::parse_request(&l) {
                            latest.put(r);
                        }
                    }
                    Err(_) => break,
                }
            }
            latest.close();
        });
        if spawned.is_err() {
            return 1;
        }
    }
    let mut index = Windows { session: None };
    let stdout = std::io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    while let Some(req) = latest.take() {
        if serve(&req, &mut index, || latest.has_pending(), &mut out).is_err() {
            break;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// An index that answers from a script and remembers what it was asked.
    struct Fake {
        /// The SQL of each query, in order.
        asked: RefCell<Vec<String>>,
        answers: Vec<Result<Vec<Raw>, String>>,
    }

    impl Index for Fake {
        fn query(&mut self, sql: &str, _rows: usize) -> Result<Vec<Raw>, String> {
            let n = self.asked.borrow().len();
            self.asked.borrow_mut().push(sql.to_string());
            self.answers.get(n).cloned().unwrap_or(Ok(vec![]))
        }
    }

    fn raw(name: &str, kind: &str) -> Raw {
        Raw { url: format!("file:C:/docs/{name}"), kind: kind.into(), modified: 1_700_000_000 }
    }

    fn lines(out: &[u8]) -> Vec<String> {
        String::from_utf8(out.to_vec()).unwrap().lines().map(str::to_string).collect()
    }

    fn request(words: &str) -> Request {
        Request { id: 5, words: words.into() }
    }

    #[test]
    fn a_request_gets_the_quick_pass_then_the_hyphen_pass_then_the_end() {
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Ok(vec![raw("report.pdf", ".pdf")]), Ok(vec![raw("Reports", "Directory")]), Ok(vec![raw("my-report.docx", ".docx")])] };
        let mut out = vec![];
        serve(&request("report"), &mut idx, || false, &mut out).unwrap();
        let l = lines(&out);
        assert_eq!(l.len(), 5, "{l:?}");
        assert!(l[0].starts_with("R\t5\t.pdf\t1700000000\tfile:C:/docs/report.pdf"));
        assert!(l[1].starts_with("R\t5\tDirectory\t"));
        assert_eq!(l[2], "P\t5", "the quick pass is announced before the slow one starts");
        assert!(l[3].contains("my-report.docx"));
        assert!(l[4].starts_with("E\t5\t"), "{l:?}");
        assert_eq!(idx.asked.borrow().len(), 3, "files, folders, hyphen pass");
        assert!(idx.asked.borrow()[2].contains("LIKE '%-report%'"));
    }

    #[test]
    fn a_request_that_a_newer_one_replaced_skips_the_slow_pass() {
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![] };
        let mut out = vec![];
        serve(&request("report"), &mut idx, || true, &mut out).unwrap();
        assert_eq!(idx.asked.borrow().len(), 2, "no hyphen pass for words nobody waits for");
        let l = lines(&out);
        assert_eq!(l.iter().map(|s| s.chars().next().unwrap()).collect::<String>(), "PE");
    }

    #[test]
    fn words_that_already_fill_the_list_skip_the_slow_pass() {
        let many: Vec<Raw> = (0..query::FAST_ROWS).map(|i| raw(&format!("report {i}.txt"), ".txt")).collect();
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Ok(many)] };
        let mut out = vec![];
        serve(&request("report"), &mut idx, || false, &mut out).unwrap();
        assert_eq!(idx.asked.borrow().len(), 2, "48 names start with the word: no hunt for hyphens");
        let l = lines(&out);
        assert!(l.iter().any(|s| s.starts_with("P\t")) && l.last().unwrap().starts_with("E\t5"));
        // One row short of the quota: the pass runs.
        let some: Vec<Raw> = (0..query::FAST_ROWS - 1).map(|i| raw(&format!("report {i}.txt"), ".txt")).collect();
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Ok(some)] };
        serve(&request("report"), &mut idx, || false, &mut vec![]).unwrap();
        assert_eq!(idx.asked.borrow().len(), 3);
    }

    #[test]
    fn short_words_only_get_the_quick_pass() {
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![] };
        let mut out = vec![];
        serve(&request("re"), &mut idx, || false, &mut out).unwrap();
        assert_eq!(idx.asked.borrow().len(), 2, "the substring scan is for words of three letters or more");
    }

    #[test]
    fn nothing_searchable_is_answered_without_asking_the_index() {
        for words in ["", "r", "%", "--", "x y"] {
            let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![] };
            let mut out = vec![];
            serve(&request(words), &mut idx, || false, &mut out).unwrap();
            assert_eq!(lines(&out), ["E\t5\t0"], "{words:?}");
            assert!(idx.asked.borrow().is_empty(), "{words:?}");
        }
    }

    #[test]
    fn an_unreachable_index_is_reported_once_and_ends_the_request() {
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Err("search provider: class not registered".into())] };
        let mut out = vec![];
        serve(&request("report"), &mut idx, || false, &mut out).unwrap();
        assert_eq!(lines(&out), ["X\t5\tsearch provider: class not registered"]);
        assert_eq!(idx.asked.borrow().len(), 1, "no further queries after a failure");
    }

    #[test]
    fn a_failing_hyphen_pass_does_not_lose_the_quick_rows() {
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Ok(vec![raw("report.pdf", ".pdf")]), Ok(vec![]), Err("timeout".into())] };
        let mut out = vec![];
        serve(&request("report"), &mut idx, || false, &mut out).unwrap();
        let l = lines(&out);
        assert!(l[0].starts_with('R') && l.iter().any(|s| s.starts_with("P\t")) && l.last().unwrap().starts_with("E\t5"), "{l:?}");
        assert!(!l.iter().any(|s| s.starts_with('X')));
    }

    #[test]
    fn a_closed_stdout_ends_the_helper() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Ok(vec![raw("report.pdf", ".pdf")])] };
        let r = serve(&request("report"), &mut idx, || false, &mut Broken);
        assert!(r.is_err(), "the main loop stops on this");
    }

    #[test]
    fn the_rows_travel_back_through_the_assembler() {
        let mut idx = Fake { asked: RefCell::new(vec![]), answers: vec![Ok(vec![raw("report.pdf", ".pdf")]), Ok(vec![]), Ok(vec![raw("a-report.txt", ".txt")])] };
        let mut out = vec![];
        serve(&request("report"), &mut idx, || false, &mut out).unwrap();
        let mut asm = proto::Assembler::default();
        let replies: Vec<_> = lines(&out).iter().filter_map(|l| asm.feed(l)).collect();
        assert_eq!(replies.len(), 2, "the quick pass, then the final reply");
        assert_eq!((replies[0].last, replies[0].rows.len()), (false, 1));
        assert_eq!((replies[1].last, replies[1].rows.len()), (true, 2));
    }
}
