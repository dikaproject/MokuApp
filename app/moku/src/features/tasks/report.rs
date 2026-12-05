//! Reports of the task card: the time per client for a week or a month, and its CSV export.
//!
//! * [`Period`] is the week (Monday to Sunday, local time) or the month on show; the card steps back to
//!   earlier ones and never past the one it is in.
//! * [`aggregate`] adds the sessions of a period up per client and per task. A session counts for the
//!   **current** client of its task while the task is still in the list (so giving a task its client late
//!   moves its whole history), and for the client copied into the session when the task is gone. Clients
//!   are grouped without regard to case, largest first, "Tanpa klien" last.
//! * [`csv`] is one row per session, in the separator Windows uses for lists ([`list_separator`]) so
//!   Excel opens it in columns; [`export`] writes it to the Downloads folder and [`reveal`] shows it there.
//! * [`view`] is the body the card shows for the report. It counts the running session (and the part of it
//!   idle holds) with the sessions of the log, in the way [`run::spent`] and [`run::day_total`] do, so
//!   the total of today here is the card's "Hari ini". The card (Task 4) calls [`open`] when the report is
//!   opened and `view(app, period(app))` to draw it; the actions of the view are `tasks.report_kind:week|month`,
//!   `tasks.report_step:-1|1`, `tasks.report_client:<name>` (empty for "Tanpa klien"), `tasks.report_export`
//!   and `tasks.back`.
//!
//! Everything but the Windows calls (the list separator, the Downloads folder, Explorer) is pure and tested.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chrono::{Datelike, Days, Local, NaiveDate, TimeDelta, TimeZone};
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SLIST};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::PCWSTR;

use super::log::{self, Session};
use super::run;
use super::store::Todo;
use super::{TasksState, now_local, unix_now};
use crate::app::{App, Redraw};
use crate::i18n::{self, tr, tr_s};
use crate::ui::{Align, Node, Rgba, caption, col, color, icon, icon_button, icons, label, progress, row, spacer, stack, text, typo};

/// Clients shown at most; the rest is summed up in one line (the CSV has all of them).
const MAX_CLIENTS: usize = 8;
/// Tasks of an opened client shown at most.
const MAX_TASKS: usize = 8;
/// The `(2)`, `(3)` ... an export may take before it gives up.
const MAX_EXPORTS: u32 = 999;

// ---- periods ----------------------------------------------------------------------------------

/// Week or month: the two tabs of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PeriodKind {
    #[default]
    Week,
    Month,
}

/// The stretch of time a report covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    /// The week that begins on this Monday and ends on the Sunday after it.
    Week(NaiveDate),
    /// A month: year and month (1..=12).
    Month(i32, u32),
}

impl Period {
    /// The week (Monday to Sunday) that holds `day`.
    pub fn week_of(day: NaiveDate) -> Period {
        Period::Week(day - Days::new(u64::from(day.weekday().num_days_from_monday())))
    }

    /// The week or month `today` is in.
    pub fn current(kind: PeriodKind, today: NaiveDate) -> Period {
        match kind {
            PeriodKind::Week => Period::week_of(today),
            PeriodKind::Month => Period::Month(today.year(), today.month()),
        }
    }

    pub fn kind(self) -> PeriodKind {
        match self {
            Period::Week(_) => PeriodKind::Week,
            Period::Month(..) => PeriodKind::Month,
        }
    }

    /// The first day: a Monday, or the 1st.
    pub fn first_day(self) -> NaiveDate {
        match self {
            Period::Week(monday) => monday,
            Period::Month(y, m) => NaiveDate::from_ymd_opt(y, m.clamp(1, 12), 1).unwrap_or(NaiveDate::MIN),
        }
    }

    /// The last day: the Sunday, or the last of the month.
    pub fn last_day(self) -> NaiveDate {
        match self {
            Period::Week(monday) => monday.checked_add_days(Days::new(6)).unwrap_or(NaiveDate::MAX),
            Period::Month(y, m) => {
                let m = m.clamp(1, 12);
                let (y, m) = if m == 12 { (y.saturating_add(1), 1) } else { (y, m + 1) };
                NaiveDate::from_ymd_opt(y, m, 1).and_then(|d| d.pred_opt()).unwrap_or(NaiveDate::MAX)
            }
        }
    }

    /// `dir` periods later (negative: earlier), but never past the one `today` is in. The arrows of the
    /// report step by one.
    pub fn step(self, dir: i32, today: NaiveDate) -> Period {
        let current = Period::current(self.kind(), today);
        let moved = match self {
            Period::Week(monday) => TimeDelta::try_days(i64::from(dir) * 7).and_then(|d| monday.checked_add_signed(d)).map_or(self, Period::Week),
            Period::Month(y, m) => {
                let index = i64::from(y) * 12 + i64::from(m.clamp(1, 12)) - 1 + i64::from(dir);
                match i32::try_from(index.div_euclid(12)) {
                    Ok(y) => Period::Month(y, index.rem_euclid(12) as u32 + 1),
                    Err(_) => self,
                }
            }
        };
        if moved.first_day() > current.first_day() { current } else { moved }
    }

    /// The title of the report: "Minggu ini", "Minggu lalu", "16–22 Nov 2026" for older weeks (the days
    /// say both months and years when the week spans them), "November 2026" for a month.
    pub fn label(self, today: NaiveDate, english: bool) -> String {
        let short = |m: u32| month_name(english, m, false);
        match self {
            Period::Week(_) => {
                let this = Period::week_of(today);
                if self == this {
                    return (if english { "This week" } else { "Minggu ini" }).to_string();
                }
                if self == this.step(-1, today) {
                    return (if english { "Last week" } else { "Minggu lalu" }).to_string();
                }
                let (first, last) = (self.first_day(), self.last_day());
                let (d1, d2) = (first.day(), last.day());
                if (first.year(), first.month()) == (last.year(), last.month()) {
                    format!("{d1}–{d2} {} {}", short(first.month()), first.year())
                } else if first.year() == last.year() {
                    format!("{d1} {} – {d2} {} {}", short(first.month()), short(last.month()), last.year())
                } else {
                    format!("{d1} {} {} – {d2} {} {}", short(first.month()), first.year(), short(last.month()), last.year())
                }
            }
            Period::Month(y, m) => format!("{} {y}", month_name(english, m, true)),
        }
    }

    /// Unix seconds of the local midnights the period lies between: `[first day 00:00, day after the last 00:00)`.
    /// A session belongs to a period when it starts in this range (sessions never cross a midnight).
    pub fn range(self) -> (i64, i64) {
        let lo = log::local_midnight(self.first_day());
        let hi = self.last_day().succ_opt().and_then(log::local_midnight);
        lo.zip(hi).unwrap_or((0, 0))
    }
}

const MONTHS_SHORT_ID: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agu", "Sep", "Okt", "Nov", "Des"];
const MONTHS_SHORT_EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const MONTHS_LONG_ID: [&str; 12] = ["Januari", "Februari", "Maret", "April", "Mei", "Juni", "Juli", "Agustus", "September", "Oktober", "November", "Desember"];
const MONTHS_LONG_EN: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Name of month `month1` (1 = January) in one of the two languages. (`i18n::month_*` follow the island's
/// language; the label of a period is asked for in a language, so it is tested in both.)
pub(super) fn month_name(english: bool, month1: u32, long: bool) -> &'static str {
    let names = match (english, long) {
        (false, false) => &MONTHS_SHORT_ID,
        (true, false) => &MONTHS_SHORT_EN,
        (false, true) => &MONTHS_LONG_ID,
        (true, true) => &MONTHS_LONG_EN,
    };
    names[(month1.clamp(1, 12) - 1) as usize]
}

// ---- adding the time up -----------------------------------------------------------------------

/// What one client got in a period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientRow {
    /// As first typed; `None` is "Tanpa klien".
    pub client: Option<String>,
    pub secs: i64,
    /// Largest first.
    pub tasks: Vec<TaskRow>,
}

