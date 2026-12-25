//! What the text of the Rust files says where rust-analyzer does not: which files may define a name that its cut list
//! leaves out, and which places may use one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::backend::Session;
use crate::mentions::is_word;
use crate::projects::MAX_READ;
use crate::symbols::{Selector, SymbolKind};

/// The files that may define what the selector names; `None` when they are too many to read, or not all can be searched.
/// It never leaves out a file that does define it, because the caller takes a single hit for the only one. Only hidden
/// directories and what cargo has built are not looked into: other checkouts of the project stand there.
/// rust-analyzer lists what stands in the text, so the names of what a symbol stands in are there too.
pub fn files_defining(session: &Session, selector: &Selector) -> Option<Vec<String>> {
    let name = selector.name();
    let name = name.strip_prefix("r#").unwrap_or(name);
    let containers: Vec<String> = selector.containers().flat_map(words_of).collect();
    let mut defining = Vec::new();
    for (file, text) in reading(session, |text| text.contains(name)).ok()? {
        let code = code(&text);
        let heads = impl_heads(&code);
        let held = containers.iter().all(|word| may_hold(&code, &heads, word));
        if held && may_define(&code, name) {
            defining.push(file);
        }
    }
    (defining.len() <= MAX_READ).then_some(defining)
}

/// What is asked about, as far as it tells how it may be used.
pub struct Used<'a> {
    pub name: &'a str,
    pub kind: Option<SymbolKind>,
    /// The type, for what stands in an impl block of the type itself.
    pub own_type: Option<&'a str>,
}

/// A place that may use what is asked about.
pub struct Candidate {
    pub file: String,
    /// From 0, as the column, which counts characters.
    pub line: u32,
    pub column: u32,
    /// The line, without the blanks around it.
    pub text: String,
    /// It stands where the server may know nothing although it has loaded the file.
    pub unsure: bool,
}

/// The places in all Rust files that may use it by their text, those in files with the name of its type first.
pub fn candidates(session: &Session, used: &Used) -> Result<Vec<Candidate>, String> {
    let own_type = used.own_type;
    let holds =
        |text: &str| text.contains(used.name) || own_type.is_some_and(|own| text.contains(own));
    let files = reading(session, holds)?;
    let mut types: BTreeSet<&str> = own_type.into_iter().collect();
    if let Some(own) = own_type {
        types.extend(files.iter().flat_map(|(_, text)| other_names(text, own)));
    }
    let mut candidates = Vec::new();
    for (file, text) in &files {
        let about_type = types.iter().any(|name| text.contains(name));
        let places = used.places_in(text, &types).into_iter();
        candidates.extend(places.map(|place| (!about_type, candidate(file, text, place))));
    }
    candidates.sort_by_key(|(last, _)| *last);
    Ok(candidates.into_iter().map(|(_, found)| found).collect())
}

fn candidate(file: &str, text: &str, (at, unsure): (usize, bool)) -> Candidate {
    let start = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let whole = text[start..].lines().next().unwrap_or_default();
    let number = |count: usize| u32::try_from(count).unwrap_or(u32::MAX);
    Candidate {
        file: file.to_owned(),
        line: number(text[..start].matches('\n').count()),
        column: number(text[start..at].chars().count()),
        text: whole.trim().to_owned(),
        unsure,
    }
}

/// What else the text calls the type: `B` in `use a::A as B` and in `type B = a::A`.
fn other_names<'a>(text: &'a str, own: &str) -> Vec<&'a str> {
    let mut names = Vec::new();
    for (_, before, after) in places(text, own) {
        let first = |text: &'a str| text.trim_start().split(|next| !is_word(next)).next();
        let renamed = after.trim_start().strip_prefix("as ").and_then(first);
        let line = before
            .rsplit(['\n', ';', '{', '}'])
            .next()
            .unwrap_or_default();
        let aliased = line
            .rsplit_once("type ")
            .filter(|(_, rest)| rest.contains('='));
        let aliased = aliased.and_then(|(_, rest)| first(rest));
        names.extend(renamed.into_iter().chain(aliased));
    }
    names.retain(|name| !name.is_empty() && *name != "_");
    names
}

