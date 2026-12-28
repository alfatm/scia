//! What the deletion of a definition in TypeScript, JavaScript or a Svelte component has to know beside the list of uses.
//!
//! The server knows every use that has a type. It does not know a value of type `any`, an object that has the shape of a
//! class without saying so, what a framework or the users of a package load by its name, or what a line does when the file
//! is loaded. The first two are shown to the caller; for the others the deletion is refused.

use std::collections::BTreeSet;
use std::ops::Range;

use crate::backend::Session;
use crate::definitions::{self, Definition, code_of};
use crate::importers;
use crate::mentions::{Mentions, is_word, words};
use crate::navigation::{Everywhere, Occurrence};
use crate::old_name::Renamed;
use crate::output::{Exit, Failure};
use crate::projects::{COMPONENTS, SCRIPTS, files_with_text, has_extension};
use crate::resolve::Target;
use crate::rust_text::group_end;
use crate::symbols::{Symbol, SymbolKind};
use crate::unresolved::Line;

/// What the language itself calls by its name.
const CALLED_BY_ITSELF: [&str; 10] = [
    "constructor",
    "handleEvent",
    "next",
    "return",
    "then",
    "throw",
    "toJSON",
    "toLocaleString",
    "toString",
    "valueOf",
];

/// Where a use may stand.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seen {
    InItsFile,
    /// Where the name is imported.
    Exported,
    /// Behind any value that has a member of this name.
    AsMember,
}

#[derive(Debug)]
pub struct Removable {
    /// With its comment and without the end of the line.
    pub range: Range<usize>,
    pub seen: Seen,
    /// It is exported, or its class is.
    pub exported: bool,
    /// Its file is no module without it.
    pub last: bool,
}

/// What is deleted for the target, or why something may use it that no list of references would show.
pub fn removable(target: &Target) -> Result<Removable, String> {
    let (file, text) = (&target.file.file, target.file.snapshot.text());
    let (name, whole) = (&target.symbol.selection, &target.symbol.range);
    let refused = |reason: &str| Err(reason.to_owned());
    let component = has_extension(file, &["svelte"]);
    if !component && !has_extension(file, &SCRIPTS) {
        return refused("only Rust, TypeScript, JavaScript and Svelte are supported");
    }
    if [".d.ts", ".d.mts", ".d.cts"]
        .iter()
        .any(|end| file.ends_with(end))
    {
        return refused("its file only declares what is defined elsewhere");
    }
    let code = code_of(file, text).unwrap_or_default();
    if !component && !is_module(file, &code) {
        return refused("its file is no module, so every script and page may use it");
    }

    let all = definitions::of(file, text);
    let Some(own) = all.iter().find(|one| one.name == *name) else {
        return refused(
            "only a function, class, type, enum or constant at the top level of a file, and a method of a class are deleted",
        );
    };
    let kinds = [
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Class,
        SymbolKind::Interface,
        SymbolKind::TypeParameter,
        SymbolKind::Enum,
        SymbolKind::Constant,
    ];
    if !kinds.contains(&own.kind) {
        let kind = own.kind.name();
        return Err(format!(
            "it is of the kind {kind}, and may matter without a use"
        ));
    }
    // Blanks and a comment may stand between it and the end of its line.
    let own_end = own.range.start + code[own.range.clone()].trim_end().len();
    if own.range == own.name || own_end > whole.end.max(name.end) {
        return refused("it is defined together with others in one statement");
    }
    if all.iter().filter(|one| one.path == own.path).count() > 1 {
        return refused(
            "it has several declarations, such as overloads or a type and a value of one name, and they belong together",
        );
    }
    let start = own.range.start.min(whole.start);
    let decorated = own.kind == SymbolKind::Class && code[start..whole.end].contains('@');
    if decorated || code[start..].starts_with('@') {
        return refused("a decorator may make something else use it");
    }
    if own.is_default() {
        return refused(
            "it is the default export, which each file imports under a name of its own",
        );
    }
    let computed = match own.kind {
        SymbolKind::Constant => value_runs(&code, text, own.name.end..whole.end),
        SymbolKind::Enum => code[own.name.end..whole.end].contains('('),
        SymbolKind::Class => runs_when_defined(own, &all, &code, text),
        _ => false,
    };
    if computed {
        return refused(
            "a part of it is computed when the file is loaded, and that may do something",
        );
    }

    let (seen, exported) = match own.path.len() {
        1 if own.reach() == 0 => (Seen::InItsFile, false),
        1 if component => {
            return refused("a component exports it, so whoever uses the component may use it");
        }
        1 => (Seen::Exported, true),
        _ => as_member(own, &all, &code, &target.file.symbols)?,
    };

    let end = whole.end.max(own_end);
    let after = &code[end..];
    let ended = after.trim_start_matches([' ', '\t']);
    let end = if ended.starts_with(';') {
        end + after.len() - ended.len() + 1
    } else {
        end
    };
    let closed = [
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Class,
        SymbolKind::Interface,
        SymbolKind::Enum,
        SymbolKind::Namespace,
    ];
    // Behind the bracket of such a definition a statement or a member ends.
    let above = code[..start].trim_end();
    let mut others = all.iter().filter(|one| closed.contains(&one.kind));
    let ended = above.ends_with('}') && others.any(|one| one.range.end == above.len());
    if !ended && joins(above, &code[end..]) {
        return refused(
            "without it the line below would go on with the statement above, which has no `;`",
        );
    }
    Ok(Removable {
        range: with_comment(text, start)..end,
        seen,
        exported,
        last: !component && !is_module(file, &[&code[..start], &code[end..]].concat()),
    })
}

