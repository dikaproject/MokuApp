//! The life of the task card: when it is on screen, where, in which view, and how it answers the
//! pointer, the keyboard and the clock.
//!
//! * **Visible** ([`super::should_show`]): while `[tasks] enabled`, the island itself is on screen, and either a
//!   question is open, or the user did not hide the card and it is pinned, or a task runs (or ran in the
//!   last 10 s: the grace before it hides by itself). A task starting shows it ([`Ui::user_hidden`]
//!   follows `[tasks] auto_show`); the hotkey, the island's pill, the tray menu and the launcher toggle it.
//!   The window exists only while the card is shown: hiding drops it.
//! * **Place**: a corner of the island's monitor ([`super::place`]), re-placed when the view changes size,
//!   when the island moves to another monitor or DPI, and snapped to the nearest corner after a drag
//!   (the corner is saved to `[tasks] corner`).
//! * **Pointer**: the card expands 150 ms after the pointer comes (or on a click on its header) and falls
//!   back 600 ms after it leaves, unless it is pinned, the text field has the keyboard or it is dragged.
//!   A press on a button counts when the release is on the same button; a press on the header or the empty
//!   part of the card that moves more than 4 px drags the card.
//! * **Keyboard**: only the text field takes it, after the user's click into it ([`begin_typing`]); Enter,
//!   Esc and a click outside give the foreground back.
//! * **Clock**: while a task runs and the card (or the island's pill) shows it, one timer chain redraws on
//!   the minute the clock changes on, each second only while the card is expanded ([`tick_delay`]). Nothing
//!   ticks while no task runs.
//!
//! The decisions are pure and tested ([`super::should_show`], [`view_of`], [`may_collapse`], [`tick_delay`]);
//! the rest carries them out on the window.

use std::time::{Duration, Instant};

use moku_core::config::Animations;
use moku_core::hotkey::Slot;
use windows::Win32::Foundation::{LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use super::card::{self, Chip, FIELD, View};
use super::entry::{self, Entry, Part};
use super::place;
use super::window::{self, CardWindow, Mouse};
use super::{Question, TasksState};
use crate::activity::{Activity, priority};
use crate::app::{App, Redraw, RunMode, TimerId};
use crate::hotkeys::Outcome;
use crate::i18n::tr;
use crate::registry::*;
use crate::shell::monitors::IRect;
use crate::ui::text_edit::Key;
use crate::ui::{Kind, Node, color, text, text_input};

const HOTKEY_ID: i32 = 123;
/// Priority of the island's pill for a task that runs while the card is hidden (below music, above the heads-up).
pub const PILL_PRIORITY: u8 = priority::HEADS_UP + 5;
/// The pointer must rest this long on the compact card before it expands.
const HOVER_MS: u64 = 150;
/// The card falls back this long after the pointer left.
const LEAVE_MS: u64 = 600;
/// After a task was added from the field the card stays open this long (the pointer away), so the new row is seen.
const SHOW_ADDED_MS: u64 = 2200;
/// A card that showed itself for a task hides this long after the last one stopped (unless pinned).
const GRACE_SECS: u64 = 10;
/// The graphics device gives back what the card's pictures used this long after the card shrank or went away
/// (the compositor lets go of a surface a moment after it is dropped) ...
const TRIM_SETTLE_MS: u64 = 2000;
/// ... and at most this often; a request inside that window waits for its end.
const TRIM_EVERY_SECS: u64 = 30;
/// A press that moves more than this many physical px on the header drags the card.
const DRAG_PX: i32 = 4;
/// The edge of the work area the card keeps clear (DIP).
const MARGIN_DIP: f32 = 12.0;
/// A timer fires a little after the second it is aimed at, never before.
const SLACK_MS: u64 = 30;
/// The invented tasks of `tasks.debug_seed` (title, the words that give the client, estimate or time).
const SAMPLE_TASKS: [(&str, &str); 4] = [("Desain logo", "@Kopi_Senja ~2j"), ("Revisi landing page", "@Studio_Rana ~3j"), ("Balas email klien", "jam 16.00"), ("Rapikan arsip", "")];

// ---- the decisions (pure) ---------------------------------------------------------------------

/// Which view the state asks for: a question replaces everything until answered.
pub fn view_of(question: bool, report: bool, adding: bool, expanded: bool) -> View {
    if question {
        View::Question
    } else if report {
        View::Report
    } else if adding {
        View::Adding
    } else if expanded {
        View::Expanded
    } else {
        View::Compact
    }
}

/// May the card fall back to the compact one now that the pointer left? Not while it is pinned, the text
/// field has the keyboard, a question is open or the card is being dragged.
pub fn may_collapse(pinned: bool, typing: bool, question: bool, dragging: bool) -> bool {
    !(pinned || typing || question || dragging)
}

/// How long until the clock changes: to the next second (`per_second`, the expanded card) or the next
/// whole minute of the running task (`spent_secs` so far), `subsec_ms` into the current second, plus a
/// little slack so the timer never fires early. Pure.
pub fn tick_delay(spent_secs: i64, subsec_ms: u32, per_second: bool) -> Duration {
    let into = u64::from(subsec_ms.min(999));
    let secs = if per_second { 1 } else { 60 - spent_secs.rem_euclid(60) as u64 };
    Duration::from_millis(secs * 1000 - into + SLACK_MS)
}

/// Must the clock chain be aimed again? `have`: what it is aimed at now, the cadence (`true`: every second) and
/// the task it counts. `wanted` is the cadence the view asks for and `running` the task that runs. The chain
/// lands on the next whole minute *of its task* ([`tick_delay`]), so another task needs a new aim even at the
/// same cadence. Pure.
pub fn tick_needs_aim(have: Option<(bool, u64)>, wanted: Option<bool>, running: Option<u64>) -> bool {
    have != wanted.zip(running)
}

/// Who asks for the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// `tasks.toggle`, from the hotkey, the island's pill and the tray menu: show the card, or hide it when it is up.
    Toggle,
    /// `tasks.open`, from the launcher's "Buka kartu tugas": show the card; one that is up stays as it is.
    Open,
}

/// What an [`Ask`] does to the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Nothing,
    Hide,
    /// Come up. `list`: nothing runs to keep it up, so it stays (pinned) until the user hides it, open on the list.
    Show { list: bool },
}

/// `visible`: the card is up now. `idle`: no task runs. Pure.
pub fn asked(ask: Ask, visible: bool, idle: bool) -> Change {
    match (visible, ask) {
        (true, Ask::Toggle) => Change::Hide,
        (true, Ask::Open) => Change::Nothing,
        (false, _) => Change::Show { list: idle },
    }
}

/// What a change of "does a task run" does to the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunChange {
    /// Nothing changed.
    Same,
    /// A task started: `user_hidden` is the card's new "the user hid it". With `[tasks] auto_show` the card
    /// comes up; without it the island's pill says a task runs (a card that is up stays up).
    Started { user_hidden: bool },
    /// The last task stopped: the card hides after the grace (`grace`), if it was up and is not pinned.
    Stopped { grace: bool },
    /// The same task runs again after the idle question was answered: it never stopped as far as the user is
    /// concerned, so the card is as they left it (a card they hid stays hidden); only the grace ends.
    Resumed,
}

