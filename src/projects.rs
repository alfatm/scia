//! Which servers a search has to ask, and what they have to be shown first.
//!
//! rust-analyzer loads the whole workspace when it starts. A TypeScript server knows only the projects of the files it
//! was shown: asked for a symbol before, one refuses and another says that there is none. So the files that hold the name
//! as text are shown first. They also tell which of several servers may know it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::backend::{Session, SourceFile, enclosing_workspace};
use crate::mentions::{is_word, mentions, words};
use crate::output::{Exit, Failure};
use crate::paths;
use crate::tsserver::{Loaded, understands};

/// How many files are shown to one server before a question.
const MAX_SHOWN: usize = 20;
/// How many more when the answer leaves out files that hold the name. The backend keeps 128 open.
const MAX_SHOWN_AGAIN: usize = 80;
/// How many files that may define a name are read.
pub const MAX_READ: usize = 80;
/// Why an answer lacks something when not all that hold the name could be shown.
pub const PROJECTS_NOT_SEARCHED: &str = "projects_not_searched";
/// How many files a warning names.
const MAX_NAMED: usize = 3;

/// What makes a directory a project of its own to the TypeScript and Svelte servers.
pub const PROJECT_FILES: [&str; 2] = ["tsconfig.json", "jsconfig.json"];

/// What the servers of component files read too.
pub const SCRIPTS: [&str; 8] = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];
/// Component files, which use what scripts define.
pub const COMPONENTS: [&str; 3] = ["svelte", "vue", "astro"];

/// The configured servers and the files each answers for.
#[derive(Debug, Clone)]
pub struct Routes {
    /// The server for questions that name no file, as configured for all projects of the user.
    default: Option<String>,
    /// The extensions in lower case, each with its server.
    extensions: Vec<(String, String)>,
}

impl Routes {
    pub fn new(servers: &[lspctl::ServerSetup]) -> Self {
        let default = servers.iter().find(|server| server.default);
        let extensions = servers.iter().flat_map(|server| {
            let extensions = server.extensions.iter();
            extensions.map(|extension| (extension.to_ascii_lowercase(), server.name.clone()))
        });
        Self {
            default: default.map(|server| server.name.clone()),
            extensions: extensions.collect(),
        }
    }

    /// The server for questions that name no file, in this workspace: the default one, unless it has no file here and
    /// another has. rust-analyzer says of a project without Rust that it could not be loaded.
    pub fn default_in(&self, root: &Path, time: Duration) -> Option<String> {
        let default = self.default.clone()?;
        let mut servers = self.extensions.iter().map(|(_, server)| server);
        if servers.all(|server| *server == default) {
            return Some(default);
        }
        // Without git nobody knows better than the configuration.
        let files = files_with(root, "", false, self, time).unwrap_or_default();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for server in files.iter().filter_map(|file| self.server_of(file)) {
            *counts.entry(server).or_default() += 1;
        }
        if counts.contains_key(default.as_str()) {
            return Some(default);
        }
        let most = counts.into_iter().max_by_key(|(_, files)| *files);
        Some(most.map_or(default, |(server, _)| server.to_owned()))
    }

    pub fn has_servers(&self) -> bool {
        self.default.is_some() || !self.extensions.is_empty()
    }

    /// Whether the server answers for Rust files alone. Such a one loads the workspace by itself, and it need not be
    /// started to know.
    pub fn is_only_rust(&self, server: &str) -> bool {
        let mut own = self
            .extensions
            .iter()
            .filter(|(_, name)| name == server)
            .peekable();
        own.peek().is_some() && own.all(|(extension, _)| extension == ".rs")
    }

    /// The server of the longest extension that fits, as the backend chooses it.
    pub fn server_of(&self, file: &str) -> Option<&str> {
        let file = file.to_ascii_lowercase();
        let fits = |(extension, _): &&(String, String)| file.ends_with(extension.as_str());
        let longest = self.extensions.iter().filter(fits);
        longest
            .max_by_key(|(extension, _)| extension.len())
            .map(|(_, server)| server.as_str())
    }
}

/// The servers that a search by name asks.
pub struct Servers {
    /// The default one first, each with its files that hold the name.
    pub servers: Vec<(String, Vec<String>)>,
    /// Files that may define the name and that no server answers for.
    pub unserved: Vec<String>,
    /// Why the files could not be searched. Then only the default server is known.
    pub failed: Option<String>,
}

/// "no symbols" would be an answer, and nobody can be asked.
pub fn no_server() -> Failure {
    let message = "no language server is configured; `scia doctor` tells what to write, and where";
    Failure::new("backend_unavailable", Exit::Unavailable, message)
}

/// The servers that may know a symbol called `name`, or with `exact: false` one whose name holds it.
pub fn servers_for(session: &mut Session, name: &str, exact: bool) -> Result<Servers, Failure> {
    let routes = session.routes()?;
    let only = session.chosen_server().map(str::to_owned);
    let mut first = only.clone().or_else(|| routes.default.clone());
    if first.is_none() && !routes.has_servers() {
        return Err(no_server());
    }
    let mut others = routes.extensions.iter().map(|(_, server)| server);
    let several = only.is_none() && others.any(|server| Some(server) != first.as_ref());
    let rust = |server: &String| routes.is_only_rust(server);
    let mut by_server = BTreeMap::new();
    let mut failed = None;
    // rust-analyzer alone needs no text search.
    if several || !first.as_ref().is_some_and(rust) {
        match files_by_server(session, name, !exact, &routes) {
            Ok(files) => {
                by_server = files;
                if several && !by_server.contains_key(&first) {
                    first = session.default_server()?;
                }
            }
            Err(failure) => {
                session.warn(failure.code, failure.message.clone());
                failed = Some(failure.message);
            }
        }
    }
    let mut unserved = by_server.remove(&None).unwrap_or_default();
    unserved.retain(|file| {
        only.is_none()
            && !name.is_empty()
            && std::fs::read(session.root().join(file))
                .is_ok_and(|text| may_define(&String::from_utf8_lossy(&text), name, exact))
    });
    let mut servers = Vec::new();
    if let Some(first) = first {
        let files = by_server.remove(&Some(first.clone())).unwrap_or_default();
        servers.push((first, files));
    }
    if several {
        let others = by_server.into_iter();
        servers.extend(others.filter_map(|(server, files)| Some((server?, files))));
    }
    Ok(Servers {
        servers,
        unserved,
        failed,
    })
}

