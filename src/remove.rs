//! Takes back what `scia setup` has done, and nothing that somebody else has written or changed since.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::cli::{Client, GlobalOptions};
use crate::doctor::{Server, configuration};
use crate::gain;
use crate::mcp::{Registration, run_client};
use crate::output::{Exit, Failure, Meta};
use crate::paths;
use crate::setup::{self, NOWHERE};
use crate::skill::{hint_directory, opencode_directory, remove_hint};

const REMOVED: &str = "removed";
const KEPT: &str = "kept";
const FAILED: &str = "failed";

const FOREIGN: &str = "it is yours: not as `scia setup` made it. If it runs `scia`, take it out before you remove the program";

/// Where the entry of a server may stand: OpenCode 2 has it in the first, version 1 in the second.
const IN_OPENCODE: [&str; 2] = ["/mcp/servers", "/mcp"];

/// The file may be any of them.
const OPENCODE_FILES: [&str; 4] = [
    "opencode.json",
    "opencode.jsonc",
    ".opencode/opencode.json",
    ".opencode/opencode.jsonc",
];

/// The key of that entry.
const KEY: &str = "\"scia\"";

pub fn run(options: &GlobalOptions) -> Result<(Value, Meta), Failure> {
    let backend = lspctl::Backend::open(Path::new(NOWHERE), None, Some(options.timeout))?;
    // One that cannot be read is told by what becomes of the file.
    let (files, servers) = configuration(&backend, Path::new(NOWHERE), &mut Vec::new());
    let mut items = Vec::new();
    // The agents first: none is to be left with tools that cannot answer.
    let claude = from_claude();
    let still_there = claude
        .as_ref()
        .is_some_and(|claude| claude["action"] == FAILED);
    items.extend(claude);
    items.extend(from_opencode());
    // The next run may know by nothing else that Claude Code was connected.
    let hinted = [Client::Claude, Client::Opencode].into_iter();
    let hinted = hinted.skip(usize::from(still_there));
    items.extend(hinted.filter_map(hint));
    let config = files.user.as_deref();
    items.extend(config.and_then(|path| from_backend(path, &servers)));
    items.extend(own_servers(config));
    let found = !items.is_empty();
    let failed = items.iter().any(|item| item["action"] == FAILED);
    items.extend(left(config, &servers));
    if failed {
        let message =
            "not all could be taken back, so keep the program until `scia setup --remove` succeeds";
        let mut failure = Failure::new("remove_incomplete", Exit::Unavailable, message);
        failure.data = json!({"items": items});
        return Err(failure);
    }
    let next = if found {
        "start a new session of your agent, and remove the program as you installed it, such as by `cargo uninstall scia`"
    } else {
        "nothing of `scia setup` is here; remove the program as you installed it, such as by `cargo uninstall scia`"
    };
    let result = json!({"items": items, "next": next});
    Ok((result, Meta::without_server()))
}

fn item(what: impl ToString, action: &str, said: &str) -> Value {
    let mut item = json!({"what": what.to_string(), "action": action});
    if !said.is_empty() {
        item["said"] = json!(said);
    }
    item
}

fn done(what: impl ToString, outcome: io::Result<()>, said: &str) -> Value {
    match outcome {
        Ok(()) => item(what, REMOVED, said),
        Err(error) => item(what, FAILED, &error.to_string()),
    }
}

fn from_claude() -> Option<Value> {
    let client = Client::Claude;
    let ask = |arguments: &[&str]| run_client(client, arguments, Path::new(NOWHERE));
    let Registration { line, outcome } = ask(&["mcp", "get", "scia"]);
    let known = match outcome {
        // The hint is there only when `setup` has connected it.
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let connected = hint_directory(client).is_ok_and(|directory| directory.exists());
            let said = "claude is not in PATH, and may still have the MCP server `scia`";
            return connected.then(|| item(line, FAILED, said));
        }
        Err(error) => return Some(item(line, FAILED, &error.to_string())),
        // `No MCP server named "scia".`
        Ok((false, said)) if said.starts_with("No ") => return None,
        Ok((false, said)) => return Some(item(line, FAILED, &said)),
        Ok((true, said)) => said,
    };
    if !is_ours_in_claude(&known) {
        return Some(item("the MCP server `scia` of claude", KEPT, FOREIGN));
    }
    let Registration { line, outcome } = ask(&["mcp", "remove", "--scope", "user", "scia"]);
    Some(match outcome {
        Err(error) => item(line, FAILED, &error.to_string()),
        Ok((true, _)) => item(line, REMOVED, ""),
        Ok((false, said)) => item(line, FAILED, &said),
    })
}

