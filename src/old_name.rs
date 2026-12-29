//! Where the old name stays after a rename: in comments and strings, and in files that the language server does not read.
//!
//! None of it is a use, and which of it means the renamed symbol only a reader can tell. So it is told beside the preview,
//! and holds nothing up.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::backend::Session;
use crate::definitions::code_of;
use crate::mentions::{Mentions, is_word, words};
use crate::navigation::{MAX_LINE_CHARACTERS, Spot};
use crate::output::{Exit, Failure};
use crate::projects::{files_with_text, has_extension, is_rust};
use crate::symbols::{Symbol, SymbolKind, impl_target};
use crate::text::{PositionEncoding, Snapshot};
use crate::unresolved::Line;

/// How much of a long line is shown before the name.
const BEFORE_NAME: usize = MAX_LINE_CHARACTERS / 2;

pub struct Renamed<'a> {
    pub symbol: &'a Symbol,
    pub file: &'a str,
    /// What the server renames.
    pub uses: &'a [Spot],
    pub encoding: PositionEncoding,
    pub touched: &'a BTreeSet<String>,
    /// What the answer names for another reason: lines, and whole files.
    pub told: &'a [Line],
    pub told_files: &'a [String],
}

/// How likely a line means the symbol, the likeliest first.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Rank {
    /// `Type::name`.
    WithItsType,
    InTouchedFile,
    InCode,
    Elsewhere,
}

impl Renamed<'_> {
    /// The lines that keep the old name, the likeliest first.
    pub fn left_in_text(&self, session: &Session, local: bool) -> Result<Mentions, Failure> {
        let name = self.name();
        let files = if local {
            BTreeSet::from([self.file.to_owned()])
        } else {
            files_with_text(session.root(), name, session.time_left())?
        };
        let told: BTreeSet<(&str, usize)> = self
            .told
            .iter()
            .map(|line| (line.file.as_str(), line.number as usize))
            .collect();
        let failed = |reason: String| {
            let message = format!("the text was not searched for {name}: {reason}");
            Failure::new("text_search_failed", Exit::Unavailable, message)
        };
        let mut found = Vec::new();
        for file in files.iter().filter(|file| !self.told_files.contains(file)) {
            if !session.has_time() {
                return Err(failed("it takes too long".to_owned()));
            }
            let bytes = std::fs::read(session.root().join(file));
            let bytes = bytes.map_err(|error| failed(format!("{file}: {error}")))?;
            // As git tells a binary file.
            if bytes.iter().take(8000).any(|byte| *byte == 0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let lines = self.lines_of(file, &text);
            let new = lines.filter(|(_, line, _)| !told.contains(&(file.as_str(), *line)));
            found.extend(new.map(|(rank, line, text)| (rank, file, line, text)));
        }
        found.sort_by_key(|(rank, ..)| *rank);
        let mut mentions = Mentions::default();
        for (_, file, line, text) in found {
            mentions.add_line(file, line, &text);
        }
        Ok(mentions)
    }

    /// As a text spells it.
    pub fn name(&self) -> &str {
        let name = self.symbol.name();
        name.strip_prefix("r#").unwrap_or(name)
    }

    /// A variable of a function that only its own file uses: nobody speaks of it elsewhere. Whatever else stands in a
    /// function may be a part of what that returns.
    pub fn is_local(&self, among: &[Symbol]) -> bool {
        let function = |one: &Symbol| {
            let kinds = [
                SymbolKind::Function,
                SymbolKind::Method,
                SymbolKind::Constructor,
            ];
            let (outer, inner) = (&one.range, &self.symbol.range);
            kinds.contains(&one.kind) && outer.start < inner.start && inner.end <= outer.end
        };
        let variable = [SymbolKind::Variable, SymbolKind::Constant].contains(&self.symbol.kind);
        variable
            && among.iter().any(function)
            && self.uses.iter().all(|spot| spot.file == self.file)
    }

    /// The rank, the number from 1 and the text of each line.
    fn lines_of(&self, file: &str, text: &str) -> impl Iterator<Item = (Rank, usize, String)> {
        let name = self.name();
        // To the server of Rust a script is a text like any other, and the other way round.
        let same_server = is_rust(file) == is_rust(self.file);
        let code = same_server.then(|| code_of(file, text)).flatten();
        let elements = has_extension(file, &["js", "jsx", "tsx"]);
        let places = words(text, name);
        // What stands in the code is a use that the server renames, one that it does not know, or another symbol.
        let in_text = |at: &usize| {
            let place = *at..*at + name.len();
            code.as_ref().is_none_or(|code| {
                code.as_bytes()[place.clone()] != text.as_bytes()[place]
                    || elements && is_between_tags(code, *at)
            })
        };
        let mut places: Vec<usize> = places.filter(in_text).collect();
        let uses: Vec<_> = self.uses.iter().filter(|spot| spot.file == file).collect();
        if !uses.is_empty() && !places.is_empty() {
            // A name in a template or in the markup of a component; that of `$user` begins before `user`.
            let snapshot = Snapshot::from_text(text.to_owned());
            let uses = uses.into_iter();
            let uses: Vec<Range<usize>> = uses
                .filter_map(|spot| snapshot.byte_range(spot.name, self.encoding))
                .collect();
            places.retain(|at| !uses.iter().any(|range| range.contains(at)));
        }
        let elsewhere = if self.touched.contains(file) {
            Rank::InTouchedFile
        } else if code.is_some() {
            Rank::InCode
        } else {
            Rank::Elsewhere
        };
        let mut lines: Vec<(Rank, usize, String)> = Vec::new();
        let (mut number, mut counted) = (1, 0);
        for at in places {
            number += text[counted..at].matches('\n').count();
            counted = at;
            let rank = if self.has_its_type_before(&text[..at]) {
                Rank::WithItsType
            } else {
                elsewhere
            };
            match lines.last_mut() {
                Some((known, line, _)) if *line == number => *known = rank.min(*known),
                _ => lines.push((rank, number, shown(text, at..at + name.len()))),
            }
        }
        lines.into_iter()
    }

    fn has_its_type_before(&self, before: &str) -> bool {
        let Some(owner) = self.symbol.path.iter().rev().nth(1) else {
            return false;
        };
        let owner = impl_target(owner).unwrap_or(owner);
        ["::", ".", "/", "#"]
            .iter()
            .filter_map(|joint| before.strip_suffix(joint)?.strip_suffix(owner))
            .any(|before| !before.ends_with(is_word))
    }
}