/// What one task got in a period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRow {
    pub task: u64,
    pub title: String,
    pub secs: i64,
}

/// Does the session belong to the period (it starts in `[lo, hi)`) and have a length?
fn counts(s: &Session, lo: i64, hi: i64) -> bool {
    s.start >= lo && s.start < hi && s.secs() > 0
}

/// A client as a key for grouping: no outer spaces, no case. `""` is no client.
fn client_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Who and what a session counts for: the task's current client and title while the task is in the list,
/// else the client copied into the session and the latest title the log has for the task.
struct Resolver<'a> {
    todos: HashMap<u64, &'a Todo>,
    /// For tasks that are not in the list: the title of the latest session (by its start) and that start.
    latest: HashMap<u64, (i64, &'a str)>,
}

impl<'a> Resolver<'a> {
    fn new(sessions: impl Iterator<Item = &'a Session>, todos: &'a [Todo]) -> Resolver<'a> {
        let todos: HashMap<u64, &Todo> = todos.iter().map(|t| (t.id, t)).collect();
        let mut latest: HashMap<u64, (i64, &str)> = HashMap::new();
        for s in sessions.filter(|s| !s.title.trim().is_empty() && !todos.contains_key(&s.task)) {
            let slot = latest.entry(s.task).or_insert((s.start, &s.title));
            if s.start >= slot.0 {
                *slot = (s.start, &s.title);
            }
        }
        Resolver { todos, latest }
    }

    /// The client (trimmed, `None` when blank).
    fn client(&self, s: &Session) -> Option<String> {
        let name = match self.todos.get(&s.task) {
            Some(t) => t.client.as_deref(),
            None => s.client.as_deref(),
        };
        name.map(str::trim).filter(|c| !c.is_empty()).map(str::to_string)
    }

    fn title(&self, s: &Session) -> String {
        if let Some(t) = self.todos.get(&s.task) {
            return t.text.clone();
        }
        match self.latest.get(&s.task) {
            Some((_, title)) => (*title).to_string(),
            None => tr("(tanpa judul)", "(untitled)").to_string(),
        }
    }
}

/// [`aggregate`] over any sequence of sessions (the log and the running one, without joining them first).
fn aggregate_iter<'a>(sessions: impl Iterator<Item = &'a Session> + Clone, todos: &'a [Todo], period: Period) -> Vec<ClientRow> {
    let (lo, hi) = period.range();
    let who = Resolver::new(sessions.clone(), todos);
    let mut rows: Vec<ClientRow> = vec![];
    let mut at: HashMap<String, usize> = HashMap::new();
    for s in sessions.filter(|s| counts(s, lo, hi)) {
        let client = who.client(s);
        let key = client.as_deref().map(client_key).unwrap_or_default();
        let i = *at.entry(key).or_insert_with(|| {
            rows.push(ClientRow { client, secs: 0, tasks: vec![] });
            rows.len() - 1
        });
        let row = &mut rows[i];
        row.secs += s.secs();
        match row.tasks.iter_mut().find(|t| t.task == s.task) {
            Some(t) => t.secs += s.secs(),
            None => row.tasks.push(TaskRow { task: s.task, title: who.title(s), secs: s.secs() }),
        }
    }
    let name = |r: &ClientRow| r.client.as_deref().map(client_key).unwrap_or_default();
    rows.sort_by(|a, b| {
        // "Tanpa klien" is last whatever its time; otherwise the most time first (the name settles a tie).
        a.client.is_none().cmp(&b.client.is_none()).then(b.secs.cmp(&a.secs)).then_with(|| name(a).cmp(&name(b)))
    });
    for r in &mut rows {
        r.tasks.sort_by(|a, b| b.secs.cmp(&a.secs).then(a.task.cmp(&b.task)));
    }
    rows
}

/// The time of `period` per client: the sessions that start in it, by the current client of their task
/// (see the module), largest first, "Tanpa klien" last. Tasks within a client: largest first.
pub fn aggregate(sessions: &[Session], todos: &[Todo], period: Period) -> Vec<ClientRow> {
    aggregate_iter(sessions.iter(), todos, period)
}

// ---- CSV --------------------------------------------------------------------------------------

/// `field` as one cell: in quotes, with `"` doubled, when it holds the separator, a quote or a line break
/// (RFC 4180).
fn push_field(out: &mut String, sep: char, field: &str) {
    if field.contains([sep, '"', '\r', '\n']) {
        out.push('"');
        out.push_str(&field.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(field);
    }
}

/// What a person typed (a client, a task), as a cell: text that starts with `= + - @`, a tab or a CR is read as
/// a formula by a spreadsheet (`#NAME?` for `- kirim`), so it gets an apostrophe in front, which shows as the
/// first character of the cell and keeps the rest as it was written. Anything else is unchanged.
fn text_cell(field: &str) -> String {
    if field.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{field}") } else { field.to_string() }
}

fn push_record(out: &mut String, sep: char, fields: &[&str]) {
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(sep);
        }
        push_field(out, sep, f);
    }
    out.push_str("\r\n");
}

/// [`csv`] over any sequence of sessions.
fn csv_iter<'a>(sessions: impl Iterator<Item = &'a Session> + Clone, todos: &'a [Todo], period: Period, sep: char) -> String {
    let (lo, hi) = period.range();
    let who = Resolver::new(sessions.clone(), todos);
    let mut shown: Vec<&Session> = sessions.filter(|s| counts(s, lo, hi)).collect();
    shown.sort_by_key(|s| (s.start, s.end, s.task));
    // The BOM tells Excel it is UTF-8. No `sep=` line: it would make Excel ignore the BOM.
    let mut out = String::from('\u{feff}');
    push_record(&mut out, sep, &["tanggal", "klien", "task", "mulai", "selesai", "menit"]);
    for s in shown {
        let (Some(start), Some(end)) = (Local.timestamp_opt(s.start, 0).single(), Local.timestamp_opt(s.end, 0).single()) else { continue };
        let minutes = ((s.secs() + 30) / 60).to_string();
        let client = text_cell(&who.client(s).unwrap_or_default());
        push_record(&mut out, sep, &[&start.format("%Y-%m-%d").to_string(), &client, &text_cell(&who.title(s)), &start.format("%H:%M").to_string(), &end.format("%H:%M").to_string(), &minutes]);
    }
    out
}

/// One row per session of the period (oldest first): `tanggal;klien;task;mulai;selesai;menit`, with the date
/// as `2026-12-01`, the times as local `HH:MM` and the minutes a whole number rounded to the nearest. Client
/// and title are the ones the report shows. Starts with the UTF-8 BOM; rows end with CR LF; fields are quoted
/// when they need it for the separator `sep`.
pub fn csv(sessions: &[Session], todos: &[Todo], period: Period, sep: char) -> String {
    csv_iter(sessions.iter(), todos, period, sep)
}

/// The separator a list separator setting of Windows stands for: its first character, or `;` when that is
/// nothing a CSV can use (empty, a letter or digit, a quote, a space, a line break). Pure.
pub fn separator_from(locale_list: &str) -> char {
    match locale_list.chars().next() {
        Some('\t') => '\t',
        Some(c) if !c.is_whitespace() && !c.is_control() && !c.is_alphanumeric() && c != '"' => c,
        _ => ';',
    }
}

/// The list separator of the user's Windows (`;` on Indonesian Windows, `,` on English): what Excel splits
/// a CSV by. `;` when Windows does not say.
pub fn list_separator() -> char {
    let mut buf = [0u16; 8];
    // SAFETY: a query for the user's locale (`LOCALE_NAME_USER_DEFAULT` is a null name), into a buffer we own; it
    // returns the characters written, with the NUL.
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SLIST, Some(&mut buf)) };
    match usize::try_from(n) {
        Ok(n) if n > 1 => separator_from(&String::from_utf16_lossy(&buf[..n.min(buf.len()) - 1])),
        _ => ';',
    }
}

// ---- the file ---------------------------------------------------------------------------------

