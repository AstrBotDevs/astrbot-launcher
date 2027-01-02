use std::fs;
use std::path::Path;

use super::{Preset, Project, choose_preset, publish, templates};

#[test]
fn short_names_are_normalized_once_and_explicit_paths_preserved()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let cwd = temp.path().join("astrbot-plugin-parent");
    for input in [
        "nailong",
        "astrbot-plugin-nailong",
        "astrbot_plugin_nailong",
    ] {
        let project = Project::resolve(&cwd, Path::new(input))?;
        assert_eq!(project.directory, cwd.join("astrbot-plugin-nailong"));
        assert_eq!(project.name, "astrbot_plugin_nailong");
        assert_eq!(project.class, "NailongPlugin");
    }
    let explicit = Project::resolve(&cwd, Path::new("./my_bot"))?;
    assert_eq!(explicit.directory, cwd.join("my_bot"));
    assert_eq!(explicit.class, "MyBotPlugin");
    let absolute = temp.path().join("sample");
    assert_eq!(Project::resolve(&cwd, &absolute)?.directory, absolute);
    let current = Project::resolve(&cwd, Path::new("."))?;
    assert_eq!(current.directory, cwd);
    assert_eq!(current.class, "ParentPlugin");
    Ok(())
}

#[test]
fn traversal_and_invalid_python_class_names_are_rejected() {
    for input in [
        "",
        "../escape",
        "sub/../bad",
        "a.b",
        "a b",
        "9lives",
        "astrbot-plugin-",
        "-oops",
        "bad--slug",
        "evil\nclass",
    ] {
        assert!(
            Project::resolve(Path::new("cwd"), Path::new(input)).is_err(),
            "{input:?}"
        );
    }
}

#[test]
fn preset_choice_accepts_numbers_and_names() -> astr_cli_lib::error::Result<()> {
    assert_eq!(choose_preset("")?, Preset::Command);
    assert_eq!(choose_preset("2")?, Preset::Tool);
    assert_eq!(choose_preset("hook")?, Preset::Hook);
    assert_eq!(choose_preset("4")?, Preset::Minimal);
    assert!(choose_preset("5").is_err());
    Ok(())
}

#[test]
fn metadata_and_toml_preserve_user_strings() -> Result<(), Box<dyn std::error::Error>> {
    let project = Project::resolve(Path::new("cwd"), Path::new("nailong"))?;
    let author = "小明: \"quoted\" # {desc}";
    let desc = "first\\second\ncapabilities: []\n{{author}} 'yes'\u{2028}ok";
    let files = templates::render(&project, Preset::Command, author, desc)?;
    for (key, text) in [("author", author), ("desc", desc)] {
        let quoted = files[1]
            .1
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}: ")))
            .ok_or("missing YAML field")?;
        assert_eq!(serde_json::from_str::<String>(quoted)?, text);
    }
    let parsed: toml::Table = toml::from_str(&files[2].1)?;
    assert_eq!(parsed["project"]["description"].as_str(), Some(desc));
    assert_eq!(
        parsed["project"]["authors"][0]["name"].as_str(),
        Some(author)
    );
    assert!(!files[0].1.contains(author));
    assert!(templates::render(&project, Preset::Minimal, " ", desc).is_err());
    Ok(())
}

#[test]
fn presets_request_only_their_required_capabilities() -> astr_cli_lib::error::Result<()> {
    let project = Project::resolve(Path::new("cwd"), Path::new("nailong"))?;
    for (preset, sample, capability) in [
        (
            Preset::Command,
            "@on.command(\"nailong\")",
            "capabilities: {}",
        ),
        (
            Preset::Tool,
            "@on.tool(name=\"roll_dice\"",
            "- id: llm.tool.register",
        ),
        (Preset::Hook, "@hooks.llm_request()", "- id: llm.observe"),
        (
            Preset::Minimal,
            "class NailongPlugin(Star)",
            "capabilities: {}",
        ),
    ] {
        let files = templates::render(&project, preset, "Someone", "Test")?;
        assert!(files[0].1.contains(sample));
        assert!(files[1].1.contains("entrypoint: main:NailongPlugin"));
        assert!(files[1].1.contains(capability));
        assert_eq!(
            files[1].1.matches("- id:").count(),
            usize::from(matches!(preset, Preset::Tool | Preset::Hook))
        );
    }
    Ok(())
}

#[test]
fn publishing_preserves_nonempty_dirs_and_rolls_back_partial_writes()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let project = Project::resolve(temp.path(), Path::new("nailong"))?;
    let mut files = templates::render(&project, Preset::Minimal, "Someone", "Test")?;
    let target = &project.directory;
    publish(target, &files)?;
    fs::write(target.join("main.py"), "user content")?;
    assert!(publish(target, &files).is_err());
    assert_eq!(fs::read_to_string(target.join("main.py"))?, "user content");
    let existing = temp.path().join("existing");
    fs::create_dir(&existing)?;
    files[1].0 = "missing/dir/file";
    assert!(publish(&existing, &files).is_err());
    assert!(fs::read_dir(&existing)?.next().is_none());
    let missing = temp.path().join("missing");
    assert!(publish(&missing, &files).is_err());
    assert!(!missing.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlink_target_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let link = temp.path().join("link");
    let empty = temp.path().join("empty");
    fs::create_dir(&empty)?;
    std::os::unix::fs::symlink(&empty, &link)?;
    let project = Project::resolve(temp.path(), Path::new("./link/"))?;
    assert!(super::empty_target(&project.directory).is_err());
    Ok(())
}
