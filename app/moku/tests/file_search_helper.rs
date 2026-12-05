//! The file-search helper of the launcher (`moku.exe --file-search`) as a real process: it answers
//! requests over its pipes, never starts an island (no window, no single-instance mutex), and ends
//! when the island closes its stdin.
//!
//! The tests that need the Windows Search index of the machine are `#[ignore]`d (run them with
//! `cargo test -- --ignored`); they print counts and timings, never a name or a path.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

struct Helper {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

fn start() -> Helper {
    let mut child = Command::new(env!("CARGO_BIN_EXE_moku")).arg("--file-search").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("start moku.exe --file-search");
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("stdout");
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    Helper { child, stdin, lines }
}

impl Helper {
    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin.write_all(line.as_bytes()).expect("write a request");
        stdin.flush().expect("flush");
    }

    /// Lines up to and including the first one that starts with `last` (the reply's end).
    fn reply_until(&self, last: &str, limit: Duration) -> Vec<String> {
        let end = Instant::now() + limit;
        let mut got = vec![];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) => {
                    let done = l.starts_with(last);
                    got.push(l);
                    if done {
                        return got;
                    }
                }
                Err(_) => panic!("the helper did not answer within {limit:?}; got {} lines", got.len()),
            }
        }
    }

    /// Close the pipe and wait for the helper to end: its exit code.
    fn close(mut self, limit: Duration) -> Option<i32> {
        drop(self.stdin.take());
        let end = Instant::now() + limit;
        loop {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st.code();
            }
            if Instant::now() > end {
                let _ = self.child.kill();
                panic!("the helper did not end within {limit:?} of its stdin closing");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn words_that_are_too_short_get_an_empty_answer_and_closing_the_pipe_ends_the_helper() {
    let mut h = start();
    h.send("Q\t1\tr\n");
    assert_eq!(h.reply_until("E\t1", Duration::from_secs(10)), ["E\t1\t0"], "nothing to look for: an end, no rows, and the index is not touched");
    // Junk lines are skipped; the next real request is still served.
    h.send("hello\n\nQ\tx\ty\n");
    h.send("Q\t2\t%\n");
    assert_eq!(h.reply_until("E\t2", Duration::from_secs(10)), ["E\t2\t0"]);
    assert_eq!(h.close(Duration::from_secs(10)), Some(0), "stdin closed: a clean exit");
}

#[test]
fn a_helper_whose_island_died_does_not_linger() {
    // The island going away closes the pipe: the same as `close`, with no request ever sent.
    let h = start();
    assert_eq!(h.close(Duration::from_secs(10)), Some(0));
}

#[test]
#[ignore = "queries the real Windows Search index of this PC"]
fn the_helper_answers_a_real_query_with_rows_a_quick_pass_and_an_end() {
    let mut h = start();
    let t = Instant::now();
    h.send("Q\t7\tdoc\n");
    let got = h.reply_until("E\t7", Duration::from_secs(20));
    let rows = got.iter().filter(|l| l.starts_with("R\t7\t")).count();
    let quick = got.iter().position(|l| l.starts_with("P\t7"));
    println!("first query on a cold helper: {} rows, {} lines, {} ms", rows, got.len(), t.elapsed().as_millis());
    assert!(!got.iter().any(|l| l.starts_with("X\t")), "the index could not be queried");
    assert!(quick.is_some(), "the quick pass is announced");
    for l in got.iter().filter(|l| l.starts_with("R\t7\t")) {
        let f: Vec<&str> = l.split('\t').collect();
        assert_eq!(f.len(), 5, "R <id> <kind> <modified> <url>");
        assert!(f[4].starts_with("file:"), "only files and folders");
    }
    // A second request on the warm connection.
    let t = Instant::now();
    h.send("Q\t8\tlaporan keuangan\n");
    let got = h.reply_until("E\t8", Duration::from_secs(20));
    println!("second query on the warm helper: {} lines, {} ms", got.len(), t.elapsed().as_millis());
    assert_eq!(h.close(Duration::from_secs(10)), Some(0));
}