/// Whether what it defines is its own, and not of every script of a page.
fn is_module(file: &str, code: &str) -> bool {
    let after =
        |word: &'static str| words(code, word).map(move |at| code[at + word.len()..].trim_start());
    has_extension(file, &["mts", "cts", "mjs", "cjs"])
        || after("import").any(|after| !after.starts_with(['(', '.']))
        || after("export").next().is_some()
        || after("exports").next().is_some()
        || after("require").any(|after| after.starts_with('('))
}

/// Whether a script goes on over the end of the line where nothing stands between the two any longer.
/// `above` ends with no blank.
fn joins(above: &str, below: &str) -> bool {
    let goes_on = ['(', '[', '/', '*', '+', '-', '`', '<'];
    !above.is_empty() && !above.ends_with([';', '{']) && below.trim_start().starts_with(goes_on)
}

/// Whether the class is exported, also apart from its definition.
fn is_exported(class: &Definition, code: &str) -> bool {
    let named = |list: &str| words(list, class.name()).next().is_some();
    let apart = |at: usize| {
        let after = code[at + "export".len()..].trim_start();
        let after = after.strip_prefix("type ").unwrap_or(after).trim_start();
        let list = if after.starts_with('{') {
            &after[..group_end(after)]
        } else if after.starts_with("default ") || after.starts_with('=') {
            after.lines().next().unwrap_or_default()
        } else {
            ""
        };
        named(list)
    };
    class.reach() > 0 || words(code, "export").any(apart) || words(code, "exports").next().is_some()
}

/// What the class is made from, if that is another class.
fn base(class: &Definition) -> Option<&str> {
    let (_, after) = class.head.split_once(class.name())?;
    // `<T extends string>` is none.
    let mut open = 0_usize;
    let mut last = ' ';
    let outside = |(at, character): (usize, char)| {
        match character {
            '<' => open += 1,
            '>' if last != '=' => open = open.saturating_sub(1),
            _ => {}
        }
        last = character;
        (open == 0).then_some(at)
    };
    let outside: Vec<usize> = after.char_indices().filter_map(outside).collect();
    let mut places = words(after, "extends");
    let at = places.find(|at| outside.contains(at))?;
    Some(&after[at + "extends".len()..])
}

