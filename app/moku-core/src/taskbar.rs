//! The Windows taskbar's auto-hide, as Moku Dock uses it, and the promise that goes with it: whatever
//! Moku changes it puts back.
//!
//! Shared by the island, the settings app (a data reset) and the uninstaller, so all three restore the
//! taskbar the same way, from the record the island keeps in `dock-taskbar.json`
//! (`{"changed": bool, "previous_state": u32}`).
//!
//! * [`decide`] is the whole policy, as a pure function: never hide what was hidden already, restore only
//!   what Moku itself changed, and let go the moment the user changes it themselves.
//! * [`reconcile`] carries a decision out in the order that keeps the promise: the record is written
//!   *before* the taskbar is hidden (a crash must find it), and a restore that did not take keeps the
//!   record (the next start tries again).
//! * [`Session::sync`] is the dock's turn at it: what this run has learned (the user took the taskbar
//!   back: not hidden again), and on the first turn of a run [`drop_stale_record`], because a record
//!   from a run that died, next to a taskbar that is visible again, is not a user's undo.
//! * [`current`] and [`apply`] are the official `SHAppBarMessage` `ABM_GETSTATE` / `ABM_SETSTATE` on
//!   `Shell_TrayWnd`, the same switch as Windows Settings. No `TraySettings` broadcast: without it the
//!   change lasts for this Explorer session only (measured), so a crash, an Explorer restart or a
//!   reboot brings the taskbar back by itself, and Moku applies it again at its next start. No registry,
//!   no Explorer patching.
//!
//! "Hidden" always means the `ABS_AUTOHIDE` bit; the other bit, `ABS_ALWAYSONTOP`, is kept as it was
//! (a visible taskbar reads 0 on current Windows 11, not `ABS_ALWAYSONTOP`).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_SETSTATE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::{PCWSTR, w};

/// `ABS_AUTOHIDE`: the taskbar hides itself until the pointer touches the screen edge.
pub const ABS_AUTOHIDE: u32 = 1;
/// `ABS_ALWAYSONTOP`.
pub const ABS_ALWAYSONTOP: u32 = 2;
/// The record's file name in the data folder.
pub const FILE_NAME: &str = "dock-taskbar.json";

/// `dock-taskbar.json` in the data folder.
pub fn file() -> PathBuf {
    crate::paths::data_file(FILE_NAME)
}

/// What Moku remembers about the taskbar: whether it changed the auto-hide setting, and what the state
/// was before it did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default)]
    pub changed: bool,
    #[serde(default)]
    pub previous_state: u32,
}

impl Record {
    /// The record in `path`. A missing, unreadable or damaged file is "Moku changed nothing".
    pub fn load(path: &Path) -> Record {
        let Ok(bytes) = std::fs::read(path) else { return Record::default() };
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        serde_json::from_slice(bytes).unwrap_or_default()
    }

    /// Write the record atomically (temp file and rename; the folder is created).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let mut json = serde_json::to_vec(self).map_err(io::Error::other)?;
        json.push(b'\n');
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
}

/// What to do about the taskbar. `current` is the state now, `want_hidden` is what the dock asks for
/// (dock on and "hide the taskbar" on), `rec` is what Moku remembers. Returns the state to set (`None`:
/// leave the taskbar alone) and the record to keep.
///
/// * Moku never hides a taskbar that is hidden already (the user's own choice): then there is nothing to
///   record and nothing to restore.
/// * It hides with `current | ABS_AUTOHIDE` and records `previous_state = current`.
/// * It restores only what it changed (`rec.changed`), to `previous_state`, and never to a state with
///   auto-hide on.
/// * If auto-hide is no longer on although Moku set it, the user undid it during this run: that is their
///   choice, nothing is written to the taskbar, and the record says Moku changed nothing. (A change that
///   went with its Explorer session, a reboot or an Explorer restart, is not that: [`drop_stale_record`]
///   clears such a record before the first [`decide`] of a run and when `TaskbarCreated` comes.)
pub fn decide(current: u32, want_hidden: bool, rec: &Record) -> (Option<u32>, Record) {
    let hidden_now = current & ABS_AUTOHIDE != 0;
    if rec.changed {
        if !hidden_now {
            // Not hidden although Moku hid it: undone from outside. Theirs now; nothing to restore.
            return (None, Record { changed: false, previous_state: rec.previous_state });
        }
        if want_hidden {
            return (None, *rec);
        }
        return (Some(rec.previous_state & !ABS_AUTOHIDE), Record { changed: false, previous_state: rec.previous_state });
    }
    if want_hidden && !hidden_now {
        return (Some(current | ABS_AUTOHIDE), Record { changed: true, previous_state: current });
    }
    (None, *rec)
}

