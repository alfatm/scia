//! Deleting one definition that nothing is known to use.
//!
//! That a server lists no use proves little: other crates, macros, attributes and code behind an inactive `cfg` use
//! things too, and of a file that two crates share it answers for one of them. So only what its own text shows to be out
//! of reach is deleted, a search of all sources has to find its name nowhere else, and every doubt is a refusal.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

use lspctl::ExpectedTarget;
use serde_json::{Value, json};

use crate::backend::Session;
use crate::cli::SymbolArgs;
use crate::edit::{MAX_REFERENCES, advised, complete, created, range_edit, shared_line};
use crate::navigation::{self, MAX_LINE_CHARACTERS, Occurrence, Refs};
use crate::output::{Exit, Failure, Warning};
use crate::resolve::{Target, range_unknown, resolve_named};
use crate::symbols::{Precision, Symbol, SymbolKind};

/// How many uses or mentions a refusal lists.
const SHOWN: usize = 20;

/// The attributes that make nothing else use what they stand on.
const HARMLESS: [&str; 15] = [
    "allow",
    "cfg",
    "deny",
    "deprecated",
    "derive",
    "doc",
    "expect",
    "forbid",
    "inline",
    "must_use",
    "non_exhaustive",
    "repr",
    "rustfmt::skip",
    "track_caller",
    "warn",
];

/// `checked` is the caller's word that the other places with this name do not mean this definition.
pub fn delete(
    session: &mut Session,
    target: &SymbolArgs,
    checked: bool,
) -> Result<(Value, Warning), Failure> {
    let target = resolve_named(session, target)?;
    let (file, symbol) = (&target.file, &target.symbol);
    if symbol.precision != Precision::Definition {
        return Err(range_unknown(symbol));
    }
    let source = file.snapshot.text();
    if let Some(reason) = out_of_reach(&target) {
        return Err(refused(symbol, &reason));
    }
    let lines = lines(source, &symbol.range, symbol.depth() > 0)?;

    let place = Occurrence::of(&target)?;
    let references = place.ask(session, |backend, file, at| {
        backend.references(file, at, true, MAX_REFERENCES)
    })?;
    complete(&references)?;
    let uses = navigation::uses(session, &target, &references)?;
    if !uses.declared {
        let reason = "the server does not list its own definition, so it does not know this code: it may be behind an inactive cfg, or in a file that no module names";
        return Err(refused(symbol, reason));
    }
    if uses.elsewhere > 0 {
        return Err(still_used(session, &target, &place, uses.elsewhere));
    }
    if !checked {
        nowhere_mentioned(session, &target)?;
    }

    let edit = range_edit(file, lines, String::new());
    let expected = [ExpectedTarget {
        path: file.file.clone().into(),
        digest: file.snapshot.digest().to_owned(),
    }];
    let preview = session.once(|backend| backend.preview_edit(&edit, &file.evidence, &expected));
    let result = created(session, preview.map_err(advised)?.as_ref())?;
    let warning = Warning {
        code: "delete_scope",
        message: "that nothing uses it is likely and not proven, for example when a macro puts its name together: build after the apply".to_owned(),
    };
    Ok((result, warning))
}

fn refused(symbol: &Symbol, reason: &str) -> Failure {
    let message = format!(
        "{} is not deleted: {reason}; when you know better, use an ordinary edit",
        symbol.qualified()
    );
    Failure::new("delete_refused", Exit::Conflict, message)
}

fn still_used(session: &mut Session, target: &Target, place: &Occurrence, total: usize) -> Failure {
    let options = Refs {
        limit: SHOWN,
        group: true,
        source: false,
        declaration: false,
    };
    let own = target.file.snapshot.display_lines(&target.symbol.range);
    let inside = |item: &Value| {
        let line = item["line"].as_u64().unwrap_or_default();
        let own = own.map(|(first, last)| u64::from(first)..=u64::from(last));
        item["file"] == target.file.file.as_str() && own.is_some_and(|own| own.contains(&line))
    };
    // The refusal stands without them.
    let listed = navigation::refs(session, place, &options).ok();
    let items = listed.map(|part| part.result["items"].clone());
    let items = items
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    let shown: Vec<&Value> = items.filter(|item| !inside(item)).collect();
    let message = format!(
        "{} is still used in {total} places; `scia refs` lists all of them",
        target.symbol.qualified()
    );
    Failure {
        data: json!({"total": total, "usesTruncated": shown.len() < total, "uses": shown}),
        ..Failure::new("still_used", Exit::Conflict, message)
    }
}