fn as_member(
    own: &Definition,
    all: &[Definition],
    code: &str,
    symbols: &[Symbol],
) -> Result<(Seen, bool), String> {
    let (_, outside) = own.path.split_last().unwrap_or((&own.path[0], &[]));
    let class = all.iter().find(|one| {
        let around = one.range.start < own.range.start && own.range.end <= one.range.end;
        one.path == outside && around
    });
    let holder = outside.join("/");
    let class = class.filter(|one| one.kind == SymbolKind::Class && one.path.len() == 1);
    let Some(class) = class.filter(|_| own.kind == SymbolKind::Method) else {
        return Err(format!("{holder} needs it as its part"));
    };
    if CALLED_BY_ITSELF.contains(&own.name()) {
        return Err("the language itself calls it".to_owned());
    }
    if base(class).is_some() {
        return Err(format!("{holder} extends another class, which may call it"));
    }
    // The server has the decorators in the range of the class.
    let whole = symbols.iter().find(|symbol| symbol.selection == class.name);
    if whole.is_none_or(|whole| code[whole.range.start..].starts_with('@')) {
        return Err(format!(
            "a decorator of {holder} may make something else use it"
        ));
    }
    // What is only declared `private` can be reached with brackets.
    Ok(if own.name().starts_with('#') {
        (Seen::InItsFile, false)
    } else {
        (Seen::AsMember, is_exported(class, code))
    })
}

/// Whether the value behind the name of a constant or a field, all of it at `after_name`, may do something when it is
/// computed.
fn value_runs(code: &str, text: &str, after_name: Range<usize>) -> bool {
    let value = value_of(&code[after_name.clone()]);
    value.is_some_and(|at| {
        let value = after_name.start + at + 1..after_name.end;
        runs(&code[value.clone()], &text[value])
    })
}

/// Whether an expression calls, makes or changes something, outside of the functions in it, whose bodies only a call runs.
/// `text` is the same with its strings.
fn runs(code: &str, text: &str) -> bool {
    let mut at = 0;
    let mut chooses = false;
    while let Some(first) = code[at..].chars().next() {
        let (before, rest) = (code[..at].trim_end(), &code[at..]);
        // What stands behind a value calls it, and behind a mark it only groups.
        let ends_value =
            |text: &str| text.ends_with(|last| is_word(last) || "$)]}>\"'`".contains(last));
        let asserted = before.strip_suffix('!').is_some_and(ends_value);
        let behind_value = (ends_value(before) || asserted || before.ends_with("?."))
            && !ends_with_operator(before);
        match first {
            '(' => {
                let close = group_end(rest);
                let after = &rest[close..];
                // Of `a ? b() : …` the colon is no type.
                let chosen = chooses && after.trim_start().starts_with(':');
                let generator = before.strip_suffix('*').map(str::trim_end);
                let generator = generator.is_some_and(|before| before.ends_with("function"));
                let body = body_of(after, behind_value || generator).filter(|_| !chosen);
                if let Some(body) = body {
                    at += close + body;
                    continue;
                }
                let inside = at + 1..(at + close).saturating_sub(1).max(at + 1);
                if behind_value || runs(&code[inside.clone()], &text[inside]) {
                    return true;
                }
                at += close;
                continue;
            }
            '=' if rest.starts_with("=>") => {
                at += body_end(rest);
                continue;
            }
            '=' => {
                let compared = rest.trim_start_matches('=');
                let two = rest.len() - compared.len() > 1;
                if !two && !before.ends_with(['!', '<', '>']) {
                    return true;
                }
                at += rest.len() - compared.len();
                continue;
            }
            '`' => {
                let end = rest[1..].find('`').map_or(rest.len(), |end| end + 2);
                if behind_value || is_filled_by_running(&text[at..at + end]) {
                    return true;
                }
                at += end;
                continue;
            }
            _ if rest.starts_with("++") || rest.starts_with("--") => return true,
            _ if is_word(first) => {
                let end = rest.find(|other| !is_word(other)).unwrap_or(rest.len());
                if ["new", "await", "yield", "delete"].contains(&&rest[..end]) {
                    return true;
                }
                at += end;
                continue;
            }
            _ => {
                chooses |= first == '?' && !rest.starts_with("?.");
                at += first.len_utf8();
            }
        }
    }
    false
}

