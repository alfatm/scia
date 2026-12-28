//! What a text defines, read without a language server: for the version of a file that is only in git, which no server
//! has. Both versions are read this way, so that what is misread is misread twice and looks the same.
//!
//! Local definitions are left out: nobody outside of their function uses them.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::mentions::is_word;
use crate::projects::{COMPONENTS, SCRIPTS, has_extension};
use crate::rust_text::{self, group_end};
use crate::symbols::{SymbolKind, own_type};

#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    /// As the server spells the path of a symbol, more or less.
    pub path: Vec<String>,
    pub kind: SymbolKind,
    /// Where its name stands.
    pub name: Range<usize>,
    /// What a use depends on, on one line: all but the body or the value.
    pub head: String,
    /// How much of the head stands before the name.
    before: usize,
    /// From the first word to the end of the body.
    pub range: Range<usize>,
}

impl Definition {
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    /// The type of the impl block it stands in, when that implements no trait.
    pub fn own_type(&self) -> Option<&str> {
        own_type(self.path.iter().rev().nth(1)?)
    }

    /// Whether what uses `old` can use this in its place as it is.
    pub fn serves(&self, old: &Self) -> bool {
        self.answers(old) && self.reach() >= old.reach()
    }

    /// The same for what still sees it.
    pub fn answers(&self, old: &Self) -> bool {
        let (names, before) = (self.parameter_names(), old.parameter_names());
        let same_names = || {
            let sorted = |names: &[String]| BTreeSet::from_iter(names.iter().cloned());
            sorted(&names) == sorted(&before)
        };
        // Two of one type may have changed places, which no compiler tells.
        let swapped = names.len() == before.len() && names != before && same_names();
        let found = old.reach() == 0 || self.is_default() == old.is_default();
        self.key() == old.key() && found && !swapped
    }

    /// The head without what no use depends on: what a formatter may change, who may see it, and how the parameters are
    /// called.
    pub fn key(&self) -> String {
        let mut key = String::new();
        for character in self.with_unnamed_parameters().chars() {
            if character == ' ' {
                continue;
            }
            // `(a, b,)` is `(a, b)`.
            if ")>]}".contains(character) && key.ends_with(',') {
                key.pop();
            }
            key.push(character);
        }
        key
    }

    /// Whether it says what type it has, or what it returns, so that its body or its value is nobody else's concern.
    pub fn declares_type(&self) -> bool {
        let name_end = self.before + self.name().len();
        let from = self
            .parameters()
            .map_or(name_end, |parameters| parameters.end);
        let after = self.head.get(from..).unwrap_or_default();
        after
            .trim_start_matches([')', '?', '!', ' '])
            .starts_with(':')
    }

    /// How far it can be seen, as far as that is a word before it; more is wider.
    pub fn reach(&self) -> u8 {
        let mut words = self.before_name().split(' ');
        let reach = |word: &str| match word {
            "pub" | "export" => Some(3),
            _ if word.starts_with("pub(crate)") => Some(2),
            _ => word.starts_with("pub(").then_some(1),
        };
        words.find_map(reach).unwrap_or_default()
    }

    /// Whether a script imports it under any name.
    pub fn is_default(&self) -> bool {
        self.head.starts_with("export default ")
    }

    fn before_name(&self) -> &str {
        &self.head[..self.before]
    }

    fn parameter_names(&self) -> Vec<String> {
        let parameters = self.parameters();
        let parameters = parameters.map(|parameters| split(&self.head[parameters]));
        let names = parameters.into_iter().flatten().map(|part| {
            let (name, _) = named(part);
            name.to_owned()
        });
        names.collect()
    }

    fn with_unnamed_parameters(&self) -> String {
        let Some(parameters) = self.parameters() else {
            return without_reach(&self.head).to_owned();
        };
        let unnamed = split(&self.head[parameters.clone()]).into_iter();
        let unnamed = unnamed.map(|part| {
            if part.trim().is_empty() {
                return String::new();
            }
            let (name, rest) = named(part);
            // Of a pattern its callers see the type, when it has one.
            let is_pattern = name.is_empty() && !rest.starts_with("self");
            let at = is_pattern.then(|| type_at(rest)).flatten();
            let rest = &rest[at.unwrap_or_default()..];
            let all = if part.trim().starts_with("...") {
                "..."
            } else {
                ""
            };
            // Which value stands there when none is given is no matter of the call.
            let end = default_at(rest).map_or(rest.len(), |at| at + 1);
            format!("{all}_{}", &rest[..end])
        });
        let unnamed: Vec<String> = unnamed.collect();
        let (before, after) = (&self.head[..parameters.start], &self.head[parameters.end..]);
        format!("{}{}{after}", without_reach(before), unnamed.join(","))
    }

    /// Between the brackets behind the name and its generics, or behind the `=` or the `:` of a value that is a function.
    fn parameters(&self) -> Option<Range<usize>> {
        let start = self.before_name().len() + self.name().len();
        let start = match self.kind {
            SymbolKind::Function | SymbolKind::Method => start,
            SymbolKind::Constant | SymbolKind::Field | SymbolKind::TypeParameter => {
                let rest = &self.head[start..];
                let called = rest.trim_start_matches('?').starts_with(['(', '<']);
                if called && self.kind == SymbolKind::Field {
                    start
                } else {
                    let value = |mark: &str| rest.find(mark).map(|at| at + mark.len());
                    let given = [" = ", ": "].into_iter().filter_map(value);
                    let is_function = |at: &usize| {
                        let value = rest[*at..].strip_prefix("async ").unwrap_or(&rest[*at..]);
                        value.starts_with(['(', '<']) || value.starts_with("function")
                    };
                    start + given.into_iter().find(is_function)?
                }
            }
            _ => return None,
        };
        let mut angles = 0_usize;
        let mut last = ' ';
        for (at, character) in self.head[start..].char_indices() {
            match character {
                '<' => angles += 1,
                '>' if !['-', '='].contains(&last) => angles = angles.saturating_sub(1),
                '(' if angles == 0 => {
                    let open = start + at;
                    let end = open + group_end(&self.head[open..]);
                    return Some(open + 1..end.saturating_sub(1).max(open + 1));
                }
                _ => {}
            }
            last = character;
        }
        None
    }
}

