//! Post-readiness settle window confirming desktop-managed WebUI assets were
//! accepted by AstrBot core before declaring the launch successful.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::{StartupSignal, wait_for_exit};

const DESKTOP_STARTUP_VALIDATION_SETTLE: Duration = Duration::from_millis(150);

pub(super) enum DesktopConfirmation {
    Confirmed,
    ValidationFailed,
    Cancelled,
    ExitedEarly,
}

pub(super) async fn confirm_desktop_startup(
    validation_failed: &AtomicBool,
    startup_rx: &mut mpsc::UnboundedReceiver<StartupSignal>,
    stop_rx: &mut watch::Receiver<bool>,
    exit_rx: &watch::Receiver<bool>,
) -> DesktopConfirmation {
    if validation_failed.load(Ordering::Acquire) {
        return DesktopConfirmation::ValidationFailed;
    }
    while let Ok(signal) = startup_rx.try_recv() {
        if matches!(signal, StartupSignal::DesktopValidationFailed) {
            return DesktopConfirmation::ValidationFailed;
        }
    }

    let settle = tokio::time::sleep(DESKTOP_STARTUP_VALIDATION_SETTLE);
    tokio::pin!(settle);
    loop {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    return DesktopConfirmation::Cancelled;
                }
            }
            signal = startup_rx.recv() => {
                if matches!(signal, Some(StartupSignal::DesktopValidationFailed)) {
                    return DesktopConfirmation::ValidationFailed;
                }
                if signal.is_none() {
                    return if validation_failed.load(Ordering::Acquire) {
                        DesktopConfirmation::ValidationFailed
                    } else {
                        DesktopConfirmation::Confirmed
                    };
                }
            }
            _ = wait_for_exit(exit_rx) => {
                return DesktopConfirmation::ExitedEarly;
            }
            _ = &mut settle => {
                return if validation_failed.load(Ordering::Acquire) {
                    DesktopConfirmation::ValidationFailed
                } else {
                    DesktopConfirmation::Confirmed
                };
            }
        }
    }
}
