//! `scia hint`: what the hook of Claude Code runs after a shell command or a text search. When an agent has searched the
//! code for the name of a symbol, it is told of the question to the language server that answers the same.
//!
//! An agent that knows the tools of scia goes on with `grep` all the same, because one command of a shell asks for many
//! things at once. A word in the right moment is what is left. It has to be right, or it is noise: so it is given only for
//! names that the workspace defines and that lead to one definition, and only a few times. It never blocks, asks no language server, and says
//! nothing when in doubt.
//!
//! Read on 2026-12-27: a hook also runs in subagents, with an `agent_id`, and `additionalContext` stands beside the result
//! (<https://code.claude.com/docs/en/hooks>).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::backend::enclosing_workspace;
use crate::paths;
use crate::projects::first_of_output;
use crate::setup::extensions;
use crate::text::digest;

/// For each agent of a session. Who has not followed so many follows no more, and each costs it a few lines.
const HINTS: u32 = 3;

/// Of one question to `refs`.
const NAMES: usize = 8;

/// For all searches of a command: the agent waits for the hook.
const TIME: Duration = Duration::from_secs(1);

/// The definitions of a few names are far less. Of more it would not be known which are missing.
const DEFINITIONS: u64 = 1024 * 1024;

/// Nobody writes a longer one by hand.
const PATTERN: usize = 4096;

/// Stands for the parenthesis of a call in a pattern, where others group.
const CALL: &str = "\u{1}";

/// Before the name of what they define.
const IN_RUST: [&str; 10] = [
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
];
const IN_SCRIPTS: [&str; 7] = [
    "class",
    "function",
    "interface",
    "namespace",
    "enum",
    "type",
    "const",
];

/// Before such a keyword.
const BEFORE_KEYWORD: [&str; 9] = [
    "pub", "unsafe", "extern", "const", "async", "export", "default", "declare", "abstract",
];

/// Before a method in a script, which has no keyword.
const BEFORE_METHOD: [&str; 9] = [
    "async",
    "static",
    "abstract",
    "get",
    "set",
    "public",
    "private",
    "protected",
    "override",
];

/// Before a command in the shell.
const IN_SHELL: [&str; 10] = [
    "{", "!", "time", "if", "then", "elif", "else", "while", "until", "do",
];

/// The options of `grep`, and of `rg`, that take a value.
const OF_GREP: &str = "ABCDdefm";
const OF_RG: &str = "ABCMTdefgjmrt";
const WITH_VALUE: [&str; 18] = [
    "--after-context",
    "--before-context",
    "--context",
    "--max-count",
    "--max-depth",
    "--glob",
    "--iglob",
    "--type",
    "--type-not",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--exclude-from",
    "--file",
    "--replace",
    "--sort",
    "--threads",
    "--color",
];

/// A text search that an agent has made.
#[derive(Debug, Default, PartialEq)]
struct Search {
    pattern: String,
    paths: Vec<String>,
    directory: PathBuf,
    /// It prints only the names of files, or how many lines each has.
    only_files: bool,
}

/// What a pattern looks for.
#[derive(Debug, PartialEq)]
struct Name {
    /// `follow`, or `Exit::Input` with its type.
    path: String,
    /// `registers` in `registers.push(`.
    receiver: String,
    called: bool,
}

/// A line that may define something, and the type whose block it stands in.
struct Line<'a> {
    file: &'a str,
    text: &'a str,
    within: Option<&'a str>,
    block: &'a str,
}

/// The definitions of one name.
#[derive(Default)]
struct Definitions<'a> {
    count: usize,
    /// All of them are such as the server lists by name.
    listed: bool,
    /// A field, or a variant of an enum, has the name too.
    shared: bool,
    /// One of them stands at the top level.
    at_top: bool,
    /// By type, whether the server lists its member of the name; `None` when it has several.
    within: BTreeMap<&'a str, Option<bool>>,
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
    let last = place_of(&slot, HINTS);
    let spent = last.exists();
    if spent {
        return None;
    }
    let asked = input["tool_name"].as_str().unwrap_or_default();
    if asked.starts_with("mcp__scia__") || runs_scia(&input) {
        // Who asks scia needs no reminder. Without the file it only gets one.
        let _ = OpenOptions::new().write(true).create_new(true).open(last);
        return None;
    }
    // Without an answer in time it counts as given: the next search would wait as long.
    let said = hint(&input, &project, Instant::now() + TIME).transpose()?;
    let claimed = (1..=HINTS).any(|number| {
        // Calls that end at the same time take different ones, and nothing that waits under the name is followed.
        let place = place_of(&slot, number);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(place)
            .is_ok()
    });
    let said = said.ok().filter(|_| claimed)?;
    Some(
        json!({"hookSpecificOutput": {"hookEventName": input["hook_event_name"], "additionalContext": said}}),
    )
}

