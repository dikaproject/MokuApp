//! Idle detection for the running task: has the user been away from the keyboard and mouse?
//!
//! [`step`] is pure: it gets the moment of the last input and the clock and says what changed.
//! [`last_input_unix`] is the one Win32 call (`GetLastInputInfo`, which counts input in this
//! Windows session only: a lock screen or another user's session is not "input"). The island asks
//! it every 30 s, and only while a task runs (see `run.rs`).
//!
//! The session closes at the moment the input stopped ([`IdleStep::WentIdle::since`]), not when the
//! poll noticed: the minutes spent being away are not work. When input is back, the time away is
//! reported as [`IdleStep::Returned::gap`] for the question "Potong N m?".

use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

/// Where the user is, as far as the polls saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IdleState {
    #[default]
    Active,
    /// No input since `since` (Unix seconds): the moment the last input was.
    Idle { since: i64 },
}

/// What a poll found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleStep {
    /// Nothing changed.
    None,
    /// The user has been away for the whole threshold; the session ends at `since`.
    WentIdle { since: i64 },
    /// Input again: the user was away for `gap` seconds (from `since` to the first input back).
    Returned { gap: i64 },
}

/// One poll. `last_input` is the Unix second of the last input, `now` the clock, `idle_minutes` the
/// setting (0 = never idle). Going idle takes `idle_minutes` of silence (`>=`); coming back is any
/// input after the moment the silence began.
pub fn step(state: &mut IdleState, last_input: i64, now: i64, idle_minutes: u32) -> IdleStep {
    match *state {
        IdleState::Active => {
            if idle_minutes == 0 || now - last_input < i64::from(idle_minutes) * 60 {
                return IdleStep::None;
            }
            *state = IdleState::Idle { since: last_input };
            IdleStep::WentIdle { since: last_input }
        }
        IdleState::Idle { since } => {
            if last_input <= since {
                return IdleStep::None;
            }
            *state = IdleState::Active;
            IdleStep::Returned { gap: last_input - since }
        }
    }
}

/// The Unix second of the last input, from the tick counts Windows gives (both 32 bit, wrapping every
/// 49.7 days). The difference is taken as a signed 32 bit number: right across a wrap, and an input stamp a
/// little *ahead* of the tick count (the two are read a moment apart) is no silence at all, not 49 days of
/// it. (A silence longer than 24.8 days would read as none too; no session lasts that long.)
fn input_time(now: i64, tick_now: u32, tick_input: u32) -> i64 {
    let silent_ms = tick_now.wrapping_sub(tick_input) as i32;
    now - i64::from(silent_ms.max(0) / 1000)
}

/// When the user last pressed a key or moved the mouse in this Windows session (Unix seconds, given
/// `now`). `None` when Windows cannot say.
pub fn last_input_unix(now: i64) -> Option<i64> {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    // SAFETY: `info` is a valid LASTINPUTINFO with its size set; GetTickCount takes nothing.
    let (ok, tick_now) = unsafe { (GetLastInputInfo(&mut info).as_bool(), GetTickCount()) };
    ok.then(|| input_time(now, tick_now, info.dwTime))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn goes_idle_at_threshold_with_since_at_last_input() {
        let mut s = IdleState::Active;
        // 4 min 59 s of silence: not yet.
        assert_eq!(step(&mut s, NOW - 299, NOW, 5), IdleStep::None);
        assert_eq!(s, IdleState::Active);
        // 5 minutes: idle, and the session ends where the input stopped, not at the poll.
        assert_eq!(step(&mut s, NOW - 300, NOW, 5), IdleStep::WentIdle { since: NOW - 300 });
        assert_eq!(s, IdleState::Idle { since: NOW - 300 });
        // Later polls of the same silence say nothing new (the poll saw it 40 s late: still `since`).
        assert_eq!(step(&mut s, NOW - 300, NOW + 40, 5), IdleStep::None);
        assert_eq!(s, IdleState::Idle { since: NOW - 300 });
    }

    #[test]
    fn returns_with_gap() {
        let since = NOW - 840 - 20;
        let mut s = IdleState::Idle { since };
        // Still no input since the silence began.
        assert_eq!(step(&mut s, since, NOW, 5), IdleStep::None);
        assert_eq!(s, IdleState::Idle { since });
        // Input at NOW - 20: the poll sees it 20 s later. The gap ends where the input came back.
        assert_eq!(step(&mut s, NOW - 20, NOW, 5), IdleStep::Returned { gap: 840 });
        assert_eq!(s, IdleState::Active);
        // Back to normal: the next silence starts from the new last input.
        assert_eq!(step(&mut s, NOW - 20, NOW + 60, 5), IdleStep::None);
    }

    #[test]
    fn zero_minutes_is_off() {
        let mut s = IdleState::Active;
        assert_eq!(step(&mut s, NOW - 86_400, NOW, 0), IdleStep::None);
        assert_eq!(s, IdleState::Active);
        // Turned off while away: coming back is still noticed, so the held time gets its answer.
        let mut s = IdleState::Idle { since: NOW - 600 };
        assert_eq!(step(&mut s, NOW - 5, NOW, 0), IdleStep::Returned { gap: 595 });
    }

    #[test]
    fn ticks_wrap_around() {
        // GetTickCount wrapped between the input and now: 15 s of silence, not 49 days.
        assert_eq!(input_time(NOW, 5_000, u32::MAX - 9_999), NOW - 15);
        assert_eq!(input_time(NOW, 90_000, 60_500), NOW - 29);
        assert_eq!(input_time(NOW, 1234, 1234), NOW);
    }

    #[test]
    fn an_input_stamp_ahead_of_the_tick_count_is_not_49_days_of_silence() {
        // The input stamp was read a moment after the tick count: 5 s, or 1 ms, ahead of it.
        assert_eq!(input_time(NOW, 1_000, 6_000), NOW);
        assert_eq!(input_time(NOW, 1_000, 1_001), NOW);
        // Across the wrap too (tick count just wrapped, the stamp is just before the wrap = in the past).
        assert_eq!(input_time(NOW, 4_000, u32::MAX - 999), NOW - 5);
        // ... and such a stamp must not cut a running session: it is nothing like the threshold.
        let mut s = IdleState::Active;
        assert_eq!(step(&mut s, input_time(NOW, 1_000, 6_000), NOW, 5), IdleStep::None);
    }

    #[test]
    fn windows_knows_when_the_user_last_typed() {
        // The call itself works and gives a moment that is not in the future.
        let now = chrono::Utc::now().timestamp();
        let t = last_input_unix(now).expect("GetLastInputInfo");
        assert!(t <= now, "{t} > {now}");
    }
}