/// The Rust files whose contents are wanted, relative to the workspace, with these contents.
fn reading(
    session: &Session,
    wanted: impl Fn(&str) -> bool,
) -> Result<Vec<(String, String)>, String> {
    let root = session.root();
    let in_time = || {
        let late = || "the time ran out; raise --timeout".to_owned();
        session.has_time().then_some(()).ok_or_else(late)
    };
    let mut found = Vec::new();
    for (path, shown) in sources(root, in_time)? {
        in_time()?;
        let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let contents = String::from_utf8_lossy(&bytes);
        if wanted(&contents) {
            let file = shown.strip_prefix(root).unwrap_or(&shown);
            found.push((file.to_string_lossy().into_owned(), contents.into_owned()));
        }
    }
    Ok(found)
}

/// The Rust files below `root` by their canonical paths, each with a path that leads to it. Links are followed, also out
/// of the workspace. Hidden directories and cargo's `target` are left out.
pub fn sources(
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

/// The text without its comments and what stands in strings: blanks are there instead, so that every byte keeps its place.
fn code(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut blanked: Vec<Range<usize>> = Vec::new();
    let find = |from: usize, end: &str| {
        let found = bytes[from.min(bytes.len())..]
            .windows(end.len())
            .position(|window| window == end.as_bytes());
        found.map_or(bytes.len(), |found| from + found)
    };
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let start = at;
        if rest.starts_with(b"//") {
            at = find(at, "\n");
            blanked.push(start..at);
        } else if rest.starts_with(b"/*") {
            at = comment_end(bytes, at);
            blanked.push(start..at);
        } else if rest[0] == b'"' {
            at += 1;
            while at < bytes.len() && bytes[at] != b'"' {
                at += if bytes[at] == b'\\' { 2 } else { 1 };
            }
            at = at.min(bytes.len());
            blanked.push(start + 1..at);
            at += 1;
        } else if rest.starts_with(b"'\\") {
            // The escaped character may be a quote itself.
            at = find(at + 3, "'");
            blanked.push(start + 1..at);
            at += 1;
        } else if rest[0] == b'\'' {
            // A character, or a lifetime.
            let character = text[at + 1..].chars().next().map_or(0, char::len_utf8);
            let quoted = bytes.get(at + 1 + character) == Some(&b'\'');
            at += 1;
            if quoted && character > 0 {
                blanked.push(at..at + character);
                at += character + 1;
            }
        } else if is_word_byte(rest[0]) {
            let length = rest.iter().take_while(|byte| is_word_byte(**byte)).count();
            at += length;
            let hashes = bytes[at..].iter().take_while(|byte| **byte == b'#').count();
            let raw = [&b"r"[..], b"br", b"cr"].contains(&&rest[..length]);
            if raw && bytes.get(at + hashes) == Some(&b'"') {
                let inside = at + hashes + 1;
                let end = format!("\"{}", "#".repeat(hashes));
                at = find(inside, &end);
                blanked.push(inside..at);
                at = (at + end.len()).min(bytes.len());
            }
        } else {
            at += 1;
        }
    }
    let mut code = String::with_capacity(text.len());
    let mut done = 0;
    for blank in blanked {
        code.push_str(&text[done..blank.start]);
        let ends = |byte: &u8| if *byte == b'\n' { '\n' } else { ' ' };
        code.extend(bytes[blank.clone()].iter().map(ends));
        done = blank.end;
    }
    code.push_str(&text[done..]);
    code
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

/// The end of the block comment that starts at `at`; others may stand in it.
fn comment_end(bytes: &[u8], at: usize) -> usize {
    let mut at = at + 2;
    let mut depth = 1;
    while depth > 0 && at < bytes.len() {
        let step = match bytes[at..].get(..2) {
            Some(b"/*") => {
                depth += 1;
                2
            }
            Some(b"*/") => {
                depth -= 1;
                2
            }
            _ => 1,
        };
        at += step;
    }
    at
}

/// The places of the word in code, each with what stands before and after it.
fn places<'a>(code: &'a str, word: &str) -> impl Iterator<Item = (usize, &'a str, &'a str)> {
    let found = code.match_indices(word);
    found.filter_map(move |(at, found)| {
        let (before, after) = (&code[..at], &code[at + found.len()..]);
        let whole = !before.ends_with(is_word) && !after.starts_with(is_word);
        whole.then(|| (at, before.strip_suffix("r#").unwrap_or(before), after))
    })
}

