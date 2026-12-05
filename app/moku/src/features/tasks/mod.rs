//! Feature `tasks`: the to-do list as a task list ("Mode tugas", 0.5).
//!
//! It owns the list: loading, saving, ids, the words of a new task and the limits ([`store`],
//! [`entry`]). The Today tab, the launcher's `todo` / `tugas`, `mokuctl todo add` and the AI context
//! all work on it through [`TasksState`]; the reminders stay in `today` and read it from here.
//! `[tasks] enabled` and `[today] enabled` do not depend on each other: the list is there for
//! whichever is on, and with `[tasks] enabled = false` it is simply the 0.4 to-do.
//!
//! Time is tracked here too: one task runs at a time, and each stretch of work becomes a session in
//! `worklog.jsonl`. The files and the rules are pure and tested ([`log`], [`track`], [`idle`],
//! [`focus`]); [`run`] is the life of a run as plain state changes that answer with [`Effect`]s; this
//! file carries those out: the actions, the one timer chain (only while a task runs), the lock and
//! sleep messages. Drive it with `mokuctl debug click tasks.start:<id>`, `tasks.pause` ... (see
//! [`on_action`]).
//!
//! The card ("Mode tugas"): a small pinned glass window in a corner of the screen ([`card`] draws its views,
//! [`place`] puts it in a corner, [`show`] decides when it is there and answers the pointer and the keyboard,
//! [`window`] is its Win32 window). `mokuctl debug click tasks.toggle` shows or hides it, `tasks.open` only shows it;
//! `tasks.debug_seed` makes sample tasks, `tasks.debug_mouse:<kind>:<x>:<y>` plays the pointer on it (see
//! [`show::on_debug`]).
//!
//! This file is the hub the rest of the feature registers into (the session log, the tracker, the
//! card ...): state, the shared accessors and the entry points other features call.

pub mod card;
pub mod entry;
pub mod focus;
pub mod idle;
pub mod log;
pub mod place;
pub mod report;
mod run;
pub(crate) mod show;
pub mod store;
pub mod track;
pub mod window;

use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
use moku_core::ipc::Request;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
use windows::Win32::UI::WindowsAndMessaging::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, WM_DWMCOMPOSITIONCHANGED, WM_HOTKEY, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK};

use crate::app::{App, Redraw, RunMode, TimerId};
use crate::i18n;
use crate::ipc_server::Reply;
use crate::registry::*;
use entry::Entry;
use log::Session;
use run::Effect;
pub(crate) use show::debug_json;
pub use store::{AddError, Todo};
use track::Run;

/// Key of the debounced save of `todo.json` (`App::save_later`).
const SAVE_KEY: &str = "tasks";
/// How often the island looks at the user while a task runs (idle poll; the checkpoint rides on it).
const POLL: Duration = Duration::from_secs(30);
/// An idle question nobody answers for this long is answered "Potong".
const QUESTION_SECS: u64 = 120;

#[derive(Default)]
pub struct TasksState {
    todos: Vec<Todo>,
    loaded: bool,
    /// The highest task id in the session log, read once when the list loads, so a new task never
    /// takes the id of one whose time is logged (`store::next_id`).
    log_max: u64,
    /// Every closed session of `worklog.jsonl`, oldest first, read when the list loads: the time on a
    /// task is a sum over these and the running one ([`track::spent`]).
    sessions: Vec<Session>,
    /// What runs, and the idle hold (see [`run`]).
    live: run::Live,
    /// The timers and the lock-screen registration that go with it.
    handles: Handles,
    /// What the card asks the user, if anything: it replaces the card's body until answered.
    pub question: Option<Question>,
    /// The task the focus timer is linked to (`tasks.focus`), see [`focus`].
    pub focus_link: Option<u64>,
    /// The card's window; it exists only while the card is shown ([`window`]).
    pub(crate) card: Option<window::CardWindow>,
    /// What the card is doing: pinned, expanded, its timers ([`show`]).
    pub(crate) ui: show::Ui,
    /// The report the card shows: its period, the client opened, the note of the last export ([`report`]).
    report: report::State,
}