/// `Moku-laporan-2026-11.csv` for a month, `Moku-laporan-2026-12-01_2026-12-07.csv` for a week; `n >= 2`
/// puts ` (n)` before the extension (the name was taken).
pub fn export_name(period: Period, n: u32) -> String {
    let base = match period {
        Period::Week(_) => format!("Moku-laporan-{}_{}", period.first_day().format("%Y-%m-%d"), period.last_day().format("%Y-%m-%d")),
        Period::Month(y, m) => format!("Moku-laporan-{y:04}-{:02}", m.clamp(1, 12)),
    };
    if n <= 1 { format!("{base}.csv") } else { format!("{base} ({n}).csv") }
}

/// Write `csv` into `dir` (made when it is not there) under [`export_name`], the first name nobody has: an
/// export never replaces a file. Returns the path.
pub fn export_to(dir: &Path, period: Period, csv: &str) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for n in 1..=MAX_EXPORTS {
        let path = dir.join(export_name(period, n));
        // `create_new` takes the name and fails when it exists: no gap between looking and writing.
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(csv.as_bytes()).and_then(|()| file.flush()) {
            drop(file);
            let _ = std::fs::remove_file(&path); // no half a report left behind
            return Err(e);
        }
        return Ok(path);
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "too many exports of this period"))
}

/// The user's Downloads folder (`SHGetKnownFolderPath`, else `%USERPROFILE%\Downloads`).
pub fn downloads_dir() -> PathBuf {
    // SAFETY: the shell allocates the string; it is copied and freed here.
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().unwrap_or_default();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Downloads")).unwrap_or_else(std::env::temp_dir)
}

/// Save the report in the Downloads folder (see [`export_to`]); [`reveal`] shows it.
pub fn export(period: Period, csv: &str) -> io::Result<PathBuf> {
    export_to(&downloads_dir(), period, csv)
}

/// Explorer with the file selected. Talks to Explorer and may pump messages: call it outside the app's
/// borrow (`App::run_outside`).
pub fn reveal(path: &Path) -> bool {
    crate::features::capture::select_in_explorer(&path.to_string_lossy())
}

// ---- reading it -------------------------------------------------------------------------------

/// `12 j 30 m`, `3 j 05 m`, `45 m` (`12 h 30 m` in English): the time to the nearest minute.
pub fn hm(secs: i64, english: bool) -> String {
    let minutes = (secs.max(0) + 30) / 60;
    let (h, m) = (minutes / 60, minutes % 60);
    let hour = if english { 'h' } else { 'j' };
    if h > 0 { format!("{h} {hour} {m:02} m") } else { format!("{m} m") }
}

// ---- what the card keeps ----------------------------------------------------------------------

/// What the report remembers while the card shows it (`TasksState.report`).
#[derive(Default)]
pub struct State {
    kind: PeriodKind,
    /// An earlier period the arrows went to; `None` follows the current one (over a midnight too).
    period: Option<Period>,
    /// The client whose tasks are shown, as [`client_key`] (`""` is "Tanpa klien").
    open: Option<String>,
    /// What the last export said.
    note: Option<Note>,
}

struct Note {
    text: String,
    error: bool,
}

impl State {
    /// The period on show.
    pub fn period(&self, today: NaiveDate) -> Period {
        self.period.unwrap_or_else(|| Period::current(self.kind, today))
    }

    /// Week or month: back to the current one of that kind.
    fn set_kind(&mut self, kind: PeriodKind) {
        *self = State { kind, ..State::default() };
    }

    fn step(&mut self, dir: i32, today: NaiveDate) {
        let next = self.period(today).step(dir, today);
        self.period = (next != Period::current(self.kind, today)).then_some(next);
        self.open = None;
        self.note = None;
    }

    /// Open the tasks of a client, or close them when they are open.
    fn toggle(&mut self, key: String) {
        self.open = if self.open.as_ref() == Some(&key) { None } else { Some(key) };
    }
}

/// The period the report shows now: what to hand to [`view`].
pub fn period(app: &App) -> Period {
    app.state::<TasksState>().report.period(now_local().date())
}

/// The report is opened ("Laporan ›"): this week, no client opened, no note.
pub fn open(app: &mut App) {
    app.state_mut::<TasksState>().report = State::default();
}

/// `tasks.report_kind:week|month`.
pub(super) fn on_kind(app: &mut App, arg: Option<&str>) {
    let kind = match arg {
        Some("week") => PeriodKind::Week,
        Some("month") => PeriodKind::Month,
        _ => return,
    };
    app.state_mut::<TasksState>().report.set_kind(kind);
    app.request_redraw(Redraw::All);
}

/// `tasks.report_step:-1|1`: an earlier or a later period (never past the current).
pub(super) fn on_step(app: &mut App, arg: Option<&str>) {
    let Some(dir) = arg.and_then(|a| a.parse::<i32>().ok()) else { return };
    app.state_mut::<TasksState>().report.step(dir, now_local().date());
    app.request_redraw(Redraw::All);
}

/// `tasks.report_client:<name>`: show or hide the tasks of a client (an empty name is "Tanpa klien").
pub(super) fn on_client(app: &mut App, arg: Option<&str>) {
    app.state_mut::<TasksState>().report.toggle(client_key(arg.unwrap_or("")));
    app.request_redraw(Redraw::All);
}

/// `tasks.report_export`: the period on show as a CSV in the Downloads folder, selected in Explorer. The card
/// says what happened under the button.
pub(super) fn on_export(app: &mut App) {
    let (now, today) = (unix_now(), now_local().date());
    let st = app.state::<TasksState>();
    let period = st.report.period(today);
    let live = run::live_sessions(st, now);
    let all = st.sessions.iter().chain(live.iter());
    let empty = aggregate_iter(all.clone(), &st.todos, period).is_empty();
    let text = csv_iter(all, &st.todos, period, list_separator());
    let note = if empty {
        Note { text: tr("Tidak ada waktu untuk diekspor", "Nothing to export").to_string(), error: true }
    } else {
        match export(period, &text) {
            Ok(path) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                app.run_outside(move || {
                    if !reveal(&path) {
                        log_warn!("tasks: cannot select the report in Explorer");
                    }
                });
                Note { text: tr_s(format!("Disimpan di Downloads: {name}"), format!("Saved to Downloads: {name}")), error: false }
            }
            Err(e) => {
                log_warn!("tasks: cannot export the report: {e}");
                Note { text: tr("Tidak bisa menyimpan CSV", "Could not save the CSV").to_string(), error: true }
            }
        }
    };
    app.state_mut::<TasksState>().report.note = Some(note);
    app.request_redraw(Redraw::All);
}

// ---- the view ---------------------------------------------------------------------------------

/// What the body needs: everything worked out, so the tree is built from plain data.
struct Model {
    kind: PeriodKind,
    label: String,
    /// The period is the current one: there is nothing later to step to.
    at_current: bool,
    rows: Vec<ClientRow>,
    open: Option<String>,
    note: Option<(String, bool)>,
    accent: Rgba,
    english: bool,
}

/// The body of the card for the report: the tabs, the period with its arrows, the total and the export right
/// under it, one row per client with its time and a bar, and the tasks of the opened client. Nothing around it (no padding, no
/// background: the card gives those); it fills the width it is offered (about 290 DIP less the card's
/// padding).
pub fn view(app: &App, period: Period) -> Node {
    let (now, today) = (unix_now(), now_local().date());
    let st = app.state::<TasksState>();
    // The running session and the part idle holds count with the log, as the card's sums do.
    let live = run::live_sessions(st, now);
    let rows = aggregate_iter(st.sessions.iter().chain(live.iter()), &st.todos, period);
    let english = i18n::is_english();
    let current = Period::current(period.kind(), today);
    body(&Model {
        kind: period.kind(),
        label: period.label(today, english),
        at_current: period.first_day() >= current.first_day(),
        rows,
        open: st.report.open.clone(),
        note: st.report.note.as_ref().map(|n| (n.text.clone(), n.error)),
        accent: app.base_accent(),
        english,
    })
}

