//! Cross-platform login auto-start for the `astr` background daemon.
//!
//! Modeled after `tauri-plugin-autostart` / `auto-launch`, with proper argument
//! quoting for paths containing spaces or non-ASCII characters, and a hidden
//! launcher on Windows so logging in never flashes a console window.

use std::path::{Path, PathBuf};

use crate::daemon::launcher::DaemonLauncher;
use crate::error::{AppError, Result};
use crate::paths::Paths;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "windows")]
pub use windows::hide_console_window;

/// Service / entry identifier shared across platforms.
pub const DAEMON_AUTOSTART_ID: &str = "com.github.raven95676.astrbot-launcher.daemon";

pub struct DaemonAutostart {
    launcher: DaemonLauncher,
    data_dir: PathBuf,
    #[cfg(target_os = "macos")]
    log_file: PathBuf,
    #[cfg(target_os = "windows")]
    helper_dir: PathBuf,
}

impl DaemonAutostart {
    /// `helper_dir` stores small platform helper files (e.g. the Windows VBS
    /// launcher) and should live outside the user-selectable data directory.
    pub fn new(launcher: DaemonLauncher, paths: &Paths, helper_dir: PathBuf) -> Result<Self> {
        if helper_dir.as_os_str().is_empty() || !helper_dir.is_absolute() {
            return Err(AppError::config(format!(
                "Autostart helper directory must be absolute: {}",
                helper_dir.display()
            )));
        }
        let _ = paths;
        Ok(Self {
            launcher,
            data_dir: paths.root().to_path_buf(),
            #[cfg(target_os = "macos")]
            log_file: paths.daemon_log_file(),
            #[cfg(target_os = "windows")]
            helper_dir,
        })
    }

    pub fn daemon_args(&self) -> Vec<std::ffi::OsString> {
        vec![
            "daemon".into(),
            "serve".into(),
            "--data-dir".into(),
            self.data_dir.as_os_str().to_os_string(),
            "--from-autostart".into(),
        ]
    }