/// Whether the text ends with a word that takes the value or the type behind it.
fn ends_with_operator(before: &str) -> bool {
    let start = before.trim_end_matches(is_word);
    let operators = [
        "as",
        "in",
        "instanceof",
        "keyof",
        "satisfies",
        "typeof",
        "void",
    ];
    operators.contains(&&before[start.len()..]) && !start.ends_with(['.', '$'])
}

/// Whether what stands in the `${…}` of a template runs something.
fn is_filled_by_running(template: &str) -> bool {
    let mut rest = template;
    while let Some(at) = rest.find("${") {
        let filled = &rest[at + 1..];
        let code = code_of("a.ts", filled).unwrap_or_default();
        let end = group_end(&code);
        let inner = 1..end.saturating_sub(1).max(1);
        if runs(&code[inner.clone()], &filled[inner]) {
            return true;
        }
        rest = &filled[end..];
    }
    false
}

/// Where the body ends of the function whose parameters end before `after`; `None` when they are none. `named`: a word
/// stands before them, as in `function (…)` and in the short form `name(…) { … }`.
fn body_of(after: &str, named: bool) -> Option<usize> {
    let next = after.trim_start();
    let skipped = after.len() - next.len();
    if next.starts_with("=>") {
        return Some(skipped + body_end(next));
    }
    if named && next.starts_with('{') {
        return Some(skipped + group_end(next));
    }
    // The type that it returns stands between them.
    let mut at = skipped + usize::from(next.starts_with(':'));
    while at > skipped {
        let rest = &after[at..];
        let first = rest.chars().next()?;
        let typed = after[skipped + 1..at]
            .trim_end()
            .ends_with(|last| is_word(last) || ">]}\"'".contains(last));
        if rest.starts_with("=>") {
            return Some(at + body_end(rest));
        }
        if named && typed && first == '{' {
            return Some(at + group_end(rest));
        }
        at += match first {
            '(' | '[' | '{' => group_end(rest),
            ',' | ';' | '?' => return None,
            _ => first.len_utf8(),
        };
    }
    None
}

/// Where the body ends that begins behind the arrow at the start.
fn body_end(arrow: &str) -> usize {
    let body = arrow[2..].trim_start();
    let mut at = arrow.len() - body.len();
    if body.starts_with('{') {
        return at + group_end(body);
    }
    while let Some(first) = arrow[at..].chars().next() {
        at += match first {
            '(' | '[' | '{' => group_end(&arrow[at..]),
            ',' | ';' | ')' | ']' | '}' => break,
            _ => first.len_utf8(),
        };
    }
    at
}

/// Where its `=` stands.
fn value_of(after_name: &str) -> Option<usize> {
    let mut at = 0;
    while let Some(first) = after_name[at..].chars().next() {
        let rest = &after_name[at..];
        at += match first {
            '(' | '[' | '{' => group_end(rest),
            '=' if rest.starts_with("=>") => 2,
            '=' => return Some(at),
            _ => first.len_utf8(),
        };
    }
    None
}

fn runs_when_defined(class: &Definition, all: &[Definition], code: &str, text: &str) -> bool {
    let own = &code[class.range.clone()];
    let mut blocks = words(own, "static").map(|at| own[at + "static".len()..].trim_start());
    let mut fields = all.iter().filter(|one| {
        let within = one.path.len() == 2 && one.path[0] == class.name();
        let own = class.range.start < one.range.start && one.range.end <= class.range.end;
        within && own && one.kind == SymbolKind::Field && one.head.contains("static ")
    });
    base(class).is_some_and(|base| base.contains('('))
        || blocks.any(|after| after.starts_with('{'))
        || fields.any(|one| value_runs(code, text, one.name.end..one.range.end))
        || has_computed_name(own)
}

/// Whether the name of a member is computed by a call, `[name()]() {}`.
fn has_computed_name(class: &str) -> bool {
    let mut at = class.find('{').map_or(class.len(), |open| open + 1);
    while let Some(first) = class[at..].chars().next() {
        let rest = &class[at..];
        if first == '[' {
            let is_name = !class[..at]
                .trim_end()
                .ends_with(['=', ',', ':', '|', '&', '?', '>']);
            if is_name && rest[..group_end(rest)].contains('(') {
                return true;
            }
        }
        at += match first {
            '(' | '[' | '{' => group_end(rest),
            _ => first.len_utf8(),
        };
    }
    false
}

