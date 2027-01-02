//! Local HTTP server standing in for GitHub through `github_proxy`.

use std::fs;
use std::io::{Read as _, Write as _};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::{TEST_VERSION, build_mock_version_zip, find_host_python, find_host_tool};

fn build_python_archive() -> Vec<u8> {
    let py_exe = find_host_python();
    let mut buf = Vec::new();
    {
        let encoder = flate2::write::GzEncoder::new(&mut buf, flate2::Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        tar.follow_symlinks(true);
        #[cfg(windows)]
        {
            let py_home = py_exe.parent().expect("python home");
            tar.append_dir_all("python", py_home)
                .expect("append python home");
        }
        #[cfg(unix)]
        {
            tar.append_path_with_name(&py_exe, "python/bin/python3")
                .expect("append python binary");
        }
        let encoder = tar.into_inner().expect("finish tar");
        encoder.finish().expect("finish gzip");
    }
    buf
}

fn build_uv_archive(archive_name: &str) -> Vec<u8> {
    let uv_exe = find_host_tool("uv");
    let uvx_exe = find_host_tool("uvx");

    if archive_name.ends_with(".tar.gz") {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        tar.append_path_with_name(&uv_exe, "uv-dist/uv")
            .expect("append uv");
        tar.append_path_with_name(&uvx_exe, "uv-dist/uvx")
            .expect("append uvx");
        return tar
            .into_inner()
            .expect("finish uv tar")
            .finish()
            .expect("finish uv gzip");
    }

    let uv_name = uv_exe.file_name().expect("uv name").to_string_lossy();
    let uvx_name = uvx_exe.file_name().expect("uvx name").to_string_lossy();

    let mut buf = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut buf);
        let mut zip = zip::ZipWriter::new(cursor);
        let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let top = "uv-dist/";
        zip.add_directory(top, opts).expect("add uv top dir");
        zip.start_file(format!("{top}{uv_name}"), opts)
            .expect("start uv");
        zip.write_all(&fs::read(&uv_exe).expect("read uv"))
            .expect("write uv");
        zip.start_file(format!("{top}{uvx_name}"), opts)
            .expect("start uvx");
        zip.write_all(&fs::read(&uvx_exe).expect("read uvx"))
            .expect("write uvx");
        zip.finish().expect("finish uv zip");
    }
    buf
}

type SharedArchives = (Arc<Vec<u8>>, Arc<Vec<u8>>);