/// `was` / `running`: a task ran at the last look / runs now. `resumed`: the task that runs now is the one idle
/// was holding at the last look (the idle question was just answered). Pure.
pub fn run_change(was: bool, running: bool, resumed: bool, auto_show: bool, shown: bool, pinned: bool) -> RunChange {
    match (was, running) {
        (false, true) if resumed => RunChange::Resumed,
        (false, true) => RunChange::Started { user_hidden: !auto_show && !shown },
        (true, false) => RunChange::Stopped { grace: shown && !pinned },
        _ => RunChange::Same,
    }
}

/// The first list row on screen after the wheel turned `notches` (positive = up, towards the start of the
/// list), for a list of `rows` of which `visible` show. Never past either end. Pure.
pub fn scrolled(first: usize, notches: f32, rows: usize, visible: usize) -> usize {
    let max = rows.saturating_sub(visible) as i64;
    let step = notches.abs().ceil().max(1.0) as i64 * if notches > 0.0 { -1 } else { 1 };
    (first as i64 + step).clamp(0, max) as usize
}

/// What the field and the chips say together: a client, an estimate or a time typed in the words wins over a chip.
pub fn merged(words: Entry, d: &Draft) -> Entry {
    Entry { client: words.client.or_else(|| d.client.clone()), estimate_min: words.estimate_min.or(d.estimate_min), due: words.due.or(d.due), ..words }
}

/// How long until the graphics device may be trimmed: after the settle time, and not before `TRIM_EVERY_SECS` have
/// passed since the last trim (`since_last`, `None` = never trimmed). Pure.
pub fn trim_wait(since_last: Option<Duration>) -> Duration {
    let settle = Duration::from_millis(TRIM_SETTLE_MS);
    let every = Duration::from_secs(TRIM_EVERY_SECS);
    settle.max(since_last.map_or(Duration::ZERO, |s| every.saturating_sub(s)))
}

/// Did the picture shrink so much that the surface it had is worth giving back? (`was`, `now`: pixels.) Pure.
pub fn shrank(was: u64, now: u64) -> bool {
    was >= now.saturating_mul(2).max(1)
}

/// The pointer rests where the card came to it (the card appeared, grew or moved under it): that is not the
/// pointer coming to the card, so it does not open it. `placed_under` is where the pointer was when the card
/// was last put in place. Pure.
pub fn is_passive(cursor: (i32, i32), placed_under: Option<(i32, i32)>) -> bool {
    placed_under == Some(cursor)
}

/// The pointer is over a header or the empty part of the card (a press there drags it).
fn draggable(action: Option<&str>) -> bool {
    matches!(action, None | Some("tasks.head") | Some("tasks.bg"))
}

// ---- state ------------------------------------------------------------------------------------

/// What the add field's chips hold (words typed in the field win over them).
#[derive(Default)]
pub struct Draft {
    client: Option<String>,
    estimate_min: Option<u32>,
    due: Option<i64>,
}

#[derive(Default)]
struct Timers {
    hover: Option<TimerId>,
    leave: Option<TimerId>,
    grace: Option<TimerId>,
    /// The clock chain, whether it ticks every second, and the task whose minute it is aimed at.
    tick: Option<(TimerId, bool, u64)>,
    trim: Option<TimerId>,
}

/// A press on the card: where, on what, and whether it became a drag.
struct Press {
    hit: Option<String>,
    /// The cursor when the button went down (screen, physical px).
    from: (i32, i32),
    /// The card's rectangle then.
    at: RECT,
    dragging: bool,
}

/// What is on screen: kept to draw again only when it changed.
struct Shown {
    node: Node,
    rect: IRect,
    scale: f32,
    /// Pixels of the picture (a smaller one next time gives the big surface back, see [`request_trim`]).
    area: u64,
    /// List rows there are, and how many show (the wheel's limits).
    rows: usize,
    visible: usize,
}

#[derive(Default)]
pub struct Ui {
    pub(super) pinned: bool,
    /// The user hid the card (hotkey, pill, tray): a running task does not bring it back until the user asks or
    /// a task starts (with `[tasks] auto_show`).
    user_hidden: bool,
    expanded: bool,
    adding: bool,
    report: bool,
    /// The first list row on screen.
    pub(super) scroll: usize,
    picker: Option<Chip>,
    draft: Draft,
    /// Why the last add failed, under the field.
    error: Option<String>,
    inside: bool,
    /// A click folded the card with the pointer still on it: no hover expand until the pointer left.
    no_hover: bool,
    press: Option<Press>,
    /// A task ran at the last look (the start and the stop of one are what the card reacts to).
    was_running: bool,
    /// The task idle was holding at the last look (its question not answered yet).
    was_held: Option<u64>,
    /// The last task stopped less than [`GRACE_SECS`] ago.
    grace: bool,
    timers: Timers,
    shown: Option<Shown>,
    /// The action being dispatched is the user's own click on the card (the field may take the keyboard).
    from_pointer: bool,
    /// Where the pointer was when the window was last put in place ([`is_passive`]).
    moved_under: Option<(i32, i32)>,
    /// The hotkey registered now.
    hotkey: Option<String>,
    /// When the graphics device was last trimmed.
    trimmed: Option<Instant>,
}

fn ui(app: &App) -> &Ui {
    &app.state::<TasksState>().ui
}

fn ui_mut(app: &mut App) -> &mut Ui {
    &mut app.state_mut::<TasksState>().ui
}

fn visible(app: &App) -> bool {
    app.state::<TasksState>().card.is_some()
}

fn typing(app: &App) -> bool {
    app.focused_input() == Some(FIELD)
}

fn current_view(app: &App) -> View {
    let (u, q) = (ui(app), app.state::<TasksState>().question.is_some());
    view_of(q, u.report, u.adding, u.expanded)
}

fn cancel(app: &mut App, t: Option<TimerId>) {
    if let Some(t) = t {
        app.cancel_timer(t);
    }
}

// ---- when it is there -------------------------------------------------------------------------

/// Bring the card in line with the state: create or drop its window, redraw it, keep the island's pill and
/// the clock's timer right. Call after anything that changes what should show (the run, the question, the
/// island's visibility, the config).
pub(super) fn sync(app: &mut App) {
    if app.run_mode != RunMode::Interactive || app.hit_hwnd().is_none() {
        return;
    }
    super::ensure_loaded(app);
    let on = super::tracking(app);
    let running = super::running(app).is_some();
    follow_run(app, running);
    let (u, question) = (ui(app), app.state::<TasksState>().question.is_some());
    let want = super::should_show(on, u.pinned, u.user_hidden, running || u.grace, app.is_hidden(), question);
    match (want, visible(app)) {
        (true, false) => open_window(app),
        (false, true) => close_window(app),
        (true, true) => refresh(app),
        (false, false) => {}
    }
    update_pill(app);
    update_tick(app);
}

/// A task started or the last one stopped.
fn follow_run(app: &mut App, running: bool) {
    let held = super::held(app);
    let was = std::mem::replace(&mut ui_mut(app).was_running, running);
    let was_held = std::mem::replace(&mut ui_mut(app).was_held, held);
    let resumed = was_held.is_some() && was_held == super::running(app);
    let change = run_change(was, running, resumed, app.config().tasks.auto_show, visible(app), ui(app).pinned);
    match change {
        RunChange::Same => {}
        RunChange::Resumed => {
            let t = ui_mut(app).timers.grace.take();
            cancel(app, t);
            ui_mut(app).grace = false;
        }
        RunChange::Started { user_hidden } => {
            let t = ui_mut(app).timers.grace.take();
            cancel(app, t);
            let u = ui_mut(app);
            u.grace = false;
            u.user_hidden = user_hidden;
        }
        RunChange::Stopped { grace } => {
            if grace {
                ui_mut(app).grace = true;
                let t = ui_mut(app).timers.grace.take();
                cancel(app, t);
                arm_grace(app);
            }
        }
    }
}

