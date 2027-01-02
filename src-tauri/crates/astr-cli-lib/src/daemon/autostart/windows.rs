//! Windows login auto-start via HKCU Run key + hidden WSH launcher.

use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt as _;
use std::path::PathBuf;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY, REG_SAM_FLAGS, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

use super::{DAEMON_AUTOSTART_ID, DaemonAutostart, render_windows_vbs};
use crate::error::{AppError, Result};
use crate::paths::write_atomic;

const RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const STARTUP_APPROVED_ENABLED: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const VALUE_NAME: &str = DAEMON_AUTOSTART_ID;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn vbs_path(autostart: &DaemonAutostart) -> PathBuf {
    autostart.helper_dir.join("astr-daemon-autostart.vbs")
}

/// Detach from and hide any inherited console window when launched at login.
pub fn hide_console_window() {
    use windows::Win32::System::Console::{FreeConsole, GetConsoleWindow};
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    unsafe {
        let hwnd = GetConsoleWindow();
        if !hwnd.is_invalid() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        let _ = FreeConsole();
    }
}

fn run_command(vbs: &std::path::Path) -> String {
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let wscript = PathBuf::from(system_root)
        .join("System32")
        .join("wscript.exe");
    format!(
        "\"{}\" //B //NoLogo \"{}\"",
        wscript.display(),
        vbs.display()
    )
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open_subkey(subkey: &str, access: REG_SAM_FLAGS) -> Result<RegKeyGuard> {
    let subkey_w = wide(subkey);
    let mut handle = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            access,
            &mut handle,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(AppError::config(format!(
            "Failed to open registry key {subkey}: {status:?}"
        )));
    }
    Ok(RegKeyGuard(handle))
}

pub(super) fn enable(autostart: &DaemonAutostart) -> Result<()> {
    let vbs = vbs_path(autostart);
    let bytes = render_windows_vbs(autostart.launcher.exe(), &autostart.daemon_args());
    write_atomic(&vbs, &bytes)?;

    let command = run_command(&vbs);
    let command_w = wide(&command);
    let name_w = wide(VALUE_NAME);
    let key = open_subkey(RUN_KEY, KEY_SET_VALUE)?;
    let byte_len = u32::try_from(command_w.len() * 2)
        .map_err(|_| AppError::config("Autostart command too long"))?;
    let status = unsafe {
        RegSetValueExW(
            key.0,
            PCWSTR(name_w.as_ptr()),
            None,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                command_w.as_ptr().cast::<u8>(),
                byte_len as usize,
            )),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(AppError::config(format!(
            "Failed to write Run registry value: {status:?}"
        )));
    }

    // Clear Task Manager's "Disabled" startup override if present.
    if let Ok(approved) = open_subkey(STARTUP_APPROVED_KEY, KEY_SET_VALUE) {
        let _ = unsafe {
            RegSetValueExW(
                approved.0,
                PCWSTR(name_w.as_ptr()),
                None,
                REG_BINARY,
                Some(&STARTUP_APPROVED_ENABLED),
            )
        };
    }
    Ok(())
}

pub(super) fn disable(autostart: &DaemonAutostart) -> Result<()> {
    let name_w = wide(VALUE_NAME);
    let key = open_subkey(RUN_KEY, KEY_SET_VALUE)?;
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(name_w.as_ptr())) };
    if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND && status != ERROR_PATH_NOT_FOUND {
        return Err(AppError::config(format!(
            "Failed to remove Run value: {status:?}"
        )));
    }

    if let Ok(approved) = open_subkey(STARTUP_APPROVED_KEY, KEY_SET_VALUE) {
        let _ = unsafe { RegDeleteValueW(approved.0, PCWSTR(name_w.as_ptr())) };
    }

    match fs::remove_file(vbs_path(autostart)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(AppError::io(format!(
                "Failed to remove autostart script: {e}"
            )));
        }
    }
    Ok(())
}

pub(super) fn is_enabled(_autostart: &DaemonAutostart) -> Result<bool> {
    let key = open_subkey(RUN_KEY, KEY_READ)?;
    let name_w = wide(VALUE_NAME);
    let mut value_type = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if status != ERROR_SUCCESS {
        return Err(AppError::config(format!(
            "Failed to query Run value: {status:?}"
        )));
    }
    Ok(value_type == REG_SZ && size > 0)
}
