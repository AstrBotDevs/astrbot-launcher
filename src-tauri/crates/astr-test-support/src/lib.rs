//! Shared offline test fixtures for the `astr` CLI test suites: staged host
//! Python/uv, mock Core archives, and a local GitHub-proxy mock release
//! server. Test crates keep only their own harness (process-based CLI runner
//! vs. in-process daemon) and build on these pieces.

// Fixture setup panics on failure: a test whose mock environment cannot be
// built has no meaningful recovery, exactly like the inline modules this
// crate replaces.
#![allow(clippy::expect_used)]

mod mock_server;

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

pub use mock_server::{MockReleaseServer, sha256_hex};

pub const TEST_VERSION: &str = "v4.15.0-e2e";

const MOCK_MAIN_PY: &str = r#"import json
import os
import signal
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from socketserver import TCPServer

host = os.environ.get("DASHBOARD_HOST", "127.0.0.1")
port = int(os.environ.get("DASHBOARD_PORT", "0"))

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"mock-astrbot-ok"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        if length:
            self.rfile.read(length)
        if self.path == "/api/v1/auth/desktop-session":
            secret = os.environ.get("ASTRBOT_DESKTOP_SESSION_SECRET", "")
            provided = self.headers.get("X-AstrBot-Desktop-Session", "")
            if os.environ.get("ASTRBOT_DESKTOP_MANAGED") == "1" and secret and provided == secret:
                payload = json.dumps({
                    "data": {"token": "mock-e2e-jwt", "username": "astrbot"}
                }).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
                return
            self.send_response(401)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass

class MockHTTPServer(HTTPServer):
    def server_bind(self):
        # HTTPServer normally looks up an FQDN here. The offline fixture only
        # needs the bound address and port.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]

server = MockHTTPServer((host, port), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()

# Tests locate the foreground child through this pidfile (the launcher
# deliberately registers no foreground state of its own).
Path("mock_core.pid").write_text(str(os.getpid()))

# Opt-in long-lived grandchild so lifecycle tests can verify the whole child
# tree (not just the direct Core process) is cleaned up when the parent
# launcher dies. Off by default: zero impact on every other test.
if os.environ.get("ASTR_MOCK_SPAWN_CHILD") == "1":
    import subprocess

    subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import os,pathlib,time;"
            "pathlib.Path('mock_grandchild.pid').write_text(str(os.getpid()));"
            "time.sleep(7200)",
        ],
        cwd=os.getcwd(),
    )

print(f"Mock dashboard listening on {host}:{server.server_port}", flush=True)
print("AstrBot started.", flush=True)

stop_event = threading.Event()

def _handle(signum, frame):
    print(f"Mock received signal {signum}", flush=True)
    stop_event.set()

for sig in (signal.SIGINT, signal.SIGTERM):
    try:
        signal.signal(sig, _handle)
    except (ValueError, OSError):
        pass

try:
    while not stop_event.is_set():
        stop_event.wait(0.1)
except KeyboardInterrupt:
    print("Mock received KeyboardInterrupt", flush=True)
finally:
    server.shutdown()
    server.server_close()
    print("Mock AstrBot stopped.", flush=True)
sys.exit(0)
"#;

pub fn write_config(data_dir: &Path, github_proxy: Option<&str>) {
    let proxy = github_proxy.unwrap_or("");
    let config = format!(
        r#"mainland_acceleration = false
github_proxy = "{proxy}"
startup_timeout_secs = 30
shutdown_timeout_secs = 4
log_max_bytes = 1048576
log_keep_files = 3
"#
    );
    fs::write(data_dir.join("config.toml"), config).expect("write config.toml");
}

pub fn write_mock_version(data_dir: &Path, version: &str, with_requirements: bool) {
    let versions_dir = data_dir.join("versions");
    fs::create_dir_all(&versions_dir).expect("create versions dir");
    let zip_path = versions_dir.join(format!("{version}.zip"));
    fs::write(zip_path, build_mock_version_zip(version, with_requirements))
        .expect("write version zip");
}

