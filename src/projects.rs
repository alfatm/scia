//! Which servers a search has to ask, and what they have to be shown first.
//!
//! rust-analyzer loads the whole workspace when it starts. A TypeScript server knows only the projects of the files it
//! was shown: asked for a symbol before, one refuses and another says that there is none. So the files that hold the name
//! as text are shown first. They also tell which of several servers may know it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::backend::{Session, SourceFile};
use crate::output::{Exit, Failure};

/// How many files are shown to one server before a question.
const MAX_SHOWN: usize = 20;
/// How many more when the answer leaves out files that hold the name. The backend keeps 128 open.
const MAX_SHOWN_AGAIN: usize = 80;
/// Why an answer lacks something when not all that hold the name could be shown.
pub const PROJECTS_NOT_SEARCHED: &str = "projects_not_searched";
/// How many files a warning names.
const MAX_NAMED: usize = 3;

/// What makes a directory a project of its own to the TypeScript and Svelte servers.
const PROJECT_FILES: [&str; 2] = ["tsconfig.json", "jsconfig.json"];

/// What the servers of component files read too.
const SCRIPTS: [&str; 8] = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];

/// The configured servers and the files each answers for.
#[derive(Debug, Clone)]
pub struct Routes {
    /// The server for questions that name no file.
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

