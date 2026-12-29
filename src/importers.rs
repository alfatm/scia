//! Which files take a script, as their text has it: a server lists the uses of one name, and says nothing of who loads the
//! whole file, or takes all that it exports at once.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use lspctl::SourcePosition;
use serde_json::Value;

use crate::backend::Session;
use crate::definitions::{code_behind, code_of};
use crate::mentions::{is_word, words};
use crate::navigation::{MAX_LINE_CHARACTERS, spots};
use crate::output::{Exit, Failure};
use crate::projects::{COMPONENTS, SCRIPTS, files_with_text, has_extension};
use crate::rust_text::group_end;
use crate::text::Snapshot;
use crate::unresolved::Line;

/// What may load files by a pattern, which names none of them.
const BY_PATTERN: [&str; 4] = ["import.meta.glob", "require.context", "import(", "require("];
/// How the import of an `index` may end that names no directory.
const OF_DIRECTORY: [&str; 6] = [".'", ".\"", "./'", "./\"", "..'", "..\""];

#[derive(Default)]
pub struct Importers {
    /// The file itself, or one that gives on all of its names, when no import of that was found: what loads it is out of
    /// sight.
    pub unimported: Option<String>,
    /// Where all that it exports is taken at once.
    pub whole: Vec<Line>,
    /// Where else the file itself is imported.
    pub taking: Vec<Line>,
}

/// How a file names a script.
#[derive(Debug, PartialEq)]
enum Taken {
    /// With the names that it uses, which the server knows.
    ByName,
    /// `export * from "…"`.
    GivenOn,
    /// What becomes of the names is not known. With the place that shows it.
    Whole(usize),
    /// Its path stands there, in a string or in a file that is no script. It is no import.
    Named(usize),
}

/// Whether what stands in quotes means the module.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Means {
    It,
    Other,
    /// Only the server knows what an alias or the name of a package stands for. With what the text makes of it.
    Perhaps(bool),
}

/// A script, with the ways to name it.
struct Module {
    file: String,
    /// The name of the package it is in.
    package: Option<String>,
    /// What a mapping of a `tsconfig.json` or a `package.json` calls it.
    aliases: Vec<String>,
}

pub fn of(session: &mut Session, file: &str) -> Result<Importers, Failure> {
    let mut found = Importers::default();
    let mut modules = vec![file.to_owned()];
    let mut at = 0;
    while at < modules.len() {
        let module = Module {
            file: modules[at].clone(),
            package: package_of(session.root(), &modules[at]),
            aliases: aliases_of(session, &modules[at])?,
        };
        let first = at == 0;
        at += 1;
        let mut imported = false;
        for user in holding(session, &module)? {
            let text = read(session, &user)?;
            // A test does not tell that the program needs it.
            let counts = is_test(&module.file) || !is_test(&user);
            for (taken, place) in taken(session, &module, &user, &text)? {
                if first && [Taken::ByName, Taken::GivenOn].contains(&taken) {
                    found.taking.push(line_at(&user, &text, place));
                }
                match taken {
                    Taken::ByName => imported |= counts,
                    Taken::GivenOn => {
                        imported = true;
                        if !modules.contains(&user) {
                            modules.push(user.clone());
                        }
                    }
                    Taken::Whole(place) => {
                        imported |= counts;
                        found.whole.push(line_at(&user, &text, place));
                    }
                    Taken::Named(place) => found.whole.push(line_at(&user, &text, place)),
                }
            }
        }
        for place in by_pattern(session, &module.file)? {
            imported = true;
            found.whole.push(place);
        }
        if !imported && found.unimported.is_none() {
            found.unimported = Some(module.file);
        }
    }
    Ok(found)
}

