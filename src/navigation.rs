//! Questions about one place in the code: where it is used, defined and implemented, what it is, and what is wrong
//! with it.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use lspctl::{DiagnosticState, Evidence, QueryResult, SourcePosition};
use serde_json::{Value, json};

use crate::backend::{Answer, Session, SourceFile, Text};
use crate::cli::PlaceArgs;
use crate::importers;
use crate::output::{Completeness, Exit, Failure, Meta};
use crate::pages::{Known, Page, is_in};
use crate::projects::{
    self, COMPONENTS, PROJECTS_NOT_SEARCHED, component_name, has_extension, is_rust,
};
use crate::resolve::{
    MAX_FILES, Namesake, Target, bare, inside, parse_selector, place_in_index, readings,
    resolve_to_read,
};
use crate::rust_text::Used;
use crate::symbols::{
    Precision, Symbol, SymbolKind, impl_of_trait, impl_target, last_part, own_type,
};
use crate::text::{LspRange, Position, PositionEncoding, Snapshot};
use crate::tsserver;
use crate::unresolved::{Listed, Shown, Unresolved};
use crate::untyped;

/// The backend's own largest page.
pub const PAGE: usize = 1000;
pub const MAX_LINE_CHARACTERS: usize = 200;
/// For how many implementations the server is asked where the type is defined.
const MAX_TYPES: usize = 50;
/// How many of those without an answer are named.
const MAX_UNKNOWN_TYPES: usize = 5;

/// A definition and its file.
type Defined = (Rc<SourceFile>, Symbol);

/// Where a question is asked that needs no symbols of the file.
struct Place {
    file: String,
    at: SourcePosition,
    /// As that of `Occurrence`.
    path: Option<String>,
    /// What the answer must be about. A position that the command line gives alone was found in no text of ours, and the
    /// answer is about the one that the server was shown.
    found_in: Option<Rc<SourceFile>>,
}

impl Place {
    fn named(session: &mut Session, place: &PlaceArgs) -> Result<Self, Failure> {
        let file = place.symbol.file.as_deref().unwrap_or_default();
        let alone = place.position.filter(|_| place.symbol.symbol.is_none());
        // The Svelte server waits a second before it tells the symbols of a component. Others tell them in milliseconds,
        // and rust-analyzer shows by them whether it still loads the workspace.
        let Some(at) = alone.filter(|_| has_extension(file, &COMPONENTS)) else {
            let found = Occurrence::named(session, place)?;
            return Ok(Self {
                file: found.file.file.clone(),
                at: found.at,
                path: found.path,
                found_in: Some(found.file),
            });
        };
        let file = session.argument(file)?;
        must_hold(&file, &session.text_alone(&file)?, at)?;
        Ok(Self {
            file,
            at,
            path: None,
            found_in: None,
        })
    }

    fn component(&self) -> Option<&str> {
        component_at(&self.file, self.at)
    }

    fn ask(
        &self,
        session: &mut Session,
        call: impl Fn(&lspctl::Backend, &Path, SourcePosition) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<Answer, Failure> {
        let answer = session.query(|backend| call(backend, Path::new(&self.file), self.at))?;
        if let Some(source) = &self.found_in {
            session.require_same_bytes(source, &answer.result.evidence)?;
        }
        Ok(answer)
    }
}

/// The name an LSP question is asked about.
pub struct Occurrence {
    pub file: Rc<SourceFile>,
    at: SourcePosition,
    /// The symbol's path, when a symbol was named and not a position.
    pub path: Option<String>,
    kind: Option<SymbolKind>,
    own_type: Option<String>,
    left_out: Vec<Namesake>,
    /// It may be a member of a trait or of an implementation of one, as whatever stands at a position: a call through the
    /// trait may reach it, and the server names only the trait's then.
    of_trait: bool,
    /// Its definition stands at the place, and is written in a macro.
    in_macro: bool,
}

impl Occurrence {
    pub fn named(session: &mut Session, place: &PlaceArgs) -> Result<Self, Failure> {
        let Some(at) = place.position else {
            let failure = match resolve_to_read(session, &place.symbol) {
                Ok(target) => return Self::of(&target),
                Err(failure) => failure,
            };
            let unlisted = failure.code == "symbol_not_found";
            let indexed = unlisted.then(|| place_in_index(session, &place.symbol));
            let (file, at) = indexed.flatten().ok_or(failure)?;
            return Ok(Self {
                in_macro: true,
                ..Self::at(file, at)?
            });
        };
        let file = session.argument(place.symbol.file.as_deref().unwrap_or_default())?;
        let found = Self::at(session.file(&file)?, at)?;
        if let Some(symbol) = &place.symbol.symbol {
            found.must_be(session, symbol, place.symbol.kind)?;
        }
        Ok(found)
    }

    /// Refuses when it is not certain that this symbol stands here: the answer would be about another.
    fn must_be(
        &self,
        session: &mut Session,
        symbol: &str,
        kind: Option<SymbolKind>,
    ) -> Result<(), Failure> {
        let selector = parse_selector(symbol)?;
        let word = match self.name() {
            // A private member of a script, `#name`, of which the word is only the rest.
            "" if self.component().is_none() => word_at(&self.file.snapshot, after(self.at)),
            "" => self.called(),
            word => word,
        };
        let plain = |name: &str| bare(name).trim_start_matches('#').to_owned();
        let mut same = !word.is_empty() && plain(word) == plain(last_part(selector.name()));
        if same && (selector.is_path() || kind.is_some()) {
            let defined = self.defined(session)?;
            // `S { size }` names a field and a variable, and the server lists the uses of one of them.
            same = !defined.is_empty()
                && defined.iter().flatten().count() == defined.len()
                && defined.iter().flatten().all(|(file, defined)| {
                    let mut readings = readings(session, &selector, &file.file).into_iter();
                    kind.is_none_or(|kind| kind == defined.kind)
                        && readings.any(|selector| selector.matches(defined))
                });
        }
        if same {
            return Ok(());
        }
        let (line, column) = (u64::from(self.at.line) + 1, u64::from(self.at.column) + 1);
        let place = format!("{}:{line}:{column}", self.file.file);
        let message = if word.is_empty() {
            format!("no name stands at {place}, so not {symbol} either; leave out one of the two")
        } else {
            format!(
                "it is not certain that the `{word}` at {place} is {symbol}; leave out one of the two"
            )
        };
        Err(Failure::new("position_mismatch", Exit::Input, message))
    }

    /// The definition whose name this is, or else those that the server names for it; `None` for one that is not among
    /// the symbols of its file, such as a variable.
    fn defined(&self, session: &mut Session) -> Result<Vec<Option<Defined>>, Failure> {
        let snapshot = &self.file.snapshot;
        let mut symbols = self.file.symbols.iter();
        let own = symbols.find(|symbol| {
            let ends = [symbol.selection.start, symbol.selection.end];
            let ends = ends.map(|byte| snapshot.scalar_position(byte));
            let at = (self.at.line, self.at.column);
            // The name of an impl block is that of its type.
            !symbol.is_impl_block()
                && ends[0].is_some_and(|start| start <= at)
                && ends[1].is_some_and(|end| at <= end)
        });
        if let Some(own) = own {
            return Ok(vec![Some((Rc::clone(&self.file), own.clone()))]);
        }
        let answer = self.ask(session, lspctl::Backend::definition)?;
        let spots = spots(session, &answer.result.result)?;
        let mut items = Items::default();
        items.open(session, &spots);
        let mut defined = Vec::new();
        for spot in &spots {
            let found = items.add(session, &answer.result.evidence, spot);
            let found = found.as_ref().and_then(Found::definition);
            defined.push(found.map(|(file, symbol)| (Rc::clone(file), symbol.clone())));
        }
        Ok(defined)
    }

