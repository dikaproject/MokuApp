//! What the island remembers about asking the helper for icons (`moku.exe --icons`), so that a
//! path the shell has no icon for, or a helper that failed, does not cost another process the next
//! time somebody looks. Pure bookkeeping with the clock passed in: no process, no file.
//!
//! Every helper run is a process start (the shell's image factory, thumbnail handlers and the
//! extensions behind them load in it), so the rules are about asking *less*:
//!
//! * a path the helper ran for and brought nothing back for has no icon: it is not asked for again
//!   ([`NO_ICON_TTL`] is only there so that a path whose file appeared later is tried once more
//!   some day);
//! * a helper that failed (could not start, was killed after its time limit, wrote nothing usable)
//!   is not started again for a while, and the wait doubles with every failure in a row
//!   ([`FIRST_HOLD`] up to [`MAX_HOLD`]); the paths it was asked about stay *unknown*, not "no icon";
//! * two runs are at least [`MIN_GAP`] apart, so apps that show up one after another are asked
//!   for in one run instead of one process each;
//! * a run carries at most [`MAX_ICON_PATHS`] paths (what the helper reads); the rest wait for the
//!   next look.
//!
//! The mixer (`features/control/mixer/wasapi.rs`) keeps one of these for the whole session, so what
//! it learned survives letting go of Core Audio when the Kontrol tab has been hidden for a while.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::MAX_ICON_PATHS;

/// A path the shell had no icon for is believed for this long.
pub const NO_ICON_TTL: Duration = Duration::from_secs(6 * 3600);
/// At least this long between the start of one helper run and the next.
pub const MIN_GAP: Duration = Duration::from_secs(10);
/// How long no helper is started after the first failure; twice that after the second, and so on.
pub const FIRST_HOLD: Duration = Duration::from_secs(30);
/// The longest hold after failures.
pub const MAX_HOLD: Duration = Duration::from_secs(30 * 60);
/// At most this many "no icon" paths are remembered (a few KB), so a long session with thousands of
/// different executables cannot grow it without limit.
const MAX_REMEMBERED: usize = 512;

/// What [`Asked::plan`] decided about the paths somebody wants icons for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Start the helper for these now (nothing is started when this is empty).
    pub ask: Vec<String>,
    /// Already known to have no icon: nothing to ask, the caller treats them as "no icon".
    pub missing: Vec<String>,
    // Everything else wanted is not named: it waits for a later look (a hold after a failure, the
    // gap between runs, or more paths than one run carries).
}

#[derive(Debug, Default)]
pub struct Asked {
    /// Paths the helper brought no icon for, and when that was found out.
    none: HashMap<String, Instant>,
    /// Helper runs in a row that failed.
    failures: u32,
    /// No helper before this moment (after a failure).
    hold_until: Option<Instant>,
    /// When the last run was started.
    last_run: Option<Instant>,
}

/// The wait after `failures` failures in a row: 30 s, 1 min, 2 min ... at most 30 min.
pub fn hold_after(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    FIRST_HOLD.saturating_mul(1u32 << (failures - 1).min(16)).min(MAX_HOLD)
}

impl Asked {
    /// Of the `wanted` paths (compared as given: the caller normalises case), which to ask the
    /// helper for at `now`, and which are already known to have no icon. Order is kept, repeats
    /// are dropped.
    pub fn plan(&self, wanted: &[String], now: Instant) -> Plan {
        let mut plan = Plan::default();
        let may_run = self.hold_until.is_none_or(|t| now >= t) && self.last_run.is_none_or(|t| now.saturating_duration_since(t) >= MIN_GAP);
        for path in wanted {
            if plan.ask.contains(path) || plan.missing.contains(path) {
                continue;
            }
            if self.none.get(path).is_some_and(|at| now.saturating_duration_since(*at) < NO_ICON_TTL) {
                plan.missing.push(path.clone());
            } else if may_run && plan.ask.len() < MAX_ICON_PATHS {
                plan.ask.push(path.clone());
            }
        }
        plan
    }