fn body(m: &Model) -> Node {
    let total: i64 = m.rows.iter().map(|r| r.secs).sum();
    let mut kids = vec![header(m), period_bar(m), row([label(tr("Total", "Total")), spacer(), text(hm(total, m.english)).font_size(15.0).semibold()]).fill_w()];
    if m.rows.is_empty() {
        kids.push(
            col([
                icon(icons::CALENDAR).font_size(22.0).color(color::TEXT3),
                caption(tr("Belum ada waktu tercatat di periode ini", "No time logged in this period")).lines(2).text_center(),
            ])
            .align(Align::Center)
            .gap(6.0)
            .fill_w()
            .pad_xy(0.0, 16.0),
        );
    } else {
        // The export, and what it said, come first: the body is cut to the room above the taskbar and never
        // scrolls, so on a small screen with a client opened the end of it is not on the card.
        kids.push(
            row([icon(icons::DOWNLOAD).font_size(13.0), text(tr("Ekspor CSV", "Export CSV")).semibold()])
                .gap(8.0)
                .center()
                .h(34.0)
                .fill_w()
                .bg(color::FILL2)
                .capsule()
                .action("tasks.report_export")
                .name(tr("Ekspor CSV", "Export CSV")),
        );
        if let Some(n) = note_line(m) {
            kids.push(n);
        }
        let top = m.rows.iter().map(|r| r.secs).max().unwrap_or(0);
        for r in m.rows.iter().take(MAX_CLIENTS) {
            let open = m.open.as_deref() == Some(client_key(r.client.as_deref().unwrap_or("")).as_str());
            kids.push(client_row(m, r, top, open));
            if open {
                kids.push(task_list(m, r));
            }
        }
        if m.rows.len() > MAX_CLIENTS {
            let rest = &m.rows[MAX_CLIENTS..];
            let secs = hm(rest.iter().map(|r| r.secs).sum(), m.english);
            kids.push(caption(tr_s(format!("+{} klien lain · {secs}", rest.len()), format!("+{} more clients · {secs}", rest.len()))));
        }
    }
    // With nothing logged there is no export row to go under: the note (if any) closes the body.
    if m.rows.is_empty()
        && let Some(n) = note_line(m)
    {
        kids.push(n);
    }
    col(kids).gap(8.0).fill_w()
}

/// What the last export said (where the file is, or why it failed).
fn note_line(m: &Model) -> Option<Node> {
    m.note.as_ref().map(|(note, error)| caption(note.clone()).color(if *error { color::RED } else { color::GREEN }).lines(2))
}

/// Width of each of the two period tabs (DIP): room for "Minggu" and "Bulan" (and "Week" / "Month") with margin.
const TAB_W: f32 = 66.0;

/// "‹ Kembali" and the Minggu / Bulan tabs.
fn header(m: &Model) -> Node {
    let back = row([icon(icons::CHEVRON_LEFT).font_size(11.0).secondary(), text(tr("Kembali", "Back")).font_size(12.0).secondary()])
        .gap(3.0)
        .h(typo::MIN_TARGET)
        .pad_xy(2.0, 0.0)
        .action("tasks.back")
        .name(tr("Kembali", "Back"));
    // Two tabs of one fixed width with the label centred: whatever the font measures at 100 / 125 / 150 %,
    // neither label can run past its tab or out of the card.
    let tab = |name: &str, active: bool, action: &str| {
        let t = text(name).font_size(12.0).semibold().text_center().grow(1.0);
        let n = row([if active { t } else { t.secondary() }]).h(26.0).w(TAB_W).capsule().action(action);
        if active { n.bg(color::FILL3) } else { n }
    };
    let tabs = row([
        tab(tr("Minggu", "Week"), m.kind == PeriodKind::Week, "tasks.report_kind:week"),
        tab(tr("Bulan", "Month"), m.kind == PeriodKind::Month, "tasks.report_kind:month"),
    ])
    .pad(2.0)
    .bg(color::FILL)
    .capsule();
    row([back, spacer(), tabs]).fill_w()
}

/// ‹ the period › : the arrow towards the future is dimmed (and does nothing) on the current period.
fn period_bar(m: &Model) -> Node {
    let before = icon_button(icons::CHEVRON_LEFT, "tasks.report_step:-1").name(tr("Periode sebelumnya", "Earlier period"));
    let after = if m.at_current {
        stack([icon(icons::CHEVRON_RIGHT).font_size(15.0).color(color::TEXT3.alpha(0.3))]).size(typo::MIN_TARGET, typo::MIN_TARGET)
    } else {
        icon_button(icons::CHEVRON_RIGHT, "tasks.report_step:1").name(tr("Periode berikutnya", "Later period"))
    };
    row([before, text(m.label.clone()).font_size(14.0).semibold().text_center().grow(1.0), after]).fill_w()
}

/// A client: name, time, a bar against the largest client; click to open its tasks.
fn client_row(m: &Model, r: &ClientRow, top: i64, open: bool) -> Node {
    let none = r.client.is_none();
    let name = r.client.clone().unwrap_or_else(|| tr("Tanpa klien", "No client").to_string());
    let share = if top > 0 { r.secs as f32 / top as f32 } else { 0.0 };
    let head = row([
        text(name).semibold().color(if none { color::TEXT2 } else { color::WHITE }).grow(1.0),
        text(hm(r.secs, m.english)).semibold().color(if none { color::TEXT2 } else { color::WHITE }),
        icon(if open { icons::CHEVRON_UP } else { icons::CHEVRON_DOWN }).font_size(10.0).tertiary(),
    ])
    .gap(8.0)
    .fill_w();
    col([head, progress(share).color(if none { color::TEXT3 } else { m.accent }).track(color::FILL2).thickness(5.0)])
        .gap(5.0)
        .fill_w()
        .pad_xy(0.0, 4.0)
        .action(format!("tasks.report_client:{}", r.client.as_deref().unwrap_or("")))
}

/// The tasks of the opened client with their time.
fn task_list(m: &Model, r: &ClientRow) -> Node {
    let mut kids: Vec<Node> = r
        .tasks
        .iter()
        .take(MAX_TASKS)
        .map(|t| row([text(t.title.clone()).font_size(12.0).secondary().grow(1.0), text(hm(t.secs, m.english)).font_size(12.0).secondary()]).gap(8.0).fill_w())
        .collect();
    if r.tasks.len() > MAX_TASKS {
        let rest = r.tasks.len() - MAX_TASKS;
        kids.push(caption(tr_s(format!("+{rest} task lain"), format!("+{rest} more tasks"))));
    }
    col(kids).gap(5.0).fill_w().pad4(10.0, 0.0, 0.0, 4.0)
}

#[cfg(test)]
mod tests {
    use chrono::{Datelike, Local, TimeZone, Weekday};

    use super::*;
    use crate::ui::layout::{self, Op, tests::Fake};

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    /// A Monday (the dates of the tests are checked, so a slip in the calendar shows here).
    fn monday(y: i32, m: u32, d: u32) -> NaiveDate {
        let date = day(y, m, d);
        assert_eq!(date.weekday(), Weekday::Mon, "{date} is not a Monday");
        date
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
        Local.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap().timestamp()
    }

    fn todo(id: u64, text: &str, client: Option<&str>) -> Todo {
        Todo { id, text: text.into(), client: client.map(str::to_string), ..Todo::default() }
    }

    fn session(task: u64, title: &str, client: Option<&str>, start: i64, end: i64) -> Session {
        Session { task, title: title.into(), client: client.map(str::to_string), start, end }
    }

    /// Thursday 3 December 2026, in the week that began on Monday 30 November.
    fn today() -> NaiveDate {
        day(2026, 12, 3)
    }

    fn this_week() -> Period {
        Period::Week(monday(2026, 11, 30))
    }

    /// A session of `secs` seconds on Tuesday 1 December 2026 from 09:00.
    fn tuesday(task: u64, title: &str, client: Option<&str>, secs: i64) -> Session {
        let start = at(2026, 12, 1, 9, 0, 0);
        session(task, title, client, start, start + secs)
    }

