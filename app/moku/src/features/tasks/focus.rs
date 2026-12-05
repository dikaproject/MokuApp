//! The focus link: "Fokus 25 m" on the card starts the focus timer (`timer.focus`) for the task that
//! runs. What the focus cycle does to that task, as a pure rule so no time is invented or lost:
//!
//! * a work segment: the task runs. Pausing the focus timer mid-segment pauses the task (its session
//!   closes); resuming starts a new session.
//! * the break starts: the session closes, break time is not work time.
//! * the break ends: nothing starts by itself. The next focus (the done pill's "Mulai fokus", or the
//!   card's button) starts the linked task again while the link is still set.
//! * the link ends when the focus timer is reset or stopped, when the user starts another task, or
//!   when the linked task is paused, finished or deleted (those last three are the actions in
//!   `run.rs`). Ending the link never stops the focus timer, and stopping the focus timer during a
//!   work segment leaves the task running.

use crate::registry::FocusPhase;

/// What the task side does when the focus timer reports a phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusAction {
    /// Nothing to do.
    Nothing,
    /// Start this task (a new session).
    Start(u64),
    /// Close the linked task's session; the link stays.
    Close,
    /// Drop the link; the task keeps running.
    EndLink,
}

/// `link` is the task the focus cycle is linked to, `running` the task that runs now.
pub fn next(link: Option<u64>, phase: FocusPhase, running: Option<u64>) -> FocusAction {
    let Some(task) = link else { return FocusAction::Nothing };
    match phase {
        FocusPhase::Stopped => FocusAction::EndLink,
        // The user went on to another task: the focus cycle no longer belongs to the linked one, and
        // must not take the user's choice back.
        _ if running.is_some_and(|r| r != task) => FocusAction::EndLink,
        FocusPhase::Work if running == Some(task) => FocusAction::Nothing,
        FocusPhase::Work => FocusAction::Start(task),
        FocusPhase::Paused | FocusPhase::Break if running == Some(task) => FocusAction::Close,
        FocusPhase::Paused | FocusPhase::Break => FocusAction::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn break_closes_session() {
        assert_eq!(next(Some(1), FocusPhase::Break, Some(1)), FocusAction::Close);
        // Already closed (paused by hand before the break): nothing more, the link stays for the next focus.
        assert_eq!(next(Some(1), FocusPhase::Break, None), FocusAction::Nothing);
    }

    #[test]
    fn next_work_restarts_linked_task() {
        // After a break the task is not running: the next focus starts it again.
        assert_eq!(next(Some(1), FocusPhase::Work, None), FocusAction::Start(1));
        // The first work segment (the task already runs) and a no-op resume change nothing.
        assert_eq!(next(Some(1), FocusPhase::Work, Some(1)), FocusAction::Nothing);
    }

    #[test]
    fn pause_pauses_task() {
        assert_eq!(next(Some(1), FocusPhase::Paused, Some(1)), FocusAction::Close);
        assert_eq!(next(Some(1), FocusPhase::Paused, None), FocusAction::Nothing);
        // ... and resuming the focus timer starts a new session.
        assert_eq!(next(Some(1), FocusPhase::Work, None), FocusAction::Start(1));
    }

    #[test]
    fn stopped_ends_link_but_task_keeps_running() {
        // Reset / stopped: only the link goes; no action closes the task.
        assert_eq!(next(Some(1), FocusPhase::Stopped, Some(1)), FocusAction::EndLink);
        assert_eq!(next(Some(1), FocusPhase::Stopped, None), FocusAction::EndLink);
    }

    #[test]
    fn switching_task_ends_link() {
        // Another task runs: the focus timer neither restarts, pauses nor closes the linked one.
        for phase in [FocusPhase::Work, FocusPhase::Paused, FocusPhase::Break] {
            assert_eq!(next(Some(1), phase, Some(2)), FocusAction::EndLink, "{phase:?}");
        }
    }

    #[test]
    fn no_link_no_action() {
        for phase in [FocusPhase::Work, FocusPhase::Paused, FocusPhase::Break, FocusPhase::Stopped] {
            assert_eq!(next(None, phase, Some(1)), FocusAction::Nothing, "{phase:?}");
            assert_eq!(next(None, phase, None), FocusAction::Nothing, "{phase:?}");
        }
    }
}
