//! Windows Job Object lifetime guard (`KILL_ON_JOB_CLOSE`).

use std::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::core::PCWSTR;

use crate::error::{AppError, Result};

/// Owns a Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
///
/// When the last `JobGuard` is dropped, the job handle is closed and Windows
/// terminates every process still assigned to the job. The guard is an
/// in-process resource handle only: it is never serialized, never shared
/// across processes, and carries no business state.
///
/// Lifetime contract for callers:
/// - Create the guard *before* spawning the child so a creation failure
///   aborts before any unprotected process exists.
/// - Assign the child immediately after spawning, using its real process
///   handle ([`Self::assign_child`]). The residual spawn→assign window is the
///   only unguarded interval; descendants the child creates *after* the
///   assignment are captured by the OS automatically (processes created by a
///   job member join the job), which is what makes Core self-restart safe
///   under daemon supervision.
#[derive(Debug)]
pub struct JobGuard {
    handle: HANDLE,
}

// Safety invariants:
// - `JobGuard` only owns launcher-created job handles in this process.
// - The handle is created by `CreateJobObjectW` and is never exposed outside
//   this type, so it is closed exactly once in `Drop`.
// - Windows kernel handles are valid across threads in the owning process.
//   The `windows` crate represents `HANDLE` as a raw pointer and does not mark
//   it `Send`/`Sync`, so this wrapper asserts that boundary explicitly.
unsafe impl Send for JobGuard {}
unsafe impl Sync for JobGuard {}

impl JobGuard {
    /// Create a kill-on-close Job Object.
    pub fn new() -> Result<Self> {
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| AppError::process(format!("Failed to create job object: {e}")))?;

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let config_result = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast::<c_void>(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .unwrap_or(u32::MAX),
            )
        };
        if let Err(e) = config_result {
            let _ = unsafe { CloseHandle(handle) };
            return Err(AppError::process(format!(
                "Failed to configure job object kill-on-close: {e}"
            )));
        }

        Ok(Self { handle })
    }

    /// Assign a spawned child to this job object using its *real* process
    /// handle.
    ///
    /// Unlike PID-based reassignment (`OpenProcess`), the handle we already
    /// own from `CreateProcess` cannot suffer PID-reuse identity changes, so
    /// the only residual risk is the unavoidable spawn→assign window itself.
    /// The job handle is never inheritable, so the child cannot keep a copy
    /// that would suppress `KILL_ON_JOB_CLOSE` when this guard drops.
    pub fn assign_child(&self, child: &std::process::Child) -> Result<()> {
        use std::os::windows::io::AsRawHandle as _;
        self.assign_handle(child.as_raw_handle())
    }

    /// Assign a raw process handle the caller already owns.
    ///
    /// This is the entry point for async (tokio) child wrappers, which
    /// expose the raw handle but not the std child. It never reopens a
    /// process by PID, so PID-reuse identity changes are impossible.
    pub fn assign_handle(&self, raw: std::os::windows::io::RawHandle) -> Result<()> {
        if raw.is_null() {
            return Err(AppError::process(
                "Cannot assign child to job object: null process handle",
            ));
        }
        // SAFETY: `raw` is a live process handle owned by the caller (valid
        // for the duration of this call), and `self.handle` is a job object
        // handle created by `new` in this process.
        unsafe { AssignProcessToJobObject(self.handle, HANDLE(raw)) }.map_err(|e| {
            AppError::process(format!("Failed to assign child process to job object: {e}"))
        })
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        // Closing the final job handle triggers KILL_ON_JOB_CLOSE.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}
