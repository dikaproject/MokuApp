//! What happens to the running task, as plain state changes. Every function takes the
//! [`TasksState`] and the clock (`now`, Unix seconds) and returns the [`Effect`]s the island then
//! carries out (`mod.rs`: write a file, arm a timer, redraw). Nothing here touches the `App`, a
//! file, a timer or Windows, so the whole life of a run is unit-tested; the rules it follows are in
//! [`track`], [`idle`] and [`focus`].
//!
//! * A session is closed, and appended to `worklog.jsonl`, on pause, on switching to another task,
//!   on done, when the task is deleted or finished elsewhere, when the machine sleeps or the Windows
//!   session locks, when tracking is switched off and when the island exits. A checkpoint left by a
//!   crash is closed at its `seen` on the next start ([`recover_leftover`]).
//! * Idle: the session is *held*, closed at the moment the input stopped, until the user is back; then
//!   `TasksState.question` asks. "Potong" logs it there and carries on from the moment the input came
//!   back; "Tetap hitung" carries on the same session through the gap. Unanswered for 2 minutes with the
//!   card on screen is "Potong" (the island's timer calls [`idle_answer`], see [`ask_expiry`]); while the
//!   island is hidden (full screen, a pause) nobody can see the question, so it waits. Starting or pausing
//!   meanwhile is "Potong" too.
//! * Sleep and lock close the session at that moment; waking or unlocking asks `Question::Resume`. When
//!   no such message comes (Modern Standby), the first wake-up message, or a tick far later than the last,
//!   closes the run at the last moment it was seen working ([`woke`]): a sleep is never counted as work.
//!
//! The order of the effects is the order that keeps a crash harmless: a session is appended before the
//! checkpoint that covered it is rewritten or removed (`log::Journal` holds the checkpoint back when an
//! append fails). The sums ([`spent`], [`day_total`]) count the part of a run that idle holds.

use chrono::NaiveDate;

use super::focus::{self, FocusAction};
use super::idle::{self, IdleState, IdleStep};
use super::log::{self, Run, Session};
use super::store;
use super::track::{self, Tracker};
use super::{Question, TasksState};
use crate::registry::FocusPhase;

/// The checkpoint is rewritten once this many seconds have passed since the last (the poll comes every 30).
pub(super) const CHECKPOINT_SECS: i64 = 60;
/// A tick (every 30 s) this much later than the one before, or an idle question answered when the chain has
/// been silent this long, means the machine slept or froze without telling us (Modern Standby sends no
/// suspend message to every window).
const AWAY_SECS: i64 = 180;

/// What the island has to do after a change.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// Sessions were closed (they are in `TasksState.sessions` already): append them to `worklog.jsonl`.
    Append(Vec<Session>),
    /// Rewrite the checkpoint `worklog-run.json`.
    WriteRun(Run),
    /// Remove the checkpoint: nothing is running.
    ClearRun,
    /// Something a screen shows changed.
    Redraw,
    /// The list changed: save it and tell the Today tab (`tasks::changed`).
    ListChanged,
    /// A task runs: the 30 s chain (idle poll, checkpoint) must be on.
    Arm,
    /// Nothing runs: no timer.
    Disarm,
    /// An idle question opened: unanswered after 2 minutes it is "Potong".
    AskTimer,
    /// The question is gone: drop that timer.
    CancelAskTimer,
    /// Ask Windows for lock and unlock messages (once; the first task is starting).
    WatchSession,
    /// Start the focus timer (`timer.focus`).
    StartFocusTimer,
}

/// The running side of [`TasksState`]. Nothing here is set while no task runs.
#[derive(Default)]
pub(super) struct Live {
    pub(super) tracker: Tracker,
    /// Who the live run is for: its title and client as last seen in the list, so the session still
    /// gets them when the task was deleted meanwhile.
    label: Option<Label>,
    /// The run closed by idle, waiting for the answer to "Potong / Tetap hitung".
    away: Option<Away>,
    idle: IdleState,
    /// When the checkpoint was last written (Unix seconds).
    last_checkpoint: i64,
    /// When the 30 s chain last ran (Unix seconds; 0 before it ever did): a tick far later than that
    /// means the machine was away without a message.
    last_tick: i64,
    /// The task a sleep or a lock stopped: offered back when the user returns.
    resume: Option<u64>,
}

struct Label {
    task: u64,
    title: String,
    client: Option<String>,
}

/// A run closed by idle at `run.seen` (the moment the input stopped). `back` is when the input came
/// back, once it did (the question is open from then).
struct Away {
    run: Run,
    back: Option<i64>,
}

// ---- helpers ----------------------------------------------------------------------------------

/// The task that is live: running, or held by idle.
fn live_task(st: &TasksState) -> Option<u64> {
    st.live.tracker.running().or(st.live.away.as_ref().map(|a| a.run.task))
}

/// The task whose run idle holds, until its question is answered.
pub(super) fn held_task(st: &TasksState) -> Option<u64> {
    st.live.away.as_ref().map(|a| a.run.task)
}

/// Title and client of an open (not done) task of the list.
fn open_label(st: &TasksState, id: u64) -> Option<(String, Option<String>)> {
    st.todos.iter().find(|t| t.id == id && !t.done).map(|t| (t.text.clone(), t.client.clone()))
}

/// Title and client a session of `task` gets: what the live label says, else the list, else the
/// latest the log has, else an empty title. Never a placeholder: that is words in one language, and the
/// log is a file; the reports say "(tanpa judul)" / "(untitled)" when they show an empty title.
fn label_for(st: &TasksState, task: u64) -> (String, Option<String>) {
    if let Some(l) = st.live.label.as_ref().filter(|l| l.task == task) {
        return (l.title.clone(), l.client.clone());
    }
    if let Some(t) = st.todos.iter().find(|t| t.id == task) {
        return (t.text.clone(), t.client.clone());
    }
    if let Some(s) = st.sessions.iter().rev().find(|s| s.task == task) {
        return (s.title.clone(), s.client.clone());
    }
    (String::new(), None)
}

/// A session that ended: into the sums, and an [`Effect::Append`] to the log (cut at local midnights).
fn log_closed(st: &mut TasksState, run: Run, out: &mut Vec<Effect>) {
    let (title, client) = label_for(st, run.task);
    let parts = log::split_local_midnight(run.task, &title, client.as_deref(), run.start, run.seen);
    log_info!("tasks: closed a session of task {} ({} s)", run.task, run.seen - run.start);
    store_sessions(st, parts, out);
}

fn store_sessions(st: &mut TasksState, parts: Vec<Session>, out: &mut Vec<Effect>) {
    if parts.is_empty() {
        return;
    }
    st.log_max = st.log_max.max(log::max_task(&parts));
    st.sessions.extend(parts.iter().cloned());
    out.push(Effect::Append(parts));
}

/// Checkpoint the live run (the held one while idle: its `seen` is where the input stopped).
fn write_checkpoint(st: &mut TasksState, now: i64, out: &mut Vec<Effect>) {
    let Some(run) = st.live.away.as_ref().map(|a| a.run).or(st.live.tracker.run().copied()) else { return };
    st.live.last_checkpoint = now;
    out.push(Effect::WriteRun(run));
}

/// Nothing is live any more: forget its label and checkpoint, stop the timer.
fn after_close(st: &mut TasksState, out: &mut Vec<Effect>) {
    if live_task(st).is_some() {
        return;
    }
    st.live.label = None;
    out.push(Effect::ClearRun);
    out.push(Effect::Disarm);
}

/// Answer an open idle question "Potong" without resuming anything: the held run is logged where the
/// input stopped. For everything that ends the run some other way (pause, another task, done, sleep, exit).
fn settle_away(st: &mut TasksState, out: &mut Vec<Effect>) {
    let Some(away) = st.live.away.take() else { return };
    st.live.idle = IdleState::Active;
    if matches!(st.question, Some(Question::Idle { .. })) {
        st.question = None;
    }
    out.push(Effect::CancelAskTimer);
    log_closed(st, away.run, out);
    after_close(st, out);
    out.push(Effect::Redraw);
}

