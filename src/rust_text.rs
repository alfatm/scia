//! What the text of the Rust files says where rust-analyzer does not: which files may define a name that its cut list
//! leaves out, and which places may use one.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::backend::Session;
use crate::definitions::{self, Definition, split};
use crate::mentions::is_word;
use crate::modules::Module;
use crate::navigation::MAX_LINE_CHARACTERS;
use crate::projects::{MAX_READ, rust_files_with};
use crate::symbols::{Selector, SymbolKind, impl_target};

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
        let module = Module::of(session.root(), &file);
        let in_module = module.is_some_and(|module| !selector.within(&module).is_empty());
        let code = code(&text);
        let heads = impl_heads(&code);
        let mut containers = containers.iter();
        let held = in_module || containers.all(|word| may_hold(&code, &heads, word));
        if held && may_define(&code, name) {
            defining.push(file);
        }
    }
    (defining.len() <= MAX_READ).then_some(defining)
}

/// What the Rust files define with `part` in its name, in any case: what rust-analyzer lists too, so no fields, impl
/// blocks and `pub use`. Some may be missing: what a macro writes, what stands within a function or in a file that git
/// ignores.
pub fn defined_with(session: &Session, part: &str) -> Vec<InFile> {
    // Not `reading`, which walks through all directories and takes several times as long in a large project.
    let files = rust_files_with(session.root(), part, session.time_left());
    let part = part.to_ascii_lowercase();
    let mut found = Vec::new();
    for file in files.unwrap_or_default() {
        if !session.has_time() {
            break;
        }
        // The server reads none that is not UTF-8.
        let Ok(text) = std::fs::read_to_string(session.root().join(&file)) else {
            continue;
        };
        // The mark at the start of a file belongs to no word. Blanks keep every byte in its place.
        let marked = text.strip_prefix('\u{feff}');
        let unmarked = marked.map(|rest| format!("   {rest}"));
        let mut definitions = definitions::of(&file, unmarked.as_ref().unwrap_or(&text));
        definitions.retain(|one| {
            let imported = one.path.iter().any(|name| name == "use");
            let named = one.name().to_ascii_lowercase().contains(&part);
            named && !imported && one.kind != SymbolKind::Field
        });
        found.push(InFile {
            file,
            text,
            definitions,
        });
    }
    found
}

/// What `defined_with` found in one file.
pub struct InFile {
    pub file: String,
    pub text: String,
    pub definitions: Vec<Definition>,
}

/// What is asked about, as far as it tells how it may be used.
pub struct Used<'a> {
    pub name: &'a str,
    pub kind: Option<SymbolKind>,
    /// The type, for what stands in an impl block of the type itself.
    pub own_type: Option<&'a str>,
}

/// A place that may use what is asked about.
#[derive(Clone)]
pub struct Candidate {
    pub file: String,
    /// From 0, as the column, which counts characters.
    pub line: u32,
    pub column: u32,
    /// The beginning of the line, without the blanks around it.
    pub text: String,
    /// It stands in a macro, an example, or a file with a `cfg`, where the server may know nothing.
    pub doubtful: bool,
    /// It names an item that is defined there.
    pub defines: bool,
    /// It stands behind a dot.
    pub member: bool,
    /// Arguments stand behind it.
    pub called: bool,
}

/// The places in all Rust files that may use it by their text, those in files with the name of its type first.
pub fn candidates(session: &Session, used: &Used) -> Result<Vec<Candidate>, String> {
    let own_type = used.own_type;
    let mut renamed = BTreeSet::new();
    let holds = |text: &str| {
        if own_type.is_some() {
            let pairs = renamed_types(text).into_iter();
            renamed.extend(pairs.map(|(one, other)| (one.to_owned(), other.to_owned())));
        }
        text.contains(used.name)
    };
    let files = reading(session, holds)?;
    let mut types = BTreeSet::new();
    let mut waiting: Vec<&str> = own_type.into_iter().collect();
    // Another name may have another name in turn.
    while let Some(name) = waiting.pop() {
        let new = types.insert(name);
        if new {
            for (one, other) in &renamed {
                waiting.extend((one == name).then_some(other.as_str()));
                waiting.extend((other == name).then_some(one.as_str()));
            }
        }
    }
    let mut candidates = Vec::new();
    for (file, text) in &files {
        let about_type = types.iter().any(|name| text.contains(name));
        let found = in_lines(file, text, &used.places_in(text, &types));
        candidates.extend(found.into_iter().map(|found| (!about_type, found)));
    }
    candidates.sort_by_key(|(last, _)| *last);
    Ok(candidates.into_iter().map(|(_, found)| found).collect())
}