/// A question for the user. Answers: `tasks.idle_cut` / `tasks.idle_keep` for [`Question::Idle`],
/// `tasks.resume` / `tasks.dismiss_resume` for [`Question::Resume`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    /// The user was away from `task` for `gap` seconds: cut them out ("Potong"), or keep them ("Tetap hitung").
    /// Unanswered for 2 minutes with the card on screen it is "Potong"; while the island is hidden it waits.
    Idle { task: u64, gap: i64 },
    /// A sleep or a lock stopped `task`: carry on with it?
    Resume { task: u64 },
}

/// What the island holds for the running side: nothing exists while no task runs.
#[derive(Default)]
struct Handles {
    /// The 30 s chain (idle poll + checkpoint).
    tick: Option<TimerId>,
    /// The 2 minute timer of an open idle question.
    answer: Option<TimerId>,
    /// `WTSRegisterSessionNotification` was done for the main window.
    watching: bool,
    /// Writes both files; keeps sessions that could not be appended and then guards the checkpoint.
    journal: log::Journal,
}

pub fn register(r: &mut Registry) {
    r.add_state(TasksState::default());
    r.on_config(on_config);
    r.on_start(on_start);
    r.on_exit(on_exit);
    r.on_event(on_event);
    r.on_action("tasks", on_action);
    // The card draws again after the island's flush (report actions and the run ask for `Redraw::All`); its hotkey.
    r.on_flush(show::on_flush);
    r.on_message(WM_HOTKEY, show::on_hotkey);
    // Sleep and the lock screen end the running session.
    r.on_message(WM_POWERBROADCAST, on_power);
    r.on_message(WM_WTSSESSION_CHANGE, on_session_change);
    // "Transparency effects" turned on or off, or the composition changed: the card takes the backdrop that fits.
    r.on_message(WM_SETTINGCHANGE, on_backdrop_change);
    r.on_message(WM_DWMCOMPOSITIONCHANGED, on_backdrop_change);
    // One handler per kind: the list is ours, `today` only reacts to its changes.
    r.add_ipc_handler(IpcKind::Todo, on_todo);
}

fn on_config(app: &mut App) {
    ensure_loaded(app);
    // `[tasks] enabled = false`: whatever ran is closed normally, nothing starts or is polled from now on.
    if !tracking(app) {
        apply(app, run::config_off);
    }
    // The hotkey, and the card, follow `[tasks]`.
    show::on_config(app);
}

/// The island starts: a checkpoint left by a crash, a power cut or an update closes as a session at its
/// `seen`. Only a normal island does this (`--state` / `--demo` run next to the real one and must not
/// touch its checkpoint). It runs even with `[tasks] enabled = false`: time that was tracked is never dropped.
fn on_start(app: &mut App) {
    if app.run_mode != RunMode::Interactive {
        return;
    }
    let leftover = log::read_run(&log::run_path());
    apply(app, |st, _| run::recover_leftover(st, leftover));
}

/// The island quits (tray, logoff, shutdown): the run closes at this moment, the card's window goes.
fn on_exit(app: &mut App) {
    if app.state::<TasksState>().loaded {
        apply(app, run::exit);
        // The last chance: sessions that still wait would otherwise be dropped (the next start recovers from
        // the old checkpoint, up to a minute short).
        retry_journal(app);
    }
    show::on_exit(app);
    if std::mem::take(&mut app.state_mut::<TasksState>().handles.watching) {
        // SAFETY: the main window still exists; the registration was made for it.
        let _ = unsafe { WTSUnRegisterSessionNotification(app.main_hwnd()) };
    }
}

