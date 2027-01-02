//! Detached background process spawning with an explicit handle inheritance list.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use windows::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_READ, HANDLE,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_ALWAYS, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    UpdateProcThreadAttribute,
};
use windows::core::{PCWSTR, PWSTR};

use crate::error::{AppError, Result};

/// Quote a single argument for a Windows `CreateProcessW` command line using
/// the MSVC `CommandLineToArgvW` backslash/quote rules.
pub(crate) fn quote_windows_arg(arg: &OsStr) -> Vec<u16> {
    let raw: Vec<u16> = arg.encode_wide().collect();
    let needs_quotes = raw.is_empty() || raw.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16);
    if !needs_quotes {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len() + 2);
    out.push(b'"' as u16);
    let mut backslashes = 0usize;
    for &ch in &raw {
        if ch == b'\\' as u16 {
            backslashes += 1;
        } else if ch == b'"' as u16 {
            for _ in 0..(backslashes * 2 + 1) {
                out.push(b'\\' as u16);
            }
            out.push(ch);
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push(b'\\' as u16);
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push(b'\\' as u16);
    }
    out.push(b'"' as u16);
    out
}

/// Spawn a detached background process whose only inherited handles are NUL
/// (stdin) and `log_path` (stdout/stderr).
///
/// `std::process::Command` on Windows sets `bInheritHandles = TRUE` whenever
/// stdio is redirected, which also duplicates the caller's own stdout/stderr
/// pipe handles into the long-lived daemon. Callers that captured the CLI's
/// output (`Command::output()`, `wait_with_output()`) would then wait for pipe
/// EOF until the daemon exits. `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` restricts
/// inheritance to exactly the three handles in the list.
pub fn spawn_detached_with_log(exe: &Path, args: &[OsString], log_path: &Path) -> Result<u32> {
    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let log_w: Vec<u16> = log_path.as_os_str().encode_wide().chain(Some(0)).collect();
    let nul_w: Vec<u16> = OsStr::new("NUL").encode_wide().chain(Some(0)).collect();

    let mut cmdline: Vec<u16> = quote_windows_arg(exe.as_os_str());
    for arg in args {
        cmdline.push(b' ' as u16);
        cmdline.extend(quote_windows_arg(arg));
    }
    cmdline.push(0);

    let sa = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(24),
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: windows::Win32::Foundation::TRUE,
    };

    let nul = HandleGuard(
        unsafe {
            CreateFileW(
                PCWSTR(nul_w.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&sa),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| AppError::daemon_unavailable(format!("Failed to open NUL: {e}")))?,
    );
    let log = HandleGuard(
        unsafe {
            CreateFileW(
                PCWSTR(log_w.as_ptr()),
                FILE_APPEND_DATA.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&sa),
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }
        .map_err(|e| {
            AppError::daemon_unavailable(format!(
                "Failed to open daemon log {}: {e}",
                log_path.display()
            ))
        })?,
    );

    let mut attr_size = 0usize;
    let _ = unsafe { InitializeProcThreadAttributeList(None, 1, Some(0), &mut attr_size) };
    if attr_size == 0 {
        return Err(AppError::daemon_unavailable(
            "InitializeProcThreadAttributeList returned zero size",
        ));
    }
    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = LPPROC_THREAD_ATTRIBUTE_LIST(attr_buf.as_mut_ptr().cast());
    unsafe { InitializeProcThreadAttributeList(Some(attr_list), 1, Some(0), &mut attr_size) }
        .map_err(|e| AppError::daemon_unavailable(format!("Failed to init attribute list: {e}")))?;

    struct AttrListGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttrListGuard {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _attr_guard = AttrListGuard(attr_list);

    // stdin = NUL, stdout = log, stderr = duplicate of log. The handle list
    // rejects duplicate handle values with ERROR_INVALID_PARAMETER, so stderr
    // gets its own duplicated handle.
    let mut log_err_raw = HANDLE::default();
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            log.0,
            GetCurrentProcess(),
            &mut log_err_raw,
            0,
            true,
            DUPLICATE_SAME_ACCESS,
        )
    }
    .map_err(|e| AppError::daemon_unavailable(format!("Failed to duplicate log handle: {e}")))?;
    let log_err = HandleGuard(log_err_raw);
    let inherit_handles = [nul.0, log.0, log_err.0];
    unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherit_handles.as_ptr().cast()),
            std::mem::size_of_val(&inherit_handles),
            None,
            None,
        )
    }
    .map_err(|e| AppError::daemon_unavailable(format!("Failed to set handle list: {e}")))?;

    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = u32::try_from(std::mem::size_of::<STARTUPINFOEXW>()).unwrap_or(112);
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = nul.0;
    si.StartupInfo.hStdOutput = log.0;
    si.StartupInfo.hStdError = log_err.0;
    si.lpAttributeList = attr_list;

    let mut pi = PROCESS_INFORMATION::default();
    let base_flags = EXTENDED_STARTUPINFO_PRESENT
        | DETACHED_PROCESS
        | CREATE_NO_WINDOW
        | CREATE_UNICODE_ENVIRONMENT;
    // Prefer escaping any caller Job Object (e.g. an installer/updater or
    // terminal job) so the daemon and instances outlive the caller. Jobs that
    // disallow breakaway fail with ERROR_ACCESS_DENIED; retry without it.
    let created = unsafe {
        CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            true,
            base_flags | CREATE_BREAKAWAY_FROM_JOB,
            None,
            PCWSTR::null(),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if created.is_err() {
        unsafe {
            CreateProcessW(
                PCWSTR(exe_w.as_ptr()),
                Some(PWSTR(cmdline.as_mut_ptr())),
                None,
                None,
                true,
                base_flags,
                None,
                PCWSTR::null(),
                &si.StartupInfo,
                &mut pi,
            )
        }
        .map_err(|e| {
            AppError::daemon_unavailable(format!("Failed to spawn daemon process: {e}"))
        })?;
    }

    let _ = unsafe { CloseHandle(pi.hThread) };
    let _ = unsafe { CloseHandle(pi.hProcess) };
    Ok(pi.dwProcessId)
}
