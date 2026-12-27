//! `scia hint`: what the hook of Claude Code runs after a shell command or a text search. When an agent has searched the
//! code for the name of a symbol, it is told of the question to the language server that answers the same.
//!
//! An agent that knows the tools of scia goes on with `grep` all the same, because one command of a shell asks for many
//! things at once. A word in the right moment is what is left. It has to be right, or it is noise: so it is given only for
//! names that the workspace defines, once each, and only a few times. It never blocks, asks no language server, and says
//! nothing when in doubt.
//!
//! Read on 2026-12-27: a hook also runs in subagents, with an `agent_id`, and `additionalContext` stands beside the result
//! (<https://code.claude.com/docs/en/hooks>).

use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::backend::enclosing_workspace;
use crate::projects::first_of_output;
use crate::setup::extensions;
use crate::text::digest;

/// For each agent of a session. Who has not followed so many follows no more, and each costs it a few lines.
const HINTS: u32 = 3;

/// Of one question to `refs`.
const NAMES: usize = 8;

/// The agent waits for the hook.
const TIME: Duration = Duration::from_secs(1);

/// The definitions of a few names are far less.
const DEFINITIONS: u64 = 256 * 1024;

/// Before the name of what they define.
const KEYWORDS: [&str; 14] = [
    "fn",
    "struct",
    "enum",
    "union",
    "trait",
    "type",
    "const",
    "static",
    "mod",
    "macro_rules!",
    "class",
    "function",
    "interface",
    "namespace",
];

/// Before a method in a script, which has no keyword.
const MODIFIERS: [&str; 8] = [
    "async",
    "static",
    "get",
    "set",
    "public",
    "private",
    "protected",
    "override",
];

/// The options of `grep` and `rg` whose value is the next word.
const WITH_VALUE: [&str; 22] = [
    "-A",
    "-B",
    "-C",
    "-m",
    "-f",
    "-g",
    "-t",
    "-T",
    "-d",
    "-D",
    "-j",
    "-M",
    "--after-context",
    "--before-context",
    "--context",
    "--max-count",
    "--glob",
    "--iglob",
    "--type",
    "--type-not",
    "--include",
    "--exclude",
];

/// A text search that an agent has made.
#[derive(Debug, Default, PartialEq)]
struct Search {
    pattern: String,
    paths: Vec<String>,
    directory: PathBuf,
}

/// Reads the input of the hook from standard input and gives what it answers, if anything.
pub fn run() -> Option<Value> {
    let mut input = String::new();
    std::io::stdin().lock().read_to_string(&mut input).ok()?;
    let input: Value = serde_json::from_str(&input).ok()?;
    let given = std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from);
    let project = given.unwrap_or_else(|| directory_of(&input));
    let slot = slot(&input)?;
    // Before anything is searched for.
    if place_of(&slot, HINTS).exists() {
        return None;
    }
    let said = hint(&input, &project)?;
    let claimed = (1..=HINTS).any(|number| {
        // Calls that end at the same time take different ones, and nothing that waits under the name is followed.
        let place = place_of(&slot, number);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(place)
            .is_ok()
    });
    claimed.then(|| {
        json!({"hookSpecificOutput": {"hookEventName": input["hook_event_name"], "additionalContext": said}})
    })
}

fn directory_of(input: &Value) -> PathBuf {
    PathBuf::from(input["cwd"].as_str().unwrap_or_default())
}

/// The name of an agent of a session among the files that count its hints.
fn slot(input: &Value) -> Option<String> {
    let session = input["session_id"].as_str()?;
    let agent = input["agent_id"].as_str().unwrap_or_default();
    let digest = digest(format!("{session} {agent}").as_bytes());
    let (_, digest) = digest.split_once(':')?;
    digest.get(..24).map(str::to_owned)
}