/// What [`reconcile`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing to do: nothing was wanted and nothing was ours, or it is hidden by Moku already.
    Unchanged,
    /// The taskbar is now hidden, and the record says Moku did it.
    Hidden,
    /// Moku put the taskbar back as it was.
    Restored,
    /// The user had auto-hide on already: not touched, and never restored.
    AlreadyHidden,
    /// Moku's change was undone from outside: the user's choice, respected (the record is cleared).
    UserChoice,
    /// The taskbar could not be changed (or the record could not be written first): nothing was hidden, or
    /// the restore did not take and is tried again at the next start.
    Failed,
}

/// The taskbar, as far as the policy needs it. [`System`] is the real one; tests have fakes.
pub trait Taskbar {
    /// `ABM_GETSTATE`.
    fn current(&self) -> u32;
    /// `ABM_SETSTATE`; true when the auto-hide bit then reads as asked.
    fn apply(&self, state: u32) -> bool;
}

/// The real taskbar.
pub struct System;

impl Taskbar for System {
    fn current(&self) -> u32 {
        current()
    }

    fn apply(&self, state: u32) -> bool {
        apply(state)
    }
}

/// Bring the taskbar and the record at `path` in line with `want_hidden` ([`decide`]), in the order that
/// keeps the promise to restore it.
pub fn reconcile(tb: &impl Taskbar, path: &Path, want_hidden: bool) -> Outcome {
    let rec = Record::load(path);
    // Nothing wanted and nothing of Moku's to put back: the taskbar is not even asked.
    if !want_hidden && !rec.changed {
        return Outcome::Unchanged;
    }
    let current = tb.current();
    let (set, new) = decide(current, want_hidden, &rec);
    match set {
        // Hide. The record first: a crash after the change must find it. No record, no hide.
        Some(state) if state & ABS_AUTOHIDE != 0 => {
            if new.save(path).is_err() {
                return Outcome::Failed;
            }
            if tb.apply(state) {
                Outcome::Hidden
            } else {
                // It did not take: Moku changed nothing, and the record must not say it did.
                let _ = rec.save(path);
                Outcome::Failed
            }
        }
        // Restore. The record changes only once the taskbar is back (else the next start tries again).
        Some(state) => {
            if tb.apply(state) {
                let _ = new.save(path);
                Outcome::Restored
            } else {
                Outcome::Failed
            }
        }
        None => {
            if new != rec {
                let _ = new.save(path);
            }
            match (rec.changed, new.changed) {
                (true, false) => Outcome::UserChoice,
                (false, false) if want_hidden && current & ABS_AUTOHIDE != 0 => Outcome::AlreadyHidden,
                _ => Outcome::Unchanged,
            }
        }
    }
}

/// Put the taskbar back if Moku changed it ([`reconcile`] with nothing wanted).
pub fn restore(tb: &impl Taskbar, path: &Path) -> Outcome {
    reconcile(tb, path, false)
}

/// [`restore`] on the real taskbar, from the record in `path`: what the uninstaller and a data reset call.
pub fn restore_file(path: &Path) -> Outcome {
    restore(&System, path)
}

/// A record that says "Moku hid it" while the taskbar is not hidden, found before this run touched anything:
/// the change was session-only and went with the Explorer session that held it (a crash or a kill, then a
/// reboot or an Explorer restart; or `TaskbarCreated`: a taskbar that is new). Nobody undid it, so the
/// record is stale and [`decide`] must not read it as "the user took it back": it is cleared
/// (`previous_state` is kept) and the dock hides the taskbar again if it still wants it.
///
/// A taskbar that still reads hidden is the one Moku hid (the same Explorer session: Moku was killed and
/// started again, or the same Explorer re-created its taskbar for a DPI change): the record stays, or
/// nothing could put it back. Returns whether a record was dropped. The taskbar is only asked when a
/// record says Moku changed it.
pub fn drop_stale_record(tb: &impl Taskbar, path: &Path) -> bool {
    let rec = Record::load(path);
    if !rec.changed || tb.current() & ABS_AUTOHIDE != 0 {
        return false;
    }
    // A record that cannot be written is left as it is (and `reconcile` meets the same disk): not dropped.
    (Record { changed: false, ..rec }).save(path).is_ok()
}

