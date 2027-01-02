use super::exchange::fetch_desktop_session_with_config;
use super::*;
use std::fs;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

fn make_temp_core(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("astr-cli-test-{name}-{}", uuid::Uuid::new_v4()));
    let _ = fs::remove_dir_all(&dir);
    assert!(fs::create_dir_all(&dir).is_ok());
    dir
}

fn seed_valid_core(dir: &Path, core_version: &str, webui_version: &str) {
    let runtime_dir = dir.join("astrbot").join("core");
    fs::create_dir_all(&runtime_dir).unwrap_or_default();
    fs::write(
        dir.join("astrbot").join("__init__.py"),
        format!("__version__ = \"{core_version}\"\n"),
    )
    .unwrap_or_default();
    fs::write(
        runtime_dir.join("desktop_runtime.py"),
        "DESKTOP_SESSION_SECRET_ENV = \"ASTRBOT_DESKTOP_SESSION_SECRET\"\n",
    )
    .unwrap_or_default();

    let assets_dir = dir.join("data").join("dist").join("assets");
    fs::create_dir_all(&assets_dir).unwrap_or_default();
    fs::write(
        dir.join("data").join("dist").join("index.html"),
        "<html></html>",
    )
    .unwrap_or_default();
    fs::write(assets_dir.join("version"), format!("v{webui_version}\n")).unwrap_or_default();
}

#[test]
fn eligible_when_core_supports_desktop_session_and_webui_matches() {
    let dir = make_temp_core("eligible");
    seed_valid_core(&dir, "4.29.4", "4.29.4");

    assert!(check_desktop_session_eligibility(&dir, "127.0.0.1", true));
    assert!(check_desktop_session_eligibility(&dir, "0.0.0.0", true));
    assert!(check_desktop_session_eligibility(&dir, "::1", true));
    assert!(check_desktop_session_eligibility(&dir, "::", true));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn falls_back_when_webui_version_mismatches_core() {
    let dir = make_temp_core("mismatch");
    seed_valid_core(&dir, "4.30.0", "4.29.4");

    assert!(!check_desktop_session_eligibility(&dir, "127.0.0.1", true));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn falls_back_when_core_lacks_desktop_session_support() {
    let dir = make_temp_core("old-core");
    seed_valid_core(&dir, "4.10.0", "4.10.0");
    let _ = fs::remove_file(dir.join("astrbot").join("core").join("desktop_runtime.py"));

    assert!(!check_desktop_session_eligibility(&dir, "127.0.0.1", true));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn falls_back_for_non_loopback_custom_host_or_disabled_dashboard() {
    let dir = make_temp_core("custom-host");
    seed_valid_core(&dir, "4.29.4", "4.29.4");

    assert!(!check_desktop_session_eligibility(
        &dir,
        "192.168.1.50",
        true
    ));
    assert!(!check_desktop_session_eligibility(&dir, "127.0.0.1", false));

    let _ = fs::remove_dir_all(&dir);
}

fn drain_http_request(stream: &mut std::net::TcpStream) -> std::io::Result<()> {
    // Closing with an unread POST body can reset the connection on Windows.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    let mut reader = BufReader::new(stream);
    let mut length = None;
    for line in reader.by_ref().lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length.ok_or_else(|| std::io::Error::other("missing POST length"))?;
    reader.read_exact(&mut vec![0; length])
}

// Keep accepting until the client returns so an unwanted retry is observable.
// A missing request must fail the assertion instead of blocking server.join().
async fn exchange_after_error(
    status: &'static str,
) -> std::io::Result<(Option<(String, String)>, usize)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let server = thread::spawn(move || -> std::io::Result<usize> {
        let mut hits = 0;
        while matches!(stop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(e) => return Err(e),
            };
            hits += 1;
            drain_http_request(&mut stream)?;
            if hits == 1 {
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )?;
            } else {
                let body = r#"{"status":"ok","data":{"token":"tok-123","username":"astrbot"}}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )?;
            }
        }
        Ok(hits)
    });

    let result = fetch_desktop_session_with_config(
        port,
        "secret-value",
        &["127.0.0.1"],
        Duration::from_secs(2),
        Duration::from_millis(500),
        Duration::from_millis(20),
    )
    .await;
    drop(stop_tx);
    let hits = server
        .join()
        .map_err(|_| std::io::Error::other("mock server panicked"))??;
    Ok((result, hits))
}

#[tokio::test]
async fn retries_transient_server_errors_and_succeeds() -> std::io::Result<()> {
    let (result, hits) = exchange_after_error("503 Service Unavailable").await?;
    assert_eq!(result, Some(("tok-123".to_string(), "astrbot".to_string())));
    assert_eq!(hits, 2);
    Ok(())
}

#[tokio::test]
async fn fails_fast_on_non_transient_client_errors() -> std::io::Result<()> {
    let (result, hits) = exchange_after_error("404 Not Found").await?;
    assert_eq!(result, None);
    assert_eq!(hits, 1);
    Ok(())
}

#[tokio::test]
async fn bounds_total_fetch_time_when_server_stalls() -> std::io::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let (stop_tx, stop_rx) = mpsc::channel::<()>();

    let server = thread::spawn(move || {
        let mut held_streams = Vec::new();
        while matches!(stop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            match listener.accept() {
                Ok((stream, _)) => held_streams.push(stream),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        held_streams.len()
    });

    let started = Instant::now();
    let result = fetch_desktop_session_with_config(
        port,
        "secret-value",
        &["127.0.0.1"],
        Duration::from_millis(350),
        Duration::from_millis(150),
        Duration::from_millis(30),
    )
    .await;
    let elapsed = started.elapsed();

    let _ = stop_tx.send(());
    let accepted = server.join().unwrap_or(0);
    assert_eq!(result, None);
    assert!(accepted >= 1);
    assert!(elapsed < Duration::from_secs(2));
    Ok(())
}