/// Empty files, in a directory that is emptied by itself.
fn place_of(slot: &str, number: u32) -> PathBuf {
    let own = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let directory = own
        .filter(|own| own.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    directory.join(format!("scia-hint-{slot}-{number}"))
}

/// `project` is where the MCP server of the agent works.
fn hint(input: &Value, project: &Path) -> Option<String> {
    let searches = searches(input);
    let mut output = String::new();
    texts(&input["tool_response"], &mut output);
    let found = searches.iter().find_map(|search| {
        let names = names(&search.pattern);
        let in_code = found_in_code(&names, search, &output);
        let root = enclosing_workspace(&place(search)?)?;
        let defined = defined(&root, &in_code);
        (!defined.is_empty()).then_some((defined, root))
    });
    let (names, root) = found?;
    let elsewhere = enclosing_workspace(project).is_none_or(|own| own != root);
    let workspace = if elsewhere {
        format!(", \"workspace\": {}", json!(root))
    } else {
        String::new()
    };
    let symbol = json!(names.join("|"));
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    let quoted = quoted.join(", ");
    let (are, their) = match names.len() {
        1 => ("is a symbol", "its uses"),
        _ => ("are symbols", "the uses of each"),
    };
    Some(format!(
        "{quoted} {are} defined in this code. A text search cannot tell {their} from other things of the same name; the \
         language server can. The scia tool `refs` with {{\"symbol\": {symbol}{workspace}}} lists {their}, with the line. \
         Keep text search for strings, comments and docs."
    ))
}

/// All text of an answer, whatever its fields are called.
fn texts(value: &Value, all: &mut String) {
    match value {
        Value::String(text) => {
            all.push_str(text);
            all.push('\n');
        }
        Value::Array(values) => values.iter().for_each(|value| texts(value, all)),
        Value::Object(fields) => fields.values().for_each(|value| texts(value, all)),
        _ => {}
    }
}

fn searches(input: &Value) -> Vec<Search> {
    let (given, directory) = (&input["tool_input"], directory_of(input));
    let text = |name: &str| given[name].as_str().unwrap_or_default().to_owned();
    match input["tool_name"].as_str() {
        Some("Grep") => vec![Search {
            pattern: text("pattern"),
            paths: given["path"]
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect(),
            directory,
        }],
        Some("Bash") => searches_of(&text("command"), directory),
        _ => Vec::new(),
    }
}

/// The searches of a shell command, but not those that only filter what another one prints.
fn searches_of(command: &str, mut directory: PathBuf) -> Vec<Search> {
    let mut searches = Vec::new();
    for (words, piped) in simple_commands(command) {
        let words = words.iter().map(String::as_str);
        let words: Vec<&str> = words.skip_while(|word| word.contains('=')).collect();
        let arguments = match words.as_slice() {
            ["cd", to, ..] => {
                directory = joined(&directory, to);
                continue;
            }
            ["git", "grep", arguments @ ..] => arguments,
            [program, arguments @ ..] => {
                let name = program.rsplit('/').next().unwrap_or_default();
                if !matches!(name, "grep" | "egrep" | "fgrep" | "rg" | "ugrep") {
                    continue;
                }
                arguments
            }
            [] => continue,
        };
        if piped {
            continue;
        }
        let mut search = Search {
            directory: directory.clone(),
            ..Search::default()
        };
        let mut plain = Vec::new();
        let mut patterns = Vec::new();
        let mut arguments = arguments.iter().copied();
        while let Some(argument) = arguments.next() {
            match argument {
                "-e" | "--regexp" => patterns.extend(arguments.next()),
                _ if WITH_VALUE.contains(&argument) => {
                    arguments.next();
                }
                _ if argument.starts_with('-') || argument.contains('>') => {}
                _ => plain.push(argument.to_owned()),
            }
        }
        let first = usize::from(patterns.is_empty()).min(plain.len());
        search.paths = plain.split_off(first);
        patterns.extend(plain.iter().map(String::as_str));
        search.pattern = patterns.join("|");
        searches.push(search);
    }
    searches
}

/// The words of each simple command, and whether it reads what the one before it prints. What this does not understand,
/// such as `$(…)`, only makes words that name nothing.
fn simple_commands(command: &str) -> Vec<(Vec<String>, bool)> {
    let mut commands = Vec::new();
    let (mut words, mut word, mut piped) = (Vec::new(), None::<String>, false);
    let mut characters = command.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\'' => {
                let quoted = characters.by_ref().take_while(|next| *next != '\'');
                word.get_or_insert_default().extend(quoted);
            }
            '"' => {
                let word = word.get_or_insert_default();
                let mut escaped = false;
                for next in characters.by_ref() {
                    match next {
                        '"' if !escaped => break,
                        '\\' if !escaped => {
                            escaped = true;
                            continue;
                        }
                        // The shell keeps the backslash before any other.
                        _ if escaped && !matches!(next, '"' | '\\' | '$' | '`') => word.push('\\'),
                        _ => {}
                    }
                    word.push(next);
                    escaped = false;
                }
            }
            '\\' => word
                .get_or_insert_default()
                .extend(characters.next().filter(|next| *next != '\n')),
            ' ' | '\t' => words.extend(word.take()),
            '|' | '&' | ';' | '\n' | '(' | ')' => {
                words.extend(word.take());
                let doubled = characters.next_if_eq(&character).is_some();
                if !words.is_empty() {
                    commands.push((std::mem::take(&mut words), piped));
                }
                piped = character == '|' && !doubled;
            }
            _ => word.get_or_insert_default().push(character),
        }
    }
    words.extend(word);
    if !words.is_empty() {
        commands.push((words, piped));
    }
    commands
}