/// The name of a parameter, empty when it has none but a pattern or `self`, and the rest.
fn named(parameter: &str) -> (&str, &str) {
    let part = parameter.trim();
    let bare = part.strip_prefix("mut ").unwrap_or(part);
    let rest = bare.trim_start_matches(is_part);
    let name = &bare[..bare.len() - rest.len()];
    let ends = rest.is_empty() || rest.trim_start().starts_with([':', '?', '=']);
    if ends && name != "self" {
        (name, rest)
    } else {
        ("", bare)
    }
}

/// Where the `:` stands behind a pattern.
fn type_at(parameter: &str) -> Option<usize> {
    let mut at = 0;
    while let Some(first) = parameter[at..].chars().next() {
        let rest = &parameter[at..];
        at += match first {
            '(' | '[' | '{' => group_end(rest),
            ':' if rest.starts_with("::") => 2,
            ':' => return Some(at - usize::from(parameter[..at].ends_with('?'))),
            _ => first.len_utf8(),
        };
    }
    None
}

/// Where the `=` stands in front of a default.
fn default_at(parameter: &str) -> Option<usize> {
    let mut at = 0;
    while let Some(first) = parameter[at..].chars().next() {
        let rest = &parameter[at..];
        at += match first {
            '(' | '[' | '{' => group_end(rest),
            '=' if rest.starts_with("=>") => 2,
            '=' => return Some(at),
            _ => first.len_utf8(),
        };
    }
    None
}

fn without_reach(head: &str) -> &str {
    let bare = head.strip_prefix("export ").unwrap_or(head);
    let bare = bare.strip_prefix("default ").unwrap_or(bare);
    let Some(rest) = bare.strip_prefix("pub") else {
        return bare;
    };
    if rest.starts_with('(') {
        return rest[group_end(rest)..].trim_start();
    }
    rest.strip_prefix(' ').unwrap_or(bare)
}

/// At the commas that stand in no brackets.
pub fn split(list: &str) -> Vec<&str> {
    let (mut parts, mut start, mut depth) = (Vec::new(), 0, 0_usize);
    let mut last = ' ';
    for (at, character) in list.char_indices() {
        match character {
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if ['-', '='].contains(&last) => {}
            ')' | ']' | '}' | '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&list[start..at]);
                start = at + 1;
            }
            _ => {}
        }
        last = character;
    }
    parts.push(&list[start..]);
    // The comma after the last one.
    if parts.len() > 1 && parts.last().is_some_and(|last| last.trim().is_empty()) {
        parts.pop();
    }
    parts
}

/// The text without comments and strings, each byte in its place; `None` for a file that is not read here.
pub fn code_of(file: &str, text: &str) -> Option<String> {
    if has_extension(file, &["rs"]) {
        Some(rust_text::code(text))
    } else if has_extension(file, &COMPONENTS) {
        Some(script_code(&only_scripts(text), false))
    } else {
        let markup = has_extension(file, &["jsx", "tsx"]);
        has_extension(file, &SCRIPTS).then(|| script_code(text, markup))
    }
}

/// In the order of the text.
pub fn of(file: &str, text: &str) -> Vec<Definition> {
    let rust = has_extension(file, &["rs"]);
    let Some(code) = code_of(file, text) else {
        return Vec::new();
    };
    let mut reader = Reader {
        text,
        code: &code,
        rust,
        found: Vec::new(),
    };
    let mut at = 0;
    while at < code.len() {
        // A brace too many ends the block early.
        at = reader.block(at, &[], Place::Items);
    }
    reader.found.sort_by_key(|found| found.range.start);
    reader.found
}

/// The text of a component with blanks for all but its scripts.
fn only_scripts(text: &str) -> String {
    let mut scripts = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<script") {
        let open = rest[start..]
            .find('>')
            .map_or(rest.len(), |end| start + end + 1);
        let end = rest[open..]
            .find("</script")
            .map_or(rest.len(), |end| open + end);
        scripts.push_str(&blank(&rest[..open]));
        scripts.push_str(&rest[open..end]);
        rest = &rest[end..];
        // Not the same one again.
        let step = rest.len().min(1);
        scripts.push_str(&blank(&rest[..step]));
        rest = &rest[step..];
    }
    scripts.push_str(&blank(rest));
    scripts
}

/// Blanks for the text, so that every byte after it keeps its place.
fn blank(text: &str) -> String {
    let blanked = text
        .bytes()
        .map(|byte| if byte == b'\n' { '\n' } else { ' ' });
    blanked.collect()
}

/// What stands behind a name, as `code_of` gives it, also in the markup of a component.
pub fn code_behind(file: &str, text: &str) -> String {
    if has_extension(file, &["rs"]) {
        return rust_text::code(text);
    }
    script_code(text, !has_extension(file, &["ts", "mts", "cts"]))
}

/// The words that a string may follow at once.
const BEFORE_STRING: [&str; 8] = [
    "as", "case", "from", "import", "in", "of", "return", "typeof",
];

/// A script without its comments and what stands in strings. With `markup` it may hold the text of elements, where an
/// apostrophe begins no string and `http://` no comment.
fn script_code(text: &str, markup: bool) -> String {
    let bytes = text.as_bytes();
    let mut code = String::with_capacity(text.len());
    let (mut at, mut done) = (0, 0);
    while at < bytes.len() {
        let rest = &bytes[at..];
        let find = |end: &str, from: usize| {
            let found = rest[from..]
                .windows(end.len())
                .position(|window| window == end.as_bytes());
            found.map_or(rest.len(), |found| from + found)
        };
        let blanked = match rest {
            [b'/', b'/', ..] if !(markup && text[..at].ends_with(':')) => Some(0..find("\n", 2)),
            [b'/', b'*', ..] => Some(0..(find("*/", 2) + 2).min(rest.len())),
            [b'\'', ..] if markup && is_apostrophe(&text[..at]) => None,
            [b'`', ..] => Some(1..template_end(rest)),
            [b'"' | b'\'', ..] => Some(1..quoted_end(rest)),
            [b'/', ..] => regex_end(&code, &text[done..at], rest).map(|end| 1..end),
            _ => None,
        };
        let Some(blanked) = blanked else {
            at += 1;
            continue;
        };
        code.push_str(&text[done..at + blanked.start]);
        // An escaped character of several bytes may end in the middle.
        let mut end = at + blanked.end;
        while !text.is_char_boundary(end) {
            end += 1;
        }
        code.push_str(&blank(&text[at + blanked.start..end]));
        done = end;
        // Behind the quote that closes it.
        at = end + blanked.start;
    }
    code.push_str(&text[done.min(text.len())..]);
    code
}

