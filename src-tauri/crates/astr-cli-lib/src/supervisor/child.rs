//! The task owning a direct child serializes signalling with reaping. An
//! exec (e.g. Homebrew Python switching to Python.app) can change the path
//! without changing the child. PID-only processes never get this capability.

use std::time::Duration;

use tokio::process::Child;
use tokio::sync::{mpsc, watch};

use crate::error::{AppError, Result};

#[derive(Clone)]
pub(super) struct DirectChild {
    exit: watch::Receiver<bool>,
    signals: mpsc::UnboundedSender<Signal>,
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
        let (tx, exit) = watch::channel(false);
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
            match status {
                Ok(_) => {
                    tx.send_replace(true);
                }
                Err(e) => log::error!("Cannot confirm child exit: {e}"),
            }
        });
        Self { exit, signals }
    }

    pub(super) fn exited(&self) -> bool {
        *self.exit.borrow()
    }

    pub(super) fn lost_waiter(&self) -> bool {
        self.exit.has_changed().is_err() && !self.exited()
    }

    pub(super) async fn wait(&self) -> Result<()> {
        self.exit
            .clone()
            .wait_for(|done| *done)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lost_waiter_does_not_confirm_exit() {
        let (tx, exit) = watch::channel(false);
        let (signals, _) = mpsc::unbounded_channel();
        let child = DirectChild { exit, signals };
        drop(tx);
        assert!(!child.exited());
        assert!(child.lost_waiter());
        assert!(child.wait().await.is_err());
        assert!(child.kill_and_wait(Duration::from_secs(1)).await.is_err());
    }
}
