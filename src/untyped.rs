//! The places in scripts that may use a symbol through a value whose type the TypeScript server does not know. It lists none
//! of them, and does not say so.
//!
//! The text tells only where a member may stand, and generously. What stands there the server tells: it knows no definition,
//! and calls the type `any`. In a comment or a string it says nothing.

use std::collections::BTreeSet;
use std::path::Path;

use lspctl::SourcePosition;

use crate::backend::Session;
use crate::mentions::is_word;
use crate::navigation::{MAX_LINE_CHARACTERS, Spot, hover_text, spots};
use crate::output::Failure;
use crate::unresolved::Line;

/// How many places the server is asked about, and in how many files: it keeps 128 open.
const MAX_PLACES: usize = 1000;
const MAX_FILES: usize = 100;

/// The words that a pattern may follow.
const PATTERN_AFTER: [&str; 6] = ["const", "let", "var", "import", "export", "type"];

#[derive(Default)]
pub struct Untyped {
    pub lines: Vec<Line>,
    /// How many places the server was not asked about, or gave no answer for.
    pub unasked: usize,
}

struct Place {
    at: SourcePosition,
    number: u32,
    text: String,
    /// It may name what is taken out of an object or a module there: `{ name }`.
    taken: bool,
}

/// Of the scripts that hold the name, without the places in `listed`.
pub fn of(
    session: &mut Session,
    name: &str,
    scripts: &[String],
    listed: &[Spot],
) -> Result<Untyped, Failure> {
    let listed: BTreeSet<(&str, u32, u32)> = listed
        .iter()
        .map(|spot| {
            let start = spot.name.start;
            (&*spot.file, start.line, start.character)
        })
        .collect();
    let mut found = Untyped::default();
    let mut asked: Vec<(&str, Place)> = Vec::new();
    let mut files = 0;
    for file in scripts {
        let bytes = std::fs::read(session.root().join(file)).unwrap_or_default();
        let mut places = places(&String::from_utf8_lossy(&bytes), name);
        places.retain(|place| !listed.contains(&(file, place.at.line, place.at.column)));
        if places.is_empty() {
            continue;
        }
        files += 1;
        if files > MAX_FILES || asked.len() + places.len() > MAX_PLACES {
            found.unasked += places.len();
        } else {
            asked.extend(places.into_iter().map(|place| (&**file, place)));
        }
    }

    let at: Vec<_> = asked
        .iter()
        .map(|(file, place)| (*file, place.at))
        .collect();
    let definitions = session.definitions(&at);
    for ((file, place), definition) in asked.into_iter().zip(definitions) {
        let Some(definition) = definition else {
            found.unasked += 1;
            continue;
        };
        let defined = spots(session, &definition)?;
        let here = |spot: &Spot| spot.file == file && spot.name.start.line == place.at.line;
        // What is taken out of an untyped value is defined where it stands, for the server.
        if !defined.is_empty() && !(place.taken && defined.iter().any(here)) {
            continue;
        }
        if !session.has_time() {
            found.unasked += 1;
            continue;
        }
        let hover = session.other(&|backend| backend.hover(Path::new(file), place.at));
        let Some(hover) = hover.ok() else {
            found.unasked += 1;
            continue;
        };
        let hover = hover_text(&hover.result)?;
        if hover.is_some_and(|(_, text)| is_unknown(&text, name)) {
            found.lines.push(Line {
                file: file.to_owned(),
                number: place.number,
                text: place.text,
            });
        }
    }
    let same =
        |next: &mut Line, line: &mut Line| (&next.file, next.number) == (&line.file, line.number);
    found.lines.dedup_by(same);
    Ok(found)
}

/// Whether the server knows no type: `any` alone for a member, and for what is taken out of something `const name: any`, or
/// `import name` without the function or class that it is.
fn is_unknown(hover: &str, name: &str) -> bool {
    let mut lines = hover.lines().map(str::trim);
    let mut code = lines.by_ref().skip_while(|line| !line.starts_with("```"));
    let Some(first) = code.nth(1) else {
        return false;
    };
    first == "any" || first.ends_with(&format!(" {name}: any")) || first == format!("import {name}")
}