/// Close what is live at `now` (a hold at its `since`, the running task at `now`). Returns that task.
fn close(st: &mut TasksState, now: i64, out: &mut Vec<Effect>) -> Option<u64> {
    let task = live_task(st)?;
    settle_away(st, out);
    if let Some(run) = st.live.tracker.stop(now) {
        log_closed(st, run, out);
    }
    after_close(st, out);
    out.push(Effect::Redraw);
    Some(task)
}

// ---- actions ----------------------------------------------------------------------------------

/// ▶ on a task: the task that ran is closed, this one starts. Does nothing when the task is gone or
/// done. (The caller checks that tracking is on.)
pub(super) fn start(st: &mut TasksState, id: u64, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    let Some((title, client)) = open_label(st, id) else { return out };
    settle_away(st, &mut out);
    out.push(Effect::CancelAskTimer);
    st.question = None;
    st.live.resume = None;
    st.live.idle = IdleState::Active;
    // Another task than the linked one: the focus cycle no longer belongs to it.
    if st.focus_link.is_some_and(|l| l != id) {
        st.focus_link = None;
    }
    let already = st.live.tracker.running() == Some(id);
    if let Some(run) = st.live.tracker.start(id, now) {
        log_closed(st, run, &mut out); // with the label of the task that just ended
    }
    st.live.label = Some(Label { task: id, title, client });
    if !already {
        st.live.last_tick = now;
        write_checkpoint(st, now, &mut out);
        out.push(Effect::WatchSession);
        out.push(Effect::Arm);
    }
    out.push(Effect::Redraw);
    out
}

/// ⏸: the session closes; the focus link ends with it.
pub(super) fn pause(st: &mut TasksState, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    close(st, now, &mut out);
    st.focus_link = None;
    out.push(Effect::Redraw);
    out
}

/// ✓ Selesai: the session closes if this task is the live one, and the task is done.
pub(super) fn done(st: &mut TasksState, id: u64, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    if live_task(st) == Some(id) {
        close(st, now, &mut out);
    }
    if st.focus_link == Some(id) {
        st.focus_link = None;
    }
    if st.question == Some(Question::Resume { task: id }) {
        st.question = None;
    }
    if st.live.resume == Some(id) {
        st.live.resume = None;
    }
    if store::set_done(&mut st.todos, id, true, now) {
        out.push(Effect::ListChanged);
    }
    out
}

/// A done task opened again (it does not start by itself).
pub(super) fn undone(st: &mut TasksState, id: u64, now: i64) -> Vec<Effect> {
    if store::set_done(&mut st.todos, id, false, now) { vec![Effect::ListChanged] } else { vec![] }
}

/// "Fokus 25 m": link the focus cycle to the running task and start it. (The caller checks that the
/// timer is on.)
pub(super) fn focus_start(st: &mut TasksState) -> Vec<Effect> {
    let Some(task) = st.live.tracker.running() else { return vec![] };
    st.focus_link = Some(task);
    vec![Effect::StartFocusTimer]
}

/// The focus timer moved on: follow it for the task the focus is linked to ([`focus::next`]).
pub(super) fn focus_event(st: &mut TasksState, phase: FocusPhase, now: i64) -> Vec<Effect> {
    match focus::next(st.focus_link, phase, st.live.tracker.running()) {
        FocusAction::Nothing => vec![],
        FocusAction::Start(id) => {
            let out = start(st, id, now);
            // The task could not start (done or deleted meanwhile): there is nothing to link to.
            if st.live.tracker.running() != Some(id) {
                st.focus_link = None;
            }
            out
        }
        FocusAction::Close => {
            let mut out = vec![];
            close(st, now, &mut out);
            out
        }
        FocusAction::EndLink => {
            st.focus_link = None;
            vec![Effect::Redraw]
        }
    }
}

/// What the 2 minute timer of an open idle question does when it runs out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AskExpiry {
    /// Nobody can see the question (the island is hidden: full screen, a pause, an app of `hide_apps`, a
    /// capture): it is not answered for them. The timer is armed again, and the island coming back starts
    /// the 2 minutes anew.
    Wait,
    /// "Potong".
    Cut,
}

/// The timer ran out; `hidden` is the island being hidden.
pub(super) fn ask_expiry(hidden: bool) -> AskExpiry {
    if hidden { AskExpiry::Wait } else { AskExpiry::Cut }
}

/// Has the 30 s chain not run for [`AWAY_SECS`] (the test [`tick`] makes of a late tick)? Then the machine was
/// away without telling us. `last_tick` is 0 before the chain ever ran.
fn chain_silent(st: &TasksState, now: i64) -> bool {
    st.live.last_tick != 0 && now - st.live.last_tick > AWAY_SECS
}

/// "Potong" (`keep == false`) or "Tetap hitung" (`keep == true`) for the idle question; also what the
/// 2 minute timer does, as "Potong" ([`ask_expiry`]).
pub(super) fn idle_answer(st: &mut TasksState, keep: bool, now: i64) -> Vec<Effect> {
    let mut out = vec![Effect::CancelAskTimer];
    let Some(away) = st.live.away.take() else { return out };
    log_info!("tasks: idle question answered: {}", if keep { "keep" } else { "cut" });
    st.live.idle = IdleState::Active;
    st.question = None;
    // The 30 s chain has been silent for minutes: the machine slept or froze without a message while the
    // question was open. What lies between is not work: cut it and offer the task back. (A question that
    // stays open a long time is not a sleep: while the island is hidden, in a full-screen call or paused, it
    // waits for the user and the chain keeps ticking.)
    let stale = chain_silent(st, now);
    if keep && !stale {
        // The same session, through the gap.
        st.live.tracker.resume(away.run, now);
    } else if stale {
        log_closed(st, away.run, &mut out);
        after_close(st, &mut out);
        st.live.resume = Some(away.run.task);
        out.extend(back(st));
        return out;
    } else {
        // The gap is cut: the session ended where the input stopped, the next one starts where it came back.
        let returned_at = away.back.unwrap_or(now).clamp(away.run.seen, now.max(away.run.seen));
        log_closed(st, away.run, &mut out);
        st.live.tracker.start(away.run.task, returned_at);
        st.live.tracker.touch(now);
    }
    write_checkpoint(st, now, &mut out);
    out.push(Effect::Redraw);
    out
}

/// "Lanjutkan <task>?" answered yes.
pub(super) fn resume(st: &mut TasksState, now: i64) -> Vec<Effect> {
    let Some(Question::Resume { task }) = st.question else { return vec![] };
    st.question = None;
    st.live.resume = None;
    start(st, task, now)
}

/// "Lanjutkan <task>?" answered no.
pub(super) fn dismiss_resume(st: &mut TasksState) -> Vec<Effect> {
    if matches!(st.question, Some(Question::Resume { .. })) {
        st.question = None;
    }
    st.live.resume = None;
    vec![Effect::Redraw]
}

// ---- the sums ---------------------------------------------------------------------------------

/// The part of the run held by idle that was worked (`start..seen`, where the input stopped), as a
/// session. Until the question is answered it is in neither the log nor the running session, but it is time
/// that was worked: the sums count it.
fn held_session(st: &TasksState) -> Option<Session> {
    st.live.away.as_ref().map(|a| Session { task: a.run.task, title: String::new(), client: None, start: a.run.start, end: a.run.seen })
}

/// Seconds spent on `task`: its logged sessions, the running one and the held one (`now` in Unix seconds).
pub(super) fn spent(st: &TasksState, task: u64, now: i64) -> i64 {
    track::spent(task, &st.sessions, st.live.tracker.run(), now) + held_session(st).filter(|h| h.task == task).map_or(0, |h| h.secs())
}

