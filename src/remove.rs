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
use crate::output::{Failure, Meta};
use crate::paths;
use crate::setup::{self, NOWHERE};
use crate::skill::{opencode_directory, remove_hint};

const REMOVED: &str = "removed";
const KEPT: &str = "kept";
const FAILED: &str = "failed";

/// Where the entry of a server may stand: OpenCode 2 has it in the first, version 1 in the second.
const IN_OPENCODE: [&str; 2] = ["/mcp/servers", "/mcp"];

/// The key of that entry.
const KEY: &str = "\"scia\"";

pub fn run(options: &GlobalOptions) -> Result<(Value, Meta), Failure> {
    let backend = lspctl::Backend::open(Path::new(NOWHERE), None, Some(options.timeout))?;
    // One that cannot be read is told by what becomes of the file.
    let (files, servers) = configuration(&backend, Path::new(NOWHERE), &mut Vec::new());
    let mut items = Vec::new();
    // The agents first: none is to be left with tools that cannot answer.
    items.extend(from_claude());
    items.extend(from_opencode());
    for client in [Client::Claude, Client::Opencode] {
        items.extend(match remove_hint(client) {
            Ok(directory) => directory.map(|directory| item(directory.display(), REMOVED, "")),
            Err(failure) => Some(item(
                format!("the hint for {}", client.name()),
                KEPT,
                &failure.message,
            )),
        });
    }
    let config = files.user.as_deref();
    items.extend(config.and_then(|path| from_backend(path, &servers)));
    items.extend(own_servers(config));
    let found = !items.is_empty();
    items.extend(left(&servers));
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
    let arguments = ["mcp", "remove", "--scope", "user", "scia"];
    let Registration { line, outcome } = run_client(Client::Claude, &arguments, Path::new(NOWHERE));
    match outcome {
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => Some(item(line, FAILED, &error.to_string())),
        Ok((true, _)) => Some(item(line, REMOVED, "")),
        // `No MCP server named "scia" in user scope`
        Ok((false, said)) if said.starts_with("No ") => None,
        Ok((false, said)) => Some(item(line, FAILED, &said)),
    }
}

/// OpenCode adds servers and has no command that removes one, so this is the only place where scia writes a file of a
/// client: only when the rest of it is the same afterwards.
fn from_opencode() -> Vec<Value> {
    let Ok(directory) = opencode_directory() else {
        return Vec::new();
    };
    let files = ["opencode.json", "opencode.jsonc"].map(|name| directory.join(name));
    let told = files.iter().filter_map(|file| {
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(error) => return Some(item(file.display(), FAILED, &error.to_string())),
        };
        match without_scia(&text) {
            Entry::None => None,
            Entry::Removed(text) => {
                let written = paths::canonical(file).and_then(|file| setup::replace(&file, &text));
                let what = format!("the MCP server `scia` in {}", file.display());
                Some(done(what, written, ""))
            }
            Entry::Unclear => Some(item(
                file.display(),
                KEPT,
                "if the MCP server `scia` is in it, take it out by hand: the file has comments, or the entry is not as `scia setup` made it",
            )),
        }
    });
    told.collect()
}

enum Entry {
    None,
    /// The text without it.
    Removed(String),
    Unclear,
}

fn without_scia(text: &str) -> Entry {
    if !text.contains(KEY) {
        return Entry::None;
    }
    let Ok(mut wanted) = serde_json::from_str::<Value>(text) else {
        return Entry::Unclear;
    };
    let entry = |place: &&str| wanted.pointer(&format!("{place}/scia")).cloned();
    let place = IN_OPENCODE.iter().find(|place| entry(place).is_some());
    let Some(place) = place else {
        return Entry::None;
    };
    let command = entry(place).map(|entry| entry["command"].clone());
    let ours = command.is_some_and(|command| command[0] == "scia" && command[1] == "mcp");
    let servers = wanted.pointer_mut(place).and_then(Value::as_object_mut);
    if let Some(servers) = servers.filter(|_| ours) {
        servers.remove("scia");
    } else {
        return Entry::Unclear;
    }
    // Another thing may have the name, so each place is tried, and what is left has to be all the rest.
    let mut without = text
        .match_indices(KEY)
        .filter_map(|(at, _)| without_member(text, at));
    let same = |text: &String| serde_json::from_str(text).is_ok_and(|rest: Value| rest == wanted);
    without.find(same).map_or(Entry::Unclear, Entry::Removed)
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
            Ok(copy) => said = format!("it was changed since, and a copy is in {}", copy.display()),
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
    let removed = there.iter().try_for_each(fs::remove_dir_all);
    // It may hold what is not of `setup`.
    let _ = own.parent().map(fs::remove_dir);
    Some(done(own.display(), removed, ""))
}

/// What stays because it is not only scia's, or cannot be made again.
fn left(servers: &[Server]) -> Vec<Value> {
    let mut left = Vec::new();
    if servers.iter().any(|server| server.name == "rust") {
        left.push(item(
            "rust-analyzer",
            KEPT,
            "your editor may use it; `rustup component remove rust-analyzer rust-src` takes it out of the Rust toolchain",
        ));
    }
    let Ok(counts) = gain::directory() else {
        return left;
    };
    let edits = counts.with_file_name("lspctl");
    let kept = [
        (
            counts,
            "what `scia gain` has counted; delete it if you do not need it",
        ),
        (
            edits,
            "previews and receipts of your edits; delete it if none was interrupted",
        ),
    ];
    let kept = kept.into_iter().filter(|(path, _)| path.is_dir());
    left.extend(kept.map(|(path, said)| item(path.display(), KEPT, said)));
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn removed(text: &str) -> Option<String> {
        match without_scia(text) {
            Entry::Removed(text) => Some(text),
            Entry::None => Some(text.to_owned()),
            Entry::Unclear => None,
        }
    }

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
            ("{\"agent\": {\"scia\": {}}}", "{\"agent\": {\"scia\": {}}}"),
        ] {
            let full = |text: &str| text.replace("OURS", ours).replace("OTHER", other);
            assert_eq!(removed(&full(text)), Some(full(expected)), "{text}");
        }
        for text in [
            format!("{{\n  // mine\n  \"mcp\": {{\"servers\": {{{ours}}}}}\n}}"),
            r#"{"mcp": {"servers": {"scia": {"command": ["my-scia", "mcp"]}}}}"#.to_owned(),
            format!(r#"{{"mcp": {{"servers": {{{ours}, {ours}}}}}}}"#),
        ] {
            assert_eq!(removed(&text), None, "{text}");
        }
    }
}