/// The card hides itself [`GRACE_SECS`] after the last task stopped: unless the pointer is on it or the field has
/// the keyboard (then it waits another round, the user is using it).
fn arm_grace(app: &mut App) {
    let id = app.after(Duration::from_secs(GRACE_SECS), |app| {
        ui_mut(app).timers.grace = None;
        if visible(app) && (ui(app).inside || typing(app)) && !ui(app).pinned {
            return arm_grace(app);
        }
        ui_mut(app).grace = false;
        sync(app);
    });
    ui_mut(app).timers.grace = Some(id);
}

fn open_window(app: &mut App) {
    let (owner, scale, material) = (app.main_hwnd(), app.scale(), app.config().appearance.material);
    let (compositor, gfx) = (app.scene.compositor(), app.scene.gfx.share());
    match CardWindow::create(owner, scale, material, compositor, gfx) {
        Ok(c) => app.state_mut::<TasksState>().card = Some(c),
        Err(e) => return log_warn!("tasks: cannot create the card window: {e}"),
    }
    let u = ui_mut(app);
    u.shown = None;
    u.inside = false;
    refresh(app);
}

/// Drop the window: nothing of the card stays resident. The keyboard goes back first.
fn close_window(app: &mut App) {
    if typing(app) {
        app.blur_input();
    }
    app.state_mut::<TasksState>().card = None;
    let (hover, leave) = (ui_mut(app).timers.hover.take(), ui_mut(app).timers.leave.take());
    cancel(app, hover);
    cancel(app, leave);
    let u = ui_mut(app);
    u.shown = None;
    u.inside = false;
    u.no_hover = false;
    u.moved_under = None;
    u.press = None;
    u.expanded = false;
    u.adding = false;
    u.report = false;
    u.picker = None;
    u.scroll = 0;
    u.error = None;
    // The graphics device frees what the card's pictures used (the card's own text caches went with the window).
    request_trim(app);
}

/// Ask for the graphics device to give back what the card's pictures used: a moment after the card shrank or
/// went away, at most every `TRIM_EVERY_SECS`; one request waits for the other. When the timer fires and a
/// big view is on screen again the request is dropped (that view is using the memory; the next shrink or
/// hide asks again). A compact card still shows: the device is trimmed under it, which frees only what no
/// picture uses any more.
fn request_trim(app: &mut App) {
    if ui(app).timers.trim.is_some() {
        return;
    }
    let wait = trim_wait(ui(app).trimmed.map(|t| t.elapsed()));
    let id = app.after(wait, |app| {
        ui_mut(app).timers.trim = None;
        if visible(app) && current_view(app) != View::Compact {
            return;
        }
        if let Some(c) = app.state::<TasksState>().card.as_ref() {
            c.forget_text();
        }
        app.scene.gfx.trim();
        ui_mut(app).trimmed = Some(Instant::now());
    });
    ui_mut(app).timers.trim = Some(id);
}

/// The island's rectangle the top corners keep clear of: its resting pill (nothing while its panel is open).
fn island_rect(app: &App) -> IRect {
    if app.is_panel_open() { IRect::default() } else { app.home_rect().unwrap_or_default() }
}

/// Draw the card's view as it is now and put the window where it belongs. Does nothing when the picture
/// and the place are what is on screen already.
pub(super) fn refresh(app: &mut App) {
    if !visible(app) {
        return;
    }
    let view = current_view(app);
    let model = card::model(app, view);
    let node = card::node(&model);
    let scale = app.scale();
    let work = IRect::from_rect(window::work_area(app.shell.target.mon.to_rect()));
    let margin = (MARGIN_DIP * scale).round() as i32;
    let island = island_rect(app);
    let corner = app.config().tasks.corner;
    let blink = app.animations() != Animations::Off;
    let want_ime = typing(app);
    let st = app.state_mut::<TasksState>();
    let dragging = st.ui.press.as_ref().is_some_and(|p| p.dragging);
    if let Some(s) = &st.ui.shown
        && s.node == node
        && s.scale == scale
        && !dragging
        && s.rect.w() > 0
    {
        return;
    }
    let Some(card) = st.card.as_mut() else { return };
    card.set_scale(scale);
    card.set_blink(blink);
    card.set_panel(view != View::Compact);
    let (w, h) = card.measure(&node, card::W);
    // Never taller than the room above the taskbar.
    let h = h.min(((work.h() - 2 * margin) as f32 / scale).max(card::size(View::Compact, 0).1));
    if let Err(e) = card.present(&node, w, h) {
        return log_warn!("tasks: cannot draw the card: {e}");
    }
    let size = window::px_size(w, h, scale);
    let rect = if dragging {
        // A card in the user's hand stays where the hand has it; only its size follows.
        let r = card.rect();
        IRect::new(r.left, r.top, r.left + size.0, r.top + size.1)
    } else {
        place::rect_for(corner, work, size, island, margin)
    };
    if st.ui.shown.as_ref().map(|s| (s.rect, s.scale)) != Some((rect, scale)) {
        card.show(rect.to_rect());
        st.ui.moved_under = Some(cursor());
    }
    if want_ime && let Some(c) = card.caret_rect() {
        crate::shell::keyboard::place_ime(card.hwnd(), c, scale, 0);
    }
    let area = u64::from(size.0.unsigned_abs()) * u64::from(size.1.unsigned_abs());
    let was = st.ui.shown.as_ref().map_or(0, |s| s.area);
    st.ui.shown = Some(Shown { node, rect, scale, area, rows: model.rows.len(), visible: model.visible().len() });
    // Folded from a tall view: the old picture's surface is given back (and the text of that view forgotten).
    if shrank(was, area) {
        if let Some(c) = app.state::<TasksState>().card.as_ref() {
            c.forget_text();
        }
        request_trim(app);
    }
    update_tick(app);
}

// ---- the island's pill ------------------------------------------------------------------------

/// A task runs and the card is not up: the island says so (dot, the task, the clock) and a click shows the card.
fn update_pill(app: &mut App) {
    let want = super::tracking(app) && super::running(app).is_some() && !visible(app);
    match (want, app.has_activity("tasks.run")) {
        // Not busy: a running task does not make an auto-hidden island come up or stay up (the spec).
        (true, false) => app.set_activity(Activity::persistent("tasks.run", PILL_PRIORITY, pill).not_busy()),
        (false, true) => app.clear_activity("tasks.run"),
        _ => {}
    }
}

fn pill(app: &App) -> Node {
    let now = super::unix_now();
    let (title, spent) = match super::running(app) {
        Some(id) => (super::todos(app).iter().find(|t| t.id == id).map(|t| t.text.clone()).unwrap_or_default(), super::spent(app, id, now)),
        None => (String::new(), 0),
    };
    let dot = Node::new(Kind::Empty).size(8.0, 8.0).bg(card::BUOY).capsule();
    crate::ui::pill([dot, text(title).semibold().max_w(150.0), text(card::clock(spent, false)).semibold().color(color::TEXT2)]).action("tasks.toggle").name(tr("Tampilkan kartu tugas", "Show the task card"))
}