fn on_event(app: &mut App, ev: &AppEvent) {
    match ev {
        // "Hapus semua data": the settings app deletes todo.json and the worklog right after.
        AppEvent::DataCleared => {
            app.cancel_save(SAVE_KEY);
            let st = app.state_mut::<TasksState>();
            st.todos.clear();
            st.loaded = true;
            st.log_max = 0;
            st.report = report::State::default();
            st.handles.journal = log::Journal::default(); // sessions still waiting are not written back
            let fx = run::cleared(st);
            exec(app, fx);
            show::on_event(app, ev);
        }
        // The focus timer moved on: the task it is linked to follows.
        AppEvent::Focus(phase) if tracking(app) => {
            let phase = *phase;
            apply(app, move |st, now| run::focus_event(st, phase, now));
        }
        // The island is back (full screen over, resumed): an idle question that waited unseen gets its 2 minutes now.
        AppEvent::Visibility(true) => {
            if matches!(app.state::<TasksState>().question, Some(Question::Idle { .. })) && app.state::<TasksState>().handles.answer.is_some() {
                arm_ask_timer(app);
            }
            show::on_event(app, ev);
        }
        // Everything else the card cares about (the island moving, hiding, pausing; the hotkeys).
        _ => show::on_event(app, ev),
    }
}

/// `tasks.<action>[:<id>]` (a click): the running side of the task list. The card, the Today tab and
/// `mokuctl debug click` all use these.
///
/// * `start:<id>` ▶ (the task that ran is closed), `pause` ⏸, `done:<id>` ✓ (closes it if it runs),
///   `undone:<id>`.
/// * `focus`: start the focus timer for the running task (the link, see [`focus`]).
/// * `idle_cut`, `idle_keep`: the answers to [`Question::Idle`]; `resume`, `dismiss_resume`: to
///   [`Question::Resume`].
/// * `report_kind:week|month`, `report_step:-1|1`, `report_client:<name>`, `report_export`: the report
///   ([`report`]).
/// * `toggle`, `pin`, `expand`, `collapse`, `add_open`, `add` (the card's field), `add_commit`, `add_start`,
///   `chip:<..>`, `pick_client:<name>`, `pick_estimate:<min>`, `report`, `back`: the card ([`show::on_action`]).
/// * `debug_seed`, `debug_mouse:<kind>:<x>:<y>`, `debug_question:<idle|resume|off>` (`MOKU_DEBUG=1`): sample
///   tasks, the pointer on the card's window, a question ([`show::on_debug`]).
///
/// With `[tasks] enabled = false` nothing starts (`start`, `focus`); finishing and opening tasks
/// again is the list's and works as in 0.4.
fn on_action(app: &mut App, ev: &ActionEvent) {
    // The card's own (its text field's edits and keys are not clicks).
    if show::on_action(app, ev) {
        return;
    }
    if ev.kind != ActionKind::Click {
        return;
    }
    let id = ev.arg().and_then(|a| a.parse::<u64>().ok());
    let on = tracking(app);
    match (ev.name(), id) {
        ("start", Some(id)) if on => apply(app, |st, now| run::start(st, id, now)),
        ("pause", _) => apply(app, run::pause),
        ("done", Some(id)) => apply(app, |st, now| run::done(st, id, now)),
        ("undone", Some(id)) => apply(app, |st, now| run::undone(st, id, now)),
        ("focus", _) if on && app.config().timer.enabled => apply(app, |st, _| run::focus_start(st)),
        ("idle_cut", _) => apply(app, |st, now| run::idle_answer(st, false, now)),
        ("idle_keep", _) => apply(app, |st, now| run::idle_answer(st, true, now)),
        ("resume", _) => apply(app, run::resume),
        ("dismiss_resume", _) => apply(app, |st, _| run::dismiss_resume(st)),
        ("report_kind", _) => report::on_kind(app, ev.arg()),
        ("report_step", _) => report::on_step(app, ev.arg()),
        ("report_client", _) => report::on_client(app, ev.arg()),
        ("report_export", _) => report::on_export(app),
        _ if show::on_debug(app, ev) => {}
        _ => {}
    }
}

/// The pointer on the card's window (`x`, `y` in DIP from its top-left corner).
fn on_card_mouse(app: &mut App, m: window::Mouse, x: f32, y: f32) {
    show::on_card_mouse(app, m, x, y);
}

fn on_backdrop_change(app: &mut App, _wp: WPARAM, _lp: LPARAM) {
    if let Some(card) = app.state_mut::<TasksState>().card.as_mut() {
        card.refresh_backdrop();
    }
}