    pub fn at(file: Rc<SourceFile>, at: SourcePosition) -> Result<Self, Failure> {
        must_hold(&file.file, &file.snapshot, at)?;
        Ok(Self {
            file,
            at,
            path: None,
            kind: None,
            own_type: None,
            left_out: Vec::new(),
            of_trait: true,
            in_macro: false,
        })
    }

    /// The name in a definition.
    pub fn of(target: &Target) -> Result<Self, Failure> {
        let (symbol, snapshot) = (&target.symbol, &target.file.snapshot);
        let whole = symbol.precision == Precision::Definition && symbol.selection == symbol.range;
        let starts = snapshot
            .slice(&symbol.range)
            .is_some_and(|text| text.starts_with(symbol.name()));
        if whole && !starts {
            // A question about the first word of the definition would be answered for something else.
            let message = format!(
                "the language server does not say where the name of {} stands; point at it with --file {} --position LINE:COLUMN",
                symbol.qualified(),
                target.file.file
            );
            return Err(Failure::new(
                "name_position_unknown",
                Exit::Unavailable,
                message,
            ));
        }
        let name = symbol.selection.start;
        let (line, column) = target
            .file
            .snapshot
            .scalar_position(name)
            .ok_or_else(|| malformed("a symbol's name"))?;
        let container = target.symbol.path.iter().rev().nth(1);
        Ok(Self {
            file: Rc::clone(&target.file),
            at: SourcePosition { line, column },
            path: Some(target.symbol.qualified()),
            kind: Some(target.symbol.kind),
            own_type: container.and_then(|name| own_type(name)).map(str::to_owned),
            left_out: target.left_out.clone(),
            of_trait: of_trait(target),
            in_macro: false,
        })
    }

    fn is_at(&self, spot: &Spot, encoding: PositionEncoding) -> bool {
        let snapshot = &self.file.snapshot;
        let range = snapshot.byte_range(spot.name, encoding);
        let start = range.and_then(|range| snapshot.scalar_position(range.start));
        spot.file == self.file.file && start == Some((self.at.line, self.at.column))
    }

