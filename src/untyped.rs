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
use crate::projects::left_out_by_git;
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
    /// How many places name a member of an object or an element where that is written, whose type may have lost it.
    pub keys: usize,
}

/// The files that hold the name.
pub struct Files<'a> {
    pub scripts: &'a [String],
    /// The server that is asked about scripts gives no place in these, so what is not listed there is not asked about.
    pub components: &'a [String],
    /// Nothing is called so any longer, and a name that stands alone may be a use too.
    pub gone: bool,
}

struct Place {
    at: SourcePosition,
    /// The column as the server counts it.
    character: u32,
    text: String,
    /// It stands in a pattern that a value is assigned to, `({ name: other } = value)`.
    assigned: bool,
    /// It stands for itself and its value, `{ name }`, and the server gives only the value.
    short: bool,
    /// It is a member where an object is written, `{ name: value }`, if it is defined there.
    key: bool,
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
        let mut places = places(&String::from_utf8_lossy(&bytes), name, files.gone);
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
    // Lines whose name is defined in declarations: with the file of these.
    let mut declared: Vec<(Line, String)> = Vec::new();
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
            found.keys += usize::from(place.short);
            let copy = defined.into_iter().find(|spot| {
                let declares = [".d.ts", ".d.mts", ".d.cts"];
                let ends = declares.iter().any(|end| spot.file.ends_with(end));
                ends && !spot.external && !spot.file.contains("node_modules/")
            });
            declared.extend(copy.map(|copy| (place.line_of(file), copy.file)));
            continue;
        }
        let itself = !defined.is_empty();
        if itself && place.key && !files.gone {
            // The server would say no more, and for a route of SvelteKit it reads the whole project again to say it.
            found.keys += 1;
            continue;
        }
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
        let hover = hover.map(|(_, text)| text);
        let unknown = hover.as_ref().map_or(itself, |text| {
            is_unknown(text, name, itself && !place.assigned)
        });
        if unknown {
            found.lines.push(place.line_of(file));
        } else if itself && hover.is_some_and(|text| is_key(&text, name)) {
            found.keys += 1;
        }
    }
    if !declared.is_empty() {
        // What a compiler has written of another package, or of this one, is no other symbol.
        let files = declared.iter().map(|(_, file)| file.as_str()).collect();
        let built = left_out_by_git(&root, &files, session.time_left());
        let copies = declared
            .into_iter()
            .filter(|(_, file)| built.contains(file));
        found.lines.extend(copies.map(|(line, _)| line));
        found
            .lines
            .sort_by(|one, other| (&one.file, one.number).cmp(&(&other.file, other.number)));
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

/// Whether it is a member of an object that is written there, or an attribute of an element: the member of a type or a class
/// is told with the name of that, `(property) A.name`.
fn is_key(hover: &str, name: &str) -> bool {
    ["(property) ", "(method) "]
        .iter()
        .filter_map(|kind| hover.split_once(kind))
        // Some servers give the names of properties in quotes.
        .map(|(_, rest)| rest.strip_prefix('"').unwrap_or(rest))
        .filter_map(|rest| rest.strip_prefix(name))
        .map(|rest| rest.strip_prefix('"').unwrap_or(rest))
        .any(|rest| rest.starts_with([':', '(', '?', '<']))
}

/// Where the name may be that of a member or of an import, or with `any` everywhere. Rather too many: the server tells the others.
fn places(text: &str, name: &str, any: bool) -> Vec<Place> {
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
            if whole && (any || may_be_member(before)) {
                let behind = &text[start + at + name.len()..];
                let assigned = is_assigned(behind);
                places.push(Place {
                    at: SourcePosition {
                        line: number,
                        column: u32::try_from(column).unwrap_or(u32::MAX),
                    },
                    character: u32::try_from(character).unwrap_or(u32::MAX),
                    text: line.trim().chars().take(MAX_LINE_CHARACTERS).collect(),
                    assigned,
                    short: is_short(before, behind),
                    key: !assigned
                        && !before.trim_end().ends_with('.')
                        && behind.trim_start().starts_with(':'),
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

/// Whether the name stands alone in the braces of an object, and in none of an import.
fn is_short(before: &str, after: &str) -> bool {
    let alone =
        before.trim_end().ends_with(['{', ',']) && after.trim_start().starts_with([',', '}']);
    let braces = alone.then(|| innermost(before)).flatten();
    braces.is_some_and(|at| {
        let outside = last_word(before[..at].trim_end());
        before[at..].starts_with('{') && !["import", "export", "type"].contains(&outside)
    })
}

/// Where the last bracket stands that is still open.
fn innermost(before: &str) -> Option<usize> {
    let mut closed = 0;
    let open = before.char_indices().rev().find(|(_, character)| {
        match character {
            ')' | ']' | '}' => closed += 1,
            '(' | '[' | '{' if closed == 0 => return true,
            '(' | '[' | '{' => closed -= 1,
            _ => {}
        }
        false
    });
    open.map(|(at, _)| at)
}

fn last_word(text: &str) -> &str {
    let mut words = text.rsplit(|character| !is_word(character));
    words.next().unwrap_or_default()
}

/// Whether the innermost bracket that is open is a brace where something may be taken out of a value or a module, by the
/// text alone. The brace of a body, or of an object that is assigned or returned, is none.
fn in_pattern(before: &str) -> bool {
    let Some(at) = innermost(before) else {
        // It may be open further back.
        return before.len() + 4 > LOOK_BACK;
    };
    let outside = before[..at].trim_end();
    let nested = outside.ends_with(['(', ',', '[', ':']) || outside.ends_with("*/");
    before[at..].starts_with('{') && (nested || PATTERN_AFTER.contains(&last_word(outside)))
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
    fn a_name_alone_in_braces_is_a_member_and_its_value() {
        for (text, short) in [
            ("f({ a: 1, view })", true),
            ("return { view, b }", true),
            ("f({ view: 1 })", false),
            ("f(a, view)", false),
            ("import { view } from 'b'", false),
            ("import a, { type view } from 'b'", false),
        ] {
            let places = places(text, "view", true);
            assert_eq!(places[0].short, short, "{text}");
        }
    }

    #[test]
    fn a_key_is_a_name_before_a_colon() {
        for (text, key) in [
            ("f({ view: 1 })", true),
            ("f({ a, view : 1 })", true),
            ("f({ view })", false),
            ("a ? b.view : c", false),
            ("({ view: other } = value)", false),
            ("import { view as other } from 'b'", false),
        ] {
            let places = places(text, "view", true);
            assert_eq!(places[0].key, key, "{text}");
        }
    }

    #[test]
    fn a_key_is_told_without_what_holds_it() {
        for (hover, key) in [
            ("```typescript\n(property) view: number\n```", true),
            ("```typescript\n(property) \"view\": number\n```", true),
            ("```typescript\n(method) view(): void\n```", true),
            ("```typescript\n(property) A.view: number\n```", false),
            ("```typescript\n(property) viewer: number\n```", false),
            ("```typescript\nconst view: number\n```", false),
        ] {
            assert_eq!(is_key(hover, "view"), key, "{hover}");
        }
    }

    #[test]
    fn a_member_may_stand_after_a_dot_or_in_braces() {
        let places = |text: &str| -> Vec<(u32, u32)> {
            let places = places(text, "view", false).into_iter();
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
