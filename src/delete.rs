//! Deleting one definition that nothing is known to use.
//!
//! That a server lists no use proves little: other crates, macros, attributes and code behind an inactive `cfg` use
//! things too, and of a file that two crates share it answers for one of them. So only what its own text shows to be out
//! of reach is deleted, a search of all sources has to find its name nowhere else, and every doubt is a refusal.

use std::ops::Range;
use std::path::Path;

use lspctl::ExpectedTarget;
use serde_json::{Value, json};

use crate::backend::{Answer, Session};
use crate::cli::SymbolArgs;
use crate::delete_in_script::{self, Removable, removable};
use crate::edit::{MAX_REFERENCES, advised, complete, created, range_edit, shared_line};
use crate::mentions::{Mentions, SHOWN, is_word};
use crate::navigation::{self, Occurrence, Refs};
use crate::output::{Exit, Failure, Warning};
use crate::pages::Page;
use crate::paths;
use crate::projects::is_rust;
use crate::resolve::{Target, range_unknown, resolve_named};
use crate::rust_text::{Unread, sources, steady};
use crate::symbols::{Precision, Symbol, SymbolKind};
use crate::unresolved::Shown;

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
    let removable = if is_rust(&file.file) {
        out_of_reach(&target).map_or(Ok(None), Err)
    } else {
        removable(&target).map(Some)
    };
    let removable = removable.map_err(|reason| refused(symbol, &reason))?;
    let own = removable.as_ref().map_or(&symbol.range, |own| &own.range);
    let lines = lines(file.snapshot.text(), own, symbol.depth() > 0)?;

    let place = Occurrence::of(&target)?;
    if let Some(removable) = &removable {
        unused_in_scripts(session, &target, removable, &place, checked)?;
    } else {
        let references = place.ask(session, |backend, file, at| {
            backend.references(file, at, true, MAX_REFERENCES)
        })?;
        unused(session, &target, own, &place, &references)?;
        if !checked {
            nowhere_mentioned(session, &target)?;
        }
    }

    let edit = range_edit(file, lines, String::new());
    let expected = [ExpectedTarget {
        path: file.file.clone().into(),
        digest: file.snapshot.digest().to_owned(),
    }];
    let preview = session.once(|backend| backend.preview_edit(&edit, &file.evidence, &expected));
    let result = created(session, preview.map_err(advised)?.as_ref())?;
    let message = match &removable {
        None => {
            "that nothing uses it is likely and not proven, for example when a macro puts its name together: build after the apply"
        }
        Some(own) if own.exported => {
            "that nothing uses it is likely and not proven: it is exported, and what is outside of this workspace, or takes it by a name that is put together, is not known; `apply --diagnostics` tells what no longer compiles"
        }
        Some(_) => {
            "that nothing uses it is likely and not proven, for example when its name is put together: `apply --diagnostics` tells what no longer compiles"
        }
    };
    let warning = Warning {
        code: "delete_scope",
        message: message.to_owned(),
    };
    Ok((result, warning))
}

/// Refuses when the server knows a use, or does not know the definition itself.
fn unused(
    session: &mut Session,
    target: &Target,
    own: &Range<usize>,
    place: &Occurrence,
    references: &Answer,
) -> Result<(), Failure> {
    complete(references)?;
    let uses = navigation::uses(session, target, own, references)?;
    if !uses.declared {
        let reason = if is_rust(&target.file.file) {
            "the server does not list its own definition, so it does not know this code: it may be behind an inactive cfg, or in a file that no module names"
        } else {
            "the server does not list its own definition, so it does not know this code"
        };
        return Err(refused(&target.symbol, reason));
    }
    if uses.elsewhere > 0 {
        return Err(still_used(session, target, own, place, uses.elsewhere));
    }
    Ok(())
}

fn unused_in_scripts(
    session: &mut Session,
    target: &Target,
    removable: &Removable,
    place: &Occurrence,
    checked: bool,
) -> Result<(), Failure> {
    let everywhere = place.ask_everywhere(session, false, |backend, file, at| {
        backend.references(file, at, true, MAX_REFERENCES)
    })?;
    unused(session, target, &removable.range, place, &everywhere.answer)?;
    let whole = if removable.exported {
        let whole = delete_in_script::taken_whole(session, target, removable.last)?;
        whole.map_err(|reason| refused(&target.symbol, &reason))?
    } else {
        Vec::new()
    };
    if checked {
        return Ok(());
    }
    let mentions =
        delete_in_script::mentions(session, target, removable, place, &everywhere, &whole)?;
    if mentions.total == 0 {
        return Ok(());
    }
    let last = if removable.last {
        " (nothing else is exported there, so without it the file is no module)"
    } else {
        ""
    };
    let message = format!(
        "the server knows of no use of {}, but {} other lines may mean it: they hold the name, or take all that its file exports{last}, and it does not see a use through a value of type `any`, by a string, or in a file that it does not read; when none of the lines means it, run this again with --mentions-checked",
        target.symbol.qualified(),
        mentions.total
    );
    Err(mentions.refusal(message))
}

fn refused(symbol: &Symbol, reason: &str) -> Failure {
    let message = format!(
        "{} is not deleted: {reason}; when you know better, use an ordinary edit",
        symbol.qualified()
    );
    Failure::new("delete_refused", Exit::Conflict, message)
}

fn still_used(
    session: &mut Session,
    target: &Target,
    own: &Range<usize>,
    place: &Occurrence,
    total: usize,
) -> Failure {
    let options = Refs {
        count: false,
        page: Page::first(SHOWN),
        within: None,
        group: true,
        source: false,
        // One server takes `export { a } from` for one.
        declaration: true,
        unresolved: Shown::USUAL,
    };
    let own = target.file.snapshot.display_lines(own);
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
    let block_ends = below.is_empty()
        || line_below.trim_start().starts_with('}')
        || line_below.trim_start().starts_with("</");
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
    let own_path = root.join(&target.file.file);
    let in_time = || {
        let late = || "the time ran out; raise --timeout".to_owned();
        session.has_time().then_some(()).ok_or_else(late)
    };
    let search = || {
        let mut mentions = Mentions::default();
        for (path, shown_path) in sources(root, in_time)? {
            in_time()?;
            let bytes = std::fs::read(&path).map_err(|error| Unread::new(&path, &error))?;
            let text = String::from_utf8_lossy(&bytes);
            let file = shown_path.strip_prefix(root).unwrap_or(&shown_path);
            let own = (path == own_path).then_some(&target.symbol.range);
            mentions.add(&paths::shown(file), &text, name, own);
        }
        Ok(mentions)
    };
    let mentions = steady(search).map_err(unread)?;
    if mentions.total == 0 {
        return Ok(());
    }
    let message = format!(
        "the server knows of no use of {}, but the name stands on {} other lines, and it does not see macro bodies, inactive cfgs, strings in attributes, or every crate that shares a file; when none of the lines means it, run this again with --mentions-checked",
        target.symbol.qualified(),
        mentions.total
    );
    Err(mentions.refusal(message))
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
}