// ---- the clock --------------------------------------------------------------------------------

/// The one timer chain: while a task runs and its time is on screen (the card's compact or expanded view, or the
/// island's pill). Compact and the pill change on the minute, expanded every second. Nothing otherwise.
fn update_tick(app: &mut App) {
    let running = super::running(app);
    let wanted = match (running, visible(app).then(|| current_view(app))) {
        // Nothing runs, or the island is hidden (no card, no pill on screen): nothing ticks.
        (None, _) => None,
        _ if app.is_hidden() => None,
        (Some(_), Some(View::Expanded)) => Some(true),
        (Some(_), Some(View::Compact)) => Some(false),
        (Some(_), Some(_)) => None,
        (Some(_), None) => app.has_activity("tasks.run").then_some(false),
    };
    let have = ui(app).timers.tick;
    if !tick_needs_aim(have.map(|(_, per_second, task)| (per_second, task)), wanted, running) {
        return;
    }
    cancel(app, have.map(|(t, _, _)| t));
    ui_mut(app).timers.tick = None;
    if let (Some(per_second), Some(id)) = (wanted, running) {
        let now = chrono::Utc::now();
        let spent = super::spent(app, id, now.timestamp());
        let t = app.after(tick_delay(spent, now.timestamp_subsec_millis(), per_second), on_tick);
        ui_mut(app).timers.tick = Some((t, per_second, id));
    }
}

fn on_tick(app: &mut App) {
    ui_mut(app).timers.tick = None;
    if visible(app) {
        refresh(app);
    }
    if app.has_activity("tasks.run") {
        app.request_redraw(Redraw::Pill);
    }
    update_tick(app);
}

/// After a flush of the island (`Registry::on_flush`): something changed what the card shows.
pub(super) fn on_flush(app: &mut App) {
    if visible(app) {
        refresh(app);
    }
}

// ---- toggling ---------------------------------------------------------------------------------

/// The hotkey, the pill and the tray menu: show the card, or hide it.
pub(super) fn toggle(app: &mut App) {
    answer(app, Ask::Toggle);
}

/// The launcher's "Buka kartu tugas": show the card. It never hides one that is up.
pub(super) fn open(app: &mut App) {
    answer(app, Ask::Open);
}

fn answer(app: &mut App, ask: Ask) {
    if !super::tracking(app) || app.is_hidden() {
        return;
    }
    super::ensure_loaded(app);
    let idle = super::running(app).is_none();
    match asked(ask, visible(app), idle) {
        Change::Nothing => return,
        Change::Hide => {
            let u = ui_mut(app);
            u.user_hidden = true;
            u.grace = false;
        }
        Change::Show { list } => {
            let u = ui_mut(app);
            u.user_hidden = false;
            // Nothing runs to keep it up: it stays until the user hides it again, open on the list.
            if list {
                u.pinned = true;
                u.expanded = true;
            }
        }
    }
    sync(app);
}

fn pin(app: &mut App) {
    let u = ui_mut(app);
    u.pinned = !u.pinned;
    sync(app);
}

fn set_expanded(app: &mut App, on: bool) {
    let hover = ui_mut(app).timers.hover.take();
    cancel(app, hover);
    let u = ui_mut(app);
    u.expanded = on;
    if !on {
        u.adding = false;
        u.report = false;
        u.picker = None;
        u.scroll = 0;
        u.error = None;
    }
    refresh(app);
}

/// A click on the header: open or fold the card (a card folded with the pointer on it stays folded until the
/// pointer has left).
fn toggle_expanded(app: &mut App) {
    if visible(app) {
        let open = current_view(app) != View::Compact;
        if open {
            if typing(app) {
                app.blur_input();
            }
            ui_mut(app).no_hover = true;
        }
        set_expanded(app, !open);
    }
}

// ---- the pointer ------------------------------------------------------------------------------

/// The pointer on the card's window (`x`, `y` in DIP from its top-left corner).
pub(super) fn on_card_mouse(app: &mut App, m: Mouse, x: f32, y: f32) {
    if !visible(app) {
        return;
    }
    match m {
        Mouse::Move => pointer_move(app),
        Mouse::Down => pointer_down(app, x, y),
        Mouse::Up => pointer_up(app, x, y),
        Mouse::Wheel(n) => wheel(app, n),
        Mouse::Leave => pointer_leave(app),
        // The mouse was taken mid-press: a card in the hand goes to its corner, any other press is over.
        Mouse::Cancel => {
            if ui_mut(app).press.take().is_some_and(|p| p.dragging) {
                snap(app);
            }
        }
    }
}

thread_local! {
    /// A pointer invented by `tasks.debug_cursor` (`MOKU_DEBUG=1`): a drag can be played with posted messages
    /// without touching the real pointer.
    static FAKE_CURSOR: std::cell::Cell<Option<(i32, i32)>> = const { std::cell::Cell::new(None) };
}

