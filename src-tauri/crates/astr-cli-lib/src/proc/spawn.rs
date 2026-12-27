//! Cross-platform child process spawn configuration.

/// Windows `CREATE_NO_WINDOW` (`0x08000000`) flag value, or `0` on non-Windows.
pub fn is_windows_no_window_flag() -> u32 {
    #[cfg(target_os = "windows")]
    {
        windows::Win32::System::Threading::CREATE_NO_WINDOW.0
    }
    #[cfg(not(target_os = "windows"))]
    {
        0
    }
}

/// Configure a Tokio child command with platform supervision defaults:
/// - Windows: `CREATE_NO_WINDOW` so no console window flashes.
/// - Unix: `process_group(0)` so the child leads its own process group.
pub fn configure_spawn(cmd: &mut tokio::process::Command) {
    configure_spawn_std(cmd.as_std_mut());
}

/// Configure a std child command with the same platform defaults as [`configure_spawn`].
pub fn configure_spawn_std(cmd: &mut std::process::Command) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(is_windows_no_window_flag());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = cmd;
    }
}
