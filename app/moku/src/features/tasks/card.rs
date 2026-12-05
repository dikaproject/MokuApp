//! What the task card shows: five views drawn with the island's UI kit (`ui/`), the way the mockup
//! (`task-card-v2.html`) has them.
//!
//! * [`View::Compact`]: one row, the running task with its clock, "sisa ±36 m" or "lewat 12 m" (Buoy
//!   orange once over the estimate) and a thin bar. Nothing running: "Tidak ada task berjalan".
//! * [`View::Expanded`]: the header, the running task with "Fokus 25 m" and "Selesai", the open tasks
//!   (▶), the tasks done today (struck through), "+ Tambah task" and the day's total with "Laporan".
//!   At most [`MAX_ROWS`] list rows show; the wheel scrolls the rest.
//! * [`View::Adding`]: the text field, the chips (+ Klien, + Perkiraan, + Jam), their pickers.
//! * [`View::Question`]: the idle question or "Lanjutkan?", replacing the body until answered.
//! * [`View::Report`]: [`super::report::view`] inside the card's padding.
//!
//! Every height is fixed (rows are [`ROW_H`] tall whatever their text), so the size of a view is known
//! without measuring ([`size`]) and the layout never depends on the font. [`build`] reads the app and
//! makes a [`Model`] of plain data; [`node`] turns that into the tree, so everything is tested without
//! an `App`. Glass without blur: a hairline border and a soft highlight on the top edge over the
//! window's tint (`window.rs`).
//!
//! Action ids: `tasks.start:<id>`, `tasks.pause`, `tasks.done:<id>`, `tasks.undone:<id>`, `tasks.focus`,
//! `tasks.pin`, `tasks.add_open`, `tasks.report`, `tasks.back` (the report's own), `tasks.chip:<which>`,
//! `tasks.chip_clear:<which>`, `tasks.pick_client:<name>`, `tasks.pick_estimate:<min>`,
//! `tasks.pick_due:<h1|today|tomorrow>`, `tasks.add_commit`, `tasks.add_start`; the field's own id is
//! [`FIELD`]. `tasks.head` (the header: a short click toggles the card, a drag moves it) and `tasks.bg`
//! (the rest of the card: a drag moves it) are handled by the window's pointer code, never dispatched.

use chrono::{Local, NaiveDate, TimeZone, Timelike};

use super::report::{self, hm};
use super::store::Todo;
use super::{TasksState, Question};
use crate::app::App;
use crate::i18n::{self, tr, tr_s};
use crate::ui::*;

/// The card's width (DIP).
pub const W: f32 = 290.0;
/// List rows shown at once; more scroll with the wheel.
pub const MAX_ROWS: usize = 8;
/// The field's id: the keyboard goes to it ([`App::focus_input`]) and its edits come back as actions.
pub const FIELD: &str = "tasks.add";
/// Buoy: the over-estimate colour.
pub const BUOY: Rgba = Rgba::hex(0xFF6A2B, 1.0);

const PAD: f32 = 12.0;
/// Height of a list row.
const ROW_H: f32 = 40.0;
/// The running task's row (play button, titles, clock).
const RUN_H: f32 = 34.0;
const PLAY: f32 = 28.0;
const HEAD_H: f32 = 28.0;
const BTN_H: f32 = 30.0;
const FIELD_H: f32 = 36.0;
const FOOT_H: f32 = 24.0;
const CHIP_H: f32 = 26.0;
/// Distance of the card's own gaps.
const GAP: f32 = 6.0;
/// The window's corners are DWM's (8 px); the border follows them.
const CORNER: f32 = 8.0;
const LINE: Rgba = Rgba::hex(0xffffff, 0.07);
const HAIRLINE: Rgba = Rgba::hex(0xffffff, 0.16);
/// The soft light along the top edge: `(height, white alpha)` strips, fading down.
const SHINE: [(f32, f32); 6] = [(1.0, 0.13), (4.0, 0.075), (4.0, 0.055), (5.0, 0.04), (5.0, 0.025), (6.0, 0.012)];

/// Which part of the card is on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Compact,
    Expanded,
    Adding,
    Question,
    Report,
}

/// The chips of the add field and their pickers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Client,
    Estimate,
    Due,
}

impl Chip {
    pub fn parse(s: &str) -> Option<Chip> {
        match s {
            "client" => Some(Chip::Client),
            "estimate" => Some(Chip::Estimate),
            "due" => Some(Chip::Due),
            _ => None,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Chip::Client => "client",
            Chip::Estimate => "estimate",
            Chip::Due => "due",
        }
    }
}

// ---- the numbers ------------------------------------------------------------------------------

/// How the running task stands against its estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Estimate {
    /// Minutes left, rounded up: it changes on the minute the clock changes on.
    Left(i64),
    /// Whole minutes over (0 right when the estimate is reached).
    Over(i64),
}

/// `spent` seconds against an estimate of `estimate_min` minutes. Pure.
pub fn estimate_note(spent: i64, estimate_min: u32) -> Estimate {
    let left = i64::from(estimate_min) * 60 - spent.max(0);
    if left > 0 { Estimate::Left((left + 59) / 60) } else { Estimate::Over(-left / 60) }
}

/// `1 task`, `3 tasks`, `0 tasks` in English (Indonesian has no plural: `3 task`). Pure.
pub fn tasks_en(n: usize) -> String {
    if n == 1 { "1 task".to_string() } else { format!("{n} tasks") }
}

/// `1:24:10` (with seconds) or `1:24` (hours and minutes, the compact card's clock). Pure.
pub fn clock(secs: i64, seconds: bool) -> String {
    let s = secs.max(0);
    let (h, m, sec) = (s / 3600, s % 3600 / 60, s % 60);
    if seconds { format!("{h}:{m:02}:{sec:02}") } else { format!("{h}:{m:02}") }
}

/// A time spent in a list row: `45 m`, `1 j 05 m`, or a dash while it is under half a minute. The card's rows
/// and the Hari ini tab's rows both read it this way.
pub fn spent_text(secs: i64, english: bool) -> String {
    if secs < 30 { "\u{2013}".to_string() } else { hm(secs, english) }
}

/// When a task is due, as the list row says it: `jam 16.00` today, `besok 09.00`, `5 Des 09.00`. Pure
/// apart from the zone (Unix seconds in, local text out).
pub fn due_text(due: i64, now: i64, english: bool) -> String {
    let (Some(d), Some(n)) = (Local.timestamp_opt(due, 0).single(), Local.timestamp_opt(now, 0).single()) else { return String::new() };
    let time = if english { d.format("%H:%M").to_string() } else { d.format("%H.%M").to_string() };
    let (dd, nd) = (d.date_naive(), n.date_naive());
    if dd == nd {
        return if english { format!("at {time}") } else { format!("jam {time}") };
    }
    if nd.succ_opt() == Some(dd) {
        return if english { format!("tomorrow {time}") } else { format!("besok {time}") };
    }
    let month = report::month_name(english, dd.format("%m").to_string().parse().unwrap_or(1), false);
    let day = dd.format("%-d").to_string();
    if english { format!("{month} {day} {time}") } else { format!("{day} {month} {time}") }
}