/// From each `impl` to the brace that opens its block, or to the end of what it stands in when it opens none.
fn impl_heads(code: &str) -> Vec<Range<usize>> {
    places(code, "impl")
        .map(|(at, _, after)| {
            let mut open = Vec::new();
            let mut last = ' ';
            let end = after.char_indices().find(|(_, character)| {
                let inner = open.last().copied();
                let ends = match character {
                    '{' if inner.is_none() => true,
                    '(' | '[' | '{' => {
                        open.push(*character);
                        false
                    }
                    '<' if inner != Some('{') => {
                        open.push('<');
                        false
                    }
                    // Not that of `->`, nor a comparison in `{ N > 1 }`.
                    '>' if inner == Some('<') && !['-', '='].contains(&last) => {
                        open.pop();
                        false
                    }
                    ')' | ']' | '}' => open.pop().is_none(),
                    _ => false,
                };
                last = *character;
                ends
            });
            at..end.map_or(code.len(), |(end, _)| code.len() - after.len() + end)
        })
        .collect()
}

/// What stands before the name of an item.
const DEFINING: [&str; 11] = [
    "const", "enum", "fn", "macro", "mod", "mut", "static", "struct", "trait", "type", "union",
];

/// Whether the name that follows is that of an item.
fn names_an_item(before: &str) -> bool {
    let before = before.trim_end();
    if let Some(before) = before.strip_suffix('!') {
        return last_word(before) == "macro_rules";
    }
    DEFINING.contains(&last_word(before))
}

/// The word that ends the text.
fn last_word(text: &str) -> &str {
    let text = text.trim_end();
    let start = text.trim_end_matches(is_word).len();
    &text[start..]
}

/// The words that name a container; none for a block of `extern "C"`, which has no name.
fn words_of(container: &str) -> Vec<String> {
    let code = code(container);
    let words = code.split(|character| !is_word(character));
    let words = words.filter(|word| !["", "extern", "impl", "r"].contains(word));
    words.map(str::to_owned).collect()
}

/// Whether something may stand in what the word names: an item or a variant of that name, or an impl block with the word
/// in its head.
fn may_hold(code: &str, heads: &[Range<usize>], word: &str) -> bool {
    let in_head = |at| heads.iter().any(|head| head.contains(&at));
    places(code, word).any(|(at, ..)| in_head(at)) || may_define(code, word)
}

/// Whether the code may define an item, a field or a variant of this name. It may say so of code that does not, never the
/// other way round.
fn may_define(code: &str, name: &str) -> bool {
    places(code, name).any(|(_, before, after)| {
        let (head, next) = (before.trim_end(), after.trim_start());
        let begins = head.is_empty() || head.ends_with(['{', '(', ',', ']', ')', '}']);
        let begins = begins || ["pub", "unsafe"].contains(&last_word(head));
        let goes_on = next.is_empty() || next.starts_with([':', ',', '(', '{', '=', '}']);
        names_an_item(before) || begins && goes_on && !next.starts_with("::")
    })
}

/// Definitions and calls of macros, with their arguments.
fn macros(code: &str) -> Vec<Range<usize>> {
    let calls = code.match_indices('!').filter_map(|(at, _)| {
        let after = &code[at + 1..];
        // `macro_rules! name {`.
        let named = after.trim_start().trim_start_matches(is_word).trim_start();
        let called = code[..at].trim_end().ends_with(is_word) && named.starts_with(['(', '[', '{']);
        called.then(|| at..at + 1 + group_end(after))
    });
    let by_keyword = places(code, "macro").map(|(at, _, after)| {
        let open = after.find('{').unwrap_or(after.len());
        at..code.len() - after.len() + open + group_end(&after[open..])
    });
    calls.chain(by_keyword).collect()
}

