//! Language-server symbols in one shape, and the strict selection of one of them.
//!
//! A server answer that cannot be read in full is refused as a whole: a symbol dropped in silence would make an
//! ambiguous selector look unique.

use std::cmp::Reverse;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::modules::Module;
use crate::text::{LspRange, Position, PositionEncoding, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SymbolKind {
    File,
    Module,
    Namespace,
    Package,
    Class,
    Method,
    Property,
    Field,
    Constructor,
    Enum,
    Interface,
    Function,
    Variable,
    Constant,
    String,
    Number,
    Boolean,
    Array,
    Object,
    Key,
    Null,
    EnumMember,
    Struct,
    Event,
    Operator,
    TypeParameter,
}

/// In the order of the LSP numbers, which start at 1, and of the variants.
const KINDS: [(SymbolKind, &str); 26] = [
    (SymbolKind::File, "file"),
    (SymbolKind::Module, "module"),
    (SymbolKind::Namespace, "namespace"),
    (SymbolKind::Package, "package"),
    (SymbolKind::Class, "class"),
    (SymbolKind::Method, "method"),
    (SymbolKind::Property, "property"),
    (SymbolKind::Field, "field"),
    (SymbolKind::Constructor, "constructor"),
    (SymbolKind::Enum, "enum"),
    (SymbolKind::Interface, "interface"),
    (SymbolKind::Function, "function"),
    (SymbolKind::Variable, "variable"),
    (SymbolKind::Constant, "constant"),
    (SymbolKind::String, "string"),
    (SymbolKind::Number, "number"),
    (SymbolKind::Boolean, "boolean"),
    (SymbolKind::Array, "array"),
    (SymbolKind::Object, "object"),
    (SymbolKind::Key, "key"),
    (SymbolKind::Null, "null"),
    (SymbolKind::EnumMember, "enum-member"),
    (SymbolKind::Struct, "struct"),
    (SymbolKind::Event, "event"),
    (SymbolKind::Operator, "operator"),
    (SymbolKind::TypeParameter, "type-parameter"),
];

impl SymbolKind {
    pub fn from_lsp(number: u64) -> Option<Self> {
        let index = usize::try_from(number.checked_sub(1)?).ok()?;
        KINDS.get(index).map(|(kind, _)| *kind)
    }

    /// Takes the names `name` gives.
    pub fn parse(text: &str) -> Option<Self> {
        KINDS
            .iter()
            .find(|(_, name)| *name == text)
            .map(|(kind, _)| *kind)
    }

    pub fn name(&self) -> &'static str {
        KINDS[*self as usize].1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Precision {
    Definition,
    LocationOnly,
}

/// One symbol of one file. `range` covers the whole definition only when `precision` is `Definition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    /// The ancestors' names, then the own name, as the server spells them.
    pub path: Vec<String>,
    pub kind: SymbolKind,
    pub detail: Option<String>,
    pub range: Range<usize>,
    pub selection: Range<usize>,
    pub precision: Precision,
}

impl Symbol {
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    /// The number of ancestors.
    pub fn depth(&self) -> usize {
        self.path.len().saturating_sub(1)
    }

    /// A Rust impl block, which bears the names of others.
    pub fn is_impl_block(&self) -> bool {
        impl_header(self.name()).is_some()
    }

    /// An impl block for a trait, `impl Trait for Type`.
    pub fn is_trait_impl(&self) -> bool {
        impl_header(self.name()).is_some_and(|header| split_at_word(header, "for").is_some())
    }

    /// Whether it belongs to a function or a value of the file, whose symbols are `among`, and not only to types and modules.
    ///
    /// The path tells, not the place: a constructor's parameter may be a field of the class. An arrow function has the
    /// kind of the constant that holds it, and the script of a Svelte component is a field to its server.
    pub fn is_inside_code(&self, among: &[Symbol]) -> bool {
        const CODE: [SymbolKind; 7] = [
            SymbolKind::Function,
            SymbolKind::Method,
            SymbolKind::Constructor,
            SymbolKind::Constant,
            SymbolKind::Variable,
            SymbolKind::Property,
            SymbolKind::Field,
        ];
        among.iter().any(|one| {
            let above = one.path.len() < self.path.len() && self.path.starts_with(&one.path);
            let around = one.range.start <= self.range.start && self.range.end <= one.range.end;
            above && around && CODE.contains(&one.kind) && one.path != ["script"]
        })
    }

    /// The path joined with `/`.
    pub fn qualified(&self) -> String {
        self.path.join("/")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SymbolError {
    Malformed { json_path: String },
    InvalidRange { name: String },
    OutsideFile { name: String },
}

/// Normalises a `textDocument/documentSymbol` result: hierarchical `DocumentSymbol[]` or flat `SymbolInformation[]`;
/// null means none.
///
/// They come in source order, which servers do not promise. Those of one place, such as what one macro call makes, are
/// ordered by path and kind, so that no answer depends on the order the server happened to give.
pub fn from_document_symbols(
    result: &Value,
    file_uri: &str,
    snapshot: &Snapshot,
    encoding: PositionEncoding,
) -> Result<Vec<Symbol>, SymbolError> {
    let source = Source { snapshot, encoding };
    let items = items(result, "$")?;
    let mut symbols = Vec::new();
    let Some(first) = items.first() else {
        return Ok(symbols);
    };
    let flat = is_flat(first, "$[0]")?;
    if flat {
        for (index, item) in items.iter().enumerate() {
            symbols.push(source.flat(item, &format!("$[{index}]"), file_uri)?);
        }
    } else {
        source.nested(items, "$", &[], &mut symbols)?;
    }
    // The path of a parent is less than that of its child, which may have the same range.
    let place = |symbol: &Symbol| (symbol.range.start, Reverse(symbol.range.end));
    symbols.sort_by(|left, right| {
        place(left)
            .cmp(&place(right))
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.kind.name().cmp(right.kind.name()))
    });
    Ok(symbols)
}

struct Source<'a> {
    snapshot: &'a Snapshot,
    encoding: PositionEncoding,
}

impl Source<'_> {
    fn nested(
        &self,
        items: &[Value],
        list_at: &str,
        ancestors: &[String],
        symbols: &mut Vec<Symbol>,
    ) -> Result<(), SymbolError> {
        for (index, item) in items.iter().enumerate() {
            let at = format!("{list_at}[{index}]");
            let flat = is_flat(item, &at)?;
            if flat {
                return Err(malformed(&at));
            }
            let name = string(item, &at, "name")?;
            let ranges = self.ranges(name, item, &at);
            let made_up = name.starts_with("$$") || name == "<unknown>";
            if made_up && matches!(ranges, Err(SymbolError::InvalidRange { .. })) {
                // The Svelte server makes such names up, `$$ComponentProps` and `<unknown>` for an `{@attach}`, and places
                // them outside of the file.
                continue;
            }
            let (range, selection) = ranges?;
            let selection = if selection == range {
                // The Svelte server gives the whole definition as the place of its name.
                name_in(self.snapshot.text(), &range, name).unwrap_or(selection)
            } else {
                selection
            };
            let start = own_start(self.snapshot.text(), range.start, selection.start);
            let range = start..range.end;
            let mut path = ancestors.to_vec();
            path.push(name.to_owned());
            symbols.push(Symbol {
                path: path.clone(),
                kind: kind(item, &at)?,
                detail: optional_string(item, &at, "detail")?.map(str::to_owned),
                range,
                selection,
                precision: Precision::Definition,
            });
            if let Some(children) = item.get("children") {
                let at = format!("{at}.children");
                self.nested(self::items(children, &at)?, &at, &path, symbols)?;
            }
        }
        Ok(())
    }

    /// The definition and the place of its name.
    fn ranges(
        &self,
        name: &str,
        item: &Value,
        at: &str,
    ) -> Result<(Range<usize>, Range<usize>), SymbolError> {
        let range = self.bytes(name, lsp_range(item, at, "range")?)?;
        let selection = self.bytes(name, lsp_range(item, at, "selectionRange")?)?;
        if selection.start < range.start || selection.end > range.end {
            return Err(SymbolError::InvalidRange {
                name: name.to_owned(),
            });
        }
        Ok((range, selection))
    }

    fn flat(&self, item: &Value, at: &str, file_uri: &str) -> Result<Symbol, SymbolError> {
        let flat = is_flat(item, at)?;
        if !flat {
            return Err(malformed(at));
        }
        let name = string(item, at, "name")?;
        let kind = kind(item, at)?;
        let container = container(item, at)?;
        let (uri, range) = location(item, at)?;
        if uri != file_uri {
            return Err(SymbolError::OutsideFile {
                name: name.to_owned(),
            });
        }
        let range = range.ok_or_else(|| malformed(&format!("{at}.location.range")))?;
        let range = self.bytes(name, range)?;
        Ok(Symbol {
            path: container
                .into_iter()
                .chain([name])
                .map(str::to_owned)
                .collect(),
            kind,
            detail: None,
            range: range.clone(),
            selection: range,
            precision: Precision::LocationOnly,
        })
    }

    fn bytes(&self, name: &str, range: LspRange) -> Result<Range<usize>, SymbolError> {
        self.snapshot
            .byte_range(range, self.encoding)
            .ok_or_else(|| SymbolError::InvalidRange {
                name: name.to_owned(),
            })
    }
}