/// The clients to offer, most recently used first, at most `n`: by the later of the time a task for the
/// client was added and the end of its latest session, spelled as first found. Pure.
pub fn recent_clients(todos: &[Todo], sessions: &[super::log::Session], n: usize) -> Vec<String> {
    let mut seen: Vec<(String, String, i64)> = vec![]; // (lower-case key, as typed, recency)
    let mut note = |name: &str, at: i64| {
        let key = name.to_lowercase();
        match seen.iter_mut().find(|(k, _, _)| *k == key) {
            Some(e) => e.2 = e.2.max(at),
            None => seen.push((key, name.to_string(), at)),
        }
    };
    for t in todos {
        if let Some(c) = t.client.as_deref() {
            note(c, t.created.unwrap_or(0).max(t.done_at.unwrap_or(0)));
        }
    }
    for s in sessions {
        if let Some(c) = s.client.as_deref() {
            note(c, s.end);
        }
    }
    // Stable: clients with the same recency keep the order they were found in.
    seen.sort_by_key(|e| std::cmp::Reverse(e.2));
    seen.into_iter().take(n).map(|(_, name, _)| name).collect()
}

/// How many list rows fit in `avail_h` DIP of card height (at least 1, at most [`MAX_ROWS`]).
pub fn rows_that_fit(avail_h: f32) -> usize {
    let fixed = size(View::Expanded, 0).1;
    (((avail_h - fixed) / (ROW_H + 1.0)).floor().max(1.0) as usize).min(MAX_ROWS)
}

// ---- what the views need ----------------------------------------------------------------------

/// The task that runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub id: u64,
    pub title: String,
    pub client: Option<String>,
    pub estimate_min: Option<u32>,
    pub spent: i64,
}

/// A row of the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: u64,
    pub title: String,
    pub client: Option<String>,
    pub estimate_min: Option<u32>,
    pub due: Option<i64>,
    pub spent: i64,
    pub done: bool,
}

/// What a question says: `Idle`: the user was away `gap` seconds from `title`; `Resume`: carry on with it?
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Idle { title: String, gap: i64 },
    Resume { title: String },
}

/// The add field: the text field's node, and what the chips hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Adding {
    pub field: Node,
    pub client: Option<String>,
    pub estimate_min: Option<u32>,
    pub due: Option<i64>,
    pub picker: Option<Chip>,
    pub recent: Vec<String>,
    pub error: Option<String>,
    /// The quick times the "+ Jam" picker offers: `(label, action argument)`.
    pub due_picks: Vec<(String, &'static str)>,
}

/// Everything a view needs, as plain data.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub view: View,
    pub accent: Rgba,
    pub english: bool,
    pub now: i64,
    pub running: Option<Running>,
    /// Open tasks (not the running one) then the tasks done today.
    pub rows: Vec<Row>,
    pub scroll: usize,
    pub max_rows: usize,
    /// Tasks counted in the header: open ones (the running one too) and those done today.
    pub task_count: usize,
    /// Seconds worked today.
    pub today_secs: i64,
    /// `[timer] focus_minutes` when the focus timer is on ("Fokus 25 m").
    pub focus_minutes: Option<u32>,
    /// The focus cycle is linked to the running task.
    pub focus_linked: bool,
    pub pinned: bool,
    pub ask: Option<Ask>,
    pub adding: Option<Adding>,
    /// The report's body (`report::view`) for [`View::Report`].
    pub report: Option<Node>,
}

impl Model {
    /// The list rows on screen: [`MAX_ROWS`] (or fewer) from `scroll`.
    pub fn visible(&self) -> &[Row] {
        let from = self.first_row();
        &self.rows[from..(from + self.max_rows).min(self.rows.len())]
    }

    /// The first row on screen: the scroll offset, kept inside the list (a stale offset comes back so the
    /// last screenful shows).
    pub fn first_row(&self) -> usize {
        self.scroll.min(self.rows.len().saturating_sub(self.max_rows.min(self.rows.len())))
    }
}

/// The card's size in DIP for `view` with `rows` list rows on screen: the largest it gets (a running
/// task with an estimate, a picker open), so it bounds what [`node`] lays out. Width is [`W`].
pub fn size(view: View, rows: usize) -> (f32, f32) {
    let sep = |n: usize| n.saturating_sub(1) as f32;
    let h = match view {
        // padding, the row, the bar.
        View::Compact => 10.0 + RUN_H + GAP + 4.0 + 10.0,
        View::Expanded => {
            let run = RUN_H + GAP + 4.0 + GAP + BTN_H;
            // padding, header, running block, list (+ its hairlines and the "more" line), field, footer; gaps between.
            let list = rows as f32 * ROW_H + sep(rows);
            PAD + HEAD_H + GAP + run + GAP + list + GAP + MORE_H + GAP + FIELD_H - 2.0 + GAP + FOOT_H + PAD
        }
        // header, field, an error of two lines, chips, a picker (two rows, a hint of two lines), buttons; gaps of 8.
        View::Adding => PAD + (HEAD_H - 4.0) + 8.0 + FIELD_H + 8.0 + 30.0 + 8.0 + CHIP_H + 8.0 + (2.0 * CHIP_H + 12.0 + 30.0) + 8.0 + 32.0 + PAD,
        View::Question => PAD + 3.0 * 18.0 + 8.0 + 32.0 + PAD,
        View::Report => PAD + 520.0 + PAD,
    };
    (W, h)
}

/// The line "N lagi" under a list that does not fit.
const MORE_H: f32 = 18.0;

// ---- reading the app --------------------------------------------------------------------------

/// The card for `view` as it is now.
pub fn build(app: &App, view: View) -> Node {
    node(&model(app, view))
}

/// Read what the view needs from the app. The report's body is only built for [`View::Report`].
pub fn model(app: &App, view: View) -> Model {
    let (now, today) = (super::unix_now(), super::now_local().date());
    let st = app.state::<TasksState>();
    let todos = super::todos(app);
    let running_id = super::running(app);
    let accent = app.base_accent();
    let title_of = |id: u64| todos.iter().find(|t| t.id == id).map(|t| t.text.clone()).or_else(|| st.sessions.iter().rev().find(|s| s.task == id).map(|s| s.title.clone())).unwrap_or_else(|| tr("tugas tadi", "that task").to_string());

    let running = running_id.and_then(|id| todos.iter().find(|t| t.id == id)).map(|t| Running { id: t.id, title: t.text.clone(), client: t.client.clone(), estimate_min: t.estimate_min, spent: super::spent(app, t.id, now) });
    let mut rows: Vec<Row> = vec![];
    // The time of a row is added up below, for the rows that show only (each sum reads the whole log).
    let row_of = |t: &Todo| Row { id: t.id, title: t.text.clone(), client: t.client.clone(), estimate_min: t.estimate_min, due: t.due, spent: 0, done: t.done };
    rows.extend(todos.iter().filter(|t| !t.done && Some(t.id) != running_id).map(row_of));
    rows.extend(todos.iter().filter(|t| t.done && done_on(t, today)).map(row_of));
    let task_count = rows.len() + usize::from(running.is_some());

    let cfg = app.config();
    let ask = st.question.map(|q| match q {
        Question::Idle { task, gap } => Ask::Idle { title: title_of(task), gap },
        Question::Resume { task } => Ask::Resume { title: title_of(task) },
    });
    let adding = (view == View::Adding).then(|| super::show::adding_model(app, accent, now));
    let report = (view == View::Report).then(|| report::view(app, report::period(app)));
    // The room above the taskbar and the island decides how many rows show.
    let scale = app.scale().max(0.5);
    let avail = (app.shell.target.mon.h() as f32 / scale) - 2.0 * 12.0 - 40.0;
    let mut m = Model {
        view,
        accent,
        english: i18n::is_english(),
        now,
        running,
        rows,
        scroll: st.ui.scroll,
        max_rows: rows_that_fit(avail),
        task_count,
        today_secs: super::day_total(app, today, now),
        focus_minutes: cfg.timer.enabled.then_some(cfg.timer.focus_minutes),
        focus_linked: st.focus_link.is_some() && st.focus_link == running_id,
        pinned: st.ui.pinned,
        ask,
        adding,
        report,
    };
    if view == View::Expanded {
        let (from, to) = (m.first_row(), (m.first_row() + m.max_rows).min(m.rows.len()));
        for r in &mut m.rows[from..to] {
            r.spent = super::spent(app, r.id, now);
        }
    }
    m
}