/// What the dock has learned over a run: when the user undoes Moku's hide, Moku must not fight them
/// by hiding the taskbar again the next time something asks.
#[derive(Debug, Default)]
pub struct Session {
    yielded: bool,
    wished: bool,
    started: bool,
    paused: bool,
}

/// What [`Session::step`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    /// The value to hand to [`reconcile`].
    pub want_hidden: bool,
    /// The wish just came on after the program had started (the user flipped a switch), not at start-up:
    /// worth a hint when it does not work.
    pub switched_on: bool,
    /// The first step of this run: the record on disk is still the one an earlier run left ([`drop_stale_record`]).
    pub first: bool,
}

impl Session {
    /// The config says the dock is `dock_on` and "hide the taskbar" is `hide_taskbar`. A taskbar the user
    /// took back stays theirs until they ask again (the wish goes off and on, e.g. the dock is turned off
    /// and on).
    pub fn step(&mut self, dock_on: bool, hide_taskbar: bool) -> Step {
        let wish = dock_on && hide_taskbar;
        let first = !self.started;
        let switched_on = self.started && wish && !self.wished;
        if wish != self.wished {
            self.yielded = false;
        }
        self.wished = wish;
        self.started = true;
        Step { want_hidden: wish && !self.yielded && !self.paused, switched_on, first }
    }

    /// The island is paused from the tray (`true`) or resumed: while it is, the taskbar is given back and nothing
    /// hides it. This is not a switch the user flipped, so resuming is not "switched on" (no hint), and a taskbar
    /// the user took back stays theirs through a pause.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// One whole turn of the dock's taskbar handling: [`Session::step`], then [`reconcile`] (on the first step
    /// of the run after [`drop_stale_record`]), then [`Session::note`]. Call it at start, on every config
    /// change and when the room may have changed.
    pub fn sync(&mut self, tb: &impl Taskbar, path: &Path, dock_on: bool, hide_taskbar: bool) -> (Outcome, Step) {
        let step = self.step(dock_on, hide_taskbar);
        if step.first {
            drop_stale_record(tb, path);
        }
        let outcome = reconcile(tb, path, step.want_hidden);
        self.note(outcome);
        (outcome, step)
    }

    /// Forget that the user took the taskbar back (Explorer was restarted: this is a new taskbar).
    pub fn forget(&mut self) {
        self.yielded = false;
    }

    /// What [`reconcile`] found.
    pub fn note(&mut self, outcome: Outcome) {
        if outcome == Outcome::UserChoice {
            self.yielded = true;
        }
    }
}

// ---- the real taskbar ---------------------------------------------------------------------------------------

fn tray() -> Option<HWND> {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok() }
}

/// The taskbar's state (`ABM_GETSTATE`): `ABS_AUTOHIDE` and `ABS_ALWAYSONTOP` bits. 0 when there is no taskbar.
pub fn current() -> u32 {
    let Some(t) = tray() else { return 0 };
    let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: t, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 }
}

