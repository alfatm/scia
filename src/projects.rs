//! Which servers a search has to ask, and what they have to be shown first.
//!
//! rust-analyzer loads the whole workspace when it starts. A TypeScript server knows only the projects of the files it
//! was shown: asked for a symbol before, one refuses and another says that there is none. So the files that hold the name
//! as text are shown first. They also tell which of several servers may know it.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::backend::Session;
use crate::output::{Exit, Failure};

/// How many files are shown to one server for one question.
const MAX_SHOWN: usize = 20;
/// Why an answer lacks something when there are more projects than are shown.
pub const PROJECTS_NOT_SEARCHED: &str = "projects_not_searched";
/// How many files a warning names.
const MAX_NAMED: usize = 3;

/// What makes a directory a project of its own to the TypeScript and Svelte servers.
const PROJECT_FILES: [&str; 2] = ["tsconfig.json", "jsconfig.json"];

/// Rust uses no name of the other languages, nor they its; and the servers of component files read scripts too.
const NOT_MISSED: [&str; 9] = ["rs", "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];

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
}

/// The servers that may know a symbol whose name holds `name`, each shown the projects to look in; and whether that is
/// all of them.
pub fn servers_for(session: &mut Session, name: &str) -> Result<(Vec<Searched>, bool), Failure> {
    let routes = session.routes()?;
    let only = session.chosen_server().map(str::to_owned);
    let first = only.clone().or_else(|| routes.default.clone());
    let mut others = routes.extensions.iter().map(|(_, server)| server);
    let several = only.is_none() && others.any(|server| Some(server) != first.as_ref());
    let first_is_rust_analyzer = match &first {
        Some(server) => session.is_rust_analyzer(server)?,
        None => false,
    };
    let mut by_server = BTreeMap::new();
    // rust-analyzer alone needs no text search.
    if several || !first_is_rust_analyzer {
        by_server = files_by_server(session, name, true, &routes)?;
    }
    if let Some(server) = &first {
        by_server.entry(server.clone()).or_default();
    }
    if !several {
        by_server.retain(|server, _| Some(server) == first.as_ref());
    }

    let own_files = by_server.len() > 1;
    let mut searched = Vec::new();
    let mut all = true;
    for (server, files) in by_server {
        let known = match session.is_rust_analyzer(&server) {
            Err(failure) if Some(&server) != first.as_ref() => {
                let message = format!("{server}, which may know more: {}", failure.message);
                session.warn("server_not_searched", message);
                all = false;
                continue;
            }
            known => known?,
        };
        let backend = session.backend_of(&server)?;
        if !known {
            let files = if files.is_empty() {
                // The server may match the name in a way text does not, so it needs some file of each project.
                let mut any = files_by_server(session, "", false, &routes)?;
                any.remove(&server).unwrap_or_default()
            } else {
                files
            };
            if files.is_empty() && own_files {
                continue;
            }
            all &= show(session, &backend, files);
        }
        searched.push(Searched {
            name: server,
            backend,
            rust_analyzer: known,
            own_files,
        });
    }
    Ok((searched, all))
}

/// Shows the server of `file` the other files that hold `name`, so that it knows the projects that may use it. False when
/// there are more projects than are shown.
pub fn show_uses(session: &mut Session, file: &str, name: &str) -> Result<bool, Failure> {
    let routes = session.routes()?;
    let Some(server) = session.server_for(file, &routes) else {
        return Ok(true);
    };
    let rust_analyzer = session.is_rust_analyzer(&server)?;
    if rust_analyzer {
        return Ok(true);
    }
    let files = files_by_server(session, name, false, &routes)?
        .remove(&server)
        .unwrap_or_default();
    let backend = session.backend_of(&server)?;
    Ok(show(session, &backend, files))
}

/// Shows the server that is asked about no file one of each project it has.
pub fn show_any(session: &mut Session) -> Result<(), Failure> {
    let routes = session.routes()?;
    let server = session.chosen_server().or(routes.default.as_deref());
    let Some(server) = server.map(str::to_owned) else {
        return Ok(());
    };
    let rust_analyzer = session.is_rust_analyzer(&server)?;
    if !rust_analyzer {
        let mut files = files_by_server(session, "", false, &routes)?;
        let backend = session.backend_of(&server)?;
        show(session, &backend, files.remove(&server).unwrap_or_default());
    }
    Ok(())
}

/// Warns of the files of other servers that hold `name` and are not in `known`: a language server does not follow a symbol
/// into a language it cannot read.
pub fn warn_of_others(
    session: &mut Session,
    file: &str,
    name: &str,
    known: impl Fn(&str) -> bool,
) -> Result<(), Failure> {
    let routes = session.routes()?;
    let Some(server) = session.server_for(file, &routes) else {
        return Ok(());
    };
    let rust_analyzer = session.is_rust_analyzer(&server)?;
    if rust_analyzer || name.is_empty() {
        return Ok(());
    }
    let mut missed = Vec::new();
    for (other, files) in files_by_server(session, name, false, &routes)? {
        if other != server {
            let unread = files
                .into_iter()
                .filter(|file| !has_extension(file, &NOT_MISSED));
            missed.extend(unread.filter(|file| !known(file)));
        }
    }
    if missed.is_empty() {
        return Ok(());
    }
    let named = named(&missed);
    let message = format!(
        "{server} names no use in {named}, where {name} stands too and which another server answers for: look there with `rg -w {name}`"
    );
    session.warn("other_languages", message);
    Ok(())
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
    let extension = Path::new(file)
        .extension()
        .and_then(|extension| extension.to_str());
    extension.is_some_and(|extension| extensions.contains(&extension))
}