    /// Text measured as `k` DIP a character: a font that comes out wider than the test font (a larger DPI rounds up).
    struct Wide(f32);

    impl layout::Measure for Wide {
        fn text(&self, t: &crate::ui::TextSpec, max_w: f32) -> (f32, f32) {
            ((t.s.chars().count() as f32 * self.0).min(max_w), (t.size * 1.3).round())
        }
    }

    #[test]
    fn the_period_tabs_fit_their_labels_whatever_the_font_measures() {
        let model = |english: bool, kind: PeriodKind| Model { kind, label: "Minggu ini".into(), at_current: true, rows: vec![], open: None, note: None, accent: color::BLUE, english };
        // 7 DIP a character is the test font; 8 and 9 are wider than any Segoe UI at 12 px (the rounding at
        // 125 % and 150 % is a few percent, never 30).
        for per_char in [7.0f32, 8.0, 9.0] {
            for (english, kind) in [(false, PeriodKind::Week), (false, PeriodKind::Month), (true, PeriodKind::Week), (true, PeriodKind::Month)] {
                let m = Wide(per_char);
                let node = header(&model(english, kind));
                // The card's inner width: 290 less its padding.
                let mut laid = layout::Laid::default();
                layout::place(&node, layout::Rect::new(0.0, 0.0, 266.0, 30.0), &m, &mut laid, 1.0);
                let tabs: Vec<_> = laid.hits.iter().filter(|h| h.action.starts_with("tasks.report_kind:")).collect();
                assert_eq!(tabs.len(), 2);
                assert_eq!(tabs[0].rect.w, tabs[1].rect.w, "equal tabs");
                for tab in &tabs {
                    assert!(tab.rect.x >= 0.0 && tab.rect.x + tab.rect.w <= 266.0 + 0.01, "{per_char}: {:?} leaves the card", tab.rect);
                }
                // The label sits inside its tab with room on both sides.
                for (op, tab) in laid.ops.iter().filter_map(|o| if let Op::Text { r, t } = o { (t.s == "Minggu" || t.s == "Bulan" || t.s == "Week" || t.s == "Month").then_some((r, &t.s)) } else { None }).zip(&tabs) {
                    let (label_r, name) = op;
                    let needed = name.chars().count() as f32 * per_char;
                    assert!(label_r.x >= tab.rect.x - 0.01 && label_r.x + label_r.w <= tab.rect.x + tab.rect.w + 0.01, "{name}: the label's box is the tab's");
                    assert!(needed + 8.0 <= tab.rect.w, "{name} needs {needed} of {} at {per_char} DIP a character", tab.rect.w);
                }
            }
        }
    }

    // ---- periods ----------------------------------------------------------------------------

    #[test]
    fn week_starts_monday() {
        // Thursday, the Monday itself, and Sunday all belong to the week that began on Monday 30 Nov.
        for d in [day(2026, 12, 3), day(2026, 11, 30), day(2026, 12, 6)] {
            assert_eq!(Period::current(PeriodKind::Week, d), this_week(), "{d}");
        }
        assert_eq!(Period::current(PeriodKind::Week, day(2026, 12, 7)), Period::Week(monday(2026, 12, 7)));
        // The range is local midnight to local midnight, Monday to the next Monday.
        assert_eq!(this_week().range(), (at(2026, 11, 30, 0, 0, 0), at(2026, 12, 7, 0, 0, 0)));
        // A month: the first to the first of the next one, over a year's end too.
        assert_eq!(Period::current(PeriodKind::Month, today()), Period::Month(2026, 12));
        assert_eq!(Period::Month(2026, 12).range(), (at(2026, 12, 1, 0, 0, 0), at(2027, 1, 1, 0, 0, 0)));
        assert_eq!(Period::Month(2026, 2).range(), (at(2026, 2, 1, 0, 0, 0), at(2026, 3, 1, 0, 0, 0)));
    }

    #[test]
    fn step_stops_at_current() {
        let now = this_week();
        let last = now.step(-1, today());
        assert_eq!(last, Period::Week(monday(2026, 11, 23)));
        assert_eq!(last.step(-1, today()), Period::Week(monday(2026, 11, 16)));
        // Forward again, but never past the week we are in.
        assert_eq!(last.step(1, today()), now);
        assert_eq!(now.step(1, today()), now);
        assert_eq!(now.step(0, today()), now);
        // Months: over the year's turn in both directions.
        let month = Period::current(PeriodKind::Month, today());
        assert_eq!(month.step(-1, today()), Period::Month(2026, 11));
        assert_eq!(Period::Month(2026, 1).step(-1, today()), Period::Month(2025, 12));
        assert_eq!(Period::Month(2026, 11).step(1, today()), month);
        assert_eq!(month.step(1, today()), month);
        let jan = day(2027, 1, 5);
        assert_eq!(Period::current(PeriodKind::Month, jan).step(-1, jan), Period::Month(2026, 12));
        assert_eq!(Period::current(PeriodKind::Week, jan).step(-1, jan), Period::Week(monday(2026, 12, 28)));
    }

    #[test]
    fn labels_id_en() {
        let (id, en) = (false, true);
        assert_eq!(this_week().label(today(), id), "Minggu ini");
        assert_eq!(this_week().label(today(), en), "This week");
        let last = Period::Week(monday(2026, 11, 23));
        assert_eq!((last.label(today(), id), last.label(today(), en)), ("Minggu lalu".to_string(), "Last week".to_string()));
        // Older weeks say their days: inside one month, across two, across a year.
        let older = Period::Week(monday(2026, 11, 16));
        assert_eq!(older.label(today(), id), "16–22 Nov 2026");
        let dec = Period::Week(monday(2025, 12, 1));
        assert_eq!(dec.label(today(), id), "1–7 Des 2025");
        assert_eq!(dec.label(today(), en), "1–7 Dec 2025");
        let split = Period::Week(monday(2026, 10, 26));
        assert_eq!(split.label(today(), id), "26 Okt – 1 Nov 2026");
        assert_eq!(split.label(today(), en), "26 Oct – 1 Nov 2026");
        let new_year = Period::Week(monday(2025, 12, 29));
        assert_eq!(new_year.label(today(), id), "29 Des 2025 – 4 Jan 2026");
        assert_eq!(new_year.label(today(), en), "29 Dec 2025 – 4 Jan 2026");
        // Months say the month and the year.
        assert_eq!(Period::Month(2026, 11).label(today(), id), "November 2026");
        assert_eq!(Period::Month(2026, 12).label(today(), id), "Desember 2026");
        assert_eq!(Period::Month(2026, 8).label(today(), id), "Agustus 2026");
        assert_eq!(Period::Month(2026, 8).label(today(), en), "August 2026");
    }

    // ---- who the time is for ----------------------------------------------------------------

    #[test]
    fn client_follows_current_task_client() {
        // Both were logged for "Kopi Senja"; task 1 has since been given "Studio Rana" and task 2 lost its client.
        let sessions = [tuesday(1, "Revisi landing page", Some("Kopi Senja"), 3600), session(2, "Kirim invoice", Some("Kopi Senja"), at(2026, 12, 1, 11, 0, 0), at(2026, 12, 1, 11, 30, 0))];
        let todos = [todo(1, "Revisi landing page", Some("Studio Rana")), todo(2, "Kirim invoice", None)];
        let rows = aggregate(&sessions, &todos, this_week());
        assert_eq!(
            rows,
            vec![
                ClientRow { client: Some("Studio Rana".into()), secs: 3600, tasks: vec![TaskRow { task: 1, title: "Revisi landing page".into(), secs: 3600 }] },
                ClientRow { client: None, secs: 1800, tasks: vec![TaskRow { task: 2, title: "Kirim invoice".into(), secs: 1800 }] },
            ]
        );
        // A task that is done is still a task of the list: its client counts as well.
        let mut done = todos.clone();
        done[0].done = true;
        assert_eq!(aggregate(&sessions, &done, this_week())[0].client.as_deref(), Some("Studio Rana"));
    }

