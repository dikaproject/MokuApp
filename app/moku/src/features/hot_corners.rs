//! Feature `hot_corners` — Exposé-style screen corners (v0.4).
//!
//! The pointer rests in a corner of the screen for `hot_corners.dwell_ms` and that corner's action
//! runs: Task View (Win+Tab), show the desktop (Win+D), the notification centre (Win+N) or Moku's
//! launcher. Off by default.
//!
//! One service thread reads the pointer every [`POLL`] (`GetCursorPos`, nothing is hooked) and only
//! while the feature is on. What decides a trigger is [`Detector`], plain code tested without a
//! screen:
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

/// How often the pointer is read while the feature is on.
const POLL: Duration = Duration::from_millis(40);
/// A corner is the square this many px wide at the very corner of the desktop.
const EDGE: i32 = 3;
/// After a trigger the pointer must go this far from the corner before it can trigger again.
const LEAVE: i32 = 40;
/// How long the monitor list is trusted before it is read again (monitors come and go).
const MONITORS_TTL_MS: u64 = 3000;

pub fn register(r: &mut Registry) {
    r.add_service(ServiceSpec { name: "hot_corners", enabled: |c| c.hot_corners.enabled, run: service });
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
    while ctx.sleep(POLL) {
        let now = start.elapsed().as_millis() as u64;
        if first || now.saturating_sub(mons_at) >= MONITORS_TTL_MS {
            mons = monitors::enumerate().into_iter().map(|m| m.rect).collect();
            mons_at = now;
            first = false;
        }
        let cfg = ctx.config();
        let pos = if button_down() { None } else { monitors::cursor_pos() };
        let Some(c) = det.step(now, pos, &mons, cfg.hot_corners.dwell_ms as u64) else { continue };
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
}