pub(crate) fn build_mock_version_zip(version: &str, with_requirements: bool) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();

    let top = format!("AstrBot-{}/", version.trim_start_matches('v'));
    zip.add_directory(&top, opts).expect("add top dir");
    zip.start_file(format!("{top}main.py"), opts)
        .expect("start main.py");
    zip.write_all(MOCK_MAIN_PY.as_bytes())
        .expect("write main.py");

    if with_requirements {
        zip.start_file(format!("{top}requirements.txt"), opts)
            .expect("start requirements.txt");
        zip.write_all(b"# offline E2E: no external packages\n")
            .expect("write requirements.txt");
    }

    let core_version = version.trim_start_matches('v');
    zip.start_file(format!("{top}astrbot/__init__.py"), opts)
        .expect("start __init__.py");
    zip.write_all(format!("__version__ = \"{core_version}\"\n").as_bytes())
        .expect("write __init__.py");

    zip.start_file(format!("{top}astrbot/core/desktop_runtime.py"), opts)
        .expect("start desktop_runtime.py");
    zip.write_all(b"# Supports ASTRBOT_DESKTOP_SESSION_SECRET\n")
        .expect("write desktop_runtime.py");

    let cmd_config = serde_json::json!({
        "dashboard": { "enable": true, "host": "127.0.0.1", "port": 0 }
    });
    zip.start_file(format!("{top}data/cmd_config.json"), opts)
        .expect("start cmd_config.json");
    zip.write_all(cmd_config.to_string().as_bytes())
        .expect("write cmd_config.json");

    zip.start_file(format!("{top}data/dist/index.html"), opts)
        .expect("start index.html");
    zip.write_all(b"<html>mock</html>")
        .expect("write index.html");

    zip.start_file(format!("{top}data/dist/assets/version"), opts)
        .expect("start version file");
    zip.write_all(version.as_bytes())
        .expect("write version file");

    zip.finish().expect("finish zip");
    buf.into_inner()
}

/// Stage the host Python interpreter at `components/python/py312` so
/// `create_venv` can build a real virtualenv without network access.
pub fn stage_host_python(data_dir: &Path) {
    let py_exe = find_host_python();
    let target = data_dir.join("components").join("python").join("py312");
    fs::create_dir_all(target.parent().expect("py312 parent")).expect("create python dir");

    #[cfg(windows)]
    {
        let py_home = py_exe.parent().expect("python parent dir");
        // Directory junction needs no administrator privileges and keeps the
        // interpreter next to its real stdlib/DLLs.
        let status = StdCommand::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&target)
            .arg(py_home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("mklink /J");
        assert!(status.success(), "failed to create Python junction");
    }

    #[cfg(unix)]
    {
        let bin_dir = target.join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        std::os::unix::fs::symlink(&py_exe, bin_dir.join("python3")).expect("symlink python3");
    }
}

pub fn find_host_python() -> PathBuf {
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[
            ("python", &["-c", "import sys; print(sys.executable)"]),
            ("py", &["-3", "-c", "import sys; print(sys.executable)"]),
            ("python3", &["-c", "import sys; print(sys.executable)"]),
        ]
    } else {
        &[
            ("python3", &["-c", "import sys; print(sys.executable)"]),
            ("python", &["-c", "import sys; print(sys.executable)"]),
        ]
    };

    for (bin, args) in candidates {
        if let Ok(out) = StdCommand::new(bin).args(*args).output()
            && out.status.success()
        {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let path = PathBuf::from(raw);
            if path.is_file() {
                return path.canonicalize().unwrap_or(path);
            }
        }
    }
    panic!("no host Python interpreter found for offline E2E tests");
}

pub fn find_host_tool(bin: &str) -> PathBuf {
    let locator = if cfg!(windows) { "where" } else { "which" };
    let out = StdCommand::new(locator)
        .arg(bin)
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("failed to run {locator}: {e}"));
    assert!(out.status.success(), "could not locate host tool '{bin}'");
    let raw = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .expect("locator output")
        .trim()
        .to_string();
    let path = PathBuf::from(raw);
    assert!(path.is_file(), "located {bin} is not a file: {path:?}");
    path.canonicalize().unwrap_or(path)
}

/// Stage host `uv` and `uvx` so dependency sync runs offline.
pub fn stage_host_uv(data_dir: &Path) {
    let uv_exe = find_host_tool("uv");
    let uvx_exe = find_host_tool("uvx");
    let target = data_dir.join("components").join("uv");
    fs::create_dir_all(&target).expect("create uv dir");
    let uv_name = uv_exe.file_name().expect("uv filename");
    let uvx_name = uvx_exe.file_name().expect("uvx filename");
    fs::copy(&uv_exe, target.join(uv_name)).expect("copy uv");
    fs::copy(&uvx_exe, target.join(uvx_name)).expect("copy uvx");
}

pub fn http_get_status(port: u16) -> Option<String> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    Some(buf)
}