/// Sleep (`PBT_APMSUSPEND`) closes the run at this moment; waking up (`PBT_APMRESUMEAUTOMATIC`) offers it
/// back instead of resuming silently.
fn on_power(app: &mut App, wp: WPARAM, _lp: LPARAM) {
    match wp.0 as u32 {
        PBT_APMSUSPEND if tracking(app) => apply(app, run::absent),
        // A run still live here means no suspend message closed it: it ends where it was last seen.
        PBT_APMRESUMEAUTOMATIC => apply(app, run::woke),
        _ => {}
    }
}

/// `WM_WTSSESSION_CHANGE`: locking the Windows session closes the run, unlocking offers it back.
fn on_session_change(app: &mut App, wp: WPARAM, _lp: LPARAM) {
    match wp.0 as u32 {
        WTS_SESSION_LOCK if tracking(app) => apply(app, run::absent),
        WTS_SESSION_UNLOCK => apply(app, |st, _| run::back(st)),
        _ => {}
    }
}

// ---- carrying out what `run` asked for --------------------------------------------------------

/// Change the running side of the state with one of [`run`]'s functions, then carry out its effects.
fn apply(app: &mut App, change: impl FnOnce(&mut TasksState, i64) -> Vec<Effect>) {
    ensure_loaded(app);
    let effects = change(app.state_mut::<TasksState>(), unix_now());
    exec(app, effects);
}

/// Carry out effects in order: the order of the files is what keeps a crash harmless (see [`run`]).
fn exec(app: &mut App, effects: Vec<Effect>) {
    // Sessions a failed append left waiting are written now (after a pause nothing else would try until the next tick).
    retry_journal(app);
    for effect in effects {
        match effect {
            // The journal keeps the order safe when a write fails (see `log::Journal`).
            Effect::Append(parts) => app.state_mut::<TasksState>().handles.journal.append(&log::path(), parts),
            Effect::WriteRun(run) => app.state::<TasksState>().handles.journal.write_run(&log::run_path(), &run),
            Effect::ClearRun => app.state::<TasksState>().handles.journal.clear_run(&log::run_path()),
            Effect::Redraw => app.request_redraw(Redraw::All),
            Effect::ListChanged => changed(app),
            Effect::Arm => arm(app),
            Effect::Disarm => {
                if let Some(t) = app.state_mut::<TasksState>().handles.tick.take() {
                    app.cancel_timer(t);
                }
            }
            Effect::AskTimer => arm_ask_timer(app),
            Effect::CancelAskTimer => cancel_ask_timer(app),
            Effect::WatchSession => watch_session(app),
            Effect::StartFocusTimer => app.dispatch_action("timer.focus", ActionKind::Click),
        }
    }
    // A task started or stopped, a question opened or closed: the card is shown, hidden or drawn again.
    show::sync(app);
}

/// Try again for the sessions that could not be appended to `worklog.jsonl` (nothing to do when none wait).
fn retry_journal(app: &mut App) {
    app.state_mut::<TasksState>().handles.journal.retry(&log::path());
}

/// The 30 s chain on, unless it is.
fn arm(app: &mut App) {
    if app.state::<TasksState>().handles.tick.is_none() {
        let id = app.every(POLL, tick);
        app.state_mut::<TasksState>().handles.tick = Some(id);
    }
}

/// The 2 minutes of an open idle question start now.
fn arm_ask_timer(app: &mut App) {
    cancel_ask_timer(app);
    let id = app.after(Duration::from_secs(QUESTION_SECS), ask_timer_due);
    app.state_mut::<TasksState>().handles.answer = Some(id);
}

fn cancel_ask_timer(app: &mut App) {
    if let Some(t) = app.state_mut::<TasksState>().handles.answer.take() {
        app.cancel_timer(t);
    }
}