/// Why something may use the definition that no list of references would show; `None` when its text rules that out.
fn out_of_reach(target: &Target) -> Option<String> {
    let (file, symbol) = (&target.file, &target.symbol);
    if !file.file.ends_with(".rs") {
        return Some("only Rust is supported".to_owned());
    }
    let kinds = [
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Struct,
        SymbolKind::Enum,
        SymbolKind::Constant,
        SymbolKind::Interface,
        SymbolKind::TypeParameter,
    ];
    if symbol.is_impl_block() || !kinds.contains(&symbol.kind) {
        let kind = symbol.kind.name();
        return Some(format!(
            "only functions, types, traits and constants are deleted, and this is of the kind {kind}"
        ));
    }
    if symbol.name() == "main" {
        return Some("a program starts there".to_owned());
    }
    let around = |other: &&Symbol| {
        other.path.len() < symbol.path.len()
            && symbol.path.starts_with(&other.path)
            && other.range.start <= symbol.range.start
            && symbol.range.end <= other.range.end
    };
    let is_code = matches!(
        symbol.kind,
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Constant
    );
    let within = |other: &Symbol| {
        other != symbol
            && symbol.range.start <= other.range.start
            && other.range.end <= symbol.range.end
    };
    if is_code && file.symbols.iter().any(within) {
        return Some("it holds other items, and these can matter without a use".to_owned());
    }
    let after_name = &file.snapshot.text()[symbol.selection.end..symbol.range.end];
    let its_type = after_name.split('=').next().unwrap_or_default();
    let its_type: String = its_type.split_whitespace().collect();
    if symbol.kind == SymbolKind::Constant && its_type.contains("()") {
        return Some(
            "its type holds `()`, so it may be there for the check in its value".to_owned(),
        );
    }
    let ancestors: Vec<&Symbol> = file.symbols.iter().filter(around).collect();
    if ancestors.len() != symbol.depth() {
        return Some("what it stands in is not clear".to_owned());
    }
    for ancestor in &ancestors {
        let holds = [SymbolKind::Module, SymbolKind::Function, SymbolKind::Method];
        if ancestor.is_trait_impl() {
            return Some("the trait of its impl block asks for it".to_owned());
        }
        if !ancestor.is_impl_block() && !holds.contains(&ancestor.kind) {
            return Some(format!("{} needs it as its part", ancestor.name()));
        }
    }
    for item in ancestors.into_iter().chain([symbol]) {
        let source = file.snapshot.slice(&item.range).unwrap_or_default();
        let Some((attributes, rest)) = head(source) else {
            return Some("its attributes cannot be read".to_owned());
        };
        let unknown = attributes.iter().find(|name| !HARMLESS.contains(name));
        if let Some(name) = unknown {
            return Some(format!(
                "the attribute `{name}` may make something else use it"
            ));
        }
        if std::ptr::eq(item, symbol) && is_public(rest) {
            return Some("it is `pub`, and other crates may use it".to_owned());
        }
    }
    None
}

/// The names of the attributes before an item, and the item without them and the comments; `None` for what this does
/// not understand.
fn head(source: &str) -> Option<(Vec<&str>, &str)> {
    let mut names = Vec::new();
    let mut rest = after_comments(source)?;
    while let Some(attribute) = rest.strip_prefix("#[") {
        let end = closing_bracket(attribute)?;
        let name = attribute[..end].trim_start();
        let name_end = name.find(|next: char| !(next.is_alphanumeric() || "_:".contains(next)));
        names.push(&name[..name_end.unwrap_or(name.len())]);
        rest = after_comments(&attribute[end + 1..])?;
    }
    (!rest.starts_with('#')).then_some((names, rest))
}