/// Where the quote stands that ends the string at the start, or the line.
fn quoted_end(text: &[u8]) -> usize {
    let mut end = 1;
    while end < text.len() && text[end] != text[0] && text[end] != b'\n' {
        end += if text[end] == b'\\' { 2 } else { 1 };
    }
    end.min(text.len())
}

/// The same for a template, whose `${…}` may hold others.
fn template_end(text: &[u8]) -> usize {
    // For each that is open the braces that are open in its code; `None` in its text.
    let mut open: Vec<Option<usize>> = vec![None];
    let mut at = 1;
    while at < text.len() {
        let rest = &text[at..];
        let Some(inner) = open.last_mut() else {
            break;
        };
        let mut length = 1;
        match (rest, inner) {
            ([b'\\', ..], _) => length = 2,
            ([b'`', ..], None) => {
                open.pop();
                if open.is_empty() {
                    return at;
                }
            }
            ([b'$', b'{', ..], inner @ None) => {
                *inner = Some(0);
                length = 2;
            }
            (_, None) => {}
            ([b'`', ..], Some(_)) => open.push(None),
            ([b'"' | b'\'', ..], Some(_)) => length = quoted_end(rest) + 1,
            ([b'{', ..], Some(braces)) => *braces += 1,
            ([b'}', ..], inner @ Some(0)) => *inner = None,
            ([b'}', ..], Some(braces)) => *braces -= 1,
            _ => {}
        }
        at += length;
    }
    text.len()
}

fn is_apostrophe(before: &str) -> bool {
    let word = before.trim_end_matches(is_word).len();
    let word = &before[word..];
    !word.is_empty() && !BEFORE_STRING.contains(&word)
}

/// Where the regular expression ends that the slash at the start of `rest` begins, unless it divides.
fn regex_end(code: &str, last: &str, rest: &[u8]) -> Option<usize> {
    let last = last.trim_end();
    let before = if last.is_empty() {
        code.trim_end()
    } else {
        last
    };
    let word = before.rsplit(|character| !is_part(character)).next();
    let begins = before.is_empty()
        || before.ends_with(['(', ',', '=', ':', '[', '!', '&', '|', '?', '{', ';'])
        || before.ends_with("=>")
        || word == Some("return");
    let mut end = 1;
    let mut in_class = false;
    while end < rest.len() && rest[end] != b'\n' && (in_class || rest[end] != b'/') {
        in_class = rest[end] == b'[' || in_class && rest[end] != b']';
        end += if rest[end] == b'\\' { 2 } else { 1 };
    }
    // Behind a condition it is one, behind a sum it divides, and then there is rarely another one in the line.
    let closed = rest.get(end) == Some(&b'/');
    (begins || before.ends_with(')') && closed).then_some(end.min(rest.len()))
}

#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// Of a file, a module, an impl block or a trait.
    Items,
    Class,
    /// Fields, variants, and what an interface has.
    Members,
}

/// What the words before a body or a value say that it is.
enum Heading {
    Defines(SymbolKind, Range<usize>),
    /// An impl block, or `extern "C"`.
    Block(String),
    /// What stands in it is defined where it stands: a macro, and the `if` in `cfg_if!`.
    Open,
    /// The names in it are given on, `pub use a::{b, c}` and `export { b }`; with the word for their path.
    Passes(&'static str),
    /// `const { a, b } =`.
    Takes,
    Other,
}

/// Words before the one that tells what is defined.
const MODIFIERS: [&str; 22] = [
    "abstract",
    "accessor",
    "async",
    "auto",
    "crate",
    "declare",
    "default",
    "export",
    "extern",
    "get",
    "override",
    "private",
    "protected",
    "pub",
    "public",
    "readonly",
    "ref",
    "safe",
    "set",
    "static",
    "unsafe",
    "const",
];

/// What may follow the name of a member.
const AFTER_MEMBER: [&str; 9] = ["(", "<", ":", "?", "!", "=", ";", ",", "{"];

struct Reader<'a> {
    text: &'a str,
    code: &'a str,
    rust: bool,
    found: Vec<Definition>,
}