/// Seconds worked on a local day, over all tasks: logged, running and held.
pub(super) fn day_total(st: &TasksState, day: NaiveDate, now: i64) -> i64 {
    let held = held_session(st).map_or(0, |h| track::day_total(&[h], None, day, now));
    track::day_total(&st.sessions, st.live.tracker.run(), day, now) + held
}

/// What is being worked, as sessions up to `now`: the running one and the one idle holds, each cut at local
/// midnights like the log's. Together with the sessions of the log they are the time the reports add up
/// ([`spent`] and [`day_total`] count the same). Titles and clients are as the live label has them.
pub(super) fn live_sessions(st: &TasksState, now: i64) -> Vec<Session> {
    let mut out = vec![];
    for (run, end) in st.live.tracker.run().map(|r| (*r, now)).into_iter().chain(st.live.away.as_ref().map(|a| (a.run, a.run.seen))) {
        let (title, client) = label_for(st, run.task);
        out.extend(log::split_local_midnight(run.task, &title, client.as_deref(), run.start, end));
    }
    out
}

// ---- the 30 s chain ---------------------------------------------------------------------------

/// Does the next poll need `GetLastInputInfo`? While a task runs with idle detection on, and while
/// the user is away (to notice the return). With an idle question open, or nothing live, it does not.
pub(super) fn polls_input(st: &TasksState, idle_minutes: u32) -> bool {
    match &st.live.away {
        Some(away) => away.back.is_none(),
        None => st.live.tracker.running().is_some() && idle_minutes > 0,
    }
}

/// Every 30 s while a task runs: has the user left (or come back), and is the checkpoint due?
/// `last_input` is the Unix second of the last input (`None`: Windows could not say, or it was not asked).
pub(super) fn tick(st: &mut TasksState, now: i64, last_input: Option<i64>, idle_minutes: u32) -> Vec<Effect> {
    let mut out = vec![];
    if live_task(st).is_none() {
        out.push(Effect::Disarm);
        return out;
    }
    // Far later than the last tick: the machine slept or froze and no message said so. Whatever ran ends at
    // the last moment it was seen working, never at this tick (the sleep is not work).
    let previous = std::mem::replace(&mut st.live.last_tick, now);
    if previous != 0 && now - previous > AWAY_SECS {
        log_info!("tasks: a tick came {} s late; the machine was away", now - previous);
        return woke(st, now);
    }
    // An idle question is open: the answer (or its 2 minute timer) moves things on.
    if st.live.away.as_ref().is_some_and(|a| a.back.is_some()) {
        return out;
    }
    // Silence is counted from the start of the session at the earliest (a task started without input).
    let floor = st.live.tracker.run().map_or(0, |r| r.start);
    let step = match last_input {
        Some(last) => idle::step(&mut st.live.idle, last.min(now).max(floor), now, idle_minutes),
        None => IdleStep::None,
    };
    match step {
        IdleStep::WentIdle { since } => went_idle(st, since, now, &mut out),
        IdleStep::Returned { gap } => returned(st, gap, &mut out),
        IdleStep::None => checkpoint_if_due(st, now, &mut out),
    }
    out
}

/// No input for the whole threshold: the session is held, closed where the input stopped. Nothing is
/// logged until the user is back and answers; the checkpoint already says where the session ends.
fn went_idle(st: &mut TasksState, since: i64, now: i64, out: &mut Vec<Effect>) {
    let Some(run) = st.live.tracker.stop(since) else {
        st.live.idle = IdleState::Active;
        return;
    };
    log_info!("tasks: no input for {} s, the session is held until the user is back", now - since);
    st.live.away = Some(Away { run, back: None });
    write_checkpoint(st, now, out);
}

/// Input again after `gap` seconds away: ask what to do with them.
fn returned(st: &mut TasksState, gap: i64, out: &mut Vec<Effect>) {
    let Some(away) = st.live.away.as_mut() else {
        st.live.idle = IdleState::Active;
        return;
    };
    log_info!("tasks: input is back after {gap} s away");
    away.back = Some(away.run.seen + gap);
    st.question = Some(Question::Idle { task: away.run.task, gap });
    out.push(Effect::AskTimer);
    out.push(Effect::Redraw);
}

fn checkpoint_if_due(st: &mut TasksState, now: i64, out: &mut Vec<Effect>) {
    if st.live.tracker.running().is_none() || now - st.live.last_checkpoint < CHECKPOINT_SECS - 1 {
        return;
    }
    st.live.tracker.touch(now);
    write_checkpoint(st, now, out);
}

// ---- things that end a run from outside -------------------------------------------------------

/// After every change of the list (`tasks::changed`): the live task was renamed (the label follows),
/// deleted or finished elsewhere (the session ends now), and a link or a "Lanjutkan" question for a
/// task that is gone goes with it.
pub(super) fn list_changed(st: &mut TasksState, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    if let Some(id) = live_task(st) {
        match open_label(st, id) {
            Some((title, client)) => st.live.label = Some(Label { task: id, title, client }),
            None => {
                close(st, now, &mut out);
            }
        }
    }
    if st.focus_link.is_some_and(|l| open_label(st, l).is_none()) {
        st.focus_link = None;
        out.push(Effect::Redraw);
    }
    if let Some(Question::Resume { task }) = st.question
        && open_label(st, task).is_none()
    {
        st.question = None;
        st.live.resume = None;
        out.push(Effect::Redraw);
    }
    out
}

/// `[tasks] enabled` is off: whatever ran is closed normally and no question or link is left.
pub(super) fn config_off(st: &mut TasksState, now: i64) -> Vec<Effect> {
    if live_task(st).is_none() && st.question.is_none() && st.focus_link.is_none() && st.live.resume.is_none() {
        return vec![];
    }
    let mut out = vec![];
    close(st, now, &mut out);
    st.question = None;
    st.focus_link = None;
    st.live.resume = None;
    out.push(Effect::Redraw);
    out
}

/// The island starts and found a checkpoint (or a file that is not one: `None`): it closes as a session
/// at its `seen`, the task is not restarted, and the file goes. The session is appended first, so a crash
/// in between is caught by [`track::recover`] next time.
pub(super) fn recover_leftover(st: &mut TasksState, run: Option<Run>) -> Vec<Effect> {
    let mut out = vec![];
    if let Some(run) = run {
        let (title, client) = label_for(st, run.task);
        let parts = track::recover(&run, &title, client.as_deref(), &st.sessions);
        if !parts.is_empty() {
            log_info!("tasks: closed a run left behind ({} s)", run.seen - run.start);
        }
        store_sessions(st, parts, &mut out);
    }
    out.push(Effect::ClearRun);
    out
}

/// The island quits (tray, logoff, shutdown): close the run at this moment.
pub(super) fn exit(st: &mut TasksState, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    close(st, now, &mut out);
    out
}

/// "Hapus semua data": drop the live run, the log in memory and the questions without writing
/// anything (the settings app deletes the files right after).
pub(super) fn cleared(st: &mut TasksState) -> Vec<Effect> {
    st.live = Live::default();
    st.question = None;
    st.focus_link = None;
    st.sessions.clear();
    vec![Effect::Disarm, Effect::CancelAskTimer, Effect::ClearRun]
}

/// The user is gone (sleep, lock): close the run now and remember the task for "Lanjutkan".
pub(super) fn absent(st: &mut TasksState, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    if let Some(task) = close(st, now, &mut out) {
        st.live.resume = Some(task);
    }
    out
}

/// The machine woke up (`PBT_APMRESUMEAUTOMATIC`), or a tick came far too late (see [`AWAY_SECS`]): if a
/// run is still live, no suspend or lock message closed it, and the sleep must not count as work. It
/// closes at the last moment it was seen working (`seen`, at most a minute old) and is offered back.
pub(super) fn woke(st: &mut TasksState, now: i64) -> Vec<Effect> {
    let mut out = vec![];
    let at = st.live.tracker.run().map_or(now, |r| r.seen);
    if let Some(task) = close(st, at, &mut out) {
        st.live.resume = Some(task);
    }
    out.extend(back(st));
    out
}

