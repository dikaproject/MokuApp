//! Feature `hot_corners` — Exposé-style screen corners (v0.4).
//!
//! The pointer rests in a corner of the screen for `hot_corners.dwell_ms` and that corner's action
//! runs: Task View (Win+Tab), show the desktop (Win+D), the notification centre (Win+N) or Moku's
//! launcher. Off by default.
//!
//! One service thread reads the pointer (`GetCursorPos`, nothing is hooked) and only while the feature
//! is on **and** at least one corner has an action ([`any_action`]: with all four on "Off" there is
//! nothing to do, so no thread). It reads every [`POLL`] while the pointer moves or a corner is
//! counting down to a trigger, and every [`POLL_REST`] once the pointer has been still for
//! [`REST_AFTER_MS`] ([`next_poll`]): a pointer that sits still decides nothing, and the first move
//! after a rest is seen at most that late (the dwell time counts from when the pointer is seen in the
//! corner, so a flick into a corner after a long rest can fire up to [`POLL_REST`] later than
//! before). What decides a trigger is [`Detector`], plain code tested without a screen:
//!
//! * a corner counts only when it is a corner of the whole desktop: on a monitor edge shared with
//!   another monitor the pointer can keep going, so it is not a corner;
//! * the pointer must rest there for the dwell time, and after a trigger it must leave the corner
//!   (go [`LEAVE`] px away) before the corner can trigger again, so resting does not repeat it;
//! * nothing happens while a mouse button is held (dragging a window to the edge to snap it) or
//!   while a full-screen app / game is in front (the same check that hides the island).
//!
//! The key combinations are sent with `SendInput` as the Windows key plus one key, the same as
//! pressing them; nothing is read from other programs.

use std::time::Duration;

use moku_core::config::{CornerAction, HotCorners};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_D, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_N, VK_RBUTTON, VK_TAB};

use crate::registry::*;
use crate::services::ServiceCtx;
use crate::shell::monitors::{self, IRect};

/// How often the pointer is read while it moves, or while a corner counts down its dwell time.
const POLL: Duration = Duration::from_millis(40);
/// ... once it has been still for [`REST_AFTER_MS`] and no corner is counting.
const POLL_REST: Duration = Duration::from_millis(160);
/// A pointer that has not moved for this long (ms) is resting.
const REST_AFTER_MS: u64 = 1500;
/// A corner is the square this many px wide at the very corner of the desktop.
const EDGE: i32 = 3;
/// After a trigger the pointer must go this far from the corner before it can trigger again.
const LEAVE: i32 = 40;
/// How long the monitor list is trusted before it is read again (monitors come and go).
const MONITORS_TTL_MS: u64 = 3000;

pub fn register(r: &mut Registry) {
    r.add_service(ServiceSpec { name: "hot_corners", enabled: |c| c.hot_corners.enabled && any_action(&c.hot_corners), run: service });
}

/// Does any corner have something to run? (The service is not started otherwise: it would read the
/// pointer all day to do nothing. The core starts and stops it on every config change.)
pub fn any_action(cfg: &HotCorners) -> bool {
    [cfg.top_left, cfg.top_right, cfg.bottom_left, cfg.bottom_right].iter().any(|a| *a != CornerAction::Off)
}

/// When to read the pointer next: soon while it moves or a corner is counting (`counting`: the
/// pointer is resting in a corner that can still fire), seldom once it has been still for
/// [`REST_AFTER_MS`] (`still_ms`; `u64::MAX` when there is no reading at all, e.g. a locked desktop).
pub fn next_poll(counting: bool, still_ms: u64) -> Duration {
    if counting || still_ms < REST_AFTER_MS { POLL } else { POLL_REST }
}

/// How long the pointer has been where it is.
#[derive(Default)]
pub struct Still {
    at: Option<((i32, i32), u64)>,
}