/// Where a server may find a name.
pub struct Places {
    pub files: Vec<String>,
    /// Whether the files look as if they defined the name, so that their symbols answer for it. Else the server is shown
    /// them one by one and asked after each, because one server searches only the project of the file it used last, and
    /// uses others by itself.
    pub defining: bool,
    /// Whether no more files hold it.
    pub all: bool,
}

pub fn places_to_look_in(
    session: &mut Session,
    server: &str,
    files: Vec<String>,
    name: &str,
    exact: bool,
) -> Result<Places, Failure> {
    let root = session.root().to_owned();
    let defines = |file: &String| {
        let code = has_extension(file, &SCRIPTS) || has_extension(file, &COMPONENTS);
        code && std::fs::read(root.join(file))
            .is_ok_and(|text| may_define(&String::from_utf8_lossy(&text), name, exact))
    };
    let defining: Vec<String> = files.iter().filter(|file| defines(file)).cloned().collect();
    if !defining.is_empty() {
        let mut files = one_of_each_first(by_project(&root, defining));
        let all = files.len() <= MAX_READ;
        files.truncate(MAX_READ);
        return Ok(Places {
            files,
            defining: true,
            all,
        });
    }
    let files = if files.is_empty() {
        // The server may match the name in a way text does not, so it needs some file of each project.
        let routes = session.routes()?;
        let any = files_by_server(session, "", false, &routes);
        let own = any.unwrap_or_default().remove(&Some(server.to_owned()));
        own.unwrap_or_default()
    } else {
        files
    };
    let mut files = one_file_each(by_project(&root, files));
    let all = files.len() <= MAX_SHOWN;
    files.truncate(MAX_SHOWN);
    Ok(Places {
        files,
        defining: false,
        all,
    })
}

/// What stands before a name where it is defined.
const DEFINING: [&str; 26] = [
    "abstract",
    "accessor",
    "async",
    "class",
    "const",
    "declare",
    "default",
    "enum",
    "export",
    "function",
    "get",
    "interface",
    "let",
    "module",
    "namespace",
    "override",
    "private",
    "protected",
    "public",
    "readonly",
    "set",
    "snippet",
    "static",
    "type",
    "var",
    "$:",
];

/// Whether a script or component may define the name, and does not merely use it. Wrong only for a name that is given to
/// a part of another one, `const { part: name }`.
pub fn may_define(text: &str, name: &str, exact: bool) -> bool {
    let in_word = |character: char| character.is_alphanumeric() || "_$".contains(character);
    let (text, name) = if exact {
        (text.to_owned(), name.to_owned())
    } else {
        // Keeps the places of all characters.
        (text.to_ascii_lowercase(), name.to_ascii_lowercase())
    };
    let mut places = text.match_indices(&name).peekable();
    if name.is_empty() || places.peek().is_none() {
        // Git has another idea of upper and lower case.
        return true;
    }
    places.any(|(at, _)| {
        let end = at + name.len();
        let before = text[..at].trim_end_matches(in_word);
        let after = text[end..].trim_start_matches(in_word);
        if exact && (before.len() < at || after.len() < text.len() - end) {
            return false;
        }
        let before = before.trim_end_matches(['#', '"', '\'']);
        let after = after.trim_start_matches(['"', '\'']);
        let (head, next) = (before.trim_end(), after.trim_start());
        let word = &head[head
            .trim_end_matches('*')
            .trim_end()
            .trim_end_matches(in_word)
            .len()..];
        let word = word.trim_end_matches('*').trim_end();
        if DEFINING.contains(&word) || head.ends_with("$:") || is_in_namespace(head) {
            return true;
        }
        let first_in_line = before[head.len()..].contains('\n') || head.is_empty();
        let last_in_line = after[..after.len() - next.len()].contains('\n') || next.is_empty();
        let begins = first_in_line || head.ends_with(['{', ',', ';', '}', ')', '/']);
        let goes_on = next.starts_with(['(', ':', '=', '?', '!', '<', ',', '}', ';'])
            && !next.starts_with("==")
            && !next.starts_with("=>");
        let listed = next.starts_with([',', '}']);
        begins && (goes_on || first_in_line && last_in_line) && (!listed || declares(head))
    })
}

/// Whether the name after `head` is one of `namespace Outer.Inner`.
fn is_in_namespace(head: &str) -> bool {
    let line = head.rsplit('\n').next().unwrap_or_default();
    let mut words = line.split_whitespace().rev();
    let outer = words.next().unwrap_or_default();
    outer.ends_with('.') && matches!(words.next(), Some("namespace" | "module"))
}