    /// Asks for places in all projects that may use the name: shows the server files that hold it first, and more of them
    /// when the answer leaves some out. Warns of what could not be searched, and of the files that the server does not
    /// look into. With `trust` it believes the server that it knows what stands in the files that it reads: for an answer
    /// that nothing is written by.
    pub fn ask_everywhere(
        &self,
        session: &mut Session,
        trust: bool,
        call: impl Fn(&lspctl::Backend, &Path, SourcePosition) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<Everywhere, Failure> {
        let uses = projects::show_uses(session, &self.file, self.name(), trust);
        let answer = session.patiently(|session| self.ask(session, &call))?;
        let spots = spots(session, &answer.result.result)?;
        let mut everywhere = Everywhere {
            answer,
            spots,
            unsearched: None,
            others: Vec::new(),
            searched: None,
            scripts: Vec::new(),
            components: Vec::new(),
        };
        let mut uses = match uses {
            Ok(uses) => uses,
            Err(failure) => {
                session.warn(failure.code, failure.message.clone());
                everywhere.unsearched = Some(failure.message);
                return Ok(everywhere);
            }
        };
        if !everywhere.whole_page() {
            return Ok(everywhere);
        }
        let more = uses.show_more(session, &everywhere.files());
        if more {
            let mut answer = session.patiently(|session| self.ask(session, &call))?;
            // The server has closed files to open those, and forgets the uses in a closed one of no project.
            keep_places_of(&everywhere.answer.result, &mut answer.result);
            everywhere.spots = self::spots(session, &answer.result.result)?;
            everywhere.answer = answer;
        }
        let files = everywhere.files();
        everywhere.components = uses.half_known(&files);
        everywhere.others = uses.warn_of_others(session, self.name(), &files);
        // Of the projects of files that were shown later nothing is known, and at a position there may be a use or an alias
        // of what is defined elsewhere.
        let whole = !more
            && self.path.is_some()
            && everywhere.whole_page()
            && everywhere.answer.gap.is_none();
        everywhere.scripts = std::mem::take(&mut uses.scripts);
        everywhere.searched = uses.searched(session, self.name(), &files, whole);
        everywhere.unsearched = uses.unsearched(self.name(), &files);
        if let Some(message) = &everywhere.unsearched {
            session.warn(PROJECTS_NOT_SEARCHED, message.clone());
        }
        Ok(everywhere)
    }

    /// The lines that may use it and are not listed.
    pub fn unresolved(
        &self,
        session: &mut Session,
        listed: &Everywhere,
    ) -> Result<Unresolved, Failure> {
        if self.component().is_some() {
            return Ok(self.other_imports(session, listed));
        }
        let used = Used {
            name: self.name(),
            kind: self.kind,
            own_type: self.own_type.as_deref(),
        };
        if used.name.is_empty() {
            return Ok(Unresolved::default());
        }
        if !is_rust(&self.file.file) {
            // A constructor is called by the name of its class.
            let class = self
                .path
                .as_deref()
                .and_then(|path| path.strip_suffix("/constructor"));
            let class = class.and_then(|path| path.rsplit('/').next());
            let name = class.unwrap_or(used.name);
            let files = untyped::Files {
                scripts: &listed.scripts,
                components: &listed.components,
                gone: false,
            };
            let untyped = untyped::of(session, name, &files, &listed.spots)?;
            return Ok(Unresolved::untyped(untyped));
        }
        // For a method in the impl of a trait the server would name the trait's.
        let named = self.path.is_some() && self.kind != Some(SymbolKind::Module);
        let defined = if named {
            vec![(self.file.file.clone(), self.at.line)]
        } else {
            let answer = self.ask(session, lspctl::Backend::definition)?;
            let found = spots(session, &answer.result.result)?;
            // A field in the short form is a variable too, and only the uses of one are listed.
            let found = if found.len() == 1 { found } else { Vec::new() };
            let places = found.into_iter();
            places
                .map(|spot| (spot.file, spot.name.start.line))
                .collect()
        };
        let listed = Listed {
            spots: &listed.spots,
            whole: listed.whole_page(),
            defined,
            left_out: &self.left_out,
            gone: false,
        };
        let itself = (self.file.file.as_str(), self.at);
        Unresolved::of(session, &used, itself, &listed)
    }

    /// Where a component is imported and the server names no use, as by `import("./A.svelte")`. Warns of the files in other
    /// projects that import its name from the package.
    fn other_imports(&self, session: &mut Session, listed: &Everywhere) -> Unresolved {
        let mut known = listed.files();
        let mut unresolved = Unresolved::default();
        match importers::of(session, &self.file.file) {
            Ok(mut found) => {
                // The names of an import are uses that the server knows; what loads the file while it runs is none.
                found.taking.retain(|line| !known.contains(&line.file));
                found.whole.retain(|line| {
                    let is_it = |spot: &Spot| {
                        spot.file == line.file && spot.name.start.line + 1 == line.number
                    };
                    !listed.spots.iter().any(is_it)
                });
                unresolved.lines = [found.taking, found.whole].concat();
            }
            Err(failure) => unresolved.cut = Some(failure.message),
        }
        known.extend(unresolved.lines.iter().map(|line| line.file.clone()));
        let server = &listed.answer.result.evidence.server;
        let elsewhere =
            projects::imported_elsewhere(session, &self.file.file, self.called(), &known);
        match elsewhere {
            Ok(files) => projects::warn_of_projects(session, server, self.called(), &files),
            Err(failure) => session.warn(failure.code, failure.message),
        }
        unresolved
    }

    /// Whether the server knows nothing of what stands here: then it does not list the definition among the references.
    fn is_unknown(&self, session: &mut Session) -> Result<bool, Failure> {
        let answer = self.ask(session, |backend, file, at| {
            backend.references(file, at, true, PAGE)
        })?;
        let listed = spots(session, &answer.result.result)?;
        Ok(listed.is_empty())
    }

    /// The place that the server names, when it is one.
    fn only(
        &self,
        session: &mut Session,
        call: impl Fn(&lspctl::Backend, &Path, SourcePosition) -> Result<QueryResult, lspctl::Failure>,
    ) -> Option<Spot> {
        let answer = self.ask(session, call).ok()?;
        let spots = spots(session, &answer.result.result).ok()?;
        let [spot] = spots.as_slice() else {
            return None;
        };
        Some(spot.clone())
    }

    /// The word that is asked about; empty when the position is in none.
    pub fn name(&self) -> &str {
        if self.component().is_some() {
            return "";
        }
        word_at(&self.file.snapshot, self.at)
    }

    fn component(&self) -> Option<&str> {
        component_at(&self.file.file, self.at)
    }

    /// What the uses have for a name.
    fn called(&self) -> &str {
        self.component().unwrap_or_else(|| self.name())
    }

    pub fn ask(
        &self,
        session: &mut Session,
        call: impl Fn(&lspctl::Backend, &Path, SourcePosition) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<Answer, Failure> {
        let answer = session.query(|backend| call(backend, Path::new(&self.file.file), self.at))?;
        session.require_same_bytes(&self.file, &answer.result.evidence)?;
        Ok(answer)
    }
}

/// Adds the places of an earlier answer that are in files of which the later one has none, with what the server was shown
/// of them.
fn keep_places_of(earlier: &QueryResult, later: &mut QueryResult) {
    let uri = |place: &Value| {
        let uri = place["uri"].as_str().or(place["targetUri"].as_str());
        uri.unwrap_or_default().to_owned()
    };
    let (Some(old), Some(new)) = (earlier.result.as_array(), later.result.as_array_mut()) else {
        return;
    };
    let known: BTreeSet<String> = new.iter().map(uri).collect();
    let documents = later.evidence.documents.iter();
    let shown: BTreeMap<String, String> = documents
        .map(|document| (document.uri.clone(), document.digest.clone()))
        .collect();
    let documents = earlier.evidence.documents.iter();
    // The later answer has read a changed file as it is now.
    let changed: BTreeSet<String> = documents
        .clone()
        .filter(|document| {
            let now = shown.get(&document.uri);
            now.is_some_and(|digest| *digest != document.digest)
        })
        .map(|document| document.uri.clone())
        .collect();
    let lost = old.iter().filter(|place| {
        let uri = uri(place);
        !known.contains(&uri) && !changed.contains(&uri)
    });
    new.extend(lost.cloned());
    let lost = documents.filter(|document| !shown.contains_key(&document.uri));
    later.evidence.documents.extend(lost.cloned());
}

fn of_trait(target: &Target) -> bool {
    let Some((_, container)) = target.symbol.path.split_last() else {
        return false;
    };
    let in_impl = container.last().and_then(|block| impl_of_trait(block));
    let mut symbols = target.file.symbols.iter();
    in_impl == Some(true)
        || symbols.any(|symbol| symbol.path == container && symbol.kind == SymbolKind::Interface)
}

/// The answer to a question about all projects.
pub struct Everywhere {
    pub answer: Answer,
    pub spots: Vec<Spot>,
    /// What holds the name and was not searched, as a sentence.
    pub unsearched: Option<String>,
    /// Files that hold the name and that the server does not look into.
    pub others: Vec<String>,
    /// What it has read and knows no use in.
    pub searched: Option<Value>,
    /// The scripts that hold the name.
    scripts: Vec<String>,
    /// The components with a listed use, in which the server may not know others.
    components: Vec<String>,
}

impl Everywhere {
    pub fn whole_page(&self) -> bool {
        self.answer.result.page.is_none_or(|page| page.complete)
    }

    /// The files of the workspace among the places.
    pub fn files(&self) -> BTreeSet<String> {
        let inside = self.spots.iter().filter(|spot| !spot.external);
        inside.map(|spot| spot.file.clone()).collect()
    }
}

/// The name of the Svelte component, when the question is about the whole of it: about the first character of its file.
fn component_at(file: &str, at: SourcePosition) -> Option<&str> {
    let first = (at.line, at.column) == (0, 0);
    component_name(file).filter(|_| first)
}

fn must_hold(file: &str, snapshot: &Snapshot, at: SourcePosition) -> Result<(), Failure> {
    if holds(snapshot, at) {
        return Ok(());
    }
    let (line, column) = (u64::from(at.line) + 1, u64::from(at.column) + 1);
    let message = format!("{file} has no position {line}:{column}");
    Err(Failure::new("invalid_position", Exit::Input, message))
}

/// The next position of the line.
fn after(at: SourcePosition) -> SourcePosition {
    SourcePosition {
        column: at.column.saturating_add(1),
        ..at
    }
}

/// The word around the position; empty when it stands in none.
fn word_at(snapshot: &Snapshot, at: SourcePosition) -> &str {
    let (Ok(line), Ok(column)) = (usize::try_from(at.line), usize::try_from(at.column)) else {
        return "";
    };
    let line = snapshot.text().split('\n').nth(line).unwrap_or_default();
    let at = line.char_indices().nth(column);
    let (before, after) = line.split_at(at.map_or(line.len(), |(byte, _)| byte));
    let other =
        |character: char| !(character.is_alphanumeric() || character == '_' || character == '$');
    let start = before.rfind(other).map_or(0, |found| {
        found + before[found..].chars().next().map_or(0, char::len_utf8)
    });
    let end = before.len() + after.find(other).unwrap_or(after.len());
    let (word, rest) = (&line[start..end], &line[end..]);
    // `r#type` is the name `type` in Rust.
    match rest.strip_prefix('#').filter(|_| word == "r") {
        Some(rest) => &rest[..rest.find(other).unwrap_or(rest.len())],
        None => word,
    }
}

/// The end of a line is a position too.
pub fn holds(snapshot: &Snapshot, at: SourcePosition) -> bool {
    let (Ok(line), Ok(column)) = (usize::try_from(at.line), usize::try_from(at.column)) else {
        return false;
    };
    snapshot.text().split('\n').nth(line).is_some_and(|text| {
        let text = text.strip_suffix('\r').unwrap_or(text);
        column <= text.chars().count()
    })
}

/// The answer to one question, for its own command or as a part of `inspect`.
pub struct Part {
    pub result: Value,
    completeness: Completeness,
    /// Some of it was computed from bytes the server did not see.
    stale: bool,
    /// Why it is less than what was asked for, other than by a limit.
    lacking: Option<&'static str>,
    pub truncated: Option<&'static str>,
}

impl Part {
    pub fn new(result: Value, completeness: Completeness, answer: &Answer) -> Self {
        let mut part = Self {
            result,
            completeness,
            stale: false,
            lacking: None,
            truncated: None,
        };
        part.take_gap(answer);
        part
    }

    /// For each further answer the part is made from.
    pub fn take_gap(&mut self, answer: &Answer) {
        if let Some(gap) = &answer.gap {
            self.lacks(gap.code());
        } else if !answer.refreshed {
            self.lacks("refresh_incomplete");
        }
    }

    /// The first reason stays.
    pub fn lacks(&mut self, reason: &'static str) {
        self.lacking = self.lacking.or(Some(reason));
    }

    pub fn take_state(&mut self, items: &Items) {
        self.stale |= items.stale;
        if items.unread {
            self.lacks("file_not_read");
        }
    }

    pub fn answer(self, session: &Session) -> (Value, Meta) {
        let mut meta = session.meta(self.completeness());
        if let Some(reason) = self.truncated {
            meta.truncate(reason);
        }
        (self.result, meta)
    }

    pub fn completeness(&self) -> Completeness {
        if self.stale || self.lacking.is_some() || self.truncated.is_some() {
            Completeness::Partial
        } else {
            self.completeness
        }
    }

    /// The status in `inspect`, and the reason for any but `ok`.
    pub fn status(&self) -> (&'static str, Option<&'static str>) {
        if self.stale {
            return ("stale", Some("source_changed"));
        }
        let reason = self.lacking.or(self.truncated);
        let status = if reason.is_some() { "partial" } else { "ok" };
        (status, reason)
    }
}

/// Where a server points: the range of a name, and the end of what it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub uri: String,
    pub name: LspRange,
    pub end: Position,
}

/// Reads `Location`, `Location[]`, `LocationLink[]` or null.
fn locations(result: &Value) -> Result<Vec<Location>, Failure> {
    let items = match result {
        Value::Null => &[],
        Value::Array(items) => items.as_slice(),
        one => std::slice::from_ref(one),
    };
    items.iter().map(location).collect()
}

fn location(item: &Value) -> Result<Location, Failure> {
    let is_link = item.get("targetUri").is_some();
    let (uri, name, whole) = if is_link {
        ("targetUri", "targetSelectionRange", "targetRange")
    } else {
        ("uri", "range", "range")
    };
    let uri = item[uri]
        .as_str()
        .ok_or_else(|| malformed("a location's uri"))?;
    Ok(Location {
        uri: uri.to_owned(),
        name: lsp_range(&item[name])?,
        end: lsp_range(&item[whole])?.end,
    })
}

pub fn lsp_range(value: &Value) -> Result<LspRange, Failure> {
    serde_json::from_value(value.clone()).map_err(|_| malformed("a range"))
}

pub fn malformed(what: &str) -> Failure {
    let message = format!("the language server gave {what} that cannot be read");
    Failure::new("malformed_server_result", Exit::Internal, message)
}

/// A location by the file it is in: relative to the workspace, or as the server names it when it is elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub file: String,
    pub external: bool,
    pub name: LspRange,
    end: Position,
}

impl Spot {
    pub fn new((file, external): (String, bool), location: &Location) -> Self {
        Self {
            file,
            external,
            name: location.name,
            end: location.end,
        }
    }