/// Whether it may be the text of an element, `<p>name</p>`. Rather too often: one that is a use the server renames, and a
/// namesake costs a line.
fn is_between_tags(code: &str, at: usize) -> bool {
    let tag = ['<', '>', '{', '}'];
    let (before, after) = code.split_at(at);
    let opened = before.rfind(tag).is_some_and(|place| {
        before[place..].starts_with(['>', '}']) && !before[..place].ends_with('=')
    });
    let closed = after.find(tag);
    opened && closed.is_some_and(|place| after[place..].starts_with(['<', '{']))
}

/// The line, from a little before the name when that stands far to the right.
fn shown(text: &str, name: Range<usize>) -> String {
    let start = text[..name.start].rfind('\n').map_or(0, |end| end + 1);
    let end = text[name.end..].find('\n');
    let end = end.map_or(text.len(), |end| name.end + end);
    let line = text[start..end].trim_start();
    let before = &line[..line.len() - (end - name.start)];
    let far = before.chars().count() + name.len() > MAX_LINE_CHARACTERS;
    if !far {
        return line.to_owned();
    }
    let cut = before.char_indices().rev().nth(BEFORE_NAME);
    let cut = cut.map_or(0, |(at, _)| at);
    // The caller cuts the end; a line may be megabytes long.
    let part: String = line[cut..].chars().take(MAX_LINE_CHARACTERS).collect();
    format!("…{part}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbols::Precision;

    fn symbol(path: &[&str], kind: SymbolKind) -> Symbol {
        Symbol {
            path: path.iter().map(|&part| part.to_owned()).collect(),
            kind,
            detail: None,
            range: 0..0,
            selection: 0..0,
            precision: Precision::Definition,
        }
    }

    fn renamed<'a>(
        symbol: &'a Symbol,
        file: &'a str,
        touched: &'a BTreeSet<String>,
    ) -> Renamed<'a> {
        Renamed {
            symbol,
            file,
            uses: &[],
            encoding: PositionEncoding::Utf16,
            touched,
            told: &[],
            told_files: &[],
        }
    }

    fn lines_from(own: &str, file: &str, text: &str, touched: &[&str]) -> Vec<(u8, usize)> {
        let symbol = symbol(&["impl<T> Store<T>", "put"], SymbolKind::Method);
        let touched = touched.iter().map(|&file| file.to_owned()).collect();
        let renamed = renamed(&symbol, own, &touched);
        let lines = renamed.lines_of(file, text);
        lines.map(|(rank, line, _)| (rank as u8, line)).collect()
    }

    fn lines(file: &str, text: &str, touched: &[&str]) -> Vec<(u8, usize)> {
        lines_from(file, file, text, touched)
    }

    #[test]
    fn only_the_text_beside_the_code_is_told() {
        let rust = "/// See [`Store::put`].\nfn put() { put(); }\n// put it, put\nlet a = \"é put\"; put_all(\"output\");\n";
        assert_eq!(lines("a.rs", rust, &["a.rs"]), [(0, 1), (1, 3), (1, 4)]);
        assert_eq!(lines("b.rs", rust, &["a.rs"]), [(0, 1), (2, 3), (2, 4)]);
        let script = "s.put(1); // put\nconst a = 'put';\nput: 1\n";
        assert_eq!(lines("a.ts", script, &[]), [(2, 1), (2, 2)]);
        // The text of elements is no code, though it stands bare there.
        let view =
            "const a = <p>\n  please put it\n  {b.put(1)} put\n</p>;\nconst c = () => put(<b/>);\n";
        assert_eq!(lines("a.tsx", view, &[]), [(2, 2), (2, 3)]);
        // The server of the one language knows nothing of the other.
        assert_eq!(lines_from("a.rs", "a.ts", script, &[]).len(), 3);
        assert_eq!(lines_from("a.ts", "a.rs", rust, &[]).len(), 4);
        // Whatever is no code here is text as a whole.
        let guide = "Call put.\nNot input.\nput, then Store.put\nMyStore.put\n";
        assert_eq!(lines("a.md", guide, &[]), [(3, 1), (0, 3), (3, 4)]);
    }

    #[test]
    fn a_long_line_is_shown_around_the_name() {
        let far = format!("{}put{}", "é ".repeat(300), " x".repeat(300));
        let at = far.find("put").unwrap();
        let part = shown(&far, at..at + 3);
        assert!(part.starts_with('…') && part.contains(" put x"), "{part}");
        assert!(part.chars().count() <= MAX_LINE_CHARACTERS + 1);
        let near = "a\n    // put here\nb";
        let at = near.find("put").unwrap();
        assert_eq!(shown(near, at..at + 3), "// put here");
    }

    #[test]
    fn a_variable_of_a_function_is_local() {
        let at = |path: &[&str], kind, range| Symbol {
            range,
            ..symbol(path, kind)
        };
        let function = at(&["useStore"], SymbolKind::Function, 10..90);
        let item = at(&["useStore", "item"], SymbolKind::Variable, 20..30);
        let member = at(&["useStore", "fetchAll"], SymbolKind::Method, 40..50);
        // The function has the name of its props' type.
        let width = at(&["useStore", "width"], SymbolKind::Variable, 0..5);
        let among = [&function, &item, &member, &width].map(Symbol::clone);
        let touched = BTreeSet::new();
        let is_local = |symbol: &Symbol| renamed(symbol, "a.ts", &touched).is_local(&among);
        assert!(is_local(&item));
        for global in [&function, &member, &width] {
            assert!(!is_local(global), "{global:?}");
        }
    }
}