impl Reader<'_> {
    /// Reads what stands between braces, from behind the first. Gives the place behind the last.
    fn block(&mut self, start: usize, path: &[String], place: Place) -> usize {
        let bytes = self.code.as_bytes();
        let mut at = start;
        // Of the statement: where it begins, how many `<` are open, and where its value begins.
        let mut begin = start;
        let mut angles = 0_usize;
        let mut value: Option<usize> = None;
        // Behind the last that is no blank: a comment may be long.
        let mut last = start;
        while at < bytes.len() {
            let byte = bytes[at];
            if byte.is_ascii_whitespace() && (byte != b'\n' || self.rust) {
                at += 1;
                continue;
            }
            let before = &self.code[begin..last.max(begin)];
            let mut ended = None;
            match byte {
                b'(' | b'[' => {
                    at = self.group_end(at);
                    last = at;
                    continue;
                }
                b'<' if value.is_none() => angles += 1,
                b'>' if value.is_none() && !before.ends_with(['-', '=']) => {
                    angles = angles.saturating_sub(1);
                }
                b'}' => {
                    self.statement(begin..at, value, path, place);
                    return at + 1;
                }
                b'{' => {
                    let of_type =
                        !self.rust && (before.ends_with([':', '|', '&']) || before.ends_with("=>"));
                    let list = self.rust && self.is_use(begin..at);
                    if angles > 0 || value.is_some() || of_type || list {
                        at = self.group_end(at);
                        last = at;
                        continue;
                    }
                    at = self.body(begin..at, path, place);
                    (begin, last) = (at, at);
                    continue;
                }
                b'=' if value.is_none() && angles == 0 => {
                    let arrow = bytes.get(at + 1) == Some(&b'>');
                    value = (!arrow).then_some(at);
                }
                b';' => ended = Some(at),
                b',' if angles == 0 && place == Place::Members => ended = Some(at),
                b'\n' => {
                    let next = at + blanks(&self.code[at..]);
                    let goes_on = angles > 0 || goes_on(before, &self.code[next..]);
                    let marked = before.trim_start().starts_with('@');
                    let only_marks = marked && self.words(begin..at).is_empty();
                    if goes_on || only_marks {
                        at = next;
                        continue;
                    }
                    ended = Some(at);
                }
                _ => {}
            }
            at += 1;
            // Not in the middle of a character.
            while !self.code.is_char_boundary(at) {
                at += 1;
            }
            last = at;
            if let Some(end) = ended {
                self.statement(begin..end, value, path, place);
                (begin, angles, value) = (at, 0, None);
            }
        }
        self.statement(begin..at, value, path, place);
        at
    }

    fn is_use(&self, head: Range<usize>) -> bool {
        let words = self.words(head);
        words.iter().take(2).any(|(_, word)| *word == "use")
    }

    /// A statement without a body of its own.
    fn statement(
        &mut self,
        range: Range<usize>,
        value: Option<usize>,
        path: &[String],
        place: Place,
    ) {
        let head = range.start..value.unwrap_or(range.end);
        let (kind, name) = match self.heading(head.clone(), place) {
            Heading::Defines(kind, name) => (kind, name),
            Heading::Passes(word) => {
                self.listed(range, &[path, &[word.to_owned()]].concat());
                return;
            }
            _ => return,
        };
        // Another value is another type, for `type A = B`, and may be for a variant.
        let whole = kind == SymbolKind::TypeParameter;
        let members = value.filter(|_| whole && !self.rust).and_then(|value| {
            let open = value + 1 + blanks(&self.code[value + 1..range.end]);
            let braced = self.code[open..].starts_with('{') && self.group_end(open) <= range.end;
            let alone = braced && self.code[self.group_end(open)..range.end].trim().is_empty();
            alone.then_some(open)
        });
        if let Some(open) = members {
            // Like an interface, each member by itself.
            let own = [path, &[self.code[name.clone()].to_owned()]].concat();
            self.add(kind, name, head, range, path);
            self.block(open + 1, &own, Place::Members);
            return;
        }
        let mut end = if whole { range.end } else { head.end };
        if let Some(value) = value.filter(|_| !whole && !self.rust) {
            // The arguments of `const f = (a) => …` are what its callers see.
            let given = &self.code[value..range.end];
            end = given_end(given).map_or(end, |given| value + given);
        }
        self.add(kind, name, range.start..end, range, path);
    }

    /// A statement with a body; gives the place where the next one begins.
    fn body(&mut self, head: Range<usize>, path: &[String], place: Place) -> usize {
        let open = head.end;
        let end = self.group_end(open);
        match self.heading(head.clone(), place) {
            Heading::Block(name) => {
                let path = [path, &[name]].concat();
                self.block(open + 1, &path, Place::Items)
            }
            Heading::Defines(kind, name) => {
                let own = self.code[name.clone()].to_owned();
                let within = match kind {
                    SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Interface => {
                        // A trait too, but its members are functions.
                        let words = self.words(head.clone());
                        let is_trait = words.iter().any(|(_, word)| *word == "trait");
                        Some(if is_trait {
                            Place::Items
                        } else {
                            Place::Members
                        })
                    }
                    SymbolKind::Class => Some(Place::Class),
                    SymbolKind::Module | SymbolKind::Namespace => Some(Place::Items),
                    _ => None,
                };
                // `Variant { a: T }` has fields of its own.
                let within = within.or((place == Place::Members).then_some(place));
                self.add(kind, name, head.clone(), head.start..end, path);
                match within {
                    Some(place) => self.block(open + 1, &[path, &[own]].concat(), place),
                    None => end,
                }
            }
            Heading::Open => self.block(open + 1, path, place),
            Heading::Passes(word) => {
                self.listed(open..end, &[path, &[word.to_owned()]].concat());
                end
            }
            Heading::Takes => {
                self.listed(open..end, path);
                end
            }
            Heading::Other => end,
        }
    }

    /// Each name in the list that something is called by from there on.
    fn listed(&mut self, list: Range<usize>, path: &[String]) {
        let words = self.words(list);
        let words: Vec<_> = words
            .into_iter()
            .map(|(at, word)| (at, word.to_owned()))
            .collect();
        // How many brackets are open in the default behind a `=`.
        let mut default: Option<usize> = None;
        for (index, (at, word)) in words.iter().enumerate() {
            match (word.as_str(), &mut default) {
                ("=", None) => default = Some(0),
                ("(" | "[" | "{", Some(open)) => *open += 1,
                ("," | "}", Some(0)) => default = None,
                (")" | "]" | "}", Some(open)) => *open = open.saturating_sub(1),
                _ => {}
            }
            if default.is_some() && word != "=" {
                continue;
            }
            let next = words.get(index + 1).map_or("", |(_, word)| word.as_str());
            let ends = ["", ",", "}", "="].contains(&next);
            let is_name = word.starts_with(|first: char| is_part(first) && !first.is_ascii_digit());
            if ends && is_name && !["self", "_", "default"].contains(&word.as_str()) {
                self.add(
                    SymbolKind::Constant,
                    at.clone(),
                    at.clone(),
                    at.clone(),
                    path,
                );
            }
        }
    }

    fn add(
        &mut self,
        kind: SymbolKind,
        name: Range<usize>,
        head: Range<usize>,
        range: Range<usize>,
        path: &[String],
    ) {
        let first = self.words(head.clone()).first().map(|(at, _)| at.start);
        let start = first.unwrap_or(head.start);
        let shown = self.uncommented(start..head.end);
        let shown: Vec<&str> = shown.split_whitespace().collect();
        let shown = shown.join(" ");
        let own = self.code[name.clone()].to_owned();
        let before = self.uncommented(start..name.start.max(start));
        let words: Vec<&str> = before.split_whitespace().collect();
        let apart = !words.is_empty() && before.ends_with(char::is_whitespace);
        let before = words.join(" ").len() + usize::from(apart);
        let known = shown
            .get(before..)
            .is_some_and(|rest| rest.starts_with(&own));
        let constructs = kind == SymbolKind::Method && !self.rust && own == "constructor";
        self.found.push(Definition {
            path: [path, &[own]].concat(),
            kind,
            name: name.clone(),
            head: shown,
            before: if known { before } else { 0 },
            range: start..range.end,
        });
        if constructs {
            self.properties(name.end..head.end, path);
        }
    }

    /// The fields that the parameters of a constructor are, `constructor(private a: b)`.
    fn properties(&mut self, parameters: Range<usize>, path: &[String]) {
        let end = self.group_end(parameters.start).min(parameters.end);
        let list = parameters.start + 1..end.saturating_sub(1).max(parameters.start + 1);
        let Some(parts) = self.code.get(list.clone()).map(split) else {
            return;
        };
        let mut at = list.start;
        for part in parts {
            let words = self.words(at..at + part.len());
            let field = words
                .iter()
                .take_while(|(_, word)| MODIFIERS.contains(word))
                .count();
            if let Some((name, _)) = words.get(field).filter(|_| field > 0) {
                let (name, part) = (name.clone(), at..at + part.len());
                self.add(SymbolKind::Field, name, part.clone(), part, path);
            }
            at += part.len() + 1;
        }
    }

    /// The text without comments, but with its strings.
    fn uncommented(&self, range: Range<usize>) -> String {
        let (text, code) = (&self.text[range.clone()], &self.code[range]);
        let mut shown = String::with_capacity(text.len());
        let mut at = 0;
        let mut quote = None;
        while let Some(first) = text[at..].chars().next() {
            // Quotes stay in the code, and what stands between them does not.
            let kept = code[at..].starts_with(first);
            let quotes = kept && ['"', '`', '\''].contains(&first);
            if quotes {
                quote = if quote == Some(first) {
                    None
                } else {
                    quote.or(Some(first))
                };
            }
            let comment = ["//", "/*"].iter().any(|mark| text[at..].starts_with(mark));
            // A lifetime of Rust is a quote that does not end.
            if comment && !kept && (quote.is_none() || quote == Some('\'') && self.rust) {
                let blank = code[at..].len() - code[at..].trim_start().len();
                let (end, more) = if text[at..].starts_with("//") {
                    ("\n", 0)
                } else {
                    ("*/", 2)
                };
                let length = text[at..]
                    .find(end)
                    .map_or(text.len() - at, |end| end + more);
                at += length.min(blank);
                shown.push(' ');
            } else {
                shown.push(first);
                at += first.len_utf8();
            }
        }
        shown
    }

    fn heading(&self, head: Range<usize>, place: Place) -> Heading {
        let words = self.words(head);
        let word = |index: usize| words.get(index).map_or("", |(_, word)| *word);
        let is_name = |index: usize| {
            word(index).starts_with(|first: char| is_part(first) || first == '#')
                && !word(index).starts_with(|first: char| first.is_ascii_digit())
        };
        let last = words.last().map_or("", |(_, word)| *word);
        let passes = |first: &str, then: &str| {
            let optional = words.len() == 1 || word(1) == "type";
            word(0) == first && (then.is_empty() && optional && words.len() < 3 || word(1) == then)
        };
        if self.rust && passes("pub", "use") {
            return Heading::Passes("use");
        }
        if self.rust && place == Place::Items && (last == "!" || ["if", "else"].contains(&word(0)))
        {
            return Heading::Open;
        }
        if !self.rust && passes("export", "") {
            return Heading::Passes("export");
        }
        if !self.rust && place == Place::Items && ["const", "let", "var"].contains(&last) {
            return Heading::Takes;
        }
        let mut at = 0;
        while MODIFIERS.contains(&word(at)) && !AFTER_MEMBER.contains(&word(at + 1)) {
            // `const NAME` is no modifier, but `const fn` and `const enum` are.
            let next = word(at + 1);
            let defines = word(at) == "const"
                && !["fn", "enum", "unsafe", "async", "extern", "trait"].contains(&next)
                || word(at) == "static" && self.rust;
            if defines || next.is_empty() {
                break;
            }
            at += 1;
            while ["\"", "'"].contains(&word(at)) {
                at += 1;
            }
        }
        let ends = words.iter().rfind(|(_, word)| *word != "\"");
        if self.rust && ends.is_some_and(|(_, word)| *word == "extern") {
            return Heading::Block("extern".to_owned());
        }
        let quoted = ["\"", "'"].contains(&word(at + 1));
        let outer = quoted && word(at) == "module" || word(at) == "global" && words.len() == at + 1;
        if !self.rust && place == Place::Items && outer {
            return Heading::Block(word(at).to_owned());
        }
        // A generator.
        at += usize::from(place == Place::Class && word(at) == "*");
        let kind = match word(at) {
            "impl" if self.rust => {
                let block = &self.code[words[at].0.start..words.last().map_or(0, |(at, _)| at.end)];
                let block: Vec<&str> = block
                    .split_whitespace()
                    .take_while(|word| *word != "where")
                    .collect();
                return Heading::Block(block.join(" "));
            }
            "fn" | "function" | "macro_rules" | "macro" => Some(SymbolKind::Function),
            "struct" | "union" => Some(SymbolKind::Struct),
            "enum" => Some(SymbolKind::Enum),
            "trait" | "interface" => Some(SymbolKind::Interface),
            "class" => Some(SymbolKind::Class),
            "type" => Some(SymbolKind::TypeParameter),
            "mod" => Some(SymbolKind::Module),
            "namespace" | "module" => Some(SymbolKind::Namespace),
            "const" | "static" | "let" | "var" => Some(SymbolKind::Constant),
            _ => None,
        };
        let marked = usize::from(["*", "!", "mut", "ref"].contains(&word(at + 1)));
        let named = at + 1 + marked;
        if let Some(kind) = kind.filter(|_| is_name(named)) {
            let in_type = kind == SymbolKind::Function && place == Place::Items && self.rust;
            let kind = if in_type && self.is_in_type(words[at].0.start) {
                SymbolKind::Method
            } else {
                kind
            };
            return Heading::Defines(kind, words[named].0.clone());
        }
        let next = word(at + 1);
        let block = place == Place::Class && word(at) == "static" && next.is_empty();
        let member = !block && is_name(at) && (next.is_empty() || AFTER_MEMBER.contains(&next));
        match place {
            Place::Class if member && ["(", "<"].contains(&next) => {
                Heading::Defines(SymbolKind::Method, words[at].0.clone())
            }
            Place::Class | Place::Members if member => {
                // A variant of an enum is no field.
                let variant = self.rust && next != ":";
                let kind = if variant {
                    SymbolKind::EnumMember
                } else {
                    SymbolKind::Field
                };
                Heading::Defines(kind, words[at].0.clone())
            }
            _ => Heading::Other,
        }
    }

    /// Whether a function of Rust there takes `self`.
    fn is_in_type(&self, at: usize) -> bool {
        let arguments = self.code[at..].split_once('(').map_or("", |(_, rest)| rest);
        let first = arguments.split([',', ')']).next().unwrap_or_default();
        first
            .split(|other: char| !is_word(other))
            .any(|word| word == "self")
    }

    /// The words and marks, without attributes, decorators and the brackets of `pub(crate)`.
    fn words(&self, range: Range<usize>) -> Vec<(Range<usize>, &str)> {
        let mut words: Vec<(Range<usize>, &str)> = Vec::new();
        let code = &self.code[..range.end];
        let mut at = range.start;
        while let Some(first) = code[at..].chars().next() {
            let rest = &code[at..];
            let end = at
                + if is_part(first) || first == '#' && !self.rust {
                    let own = rest[first.len_utf8()..].find(|other| !is_part(other));
                    own.map_or(rest.len(), |own| own + first.len_utf8())
                } else {
                    first.len_utf8()
                };
            let attribute = self.rust && first == '#' && words.is_empty();
            let decorator = !self.rust && first == '@';
            let raw = self.rust && rest.starts_with("r#");
            let scope = first == '(' && words.last().is_some_and(|(_, word)| *word == "pub");
            if raw {
                at += 2;
            } else if attribute {
                let open = rest.find('[').map_or(range.end, |open| at + open);
                at = self.group_end(open).min(range.end);
            } else if decorator {
                let name = rest[1..].find(|other| !(is_part(other) || other == '.'));
                let after = at + 1 + name.unwrap_or(rest.len() - 1);
                let called = code[after..].starts_with('(');
                at = if called {
                    self.group_end(after).min(range.end)
                } else {
                    after
                };
            } else if scope {
                at = self.group_end(at).min(range.end);
            } else {
                if !first.is_whitespace() {
                    words.push((at..end, &code[at..end]));
                }
                at = end;
            }
        }
        words
    }

    /// Behind the bracket that closes the one at `open`.
    fn group_end(&self, open: usize) -> usize {
        open + group_end(&self.code[open..])
    }
}