fn after_comments(text: &str) -> Option<&str> {
    let mut rest = text.trim_start();
    while rest.starts_with("//") || rest.starts_with("/*") {
        let end = if rest.starts_with("//") {
            rest.find('\n')?
        } else {
            block_comment_end(rest)?
        };
        rest = rest[end..].trim_start();
    }
    Some(rest)
}

/// Rust nests them.
fn block_comment_end(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut skipped = 0;
    for (at, _) in text.char_indices() {
        if at < skipped {
            continue;
        }
        let rest = &text[at..];
        if rest.starts_with("/*") {
            depth += 1;
            skipped = at + 2;
        } else if rest.starts_with("*/") {
            depth -= 1;
            skipped = at + 2;
            if depth == 0 {
                return Some(skipped);
            }
        }
    }
    None
}

/// Where the attribute whose `#[` stands before `text` ends. Raw strings and character literals are not understood.
fn closing_bracket(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = ' ';
    for (at, character) in text.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' if !quoted && (previous == '#' || previous == 'r') => return None,
            '"' => quoted = !quoted,
            _ if quoted => {}
            '\'' => return None,
            '[' => depth += 1,
            ']' if depth == 0 => return Some(at),
            ']' => depth -= 1,
            _ => {}
        }
        previous = character;
    }
    None
}

