//! The files that use what a preview changes: an error that the change makes may stand in them and not where the change is.
//!
//! Only for scripts and components. In Rust the compiler says it all at once, and better than rust-analyzer.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::backend::Session;
use crate::definitions::{self, Definition, code_of};
use crate::mentions::{is_word, words};
use crate::navigation::{Occurrence, PAGE};
use crate::output::Failure;
use crate::projects::{COMPONENTS, SCRIPTS, files_with_text, has_extension};
use crate::resolve::inside;
use crate::symbols::SymbolKind;
use crate::text::{LspRange, PositionEncoding, Snapshot};

/// Each costs a search in the whole project.
const MAX_DEFINITIONS: usize = 50;
/// The write waits for the search.
const LONGEST: Duration = Duration::from_secs(30);

#[derive(Debug, Default, PartialEq)]
pub struct Users {
    /// Without those that the preview changes. First those with a use that the server knows, then those that hold the name
    /// where it does not look.
    pub files: Vec<String>,
    /// There may be more.
    pub lacking: bool,
}

/// The files that use what the preview, as the backend shows it, changes for its users.
pub fn of_preview(session: &mut Session, preview: &Value) -> Users {
    let mut users = Users::default();
    // A rename changes nothing but the name, and that in every file that uses it.
    if preview["source"]["method"] == "textDocument/rename" {
        return users;
    }
    let started = Instant::now();
    let encoding = match preview["positionEncoding"].as_str() {
        Some("utf-8") => PositionEncoding::Utf8,
        _ => PositionEncoding::Utf16,
    };
    let mut written = BTreeSet::new();
    let mut changed = Vec::new();
    let (mut known, mut possible) = (BTreeSet::new(), BTreeSet::new());
    let documents = preview["edit"]["documentChanges"].as_array();
    for document in documents.into_iter().flatten() {
        let uri = document["textDocument"]["uri"].as_str().unwrap_or_default();
        let Some(file) = inside(session, uri) else {
            continue;
        };
        if has_extension(&file, &COMPONENTS) {
            let importing = importing(session, &file);
            users.lacking |= importing.as_ref().map_or(true, |found| found.lacking);
            known.extend(importing.map_or_else(|_| Vec::new(), |found| found.files));
        } else if has_extension(&file, &SCRIPTS) {
            let texts = both_texts(session, &file, &document["edits"], encoding);
            users.lacking |= texts.is_none();
            if let Some((was, now)) = texts {
                let (definitions, lacking) = seen_differently(&file, &was, &now);
                users.lacking |= lacking;
                changed.extend(definitions.into_iter().map(|one| (file.clone(), one)));
            }
        }
        written.insert(file);
    }
    users.lacking |= changed.len() > MAX_DEFINITIONS;
    // What was searched for is told of the apply's own files alone.
    let told = session.take_warnings();
    for (file, definition) in changed.into_iter().take(MAX_DEFINITIONS) {
        let time = session.has_time() && started.elapsed() < LONGEST;
        let found = time.then(|| using(session, &file, &definition));
        match found {
            Some(Ok(found)) => {
                known.extend(found.files);
                possible.extend(found.others);
                users.lacking |= found.lacking;
            }
            _ => users.lacking = true,
        }
    }
    session.take_warnings();
    for warning in told {
        session.warn(warning.code, warning.message);
    }
    let possible = possible.difference(&known).cloned().collect::<Vec<_>>();
    let files = known.into_iter().chain(possible);
    users.files = files.filter(|file| !written.contains(file)).collect();
    users
}

struct Using {
    files: BTreeSet<String>,
    /// They hold the name, and the server does not look into them.
    others: Vec<String>,
    lacking: bool,
}

fn using(session: &mut Session, file: &str, definition: &Definition) -> Result<Using, Failure> {
    let source = session.file(file)?;
    let at = source.snapshot.scalar_position(definition.name.start);
    let (line, column) = at.unwrap_or_default();
    let occurrence = Occurrence::at(source, lspctl::SourcePosition { line, column })?;
    let everywhere = occurrence.ask_everywhere(session, true, |backend, file, at| {
        backend.references(file, at, false, PAGE)
    })?;
    let lacking = everywhere.unsearched.is_some()
        || !everywhere.whole_page()
        || everywhere.answer.gap.is_some();
    // One that names a member and not its type has it from a third file, and those are not looked for.
    let names = [definition.path.first(), definition.path.last()];
    let mut others = everywhere.others.clone();
    others.retain(|file| {
        let text = read(session, file);
        let mut names = names.iter().flatten();
        names.all(|name| words(&text, name).next().is_some())
    });
    Ok(Using {
        files: everywhere.files(),
        others,
        lacking,
    })
}