/// Whether the list that `head` ends in declares its names: `let a,`, `const {` and `enum E {`, and not `return {`.
fn declares(head: &str) -> bool {
    let line = |text: &str| {
        text.rsplit('\n')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let declaration = |text: &str| {
        let text = text.strip_prefix("export ").unwrap_or(text);
        ["const ", "let ", "var "]
            .iter()
            .any(|word| text.starts_with(word))
    };
    let open = head.rsplit_once('{');
    let open = open.filter(|(_, names)| !names.contains('}'));
    if let Some((statement, _)) = open {
        let statement = format!("{} ", line(statement.trim_end()));
        return declaration(&statement) && !statement.contains('=') || statement.contains("enum ");
    }
    declaration(&line(head))
}

/// Whether what follows `head` stands in the braces of an import, or of an export that names definitions.
pub fn is_imported(head: &str) -> bool {
    let Some((statement, names)) = head.rsplit_once('{') else {
        return false;
    };
    let statement = statement.trim_end();
    let statement = statement
        .strip_suffix("type")
        .unwrap_or(statement)
        .trim_end();
    let default = statement.rsplit('\n').next().unwrap_or_default();
    !names.contains(['}', ';', '='])
        && (statement.ends_with("import")
            || statement.ends_with("export")
            || default.trim_start().starts_with("import ") && default.ends_with(','))
}

/// Shows the server that is asked about no file one of each project it has.
pub fn show_any(session: &mut Session) -> Result<(), Failure> {
    let routes = session.routes()?;
    let Some(server) = session.default_server()? else {
        return Ok(());
    };
    let loads_all = routes.is_only_rust(&server) || session.is_rust_analyzer(&server)?;
    if !loads_all {
        let backend = session.backend_of(&server)?;
        let places = places_to_look_in(session, &server, Vec::new(), "", false)?;
        show(session, &backend, places.files, MAX_SHOWN);
    }
    Ok(())
}

/// The files that hold a name and may use it out of the sight of the server that is asked.
pub struct Uses {
    /// `None` when the server needs to be shown nothing, as rust-analyzer.
    server: Option<(String, lspctl::Backend)>,
    /// Components that it has read and understood.
    read: Vec<String>,
    /// It tells which files it reads, and nothing keeps it from knowing the uses in them.
    sound: bool,
    /// Files that it has read in projects without the definition.
    outside: Vec<String>,
    /// Files of the server that it was not shown.
    unshown: Vec<String>,
    /// Files that other servers answer for, or none.
    others: Vec<String>,
    /// Files in other projects than the one the server looks in.
    elsewhere: Vec<String>,
    /// The names that a use may stand under.
    names: Vec<String>,
    /// The scripts that hold one of them, for a symbol of a script.
    pub scripts: Vec<String>,
}

/// Shows the server of `file` the projects that may use what is called `name` in it. With `trust` what it reads by itself
/// need not be shown.
pub fn show_uses(
    session: &mut Session,
    file: &SourceFile,
    name: &str,
    trust: bool,
) -> Result<Uses, Failure> {
    let mut uses = Uses {
        server: None,
        read: Vec::new(),
        sound: false,
        outside: Vec::new(),
        unshown: Vec::new(),
        others: Vec::new(),
        elsewhere: Vec::new(),
        names: vec![name.to_owned()],
        scripts: Vec::new(),
    };
    if name.is_empty() || is_rust(&file.file) {
        return Ok(uses);
    }
    let routes = session.routes()?;
    let Some(server) = session.server_for(&file.file, &routes) else {
        return Ok(uses);
    };
    let mut holding = files_by_server(session, name, false, &routes)?;
    for name in other_names(file, name) {
        uses.names.push(name.to_owned());
        for (server, files) in files_by_server(session, name, false, &routes)? {
            let known = holding.entry(server).or_default();
            let new: Vec<_> = files
                .into_iter()
                .filter(|file| !known.contains(file))
                .collect();
            known.extend(new);
        }
    }
    let component = has_extension(&file.file, &COMPONENTS);
    // A script can use only what a component exports.
    let private = component && !file.snapshot.text().contains("export");
    holding.retain(|_, files| {
        files.retain(|file| !is_rust(file) && !(private && has_extension(file, &SCRIPTS)));
        !files.is_empty()
    });
    if component {
        // The Svelte server looks for uses only in the project of the component, whatever it is shown.
        let own = project_of(session.root(), &file.file);
        for files in holding.values_mut() {
            let (inside, outside) = std::mem::take(files)
                .into_iter()
                .partition(|file| project_of(session.root(), file) == own);
            *files = inside;
            uses.elsewhere.extend::<Vec<_>>(outside);
        }
    }
    let key = Some(server.clone());
    let own = holding.remove(&key).unwrap_or_default();
    let mut sources: BTreeSet<String> = own.iter().cloned().collect();
    let mut projects = by_project(session.root(), own);
    uses.others = holding.into_values().flatten().collect();
    let others = by_project(session.root(), uses.others.clone());
    let missing = |projects: &BTreeMap<_, _>| others.keys().any(|key| !projects.contains_key(key));
    if missing(&projects) {
        // A project may use the name only in files of the other servers. One of its own loads it.
        let mut any = files_by_server(session, "", false, &routes)?;
        let any = by_project(session.root(), any.remove(&key).unwrap_or_default());
        for (project, mut files) in any {
            if others.contains_key(&project) && !projects.contains_key(&project) {
                files.truncate(1);
                projects.insert(project, files);
            }
        }
    }
    let backend = session.backend_of(&server)?;
    sources.extend(uses.others.iter().cloned());
    if !component {
        let scripts = sources.iter().filter(|file| has_extension(file, &SCRIPTS));
        uses.scripts = scripts.cloned().collect();
    }
    let mut loaded = Loaded::new(file, name, sources);
    if trust {
        loaded.add_project_of(session, &backend, &file.file);
    }
    let mut shown = 0;
    for file in one_of_each_first(projects) {
        let time = session.has_time();
        let read = time && loaded.has_read(session, &backend, &file);
        let show = time && !read && shown < MAX_SHOWN && session.show(&backend, &file);
        if show {
            shown += 1;
            if trust {
                loaded.add_project_of(session, &backend, &file);
            }
        } else if !read {
            uses.unshown.push(file);
        }
    }
    let components = std::mem::take(&mut uses.others).into_iter();
    let (read, others): (Vec<_>, Vec<_>) = components.partition(|file| {
        let time = has_extension(file, &["svelte"]) && session.has_time();
        time && loaded.has_read(session, &backend, file) && understands(session, &backend, file)
    });
    uses.read = read;
    uses.sound = trust && !component && loaded.is_sound();
    uses.outside = loaded.outside;
    uses.others = others;
    uses.server = Some((server, backend));
    Ok(uses)
}

impl Uses {
    /// Shows the files that the answer, which names those in `known`, may have left out because the server does not know
    /// them. False when there are none, so that the answer stands.
    pub fn show_more(&mut self, session: &mut Session, known: &BTreeSet<String>) -> bool {
        self.unshown.retain(|file| !known.contains(file));
        let before = self.unshown.len();
        if let Some((_, backend)) = &self.server {
            self.unshown = show(
                session,
                backend,
                std::mem::take(&mut self.unshown),
                MAX_SHOWN_AGAIN,
            );
        }
        self.unshown.len() < before
    }

    /// Says which files that hold `name` were not shown and are not in `known`.
    pub fn unsearched(mut self, name: &str, known: &BTreeSet<String>) -> Option<String> {
        self.unshown.retain(|file| !known.contains(file));
        if self.unshown.is_empty() {
            return None;
        }
        Some(format!(
            "{name} stands in more files than are searched, among them {}: look there with `rg -w {name}`",
            named(&self.unshown)
        ))
    }

    /// The components that hold a use in `known` for a symbol of a script, and may hold more that the server does not know.
    pub fn half_known(&self, known: &BTreeSet<String>) -> Vec<String> {
        let half = |file: &&String| has_extension(file, &COMPONENTS) && known.contains(*file);
        self.others.iter().filter(half).cloned().collect()
    }

    /// Warns of the files that hold `name`, are not in `known`, and which the server was not shown, and gives them.
    pub fn warn_of_others(
        &self,
        session: &mut Session,
        name: &str,
        known: &BTreeSet<String>,
    ) -> Vec<String> {
        let Some((server, _)) = &self.server else {
            return Vec::new();
        };
        let unknown = |files: &[String]| self.unlisted(session.root(), files, known);
        let unread = unknown(&self.others);
        let elsewhere = unknown(&self.elsewhere);
        if !unread.is_empty() {
            let message = format!(
                "{server} names no use in {}, where {name} stands too and which it does not answer for: look there with `rg -w {name}`",
                named(&unread)
            );
            session.warn("other_languages", message);
        }
        warn_of_projects(session, server, name, &elsewhere);
        [unread, elsewhere].concat()
    }

    /// What the server has read and knows no use in, for an answer that names the files in `known`. It is no warning: an
    /// agent takes one for a gap in the list, and searches the text again. `whole`: all that may hold a use was read.
    pub fn searched(
        &self,
        session: &Session,
        name: &str,
        known: &BTreeSet<String>,
        whole: bool,
    ) -> Option<Value> {
        let (server, _) = self.server.as_ref()?;
        let unlisted = |files: &[String]| self.unlisted(session.root(), files, known);
        let read = unlisted(&self.read);
        // A component that the server does not understand may have more uses than those that it lists.
        let others = [&self.others[..], &self.elsewhere[..]].concat();
        let shown = self.unshown.iter().all(|file| known.contains(file));
        let whole = whole && shown && self.sound;
        let others = self.unlisted(session.root(), &others, &BTreeSet::new());
        let whole = whole && others.is_empty();
        let mut searched = json!({"name": name, "server": server, "whole": whole});
        let first = |files: &[String]| {
            let first = &files[..files.len().min(MAX_NAMED)];
            json!({"total": files.len(), "files": first})
        };
        if !read.is_empty() {
            searched["components"] = first(&read);
        }
        let outside = unlisted(&self.outside);
        if whole && !outside.is_empty() {
            searched["outside"] = first(&outside);
        }
        (whole || !read.is_empty()).then_some(searched)
    }

    /// Those of the files that hold one of the names and are not in `known`.
    fn unlisted(&self, root: &Path, files: &[String], known: &BTreeSet<String>) -> Vec<String> {
        // Git finds the name inside longer words too.
        let holds = |file: &String| {
            let text = std::fs::read(root.join(file)).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            let mut names = self.names.iter();
            text.is_empty() || names.any(|name| !mentions(&text, name, None).is_empty())
        };
        let files = files
            .iter()
            .filter(|file| !known.contains(*file) && holds(file));
        files.cloned().collect()
    }
}

pub fn warn_of_projects(session: &mut Session, server: &str, name: &str, files: &[String]) {
    if files.is_empty() {
        return;
    }
    let message = format!(
        "{server} looks for uses only in the project of the file, and {name} stands too in {}: look there with `rg -w {name}`",
        named(files)
    );
    session.warn("other_projects", message);
}

/// The files of other projects than that of `file` that import the name, and are not in `known`.
pub fn imported_elsewhere(
    session: &Session,
    file: &str,
    name: &str,
    known: &BTreeSet<String>,
) -> Result<Vec<String>, Failure> {
    let root = session.root();
    let own = project_of(root, file);
    let imports = |other: &String| {
        let text = std::fs::read(root.join(other)).unwrap_or_default();
        has_import(&String::from_utf8_lossy(&text), name)
    };
    let files = files_with_text(root, name, session.time_left())?.into_iter();
    let files = files.filter(|other| {
        let code = has_extension(other, &SCRIPTS) || has_extension(other, &COMPONENTS);
        code && !known.contains(other) && project_of(root, other) != own && imports(other)
    });
    Ok(files.collect())
}

/// Whether the name is imported, or taken from all of a package: `<ui.Name />`. Any other may be a variable or a type.
fn has_import(text: &str, name: &str) -> bool {
    words(text, name).any(|at| {
        let head = &text[..at];
        let before = head.trim_end();
        let before = before.strip_suffix("type").unwrap_or(before).trim_end();
        let of_package = head.strip_suffix('.');
        let of_package = of_package.map(|head| head.trim_end_matches(is_word));
        before.ends_with("import")
            || is_imported(head)
            || of_package.is_some_and(|head| head.ends_with('<'))
    })
}

/// What else a file that uses `name` may hold instead of it.
fn other_names<'a>(file: &'a SourceFile, name: &str) -> Vec<&'a str> {
    let mut names = Vec::new();
    if name == "constructor" {
        // It is called by the name of its class.
        let constructors = file.symbols.iter().filter(|symbol| symbol.name() == name);
        let classes = constructors.filter_map(|symbol| symbol.path.iter().rev().nth(1));
        names.extend(classes.map(String::as_str));
    }
    // Whoever imports a default export gives it a name of his own, but names the file.
    names.extend(default_export(file));
    names
}