/// False when a project got no turn. A file that cannot be shown costs only what it alone would have told.
fn show(session: &mut Session, backend: &lspctl::Backend, files: Vec<String>) -> bool {
    let (files, all) = one_of_each_first(session.root(), files);
    for file in files {
        if !session.has_time() {
            return false;
        }
        session.show(backend, &file);
    }
    all
}

/// At most `MAX_SHOWN` files, one of each project before the second of any; and whether each project has one.
fn one_of_each_first(root: &Path, files: Vec<String>) -> (Vec<String>, bool) {
    let mut projects: BTreeMap<String, VecDeque<String>> = BTreeMap::new();
    for file in files {
        projects
            .entry(project_of(root, &file))
            .or_default()
            .push_back(file);
    }
    let all = projects.len() <= MAX_SHOWN;
    let mut chosen = Vec::new();
    while !projects.is_empty() && chosen.len() < MAX_SHOWN {
        chosen.extend(projects.values_mut().filter_map(VecDeque::pop_front));
        projects.retain(|_, files| !files.is_empty());
    }
    chosen.truncate(MAX_SHOWN);
    (chosen, all)
}

/// The nearest directory above the file that is a project; empty for the workspace itself.
fn project_of(root: &Path, file: &str) -> String {
    let parents = Path::new(file).ancestors().skip(1);
    let mut projects = parents.filter(|directory| {
        let directory = root.join(directory);
        PROJECT_FILES
            .iter()
            .any(|name| directory.join(name).is_file())
    });
    let project = projects.next().unwrap_or(Path::new(""));
    project.to_string_lossy().into_owned()
}

/// The files that hold `text`, by the server that answers for them. What git ignores is left out: dependencies and builds.
fn files_by_server(
    session: &Session,
    text: &str,
    any_case: bool,
    routes: &Routes,
) -> Result<BTreeMap<String, Vec<String>>, Failure> {
    let mut by_server: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files_with(session.root(), text, any_case, routes)? {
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
) -> Result<Vec<String>, Failure> {
    if routes.extensions.is_empty() {
        return Ok(Vec::new());
    }
    let grep = |scope: &[&str]| {
        let mut git = Command::new("git");
        // A repository may name a program for git to run here.
        git.args(["-c", "core.fsmonitor=false", "grep"]).args(scope);
        git.args(["-lzIF", if any_case { "-i" } else { "--no-ignore-case" }]);
        git.args(["-e", text, "--"]);
        for (extension, _) in &routes.extensions {
            git.arg(format!(":(icase)*{extension}"));
        }
        git.arg(":(exclude,glob)**/node_modules/**");
        git.current_dir(root).stdin(Stdio::null()).output()
    };
    let failed = |reason: String| {
        let message = format!("cannot search the files of the workspace with git: {reason}");
        Failure::new("text_search_failed", Exit::Unavailable, message)
    };
    let mut output = grep(&["--untracked"]).map_err(|error| failed(error.to_string()))?;
    // 1 says that there is no match.
    let mut searched = matches!(output.status.code(), Some(0 | 1));
    if !searched {
        // Not in a repository.
        output = grep(&["--no-index", "--exclude-standard"])
            .map_err(|error| failed(error.to_string()))?;
        searched = matches!(output.status.code(), Some(0 | 1));
    }
    if !searched {
        let told = String::from_utf8_lossy(&output.stderr);
        return Err(failed(told.trim().to_owned()));
    }
    let names = output.stdout.split(|byte| *byte == 0);
    Ok(names
        .filter(|name| !name.is_empty())
        .filter_map(|name| String::from_utf8(name.to_vec()).ok())
        .collect())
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
        let files = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        let (chosen, all) = one_of_each_first(
            root,
            files(&["a/1", "a/2", "a/src/3", "a/inner/4", "b/5", "6"]),
        );
        assert_eq!(chosen, ["6", "a/1", "a/inner/4", "b/5", "a/2", "a/src/3"]);
        assert!(all);

        // One project may have more files than are shown, but there may not be more projects.
        let many: Vec<String> = (0..=MAX_SHOWN)
            .map(|number| format!("a/{number}"))
            .collect();
        let (chosen, all) = one_of_each_first(root, many);
        assert_eq!((chosen.len(), all), (MAX_SHOWN, true));
        let many = (0..=MAX_SHOWN).map(|number| {
            let project = format!("p{number}");
            std::fs::create_dir(root.join(&project)).unwrap();
            std::fs::write(root.join(&project).join(PROJECT_FILES[0]), "{}").unwrap();
            format!("{project}/a")
        });
        let (chosen, all) = one_of_each_first(root, many.collect());
        assert_eq!((chosen.len(), all), (MAX_SHOWN, false));
    }

    #[test]
    fn text_is_searched_with_and_without_a_repository() {
        for repository in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path();
            if repository {
                let git = Command::new("git")
                    .args(["init", "--quiet"])
                    .current_dir(root)
                    .status();
                assert!(git.unwrap().success());
            }
            for (file, text) in [
                ("a.ts", "Name"),
                ("я b.TS", "a name"),
                ("c.ts", "other"),
                ("d.rs", "Name"),
                ("node_modules/e.ts", "Name"),
                ("built/f.ts", "Name"),
                (".gitignore", "built\n"),
            ] {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            let routes = routes(&[(".ts", "scripts")]);
            let found = |text, any_case| {
                let mut files = files_with(root, text, any_case, &routes).unwrap();
                files.sort();
                files
            };
            assert_eq!(found("Name", false), ["a.ts"], "{repository}");
            assert_eq!(found("Name", true), ["a.ts", "я b.TS"], "{repository}");
            assert_eq!(found("-e", true), [""; 0], "{repository}");
        }
    }
}