/// Where the name may be that of a member. Rather too many: the server tells the others.
fn places(text: &str, name: &str) -> Vec<Place> {
    let mut places = Vec::new();
    let mut start = 0;
    for (number, line) in (0..).zip(text.split_inclusive('\n')) {
        for (at, _) in line.match_indices(name) {
            let before = &text[..start + at];
            let after = line[at + name.len()..].chars().next();
            let part = |character: char| is_word(character) || character == '$';
            let whole = !before.ends_with(part) && !after.is_some_and(part);
            let last = before.trim_end();
            // A comment may stand between them.
            let commented = last.ends_with("*/")
                || last
                    .lines()
                    .next_back()
                    .is_some_and(|line| line.contains("//"));
            let member = commented || last.ends_with('.') && !last.ends_with("..");
            let taken = (commented || last.ends_with(['{', ','])) && in_pattern(before);
            if whole && (member || taken) {
                places.push(Place {
                    at: SourcePosition {
                        line: number,
                        column: u32::try_from(line[..at].chars().count()).unwrap_or(u32::MAX),
                    },
                    number: number + 1,
                    text: line.trim().chars().take(MAX_LINE_CHARACTERS).collect(),
                    taken,
                });
            }
        }
        start += line.len();
    }
    places
}

/// Whether the innermost bracket that is open is a brace where something may be taken out of a value or a module, by the
/// text alone. The brace of a body, or of an object that is assigned or returned, is none.
fn in_pattern(before: &str) -> bool {
    let mut closed = 0;
    for (at, character) in before.char_indices().rev() {
        match character {
            ')' | ']' | '}' => closed += 1,
            '(' | '[' | '{' if closed == 0 => {
                let outside = before[..at].trim_end();
                let word = outside.rsplit(|character| !is_word(character)).next();
                let word = word.is_some_and(|word| PATTERN_AFTER.contains(&word));
                let nested = outside.ends_with(['(', ',', '[', ':']) || outside.ends_with("*/");
                return character == '{' && (word || nested);
            }
            '(' | '[' | '{' => closed -= 1,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_may_stand_after_a_dot_or_in_braces() {
        let places = |text: &str| -> Vec<(u32, u32)> {
            let places = places(text, "view").into_iter();
            places
                .map(|place| (place.at.line, place.at.column))
                .collect()
        };
        for (text, at) in [
            ("a.view", (0, 2)),
            ("я?.view--", (0, 3)),
            ("a.\n\tview()", (1, 1)),
            ("a. // why\n view()", (1, 1)),
            ("a. /* b */ view", (0, 11)),
            ("f(\"//\", a.view)", (0, 10)),
            ("const { view: b } = a", (0, 8)),
            ("({ a, view }) => 1", (0, 6)),
            ("import a, { view } from \"b\"", (0, 12)),
            ("const { a: { view } } = b", (0, 13)),
            ("const {\n  a, // why\n  view,\n} = b", (2, 2)),
        ] {
            assert_eq!(places(text), [at], "{text}");
        }
        for text in [
            "view(a)",
            "[...view]",
            "a.views",
            "a.$view",
            "f(a, view)",
            "a.view$",
            "a = { view: 1 }",
            "class A { view() {} }",
        ] {
            assert_eq!(places(text), [], "{text}");
        }
    }

    #[test]
    fn the_server_says_that_it_knows_no_type() {
        let shown = |code: &str| format!("\n```typescript\n{code}\n```\n");
        for code in [
            "any",
            "const view: any",
            "(parameter) view: any",
            "import view",
        ] {
            assert!(is_unknown(&shown(code), "view"), "{code}");
        }
        for code in [
            "() => any",
            "(property) A.view: any",
            "(alias) class view\nimport view",
            "const a: any",
        ] {
            assert!(!is_unknown(&shown(code), "view"), "{code}");
        }
    }
}