/// Empty for a file that is gone, which then names nothing.
fn read(session: &Session, file: &str) -> String {
    let bytes = std::fs::read(session.root().join(file)).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The scripts and components that name the file of the component, as an import does. When a script among them gives it on,
/// also those that name the component.
fn importing(session: &Session, component: &str) -> Result<Users, Failure> {
    let holding = |text: &str| {
        let mut files = files_with_text(session.root(), text, session.time_left())?;
        files.retain(|file| has_extension(file, &SCRIPTS) || has_extension(file, &COMPONENTS));
        Ok::<_, Failure>(files)
    };
    let name = component.rsplit('/').next().unwrap_or(component);
    let own = name.split('.').next().unwrap_or(name);
    let mut files = holding(&format!("/{name}"))?;
    let scripts = files.iter().filter(|file| has_extension(file, &SCRIPTS));
    let passing: Vec<String> = scripts
        .map(|file| read(session, file))
        .filter(|text| text.contains("export"))
        .collect();
    // Under another name nobody would find it.
    let lacking = passing.iter().any(|text| words(text, own).nth(1).is_none());
    if !passing.is_empty() {
        let named = holding(own)?;
        let named = named
            .into_iter()
            .filter(|file| words(&read(session, file), own).next().is_some());
        files.extend(named);
    }
    Ok(Users {
        files: files.into_iter().collect(),
        lacking,
    })
}

/// The file as it is, and as the edits make it.
fn both_texts(
    session: &Session,
    file: &str,
    edits: &Value,
    encoding: PositionEncoding,
) -> Option<(String, String)> {
    let was = std::fs::read_to_string(session.root().join(file)).ok()?;
    let snapshot = Snapshot::from_text(was);
    let mut places = Vec::new();
    for edit in edits.as_array()? {
        let range: LspRange = serde_json::from_value(edit["range"].clone()).ok()?;
        let range = snapshot.byte_range(range, encoding)?;
        places.push((range, edit["newText"].as_str()?));
    }
    // From the end, so that the places before stay where they are. The backend lets none overlap.
    places.sort_by_key(|(range, _)| range.start);
    let mut now = snapshot.text().to_owned();
    for (range, new) in places.into_iter().rev() {
        now.replace_range(range, new);
    }
    Some((snapshot.text().to_owned(), now))
}

/// The old definitions that may not be to their users what they were, those that the edit changes first, and whether others
/// may see a change that is in none of them.
///
/// Unlike for `changes` a new body counts too: without a declared type a function has the type of what it returns.
fn seen_differently(file: &str, was: &str, now: &str) -> (Vec<Definition>, bool) {
    let (old, new) = (definitions::of(file, was), definitions::of(file, now));
    let of_path = |all: &[Definition], one: &Definition| -> Vec<Definition> {
        let same = |other: &&Definition| (&other.path, other.kind) == (&one.path, one.kind);
        all.iter().filter(same).cloned().collect()
    };
    let same = |one: &Definition| {
        let others = of_path(&new, one);
        let any = others.iter().any(|other| {
            let typed = one.declares_type() && one.head == other.head;
            typed || own_text(&one.range, &old, was) == own_text(&other.range, &new, now)
        });
        // An overload more or less.
        any && others.len() == of_path(&old, one).len()
    };
    let mut changed: Vec<usize> = (0..old.len()).filter(|at| !same(&old[*at])).collect();
    let mut at = 0;
    while at < changed.len() {
        let known = &old[changed[at]];
        at += 1;
        for (index, one) in old.iter().enumerate() {
            // Whoever has the type of a member's holder sees the member; and what is built on it may have another type now.
            let holds = one.path.len() < known.path.len() && known.path.starts_with(&one.path);
            let new_one = !changed.contains(&index);
            if new_one && (holds || is_built_on(one, known.name(), &old, was)) {
                changed.push(index);
            }
        }
    }
    let (code, code_now) = (
        code_of(file, was).unwrap_or_default(),
        code_of(file, now).unwrap_or_default(),
    );
    let (rest, rest_now) = (between(&old, &code), between(&new, &code_now));
    let mut names = changed.iter().map(|index| old[*index].name());
    let passed_on = names.any(|name| words(&rest, name).next().is_some());
    // Only the first of `const a = 1, b = 2` is a definition here.
    let several = |one: &Definition| {
        let same = |other: &Definition| {
            own_text(&one.range, &old, was) == own_text(&other.range, &new, now)
        };
        one.kind == SymbolKind::Constant
            && declares_more(&code[one.range.clone()])
            && !of_path(&new, one).iter().any(same)
    };
    let lacking =
        rest != rest_now || old.iter().any(several) || passed_on && rest.contains("export default");
    let reached = |one: &&Definition| {
        // One that is exported apart from its definition does not say so.
        let plain = !code.contains("export") || rest.contains("export");
        let mut around = old.iter().filter(|other| one.path.starts_with(&other.path));
        plain || around.any(|other| other.reach() > 0)
    };
    let changed = changed.into_iter().map(|index| &old[index]);
    (changed.filter(reached).cloned().collect(), lacking)
}

/// Whether a comma stands outside of all brackets.
fn declares_more(code: &str) -> bool {
    let mut open = 0_usize;
    let mut last = ' ';
    for character in code.chars() {
        match character {
            '(' | '[' | '{' => open += 1,
            // `Map<a, b>`, and not `a < b`.
            '<' if is_word(last) => open += 1,
            ')' | ']' | '}' => open = open.saturating_sub(1),
            '>' if open > 0 && !" =".contains(last) => open -= 1,
            ',' if open == 0 => return true,
            _ => {}
        }
        last = character;
    }
    false
}

/// Whether its type may be made of that of the name: by what it declares, or else by its body or value.
fn is_built_on(one: &Definition, name: &str, all: &[Definition], text: &str) -> bool {
    let own = if one.declares_type() {
        one.head.clone()
    } else {
        own_text(&one.range, all, text)
    };
    one.name() != name && words(&own, name).next().is_some()
}

/// What stands in no definition, without imports, blanks and the ends of statements: another file sees of it at most what
/// is exported there.
fn between(all: &[Definition], code: &str) -> String {
    let mut rest = String::new();
    let mut at = 0;
    for one in all {
        if one.range.start >= at {
            rest.push_str(&code[at..one.range.start]);
            rest.push(' ');
            at = one.range.end;
        }
    }
    rest.push_str(&code[at..]);
    let mut kept = String::new();
    let mut in_import = false;
    for line in rest.lines().map(str::trim) {
        in_import |= line.starts_with("import ") || line.starts_with("import{");
        let own = line.trim_matches([';', ' ']);
        if !in_import && !own.is_empty() {
            kept.push_str(own);
            kept.push(' ');
        }
        // It ends with the name of the module.
        in_import &= !line.contains(['\'', '"', ';']);
    }
    kept
}

/// The text of a range with only the names of what is defined within it.
fn own_text(range: &std::ops::Range<usize>, all: &[Definition], text: &str) -> String {
    let mut own = String::new();
    let mut at = range.start;
    for inner in all {
        let within =
            inner.range != *range && at <= inner.range.start && inner.range.end <= range.end;
        if within {
            own.push_str(&text[at..inner.range.start]);
            own.push_str(inner.name());
            at = inner.range.end;
        }
    }
    own.push_str(&text[at..range.end]);
    own
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(was: &str, now: &str) -> (Vec<String>, bool) {
        let (changed, lacking) = seen_differently("a.ts", was, now);
        let paths = changed.iter().map(|one| one.path.join("/"));
        (paths.collect(), lacking)
    }

    #[test]
    fn what_its_users_may_see_differently_is_found() {
        let was = "import { b } from './b';\nexport interface User {\n  name: string;\n  age: number;\n}\nexport class Store {\n  get(id: number): string {\n    return b(id);\n  }\n  size() {\n    return 1;\n  }\n}\nexport const limit = 3;\nconst inner = () => 1;\nexport const outer = () => inner();\nexport const typed = (): number => inner();\nexport function show(user: User) {}\n";
        for (old, new, expected) in [
            // Whoever makes a user or takes one sees its members.
            (
                "name: string",
                "title: string",
                &["User", "User/name", "show"][..],
            ),
            ("age: number", "age?: number", &["User/age", "User", "show"]),
            // A new member is one that whoever implements it lacks.
            (
                "age: number;",
                "age: number;\n  more: 1;",
                &["User", "show"],
            ),
            (
                "get(id: number)",
                "get(id: string)",
                &["Store/get", "Store"],
            ),
            // It says what it returns, and the other one does not.
            ("return b(id)", "return b(id + 1)", &[]),
            ("return 1", "return 'one'", &["Store/size", "Store"]),
            ("limit = 3", "limit = 'three'", &["limit"]),
            // Nobody else can use this one, but what is built on it.
            ("=> 1;", "=> 'a';", &["outer"]),
            ("import { b }", "import { b, c }", &[]),
            (
                "export const limit",
                "export const more = 1;\nexport const limit",
                &[],
            ),
            // An overload changes what the others are.
            (
                "export function show",
                "export function show(user: string): void;\nexport function show",
                &["show"],
            ),
        ] {
            let (paths, lacking) = changed(was, &was.replacen(old, new, 1));
            assert_eq!(paths, expected, "{new}");
            assert!(!lacking, "{new}");
        }
    }

    #[test]
    fn a_change_that_no_name_leads_to_is_said_to_lack_users() {
        for (was, now) in [
            ("export default { a: 1 };", "export default { a: 2, b: 1 };"),
            (
                "function base() { return 1; }\nexport default { base };",
                "function base() { return ''; }\nexport default { base };",
            ),
            (
                "export const z = 'a', k = (a: string) => a;",
                "export const z = 'a', k = (a: number) => a;",
            ),
        ] {
            assert!(changed(was, now).1, "{now}");
        }
        let map = "export const map = new Map<string, number>([[a, 1]]);";
        assert!(!changed(map, &map.replace("1", "2")).1);
    }
}