    pub fn enable(&self) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            windows::enable(self)
        }
        #[cfg(target_os = "macos")]
        {
            macos::enable(self)
        }
        #[cfg(target_os = "linux")]
        {
            linux::enable(self)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            Err(AppError::other(
                "Daemon autostart is unsupported on this platform",
            ))
        }
    }

    pub fn disable(&self) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            windows::disable(self)
        }
        #[cfg(target_os = "macos")]
        {
            macos::disable(self)
        }
        #[cfg(target_os = "linux")]
        {
            linux::disable(self)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            Err(AppError::other(
                "Daemon autostart is unsupported on this platform",
            ))
        }
    }

    pub fn is_enabled(&self) -> Result<bool> {
        #[cfg(target_os = "windows")]
        {
            windows::is_enabled(self)
        }
        #[cfg(target_os = "macos")]
        {
            macos::is_enabled(self)
        }
        #[cfg(target_os = "linux")]
        {
            linux::is_enabled(self)
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            Ok(false)
        }
    }
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Quote one argument using the Windows `CommandLineToArgvW` escaping rules.
#[cfg(any(test, target_os = "windows"))]
fn quote_windows_arg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in raw.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Render a hidden Windows Script Host launcher as UTF-16LE with BOM so WSH
/// decodes non-ASCII install/data paths correctly regardless of system codepage.
#[cfg(any(test, target_os = "windows"))]
pub(crate) fn render_windows_vbs(exe: &Path, args: &[std::ffi::OsString]) -> Vec<u8> {
    let mut command = quote_windows_arg(&exe.to_string_lossy());
    for arg in args {
        command.push(' ');
        command.push_str(&quote_windows_arg(&arg.to_string_lossy()));
    }
    let script = format!(
        "Set shell = CreateObject(\"WScript.Shell\")\r\nshell.Run \"{}\", 0, False\r\n",
        command.replace('"', "\"\"")
    );
    let mut bytes = Vec::with_capacity(script.len() * 2 + 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn render_macos_plist(
    label: &str,
    exe: &Path,
    args: &[std::ffi::OsString],
    log_file: &Path,
) -> String {
    let mut arg_xml = format!(
        "\n      <string>{}</string>",
        xml_escape(&exe.to_string_lossy())
    );
    for arg in args {
        arg_xml.push_str(&format!(
            "\n      <string>{}</string>",
            xml_escape(&arg.to_string_lossy())
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
  <dict>\n\
    <key>Label</key>\n\
    <string>{}</string>\n\
    <key>ProgramArguments</key>\n\
    <array>{arg_xml}\n\
    </array>\n\
    <key>RunAtLoad</key>\n\
    <true/>\n\
    <key>KeepAlive</key>\n\
    <false/>\n\
    <key>ProcessType</key>\n\
    <string>Background</string>\n\
    <key>StandardOutPath</key>\n\
    <string>{}</string>\n\
    <key>StandardErrorPath</key>\n\
    <string>{}</string>\n\
  </dict>\n\
</plist>\n",
        xml_escape(label),
        xml_escape(&log_file.to_string_lossy()),
        xml_escape(&log_file.to_string_lossy()),
    )
}

/// Quote one argument per the freedesktop Desktop Entry `Exec` specification.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn quote_desktop_exec_arg(raw: &str) -> String {
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$");
    format!("\"{escaped}\"")
}

#[cfg(any(test, target_os = "linux"))]
pub(crate) fn render_linux_desktop(exe: &Path, args: &[std::ffi::OsString]) -> String {
    let mut exec = quote_desktop_exec_arg(&exe.to_string_lossy());
    for arg in args {
        exec.push(' ');
        exec.push_str(&quote_desktop_exec_arg(&arg.to_string_lossy()));
    }
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Version=1.0\n\
Name=AstrBot Launcher Daemon\n\
Comment=Start AstrBot background daemon\n\
Exec={exec}\n\
Terminal=false\n\
StartupNotify=false\n\
X-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn sample_args() -> Vec<OsString> {
        vec![
            "daemon".into(),
            "serve".into(),
            "--data-dir".into(),
            OsString::from(r#"D:\Astr Bot 数据\测试 & "quoted""#),
            "--from-autostart".into(),
        ]
    }

    #[test]
    fn windows_vbs_is_utf16le_and_preserves_spaces_and_cjk() {
        let bytes = render_windows_vbs(
            Path::new(r"C:\Program Files\AstrBot\astr.exe"),
            &sample_args(),
        );
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let text = String::from_utf16(&units).expect("valid utf16");
        assert!(
            text.contains(
                "shell.Run \"\"\"C:\\Program Files\\AstrBot\\astr.exe\"\" \"\"daemon\"\""
            )
        );
        assert!(text.contains("Astr Bot 数据\\测试 & \\\"\"quoted\\\"\""));
        assert!(text.contains(", 0, False"));
    }

    #[test]
    fn macos_plist_escapes_xml_and_includes_log_paths() {
        let plist = render_macos_plist(
            DAEMON_AUTOSTART_ID,
            Path::new("/Applications/Astr Bot.app/Contents/MacOS/astr"),
            &sample_args(),
            Path::new("/Users/test/Astr & Bot/logs/daemon.log"),
        );
        assert!(plist.contains("<string>/Applications/Astr Bot.app/Contents/MacOS/astr</string>"));
        assert!(plist.contains("Astr Bot 数据\\测试 &amp; &quot;quoted&quot;"));
        assert!(plist.contains("<string>/Users/test/Astr &amp; Bot/logs/daemon.log</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n<true/>"));
    }

    #[test]
    fn linux_desktop_quotes_exec_arguments() {
        let desktop = render_linux_desktop(Path::new("/opt/Astr Bot/astr"), &sample_args());
        assert!(
            desktop.contains("Exec=\"/opt/Astr Bot/astr\" \"daemon\" \"serve\" \"--data-dir\"")
        );
        assert!(desktop.contains("\\\"quoted\\\"\""));
        assert!(desktop.contains("Terminal=false"));
    }
}
