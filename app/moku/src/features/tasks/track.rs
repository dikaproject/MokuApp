//! Which task runs and how much time went into it. Pure: no `App`, no clock of its own (every method
//! takes `now`, Unix seconds), so the rules are unit-tested.
//!
//! One task runs at a time. [`Tracker`] holds the running one as a [`Run`]; starting another, or
//! stopping, hands the closed [`Run`] back so the caller can put it in the log (`session.end` is its
//! `seen`). The sums ([`spent`], [`day_total`]) are the closed sessions plus the running one, and are
//! worked out from Unix seconds only.

use chrono::NaiveDate;

pub use super::log::Run;
use super::log::{self, Session};

/// The running task, if any.
#[derive(Debug, Default)]
pub struct Tracker {
    run: Option<Run>,
}

impl Tracker {
    /// Start `task` now. A different task that was running is closed first and returned (its `seen`
    /// is `now`). Starting the task that already runs changes nothing.
    pub fn start(&mut self, task: u64, now: i64) -> Option<Run> {
        if self.running() == Some(task) {
            return None;
        }
        let closed = self.stop(now);
        self.run = Some(Run { task, start: now, seen: now });
        closed
    }

    /// Close the running task at `now` and return it (`seen` is `now`, never before its start).
    pub fn stop(&mut self, now: i64) -> Option<Run> {
        let mut run = self.run.take()?;
        run.seen = now.max(run.start);
        Some(run)
    }

    /// Carry on with a run that was closed (idle: "Tetap hitung"): the same start, so the log gets one
    /// session through the gap.
    pub fn resume(&mut self, run: Run, now: i64) {
        self.run = Some(Run { seen: now.max(run.start), ..run });
    }

    /// The user was working at `now` (the minute checkpoint).
    pub fn touch(&mut self, now: i64) {
        if let Some(r) = &mut self.run {
            r.seen = r.seen.max(now);
        }
    }

    pub fn running(&self) -> Option<u64> {
        self.run.map(|r| r.task)
    }

    pub fn run(&self) -> Option<&Run> {
        self.run.as_ref()
    }

    /// Seconds the running session has lasted (0 when nothing runs).
    pub fn elapsed(&self, now: i64) -> i64 {
        self.run.map_or(0, |r| (now - r.start).max(0))
    }
}

/// Seconds spent on `task`: its closed sessions, plus the running session when it is the one.
pub fn spent(task: u64, sessions: &[Session], run: Option<&Run>, now: i64) -> i64 {
    let closed: i64 = sessions.iter().filter(|s| s.task == task).map(Session::secs).sum();
    closed + run.filter(|r| r.task == task).map_or(0, |r| (now - r.start).max(0))
}

/// Seconds worked on local day `day`, over all tasks: the sessions and the running one, each clipped
/// to the day.
pub fn day_total(sessions: &[Session], run: Option<&Run>, day: NaiveDate, now: i64) -> i64 {
    let lo = log::local_midnight(day).unwrap_or(i64::MIN);
    let hi = day.succ_opt().and_then(log::local_midnight).unwrap_or(i64::MAX);
    let clip = |from: i64, to: i64| (to.min(hi) - from.max(lo)).max(0);
    sessions.iter().map(|s| clip(s.start, s.end)).sum::<i64>() + run.map_or(0, |r| clip(r.start, now))
}