    /// The helper was started at `now` for `asked`. `got` are the paths it brought an icon back
    /// for; `None` means the run failed (then nothing is learned about the paths).
    pub fn record(&mut self, asked: &[String], got: Option<&[String]>, now: Instant) {
        self.last_run = Some(now);
        let Some(got) = got else {
            self.failures = self.failures.saturating_add(1);
            self.hold_until = Some(now + hold_after(self.failures));
            return;
        };
        self.failures = 0;
        self.hold_until = None;
        if self.none.len() + asked.len() > MAX_REMEMBERED {
            // Forget what has expired; when that is not enough, start over.
            self.none.retain(|_, at| now.saturating_duration_since(*at) < NO_ICON_TTL);
            if self.none.len() + asked.len() > MAX_REMEMBERED {
                self.none.clear();
            }
        }
        for path in asked.iter().filter(|p| !got.contains(p)) {
            self.none.insert(path.clone(), now);
        }
    }

    /// Paths remembered as having no icon (the tests look at it).
    #[cfg(test)]
    pub fn remembered(&self) -> usize {
        self.none.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// A clock the test moves by hand.
    struct Clock(Instant);
    impl Clock {
        fn new() -> Clock {
            Clock(Instant::now())
        }
        fn at(&self, secs: u64) -> Instant {
            self.0 + Duration::from_secs(secs)
        }
    }

    #[test]
    fn a_new_path_is_asked_for_at_once() {
        let c = Clock::new();
        let plan = Asked::default().plan(&paths(&["c:\\a.exe", "c:\\b.exe"]), c.at(0));
        assert_eq!(plan, Plan { ask: paths(&["c:\\a.exe", "c:\\b.exe"]), missing: vec![] });
    }

    /// The case the mixer's refresh every 2 s must never turn into a process every 2 s: the shell
    /// has no icon for this executable, the helper said so once, and that is the end of it.
    #[test]
    fn a_path_the_shell_has_no_icon_for_is_never_asked_for_again() {
        let c = Clock::new();
        let mut a = Asked::default();
        let wanted = paths(&["c:\\plain.exe", "c:\\pretty.exe"]);
        let first = a.plan(&wanted, c.at(0));
        assert_eq!(first.ask, wanted);
        a.record(&first.ask, Some(&paths(&["c:\\pretty.exe"])), c.at(0));
        for s in [2, 4, 12, 60, 600, 3600] {
            let plan = a.plan(&paths(&["c:\\plain.exe"]), c.at(s));
            assert_eq!(plan, Plan { ask: vec![], missing: paths(&["c:\\plain.exe"]) }, "after {s} s");
        }
        // The one with an icon is the caller's to hold; if it is wanted again it is asked again.
        assert_eq!(a.plan(&paths(&["c:\\pretty.exe"]), c.at(20)).ask, paths(&["c:\\pretty.exe"]));
    }

    #[test]
    fn no_icon_is_believed_for_six_hours_and_then_tried_once_more() {
        let c = Clock::new();
        let mut a = Asked::default();
        a.record(&paths(&["c:\\plain.exe"]), Some(&[]), c.at(0));
        let late = NO_ICON_TTL.as_secs();
        assert_eq!(a.plan(&paths(&["c:\\plain.exe"]), c.at(late - 1)).missing, paths(&["c:\\plain.exe"]));
        let plan = a.plan(&paths(&["c:\\plain.exe"]), c.at(late));
        assert_eq!(plan, Plan { ask: paths(&["c:\\plain.exe"]), missing: vec![] });
    }

    #[test]
    fn a_failed_helper_is_not_started_again_for_a_while_and_the_wait_doubles() {
        let c = Clock::new();
        let mut a = Asked::default();
        let wanted = paths(&["c:\\a.exe"]);
        a.record(&wanted, None, c.at(0)); // first failure: 30 s
        assert!(a.plan(&wanted, c.at(29)).ask.is_empty());
        assert_eq!(a.plan(&wanted, c.at(30)).ask, wanted);
        a.record(&wanted, None, c.at(30)); // second: 60 s
        assert!(a.plan(&wanted, c.at(89)).ask.is_empty());
        assert_eq!(a.plan(&wanted, c.at(90)).ask, wanted);
        a.record(&wanted, None, c.at(90)); // third: 120 s
        assert!(a.plan(&wanted, c.at(209)).ask.is_empty());
        assert_eq!(a.plan(&wanted, c.at(210)).ask, wanted);
    }

    /// A helper that failed says nothing about the paths: they are neither "no icon" nor asked for
    /// again before the hold is over.
    #[test]
    fn a_failure_does_not_turn_the_paths_into_no_icon() {
        let c = Clock::new();
        let mut a = Asked::default();
        let wanted = paths(&["c:\\a.exe"]);
        a.record(&wanted, None, c.at(0));
        assert_eq!(a.remembered(), 0);
        let during = a.plan(&wanted, c.at(5));
        assert_eq!(during, Plan::default(), "held back, not 'missing'");
    }

    #[test]
    fn the_hold_stops_growing_at_half_an_hour() {
        assert_eq!(hold_after(0), Duration::ZERO);
        assert_eq!(hold_after(1), Duration::from_secs(30));
        assert_eq!(hold_after(2), Duration::from_secs(60));
        assert_eq!(hold_after(6), Duration::from_secs(960));
        assert_eq!(hold_after(7), MAX_HOLD);
        assert_eq!(hold_after(40), MAX_HOLD);
        assert_eq!(hold_after(u32::MAX), MAX_HOLD, "no overflow however long it keeps failing");
    }

    #[test]
    fn a_success_ends_the_failure_streak() {
        let c = Clock::new();
        let mut a = Asked::default();
        let wanted = paths(&["c:\\a.exe"]);
        a.record(&wanted, None, c.at(0));
        a.record(&wanted, None, c.at(30));
        a.record(&wanted, Some(&wanted), c.at(90));
        a.record(&wanted, None, c.at(200)); // the streak starts over at 30 s, not 240 s
        assert!(a.plan(&wanted, c.at(229)).ask.is_empty());
        assert_eq!(a.plan(&wanted, c.at(230)).ask, wanted);
    }

    /// Apps that show up a few seconds apart are one run, not one process each.
    #[test]
    fn runs_are_spaced_and_the_paths_that_had_to_wait_go_in_the_next_one() {
        let c = Clock::new();
        let mut a = Asked::default();
        let first = a.plan(&paths(&["c:\\a.exe"]), c.at(0));
        a.record(&first.ask, Some(&paths(&["c:\\a.exe"])), c.at(0));
        let second_wanted = paths(&["c:\\a.exe", "c:\\new1.exe"]);
        assert!(a.plan(&second_wanted, c.at(3)).ask.is_empty(), "3 s after the last run: wait");
        let third_wanted = paths(&["c:\\a.exe", "c:\\new1.exe", "c:\\new2.exe"]);
        assert!(a.plan(&third_wanted, c.at(9)).ask.is_empty());
        let plan = a.plan(&third_wanted, c.at(MIN_GAP.as_secs()));
        assert_eq!(plan.ask, third_wanted, "everything that came up meanwhile in one run");
    }

    #[test]
    fn a_run_carries_at_most_what_the_helper_reads_and_repeats_collapse() {
        let c = Clock::new();
        let many: Vec<String> = (0..MAX_ICON_PATHS + 20).map(|i| format!("c:\\app{i}.exe")).collect();
        let plan = Asked::default().plan(&many, c.at(0));
        assert_eq!(plan.ask.len(), MAX_ICON_PATHS);
        assert_eq!(plan.ask, many[..MAX_ICON_PATHS]);
        let twice = paths(&["c:\\a.exe", "c:\\b.exe", "c:\\a.exe"]);
        assert_eq!(Asked::default().plan(&twice, c.at(0)).ask, paths(&["c:\\a.exe", "c:\\b.exe"]));
    }

    #[test]
    fn what_is_remembered_has_a_limit() {
        let c = Clock::new();
        let mut a = Asked::default();
        for round in 0..40u64 {
            let asked: Vec<String> = (0..MAX_ICON_PATHS).map(|i| format!("c:\\r{round}-{i}.exe")).collect();
            a.record(&asked, Some(&[]), c.at(round * 20));
            assert!(a.remembered() <= MAX_REMEMBERED, "round {round}: {}", a.remembered());
        }
        // Still working after having started over.
        let recent = a.plan(&paths(&["c:\\r39-0.exe"]), c.at(39 * 20 + 20));
        assert_eq!(recent.missing, paths(&["c:\\r39-0.exe"]));
    }
}