fn joined(directory: &Path, to: &str) -> PathBuf {
    match (to.strip_prefix('~'), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
        _ => directory.join(to),
    }
}

/// Where it searched.
fn place(search: &Search) -> Option<PathBuf> {
    let first = search.paths.first().map_or("", String::as_str);
    let place = joined(&search.directory, first).canonicalize().ok()?;
    if place.is_dir() {
        return Some(place);
    }
    place.parent().map(Path::to_owned)
}

/// The names whose uses a pattern looks for: `follow_move\|carry::(Lift|Drop)` has `follow_move`. Not of `fn share`, which
/// finds only the definition. A word that may as well be one of a text counts when it is written as a call: `share(`.
fn names(pattern: &str) -> Vec<String> {
    let mut plain = pattern.to_owned();
    for escape in ["\\b", "\\<", "\\>", "\\s*", "\\"] {
        plain = plain.replace(escape, "");
    }
    let mut names: Vec<String> = Vec::new();
    for part in plain.split('|') {
        let part = part.trim_start_matches(['^', '(', ' ']);
        let part = part.trim_end_matches(['$', ')', ' ']);
        let called = part.ends_with('(') || part.starts_with('.');
        let name = part.trim_end_matches(['(', ' ']).trim_start_matches('.');
        // Of `session.warn(` the method.
        let method = name.rsplit('.').next().filter(|_| called);
        let written = method.unwrap_or(name);
        // A module is no part of a symbol's path.
        let starts = written.match_indices("::").map(|(at, _)| at + 2);
        let mut starts = [0].into_iter().chain(starts);
        let is_type = |at: &usize| {
            let rest = &written[*at..];
            rest.starts_with(|first: char| first.is_ascii_uppercase())
                && !rest.starts_with("Self::")
        };
        let start = starts.find(is_type);
        let name = start.map_or_else(|| last(written), |start| &written[start..]);
        let as_code = called || written.contains("::") || looks_like_code(name);
        if as_code && is_path(name) && !names.iter().any(|known| known == name) {
            names.push(name.to_owned());
        }
    }
    names.truncate(NAMES);
    names
}

/// `snake_case`, `camelCase` or `PascalCase` of two words.
fn looks_like_code(name: &str) -> bool {
    let bytes = name.as_bytes();
    let hump = |pair: &[u8]| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase();
    name.trim_matches('_').contains('_') || bytes.windows(2).any(hump)
}

fn is_path(name: &str) -> bool {
    let is_name = |part: &str| {
        let starts = part.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_');
        starts && part.chars().all(is_of_name)
    };
    name.split("::").all(is_name)
}