/// What stands under a `cfg`: from the attribute to the end of the item, or of the file for an inner attribute.
fn switched(code: &str) -> Vec<Range<usize>> {
    let words = ["cfg", "cfg_attr"].into_iter();
    let switched = words.flat_map(|word| places(code, word));
    let switched = switched.filter_map(|(at, before, after)| {
        let head = before.trim_end().strip_suffix('[')?.trim_end();
        if head.ends_with('!') {
            return Some(at..code.len());
        }
        let start = code.len() - after.len() + after.find(']').unwrap_or(after.len());
        head.ends_with('#')
            .then(|| at..start + item_end(&code[start..]))
    });
    switched.collect()
}

/// The end of the first pair of brackets, with all that stands in it.
fn group_end(code: &str) -> usize {
    let mut depth = 0_usize;
    let end = code.char_indices().find(|(_, character)| {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => return false,
        }
        depth == 0
    });
    end.map_or(code.len(), |(end, _)| end + 1)
}

/// The end of the item, field or statement behind the `]` of its attribute.
fn item_end(code: &str) -> usize {
    let mut depth = 0_usize;
    let mut characters = code.char_indices().skip(1);
    let end = characters.find(|(_, character)| match character {
        '(' | '[' | '{' => {
            depth += 1;
            false
        }
        ')' | ']' | '}' if depth == 0 => true,
        ')' | ']' | '}' => {
            depth -= 1;
            depth == 0 && *character == '}'
        }
        ';' | ',' => depth == 0,
        _ => false,
    });
    end.map_or(code.len(), |(end, _)| end + 1)
}

/// The lines of examples in documentation comments, without the marks of the comments.
fn examples(text: &str) -> Vec<Range<usize>> {
    let mut examples = Vec::new();
    let mut inside = false;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let trimmed = line.trim_start();
        let documentation = ["///", "//!"]
            .iter()
            .find_map(|mark| trimmed.strip_prefix(mark));
        match documentation {
            Some(shown) if shown.trim_start().starts_with("```") => inside = !inside,
            Some(shown) if inside => examples.push(end - shown.len()..end),
            Some(_) => {}
            None => inside = false,
        }
        start = end;
    }
    examples
}