/// By what `claude mcp get` tells of it.
fn is_ours_in_claude(known: &str) -> bool {
    let lines: Vec<&str> = known.lines().map(str::trim).collect();
    let has = |line: &str| lines.contains(&line);
    has("Command: scia")
        && (has("Args: mcp") || has("Args: mcp --repl"))
        && !lines
            .windows(2)
            .any(|two| two[0] == "Environment:" && two[1].contains('='))
        && lines.iter().any(|line| line.starts_with("Scope: User"))
}

/// OpenCode adds servers and has no command that removes one, so this is the only place where scia writes a file of a
/// client: only when the rest of it is the same afterwards.
fn from_opencode() -> Vec<Value> {
    let named = std::env::var_os("OPENCODE_CONFIG_DIR").map(PathBuf::from);
    let directories = opencode_directory().ok().into_iter().chain(named);
    let files = directories.flat_map(|directory| OPENCODE_FILES.map(|name| directory.join(name)));
    files.filter_map(|file| from_file(&file)).collect()
}

fn from_file(file: &Path) -> Option<Value> {
    let what = format!("the MCP server `scia` in {}", file.display());
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => return Some(item(what, FAILED, &error.to_string())),
    };
    Some(match without_scia(&text) {
        Entry::None => return None,
        Entry::Removed(text) => {
            let written = paths::canonical(file).and_then(|file| setup::swap(&file, &text));
            done(what, written, "")
        }
        Entry::Foreign => item(what, KEPT, FOREIGN),
        Entry::Unclear => {
            let said = "take it out by hand: scia cannot without a risk for the rest of the file, such as its comments";
            item(what, FAILED, said)
        }
    })
}

#[derive(Debug, PartialEq)]
enum Entry {
    None,
    /// The text without it.
    Removed(String),
    /// Its user has written or changed it.
    Foreign,
    Unclear,
}

fn without_scia(text: &str) -> Entry {
    let keys = || text.match_indices(KEY).map(|(at, _)| at);
    let Ok(mut wanted) = serde_json::from_str::<Value>(text) else {
        // With comments. Those that are lines may hold what its user has taken out.
        let lines = text.lines().map(str::trim_start);
        let lines: Vec<&str> = lines.filter(|line| !line.starts_with("//")).collect();
        let words = lines.concat().replace(char::is_whitespace, "");
        let there = words.contains("\"scia\":{") && words.contains("[\"scia\",\"mcp\"");
        return if there { Entry::Unclear } else { Entry::None };
    };
    let entry = |place: &&str| wanted.pointer(&format!("{place}/scia"));
    let is_ours = |place: &&str| entry(place).is_some_and(is_ours_in_opencode);
    let Some(place) = IN_OPENCODE.iter().copied().find(is_ours) else {
        let other = IN_OPENCODE.iter().any(|place| entry(place).is_some());
        return if other { Entry::Foreign } else { Entry::None };
    };
    let servers = wanted.pointer_mut(place).and_then(Value::as_object_mut);
    servers.map(|servers| servers.remove("scia"));
    // Another thing may have the name, so each place is tried, and what is left has to be all the rest.
    let same = |text: &String| serde_json::from_str(text).is_ok_and(|rest: Value| rest == wanted);
    let without = keys().filter_map(|at| without_member(text, at)).find(same);
    let Some(without) = without else {
        return Entry::Unclear;
    };
    // The other place may have it too.
    match without_scia(&without) {
        Entry::None | Entry::Foreign => Entry::Removed(without),
        other => other,
    }
}

fn is_ours_in_opencode(entry: &Value) -> bool {
    let commands = [json!(["scia", "mcp"]), json!(["scia", "mcp", "--repl"])];
    let as_added = |(key, value): (&String, &Value)| match key.as_str() {
        "type" => value == "local",
        "command" => commands.contains(value),
        "enabled" => value == true,
        _ => false,
    };
    entry["command"].is_array()
        && entry
            .as_object()
            .is_some_and(|entry| entry.iter().all(as_added))
}