/// Where a field is named like a variable in a literal or a pattern of its type, or of a variant of the enum `of`,
/// `holder { name, .. }`.
pub fn in_short(
    session: &Session,
    (of, holder): (Option<&str>, &str),
    name: &str,
) -> Result<Vec<Candidate>, String> {
    let files = reading(session, |text| text.contains(holder) && text.contains(name))?;
    let found = files.iter().flat_map(|(file, text)| {
        let code = code(text);
        let mut places = short_places(&code, (of, holder), name);
        let of_itself = short_places(&code, (None, "Self"), name);
        if !of_itself.is_empty() {
            let known = definitions::of(file, text);
            let of_holder = |at: &usize| {
                let around = known.iter().filter(|one| one.range.contains(at));
                around
                    .flat_map(|one| &one.path)
                    .any(|part| impl_target(part) == Some(holder))
            };
            places.extend(of_itself.into_iter().filter(of_holder));
        }
        places.sort_unstable();
        places.dedup();
        let places: Vec<_> = places.into_iter().map(|at| (at, false)).collect();
        in_lines(file, text, &places)
    });
    Ok(found.collect())
}

/// What stands before a name with a brace behind it that is no literal and no pattern.
const BEFORE_BLOCK: [&str; 8] = [
    "impl", "for", "struct", "enum", "union", "trait", "dyn", "mod",
];

fn short_places(code: &str, (of, holder): (Option<&str>, &str), name: &str) -> Vec<usize> {
    let mut found = Vec::new();
    for (_, before, after) in places(code, holder) {
        let head = before.trim_end();
        let head = head.trim_end_matches(|other| is_word(other) || other == ':');
        // `A::Conf` is a variant of `A`, and `a::Conf` a type.
        let path = before.strip_suffix("::").map(last_word);
        let path = path.filter(|path| path.starts_with(char::is_uppercase));
        let other = path.is_some_and(|path| of.is_none_or(|of| ![of, "Self"].contains(&path)));
        let block = BEFORE_BLOCK.contains(&last_word(before)) || head.trim_end().ends_with("->");
        let next = after.trim_start();
        if other || block || !next.starts_with('{') {
            continue;
        }
        let mut at = code.len() - next.len() + 1;
        let list = &next[1..group_end(next).saturating_sub(1).max(1)];
        for part in split(list) {
            let bare = ["ref ", "mut "].iter().fold(part.trim(), |bare, word| {
                bare.strip_prefix(word).unwrap_or(bare)
            });
            if bare == name {
                found.push(at + part.trim_end().len() - name.len());
            }
            at += part.len() + 1;
        }
    }
    found
}

/// The places, which are in the order of the text, with their lines.
fn in_lines(file: &str, text: &str, places: &[(usize, bool)]) -> Vec<Candidate> {
    let mut found = Vec::new();
    let mut places = places.iter().peekable();
    let mut start = 0;
    for (number, line) in (0..).zip(text.split_inclusive('\n')) {
        let end = start + line.len();
        let (mut read, mut column) = (start, 0);
        while let Some((at, doubtful)) = places.next_if(|(at, _)| *at < end) {
            column += text[read..*at].chars().count();
            read = *at;
            let before = &text[..*at];
            let after = text[*at..].trim_start_matches(is_word);
            let bare = before.trim_end();
            found.push(Candidate {
                file: file.to_owned(),
                line: number,
                column: u32::try_from(column).unwrap_or(u32::MAX),
                text: line.trim().chars().take(MAX_LINE_CHARACTERS).collect(),
                doubtful: *doubtful,
                defines: names_an_item(before.strip_suffix("r#").unwrap_or(before)),
                member: bare.ends_with('.') && !bare.ends_with(".."),
                called: after.starts_with('(') || after.starts_with("::<"),
            });
        }
        start = end;
    }
    found
}