/// Whether the item is `pub` without a limit such as `pub(crate)`.
fn is_public(item: &str) -> bool {
    item.strip_prefix("pub").is_some_and(|after| {
        let longer_word = after.starts_with(is_word);
        !longer_word && !after.trim_start().starts_with('(')
    })
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The definition with its lines, and with an empty line where two would be left together, or one at the end of a block.
fn lines(source: &str, definition: &Range<usize>, enclosed: bool) -> Result<Range<usize>, Failure> {
    let start = source[..definition.start]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let end = source[definition.end..]
        .find('\n')
        .map_or(source.len(), |at| definition.end + at + 1);
    let before = source[start..definition.start].trim_start_matches('\u{feff}');
    for (side, code) in [("before", before), ("after", &source[definition.end..end])] {
        if !code.trim().is_empty() {
            return Err(shared_line(side, code, enclosed));
        }
    }
    // The BOM is the file's.
    let start = if source[start..].starts_with('\u{feff}') {
        start + '\u{feff}'.len_utf8()
    } else {
        start
    };
    let above = source[..start].trim_start_matches('\u{feff}');
    let line_above = above.strip_suffix('\n').map(|above| {
        let line = above.rsplit('\n').next().unwrap_or_default();
        (line.trim().is_empty(), line.len() + 1)
    });
    let below = &source[end..];
    let line_below = below.split_inclusive('\n').next().unwrap_or_default();
    let gap_above = line_above.is_none_or(|(empty, _)| empty);
    if gap_above && !line_below.is_empty() && line_below.trim().is_empty() {
        return Ok(start..end + line_below.len());
    }
    let block_ends = below.is_empty() || line_below.trim_start().starts_with('}');
    match line_above {
        Some((true, length)) if block_ends => Ok(start - length..end),
        _ => Ok(start..end),
    }
}

/// Refuses when a source file of the workspace holds the name outside the definition.
fn nowhere_mentioned(session: &Session, target: &Target) -> Result<(), Failure> {
    let unread = |reason: String| {
        let message = format!("the sources could not all be searched for the name: {reason}");
        Failure::new("search_incomplete", Exit::Unavailable, message)
    };
    let root = Path::new(session.workspace());
    let name = target.symbol.name();
    let name = name.strip_prefix("r#").unwrap_or(name);
    let mut total = 0;
    let mut shown = Vec::new();
    let own_path = root.join(&target.file.file);
    let in_time = || {
        let late = || "the time ran out; raise --timeout".to_owned();
        session.has_time().then_some(()).ok_or_else(late)
    };
    for (path, shown_path) in sources(root, in_time).map_err(unread)? {
        in_time().map_err(unread)?;
        let bytes =
            std::fs::read(&path).map_err(|error| unread(format!("{}: {error}", path.display())))?;
        let text = String::from_utf8_lossy(&bytes);
        let file = shown_path.strip_prefix(root).unwrap_or(&shown_path);
        let own = (path == own_path).then_some(&target.symbol.range);
        let lines = mentions(&text, name, own);
        total += lines.len();
        let room = SHOWN - shown.len();
        shown.extend(lines.into_iter().take(room).map(|(line, text)| {
            let text: String = text.trim().chars().take(MAX_LINE_CHARACTERS).collect();
            json!({"file": file, "line": line, "text": text})
        }));
    }
    if total == 0 {
        return Ok(());
    }
    let message = format!(
        "the server knows of no use of {}, but the name stands on {total} other lines, and it does not see macro bodies, inactive cfgs, strings in attributes, or every crate that shares a file; when none of the lines means it, run this again with --mentions-checked",
        target.symbol.qualified()
    );
    Err(Failure {
        data: json!({"total": total, "mentionsTruncated": shown.len() < total, "mentions": shown}),
        ..Failure::new("still_mentioned", Exit::Conflict, message)
    })
}

/// The Rust files below `root` by their canonical paths, each with a path that leads to it. Links are followed, also out
/// of the workspace. Hidden directories and cargo's `target` are left out.
fn sources(
    root: &Path,
    in_time: impl Fn() -> Result<(), String>,
) -> Result<BTreeMap<PathBuf, PathBuf>, String> {
    let failed = |path: &Path, error: std::io::Error| format!("{}: {error}", path.display());
    let mut found = BTreeMap::new();
    let mut seen = BTreeSet::from([root.to_owned()]);
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        in_time()?;
        let entries = std::fs::read_dir(&directory).map_err(|error| failed(&directory, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| failed(&directory, error))?;
            let path = entry.path();
            let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
            let rust = path.extension().is_some_and(|extension| extension == "rs");
            let canonical = match path.canonicalize() {
                Ok(canonical) => canonical,
                // A link to nothing.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(failed(&path, error)),
            };
            let directory = canonical.is_dir();
            let built = path.join("CACHEDIR.TAG").is_file();
            if directory && !hidden && !built {
                let new = seen.insert(canonical);
                if new {
                    directories.push(path);
                }
            } else if !directory && rust {
                found.entry(canonical).or_insert(path);
            }
        }
    }
    Ok(found)
}

