//! On-disk checks determining whether a core supports managed desktop sessions.

use std::fs;
use std::net::IpAddr;
use std::path::Path;

const DESKTOP_SESSION_SECRET_MARKER: &str = "ASTRBOT_DESKTOP_SESSION_SECRET";

pub fn check_desktop_session_eligibility(
    core_dir: &Path,
    host: &str,
    dashboard_enabled: bool,
) -> bool {
    dashboard_enabled
        && is_loopback_accessible_host(host)
        && core_supports_desktop_session(core_dir)
        && read_core_version(core_dir)
            .is_some_and(|version| has_compatible_webui_dist(core_dir, &version))
}

fn is_loopback_accessible_host(host: &str) -> bool {
    let trimmed = host.trim().trim_matches(|c| c == '[' || c == ']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

fn core_supports_desktop_session(core_dir: &Path) -> bool {
    let runtime_file = core_dir
        .join("astrbot")
        .join("core")
        .join("desktop_runtime.py");
    fs::read_to_string(runtime_file)
        .map(|content| content.contains(DESKTOP_SESSION_SECRET_MARKER))
        .unwrap_or(false)
}

fn read_core_version(core_dir: &Path) -> Option<String> {
    let init_py = core_dir.join("astrbot").join("__init__.py");
    if let Some(version) = read_python_string_assignment(&init_py, "__version__") {
        return Some(version);
    }

    let default_py = core_dir
        .join("astrbot")
        .join("core")
        .join("config")
        .join("default.py");
    if let Some(version) = read_python_string_assignment(&default_py, "VERSION") {
        return Some(version);
    }

    let pyproject = core_dir.join("pyproject.toml");
    read_pyproject_version(&pyproject)
}

fn read_python_string_assignment(path: &Path, var_name: &str) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(var_name) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        if let Some(value) = parse_quoted_string_prefix(rest.trim_start())
            && !value.is_empty()
        {
            return Some(value);
        }
    }
    None
}

fn read_pyproject_version(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_project = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_project = trimmed == "[project]";
            continue;
        }
        if !in_project {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix("version") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        if let Some(value) = parse_quoted_string_prefix(rest.trim_start())
            && !value.is_empty()
        {
            return Some(value);
        }
    }
    None
}

fn parse_quoted_string_prefix(raw: &str) -> Option<String> {
    let quote = raw.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let after_open = &raw[quote.len_utf8()..];
    let end = after_open.find(quote)?;
    Some(after_open[..end].trim().to_string())
}

fn has_compatible_webui_dist(core_dir: &Path, core_version: &str) -> bool {
    let candidates = [
        core_dir.join("data").join("dist"),
        core_dir.join("astrbot").join("dashboard").join("dist"),
    ];
    candidates
        .iter()
        .any(|dist_dir| is_dist_compatible(dist_dir, core_version))
}

fn is_dist_compatible(dist_dir: &Path, core_version: &str) -> bool {
    if !dist_dir.join("index.html").is_file() {
        return false;
    }
    let version_path = dist_dir.join("assets").join("version");
    let Ok(raw_version) = fs::read_to_string(version_path) else {
        return false;
    };
    versions_match(raw_version.trim(), core_version)
}

fn versions_match(a: &str, b: &str) -> bool {
    let norm_a = a.trim().trim_start_matches(['v', 'V']);
    let norm_b = b.trim().trim_start_matches(['v', 'V']);
    !norm_a.is_empty() && norm_a.eq_ignore_ascii_case(norm_b)
}
