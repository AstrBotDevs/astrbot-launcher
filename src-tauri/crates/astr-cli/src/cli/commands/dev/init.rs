//! Create a standalone SDK plugin from built-in templates, without network access.
mod templates;
#[cfg(test)]
mod tests;

use std::fs;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Component, Path, PathBuf};

use astr_cli_lib::error::{AppError, Result};
use clap::ValueEnum;
use serde::Serialize;

use crate::cli::context::CliContext;
use crate::cli::output::{emit_ok, is_json};

#[derive(Debug, clap::Args)]
pub struct InitArgs {
    /// Short name (nailong → astrbot-plugin-nailong), explicit path, or "." for the empty current directory.
    directory: Option<PathBuf>,
    /// Plugin author.
    #[arg(long)]
    author: Option<String>,
    /// Short description for metadata.yaml and pyproject.toml.
    #[arg(long)]
    desc: Option<String>,
    /// Starter code to generate (default: command).
    #[arg(long, value_enum)]
    preset: Option<Preset>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Preset {
    Command,
    Tool,
    Hook,
    Minimal,
}

impl Preset {
    fn required_capability(self) -> Option<&'static str> {
        match self {
            Self::Tool => Some("llm.tool.register"),
            Self::Hook => Some("llm.observe"),
            Self::Command | Self::Minimal => None,
        }
    }
}

struct Project {
    directory: PathBuf,
    slug: String,
    package: String,
    name: String,
    class: String,
}

impl Project {
    fn resolve(cwd: &Path, input: &Path) -> Result<Self> {
        if input.components().any(|part| part == Component::ParentDir) {
            return Err(AppError::config("Plugin directory must not contain '..'"));
        }
        let current = input == Path::new(".");
        let leaf = if current { cwd } else { input };
        let raw = leaf
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| AppError::config("Expected a plugin name or '.'"))?;
        let normalized = raw.to_ascii_lowercase().replace('_', "-");
        let slug = normalized
            .strip_prefix("astrbot-plugin-")
            .unwrap_or(&normalized);
        if !slug.starts_with(|c: char| c.is_ascii_alphabetic())
            || slug
                .split('-')
                .any(|word| word.is_empty() || !word.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(AppError::config(
                "Plugin name must start with a letter and contain ASCII letters, digits, hyphens or underscores between words",
            ));
        }

        let package = format!("astrbot-plugin-{slug}");
        let name = package.replace('-', "_");
        let mut class = String::new();
        for word in slug.split('-') {
            let (first, rest) = word.split_at(1);
            class.push_str(&first.to_ascii_uppercase());
            class.push_str(rest);
        }
        class.push_str("Plugin");
        let directory = if current {
            cwd.to_owned()
        } else if input
            .parent()
            .is_some_and(|path| !path.as_os_str().is_empty())
        {
            // Strip trailing separators so symlink_metadata checks the link itself.
            cwd.join(input).with_file_name(raw)
        } else {
            cwd.join(&package)
        };
        Ok(Self {
            directory,
            slug: slug.into(),
            package,
            name,
            class,
        })
    }
}

fn prompt(label: &str) -> Result<String> {
    eprint!("{label} ");
    io::stderr().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err(AppError::other("Operation cancelled"));
    }
    Ok(line.trim().to_owned())
}

fn choose_preset(value: &str) -> Result<Preset> {
    match value {
        "" | "1" => Ok(Preset::Command),
        "2" => Ok(Preset::Tool),
        "3" => Ok(Preset::Hook),
        "4" => Ok(Preset::Minimal),
        _ => Preset::from_str(value, true)
            .map_err(|_| AppError::config("Choose command, tool, hook, or minimal")),
    }
}

// Check once before asking questions, and again before publishing the project.
fn empty_target(directory: &Path) -> Result<bool> {
    match fs::symlink_metadata(directory) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
        Ok(meta) if !meta.is_dir() => Err(AppError::config(format!(
            "Expected a directory, found a file or symlink at {}",
            directory.display()
        ))),
        Ok(_) if fs::read_dir(directory)?.next().is_some() => Err(AppError::config(format!(
            "Directory is not empty: {}",
            directory.display()
        ))),
        Ok(_) => Ok(true),
    }
}