    fn order(&self) -> (&str, Position, Position, Position) {
        (&self.file, self.name.start, self.name.end, self.end)
    }
}

/// The file as `Spot` names it, and whether it is outside the workspace.
pub fn place(session: &Session, uri: &str) -> (String, bool) {
    let inside = inside(session, uri);
    let external = inside.is_none();
    let file = inside.unwrap_or_else(|| session.path_of_uri(uri));
    (file, external)
}

/// Sorted by place, each once.
pub fn spots(session: &Session, result: &Value) -> Result<Vec<Spot>, Failure> {
    let locations = locations(result)?;
    // Asks the disk, so once for each file.
    let mut places = BTreeMap::new();
    let mut spots = Vec::with_capacity(locations.len());
    for location in &locations {
        let place = places
            .entry(location.uri.as_str())
            .or_insert_with(|| place(session, &location.uri));
        spots.push(Spot::new(place.clone(), location));
    }
    spots.sort_by(|left, right| left.order().cmp(&right.order()));
    spots.dedup();
    Ok(spots)
}

/// The items of an answer, with the state of the files they point into.
#[derive(Default)]
pub struct Items {
    texts: BTreeMap<String, Text>,
    /// The files that were opened, or could not be.
    tried: BTreeSet<String>,
    /// Files whose symbols are known too.
    opened: BTreeMap<String, Rc<SourceFile>>,
    pub items: Vec<Value>,
    stale: bool,
    unread: bool,
}

/// What stands at a spot, when its columns could be read.
pub struct Found {
    snapshot: Rc<Snapshot>,
    name: Range<usize>,
    /// `None` when the file was not opened, or changed since the answer.
    source: Option<Rc<SourceFile>>,
}

impl Found {
    /// The definition whose name this is.
    pub fn definition(&self) -> Option<(&Rc<SourceFile>, &Symbol)> {
        let source = self.source.as_ref()?;
        let mut symbols = source.symbols.iter();
        let symbol = symbols.find(|symbol| symbol.selection == self.name)?;
        Some((source, symbol))
    }

    /// The file, as long as it is `name` that stands here.
    pub fn file_with(&self, name: &str) -> Option<&Rc<SourceFile>> {
        let here = &self.snapshot.text()[self.name.clone()];
        let here = here.strip_prefix("r#").unwrap_or(here);
        let name = name.strip_prefix("r#").unwrap_or(name);
        self.source.as_ref().filter(|_| here == name)
    }
}

impl Items {
    /// To be called before the spots of a further answer: what a file held after the last one may be gone.
    pub fn next_answer(&mut self) {
        self.texts.clear();
    }

    /// The file of the last item is not the one the server was shown.
    pub fn mark_stale(&mut self) {
        self.set("stale", json!(true));
        self.stale = true;
    }

    /// Opens the files of the spots, up to the limit for all of them together; false when some were left out.
    pub fn open(&mut self, session: &mut Session, spots: &[Spot]) -> bool {
        let files: BTreeSet<&str> = spots
            .iter()
            .filter(|spot| !spot.external)
            .map(|spot| spot.file.as_str())
            .collect();
        let mut all = true;
        let free = MAX_FILES.saturating_sub(self.tried.len());
        let new = files.iter().filter(|file| !self.tried.contains(**file));
        session.read_ahead(new.take(free).copied());
        for file in files {
            if self.tried.contains(file) {
                continue;
            }
            let time = session.has_read(file) || session.has_time();
            if self.tried.len() == MAX_FILES || !time {
                all = false;
                break;
            }
            self.tried.insert(file.to_owned());
            let source = session.aside(|session| session.file_if_readable(file));
            match source {
                Some(source) => {
                    self.opened.insert(file.to_owned(), source);
                }
                None => self.unread = true,
            }
        }
        all
    }

    /// Adds `{file, line, column, endLine, endColumn}`, or less where that would be a guess.
    pub fn add(
        &mut self,
        session: &mut Session,
        evidence: &Evidence,
        spot: &Spot,
    ) -> Option<Found> {
        let mut item = json!({"file": spot.file, "line": u64::from(spot.name.start.line) + 1});
        if spot.external {
            item["external"] = json!(true);
            self.items.push(item);
            return None;
        }
        let text = self
            .texts
            .entry(spot.file.clone())
            .or_insert_with(|| session.text(&spot.file, evidence))
            .clone();
        let Some(snapshot) = text.snapshot else {
            self.unread = true;
            self.mark(&mut item, text.stale);
            self.items.push(item);
            return None;
        };
        let name = columns(&mut item, &snapshot, spot, evidence.position_encoding);
        let source = self.opened.get(&spot.file).cloned();
        let changed = source
            .as_ref()
            .is_some_and(|source| source.snapshot.digest() != snapshot.digest());
        self.mark(&mut item, text.stale || changed || name.is_none());
        self.items.push(item);
        Some(Found {
            source: source.filter(|_| !changed),
            snapshot,
            name: name?,
        })
    }

    fn mark(&mut self, item: &mut Value, stale: bool) {
        if stale {
            item["stale"] = json!(true);
            self.stale = true;
        }
    }