/// Whether the command of a shell asks scia.
fn runs_scia(input: &Value) -> bool {
    let command = input["tool_input"]["command"].as_str().unwrap_or_default();
    let mut commands = simple_commands(command).into_iter();
    commands.any(|(words, _)| words.first().is_some_and(|program| program == "scia"))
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

/// `project` is where the MCP server of the agent works. Fails when the definitions were not found in time.
fn hint(input: &Value, project: &Path, deadline: Instant) -> Result<Option<String>, String> {
    let mut output = String::new();
    texts(&input["tool_response"], &mut output);
    let mut found = None;
    for search in searches(input) {
        let in_code = found_in_code(names(&search.pattern), &search, &output);
        let root = place(&search).and_then(|place| enclosing_workspace(&place));
        let Some(root) = root.filter(|_| !in_code.is_empty()) else {
            continue;
        };
        let left = deadline.saturating_duration_since(Instant::now());
        let defined = defined(&root, &in_code, left)?;
        if !defined.is_empty() {
            found = Some((defined, root));
            break;
        }
    }
    let Some((names, root)) = found else {
        return Ok(None);
    };
    let elsewhere = enclosing_workspace(project).is_none_or(|own| own != root);
    let workspace = if elsewhere {
        format!(", \"workspace\": {}", json!(root))
    } else {
        String::new()
    };
    let symbol = json!(names.join("|"));
    let quoted: Vec<String> = names
        .iter()
        .map(|name| format!("`{}`", name.trim_matches(['/', '('])))
        .collect();
    let quoted = quoted.join(", ");
    let (are, their) = match names.len() {
        1 => ("is a symbol", "its uses"),
        _ => ("are symbols", "the uses of each"),
    };
    Ok(Some(format!(
        "{quoted} {are} defined in this code. A text search cannot tell {their} from other things of the same name; the \
         language server can. The scia tool `refs` with {{\"symbol\": {symbol}{workspace}}} lists {their}, with the line. \
         Keep text search for strings, comments and docs."
    )))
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
            only_files: given["output_mode"] != "content",
        }],
        Some("Bash") => searches_of(&text("command"), directory),
        _ => Vec::new(),
    }
}

/// The searches of a shell command, but not those that only filter what another one prints.
fn searches_of(command: &str, directory: PathBuf) -> Vec<Search> {
    // `None` after a change that is not understood: nothing is said of what is searched then.
    let mut directory = Some(directory);
    let mut searches = Vec::new();
    let mut outside = Vec::new();
    for (words, piped) in simple_commands(command) {
        let words = words.iter().map(String::as_str);
        let words = words.skip_while(|word| word.contains('=') || IN_SHELL.contains(word));
        let words: Vec<&str> = words.collect();
        let (arguments, valued) = match words.as_slice() {
            ["("] => {
                outside.push(directory.clone());
                continue;
            }
            [")"] => {
                // What a subshell does to its directory ends with it.
                directory = outside.pop().unwrap_or(directory);
                continue;
            }
            ["cd" | "pushd", to] => {
                let to = Some(to).filter(|to| !to.starts_with(['-', '+']));
                directory = directory.zip(to).map(|(from, to)| entered(from, to));
                continue;
            }
            ["cd" | "pushd" | "popd", ..] => {
                directory = None;
                continue;
            }
            ["git", "grep", arguments @ ..] => (arguments, OF_GREP),
            [program, arguments @ ..] => match program.rsplit('/').next() {
                Some("grep" | "egrep" | "fgrep" | "ugrep") => (arguments, OF_GREP),
                Some("rg") => (arguments, OF_RG),
                _ => continue,
            },
            [] => continue,
        };
        let directory = directory.clone().filter(|_| !piped);
        searches.extend(directory.map(|directory| search_of(arguments, valued, directory)));
    }
    searches
}

/// `valued` are the letters of the options that take a value.
fn search_of(arguments: &[&str], valued: &str, directory: PathBuf) -> Search {
    let mut search = Search {
        directory,
        ..Search::default()
    };
    let (mut plain, mut patterns) = (Vec::new(), Vec::new());
    let mut arguments = arguments.iter().copied();
    while let Some(argument) = arguments.next() {
        if let Some(long) = argument.strip_prefix("--") {
            search.only_files |= matches!(long, "files-with-matches" | "count" | "name-only");
            if long == "regexp" {
                patterns.extend(arguments.next());
            } else if WITH_VALUE.contains(&argument) {
                arguments.next();
            }
        } else if let Some(letters) = argument.strip_prefix('-') {
            // The rest of the word is the value of the first letter that takes one, or else the next word.
            let at = letters.find(|letter| valued.contains(letter));
            let (flags, option) = letters.split_at(at.unwrap_or(letters.len()));
            search.only_files |= flags.contains(['l', 'c']);
            let value = match option.get(1..) {
                None => None,
                Some("") => arguments.next(),
                joined => joined,
            };
            patterns.extend(value.filter(|_| option.starts_with('e')));
        } else {
            plain.push(argument.to_owned());
        }
    }
    let first = usize::from(patterns.is_empty()).min(plain.len());
    search.paths = plain.split_off(first);
    patterns.extend(plain.iter().map(String::as_str));
    search.pattern = patterns.join("|");
    search
}