/// What a checkpoint left by a crash, a power cut or an update closes: the session from its start to
/// its `seen` (cut at local midnights), not restarted. Nothing when it has no length, or when the log
/// already has a session of that task over it (the island died between writing the session and
/// removing the checkpoint), so no time is counted twice.
pub fn recover(run: &Run, title: &str, client: Option<&str>, logged: &[Session]) -> Vec<Session> {
    if run.seen <= run.start || logged.iter().any(|s| s.task == run.task && s.start < run.seen && s.end > run.start) {
        return vec![];
    }
    log::split_local_midnight(run.task, title, client, run.start, run.seen)
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone};

    use super::*;

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        Local.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap().timestamp()
    }

    fn session(task: u64, start: i64, end: i64) -> Session {
        Session { task, title: format!("Task {task}"), client: None, start, end }
    }

    #[test]
    fn start_closes_previous() {
        let mut t = Tracker::default();
        assert_eq!(t.running(), None);
        assert_eq!(t.start(1, 100), None, "nothing was running");
        assert_eq!(t.running(), Some(1));
        assert_eq!(t.start(2, 160), Some(Run { task: 1, start: 100, seen: 160 }));
        assert_eq!((t.running(), t.elapsed(200)), (Some(2), 40));
        // The task that runs is not restarted.
        assert_eq!(t.start(2, 500), None);
        assert_eq!(t.elapsed(220), 60);
        // Stop closes at `now`, once.
        assert_eq!(t.stop(300), Some(Run { task: 2, start: 160, seen: 300 }));
        assert_eq!((t.running(), t.elapsed(400)), (None, 0));
        assert_eq!(t.stop(310), None);
        // A clock that went back never closes a session before it began.
        t.start(3, 1000);
        assert_eq!(t.stop(900), Some(Run { task: 3, start: 1000, seen: 1000 }));
    }

    #[test]
    fn resume_continues_the_same_session_and_touch_moves_seen() {
        let mut t = Tracker::default();
        t.start(1, 100);
        t.touch(160);
        t.touch(130); // never backwards
        assert_eq!(t.run().map(|r| r.seen), Some(160));
        // Idle: closed at the moment input stopped, then kept: the same start.
        let closed = t.stop(220).unwrap();
        assert_eq!(t.running(), None);
        t.resume(closed, 900);
        assert_eq!(t.run(), Some(&Run { task: 1, start: 100, seen: 900 }));
        assert_eq!(t.elapsed(950), 850);
    }

    #[test]
    fn spent_includes_running() {
        let sessions = [session(1, 100, 400), session(2, 500, 560), session(1, 1000, 1060)];
        assert_eq!(spent(1, &sessions, None, 5000), 360);
        assert_eq!(spent(2, &sessions, None, 5000), 60);
        assert_eq!(spent(3, &sessions, None, 5000), 0);
        let run = Run { task: 1, start: 2000, seen: 2000 };
        assert_eq!(spent(1, &sessions, Some(&run), 2300), 360 + 300, "the running session counts, up to now");
        assert_eq!(spent(2, &sessions, Some(&run), 2300), 60, "...for its own task only");
        assert_eq!(spent(1, &sessions, Some(&run), 1500), 360, "a clock that went back adds nothing");
    }

    #[test]
    fn recover_closes_at_seen() {
        let t = at(2026, 11, 25, 10, 0, 0);
        let run = Run { task: 4, start: t, seen: t + 600 };
        let got = recover(&run, "Revisi landing page", Some("Studio Rana"), &[]);
        assert_eq!(got, vec![Session { task: 4, title: "Revisi landing page".into(), client: Some("Studio Rana".into()), start: t, end: t + 600 }]);
        // A leftover that never had a minute of work, or one the log already has, adds nothing.
        assert!(recover(&Run { task: 4, start: t, seen: t }, "x", None, &[]).is_empty());
        assert!(recover(&run, "x", None, &[session(4, t, t + 700)]).is_empty(), "closed cleanly, the checkpoint was not removed");
        assert!(recover(&run, "x", None, &[session(4, t - 100, t + 100)]).is_empty());
        // Other tasks' sessions, and this task's earlier ones, do not hide it.
        assert_eq!(recover(&run, "x", None, &[session(5, t, t + 700), session(4, t - 900, t)]).len(), 1);
        // A leftover over midnight is cut like any session.
        let late = at(2026, 11, 25, 23, 50, 0);
        let got = recover(&Run { task: 4, start: late, seen: late + 1200 }, "x", None, &[]);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].end, at(2026, 11, 25, 23, 59, 59));
        assert_eq!(got[1].start, at(2026, 11, 26, 0, 0, 0));
    }

    #[test]
    fn day_total_clips_to_day() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let (lo, hi) = (at(2026, 11, 25, 0, 0, 0), at(2026, 11, 26, 0, 0, 0));
        let sessions = [
            session(1, lo - 3600, lo + 1800),        // began yesterday evening: 30 min today
            session(2, lo + 9 * 3600, lo + 10 * 3600), // all of it: 1 h
            session(3, hi - 600, hi + 3600),         // runs on into tomorrow: 10 min today
            session(4, lo - 7200, lo - 3600),        // yesterday only
            session(5, hi, hi + 60),                 // tomorrow only
        ];
        assert_eq!(day_total(&sessions, None, day, hi + 10_000), 1800 + 3600 + 600);
        // The running session is clipped too, and counts up to now.
        let run = Run { task: 6, start: lo + 12 * 3600, seen: lo + 12 * 3600 };
        assert_eq!(day_total(&sessions, Some(&run), day, lo + 12 * 3600 + 900), 1800 + 3600 + 600 + 900);
        assert_eq!(day_total(&sessions, Some(&run), day, hi + 5 * 3600), 1800 + 3600 + 600 + 12 * 3600, "one that began today and runs past midnight");
        assert_eq!(day_total(&[], None, day, hi), 0);
    }
}