    #[test]
    fn deleted_task_uses_logged_client() {
        // Task 9 is gone from the list: its sessions keep the client they were logged with, and its title is
        // the latest one the log has for it (even from another week).
        let sessions = [
            session(9, "Desain logo", Some("Kopi Senja"), at(2026, 12, 1, 9, 0, 0), at(2026, 12, 1, 10, 0, 0)),
            session(9, "Desain logo v2", Some("Kopi Senja"), at(2026, 12, 2, 9, 0, 0), at(2026, 12, 2, 9, 30, 0)),
            session(9, "Desain logo final", Some("Kopi Senja"), at(2026, 12, 8, 9, 0, 0), at(2026, 12, 8, 9, 10, 0)),
        ];
        let rows = aggregate(&sessions, &[todo(1, "Lain", None)], this_week());
        assert_eq!(rows, vec![ClientRow { client: Some("Kopi Senja".into()), secs: 5400, tasks: vec![TaskRow { task: 9, title: "Desain logo final".into(), secs: 5400 }] }]);
        // While the task exists its current title wins.
        let rows = aggregate(&sessions, &[todo(9, "Logo Kopi Senja", Some("Kopi Senja"))], this_week());
        assert_eq!(rows[0].tasks[0].title, "Logo Kopi Senja");
    }

    #[test]
    fn grouping_ignores_case() {
        let sessions = [tuesday(1, "A", None, 600), tuesday(2, "B", None, 1200), tuesday(3, "C", None, 300)];
        let todos = [todo(1, "A", Some("Kopi Senja")), todo(2, "B", Some("kopi senja")), todo(3, "C", Some("  KOPI SENJA "))];
        let rows = aggregate(&sessions, &todos, this_week());
        assert_eq!(rows.len(), 1, "{rows:?}");
        // Shown as first typed, with its tasks largest first.
        assert_eq!(rows[0].client.as_deref(), Some("Kopi Senja"));
        assert_eq!(rows[0].secs, 2100);
        assert_eq!(rows[0].tasks.iter().map(|t| (t.task, t.secs)).collect::<Vec<_>>(), [(2, 1200), (1, 600), (3, 300)]);
        // A blank client is no client.
        let rows = aggregate(&sessions[..1], &[todo(1, "A", Some("   "))], this_week());
        assert_eq!(rows[0].client, None);
    }

    #[test]
    fn rows_are_largest_first_and_no_client_goes_last() {
        let sessions = [tuesday(1, "A", None, 7200), tuesday(2, "B", None, 600), tuesday(3, "C", None, 1800)];
        let todos = [todo(1, "A", None), todo(2, "B", Some("Kopi Senja")), todo(3, "C", Some("Studio Rana"))];
        let rows = aggregate(&sessions, &todos, this_week());
        let order: Vec<_> = rows.iter().map(|r| (r.client.as_deref(), r.secs)).collect();
        assert_eq!(order, [(Some("Studio Rana"), 1800), (Some("Kopi Senja"), 600), (None, 7200)], "the biggest, \"Tanpa klien\", is still last");
        assert!(aggregate(&[], &todos, this_week()).is_empty());
    }

    #[test]
    fn only_the_period_counts() {
        let (lo, hi) = this_week().range();
        let sessions = [
            session(1, "A", None, lo - 600, lo - 1),   // Sunday before: last week
            session(1, "A", None, lo, lo + 600),       // the first second of the week
            session(1, "A", None, hi - 600, hi - 1),   // the last of Sunday
            session(1, "A", None, hi, hi + 600),       // next Monday
        ];
        let todos = [todo(1, "A", None)];
        let rows = aggregate(&sessions, &todos, this_week());
        assert_eq!(rows.iter().map(|r| r.secs).collect::<Vec<_>>(), [600 + 599]);
        // The same log for the week before and for the month.
        assert_eq!(aggregate(&sessions, &todos, Period::Week(monday(2026, 11, 23)))[0].secs, 599);
        let month = |m| aggregate(&sessions, &todos, Period::Month(2026, m)).iter().map(|r| r.secs).sum::<i64>();
        assert_eq!((month(11), month(12)), (599 + 600, 599 + 600), "each session is in the month it starts in");
        // A session with no length is no time.
        assert!(aggregate(&[session(1, "A", None, lo + 5, lo + 5)], &todos, this_week()).is_empty());
    }

    // ---- CSV --------------------------------------------------------------------------------

    #[test]
    fn csv_has_bom_header_and_one_row_per_session() {
        let sessions = [
            session(1, "Revisi landing page", Some("Studio Rana"), at(2026, 12, 1, 9, 5, 0), at(2026, 12, 1, 10, 35, 0)),
            session(2, "Kirim invoice", None, at(2026, 11, 30, 23, 30, 0), at(2026, 11, 30, 23, 59, 59)),
            session(1, "Revisi landing page", Some("Studio Rana"), at(2026, 12, 8, 9, 0, 0), at(2026, 12, 8, 10, 0, 0)), // next week
        ];
        let todos = [todo(1, "Revisi landing page", Some("Studio Rana")), todo(2, "Kirim invoice", None)];
        // Oldest first whatever the order of the log; the week after is not in it.
        assert_eq!(
            csv(&sessions, &todos, this_week(), ';'),
            "\u{feff}tanggal;klien;task;mulai;selesai;menit\r\n2026-11-30;;Kirim invoice;23:30;23:59;30\r\n2026-12-01;Studio Rana;Revisi landing page;09:05;10:35;90\r\n"
        );
        // Nothing logged: the header alone.
        assert_eq!(csv(&[], &todos, this_week(), ';'), "\u{feff}tanggal;klien;task;mulai;selesai;menit\r\n");
        // A task that is gone shows its latest logged title, the client it was logged with.
        let gone = csv(&sessions[..1], &[], this_week(), ';');
        assert!(gone.ends_with("2026-12-01;Studio Rana;Revisi landing page;09:05;10:35;90\r\n"), "{gone:?}");
    }

    #[test]
    fn csv_quotes_separator_quote_newline() {
        let tricky = [
            ("Rapat; revisi \"final\"", Some("Studio Rana"), "\"Rapat; revisi \"\"final\"\"\";"),
            ("baris satu\nbaris dua", None, "\"baris satu\nbaris dua\";"),
            ("a\rb", None, "\"a\rb\";"),
            ("Kopi, Senja", None, "Kopi, Senja;"), // a comma is no separator here
        ];
        for (title, client, want) in tricky {
            let s = tuesday(1, title, client, 600);
            let out = csv(&[s], &[todo(1, title, client)], this_week(), ';');
            assert!(out.contains(want), "{title:?}: {out:?} lacks {want:?}");
        }
        // The client is quoted in its own column too.
        let s = tuesday(1, "A", Some("Kopi; Senja \"1\""), 600);
        let out = csv(&[s], &[todo(1, "A", Some("Kopi; Senja \"1\""))], this_week(), ';');
        assert!(out.contains(";\"Kopi; Senja \"\"1\"\"\";A;"), "{out:?}");
        // Plain text is never quoted, spaces included.
        let out = csv(&[tuesday(1, "Revisi landing page", Some("Studio Rana"), 600)], &[], this_week(), ';');
        assert!(out.contains(";Studio Rana;Revisi landing page;"), "{out:?}");
    }