/// The user is back (wake, unlock): offer the task that was stopped, when it can still run.
pub(super) fn back(st: &mut TasksState) -> Vec<Effect> {
    let Some(task) = st.live.resume else { return vec![] };
    if open_label(st, task).is_none() {
        st.live.resume = None;
        return vec![];
    }
    st.question = Some(Question::Resume { task });
    vec![Effect::Redraw]
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone};

    use super::*;

    fn at(h: u32, mi: u32, s: u32) -> i64 {
        Local.with_ymd_and_hms(2026, 11, 25, h, mi, s).unwrap().timestamp()
    }

    /// 10:00 on a Wednesday: far from midnight, so no session is cut by accident.
    fn t0() -> i64 {
        at(10, 0, 0)
    }

    fn todo(id: u64, text: &str, client: Option<&str>) -> store::Todo {
        store::Todo { id, text: text.into(), client: client.map(str::to_string), ..store::Todo::default() }
    }

    /// Two tasks, 1 "Revisi landing page" for "Studio Rana" and 2 "Kirim laporan".
    fn state() -> TasksState {
        TasksState { todos: vec![todo(1, "Revisi landing page", Some("Studio Rana")), todo(2, "Kirim laporan", None)], loaded: true, ..TasksState::default() }
    }

    fn session(task: u64, title: &str, client: Option<&str>, start: i64, end: i64) -> Session {
        Session { task, title: title.into(), client: client.map(str::to_string), start, end }
    }

    /// The effects that reach the disk, in order.
    fn disk(fx: &[Effect]) -> Vec<&Effect> {
        fx.iter().filter(|e| matches!(e, Effect::Append(_) | Effect::WriteRun(_) | Effect::ClearRun)).collect()
    }

    fn has(fx: &[Effect], e: &Effect) -> bool {
        fx.contains(e)
    }

    /// A poll at `now` that comes on time: the tests jump through hours between polls, which the tick of a real
    /// 30 s chain never does (a late one is the sleep backstop, tested on its own with plain `tick`).
    fn tick_on(st: &mut TasksState, now: i64, last_input: Option<i64>, idle_minutes: u32) -> Vec<Effect> {
        st.live.last_tick = now - 30;
        tick(st, now, last_input, idle_minutes)
    }

    #[test]
    fn start_checkpoints_arms_and_switching_logs_the_task_that_ran() {
        let mut st = state();
        let fx = start(&mut st, 1, t0());
        assert_eq!(disk(&fx), vec![&Effect::WriteRun(Run { task: 1, start: t0(), seen: t0() })]);
        assert!(has(&fx, &Effect::Arm) && has(&fx, &Effect::WatchSession));
        assert_eq!(st.live.tracker.running(), Some(1));
        // 10 minutes later: ▶ on the other task closes the first one (with ITS title and client) and checkpoints the new one.
        let fx = start(&mut st, 2, t0() + 600);
        let first = session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 600);
        assert_eq!(disk(&fx), vec![&Effect::Append(vec![first.clone()]), &Effect::WriteRun(Run { task: 2, start: t0() + 600, seen: t0() + 600 })]);
        assert_eq!(st.sessions, vec![first]);
        assert_eq!(st.live.tracker.running(), Some(2));
        assert!(!has(&fx, &Effect::Disarm), "something still runs");
        // The same task again changes nothing.
        let fx = start(&mut st, 2, t0() + 700);
        assert!(disk(&fx).is_empty());
        assert_eq!(st.live.tracker.run().map(|r| r.start), Some(t0() + 600));
    }

    #[test]
    fn a_task_that_is_gone_or_done_does_not_start() {
        let mut st = state();
        st.todos[1].done = true;
        assert!(start(&mut st, 2, t0()).is_empty(), "done");
        assert!(start(&mut st, 99, t0()).is_empty(), "no such task");
        assert_eq!(st.live.tracker.running(), None);
    }

    #[test]
    fn pause_closes_the_session_and_stops_the_timer_and_the_link() {
        let mut st = state();
        start(&mut st, 1, t0());
        st.focus_link = Some(1);
        let fx = pause(&mut st, t0() + 1500);
        assert_eq!(disk(&fx), vec![&Effect::Append(vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 1500)]), &Effect::ClearRun]);
        assert!(has(&fx, &Effect::Disarm));
        assert_eq!((st.live.tracker.running(), st.focus_link), (None, None));
        // Pausing with nothing running writes nothing.
        assert!(disk(&pause(&mut st, t0() + 1600)).is_empty());
    }

    #[test]
    fn done_closes_a_running_task_and_marks_it_done() {
        let mut st = state();
        start(&mut st, 1, t0());
        let fx = done(&mut st, 1, t0() + 900);
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.sessions[0].secs(), 900);
        assert!(has(&fx, &Effect::ListChanged) && has(&fx, &Effect::Disarm));
        assert!(st.todos[0].done);
        assert_eq!(st.todos[0].done_at, Some(t0() + 900));
        // Done on a task that does not run leaves the one that does.
        start(&mut st, 2, t0() + 1000);
        done(&mut st, 1, t0() + 1100);
        assert_eq!(st.live.tracker.running(), Some(2));
        // ... and opening one again does not start it.
        let fx = undone(&mut st, 1, t0() + 1200);
        assert!(has(&fx, &Effect::ListChanged));
        assert!(!st.todos[0].done && st.todos[0].done_at.is_none());
        assert_eq!(st.live.tracker.running(), Some(2));
        assert!(done(&mut st, 99, t0()).is_empty());
    }

    #[test]
    fn a_session_over_midnight_is_logged_as_one_per_day() {
        let mut st = state();
        let start_at = at(23, 30, 0);
        start(&mut st, 1, start_at);
        let fx = pause(&mut st, at(23, 30, 0) + 4500); // 00:45 the next day
        let Some(Effect::Append(parts)) = fx.iter().find(|e| matches!(e, Effect::Append(_))) else { panic!("{fx:?}") };
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].end, at(23, 59, 59));
        assert_eq!(parts[1].start, at(23, 59, 59) + 1);
        assert_eq!(st.sessions.len(), 2);
    }

    #[test]
    fn the_running_task_deleted_or_finished_elsewhere_closes_with_its_last_known_title() {
        let mut st = state();
        start(&mut st, 1, t0());
        // Renamed in the Today tab: the session gets the new name and client.
        st.todos[0].text = "Revisi landing page v2".into();
        st.todos[0].client = Some("Rana Studio".into());
        assert!(disk(&list_changed(&mut st, t0() + 60)).is_empty());
        // Deleted: closed now, under the name it had.
        st.todos.remove(0);
        st.focus_link = Some(1);
        let fx = list_changed(&mut st, t0() + 600);
        assert_eq!(disk(&fx), vec![&Effect::Append(vec![session(1, "Revisi landing page v2", Some("Rana Studio"), t0(), t0() + 600)]), &Effect::ClearRun]);
        assert_eq!((st.live.tracker.running(), st.focus_link), (None, None), "the link went with the task");
        // Done from the Today tab's checkbox: the same.
        start(&mut st, 2, t0() + 700);
        st.todos[0].done = true;
        list_changed(&mut st, t0() + 800);
        assert_eq!(st.live.tracker.running(), None);
        assert_eq!(st.sessions.len(), 2);
    }

    #[test]
    fn the_checkpoint_is_rewritten_about_once_a_minute() {
        let mut st = state();
        start(&mut st, 1, t0());
        // 30 s in: nothing yet (and the user is working: input a second ago).
        assert!(disk(&tick_on(&mut st, t0() + 30, Some(t0() + 29), 5)).is_empty());
        // 60 s in: the checkpoint says the user was here now.
        let fx = tick_on(&mut st, t0() + 60, Some(t0() + 59), 5);
        assert_eq!(disk(&fx), vec![&Effect::WriteRun(Run { task: 1, start: t0(), seen: t0() + 60 })]);
        assert!(disk(&tick_on(&mut st, t0() + 90, Some(t0() + 89), 5)).is_empty());
        assert_eq!(disk(&tick_on(&mut st, t0() + 120, Some(t0() + 119), 5)).len(), 1);
        // A tick with nothing live only turns the timer off.
        let mut idle_state = state();
        assert_eq!(tick_on(&mut idle_state, t0(), None, 5), vec![Effect::Disarm]);
    }

    #[test]
    fn idle_hold_then_potong_logs_up_to_the_last_input_and_resumes_from_the_return() {
        let mut st = state();
        start(&mut st, 1, t0());
        let last_input = t0() + 600; // 10 minutes of work, then away
        // Polls before the threshold change nothing.
        assert!(tick_on(&mut st, last_input + 240, Some(last_input), 5).iter().all(|e| !matches!(e, Effect::Append(_))));
        // 5 minutes of silence: held. Nothing is logged; the checkpoint says the session ended at the last input.
        let fx = tick_on(&mut st, last_input + 300, Some(last_input), 5);
        assert_eq!(disk(&fx), vec![&Effect::WriteRun(Run { task: 1, start: t0(), seen: last_input })]);
        assert_eq!(st.live.tracker.running(), None);
        assert!(st.sessions.is_empty() && st.question.is_none());
        assert!(polls_input(&st, 5), "waiting for the return");
        // Still away: nothing new.
        assert!(tick_on(&mut st, last_input + 330, Some(last_input), 5).is_empty());
        // 14 minutes later (at +840) the first input: the question opens.
        let back = last_input + 840;
        let fx = tick_on(&mut st, back + 20, Some(back), 5);
        assert_eq!(st.question, Some(Question::Idle { task: 1, gap: 840 }));
        assert!(has(&fx, &Effect::AskTimer) && disk(&fx).is_empty());
        assert!(!polls_input(&st, 5), "a question is open: the answer decides");
        assert!(tick_on(&mut st, back + 50, Some(back + 40), 5).is_empty());
        // "Potong": the log has the work up to the last input; the task runs again from the return.
        let fx = idle_answer(&mut st, false, back + 30);
        assert_eq!(
            disk(&fx),
            vec![&Effect::Append(vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), last_input)]), &Effect::WriteRun(Run { task: 1, start: back, seen: back + 30 })]
        );
        assert!(has(&fx, &Effect::CancelAskTimer));
        assert_eq!((st.question, st.live.tracker.running()), (None, Some(1)));
        assert_eq!(st.live.tracker.run().map(|r| r.start), Some(back));
        // Answering twice (the timer after a click) does nothing more.
        assert!(disk(&idle_answer(&mut st, false, back + 60)).is_empty());
        assert_eq!(st.sessions.len(), 1);
    }

    #[test]
    fn idle_hold_then_tetap_hitung_is_one_session_through_the_gap() {
        let mut st = state();
        start(&mut st, 1, t0());
        let last_input = t0() + 600;
        tick_on(&mut st, last_input + 300, Some(last_input), 5);
        let back = last_input + 840;
        tick_on(&mut st, back + 20, Some(back), 5);
        let fx = idle_answer(&mut st, true, back + 30);
        assert!(disk(&fx).iter().all(|e| !matches!(e, Effect::Append(_))), "nothing logged yet: the session carries on");
        assert_eq!((st.question, st.live.tracker.running()), (None, Some(1)));
        assert_eq!(st.live.tracker.run().map(|r| r.start), Some(t0()), "the same start");
        // Closed later, it is ONE session from the start through the gap.
        pause(&mut st, back + 600);
        assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), back + 600)]);
    }

    #[test]
    fn pausing_or_switching_while_the_idle_question_is_open_is_potong() {
        for other in [false, true] {
            let mut st = state();
            start(&mut st, 1, t0());
            let last_input = t0() + 600;
            tick_on(&mut st, last_input + 300, Some(last_input), 5);
            tick_on(&mut st, last_input + 900, Some(last_input + 880), 5);
            assert!(matches!(st.question, Some(Question::Idle { .. })));
            let fx = if other { start(&mut st, 2, last_input + 920) } else { pause(&mut st, last_input + 920) };
            assert!(has(&fx, &Effect::CancelAskTimer));
            assert_eq!(st.question, None);
            assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), last_input)], "the gap is cut, not counted");
            assert_eq!(st.live.tracker.running(), other.then_some(2));
        }
    }

    #[test]
    fn idle_is_off_at_zero_minutes_and_a_task_started_without_input_is_not_instantly_idle() {
        let mut st = state();
        start(&mut st, 1, t0());
        assert!(!polls_input(&st, 0));
        // The user has not touched anything for 20 minutes before the task was started (say by a script): the
        // silence counts from the start of the session.
        assert!(tick_on(&mut st, t0() + 30, Some(t0() - 1200), 5).is_empty());
        assert_eq!(st.live.tracker.running(), Some(1));
        let fx = tick_on(&mut st, t0() + 300, Some(t0() - 1200), 5);
        assert_eq!(disk(&fx), vec![&Effect::WriteRun(Run { task: 1, start: t0(), seen: t0() })], "held after 5 minutes of the session");
        // Windows could not say when the user last typed: no decision, just the checkpoint.
        let mut st = state();
        start(&mut st, 1, t0());
        assert_eq!(disk(&tick_on(&mut st, t0() + 60, None, 5)).len(), 1);
        assert_eq!(st.live.tracker.running(), Some(1));
    }

    #[test]
    fn sleep_closes_the_session_and_waking_offers_it_back() {
        let mut st = state();
        start(&mut st, 1, t0());
        let fx = absent(&mut st, t0() + 1200);
        assert_eq!(disk(&fx), vec![&Effect::Append(vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 1200)]), &Effect::ClearRun]);
        assert_eq!(st.live.tracker.running(), None);
        assert_eq!(st.question, None, "nothing is asked while the machine sleeps");
        // Locked and then asleep: the second event has nothing left to close and keeps the offer.
        assert!(absent(&mut st, t0() + 1300).is_empty());
        // Back: one click on "Lanjutkan" starts it from now, not from the sleep.
        assert_eq!(back(&mut st), vec![Effect::Redraw]);
        assert_eq!(st.question, Some(Question::Resume { task: 1 }));
        assert_eq!(back(&mut st), vec![Effect::Redraw], "unlock after wake asks the same question again");
        let fx = resume(&mut st, t0() + 7200);
        assert!(has(&fx, &Effect::Arm));
        assert_eq!((st.question, st.live.tracker.running()), (None, Some(1)));
        assert_eq!(st.live.tracker.run().map(|r| r.start), Some(t0() + 7200));
        assert_eq!(st.sessions.len(), 1, "the sleep was not counted");
    }

    #[test]
    fn nothing_is_offered_when_nothing_ran_or_the_task_is_gone() {
        let mut st = state();
        assert!(absent(&mut st, t0()).is_empty() && back(&mut st).is_empty());
        assert_eq!(st.question, None);
        // The task was finished before the user came back: no offer.
        start(&mut st, 1, t0());
        absent(&mut st, t0() + 60);
        st.todos[0].done = true;
        assert!(back(&mut st).is_empty());
        assert_eq!(st.question, None);
        // "Nanti" clears the offer; a stale click on "Lanjutkan" starts nothing.
        let mut st = state();
        start(&mut st, 1, t0());
        absent(&mut st, t0() + 60);
        back(&mut st);
        dismiss_resume(&mut st);
        assert_eq!(st.question, None);
        assert!(back(&mut st).is_empty());
        assert!(resume(&mut st, t0() + 100).is_empty());
        // A sleep while the idle hold waits cuts at the last input and offers the task.
        let mut st = state();
        start(&mut st, 1, t0());
        tick_on(&mut st, t0() + 900, Some(t0() + 600), 5);
        absent(&mut st, t0() + 3000);
        assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 600)]);
        back(&mut st);
        assert_eq!(st.question, Some(Question::Resume { task: 1 }));
    }

    #[test]
    fn the_task_finished_while_the_resume_question_is_open_drops_the_question() {
        let mut st = state();
        start(&mut st, 1, t0());
        absent(&mut st, t0() + 600);
        back(&mut st);
        done(&mut st, 1, t0() + 700);
        assert_eq!(st.question, None);
        assert!(resume(&mut st, t0() + 800).is_empty());
        assert_eq!(st.live.tracker.running(), None);
    }

    #[test]
    fn the_focus_link_follows_the_focus_timer() {
        let mut st = state();
        assert!(focus_start(&mut st).is_empty(), "no task runs: nothing to link");
        start(&mut st, 1, t0());
        assert_eq!(focus_start(&mut st), vec![Effect::StartFocusTimer]);
        assert_eq!(st.focus_link, Some(1));
        // The timer answers with the first work segment: the task already runs.
        assert!(focus_event(&mut st, FocusPhase::Work, t0()).is_empty());
        // Paused mid-segment: the session closes; resumed: a new one starts.
        focus_event(&mut st, FocusPhase::Paused, t0() + 600);
        assert_eq!((st.live.tracker.running(), st.focus_link), (None, Some(1)));
        focus_event(&mut st, FocusPhase::Work, t0() + 700);
        assert_eq!(st.live.tracker.running(), Some(1));
        // The break closes it again; nothing starts by itself; the next focus starts it.
        focus_event(&mut st, FocusPhase::Break, t0() + 1500);
        assert_eq!(st.live.tracker.running(), None);
        assert_eq!(st.sessions.iter().map(Session::secs).collect::<Vec<_>>(), vec![600, 800], "break time is not work time");
        focus_event(&mut st, FocusPhase::Work, t0() + 2000);
        assert_eq!(st.live.tracker.running(), Some(1));
        // Reset: only the link ends, the task keeps running.
        focus_event(&mut st, FocusPhase::Stopped, t0() + 2100);
        assert_eq!((st.live.tracker.running(), st.focus_link), (Some(1), None));
    }

    #[test]
    fn starting_another_task_or_pausing_ends_the_link() {
        let mut st = state();
        start(&mut st, 1, t0());
        focus_start(&mut st);
        start(&mut st, 2, t0() + 60);
        assert_eq!(st.focus_link, None);
        // The focus timer then neither takes the choice back nor closes the new task.
        assert!(focus_event(&mut st, FocusPhase::Work, t0() + 90).is_empty());
        assert!(focus_event(&mut st, FocusPhase::Break, t0() + 120).is_empty());
        assert_eq!(st.live.tracker.running(), Some(2));
        // Re-starting the linked task itself keeps the link; pausing it ends it.
        focus_start(&mut st);
        start(&mut st, 2, t0() + 200);
        assert_eq!(st.focus_link, Some(2));
        pause(&mut st, t0() + 300);
        assert_eq!(st.focus_link, None);
        // A linked task finished: the link ends; the next focus starts nothing.
        start(&mut st, 1, t0() + 400);
        focus_start(&mut st);
        done(&mut st, 1, t0() + 500);
        assert_eq!((st.focus_link, st.live.tracker.running()), (None, None));
        assert!(focus_event(&mut st, FocusPhase::Work, t0() + 600).is_empty());
        // A task that went away between a break and the next focus is not restarted, and the link goes.
        start(&mut st, 2, t0() + 700);
        focus_start(&mut st);
        focus_event(&mut st, FocusPhase::Break, t0() + 800);
        st.todos.retain(|t| t.id != 2);
        focus_event(&mut st, FocusPhase::Work, t0() + 900);
        assert_eq!((st.focus_link, st.live.tracker.running()), (None, None));
    }

    #[test]
    fn switching_tracking_off_closes_the_run_and_forgets_the_questions() {
        let mut st = state();
        assert!(config_off(&mut st, t0()).is_empty(), "nothing to do");
        start(&mut st, 1, t0());
        focus_start(&mut st);
        let fx = config_off(&mut st, t0() + 1000);
        assert_eq!(st.sessions.len(), 1);
        assert!(has(&fx, &Effect::Disarm) && has(&fx, &Effect::ClearRun));
        assert_eq!((st.live.tracker.running(), st.focus_link, st.question), (None, None, None));
        // A pending "Lanjutkan" goes too.
        start(&mut st, 1, t0() + 2000);
        absent(&mut st, t0() + 2100);
        back(&mut st);
        config_off(&mut st, t0() + 2200);
        assert_eq!(st.question, None);
        assert!(back(&mut st).is_empty());
    }

    #[test]
    fn exit_closes_the_run_and_the_idle_hold() {
        let mut st = state();
        start(&mut st, 1, t0());
        let fx = exit(&mut st, t0() + 700);
        assert_eq!(st.sessions.iter().map(Session::secs).collect::<Vec<_>>(), vec![700]);
        assert!(has(&fx, &Effect::ClearRun));
        // An unanswered idle question at exit is "Potong".
        let mut st = state();
        start(&mut st, 2, t0());
        tick_on(&mut st, t0() + 300, Some(t0()), 5);
        tick_on(&mut st, t0() + 700, Some(t0() + 690), 5);
        exit(&mut st, t0() + 800);
        assert!(st.sessions.is_empty(), "the whole session was the gap: nothing to log");
        let mut st = state();
        start(&mut st, 2, t0());
        tick_on(&mut st, t0() + 400, Some(t0() + 100), 5);
        exit(&mut st, t0() + 900);
        assert_eq!(st.sessions, vec![session(2, "Kirim laporan", None, t0(), t0() + 100)]);
    }

    #[test]
    fn a_leftover_checkpoint_is_closed_at_seen_and_removed() {
        let mut st = state();
        let leftover = Run { task: 1, start: t0(), seen: t0() + 600 };
        let fx = recover_leftover(&mut st, Some(leftover));
        let expect = session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 600);
        assert_eq!(fx, vec![Effect::Append(vec![expect.clone()]), Effect::ClearRun], "the session first, then the checkpoint goes");
        assert_eq!(st.sessions, vec![expect]);
        assert_eq!(st.live.tracker.running(), None, "the task is not restarted");
        // The island died between the append and the removal: the next start does not count it twice.
        let fx = recover_leftover(&mut st, Some(leftover));
        assert_eq!(fx, vec![Effect::ClearRun]);
        assert_eq!(st.sessions.len(), 1);
        // A file that is not a checkpoint is just removed.
        assert_eq!(recover_leftover(&mut st, None), vec![Effect::ClearRun]);
        // A deleted task keeps the latest title the log has.
        let mut st = state();
        st.todos.clear();
        st.sessions = vec![session(1, "Revisi landing page", Some("Studio Rana"), t0() - 5000, t0() - 4000)];
        recover_leftover(&mut st, Some(leftover));
        assert_eq!(st.sessions[1].title, "Revisi landing page");
        // A task nobody knows is logged with an empty title, never a placeholder in the language of the day:
        // the reports say "(tanpa judul)" / "(untitled)" when they show it.
        let mut st = state();
        recover_leftover(&mut st, Some(Run { task: 77, start: t0(), seen: t0() + 60 }));
        assert_eq!(st.sessions[0].title, "");
        let line = serde_json::to_string(&st.sessions[0]).unwrap_or_default();
        assert!(line.contains(r#""title":"""#), "{line}");
    }

    #[test]
    fn clearing_the_data_drops_everything_and_writes_nothing() {
        let mut st = state();
        start(&mut st, 1, t0());
        pause(&mut st, t0() + 600);
        start(&mut st, 2, t0() + 700);
        focus_start(&mut st);
        let fx = cleared(&mut st);
        assert!(st.sessions.is_empty());
        assert_eq!((st.live.tracker.running(), st.focus_link, st.question), (None, None, None));
        assert!(fx.iter().all(|e| !matches!(e, Effect::Append(_) | Effect::WriteRun(_))));
        assert!(has(&fx, &Effect::Disarm));
        // A new run after that starts clean.
        start(&mut st, 2, t0() + 5000);
        assert!(st.sessions.is_empty());
    }

    #[test]
    fn a_tick_far_too_late_closes_the_run_where_it_was_last_seen_not_at_the_tick() {
        let mut st = state();
        start(&mut st, 1, t0());
        // The usual 30 s ticks; the checkpoint at +60 says the user was working then.
        tick(&mut st, t0() + 30, Some(t0() + 29), 5);
        tick(&mut st, t0() + 60, Some(t0() + 59), 5);
        tick(&mut st, t0() + 90, Some(t0() + 89), 5);
        // A tick 2.5 minutes late is a slow machine, not a sleep.
        assert!(tick(&mut st, t0() + 240, Some(t0() + 239), 5).iter().all(|e| !matches!(e, Effect::Append(_))));
        assert_eq!(st.live.tracker.running(), Some(1));
        // Eight hours with no suspend or lock message (Modern Standby); the input that woke it is a second old.
        let later = t0() + 240 + 8 * 3600;
        let fx = tick(&mut st, later, Some(later - 1), 5);
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.sessions[0].start, t0());
        assert!(st.sessions[0].end < t0() + 240 + 60, "closed at the last checkpoint, not at the tick");
        assert!(st.sessions[0].secs() < 300, "the sleep is not work");
        assert_eq!(st.live.tracker.running(), None);
        assert_eq!(st.question, Some(Question::Resume { task: 1 }), "offered back, one click");
        assert!(has(&fx, &Effect::Disarm));
        let sessions: Vec<Session> = st.sessions.clone();
        assert_eq!(disk(&fx), vec![&Effect::Append(sessions), &Effect::ClearRun]);
        // The next tick has nothing to do.
        assert_eq!(tick(&mut st, later + 30, Some(later), 5), vec![Effect::Disarm]);
    }

    #[test]
    fn the_wake_up_message_closes_a_run_that_no_suspend_message_closed() {
        let mut st = state();
        start(&mut st, 1, t0());
        tick(&mut st, t0() + 60, Some(t0() + 59), 5); // seen = +60
        let fx = woke(&mut st, t0() + 9 * 3600);
        assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 60)]);
        assert_eq!((st.live.tracker.running(), st.question), (None, Some(Question::Resume { task: 1 })));
        assert!(has(&fx, &Effect::ClearRun));
        // The usual way (a suspend message closed it already): only the offer.
        let mut st = state();
        start(&mut st, 1, t0());
        absent(&mut st, t0() + 600);
        let fx = woke(&mut st, t0() + 9 * 3600);
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.sessions[0].secs(), 600);
        assert!(disk(&fx).is_empty());
        assert_eq!(st.question, Some(Question::Resume { task: 1 }));
        // Nothing ran: nothing is offered.
        let mut st = state();
        assert!(woke(&mut st, t0()).is_empty());
        assert_eq!(st.question, None);
        // Held by idle when the machine slept: cut where the input stopped, and offered back.
        let mut st = state();
        start(&mut st, 1, t0());
        tick_on(&mut st, t0() + 600, Some(t0() + 300), 5);
        assert!(st.live.away.is_some());
        woke(&mut st, t0() + 9 * 3600);
        assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 300)]);
        assert_eq!(st.question, Some(Question::Resume { task: 1 }));
    }

    #[test]
    fn an_idle_question_answered_hours_late_is_cut_and_the_task_offered_back() {
        for keep in [false, true] {
            let mut st = state();
            start(&mut st, 1, t0());
            let last_input = t0() + 600;
            tick_on(&mut st, last_input + 300, Some(last_input), 5);
            let back_at = last_input + 840;
            tick_on(&mut st, back_at + 20, Some(back_at), 5);
            // The 2 minute timer only fired after the machine had slept for 8 hours.
            let fx = idle_answer(&mut st, keep, back_at + 8 * 3600);
            assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), last_input)], "keep = {keep}");
            assert_eq!(st.live.tracker.running(), None, "the sleep is not work");
            assert_eq!(st.question, Some(Question::Resume { task: 1 }));
            assert!(disk(&fx).iter().all(|e| !matches!(e, Effect::WriteRun(_))), "nothing runs, no checkpoint");
            assert!(has(&fx, &Effect::ClearRun) && has(&fx, &Effect::Disarm));
        }
    }

    /// The idle question opened while the island was hidden (a full-screen call, a pause): the 30 s chain kept
    /// ticking all that time, so the long wait is not a sleep. It is answered when the user finally sees it.
    fn question_open_for(st: &mut TasksState, minutes: i64) -> (i64, i64) {
        start(st, 1, t0());
        let last_input = t0() + 600;
        tick_on(st, last_input + 300, Some(last_input), 5);
        let back = last_input + 840;
        tick_on(st, back + 20, Some(back), 5);
        assert!(matches!(st.question, Some(Question::Idle { task: 1, .. })));
        for k in 1..=minutes * 2 {
            let now = back + 20 + 30 * k;
            assert!(tick_on(st, now, Some(now - 1), 5).is_empty(), "the open question is left to its answer");
        }
        (last_input, back)
    }

    #[test]
    fn an_idle_question_left_open_for_minutes_while_the_island_was_hidden_is_still_an_answer_not_a_sleep() {
        // "Tetap hitung" ten minutes after the user came back: one session through the gap, still running.
        let mut st = state();
        let (_, back) = question_open_for(&mut st, 10);
        let fx = idle_answer(&mut st, true, back + 20 + 600 + 5);
        assert_eq!((st.question, st.live.tracker.running()), (None, Some(1)), "no 'Lanjutkan' question, the task runs on");
        assert_eq!(st.live.tracker.run().map(|r| r.start), Some(t0()), "the same session");
        assert!(st.sessions.is_empty() && disk(&fx).iter().all(|e| !matches!(e, Effect::Append(_))));
        // "Potong" (and so the timer, once the card is seen): the gap is cut, the task goes on from the return.
        let mut st = state();
        let (last_input, back) = question_open_for(&mut st, 10);
        idle_answer(&mut st, false, back + 20 + 600 + 5);
        assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), last_input)]);
        assert_eq!((st.question, st.live.tracker.running()), (None, Some(1)));
        assert_eq!(st.live.tracker.run().map(|r| r.start), Some(back), "from the return, not offered back");
    }

    #[test]
    fn the_idle_timer_waits_while_the_card_cannot_be_seen_and_the_question_stays_open() {
        assert_eq!(ask_expiry(true), AskExpiry::Wait, "hidden (full screen, pause, hide_apps, capture): not cut unseen");
        assert_eq!(ask_expiry(false), AskExpiry::Cut);
        // Waiting changes nothing: no function of the state runs, so the question and the held run are as they were.
        let mut st = state();
        let (last_input, _) = question_open_for(&mut st, 6);
        assert!(matches!(st.question, Some(Question::Idle { task: 1, .. })));
        assert_eq!((st.live.tracker.running(), st.sessions.len()), (None, 0));
        assert_eq!(st.live.away.as_ref().map(|a| a.run.seen), Some(last_input));
    }

    #[test]
    fn a_running_task_finished_from_the_reminder_pill_closes_its_session() {
        // "Selesai" on the reminder pill marks the task done and fired, then `tasks::changed` runs `list_changed`.
        let mut st = state();
        st.todos[0].due = Some(t0() + 300);
        start(&mut st, 1, t0());
        st.focus_link = Some(1);
        assert!(store::set_done(&mut st.todos, 1, true, t0() + 600) && store::mark_fired(&mut st.todos, 1));
        let fx = list_changed(&mut st, t0() + 600);
        assert_eq!(disk(&fx), vec![&Effect::Append(vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 600)]), &Effect::ClearRun]);
        assert!(has(&fx, &Effect::Disarm));
        assert_eq!((st.live.tracker.running(), st.focus_link), (None, None), "the clock stopped, the focus link went");
        // Held by idle when the pill came up: the held session closes where the input stopped, the question goes.
        let mut st = state();
        st.todos[0].due = Some(t0() + 300);
        let (last_input, _) = question_open_for(&mut st, 1);
        store::set_done(&mut st.todos, 1, true, t0() + 5000);
        list_changed(&mut st, t0() + 5000);
        assert_eq!(st.sessions, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), last_input)]);
        assert_eq!((st.live.tracker.running(), st.question), (None, None));
    }

    #[test]
    fn the_sums_count_the_part_of_a_run_that_idle_holds() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let mut st = state();
        start(&mut st, 1, t0());
        assert_eq!(spent(&st, 1, t0() + 100), 100);
        let last_input = t0() + 600;
        tick_on(&mut st, last_input + 300, Some(last_input), 5); // held: worked 10 minutes
        assert_eq!(st.live.tracker.running(), None);
        // Held, and while the question is open, the 10 minutes do not vanish and do not grow.
        assert_eq!((spent(&st, 1, last_input + 400), spent(&st, 2, last_input + 400)), (600, 0));
        assert_eq!(day_total(&st, day, last_input + 400), 600);
        let back_at = last_input + 840;
        tick_on(&mut st, back_at + 20, Some(back_at), 5);
        assert!(st.question.is_some());
        assert_eq!((spent(&st, 1, back_at + 25), day_total(&st, day, back_at + 25)), (600, 600));
        // "Potong": logged, and the new run counts from the return; nothing is counted twice.
        let (mut cut, mut keep) = (state(), state());
        for (s, answer_keep) in [(&mut cut, false), (&mut keep, true)] {
            start(s, 1, t0());
            tick_on(s, last_input + 300, Some(last_input), 5);
            tick_on(s, back_at + 20, Some(back_at), 5);
            idle_answer(s, answer_keep, back_at + 30);
        }
        assert_eq!((spent(&cut, 1, back_at + 130), day_total(&cut, day, back_at + 130)), (600 + 130, 600 + 130));
        // "Tetap hitung": one session through the gap.
        assert_eq!((spent(&keep, 1, back_at + 130), day_total(&keep, day, back_at + 130)), (back_at + 130 - t0(), back_at + 130 - t0()));
        // Unanswered at exit it is "Potong" and the log has the same 10 minutes the sums showed.
        exit(&mut st, back_at + 200);
        assert_eq!((spent(&st, 1, back_at + 300), st.sessions[0].secs()), (600, 600));
    }

    /// What the card's footer says ("Hari ini ...": `day_total`) is what the report adds up for that day, running and
    /// held sessions included; a task's own time (a row of the list, the big clock) is its time over all days.
    #[test]
    fn the_cards_day_total_is_the_reports_total_for_the_day_with_a_running_session() {
        use super::super::report::{Period, aggregate};
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        // The report's total over a period that holds just that day's sessions.
        let report_total = |st: &TasksState, now: i64| -> i64 {
            let all: Vec<Session> = st.sessions.iter().cloned().chain(live_sessions(st, now)).collect();
            aggregate(&all, &st.todos, Period::week_of(day)).iter().map(|r| r.secs).sum()
        };
        let mut st = state();
        st.sessions.push(session(2, "Kirim laporan", None, at(8, 0, 0), at(8, 30, 0)));
        st.sessions.push(session(1, "Revisi landing page", Some("Studio Rana"), at(9, 0, 0), at(9, 20, 0)));
        start(&mut st, 1, at(10, 0, 0));
        let now = at(10, 45, 0);
        // 30 + 20 minutes logged, 45 running: 95 minutes in the footer and in the report.
        assert_eq!(day_total(&st, day, now), 95 * 60);
        assert_eq!(report_total(&st, now), day_total(&st, day, now));
        // The part an idle hold keeps (10:00-10:30 worked, then away) counts in both, still not twice.
        let last_input = at(10, 30, 0);
        tick_on(&mut st, last_input + 300, Some(last_input), 5);
        assert_eq!(st.live.tracker.running(), None, "held");
        let held_at = last_input + 400;
        assert_eq!(day_total(&st, day, held_at), (30 + 20 + 30) * 60);
        assert_eq!(report_total(&st, held_at), day_total(&st, day, held_at));

        // Over midnight the two differ on purpose: a task running since 23:50 has 20 minutes at 00:10, the new
        // day's footer 10 (the report's week holds both days: 20).
        let mut late = state();
        let (before, after) = (NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(), NaiveDate::from_ymd_opt(2026, 11, 26).unwrap());
        let (t_start, t_now) = (at(23, 50, 0), Local.with_ymd_and_hms(2026, 11, 26, 0, 10, 0).unwrap().timestamp());
        start(&mut late, 1, t_start);
        assert_eq!(spent(&late, 1, t_now), 20 * 60, "the task's own time spans the midnight");
        assert_eq!(day_total(&late, after, t_now), 10 * 60, "the footer is today's part");
        assert_eq!(day_total(&late, before, t_now), 10 * 60);
        // The week holds both: the log ends the first piece one second before midnight by design (the spec's
        // 23:59:59), so the report's week is that second short of the clipped sums, never more.
        assert_eq!(report_total(&late, t_now), 20 * 60 - 1);
        let midnight = log::local_midnight(after).unwrap();
        let new_days_part: i64 = live_sessions(&late, t_now).iter().filter(|s| s.start >= midnight).map(Session::secs).sum();
        assert_eq!(new_days_part, day_total(&late, after, t_now), "what the report counts for the new day is the footer");
    }

    #[test]
    fn the_live_sessions_are_the_time_the_sums_count() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let secs = |v: &[Session]| v.iter().map(Session::secs).sum::<i64>();
        let mut st = state();
        st.sessions.push(session(2, "Kirim laporan", None, at(8, 0, 0), at(8, 30, 0)));
        assert!(live_sessions(&st, t0()).is_empty(), "nothing runs");
        // A run: one session up to now, labelled by the list, and the log's with it make the day's total.
        start(&mut st, 1, t0());
        let live = live_sessions(&st, t0() + 900);
        assert_eq!(live, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), t0() + 900)]);
        assert_eq!(secs(&st.sessions) + secs(&live), day_total(&st, day, t0() + 900));
        // Held by idle: the part worked, once, up to where the input stopped.
        let last_input = t0() + 600;
        tick_on(&mut st, last_input + 300, Some(last_input), 5);
        let held = live_sessions(&st, last_input + 400);
        assert_eq!(held, vec![session(1, "Revisi landing page", Some("Studio Rana"), t0(), last_input)]);
        assert_eq!(secs(&st.sessions) + secs(&held), day_total(&st, day, last_input + 400));
        // Over a midnight a run is cut like the log's sessions: one per day.
        let mut late = state();
        start(&mut late, 2, at(23, 50, 0));
        let live = live_sessions(&late, at(23, 50, 0) + 1200);
        assert_eq!(live.len(), 2);
        assert_eq!((live[0].start, live[0].end), (at(23, 50, 0), at(23, 59, 59)));
        assert_eq!((live[1].start, live[1].end), (at(23, 50, 0) + 600, at(23, 50, 0) + 1200));
    }

    #[test]
    fn a_new_task_never_takes_an_id_with_logged_time() {
        // The highest id of the log is kept as sessions are logged (ids are keyed by time).
        let mut st = state();
        st.todos.push(todo(40, "Satu lagi", None));
        start(&mut st, 40, t0());
        pause(&mut st, t0() + 60);
        st.todos.retain(|t| t.id != 40);
        assert_eq!(st.log_max, 40);
        assert_eq!(store::next_id(&st.todos, st.log_max), 41);
    }
}