impl Used<'_> {
    /// Where the text may use it, in code and in the examples of the documentation, and whether the server may know
    /// nothing there. `types` are all names of its type.
    fn places_in(&self, text: &str, types: &BTreeSet<&str>) -> Vec<(usize, bool)> {
        if !text.contains(self.name) {
            return Vec::new();
        }
        let has_type = types.iter().any(|name| places(text, name).next().is_some());
        let may_be =
            |(_, before, after): &(usize, &str, &str)| self.may_be(types, has_type, before, after);
        let code = code(text);
        let unsure = [macros(&code), switched(&code)].concat();
        let unsure = |at: usize| unsure.iter().any(|range| range.contains(&at));
        let in_code = places(&code, self.name).filter(may_be);
        let mut found: Vec<(usize, bool)> = in_code.map(|(at, ..)| (at, unsure(at))).collect();
        for example in examples(text) {
            let uses = places(&text[example.clone()], self.name).filter(may_be);
            found.extend(uses.map(|(at, ..)| (example.start + at, true)));
        }
        found.sort_unstable();
        found
    }

    /// Whether the name between the two may be the one asked about.
    fn may_be(&self, types: &BTreeSet<&str>, has_type: bool, before: &str, after: &str) -> bool {
        let (head, next) = (before.trim_end(), after.trim_start());
        // `$f`, and the kind of argument in `$x:f`.
        let argument = head
            .strip_suffix(':')
            .is_some_and(|head| head.trim_end().trim_end_matches(is_word).ends_with('$'));
        if before.ends_with('$') || argument {
            return false;
        }
        // Only that of a trait is defined more than once.
        let defined = self.own_type.is_none() && last_word(head) == "fn";
        let path = head.strip_suffix("::");
        let reached =
            head.ends_with('.') || path.is_some_and(|path| self.may_reach(types, has_type, path));
        match (self.kind, self.own_type) {
            (Some(SymbolKind::Method), _) | (Some(SymbolKind::Function), Some(_)) => {
                reached || defined
            }
            (Some(SymbolKind::Field), _) => {
                let named = next.starts_with(':') && !next.starts_with("::");
                let begins =
                    head.ends_with(['{', ',']) || ["mut", "ref"].contains(&last_word(head));
                let short = begins && next.starts_with([',', '}']);
                head.ends_with('.') || named || short
            }
            _ => true,
        }
    }

    /// Not through the name of another type, as in `Vec::new` when it is the `new` of `Stack`, nor through `Self` in a file
    /// that does not name the type.
    fn may_reach(&self, types: &BTreeSet<&str>, has_type: bool, path: &str) -> bool {
        let word = last_word(path);
        let plain = word.starts_with(char::is_uppercase)
            && !path.trim_end().trim_end_matches(is_word).ends_with('$');
        let own = types.contains(word) || word == "Self" && has_type;
        !plain || self.own_type.is_none() || own
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn comments_and_strings_are_blank_and_all_else_keeps_its_place() {
        for (text, expected) in [
            ("a // fn f\nb", "a        \nb"),
            ("a /* x /* y */ z */ b", "a                   b"),
            ("a \"/* \\\" \" b", "a \"      \" b"),
            ("r#\"a \" b\"# c", "r#\"     \"# c"),
            ("br\"\\\" c", "br\" \" c"),
            ("'\"' f::<'a>('\\'', 'я')", "' ' f::<'a>('  ', '  ')"),
            ("fn r#type() {}", "fn r#type() {}"),
            ("a /* b", "a     "),
            ("a \"b", "a \" "),
        ] {
            assert_eq!(code(text), expected, "{text}");
        }
    }

    #[test]
    fn a_definition_is_told_from_a_use() {
        for text in [
            "pub(crate) async fn f() {}",
            "fn\n    f<T>() {}",
            "fn /* a */ f() {}",
            "fn // a\n f() {}",
            "impl A {fn f() {}}",
            "pub trait f {}",
            "static mut f: u8 = 0;",
            "macro_rules! f { () => {} }",
            "macro_rules ! f { () => {} }",
            "mod r#f;",
            "struct A {\n    /// Its size\n    f: u8,\n}",
            "struct A { a: u8, pub(in a::b) f: u8 }",
            "struct A { pub f : u8, }",
            "struct A { unsafe f: u8 }",
            "struct A { #[x] f: u8 }",
            "enum E { f }",
            "enum E { A, f(u8), B }",
            "enum E {\r\n    A, // one\r\n    f = 2,\r\n}",
            "enum E { /* one */ f { a: u8 } }",
        ] {
            assert!(may_define(&code(text), "f"), "{text}");
        }
        for text in [
            "a.f();",
            "a::f(b);",
            "use a::f;",
            "let a = f(b);",
            "return f;",
            "fn off() {}",
            "// fn f",
            "\"fn f\"",
            "f::a();",
            "if !f {}",
        ] {
            assert!(!may_define(&code(text), "f"), "{text}");
        }
    }

    #[test]
    fn what_a_symbol_may_stand_in_is_told_from_a_mention() {
        let holds = |text: &str| {
            let code = code(text);
            may_hold(&code, &impl_heads(&code), "A")
        };
        for text in [
            "struct A;",
            "pub mod r#A {}",
            "enum B { C, A { f: u8 } }",
            "impl<T> A<T> {\n}",
            "impl<\n    T,\n> B for a::A<T> {\n}",
            "impl B<{ 1 }> for A {}",
            "impl B<{\n    N > 1\n}> for A {}",
            "impl B<[u8; 32]> for A {}",
            "impl<const N: usize> B<fn([u8; N]) -> C<u8>> for A {}",
            "impl B /* ; { */ for A {}",
            "unsafe impl !Send for A {}",
            "fn f(b: impl B) {}\nimpl A {}",
        ] {
            assert!(holds(text), "{text}");
        }
        for text in [
            "use a::A;",
            "impl B {\n    fn f(a: A) {}\n}",
            "impl B for C {}\nlet a = A;",
            "fn f(b: impl B) -> A {}",
        ] {
            assert!(!holds(text), "{text}");
        }
    }

    #[test]
    fn a_container_is_looked_for_by_the_words_that_are_code() {
        for (container, expected) in [
            ("r#type", &["type"][..]),
            ("impl<T> a::B<T> for C", &["T", "a", "B", "T", "for", "C"]),
            ("impl A<'x', \"y\"> /* z */", &["A"]),
            ("extern \"C\"", &[]),
            ("extern", &[]),
        ] {
            assert_eq!(words_of(container), expected, "{container}");
        }
    }

    #[test]
    fn a_type_by_another_name_is_still_the_type() {
        for (text, expected) in [
            ("pub use a::{Stack as Pile, B};", &["Pile"][..]),
            ("pub(crate) type Pile<T> = a::Stack<T>;", &["Pile"]),
            (
                "use a::Stack;\nfn f(b: Stack) -> B { type_of(b) as Stack }",
                &[],
            ),
            ("use a::Stack as _;", &[]),
        ] {
            assert_eq!(other_names(text, "Stack"), expected, "{text}");
        }
        let used = Used {
            name: "new",
            kind: Some(SymbolKind::Function),
            own_type: Some("Stack"),
        };
        let types = BTreeSet::from(["Stack", "Pile"]);
        for (text, expected) in [
            ("Stack::new()", 1),
            ("$crate::Pile::new()", 1),
            ("Vec::new()", 0),
            ("$name::new()", 1),
            ("pile::new()", 1),
            ("impl Stack { fn a() { Self::new() } }", 1),
            ("impl Vec { fn a() { Self::new() } }", 0),
            ("fn new() {}", 0),
        ] {
            assert_eq!(used.places_in(text, &types).len(), expected, "{text}");
        }
    }

    #[test]
    fn places_the_server_may_know_nothing_of_are_marked() {
        let source = "\
//! ```
//! x.f(); // unsure
//! ```
//! x.f();
fn a() { x.f() }
macro_rules! b { ($x:expr) => { $x.f() } } // unsure
fn c() { d!(x.f()); } // unsure
fn e() { !(x.f()) }
#[cfg(windows)]
fn g() {
    x.f(); // unsure
}
fn h() { x.f() }
macro i($x:expr) { $x.f() } // unsure
fn j() {
    #[cfg(windows)]
    x.f(); // unsure
    x.f();
}
struct K {
    #[cfg(windows)]
    a: [u8; { x.f() }], // unsure
    b: [u8; { x.f() }],
}
/// ```no_run
/// x.f(); // unsure
fn l() { x.f() }
mod m {
    #![cfg(windows)]
    x.f(); // unsure
}
";
        let used = Used {
            name: "f",
            kind: Some(SymbolKind::Method),
            own_type: Some("A"),
        };
        let lines: Vec<&str> = source.lines().collect();
        let mut found = 0;
        for place in used.places_in(source, &BTreeSet::from(["A"])) {
            let candidate = candidate("", source, place);
            let line = lines[candidate.line as usize];
            assert_eq!(candidate.unsure, line.contains("// unsure"), "{line}");
            assert_eq!(&line[candidate.column as usize..][..1], "f", "{line}");
            found += 1;
        }
        // All but the line of the documentation that is no example.
        assert_eq!(found, source.matches(".f()").count() - 1);
    }

    #[test]
    fn a_use_is_told_by_the_kind_of_what_is_asked_about() {
        let source = "\
x.f();
fn f() {}
($f:expr, $g:f);
f(1);
A::f(x);
C { f: 1, g };
let C { ref mut f } = c;
use a::f;
x
    .f();
";
        let lines = |kind, own_type: Option<&str>| -> Vec<u32> {
            let used = Used {
                name: "f",
                kind: Some(kind),
                own_type,
            };
            let types = own_type.into_iter().collect();
            let found = used.places_in(source, &types).into_iter();
            found
                .map(|place| candidate("", source, place).line + 1)
                .collect()
        };
        // A method of a trait has a definition in every type.
        assert_eq!(lines(SymbolKind::Method, None), [1, 2, 5, 8, 10]);
        assert_eq!(lines(SymbolKind::Method, Some("A")), [1, 5, 8, 10]);
        assert_eq!(lines(SymbolKind::Function, Some("B")), [1, 8, 10]);
        assert_eq!(lines(SymbolKind::Field, None), [1, 6, 7, 10]);
        assert_eq!(lines(SymbolKind::Function, None), [1, 2, 4, 5, 6, 7, 8, 10]);
    }
}