/// What names the module in an import, when the file has a default export: its name, or that of the directory of an
/// `index`.
fn default_export(file: &SourceFile) -> Option<&str> {
    let text = file.snapshot.text();
    let forms = ["export default", "as default", "export =", "module.exports"];
    let exports = forms.iter().any(|form| text.contains(form));
    let path = Path::new(&file.file);
    let stem = path.file_stem().filter(|_| exports)?.to_str()?;
    if stem == "index" {
        return path.parent()?.file_name()?.to_str();
    }
    Some(stem)
}

/// The first of the files, and how many more there are.
pub fn named(files: &[String]) -> String {
    let (first, more) = files.split_at(files.len().min(MAX_NAMED));
    let mut named = first.join(", ");
    if !more.is_empty() {
        named.push_str(&format!(" and {} more", more.len()));
    }
    named
}

pub fn has_extension(file: &str, extensions: &[&str]) -> bool {
    let extension = Path::new(file).extension();
    let extension = extension.and_then(|extension| extension.to_str());
    extension.is_some_and(|extension| extensions.contains(&extension))
}

/// Rust uses no name of the other languages, nor they its.
pub fn is_rust(file: &str) -> bool {
    has_extension(file, &["rs"])
}

/// Shows the first `limit` files while there is time, and gives the others.
fn show(
    session: &mut Session,
    backend: &lspctl::Backend,
    files: Vec<String>,
    limit: usize,
) -> Vec<String> {
    let mut unshown = Vec::new();
    for (index, file) in files.into_iter().enumerate() {
        let shown = index < limit && session.has_time() && session.show(backend, &file);
        if !shown {
            unshown.push(file);
        }
    }
    unshown
}

