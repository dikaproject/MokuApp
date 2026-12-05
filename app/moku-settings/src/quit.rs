//! A settings window that was closed ends the process, even if the event loop does not notice.
//!
//! Normally closing the window is enough: Slint hides it, the last window is gone, the event loop
//! quits, `ui.run()` returns and `main` ends. The quit request travels to the loop as a message
//! posted to winit's helper window (`Winit Thread Event Target`), though, so a process that
//! has lost that helper window hides its window and then runs on, windowless, for ever. That is
//! what the installer used to do to it (it posted `WM_CLOSE` to every visible window; see
//! `moku-setup/src/procs.rs`), and the update log showed the cost: ten seconds of waiting, then
//! `TerminateProcess`.
//!
//! The installer no longer does that. This is the second line: when the window is closed, a small
//! thread ends the process after a short grace period unless it is gone already. Nothing is lost
//! by it: the close handler has saved the form before the thread starts, the settings keep no
//! other state, and the single-instance mutex goes with the process.

use std::time::Duration;

/// How long after the window was closed the process may take to leave by itself (it needs a few
/// milliseconds: the loop returns, `main` drops the window). Generous, because ending the
/// process early would be the only way for this thread to do harm.
pub const GRACE: Duration = Duration::from_millis(1500);

/// Run `exit` once `grace` has passed. The process normally ends before then and takes this
/// thread with it.
pub fn exit_after(grace: Duration, exit: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("exit-guard".into()).spawn(move || {
        std::thread::sleep(grace);
        exit();
    });
}

/// What the real window does when it was closed (and saved).
pub fn on_window_closed() {
    exit_after(GRACE, || std::process::exit(0));
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    #[test]
    fn the_process_is_ended_after_the_grace_period() {
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        exit_after(Duration::from_millis(60), move || {
            let _ = tx.send(Instant::now());
        });
        let at = rx.recv_timeout(Duration::from_secs(5)).expect("the guard ran");
        assert!(at.duration_since(started) >= Duration::from_millis(60), "it waited out the grace period first");
    }

    #[test]
    fn the_grace_period_leaves_room_for_a_normal_exit_and_is_short_for_the_installer() {
        // The installer waits at least 3 s for a window that was asked to close (`OTHERS_GRACE`).
        assert!(GRACE >= Duration::from_millis(500), "a normal exit takes a few milliseconds");
        assert!(GRACE <= Duration::from_secs(2), "the guard has to beat the installer's wait");
    }
}