    pub fn set(&mut self, field: &str, value: Value) {
        if let Some(item) = self.items.last_mut() {
            item[field] = value;
        }
    }
}

/// Adds the columns, and gives the bytes of the name; `None` when the text has no such range.
fn columns(
    item: &mut Value,
    snapshot: &Snapshot,
    spot: &Spot,
    encoding: PositionEncoding,
) -> Option<Range<usize>> {
    let name = snapshot.byte_range(spot.name, encoding)?;
    let end = snapshot.end_offset(spot.end, encoding)?;
    let (_, column) = snapshot.scalar_position(name.start)?;
    let (end_line, end_column) = snapshot.scalar_position(end)?;
    item["column"] = json!(u64::from(column) + 1);
    item["endLine"] = json!(u64::from(end_line) + 1);
    item["endColumn"] = json!(u64::from(end_column) + 1);
    Some(name)
}

pub fn implementations(session: &mut Session, place: &PlaceArgs) -> Result<(Value, Meta), Failure> {
    let place = Occurrence::named(session, place)?;
    let found = place.ask_everywhere(session, false, lspctl::Backend::implementation)?;
    let mut part = places(session, &found.answer, &found.spots, true);
    if found.unsearched.is_some() {
        part.lacks(PROJECTS_NOT_SEARCHED);
    }
    Ok(part.answer(session))
}

pub fn go_to(
    session: &mut Session,
    place: &PlaceArgs,
    call: impl Fn(&lspctl::Backend, &Path, SourcePosition) -> Result<QueryResult, lspctl::Failure>,
) -> Result<(Value, Meta), Failure> {
    let place = Place::named(session, place)?;
    let answer = place.ask(session, call)?;
    let spots = spots(session, &answer.result.result)?;
    if let Some(name) = place.component().filter(|_| spots.is_empty()) {
        let itself = json!({"file": place.file, "line": 1, "path": name, "kind": SymbolKind::File});
        let result = json!({"items": [itself]});
        return Ok(Part::new(result, Completeness::Unknown, &answer).answer(session));
    }
    Ok(places(session, &answer, &spots, false).answer(session))
}

/// With `types` an `impl Trait for Type` tells where the type is defined, when that is another file: what the type can do
/// stands there.
fn places(session: &mut Session, answer: &Answer, spots: &[Spot], types: bool) -> Part {
    let mut items = Items::default();
    let (mut asked, mut unknown) = (0, Vec::new());
    // A file over the limit costs its items `path` and `kind`, which are extra.
    items.open(session, spots);
    for spot in spots {
        let found = items.add(session, &answer.result.evidence, spot);
        let definition = found.as_ref().and_then(Found::definition);
        if let Some((_, symbol)) = definition {
            items.set("path", json!(symbol.qualified()));
            items.set("kind", json!(symbol.kind));
        }
        let elsewhere = definition.filter(|(file, symbol)| types && may_be_elsewhere(file, symbol));
        let Some((file, symbol)) = elsewhere else {
            continue;
        };
        asked += 1;
        let place = if asked <= MAX_TYPES && session.has_time() {
            type_of_impl(session, file, symbol)
        } else {
            None
        };
        match place {
            Some(place) if place["file"] != spot.file.as_str() => items.set("type", place),
            Some(_) => {}
            None => unknown.push(format!("`{}`", symbol.qualified())),
        }
    }
    if !unknown.is_empty() {
        let count = unknown.len();
        unknown.truncate(MAX_UNKNOWN_TYPES);
        let message = format!(
            "for {count} of the implementations it was not found out in which file the type is defined, such as {}",
            unknown.join(", ")
        );
        session.warn("types_not_located", message);
    }
    let result = json!({"items": items.items});
    let mut part = Part::new(result, Completeness::Unknown, answer);
    part.take_state(&items);
    part
}

/// Whether this is `impl Trait for Type`, and the type is not seen to be defined next to it.
fn may_be_elsewhere(file: &SourceFile, block: &Symbol) -> bool {
    let name = impl_target(block.name()).filter(|_| block.is_trait_impl());
    let written = file.snapshot.slice(&block.selection).unwrap_or_default();
    name.is_some_and(|name| {
        let mut symbols = file.symbols.iter();
        let beside = symbols.any(|symbol| {
            let modules = |symbol: &Symbol| symbol.path[..symbol.depth()].to_vec();
            matches!(symbol.kind, SymbolKind::Enum | SymbolKind::Struct)
                && bare(symbol.name()) == bare(name)
                && modules(symbol) == modules(block)
        });
        !beside || before_generics(written).contains("::")
    })
}

fn before_generics(name: &str) -> &str {
    name.split('<').next().unwrap_or(name)
}

/// Where the type of the impl block is defined, behind an alias too.
fn type_of_impl(session: &mut Session, file: &Rc<SourceFile>, block: &Symbol) -> Option<Value> {
    // The server points at the whole type, `a::Type<T>`.
    let written = file.snapshot.slice(&block.selection)?;
    let name = before_generics(written).rfind(impl_target(block.name())?)?;
    let name = file.snapshot.scalar_position(block.selection.start + name);
    let (line, column) = name?;
    let place = Occurrence::at(Rc::clone(file), SourcePosition { line, column }).ok()?;
    let spot = place.only(session, lspctl::Backend::definition)?;
    let source = if spot.external {
        None
    } else {
        Some(session.file(&spot.file).ok()?)
    };
    let alias = source.is_some_and(|source| {
        let mut symbols = source.symbols.iter();
        symbols.any(|symbol| {
            let start = source.snapshot.scalar_position(symbol.selection.start);
            symbol.kind == SymbolKind::TypeParameter
                && start.is_some_and(|(line, _)| line == spot.name.start.line)
        })
    });
    let spot = if alias {
        place.only(session, lspctl::Backend::type_definition)?
    } else {
        spot
    };
    let mut place = json!({"file": spot.file, "line": u64::from(spot.name.start.line) + 1});
    if spot.external {
        place["external"] = json!(true);
    }
    Some(place)
}

pub fn hover(session: &mut Session, place: &PlaceArgs) -> Result<(Value, Meta), Failure> {
    let place = Place::named(session, place)?;
    let answer = place.ask(session, lspctl::Backend::hover)?;
    let result = match hover_text(&answer.result.result)? {
        Some((markup, text)) => {
            let mut result = json!({"markup": markup, "text": text});
            if let Some(path) = &place.path {
                result["path"] = json!(path);
            }
            result
        }
        None => Value::Null,
    };
    let completeness = if result.is_null() {
        Completeness::Unknown
    } else {
        Completeness::Complete
    };
    Ok(Part::new(result, completeness, &answer).answer(session))
}

/// The markup and text of a hover; the backend wraps the one there is in a list. Blank text is no hover.
pub fn hover_text(result: &Value) -> Result<Option<(&'static str, String)>, Failure> {
    let hover = result.as_array().map_or(Some(result), |list| list.first());
    let Some(hover) = hover.filter(|hover| !hover.is_null()) else {
        return Ok(None);
    };
    let contents = &hover["contents"];
    let (markup, text) = match contents {
        Value::Array(parts) => {
            let parts: Vec<String> = parts.iter().map(marked).collect::<Result<_, _>>()?;
            ("markdown", parts.join("\n\n"))
        }
        Value::Object(content) if content.contains_key("kind") => {
            let markup = match content["kind"].as_str() {
                Some("markdown") => "markdown",
                Some("plaintext") => "plaintext",
                _ => return Err(malformed("a hover")),
            };
            let text = contents["value"]
                .as_str()
                .ok_or_else(|| malformed("a hover"))?;
            (markup, text.to_owned())
        }
        one => ("markdown", marked(one)?),
    };
    Ok((!text.trim().is_empty()).then_some((markup, text)))
}

/// A `MarkedString`: Markdown, or code with its language.
fn marked(value: &Value) -> Result<String, Failure> {
    if let Some(text) = value.as_str() {
        return Ok(text.to_owned());
    }
    let code = value["language"].as_str().zip(value["value"].as_str());
    code.map(|(language, code)| format!("```{language}\n{code}\n```"))
        .ok_or_else(|| malformed("a hover"))
}

pub struct Refs {
    pub page: Page,
    /// Only the uses in this file or directory of the workspace.
    pub within: Option<String>,
    /// Only how many each file has.
    pub count: bool,
    /// Name the definition each reference stands in.
    pub group: bool,
    /// Add the line.
    pub source: bool,
    pub declaration: bool,
    /// Which of the lines that the server does not know are shown; with `--all` there is no limit to their number.
    pub unresolved: Shown,
}

pub fn refs(session: &mut Session, place: &Occurrence, options: &Refs) -> Result<Part, Failure> {
    let everywhere = place.ask_everywhere(session, true, |backend, file, at| {
        backend.references(file, at, options.declaration, PAGE)
    })?;
    // The first page has told it, and nothing has changed since.
    let first = options.page.is_first();
    let unresolved = first.then(|| place.unresolved(session, &everywhere));
    let mut unresolved = unresolved.transpose()?.unwrap_or_default();
    if let Some(path) = &options.within {
        unresolved.keep_within(path);
    }
    let whole_page = everywhere.whole_page();
    let Everywhere {
        answer,
        mut spots,
        unsearched,
        others: _,
        searched,
        scripts: _,
        components: _,
    } = everywhere;
    if place.in_macro && !options.declaration {
        // The server takes what goes into the macro for a use.
        let encoding = answer.result.evidence.position_encoding;
        spots.retain(|spot| spot.external || !place.is_at(spot, encoding));
    }
    let total = spots.len();
    let unknown = total == 0 && place.component().is_none() && place.is_unknown(session)?;
    if unknown {
        let message = format!(
            "the server knows of no use, but not of the definition either, so there may be some: {} is in no project that it has loaded, the code is switched off, as by `cfg`, or nothing is defined there",
            place.file.file
        );
        session.warn("definition_unknown", message);
    }
    let mut shown = options.unresolved;
    if options.page.limit == usize::MAX {
        shown.lines = usize::MAX;
    }
    unresolved.warn_with(session, place.called(), shown);
    let known = !unknown && whole_page && unsearched.is_none() && answer.gap.is_none();
    let searched = searched.filter(|_| first && !unknown);
    let known = known.then_some(total);
    if let Some(path) = &options.within {
        spots.retain(|spot| !spot.external && is_in(path, &spot.file));
    }
    let count = spots.len();
    let within = options
        .within
        .as_ref()
        .map(|path| if path.is_empty() { "." } else { path })
        .map(|path| json!({"path": path, "of": known}));
    let known = known.map(|_| count);
    let certain = known.is_some() && !place.of_trait;
    let elsewhere = unresolved.elsewhere().filter(|_| certain);
    let lacks = |mut part: Part, cut: bool| {
        if unsearched.is_some() {
            part.lacks(PROJECTS_NOT_SEARCHED);
        }
        if unknown {
            part.lacks("definition_unknown");
        }
        if cut {
            part.truncated = Some("limit");
        } else if !whole_page {
            part.truncated = Some("server_limit");
        }
        part
    };
    if options.count {
        let mut result = json!({"total": known, "files": by_file(&spots)});
        add(&mut result, "in", within);
        add(&mut result, "elsewhere", elsewhere);
        add(&mut result, "searched", searched);
        let part = Part::new(result, Completeness::Unknown, &answer);
        return Ok(lacks(part, false));
    }
    // An edit within a line moves no use.
    let places: Vec<_> = spots
        .iter()
        .map(|spot| (&spot.file, spot.name.start.line))
        .collect();
    options.page.check(&places)?;
    let range = options.page.range(count, false)?;
    let cut = range.end < count;
    let mut page = Page::told(&range, Known::of(&places), whole_page.then_some(count), cut);
    if first {
        page["left"] = json!(by_file(&spots[range.end..]));
    }
    let spots = &spots[range];

    let mut items = Items::default();
    let mut grouped = true;
    if options.group {
        grouped = items.open(session, spots);
    }
    for spot in spots {
        let found = items.add(session, &answer.result.evidence, spot);
        let Some(found) = found else {
            continue;
        };
        if options.source {
            let (text, cut) = line_text(&found.snapshot, found.name.start);
            items.set("text", json!(text));
            if cut {
                items.set("textTruncated", json!(true));
            }
        }
        let symbol = found
            .source
            .as_ref()
            .and_then(|source| enclosing(&source.symbols, &found.name));
        if let Some(symbol) = symbol {
            items.set("symbol", json!(symbol.qualified()));
        }
    }

    let mut result = json!({"total": known, "items": items.items, "page": page});
    add(&mut result, "in", within);
    add(&mut result, "elsewhere", elsewhere);
    add(&mut result, "searched", searched);
    let mut part = Part::new(result, Completeness::Unknown, &answer);
    part.take_state(&items);
    if !grouped {
        let message =
            format!("only the references in the first {MAX_FILES} files name their symbol");
        session.warn("grouping_limited", message);
        part.lacks("grouping_limited");
    }
    Ok(lacks(part, cut))
}

/// Adds a field that is there only when it has something to say.
pub fn add(result: &mut Value, name: &str, value: Option<Value>) {
    if let Some(value) = value {
        result[name] = value;
    }
}

/// How many of the places each file has, in the order of the files.
fn by_file(spots: &[Spot]) -> Vec<Value> {
    let groups = spots.chunk_by(|left, right| left.file == right.file);
    groups
        .map(|group| {
            let mut file = json!({"file": group[0].file, "count": group.len()});
            if group[0].external {
                file["external"] = json!(true);
            }
            file
        })
        .collect()
}

/// What a list of references with the declaration says of a definition.
pub struct Uses {
    /// The definition's own name is among them.
    pub declared: bool,
    /// How many stand outside the definition; one inside is only the definition using itself.
    pub elsewhere: usize,
}

/// `definition`: what of the file belongs to it.
pub fn uses(
    session: &Session,
    target: &Target,
    definition: &Range<usize>,
    references: &Answer,
) -> Result<Uses, Failure> {
    let encoding = references.result.evidence.position_encoding;
    let mut uses = Uses {
        declared: false,
        elsewhere: 0,
    };
    for spot in spots(session, &references.result.result)? {
        let here = !spot.external && spot.file == target.file.file;
        let range = target.file.snapshot.byte_range(spot.name, encoding);
        let own = range
            .filter(|range| here && definition.start <= range.start && range.end <= definition.end);
        match own {
            Some(own) => uses.declared |= own == target.symbol.selection,
            None => uses.elsewhere += 1,
        }
    }
    Ok(uses)
}

/// The trimmed line holding `byte`, and whether its end was cut off.
pub fn line_text(snapshot: &Snapshot, byte: usize) -> (String, bool) {
    let (before, after) = snapshot.text().split_at(byte);
    let start = before.rfind('\n').map_or(0, |at| at + 1);
    let end = byte + after.find('\n').unwrap_or(after.len());
    let line = snapshot.text()[start..end].trim();
    let text: String = line.chars().take(MAX_LINE_CHARACTERS).collect();
    let cut = text.len() < line.len();
    (text, cut)
}

/// The smallest definition that holds the whole range; of two alike, the inner one.
fn enclosing<'a>(symbols: &'a [Symbol], range: &Range<usize>) -> Option<&'a Symbol> {
    symbols
        .iter()
        .filter(|symbol| symbol.precision == Precision::Definition)
        .filter(|symbol| symbol.range.start <= range.start && range.end <= symbol.range.end)
        .min_by_key(|symbol| (symbol.range.len(), Reverse(symbol.depth())))
}