/// The words of each simple command, and whether it reads what the one before it prints. A parenthesis is a command of
/// its own. What this does not understand, such as `$(…)`, only makes words that name nothing.
fn simple_commands(command: &str) -> Vec<(Vec<String>, bool)> {
    let mut commands = Vec::new();
    let (mut words, mut word, mut piped) = (Vec::new(), None::<String>, false);
    // The word that is being read is where a `>` leads.
    let mut target = false;
    let end = |words: &mut Vec<String>, word: &mut Option<String>, target: &mut bool| {
        let ended = word.take();
        let is_target = *target && ended.is_some();
        *target &= !is_target;
        words.extend(ended.filter(|_| !is_target));
    };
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
                        _ if escaped && !matches!(next, '"' | '\\' | '$' | '`' | '\n') => {
                            word.push('\\');
                        }
                        _ => {}
                    }
                    if !(escaped && next == '\n') {
                        word.push(next);
                    }
                    escaped = false;
                }
            }
            // The command goes on in the next line.
            '\\' => {
                let next = characters.next().filter(|next| *next != '\n');
                if let Some(next) = next {
                    word.get_or_insert_default().push(next);
                }
            }
            '#' if word.is_none() => while characters.next_if(|next| *next != '\n').is_some() {},
            ' ' | '\t' => end(&mut words, &mut word, &mut target),
            '>' | '<' => {
                // Before it stands a number at most, as in `2>`.
                let number = |word: &String| word.bytes().all(|byte| byte.is_ascii_digit());
                word = word.filter(|word| !number(word));
                end(&mut words, &mut word, &mut target);
                while characters
                    .next_if(|next| matches!(next, '>' | '<' | '&' | '|'))
                    .is_some()
                {}
                target = true;
            }
            '&' if characters.peek() == Some(&'>') => {}
            '|' | '&' | ';' | '\n' | '(' | ')' => {
                end(&mut words, &mut word, &mut target);
                target = false;
                let doubled = characters.next_if_eq(&character).is_some();
                let after_one = !words.is_empty();
                if after_one {
                    commands.push((std::mem::take(&mut words), piped));
                }
                if matches!(character, '(' | ')') {
                    let times = 1 + usize::from(doubled);
                    let parenthesis = (vec![character.to_string()], false);
                    commands.extend(std::iter::repeat_n(parenthesis, times));
                }
                let of_errors = character == '|' && !doubled;
                if of_errors {
                    characters.next_if_eq(&'&');
                }
                // A line may end after a `|`.
                if after_one || character != '\n' {
                    piped = of_errors;
                }
            }
            _ => word.get_or_insert_default().push(character),
        }
    }
    end(&mut words, &mut word, &mut target);
    if !words.is_empty() {
        commands.push((words, piped));
    }
    commands
}

/// Where `cd` leads. The hook may be told of the directory that the command has already gone to.
fn entered(directory: PathBuf, to: &str) -> PathBuf {
    let entered = joined(&directory, to);
    let exists = entered.is_dir();
    if !exists && directory.ends_with(to) {
        return directory;
    }
    entered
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
    // What the shell fills in begins somewhere in the directory before it.
    let given = first.find(['*', '?', '[', '{']).map_or(first, |at| {
        let start = first[..at].rfind('/').map_or(0, |slash| slash + 1);
        &first[..start]
    });
    let place = paths::canonical(&joined(&search.directory, given)).ok()?;
    let directory = place.is_dir();
    if directory {
        return Some(place);
    }
    place.parent().map(Path::to_owned)
}