/// The question went unanswered for 2 minutes: "Potong", unless nobody could see it (the island is hidden: a
/// full-screen call, a pause), then the timer is armed again, the same shape as the card's grace. Coming
/// back shows the question and starts its 2 minutes anew ([`on_event`]).
fn ask_timer_due(app: &mut App) {
    app.state_mut::<TasksState>().handles.answer = None;
    match run::ask_expiry(app.is_hidden()) {
        run::AskExpiry::Wait => arm_ask_timer(app),
        run::AskExpiry::Cut => apply(app, |st, now| run::idle_answer(st, false, now)),
    }
}

/// Every 30 s while a task runs: has the user left (or come back), and is the checkpoint due? Windows is
/// asked when the user last typed only when the answer matters.
fn tick(app: &mut App) {
    let now = unix_now();
    let minutes = app.config().tasks.idle_minutes;
    retry_journal(app);
    let last_input = run::polls_input(app.state::<TasksState>(), minutes).then(|| idle::last_input_unix(now)).flatten();
    let effects = run::tick(app.state_mut::<TasksState>(), now, last_input, minutes);
    exec(app, effects);
}

/// Ask Windows for lock / unlock messages on the main window: once, when the first task starts (there
/// is nothing to receive them for before).
fn watch_session(app: &mut App) {
    if app.state::<TasksState>().handles.watching {
        return;
    }
    // SAFETY: the main window outlives every run; it is unregistered on exit.
    match unsafe { WTSRegisterSessionNotification(app.main_hwnd(), NOTIFY_FOR_THIS_SESSION) } {
        Ok(()) => app.state_mut::<TasksState>().handles.watching = true,
        Err(e) => log_warn!("tasks: cannot watch lock and unlock: {e}"),
    }
}

pub(crate) fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(crate) fn now_local() -> NaiveDateTime {
    Local::now().naive_local()
}

// ---- the list ---------------------------------------------------------------------------------

/// Read `todo.json` and `worklog.jsonl` the first time they are needed (the island starts, or another
/// feature asks first). Done tasks past their 30 days leave the list here, and old done tasks get their
/// `done_at` stamp. The highest task id of the log is kept so a new task never takes one that has time.
pub(crate) fn ensure_loaded(app: &mut App) {
    if app.state::<TasksState>().loaded {
        return;
    }
    let mut todos = store::load_todos(&moku_core::paths::todo_file());
    let pruned = store::prune_done(&mut todos, unix_now());
    let sessions = log::read(&log::path());
    let st = app.state_mut::<TasksState>();
    st.todos = todos;
    st.loaded = true;
    st.log_max = log::max_task(&sessions);
    st.sessions = sessions;
    if pruned {
        save(app);
    }
}

/// The list as it is now (empty until it was loaded: `ensure_loaded`, or `todos_mut`).
pub fn todos(app: &App) -> &[Todo] {
    &app.state::<TasksState>().todos
}

/// The list to change; loads it first. Call [`changed`] after a change.
pub(crate) fn todos_mut(app: &mut App) -> &mut Vec<Todo> {
    ensure_loaded(app);
    &mut app.state_mut::<TasksState>().todos
}

/// Save the list soon (debounced, written off the UI thread; flushed on exit).
pub(crate) fn save(app: &mut App) {
    app.save_later(SAVE_KEY, |app| Some((moku_core::paths::todo_file(), store::todos_json(&app.state::<TasksState>().todos))));
}

/// The list changed: save it, close the run of a task that is gone or done, and let the Today tab and
/// its reminders catch up.
pub(crate) fn changed(app: &mut App) {
    save(app);
    let effects = run::list_changed(app.state_mut::<TasksState>(), unix_now());
    exec(app, effects);
    super::today::todos_changed(app);
}

// ---- time -------------------------------------------------------------------------------------

/// Is the card on screen? `running` already counts the 10 s after the last task stopped (the caller's
/// grace); `shell_hidden` is the island itself being hidden (paused, a full-screen app, an app of
/// `island.hide_apps` in front, a capture): it always wins, a question included.
pub fn should_show(enabled: bool, pinned: bool, user_hidden: bool, running: bool, shell_hidden: bool, question: bool) -> bool {
    enabled && !shell_hidden && (question || (!user_hidden && (pinned || running)))
}