fn by_project(root: &Path, files: Vec<String>) -> BTreeMap<String, VecDeque<String>> {
    let mut projects: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
    for file in files {
        let project = project_of(root, &file);
        projects.entry(project).or_default().push_back(file);
    }
    projects
}

/// One file of each project before the second of any.
fn one_of_each_first(mut projects: BTreeMap<String, VecDeque<String>>) -> Vec<String> {
    let mut files = Vec::new();
    while !projects.is_empty() {
        files.extend(projects.values_mut().filter_map(VecDeque::pop_front));
        projects.retain(|_, files| !files.is_empty());
    }
    files
}

fn one_file_each(projects: BTreeMap<String, VecDeque<String>>) -> Vec<String> {
    let files = projects.into_values();
    files.filter_map(|mut files| files.pop_front()).collect()
}

/// The nearest directory above the file that is a project; empty for the workspace itself.
pub fn project_of(root: &Path, file: &str) -> String {
    let parents = Path::new(file).ancestors().skip(1);
    let mut projects = parents.filter(|directory| {
        let directory = root.join(directory);
        let mut names = PROJECT_FILES.iter();
        names.any(|name| directory.join(name).is_file())
    });
    let project = projects.next().unwrap_or(Path::new(""));
    paths::shown(project)
}

/// The files that hold `text`, by the server that answers for them; `None` when none does. What git ignores is left out:
/// dependencies and builds.
fn files_by_server(
    session: &Session,
    text: &str,
    any_case: bool,
    routes: &Routes,
) -> Result<BTreeMap<Option<String>, Vec<String>>, Failure> {
    let mut by_server: BTreeMap<_, Vec<String>> = BTreeMap::new();
    for file in files_with(session.root(), text, any_case, routes, session.time_left())? {
        let server = routes.server_of(&file).map(str::to_owned);
        by_server.entry(server).or_default().push(file);
    }
    Ok(by_server)
}

/// The scripts and components that hold a name, those of each server together, and those that none answers for.
pub fn files_holding(
    session: &mut Session,
    name: &str,
) -> Result<(Vec<Vec<String>>, Vec<String>), Failure> {
    let routes = session.routes()?;
    let mut files = files_by_server(session, name, false, &routes)?;
    for files in files.values_mut() {
        files.retain(|file| !is_rust(file));
    }
    let others = files.remove(&None).unwrap_or_default();
    files.retain(|_, files| !files.is_empty());
    Ok((files.into_values().collect(), others))
}

fn files_with(
    root: &Path,
    text: &str,
    any_case: bool,
    routes: &Routes,
    time: Duration,
) -> Result<BTreeSet<String>, Failure> {
    if routes.extensions.is_empty() {
        return Ok(BTreeSet::new());
    }
    let extensions = routes.extensions.iter().map(|(extension, _)| extension);
    let mut patterns: BTreeSet<String> = extensions.map(|own| format!("*{own}")).collect();
    let web = || SCRIPTS.iter().chain(&COMPONENTS);
    if web().any(|web| patterns.contains(&format!("*.{web}"))) {
        // Those without a server use the names of the others too.
        patterns.extend(web().map(|web| format!("*.{web}")));
    }
    grep(root, text, any_case, &patterns, time)
}

/// The directories, relative to the workspace, of the projects that have Svelte components.
pub fn svelte_projects(root: &Path, time: Duration) -> Result<Vec<String>, Failure> {
    let files = grep(
        root,
        "",
        false,
        &BTreeSet::from(["*.svelte".to_owned()]),
        time,
    )?;
    let projects = by_project(root, files.into_iter().collect());
    Ok(projects.into_keys().collect())
}

/// Of what is counted of a line: nobody reads one of minified code.
const LONGEST_LINE: usize = 500;

const READ_OF_A_SEARCH: u64 = 4 * 1024 * 1024;

/// The Rust files that git does not ignore and that hold the text in any case. Not those in hidden directories and in
/// what cargo has built, where other checkouts of the project stand when there is no repository.
pub fn rust_files_with(
    root: &Path,
    text: &str,
    time: Duration,
) -> Result<BTreeSet<String>, Failure> {
    let mut files = grep(root, text, true, &BTreeSet::from(["*.rs".to_owned()]), time)?;
    files.retain(|file| {
        let mut directories = Path::new(file).ancestors().skip(1);
        directories.all(|directory| {
            let name = directory.file_name().unwrap_or_default();
            let hidden = name.as_encoded_bytes().starts_with(b".");
            !hidden && (name.is_empty() || !root.join(directory).join("CACHEDIR.TAG").is_file())
        })
    });
    Ok(files)
}