/// Was the task finished on `day` (local)?
fn done_on(t: &Todo, day: NaiveDate) -> bool {
    t.done_at.and_then(|d| Local.timestamp_opt(d, 0).single()).is_some_and(|d| d.date_naive() == day)
}

// ---- the trees --------------------------------------------------------------------------------

/// The tree of a view. Always [`W`] wide.
pub fn node(m: &Model) -> Node {
    match m.view {
        View::Compact => compact(m),
        View::Expanded => expanded(m),
        View::Adding => adding(m),
        View::Question => question(m),
        View::Report => frame(col([m.report.clone().unwrap_or_else(empty)]).fill_w().pad(PAD)),
    }
}

/// The glass of the card: the hairline border and the light along the top edge, under the content.
fn frame(body: Node) -> Node {
    let shine = col(SHINE.iter().map(|&(h, a)| Node::new(Kind::Empty).h(h).fill_w().bg(Rgba::hex(0xffffff, a)))).fill_w().pad4(1.0, 1.0, 1.0, 0.0);
    stack([shine, body.fill_w()]).align(Align::Start).w(W).radius(CORNER).border(HAIRLINE).action("tasks.bg")
}

fn separator() -> Node {
    Node::new(Kind::Empty).h(1.0).fill_w().bg(LINE)
}

fn play_button(on: bool, accent: Rgba, action: String, name: &str) -> Node {
    let glyph = icons::solid(if on { icons::PAUSE } else { icons::PLAY });
    stack([icon(glyph).font_size(11.0)]).size(PLAY, PLAY).bg(if on { accent } else { color::FILL2 }).capsule().action(action).name(name)
}

/// A sentence in small print made of parts with their own colour (`client · sisa ±36 m`).
fn sub_line(parts: Vec<(String, Rgba)>) -> Node {
    let n = parts.len();
    row(parts.into_iter().enumerate().map(|(i, (s, c))| {
        let t = caption(if i > 0 { format!(" \u{b7} {s}") } else { s }).color(c);
        // The client's name gives way first.
        if i == 0 && n > 1 { t.max_w(118.0) } else { t }
    }))
}

fn estimate_part(spent: i64, estimate_min: u32, english: bool) -> (String, Rgba) {
    match estimate_note(spent, estimate_min) {
        Estimate::Left(min) => (tr_s(format!("sisa \u{b1}{}", hm(min * 60, english)), format!("\u{b1}{} left", hm(min * 60, english))), color::TEXT3),
        Estimate::Over(min) => (tr_s(format!("lewat {}", hm(min * 60, english)), format!("over {}", hm(min * 60, english))), BUOY),
    }
}

/// The running task's row: pause, title and what it stands for, the clock. `seconds` for the expanded card.
fn running_row(m: &Model, r: &Running, seconds: bool) -> Node {
    let mut parts: Vec<(String, Rgba)> = vec![];
    if let Some(c) = &r.client {
        parts.push((c.clone(), color::TEXT3));
    }
    if let Some(e) = r.estimate_min {
        parts.push(estimate_part(r.spent, e, m.english));
    }
    if parts.is_empty() {
        parts.push((tr("Sedang dikerjakan", "In progress").to_string(), color::TEXT3));
    }
    let over = r.estimate_min.is_some_and(|e| matches!(estimate_note(r.spent, e), Estimate::Over(_)));
    let titles = col([text(r.title.clone()).semibold(), sub_line(parts)]).gap(1.0).grow(1.0);
    row([play_button(true, m.accent, "tasks.pause".into(), tr("Jeda", "Pause")), titles, text(clock(r.spent, seconds)).font_size(17.0).semibold().color(if over { BUOY } else { color::WHITE })])
        .gap(10.0)
        .fill_w()
        .h(RUN_H)
}

fn estimate_bar(m: &Model, r: &Running) -> Option<Node> {
    let est = r.estimate_min?;
    let frac = r.spent as f32 / (est as f32 * 60.0);
    let over = matches!(estimate_note(r.spent, est), Estimate::Over(_));
    Some(progress(frac.clamp(0.0, 1.0)).color(if over { BUOY } else { m.accent }).track(color::FILL2).thickness(4.0))
}

fn compact(m: &Model) -> Node {
    let body = match &m.running {
        Some(r) => {
            let mut kids = vec![running_row(m, r, false).action("tasks.head")];
            kids.extend(estimate_bar(m, r));
            col(kids).gap(GAP)
        }
        None => {
            let circle = stack([icon(icons::TIMER).font_size(12.0).secondary()]).size(PLAY, PLAY).bg(color::FILL).capsule();
            let open = m.task_count;
            let sub = if open == 0 {
                tr("Tambah task untuk mulai", "Add a task to start").to_string()
            } else {
                tr_s(format!("{open} task \u{b7} hari ini {}", hm(m.today_secs, false)), format!("{} \u{b7} today {}", tasks_en(open), hm(m.today_secs, true)))
            };
            let titles = col([text(tr("Tidak ada task berjalan", "No task running")).semibold(), caption(sub)]).gap(1.0).grow(1.0);
            col([row([circle, titles]).gap(10.0).fill_w().h(RUN_H).action("tasks.head")])
        }
    };
    frame(body.fill_w().pad4(PAD, 10.0, PAD, 10.0))
}

/// The header of the expanded card: how many tasks, the pin.
fn header(m: &Model) -> Node {
    let pin = stack([icon(icons::PIN).font_size(13.0).color(if m.pinned { m.accent } else { color::TEXT3 })])
        .size(HEAD_H, HEAD_H)
        .action("tasks.pin")
        .name(if m.pinned { tr("Lepas pin", "Unpin") } else { tr("Pin kartu", "Pin the card") });
    let n = m.task_count;
    let label = tr_s(format!("Hari ini \u{b7} {n} task"), format!("Today \u{b7} {}", tasks_en(n)));
    row([text(label).font_size(12.0).secondary().grow(1.0), pin]).fill_w().h(HEAD_H).action("tasks.head")
}

fn button(label: String, glyph: &str, fill: Rgba, action: String) -> Node {
    row([icon(glyph).font_size(12.0), text(label).font_size(12.5).semibold()]).gap(6.0).center().h(BTN_H).grow(1.0).bg(fill).radius(11.0).action(action)
}