/// Where the word stands in the head of the definition, before any value, parameter or body. `None` when it stands there
/// twice, as in `get get()`: then nothing tells which one is the name.
fn name_in(text: &str, range: &Range<usize>, word: &str) -> Option<Range<usize>> {
    let inside = text.get(range.clone())?;
    let inside = inside.split(['=', '(', '{', ';', ':']).next()?;
    let is_word = |character: char| character.is_alphanumeric() || "_$".contains(character);
    let mut places = inside.match_indices(word).filter(|(at, _)| {
        let before = inside[..*at].chars().next_back();
        let after = inside[at + word.len()..].chars().next();
        !word.is_empty() && ![before, after].into_iter().flatten().any(is_word)
    });
    let (at, _) = places.next()?;
    let again = places.next();
    if again.is_some() {
        return None;
    }
    let start = range.start + at;
    Some(start..start + word.len())
}

/// Where the definition itself starts. rust-analyzer lets it start at a comment that ends the line of the code before
/// it, `// metres` in `a: u32, // metres`; replacing that would drop the comment and join the lines.
fn own_start(text: &str, start: usize, name: usize) -> usize {
    let before = text[..start].rsplit('\n').next().unwrap_or_default();
    let shares_line = !before.trim_start_matches('\u{feff}').trim().is_empty();
    let (line, below) = text[start..].split_once('\n').unwrap_or_default();
    let next = text.len() - below.trim_start().len();
    if shares_line && is_plain_comment(line.trim_end()) && next <= name {
        next
    } else {
        start
    }
}

/// Whether the text is comments and nothing else, and no documentation. To Rust `////`, `/***` and `/**/` are none.
fn is_plain_comment(text: &str) -> bool {
    let starts = |mark| text.starts_with(mark);
    if starts("//") {
        return starts("////") || !(starts("///") || starts("//!"));
    }
    let documents = starts("/*!") || starts("/**") && !starts("/***") && !starts("/**/");
    let block = text.strip_prefix("/*").filter(|_| !documents);
    block
        .and_then(|block| block.split_once("*/"))
        .is_some_and(|(inner, rest)| {
            let rest = rest.trim_start();
            !inner.contains("/*") && (rest.is_empty() || is_plain_comment(rest))
        })
}

/// A candidate from `workspace/symbol`: a hint where to look, never a checked definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceCandidate {
    pub name: String,
    pub container: Option<String>,
    pub kind: SymbolKind,
    pub uri: String,
    /// A `WorkspaceSymbol` may carry only a uri.
    pub range: Option<LspRange>,
    /// Of the range.
    pub encoding: PositionEncoding,
}

/// Reads a `workspace/symbol` result: `SymbolInformation[]` or `WorkspaceSymbol[]`; null means none.
pub fn from_workspace_symbols(
    result: &Value,
    encoding: PositionEncoding,
) -> Result<Vec<WorkspaceCandidate>, SymbolError> {
    let candidate = |(index, item): (usize, &Value)| {
        let at = format!("$[{index}]");
        let (uri, range) = location(item, &at)?;
        Ok(WorkspaceCandidate {
            name: string(item, &at, "name")?.to_owned(),
            container: container(item, &at)?.map(str::to_owned),
            kind: kind(item, &at)?,
            uri: uri.to_owned(),
            range,
            encoding,
        })
    };
    items(result, "$")?
        .iter()
        .enumerate()
        .map(candidate)
        .collect()
}