    #[test]
    fn csv_text_that_a_spreadsheet_would_read_as_a_formula_gets_an_apostrophe() {
        // `=Q4` and `- kirim` would show `#NAME?` or be evaluated in Excel; the cell keeps what the user wrote.
        let todos = [todo(1, "=Q4 report", Some("-Klien")), todo(2, "- kirim invoice", Some("@Rana")), todo(3, "+62 telepon", None), todo(4, "\tkolom", None)];
        let sessions: Vec<Session> = todos.iter().map(|t| tuesday(t.id, &t.text, t.client.as_deref(), 600)).collect();
        let out = csv(&sessions, &todos, this_week(), ';');
        for want in [";'-Klien;'=Q4 report;", ";'@Rana;'- kirim invoice;", ";;'+62 telepon;", ";;'\tkolom;"] {
            assert!(out.contains(want), "{out:?} lacks {want:?}");
        }
        // A dash or an equals sign inside the text is nothing; the fixed columns are never touched.
        let out = csv(&[tuesday(1, "a-b = c", Some("Studio-Rana"), 600)], &[], this_week(), ';');
        assert!(out.contains(";Studio-Rana;a-b = c;09:00;09:10;10\r\n"), "{out:?}");
        // The apostrophe goes in front of the text, inside the quotes when the cell needs them.
        let out = csv(&[tuesday(1, "=A;B", None, 600)], &[], this_week(), ';');
        assert!(out.contains(";\"'=A;B\";"), "{out:?}");
        // A cell that is empty stays empty.
        let out = csv(&[tuesday(1, "A", None, 600)], &[], this_week(), ';');
        assert!(out.contains(";;A;"), "{out:?}");
    }

    #[test]
    fn a_session_logged_without_a_title_reads_as_the_placeholder_in_the_report_and_the_csv() {
        // The log holds an empty title for a task nobody knew; the words are chosen when it is shown.
        let nameless = tuesday(77, "", None, 600);
        let placeholder = tr("(tanpa judul)", "(untitled)");
        let rows = aggregate(&[nameless.clone()], &[], this_week());
        assert_eq!(rows[0].tasks[0].title, placeholder);
        let out = csv(&[nameless.clone()], &[], this_week(), ';');
        assert!(out.contains(&format!(";;{placeholder};09:00;")), "{out:?}");
        // A later session with a title wins, as for any task that is gone.
        let named = Session { start: nameless.start + 3600, end: nameless.end + 3600, title: "Rapat".into(), ..nameless.clone() };
        assert_eq!(aggregate(&[nameless, named], &[], this_week())[0].tasks[0].title, "Rapat");
    }

    #[test]
    fn csv_uses_given_separator() {
        let s = [tuesday(1, "Kopi, Senja; rapat", Some("Studio Rana"), 600)];
        let todos = [todo(1, "Kopi, Senja; rapat", Some("Studio Rana"))];
        // English Windows: a comma. Both separators are in the title, so it is quoted either way.
        assert_eq!(
            csv(&s, &todos, this_week(), ','),
            "\u{feff}tanggal,klien,task,mulai,selesai,menit\r\n2026-12-01,Studio Rana,\"Kopi, Senja; rapat\",09:00,09:10,10\r\n"
        );
        assert_eq!(
            csv(&s, &todos, this_week(), ';'),
            "\u{feff}tanggal;klien;task;mulai;selesai;menit\r\n2026-12-01;Studio Rana;\"Kopi, Senja; rapat\";09:00;09:10;10\r\n"
        );
        // Only the separator in use makes a field need quotes.
        let semi = [tuesday(1, "rapat; revisi", None, 600)];
        assert!(csv(&semi, &[], this_week(), ',').contains(",rapat; revisi,"));
        assert!(csv(&semi, &[], this_week(), ';').contains(";\"rapat; revisi\";"));
        let out = csv(&s, &todos, this_week(), '\t');
        assert!(out.starts_with("\u{feff}tanggal\tklien\ttask\tmulai\tselesai\tmenit\r\n"), "{out:?}");
    }

    #[test]
    fn csv_minutes_round() {
        // Nearest minute: 29 s down, 30 s up, 89 down, 90 up.
        for (secs, minutes) in [(29, 0), (30, 1), (89, 1), (90, 2), (3600 + 29, 60), (3600 + 31, 61)] {
            let out = csv(&[tuesday(1, "A", None, secs)], &[todo(1, "A", None)], this_week(), ';');
            let row = out.lines().nth(1).unwrap();
            assert!(row.ends_with(&format!(";{minutes}")), "{secs} s: {row}");
        }
    }

    // ---- the separator ----------------------------------------------------------------------

    #[test]
    fn separator_is_the_first_char_of_the_list_separator() {
        assert_eq!(separator_from(";"), ';');
        assert_eq!(separator_from(","), ',');
        assert_eq!(separator_from(", "), ',');
        assert_eq!(separator_from("\t"), '\t');
        // Nothing usable: the Indonesian one.
        for bad in ["", " ", "\"", "\r", "\n", "a", "7"] {
            assert_eq!(separator_from(bad), ';', "{bad:?}");
        }
    }

    // ---- the file ---------------------------------------------------------------------------

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("moku-tasks-report-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn export_name_for_week_and_month() {
        assert_eq!(export_name(Period::Month(2026, 11), 1), "Moku-laporan-2026-11.csv");
        assert_eq!(export_name(Period::Week(monday(2025, 12, 1)), 1), "Moku-laporan-2025-12-01_2025-12-07.csv");
        assert_eq!(export_name(this_week(), 1), "Moku-laporan-2026-11-30_2026-12-06.csv");
        // A taken name gets a number before the extension.
        assert_eq!(export_name(Period::Month(2026, 11), 2), "Moku-laporan-2026-11 (2).csv");
        assert_eq!(export_name(this_week(), 3), "Moku-laporan-2026-11-30_2026-12-06 (3).csv");
    }

    #[test]
    fn export_suffix_when_taken() {
        let dir = temp_dir("suffix");
        let month = Period::Month(2026, 11);
        let first = export_to(&dir, month, "\u{feff}one").unwrap();
        let second = export_to(&dir, month, "\u{feff}two").unwrap();
        let third = export_to(&dir, month, "\u{feff}three").unwrap();
        let names: Vec<_> = [&first, &second, &third].iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["Moku-laporan-2026-11.csv", "Moku-laporan-2026-11 (2).csv", "Moku-laporan-2026-11 (3).csv"]);
        // Nothing was overwritten, and the bytes are the text (the BOM first).
        assert_eq!(std::fs::read(&first).unwrap(), "\u{feff}one".as_bytes());
        assert_eq!(std::fs::read(&second).unwrap(), "\u{feff}two".as_bytes());
        assert_eq!(&std::fs::read(&third).unwrap()[..3], &[0xEF, 0xBB, 0xBF]);
        // Another period is not in its way; a folder that is not there yet is made.
        let other = export_to(&dir.join("belum ada"), Period::Week(monday(2026, 11, 23)), "x").unwrap();
        assert_eq!(other.file_name().unwrap().to_string_lossy(), "Moku-laporan-2026-11-23_2026-11-29.csv");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- reading it -------------------------------------------------------------------------

    #[test]
    fn hours_and_minutes() {
        assert_eq!(hm(0, false), "0 m");
        assert_eq!(hm(29, false), "0 m");
        assert_eq!(hm(30, false), "1 m");
        assert_eq!(hm(45 * 60, false), "45 m");
        assert_eq!(hm(3600, false), "1 j 00 m");
        assert_eq!(hm(3 * 3600 + 5 * 60, false), "3 j 05 m");
        assert_eq!(hm(12 * 3600 + 30 * 60, false), "12 j 30 m");
        assert_eq!(hm(12 * 3600 + 30 * 60, true), "12 h 30 m");
        assert_eq!(hm(-5, false), "0 m");
    }

    #[test]
    fn the_list_separator_of_this_machine_is_usable() {
        let c = list_separator();
        assert!(c != '"' && c != '\r' && c != '\n' && c != ' ' && !c.is_alphanumeric(), "{c:?}");
    }

    // ---- what the card keeps ----------------------------------------------------------------