/// The names whose uses a pattern looks for: `follow_move\|carry::(Lift|Drop)` has all three. Not of `fn share`, which
/// finds only the definition. A word that may as well be one of a text counts when it is written as a call: `share(`.
fn names(pattern: &str) -> Vec<Name> {
    let mut names: Vec<Name> = Vec::new();
    if pattern.len() > PATTERN {
        return names;
    }
    // Which of `(` and `\(` is a group depends on the notation.
    let (escaped, bare) = if pattern.contains("\\|") {
        (["(", ")"], [CALL, ""])
    } else {
        ([CALL, ""], ["(", ")"])
    };
    let parts: Vec<String> = pattern
        .split("\\(")
        .map(|part| part.replace('(', bare[0]))
        .collect();
    let parts: Vec<String> = parts
        .join(escaped[0])
        .split("\\)")
        .map(|part| part.replace(')', bare[1]))
        .collect();
    let mut plain = parts.join(escaped[1]);
    for escape in ["\\b", "\\<", "\\>", "\\s*", "\\s+", "\\", "?:"] {
        plain = plain.replace(escape, "");
    }
    for part in alternatives(plain) {
        let part = part.trim_start_matches(['^', '(', ' ']);
        let part = part.trim_end_matches(['$', ')', ' ']);
        let (written, called) = match part.split_once(CALL) {
            Some((written, _)) => (written, true),
            None => (part, part.ends_with('(') || part.starts_with('.')),
        };
        let written = written.trim_end_matches(['(', ' ']);
        // Of `session.warn(` the method.
        let (before, written) = match written.rsplit_once('.') {
            Some((before, method)) if called => (before, method),
            _ => ("", written),
        };
        // A module is no part of a symbol's path.
        let starts = written.match_indices("::").map(|(at, _)| at + 2);
        let mut starts = [0].into_iter().chain(starts);
        let is_type = |at: &usize| {
            let rest = &written[*at..];
            rest.starts_with(|first: char| first.is_ascii_uppercase())
                && !rest.starts_with("Self::")
        };
        let start = starts.find(is_type);
        let path = start.map_or_else(|| last(written), |start| &written[start..]);
        let as_code = called || written.contains("::") || looks_like_code(path);
        if as_code && is_path(path) && !names.iter().any(|known| known.path == path) {
            names.push(Name {
                path: path.to_owned(),
                receiver: before.rsplit('.').next().unwrap_or_default().to_owned(),
                called,
            });
        }
        if names.len() == NAMES {
            break;
        }
    }
    names
}

/// What a pattern finds one or the other of: `a.(b|c)(|d` is `a.b(`, `a.c(` and `d`. A parenthesis that is never closed
/// stands for itself.
fn alternatives(pattern: String) -> Vec<String> {
    let mut all = Vec::new();
    let mut waiting = vec![pattern];
    while let Some(pattern) = waiting.pop() {
        let Some((start, end)) = first_choice(&pattern) else {
            all.extend(pattern.split('|').map(str::to_owned));
            continue;
        };
        let from = pattern[..start].rfind('|').map_or(0, |at| at + 1);
        let to = end
            + 1
            + bars(&pattern[end + 1..])
                .next()
                .unwrap_or(pattern.len() - end - 1);
        let (before, within, after) = (
            &pattern[from..start],
            &pattern[start + 1..end],
            &pattern[end + 1..to],
        );
        // The last of them is the next to be taken.
        waiting.extend(pattern.get(to + 1..).map(str::to_owned));
        let ends = bars(within).chain([within.len()]);
        let starts = [0].into_iter().chain(bars(within).map(|at| at + 1));
        let choices: Vec<&str> = starts
            .zip(ends)
            .map(|(from, to)| &within[from..to])
            .collect();
        let choices = choices.iter().rev();
        waiting.extend(choices.map(|one| format!("{before}{one}{after}")));
        waiting.extend(from.checked_sub(1).map(|end| pattern[..end].to_owned()));
        if waiting.len() + all.len() > 10 * NAMES {
            break;
        }
    }
    all
}

/// The first outer pair of parentheses with a choice in it.
fn first_choice(pattern: &str) -> Option<(usize, usize)> {
    let mut open = Vec::new();
    let mut pairs = Vec::new();
    for (at, byte) in pattern.bytes().enumerate() {
        match byte {
            b'(' => open.push(at),
            b')' => pairs.extend(open.pop().map(|start| (start, at))),
            _ => {}
        }
    }
    let of_several = pairs
        .into_iter()
        .filter(|(start, end)| pattern[*start..*end].contains('|'));
    of_several.min()
}