/// Where the comment begins that goes with a definition: its documentation, right above or with other comments between,
/// and the orders to a tool right above, which would hold for the next definition then.
fn with_comment(text: &str, start: usize) -> usize {
    let line_of = |at: usize| text[..at].rfind('\n').map_or(0, |end| end + 1);
    // Without the end of the line before.
    let above = |at: usize| {
        let above = text[..at].strip_suffix('\n')?;
        Some(above.strip_suffix('\r').unwrap_or(above))
    };
    let own_line = line_of(start);
    if !text[own_line..start]
        .trim_matches('\u{feff}')
        .trim()
        .is_empty()
    {
        return start;
    }
    let orders = [
        "-next-line",
        "@ts-ignore",
        "@ts-expect-error",
        "-ignore",
        "ignore next",
    ];
    let mut top = own_line;
    let mut ordered = start;
    let mut only_orders = true;
    while let Some(line) = above(top).map(|above| &above[line_of(above.len())..]) {
        let line = line.trim();
        let block = line.starts_with("/*") && !line.starts_with("/**");
        let one_line = line.find("*/").is_some_and(|end| end + 2 == line.len());
        if !(line.starts_with("//") || block && one_line) {
            break;
        }
        top = line_of(top - 1);
        only_orders &= orders.iter().any(|order| line.contains(order));
        if only_orders {
            ordered = top;
        }
    }
    let documented = above(top).and_then(documentation);
    documented.unwrap_or(ordered)
}

/// Where the documentation begins that the text ends with. Not one that is about the file, or that defines a type.
fn documentation(above: &str) -> Option<usize> {
    let body = above.strip_suffix("*/")?;
    let begin = body.rfind("*/").map_or(0, |end| end + 2);
    let alone = |at: &usize| {
        let line = body[..*at].rfind('\n').map_or(0, |end| end + 1);
        body[line..*at].trim_matches('\u{feff}').trim().is_empty()
    };
    let mut opened = body[begin..].match_indices("/*").map(|(at, _)| begin + at);
    let open = opened.find(alone)?;
    let comment = &body[open..];
    let others = [
        "@callback",
        "@file",
        "@import",
        "@license",
        "@module",
        "@namespace",
        "@overview",
        "@packageDocumentation",
        "@typedef",
    ];
    let own = comment.starts_with("/**") && !others.iter().any(|other| comment.contains(other));
    own.then(|| body[..open].rfind('\n').map_or(0, |end| end + 1))
}

/// Fails when the file is loaded from out of sight, and else gives the lines that take all of it at once.
/// When that is the last that it exports, all that import it.
pub fn taken_whole(
    session: &mut Session,
    target: &Target,
    last: bool,
) -> Result<Result<Vec<Line>, String>, Failure> {
    let file = &target.file.file;
    let importers = importers::of(session, file)?;
    Ok(match importers.unimported {
        None if last => Ok([importers.taking, importers.whole]
            .into_iter()
            .flatten()
            .collect()),
        None => Ok(importers.whole),
        Some(last) if last == *file => Err(format!(
            "apart from tests no import of {file} was found, so a framework, the users of a package or a program may load what it exports"
        )),
        Some(last) => Err(format!(
            "{last} gives on all that {file} exports, and apart from tests no import of that was found, so the users of a package may use it"
        )),
    })
}

