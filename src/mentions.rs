//! The lines that hold a name where the server knows of no use: for the caller to look at before an edit goes on.

use std::ops::Range;

use serde_json::{Value, json};

use crate::navigation::MAX_LINE_CHARACTERS;
use crate::output::{Exit, Failure};

/// How many uses or mentions an answer lists.
pub const SHOWN: usize = 20;

#[derive(Default)]
pub struct Mentions {
    pub total: usize,
    shown: Vec<Value>,
}

impl Mentions {
    /// Adds the lines of a file that hold the name outside `definition`.
    pub fn add(&mut self, file: &str, text: &str, name: &str, definition: Option<&Range<usize>>) {
        for (line, text) in mentions(text, name, definition) {
            self.add_line(file, line, text);
        }
    }

    pub fn add_line(&mut self, file: &str, line: usize, text: &str) {
        self.total += 1;
        if self.shown.len() < SHOWN {
            let text: String = text.trim().chars().take(MAX_LINE_CHARACTERS).collect();
            self.shown
                .push(json!({"file": file, "line": line, "text": text}));
        }
    }

    pub fn append(&mut self, others: Self) {
        self.total += others.total;
        let free = SHOWN.saturating_sub(self.shown.len());
        self.shown.extend(others.shown.into_iter().take(free));
    }

    /// A line for each, for a warning.
    pub fn listed(&self, name: &str) -> String {
        let field =
            |mention: &Value, name: &str| mention[name].as_str().unwrap_or_default().to_owned();
        let line = |mention: &Value| {
            let (file, text) = (field(mention, "file"), field(mention, "text"));
            format!("\n{file}:{}  {text}", mention["line"])
        };
        let mut listed: String = self.shown.iter().map(line).collect();
        let more = self.total - self.shown.len();
        if more > 0 {
            listed.push_str(&format!("\nand {more} more: `rg -w {name}`"));
        }
        listed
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

/// Where the name stands as a word.
pub fn words<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> {
    let whole = |at: &usize| {
        let before = text[..*at].chars().next_back();
        let after = text[*at + name.len()..].chars().next();
        ![before, after].into_iter().flatten().any(is_word)
    };
    text.match_indices(name).map(|(at, _)| at).filter(whole)
}

/// The lines that hold the name as a word outside `definition`, with their numbers from 1.
pub fn mentions<'a>(
    source: &'a str,
    name: &str,
    definition: Option<&Range<usize>>,
) -> Vec<(usize, &'a str)> {
    let is_inside = |at: usize| definition.is_some_and(|definition| definition.contains(&at));
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, line) in source.split_inclusive('\n').enumerate() {
        let mut places = words(line, name);
        if places.any(|at| !is_inside(start + at)) {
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

    #[test]
    fn a_warning_tells_how_many_lines_it_leaves_out() {
        let listed = |count: usize| {
            let mut mentions = Mentions::default();
            for number in 1..=count {
                mentions.add_line("a.rs", number, "f()");
            }
            mentions.listed("f")
        };
        assert_eq!(listed(1), "\na.rs:1  f()");
        assert!(listed(SHOWN).ends_with(&format!("\na.rs:{SHOWN}  f()")));
        let all = listed(SHOWN + 2);
        assert!(all.ends_with(&format!("\na.rs:{SHOWN}  f()\nand 2 more: `rg -w f`")));
    }
}
