//! Installs the skill, the instructions for coding agents. The only code in scia that writes files.
//!
//! Where the clients look and what they need, read on 2026-12-24:
//! - Claude Code (<https://code.claude.com/docs/en/skills>): `.claude/skills/<name>/SKILL.md` in the project and
//!   `~/.claude/skills/<name>/SKILL.md` for the user, where `CLAUDE_CONFIG_DIR` replaces `~/.claude`
//!   (<https://code.claude.com/docs/en/env-vars>). `description` is recommended and cut at 1536 characters.
//! - OpenCode (<https://opencode.ai/docs/skills/>): `.opencode/skills/<name>/SKILL.md` and
//!   `~/.config/opencode/skills/<name>/SKILL.md`. Without a `description` the model is not told of the skill. That
//!   `XDG_CONFIG_HOME` replaces `~/.config` is in its source only (`packages/util/src/global-roots.ts`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::{text_of, workspace_root};
use crate::cli::{Client, GlobalOptions};
use crate::output::{Exit, Failure, Meta};
use crate::text::digest;

const FILES: [(&str, &str); 3] = [
    ("SKILL.md", include_str!("../skills/scia/SKILL.md")),
    ("QUERYING.md", include_str!("../skills/scia/QUERYING.md")),
    ("EDITING.md", include_str!("../skills/scia/EDITING.md")),
];

/// For the file an agent always has in its context: with it, ordinary work needs no skill to be loaded.
const INSTRUCTIONS: &str = include_str!("../skills/instructions.md");

/// What scia installed, so that it overwrites nothing else.
const MANIFEST: &str = ".scia-skill.json";

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: String,
    /// The digest of each file as it was installed.
    files: BTreeMap<String, String>,
}

pub fn install(
    options: &GlobalOptions,
    client: Client,
    user: bool,
    force: bool,
    workspace: &mut Option<String>,
) -> Result<(Value, Meta), Failure> {
    let directory = if user {
        user_directory(client)?
    } else {
        let root = workspace_root(options)?;
        *workspace = Some(text_of(&root)?.to_owned());
        let directory = root
            .join(match client {
                Client::Claude => ".claude",
                Client::Opencode => ".opencode",
            })
            .join("skills/scia");
        stay_inside(&root, &directory)?;
        directory
    };
    text_of(&directory)?;

    let planned = plan(&directory, force)?;
    fs::create_dir_all(&directory).map_err(|error| io_failure("make", &directory, &error))?;
    let mut files = Vec::new();
    for (name, text, changes) in planned {
        if changes {
            write(&directory, name, text)?;
        }
        let action = if changes { "written" } else { "unchanged" };
        files.push(json!({"file": name, "action": action}));
    }
    // Last: after an interruption the old one still vouches for the files that were not reached.
    write_manifest(&directory)?;

    let (target, always_read) = match client {
        Client::Claude => ("claude", "CLAUDE.md"),
        Client::Opencode => ("opencode", "AGENTS.md"),
    };
    let result = json!({
        "target": target,
        "directory": directory,
        "files": files,
        "next": format!("add `instructions` to {always_read}: an agent has them without loading the skill first"),
        "instructions": INSTRUCTIONS,
    });
    Ok((result, Meta::without_server()))
}

fn user_directory(client: Client) -> Result<PathBuf, Failure> {
    let variable = match client {
        Client::Claude => "CLAUDE_CONFIG_DIR",
        Client::Opencode => "XDG_CONFIG_HOME",
    };
    let set = std::env::var_os(variable).filter(|value| !value.is_empty());
    let base = match (set, client) {
        (Some(base), _) => PathBuf::from(base),
        (None, Client::Claude) => home()?.join(".claude"),
        (None, Client::Opencode) => home()?.join(".config"),
    };
    if !base.is_absolute() {
        let message = format!("{variable} is not an absolute path");
        return Err(Failure::new("invalid_input", Exit::Input, message));
    }
    Ok(match client {
        Client::Claude => base.join("skills/scia"),
        Client::Opencode => base.join("opencode/skills/scia"),
    })
}

fn home() -> Result<PathBuf, Failure> {
    std::env::home_dir()
        .filter(|home| home.is_absolute())
        .ok_or_else(|| {
            let message = "the home directory is not known; set HOME";
            Failure::new("invalid_input", Exit::Input, message)
        })
}

/// Refuses a symlink on the way to the files, or in their place, that leads out of the project.
fn stay_inside(root: &Path, directory: &Path) -> Result<(), Failure> {
    let on_the_way = directory.ancestors().take_while(|path| *path != root);
    let files = FILES.iter().map(|(name, _)| *name).chain([MANIFEST]);
    let below = files.map(|name| directory.join(name));
    for path in on_the_way.map(Path::to_owned).chain(below) {
        let link = path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_symlink());
        let inside = path
            .canonicalize()
            .is_ok_and(|target| target.starts_with(root));
        if link && !inside {
            let message = format!("{} is a symlink out of the workspace", path.display());
            return Err(Failure::new("outside_workspace", Exit::Conflict, message));
        }
    }
    Ok(())
}