fn is_of_name(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn last(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// Those that the search has found in a file that scia serves.
fn found_in_code(names: &[String], search: &Search, output: &str) -> Vec<String> {
    let is_code = |file: &str| extensions().iter().any(|own| file.ends_with(own));
    // Of one file `grep` does not repeat the name.
    let in_code = !search.paths.is_empty() && search.paths.iter().all(|path| is_code(path));
    let mut found = vec![false; names.len()];
    for line in output.lines() {
        let (file, rest) = line.split_once(':').unwrap_or((line, ""));
        // With `-l` and `-c` the line does not say which.
        let any = is_code(file) && rest.bytes().all(|byte| byte.is_ascii_digit());
        if !any && !is_code(file) && !in_code {
            continue;
        }
        for (found, name) in found.iter_mut().zip(names) {
            *found |= any || holds(line, last(name));
        }
    }
    let found = names.iter().zip(found).filter(|(_, found)| *found);
    found.map(|(name, _)| name.clone()).collect()
}

/// Whether the text has it as a whole word.
fn holds(text: &str, name: &str) -> bool {
    text.split(|character| !is_of_name(character))
        .any(|word| word == name)
}

/// Those that `refs` can answer for. A name alone must have one definition, or the answer is only a list of them; what
/// stands in a type may be a variant of an enum, which no keyword shows.
fn defined(root: &Path, names: &[String]) -> Vec<String> {
    if names.is_empty() {
        return Vec::new();
    }
    let all: Vec<&str> = names.iter().flat_map(|name| name.split("::")).collect();
    let (all, keywords) = (all.join("|"), KEYWORDS.join("|"));
    let pattern = format!(
        "(^|[^[:alnum:]_])({keywords})[[:space:]]+({all})([^[:alnum:]_]|$)|^[[:space:]]*([a-z]+[[:space:]]+)*({all})[(<].*[{{][[:space:]]*$"
    );
    let mut git = Command::new("git");
    git.args(["-c", "core.fsmonitor=false", "grep", "--untracked"]);
    git.args([
        "-zIE",
        "--no-color",
        "--no-ignore-case",
        "-e",
        &pattern,
        "--",
    ]);
    git.args(extensions().iter().map(|extension| format!("*{extension}")));
    git.arg(":(exclude,glob)**/node_modules/**");
    let found = first_of_output(git.current_dir(root), DEFINITIONS, TIME).unwrap_or_default();
    let found = String::from_utf8_lossy(&found);
    let lines: Vec<(&str, &str)> = found
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .collect();
    let count = |name: &str| {
        let definitions = lines
            .iter()
            .filter(|(file, line)| defines(file, line, name));
        definitions.count()
    };
    let is_known = |name: &&String| match name.rsplit_once("::") {
        None => count(name) == 1,
        Some((types, member)) => {
            let variant = member.starts_with(|first: char| first.is_ascii_uppercase());
            types.split("::").all(|part| count(part) > 0) && (variant || count(member) > 0)
        }
    };
    names.iter().filter(is_known).cloned().collect()
}

fn defines(file: &str, line: &str, name: &str) -> bool {
    let places = line.match_indices(name).map(|(at, _)| line.split_at(at));
    places.into_iter().any(|(before, rest)| {
        let after = &rest[name.len()..];
        if before.ends_with(is_of_name) || after.starts_with(is_of_name) {
            return false;
        }
        let mut words = before.split_whitespace();
        let keyword = before.split_whitespace().next_back();
        let keyword = keyword.is_some_and(|word| KEYWORDS.contains(&word));
        // Not `name(function () {` and `name((one) => {`, which call it.
        let method = !file.ends_with(".rs")
            && words.all(|word| MODIFIERS.contains(&word))
            && after.starts_with(['(', '<'])
            && line.trim_end().ends_with('{')
            && !after.contains("function")
            && !after.contains("=>");
        keyword || method
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A repository with this text in `src/a.rs`, and what `hint` says of `command`, which has printed `output`.
    fn told(code: &str, command: &str, output: &str) -> Option<String> {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), code).unwrap();
        fs::write(root.join("notes.md"), "take_one and take_two\n").unwrap();
        let git = Command::new("git").arg("init").current_dir(&root).output();
        assert!(git.unwrap().status.success());
        let input = json!({
            "cwd": root,
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_response": {"stdout": output, "stderr": "", "interrupted": false},
        });
        let here = hint(&input, &root);
        let from_outside = hint(&input, Path::new("/"));
        assert_eq!(here.is_some(), from_outside.is_some());
        let named = format!(", \"workspace\": {}", json!(root));
        assert_eq!(from_outside.map(|text| text.replace(&named, "")), here);
        here
    }

    #[test]
    fn a_hint_names_what_the_code_defines_once_and_the_search_has_found_in_it() {
        let code = "fn take_one() {}\nstruct Some_;\nimpl A { fn take_two() {} }\nstruct A;\nfn take_two() {}\n";
        let search = r"grep -rn 'take_one\|take_two\|A::take_two\|take_three\|Vec::new_one' .";
        let found = "./src/a.rs:1:take_one(); A::take_two(take_three, Vec::new_one())\n";
        let said = told(code, search, found).unwrap();
        assert!(
            said.starts_with("`take_one`, `A::take_two` are symbols"),
            "{said}"
        );
        assert!(
            said.contains(r#"{"symbol": "take_one|A::take_two"}"#),
            "{said}"
        );

        // Only in a text, in no file that is named, and in one that is.
        let text = "./notes.md:1:take_one and take_two\n";
        assert_eq!(told(code, search, text), None);
        assert_eq!(
            told(code, "grep -n take_one notes.md", "1:take_one\n"),
            None
        );
        assert!(told(code, "grep -n take_one src/a.rs", "1:fn take_one() {}\n").is_some());
        assert!(told(code, "rg -l take_one", "src/a.rs\n").is_some());
        assert_eq!(
            told(code, "ls | grep take_one", "src/a.rs:take_one\n"),
            None
        );
        assert_eq!(told(code, "cat src/a.rs", "src/a.rs:take_one\n"), None);
    }

    #[test]
    fn a_definition_has_a_keyword_or_is_a_method_of_a_script() {
        for (file, line, expected) in [
            ("a.rs", "    pub(crate) async fn take(", true),
            ("a.rs", "macro_rules! take {", true),
            ("a.rs", "fn taken() { take() }", false),
            ("a.rs", "take(|one| {", false),
            ("a.ts", "  private async take(one: T): void {", true),
            ("a.ts", "export const take = 1;", true),
            ("a.ts", "  take(() => {", false),
            ("a.ts", "  take(function () {", false),
            ("a.ts", "  return take(one, {", false),
        ] {
            assert_eq!(defines(file, line, "take"), expected, "{line}");
        }
    }

    #[test]
    fn a_shell_command_is_read_for_the_searches_in_it() {
        let command = r#"cd /w/two && LC_ALL=C grep -rn --include '*.rs' -A 3 "follow_move\|share(" src crates 2>/dev/null | grep -v test; rg -e one_a -e 'two b' | head
cat a.rs | rg not_this; git grep -n it's\ odd"#;
        let found = searches_of(command, PathBuf::from("/w"));
        let search = |pattern: &str, paths: &[&str]| Search {
            pattern: pattern.to_owned(),
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            directory: PathBuf::from("/w/two"),
        };
        let expected = [
            search(r"follow_move\|share(", &["src", "crates"]),
            search("one_a|two b", &[]),
        ];
        assert_eq!(found[..2], expected);
        // The quote is never closed.
        assert_eq!(found[2].pattern, "its\\ odd");
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn only_what_is_written_as_code_is_a_name() {
        for (pattern, expected) in [
            (
                r"follow_move\|carry::follow\b",
                &["follow_move", "follow"][..],
            ),
            (
                r"\bExit::Input\b|crate::output::Report",
                &["Exit::Input", "Report"],
            ),
            (
                "session.warn(|share\\(|\\.answer\\(",
                &["warn", "share", "answer"],
            ),
            (
                "HashMap|camelCase|(snake_case|other_one)",
                &["HashMap", "camelCase", "snake_case", "other_one"],
            ),
            ("fn share_uses|struct Search", &[]),
            ("error|TODO|Session|named twice|a.b_c|-- x_y=1", &[]),
        ] {
            assert_eq!(names(pattern), expected, "{pattern}");
        }
    }
}