/// Set the taskbar's state (`ABM_SETSTATE`). True when the auto-hide bit then reads as asked: Windows
/// applies it at once (measured: under 40 ms), so it is read back, a few times when it is slow.
pub fn apply(state: u32) -> bool {
    let Some(t) = tray() else { return false };
    let mut abd = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: t, lParam: LPARAM(state as isize), ..Default::default() };
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut abd) };
    for _ in 0..8 {
        if current() & ABS_AUTOHIDE == state & ABS_AUTOHIDE {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn rec(changed: bool, previous_state: u32) -> Record {
        Record { changed, previous_state }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("moku-taskbar-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A taskbar that is a number. `works: false` ignores every change; `lag` makes the first changes not take.
    struct Fake {
        state: Cell<u32>,
        works: Cell<bool>,
        applied: RefCell<Vec<u32>>,
        /// How many times the state was read.
        reads: Cell<u32>,
        /// Called with the state about to be applied (to look at the record at that moment).
        spy: RefCell<Option<Box<dyn Fn(u32)>>>,
    }

    impl Fake {
        fn new(state: u32) -> Fake {
            Fake { state: Cell::new(state), works: Cell::new(true), applied: RefCell::new(vec![]), reads: Cell::new(0), spy: RefCell::new(None) }
        }
    }

    impl Taskbar for Fake {
        fn current(&self) -> u32 {
            self.reads.set(self.reads.get() + 1);
            self.state.get()
        }

        fn apply(&self, state: u32) -> bool {
            if let Some(f) = self.spy.borrow().as_ref() {
                f(state);
            }
            self.applied.borrow_mut().push(state);
            if self.works.get() {
                self.state.set(state);
            }
            self.state.get() & ABS_AUTOHIDE == state & ABS_AUTOHIDE
        }
    }

    #[test]
    fn hides_only_when_not_already_hidden() {
        // A visible taskbar (0 on this Windows) is hidden, and what it was is remembered.
        assert_eq!(decide(0, true, &Record::default()), (Some(ABS_AUTOHIDE), rec(true, 0)));
        // Another bit is kept (and remembered).
        assert_eq!(decide(ABS_ALWAYSONTOP, true, &Record::default()), (Some(ABS_ALWAYSONTOP | ABS_AUTOHIDE), rec(true, ABS_ALWAYSONTOP)));
        // The user's own auto-hide is never touched or recorded as ours.
        assert_eq!(decide(ABS_AUTOHIDE, true, &Record::default()), (None, Record::default()));
        assert_eq!(decide(ABS_AUTOHIDE | ABS_ALWAYSONTOP, true, &Record::default()), (None, Record::default()));
        // Not wanted: nothing happens.
        assert_eq!(decide(0, false, &Record::default()), (None, Record::default()));
        // Moku hid it already and still wants it hidden: nothing more to do, the record stays.
        assert_eq!(decide(ABS_AUTOHIDE, true, &rec(true, 0)), (None, rec(true, 0)));
        assert_eq!(decide(ABS_AUTOHIDE | ABS_ALWAYSONTOP, true, &rec(true, ABS_ALWAYSONTOP)), (None, rec(true, ABS_ALWAYSONTOP)));
    }

    #[test]
    fn restores_only_what_moku_changed() {
        // Moku hid it; the dock goes off (or "hide the taskbar" is unchecked): back to what it was.
        assert_eq!(decide(ABS_AUTOHIDE, false, &rec(true, 0)), (Some(0), rec(false, 0)));
        assert_eq!(decide(ABS_AUTOHIDE | ABS_ALWAYSONTOP, false, &rec(true, ABS_ALWAYSONTOP)), (Some(ABS_ALWAYSONTOP), rec(false, ABS_ALWAYSONTOP)));
        // Moku changed nothing: whatever the taskbar is, it stays (the user's auto-hide included).
        for current in [0, ABS_AUTOHIDE, ABS_ALWAYSONTOP, ABS_AUTOHIDE | ABS_ALWAYSONTOP] {
            assert_eq!(decide(current, false, &rec(false, 0)).0, None, "{current}");
        }
        // A restore never turns auto-hide on, whatever a damaged record says.
        assert_eq!(decide(ABS_AUTOHIDE, false, &rec(true, ABS_AUTOHIDE | ABS_ALWAYSONTOP)).0, Some(ABS_ALWAYSONTOP));
    }

    #[test]
    fn user_change_is_respected() {
        // Moku hid it, then the user switched auto-hide off in Windows Settings: theirs now, whether the
        // dock still wants it hidden or not. Nothing is written to the taskbar; the record says so.
        assert_eq!(decide(0, true, &rec(true, 0)), (None, rec(false, 0)), "do not fight them");
        assert_eq!(decide(0, false, &rec(true, 0)), (None, rec(false, 0)), "and do not 'restore' over it");
        assert_eq!(decide(ABS_ALWAYSONTOP, false, &rec(true, 0)), (None, rec(false, 0)));
        // After that the record is clean: with the dock off nothing ever touches the taskbar again.
        assert_eq!(decide(0, false, &rec(false, 0)), (None, rec(false, 0)));
    }

    #[test]
    fn crash_record_restores_on_next_start_with_dock_off() {
        // Moku was killed with the taskbar hidden (Explorer kept running: the session-only change is still
        // there). The next start finds the record, with the dock off: the taskbar comes back.
        let d = temp_dir("crash");
        let f = d.join(FILE_NAME);
        rec(true, 0).save(&f).unwrap();
        let tb = Fake::new(ABS_AUTOHIDE);
        assert_eq!(reconcile(&tb, &f, false), Outcome::Restored);
        assert_eq!(*tb.applied.borrow(), [0]);
        assert_eq!(tb.current(), 0, "the original state is back");
        assert_eq!(Record::load(&f), rec(false, 0), "and the record knows");
        // Nothing left to restore: a second start does nothing at all.
        assert_eq!(reconcile(&tb, &f, false), Outcome::Unchanged);
        assert_eq!(tb.applied.borrow().len(), 1);
        // Explorer restarted (or the machine rebooted) after the crash: the change is gone by itself. The
        // record is cleared and the taskbar left alone.
        rec(true, 0).save(&f).unwrap();
        let fresh = Fake::new(0);
        assert_eq!(reconcile(&fresh, &f, false), Outcome::UserChoice);
        assert!(fresh.applied.borrow().is_empty());
        assert_eq!(Record::load(&f), rec(false, 0));
        // Same with `hide_taskbar` off while the dock is on: that is "nothing wanted" too.
        rec(true, ABS_ALWAYSONTOP).save(&f).unwrap();
        let tb = Fake::new(ABS_AUTOHIDE | ABS_ALWAYSONTOP);
        assert_eq!(restore(&tb, &f), Outcome::Restored);
        assert_eq!(tb.current(), ABS_ALWAYSONTOP);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_record_roundtrips_and_a_bad_file_is_no_record() {
        let d = temp_dir("record");
        let f = d.join("sub").join(FILE_NAME);
        assert_eq!(Record::load(&f), Record::default(), "missing: Moku changed nothing");
        for r in [rec(true, 0), rec(true, 2), rec(false, 7), Record::default()] {
            r.save(&f).unwrap();
            assert_eq!(Record::load(&f), r);
        }
        assert!(!d.join("sub").join(format!("{FILE_NAME}.tmp")).exists(), "the write was atomic: no temporary file is left");
        let text = std::fs::read_to_string(&f).unwrap();
        assert_eq!(text.trim(), r#"{"changed":false,"previous_state":0}"#, "the shape the installer and other readers rely on");
        // What a person or an older build may have written: missing keys are the defaults.
        std::fs::write(&f, r#"{"changed": true}"#).unwrap();
        assert_eq!(Record::load(&f), rec(true, 0));
        std::fs::write(&f, "\u{feff}{\"previous_state\": 2, \"changed\": true, \"extra\": 1}").unwrap();
        assert_eq!(Record::load(&f), rec(true, 2), "a BOM and unknown keys do not matter");
        // Garbage is no record, never a panic.
        for bad in ["", "{", "[1,2]", "null", "{\"changed\": \"yes\"}", "\u{0}\u{1}"] {
            std::fs::write(&f, bad).unwrap();
            assert_eq!(Record::load(&f), Record::default(), "{bad:?}");
        }
        std::fs::write(&f, [0xffu8, 0xfe, 0x00, 0x9f]).unwrap();
        assert_eq!(Record::load(&f), Record::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_record_is_written_before_the_taskbar_is_hidden() {
        // A crash right after the taskbar changed must find a record that says so.
        let d = temp_dir("order");
        let f = d.join(FILE_NAME);
        let tb = Fake::new(0);
        let seen = std::rc::Rc::new(RefCell::new(None));
        let (s, path) = (seen.clone(), f.clone());
        *tb.spy.borrow_mut() = Some(Box::new(move |_| *s.borrow_mut() = Some(Record::load(&path))));
        assert_eq!(reconcile(&tb, &f, true), Outcome::Hidden);
        assert_eq!(*seen.borrow(), Some(rec(true, 0)), "at the moment of the change the record was already on disk");
        assert_eq!(tb.current(), ABS_AUTOHIDE);
        assert_eq!(Record::load(&f), rec(true, 0));
        // Hide again: nothing happens (it is hidden, and ours).
        assert_eq!(reconcile(&tb, &f, true), Outcome::Unchanged);
        assert_eq!(tb.applied.borrow().len(), 1);
        // Dock off: restored to exactly what it was, and verified.
        assert_eq!(reconcile(&tb, &f, false), Outcome::Restored);
        assert_eq!(tb.current(), 0);
        assert_eq!(Record::load(&f), rec(false, 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_taskbar_that_does_not_change_is_never_recorded_as_changed() {
        let d = temp_dir("failed-hide");
        let f = d.join(FILE_NAME);
        // ABM_SETSTATE does nothing on this Windows: the hide fails, and the record does not claim a change.
        let tb = Fake::new(0);
        tb.works.set(false);
        assert_eq!(reconcile(&tb, &f, true), Outcome::Failed);
        assert_eq!(Record::load(&f), rec(false, 0), "no change was made, so none is recorded");
        assert_eq!(tb.current(), 0);
        // A record that cannot be written means no hide at all: a change nobody could undo after a crash.
        let blocked = d.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::create_dir_all(blocked.join(FILE_NAME)).unwrap(); // a folder where the file should go
        let tb = Fake::new(0);
        assert_eq!(reconcile(&tb, &blocked.join(FILE_NAME), true), Outcome::Failed);
        assert!(tb.applied.borrow().is_empty(), "never hidden without a record");
        // A restore that did not take keeps the record, so the next start tries again.
        rec(true, 0).save(&f).unwrap();
        let tb = Fake::new(ABS_AUTOHIDE);
        tb.works.set(false);
        assert_eq!(restore(&tb, &f), Outcome::Failed);
        assert_eq!(Record::load(&f), rec(true, 0));
        tb.works.set(true);
        assert_eq!(restore(&tb, &f), Outcome::Restored);
        assert_eq!(Record::load(&f), rec(false, 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_taskbar_the_user_hid_is_never_touched() {
        let d = temp_dir("user-hid");
        let f = d.join(FILE_NAME);
        let tb = Fake::new(ABS_AUTOHIDE);
        assert_eq!(reconcile(&tb, &f, true), Outcome::AlreadyHidden);
        assert!(!f.exists(), "nothing to remember");
        assert_eq!(reconcile(&tb, &f, false), Outcome::Unchanged, "and dock off does not 'restore' it");
        assert!(tb.applied.borrow().is_empty());
        assert_eq!(tb.current(), ABS_AUTOHIDE);
        // The uninstaller's call, with no record at all, leaves everything as it is.
        assert_eq!(restore(&tb, &d.join("none").join(FILE_NAME)), Outcome::Unchanged);
        assert!(tb.applied.borrow().is_empty());
        // Nothing wanted and nothing of Moku's to put back: the taskbar is not even asked (the dock is off
        // at every config change, and that must cost Explorer nothing).
        let quiet = Fake::new(ABS_AUTOHIDE);
        assert_eq!(restore(&quiet, &d.join("none").join(FILE_NAME)), Outcome::Unchanged);
        assert_eq!(reconcile(&quiet, &f, false), Outcome::Unchanged);
        assert_eq!(quiet.reads.get(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_record_left_by_a_run_that_died_does_not_keep_the_next_start_from_hiding_the_taskbar_again() {
        // Moku was killed (or crashed) with the taskbar hidden, then the machine rebooted or Explorer restarted: the
        // session-only auto-hide is gone, the record still says "Moku hid it". The next start finds a visible taskbar
        // and nobody undid anything: with the dock still on it is hidden again, and recorded.
        let d = temp_dir("stale-start");
        let f = d.join(FILE_NAME);
        rec(true, 0).save(&f).unwrap();
        let tb = Fake::new(0);
        let mut s = Session::default();
        let (o, step) = s.sync(&tb, &f, true, true);
        assert_eq!((o, step.want_hidden, step.first), (Outcome::Hidden, true, true));
        assert_eq!(*tb.applied.borrow(), [ABS_AUTOHIDE]);
        assert_eq!(Record::load(&f), rec(true, 0), "and it is Moku's to put back again");
        // The user's own later change wins during the run: nothing hides it again.
        tb.state.set(0);
        let (o, step) = s.sync(&tb, &f, true, true);
        assert_eq!((o, step.first), (Outcome::UserChoice, false));
        let (o, step) = s.sync(&tb, &f, true, true);
        assert_eq!((o, step.want_hidden), (Outcome::Unchanged, false));
        assert_eq!(tb.applied.borrow().len(), 1);

        // The dock is off at that start: nothing is hidden, nothing is touched, and the record is cleared.
        rec(true, ABS_ALWAYSONTOP).save(&f).unwrap();
        let tb = Fake::new(ABS_ALWAYSONTOP);
        let (o, _) = Session::default().sync(&tb, &f, false, true);
        assert_eq!(o, Outcome::Unchanged);
        assert!(tb.applied.borrow().is_empty());
        assert_eq!(Record::load(&f), rec(false, ABS_ALWAYSONTOP));
        // Same with "hide the taskbar" off.
        rec(true, 0).save(&f).unwrap();
        let tb = Fake::new(0);
        assert_eq!(Session::default().sync(&tb, &f, true, false).0, Outcome::Unchanged);
        assert!(tb.applied.borrow().is_empty());
        assert_eq!(Record::load(&f), rec(false, 0));

        // Killed and started again in the same Explorer session: the taskbar is still hidden, the record is kept ...
        rec(true, 0).save(&f).unwrap();
        let tb = Fake::new(ABS_AUTOHIDE);
        assert_eq!(Session::default().sync(&tb, &f, true, true).0, Outcome::Unchanged);
        assert!(tb.applied.borrow().is_empty());
        assert_eq!(Record::load(&f), rec(true, 0));
        // ... and with the dock off it is put back.
        let tb = Fake::new(ABS_AUTOHIDE);
        assert_eq!(Session::default().sync(&tb, &f, false, true).0, Outcome::Restored);
        assert_eq!(tb.current(), 0);
        assert_eq!(Record::load(&f), rec(false, 0));

        // The user's own auto-hide is never touched, with or without a record that is not ours.
        let _ = std::fs::remove_file(&f);
        let tb = Fake::new(ABS_AUTOHIDE);
        assert_eq!(Session::default().sync(&tb, &f, true, true).0, Outcome::AlreadyHidden);
        assert!(tb.applied.borrow().is_empty() && !f.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pause_gives_the_taskbar_back_and_resuming_hides_it_again_without_a_hint() {
        let d = temp_dir("pause");
        let f = d.join(FILE_NAME);
        let tb = Fake::new(0);
        let mut s = Session::default();
        assert_eq!(s.sync(&tb, &f, true, true).0, Outcome::Hidden);
        // Paused from the tray: the dock is gone, the taskbar is back as it was, and the record knows.
        s.set_paused(true);
        let (o, step) = s.sync(&tb, &f, true, true);
        assert_eq!((o, step.want_hidden), (Outcome::Restored, false));
        assert_eq!((tb.current(), Record::load(&f)), (0, rec(false, 0)));
        // Still paused: nothing more happens, and the taskbar is not even asked to change.
        let applied = tb.applied.borrow().len();
        assert_eq!(s.sync(&tb, &f, true, true).0, Outcome::Unchanged);
        assert_eq!(tb.applied.borrow().len(), applied);
        // Resumed: hidden again, and that is not a switch the user flipped (a failure would not open Settings).
        s.set_paused(false);
        let (o, step) = s.sync(&tb, &f, true, true);
        assert_eq!((o, step.want_hidden, step.switched_on), (Outcome::Hidden, true, false));
        assert_eq!(Record::load(&f), rec(true, 0));
        // A taskbar the user took back stays theirs through a pause and a resume.
        tb.state.set(0);
        assert_eq!(s.sync(&tb, &f, true, true).0, Outcome::UserChoice);
        s.set_paused(true);
        s.sync(&tb, &f, true, true);
        s.set_paused(false);
        let (o, step) = s.sync(&tb, &f, true, true);
        assert_eq!((o, step.want_hidden), (Outcome::Unchanged, false));
        assert_eq!(tb.current(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_the_first_step_of_a_run_is_first() {
        let mut s = Session::default();
        assert!(s.step(true, true).first);
        assert!(!s.step(true, true).first);
        s.forget();
        assert!(!s.step(false, true).first, "an Explorer restart does not make a new run");
    }

    #[test]
    fn a_taskbar_created_message_clears_the_record_only_when_the_taskbar_really_is_new() {
        let d = temp_dir("created");
        let f = d.join(FILE_NAME);
        // The same Explorer re-created its taskbar (a DPI change): the auto-hide Moku set is still on, so the
        // record stays, or the dock off, a quit, a data reset and the uninstaller could not put it back.
        rec(true, ABS_ALWAYSONTOP).save(&f).unwrap();
        let same = Fake::new(ABS_AUTOHIDE | ABS_ALWAYSONTOP);
        assert!(!drop_stale_record(&same, &f));
        assert_eq!(Record::load(&f), rec(true, ABS_ALWAYSONTOP));
        assert_eq!(Session::default().sync(&same, &f, false, true).0, Outcome::Restored, "the promise still holds");
        assert_eq!(same.current(), ABS_ALWAYSONTOP);
        // A real Explorer restart: the new taskbar knows nothing of it. Cleared, and what it was before is kept.
        rec(true, ABS_ALWAYSONTOP).save(&f).unwrap();
        let fresh = Fake::new(0);
        assert!(drop_stale_record(&fresh, &f));
        assert_eq!(Record::load(&f), rec(false, ABS_ALWAYSONTOP));
        // Nothing recorded: nothing to drop, and the taskbar is not even asked.
        let quiet = Fake::new(ABS_AUTOHIDE);
        assert!(!drop_stale_record(&quiet, &d.join("none").join(FILE_NAME)));
        assert!(!drop_stale_record(&quiet, &f), "a record that says Moku changed nothing is left alone");
        assert_eq!(quiet.reads.get(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_user_change_in_the_middle_of_a_session_stops_moku_hiding_until_the_switch_is_flipped() {
        let d = temp_dir("session");
        let f = d.join(FILE_NAME);
        let tb = Fake::new(0);
        let mut s = Session::default();
        let go = |s: &mut Session, on: bool, hide: bool| {
            let step = s.step(on, hide);
            let o = reconcile(&tb, &f, step.want_hidden);
            s.note(o);
            (step, o)
        };
        // Start-up with the dock on: hidden, and no hint is due (the user did not just flip the switch).
        let (step, o) = go(&mut s, true, true);
        assert_eq!((o, step.switched_on), (Outcome::Hidden, false));
        // The user turns auto-hide off in Windows Settings.
        tb.state.set(0);
        let (_, o) = go(&mut s, true, true);
        assert_eq!(o, Outcome::UserChoice);
        // Config reloads (any setting changed) never hide it again: not fighting them.
        for _ in 0..3 {
            let (step, o) = go(&mut s, true, true);
            assert_eq!((step.want_hidden, o), (false, Outcome::Unchanged));
        }
        assert_eq!(tb.current(), 0);
        // They switch "hide the taskbar" off and on again: that is asking, so it is hidden (and a hint is due if it fails).
        go(&mut s, true, false);
        let (step, o) = go(&mut s, true, true);
        assert_eq!((o, step.switched_on), (Outcome::Hidden, true));
        // Turning the dock off restores, and turning it on later hides again.
        let (_, o) = go(&mut s, false, true);
        assert_eq!(o, Outcome::Restored);
        assert_eq!(tb.current(), 0);
        let (_, o) = go(&mut s, true, true);
        assert_eq!(o, Outcome::Hidden);
        // Explorer was restarted: its new taskbar knows nothing of what Moku did, and the dock wants it hidden again.
        tb.state.set(0);
        let (_, o) = go(&mut s, true, true);
        assert_eq!(o, Outcome::UserChoice);
        assert!(!s.step(true, true).want_hidden);
        s.forget();
        assert!(s.step(true, true).want_hidden, "forgotten: asked for again");
        // The dock on with "hide the taskbar" off wants nothing hidden; nor does the dock off.
        assert!(!s.step(true, false).want_hidden && !s.step(false, true).want_hidden && !s.step(false, false).want_hidden);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The real taskbar's state can be read (read-only; never changed by a test).
    #[test]
    fn the_real_taskbar_can_be_read() {
        // 0 or the two known bits: whatever the user has, nothing else.
        assert_eq!(current() & !(ABS_AUTOHIDE | ABS_ALWAYSONTOP), 0);
    }
}