/// "Fokus 25 m" and "Selesai", under the running task.
fn run_buttons(m: &Model, r: &Running) -> Node {
    let mut kids = vec![];
    if let Some(min) = m.focus_minutes {
        kids.push(if m.focus_linked {
            // The focus cycle runs for this task: the button only says so.
            row([icon(icons::TIMER).font_size(12.0).color(m.accent), text(tr("Fokus aktif", "Focus on")).font_size(12.5).semibold().color(m.accent)]).gap(6.0).center().h(BTN_H).grow(1.0).bg(color::FILL).radius(11.0)
        } else {
            button(tr_s(format!("Fokus {min} m"), format!("Focus {min} m")), icons::TIMER, color::FILL2, "tasks.focus".into())
        });
    }
    kids.push(button(tr("Selesai", "Done").to_string(), icons::CHECK, color::FILL2, format!("tasks.done:{}", r.id)));
    row(kids).gap(8.0).fill_w()
}

fn list_row(m: &Model, r: &Row) -> Node {
    if r.done {
        let mark = stack([icon(icons::CHECK).font_size(11.0).secondary()]).size(PLAY, PLAY).bg(color::FILL).capsule().action(format!("tasks.undone:{}", r.id)).name(tr("Buka lagi", "Open again"));
        // A line through the title as wide as its text: a stack is as wide as its widest child.
        let title = stack([text(r.title.clone()).tertiary(), Node::new(Kind::Empty).h(1.0).fill_w().bg(color::TEXT3)]);
        return row([mark, row([title]).grow(1.0), text(spent_text(r.spent, m.english)).font_size(12.0).tertiary()]).gap(10.0).fill_w().h(ROW_H);
    }
    let mut parts: Vec<(String, Rgba)> = vec![];
    if let Some(c) = &r.client {
        parts.push((c.clone(), color::TEXT3));
    }
    if let Some(e) = r.estimate_min {
        parts.push((format!("~{}", hm(i64::from(e) * 60, m.english)), color::TEXT3));
    }
    if let Some(d) = r.due {
        parts.push((due_text(d, m.now, m.english), if d < m.now { BUOY } else { color::TEXT3 }));
    }
    let mut titles = col([text(r.title.clone())]).gap(1.0).grow(1.0);
    if !parts.is_empty() {
        titles = titles.child(sub_line(parts));
    }
    let time = text(spent_text(r.spent, m.english)).font_size(12.0).color(if r.spent < 30 { color::TEXT3 } else { color::TEXT2 });
    row([play_button(false, m.accent, format!("tasks.start:{}", r.id), tr("Mulai", "Start")), titles, time]).gap(10.0).fill_w().h(ROW_H)
}

fn expanded(m: &Model) -> Node {
    let mut kids = vec![header(m)];
    if let Some(r) = &m.running {
        kids.push(running_row(m, r, true).action("tasks.head"));
        kids.extend(estimate_bar(m, r));
        kids.push(run_buttons(m, r));
    }
    let (first, shown) = (m.first_row(), m.visible());
    if !shown.is_empty() {
        // A hairline above every row but the first of a list that starts the card (the running task is above it otherwise).
        let mut list = vec![];
        for (i, r) in shown.iter().enumerate() {
            if i > 0 || m.running.is_some() {
                list.push(separator());
            }
            list.push(list_row(m, r));
        }
        kids.push(col(list).fill_w());
    }
    let (above, below) = (first, m.rows.len().saturating_sub(first + shown.len()));
    if above + below > 0 {
        let mut hint = vec![];
        if above > 0 {
            hint.push(icon(icons::CHEVRON_UP).font_size(9.0).tertiary());
        }
        if below > 0 {
            hint.push(icon(icons::CHEVRON_DOWN).font_size(9.0).tertiary());
        }
        let more = tr_s(format!("{} lagi \u{b7} gulir", above + below), format!("{} more \u{b7} scroll", above + below));
        hint.push(caption(more));
        kids.push(row(hint).gap(4.0).center().fill_w().h(MORE_H));
    }
    kids.push(row([text(tr("+ Tambah task", "+ Add a task")).secondary()]).h(FIELD_H - 2.0).pad_xy(11.0, 0.0).fill_w().bg(color::FILL).radius(12.0).action("tasks.add_open"));
    let total = tr_s(format!("Hari ini {}", hm(m.today_secs, false)), format!("Today {}", hm(m.today_secs, true)));
    let report = row([text(tr("Laporan", "Report")).font_size(12.0).secondary(), icon(icons::CHEVRON_RIGHT).font_size(10.0).tertiary()])
        .gap(3.0)
        .h(FOOT_H)
        .action("tasks.report")
        .name(tr("Laporan", "Report"));
    kids.push(row([text(total).font_size(12.0).secondary(), spacer(), report]).fill_w().h(FOOT_H));
    frame(col(kids).gap(GAP).fill_w().pad(PAD))
}

fn chip(label: String, action: String, on: Option<Rgba>, clear: Option<String>) -> Node {
    match on {
        None => row([text(label).font_size(12.0).secondary()]).h(CHIP_H).pad_xy(10.0, 0.0).capsule().border(Rgba::hex(0xffffff, 0.2)).action(action),
        Some(accent) => {
            let x = stack([icon(icons::CLOSE).font_size(8.0)]).size(18.0, CHIP_H).action(clear.unwrap_or_default()).name(tr("Hapus", "Remove"));
            row([text(label).font_size(12.0).semibold().max_w(104.0), x]).gap(2.0).h(CHIP_H).pad4(10.0, 0.0, 4.0, 0.0).capsule().bg(accent.alpha(0.4)).action(action)
        }
    }
}

/// A quick choice of a picker: dashed, sharing the row's width with the others.
fn pick(label: String, action: String) -> Node {
    row([text(label).font_size(12.0).secondary().text_center().grow(1.0)]).h(CHIP_H).pad_xy(6.0, 0.0).grow(1.0).capsule().border(Rgba::hex(0xffffff, 0.25)).dashed().action(action)
}

fn picker(a: &Adding, chip: Chip, english: bool) -> Node {
    let hint = |s: String| caption(s).lines(2);
    match chip {
        Chip::Client => {
            let mut kids: Vec<Node> = a.recent.chunks(3).map(|c| row(c.iter().map(|n| pick(n.clone(), format!("tasks.pick_client:{n}")))).gap(6.0).fill_w()).collect();
            kids.push(hint(if a.recent.is_empty() {
                tr_s("Belum ada klien. Ketik @nama di kolom.".into(), "No clients yet. Type @name in the field.".into())
            } else {
                tr_s("atau ketik @nama di kolom".into(), "or type @name in the field".into())
            }));
            col(kids).gap(6.0).fill_w()
        }
        Chip::Estimate => {
            let opts = [(15, "15 m"), (30, "30 m"), (60, if english { "1 h" } else { "1 j" }), (120, if english { "2 h" } else { "2 j" }), (240, if english { "4 h" } else { "4 j" })];
            col([row(opts.iter().map(|&(min, label)| pick(label.to_string(), format!("tasks.pick_estimate:{min}")))).gap(6.0).fill_w(), hint(tr_s("atau ketik ~2j di kolom".into(), "or type ~2h in the field".into()))]).gap(6.0).fill_w()
        }
        Chip::Due => {
            let picks = row(a.due_picks.iter().map(|(label, arg)| pick(label.clone(), format!("tasks.pick_due:{arg}")))).gap(6.0).fill_w();
            col([picks, hint(tr_s("atau ketik jam 4, besok 09:00 di kolom".into(), "or type at 4pm, tomorrow 09:00 in the field".into()))]).gap(6.0).fill_w()
        }
    }
}