/// Two names of one type: `A` and `B` in `use a::A as B` and in `type B = a::A<C>`.
fn renamed_types(text: &str) -> Vec<(&str, &str)> {
    let first = |text| words(text).next();
    let in_import = |character| is_word(character) || " \r\n\t:{},#".contains(character);
    let mut renamed = Vec::new();
    for statement in text.split(';') {
        let import = statement.rsplit_once("use ").map(|(_, import)| import);
        // Not the prose of a comment before `<A as B>::new()`.
        let import = import.filter(|import| import.chars().all(in_import));
        for renaming in import.into_iter().flat_map(|import| import.split(',')) {
            let names = renaming.split_once(" as ");
            renamed.extend(names.and_then(|(name, other)| Some((last_word(name), first(other)?))));
        }
        for part in statement.split(['{', '}']) {
            let alias = part.rsplit_once("type ").map(|(_, alias)| alias);
            let alias = alias.and_then(|alias| alias.split_once('='));
            let path = alias.and_then(|(name, path)| Some((first(name)?, path.split('<').next()?)));
            renamed.extend(path.map(|(name, path)| (name, last_word(path))));
        }
    }
    let is_type = |name: &str| name.starts_with(char::is_uppercase);
    renamed.retain(|(one, other)| is_type(one) && is_type(other));
    renamed
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    let words = text.split(|character| !is_word(character));
    words.filter(|word| !word.is_empty())
}

/// The Rust files whose contents are wanted, by the paths that the server has for them, with these contents.
fn reading(
    session: &Session,
    mut wanted: impl FnMut(&str) -> bool,
) -> Result<Vec<(String, String)>, String> {
    steady(|| {
        read_below(session.root(), &mut wanted, || {
            let late = || "the time ran out; raise --timeout".to_owned();
            session.has_time().then_some(()).ok_or_else(late)
        })
    })
}

/// Why the sources were not all read.
#[derive(Debug, PartialEq)]
pub enum Unread {
    /// A file or directory that was listed is not there.
    Gone(String),
    Other(String),
}

impl Unread {
    pub fn new(path: &Path, error: &std::io::Error) -> Self {
        let message = format!("{}: {error}", path.display());
        match error.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => Self::Gone(message),
            _ => Self::Other(message),
        }
    }
}

