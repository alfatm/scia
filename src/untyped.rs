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
/// How many of them it is asked about one by one, after it knew no definition there.
const MAX_HOVERS: usize = 200;
/// How far back the text is read, in bytes: a line may be megabytes long.
const LOOK_BACK: usize = 4000;
/// The words that a pattern may follow.
const PATTERN_AFTER: [&str; 6] = ["const", "let", "var", "import", "export", "type"];
/// The words that the name of an import may follow.
const IMPORT_AFTER: [&str; 3] = ["import", "type", "as"];

#[derive(Default)]
pub struct Untyped {
    pub lines: Vec<Line>,
    /// How many places the server was not asked about, or gave no answer for.
    pub unasked: usize,
}

/// The files that hold the name.
pub struct Files<'a> {
    pub scripts: &'a [String],
    /// The server that is asked about scripts gives no place in these, so what is not listed there is not asked about.
    pub components: &'a [String],
}

struct Place {
    at: SourcePosition,
    /// The column as the server counts it.
    character: u32,
    text: String,
    /// It stands in a pattern that a value is assigned to, `({ name: other } = value)`.
    assigned: bool,
}

/// Without the places in `listed`.
pub fn of(
    session: &mut Session,
    name: &str,
    files: &Files,
    listed: &[Spot],
) -> Result<Untyped, Failure> {
    let listed: BTreeSet<(&str, u32, u32)> = listed
        .iter()
        .map(|spot| {
            let start = spot.name.start;
            (&*spot.file, start.line, start.character)
        })
        .collect();
    let root = session.root().to_owned();
    let unlisted = |file: &str| {
        let bytes = std::fs::read(root.join(file)).unwrap_or_default();
        let mut places = places(&String::from_utf8_lossy(&bytes), name);
        places.retain(|place| !listed.contains(&(file, place.at.line, place.character)));
        places
    };
    let mut found = Untyped::default();
    for file in files.components {
        let places = unlisted(file).into_iter();
        found.lines.extend(places.map(|place| place.line_of(file)));
    }
    let mut asked: Vec<(&str, Place)> = Vec::new();
    let mut opened = 0;
    for file in files.scripts {
        let places = unlisted(file);
        if places.is_empty() {
            continue;
        }
        opened += 1;
        if opened > MAX_FILES || asked.len() + places.len() > MAX_PLACES {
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
    let mut hovers = 0;
    for ((file, place), definition) in asked.into_iter().zip(definitions) {
        let Some(definition) = definition else {
            found.unasked += 1;
            continue;
        };
        // For the server an import that failed is defined where it stands.
        let here = |spot: &Spot| {
            let start = spot.name.start;
            spot.file == file && (start.line, start.character) == (place.at.line, place.character)
        };
        let defined = spots(session, &definition)?;
        if !defined.iter().all(here) {
            continue;
        }
        let itself = !defined.is_empty();
        if hovers == MAX_HOVERS || !session.has_time() {
            found.unasked += 1;
            continue;
        }
        hovers += 1;
        let hover = session.other(&|backend| backend.hover(Path::new(file), place.at));
        let Some(hover) = hover.ok() else {
            found.unasked += 1;
            continue;
        };
        let hover = hover_text(&hover.result)?;
        // The server inside TypeScript 7 says nothing of such an import.
        if hover.map_or(itself, |(_, text)| {
            is_unknown(&text, name, itself && !place.assigned)
        }) {
            found.lines.push(place.line_of(file));
        }
    }
    let same =
        |next: &mut Line, line: &mut Line| (&next.file, next.number) == (&line.file, line.number);
    found.lines.dedup_by(same);
    Ok(found)
}

impl Place {
    fn line_of(self, file: &str) -> Line {
        Line {
            file: file.to_owned(),
            number: self.at.line + 1,
            text: self.text,
        }
    }
}

/// Whether the server knows no type: `any` alone for a member, `const name: any` for what is taken out of something, and
/// `import name` without the function or class that it is. With `defined` it is defined there: only an import is not.
fn is_unknown(hover: &str, name: &str, defined: bool) -> bool {
    let mut lines = hover.lines().map(str::trim);
    let mut code = lines.by_ref().skip_while(|line| !line.starts_with("```"));
    let Some(first) = code.nth(1) else {
        return false;
    };
    let imported = ["import ", "export "].iter().any(|word| {
        let rest = first
            .strip_prefix(word)
            .and_then(|rest| rest.strip_prefix(name));
        rest.is_some_and(|rest| !rest.starts_with(is_word))
    });
    let untyped = first == "any"
        || first.contains("/*unresolved*/")
        || first.ends_with(&format!(" {name}: any"));
    imported || untyped && !defined
}

/// Where the name may be that of a member or of an import. Rather too many: the server tells the others.
fn places(text: &str, name: &str) -> Vec<Place> {
    let part = |character: char| is_word(character) || character == '$';
    let mut places = Vec::new();
    let mut start = 0;
    for (number, line) in (0..).zip(text.split_inclusive('\n')) {
        // The columns are counted from the name before, since a line may be long.
        let (mut counted, mut column, mut character) = (0, 0, 0);
        for (at, _) in line.match_indices(name) {
            let passed = &line[counted..at];
            column += passed.chars().count();
            character += passed.encode_utf16().count();
            counted = at;
            let after = line[at + name.len()..].chars().next();
            let before = last_part(&text[..start + at]);
            let whole = !before.ends_with(part) && !after.is_some_and(part);
            if whole && may_be_member(before) {
                places.push(Place {
                    at: SourcePosition {
                        line: number,
                        column: u32::try_from(column).unwrap_or(u32::MAX),
                    },
                    character: u32::try_from(character).unwrap_or(u32::MAX),
                    text: line.trim().chars().take(MAX_LINE_CHARACTERS).collect(),
                    assigned: is_assigned(&text[start + at + name.len()..]),
                });
            }
        }
        start += line.len();
    }
    places
}

fn last_part(text: &str) -> &str {
    let mut from = text.len().saturating_sub(LOOK_BACK);
    while !text.is_char_boundary(from) {
        from += 1;
    }
    &text[from..]
}

/// By what stands before the name.
fn may_be_member(before: &str) -> bool {
    let last = before.trim_end();
    // A comment may stand between them.
    let next_line = before[last.len()..].contains('\n');
    let commented = last.ends_with("*/")
        || next_line
            && last
                .lines()
                .next_back()
                .is_some_and(|line| line.contains("//"));
    let imported = last.len() < before.len() && IMPORT_AFTER.contains(&last_word(last));
    commented
        || imported
        || last.ends_with('.') && !last.ends_with("..")
        || last.ends_with(['{', ',']) && (in_pattern(before) || in_pattern(&code_of(before)))
}

/// By what stands behind the name: whether the brackets around it close before a `=` or, in a loop, an `of`.
fn is_assigned(after: &str) -> bool {
    let mut opened = 0;
    for (at, character) in after.char_indices().take(LOOK_BACK) {
        match character {
            '(' | '[' | '{' => opened += 1,
            ')' | ']' | '}' if opened > 0 => opened -= 1,
            ']' | '}' => {
                let next = after[at + 1..].trim_start();
                let compared = next.starts_with("==") || next.starts_with("=>");
                if next.starts_with('=') && !compared || next.starts_with("of ") {
                    return true;
                }
            }
            ')' => return false,
            ';' if opened == 0 => return false,
            _ => {}
        }
    }
    false
}

fn last_word(text: &str) -> &str {
    let mut words = text.rsplit(|character| !is_word(character));
    words.next().unwrap_or_default()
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
                let nested = outside.ends_with(['(', ',', '[', ':']) || outside.ends_with("*/");
                return character == '{' && (nested || PATTERN_AFTER.contains(&last_word(outside)));
            }
            '(' | '[' | '{' => closed -= 1,
            _ => {}
        }
    }
    // It may be open further back.
    before.len() + 4 > LOOK_BACK
}