/// Where a `|` stands that is in no parentheses.
fn bars(pattern: &str) -> impl Iterator<Item = usize> {
    let mut depth = 0_usize;
    pattern.bytes().enumerate().filter_map(move |(at, byte)| {
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        (byte == b'|' && depth == 0).then_some(at)
    })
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
fn found_in_code(names: Vec<Name>, search: &Search, output: &str) -> Vec<Name> {
    let is_code = |file: &str| extensions().iter().any(|own| file.ends_with(own));
    // Of one file `grep` does not repeat the name.
    let one_file = !search.paths.is_empty() && search.paths.iter().all(|path| is_code(path));
    let mut found = vec![false; names.len()];
    // Whether the lines below the name of a file are of code.
    let mut below = false;
    for line in output.lines() {
        let line = paths::without_drive(line);
        let (file, rest) = line.split_once(':').unwrap_or((line, ""));
        if rest.is_empty() && file.contains('.') && !file.contains(' ') {
            below = is_code(file);
        }
        // Which name was found in the file is not said.
        let counted = rest.bytes().all(|byte| byte.is_ascii_digit()) && rest != "0";
        let any = search.only_files && is_code(file) && counted;
        if !any && !is_code(file) && !one_file && !below {
            continue;
        }
        for (found, name) in found.iter_mut().zip(&names) {
            *found |= any || holds(line, last(&name.path));
        }
    }
    let found = names.into_iter().zip(found).filter(|(_, found)| *found);
    found.map(|(name, _)| name).collect()
}

/// Whether the text has it as a whole word.
fn holds(text: &str, name: &str) -> bool {
    text.split(|character| !is_of_name(character))
        .any(|word| word == name)
}

/// The paths of those that `refs` can answer for, each with one definition: more would make its answer only a list of them.
/// A method that several types have gets the type that the pattern tells of.
fn defined(root: &Path, names: &[Name], time: Duration) -> Result<Vec<String>, String> {
    let words = |of_types: bool| {
        let words = names.iter().flat_map(|name| name.path.split("::"));
        let words = words.filter(|word| !of_types || starts_upper(word));
        words.collect::<Vec<&str>>().join("|")
    };
    let (all, variants) = (words(false), words(true));
    let keywords = [&IN_RUST[..], &IN_SCRIPTS[..]].concat().join("|");
    let mut patterns = vec![
        format!("(^|[^[:alnum:]_])({keywords})[[:space:]]+({all})([^[:alnum:]_]|$)"),
        format!("^[[:space:]]*([a-z]+[[:space:]]+)*({all})[(<](.*[{{])?[[:space:]]*$"),
    ];
    if !variants.is_empty() {
        patterns.push(format!("^[[:space:]]+({variants})[[:space:]]*([,({{=]|$)"));
    }
    patterns.push(format!(
        "^[[:space:]]+(pub(\\([a-z]+\\))?[[:space:]]+)?({all}):[[:space:]]"
    ));
    let mut git = Command::new("git");
    git.args(["-c", "core.fsmonitor=false"]);
    // Above what it finds in a block it shows the line that opens the block: the last that is not indented, also where the
    // project has chosen the rules of a language, by which it would be the function before.
    for language in ["rust", "javascript", "typescript"] {
        let rule = format!("diff.{language}.xfuncname=^[[:alpha:]_$].*");
        git.args(["-c", &rule]);
    }
    git.args(["grep", "--untracked", "-p"]);
    git.args(["-zIE", "--no-color", "--no-ignore-case", "--no-line-number"]);
    git.args(patterns.iter().flat_map(|pattern| ["-e", pattern]));
    git.arg("--");
    git.args(extensions().iter().map(|extension| format!("*{extension}")));
    git.arg(":(exclude,glob)**/node_modules/**");
    let found = first_of_output(git.current_dir(root), DEFINITIONS, time)?;
    if found.len() as u64 == DEFINITIONS {
        return Ok(Vec::new());
    }
    let found = String::from_utf8_lossy(&found);
    let mut block = ("", "");
    let lines = found.lines().filter_map(|line| line.split_once('\0'));
    let lines: Vec<Line> = lines
        .map(|(file, text)| {
            if !text.starts_with([' ', '\t']) {
                block = (file, text);
            }
            let opens = (block.0 == file).then_some(block.1);
            Line {
                file,
                text,
                within: opens.and_then(type_of),
                block: opens.unwrap_or_default(),
            }
        })
        .collect();

    let found: Vec<Definitions> = names
        .iter()
        .map(|name| Definitions::of(last(&name.path), &lines))
        .collect();
    // The types that have all methods of which there are several.
    let several = names.iter().zip(&found);
    let several = several.filter(|(name, found)| found.count > 1 && name.called);
    let owners: Vec<BTreeSet<&str>> = several.map(|(_, found)| found.owners().collect()).collect();
    let common: Vec<&str> = match owners.as_slice() {
        [first, _, ..] => {
            let in_all = |types: &&str| owners.iter().all(|other| other.contains(types));
            first.iter().copied().filter(in_all).collect()
        }
        _ => Vec::new(),
    };
    let only = <[&str; 1]>::try_from(common.as_slice()).ok();
    let known = names.iter().zip(&found).filter_map(|(name, found)| {
        let call = if name.called { "(" } else { "" };
        let path = &name.path;
        if let Some((types, _)) = path.rsplit_once("::") {
            let one = found.within.get(types) == Some(&Some(true));
            return one.then(|| format!("{path}{call}"));
        }
        if found.count == 1 && !found.listed {
            return None;
        }
        if found.count == 1 {
            // Of a struct and a variant with its name, and of a method and its field.
            return Some(match (found.shared, starts_upper(path)) {
                (false, _) => format!("{path}{call}"),
                (true, true) if found.at_top => format!("/{path}"),
                (true, true) => return None,
                (true, false) => format!("{path}("),
            });
        }
        let receiver = name.receiver.replace('_', "");
        let mut types = found.owners().filter(|_| name.called);
        let told = types.find(|types| receiver.eq_ignore_ascii_case(types));
        told.or(only.map(|[only]| only).filter(|_| name.called))
            .map(|types| format!("{types}::{path}{call}"))
    });
    Ok(known.collect())
}

impl<'a> Definitions<'a> {
    fn of(name: &str, lines: &[Line<'a>]) -> Self {
        let mut found = Self {
            listed: true,
            ..Self::default()
        };
        for line in lines {
            let start = line.text.trim_start();
            let holds = line.block.contains("struct ") || line.block.contains("enum ");
            let start = match start.strip_prefix("pub") {
                Some(rest) if rest.starts_with([' ', '(']) => {
                    rest.split_once(' ').map_or("", |(_, rest)| rest)
                }
                _ => start,
            };
            let indented = line.text.starts_with([' ', '\t']);
            let member = indented && holds && starts_with_word(start, name);
            let defines = defines(line.file, line.text, name);
            found.shared |= member;
            let listed = is_listed(line.file, line.text, line.block);
            if defines {
                found.count += 1;
                found.listed &= listed;
                found.at_top |= !indented;
            }
            let variant = member && line.block.contains("enum ") && starts_upper(name);
            if let Some(types) = line.within.filter(|_| defines || variant) {
                let member = found.within.entry(types);
                member.and_modify(|one| *one = None).or_insert(Some(listed));
            }
        }
        found
    }

    /// The types that have one member of the name, which the server lists.
    fn owners(&self) -> impl Iterator<Item = &'a str> {
        let single = self.within.iter().filter(|(_, one)| **one == Some(true));
        single.map(|(types, _)| *types)
    }
}

/// Whether the server lists by name what the line defines. Not what stands in a function, and maybe not what stands in
/// `tests` of Rust, where whole files may be switched off.
fn is_listed(file: &str, line: &str, block: &str) -> bool {
    if !file.ends_with(".rs") {
        return true;
    }
    let indent = line.len() - line.trim_start().len();
    let member = if line.starts_with('\t') { 1 } else { 4 };
    let in_function = indent > 0 && block.contains("fn ");
    let too_deep = indent > member && !block.contains("mod ");
    !in_function && !too_deep && !file.split('/').any(|part| part == "tests")
}

fn starts_upper(word: &str) -> bool {
    word.starts_with(|first: char| first.is_ascii_uppercase())
}

fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|rest| !rest.starts_with(is_of_name))
}