fn cursor() -> (i32, i32) {
    if let Some(p) = FAKE_CURSOR.with(|c| c.get()) {
        return p;
    }
    let mut p = POINT::default();
    // SAFETY: plain Win32 getter.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

fn hit_at(app: &App, x: f32, y: f32) -> Option<String> {
    app.state::<TasksState>().card.as_ref().and_then(|c| c.hit(x, y))
}

fn pointer_move(app: &mut App) {
    if ui(app).press.is_some() {
        return drag_to(app);
    }
    let passive = is_passive(cursor(), ui(app).moved_under);
    if !ui(app).inside {
        ui_mut(app).inside = true;
        let leave = ui_mut(app).timers.leave.take();
        cancel(app, leave);
    }
    // A pointer that did not move since the card came under it opens nothing; the first real move does.
    if !passive {
        ui_mut(app).moved_under = None;
        arm_hover(app);
    }
}

/// The pointer is on the folded card: it opens after [`HOVER_MS`], if the pointer is still there then.
fn arm_hover(app: &mut App) {
    if current_view(app) != View::Compact || ui(app).no_hover || ui(app).timers.hover.is_some() {
        return;
    }
    let id = app.after(Duration::from_millis(HOVER_MS), |app| {
        ui_mut(app).timers.hover = None;
        // Still there, still folded, not in the middle of a press.
        if visible(app) && ui(app).inside && ui(app).press.is_none() && current_view(app) == View::Compact {
            set_expanded(app, true);
        }
    });
    ui_mut(app).timers.hover = Some(id);
}

fn pointer_leave(app: &mut App) {
    let u = ui_mut(app);
    u.inside = false;
    u.no_hover = false;
    u.moved_under = None;
    let hover = u.timers.hover.take();
    cancel(app, hover);
    // A press in progress holds the pointer (capture): the leave comes after it.
    if ui(app).press.is_none() {
        schedule_collapse(app);
    }
}

fn schedule_collapse(app: &mut App) {
    schedule_collapse_in(app, LEAVE_MS);
}

/// Fold the card `ms` from now if the pointer is still away and nothing holds it open.
fn schedule_collapse_in(app: &mut App, ms: u64) {
    let old = ui_mut(app).timers.leave.take();
    cancel(app, old);
    if current_view(app) == View::Compact {
        return;
    }
    let id = app.after(Duration::from_millis(ms), |app| {
        ui_mut(app).timers.leave = None;
        let (pinned, dragging) = (ui(app).pinned, ui(app).press.as_ref().is_some_and(|p| p.dragging));
        let question = app.state::<TasksState>().question.is_some();
        if visible(app) && !ui(app).inside && may_collapse(pinned, typing(app), question, dragging) {
            set_expanded(app, false);
        }
    });
    ui_mut(app).timers.leave = Some(id);
}

fn pointer_down(app: &mut App, x: f32, y: f32) {
    let hit = hit_at(app, x, y);
    let at = app.state::<TasksState>().card.as_ref().map(|c| c.rect()).unwrap_or_default();
    ui_mut(app).press = Some(Press { hit, from: cursor(), at, dragging: false });
}

/// The button is held and the pointer moved: past [`DRAG_PX`] from the header or the empty part, the card follows.
fn drag_to(app: &mut App) {
    let (now, Some(p)) = (cursor(), ui_mut(app).press.as_mut()) else { return };
    let (dx, dy) = (now.0 - p.from.0, now.1 - p.from.1);
    if !p.dragging && draggable(p.hit.as_deref()) && (dx.abs() > DRAG_PX || dy.abs() > DRAG_PX) {
        p.dragging = true;
    }
    if p.dragging {
        let (left, top) = (p.at.left + dx, p.at.top + dy);
        let (hover, leave) = (ui_mut(app).timers.hover.take(), ui_mut(app).timers.leave.take());
        cancel(app, hover);
        cancel(app, leave);
        if let Some(c) = app.state_mut::<TasksState>().card.as_mut() {
            c.move_to(left, top);
        }
    }
}

fn pointer_up(app: &mut App, x: f32, y: f32) {
    let Some(p) = ui_mut(app).press.take() else { return };
    if p.dragging {
        return snap(app);
    }
    let up = hit_at(app, x, y);
    if p.hit != up {
        return;
    }
    match up.as_deref() {
        // The header: a short click folds or opens the card.
        Some("tasks.head") => toggle_expanded(app),
        None | Some("tasks.bg") => {}
        Some(action) => {
            // This click is the user's own: the field may take the keyboard.
            ui_mut(app).from_pointer = true;
            app.dispatch_action(action, ActionKind::Click);
            ui_mut(app).from_pointer = false;
        }
    }
}

/// A drag ended: the card goes to the corner nearest to where it was let go, and the corner is saved.
fn snap(app: &mut App) {
    let work = IRect::from_rect(window::work_area(app.shell.target.mon.to_rect()));
    let Some(r) = app.state::<TasksState>().card.as_ref().map(|c| c.rect()) else { return };
    let corner = place::nearest_corner(work, ((r.left + r.right) / 2, (r.top + r.bottom) / 2));
    if corner != app.config().tasks.corner
        && let Err(e) = app.update_config(|c| c.tasks.corner = corner)
    {
        log_warn!("tasks: cannot save the corner: {e}");
    }
    // The config's reload may have redrawn it already; the corner is what is wanted either way.
    ui_mut(app).shown = None;
    refresh(app);
    // The card moved away from under the pointer: it may not be over it any more.
    let (cx, cy) = cursor();
    let over = app.state::<TasksState>().card.as_ref().is_some_and(|c| {
        let r = c.rect();
        cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom
    });
    ui_mut(app).inside = over;
    if !over {
        schedule_collapse(app);
    }
}

fn wheel(app: &mut App, notches: f32) {
    if current_view(app) != View::Expanded {
        return;
    }
    let Some((rows, visible)) = ui(app).shown.as_ref().map(|s| (s.rows, s.visible)) else { return };
    let u = ui_mut(app);
    let next = scrolled(u.scroll, notches, rows, visible);
    if next != u.scroll {
        u.scroll = next;
        refresh(app);
    }
}

// ---- the actions ------------------------------------------------------------------------------

/// The actions of the card itself (the run's are in `mod.rs`, the report's in `report.rs`). Returns whether
/// it was one of these.
///
/// `toggle`, `open` (shows the card, never hides it), `pin`, `expand`, `collapse`, `add_open`, `add` (the field: click, edits, keys, blur),
/// `add_commit`, `add_start`, `chip:<client|estimate|due>`, `chip_clear:<..>`, `pick_client:<name>`,
/// `pick_estimate:<min>`, `pick_due:<h1|today|tomorrow>`, `report`, `back`, `head` (a click on the header,
/// for `mokuctl debug click`), `bg`.
pub(super) fn on_action(app: &mut App, ev: &ActionEvent) -> bool {
    let arg = ev.arg();
    // What belongs to the card's window does nothing without one (a late click, `mokuctl debug click`).
    let needs_card = matches!(ev.name(), "expand" | "collapse" | "head" | "add_open" | "add" | "add_commit" | "add_start" | "chip" | "chip_clear" | "pick_client" | "pick_estimate" | "pick_due" | "report" | "back");
    if needs_card && !visible(app) {
        return true;
    }
    match (ev.name(), ev.kind) {
        ("toggle", ActionKind::Click) => toggle(app),
        ("open", ActionKind::Click) => open(app),
        ("pin", ActionKind::Click) => pin(app),
        ("expand", ActionKind::Click) => set_expanded(app, true),
        ("collapse", ActionKind::Click) => {
            if typing(app) {
                app.blur_input();
            }
            set_expanded(app, false);
        }
        ("head", ActionKind::Click) => toggle_expanded(app),
        ("bg", _) => {}
        ("add_open", ActionKind::Click) => open_adding(app),
        ("add", ActionKind::Click) => begin_typing(app),
        ("add", ActionKind::Edited) => {
            ui_mut(app).error = None;
            refresh(app);
        }
        ("add", ActionKind::Key(k)) => match k.key {
            Key::Enter => commit(app, k.shift),
            Key::Escape => cancel_adding(app),
            _ => {}
        },
        // The user went elsewhere: the draft stays, the keyboard is already released.
        ("add", ActionKind::Blur) => {
            refresh(app);
            if !ui(app).inside {
                schedule_collapse(app);
            }
        }
        ("add_commit", ActionKind::Click) => commit(app, false),
        ("add_start", ActionKind::Click) => commit(app, true),
        ("chip", ActionKind::Click) => {
            let which = arg.and_then(Chip::parse);
            let u = ui_mut(app);
            u.picker = if u.picker == which { None } else { which };
            refresh(app);
        }
        ("chip_clear", ActionKind::Click) => {
            if let Some(chip) = arg.and_then(Chip::parse) {
                clear_chip(app, chip);
            }
        }
        ("pick_client", ActionKind::Click) => {
            if let Some(name) = arg.and_then(super::store::clean_client) {
                strip_words(app, Part::Client);
                ui_mut(app).draft.client = Some(name);
                after_pick(app);
            }
        }
        ("pick_estimate", ActionKind::Click) => {
            if let Some(min) = arg.and_then(|a| a.parse::<u32>().ok()).and_then(super::store::valid_estimate) {
                strip_words(app, Part::Estimate);
                ui_mut(app).draft.estimate_min = Some(min);
                after_pick(app);
            }
        }
        ("pick_due", ActionKind::Click) => {
            if let Some(due) = arg.and_then(|a| card::due_for_pick(a, super::unix_now())) {
                strip_words(app, Part::Due);
                ui_mut(app).draft.due = Some(due);
                after_pick(app);
            }
        }
        ("report", ActionKind::Click) => {
            super::report::open(app);
            let u = ui_mut(app);
            u.report = true;
            u.adding = false;
            u.expanded = true;
            refresh(app);
        }
        ("back", ActionKind::Click) => {
            ui_mut(app).report = false;
            refresh(app);
        }
        _ => return false,
    }
    true
}

// ---- adding a task ----------------------------------------------------------------------------

/// "+ Tambah task": the add field opens and, for the user's own click, takes the keyboard.
fn open_adding(app: &mut App) {
    super::ensure_loaded(app);
    let u = ui_mut(app);
    u.adding = true;
    u.expanded = true;
    u.report = false;
    u.picker = None;
    u.error = None;
    let leave = u.timers.leave.take();
    cancel(app, leave);
    refresh(app);
    begin_typing(app);
}

/// Give the keyboard to the field, for the user's own click on the card only (the debug path draws the caret
/// and takes no window).
fn begin_typing(app: &mut App) {
    if !visible(app) || !ui(app).adding {
        return;
    }
    let hwnd = ui(app).from_pointer.then(|| app.state::<TasksState>().card.as_ref().map(|c| c.hwnd())).flatten();
    app.focus_input_in(FIELD, hwnd);
    refresh(app);
}

/// What the field and the chips say together ([`merged`]).
fn entry_of(app: &App) -> Entry {
    merged(super::read_words(app, app.input(FIELD).text()), &ui(app).draft)
}

/// What the add view shows: the field, the chips (typed words count as filled chips), the pickers.
pub(super) fn adding_model(app: &App, accent: crate::ui::Rgba, now: i64) -> card::Adding {
    let st = app.state::<TasksState>();
    let e = entry_of(app);
    let field = text_input(FIELD, app.input(FIELD)).placeholder(tr("Nama task\u{2026} (@klien ~2j jam 4)", "Task name\u{2026} (@client ~2h at 4)")).font_size(13.0).accent(accent);
    card::Adding {
        field,
        client: e.client,
        estimate_min: e.estimate_min,
        due: e.due,
        picker: st.ui.picker,
        recent: card::recent_clients(&st.todos, &st.sessions, 6),
        error: st.ui.error.clone(),
        due_picks: card::due_picks(now, crate::i18n::is_english()),
    }
}

/// Enter (Shift+Enter: and start it) or the buttons: the task is added, the field cleared and the keyboard
/// handed back. A refusal (list full, no name) stays under the field and keeps the text.
fn commit(app: &mut App, start: bool) {
    let e = entry_of(app);
    match super::add_entry(app, e) {
        Ok(id) => {
            app.input_mut(FIELD).clear();
            let u = ui_mut(app);
            u.draft = Draft::default();
            u.picker = None;
            u.error = None;
            u.adding = false;
            // Started: the card folds to the running task; otherwise the list shows the new one.
            u.expanded = !start;
            if typing(app) {
                app.blur_input();
            }
            if start {
                app.dispatch_action(&format!("tasks.start:{id}"), ActionKind::Click);
            }
            refresh(app);
            // The list shows the new task for a moment before the card folds.
            if !ui(app).inside {
                schedule_collapse_in(app, SHOW_ADDED_MS);
            }
        }
        Err(e) => {
            ui_mut(app).error = Some(e.text().to_string());
            refresh(app);
        }
    }
}

/// Esc: nothing is added, the field is emptied, the keyboard goes back.
fn cancel_adding(app: &mut App) {
    app.input_mut(FIELD).clear();
    let u = ui_mut(app);
    u.draft = Draft::default();
    u.picker = None;
    u.error = None;
    u.adding = false;
    if typing(app) {
        app.blur_input();
    }
    refresh(app);
    if !ui(app).inside {
        schedule_collapse(app);
    }
}

/// Take the words of `part` out of the field (the chip that stands for them is being replaced).
fn strip_words(app: &mut App, part: Part) {
    let text = app.input(FIELD).text().to_string();
    let e = super::read_words(app, &text);
    let has = match part {
        Part::Client => e.client.is_some(),
        Part::Estimate => e.estimate_min.is_some(),
        Part::Due => e.due.is_some(),
    };
    if has {
        let without = entry::without(&text, super::now_local(), part);
        app.input_mut(FIELD).set_text(&without);
    }
}

fn after_pick(app: &mut App) {
    let u = ui_mut(app);
    u.picker = None;
    u.error = None;
    refresh(app);
}

/// The cross of a filled chip: its value goes, whether it came from the chip or from words in the field.
fn clear_chip(app: &mut App, chip: Chip) {
    let part = match chip {
        Chip::Client => Part::Client,
        Chip::Estimate => Part::Estimate,
        Chip::Due => Part::Due,
    };
    strip_words(app, part);
    let d = &mut ui_mut(app).draft;
    match chip {
        Chip::Client => d.client = None,
        Chip::Estimate => d.estimate_min = None,
        Chip::Due => d.due = None,
    }
    refresh(app);
}

// ---- the hotkey, the config, the exit ---------------------------------------------------------

/// Registered only while `[tasks] enabled` and the hotkeys are not let go (paused, a full-screen app).
fn wanted_hotkey(enabled: bool, released: bool, hotkey: &str) -> Option<String> {
    (enabled && !released).then(|| hotkey.to_string())
}

fn sync_hotkey(app: &mut App, announce: bool) {
    if app.hit_hwnd().is_none() {
        return; // --state / --demo: no windows
    }
    let cfg = app.config().tasks.clone();
    let want = wanted_hotkey(cfg.enabled, app.hotkeys_released(), &cfg.hotkey);
    if ui(app).hotkey == want {
        return;
    }
    unregister(app);
    if want.is_none() {
        return;
    }
    match crate::hotkeys::register(app.main_hwnd(), HOTKEY_ID, Slot::Tasks, &cfg.hotkey) {
        Outcome::Registered => {
            ui_mut(app).hotkey = Some(cfg.hotkey.clone());
            if announce {
                log_info!("tasks: hotkey {} registered", cfg.hotkey);
            }
        }
        failed => crate::hotkeys::announce(app, Slot::Tasks, &cfg.hotkey, failed),
    }
}

fn unregister(app: &mut App) {
    if ui_mut(app).hotkey.take().is_some() {
        crate::hotkeys::unregister(app.main_hwnd(), HOTKEY_ID, Slot::Tasks);
    }
}

pub(super) fn on_hotkey(app: &mut App, wp: WPARAM, _: LPARAM) {
    if wp.0 as i32 == HOTKEY_ID {
        toggle(app);
    }
}

/// After every config load: the hotkey follows `[tasks] enabled` and `hotkey`, the card follows the config.
pub(super) fn on_config(app: &mut App) {
    sync_hotkey(app, true);
    // The corner or the switch changed: draw again (and place).
    ui_mut(app).shown = None;
    sync(app);
}

pub(super) fn on_exit(app: &mut App) {
    unregister(app);
    close_window(app);
    app.clear_activity("tasks.run");
    let (tick, grace, trim) = (ui_mut(app).timers.tick.take(), ui_mut(app).timers.grace.take(), ui_mut(app).timers.trim.take());
    cancel(app, tick.map(|(t, _, _)| t));
    cancel(app, grace);
    cancel(app, trim);
}

pub(super) fn on_event(app: &mut App, ev: &AppEvent) {
    match ev {
        AppEvent::Visibility(_) | AppEvent::HotkeysChanged => {
            sync_hotkey(app, false);
            sync(app);
        }
        AppEvent::Paused(_) => sync(app),
        // The island moved (another monitor, another DPI): the card follows.
        AppEvent::DisplayChanged => {
            ui_mut(app).shown = None;
            sync(app);
        }
        AppEvent::DataCleared => {
            app.input_mut(FIELD).clear();
            let u = ui_mut(app);
            u.draft = Draft::default();
            u.scroll = 0;
            u.report = false;
            u.shown = None;
            sync(app);
        }
        _ => {}
    }
}

// ---- debug (MOKU_DEBUG=1) ---------------------------------------------------------------------

/// `tasks.debug_seed`: the list becomes four invented tasks (two clients), for screenshots.
/// `tasks.debug_mouse:<move|down|up|click|leave|wheel|wheeldown>:<x>:<y>`: a pointer message to the card's own window
/// (physical px from its top-left). `tasks.debug_cursor:<x>:<y>` (or `real`): where a drag reads the pointer
/// (screen px), so a drag can be played with posted messages. `tasks.debug_question:<idle|resume|off>`: open a
/// question about the first task.
pub(super) fn on_debug(app: &mut App, ev: &ActionEvent) -> bool {
    match ev.name() {
        "debug_seed" => seed(app),
        "debug_mouse" => {
            let mut p = ev.arg().unwrap_or("").split(':');
            let (kind, x, y) = (p.next().unwrap_or(""), p.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0), p.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0));
            if let Some(c) = app.state::<TasksState>().card.as_ref() {
                window::post_mouse(c, kind, x, y);
            }
        }
        "debug_cursor" => {
            let mut p = ev.arg().unwrap_or("").split(':').map(|v| v.parse::<i32>().ok());
            let at = p.next().flatten().zip(p.next().flatten());
            FAKE_CURSOR.with(|c| c.set(at));
        }
        "debug_question" => {
            super::ensure_loaded(app);
            let id = super::todos(app).iter().find(|t| !t.done).map(|t| t.id).unwrap_or(0);
            app.state_mut::<TasksState>().question = match ev.arg() {
                Some("idle") => Some(Question::Idle { task: id, gap: 14 * 60 }),
                Some("resume") => Some(Question::Resume { task: id }),
                _ => None,
            };
            sync(app);
        }
        _ => return false,
    }
    true
}