/// Does this island track time? (`[tasks] enabled`; off: nothing starts, is polled or is written.)
pub(crate) fn tracking(app: &App) -> bool {
    app.config().tasks.enabled
}

/// The task that runs now.
pub fn running(app: &App) -> Option<u64> {
    app.state::<TasksState>().live.tracker.running()
}

/// The task whose run idle is holding until the user answers its question (it does not run meanwhile).
pub(crate) fn held(app: &App) -> Option<u64> {
    run::held_task(app.state::<TasksState>())
}

/// The running session (`None` while nothing runs; also `None` while idle holds the run until its question
/// is answered). Add time up with [`spent`] and [`day_total`], not from this and [`sessions`]: they also
/// count the part of a run that idle holds.
pub fn current_run(app: &App) -> Option<&Run> {
    app.state::<TasksState>().live.tracker.run()
}

/// Every closed session, oldest first.
pub fn sessions(app: &App) -> &[Session] {
    &app.state::<TasksState>().sessions
}

/// Seconds spent on a task: its logged sessions, the running one and the part idle holds (`now` in Unix seconds).
pub fn spent(app: &App, task: u64, now: i64) -> i64 {
    run::spent(app.state::<TasksState>(), task, now)
}

/// Seconds worked on a local day, over all tasks: logged, running and held.
pub fn day_total(app: &App, day: NaiveDate, now: i64) -> i64 {
    run::day_total(app.state::<TasksState>(), day, now)
}

/// Add a task from words (the card's and the Today tab's fields, the launcher, `mokuctl todo add`):
/// `Revisi landing page @Studio_Rana ~3j jam 4`, see [`entry`]. Returns its id, or why it was
/// refused (the caller keeps the typed text and shows [`AddError::text`]).
pub fn add(app: &mut App, text: &str) -> Result<u64, AddError> {
    ensure_loaded(app);
    let e = read_words(app, text);
    add_entry(app, e)
}

/// Add a task that was read already (the card's field and chips). Returns its id, or why it was refused.
pub(crate) fn add_entry(app: &mut App, e: Entry) -> Result<u64, AddError> {
    ensure_loaded(app);
    let st = app.state_mut::<TasksState>();
    let id = store::add(&mut st.todos, st.log_max, &e, unix_now())?;
    changed(app);
    Ok(id)
}

/// The words of a task as this island reads them: everything in [`entry`] while `[tasks] enabled`, only
/// the due time (the 0.4 to-do) when it is off.
pub(crate) fn read_words(app: &App, text: &str) -> Entry {
    read_with(extracts_words(app), text, now_local())
}

/// [`read_words`] with the rule (`extract` = `[tasks] enabled`) and the clock given: what [`add`] reads, and what
/// the previews (the launcher's row) must show.
pub(crate) fn read_with(extract: bool, text: &str, now: NaiveDateTime) -> Entry {
    if extract { entry::parse(text, now) } else { entry::parse_due_only(text, now) }
}

/// Does this island pull `@client` and `~estimate` out of the words? (`[tasks] enabled`)
pub(crate) fn extracts_words(app: &App) -> bool {
    app.config().tasks.enabled
}

fn on_todo(app: &mut App, req: Request, reply: Reply) {
    let Request::Todo { add: text } = req else { return };
    match add(app, &text) {
        Ok(_) => reply.ok(),
        Err(e) => reply.error(e.text()),
    }
}

// ---- the AI context ---------------------------------------------------------------------------

/// Read-only view for "Tanya AI" (`features/ai`), asked only when the user turned that source on:
/// the tasks that are not done yet, each as one line with its due time when it has one (see
/// [`ai_todo_line`]), and the weather as `(°C, WMO code)` (the Today feature's). Reads the list from
/// disk when nothing loaded it yet.
pub fn ai_view(app: &App) -> (Vec<String>, Option<(f64, i64)>) {
    let st = app.state::<TasksState>();
    let todos = if st.loaded { st.todos.clone() } else { store::load_todos(&moku_core::paths::todo_file()) };
    let (now, english) = (Local::now(), i18n::is_english());
    let open = todos.into_iter().filter(|t| !t.done).map(|t| ai_todo_line(&t.text, t.due, now, english)).collect();
    (open, super::today::weather_reading(app))
}