/// The lines that may mean it, though the server knows of no use, the likeliest first.
pub fn mentions(
    session: &mut Session,
    target: &Target,
    removable: &Removable,
    place: &Occurrence,
    everywhere: &Everywhere,
    whole: &[Line],
) -> Result<Mentions, Failure> {
    let (file, name) = (&target.file.file, target.symbol.name());
    let mut mentions = Mentions::default();
    let source = target.file.snapshot.text();
    mentions.add(file, source, name, Some(&removable.range));
    match removable.seen {
        Seen::InItsFile => {}
        Seen::AsMember => {
            let files = files_with_text(session.root(), name, session.time_left())?;
            let is_code =
                |file: &String| has_extension(file, &SCRIPTS) || has_extension(file, &COMPONENTS);
            let (code, other): (Vec<String>, Vec<String>) = files.into_iter().partition(is_code);
            for other in code.iter().chain(&other).filter(|other| *other != file) {
                add_all(session, &mut mentions, other, name)?;
            }
        }
        Seen::Exported => {
            let unresolved = place.unresolved(session, everywhere)?;
            let elsewhere = unresolved.lines.iter().filter(|line| line.file != *file);
            for line in elsewhere.chain(whole) {
                mentions.add_line(&line.file, line.number as usize, &line.text);
            }
            for other in &everywhere.others {
                add_all(session, &mut mentions, other, name)?;
            }
            let told_files = [&everywhere.others[..], std::slice::from_ref(file)].concat();
            let left = Renamed {
                symbol: &target.symbol,
                file,
                uses: &everywhere.spots,
                encoding: everywhere.answer.result.evidence.position_encoding,
                touched: &BTreeSet::new(),
                told: &unresolved.lines,
                told_files: &told_files,
            };
            mentions.append(left.left_in_text(session, false)?);
            unresolved.warn_of_unasked(session);
            if mentions.total == 0 && unresolved.is_cut() {
                return Err(unsearched(
                    "the server was not asked about each place with the name",
                ));
            }
        }
    }
    if mentions.total == 0
        && let Some(reason) = &everywhere.unsearched
    {
        return Err(unsearched(reason));
    }
    Ok(mentions)
}

fn unsearched(reason: &str) -> Failure {
    let message =
        format!("{reason}; after you have looked with `rg -w`, --mentions-checked goes on");
    Failure::new("search_incomplete", Exit::Unavailable, message)
}