/// What diagnostics are asked for.
pub enum Scope {
    File(String),
    Symbol(Target),
    Workspace,
}

pub fn diagnostics(session: &mut Session, scope: &Scope, limit: usize) -> Result<Part, Failure> {
    let file = match scope {
        Scope::File(file) => Some(file),
        Scope::Symbol(target) => Some(&target.file.file),
        Scope::Workspace => None,
    };
    let answer = match file {
        Some(file) => file_diagnostics(session, file)?,
        None => {
            let backend = session.default_backend()?;
            let asked = session.query(|_| backend.workspace_diagnostics(PAGE));
            asked.map_err(|failure| {
                if failure.code != "capability_unavailable" {
                    return failure;
                }
                let message = "this language server tells the diagnostics of one file at a time: name it with --file";
                Failure { message: message.to_owned(), ..failure }
            })?
        }
    };
    let evidence = &answer.result.evidence;
    if let Scope::Symbol(target) = scope {
        session.require_same_bytes(&target.file, evidence)?;
    }

    let mut found = match file {
        Some(file) => reported(file, &answer.result.result)?,
        None => reported_by_file(session, &answer.result.result)?,
    };
    if let Scope::Symbol(target) = scope {
        let (snapshot, encoding) = (&target.file.snapshot, evidence.position_encoding);
        found.retain(|(spot, _)| {
            // One that cannot be placed is kept: it may be in the symbol.
            snapshot
                .byte_range(spot.name, encoding)
                .is_none_or(|range| meets(&range, &target.symbol.range))
        });
    }
    found.sort_by(|(left, _), (right, _)| left.order().cmp(&right.order()));
    let total = found.len();
    found.truncate(limit);

    let mut items = Items::default();
    for (spot, diagnostic) in &found {
        items.add(session, evidence, spot);
        items.set("severity", json!(severity(&diagnostic["severity"])));
        items.set("message", diagnostic["message"].clone());
        for field in ["code", "source"] {
            if !diagnostic[field].is_null() {
                items.set(field, diagnostic[field].clone());
            }
        }
    }

    let files = match file {
        Some(file) => BTreeSet::from([(file.as_str(), false)]),
        None => found
            .iter()
            .map(|(spot, _)| (spot.file.as_str(), spot.external))
            .collect(),
    };
    let bytes = compare_with_disk(session, evidence, &files);
    let state = answer.result.diagnostics.as_ref();
    let freshness = if items.stale {
        "stale"
    } else {
        freshness(state, answer.gap.is_none() && answer.refreshed, bytes)
    };
    let result = json!({
        "freshness": freshness,
        "source": state.map(|state| &state.source),
        "items": items.items,
    });
    let mut part = Part::new(result, Completeness::Complete, &answer);
    part.take_state(&items);
    part.stale |= freshness == "stale";
    if freshness == "unknown" {
        part.lacks("diagnostics_unknown");
    }
    if total > limit {
        part.truncated = Some("limit");
    } else if answer.result.page.is_some_and(|page| !page.complete) {
        part.truncated = Some("server_limit");
    }
    let rust_analyzer = session.is_rust_analyzer(&evidence.server)?;
    if rust_analyzer {
        let message = "these are rust-analyzer's own checks; cargo check finds more";
        session.warn("native_diagnostics_only", message.to_owned());
    }
    Ok(part)
}