fn publish(directory: &Path, files: &templates::Files) -> Result<()> {
    if !empty_target(directory)? {
        let parent = directory
            .parent()
            .ok_or_else(|| AppError::config("Missing parent directory"))?;
        fs::create_dir_all(parent)?;
        let staged = tempfile::tempdir_in(parent)?;
        for (name, contents) in files {
            fs::write(staged.path().join(name), contents)?;
        }
        fs::rename(staged.path(), directory)?;
        // The temporary path no longer belongs to this process.
        let _ = staged.keep();
        return Ok(());
    }

    // An existing empty directory might be the caller's cwd. Preserve its
    // identity and clean up only the files created by this invocation.
    let mut created = Vec::new();
    for (name, contents) in files {
        let path = directory.join(name);
        let write = fs::File::create_new(&path).and_then(|mut file| {
            created.push(path);
            file.write_all(contents.as_bytes())
        });
        if let Err(err) = write {
            for path in created {
                let _ = fs::remove_file(path);
            }
            return Err(err.into());
        }
    }
    Ok(())
}

pub fn init(ctx: &CliContext, args: InitArgs) -> Result<i32> {
    let interactive =
        !ctx.assume_yes && !is_json(ctx) && io::stdin().is_terminal() && io::stderr().is_terminal();
    let directory = match args.directory {
        Some(path) => path,
        None if interactive => PathBuf::from(prompt("Plugin name or directory:")?),
        None => {
            return Err(AppError::config(
                "Specify a plugin name or '.' in non-interactive mode",
            ));
        }
    };
    let project = Project::resolve(&std::env::current_dir()?, &directory)?;
    empty_target(&project.directory)?;
    let author = match args.author {
        Some(value) => value,
        None if interactive => prompt("Author:")?,
        None => return Err(AppError::config("Specify --author in non-interactive mode")),
    };
    let default_desc = format!("An AstrBot plugin for {}", project.slug);
    let desc = match args.desc {
        Some(value) => value,
        None if interactive => {
            let value = prompt(&format!("Description [{default_desc}]:"))?;
            if value.is_empty() {
                default_desc
            } else {
                value
            }
        }
        None => default_desc,
    };
    let preset = match args.preset {
        Some(preset) => preset,
        None if interactive => choose_preset(&prompt(
            "Starter code
  1. Command — greet a user
  2. Tool — roll dice and add up the results
  3. Hook — observe LLM requests
  4. Minimal — empty plugin class
Choose a preset [1]:",
        )?)?,
        None => Preset::Command,
    };

    let files = templates::render(&project, preset, &author, &desc)?;
    let filenames = files.each_ref().map(|(name, _)| *name);
    if interactive {
        eprintln!(
            "\nDirectory: {}
Plugin: {}
Entrypoint: main:{}
Author: {author}
Description: {desc}
Preset: {preset:?}
Required capability: {}
Files: {}",
            project.directory.display(),
            project.name,
            project.class,
            preset.required_capability().unwrap_or("none"),
            filenames.join(", ")
        );
        ctx.require_interactive_confirmation("Create this plugin?")?;
    }
    publish(&project.directory, &files)?;
    if is_json(ctx) {
        emit_ok(
            ctx,
            "dev_init",
            serde_json::json!({
                "directory": project.directory,
                "name": project.name,
                "entrypoint": format!("main:{}", project.class),
                "preset": preset,
                "files": filenames,
            }),
        )?;
    } else if !ctx.quiet {
        println!(
            "Created {} in {}\nFrom that directory, run:\n  astr dev plugin check\n  astr dev plugin run\n  astr dev plugin pack --dry-run",
            project.name,
            project.directory.display()
        );
        match preset {
            Preset::Command => println!(
                "After Core registration, send /{} in WebChat.",
                project.slug.replace('-', "_")
            ),
            Preset::Tool => println!("Ask the agent to roll two six-sided dice with roll_dice."),
            Preset::Hook => println!("Start a model conversation to trigger the LLM request hook."),
            Preset::Minimal => println!("Add your first handler in main.py."),
        }
    }
    Ok(0)
}