/// Every file that git does not ignore and that holds the text.
pub fn files_with_text(
    root: &Path,
    text: &str,
    time: Duration,
) -> Result<BTreeSet<String>, Failure> {
    // An exclusion alone is taken from the top of the repository.
    grep(root, text, false, &BTreeSet::from([".".to_owned()]), time)
}

/// The Svelte components of the name that git does not ignore.
pub fn components_named(session: &mut Session, name: &str) -> Result<BTreeSet<String>, Failure> {
    let served = session.routes()?.server_of("A.svelte").is_some();
    // What git gives a meaning to in a pattern.
    let is_pattern = name.contains(['*', '?', '[', ']', '\\', '/']);
    if !served || name.is_empty() || is_pattern {
        return Ok(BTreeSet::new());
    }
    let files = BTreeSet::from([format!(":(glob)**/{name}.svelte")]);
    grep(session.root(), "", false, &files, session.time_left())
}

/// What a component is called where it is used, by its file.
pub fn component_name(file: &str) -> Option<&str> {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.strip_suffix(".svelte")
}

fn grep(
    root: &Path,
    text: &str,
    any_case: bool,
    patterns: &BTreeSet<String>,
    time: Duration,
) -> Result<BTreeSet<String>, Failure> {
    let grep = |scope: &[&str]| {
        let mut git = Command::new("git");
        // A repository may name a program for git to run here.
        git.args(["-c", "core.fsmonitor=false", "grep"]).args(scope);
        // `-a`, because `.gitattributes` may call generated code binary.
        git.args(["-lzaF", "--no-color", "--no-full-name"]);
        git.arg(if any_case { "-i" } else { "--no-ignore-case" });
        git.args(["-e", text, "--"]);
        // Not `:(icase)`: with it git 2.56 finds nothing from a directory two levels below the repository.
        git.args(patterns);
        git.arg(":(exclude,glob)**/node_modules/**");
        if scope.contains(&"--no-index") {
            // What a repository around it ignores does not matter.
            git.env("GIT_CEILING_DIRECTORIES", root.parent().unwrap_or(root));
        }
        output(git.current_dir(root), time)
    };
    let mut above = root.ancestors();
    let submodules = above.any(|directory| directory.join(".gitmodules").is_file());
    let mut found = grep(&["--untracked", "--no-recurse-submodules"]);
    // In a directory that the repository around it ignores git finds nothing.
    let ignored = found.as_ref().is_ok_and(Vec::is_empty) && is_ignored(root, time);
    if found.is_err() || ignored {
        // Not in a repository, or no part of it.
        found = grep(&["--no-index", "--exclude-standard"]);
    } else if submodules {
        // Git does not take both in one search.
        found = found.and_then(|own| Ok([own, grep(&["--recurse-submodules"])?].concat()));
    }
    let found = found.map_err(|reason| {
        let message = format!("cannot search the files of the workspace with git: {reason}");
        Failure::new("text_search_failed", Exit::Unavailable, message)
    })?;
    let names = found.split(|byte| *byte == 0);
    Ok(names
        .filter(|name| !name.is_empty())
        .filter_map(|name| String::from_utf8(name.to_vec()).ok())
        .collect())
}

fn is_ignored(root: &Path, time: Duration) -> bool {
    let mut git = Command::new("git");
    // It prints what is ignored of the paths it is given.
    git.args(["-c", "core.fsmonitor=false", "check-ignore", "."]);
    let told = output(git.current_dir(root), time);
    told.is_ok_and(|told| !told.is_empty())
}

/// How many bytes a search for the whole word prints, with the file and the number of each line, or with `count` for each
/// file how many lines it has; not more than `most`.
pub fn size_of_text_search(
    root: &Path,
    name: &str,
    scope: Option<&str>,
    count: bool,
    most: u64,
    time: Duration,
) -> Result<u64, String> {
    let mut git = Command::new("git");
    git.args(["-c", "core.fsmonitor=false", "grep"]);
    // Never what git ignores: an agent's search leaves that out too.
    git.args(if enclosing_workspace(root).is_some() {
        ["--untracked", "--no-recurse-submodules"]
    } else {
        ["--no-index", "--exclude-standard"]
    });
    git.arg(if count { "-c" } else { "-n" });
    git.args(["-wIF", "--no-color", "--no-full-name", "--no-ignore-case"]);
    git.args(["-e", name, "--"]);
    git.arg(scope.map_or_else(|| ".".to_owned(), |scope| format!(":(literal){scope}")));
    git.arg(":(exclude,glob)**/node_modules/**");
    let found = first_of_output(git.current_dir(root), READ_OF_A_SEARCH, time)?;
    let lines = found.split_inclusive(|byte| *byte == b'\n');
    let size: u64 = lines.map(|line| line.len().min(LONGEST_LINE) as u64).sum();
    Ok(size.min(most))
}

/// Those of the files that are no part of the project for git: it ignores them, or they are of another repository that
/// stands within this one. None when git cannot tell.
pub fn left_out_by_git(root: &Path, files: &BTreeSet<&str>, time: Duration) -> BTreeSet<String> {
    let list = |which: &[&str]| {
        let mut git = Command::new("git");
        git.args([
            "-c",
            "core.fsmonitor=false",
            "--literal-pathspecs",
            "ls-files",
            "-z",
        ]);
        git.args(which).arg("--").args(files);
        output(git.current_dir(root), time)
    };
    let own = list(&["--cached", "--recurse-submodules"]);
    let own = own.and_then(|own| Ok([own, list(&["--others", "--exclude-standard"])?].concat()));
    let Ok(own) = own else {
        return BTreeSet::new();
    };
    let own: BTreeSet<&[u8]> = own.split(|byte| *byte == 0).collect();
    let others = files.iter().filter(|file| !own.contains(file.as_bytes()));
    others.map(|file| (*file).to_owned()).collect()
}