/// Where the head of the function ends that a value is; the value begins with its `=`.
fn given_end(value: &str) -> Option<usize> {
    let first = value[1..].trim_start();
    let bare = first.strip_prefix("async").unwrap_or(first).trim_start();
    let is_function = bare.starts_with("function");
    if !is_function && !bare.starts_with(['(', '<']) {
        return None;
    }
    let open = value.len() - bare.len() + bare.find('(')?;
    let close = open + group_end(&value[open..]);
    if is_function {
        return Some(close);
    }
    if !value[close..].trim_start().starts_with([':', '=']) {
        return None;
    }
    let mut at = close;
    while let Some(first) = value[at..].chars().next() {
        if value[at..].starts_with("=>") {
            return Some(at);
        }
        let group = ['(', '[', '{'].contains(&first);
        at += if group {
            group_end(&value[at..])
        } else {
            first.len_utf8()
        };
    }
    None
}

fn blanks(text: &str) -> usize {
    text.len() - text.trim_start().len()
}

fn is_part(character: char) -> bool {
    is_word(character) || character == '$'
}

/// Whether a script's statement does not end with this line.
fn goes_on(before: &str, next: &str) -> bool {
    let counts = before.ends_with("++") || before.ends_with("--");
    let open = before.trim_start().is_empty()
        || before.ends_with("=>")
        || !counts && before.ends_with(['=', ',', ':', '|', '&', '?', '+', '-', '*', '.', '<']);
    let continued = ["extends ", "implements ", "=>"]
        .iter()
        .any(|word| next.starts_with(word));
    open || continued
        || next.starts_with(['{', '.', ',', ':', '?', '=', '|', '&', '+', ')', ']', '>'])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(file: &str, text: &str) -> Vec<String> {
        let found = of(file, text);
        for one in &found {
            assert_eq!(&text[one.name.clone()], one.name(), "{text}");
        }
        let told = found
            .iter()
            .map(|one| format!("{} | {}", one.path.join("/"), one.head));
        told.collect()
    }

    #[test]
    fn rust_items_have_their_heads() {
        let text = r#"
            //! fn none() {}
            use a::{b, c};
            #[derive(Debug)]
            pub(crate) struct A<T: Fn(u32) -> u8> { #[x(y = "}")] pub a: Vec<(T, u8)>, b: u32 }
            struct B(pub u32, u8);
            enum C { One, Two(u32), Three { a: u8 }, Four = 4 }
            impl<T> A<T> where T: Copy {
                pub async fn go<F: Fn(u32)>(&self, f: F) -> [u8; 3] { fn inner() {} if a < b {} '}' }
                const N: usize = 1 << 3;
                fn r#type() {}
            }
            trait D: Copy { type E; fn f(&self); fn g(self) {} }
            extern "C" { fn h(a: u32); }
            pub static mut S: &str = "fn s() {}";
            type F = Vec<u8>;
            macro_rules! m { () => { fn n() {} } }
            mod o { pub fn p() {} }
            const fn q() {}
            lazy! { fn t() {} }
            union U { a: u8 }
        "#;
        assert_eq!(
            found("a.rs", text),
            [
                "A | pub(crate) struct A<T: Fn(u32) -> u8>",
                "A/a | pub a: Vec<(T, u8)>",
                "A/b | b: u32",
                "B | struct B(pub u32, u8)",
                "C | enum C",
                "C/One | One",
                "C/Two | Two(u32)",
                "C/Three | Three",
                "C/Three/a | a: u8",
                "C/Four | Four",
                "impl<T> A<T>/go | pub async fn go<F: Fn(u32)>(&self, f: F) -> [u8; 3]",
                "impl<T> A<T>/N | const N: usize",
                "impl<T> A<T>/type | fn r#type()",
                "D | trait D: Copy",
                "D/E | type E",
                "D/f | fn f(&self)",
                "D/g | fn g(self)",
                "extern/h | fn h(a: u32)",
                "S | pub static mut S: &str",
                "F | type F = Vec<u8>",
                "m | macro_rules! m",
                "o | mod o",
                "o/p | pub fn p()",
                "q | const fn q()",
                "t | fn t()",
                "U | union U",
                "U/a | a: u8",
            ]
        );
    }

    #[test]
    fn scripts_have_their_heads() {
        let text = r#"
            import { a } from "b"
            export default async function f(a: { b: string }, c = "}"): Promise<{ d: 1 }> { const x = 1 }
            export const g = async (a: () => void): Promise<void> => { const y = 1 }
            const h = (1 + 2)
              * 3
            let i: string, j = { k() {} }
            @Injectable({ a: 1 })
            export abstract class K<T> extends L<{ a: T }> implements M {
              private readonly m?: Map<string, number> = new Map()
              #n = 1
              static o = (a: number) => { return a }
              static { init() }
              constructor(private a: string) { super() }
              get p(): number { return /[/"}]/.test(`${this.q({})}`) ? 1 : 2 }
              abstract q(a: string): void
            }
            interface N { a: string; b(c: number): void
              on: () => { a: 1 }
            }
            type O = { a: string, b: number }
            type P =
              | "a"
              | Q
            declare enum R { A = 1, B }
            namespace S { export function t(): void {} }
            if (a) { function none() {} }
        "#;
        assert_eq!(
            found("a.ts", text),
            [
                "f | export default async function f(a: { b: string }, c = \"}\"): Promise<{ d: 1 }>",
                "g | export const g = async (a: () => void): Promise<void>",
                "h | const h",
                "i | let i: string, j",
                "K | export abstract class K<T> extends L<{ a: T }> implements M",
                "K/m | private readonly m?: Map<string, number>",
                "K/#n | #n",
                "K/o | static o = (a: number)",
                "K/constructor | constructor(private a: string)",
                "K/a | private a: string",
                "K/p | get p(): number",
                "K/q | abstract q(a: string): void",
                "N | interface N",
                "N/a | a: string",
                "N/b | b(c: number): void",
                "N/on | on: () => { a: 1 }",
                "O | type O",
                "O/a | a: string",
                "O/b | b: number",
                "P | type P = | \"a\" | Q",
                "R | declare enum R",
                "R/A | A",
                "R/B | B",
                "S | namespace S",
                "S/t | export function t(): void",
            ]
        );
    }

    fn names(file: &str, text: &str) -> Vec<String> {
        let found = of(file, text);
        found.iter().map(|one| one.path.join("/")).collect()
    }

    #[test]
    fn what_looks_like_other_code_does_not_hide_the_rest() {
        for before in [
            "const a = p.bad && <p>Can't load</p>",
            "const a = <a>http://b.c</a>",
            "function a() { return <p>:( {b}</p> }",
            "function a(b) { if (b) /[{\"]/.test(b) }",
            "function a() { return <p>it's {b ? \"c\" : 'd'}</p> }",
            "const a = 1 /* { */",
            "const a = `${b(`}`)}`",
            "const a = `${b ? c`<p>Don't {</p>` : null}`",
            "const a = `${'}'}${{ b: `` }}`",
        ] {
            let text = format!("{before}\nexport function gone() {{}}\n");
            assert_eq!(names("a.tsx", &text), ["a", "gone"], "{before}");
        }
        assert_eq!(names("a.ts", "let a = 1\ni++\nfunction b() {}"), ["a", "b"]);
    }

    #[test]
    fn less_common_definitions_are_read_too() {
        for (text, all) in [
            ("export const { a, b: c } = d.e", &["a", "c"][..]),
            ("class A { *b() {} async *c() {} }", &["A", "A/b", "A/c"]),
            ("declare module \"a\" { function b(): void }", &["module/b"]),
            (
                "declare global { interface A { b: 1 } }",
                &["global/A", "global/A/b"],
            ),
            (
                "export const { a = false, b = [c, d], e } = f",
                &["a", "b", "e"],
            ),
            (
                "class A { constructor(private b: B, c: C, readonly d = 1) {} }",
                &["A", "A/constructor", "A/b", "A/d"],
            ),
            ("export { a, b as c } from './d'", &["export/a", "export/c"]),
        ] {
            assert_eq!(names("a.ts", text), all, "{text}");
        }
        for (text, all) in [
            (
                "cfg_if! { if #[cfg(a)] { fn b() {} } else { fn c() {} } }",
                &["b", "c"][..],
            ),
            ("thread_local! { static A: u8 = 1; }", &["A"]),
            ("lazy_static! { pub static ref A: u8 = 1; }", &["A"]),
            ("pub use a::{b, c as d};", &["use/b", "use/d"]),
        ] {
            assert_eq!(names("a.rs", text), all, "{text}");
        }
    }

    #[test]
    fn a_definition_serves_when_no_use_has_to_change() {
        let serves = |file: &str, was: &str, now: &str| of(file, now)[0].serves(&of(file, was)[0]);
        for (file, was, now, same) in [
            ("a.ts", "function a(b = 1) {}", "function a(b = 2) {}", true),
            ("a.ts", "type A = (b: 1) => 1", "type A = (c: 1) => 1", true),
            (
                "a.ts",
                "type A = (b: 1) => 1",
                "type A = (b: 2) => 1",
                false,
            ),
            (
                "a.js",
                "function a({ b }) {}",
                "function a({ c }) {}",
                false,
            ),
            (
                "a.rs",
                "fn a(b: u8, c: u8) {}",
                "fn a(b: u8, d: u8) {}",
                true,
            ),
            (
                "a.rs",
                "fn a(b: u8, c: u8) {}",
                "fn a(c: u8, b: u8) {}",
                false,
            ),
            ("a.rs", "fn a() {}", "pub fn a() {}", true),
            ("a.rs", "pub fn a() {}", "pub(crate) fn a() {}", false),
            (
                "a.rs",
                "pub(crate) fn a() {}",
                "pub(super) fn a() {}",
                false,
            ),
            (
                "a.rs",
                "pub(crate) fn p(b: u8) {}",
                "pub(crate) fn p(c: u8) {}",
                true,
            ),
            ("a.rs", "struct A(pub u8);", "struct A(u8);", false),
            ("a.ts", "export function a() {}", "function a() {}", false),
            (
                "a.ts",
                "export default function a() {}",
                "export function a() {}",
                false,
            ),
            (
                "a.ts",
                "const a = (b: 1) => 1",
                "const a = (c: 1) => 2",
                true,
            ),
            (
                "a.ts",
                "const a = (b: 1, c: 1) => 1",
                "const a = (c: 1, b: 1) => 1",
                false,
            ),
            (
                "a.ts",
                "type A = \"b\" /* c */",
                "type A = \"d\" /* c */",
                false,
            ),
            (
                "a.ts",
                "const a = (b: 1): (() => 2) => 1",
                "const a = (b: 1): (() => 3) => 1",
                false,
            ),
        ] {
            assert_eq!(serves(file, was, now), same, "{was} -> {now}");
        }
    }

    /// With a pass over the blanks for each of their bytes this takes minutes.
    #[test]
    fn a_long_string_or_comment_costs_no_more_than_code() {
        let long = "a ".repeat(500_000);
        for (file, text) in [
            ("a.rs", format!("const A: &str = \"{long}\";\nfn b() {{}}")),
            (
                "a.rs",
                format!("const A: u8 = 1; /* {long} */\nfn b() {{}}"),
            ),
            (
                "a.ts",
                format!("type A = 1 {}\nfunction b() {{}}", "// a\n".repeat(100_000)),
            ),
            ("a.ts", format!("const A = `{long}`\nfunction b() {{}}")),
            ("a.ts", format!("const A = 1 // {long}\nfunction b() {{}}")),
        ] {
            let start = std::time::Instant::now();
            assert_eq!(names(file, &text), ["A", "b"]);
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "{file}"
            );
        }
    }

    #[test]
    fn a_component_has_the_definitions_of_its_scripts() {
        let text = "<p>{'function a() {}'}</p>\n<script lang=\"ts\">\nfunction b(c: 1) {}\n</script>\n{#if d}{/if}";
        assert_eq!(found("A.svelte", text), ["b | function b(c: 1)"]);
        assert_eq!(found("a.md", text), [""; 0]);
        let props = "<script>\nlet { label, wide: broad = 1 } = $props()\n</script>";
        assert_eq!(names("A.svelte", props), ["label", "broad"]);
    }

    #[test]
    fn a_key_leaves_out_what_no_use_depends_on() {
        let key = |file: &str, text: &str| of(file, text)[0].key();
        for (one, other) in [
            ("fn f(a: u32) {}", "pub fn f(\n    mut b: u32,\n) {\n}"),
            ("pub(crate) fn f(&self) {}", "fn f(&self) { 1 }"),
            ("fn f<F: Fn(u8)>(a: F) {}", "fn f<F: Fn(u8)>(_: F) {}"),
        ] {
            assert_eq!(key("a.rs", one), key("a.rs", other));
        }
        for (one, other) in [
            ("fn f(a: u32) {}", "fn f(a: u64) {}"),
            ("fn f(a: u32, b: u32) {}", "fn f(a: u32) {}"),
            ("fn f(self) {}", "fn f(&self) {}"),
            ("fn f() {}", "async fn f() {}"),
            ("fn f() {}", "fn f(self) {}"),
        ] {
            assert_ne!(key("a.rs", one), key("a.rs", other));
        }
        assert_eq!(
            key("a.ts", "function f(a: 1) {}"),
            key("a.ts", "export function f(b: 1) {}")
        );
        for other in ["function f({ b }: 1) {}", "function f({ b, c = 2 }: 1) {}"] {
            assert_eq!(key("a.tsx", "function f(a: 1) {}"), key("a.tsx", other));
        }
        assert_eq!(
            key("a.rs", "fn f((a, b): (u8, u8)) {}"),
            key("a.rs", "fn f((c, _): (u8, u8)) {}")
        );
        for other in [
            "function f(...a: 1) {}",
            "function f({ a }?: 1) {}",
            "function f(a: 1 = 2) {}",
            "function f(a?: 1) {}",
            "function f(): 1 {}",
        ] {
            assert_ne!(key("a.ts", "function f(a: 1) {}"), key("a.ts", other));
        }
        assert_ne!(
            key("a.js", "function f() {}"),
            key("a.js", "function f(a) {}")
        );
    }

    #[test]
    fn a_text_that_ends_anywhere_is_read() {
        let rust = "impl<A: B<{ 1 }>> C for D { fn e(&self) -> [u8; 2] { \"}\"; 'я' } const F: G = r#\"#; }";
        let script = "class A { b = (c: D<E>) => { /[/}я]/; `${f(\"}\")}` }\n@g({}) h?(): i }\ntype J = { k: 'l' } }";
        for (file, text) in [
            ("a.rs", rust),
            ("a.ts", script),
            ("a.svelte", "<script a>b</script>"),
        ] {
            for end in (0..=text.len()).filter(|end| text.is_char_boundary(*end)) {
                for start in (0..=end).filter(|start| text.is_char_boundary(*start)) {
                    let part = &text[start..end];
                    for one in of(file, part) {
                        assert!(!one.key().is_empty(), "{part}");
                        assert!(part.get(one.range.clone()).is_some(), "{part}");
                    }
                }
            }
        }
    }
}
