//! Installs the skill, the instructions for coding agents. Beside `setup` the only code in scia that writes files.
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
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::{text_of, workspace_root};
use crate::cli::{Client, GlobalOptions};
use crate::output::{Exit, Failure, Meta};
use crate::paths;
use crate::text::digest;

/// Its path below the directory, and its text.
type File = (&'static str, &'static str);

const FILES: [File; 3] = [
    ("SKILL.md", include_str!("../skills/scia/SKILL.md")),
    ("QUERYING.md", include_str!("../skills/scia/QUERYING.md")),
    ("EDITING.md", include_str!("../skills/scia/EDITING.md")),
];

/// The plugin whose hook runs `scia hint`. In the directory of the skills Claude Code loads it by itself, so nothing is
/// written into the settings of its user, and `claude plugin disable` turns it off.
const CLAUDE_HINT: [File; 2] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("../assets/claude-hint/.claude-plugin/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../assets/claude-hint/hooks/hooks.json"),
    ),
];

/// The same for OpenCode, which loads what lies in the directory of its plugins.
///
/// Read on 2026-12-27 (<https://opencode.ai/docs/build/plugins/server>): `execute.after` may be asynchronous and change the
/// result. Version 1 looks there for files only, and passes over a directory.
const OPENCODE_HINT: [File; 1] = [(
    "server.js",
    include_str!("../assets/opencode-hint/server.js"),
)];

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
        user_skills(client)?.join("scia")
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
    let files = put(&directory, &FILES, force)
        .map_err(|failure| with_way_out(failure, "--force overwrites them"))?;

    let always_read = match client {
        Client::Claude => "CLAUDE.md",
        Client::Opencode => "AGENTS.md",
    };
    let result = json!({
        "target": client.name(),
        "directory": directory,
        "files": files,
        "next": format!("add `instructions` to {always_read}: an agent has them without loading the skill first"),
        "instructions": INSTRUCTIONS,
    });
    Ok((result, Meta::without_server()))
}

/// For all sessions of this user. Gives the directory, and whether something in it is new.
pub fn install_hint(client: Client) -> Result<(PathBuf, bool), Failure> {
    let directory = hint_directory(client)?;
    let files = match client {
        Client::Claude => &CLAUDE_HINT[..],
        Client::Opencode => &OPENCODE_HINT[..],
    };
    let files = put(&directory, files, false)
        .map_err(|failure| with_way_out(failure, "remove them to get those of scia"))?;
    let is_new = files.iter().any(|file| file["action"] == "written");
    Ok((directory, is_new))
}

pub fn hint_directory(client: Client) -> Result<PathBuf, Failure> {
    let skills = user_skills(client)?;
    let plugins = match client {
        Client::Claude => skills,
        Client::Opencode => skills.with_file_name("plugins"),
    };
    Ok(plugins.join("scia-hint"))
}

/// Deletes what `install_hint` has written, by this version or another, and gives the directory; `None` when there is
/// none. Refuses, before anything is deleted, when a file is no longer as it was written.
pub fn remove_hint(client: Client) -> Result<Option<PathBuf>, Failure> {
    let directory = hint_directory(client)?;
    if !directory.exists() {
        return Ok(None);
    }
    let manifest = on_disk(&directory.join(MANIFEST))?;
    let manifest = manifest.and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok());
    let mut changed = manifest.is_none();
    let recorded = manifest.map(|manifest| manifest.files).unwrap_or_default();
    for (name, recorded) in &recorded {
        let inside = Path::new(name).components();
        let inside = inside
            .into_iter()
            .all(|part| matches!(part, Component::Normal(_)));
        let present = on_disk(&directory.join(name))?;
        changed |= !inside || present.is_some_and(|bytes| digest(&bytes) != *recorded);
    }
    if changed {
        let message = format!(
            "not written by scia, or changed since: delete {} yourself if you do not need it",
            directory.display()
        );
        return Err(Failure::new("skill_modified", Exit::Conflict, message));
    }
    let files = recorded.keys().map(String::as_str).chain([MANIFEST]);
    for file in files.map(|name| directory.join(name)) {
        match fs::remove_file(&file) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(io_failure("delete", &file, &error));
            }
            _ => {}
        }
        // Those that are empty now. Others hold what its user has put there.
        let above = file.ancestors().skip(1);
        for parent in above.take_while(|parent| parent.starts_with(&directory)) {
            let _ = fs::remove_dir(parent);
        }
    }
    Ok(Some(directory))
}

/// Tells what to do about files that are not scia's.
fn with_way_out(mut failure: Failure, way_out: &str) -> Failure {
    if failure.code == "skill_modified" {
        failure.message = format!("{}; {way_out}", failure.message);
    }
    failure
}

/// Writes the files that are not there as they should be, and says of each what it did.
fn put(directory: &Path, files: &[File], force: bool) -> Result<Vec<Value>, Failure> {
    text_of(directory)?;
    let planned = plan(directory, files, force)?;
    let mut told = Vec::new();
    for (name, text, changes) in planned {
        if changes {
            write(directory, name, text)?;
        }
        let action = if changes { "written" } else { "unchanged" };
        told.push(json!({"file": name, "action": action}));
    }
    // Last: after an interruption the old one still vouches for the files that were not reached.
    write_manifest(directory, files)?;
    Ok(told)
}

/// Where OpenCode has the configuration of its user.
pub fn opencode_directory() -> Result<PathBuf, Failure> {
    let skills = user_skills(Client::Opencode)?;
    Ok(skills.parent().map(Path::to_owned).unwrap_or(skills))
}

fn user_skills(client: Client) -> Result<PathBuf, Failure> {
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
        Client::Claude => base.join("skills"),
        Client::Opencode => base.join("opencode/skills"),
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
        let inside = paths::canonical(&path).is_ok_and(|target| target.starts_with(root));
        if link && !inside {
            let message = format!("{} is a symlink out of the workspace", path.display());
            return Err(Failure::new("outside_workspace", Exit::Conflict, message));
        }
    }
    Ok(())
}

/// Each file with whether it has to be written. Refuses, before anything is written, to overwrite what scia did not
/// install.
fn plan(
    directory: &Path,
    files: &[File],
    force: bool,
) -> Result<Vec<(&'static str, &'static str, bool)>, Failure> {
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
    for &(name, text) in files {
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
                "not installed by scia, or changed since: {} in {}; nothing was written",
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

fn write_manifest(directory: &Path, files: &[File]) -> Result<(), Failure> {
    let manifest = Manifest {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        files: files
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
    let parent = path.parent().unwrap_or(directory);
    fs::create_dir_all(parent).map_err(|error| io_failure("make", parent, &error))?;
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = parent.join(format!(".{file}.{}.tmp", std::process::id()));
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
        assert!(text.lines().count() <= 91);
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