fn adding(m: &Model) -> Node {
    let Some(a) = &m.adding else { return frame(empty()) };
    let head = row([text(tr("Task baru", "New task")).font_size(12.0).secondary().grow(1.0), caption(tr("Esc batal", "Esc cancels"))]).fill_w().h(HEAD_H - 4.0).action("tasks.head");
    let field = row([a.field.clone()]).h(FIELD_H).pad_xy(11.0, 0.0).fill_w().bg(color::FILL).radius(12.0).action(FIELD);
    let mut kids = vec![head, field];
    if let Some(e) = &a.error {
        kids.push(caption(e.clone()).color(BUOY).lines(2));
    }
    let en = m.english;
    let client = match &a.client {
        Some(c) => chip(c.clone(), "tasks.chip:client".into(), Some(m.accent), Some("tasks.chip_clear:client".into())),
        None => chip(tr("+ Klien", "+ Client").to_string(), "tasks.chip:client".into(), None, None),
    };
    let estimate = match a.estimate_min {
        Some(e) => chip(format!("~{}", hm(i64::from(e) * 60, en)), "tasks.chip:estimate".into(), Some(m.accent), Some("tasks.chip_clear:estimate".into())),
        None => chip(tr("+ Perkiraan", "+ Estimate").to_string(), "tasks.chip:estimate".into(), None, None),
    };
    let due = match a.due {
        Some(d) => chip(due_text(d, m.now, en), "tasks.chip:due".into(), Some(m.accent), Some("tasks.chip_clear:due".into())),
        None => chip(tr("+ Jam", "+ Time").to_string(), "tasks.chip:due".into(), None, None),
    };
    kids.push(row([client, estimate, due]).gap(6.0).fill_w());
    if let Some(p) = a.picker {
        kids.push(picker(a, p, en));
    }
    let plain = row([text(tr("Tambah", "Add")).font_size(12.5).semibold()]).center().h(32.0).grow(1.0).bg(color::FILL2).radius(11.0).action("tasks.add_commit");
    let go = row([icon(icons::solid(icons::PLAY)).font_size(10.0), text(tr("Tambah & mulai", "Add & start")).font_size(12.5).semibold()])
        .gap(6.0)
        .center()
        .h(32.0)
        .grow(1.5)
        .bg(m.accent)
        .radius(11.0)
        .action("tasks.add_start");
    kids.push(row([plain, go]).gap(8.0).fill_w());
    frame(col(kids).gap(8.0).fill_w().pad(PAD))
}

fn question(m: &Model) -> Node {
    let Some(ask) = &m.ask else { return frame(empty()) };
    let (message, yes, no) = match ask {
        Ask::Idle { title, gap } => (
            tr_s(
                format!("Kamu tidak di depan PC {}. Potong dari \u{201c}{title}\u{201d}?", away_text(*gap, false)),
                format!("You were away from the PC for {}. Cut it from \u{201c}{title}\u{201d}?", away_text(*gap, true)),
            ),
            (tr_s(format!("Potong {}", hm(*gap, false)), format!("Cut {}", hm(*gap, true))), "tasks.idle_cut"),
            (tr("Tetap hitung", "Keep it").to_string(), "tasks.idle_keep"),
        ),
        Ask::Resume { title } => (
            tr_s(format!("Lanjutkan \u{201c}{title}\u{201d}? Komputer tadi tidur atau terkunci."), format!("Carry on with \u{201c}{title}\u{201d}? The PC was asleep or locked.")),
            (tr("Lanjutkan", "Resume").to_string(), "tasks.resume"),
            (tr("Tidak", "No").to_string(), "tasks.dismiss_resume"),
        ),
    };
    let yes = row([text(yes.0).font_size(12.5).semibold()]).center().h(32.0).grow(1.0).bg(m.accent).radius(11.0).action(yes.1);
    let no = row([text(no.0).font_size(12.5).semibold()]).center().h(32.0).grow(1.0).bg(color::FILL2).radius(11.0).action(no.1);
    frame(col([text(message).lines(3).h(3.0 * 18.0).fill_w(), row([yes, no]).gap(8.0).fill_w()]).gap(8.0).fill_w().pad(PAD))
}

/// `14 menit`, `1 jam 5 menit`: how long the user was away, in words.
pub fn away_text(secs: i64, english: bool) -> String {
    let minutes = ((secs.max(0) + 30) / 60).max(1);
    let (h, m) = (minutes / 60, minutes % 60);
    match (english, h, m) {
        (false, 0, m) => format!("{m} menit"),
        (false, h, 0) => format!("{h} jam"),
        (false, h, m) => format!("{h} jam {m} menit"),
        (true, 0, m) => format!("{m} {}", if m == 1 { "minute" } else { "minutes" }),
        (true, h, 0) => format!("{h} {}", if h == 1 { "hour" } else { "hours" }),
        (true, h, m) => format!("{h} h {m} min"),
    }
}

/// The quick times the "+ Jam" chip offers at `now`: in an hour, today at 17.00 (while that is ahead),
/// tomorrow at 09.00 - as `(label, argument of tasks.pick_due)`.
pub fn due_picks(now: i64, english: bool) -> Vec<(String, &'static str)> {
    let mut out = vec![(tr_s("1 jam lagi".into(), "In 1 hour".into()), "h1")];
    let today_5pm = Local.timestamp_opt(now, 0).single().and_then(|n| n.with_hour(17)).and_then(|d| d.with_minute(0)).and_then(|d| d.with_second(0));
    if today_5pm.is_some_and(|d| d.timestamp() > now + 60) {
        out.push((if english { "Today 17:00".into() } else { "Hari ini 17.00".into() }, "today"));
    }
    out.push((if english { "Tomorrow 09:00".into() } else { "Besok 09.00".into() }, "tomorrow"));
    out
}