fn read(session: &Session, file: &str) -> Result<String, Failure> {
    let failed = |message: String| Failure::new("search_incomplete", Exit::Unavailable, message);
    if !session.has_time() {
        let message = "it was not found out who imports the file: raise --timeout";
        return Err(failed(message.to_owned()));
    }
    let bytes = std::fs::read(session.root().join(file));
    let bytes = bytes.map_err(|error| failed(format!("{file} cannot be read: {error}")))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn package_of(root: &Path, file: &str) -> Option<String> {
    let path = root.join(file);
    let inside = path
        .ancestors()
        .skip(1)
        .take_while(|directory| directory.starts_with(root));
    let mut texts =
        inside.filter_map(|directory| std::fs::read(directory.join("package.json")).ok());
    let package: Value = serde_json::from_slice(&texts.next()?).ok()?;
    package["name"].as_str().map(str::to_owned)
}

/// The names that a settings file gives to it alone, such as `#db` and `@shared`. One that begins with a word may be any
/// word of the other files.
fn aliases_of(session: &Session, module: &str) -> Result<Vec<String>, Failure> {
    let mut found = Vec::new();
    for file in files_with_text(session.root(), stem_of(module), session.time_left())? {
        if !has_extension(&file, &["json"]) {
            continue;
        }
        let text = read(session, &file)?;
        let quoted = quoted(&text);
        let mut key = None;
        for one in quoted {
            if text[one.end + 1..].trim_start().starts_with(':') {
                key = Some(&text[one]);
            } else if is_path_of(&text[one], &file, module) {
                let alias =
                    key.filter(|key| !key.starts_with(|first| first == '.' || is_word(first)));
                found.extend(alias.map(str::to_owned));
            }
        }
    }
    found.retain(|alias| !alias.is_empty());
    Ok(found)
}

fn stem_of(module: &str) -> &str {
    let path = without_extension(module);
    path.rsplit('/').next().unwrap_or(path)
}

/// The files that may name it.
fn holding(session: &Session, module: &Module) -> Result<BTreeSet<String>, Failure> {
    let path = without_extension(&module.file);
    let stem = stem_of(&module.file);
    let mut texts = vec![stem];
    if stem == "index" {
        texts.extend(path.rsplit('/').nth(1));
        texts.extend(OF_DIRECTORY);
    }
    texts.extend(module.package.as_deref());
    texts.extend(module.aliases.iter().map(String::as_str));
    let mut files = BTreeSet::new();
    for text in texts {
        files.extend(files_with_text(session.root(), text, session.time_left())?);
    }
    let reads = |file: &String| {
        // What a compiler is given to read is no use.
        let settings = file.rsplit('/').next().unwrap_or(file);
        let settings = settings.starts_with("tsconfig") || settings.starts_with("jsconfig");
        is_code(file) || has_extension(file, &["json"]) && !settings
    };
    files.retain(|file| *file != module.file && reads(file));
    Ok(files)
}

fn is_code(file: &str) -> bool {
    has_extension(file, &SCRIPTS) || has_extension(file, &COMPONENTS)
}

/// Where files are loaded by a pattern that the module may fit.
fn by_pattern(session: &Session, module: &str) -> Result<Vec<Line>, Failure> {
    let mut found = Vec::new();
    for call in BY_PATTERN {
        let mut files = files_with_text(session.root(), call, session.time_left())?;
        files.retain(|file| is_code(file));
        for user in files {
            let text = read(session, &user)?;
            let mut places = text.match_indices(call).map(|(at, _)| at);
            let fits = places.find(|at| may_load(&text[*at..], call, &user, module));
            found.extend(fits.map(|at| line_at(&user, &text, at)));
        }
    }
    Ok(found)
}

/// Whether the call at the start of the text loads what one of its patterns fits.
fn may_load(text: &str, call: &str, user: &str, module: &str) -> bool {
    let Some(open) = text.find('(') else {
        return false;
    };
    let code = code_of(
        "a.ts",
        &text[open..text[open..].find(';').map_or(text.len(), |end| open + end)],
    );
    let code = code.unwrap_or_default();
    let code = &code[..group_end(&code)];
    let one = call.ends_with('(');
    let mut strings = quoted(code).into_iter();
    // The path is the first argument. A glob may have several, and options behind them.
    let first = strings.next().filter(|first| {
        let begins = code[1..first.start].trim_start().len() == 1;
        begins || !one
    });
    let mut strings = first.into_iter().chain(strings.filter(|_| !one));
    strings.any(|string| {
        let after = code[string.end + 1..].trim_start();
        let pattern = &text[open..][string];
        let end = pattern.find(|other| "*?{[($".contains(other));
        let plain = &pattern[..end.unwrap_or(pattern.len())];
        if one && end.is_none() && !after.starts_with('+') {
            // An import like any other.
            return false;
        }
        let is_path = plain.starts_with(['.', '/']) || pattern.contains('/');
        is_path
            && !is_for_other_files(pattern, module)
            && !pattern.starts_with('!')
            && may_be_below(plain, user, module)
    })
}

/// Whether the pattern ends in an extension that the module does not have: `./*.json`. In `./${name}.handler` it is a part
/// of the name.
fn is_for_other_files(pattern: &str, module: &str) -> bool {
    let Some((_, end)) = pattern.rsplit_once('.') else {
        return false;
    };
    let is_extension = !end.is_empty() && end.chars().all(is_word);
    // A script is imported as what it is compiled to, or without its extension.
    let path = without_extension(module);
    let scripts = SCRIPTS.contains(&end) && has_extension(module, &SCRIPTS);
    let names = [module, path, path.strip_suffix("/index").unwrap_or(path)];
    let is_end = |name: &str| name.rsplit_once('.').is_some_and(|(_, own)| own == end);
    is_extension && !scripts && !names.into_iter().any(is_end)
}

/// By the part of a pattern that is no pattern yet.
fn may_be_below(plain: &str, user: &str, module: &str) -> bool {
    let directory = plain
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    // From the root of a project, or by an alias.
    let known = plain
        .starts_with('.')
        .then(|| joined(user, directory))
        .flatten();
    known.is_none_or(|directory| {
        let below = module.strip_prefix(&directory);
        directory.is_empty() || below.is_some_and(|below| below.starts_with('/'))
    })
}

fn is_test(file: &str) -> bool {
    let marks = [".test.", ".spec.", "__tests__/", "__mocks__/"];
    let directory = |part: &str| ["test", "tests", "e2e"].contains(&part);
    marks.iter().any(|mark| file.contains(mark)) || file.split('/').any(directory)
}

fn line_at(file: &str, text: &str, place: usize) -> Line {
    let start = text[..place].rfind('\n').map_or(0, |end| end + 1);
    let line = text[start..].lines().next().unwrap_or_default();
    let number = text[..start].matches('\n').count() + 1;
    Line {
        file: file.to_owned(),
        number: u32::try_from(number).unwrap_or(u32::MAX),
        text: line.trim().chars().take(MAX_LINE_CHARACTERS).collect(),
    }
}

/// Each time that `user` names the module, and where.
fn taken(
    session: &mut Session,
    module: &Module,
    user: &str,
    text: &str,
) -> Result<Vec<(Taken, usize)>, Failure> {
    let mut named = named(module, user, text);
    let snapshot = Snapshot::from_text(text.to_owned());
    let asked = named.iter().enumerate().filter_map(|(index, one)| {
        let unknown = matches!(one.means, Means::Perhaps(_)) && is_code(user);
        let (line, column) = snapshot.scalar_position(one.at).filter(|_| unknown)?;
        Some((index, SourcePosition { line, column }))
    });
    let asked: Vec<_> = asked.collect();
    let places: Vec<_> = asked.iter().map(|(_, at)| (user, *at)).collect();
    let answers = session.definitions(&places);
    for ((index, _), answer) in asked.into_iter().zip(answers) {
        let Some(answer) = answer else {
            continue;
        };
        let defined = spots(session, &answer)?;
        let it = defined.iter().any(|spot| spot.file == module.file);
        // The declarations of what was built from it stand for it.
        let built = |file: &str| file.contains(".d.") && !file.contains("node_modules/");
        let known = !defined.is_empty() && !defined.iter().any(|spot| built(&spot.file));
        if it {
            named[index].means = Means::It;
        } else if known {
            named[index].means = Means::Other;
        }
    }
    let named = named.into_iter();
    let named = named.filter(|one| [Means::It, Means::Perhaps(true)].contains(&one.means));
    let taken = named.flat_map(|one| one.taken.into_iter().map(move |taken| (taken, one.at)));
    Ok(taken.collect())
}

struct Named {
    /// One for each place that takes the whole, and else a single one.
    taken: Vec<Taken>,
    at: usize,
    means: Means,
}

fn named(module: &Module, user: &str, text: &str) -> Vec<Named> {
    let is_script = is_code(user);
    let code = if has_extension(user, &COMPONENTS) {
        code_behind(user, text)
    } else {
        code_of(user, text).unwrap_or_else(|| text.to_owned())
    };
    let mut found = Vec::new();
    for quoted in quoted(&code) {
        let specifier = &text[quoted.clone()];
        let before = code[..quoted.start - 1].trim_end();
        let called = before.strip_suffix('(').map(str::trim_end);
        let loads = [
            "import",
            "require",
            "mock",
            "doMock",
            "importActual",
            "requireActual",
            "requireMock",
            "URL",
            "Worker",
        ];
        let imports = ["from", "import"].contains(&last_word(before))
            || called.is_some_and(|called| loads.contains(&last_word(called)));
        let means = if imports {
            means(specifier, user, module)
        } else if is_path_of(specifier, user, &module.file) {
            Means::It
        } else {
            Means::Other
        };
        if means == Means::Other {
            continue;
        }
        let taken = match last_word(before) {
            _ if !is_script || !imports => vec![Taken::Named(quoted.start)],
            "from" => statement(before).map_or_else(
                || vec![Taken::Whole(quoted.start)],
                |start| by_statement(&before[start..], start..quoted.end, &code, text),
            ),
            "import" => vec![Taken::ByName],
            _ => vec![Taken::Whole(quoted.start)],
        };
        found.push(Named {
            taken,
            at: quoted.start,
            means,
        });
    }
    found
}

fn last_word(text: &str) -> &str {
    &text[text.trim_end_matches(is_word).len()..]
}

/// Where the `import` or `export` begins that ends with this text.
fn statement(before: &str) -> Option<usize> {
    let starts = ["import", "export"].map(|word| words(before, word).last());
    starts.into_iter().flatten().max()
}

/// Of the statement at `own`.
fn by_statement(statement: &str, own: Range<usize>, code: &str, text: &str) -> Vec<Taken> {
    let Some((before, after)) = statement.split_once('*') else {
        return vec![Taken::ByName];
    };
    let after = after.trim_start().strip_prefix("as ");
    let Some(name) = after.map(str::trim_start) else {
        return vec![Taken::GivenOn];
    };
    if before.starts_with("export") {
        return vec![Taken::Whole(own.start)];
    }
    let end = name.find(|other| !(is_word(other) || other == '$'));
    let name = &name[..end.unwrap_or(name.len())];
    let member = |place: usize| {
        let after = text[place + name.len()..].trim_start();
        let after = after.strip_prefix('?').unwrap_or(after);
        after.starts_with('.') && !after.starts_with("..")
    };
    // The code has blanks for comments and strings, and for the values in a template too.
    let filled = templates(code);
    let is_code = |place: usize| {
        let filled = filled.iter().any(|template| {
            let before = template
                .contains(&place)
                .then(|| &text[template.start..place]);
            before.is_some_and(|before| before.contains("${"))
        });
        filled || !code[place..].starts_with(' ')
    };
    let places = words(text, name);
    let places = places.filter(|place| !own.contains(place) && is_code(*place) && !member(*place));
    let whole: Vec<Taken> = places.map(Taken::Whole).collect();
    if whole.is_empty() {
        vec![Taken::ByName]
    } else {
        whole
    }
}

fn templates(code: &str) -> Vec<Range<usize>> {
    let marks: Vec<usize> = code.match_indices('`').map(|(at, _)| at).collect();
    let pairs = marks
        .chunks(2)
        .map(|pair| pair[0]..pair.last().copied().unwrap_or(pair[0]));
    pairs.collect()
}

/// What stands between quotes on one line. A template without a value in it is a string like the others.
fn quoted(code: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(open) = code[at..].find(['"', '\'', '`']) {
        let start = at + open + 1;
        let quote = char::from(code.as_bytes()[start - 1]);
        let length = code[start..].find([quote, '\n']);
        let end = length.map_or(code.len(), |length| start + length);
        if code[end..].starts_with(quote) {
            found.push(start..end);
        }
        at = (end + 1).min(code.len());
    }
    found
}

/// What an import of `specifier` in `user` means.
fn means(specifier: &str, user: &str, module: &Module) -> Means {
    if module.aliases.iter().any(|alias| alias == specifier) {
        return Means::Perhaps(true);
    }
    let package = module.package.as_deref();
    let module = module.file.as_str();
    let specifier = specifier
        .split(['?', '#'])
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(specifier);
    let specifier = without_extension(specifier);
    let path = without_extension(module);
    let directory = match path {
        "index" => Some(""),
        _ => path.strip_suffix("/index"),
    };
    if specifier.starts_with('.') {
        let leads = joined(user, specifier);
        let is_it = leads.is_some_and(|other| other == path || Some(other.as_str()) == directory);
        return if is_it { Means::It } else { Means::Other };
    }
    let last = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    let plain = |path: &str| {
        last(path)
            .trim_start_matches(|first| !is_word(first))
            .to_owned()
    };
    let called = plain(specifier);
    let named = !called.is_empty()
        && (called == last(path) || directory.is_some_and(|own| called == last(own)));
    let of_package = package.is_some_and(|package| {
        let below = specifier.strip_prefix(package);
        below.is_some_and(|below| below.is_empty() || below.starts_with('/'))
    });
    if !named && !of_package {
        return Means::Other;
    }
    // An alias such as `$lib/a` or `@/a`; what begins with a word is a package more often than not.
    let below = specifier
        .split_once('/')
        .map_or(called.as_str(), |(_, below)| below);
    let ends = |path: &str| {
        let before = path.strip_suffix(below);
        before.is_some_and(|before| before.is_empty() || before.ends_with('/'))
    };
    let alias = !specifier.starts_with(is_word) && (ends(path) || directory.is_some_and(ends));
    let whole = path == specifier || directory == Some(specifier);
    Means::Perhaps(alias || whole || of_package)
}

/// Whether a string is the path of the file and no word that happens to be its name.
fn is_path_of(text: &str, user: &str, module: &str) -> bool {
    let is_path = text.starts_with('.') || text.contains('/');
    let is_it = |path: &str| without_extension(path) == without_extension(module);
    is_path && (joined(user, text).is_some_and(|path| is_it(&path)) || is_it(text))
}

/// The path from the root of the workspace; `None` when it leads out of it.
fn joined(user: &str, relative: &str) -> Option<String> {
    let mut path: Vec<&str> = user.split('/').collect();
    path.pop();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                path.pop()?;
            }
            _ => path.push(part),
        }
    }
    Some(path.join("/"))
}