impl From<String> for Unread {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

/// A build or a checkout may take away what was listed a moment ago, and it may be back a moment later. So all is listed and
/// read again, and the answer is of files that were all there at once.
pub fn steady<T>(mut read: impl FnMut() -> Result<T, Unread>) -> Result<T, String> {
    let mut last = read();
    for _ in 0..2 {
        if matches!(last, Err(Unread::Gone(_))) {
            last = read();
        }
    }
    last.map_err(|unread| match unread {
        Unread::Gone(message) | Unread::Other(message) => message,
    })
}

fn read_below(
    root: &Path,
    mut wanted: impl FnMut(&str) -> bool,
    in_time: impl Fn() -> Result<(), String>,
) -> Result<Vec<(String, String)>, Unread> {
    let mut found = Vec::new();
    for (path, shown) in sources(root, &in_time)? {
        in_time()?;
        let bytes = std::fs::read(&path).map_err(|error| Unread::new(&path, &error))?;
        let contents = String::from_utf8_lossy(&bytes);
        if wanted(&contents) {
            // Outside of the workspace only the link has a path in it.
            let file = path.strip_prefix(root).or(shown.strip_prefix(root));
            let file = file.unwrap_or(&shown).to_string_lossy().into_owned();
            found.push((file, contents.into_owned()));
        }
    }
    Ok(found)
}

/// Some Rust file of the workspace.
pub fn any_file(session: &Session) -> Option<String> {
    let files = steady(|| sources(session.root(), || Ok(()))).ok()?;
    // The server takes none that a link leads out to.
    let mut inside = files
        .into_iter()
        .filter(|(file, _)| file.starts_with(session.root()));
    let (_, file) = inside.next()?;
    let file = file.strip_prefix(session.root()).unwrap_or(&file);
    Some(file.to_string_lossy().into_owned())
}

/// The Rust files below `root` by their canonical paths, each with a path that leads to it. Links are followed, also out
/// of the workspace. Hidden directories and cargo's `target` are left out.
pub fn sources(
    root: &Path,
    in_time: impl Fn() -> Result<(), String>,
) -> Result<BTreeMap<PathBuf, PathBuf>, Unread> {
    let mut found = BTreeMap::new();
    let mut seen = BTreeSet::from([root.to_owned()]);
    let mut directories = vec![root.to_owned()];
    while let Some(directory) = directories.pop() {
        in_time()?;
        let entries =
            std::fs::read_dir(&directory).map_err(|error| Unread::new(&directory, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| Unread::new(&directory, &error))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|error| Unread::new(&path, &error))?;
            let hidden = entry.file_name().as_encoded_bytes().starts_with(b".");
            let rust = path.extension().is_some_and(|extension| extension == "rs");
            // What else a build writes and takes away is no matter here.
            let skipped = if kind.is_dir() { hidden } else { !rust };
            if skipped && !kind.is_symlink() {
                continue;
            }
            let leads_to = led_to(&path, kind.is_symlink())?;
            let Some(canonical) = leads_to else {
                continue;
            };
            let metadata = std::fs::metadata(&canonical);
            let directory = metadata
                .map_err(|error| Unread::new(&path, &error))?
                .is_dir();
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

/// `None` for a link to nothing. Any other entry was there a moment ago.
fn led_to(path: &Path, link: bool) -> Result<Option<PathBuf>, Unread> {
    match path.canonicalize() {
        Ok(canonical) => Ok(Some(canonical)),
        Err(error) if link && error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Unread::new(path, &error)),
    }
}

/// The text without its comments and what stands in strings: blanks are there instead, so that every byte keeps its place.
pub fn code(text: &str) -> String {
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

/// Definitions and calls of macros, with their arguments and all that stands in them, in the order of the text.
fn macros(code: &str) -> Vec<Range<usize>> {
    let calls = code.match_indices('!').filter_map(|(at, _)| {
        let after = &code[at + 1..];
        // `macro_rules! name {`.
        let named = after.trim_start().trim_start_matches(is_word).trim_start();
        let called = code[..at].trim_end().ends_with(is_word) && named.starts_with(['(', '[', '{']);
        called.then_some((at, at + 1))
    });
    let by_keyword = places(code, "macro").map(|(at, _, after)| {
        let open = after.find('{').unwrap_or(after.len());
        (at, code.len() - after.len() + open)
    });
    let mut starts: Vec<(usize, usize)> = calls.chain(by_keyword).collect();
    starts.sort_unstable();
    let mut found: Vec<Range<usize>> = Vec::new();
    for (at, open) in starts {
        let outside = found.last().is_none_or(|last| at >= last.end);
        if outside {
            found.push(at..open + group_end(&code[open..]));
        }
    }
    found
}

/// Whether a part of the code may be left out of the build. Tests are in it for the server.
fn has_switch(code: &str) -> bool {
    let mut switches = ["cfg", "cfg_attr"]
        .into_iter()
        .flat_map(|word| places(code, word));
    switches.any(|(_, before, after)| {
        before.trim_end().ends_with('[') && !after.trim_start().starts_with("(test)")
    })
}

/// The end of the first pair of brackets, with all that stands in it. A brace that closes ends the other brackets too, as
/// one of these may stand alone in the text of an element.
pub fn group_end(code: &str) -> usize {
    let mut open: Vec<char> = Vec::new();
    let end = code.char_indices().find(|(_, character)| {
        let opener = match character {
            '(' | '[' | '{' => {
                open.push(*character);
                return false;
            }
            ')' => '(',
            ']' => '[',
            '}' => '{',
            _ => return false,
        };
        let known = match open.last() {
            Some(last) if *last == opener => Some(open.len() - 1),
            _ if opener == '{' => open.iter().rposition(|open| *open == '{'),
            _ => None,
        };
        if let Some(known) = known {
            open.truncate(known);
        }
        open.is_empty()
    });
    end.map_or(code.len(), |(end, _)| end + 1)
}

/// The kinds of argument that a macro may take, as in `$x:expr`.
const FRAGMENTS: [&str; 15] = [
    "block",
    "expr",
    "expr_2021",
    "ident",
    "item",
    "lifetime",
    "literal",
    "meta",
    "pat",
    "pat_param",
    "path",
    "stmt",
    "tt",
    "ty",
    "vis",
];

/// The lines of the documentation that may stand in an example, without the marks of the comments. In `/** … */` that is
/// each line, because its indentation tells nothing.
fn examples(text: &str) -> Vec<Range<usize>> {
    let mut examples = Vec::new();
    let mut fenced = false;
    let mut block = false;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let trimmed = line.trim_start();
        let opens = ["/**", "/*!"].iter().any(|mark| trimmed.starts_with(mark));
        block |= opens && !trimmed.starts_with("/***");
        let documentation = ["///", "//!"]
            .iter()
            .find_map(|mark| trimmed.strip_prefix(mark));
        if block {
            examples.push(end - trimmed.len()..end);
            block = !trimmed.contains("*/");
        } else if let Some(shown) = documentation {
            let indented =
                shown.starts_with("     ") || shown.trim_start_matches(' ').starts_with('\t');
            // Behind the mark of a list or a quotation.
            let bare = shown.trim_start_matches(|character: char| {
                character.is_whitespace()
                    || character.is_ascii_digit()
                    || ".)-*+>".contains(character)
            });
            let info = ["```", "~~~"]
                .iter()
                .find_map(|fence| bare.strip_prefix(fence));
            // Code in a line begins like a fence, and ends in it.
            let fence = info.is_some_and(|info| !info.trim_start_matches('`').contains('`'));
            if fence {
                fenced = !fenced;
            } else if fenced || indented {
                examples.push(end - shown.len()..end);
            }
        } else {
            fenced = false;
        }
        start = end;
    }
    examples
}

impl Used<'_> {
    /// Where the text may use it, in code and in the examples of the documentation, and whether the server is likely to
    /// know nothing there. `types` are all names of its type.
    fn places_in(&self, text: &str, types: &BTreeSet<&str>) -> Vec<(usize, bool)> {
        if !text.contains(self.name) {
            return Vec::new();
        }
        let has_type = types.iter().any(|name| places(text, name).next().is_some());
        let code = code(text);
        let has_switch = has_switch(&code);
        let mut macros = macros(&code).into_iter().peekable();
        let mut found = Vec::new();
        for (at, before, after) in places(&code, self.name) {
            while macros.next_if(|range| range.end <= at).is_some() {}
            let in_macro = macros.peek().is_some_and(|range| range.contains(&at));
            let may_be = if in_macro {
                self.may_be_in_macro(types, before, after)
            } else {
                self.may_be(types, has_type, before, after)
            };
            if may_be {
                found.push((at, in_macro || has_switch));
            }
        }
        for example in examples(text) {
            let uses = places(&text[example.clone()], self.name);
            // The type may stand in another line, or in a hidden one.
            let uses = uses.filter(|(_, before, after)| self.may_be(types, true, before, after));
            found.extend(uses.map(|(at, ..)| (example.start + at, true)));
        }
        found.sort_unstable();
        found
    }

    /// Whether the name between the two may be the one asked about, in code that the compiler reads as it stands.
    fn may_be(&self, types: &BTreeSet<&str>, has_type: bool, before: &str, after: &str) -> bool {
        let (head, next) = (before.trim_end(), after.trim_start());
        // That of a trait is defined for each type, and that of a type once more under another `cfg`.
        let defined = last_word(head) == "fn" && (self.own_type.is_none() || has_type);
        let path = head.strip_suffix("::");
        let through = |path| self.may_reach(types, has_type, path);
        let reached = head.ends_with('.') || path.is_some_and(through);
        match (self.kind, self.own_type) {
            (Some(SymbolKind::Method), _) | (Some(SymbolKind::Function), Some(_)) => {
                reached || defined
            }
            (Some(SymbolKind::Field), _) => {
                let named = next.starts_with(':') && !next.starts_with("::");
                let begins = head.is_empty()
                    || head.ends_with(['{', ',', ']', '('])
                    || ["mut", "ref"].contains(&last_word(head));
                // Also `#[derived(f)]`.
                let short = begins && (next.is_empty() || next.starts_with([',', '}', ')']));
                head.ends_with('.') || named || short
            }
            _ => true,
        }
    }

    /// In a macro any word may become a use. Not the names and the kinds of its arguments, as in `$f:expr`.
    fn may_be_in_macro(&self, types: &BTreeSet<&str>, before: &str, after: &str) -> bool {
        let (head, next) = (before.trim_end(), after.trim_start());
        let argument = head
            .strip_suffix(':')
            .is_some_and(|head| head.trim_end().trim_end_matches(is_word).ends_with('$'))
            && !next.starts_with(['(', ':', '.', '{', '<', '!']);
        let path = head.strip_suffix("::");
        let through = |path| self.may_reach(types, true, path);
        !before.ends_with('$')
            && !(argument && FRAGMENTS.contains(&self.name))
            && path.is_none_or(through)
    }

    /// Not through the name of another type, as in `Vec::new` when it is the `new` of `Stack`, nor through `Self` in a file
    /// that does not name the type.
    fn may_reach(&self, types: &BTreeSet<&str>, has_type: bool, path: &str) -> bool {
        let word = last_word(path);
        let plain = word.starts_with(char::is_uppercase)
            && !path.trim_end().trim_end_matches(is_word).ends_with('$');
        let own = types.contains(word) || word == "Self" && has_type;
        // `T::Item::new`: what this is depends on `T`.
        let outer = path.trim_end().strip_suffix(word).unwrap_or_default();
        let outer = outer.trim_end().strip_suffix("::").map(last_word);
        let own = own || outer.is_some_and(|outer| outer.starts_with(char::is_uppercase));
        !plain || self.own_type.is_none() || own
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_may_be_written_like_a_variable() {
        for (code, at) in [
            ("Conf { name: 1, old }", &[16][..]),
            ("let a::Conf { ref old, .. } = b", &[18]),
            ("Conf {\n    old,\n}", &[11]),
            ("Conf { old: 1 }", &[]),
            ("Conf { a: f(old), b: C { old } }", &[]),
            ("struct Conf { old }", &[]),
            ("impl A for Conf { old }", &[]),
            ("fn a() -> b::Conf { old }", &[]),
            ("Config { old }", &[]),
            ("A::Conf { old }", &[]),
        ] {
            assert_eq!(short_places(code, (None, "Conf"), "old"), at, "{code}");
        }
        for (code, count) in [
            ("A::Conf { old }", 1),
            ("Self::Conf { old }", 1),
            ("B::Conf { old }", 0),
        ] {
            assert_eq!(
                short_places(code, (Some("A"), "Conf"), "old").len(),
                count,
                "{code}"
            );
        }
    }

    #[test]
    fn a_group_ends_where_a_brace_closes_it() {
        for (code, end) in [
            ("(a, [b]) c", 8),
            ("{ :( } c", 6),
            ("{ a) } c", 6),
            ("(a", 2),
        ] {
            assert_eq!(group_end(code), end, "{code}");
        }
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
        assert_eq!(
            sources(&root, late).unwrap_err(),
            Unread::Other("late".to_owned())
        );
    }

    #[test]
    fn all_is_read_again_when_a_build_takes_something_away() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        for file in ["a.rs", "b.rs", "built/c.rs"] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "fn f() {}").unwrap();
        }
        // The time is asked for before each directory is listed, then before each file is read.
        let asked = std::cell::Cell::new(0);
        let build = || {
            asked.set(asked.get() + 1);
            match asked.get() {
                2 => std::fs::remove_dir_all(root.join("built")).unwrap(),
                // The second time: the root, and a file that is there again for the third.
                4 => std::fs::remove_file(root.join("a.rs")).unwrap(),
                5 => std::fs::write(root.join("a.rs"), "fn g() {}").unwrap(),
                _ => {}
            }
            Ok(())
        };
        let found = steady(|| read_below(&root, |_| true, build)).unwrap();
        let file = |name: &str, text: &str| (name.to_owned(), text.to_owned());
        assert_eq!(
            found,
            [file("a.rs", "fn g() {}"), file("b.rs", "fn f() {}")]
        );
        // One that vanishes between its listing and the look at it.
        let vanished = root.join("vanished.rs");
        assert!(matches!(led_to(&vanished, false), Err(Unread::Gone(_))));
        assert_eq!(led_to(&vanished, true), Ok(None));
        // What stays unread may hold the name.
        asked.set(100);
        assert!(steady(|| read_below(&root.join("built"), |_| true, build)).is_err());
        assert_eq!(asked.get(), 103);
        // It would be no better the next time.
        let late = || {
            asked.set(asked.get() + 1);
            Err("late".to_owned())
        };
        let ended = steady(|| read_below(&root, |_| true, late));
        assert_eq!((ended, asked.get()), (Err("late".to_owned()), 104));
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
            ("pub use a::{Stack as Pile, B};", &[("Stack", "Pile")][..]),
            (
                "pub(crate) type Pile<T> =\n    a::Stack<T>;",
                &[("Pile", "Stack")],
            ),
            (
                "use a::Stack;\n// use it\nfn f() -> u8 { <Stack as Default>::default() }",
                &[],
            ),
            (
                "fn f() { use a::{b::C as D,\n  E as F}; }",
                &[("C", "D"), ("E", "F")],
            ),
            ("use a::Stack as _;", &[]),
        ] {
            assert_eq!(renamed_types(text), expected, "{text}");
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
            ("T::Item::new()", 1),
            ("pile::new()", 1),
            ("impl Stack { fn a() { Self::new() } }", 1),
            ("impl Vec { fn a() { Self::new() } }", 0),
            ("fn new() {}", 0),
        ] {
            assert_eq!(used.places_in(text, &types).len(), expected, "{text}");
        }
    }

    #[test]
    fn every_place_that_may_be_a_use_is_found_with_its_line() {
        let source = "\
//! ```
//! x.f(); // doubtful
//! ```
//! x.f();
fn a() { x.f() } // use
macro_rules! b { ($x:expr) => { $x.f() } } // doubtful
fn c() { d!(x.f()); } // doubtful
fn e() { é(\"é\", x.f()) } // use\r
#[cfg(test)]
fn g<A, B>() -> Result<A, B> {
    x.f(); // use
}
macro i($x:expr) { $x.f() } // doubtful
macro_rules! j { ($x:expr, $f:ident) => { each!($x, f) } } // doubtful
macro_rules! k { ($t:ty) => { impl $t { fn l() { Self::f() } } } } // doubtful
/// ```code``` at the start of a line
///  1. ~~~no_run
///     x.f(); // doubtful
/// ~~~
/// x.f();
///     x.f(); // doubtful
fn m() {}
/** x.f(); // doubtful
    x.f(); // doubtful
*/
fn n() { B::f(); f(); }
";
        let used = Used {
            name: "f",
            kind: Some(SymbolKind::Method),
            own_type: Some("A"),
        };
        let places = used.places_in(source, &BTreeSet::from(["A"]));
        let mut found = in_lines("", source, &places).into_iter();
        for (number, line) in (0..).zip(source.lines()) {
            let doubtful = line.contains("// doubtful");
            if doubtful || line.contains("// use") {
                let place = found.next().unwrap();
                assert_eq!((place.line, place.doubtful), (number, doubtful), "{line}");
                assert_eq!(place.text, line.trim());
                let name = line.chars().nth(place.column as usize);
                assert_eq!(name, Some('f'), "{line}");
            }
        }
        assert!(found.next().is_none());

        let switched = "#[cfg(windows)]\nfn g() { x.f(); }";
        let places = used.places_in(switched, &BTreeSet::from(["A"]));
        assert_eq!(places, [(switched.len() - 6, true)]);
    }

    #[test]
    fn an_argument_of_a_macro_is_told_from_a_type_by_its_kind() {
        let used = |name| Used {
            name,
            kind: Some(SymbolKind::Struct),
            own_type: None,
        };
        let source =
            "macro_rules! a { ($b:ident, $ty:ty) => { struct $b { pub $b: Conf, c: $ty } } }";
        let found = |name| used(name).places_in(source, &BTreeSet::new()).len();
        assert_eq!(["Conf", "ident", "ty", "b"].map(found), [1, 0, 0, 0]);
        let source = "macro_rules! a { ($b:ident) => { C { $b: path() } } }";
        assert_eq!(used("path").places_in(source, &BTreeSet::new()).len(), 1);
    }

    #[test]
    fn a_use_is_told_by_the_kind_of_what_is_asked_about() {
        let source = "\
x.f();
fn f() {}
(g);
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
            let found = in_lines("", source, &used.places_in(source, &types));
            found.iter().map(|place| place.line + 1).collect()
        };
        // A method of a trait has a definition in every type, and that of a type may have one for each platform.
        assert_eq!(lines(SymbolKind::Method, None), [1, 2, 5, 8, 10]);
        assert_eq!(lines(SymbolKind::Method, Some("A")), [1, 2, 5, 8, 10]);
        assert_eq!(lines(SymbolKind::Function, Some("B")), [1, 8, 10]);
        assert_eq!(lines(SymbolKind::Field, None), [1, 6, 7, 10]);
        assert_eq!(lines(SymbolKind::Function, None), [1, 2, 4, 5, 6, 7, 8, 10]);
    }
}