/// The text without the member of an object whose key stands at `at`, and without its comma.
fn without_member(text: &str, at: usize) -> Option<String> {
    let (before, rest) = text.split_at(at);
    let value = rest[KEY.len()..].trim_start().strip_prefix(':')?;
    let mut values = serde_json::Deserializer::from_str(value).into_iter::<IgnoredAny>();
    values.next()?.ok()?;
    let after = &value[values.byte_offset()..];
    if let Some(before) = before.trim_end().strip_suffix(',') {
        return Some([before, after].concat());
    }
    Some(match after.trim_start().strip_prefix(',') {
        Some(after) => [before, after.trim_start()].concat(),
        None => [before.trim_end(), after.trim_start()].concat(),
    })
}

fn hint(client: Client) -> Option<Value> {
    let what = format!("the hint for {}", client.name());
    match remove_hint(client) {
        Ok(None) => None,
        Ok(Some(directory)) if directory.is_symlink() || directory.exists() => {
            let said = "without the directory, which is a link or holds other files";
            Some(item(directory.display(), REMOVED, said))
        }
        Ok(Some(directory)) => Some(item(directory.display(), REMOVED, "")),
        Err(failure) if failure.code == "skill_modified" => {
            Some(item(what, KEPT, &failure.message))
        }
        Err(failure) => Some(item(what, FAILED, &failure.message)),
    }
}

/// The configuration of the backend, when it is the one that `setup` writes.
fn from_backend(path: &Path, servers: &[Server]) -> Option<Value> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => return Some(item(path.display(), FAILED, &error.to_string())),
    };
    if !setup::is_ours(&text) {
        let said = "it is yours: `scia setup` did not write it";
        return Some(item(path.display(), KEPT, said));
    }
    let mut said = String::new();
    // Somebody may have added to it all the same.
    if !text.trim().is_empty() && text != setup::written_for(servers) {
        match setup::keep(path, &text) {
            Ok(copy) => {
                said = format!(
                    "`scia setup` would not write the same now, so a copy is in {}",
                    copy.display()
                );
            }
            Err(error) => return Some(item(path.display(), FAILED, &error.to_string())),
        }
    }
    Some(done(path.display(), fs::remove_file(path), &said))
}

/// The language servers that npm has installed for scia, unless a configuration that stays uses them.
fn own_servers(config: Option<&Path>) -> Option<Value> {
    let own = setup::own_directory().ok()?;
    let parts = ["new", "old"].map(|extension| own.with_extension(extension));
    let there: Vec<PathBuf> = [own.clone()]
        .into_iter()
        .chain(parts)
        .filter(|directory| directory.exists())
        .collect();
    if there.is_empty() {
        return None;
    }
    // By the name alone, since a path can be written in many ways. One that cannot be read may use them.
    let used = config.is_some_and(|path| match fs::read_to_string(path) {
        Ok(text) => text.contains("language-servers"),
        Err(error) => error.kind() != ErrorKind::NotFound,
    });
    if used {
        let said = "the configuration that stays uses the language servers in it";
        return Some(item(own.display(), KEPT, said));
    }
    let outcomes: Vec<_> = there.iter().map(fs::remove_dir_all).collect();
    let removed = outcomes.into_iter().collect();
    // It may hold what is not of `setup`.
    let _ = own.parent().map(fs::remove_dir);
    Some(done(own.display(), removed, ""))
}

/// What stays because it is not only scia's, or cannot be made again.
fn left(config: Option<&Path>, servers: &[Server]) -> Vec<Value> {
    let mut left = Vec::new();
    let in_toolchain = |server: &Server| {
        let program = server.executable.as_deref();
        program.is_some_and(|program| program.iter().any(|part| part == "toolchains"))
    };
    if servers.iter().any(in_toolchain) {
        left.push(item(
            "rust-analyzer",
            KEPT,
            "your editor may use it; `rustup component remove rust-analyzer rust-src` takes it out of the Rust toolchain",
        ));
    }
    let olds = config.map(setup::olds).unwrap_or_default();
    let olds = olds
        .into_iter()
        .map(|old| (old, "a configuration that `scia setup` has replaced"));
    let counts = gain::directory().ok();
    let counts = counts.map(|counts| (counts, "what `scia gain` has counted"));
    let edits = edits().map(|edits| {
        (
            edits,
            "receipts of your edits, and the projects that you trust",
        )
    });
    let kept = olds.chain(counts).chain(edits);
    let kept = kept.filter(|(path, _)| path.exists());
    left.extend(kept.map(|(path, said)| item(path.display(), KEPT, said)));
    left
}