/// The text without strings and comments, whose brackets do not count. Right enough where it does not begin within one.
fn code_of(text: &str) -> String {
    let mut code = String::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let end = match first {
            '"' | '\'' => rest[1..].find([first, '\n']).map(|at| at + 2),
            '/' if rest.starts_with("//") => rest.find('\n'),
            '/' if rest.starts_with("/*") => rest.find("*/").map(|at| at + 2),
            other => {
                code.push(other);
                Some(other.len_utf8())
            }
        };
        rest = &rest[end.unwrap_or(rest.len())..];
    }
    code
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
            ("import view from \"b\"", (0, 7)),
            ("import { type view } from \"b\"", (0, 14)),
            ("import { default as view } from \"b\"", (0, 20)),
            ("const { x = \"{\", view } = b", (0, 17)),
            ("const { /* } */ x, view } = b", (0, 19)),
            ("const {\n  x, // (see\n  y,\n  view,\n} = b", (3, 2)),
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
    fn a_pattern_may_be_assigned_to() {
        for text in [
            ": v } = a",
            " }] = a",
            ": v, b: c(1) }, d] = a",
            " } of a) {}",
        ] {
            assert!(is_assigned(text), "{text}");
        }
        for text in [
            ": v });",
            ": v } == a",
            " }) => 1",
            ": 1 }; const { c } = a",
        ] {
            assert!(!is_assigned(text), "{text}");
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
            "export view",
            "import view = require(\"./b\")",
            "type b.view = /*unresolved*/ any",
        ] {
            assert!(is_unknown(&shown(code), "view", false), "{code}");
        }
        for code in [
            "() => any",
            "(property) A.view: any",
            "(alias) class view\nimport view",
            "const a: any",
        ] {
            assert!(!is_unknown(&shown(code), "view", false), "{code}");
        }
    }
}