/// The longest line the AI context keeps per to-do (`features/ai/context.rs` cuts at 80).
const AI_TODO_CHARS: usize = 80;

/// One open to-do as the AI reads it: the title, then the due time in brackets when it has one,
/// `Kirim laporan (tenggat 09:00)` for today and `... (due 2026-11-26 09:00)` for another day (the
/// context already tells it today's date). The title is cut first, so a long one never pushes the
/// due time out of the context's own length cap. Pure.
pub(crate) fn ai_todo_line(text: &str, due: Option<i64>, now: DateTime<Local>, english: bool) -> String {
    let title = moku_core::aimem::clean(text);
    let Some(due) = due.and_then(|d| Local.timestamp_opt(d, 0).single()) else {
        return title;
    };
    let when = if due.date_naive() == now.date_naive() { due.format("%H:%M").to_string() } else { due.format("%Y-%m-%d %H:%M").to_string() };
    let suffix = format!(" ({} {when})", if english { "due" } else { "tenggat" });
    let room = AI_TODO_CHARS.saturating_sub(suffix.chars().count());
    let title = if title.chars().count() > room { format!("{}…", title.chars().take(room.saturating_sub(1)).collect::<String>()) } else { title };
    format!("{title}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_show_table() {
        // (enabled, pinned, user_hidden, running, shell_hidden, question) -> shown
        let table = [
            // Nothing wants it up.
            ((true, false, false, false, false, false), false),
            // A task runs (or ran a moment ago): up. Pinned: up without one.
            ((true, false, false, true, false, false), true),
            ((true, true, false, false, false, false), true),
            ((true, true, false, true, false, false), true),
            // The user hid it: down, pinned or running.
            ((true, true, true, true, false, false), false),
            ((true, false, true, true, false, false), false),
            ((true, true, true, false, false, false), false),
            // A question comes up even over the user's hiding; nothing else answers it.
            ((true, false, true, false, false, true), true),
            ((true, false, false, false, false, true), true),
            // Switched off: never.
            ((false, true, false, true, false, true), false),
            // The island hidden (paused, full screen, an app of hide_apps): always down, a question too.
            ((true, true, false, true, true, true), false),
            ((true, false, false, true, true, false), false),
            ((true, false, false, false, true, true), false),
        ];
        for ((enabled, pinned, user_hidden, running, shell_hidden, question), want) in table {
            assert_eq!(should_show(enabled, pinned, user_hidden, running, shell_hidden, question), want, "enabled {enabled} pinned {pinned} user_hidden {user_hidden} running {running} shell_hidden {shell_hidden} question {question}");
        }
    }

    #[test]
    fn the_ai_sees_open_todos_with_their_due_time() {
        let at = |y, mo, d, h, mi| Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap();
        let now = at(2026, 11, 25, 8, 0);
        let ts = |dt: chrono::DateTime<Local>| Some(dt.timestamp());
        // No due time: just the title (cleaned), as before.
        assert_eq!(ai_todo_line("  Beli\tkopi ", None, now, false), "Beli kopi");
        // Today: the clock only. Another day: the date as well. The word follows the language.
        assert_eq!(ai_todo_line("Kirim laporan", ts(at(2026, 11, 25, 9, 0)), now, false), "Kirim laporan (tenggat 09:00)");
        assert_eq!(ai_todo_line("Send report", ts(at(2026, 11, 26, 15, 30)), now, true), "Send report (due 2026-11-26 15:30)");
        // A long title is cut, never the due time, and the line stays within the context's cap.
        let long = ai_todo_line(&"x".repeat(300), ts(at(2026, 11, 26, 9, 0)), now, true);
        assert!(long.ends_with("(due 2026-11-26 09:00)") && long.contains('…'), "{long}");
        assert!(long.chars().count() <= AI_TODO_CHARS, "{}", long.chars().count());
        // An unusable timestamp is no due time.
        assert_eq!(ai_todo_line("a", Some(i64::MAX), now, true), "a");
    }
}
