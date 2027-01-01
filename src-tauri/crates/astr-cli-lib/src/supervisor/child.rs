//! The task owning a direct child serializes signalling with reaping. An
//! exec (e.g. Homebrew Python switching to Python.app) can change the path
//! without changing the child. PID-only processes never get this capability.

use std::time::Duration;

use tokio::process::Child;
use tokio::sync::{mpsc, watch};

use crate::error::{AppError, Result};

#[derive(Clone)]
pub(super) struct DirectChild {
    exit: watch::Receiver<ChildState>,
    signals: mpsc::UnboundedSender<Signal>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildState {
    Running,
    Unknown,
    Exited,
}

enum Signal {
    #[cfg(unix)]
    Interrupt,
    Kill,
}

impl Signal {
    /// Only the waiter can reap this child. Until it does, the OS cannot
    /// reuse its PID for a different process.
    fn deliver(self, child: &mut Child) {
        #[cfg(unix)]
        if let Some(pid) = child.id()
            && let Err(e) = crate::proc::signal_child_group(pid, matches!(self, Self::Kill))
        {
            log::warn!("Cannot signal child {pid}: {e}");
        }
        #[cfg(not(unix))]
        if let Err(e) = child.start_kill() {
            log::warn!("Cannot kill child: {e}");
        }
    }
}

impl DirectChild {
    pub(super) fn track(mut child: Child) -> Self {
        let (tx, exit) = watch::channel(ChildState::Running);
        let (signals, mut rx) = mpsc::unbounded_channel::<Signal>();
        // Keep the waiter independent of the abortable stdout/stderr tasks.
        tokio::spawn(async move {
            let status = loop {
                tokio::select! {
                    biased;
                    status = child.wait() => break status,
                    request = rx.recv() => {
                        let Some(signal) = request else { break child.wait().await };
                        signal.deliver(&mut child);
                    }
                }
            };
            if let Err(err) = status {
                poll_after_wait_error(&mut child, &mut rx, &tx, err).await;
            }
            tx.send_replace(ChildState::Exited);
        });
        Self { exit, signals }
    }

    pub(super) fn exited(&self) -> bool {
        *self.exit.borrow() == ChildState::Exited
    }

    pub(super) fn status_unknown(&self) -> bool {
        let closed = self.exit.has_changed().is_err();
        match *self.exit.borrow() {
            ChildState::Exited => false,
            ChildState::Running => closed,
            ChildState::Unknown => true,
        }
    }

    pub(super) async fn wait(&self) -> Result<()> {
        self.exit
            .clone()
            .wait_for(|state| *state == ChildState::Exited)
            .await
            .map(|_| ())
            .map_err(|_| AppError::process("Lost child exit notification"))
    }

    #[cfg(unix)]
    pub(super) fn interrupt(&self) {
        let _ = self.signals.send(Signal::Interrupt);
    }

    pub(super) async fn kill_and_wait(&self, timeout: Duration) -> Result<()> {
        // A closed channel may also mean the child has already exited.
        let _ = self.signals.send(Signal::Kill);
        tokio::time::timeout(timeout, self.wait())
            .await
            .map_err(|_| AppError::process("Timed out waiting for child exit"))?
    }
}

/// Retain both the Child and its control channel if async waiting fails.
/// A successful nonblocking wait proves that this is still our unreaped
/// child before we signal it. Never fall back to signalling a bare PID.
async fn poll_after_wait_error(
    child: &mut Child,
    requests: &mut mpsc::UnboundedReceiver<Signal>,
    state: &watch::Sender<ChildState>,
    error: std::io::Error,
) {
    log::warn!("Cannot wait for child exit: {error}. Falling back to polling");
    let mut result = Err(error);
    loop {
        let interval = match result {
            Ok(Some(_)) => return,
            Ok(None) => {
                if *state.borrow() == ChildState::Unknown {
                    state.send_replace(ChildState::Running);
                }
                if let Ok(signal) = requests.try_recv() {
                    signal.deliver(child);
                }
                Duration::from_millis(100)
            }
            #[cfg(unix)]
            Err(err) if err.raw_os_error() == Some(libc::ECHILD) => {
                // Once ownership is lost, a reused PID could even be a new
                // child of this daemon. Never waitpid or signal it again.
                state.send_replace(ChildState::Unknown);
                while let Some(pid) = child.id()
                    && !crate::proc::pid_is_absent(pid)
                {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                return;
            }
            Err(_) => {
                if *state.borrow() != ChildState::Unknown {
                    state.send_replace(ChildState::Unknown);
                }
                Duration::from_millis(500)
            }
        };
        tokio::time::sleep(interval).await;
        result = child.try_wait();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn fallback_can_signal_and_reap_the_direct_child() {
        let mut command = tokio::process::Command::new("/bin/sleep");
        crate::proc::configure_spawn(&mut command);
        let mut child = command.arg("30").kill_on_drop(true).spawn().expect("sleep");
        let pid = child.id().expect("pid");
        let (tx, exit) = watch::channel(ChildState::Unknown);
        let (signals, mut rx) = mpsc::unbounded_channel();
        let tracked = DirectChild { exit, signals };
        assert!(tracked.status_unknown());
        assert!(!tracked.exited());
        tokio::spawn(async move {
            let error = std::io::Error::other("simulated asynchronous wait error");
            poll_after_wait_error(&mut child, &mut rx, &tx, error).await;
            tx.send_replace(ChildState::Exited);
        });
        tracked
            .kill_and_wait(Duration::from_secs(5))
            .await
            .expect("stop");
        assert!(tracked.exited());
        assert!(crate::proc::pid_is_absent(pid));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn wait_error_after_external_reap_confirms_absent_child() {
        let child = tokio::process::Command::new("/usr/bin/true")
            .spawn()
            .expect("spawn");
        let pid = libc::pid_t::try_from(child.id().expect("pid")).expect("valid pid");
        // SAFETY: wait for just this test's direct child before giving
        // the handle to the tracker, so Child::wait will return ECHILD.
        let reaped = unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
        assert_eq!(reaped, pid);
        let tracked = DirectChild::track(child);
        tokio::time::timeout(Duration::from_secs(5), tracked.wait())
            .await
            .expect("wait timeout")
            .expect("confirmed exit");
        assert!(tracked.exited());
    }

    #[tokio::test]
    async fn lost_waiter_does_not_confirm_exit() {
        let (tx, exit) = watch::channel(ChildState::Running);
        let (signals, _) = mpsc::unbounded_channel();
        let child = DirectChild { exit, signals };
        drop(tx);
        assert!(!child.exited());
        assert!(child.status_unknown());
        assert!(child.wait().await.is_err());
        assert!(child.kill_and_wait(Duration::from_secs(1)).await.is_err());
    }
}