fn malformed(json_path: &str) -> SymbolError {
    SymbolError::Malformed {
        json_path: json_path.to_owned(),
    }
}

fn items<'a>(list: &'a Value, at: &str) -> Result<&'a [Value], SymbolError> {
    match list {
        Value::Null => Ok(&[]),
        Value::Array(items) => Ok(items),
        _ => Err(malformed(at)),
    }
}

/// Whether the item is a `SymbolInformation`. One that has the fields of both shapes is neither.
fn is_flat(item: &Value, at: &str) -> Result<bool, SymbolError> {
    let flat = item.get("location").is_some();
    let nested = ["range", "selectionRange", "children"]
        .iter()
        .any(|key| item.get(key).is_some());
    if !item.is_object() || (flat && nested) {
        return Err(malformed(at));
    }
    Ok(flat)
}

fn string<'a>(item: &'a Value, at: &str, key: &str) -> Result<&'a str, SymbolError> {
    item.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(&format!("{at}.{key}")))
}

/// Servers send an absent optional field as null too.
fn optional_string<'a>(
    item: &'a Value,
    at: &str,
    key: &str,
) -> Result<Option<&'a str>, SymbolError> {
    match item.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => string(item, at, key).map(Some),
    }
}

/// Servers send an empty container for a top-level symbol; as a path segment it could never be selected.
fn container<'a>(item: &'a Value, at: &str) -> Result<Option<&'a str>, SymbolError> {
    let name = optional_string(item, at, "containerName")?;
    Ok(name.filter(|name| !name.is_empty()))
}

fn kind(item: &Value, at: &str) -> Result<SymbolKind, SymbolError> {
    item.get("kind")
        .and_then(Value::as_u64)
        .and_then(SymbolKind::from_lsp)
        .ok_or_else(|| malformed(&format!("{at}.kind")))
}

fn location<'a>(item: &'a Value, at: &str) -> Result<(&'a str, Option<LspRange>), SymbolError> {
    let at = format!("{at}.location");
    let location = item.get("location").ok_or_else(|| malformed(&at))?;
    let uri = string(location, &at, "uri")?;
    let range = match location.get("range") {
        None | Some(Value::Null) => None,
        Some(_) => Some(lsp_range(location, &at, "range")?),
    };
    Ok((uri, range))
}

// By hand: serde's derived reader also takes a struct written as an array, which LSP does not allow.
fn lsp_range(item: &Value, at: &str, key: &str) -> Result<LspRange, SymbolError> {
    let number = |end: &str, field: &str| {
        item.get(key)
            .and_then(|range| range.get(end)?.get(field)?.as_u64())
            .and_then(|number| u32::try_from(number).ok())
            .ok_or_else(|| malformed(&format!("{at}.{key}.{end}.{field}")))
    };
    let position = |end: &str| {
        Ok(Position {
            line: number(end, "line")?,
            character: number(end, "character")?,
        })
    };
    Ok(LspRange {
        start: position("start")?,
        end: position("end")?,
    })
}

/// `create`, `UserService/create`, or `/create` anchored at the file's top level. `UserService::create` and
/// `UserService.create` are the same path. `create(` is not the field of that name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    anchored: bool,
    called: bool,
    segments: Vec<String>,
}

/// The selector is empty, has an empty segment, or ends with `/`.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidSelector;

impl Selector {
    pub fn parse(text: &str) -> Result<Self, InvalidSelector> {
        // Not of `impl Marker for ()`.
        let is_name = |name: &&str| {
            let last = name.rsplit('/').next().unwrap_or_default();
            !last.is_empty() && !last.contains(char::is_whitespace)
        };
        let call = text.strip_suffix("()").or(text.strip_suffix('('));
        let call = call.filter(is_name);
        let (text, called) = (call.unwrap_or(text), call.is_some());
        let relative = text.strip_prefix('/');
        let segments: Vec<String> = relative
            .unwrap_or(text)
            .split('/')
            .flat_map(parts)
            .map(str::to_owned)
            .collect();
        if segments.iter().any(String::is_empty) {
            return Err(InvalidSelector);
        }
        Ok(Self {
            anchored: relative.is_some(),
            called,
            segments,
        })
    }

    /// The last segment.
    pub fn name(&self) -> &str {
        self.segments.last().map_or("", String::as_str)
    }

    /// What the symbol stands in, such as its type, from the inside out.
    pub fn containers(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().rev().skip(1).map(String::as_str)
    }

    /// The same place with another name in it.
    pub fn with_name(&self, name: &str) -> Self {
        let mut other = self.clone();
        other.segments.pop();
        other.segments.push(name.to_owned());
        other
    }

    /// What it names in the file of this module: the rest behind each beginning that is a path to it, from the top level.
    pub fn within(&self, module: &Module) -> Vec<Self> {
        let starts = 1..self.segments.len();
        let starts = starts.filter(|at| !self.anchored && module.is_at(&self.segments[..*at]));
        let rest = starts.map(|at| Self {
            anchored: true,
            segments: self.segments[at..].to_vec(),
            ..self.clone()
        });
        rest.collect()
    }

    /// `Type/method` of a longer path.
    pub fn in_any_module(&self) -> Option<Self> {
        let start = self.segments.len().checked_sub(2).filter(|at| *at > 0)?;
        Some(Self {
            anchored: false,
            segments: self.segments[start..].to_vec(),
            ..self.clone()
        })
    }

    /// Whether it is more than a name.
    pub fn is_path(&self) -> bool {
        self.anchored || self.has_container()
    }

    /// Whether it is the whole path from the top level of a file.
    pub fn is_anchored(&self) -> bool {
        self.anchored
    }

    /// Whether it says what the symbol stands in, such as its type.
    pub fn has_container(&self) -> bool {
        self.segments.len() > 1
    }