impl Still {
    /// The reading `pos` at `now_ms`: for how long (ms) the pointer has not moved, 0 when it just
    /// moved or was first seen, `u64::MAX` when there is no reading.
    pub fn step(&mut self, now_ms: u64, pos: Option<(i32, i32)>) -> u64 {
        match (pos, self.at) {
            (None, _) => {
                self.at = None;
                u64::MAX
            }
            (Some(p), Some((q, since))) if p == q => now_ms.saturating_sub(since),
            (Some(p), _) => {
                self.at = Some((p, now_ms));
                0
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub fn action_of(cfg: &HotCorners, c: Corner) -> CornerAction {
    match c {
        Corner::TopLeft => cfg.top_left,
        Corner::TopRight => cfg.top_right,
        Corner::BottomLeft => cfg.bottom_left,
        Corner::BottomRight => cfg.bottom_right,
    }
}

/// The corner of the desktop that (x, y) is within `reach` px of, if any. A monitor corner counts
/// only when no other monitor lies beyond it (otherwise the pointer is not stopped there).
pub fn corner_at(mons: &[IRect], x: i32, y: i32, reach: i32) -> Option<Corner> {
    let inside = |px: i32, py: i32| mons.iter().any(|m| m.contains(px, py));
    for m in mons {
        if !m.contains(x, y) {
            continue;
        }
        let left = x - m.l < reach;
        let right = m.r - 1 - x < reach;
        let top = y - m.t < reach;
        let bottom = m.b - 1 - y < reach;
        let (corner, cx, cy, out_x, out_y) = match (left, right, top, bottom) {
            (true, false, true, false) => (Corner::TopLeft, m.l, m.t, m.l - 1, m.t - 1),
            (false, true, true, false) => (Corner::TopRight, m.r - 1, m.t, m.r, m.t - 1),
            (true, false, false, true) => (Corner::BottomLeft, m.l, m.b - 1, m.l - 1, m.b),
            (false, true, false, true) => (Corner::BottomRight, m.r - 1, m.b - 1, m.r, m.b),
            _ => continue,
        };
        // The pointer is stopped here only when no monitor lies beyond the corner, sideways or
        // above / below it.
        if !inside(out_x, cy) && !inside(cx, out_y) {
            return Some(corner);
        }
    }
    None
}

/// Turns pointer samples into triggers.
#[derive(Default)]
pub struct Detector {
    /// The corner being rested in and since when (ms).
    resting: Option<(Corner, u64)>,
    /// A trigger fired and the pointer has not left the corner yet.
    spent: bool,
}

impl Detector {
    /// A dwell is being counted: the pointer rests in a corner that has not fired yet.
    pub fn counting(&self) -> bool {
        self.resting.is_some()
    }

    /// One sample: the pointer at `pos` at `now_ms`. `Some(corner)` = the dwell time has passed.
    pub fn step(&mut self, now_ms: u64, pos: Option<(i32, i32)>, mons: &[IRect], dwell_ms: u64) -> Option<Corner> {
        let Some((x, y)) = pos else {
            self.resting = None;
            return None;
        };
        if self.spent {
            // Re-armed only when the pointer is clear of every corner.
            if corner_at(mons, x, y, LEAVE).is_none() {
                self.spent = false;
            }
            self.resting = None;
            return None;
        }
        match corner_at(mons, x, y, EDGE) {
            None => {
                self.resting = None;
                None
            }
            Some(c) => match self.resting {
                Some((rc, since)) if rc == c => {
                    if now_ms.saturating_sub(since) >= dwell_ms {
                        self.resting = None;
                        self.spent = true;
                        Some(c)
                    } else {
                        None
                    }
                }
                _ => {
                    self.resting = Some((c, now_ms));
                    None
                }
            },
        }
    }
}

fn button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 } },
    }
}

/// Windows key + `vk`, as if pressed.
fn win_chord(vk: VIRTUAL_KEY) {
    let inputs = [key(VK_LWIN, false), key(vk, false), key(vk, true), key(VK_LWIN, true)];
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        crate::log_warn!("hot_corners: SendInput sent {sent} of {} events", inputs.len());
    }
}

/// The keys an action presses (`None` for the ones that are not a key combination).
fn chord_of(a: CornerAction) -> Option<VIRTUAL_KEY> {
    match a {
        CornerAction::Tasks => Some(VK_TAB),
        CornerAction::Desktop => Some(VK_D),
        CornerAction::Notifications => Some(VK_N),
        CornerAction::Off | CornerAction::Launcher => None,
    }
}

fn run(ctx: &ServiceCtx, a: CornerAction) {
    if let Some(vk) = chord_of(a) {
        win_chord(vk);
    } else if a == CornerAction::Launcher {
        ctx.post(crate::features::launcher::show);
    }
}