fn without_extension(path: &str) -> &str {
    let mut extensions = SCRIPTS.iter();
    let bare = extensions.find_map(|own| path.strip_suffix(own)?.strip_suffix('.'));
    bare.unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(file: &str) -> Module {
        Module {
            file: file.to_owned(),
            package: Some("@acme/api".to_owned()),
            aliases: vec!["#db".to_owned()],
        }
    }

    #[test]
    fn an_import_leads_to_the_module_that_it_means() {
        let user = "src/pages/user.ts";
        for (specifier, file) in [
            ("../lib/tools", "src/lib/tools.ts"),
            ("../lib/tools.js", "src/lib/tools.ts"),
            ("./state.svelte.js", "src/pages/state.svelte.ts"),
            ("../lib", "src/lib/index.ts"),
            ("../lib/index", "src/lib/index.ts"),
            ("..", "src/index.ts"),
            ("../..", "index.ts"),
        ] {
            assert_eq!(
                means(specifier, user, &module(file)),
                Means::It,
                "{specifier}"
            );
        }
        for (specifier, file, by_text) in [
            ("$lib/tools", "src/lib/tools.ts", true),
            ("$lib", "src/lib/index.ts", true),
            ("@/lib/tools?raw", "src/lib/tools.ts", true),
            ("#tools", "src/lib/tools.ts", true),
            ("src/lib/tools", "src/lib/tools.ts", true),
            ("#db", "src/base.ts", true),
            ("@acme/api", "packages/other/src/main.ts", true),
            ("@acme/api/tools", "packages/other/src/tools.ts", true),
            // By a mapping, or a package.
            ("ui/tools", "src/widgets/tools.ts", false),
            ("debug", "src/debug.ts", false),
            ("svelte/store", "src/store.ts", false),
        ] {
            let means = means(specifier, user, &module(file));
            assert_eq!(means, Means::Perhaps(by_text), "{specifier}");
        }
        for (specifier, file) in [
            ("./tools", "src/lib/tools.ts"),
            ("../lib/tool", "src/lib/tools.ts"),
            ("../../../x", "x.ts"),
            ("$lib/ools", "src/lib/tools.ts"),
            ("@acme/apis", "src/lib/tools.ts"),
            ("", "index.ts"),
        ] {
            assert_eq!(
                means(specifier, user, &module(file)),
                Means::Other,
                "{specifier}"
            );
        }
    }

    #[test]
    fn it_is_told_whether_the_names_are_known() {
        let module = module("src/a.ts");
        let taken = |user: &str, text: &str| -> Vec<Taken> {
            let named = named(&module, user, text).into_iter();
            named.flat_map(|one| one.taken).collect()
        };
        for text in [
            "import { b, c as d } from './a';",
            "import type {\n  B,\n} from \"./a.js\"",
            "import './a'",
            "export { b } from './a'",
            "import * as a from './a';\na.b();\na?.c; // a\n/* a */ 'a'; `a ${b}`\n",
        ] {
            assert_eq!(taken("src/user.ts", text), [Taken::ByName], "{text}");
        }
        let given_on = taken("src/user.ts", "export { x };\nexport * from './a'");
        assert_eq!(given_on, [Taken::GivenOn]);
        for (text, place) in [
            ("export * as a from './a'", "export"),
            ("import * as all from './a';\nuse(all)", "all)"),
            ("import * as all from './a';\nall.b; all[key]", "all["),
            (
                "import * as all from './a';\n`${(all as any)[key]}`",
                "all as",
            ),
            ("const b = await import('./a')", "./a"),
            ("const b = await import(`./a`)", "./a"),
            ("vi.mock('./a', () => ({}))", "./a"),
        ] {
            let place = text.rfind(place).unwrap();
            assert_eq!(taken("src/user.ts", text), [Taken::Whole(place)], "{text}");
        }
        let text = "load('./a.ts')";
        let named = Taken::Named(text.find("./a").unwrap());
        assert_eq!(taken("src/user.ts", text), [named]);
        // A comment, another module, a word.
        for text in ["// from './a'\nimport { b } from './b';", "kind === 'a'"] {
            assert_eq!(taken("src/user.ts", text), [], "{text}");
        }

        let json = "{\"exports\": \"./src/a.ts\", \"main\": \"a\"}";
        let place = json.find("./src").unwrap();
        assert_eq!(taken("package.json", json), [Taken::Named(place)]);
        let component = "<script>\n  import * as a from './a';\n</script>\n<B {...a} />\n";
        let place = component.find("a} />").unwrap();
        assert_eq!(taken("src/B.svelte", component), [Taken::Whole(place)]);
    }

    #[test]
    fn every_place_that_takes_the_whole_is_told() {
        let text = "import * as a from './a';\nconst b = 'x/a';\nc(a);\nd[a]\n";
        let named = named(&module("src/a.ts"), "src/user.ts", text);
        let places = ["a);", "a]"].map(|place| Taken::Whole(text.find(place).unwrap()));
        assert_eq!(named[0].taken, places);
    }

    #[test]
    fn a_pattern_may_load_what_is_below_its_directory() {
        let fits = |text: &str| {
            let calls = BY_PATTERN.iter().filter(|call| text.starts_with(*call));
            let mut fits = calls.map(|call| may_load(text, call, "src/user.ts", "src/lib/a.ts"));
            fits.next().unwrap()
        };
        for text in [
            "import.meta.glob('./lib/*.ts')",
            "import.meta.glob<T>([\"./other/*\", \"./**/*.ts\"], { eager: true })",
            "import.meta.glob('/src/lib/*.ts')",
            "import.meta.glob('./lib/*.js')",
            "import.meta.glob('./lib/*.{ts,svelte}')",
            "require.context(\"./lib\", true)",
            "import(`./lib/${name}.ts`)",
            "import(\n  /* @vite-ignore */ `./${name}`\n)",
            "import(\"./lib/\" + name)",
        ] {
            assert!(fits(text), "{text}");
        }
        for text in [
            "import.meta.glob('./li/*.ts', { import: 'default' })",
            "import.meta.glob(['../pages/*.ts', '!./lib/*.ts'])",
            "import.meta.glob('./lib/*.json')",
            "import(`./lib/${name}.svelte`)",
            "import(`./other/${name}`)",
            "import('./lib/a')",
            "require(name, './lib/' + name)",
        ] {
            assert!(!fits(text), "{text}");
        }
        for (pattern, module, fits) in [
            (
                "./handlers/${name}.handler",
                "src/handlers/user.handler.ts",
                true,
            ),
            ("./*.svelte", "src/state.svelte.ts", true),
            ("./${name}.page", "src/home.page/index.ts", true),
            ("./*.js", "src/user.handler.ts", true),
            ("./${name}.handler", "src/handler.ts", false),
            ("./${name}.handler", "src/user.service.ts", false),
        ] {
            let text = format!("import(`{pattern}`)");
            let loads = may_load(&text, "import(", "src/user.ts", module);
            assert_eq!(loads, fits, "{pattern}");
        }
    }

    #[test]
    fn tests_are_told_by_their_path() {
        for test in ["a/b.test.ts", "tests/a.ts", "a/__tests__/b.ts"] {
            assert!(is_test(test), "{test}");
        }
        for other in ["a/latest.ts", "contests/a.ts", "a/spec.ts"] {
            assert!(!is_test(other), "{other}");
        }
    }
}