/// The moment a quick pick of the "+ Jam" chip stands for (Unix seconds).
pub fn due_for_pick(arg: &str, now: i64) -> Option<i64> {
    let n = Local.timestamp_opt(now, 0).single()?;
    let at = |d: chrono::DateTime<Local>, h: u32| Local.from_local_datetime(&d.date_naive().and_hms_opt(h, 0, 0)?).earliest();
    match arg {
        "h1" => Some(now + 3600),
        "today" => at(n, 17).map(|d| d.timestamp()),
        "tomorrow" => at(n + chrono::Duration::days(1), 9).map(|d| d.timestamp()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::{self, Laid, Op, tests::Fake};

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp()
    }

    #[test]
    fn the_english_count_of_tasks_has_a_singular() {
        assert_eq!(tasks_en(1), "1 task");
        assert_eq!(tasks_en(0), "0 tasks");
        assert_eq!(tasks_en(2), "2 tasks");
        assert_eq!(tasks_en(12), "12 tasks");
    }

    fn run(title: &str, client: Option<&str>, estimate_min: Option<u32>, spent: i64) -> Running {
        Running { id: 1, title: title.into(), client: client.map(str::to_string), estimate_min, spent }
    }

    fn row_of(id: u64, title: &str) -> Row {
        Row { id, title: title.into(), client: None, estimate_min: None, due: None, spent: 0, done: false }
    }

    fn model(view: View, running: Option<Running>, rows: Vec<Row>) -> Model {
        Model {
            view,
            accent: Rgba::hex(0x1B5CFF, 1.0),
            english: false,
            now: at(2026, 12, 3, 14, 0),
            task_count: rows.len() + usize::from(running.is_some()),
            running,
            rows,
            scroll: 0,
            max_rows: MAX_ROWS,
            today_secs: 2 * 3600 + 29 * 60,
            focus_minutes: Some(25),
            focus_linked: false,
            pinned: false,
            ask: None,
            adding: None,
            report: None,
        }
    }

    fn laid(n: &Node) -> ((f32, f32), Laid) {
        layout::layout(n, &Fake, 0.0, 0.0, W)
    }

    fn texts(l: &Laid) -> Vec<(String, Rgba)> {
        l.ops.iter().filter_map(|o| if let Op::Text { t, .. } = o { Some((t.s.clone(), t.color)) } else { None }).collect()
    }

    fn actions(l: &Laid) -> Vec<String> {
        l.hits.iter().map(|h| h.action.clone()).collect()
    }

    #[test]
    fn long_title_ellipsizes() {
        let long = "w".repeat(300);
        let r = run(&long, Some("Studio Rana"), Some(120), 5000);
        for (m, name) in [
            (model(View::Compact, Some(r.clone()), vec![]), "compact"),
            (model(View::Expanded, Some(r.clone()), vec![row_of(2, &long)]), "expanded"),
        ] {
            let ((w, _), l) = laid(&node(&m));
            assert!(w <= W + 0.01, "{name}: the card is {w} wide");
            for op in &l.ops {
                if let Op::Text { r, t } = op {
                    assert!(r.x >= -0.01 && r.x + r.w <= W + 0.01, "{name}: text {:?} runs out of the card: {r:?}", &t.s[..t.s.len().min(12)]);
                    if t.s.contains("www") {
                        assert_eq!(t.max_lines, 1, "{name}: a title is one line, cut with an ellipsis");
                    }
                }
            }
            for h in &l.hits {
                assert!(h.rect.x >= -0.01 && h.rect.x + h.rect.w <= W + 0.01, "{name}: {} runs out of the card: {:?}", h.action, h.rect);
            }
        }
        // A long client name gives way before the estimate part does.
        let r = run("Desain logo", Some(&"k".repeat(80)), Some(120), 5000);
        let (_, l) = laid(&node(&model(View::Compact, Some(r), vec![])));
        assert!(texts(&l).iter().any(|(s, _)| s.contains("sisa")), "the estimate stays: {:?}", texts(&l));
    }

    #[test]
    fn list_scrolls_after_8_rows() {
        let rows: Vec<Row> = (2..14).map(|i| row_of(i, &format!("Task {i}"))).collect();
        let mut m = model(View::Expanded, Some(run("Desain logo", None, None, 60)), rows);
        let starts = |m: &Model| actions(&laid(&node(m)).1).iter().filter(|a| a.starts_with("tasks.start:")).count();
        assert_eq!(starts(&m), 8, "twelve tasks, eight rows");
        let (_, l) = laid(&node(&m));
        assert!(actions(&l).contains(&"tasks.start:2".to_string()) && !actions(&l).contains(&"tasks.start:10".to_string()));
        assert!(texts(&l).iter().any(|(s, _)| s.contains("4 lagi")), "{:?}", texts(&l));
        // Scrolled to the end: the last eight, and nothing more below (the hint is about what is above).
        m.scroll = 4;
        let (_, l) = laid(&node(&m));
        assert!(actions(&l).contains(&"tasks.start:13".to_string()) && !actions(&l).contains(&"tasks.start:2".to_string()));
        assert_eq!(starts(&m), 8);
        // Past the end is the end: still a full screen of rows, the last ones.
        m.scroll = 99;
        assert!(actions(&laid(&node(&m)).1).contains(&"tasks.start:13".to_string()));
        assert_eq!(starts(&m), 8);
        assert_eq!(m.first_row(), 4);
        // Eight or fewer: no hint, no scrolling.
        let few = model(View::Expanded, None, (2..10).map(|i| row_of(i, "x")).collect());
        assert!(!texts(&laid(&node(&few)).1).iter().any(|(s, _)| s.contains("lagi")));
        // The room above the taskbar can lower the number of rows, never below one.
        assert_eq!(rows_that_fit(2000.0), MAX_ROWS);
        assert_eq!(rows_that_fit(10.0), 1);
        let mut small = m.clone();
        small.max_rows = 3;
        small.scroll = 0;
        assert_eq!(starts(&small), 3);
    }

    #[test]
    fn over_estimate_shows_lewat_in_buoy() {
        // 2 hours estimated, 2 h 12 m spent.
        let over = run("Desain logo", Some("Kopi Senja"), Some(120), 132 * 60 + 10);
        let (_, l) = laid(&node(&model(View::Compact, Some(over.clone()), vec![])));
        let lewat: Vec<_> = texts(&l).into_iter().filter(|(s, _)| s.contains("lewat")).collect();
        assert_eq!(lewat.len(), 1, "{:?}", texts(&l));
        assert!(lewat[0].0.contains("lewat 12 m"), "{:?}", lewat[0]);
        assert_eq!(lewat[0].1, BUOY);
        // The clock and the bar turn Buoy too, and the bar is full.
        assert!(texts(&l).iter().any(|(s, c)| s == "2:12" && *c == BUOY), "{:?}", texts(&l));
        let bar = l.ops.iter().rev().find_map(|o| if let Op::Fill { r, color, radius, .. } = o { (r.h == 4.0 && *radius == 2.0).then_some((r.w, *color)) } else { None }).unwrap();
        assert_eq!(bar.1, BUOY);
        // Under the estimate: "sisa ±36 m", in the faint colour, the bar in the accent.
        let under = run("Desain logo", Some("Kopi Senja"), Some(120), 84 * 60 + 10);
        let m = model(View::Compact, Some(under), vec![]);
        let (_, l) = laid(&node(&m));
        let sisa: Vec<_> = texts(&l).into_iter().filter(|(s, _)| s.contains("sisa")).collect();
        assert_eq!(sisa.len(), 1);
        assert!(sisa[0].0.contains("sisa \u{b1}36 m"), "{:?}", sisa[0]);
        assert_ne!(sisa[0].1, BUOY);
        assert!(!texts(&l).iter().any(|(s, _)| s.contains("lewat")));
        assert!(l.ops.iter().any(|o| matches!(o, Op::Fill { color, .. } if *color == m.accent)), "the bar in the accent");
        // No estimate: no bar, no "sisa".
        let (_, l) = laid(&node(&model(View::Compact, Some(run("Desain logo", Some("Kopi Senja"), None, 600)), vec![])));
        assert!(!texts(&l).iter().any(|(s, _)| s.contains("sisa") || s.contains("lewat")));
        assert!(!l.ops.iter().any(|o| matches!(o, Op::Fill { r, radius, .. } if r.h == 4.0 && *radius == 2.0)), "no bar without an estimate");
    }

    #[test]
    fn the_estimate_counts_on_the_minutes_the_clock_changes_on() {
        // 2 h = 7200 s. Left: whole minutes rounded up.
        assert_eq!(estimate_note(0, 120), Estimate::Left(120));
        assert_eq!(estimate_note(84 * 60 + 10, 120), Estimate::Left(36));
        assert_eq!(estimate_note(119 * 60 + 59, 120), Estimate::Left(1));
        assert_eq!(estimate_note(119 * 60, 120), Estimate::Left(1));
        // Reached: over by nothing, then by whole minutes.
        assert_eq!(estimate_note(7200, 120), Estimate::Over(0));
        assert_eq!(estimate_note(7200 + 59, 120), Estimate::Over(0));
        assert_eq!(estimate_note(7200 + 60, 120), Estimate::Over(1));
        assert_eq!(estimate_note(132 * 60 + 10, 120), Estimate::Over(12));
        // The left side changes on the second the clock changes its minute on (spent % 60 == 0), and
        // not in between: that is why the compact card needs a tick once a minute only.
        let left_at = |s: i64| match estimate_note(s, 120) {
            Estimate::Left(m) => m,
            Estimate::Over(_) => -1,
        };
        assert_eq!(left_at(599) - left_at(600), 1, "at 10 m 0 s it goes from 111 to 110");
        assert_eq!(left_at(600), left_at(659), "and stays 110 for the whole minute");
        assert_eq!(left_at(600) - left_at(660), 1, "a minute later one less");
    }

    #[test]
    fn clocks_and_times_read_the_way_the_mockup_does() {
        assert_eq!(clock(1 * 3600 + 24 * 60 + 10, true), "1:24:10");
        assert_eq!(clock(1 * 3600 + 24 * 60 + 10, false), "1:24");
        assert_eq!(clock(45 * 60, false), "0:45");
        assert_eq!(clock(-5, true), "0:00:00");
        assert_eq!(spent_text(0, false), "\u{2013}");
        assert_eq!(spent_text(45 * 60, false), "45 m");
        assert_eq!(spent_text(3900, false), "1 j 05 m");
        let now = at(2026, 12, 3, 14, 0);
        assert_eq!(due_text(at(2026, 12, 3, 16, 0), now, false), "jam 16.00");
        assert_eq!(due_text(at(2026, 12, 3, 16, 0), now, true), "at 16:00");
        assert_eq!(due_text(at(2026, 12, 4, 9, 0), now, false), "besok 09.00");
        assert_eq!(due_text(at(2026, 12, 9, 9, 30), now, false), "9 Des 09.30");
        assert_eq!(due_text(at(2026, 12, 9, 9, 30), now, true), "Dec 9 09:30");
        assert_eq!(away_text(14 * 60, false), "14 menit");
        assert_eq!(away_text(65 * 60, false), "1 jam 5 menit");
        assert_eq!(away_text(14 * 60, true), "14 minutes");
        assert_eq!(away_text(10, false), "1 menit");
    }

    #[test]
    fn recent_clients_are_the_latest_used_first() {
        let todo = |id: u64, client: &str, created: i64| Todo { id, text: "x".into(), client: Some(client.into()), created: Some(created), ..Todo::default() };
        let session = |client: &str, end: i64| super::super::log::Session { task: 9, title: "y".into(), client: Some(client.into()), start: end - 60, end };
        let todos = vec![todo(1, "Kopi Senja", 100), todo(2, "Studio Rana", 200), todo(3, "kopi senja", 150), Todo { id: 4, text: "z".into(), ..Todo::default() }];
        // Studio Rana was added last, Kopi Senja has the latest session, a third only a session.
        let sessions = vec![session("Kopi Senja", 500), session("Toko Buku", 300)];
        assert_eq!(recent_clients(&todos, &sessions, 6), ["Kopi Senja", "Toko Buku", "Studio Rana"]);
        assert_eq!(recent_clients(&todos, &sessions, 2), ["Kopi Senja", "Toko Buku"]);
        assert_eq!(recent_clients(&[], &[], 6), Vec::<String>::new());
        // Six at most, even with more clients.
        let many: Vec<Todo> = (0..10).map(|i| todo(i, &format!("Klien {i}"), i as i64)).collect();
        assert_eq!(recent_clients(&many, &[], 6).len(), 6);
        assert_eq!(recent_clients(&many, &[], 6)[0], "Klien 9");
    }

    #[test]
    fn the_views_have_the_sizes_size_says() {
        let r = run("Desain logo", Some("Kopi Senja"), Some(120), 5000);
        // Compact: the size is exact with an estimate, and smaller without a bar.
        let ((w, h), _) = laid(&node(&model(View::Compact, Some(r.clone()), vec![])));
        assert_eq!((w, h), size(View::Compact, 0));
        let ((_, h2), _) = laid(&node(&model(View::Compact, Some(run("x", None, None, 5)), vec![])));
        assert!(h2 < h);
        // Expanded: never taller than size() says, for any number of rows, with or without a running task.
        for rows in [0usize, 1, 3, 8] {
            let list: Vec<Row> = (2..2 + rows as u64).map(|i| row_of(i, "x")).collect();
            for run in [Some(r.clone()), None] {
                let ((w, h), l) = laid(&node(&model(View::Expanded, run.clone(), list.clone())));
                assert_eq!(w, W);
                assert!(h <= size(View::Expanded, rows).1 + 0.01, "{rows} rows, running {}: {h} > {}", run.is_some(), size(View::Expanded, rows).1);
                assert!(l.hits.iter().all(|h| h.rect.y >= 0.0), "nothing above the card");
            }
        }
        // Full: running with an estimate and eight rows is exactly size().
        let list: Vec<Row> = (2..10).map(|i| row_of(i, "x")).collect();
        let more: Vec<Row> = (2..12).map(|i| row_of(i, "x")).collect();
        let ((_, full), _) = laid(&node(&model(View::Expanded, Some(r.clone()), more)));
        let ((_, eight), _) = laid(&node(&model(View::Expanded, Some(r), list)));
        assert!(eight <= size(View::Expanded, 8).1 + 0.01 && full <= size(View::Expanded, 8).1 + 0.01 + MORE_H + GAP);
        // The question and adding views fit their sizes too.
        let mut q = model(View::Question, None, vec![]);
        q.ask = Some(Ask::Idle { title: "Desain logo".into(), gap: 14 * 60 });
        let ((_, h), _) = laid(&node(&q));
        assert!(h <= size(View::Question, 0).1 + 0.01, "{h}");
    }

    #[test]
    fn the_expanded_card_offers_what_the_mockup_does() {
        let r = run("Desain logo", Some("Kopi Senja"), Some(120), 5000);
        let mut list = vec![row_of(2, "Revisi landing page"), row_of(3, "Balas email klien")];
        list[1].due = Some(at(2026, 12, 3, 16, 0));
        list.push(Row { done: true, ..row_of(4, "Kirim invoice November") });
        let m = model(View::Expanded, Some(r), list);
        let (_, l) = laid(&node(&m));
        let a = actions(&l);
        for want in ["tasks.pause", "tasks.focus", "tasks.done:1", "tasks.start:2", "tasks.start:3", "tasks.undone:4", "tasks.add_open", "tasks.report", "tasks.pin", "tasks.head", "tasks.bg"] {
            assert!(a.contains(&want.to_string()), "no {want}: {a:?}");
        }
        let t: Vec<String> = texts(&l).into_iter().map(|(s, _)| s).collect();
        for want in ["Hari ini \u{b7} 4 task", "Desain logo", "Fokus 25 m", "Selesai", "Revisi landing page", "jam 16.00", "+ Tambah task", "Hari ini 2 j 29 m", "Laporan", "1:23:20"] {
            assert!(t.iter().any(|s| s.contains(want)), "no {want:?} in {t:?}");
        }
        // The innermost hit is the button, not the header or the card behind it.
        let pause = l.hits.iter().find(|h| h.action == "tasks.pause").unwrap().rect;
        assert_eq!(l.hit_at(pause.cx(), pause.cy()).unwrap().action, "tasks.pause");
        // Without the focus timer there is no focus button; nothing running: no running block, no done button.
        let mut off = m.clone();
        off.focus_minutes = None;
        assert!(!actions(&laid(&node(&off)).1).contains(&"tasks.focus".to_string()));
        let idle = model(View::Expanded, None, vec![row_of(2, "Revisi landing page")]);
        let a = actions(&laid(&node(&idle)).1);
        assert!(!a.iter().any(|x| x.starts_with("tasks.done") || x == "tasks.pause" || x == "tasks.focus"), "{a:?}");
        // A focus already linked to the task: the button says so and does nothing.
        let mut linked = m.clone();
        linked.focus_linked = true;
        let (_, l) = laid(&node(&linked));
        assert!(!actions(&l).contains(&"tasks.focus".to_string()));
        assert!(texts(&l).iter().any(|(s, _)| s == "Fokus aktif"));
        // The pin shows its state.
        let mut pinned = m.clone();
        pinned.pinned = true;
        let (_, l) = laid(&node(&pinned));
        let pin = l.ops.iter().find_map(|o| if let Op::Text { t, .. } = o { (t.s == icons::PIN).then_some(t.color) } else { None }).unwrap();
        assert_eq!(pin, pinned.accent);
    }

    #[test]
    fn compact_without_a_task_invites_instead_of_showing_a_clock() {
        let m = model(View::Compact, None, vec![row_of(2, "a"), row_of(3, "b")]);
        let (_, l) = laid(&node(&m));
        let t: Vec<String> = texts(&l).into_iter().map(|(s, _)| s).collect();
        assert!(t.iter().any(|s| s == "Tidak ada task berjalan"), "{t:?}");
        assert!(t.iter().any(|s| s.contains("2 task")), "{t:?}");
        assert!(!actions(&l).iter().any(|a| a.starts_with("tasks.start") || a == "tasks.pause"));
        assert!(actions(&l).contains(&"tasks.head".to_string()));
    }

    #[test]
    fn a_question_has_two_answers() {
        let mut m = model(View::Question, None, vec![]);
        m.ask = Some(Ask::Idle { title: "Desain logo".into(), gap: 14 * 60 });
        let (_, l) = laid(&node(&m));
        let t: Vec<String> = texts(&l).into_iter().map(|(s, _)| s).collect();
        assert!(t.iter().any(|s| s.contains("14 menit") && s.contains("Desain logo")), "{t:?}");
        assert!(t.contains(&"Potong 14 m".to_string()) && t.contains(&"Tetap hitung".to_string()), "{t:?}");
        assert!(actions(&l).contains(&"tasks.idle_cut".to_string()) && actions(&l).contains(&"tasks.idle_keep".to_string()));
        m.ask = Some(Ask::Resume { title: "Desain logo".into() });
        let (_, l) = laid(&node(&m));
        assert!(actions(&l).contains(&"tasks.resume".to_string()) && actions(&l).contains(&"tasks.dismiss_resume".to_string()));
    }

    #[test]
    fn the_adding_view_shows_the_chips_and_their_picker() {
        let mut m = model(View::Adding, None, vec![]);
        m.adding = Some(Adding {
            field: text("Revisi landing page"),
            client: Some("Studio Rana".into()),
            estimate_min: None,
            due: None,
            picker: Some(Chip::Client),
            recent: vec!["Kopi Senja".into(), "Studio Rana".into(), "Toko Buku".into(), "A".into()],
            error: Some("Nama task kosong".into()),
            due_picks: due_picks(m.now, false),
        });
        let (_, l) = laid(&node(&m));
        let a = actions(&l);
        for want in [FIELD, "tasks.chip:client", "tasks.chip_clear:client", "tasks.chip:estimate", "tasks.chip:due", "tasks.pick_client:Kopi Senja", "tasks.pick_client:A", "tasks.add_commit", "tasks.add_start"] {
            assert!(a.contains(&want.to_string()), "no {want}: {a:?}");
        }
        assert!(!a.contains(&"tasks.chip_clear:estimate".to_string()), "an empty chip has no cross");
        let t: Vec<String> = texts(&l).into_iter().map(|(s, _)| s).collect();
        assert!(t.contains(&"+ Perkiraan".to_string()) && t.contains(&"+ Jam".to_string()) && t.contains(&"Nama task kosong".to_string()), "{t:?}");
        // Another picker.
        m.adding.as_mut().unwrap().picker = Some(Chip::Estimate);
        let a = actions(&laid(&node(&m)).1);
        for min in [15, 30, 60, 120, 240] {
            assert!(a.contains(&format!("tasks.pick_estimate:{min}")), "{a:?}");
        }
        m.adding.as_mut().unwrap().picker = Some(Chip::Due);
        let a = actions(&laid(&node(&m)).1);
        assert!(a.contains(&"tasks.pick_due:h1".to_string()) && a.contains(&"tasks.pick_due:tomorrow".to_string()), "{a:?}");
        // The two buttons always; the card is the same width as every view.
        let ((w, h), _) = laid(&node(&m));
        assert_eq!(w, W);
        assert!(h <= size(View::Adding, 0).1 + 0.01, "{h} > {}", size(View::Adding, 0).1);
    }

    #[test]
    fn quick_times_and_the_moments_they_stand_for() {
        let morning = at(2026, 12, 3, 9, 30);
        let evening = at(2026, 12, 3, 18, 0);
        let args = |now: i64| due_picks(now, false).into_iter().map(|(_, a)| a).collect::<Vec<_>>();
        assert_eq!(args(morning), ["h1", "today", "tomorrow"]);
        assert_eq!(args(evening), ["h1", "tomorrow"], "5 pm is over");
        assert_eq!(due_for_pick("h1", morning), Some(morning + 3600));
        assert_eq!(due_for_pick("today", morning), Some(at(2026, 12, 3, 17, 0)));
        assert_eq!(due_for_pick("tomorrow", evening), Some(at(2026, 12, 4, 9, 0)));
        assert_eq!(due_for_pick("nonsense", morning), None);
        assert_eq!(Chip::parse("client"), Some(Chip::Client));
        assert_eq!(Chip::parse("x"), None);
    }

    #[test]
    fn the_card_is_glass_without_blur() {
        let (_, l) = laid(&node(&model(View::Compact, Some(run("x", None, None, 5)), vec![])));
        // A hairline border all around (the first op) and a soft highlight on the top edge.
        assert!(matches!(&l.ops[0], Op::Stroke { color, width, .. } if *color == HAIRLINE && *width == 1.0), "{:?}", l.ops[0]);
        let shine: Vec<_> = l.ops.iter().filter(|o| matches!(o, Op::Fill { r, color, .. } if r.y < 24.0 && r.w > 280.0 && color.r == 1.0 && color.a < 0.2)).collect();
        assert_eq!(shine.len(), SHINE.len(), "{shine:?}");
        // The highlight fades down.
        let alphas: Vec<f32> = shine.iter().map(|o| if let Op::Fill { color, .. } = o { color.a } else { 0.0 }).collect();
        assert!(alphas.windows(2).all(|w| w[0] > w[1]), "{alphas:?}");
        assert!(alphas[0] <= 0.14 && alphas[0] >= 0.10);
    }
}