fn service(ctx: ServiceCtx) {
    let start = std::time::Instant::now();
    let mut det = Detector::default();
    let mut mons: Vec<IRect> = vec![];
    let mut mons_at = 0u64;
    let mut first = true;
    let mut still = Still::default();
    let mut wait = POLL;
    while ctx.sleep(wait) {
        let now = start.elapsed().as_millis() as u64;
        if first || now.saturating_sub(mons_at) >= MONITORS_TTL_MS {
            mons = monitors::enumerate().into_iter().map(|m| m.rect).collect();
            mons_at = now;
            first = false;
        }
        let cfg = ctx.config();
        let reading = monitors::cursor_pos();
        let pos = if button_down() { None } else { reading };
        let fired = det.step(now, pos, &mons, cfg.hot_corners.dwell_ms as u64);
        wait = next_poll(det.counting(), still.step(now, reading));
        let Some(c) = fired else { continue };
        let action = action_of(&cfg.hot_corners, c);
        if action == CornerAction::Off || crate::shell::fullscreen_busy() {
            continue;
        }
        crate::log_info!("hot_corners: {c:?} -> {action:?}");
        run(&ctx, action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rr: i32, b: i32) -> IRect {
        IRect::new(l, t, rr, b)
    }
    const ONE: [IRect; 1] = [IRect::new(0, 0, 1920, 1080)];

    #[test]
    fn the_four_corners_of_one_monitor() {
        assert_eq!(corner_at(&ONE, 0, 0, EDGE), Some(Corner::TopLeft));
        assert_eq!(corner_at(&ONE, 1919, 0, EDGE), Some(Corner::TopRight));
        assert_eq!(corner_at(&ONE, 0, 1079, EDGE), Some(Corner::BottomLeft));
        assert_eq!(corner_at(&ONE, 1919, 1079, EDGE), Some(Corner::BottomRight));
        assert_eq!(corner_at(&ONE, 2, 2, EDGE), Some(Corner::TopLeft), "a few px in still counts");
        assert_eq!(corner_at(&ONE, 3, 3, EDGE), None, "but not further");
        assert_eq!(corner_at(&ONE, 960, 0, EDGE), None, "the middle of an edge is not a corner");
        assert_eq!(corner_at(&ONE, 0, 540, EDGE), None);
        assert_eq!(corner_at(&ONE, 960, 540, EDGE), None);
    }

    #[test]
    fn a_corner_on_a_shared_edge_is_not_a_corner() {
        // Two monitors side by side: the inner corners are where the pointer crosses over.
        let two = [r(0, 0, 1920, 1080), r(1920, 0, 3840, 1080)];
        assert_eq!(corner_at(&two, 0, 0, EDGE), Some(Corner::TopLeft));
        assert_eq!(corner_at(&two, 3839, 1079, EDGE), Some(Corner::BottomRight));
        assert_eq!(corner_at(&two, 1919, 0, EDGE), None, "the right monitor lies beyond");
        assert_eq!(corner_at(&two, 1920, 0, EDGE), None);
        assert_eq!(corner_at(&two, 1919, 1079, EDGE), None);
        // A smaller monitor next to a bigger one: its corner against the bigger one is open to cross.
        let stepped = [r(0, 0, 1920, 1080), r(1920, 300, 3200, 1020)];
        assert_eq!(corner_at(&stepped, 1920, 300, EDGE), None);
        assert_eq!(corner_at(&stepped, 3199, 300, EDGE), Some(Corner::TopRight));
        assert_eq!(corner_at(&stepped, 3199, 1019, EDGE), Some(Corner::BottomRight));
    }

    #[test]
    fn it_fires_after_the_dwell_and_not_again_until_the_pointer_left() {
        let mut d = Detector::default();
        let p = Some((0, 0));
        assert_eq!(d.step(0, p, &ONE, 300), None, "just arrived");
        assert_eq!(d.step(200, p, &ONE, 300), None);
        assert_eq!(d.step(300, p, &ONE, 300), Some(Corner::TopLeft));
        // Still resting there: nothing more, however long.
        assert_eq!(d.step(900, p, &ONE, 300), None);
        assert_eq!(d.step(5000, p, &ONE, 300), None);
        // A little way off but still near the corner: still spent.
        assert_eq!(d.step(5100, Some((30, 30)), &ONE, 300), None);
        assert_eq!(d.step(5200, p, &ONE, 300), None, "not re-armed yet");
        assert_eq!(d.step(9000, p, &ONE, 300), None);
        // Away from every corner: re-armed, and a new rest fires again.
        assert_eq!(d.step(9100, Some((600, 400)), &ONE, 300), None);
        assert_eq!(d.step(9200, p, &ONE, 300), None);
        assert_eq!(d.step(9500, p, &ONE, 300), Some(Corner::TopLeft));
    }

    #[test]
    fn passing_through_or_swapping_corners_resets_the_wait() {
        let mut d = Detector::default();
        assert_eq!(d.step(0, Some((0, 0)), &ONE, 300), None);
        assert_eq!(d.step(100, Some((500, 500)), &ONE, 300), None, "left before the dwell");
        assert_eq!(d.step(250, Some((0, 0)), &ONE, 300), None, "the wait starts over");
        assert_eq!(d.step(500, Some((0, 0)), &ONE, 300), None);
        assert_eq!(d.step(550, Some((0, 0)), &ONE, 300), Some(Corner::TopLeft));
        let mut d = Detector::default();
        assert_eq!(d.step(0, Some((0, 0)), &ONE, 300), None);
        assert_eq!(d.step(100, Some((1919, 0)), &ONE, 300), None, "a different corner starts its own wait");
        assert_eq!(d.step(350, Some((1919, 0)), &ONE, 300), None);
        assert_eq!(d.step(400, Some((1919, 0)), &ONE, 300), Some(Corner::TopRight));
        // No pointer reading (a button is held, or the desktop is locked): the wait is dropped.
        let mut d = Detector::default();
        assert_eq!(d.step(0, Some((0, 0)), &ONE, 300), None);
        assert_eq!(d.step(200, None, &ONE, 300), None);
        assert_eq!(d.step(400, Some((0, 0)), &ONE, 300), None);
        assert_eq!(d.step(700, Some((0, 0)), &ONE, 300), Some(Corner::TopLeft));
    }

    #[test]
    fn each_corner_has_its_own_action() {
        let mut c = HotCorners::default();
        assert_eq!(action_of(&c, Corner::TopLeft), CornerAction::Tasks);
        assert_eq!(action_of(&c, Corner::BottomRight), CornerAction::Desktop);
        assert_eq!(action_of(&c, Corner::TopRight), CornerAction::Off);
        c.top_right = CornerAction::Launcher;
        assert_eq!(action_of(&c, Corner::TopRight), CornerAction::Launcher);
        // Only the key combinations press keys.
        assert_eq!(chord_of(CornerAction::Tasks), Some(VK_TAB));
        assert_eq!(chord_of(CornerAction::Desktop), Some(VK_D));
        assert_eq!(chord_of(CornerAction::Notifications), Some(VK_N));
        assert_eq!(chord_of(CornerAction::Off), None);
        assert_eq!(chord_of(CornerAction::Launcher), None);
    }

    #[test]
    fn nothing_runs_while_every_corner_is_off() {
        let mut c = HotCorners::default();
        assert!(any_action(&c), "the defaults have two corners with an action");
        c.top_left = CornerAction::Off;
        assert!(any_action(&c));
        c.bottom_right = CornerAction::Off;
        assert!(!any_action(&c), "turned on with nothing to run: no thread reads the pointer");
        c.bottom_left = CornerAction::Notifications;
        assert!(any_action(&c));
    }

    #[test]
    fn the_pointer_is_read_often_while_it_moves_or_a_corner_counts_and_seldom_at_rest() {
        assert_eq!(next_poll(false, 0), POLL);
        assert_eq!(next_poll(false, REST_AFTER_MS - 1), POLL);
        assert_eq!(next_poll(false, REST_AFTER_MS), POLL_REST);
        assert_eq!(next_poll(false, u64::MAX), POLL_REST, "no reading at all (a locked desktop)");
        assert_eq!(next_poll(true, u64::MAX), POLL, "a dwell in progress is timed finely, whatever else");
        assert_eq!(next_poll(true, 60_000), POLL);
        assert!(POLL_REST <= Duration::from_millis(200), "the first move after a rest is seen at most this late");
    }

    #[test]
    fn still_counts_how_long_the_pointer_has_stayed_put() {
        let mut s = Still::default();
        assert_eq!(s.step(0, Some((5, 5))), 0, "first seen");
        assert_eq!(s.step(400, Some((5, 5))), 400);
        assert_eq!(s.step(2000, Some((5, 5))), 2000);
        assert_eq!(s.step(2040, Some((6, 5))), 0, "one pixel is a move");
        assert_eq!(s.step(2100, Some((6, 5))), 60);
        assert_eq!(s.step(2200, None), u64::MAX, "no reading");
        assert_eq!(s.step(2300, Some((6, 5))), 0, "and it starts over after one");
    }

    /// The service loop's decisions on a virtual clock: the pointer is at `at(ms)`; returns when
    /// each trigger fired and how many times the pointer was read in `total_ms`.
    fn run(at: impl Fn(u64) -> (i32, i32), total_ms: u64, dwell: u64) -> (Vec<(u64, Corner)>, usize) {
        let (mut det, mut still, mut t, mut wait) = (Detector::default(), Still::default(), 0u64, POLL);
        let (mut fired, mut reads) = (vec![], 0);
        while t + wait.as_millis() as u64 <= total_ms {
            t += wait.as_millis() as u64;
            reads += 1;
            let pos = Some(at(t));
            let hit = det.step(t, pos, &ONE, dwell);
            wait = next_poll(det.counting(), still.step(t, pos));
            if let Some(c) = hit {
                fired.push((t, c));
            }
        }
        (fired, reads)
    }

    #[test]
    fn a_pointer_that_sits_still_costs_a_quarter_of_the_reads() {
        // A minute in the middle of the screen: 25 reads a second before, now 1.5 s of that and then 6 a second.
        let (fired, reads) = run(|_| (960, 540), 60_000, 300);
        assert!(fired.is_empty());
        let always_fast = 60_000 / POLL.as_millis() as usize;
        assert!(reads * 3 < always_fast, "{reads} reads of {always_fast}");
        assert!(reads > 300, "still looked at: {reads}");
    }

    #[test]
    fn a_moving_pointer_is_read_at_the_fast_rate() {
        let (_, reads) = run(|t| ((t / 10 % 1800) as i32 + 50, 540), 10_000, 300);
        assert!(reads >= 10_000 / 40 - 1, "{reads}");
    }

    #[test]
    fn a_flick_into_a_corner_after_a_long_rest_fires_at_most_one_slow_poll_later_than_before() {
        // Still in the middle for 5 s, then in the corner. The dwell is counted from the first read
        // in the corner, which is at most POLL_REST after the arrival; the dwell itself is timed at 40 ms.
        let arrive = 5000;
        let (fired, _) = run(|t| if t < arrive { (960, 540) } else { (0, 0) }, 8000, 300);
        assert_eq!(fired.len(), 1, "{fired:?}");
        let (at, corner) = fired[0];
        assert_eq!(corner, Corner::TopLeft);
        let (soonest, latest) = (arrive + 300, arrive + POLL_REST.as_millis() as u64 + 300 + POLL.as_millis() as u64);
        assert!((soonest..=latest).contains(&at), "fired at {at}, expected {soonest}..={latest}");
    }

    #[test]
    fn a_pointer_that_is_walked_to_a_corner_is_timed_as_finely_as_before() {
        // Moving all the way, so every read is at the fast rate: the trigger is within one poll of the dwell.
        let (fired, _) = run(|t| if t < 3000 { ((t as i32 / 4).min(900), (t as i32 / 6).min(500)) } else { (0, 0) }, 4000, 300);
        assert_eq!(fired.len(), 1, "{fired:?}");
        assert!(fired[0].0 <= 3000 + 300 + 2 * POLL.as_millis() as u64, "{fired:?}");
    }

    #[test]
    fn after_a_trigger_the_pointer_parked_in_the_corner_is_read_seldom_and_fires_nothing_more() {
        let (fired, reads) = run(|_| (0, 0), 60_000, 300);
        assert_eq!(fired.len(), 1, "once, however long it stays: {fired:?}");
        let always_fast = 60_000 / POLL.as_millis() as usize;
        assert!(reads * 3 < always_fast, "{reads} reads of {always_fast}");
    }

    #[test]
    fn passing_through_a_corner_does_not_fire_at_any_rate() {
        // In the corner for 100 ms, out again (dwell 300), then still for a long time.
        let (fired, _) = run(|t| if (2000..2100).contains(&t) { (0, 0) } else { (700, 400) }, 20_000, 300);
        assert!(fired.is_empty(), "{fired:?}");
    }
}