    /// An unanchored selector matches the end of the symbol's path, an anchored one the whole path. A segment matches
    /// an equal name; one before the last also matches a Rust impl block of the type it names. The last does not, or
    /// `Foo` would name both the type and every impl block of it. A match begins with a whole name of the path: `Inner`
    /// alone is not the namespace that TypeScript calls `Outer.Inner`.
    pub fn matches(&self, symbol: &Symbol) -> bool {
        let not_called = self.called && symbol.kind == SymbolKind::Field;
        !not_called && self.matches_path(&symbol.path)
    }

    /// The same for a symbol of which only the path is known.
    pub fn matches_path(&self, path: &[String]) -> bool {
        let own = path.last().map_or("", String::as_str);
        if last_part(own) != self.name() {
            return false;
        }
        let mut names: Vec<&str> = Vec::new();
        let mut skipped = path.len();
        for name in path.iter().rev() {
            if names.len() >= self.segments.len() {
                break;
            }
            names.splice(..0, parts(name));
            skipped -= 1;
        }
        names.len() == self.segments.len()
            && (skipped == 0 || !self.anchored)
            && self
                .segments
                .iter()
                .zip(&names)
                .rev()
                .skip(1)
                .all(|(segment, name)| segment == name || impl_target(name) == Some(segment))
    }
}

/// `Type` and `method` of `Type::method` and `Type.method`, and `Outer` and `Inner` of the name that TypeScript gives to
/// `namespace Outer.Inner`. Any other text is one part, such as the name of an impl block, whose `::` belongs to it.
fn parts(name: &str) -> Vec<&str> {
    let parts: Vec<&str> = name.split("::").flat_map(|part| part.split('.')).collect();
    if parts.len() > 1 && parts.iter().all(|part| is_name(part)) {
        parts
    } else {
        vec![name]
    }
}

/// The Svelte server ends an interface in the script of an instance before its last bracket, and an edit in its place
/// would leave that behind. `code` is the text without comments and strings.
pub fn end_with_their_bracket(code: &str, symbols: &mut [Symbol]) {
    for symbol in symbols {
        let (part, rest) = (&code[symbol.range.clone()], &code[symbol.range.end..]);
        let open = part.matches('{').count() == part.matches('}').count() + 1;
        let blanks = rest.len() - rest.trim_start().len();
        if open && rest[blanks..].starts_with('}') {
            symbol.range.end += blanks + 1;
        }
    }
}

/// What a selector calls the symbol of this name.
pub fn last_part(name: &str) -> &str {
    if name.contains(['.', ':']) {
        parts(name).pop().unwrap_or(name)
    } else {
        name
    }
}

/// An identifier of Rust or of a script, such as `r#type`, `$state` and `#private`.
fn is_name(text: &str) -> bool {
    is_identifier(&text.strip_prefix('#').unwrap_or(text).replace('$', "_"))
}

/// The type of a Rust impl block that implements no trait, by the block's name.
pub fn own_type(name: &str) -> Option<&str> {
    impl_target(name).filter(|_| impl_of_trait(name) == Some(false))
}

/// The implementing type's own name in a Rust impl block's name, `Foo` in `impl<T> fmt::Display for a::Foo<T>`. `None`
/// when the name is no impl block, or its target is no plain path (`&T`, `[T]`, `(A, B)`, `dyn X`).
pub fn impl_target(name: &str) -> Option<&str> {
    let block = impl_header(name)?.trim_start();
    let header = if block.starts_with('<') {
        after_generics(block)?
    } else {
        block
    };
    let header = split_at_word(header, "where").map_or(header, |(before, _)| before);
    let target = split_at_word(header, "for")
        .map_or(header, |(_, after)| after)
        .trim();
    let path = match target.find('<') {
        Some(open) => {
            let rest = after_generics(&target[open..])?;
            rest.is_empty().then_some(&target[..open])?
        }
        None => target,
    };
    let path = path.strip_prefix("::").unwrap_or(path);
    if !path.split("::").all(is_identifier) {
        return None;
    }
    path.rsplit("::").next()
}

/// Whether a Rust impl block, by its name, implements a trait; `None` when the name is no impl block.
pub fn impl_of_trait(name: &str) -> Option<bool> {
    let header = impl_header(name)?;
    let header = split_at_word(header, "where").map_or(header, |(before, _)| before);
    Some(split_at_word(header, "for").is_some())
}

/// What follows `impl` in the name of a Rust impl block; `None` for any other name.
fn impl_header(name: &str) -> Option<&str> {
    let block = name.strip_prefix("unsafe ").unwrap_or(name);
    let header = block.strip_prefix("impl")?;
    header.starts_with([' ', '<']).then_some(header)
}

fn is_identifier(text: &str) -> bool {
    let text = text.strip_prefix("r#").unwrap_or(text);
    text.starts_with(|first: char| first.is_alphabetic() || first == '_')
        && text
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_')
}

/// What follows the balanced `<…>` that `text` starts with.
fn after_generics(text: &str) -> Option<&str> {
    let (close, _) = outside_brackets(text).next()?;
    text.get(close + 1..)
}

/// Splits at the first `word` that stands between whitespace outside all brackets.
fn split_at_word<'a>(text: &'a str, word: &str) -> Option<(&'a str, &'a str)> {
    outside_brackets(text).find_map(|(at, _)| {
        let after = text[at..]
            .strip_prefix(char::is_whitespace)?
            .strip_prefix(word)?;
        after
            .starts_with(char::is_whitespace)
            .then_some((&text[..at], after))
    })
}

