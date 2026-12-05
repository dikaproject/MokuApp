//! The island's side of the file search: starting the helper (`moku.exe --file-search`), sending
//! it the words to look for, and reading its rows back, all on worker threads: the UI thread
//! only ever drops a message into a channel and later receives a posted closure.
//!
//! * One *session* = one helper process, started by the first request of a launcher use and
//!   ended when the session is dropped (the launcher drops it a little after it closes). Dropping
//!   it closes the helper's stdin, which ends the helper; a helper that does not answer within
//!   [`QUERY_LIMIT`] is killed (a hung index must not leave a process behind or a row waiting).
//! * The island never loads the search stack: the helper process does, and its memory goes away
//!   with it.
//! * Nothing here logs a query or a path.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use super::proto::{self, Assembler, Reply};
use crate::app::Ui;

/// A request that the helper has not started answering after this long means a hung index.
pub const QUERY_LIMIT: Duration = Duration::from_secs(4);
const POLL: Duration = Duration::from_millis(100);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

struct Ask {
    id: u64,
    words: String,
}

/// A running (or starting) helper. Dropping it lets the helper go.
pub struct Session {
    tx: Sender<Ask>,
}

impl Session {
    /// Start the worker thread, which starts the helper process. `None` if no thread could be started.
    pub fn start() -> Option<Session> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("launcher-files".into()).spawn(move || worker(rx)).ok()?;
        Some(Session { tx })
    }

    /// Send a request. False when the worker is gone (the helper died or was killed): start a new session.
    pub fn ask(&self, id: u64, words: String) -> bool {
        self.tx.send(Ask { id, words }).is_ok()
    }
}

/// What the worker keeps an eye on: a request that is out and has had no sign of life.
#[derive(Debug, Default)]
struct Watch {
    sent: Option<(u64, Instant)>,
}

impl Watch {
    fn asked(&mut self, id: u64, now: Instant) {
        self.sent = Some((id, now));
    }

    /// The helper has answered (at least partly) request `seen` or a later one.
    fn progress(&mut self, seen: u64) {
        if self.sent.is_some_and(|(id, _)| id <= seen) {
            self.sent = None;
        }
    }

    /// The id of a request that has waited longer than `limit` for any sign of life.
    fn hung(&self, now: Instant, limit: Duration) -> Option<u64> {
        self.sent.filter(|(_, at)| now.duration_since(*at) > limit).map(|(id, _)| id)
    }
}

fn spawn_helper() -> std::io::Result<Child> {
    Command::new(std::env::current_exe()?)
        .arg(crate::helper::FILE_SEARCH_FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .spawn()
}

fn failed(id: u64, why: &str) {
    let reply = Reply { id, rows: vec![], last: true, ms: 0, failure: Some(why.to_string()) };
    Ui::post(move |app| super::on_reply(app, reply));
}

/// Answer every request that is still in the channel with a failure: the worker is going away
/// and nobody else would answer them.
fn refuse_all(rx: &Receiver<Ask>, why: &str) {
    while let Ok(ask) = rx.try_recv() {
        failed(ask.id, why);
    }
}

/// The worker thread: owns the helper process, writes its requests, watches it.
fn worker(rx: Receiver<Ask>) {
    let mut child = match spawn_helper() {
        Ok(c) => c,
        Err(_) => {
            // The first request may already be on its way: answer it, so nothing waits for ever.
            if let Ok(ask) = rx.recv_timeout(Duration::from_millis(500)) {
                failed(ask.id, "the helper could not be started");
            }
            return;
        }
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        refuse_all(&rx, "the helper has no pipes");
        return;
    };
    // The highest request id the helper has said anything about.
    let seen = Arc::new(AtomicU64::new(0));
    {
        let seen = seen.clone();
        let _ = std::thread::Builder::new().name("launcher-files-read".into()).spawn(move || {
            let mut asm = Assembler::default();
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(reply) = asm.feed(&line) {
                    seen.fetch_max(reply.id, Ordering::SeqCst);
                    Ui::post(move |app| super::on_reply(app, reply));
                }
            }
        });
    }
    let mut watch = Watch::default();
    let mut last_id = 0;
    loop {
        match rx.recv_timeout(POLL) {
            Ok(ask) => {
                last_id = ask.id;
                if stdin.write_all(proto::encode_request(ask.id, &ask.words).as_bytes()).and_then(|_| stdin.flush()).is_err() {
                    failed(ask.id, "the helper closed its input");
                    break;
                }
                watch.asked(ask.id, Instant::now());
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The session was dropped: the launcher let the helper go.
            Err(RecvTimeoutError::Disconnected) => break,
        }
        watch.progress(seen.load(Ordering::SeqCst));
        if let Some(id) = watch.hung(Instant::now(), QUERY_LIMIT) {
            failed(id, "the index did not answer in time");
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            if watch.sent.is_some() {
                failed(last_id, "the helper ended");
            }
            refuse_all(&rx, "the helper ended");
            return;
        }
    }
    refuse_all(&rx, "the helper was stopped");
    // Closing the pipe ends a healthy helper at once; one that is stuck is killed.
    drop(stdin);
    let end = Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_without_any_sign_of_life_is_declared_hung_after_the_limit() {
        let t0 = Instant::now();
        let mut w = Watch::default();
        assert_eq!(w.hung(t0, QUERY_LIMIT), None, "nothing asked, nothing hung");
        w.asked(3, t0);
        assert_eq!(w.hung(t0 + Duration::from_secs(1), QUERY_LIMIT), None);
        assert_eq!(w.hung(t0 + QUERY_LIMIT + Duration::from_millis(1), QUERY_LIMIT), Some(3));
    }

    #[test]
    fn an_answer_to_the_request_or_a_later_one_ends_the_wait() {
        let t0 = Instant::now();
        let mut w = Watch::default();
        w.asked(3, t0);
        w.progress(2);
        assert!(w.sent.is_some(), "an answer to an older request says nothing about this one");
        w.progress(3);
        assert_eq!(w.hung(t0 + Duration::from_secs(60), QUERY_LIMIT), None);
        // A newer request replaces the watched one: the clock restarts.
        w.asked(4, t0 + Duration::from_secs(2));
        assert_eq!(w.hung(t0 + Duration::from_secs(5), QUERY_LIMIT), None, "only 3 s since request 4");
        w.progress(9);
        assert!(w.sent.is_none(), "a later id covers an earlier one (the helper skips superseded requests)");
    }
}
