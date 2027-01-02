//! Windows process handle querying, executable path resolution, and termination.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt as _;
use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, STILL_ACTIVE};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
};
use windows::core::{Owned, PWSTR};

use crate::error::{AppError, Result};

/// Maximum image path buffer size (Windows extended path limit).
const MAX_IMAGE_PATH_LEN: u32 = 32768;

/// Check if a process is alive via OpenProcess + GetExitCodeProcess.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 || pid == u32::MAX {
        return false;
    }
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => is_process_handle_alive(handle),
        Err(_) => false,
    }
}

/// Check whether the process referenced by an already-open handle is still running.
pub fn is_process_handle_alive(handle: HANDLE) -> bool {
    let mut exit_code: u32 = 0;
    unsafe { GetExitCodeProcess(handle, &mut exit_code) }.is_ok()
        && (exit_code as i32) == STILL_ACTIVE.0
}

/// Open a process handle with `PROCESS_QUERY_LIMITED_INFORMATION`.
pub fn open_process_query(pid: u32) -> Option<Owned<HANDLE>> {
    if pid == 0 || pid == u32::MAX {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    Some(unsafe { Owned::new(handle) })
}

/// Query the executable path of the process referenced by an open handle.
pub fn get_process_executable_path_from_handle(handle: HANDLE) -> Option<PathBuf> {
    let mut capacity = 260u32;

    loop {
        let mut path_buf = vec![0u16; capacity as usize];
        let mut path_len = capacity;

        match unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_FORMAT(0),
                PWSTR(path_buf.as_mut_ptr()),
                &mut path_len,
            )
        } {
            Ok(()) => {
                let exe = OsString::from_wide(&path_buf[..path_len as usize]);
                return Some(PathBuf::from(exe));
            }
            Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
                capacity = capacity.saturating_mul(2);
                if capacity > MAX_IMAGE_PATH_LEN {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

/// Resolve executable path for a process via `QueryFullProcessImageNameW`.
pub fn get_process_executable_path(pid: u32) -> Option<PathBuf> {
    let handle = open_process_query(pid)?;
    get_process_executable_path_from_handle(*handle)
}

/// Open a process handle with `PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION`
/// so callers can verify the image path on the pinned process object before terminating.
pub fn open_process_for_terminate(pid: u32) -> Result<Owned<HANDLE>> {
    if pid == 0 || pid == u32::MAX {
        return Err(AppError::process(format!("Invalid target PID {pid}")));
    }
    let handle = unsafe {
        OpenProcess(
            PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    }
    .map_err(|e| AppError::process(format!("Failed to open PID {pid} for termination: {e}")))?;
    Ok(unsafe { Owned::new(handle) })
}

/// Terminate the process referenced by an already-verified handle.
pub fn terminate_process_handle(handle: HANDLE, pid: u32) -> Result<()> {
    if !is_process_handle_alive(handle) {
        return Ok(());
    }
    unsafe { TerminateProcess(handle, 1) }
        .map_err(|e| AppError::process(format!("TerminateProcess failed for PID {pid}: {e}")))
}

/// Terminate a process directly via `TerminateProcess`.
pub fn terminate_process(pid: u32) -> Result<()> {
    let handle = open_process_for_terminate(pid)?;
    terminate_process_handle(*handle, pid)
}
