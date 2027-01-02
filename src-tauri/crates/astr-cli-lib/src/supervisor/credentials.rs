//! Detection of AstrBot's initial default credentials from stdout.

const DEFAULT_USERNAME_LABEL: &str = "Initial username";
const DEFAULT_PASSWORD_LABEL: &str = "Initial password";
const DEFAULT_EXPECTED_USERNAME: &str = "astrbot";
const CREDENTIAL_VALUE_PREFIXES: &[&str] = &[":", "："];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultCredentials {
    pub username: String,
    pub password: String,
}

#[derive(Default)]
pub struct DefaultCredentialsDetector {
    username: Option<String>,
    password: Option<String>,
}

fn clean_credential_value(raw_value: &str) -> Option<String> {
    let mut value = raw_value.trim_start();

    for prefix in CREDENTIAL_VALUE_PREFIXES {
        if let Some(rest) = value.trim_start().strip_prefix(prefix) {
            value = rest;
            break;
        }
    }

    let token = value
        .split_whitespace()
        .next()?
        .trim_matches(|ch| matches!(ch, '"' | '\'' | '`' | ',' | '，' | '。' | ';' | '；'));

    (!token.is_empty()).then(|| token.to_string())
}

fn extract_credential_value(line: &str, label: &str) -> Option<String> {
    let label_index = line.find(label)?;
    clean_credential_value(&line[label_index + label.len()..])
}

impl DefaultCredentialsDetector {
    /// Only accept username matching the known default `astrbot` before
    /// capturing the password, preventing out-of-order false positives.
    pub fn push_line(&mut self, line: &str) -> Option<DefaultCredentials> {
        if self.username.is_none() {
            self.username = extract_credential_value(line, DEFAULT_USERNAME_LABEL)
                .filter(|username| username == DEFAULT_EXPECTED_USERNAME);
        }

        if self.username.is_some()
            && let Some(password) = extract_credential_value(line, DEFAULT_PASSWORD_LABEL)
        {
            self.password = Some(password);
        }

        if self.username.is_none() || self.password.is_none() {
            return None;
        }

        let username = self.username.take()?;
        let password = self.password.take()?;
        Some(DefaultCredentials { username, password })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn detects_ordered_default_credentials() {
        let mut det = DefaultCredentialsDetector::default();
        assert!(det.push_line("Initial password: early-pass").is_none());
        assert!(det.push_line("Initial username: someone-else").is_none());
        let mut det = DefaultCredentialsDetector::default();
        assert!(det.push_line("[INFO] Initial username: astrbot").is_none());
        let creds = det
            .push_line("[INFO] Initial password: `s3cret`,")
            .expect("credentials");
        assert_eq!(creds.username, "astrbot");
        assert_eq!(creds.password, "s3cret");
    }
}