fn seed(app: &mut App) {
    super::ensure_loaded(app);
    super::todos_mut(app).clear();
    for (title, words) in SAMPLE_TASKS {
        let _ = super::add(app, &format!("{title} {words}"));
    }
    log_info!("tasks: sample tasks seeded");
}

/// The card's state for `mokuctl debug state`.
pub(crate) fn debug_json(app: &App) -> serde_json::Value {
    let st = app.state::<TasksState>();
    let u = &st.ui;
    let rect = st.card.as_ref().map(|c| c.rect());
    serde_json::json!({
        "enabled": app.config().tasks.enabled,
        "visible": st.card.is_some(),
        "view": format!("{:?}", current_view(app)).to_lowercase(),
        "expanded": u.expanded,
        "pinned": u.pinned,
        "user_hidden": u.user_hidden,
        "grace": u.grace,
        "typing": typing(app),
        "inside": u.inside,
        "running": super::running(app),
        "question": st.question.is_some(),
        "corner": format!("{:?}", app.config().tasks.corner).to_lowercase(),
        "hotkey": u.hotkey,
        "pill": app.has_activity("tasks.run"),
        "tick": u.timers.tick.map(|(_, s, _)| if s { "second" } else { "minute" }),
        "rect": rect.map(|r| [r.left, r.top, r.right, r.bottom]),
        "scale": st.card.as_ref().map(|c| c.scale()),
        "backdrop": st.card.as_ref().map(|c| format!("{:?}", c.backdrop()).to_lowercase()),
        "hits": st.card.as_ref().map(|c| c.hits().iter().map(|h| serde_json::json!([h.action, h.rect.x, h.rect.y, h.rect.w, h.rect.h])).collect::<Vec<_>>()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_follows_what_is_open() {
        // (question, report, adding, expanded)
        assert_eq!(view_of(false, false, false, false), View::Compact);
        assert_eq!(view_of(false, false, false, true), View::Expanded);
        assert_eq!(view_of(false, false, true, true), View::Adding);
        assert_eq!(view_of(false, true, false, true), View::Report);
        // A question replaces whatever was open, and the view it left comes back.
        assert_eq!(view_of(true, true, true, true), View::Question);
        assert_eq!(view_of(true, false, false, false), View::Question);
    }

    #[test]
    fn the_card_falls_back_only_when_nothing_holds_it() {
        assert!(may_collapse(false, false, false, false));
        assert!(!may_collapse(true, false, false, false), "pinned");
        assert!(!may_collapse(false, true, false, false), "the field has the keyboard");
        assert!(!may_collapse(false, false, true, false), "a question is open");
        assert!(!may_collapse(false, false, false, true), "being dragged");
    }

    #[test]
    fn the_clock_ticks_on_the_minute_it_changes_on() {
        let ms = |d: Duration| d.as_millis() as u64;
        // Every second: the rest of this one, plus the slack.
        assert_eq!(ms(tick_delay(125, 250, true)), 1000 - 250 + SLACK_MS);
        assert_eq!(ms(tick_delay(125, 0, true)), 1000 + SLACK_MS);
        // Every minute: 125 s into the task, the clock changes at 180 s, 55 s from the start of this second.
        assert_eq!(ms(tick_delay(125, 0, false)), 55_000 + SLACK_MS);
        assert_eq!(ms(tick_delay(125, 250, false)), 55_000 - 250 + SLACK_MS);
        // Exactly on a minute: a whole minute to the next.
        assert_eq!(ms(tick_delay(120, 0, false)), 60_000 + SLACK_MS);
        // A second before it.
        assert_eq!(ms(tick_delay(179, 500, false)), 1_000 - 500 + SLACK_MS);
        // Never early, never absurd, whatever the inputs.
        for spent in [0, 1, 59, 60, 61, 3599, 1_000_000] {
            for sub in [0, 1, 500, 999, 5000] {
                for per_second in [true, false] {
                    let d = tick_delay(spent, sub, per_second);
                    assert!(d >= Duration::from_millis(SLACK_MS) && d <= Duration::from_millis(60_000 + SLACK_MS), "{spent} {sub} {per_second}: {d:?}");
                }
            }
        }
        assert!(tick_delay(-5, 0, false) <= Duration::from_secs(61), "a negative time is still a sane delay");
    }

    #[test]
    fn a_task_starting_or_stopping_changes_the_card() {
        use RunChange::*;
        // (was, running, auto_show, shown, pinned)
        assert_eq!(run_change(false, true, false, true, false, false), Started { user_hidden: false }, "auto-show: the card comes up");
        assert_eq!(run_change(false, true, false, false, false, false), Started { user_hidden: true }, "no auto-show: the pill says it");
        assert_eq!(run_change(false, true, false, false, true, false), Started { user_hidden: false }, "a card that is up stays up");
        assert_eq!(run_change(true, false, false, true, true, false), Stopped { grace: true }, "hides 10 s later");
        assert_eq!(run_change(true, false, false, true, true, true), Stopped { grace: false }, "pinned: stays");
        assert_eq!(run_change(true, false, false, true, false, false), Stopped { grace: false }, "nothing to hide");
        // The same task back from the idle hold is not a start: a card the user hid does not come back for it,
        // with auto-show or without (the grace of the hold ends, and that is all).
        for (auto_show, shown) in [(true, false), (false, false), (true, true), (false, true)] {
            assert_eq!(run_change(false, true, true, auto_show, shown, false), Resumed, "auto_show {auto_show} shown {shown}");
        }
        // Another task started after the hold is a start like any other.
        assert_eq!(run_change(false, true, false, true, false, false), Started { user_hidden: false });
        for (was, running) in [(true, true), (false, false)] {
            assert_eq!(run_change(was, running, false, true, true, false), Same);
        }
    }

    #[test]
    fn the_compact_clock_is_aimed_again_when_another_task_runs() {
        // Nothing wanted, nothing aimed: nothing to do. Wanted and aimed alike: leave it.
        assert!(!tick_needs_aim(None, None, None));
        assert!(!tick_needs_aim(Some((false, 7)), Some(false), Some(7)));
        assert!(!tick_needs_aim(Some((true, 7)), Some(true), Some(7)));
        // The cadence changed (the card expanded or folded), or the clock is no longer wanted / is now.
        assert!(tick_needs_aim(Some((false, 7)), Some(true), Some(7)));
        assert!(tick_needs_aim(Some((true, 7)), None, None));
        assert!(tick_needs_aim(None, Some(false), Some(7)));
        // Another task started at the same cadence: its minute ends at another second (up to 59 s apart).
        assert!(tick_needs_aim(Some((false, 7)), Some(false), Some(8)), "the compact clock followed the old task's minute");
        assert!(tick_needs_aim(Some((true, 7)), Some(true), Some(8)));
    }

    #[test]
    fn open_only_ever_shows_the_card_and_toggle_hides_a_visible_one() {
        use Ask::*;
        use Change::*;
        // (ask, visible, nothing runs)
        assert_eq!(asked(Toggle, true, false), Hide, "the hotkey, the pill and the tray hide a card that is up");
        assert_eq!(asked(Toggle, true, true), Hide);
        assert_eq!(asked(Open, true, false), Nothing, "the launcher's row never hides it");
        assert_eq!(asked(Open, true, true), Nothing, "nor does it fold or unpin one that is up");
        // A hidden card comes up either way; with nothing running it stays up, open on the list.
        for ask in [Toggle, Open] {
            assert_eq!(asked(ask, false, true), Show { list: true }, "{ask:?}");
            assert_eq!(asked(ask, false, false), Show { list: false }, "{ask:?}: a running task keeps it up by itself");
        }
    }

    #[test]
    fn the_wheel_stays_inside_the_list() {
        // 12 rows, 8 show: the first row is 0..=4.
        assert_eq!(scrolled(0, -1.0, 12, 8), 1, "down one notch");
        assert_eq!(scrolled(4, -1.0, 12, 8), 4, "not past the end");
        assert_eq!(scrolled(0, 1.0, 12, 8), 0, "not before the start");
        assert_eq!(scrolled(3, 1.0, 12, 8), 2, "up one notch");
        assert_eq!(scrolled(0, -3.0, 12, 8), 3, "three notches");
        // A touchpad's fraction of a notch still moves a row; a list that fits does not scroll at all.
        assert_eq!(scrolled(0, -0.2, 12, 8), 1);
        assert_eq!(scrolled(0, -1.0, 5, 8), 0);
        assert_eq!(scrolled(7, -1.0, 12, 8), 4, "a stale offset comes back inside");
    }

    #[test]
    fn words_in_the_field_win_over_a_chip() {
        let chips = Draft { client: Some("Toko Buku".into()), estimate_min: Some(60), due: Some(500) };
        let words = Entry { title: "Revisi".into(), client: Some("Studio Rana".into()), estimate_min: None, due: None };
        let e = merged(words, &chips);
        assert_eq!((e.client.as_deref(), e.estimate_min, e.due), (Some("Studio Rana"), Some(60), Some(500)));
        assert_eq!(e.title, "Revisi");
        let none = merged(Entry { title: "x".into(), client: None, estimate_min: None, due: None }, &Draft::default());
        assert_eq!((none.client, none.estimate_min, none.due), (None, None, None));
    }

    #[test]
    fn the_device_is_trimmed_after_a_settle_and_not_more_than_every_30_seconds() {
        let s = |ms: u64| Duration::from_millis(ms);
        // Never trimmed: after the settle time.
        assert_eq!(trim_wait(None), s(TRIM_SETTLE_MS));
        // Trimmed a moment ago: wait for the end of the 30 s, not less than the settle.
        assert_eq!(trim_wait(Some(Duration::from_secs(5))), Duration::from_secs(25));
        assert_eq!(trim_wait(Some(Duration::from_secs(29))), s(TRIM_SETTLE_MS), "never sooner than the settle");
        assert_eq!(trim_wait(Some(Duration::from_secs(300))), s(TRIM_SETTLE_MS));
        assert_eq!(trim_wait(Some(Duration::ZERO)), Duration::from_secs(TRIM_EVERY_SECS));
    }

    #[test]
    fn a_picture_that_shrank_gives_its_surface_back() {
        // Expanded (290 x 566) folded to compact (290 x 64), the report back to the list ...
        assert!(shrank(290 * 566, 290 * 64));
        assert!(shrank(290 * 248, 290 * 64));
        // ... but not a little less, not the same, not growing, and nothing shown before is no shrink.
        assert!(!shrank(290 * 100, 290 * 64));
        assert!(!shrank(290 * 64, 290 * 64));
        assert!(!shrank(290 * 64, 290 * 566));
        assert!(!shrank(0, 290 * 64));
    }

    #[test]
    fn a_card_that_came_under_a_resting_pointer_does_not_open() {
        assert!(is_passive((1700, 40), Some((1700, 40))), "the pointer did not move since the card was placed");
        assert!(!is_passive((1701, 40), Some((1700, 40))), "it moved");
        assert!(!is_passive((1700, 40), None), "nothing is known: a move is a move");
    }

    #[test]
    fn only_the_header_and_the_empty_part_drag() {
        assert!(draggable(None));
        assert!(draggable(Some("tasks.head")));
        assert!(draggable(Some("tasks.bg")));
        for button in ["tasks.pause", "tasks.start:3", "tasks.add", "tasks.pin", "tasks.report", "tasks.chip:client"] {
            assert!(!draggable(Some(button)), "{button}");
        }
    }

    #[test]
    fn the_hotkey_is_wanted_only_while_enabled_and_not_let_go() {
        assert_eq!(wanted_hotkey(true, false, "Ctrl+Alt+J").as_deref(), Some("Ctrl+Alt+J"));
        assert_eq!(wanted_hotkey(false, false, "Ctrl+Alt+J"), None, "switched off");
        assert_eq!(wanted_hotkey(true, true, "Ctrl+Alt+J"), None, "a full-screen app keeps its keys");
    }

    #[test]
    fn the_pill_sits_between_music_and_the_heads_up() {
        assert_eq!(PILL_PRIORITY, 35);
        assert!(PILL_PRIORITY < priority::MUSIC && PILL_PRIORITY > priority::HEADS_UP);
    }
}
