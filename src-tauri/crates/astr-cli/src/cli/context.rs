//! CLI execution context: wraps the library [`AppContext`] with output format,
//! confirmation policy, and terminal/NDJSON progress sinks.

use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::Arc;

use astr_cli_lib::context::AppContext;
use astr_cli_lib::error::{AppError, Result};
use astr_cli_lib::progress::{EventSink, NullSink};

use super::json_stream::JsonStreamSink;
use super::progress::CliProgressSink;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Human,
    Json,
    JsonStream,
}

pub struct CliContext {
    pub app: AppContext,
    pub format: OutputFormat,
    pub assume_yes: bool,
    pub quiet: bool,
}

impl CliContext {
    pub fn new(
        data_dir: Option<&Path>,
        format: OutputFormat,
        assume_yes: bool,
        quiet: bool,
    ) -> Result<Self> {
        // `--json` and `-q` suppress progress output entirely; human mode
        // renders a progress bar on stderr, `--json-stream` emits NDJSON frames.
        let sink: Arc<dyn EventSink> = if quiet || format == OutputFormat::Json {
            Arc::new(NullSink)
        } else if format == OutputFormat::JsonStream {
            Arc::new(JsonStreamSink::new())
        } else {
            Arc::new(CliProgressSink::new())
        };
        let app = AppContext::new(data_dir, sink)?;
        Ok(Self {
            app,
            format,
            assume_yes,
            quiet,
        })
    }

    pub fn require_interactive_confirmation(&self, prompt: &str) -> Result<()> {
        if self.assume_yes {
            return Ok(());
        }
        use std::io::{IsTerminal as _, Write as _};
        if !std::io::stdin().is_terminal() {
            return Err(AppError::other(format!(
                "Confirmation required in non-interactive mode: {prompt} (pass --yes to confirm)"
            )));
        }
        eprint!("{prompt} [y/N] ");
        std::io::stderr()
            .flush()
            .map_err(|e| AppError::io(e.to_string()))?;
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| AppError::io(e.to_string()))?;
        if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            Ok(())
        } else {
            Err(AppError::other("Operation cancelled"))
        }
    }
}

impl Deref for CliContext {
    type Target = AppContext;

    fn deref(&self) -> &Self::Target {
        &self.app
    }
}

impl DerefMut for CliContext {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.app
    }
}