/// Asks for them, or takes what the server last published when it cannot be asked.
fn file_diagnostics(session: &mut Session, file: &str) -> Result<Answer, Failure> {
    let path = Path::new(file);
    let pulled = session.query(|backend| backend.document_diagnostics(path));
    match pulled {
        Err(failure) if failure.code == "capability_unavailable" => {
            let mut answer = session.query(|backend| backend.published_diagnostics(path, PAGE))?;
            // This has shown the server the file as it is, and tsserver can be asked what it says of that.
            let backend = session.backend_of(&answer.result.evidence.server)?;
            let asked = tsserver::diagnostics(session, &backend, file);
            if let Some((items, types)) = asked {
                answer.result.page = None;
                answer.result.result = json!(items);
                answer.result.diagnostics = Some(DiagnosticState {
                    source: "tsserver".to_owned(),
                    fresh: true,
                    complete: types,
                    workspace_complete: None,
                });
            }
            Ok(answer)
        }
        pulled => pulled,
    }
}

/// The diagnostics that touch the range, as the server gave them.
pub fn diagnostics_touching(
    session: &mut Session,
    file: &SourceFile,
    range: &Range<usize>,
) -> Result<Vec<Value>, Failure> {
    let answer = file_diagnostics(session, &file.file)?;
    let evidence = &answer.result.evidence;
    session.require_same_bytes(file, evidence)?;
    let mut found = reported(&file.file, &answer.result.result)?;
    found.retain(|(spot, _)| {
        let whole = LspRange {
            start: spot.name.start,
            end: spot.end,
        };
        let place = file.snapshot.byte_range(whole, evidence.position_encoding);
        place.is_some_and(|place| place.start <= range.end && range.start <= place.end)
    });
    Ok(found
        .into_iter()
        .map(|(_, diagnostic)| diagnostic)
        .collect())
}

/// The diagnostics of one file: a pull report, or the list that was published.
fn reported(file: &str, report: &Value) -> Result<Vec<(Spot, Value)>, Failure> {
    let items = report.as_array().or_else(|| report["items"].as_array());
    let items = items.ok_or_else(|| malformed("a list of diagnostics"))?;
    let diagnostic = |item: &Value| {
        if !item["message"].is_string() {
            return Err(malformed("a diagnostic"));
        }
        let range = lsp_range(&item["range"])?;
        let spot = Spot {
            file: file.to_owned(),
            external: false,
            name: range,
            end: range.end,
        };
        Ok((spot, item.clone()))
    };
    items.iter().map(diagnostic).collect()
}

/// The diagnostics of a workspace report, file by file.
fn reported_by_file(session: &Session, report: &Value) -> Result<Vec<(Spot, Value)>, Failure> {
    let reports = report["items"]
        .as_array()
        .ok_or_else(|| malformed("a workspace report"))?;
    let mut found = Vec::new();
    for report in reports {
        let uri = report["uri"]
            .as_str()
            .ok_or_else(|| malformed("a report's uri"))?;
        let (file, external) = place(session, uri);
        for (spot, diagnostic) in reported(&file, report)? {
            found.push((Spot { external, ..spot }, diagnostic));
        }
    }
    Ok(found)
}

/// Whether a diagnostic lies in the definition, at least in part. An empty one points between two characters, and
/// belongs to what ends there as well.
fn meets(diagnostic: &Range<usize>, definition: &Range<usize>) -> bool {
    if diagnostic.is_empty() {
        definition.start <= diagnostic.start && diagnostic.start <= definition.end
    } else {
        diagnostic.start < definition.end && definition.start < diagnostic.end
    }
}

fn severity(number: &Value) -> &'static str {
    match number.as_u64() {
        Some(1) => "error",
        Some(2) => "warning",
        Some(3) => "information",
        Some(4) => "hint",
        _ => "unknown",
    }
}

/// The files of an answer against what the server was shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bytes {
    Same,
    Changed,
    /// The server read one of them by itself, or it is outside the workspace.
    Unknown,
}

/// Takes each file with whether it is external; such a file is not opened.
fn compare_with_disk(
    session: &mut Session,
    evidence: &Evidence,
    files: &BTreeSet<(&str, bool)>,
) -> Bytes {
    let mut bytes = Bytes::Same;
    for (file, external) in files {
        if *external || !session.was_shown(evidence, file) {
            bytes = Bytes::Unknown;
            continue;
        }
        let text = session.text_on_disk(file, evidence);
        if text.stale {
            return Bytes::Changed;
        }
    }
    bytes
}