    /// Whether the server answers for Rust files alone. Only rust-analyzer does, and it need not be started to know.
    fn is_only_rust(&self, server: &str) -> bool {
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

/// One server a search asks.
pub struct Searched {
    pub name: String,
    pub backend: lspctl::Backend,
    pub rust_analyzer: bool,
    /// Whether only its own files count: several servers may know the symbols of one file.
    pub own_files: bool,
    /// Whether each project that holds the name was shown.
    pub all: bool,
}

/// The names of the servers that may know a symbol whose name holds `name`, the default one first, with their files that
/// do.
pub fn servers_for(
    session: &mut Session,
    name: &str,
) -> Result<Vec<(String, Vec<String>)>, Failure> {
    let routes = session.routes()?;
    let only = session.chosen_server().map(str::to_owned);
    let first = only.clone().or_else(|| routes.default.clone());
    let mut others = routes.extensions.iter().map(|(_, server)| server);
    let several = only.is_none() && others.any(|server| Some(server) != first.as_ref());
    let rust = |server: &String| routes.is_only_rust(server);
    let mut by_server = BTreeMap::new();
    // rust-analyzer alone needs no text search.
    if several || !first.as_ref().is_some_and(rust) {
        by_server = files_or_warning(session, name, true, &routes);
    }
    let mut servers = Vec::new();
    if let Some(first) = first {
        let files = by_server.remove(&first).unwrap_or_default();
        servers.push((first, files));
    }
    if several {
        servers.extend(by_server);
    }
    Ok(servers)
}

/// Shows the server the projects to look in. `None` when it has no file at all and is not the only one.
pub fn prepare(
    session: &mut Session,
    server: String,
    files: Vec<String>,
    own_files: bool,
) -> Result<Option<Searched>, Failure> {
    let rust_analyzer = session.is_rust_analyzer(&server)?;
    let backend = session.backend_of(&server)?;
    let mut all = true;
    if !rust_analyzer {
        let files = if files.is_empty() {
            // The server may match the name in a way text does not, so it needs some file of each project.
            let routes = session.routes()?;
            let mut any = files_or_warning(session, "", false, &routes);
            any.remove(&server).unwrap_or_default()
        } else {
            files
        };
        if files.is_empty() && own_files {
            return Ok(None);
        }
        let projects = by_project(session.root(), files);
        all = projects.len() <= MAX_SHOWN;
        let rest = show(session, &backend, one_of_each_first(projects), MAX_SHOWN);
        all &= rest.is_empty() || session.has_time();
    }
    Ok(Some(Searched {
        name: server,
        backend,
        rust_analyzer,
        own_files,
        all,
    }))
}

/// Shows the server that is asked about no file one of each project it has.
pub fn show_any(session: &mut Session) -> Result<(), Failure> {
    let routes = session.routes()?;
    let server = session.chosen_server().or(routes.default.as_deref());
    if let Some(server) = server.map(str::to_owned) {
        prepare(session, server, Vec::new(), false)?;
    }
    Ok(())
}

/// The files that hold a name and may use it out of the sight of the server that is asked.
pub struct Uses {
    /// `None` when the server needs to be shown nothing, as rust-analyzer.
    server: Option<(String, lspctl::Backend)>,
    /// Files of the server that it was not shown.
    unshown: Vec<String>,
    /// Files of other servers, and whether their project was shown.
    others: Vec<(String, bool)>,
    /// Files in other projects than the one the server looks in.
    elsewhere: Vec<String>,
}

/// Shows the server of `file` the projects that may use what is called `name` in it.
pub fn show_uses(session: &mut Session, file: &SourceFile, name: &str) -> Result<Uses, Failure> {
    let mut uses = Uses {
        server: None,
        unshown: Vec::new(),
        others: Vec::new(),
        elsewhere: Vec::new(),
    };
    if name.is_empty() || is_rust(&file.file) {
        return Ok(uses);
    }
    let routes = session.routes()?;
    let Some(server) = session.server_for(&file.file, &routes) else {
        return Ok(uses);
    };
    let mut holding = files_by_server(session, name, false, &routes)?;
    // Whoever imports a default export gives it a name of his own, but names the file.
    if let Some(module) = default_export(file) {
        for (server, files) in files_by_server(session, module, false, &routes)? {
            let known = holding.entry(server).or_default();
            let new: Vec<_> = files
                .into_iter()
                .filter(|file| !known.contains(file))
                .collect();
            known.extend(new);
        }
    }
    holding.retain(|_, files| {
        files.retain(|file| !is_rust(file));
        !files.is_empty()
    });
    if !has_extension(&file.file, &SCRIPTS) {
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
    let mut projects = by_project(session.root(), holding.remove(&server).unwrap_or_default());
    let others = by_project(session.root(), holding.into_values().flatten().collect());
    let missing = |projects: &BTreeMap<_, _>| others.keys().any(|key| !projects.contains_key(key));
    if missing(&projects) {
        // A project may use the name only in files of the other servers. One of its own loads it.
        let mut any = files_by_server(session, "", false, &routes)?;
        let any = by_project(session.root(), any.remove(&server).unwrap_or_default());
        for (project, mut files) in any {
            if others.contains_key(&project) && !projects.contains_key(&project) {
                files.truncate(1);
                projects.insert(project, files);
            }
        }
    }
    for (project, files) in others {
        let loaded = projects.contains_key(&project);
        uses.others
            .extend(files.into_iter().map(|file| (file, loaded)));
    }
    let backend = session.backend_of(&server)?;
    uses.unshown = show(session, &backend, one_of_each_first(projects), MAX_SHOWN);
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

    /// Warns of the files that hold `name`, are not in `known`, and which the server does not look into. In a project that is
    /// loaded it has read the scripts itself, whoever answers for them.
    pub fn warn_of_others(&self, session: &mut Session, name: &str, known: &BTreeSet<String>) {
        let Some((server, _)) = &self.server else {
            return;
        };
        let unread = self.others.iter().filter(|(file, loaded)| {
            !known.contains(file) && !(*loaded && has_extension(file, &SCRIPTS))
        });
        let unread: Vec<String> = unread.map(|(file, _)| file.clone()).collect();
        if !unread.is_empty() {
            let message = format!(
                "{server} names no use in {}, where {name} stands too and which another server answers for: look there with `rg -w {name}`",
                named(&unread)
            );
            session.warn("other_languages", message);
        }
        let elsewhere = self.elsewhere.iter().filter(|file| !known.contains(*file));
        let elsewhere: Vec<String> = elsewhere.cloned().collect();
        if !elsewhere.is_empty() {
            let message = format!(
                "{server} looks for uses only in the project of the file, and {name} stands too in {}: look there with `rg -w {name}`",
                named(&elsewhere)
            );
            session.warn("other_projects", message);
        }
    }
}

/// What names the module in an import, when the file has a default export: its name, or that of the directory of an
/// `index`.
fn default_export(file: &SourceFile) -> Option<&str> {
    let text = file.snapshot.text();
    let exports = text.contains("export default") || text.contains("as default");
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

fn has_extension(file: &str, extensions: &[&str]) -> bool {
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

/// The nearest directory above the file that is a project; empty for the workspace itself.
fn project_of(root: &Path, file: &str) -> String {
    let parents = Path::new(file).ancestors().skip(1);
    let mut projects = parents.filter(|directory| {
        let directory = root.join(directory);
        let mut names = PROJECT_FILES.iter();
        names.any(|name| directory.join(name).is_file())
    });
    let project = projects.next().unwrap_or(Path::new(""));
    project.to_string_lossy().into_owned()
}

/// `files_by_server` for a search, which without them still knows what the server has loaded.
fn files_or_warning(
    session: &mut Session,
    text: &str,
    any_case: bool,
    routes: &Routes,
) -> BTreeMap<String, Vec<String>> {
    files_by_server(session, text, any_case, routes).unwrap_or_else(|failure| {
        let message = format!(
            "only what the servers have loaded is searched, and only with the default one: {}",
            failure.message
        );
        session.warn(failure.code, message);
        BTreeMap::new()
    })
}

/// The files that hold `text`, by the server that answers for them. What git ignores is left out: dependencies and builds.
fn files_by_server(
    session: &Session,
    text: &str,
    any_case: bool,
    routes: &Routes,
) -> Result<BTreeMap<String, Vec<String>>, Failure> {
    let mut by_server: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files_with(session.root(), text, any_case, routes, session.time_left())? {
        if let Some(server) = routes.server_of(&file) {
            by_server.entry(server.to_owned()).or_default().push(file);
        }
    }
    Ok(by_server)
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
    let grep = |scope: &[&str]| {
        let mut git = Command::new("git");
        // A repository may name a program for git to run here.
        git.args(["-c", "core.fsmonitor=false", "grep"]).args(scope);
        git.args(["-lzIF", "--no-color", "--no-full-name"]);
        git.arg(if any_case { "-i" } else { "--no-ignore-case" });
        git.args(["-e", text, "--"]);
        // Not `:(icase)`: with it git 2.56 finds nothing from a directory two levels below the repository.
        git.args(
            routes
                .extensions
                .iter()
                .map(|(extension, _)| format!("*{extension}")),
        );
        git.arg(":(exclude,glob)**/node_modules/**");
        output(git.current_dir(root), time)
    };
    let mut found = grep(&["--untracked", "--no-recurse-submodules"]);
    if found.is_err() {
        // Not in a repository.
        found = grep(&["--no-index", "--exclude-standard"]);
    }
    let mut found = found.map_err(|reason| {
        let message = format!("cannot search the files of the workspace with git: {reason}");
        Failure::new("text_search_failed", Exit::Unavailable, message)
    })?;
    let submodules = root.join(".gitmodules").is_file();
    if submodules {
        // Git does not take both in one search.
        found.extend(grep(&["--recurse-submodules"]).unwrap_or_default());
    }
    let names = found.split(|byte| *byte == 0);
    Ok(names
        .filter(|name| !name.is_empty())
        .filter_map(|name| String::from_utf8(name.to_vec()).ok())
        .collect())
}

/// What `git grep` prints, unless it fails or takes too long.
fn output(git: &mut Command, time: Duration) -> Result<Vec<u8>, String> {
    git.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = git.spawn().map_err(|error| error.to_string())?;
    let (sender, receiver) = mpsc::channel();
    let pipes = child.stdout.take().zip(child.stderr.take());
    std::thread::spawn(move || {
        let (mut found, mut told) = (Vec::new(), String::new());
        let read = pipes.map(|(mut stdout, mut stderr)| {
            let read = stdout.read_to_end(&mut found);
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
            if repository {
                git(root, &["init", "--quiet"]);
                git(root, &["config", "color.ui", "always"]);
            }
            for (file, text) in [
                ("deep/down/a.ts", "Name"),
                ("deep/down/я b.ts", "a name"),
                ("deep/down/c.ts", "other"),
                ("deep/down/d.rs", "Name"),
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
                    files(&["a.ts"]),
                    "{repository} {below}"
                );
                assert_eq!(
                    found(&root, "Name", true),
                    files(&["a.ts", "я b.ts"]),
                    "{repository} {below}"
                );
                assert_eq!(found(&root, "-e", true), [""; 0], "{repository} {below}");
            }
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
    }

    #[test]
    fn a_search_that_takes_too_long_is_ended() {
        let mut slow = Command::new("sleep");
        let ended = output(slow.arg("60"), Duration::from_millis(10));
        assert_eq!(ended, Err("it takes too long".to_owned()));
    }
}