/// Where the backend keeps its state, which it does not tell.
fn edits() -> Option<PathBuf> {
    let state = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else if cfg!(target_os = "macos") {
        std::env::home_dir()?.join("Library/Application Support")
    } else {
        gain::directory().ok()?.parent()?.to_owned()
    };
    Some(state.join("lspctl"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_entry_of_scia_leaves_the_file_of_opencode() {
        let ours = r#""scia": {"type": "local", "command": ["scia", "mcp"]}"#;
        let other = r#""b": {"command": ["scia"]}"#;
        for (text, expected) in [
            // As OpenCode writes it when there was nothing before.
            (
                "{\n  \"mcp\": {\n    \"servers\": {\n      OURS\n    }\n  }\n}\n",
                "{\n  \"mcp\": {\n    \"servers\": {}\n  }\n}\n",
            ),
            (
                "{\"z\": 1,\n \"mcp\": {\"servers\": {\n  OTHER,\n  OURS\n }}, \"a\": \"scia\"}",
                "{\"z\": 1,\n \"mcp\": {\"servers\": {\n  OTHER\n }}, \"a\": \"scia\"}",
            ),
            (
                "{\"mcp\": {\"servers\": {\n  OURS,\n  OTHER\n }}}",
                "{\"mcp\": {\"servers\": {\n  OTHER\n }}}",
            ),
            // Version 1, and something else of the name before it.
            (
                "{\"agent\": {\"scia\": {}}, \"mcp\": {OURS}}",
                "{\"agent\": {\"scia\": {}}, \"mcp\": {}}",
            ),
            // Both.
            (
                "{\"mcp\": {OURS, \"servers\": {OURS}}}",
                "{\"mcp\": {\"servers\": {}}}",
            ),
        ] {
            let full = |text: &str| text.replace("OURS", ours).replace("OTHER", other);
            assert_eq!(
                without_scia(&full(text)),
                Entry::Removed(full(expected)),
                "{text}"
            );
        }
        let entry = |rest: &str| {
            format!(r#"{{"mcp": {{"servers": {{"scia": {{"command": ["scia", "mcp"]{rest}}}}}}}}}"#)
        };
        for (text, expected) in [
            (
                r#"{"agent": {"scia": {}}, "a": "scia"}"#.to_owned(),
                Entry::None,
            ),
            (
                format!("{{\"agent\": {{\"scia\": {{}}}}, \"mcp\": {{\n// {ours}\n}}}}"),
                Entry::None,
            ),
            (entry("").replace("[\"scia", "[\"/my/scia"), Entry::Foreign),
            (entry(r#", "environment": {"A": "1"}"#), Entry::Foreign),
            (entry(r#", "enabled": false"#), Entry::Foreign),
            (
                format!("{{\n  // mine\n  \"mcp\": {{{ours}}}\n}}"),
                Entry::Unclear,
            ),
            (format!(r#"{{"mcp": {{{ours}, {ours}}}}}"#), Entry::Unclear),
        ] {
            assert_eq!(without_scia(&text), expected, "{text}");
        }
    }

    #[test]
    fn only_the_server_that_setup_has_added_is_taken_from_claude() {
        let known = "scia:\n  Scope: User config (available in all your projects)\n  Type: stdio\n  Command: scia\n  Args: mcp\n";
        assert!(is_ours_in_claude(known));
        assert!(is_ours_in_claude(&known.replace("mcp\n", "mcp --repl\n")));
        for (from, to) in [
            ("Command: scia", "Command: /my/scia"),
            ("Args: mcp", "Args: mcp --mine"),
            ("Args: mcp\n", "Args: mcp\n  Environment:\n    A=1\n"),
            ("Scope: User", "Scope: Local"),
        ] {
            assert!(!is_ours_in_claude(&known.replace(from, to)), "{to}");
        }
    }
}