/// Each file with whether it has to be written. Refuses, before anything is written, to overwrite what scia did not
/// install.
fn plan(directory: &Path, force: bool) -> Result<Vec<(&'static str, &'static str, bool)>, Failure> {
    let manifest = on_disk(&directory.join(MANIFEST))?;
    let installed = manifest
        .as_ref()
        .map(|bytes| serde_json::from_slice::<Manifest>(bytes));
    let mut modified = Vec::new();
    if matches!(installed, Some(Err(_))) {
        modified.push(MANIFEST);
    }
    let installed = installed.and_then(Result::ok);
    let mut planned = Vec::new();
    for (name, text) in FILES {
        let present = on_disk(&directory.join(name))?;
        let changes = present.as_deref() != Some(text.as_bytes());
        let ours = present.is_none_or(|bytes| {
            let recorded = installed
                .as_ref()
                .and_then(|manifest| manifest.files.get(name));
            recorded == Some(&digest(&bytes))
        });
        if changes && !ours {
            modified.push(name);
        }
        planned.push((name, text, changes));
    }
    if modified.is_empty() || force {
        return Ok(planned);
    }
    Err(Failure {
        data: json!({"directory": directory, "files": modified}),
        ..Failure::new(
            "skill_modified",
            Exit::Conflict,
            format!(
                "not installed by scia, or changed since: {} in {}; nothing was written; --force overwrites them",
                modified.join(", "),
                directory.display()
            ),
        )
    })
}

/// `None` when nothing is there. What is no regular file has no bytes scia could have installed.
fn on_disk(path: &Path) -> Result<Option<Vec<u8>>, Failure> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_failure("read", path, &error)),
    };
    if !metadata.is_file() {
        return Ok(Some(Vec::new()));
    }
    fs::read(path)
        .map(Some)
        .map_err(|error| io_failure("read", path, &error))
}

fn write_manifest(directory: &Path) -> Result<(), Failure> {
    let manifest = Manifest {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        files: FILES
            .iter()
            .map(|(name, text)| ((*name).to_owned(), digest(text.as_bytes())))
            .collect(),
    };
    let path = directory.join(MANIFEST);
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| io_failure("write", &path, &error.into()))?;
    let present = on_disk(&path)?;
    if present.as_deref() == Some(text.as_bytes()) {
        return Ok(());
    }
    write(directory, MANIFEST, &text)
}

/// Through a new file in the same directory, so that the old text is there until the new one is whole.
fn write(directory: &Path, name: &str, text: &str) -> Result<(), Failure> {
    let path = directory.join(name);
    let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));
    let written = replace(&temporary, &path, text);
    if written.is_err() {
        // The first error is the one to report.
        let _ = fs::remove_file(&temporary);
    }
    written.map_err(|error| io_failure("write", &path, &error))
}

fn replace(temporary: &Path, path: &Path, text: &str) -> io::Result<()> {
    // `create_new` follows no symlink that waits under this name.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(temporary, path)
}

fn io_failure(verb: &str, path: &Path, error: &io::Error) -> Failure {
    let message = format!("cannot {verb} {}: {error}", path.display());
    Failure::new("skill_not_installed", Exit::Unavailable, message)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::cli::{Parsed, parse};

    /// The words of a shell line up to a redirection, a pipe or a comment. The variables are those the texts use.
    fn words(line: &str) -> Vec<String> {
        let locator =
            r#"{"workspace":"/w","file":"a.rs","startByte":0,"endByte":1,"digest":"sha256:0"}"#;
        let mut words = Vec::new();
        let mut rest = line.trim();
        while !rest.is_empty() && !rest.starts_with(['<', '|', '#', '>']) {
            let quote = rest.chars().next().filter(|first| "'\"".contains(*first));
            let (word, after) = match quote {
                Some(quote) => rest[1..].split_once(quote).unwrap(),
                None => rest.split_once(' ').unwrap_or((rest, "")),
            };
            words.push(word.replace("$LOCATOR", locator));
            rest = after.trim_start();
        }
        words
    }

    fn commands(text: &str) -> Vec<&str> {
        text.split("```")
            .skip(1)
            .step_by(2)
            .flat_map(str::lines)
            .map(str::trim)
            .filter(|line| line.starts_with("scia "))
            .collect()
    }

    #[test]
    fn every_command_in_the_texts_is_one_scia_takes() {
        for (name, text) in FILES.into_iter().chain([("instructions.md", INSTRUCTIONS)]) {
            let commands = commands(text);
            assert!(!commands.is_empty(), "{name}");
            for line in commands {
                let arguments: Vec<OsString> = words(line).into_iter().map(Into::into).collect();
                if let Parsed::Exit(report) = parse(&arguments) {
                    panic!("{name}: {line}\n{}", report.text);
                }
            }
        }
    }

    #[test]
    fn the_skill_is_short_and_says_when_to_use_it() {
        let (_, text) = FILES[0];
        assert!(text.lines().count() <= 90);
        let (front, _) = text
            .strip_prefix("---\n")
            .unwrap()
            .split_once("\n---\n")
            .unwrap();
        assert!(front.contains("name: scia\n"));
        let description = front
            .lines()
            .find_map(|line| line.strip_prefix("description: "));
        let description = description.unwrap();
        assert!((1..=1536).contains(&description.len()));
        // YAML would read either as something else than text.
        assert!(!description.contains(": ") && !description.contains(" #"));
        for (name, _) in &FILES[1..] {
            assert!(text.contains(name), "{name}");
        }
    }
}