/// The characters outside all brackets, together with each bracket that closes an outermost pair.
fn outside_brackets(text: &str) -> impl Iterator<Item = (usize, char)> {
    let mut depth = 0_i32;
    let mut previous = ' ';
    text.char_indices().filter(move |(_, character)| {
        match character {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' if previous == '-' => {}
            '>' | ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        previous = *character;
        depth == 0
    })
}

pub enum Resolution<'a> {
    One(&'a Symbol),
    None,
    /// In source order.
    Ambiguous(Vec<&'a Symbol>),
}

/// What any of the selectors matches. More than one match is always `Ambiguous`: no exact path, kind or first match is
/// preferred.
pub fn resolve<'a>(
    symbols: &'a [Symbol],
    selectors: &[Selector],
    kind: Option<SymbolKind>,
) -> Resolution<'a> {
    let mut matches: Vec<&Symbol> = symbols
        .iter()
        .filter(|symbol| kind.is_none_or(|kind| symbol.kind == kind))
        .filter(|symbol| selectors.iter().any(|selector| selector.matches(symbol)))
        .collect();
    match matches[..] {
        [] => Resolution::None,
        [only] => Resolution::One(only),
        _ => {
            // Servers do not promise to list symbols in source order.
            matches.sort_by_key(|symbol| (symbol.range.start, Reverse(symbol.range.end)));
            Resolution::Ambiguous(matches)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MatchRank {
    Exact,
    Prefix,
    Substring,
}

/// Case-insensitive for ASCII. `None` when the name does not match.
pub fn rank(name: &str, pattern: &str) -> Option<MatchRank> {
    let (name, pattern) = (name.as_bytes(), pattern.as_bytes());
    if name.eq_ignore_ascii_case(pattern) {
        return Some(MatchRank::Exact);
    }
    let prefix = name.get(..pattern.len())?;
    // Also takes the empty pattern, which `windows` below would panic on.
    if prefix.eq_ignore_ascii_case(pattern) {
        return Some(MatchRank::Prefix);
    }
    name.windows(pattern.len())
        .any(|window| window.eq_ignore_ascii_case(pattern))
        .then_some(MatchRank::Substring)
}

/// Names one definition in one state of one file. Not a permission and not a lasting id: any change of the file's bytes
/// invalidates it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceLocator {
    pub workspace: String,
    /// Workspace-relative, `/` separated.
    pub file: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub digest: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LocatorMismatch {
    Digest,
    Range,
    NotADefinition,
}

impl SourceLocator {
    /// `None` unless the symbol's precision is `Definition`.
    pub fn new(workspace: &str, file: &str, symbol: &Symbol, snapshot: &Snapshot) -> Option<Self> {
        (symbol.precision == Precision::Definition).then(|| Self {
            workspace: workspace.to_owned(),
            file: file.to_owned(),
            start_byte: symbol.range.start,
            end_byte: symbol.range.end,
            digest: snapshot.digest().to_owned(),
        })
    }

    /// The symbol this locator names, in the freshly read `snapshot` and freshly queried `symbols`.
    pub fn verify<'a>(
        &self,
        symbols: &'a [Symbol],
        snapshot: &Snapshot,
    ) -> Result<&'a Symbol, LocatorMismatch> {
        if self.digest != snapshot.digest() {
            return Err(LocatorMismatch::Digest);
        }
        let range = self.start_byte..self.end_byte;
        let mut matches = symbols.iter().filter(|symbol| symbol.range == range);
        let (first, second) = (matches.next(), matches.next());
        let (Some(symbol), None) = (first, second) else {
            return Err(LocatorMismatch::Range);
        };
        match symbol.precision {
            Precision::Definition => Ok(symbol),
            Precision::LocationOnly => Err(LocatorMismatch::NotADefinition),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::text::PositionEncoding::Utf8;

    const URI: &str = "file:///w/src/lib.rs";

    const NOTHING: [usize; 0] = [];

    /// A range on line 0.
    fn span(start: u32, end: u32) -> Value {
        json!({"start": {"line": 0, "character": start}, "end": {"line": 0, "character": end}})
    }

    fn snapshot() -> Snapshot {
        Snapshot::from_text("x".repeat(100))
    }

    fn read(result: &Value) -> Result<Vec<Symbol>, SymbolError> {
        from_document_symbols(result, URI, &snapshot(), PositionEncoding::Utf16)
    }

    fn symbol(path: &[&str], start: usize) -> Symbol {
        Symbol {
            path: path.iter().map(|name| (*name).to_owned()).collect(),
            kind: SymbolKind::Method,
            detail: None,
            range: start..start + 5,
            selection: start..start + 1,
            precision: Precision::Definition,
        }
    }

    /// The start bytes of everything the selector resolves to.
    fn starts(symbols: &[Symbol], selector: &str, kind: Option<SymbolKind>) -> Vec<usize> {
        match resolve(symbols, &[Selector::parse(selector).unwrap()], kind) {
            Resolution::None => vec![],
            Resolution::One(only) => vec![only.range.start],
            Resolution::Ambiguous(all) => {
                assert!(all.len() > 1);
                all.iter().map(|symbol| symbol.range.start).collect()
            }
        }
    }

    #[test]
    fn kind_names_are_the_serde_names_in_lsp_order() {
        for (index, (kind, name)) in KINDS.iter().enumerate() {
            assert_eq!(*kind as usize, index);
            assert_eq!(kind.name(), *name);
            assert_eq!(serde_json::to_value(kind).unwrap(), json!(name));
            assert_eq!(SymbolKind::parse(name), Some(*kind));
        }
        // Numbers from the LSP specification.
        assert_eq!(SymbolKind::from_lsp(1), Some(SymbolKind::File));
        assert_eq!(SymbolKind::from_lsp(12), Some(SymbolKind::Function));
        assert_eq!(SymbolKind::from_lsp(23), Some(SymbolKind::Struct));
        assert_eq!(SymbolKind::from_lsp(26), Some(SymbolKind::TypeParameter));
        assert_eq!(SymbolKind::from_lsp(0), None);
    }

    #[test]
    fn nested_symbols_come_in_pre_order_with_their_ancestors() {
        let symbols = read(&json!([
            {"name": "A", "kind": 23, "range": span(0, 50), "selectionRange": span(2, 3), "children": [
                {"name": "b", "kind": 6, "detail": "fn()", "range": span(10, 20), "selectionRange": span(11, 12)},
            ]},
            {"name": "c", "kind": 12, "range": span(60, 70), "selectionRange": span(60, 70), "children": null},
        ]))
        .unwrap();
        let paths: Vec<String> = symbols.iter().map(Symbol::qualified).collect();
        assert_eq!(paths, ["A", "A/b", "c"]);
        assert_eq!(symbols[1].range, 10..20);
        assert_eq!(symbols[1].selection, 11..12);
        assert_eq!(symbols[1].detail.as_deref(), Some("fn()"));
        assert_eq!(symbols[1].precision, Precision::Definition);
        assert_eq!((symbols[1].name(), symbols[1].depth()), ("b", 1));
    }

    #[test]
    fn a_name_is_looked_for_where_the_server_gives_only_the_definition() {
        // `[` is where the name is to be found.
        for marked in [
            "function [f(of) {}",
            "$f, [f = 2",
            "// я\nlet [f = f;",
            "[f: f",
            "[f",
        ] {
            let at = marked.find('[').unwrap();
            let text = marked.replace('[', "");
            assert_eq!(
                name_in(&text, &(0..text.len()), "f"),
                Some(at..at + 1),
                "{marked}"
            );
        }
        assert_eq!(name_in("f of", &(1..4), "f"), None);
        for text in ["of", "f f()", "// f\nlet f", "{ f: f }", "a = f"] {
            assert_eq!(name_in(text, &(0..text.len()), "f"), None, "{text}");
        }
        assert_eq!(name_in("f", &(0..1), ""), None);
    }

    #[test]
    fn a_made_up_symbol_outside_of_the_file_is_left_out() {
        let outside = |name| {
            read(&json!([
                {"name": name, "kind": 5, "range": span(0, 9000), "selectionRange": span(0, 9000)},
                {"name": "c", "kind": 12, "range": span(60, 70), "selectionRange": span(61, 62)},
            ]))
        };
        for name in ["$$ComponentProps", "<unknown>"] {
            let symbols = outside(name).unwrap();
            assert_eq!(symbols.len(), 1);
            assert_eq!(symbols[0].name(), "c");
        }
        assert!(matches!(
            outside("Props"),
            Err(SymbolError::InvalidRange { .. })
        ));
    }

    #[test]
    fn a_definition_does_not_start_at_the_comment_of_the_line_before() {
        // `[` is where the server's range starts, `^` where it has to start; without `^` it stays. The name is `b`.
        let table = [
            ("a, [// m\n    ^b: u32", "a field"),
            ("a, [// m\r\n    ^b: u32", "CRLF"),
            (
                "a, [/* m */ \n\n  ^b: u32",
                "a block comment and an empty line",
            ),
            (
                "a, [// m\n    ^// own\n    b: u32",
                "comments on their own lines stay",
            ),
            (
                "a, [// m\n    ^/// doc\n    b: u32",
                "so does the documentation",
            ),
            ("{ [// m\n    ^b: u32", "after an opening brace"),
            ("a, [/* m */ /* n */ // o\n^b: u32", "several comments"),
            ("a, [//// m\n^b: u32", "four slashes document nothing"),
            ("a, [/*** m ***/\n^b: u32", "nor do three stars"),
            ("a, [/**/\n^b: u32", "nor does an empty block"),
            (
                "a, [/* m */ /// doc\nb: u32",
                "documentation after a comment",
            ),
            ("[// own\nb: u32", "nothing stands before it"),
            ("    [// own\n    b: u32", "only the indentation does"),
            ("\u{feff}[// own\nb: u32", "only the BOM does"),
            ("a, [/// doc\nb: u32", "documentation"),
            ("a, [//! doc\nb: u32", "inner documentation"),
            ("a, [/** doc */\nb: u32", "a block of documentation"),
            ("a, [/*! doc */\nb: u32", "an inner block of documentation"),
            ("a, [/* m */ b: u32", "the name is on the same line"),
            (
                "a, [/* m */ #[c]\nb: u32",
                "more than the comment on that line",
            ),
            ("a, [/* m\n */ b: u32", "a comment of two lines"),
            ("a, [/*\n*/ b: u32", "a comment that only opens"),
            (
                "a, [/* /* m */\n*/ b: u32",
                "a nested comment that stays open",
            ),
            ("a, [#[c] // m\nb: u32", "no comment at the start"),
            ("a, [b: u32 // m\n", "no comment before the name"),
            ("a, [// b\n", "the name in the comment itself"),
        ];
        for (marked, case) in table {
            let given = marked.find('[').unwrap();
            let unmarked = marked.replacen('[', "", 1);
            let expected = unmarked.find('^').unwrap_or(given);
            let text = unmarked.replace('^', "");
            let name = text.find('b').unwrap();
            let snapshot = Snapshot::from_text(text.clone());
            let at = |byte| json!(snapshot.position(byte, PositionEncoding::Utf16).unwrap());
            let end = at(text.trim_end().len());
            let symbols = json!([{
                "name": "b",
                "kind": 8,
                "range": {"start": at(given), "end": end},
                "selectionRange": {"start": at(name), "end": at(name + 1)},
            }]);
            let symbols =
                from_document_symbols(&symbols, URI, &snapshot, PositionEncoding::Utf16).unwrap();
            assert_eq!(symbols[0].range, expected..text.trim_end().len(), "{case}");
        }
    }

    #[test]
    fn flat_symbols_are_locations_only() {
        let location = json!({"uri": URI, "range": span(4, 9)});
        let symbols = read(&json!([
            {"name": "b", "kind": 6, "containerName": "A", "location": location},
            {"name": "c", "kind": 12, "containerName": "", "location": location},
        ]))
        .unwrap();
        assert_eq!(symbols[0].path, ["A", "b"]);
        assert_eq!(symbols[1].path, ["c"]);
        assert_eq!(
            (symbols[0].range.clone(), symbols[0].selection.clone()),
            (4..9, 4..9)
        );
        assert_eq!(symbols[0].precision, Precision::LocationOnly);
    }

    #[test]
    fn null_means_no_symbols_and_an_object_is_refused() {
        assert_eq!(read(&Value::Null), Ok(vec![]));
        assert_eq!(read(&json!({})), Err(malformed("$")));
    }

    #[test]
    fn a_range_that_cannot_be_trusted_is_refused() {
        let with = |range: Value, selection: Value| {
            read(&json!([{"name": "f", "kind": 12, "range": range, "selectionRange": selection}]))
        };
        let refused = || {
            Err(SymbolError::InvalidRange {
                name: "f".to_owned(),
            })
        };
        assert!(with(span(10, 20), span(10, 20)).is_ok());
        assert_eq!(with(span(10, 20), span(9, 12)), refused());
        assert_eq!(with(span(10, 20), span(19, 21)), refused());
        assert_eq!(with(span(10, 101), span(10, 12)), refused());
    }

    #[test]
    fn a_symbol_of_another_file_is_refused() {
        let location = json!({"uri": "file:///w/src/other.rs", "range": span(0, 1)});
        assert_eq!(
            read(&json!([{"name": "f", "kind": 12, "location": location}])),
            Err(SymbolError::OutsideFile {
                name: "f".to_owned()
            })
        );
    }

    #[test]
    fn an_unreadable_symbol_refuses_the_whole_answer() {
        let good =
            json!({"name": "f", "kind": 12, "range": span(0, 9), "selectionRange": span(0, 1)});
        let flat = json!({"name": "f", "kind": 12, "location": {"uri": URI, "range": span(0, 9)}});
        let broken = |key: &str, value: Value| {
            let mut item = good.clone();
            item[key] = value;
            read(&json!([good, item]))
        };
        assert_eq!(broken("kind", json!(27)), Err(malformed("$[1].kind")));
        assert_eq!(broken("name", json!(1)), Err(malformed("$[1].name")));
        assert_eq!(broken("detail", json!(1)), Err(malformed("$[1].detail")));
        assert_eq!(
            broken("range", json!([[0, 0], [0, 9]])),
            Err(malformed("$[1].range.start.line"))
        );
        assert_eq!(
            broken("children", json!([flat])),
            Err(malformed("$[1].children[0]"))
        );
        assert_eq!(read(&json!([good, flat])), Err(malformed("$[1]")));
        assert_eq!(read(&json!([flat, good])), Err(malformed("$[1]")));
        let uri_only = json!({"name": "f", "kind": 12, "location": {"uri": URI}});
        assert_eq!(
            read(&json!([uri_only])),
            Err(malformed("$[0].location.range"))
        );
    }

    #[test]
    fn a_workspace_symbol_may_have_no_range_but_not_a_broken_one() {
        let candidates = from_workspace_symbols(
            &json!([
                {"name": "f", "kind": 12, "containerName": "m", "location": {"uri": URI}},
                {"name": "g", "kind": 12, "location": {"uri": URI, "range": span(1, 2)}},
            ]),
            Utf8,
        )
        .unwrap();
        assert_eq!(candidates[0].range, None);
        assert_eq!(candidates[0].container.as_deref(), Some("m"));
        assert_eq!(
            candidates[1].range.map(|range| range.end.character),
            Some(2)
        );
        assert_eq!(
            from_workspace_symbols(
                &json!([{"name": "f", "kind": 12, "location": {"uri": URI, "range": {}}}]),
                Utf8
            ),
            Err(malformed("$[0].location.range.start.line"))
        );
    }

    #[test]
    fn selectors_with_an_empty_segment_are_refused() {
        for text in ["", "/", "//a", "a/", "a//b"] {
            assert_eq!(Selector::parse(text), Err(InvalidSelector), "{text:?}");
        }
        assert_eq!(Selector::parse("/A/b").unwrap().name(), "b");
    }

    #[test]
    fn the_notation_of_a_language_is_a_path_only_between_plain_names() {
        for (text, path) in [
            ("Module::parent", "Module/parent"),
            ("Store.refresh", "Store/refresh"),
            ("/a::B.c", "/a/B/c"),
            ("Outer.Inner/made", "Outer/Inner/made"),
            ("Module::r#type", "Module/r#type"),
            ("Store.#left", "Store/#left"),
            ("Store.$state", "Store/$state"),
        ] {
            assert_eq!(Selector::parse(text), Selector::parse(path), "{text:?}");
        }
        for text in [
            "A::",
            "::A",
            "a..b",
            "v1.2",
            "impl fmt::Display for a::Foo",
            "impl a::Foo",
            "\"x.y\"",
        ] {
            let selector = Selector::parse(text).unwrap();
            assert_eq!((selector.name(), selector.is_path()), (text, false));
        }
    }

    #[test]
    fn a_namespace_in_another_one_has_two_names_in_one() {
        let symbols = [
            symbol(&["Outer.Inner"], 0),
            symbol(&["Outer.Inner", "made"], 10),
            symbol(&["Other", "Inner"], 20),
        ];
        for name in ["Outer.Inner", "Outer/Inner", "/Outer.Inner"] {
            assert_eq!(starts(&symbols, name, None), [0], "{name}");
        }
        for name in [
            "Outer.Inner/made",
            "Outer.Inner.made",
            "/Outer/Inner/made",
            "made",
        ] {
            assert_eq!(starts(&symbols, name, None), [10], "{name}");
        }
        assert_eq!(starts(&symbols, "Inner", None), [20]);
        assert_eq!(starts(&symbols, "Inner/made", None), NOTHING);

        // One name for two symbols takes neither.
        let merged = [symbol(&["Outer.Inner"], 0), symbol(&["Outer", "Inner"], 30)];
        assert_eq!(starts(&merged, "Outer.Inner", None), [0, 30]);
    }

    #[test]
    fn one_method_name_in_two_impls_needs_its_type() {
        // Listed out of source order, as a server may.
        let symbols = [
            symbol(&["impl OrderService", "create"], 40),
            symbol(&["impl UserService", "create"], 10),
        ];
        assert_eq!(starts(&symbols, "create", None), [10, 40]);
        assert_eq!(starts(&symbols, "UserService/create", None), [10]);
        assert_eq!(starts(&symbols, "Service/create", None), NOTHING);
    }

    #[test]
    fn a_parenthesis_at_the_end_is_of_a_call_and_not_of_a_type() {
        for (text, called, name) in [
            ("One/take(", true, "take"),
            ("One::take()", true, "take"),
            ("impl Marker for ()", false, "impl Marker for ()"),
            ("impl Marker for fn()", false, "impl Marker for fn()"),
        ] {
            let selector = Selector::parse(text).unwrap();
            assert_eq!((selector.called, selector.name()), (called, name));
        }
    }

    #[test]
    fn an_anchored_selector_matches_the_whole_path_only() {
        let symbols = [symbol(&["m", "create"], 10)];
        assert_eq!(starts(&symbols, "/create", None), NOTHING);
        assert_eq!(starts(&symbols, "/m/create", None), [10]);
        assert_eq!(starts(&symbols, "/x/m/create", None), NOTHING);
        // An exact path is not preferred over a longer one.
        let both = [symbol(&["create"], 0), symbol(&["m", "create"], 10)];
        assert_eq!(starts(&both, "create", None), [0, 10]);
        assert_eq!(starts(&both, "/create", None), [0]);
    }

    #[test]
    fn inherent_and_trait_impls_of_one_type_stay_ambiguous() {
        let symbols = [
            symbol(&["impl Foo", "create"], 10),
            symbol(&["impl Make for Foo", "create"], 40),
        ];
        assert_eq!(starts(&symbols, "Foo/create", None), [10, 40]);
        assert_eq!(starts(&symbols, "impl Foo/create", None), [10]);
        assert_eq!(starts(&symbols, "impl Make for Foo/create", None), [40]);
    }

    #[test]
    fn a_type_name_selects_the_type_and_not_its_impl_blocks() {
        let symbols = [symbol(&["Foo"], 0), symbol(&["impl Foo"], 10)];
        assert_eq!(starts(&symbols, "Foo", None), [0]);
        assert_eq!(starts(&symbols, "impl Foo", None), [10]);
    }

    #[test]
    fn a_kind_filters_before_matches_are_counted() {
        let mut symbols = [symbol(&["Foo"], 0), symbol(&["Foo"], 10)];
        symbols[0].kind = SymbolKind::Struct;
        assert_eq!(starts(&symbols, "Foo", None), [0, 10]);
        assert_eq!(starts(&symbols, "Foo", Some(SymbolKind::Struct)), [0]);
        assert_eq!(starts(&symbols, "Foo", Some(SymbolKind::Enum)), NOTHING);
    }

    #[test]
    fn impl_blocks_name_their_implementing_type() {
        let table = [
            ("impl Foo", Some("Foo")),
            ("impl<T> Foo<T>", Some("Foo")),
            ("impl fmt::Display for Foo<T>", Some("Foo")),
            (
                "impl<'a, T: Into<Vec<u8>>> Trait<T> for a::Foo<'a>",
                Some("Foo"),
            ),
            ("unsafe impl Send for Foo", Some("Foo")),
            ("impl<F: Fn() -> u8> Run for Foo<F>", Some("Foo")),
            ("impl Run<fn() -> u8> for Foo", Some("Foo")),
            ("impl<T> Foo<T> where T: Copy", Some("Foo")),
            (
                "impl<T> Run for Foo<T>\nwhere\n    T: for<'a> Fn(&'a u8) -> u8,",
                Some("Foo"),
            ),
            ("impl Foo<fn() -> u8>", Some("Foo")),
            ("impl From<Foo> for Bar", Some("Bar")),
            ("impl Run for ::a::r#type", Some("r#type")),
            ("impl Run for &T", None),
            ("impl Run for &Foo<T>", None),
            ("impl Run for [T]", None),
            ("impl<A, B> Run for (A, B)", None),
            ("impl Run for dyn X", None),
            ("impl Run for <T as X>::Foo", None),
            ("impl Run for a<T>::Foo", None),
            ("impl<T Foo", None),
            ("impl", None),
            ("implement", None),
            ("implFoo", None),
            ("Foo", None),
        ];
        for (name, target) in table {
            assert_eq!(impl_target(name), target, "{name}");
        }
        // Also one whose type has no plain name.
        for (name, block) in [
            ("impl Foo", true),
            ("impl<T> Foo<T>", true),
            ("unsafe impl Send for Foo", true),
            ("impl Run for [T]", true),
            ("impl", false),
            ("implement", false),
            ("Foo", false),
        ] {
            assert_eq!(symbol(&["m", name], 0).is_impl_block(), block, "{name}");
        }
        let reference = [symbol(&["impl Run for &Foo", "run"], 10)];
        assert_eq!(starts(&reference, "Foo/run", None), NOTHING);
        assert_eq!(starts(&reference, "impl Run for &Foo/run", None), [10]);
    }

    #[test]
    fn rank_orders_exact_before_prefix_before_substring() {
        assert_eq!(rank("Create", "cREATE"), Some(MatchRank::Exact));
        assert_eq!(rank("CreateUser", "create"), Some(MatchRank::Prefix));
        assert_eq!(rank("я_doCreate", "create"), Some(MatchRank::Substring));
        assert_eq!(rank("crate", "create"), None);
        assert_eq!(rank("удалить", "create"), None);
        assert_eq!(rank("a", ""), Some(MatchRank::Prefix));
        assert!(MatchRank::Exact < MatchRank::Prefix && MatchRank::Prefix < MatchRank::Substring);
    }

    #[test]
    fn a_locator_holds_only_for_the_same_bytes_and_one_definition() {
        let before = snapshot();
        let symbols = [symbol(&["a"], 0), symbol(&["b"], 10)];
        let locator = SourceLocator::new("/w", "src/lib.rs", &symbols[1], &before).unwrap();
        assert_eq!(locator.verify(&symbols, &before), Ok(&symbols[1]));

        let changed = Snapshot::from_text(format!("{}y", "x".repeat(99)));
        assert_eq!(
            locator.verify(&symbols, &changed),
            Err(LocatorMismatch::Digest)
        );

        let moved = [symbol(&["a"], 0), symbol(&["b"], 11)];
        assert_eq!(locator.verify(&moved, &before), Err(LocatorMismatch::Range));
        let doubled = [symbol(&["b"], 10), symbol(&["c"], 10)];
        assert_eq!(
            locator.verify(&doubled, &before),
            Err(LocatorMismatch::Range)
        );

        let mut location = symbol(&["b"], 10);
        location.precision = Precision::LocationOnly;
        assert_eq!(
            SourceLocator::new("/w", "src/lib.rs", &location, &before),
            None
        );
        assert_eq!(
            locator.verify(&[location], &before),
            Err(LocatorMismatch::NotADefinition)
        );
    }

    #[test]
    fn a_locator_with_an_unknown_field_is_refused() {
        let known = json!({"workspace": "/w", "file": "a.rs", "startByte": 1, "endByte": 2, "digest": "sha256:0"});
        assert!(serde_json::from_value::<SourceLocator>(known.clone()).is_ok());
        let mut unknown = known;
        unknown["generation"] = json!(1);
        assert!(serde_json::from_value::<SourceLocator>(unknown).is_err());
    }
}