fn shared_mock_archives(uv_asset_name: &str) -> SharedArchives {
    static ARCHIVES: std::sync::OnceLock<SharedArchives> = std::sync::OnceLock::new();
    ARCHIVES
        .get_or_init(|| {
            (
                Arc::new(build_python_archive()),
                Arc::new(build_uv_archive(uv_asset_name)),
            )
        })
        .clone()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Local HTTP server standing in for GitHub through `github_proxy`.
pub struct MockReleaseServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    core_zip_downloads: Arc<AtomicUsize>,
    corrupt_next_core_zip: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MockReleaseServer {
    pub fn start() -> Self {
        let arch = astr_cli_lib::platform::get_python_arch_target().expect("python arch target");
        let py_asset_name = format!("cpython-3.12.8+20241206-{arch}-install_only_stripped.tar.gz");
        let uv_asset_name = astr_cli_lib::platform::get_uv_archive_name().expect("uv archive name");

        let (python_tar_gz, uv_archive) = shared_mock_archives(uv_asset_name);
        let core_zip = build_mock_version_zip(TEST_VERSION, false);
        let py_sha256 = sha256_hex(&python_tar_gz);
        let uv_sha256 = sha256_hex(&uv_archive);
        let uv_content_type = if uv_asset_name.ends_with(".zip") {
            "application/zip"
        } else {
            "application/gzip"
        };

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().expect("local addr").port();
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let base_url = format!("http://127.0.0.1:{port}");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let core_zip_downloads = Arc::new(AtomicUsize::new(0));
        let corrupt_next_core_zip = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let raw_py_url = "https://github.com/astral-sh/python-build-standalone/releases/download/20241206/python.tar.gz";
        let py_download_path = format!("/{raw_py_url}");
        let releases_json = serde_json::json!([
            {
                "tag_name": "20241206",
                "name": "20241206",
                "prerelease": false,
                "assets": [
                    {
                        "name": py_asset_name,
                        "browser_download_url": raw_py_url,
                        "size": python_tar_gz.len(),
                        "digest": format!("sha256:{py_sha256}"),
                    }
                ]
            }
        ])
        .to_string()
        .into_bytes();

        let raw_uv_url =
            format!("https://github.com/astral-sh/uv/releases/latest/download/{uv_asset_name}");
        let uv_release_json = serde_json::json!({
            "tag_name": "0.12.23",
            "name": "0.12.23",
            "prerelease": false,
            "assets": [
                {
                    "name": uv_asset_name,
                    "browser_download_url": raw_uv_url,
                    "size": uv_archive.len(),
                    "digest": format!("sha256:{uv_sha256}"),
                }
            ]
        })
        .to_string()
        .into_bytes();

        let astrbot_release = serde_json::json!({
            "tag_name": TEST_VERSION,
            "name": TEST_VERSION,
            "published_at": "2026-12-01T00:00:00Z",
            "prerelease": false,
            "html_url": format!("https://github.com/AstrBotDevs/AstrBot/tree/{TEST_VERSION}"),
            "assets": [],
            "body": null,
        });
        let astrbot_releases_json = serde_json::json!([astrbot_release])
            .to_string()
            .into_bytes();
        let astrbot_tag_json = astrbot_release.to_string().into_bytes();

        let reqs_bg = Arc::clone(&requests);
        let downloads_bg = Arc::clone(&core_zip_downloads);
        let corrupt_bg = Arc::clone(&corrupt_next_core_zip);
        let stop_bg = Arc::clone(&stop);
        let uv_path = format!("/{raw_uv_url}");
        let core_zip_path =
            format!("/https://github.com/AstrBotDevs/AstrBot/archive/{TEST_VERSION}.zip");
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(conn) => conn,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                // Accepted sockets from a nonblocking listener must be switched
                // back to blocking mode before setting read/write timeouts.
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
                let path = read_request_path(&mut stream);
                if path.is_empty() {
                    continue;
                }
                reqs_bg.lock().expect("requests lock").push(path.clone());

                let (status, content_type, body): (&str, &str, &[u8]) = if path.starts_with(
                    "/https://api.github.com/repos/astral-sh/python-build-standalone/releases",
                ) {
                    ("200 OK", "application/json", &releases_json)
                } else if path == py_download_path {
                    ("200 OK", "application/gzip", &python_tar_gz)
                } else if path == "/https://api.github.com/repos/astral-sh/uv/releases/latest" {
                    ("200 OK", "application/json", &uv_release_json)
                } else if path == uv_path {
                    ("200 OK", uv_content_type, &uv_archive)
                } else if path
                    .starts_with("/https://api.github.com/repos/AstrBotDevs/AstrBot/releases/tags/")
                {
                    ("200 OK", "application/json", &astrbot_tag_json)
                } else if path
                    .starts_with("/https://api.github.com/repos/AstrBotDevs/AstrBot/releases")
                {
                    ("200 OK", "application/json", &astrbot_releases_json)
                } else if path == core_zip_path {
                    downloads_bg.fetch_add(1, Ordering::SeqCst);
                    if corrupt_bg.swap(false, Ordering::SeqCst) {
                        ("200 OK", "application/zip", b"truncated-corrupt-zip")
                    } else {
                        ("200 OK", "application/zip", &core_zip)
                    }
                } else {
                    ("404 Not Found", "text/plain", b"not found")
                };

                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });

        Self {
            base_url,
            requests,
            core_zip_downloads,
            corrupt_next_core_zip,
            stop,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn requested_paths(&self) -> Vec<String> {
        self.requests.lock().expect("requests lock").clone()
    }

    pub fn core_zip_download_count(&self) -> usize {
        self.core_zip_downloads.load(Ordering::SeqCst)
    }

    pub fn corrupt_next_core_zip(&self) {
        self.corrupt_next_core_zip.store(true, Ordering::SeqCst);
    }
}

impl Drop for MockReleaseServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request_path(stream: &mut std::net::TcpStream) -> String {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16384 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && buf.is_empty() => continue,
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&buf)
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_string()
}