/// The type whose block a line opens: `Order` of `impl<T> From<T> for Order<T> {` and of `export class Order {`.
fn type_of(line: &str) -> Option<&str> {
    let implements = line.trim_start_matches("unsafe ").strip_prefix("impl");
    let named = match implements {
        Some(rest) => match rest.rsplit_once(" for ") {
            Some((_, types)) => types,
            None => without_generics(rest),
        },
        None => {
            let opens = [
                "enum ",
                "trait ",
                "struct ",
                "union ",
                "class ",
                "interface ",
            ];
            let mut names = opens.iter().filter_map(|word| line.split_once(word));
            names.next()?.1
        }
    };
    let named = named.trim_start();
    let end = named.find(|character| !is_of_name(character) && character != ':');
    // Of `trait Item: Sync` without the colon.
    let name = last(named[..end.unwrap_or(named.len())].trim_end_matches(':'));
    starts_upper(name).then_some(name)
}

/// What follows the `<…>` that a text begins with.
fn without_generics(text: &str) -> &str {
    let (mut depth, mut before) = (0_usize, ' ');
    for (at, character) in text.char_indices() {
        match character {
            '<' => depth += 1,
            // Not of `Fn() -> T`.
            '>' if before != '-' => depth = depth.saturating_sub(1),
            _ if depth == 0 => return &text[at..],
            _ => {}
        }
        before = character;
    }
    ""
}

fn defines(file: &str, line: &str, name: &str) -> bool {
    let in_rust = file.ends_with(".rs");
    let start = line.trim_start();
    if start.starts_with(['*', '/']) || start.starts_with("import ") {
        return false;
    }
    let places = line.match_indices(name).map(|(at, _)| line.split_at(at));
    places.into_iter().any(|(before, rest)| {
        let after = &rest[name.len()..];
        if before.ends_with(is_of_name) || after.starts_with(is_of_name) || before.contains("//") {
            return false;
        }
        let mut words = before.split_whitespace();
        let mut modifiers = words.clone();
        let modified = modifiers.next().is_some();
        // Not `name(one, {` and `name((one) => {`, which call it.
        let method = !in_rust
            && words.clone().all(|word| BEFORE_METHOD.contains(&word))
            && after.starts_with(['(', '<'])
            && (opens_block(after) || (after.trim() == "(" && modified));
        let keyword = words.next_back().unwrap_or_default();
        // Not of a sentence, as in "the type Order".
        let begins = words.next_back().is_none_or(|word| {
            BEFORE_KEYWORD.contains(&word)
                || word.ends_with(['{', '}', '(', ')', ']', ';', '=', '"'])
        });
        // Not of `import { type Order }`.
        let whole = in_rust || keyword != "type" || after.trim_start().starts_with(['=', '<']);
        let keywords = if in_rust {
            &IN_RUST[..]
        } else {
            &IN_SCRIPTS[..]
        };
        method || (keywords.contains(&keyword) && begins && whole)
    })
}