/// The lines that hold the name as a word outside `definition`, with their numbers from 1.
fn mentions<'a>(
    source: &'a str,
    name: &str,
    definition: Option<&Range<usize>>,
) -> Vec<(usize, &'a str)> {
    let is_mention = |at: usize| {
        let before = source[..at].chars().next_back();
        let after = source[at + name.len()..].chars().next();
        let inside = definition.is_some_and(|definition| definition.contains(&at));
        !inside && ![before, after].into_iter().flatten().any(is_word)
    };
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let mut places = line.match_indices(name);
        if places.any(|(at, _)| is_mention(start + at)) {
            lines.push((index + 1, line));
        }
        start += line.len();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_are_named_and_what_is_not_understood_is_refused() {
        let table = [
            ("fn a() {}", Some((vec![], "fn a() {}"))),
            (
                "/// Doc.\n// #[no]\n#[inline]\n/* /* */ #[no] */ #[ cfg(any(a, b = \"]\"))]\npub fn a",
                Some((vec!["inline", "cfg"], "pub fn a")),
            ),
            (
                "#[unsafe(no_mangle)] #[tokio::main] #[doc = \"\\\"]\"] fn a",
                Some((vec!["unsafe", "tokio::main", "doc"], "fn a")),
            ),
            ("#[doc = r\"]\"] fn a", None),
            ("#[doc = r#\"]\"#] fn a", None),
            ("#[a = ']'] fn a", None),
            ("#[inline fn a", None),
            ("# [no_mangle] fn a", None),
            ("/* fn a", None),
        ];
        for (source, expected) in table {
            assert_eq!(head(source), expected, "{source}");
        }
    }

    #[test]
    fn only_a_pub_without_a_limit_is_public() {
        for public in ["pub fn a", "pub\nfn a", "pub/* */ fn a"] {
            assert!(is_public(public), "{public}");
        }
        for own in ["fn a", "pub(crate) fn a", "pub (super) fn a", "public! {}"] {
            assert!(!is_public(own), "{own}");
        }
    }

    /// The source without what `[` and `]` mark.
    fn without(marked: &str) -> Result<String, &'static str> {
        let start = marked.find('[').unwrap();
        let end = marked.find(']').unwrap() - 1;
        let mut source = marked.replace(['[', ']'], "");
        let range = lines(&source, &(start..end), true).map_err(|failure| failure.code)?;
        source.replace_range(range, "");
        Ok(source)
    }

    #[test]
    fn a_definition_goes_with_its_lines_and_leaves_one_gap() {
        let table = [
            ("a\n[f\n}]\nb\n", "a\nb\n"),
            ("a\n\n[f]\n\nb\n", "a\n\nb\n"),
            ("a\r\n\r\n  [f]\r\n\r\nb\r\n", "a\r\n\r\nb\r\n"),
            ("a\n[f]\n\nb\n", "a\n\nb\n"),
            ("a\n\n[f]\nb\n", "a\n\nb\n"),
            // First and last in the file or in a block.
            ("[f]\n\nb\n", "b\n"),
            ("\u{feff}[f]\n\nb\n", "\u{feff}b\n"),
            ("a\n\n[f]\n", "a\n"),
            ("a\n\n[f]", "a\n"),
            ("{\n  a\n\n  [f]\n}\n", "{\n  a\n}\n"),
            ("{\n  [f]\n}\n", "{\n}\n"),
            ("[f]", ""),
        ];
        for (marked, expected) in table {
            assert_eq!(without(marked).as_deref(), Ok(expected), "{marked:?}");
        }
        for shared in ["a; [f]\n", "[f] // about a\n", "[f] }\n"] {
            assert_eq!(without(shared), Err("shared_line"), "{shared:?}");
        }
    }

    #[test]
    fn a_mention_is_the_whole_name_outside_the_definition() {
        let source = "// f\nfn f() { f() }\nfn ff() {}\n// f_ and яf\nm!(f, f);\n\"f\"; r#f";
        let start = source.find("fn f()").unwrap();
        let definition = start..start + "fn f() { f() }".len();
        let numbers = |definition| -> Vec<usize> {
            let lines = mentions(source, "f", definition);
            lines.into_iter().map(|(number, _)| number).collect()
        };
        assert_eq!(numbers(Some(&definition)), [1, 5, 6]);
        assert_eq!(numbers(None), [1, 2, 5, 6]);
    }

    #[cfg(unix)]
    #[test]
    fn built_and_hidden_sources_are_not_searched() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        for file in [
            "src/a.rs",
            "b.rs",
            "b.txt",
            ".git/c.rs",
            "target/debug/d.rs",
        ] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        // Not even a tag in the root hides the project.
        for directory in ["target", "."] {
            std::fs::write(root.join(directory).join("CACHEDIR.TAG"), "").unwrap();
        }
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("e.rs"), "").unwrap();
        for (target, link) in [
            (elsewhere.path(), "linked"),
            (root, "src/loop"),
            (Path::new("nowhere"), "dangling.rs"),
        ] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let found = sources(&root, || Ok(())).unwrap();
        let expected = ["b.rs", "linked/e.rs", "src/a.rs"].map(|file| root.join(file));
        let shown: BTreeSet<&PathBuf> = found.values().collect();
        assert_eq!(shown, expected.iter().collect());
        let late = || Err("late".to_owned());
        assert_eq!(sources(&root, late).unwrap_err(), "late");
    }
}