fn freshness(state: Option<&DiagnosticState>, settled: bool, bytes: Bytes) -> &'static str {
    let reported_fresh = state.is_some_and(|state| state.fresh && state.complete);
    match bytes {
        Bytes::Changed => "stale",
        Bytes::Same if reported_fresh && settled => "fresh",
        Bytes::Same | Bytes::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbols::SymbolKind;

    #[test]
    fn the_word_at_a_position_is_the_whole_name() {
        let snapshot = Snapshot::from_text("\n  я.$make_2(x) r#type ".to_owned());
        for (column, word) in [
            (2, "я"),
            (3, "я"),
            (4, "$make_2"),
            (11, "$make_2"),
            (14, ""),
            (15, "type"),
            (18, "type"),
            (99, ""),
        ] {
            let at = SourcePosition { line: 1, column };
            assert_eq!(word_at(&snapshot, at), word, "{column}");
        }
    }

    fn range(numbers: [u32; 4]) -> Value {
        let [line, character, end_line, end_character] = numbers;
        json!({
            "start": {"line": line, "character": character},
            "end": {"line": end_line, "character": end_character},
        })
    }

    #[test]
    fn every_location_shape_is_read_and_nothing_is_guessed() {
        let plain = json!({"uri": "file:///a", "range": range([1, 2, 1, 5])});
        let expected = Location {
            uri: "file:///a".to_owned(),
            name: lsp_range(&range([1, 2, 1, 5])).unwrap(),
            end: Position {
                line: 1,
                character: 5,
            },
        };
        assert_eq!(locations(&Value::Null).unwrap(), []);
        assert_eq!(locations(&json!([])).unwrap(), []);
        assert_eq!(locations(&plain).unwrap(), std::slice::from_ref(&expected));
        // The name of a link is its selection, and its end the end of the whole definition.
        let link = json!({
            "targetUri": "file:///a",
            "targetRange": range([0, 0, 9, 1]),
            "targetSelectionRange": range([1, 2, 1, 5]),
        });
        let linked = Location {
            end: Position {
                line: 9,
                character: 1,
            },
            ..expected.clone()
        };
        assert_eq!(
            locations(&json!([plain, link])).unwrap(),
            [expected, linked]
        );
        for broken in [
            json!([{"uri": "file:///a"}]),
            json!([{"range": range([1, 2, 1, 5])}]),
            json!([{"targetUri": "file:///a", "targetRange": range([0, 0, 9, 1])}]),
            json!("file:///a"),
        ] {
            let failure = locations(&broken).unwrap_err();
            assert_eq!(failure.code, "malformed_server_result", "{broken}");
        }
    }

    #[test]
    fn every_hover_shape_is_read() {
        let text = |contents: Value| hover_text(&json!([{"contents": contents}])).unwrap();
        let some = |markup, text: &str| Some((markup, text.to_owned()));
        assert_eq!(
            text(json!({"kind": "markdown", "value": "*a*"})),
            some("markdown", "*a*")
        );
        assert_eq!(
            text(json!({"kind": "plaintext", "value": "a"})),
            some("plaintext", "a")
        );
        assert_eq!(text(json!("*a*")), some("markdown", "*a*"));
        let code = json!({"language": "rust", "value": "fn a()"});
        assert_eq!(text(code.clone()), some("markdown", "```rust\nfn a()\n```"));
        assert_eq!(
            text(json!([code, "docs"])),
            some("markdown", "```rust\nfn a()\n```\n\ndocs")
        );
        for nothing in [
            json!(""),
            json!([]),
            json!({"kind": "markdown", "value": " \n"}),
        ] {
            assert_eq!(text(nothing), None);
        }
        assert_eq!(hover_text(&json!([])).unwrap(), None);
        assert_eq!(hover_text(&Value::Null).unwrap(), None);
        for broken in [json!(7), json!({"kind": "html", "value": "a"}), json!([{}])] {
            assert!(hover_text(&json!([{"contents": broken}])).is_err());
        }
    }

    fn symbol(path: &[&str], range: Range<usize>, precision: Precision) -> Symbol {
        Symbol {
            path: path.iter().map(|name| (*name).to_owned()).collect(),
            kind: SymbolKind::Function,
            detail: None,
            selection: range.clone(),
            range,
            precision,
        }
    }

    #[test]
    fn the_enclosing_symbol_is_the_innermost_one_that_holds_the_whole_range() {
        let symbols = [
            symbol(&["outer"], 10..50, Precision::Definition),
            symbol(&["outer", "inner"], 20..30, Precision::Definition),
            symbol(&["outer", "inner", "same"], 20..30, Precision::Definition),
            symbol(&["hint"], 41..43, Precision::LocationOnly),
        ];
        let at = |range: Range<usize>| enclosing(&symbols, &range).map(Symbol::name);
        assert_eq!(at(20..22), Some("same"));
        assert_eq!(at(28..30), Some("same"));
        assert_eq!(at(28..31), Some("outer"));
        assert_eq!(at(19..21), Some("outer"));
        assert_eq!(at(10..12), Some("outer"));
        assert_eq!(at(48..50), Some("outer"));
        assert_eq!(at(41..43), Some("outer"));
        assert_eq!(at(9..11), None);
        assert_eq!(at(50..51), None);
    }

    #[test]
    fn a_diagnostic_belongs_to_the_definitions_it_touches() {
        let definition = 10..20;
        for (range, inside) in [
            (5..10, false),
            (5..11, true),
            (12..13, true),
            (19..25, true),
            (20..25, false),
            (10..10, true),
            (20..20, true),
            (21..21, false),
        ] {
            assert_eq!(meets(&range, &definition), inside, "{range:?}");
        }
    }

    #[test]
    fn severities_have_names() {
        let names = [1, 2, 3, 4, 5].map(|number| severity(&json!(number)));
        assert_eq!(
            names,
            ["error", "warning", "information", "hint", "unknown"]
        );
        assert_eq!(severity(&Value::Null), "unknown");
    }

    #[test]
    fn only_a_settled_server_that_saw_these_bytes_is_fresh() {
        let state = |fresh, complete| DiagnosticState {
            source: "published".to_owned(),
            fresh,
            complete,
            workspace_complete: None,
        };
        let whole = state(true, true);
        assert_eq!(freshness(Some(&whole), true, Bytes::Same), "fresh");
        assert_eq!(freshness(Some(&whole), true, Bytes::Changed), "stale");
        assert_eq!(freshness(Some(&whole), true, Bytes::Unknown), "unknown");
        assert_eq!(freshness(Some(&whole), false, Bytes::Same), "unknown");
        for part in [state(false, true), state(true, false)] {
            assert_eq!(freshness(Some(&part), true, Bytes::Same), "unknown");
        }
        assert_eq!(freshness(None, true, Bytes::Same), "unknown");
    }

    #[test]
    fn a_line_is_trimmed_and_cut_by_characters() {
        let long = "я".repeat(MAX_LINE_CHARACTERS + 1);
        let file = Snapshot::from_text(format!("a\n\t b c \r\n{long}"));
        assert_eq!(line_text(&file, 4), ("b c".to_owned(), false));
        let (text, cut) = line_text(&file, 10);
        assert_eq!((text.chars().count(), cut), (MAX_LINE_CHARACTERS, true));
    }

    #[test]
    fn a_position_must_exist_in_the_text() {
        let file = Snapshot::from_text("🦀x\r\n".to_owned());
        let at = |line, column| holds(&file, SourcePosition { line, column });
        assert!(at(0, 0) && at(0, 2) && at(1, 0));
        assert!(!at(0, 3) && !at(1, 1) && !at(2, 0));
    }
}