    #[test]
    fn the_report_remembers_its_period_and_client() {
        let mut st = State::default();
        // It opens on this week and follows the date.
        assert_eq!(st.period(today()), this_week());
        assert_eq!(st.period(day(2026, 12, 7)), Period::Week(monday(2026, 12, 7)));
        st.step(-1, today());
        assert_eq!(st.period(today()), Period::Week(monday(2026, 11, 23)));
        // A client opens and closes; "Tanpa klien" has the empty key.
        st.toggle("kopi senja".into());
        assert_eq!(st.open.as_deref(), Some("kopi senja"));
        st.toggle("kopi senja".into());
        assert_eq!(st.open, None);
        st.toggle(String::new());
        assert_eq!(st.open.as_deref(), Some(""));
        // Another period: nothing is open, the note of the last export is gone, and stepping to the current
        // week follows the date again.
        st.note = Some(Note { text: "x".into(), error: false });
        st.step(1, today());
        assert_eq!((st.period, st.open.is_some(), st.note.is_some()), (None, false, false));
        // The other tab starts at its current period.
        st.step(-1, today());
        st.set_kind(PeriodKind::Month);
        assert_eq!(st.period(today()), Period::Month(2026, 12));
        st.step(-1, today());
        assert_eq!(st.period(today()), Period::Month(2026, 11));
        st.step(1, today());
        st.step(1, today());
        assert_eq!(st.period, None, "never past the current month");
        assert_eq!(st.period(day(2027, 1, 2)), Period::Month(2027, 1));
    }

    // ---- the view ---------------------------------------------------------------------------

    /// The width the card gives the body: 290 less its padding.
    const BODY_W: f32 = 262.0;

    fn model(rows: Vec<ClientRow>) -> Model {
        Model { kind: PeriodKind::Week, label: "Minggu ini".into(), at_current: true, rows, open: None, note: None, accent: color::BLUE, english: false }
    }

    fn client(name: Option<&str>, secs: i64, tasks: &[(u64, &str, i64)]) -> ClientRow {
        ClientRow { client: name.map(str::to_string), secs, tasks: tasks.iter().map(|&(task, title, secs)| TaskRow { task, title: title.into(), secs }).collect() }
    }

    fn three() -> Vec<ClientRow> {
        vec![
            client(Some("Kopi Senja"), 12 * 3600 + 1800, &[(1, "Desain logo", 9 * 3600), (2, "Kirim invoice", 3 * 3600 + 1800)]),
            client(Some("Studio Rana"), 6 * 3600 + 600, &[(3, "Revisi landing page", 6 * 3600 + 600)]),
            client(None, 3 * 3600 + 300, &[(4, "Rapi-rapi", 3 * 3600 + 300)]),
        ]
    }

    /// The width the tree takes at the card's body width, and what can be pressed.
    fn laid(m: &Model) -> (f32, layout::Laid) {
        let ((w, _), laid) = layout::layout(&body(m), &Fake, 0.0, 0.0, BODY_W);
        (w, laid)
    }

    fn actions(m: &Model) -> Vec<String> {
        laid(m).1.hits.into_iter().map(|h| h.action).collect()
    }

    fn texts(m: &Model) -> Vec<String> {
        laid(m).1.ops.into_iter().filter_map(|op| if let Op::Text { t, .. } = op { Some(t.s) } else { None }).collect()
    }

    #[test]
    fn the_report_offers_its_actions() {
        let mut m = model(three());
        let on_current = actions(&m);
        for want in ["tasks.back", "tasks.report_kind:week", "tasks.report_kind:month", "tasks.report_step:-1", "tasks.report_client:Kopi Senja", "tasks.report_client:Studio Rana", "tasks.report_client:", "tasks.report_export"] {
            assert!(on_current.iter().any(|a| a == want), "{want}: {on_current:?}");
        }
        // The current period has nothing later to step to; an earlier one has.
        assert!(!on_current.iter().any(|a| a == "tasks.report_step:1"), "{on_current:?}");
        m.at_current = false;
        assert!(actions(&m).iter().any(|a| a == "tasks.report_step:1"));
        // The totals and the periods read out: 12 j 30 + 6 j 10 + 3 j 05.
        let shown = texts(&m);
        for want in ["Kopi Senja", "Studio Rana", "Tanpa klien", "12 j 30 m", "6 j 10 m", "3 j 05 m", "21 j 45 m", "Minggu ini"] {
            assert!(shown.iter().any(|t| t == want), "{want}: {shown:?}");
        }
        // Nothing logged: no rows and nothing to export, but the way back and the other periods stay.
        let empty = actions(&model(vec![]));
        assert!(!empty.iter().any(|a| a == "tasks.report_export" || a.starts_with("tasks.report_client:")), "{empty:?}");
        assert!(empty.iter().any(|a| a == "tasks.back") && empty.iter().any(|a| a == "tasks.report_step:-1"));
    }

    #[test]
    fn the_export_button_sits_right_under_the_total_so_a_tall_report_never_cuts_it_off() {
        let mut m = model(three());
        m.open = Some("kopi senja".into());
        m.note = Some(("Disimpan di Downloads: Moku-laporan.csv".into(), false));
        let (_, laid) = laid(&m);
        let y = |action: &str| laid.hits.iter().find(|h| h.action == action).map(|h| h.rect.y).unwrap_or(f32::NAN);
        let total = laid.ops.iter().find_map(|op| if let Op::Text { t, r, .. } = op { (t.s == "TOTAL").then_some(r.y) } else { None }).unwrap_or(f32::NAN);
        assert!(total.is_finite() && y("tasks.report_export") > total, "below the Total row");
        for client in ["tasks.report_client:Kopi Senja", "tasks.report_client:Studio Rana", "tasks.report_client:"] {
            assert!(y("tasks.report_export") < y(client), "above {client}");
        }
        // And the note about the export is under it, not at the far end of the list.
        let note = laid.ops.iter().find_map(|op| if let Op::Text { t, r, .. } = op { t.s.starts_with("Disimpan di").then_some(r.y) } else { None }).unwrap_or(f32::NAN);
        assert!(note > y("tasks.report_export") && note < y("tasks.report_client:Kopi Senja"), "{note}");
    }

    #[test]
    fn opening_a_client_lists_its_tasks() {
        let mut m = model(three());
        assert!(!texts(&m).iter().any(|t| t == "Desain logo"), "closed: no tasks");
        m.open = Some("kopi senja".into());
        let shown = texts(&m);
        assert!(shown.iter().any(|t| t == "Desain logo") && shown.iter().any(|t| t == "Kirim invoice"), "{shown:?}");
        assert!(!shown.iter().any(|t| t == "Revisi landing page"), "only that client's tasks");
        // "Tanpa klien" opens by its empty key.
        m.open = Some(String::new());
        assert!(texts(&m).iter().any(|t| t == "Rapi-rapi"));
    }

    #[test]
    fn the_report_fits_the_card() {
        // Many clients with names far too long, one opened with many tasks: nothing is wider than the body, a
        // number of clients is shown and the rest is one line, and every control is on the card.
        let long = "x".repeat(60);
        let many: Vec<ClientRow> = (0..11)
            .map(|i| {
                let name = format!("{long}{i}");
                let tasks: Vec<(u64, &str, i64)> = (0..12).map(|t| (t, long.as_str(), 600)).collect();
                client(Some(&name), 7200 - i * 60, &tasks)
            })
            .collect();
        let mut m = model(many);
        m.open = Some(client_key(&format!("{long}0")));
        m.note = Some(("Disimpan di Downloads: Moku-laporan-2026-11-30_2026-12-06 (2).csv".into(), false));
        let (w, laid) = laid(&m);
        assert!(w <= BODY_W, "{w}");
        for h in &laid.hits {
            assert!(h.rect.x >= 0.0 && h.rect.x + h.rect.w <= BODY_W + 0.01, "{}: {:?}", h.action, h.rect);
        }
        let clients = laid.hits.iter().filter(|h| h.action.starts_with("tasks.report_client:")).count();
        assert_eq!(clients, MAX_CLIENTS);
        let shown = texts(&m);
        assert!(shown.iter().any(|t| t.starts_with("+3 klien lain")), "{shown:?}");
        assert!(shown.iter().any(|t| t.starts_with("+4 task lain")), "{shown:?}");
        assert_eq!(shown.iter().filter(|t| t.starts_with("xxxxxxxx")).count(), MAX_CLIENTS + MAX_TASKS, "the names of the clients shown and the tasks of the one opened");
    }
}