/// Whether a `{` ends the text after the last parenthesis of it is closed.
fn opens_block(text: &str) -> bool {
    let Some(head) = text.trim_end().strip_suffix('{') else {
        return false;
    };
    head.matches('(').count() == head.matches(')').count()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// A repository with this text in `src/a.rs`, and what `hint` says of `command`, which has printed `output`.
    fn told(code: &str, command: &str, output: &str) -> Option<String> {
        let directory = tempfile::tempdir().unwrap();
        let root = paths::canonical(directory.path()).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), code).unwrap();
        fs::write(root.join(".gitattributes"), "*.rs diff=rust\n").unwrap();
        fs::write(root.join("notes.md"), "take_one and take_two\n").unwrap();
        let git = Command::new("git").arg("init").current_dir(&root).output();
        assert!(git.unwrap().status.success());
        let input = json!({
            "cwd": root,
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_response": {"stdout": output, "stderr": "", "interrupted": false},
        });
        let told = |project: &Path| hint(&input, project, Instant::now() + TIME * 10).unwrap();
        let (here, from_outside) = (told(&root), told(Path::new("/")));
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
        assert!(told(code, "rg -l take_one s*c/a", "src/a.rs\n").is_some());
        assert_eq!(
            told(code, "ls | grep take_one", "src/a.rs:take_one\n"),
            None
        );
        assert_eq!(told(code, "cat src/a.rs", "src/a.rs:take_one\n"), None);
        // Files without a match, and those that another command lists.
        assert!(told(code, "grep -rc take_one .", "./src/a.rs:2\n").is_some());
        assert_eq!(told(code, "grep -rc take_one .", "./src/a.rs:0\n"), None);
        assert_eq!(told(code, "grep -rn take_one .; ls src", "a.rs\n"), None);
        // Under the name of its file.
        assert!(told(code, "rg --heading take_one", "src/a.rs\n1:take_one()\n").is_some());
        assert_eq!(
            told(code, "rg --heading take_one", "notes.md\n1:take_one\n"),
            None
        );
    }

    #[test]
    fn a_method_of_several_types_is_named_with_the_type_that_the_search_tells_of() {
        let code = "\
pub struct Registers;
impl Registers {
    pub fn write(&mut self) {}
    pub fn push(&mut self) {}
}
struct TreeView<T>(T);
impl<T: Fn() -> bool> TreeView<T> {
    fn push(&self) {}
    fn new() {}
}
impl From<Registers> for TreeView<u8> {
    fn from(_: Registers) {}
}
fn outer() {
    fn within() {}
}
struct Log;
impl Log {
    fn write(&self) {}
}
enum Exit {
    Wrong,
    Input(u8),
    HeadMove(HeadMove),
}
struct HeadMove {
    pub(crate) wide_px: u8,
}
impl HeadMove {
    fn wide_px(&self) {}
}
fn twice_here() {}
trait Shown: Sync {
    fn shown(&self) {}
}
fn other() {
    fn twice_here() {}
}
";
        let named = |pattern: &str, line: &str| {
            let command = format!("grep -rnE '{pattern}' src");
            let said = told(code, &command, &format!("src/a.rs:1:{line}\n"))?;
            let (_, symbol) = said.split_once("{\"symbol\": \"")?;
            let (symbol, _) = symbol.split_once('"')?;
            Some(symbol.to_owned())
        };
        for (pattern, line, expected) in [
            (
                r"registers\s*\.\s*(write|push)\s*\(",
                "registers.push(); a.write()",
                "Registers::write(|Registers::push(",
            ),
            (r"tree_view\.push\(", "tree_view.push()", "TreeView::push("),
            // Only one type has both.
            (
                r"\.(push|write)\(",
                "one.push(two.write())",
                "Registers::push(|Registers::write(",
            ),
            // The struct and not the variant, the method and not the field.
            (r"HeadMove", "HeadMove", "/HeadMove"),
            (r"wide_px", "wide_px", "wide_px("),
            (
                r"Exit::(Wrong|Input)",
                "Exit::Wrong, Exit::Input(1)",
                "Exit::Wrong|Exit::Input",
            ),
            ("Shown::shown", "Shown::shown(one)", "Shown::shown"),
            (
                r"TreeView::(new|from)",
                "TreeView::new(TreeView::from(1))",
                "TreeView::new|TreeView::from",
            ),
        ] {
            assert_eq!(named(pattern, line).as_deref(), Some(expected), "{pattern}");
        }
        // Which of them is not told, and what the type does not have.
        for (pattern, line) in [
            (r"\.push\(", "one.push()"),
            (r"vec\.push\(", "vec.push()"),
            ("Registers::new", "Registers::new()"),
            (r"within\(", "within()"),
            ("twice_here", "twice_here()"),
            ("Registers::from", "Registers::from()"),
            ("Exit::Other", "Exit::Other"),
        ] {
            assert_eq!(named(pattern, line), None, "{pattern}");
        }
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
            ("a.ts", "  public async take(", true),
            ("a.ts", "  take(", false),
            ("a.ts", "export default take({", false),
            ("a.ts", "  take(one, {", false),
            ("a.ts", "export type take = One;", true),
            ("a.ts", "import { type take } from 'one';", false),
            ("a.ts", "  type take,", false),
            ("a.rs", "/// the function fn take does", false),
            ("a.rs", "one(); // fn take", false),
            ("a.rs", "    let said = \"of the type take\";", false),
            ("a.rs", "impl A { fn take() {} }", true),
            ("a.rs", "extern \"C\" fn take();", true),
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
            only_files: false,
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
    fn a_shell_command_is_read_as_the_shell_reads_it() {
        for (command, expected) in [
            // What a subshell does to its directory ends with it.
            (
                "(cd two && git log); grep one src",
                &[("/w", "one", "src")][..],
            ),
            (
                "((cd two; grep one src)); grep -c two a",
                &[("/w/two", "one", "src"), ("/w", "two", "a")],
            ),
            ("make |& grep one", &[]),
            ("{ cd two; grep one a; }", &[("/w/two", "one", "a")]),
            ("pushd two && grep one a", &[("/w/two", "one", "a")]),
            (
                "for one in a b; do cd two; grep one a; done",
                &[("/w/two", "one", "a")],
            ),
            // Who knows where.
            ("cd && grep one a", &[]),
            ("cd - && grep one a", &[]),
            ("(cd -; grep one a); grep two a", &[("/w", "two", "a")]),
            ("make |\n  grep one", &[]),
            ("make || grep one a", &[("/w", "one", "a")]),
            (
                "true && \\\n  cd two && grep \\\n  one a",
                &[("/w/two", "one", "a")],
            ),
            (
                "# it's here\ngrep one a # and \"there",
                &[("/w", "one", "a")],
            ),
            ("grep '\\<one\\>' a", &[("/w", "\\<one\\>", "a")]),
            ("grep 'a > b' a 2>&1 >/dev/null", &[("/w", "a > b", "a")]),
            ("grep one a &> all", &[("/w", "one", "a")]),
            ("grep > all one a", &[("/w", "one", "a")]),
            ("grep -rnA 3 one a", &[("/w", "one", "a")]),
            ("grep -rnA3 one a", &[("/w", "one", "a")]),
            (
                "grep --exclude-dir target -rne one a",
                &[("/w", "one", "a")],
            ),
            ("grep -rneone a", &[("/w", "one", "a")]),
            ("rg -t rust one a", &[("/w", "one", "a")]),
            ("grep -r one a", &[("/w", "one", "a")]),
        ] {
            let found = searches_of(command, PathBuf::from("/w"));
            let found: Vec<(&Path, &str, &str)> = found
                .iter()
                .map(|search| {
                    let directory = search.directory.as_path();
                    (directory, search.pattern.as_str(), search.paths[0].as_str())
                })
                .collect();
            let expected = expected.iter();
            let expected: Vec<(&Path, &str, &str)> = expected
                .map(|(directory, pattern, path)| (Path::new(*directory), *pattern, *path))
                .collect();
            assert_eq!(found, expected, "{command}");
        }
        for (command, only_files) in [
            ("grep -rl one", true),
            ("rg --count one", true),
            ("grep -rnA 3 -e local one", false),
        ] {
            let found = searches_of(command, PathBuf::new());
            assert_eq!(found[0].only_files, only_files, "{command}");
        }
    }

    #[test]
    fn only_what_is_written_as_code_is_a_name() {
        for (pattern, expected) in [
            (
                r"follow_move\|carry::follow\b",
                &["follow_move", "follow"][..],
            ),
            (
                r"registers\s*\.\s*(push|first)\s*\(|(?:A|B)::(c|d)|share\(|last_one",
                &[
                    "push", "first", "A::c", "A::d", "B::c", "B::d", "share", "last_one",
                ],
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
            let found = names(pattern);
            let found: Vec<&str> = found.iter().map(|name| name.path.as_str()).collect();
            assert_eq!(found, expected, "{pattern}");
        }
        assert_eq!(names("cx.registers.push(")[0].receiver, "registers");
        assert_eq!(names(&"(a|b)".repeat(500)), []);
    }
}
