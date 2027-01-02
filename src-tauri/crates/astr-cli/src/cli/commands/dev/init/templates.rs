//! Built into the binary. Only validated identifiers are substituted in Python.
use astr_cli_lib::error::{AppError, Result};

use super::{Preset, Project};

macro_rules! template {
    ($file:literal) => {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/templates/plugin/",
            $file
        ))
    };
}

pub(super) type Files = [(&'static str, String); 5];

// JSON strings are valid YAML double-quoted scalars. Preserve Unicode line
// separators rather than letting a YAML 1.1 reader fold them into spaces.
fn yaml_string(value: &str) -> Result<String> {
    if value.trim().is_empty()
        || value
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(AppError::config(
            "Author and description must be non-empty text",
        ));
    }
    Ok(serde_json::to_string(value)?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029"))
}

pub(super) fn render(project: &Project, preset: Preset, author: &str, desc: &str) -> Result<Files> {
    let class = &project.class;
    let command = project.slug.replace('-', "_");
    let (main, example) = match preset {
        Preset::Command => (
            format!(
                template!("command.py.tmpl"),
                class_name = class,
                command = command
            ),
            format!("Send `/{command}` to greet the sender."),
        ),
        Preset::Tool => (
            format!(template!("tool.py.tmpl"), class_name = class),
            concat!(
                "Ask the agent to roll two six-sided dice. The tool call\n",
                "`roll_dice(count=2, sides=6)` returns each roll and their total.\n",
                "With no arguments, it rolls one six-sided die."
            )
            .to_owned(),
        ),
        Preset::Hook => (
            format!(template!("hook.py.tmpl"), class_name = class),
            "Start an LLM conversation and check the plugin log for the model name.".to_owned(),
        ),
        Preset::Minimal => (
            format!(template!("minimal.py.tmpl"), class_name = class),
            "Add a handler to the plugin class in `main.py`.".to_owned(),
        ),
    };
    let capabilities = match preset.required_capability() {
        Some(id) => format!("\n  required:\n    - id: {id}"),
        None => " {}".to_owned(),
    };
    let metadata = format!(
        template!("metadata.yaml.tmpl"),
        name = project.name,
        desc = yaml_string(desc)?,
        author = yaml_string(author)?,
        class_name = class,
        capabilities = capabilities,
    );
    let pyproject = format!(
        template!("pyproject.toml.tmpl"),
        project = project.package,
        sdk = astr_cli_lib::dev::SDK,
        desc = toml::Value::String(desc.into()),
        author = toml::Value::String(author.into()),
    );
    let readme = format!(
        template!("README.md.tmpl"),
        project = project.package,
        example = example,
    );
    Ok([
        ("main.py", main),
        ("metadata.yaml", metadata),
        ("pyproject.toml", pyproject),
        ("README.md", readme),
        (".gitignore", template!("gitignore.tmpl").into()),
    ])
}