fn add_all(
    session: &Session,
    mentions: &mut Mentions,
    file: &str,
    name: &str,
) -> Result<(), Failure> {
    if !session.has_time() {
        return Err(unsearched("the time ran out"));
    }
    let bytes = std::fs::read(session.root().join(file));
    let bytes = bytes.map_err(|error| unsearched(&format!("{file}: {error}")))?;
    mentions.add(file, &String::from_utf8_lossy(&bytes), name, None);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_only_is_there_does_nothing_when_it_is_computed() {
        let file = "a.ts";
        let runs = |value: &str| {
            let text = format!("const a: (b: number) => void = {value}");
            let code = code_of(file, &text).unwrap();
            value_runs(&code, &text, "const a".len()..text.len())
        };
        for value in [
            "1 + 2",
            "\"f()\"",
            "`f()`",
            "b.c as const",
            "(1 + 2) * 3",
            "a === b ? c : d >= e",
            "(a) => f(a)",
            "async (a: B, c = g()): Promise<D> => { f(a) }",
            "a => f(a), 1",
            "[] as (string | null)[]",
            "null as (() => void) | null",
            "`${a}px ${{ b: `c${d}` }.b}`",
            "function* () { f() }",
            "function (a) { f(a) }",
            "function* named(): Iterable<{ a: 1 }> { f() }",
            "((a) => a) satisfies F",
            "{ a: () => f(), b(c) { f() }, async d(): Promise<{ e: 1 }> { f() }, get g() { return f() } }",
            "[(a) => (b) => f(a, b), { c: 1 }]",
        ] {
            assert!(!runs(value), "{value}");
        }
        for value in [
            "f()",
            "f<A>()",
            "a.b?.()",
            "new Map",
            "await a",
            "b = 1",
            "b.c += 1",
            "b++",
            "css`a`",
            "css<string>`a`",
            "css `a`",
            "`a${b()}`",
            "`a${b} ${`${c()}`}`",
            "a!(b)",
            "a.as(b)",
            "a ? b.c() : () => {}",
            "a ? b.c() : (d) => d",
            "a ? { b: 1, c } : d.e() ? f : (g) => {}",
            "(() => 1)()",
            "function () { return 1 }()",
            "function () { return 1 }() ?? {}",
            "{ a: () => 1, b: f() }",
            "{ [f()]: 1 }",
            "[(a) => a, f()]",
            "a ? (f()) : {}",
            "a ? (f()) : () => 1",
            "(b, f())",
        ] {
            assert!(runs(value), "{value}");
        }
    }

    #[test]
    fn a_class_may_do_something_where_it_is_defined() {
        let runs = |text: &str| {
            let code = code_of("a.ts", text).unwrap();
            let all = definitions::of("a.ts", text);
            runs_when_defined(&all[0], &all, &code, text)
        };
        for text in [
            "class A { a = f(); b() { f() } static c = 1; static d() { f() } static e = () => f() }",
            "class A<B extends C<(d: 1) => 2>> extends D { [e.f]() {} g = [h()]; i: J[] = [k()] }",
        ] {
            assert!(!runs(text), "{text}");
        }
        for text in [
            "class A { static b = f() }",
            "class A { static { f() } }",
            "class A extends f(B) {}",
            "class A { [f()]() {} }",
            "class A { b = 1; static [f()] = 1 }",
        ] {
            assert!(runs(text), "{text}");
        }
    }

    #[test]
    fn only_a_class_is_a_base() {
        let base_of = |text: &str| -> Option<String> {
            let all = definitions::of("a.ts", text);
            base(&all[0]).map(|base| base.trim().to_owned())
        };
        assert_eq!(
            base_of("class A<B extends string = () => 1> implements C {}"),
            None
        );
        let own = base_of("export class A<B extends string> extends C<B> {}");
        assert_eq!(own.as_deref(), Some("C<B>"));
    }

    #[test]
    fn a_class_is_exported_in_many_ways() {
        let exported = |rest: &str| {
            let text = format!("class A {{}}\n{rest}");
            let all = definitions::of("a.ts", &text);
            is_exported(&all[0], &code_of("a.ts", &text).unwrap())
        };
        for rest in [
            "export { B, A }",
            "export type { A as C }",
            "export default A;",
            "export = A",
            "module.exports = { A }",
        ] {
            assert!(exported(rest), "{rest}");
        }
        assert!(!exported("export { B };\nexport const c = new A();"));
    }

    #[test]
    fn a_script_of_a_page_is_no_module() {
        for text in [
            "import './a'",
            "export {}",
            "const a = require('b')",
            "module.exports = 1",
        ] {
            assert!(is_module("a.js", &code_of("a.js", text).unwrap()), "{text}");
        }
        for text in ["import('./a')", "import.meta", "f()"] {
            assert!(!is_module("a.js", text), "{text}");
        }
        assert!(is_module("a.mjs", ""));
    }

    #[test]
    fn two_statements_do_not_become_one() {
        for (above, below) in [
            ("a = 1", "\n[1].b()"),
            ("a = {}", "(b)"),
            ("a = b", "*c() {}"),
        ] {
            assert!(joins(above, below), "{above}{below}");
        }
        for (above, below) in [
            ("a;", "[1]"),
            ("", "(b)"),
            ("class {", "[a] = 1"),
            ("a", "b"),
            ("a", ""),
        ] {
            assert!(!joins(above, below), "{above}{below}");
        }
    }

    #[test]
    fn a_comment_goes_with_what_it_is_about() {
        for (above, own) in [
            ("a;\n", "/** Doc of `src/*.ts`. */\n"),
            (
                "a;\n",
                "/**\n * Doc.\n */\n// note\n// eslint-disable-next-line a\n",
            ),
            ("a;\r\n", "  /** Doc. */\r\n"),
            ("a;\n", "/* istanbul ignore next */\n"),
            ("/** One. */\n", "/** Two. */\n"),
            ("// About more.\n", "// @ts-ignore\n"),
            ("/** Doc. */\n\n", ""),
            ("// note\n", ""),
            ("/** @typedef {A} B */\n", ""),
            ("/** @file All. */\n", "// @ts-expect-error\n"),
            ("a; /** Of a. */\n", ""),
            ("/* plain */\n", ""),
            ("", ""),
        ] {
            let text = format!("{above}{own}f");
            let start = with_comment(&text, text.len() - 1);
            assert_eq!(&text[start..], format!("{own}f"), "{text}");
        }
    }
}
