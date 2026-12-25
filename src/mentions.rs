//! The lines that hold a name where the server knows of no use: for the caller to look at before an edit goes on.

use std::ops::Range;

use serde_json::{Value, json};

use crate::navigation::MAX_LINE_CHARACTERS;
use crate::output::{Exit, Failure};

/// How many uses or mentions a refusal lists.
pub const SHOWN: usize = 20;

#[derive(Default)]
pub struct Mentions {
    pub total: usize,
    shown: Vec<Value>,
}

impl Mentions {
    /// Adds the lines of a file that hold the name outside `definition`.
    pub fn add(&mut self, file: &str, text: &str, name: &str, definition: Option<&Range<usize>>) {
        let lines = mentions(text, name, definition);
        self.total += lines.len();
        let room = SHOWN - self.shown.len();
        self.shown
            .extend(lines.into_iter().take(room).map(|(line, text)| {
                let text: String = text.trim().chars().take(MAX_LINE_CHARACTERS).collect();
                json!({"file": file, "line": line, "text": text})
            }));
    }

    pub fn refusal(self, message: String) -> Failure {
        let truncated = self.shown.len() < self.total;
        Failure {
            data: json!({"total": self.total, "mentionsTruncated": truncated, "mentions": self.shown}),
            ..Failure::new("still_mentioned", Exit::Conflict, message)
        }
    }
}

pub fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The lines that hold the name as a word outside `definition`, with their numbers from 1.
pub fn mentions<'a>(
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

/// The lines in the bodies of `macro_rules!` that may use what is called `name`, with their numbers from 1. A `member` is
/// used only behind a dot or `::`. A body ends where a line closes it at the indentation of its head, as rustfmt has it.
pub fn in_macro_bodies<'a>(source: &'a str, name: &str, member: bool) -> Vec<(usize, &'a str)> {
    let indentation = |line: &str| line.len() - line.trim_start().len();
    let uses = |line: &str| {
        line.match_indices(name).any(|(at, _)| {
            let (before, after) = (&line[..at], &line[at + name.len()..]);
            let before = before.strip_suffix("r#").unwrap_or(before);
            if before.ends_with(is_word) || before.ends_with('$') || after.starts_with(is_word) {
                return false;
            }
            let reached = before.trim_end().ends_with('.') || before.ends_with("::");
            let defined = before.trim_end().ends_with("fn");
            // `$x:ty` names a kind of argument.
            let fragment = before.ends_with(':') && !reached;
            reached || !(member || defined || fragment)
        })
    };
    let mut found = Vec::new();
    let mut head = None;
    for (index, line) in source.lines().enumerate() {
        let code = line.trim_start();
        let Some(depth) = head else {
            let macro_head = code.starts_with("macro_rules!");
            // One on a single line has ended already.
            head = (macro_head && !code.ends_with('}')).then(|| indentation(line));
            if macro_head && head.is_none() && uses(line) {
                found.push((index + 1, line));
            }
            continue;
        };
        if indentation(line) <= depth && code.starts_with(['}', ')', ']']) {
            head = None;
        } else if !code.starts_with("//") && uses(line) {
            found.push((index + 1, line));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_in_a_macro_body_is_told_from_other_words() {
        let source = "\
x.f();
macro_rules! one { ($x:expr) => { $x.f() } }
x.f();
    macro_rules! two {
        ($f:expr, $g:f) => {{
            // x.f()
            fn f() {}
            $f.g(f);
            $x.f()
                . f();
            A::f($x.off());
        }};
    }
x.f();
";
        let lines = |member| -> Vec<usize> {
            let found = in_macro_bodies(source, "f", member);
            found.into_iter().map(|(number, _)| number).collect()
        };
        assert_eq!(lines(true), [2, 9, 10, 11]);
        assert_eq!(lines(false), [2, 8, 9, 10, 11]);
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
}