/// The directory of the repository itself for one of its worktrees, so that these count as one project.
pub fn main_repository(root: &Path, time: Duration) -> PathBuf {
    let mut git = Command::new("git");
    git.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let own = output(git.current_dir(root), time).ok();
    let own = own.and_then(|own| String::from_utf8(own).ok());
    let own = own.map(|own| PathBuf::from(own.trim_end_matches('\n')));
    let own = own.filter(|own| own.ends_with(".git"));
    let main = own.and_then(|own| paths::canonical(own.parent()?).ok());
    main.unwrap_or_else(|| root.to_owned())
}

/// What git prints, unless it fails or takes too long.
pub fn output(git: &mut Command, time: Duration) -> Result<Vec<u8>, String> {
    first_of_output(git, u64::MAX, time)
}

/// The same, but not more than the first `most` bytes.
pub fn first_of_output(git: &mut Command, most: u64, time: Duration) -> Result<Vec<u8>, String> {
    git.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = git.spawn().map_err(|error| error.to_string())?;
    let (sender, receiver) = mpsc::channel();
    let pipes = child.stdout.take().zip(child.stderr.take());
    std::thread::spawn(move || {
        let (mut found, mut told) = (Vec::new(), String::new());
        let read = pipes.map(|(stdout, mut stderr)| {
            // This closes the pipe, which ends a git that has more to say.
            let read = stdout.take(most).read_to_end(&mut found);
            read.and_then(|_| stderr.read_to_string(&mut told))
        });
        let _ = sender.send((read, found, told));
    });
    let received = receiver.recv_timeout(time);
    if received.is_err() {
        // It may have ended by itself just now.
        let _ = child.kill();
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    let (_, found, told) = received.map_err(|_| "it takes too long".to_owned())?;
    // 1 says that there is no match.
    match status.code() {
        Some(0 | 1) => Ok(found),
        _ if found.len() as u64 == most => Ok(found),
        _ => Err(told.trim().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes(extensions: &[(&str, &str)]) -> Routes {
        Routes {
            default: None,
            extensions: extensions
                .iter()
                .map(|(extension, server)| ((*extension).to_owned(), (*server).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn the_longest_extension_names_the_server() {
        let routes = routes(&[
            (".ts", "scripts"),
            (".svelte.ts", "svelte"),
            (".rs", "rust"),
        ]);
        assert_eq!(routes.server_of("a/b.ts"), Some("scripts"));
        assert_eq!(routes.server_of("a/B.Svelte.TS"), Some("svelte"));
        assert_eq!(routes.server_of("a/ts"), None);
    }

    #[test]
    fn the_default_server_is_left_out_only_where_it_has_no_file_and_another_has() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        git(root, &["init", "--quiet"]);
        let routes = Routes {
            default: Some("rust".to_owned()),
            ..routes(&[(".rs", "rust"), (".svelte", "svelte"), (".ts", "scripts")])
        };
        let default = || routes.default_in(root, Duration::from_secs(10)).unwrap();
        assert_eq!(default(), "rust");
        for (files, expected) in [
            (&["a.svelte"][..], "svelte"),
            (&["a.ts", "b.ts"], "scripts"),
            (&["c.rs"], "rust"),
        ] {
            for file in files {
                std::fs::write(root.join(file), "text\n").unwrap();
            }
            assert_eq!(default(), expected);
        }
    }

    #[test]
    fn each_project_is_shown_a_file_before_any_is_shown_two() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for project in ["a", "a/inner", "b"] {
            std::fs::create_dir_all(root.join(project)).unwrap();
            let file = PROJECT_FILES[usize::from(project == "b")];
            std::fs::write(root.join(project).join(file), "{}").unwrap();
        }
        let files = ["a/1", "a/2", "a/src/3", "a/inner/4", "b/5", "6"].map(str::to_owned);
        let projects = by_project(root, files.into());
        assert_eq!(projects.len(), 4);
        assert_eq!(
            one_of_each_first(projects),
            ["6", "a/1", "a/inner/4", "b/5", "a/2", "a/src/3"]
        );
    }

    fn git(root: &Path, arguments: &[&str]) {
        let mut git = Command::new("git");
        let user = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "protocol.file.allow=always",
        ];
        let ended = git
            .args(user)
            .args(arguments)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            ended.status.success(),
            "{}",
            String::from_utf8_lossy(&ended.stderr)
        );
    }

    fn found(root: &Path, text: &str, any_case: bool) -> Vec<String> {
        let routes = routes(&[(".ts", "scripts")]);
        let found = files_with(root, text, any_case, &routes, Duration::from_secs(60));
        found.unwrap().into_iter().collect()
    }

    #[test]
    fn text_is_searched_with_and_without_a_repository() {
        for repository in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            std::fs::write(root.join(".gitattributes"), "*.ts binary\n").unwrap();
            if repository {
                git(root, &["init", "--quiet"]);
                git(root, &["config", "color.ui", "always"]);
            }
            for (file, text) in [
                ("deep/down/a.ts", "Name"),
                ("deep/down/я b.ts", "a name"),
                ("deep/down/c.ts", "other"),
                ("deep/down/d.rs", "Name"),
                ("deep/down/x.tsx", "Name"),
                ("deep/down/node_modules/e.ts", "Name"),
                ("deep/down/built/f.ts", "Name"),
                ("deep/down/.gitignore", "built\n"),
            ] {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            for below in ["", "deep", "deep/down"] {
                let files = |names: &[&str]| -> Vec<String> {
                    let full = names.iter().map(|name| format!("deep/down/{name}"));
                    full.map(|name| name[below.len()..].trim_start_matches('/').to_owned())
                        .collect()
                };
                let root = root.join(below);
                assert_eq!(
                    found(&root, "Name", false),
                    files(&["a.ts", "x.tsx"]),
                    "{repository} {below}"
                );
                assert_eq!(
                    found(&root, "Name", true),
                    files(&["a.ts", "x.tsx", "я b.ts"]),
                    "{repository} {below}"
                );
                assert_eq!(found(&root, "-e", true), [""; 0], "{repository} {below}");
            }
        }
    }

    #[test]
    fn a_text_search_has_the_size_of_what_it_prints() {
        for repository in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            if repository {
                git(root, &["init", "--quiet"]);
            }
            let long = format!("krate {}\n", "x".repeat(2 * LONGEST_LINE));
            for (file, text) in [
                ("a.rs", "a\n  krate()\nkrates\n"),
                ("b.md", "Krate, krate"),
                ("c.js", &long),
                (".gitignore", "built.js\n"),
                ("built.js", "krate ignored\n"),
            ] {
                std::fs::write(root.join(file), text).unwrap();
            }
            let size = |name: &str, scope, count, most| {
                size_of_text_search(root, name, scope, count, most, Duration::from_secs(10))
            };
            let lines = "a.rs:2:  krate()\nb.md:1:Krate, krate\n".len() + LONGEST_LINE;
            let whole = size("krate", None, false, u64::MAX);
            assert_eq!(whole, Ok(lines as u64), "{repository}");
            assert_eq!(size("krate", None, false, 100), Ok(100), "{repository}");
            let one = size("krate", Some("a.rs"), false, u64::MAX);
            assert_eq!(one, Ok("a.rs:2:  krate()\n".len() as u64), "{repository}");
            let counted = size("krate", None, true, u64::MAX);
            let counts = "a.rs:1\nb.md:1\nc.js:1\n".len();
            assert_eq!(counted, Ok(counts as u64), "{repository}");
            for none in ["nothing", "-e", "ignored"] {
                assert_eq!(size(none, None, false, 9), Ok(0), "{none} {repository}");
            }
        }
    }

    #[test]
    fn a_search_with_too_much_to_say_is_cut_and_ended() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        git(root, &["init", "--quiet"]);
        std::fs::write(root.join("a.txt"), "name\n".repeat(200_000)).unwrap();
        let mut search = Command::new("git");
        search
            .args(["grep", "--untracked", "name"])
            .current_dir(root);
        let found = first_of_output(&mut search, 1_000, Duration::from_secs(10)).unwrap();
        assert_eq!(found.len(), 1_000);
    }

    #[test]
    fn a_worktree_belongs_to_its_repository() {
        let directory = tempfile::tempdir().unwrap();
        let root = paths::canonical(directory.path()).unwrap();
        let time = Duration::from_secs(10);
        assert_eq!(main_repository(&root, time), root);
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "--quiet"]);
        let commit = ["-c", "user.name=a", "-c", "user.email=a@b", "commit"];
        git(
            &main,
            &[&commit[..], &["--quiet", "--allow-empty", "-m", "a"]].concat(),
        );
        git(&main, &["worktree", "add", "--quiet", "../other"]);
        for own in [&main, &root.join("other")] {
            assert_eq!(main_repository(own, time), main);
        }
    }

    #[test]
    fn text_is_searched_in_submodules_too() {
        let directory = tempfile::tempdir().unwrap();
        let (root, module) = (
            directory.path().join("root"),
            directory.path().join("module"),
        );
        for repository in [&root, &module] {
            std::fs::create_dir(repository).unwrap();
            git(repository, &["init", "--quiet"]);
        }
        std::fs::write(module.join("a.ts"), "Name").unwrap();
        git(&module, &["add", "a.ts"]);
        git(&module, &["commit", "--quiet", "-m", "a"]);
        git(&root, &["submodule", "--quiet", "add", "../module", "sub"]);
        std::fs::write(root.join("new.ts"), "Name").unwrap();
        assert_eq!(found(&root, "Name", false), ["new.ts", "sub/a.ts"]);

        // In a workspace below the top of the repository.
        git(
            &root,
            &["submodule", "--quiet", "add", "../module", "deep/sub"],
        );
        assert_eq!(found(&root.join("deep"), "Name", false), ["sub/a.ts"]);
    }

    #[test]
    fn text_is_searched_in_a_directory_that_the_repository_ignores() {
        let directory = tempfile::tempdir().unwrap();
        let root = paths::canonical(directory.path()).unwrap();
        git(&root, &["init", "--quiet"]);
        std::fs::write(root.join(".gitignore"), "/tmp\n").unwrap();
        let own = root.join("tmp/own");
        std::fs::create_dir_all(own.join("built")).unwrap();
        std::fs::write(own.join(".gitignore"), "built\n").unwrap();
        for file in ["a.ts", "built/b.ts"] {
            std::fs::write(own.join(file), "Name").unwrap();
        }
        assert_eq!(found(&own, "Name", false), ["a.ts"]);
        assert_eq!(found(&root, "Name", false), [""; 0]);
    }

    #[test]
    fn a_definition_is_told_from_a_use() {
        for text in [
            "export class f {}",
            "function* f() {}",
            "async f() {}",
            "class A {\n  f(): void {}\n}",
            "class A { @on() f = 1; #f = 2 }",
            "class A {\n  f\n  g\n}",
            "function a() {}\nlet b, f, g;",
            "enum E { f, g }",
            "let a = 1, f = 2;",
            "const { f } = a;",
            "import { a } from \"b\";\nconst { f } = a;",
            "return {\n  f: 1,\n};",
            "let a, f, g;",
            "export enum E {\n  a,\n  f,\n}",
            "$: f = 1;",
            "f.g();\nvar f;",
            "a = { 'f': 1 }",
        ] {
            assert!(may_define(text, "f", true), "{text}");
        }
        for text in [
            "import { f } from \"a\";",
            "import {\n  a,\n  f,\n} from \"a\";",
            "import type { f } from \"a\";",
            "import a, { f } from \"a\";",
            "export { f } from \"a\";",
            "new f();",
            "a.f();",
            "let a: f = g(f);",
            "class A extends f {}",
            "const a = { f, b: 1 };",
            "a({ b, f });",
            "class of {}",
            "f == 1",
        ] {
            assert!(!may_define(text, "f", true), "{text}");
        }
        assert!(may_define("class UserService {}", "user", false));
        assert!(!may_define("new UserService()", "user", false));
        assert!(may_define("class Я {}", "я", false));
    }

    #[cfg(unix)]
    #[test]
    fn a_search_that_takes_too_long_is_ended() {
        let mut slow = Command::new("sleep");
        let ended = output(slow.arg("60"), Duration::from_millis(10));
        assert_eq!(ended, Err("it takes too long".to_owned()));
    }
}
