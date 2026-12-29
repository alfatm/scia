//! What a TypeScript server reads without being shown it. The LSP has no question for that, but typescript-language-server
//! passes on those of tsserver's own protocol.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use crate::backend::{Session, SourceFile};
use crate::mentions::is_word;
use crate::paths;
use crate::projects::{SCRIPTS, has_extension, may_define, project_of};

const REQUEST: &str = "typescript.tsserverRequest";
/// Of the two servers behind one the one that knows the projects; the other only parses.
const SEMANTIC: u8 = 0;
/// The function that typescript-svelte-plugin makes of a component. One that it cannot parse is an empty class to the
/// server, which then names no use in it and says nothing of it.
const COMPONENT_FUNCTION: &str = "$$render";
/// The server watches the files, and has long seen a change that is older.
const SEEN_AFTER: Duration = Duration::from_secs(60);
/// The loaded projects that know a definition, and nothing that may be a copy of it: a use of a built `.d.ts` is none of
/// its source to the server, which does not say so.
pub struct Loaded {
    definition: String,
    name: String,
    /// What may hold it, such as its class: the names around each symbol of that name.
    containers: Vec<Vec<String>>,
    /// The files that hold the name and that git knows. What is built from them is not among these.
    sources: BTreeSet<String>,
    /// The directory of each, and its files, relative to the workspace.
    projects: Vec<(String, BTreeSet<String>)>,
    /// The server does not tell.
    unknown: bool,
    /// One holds what may be a copy, or is loaded without its types.
    unsound: bool,
    /// The files that were shown and whose projects lack the definition. They may still use it, through an interface or as
    /// a global of a plain script, and the server does not say so.
    pub outside: Vec<String>,
}

impl Loaded {
    pub fn new(definition: &SourceFile, name: &str, sources: BTreeSet<String>) -> Self {
        let symbols = definition.symbols.iter();
        let named = symbols.filter(|symbol| symbol.name() == name);
        let mut containers: Vec<Vec<String>> = named
            .map(|symbol| {
                let around = symbol.path.iter().rev().skip(1);
                // `define() callback` stands in no text.
                around
                    .filter(|name| name.chars().all(is_word))
                    .cloned()
                    .collect()
            })
            .collect();
        if containers.is_empty() {
            containers.push(Vec::new());
        }
        Self {
            definition: definition.file.clone(),
            name: name.to_owned(),
            containers,
            sources,
            projects: Vec::new(),
            unknown: false,
            unsound: false,
            outside: Vec::new(),
        }
    }

    /// Takes in the project of a file that the server was shown.
    pub fn add_project_of(&mut self, session: &mut Session, backend: &lspctl::Backend, file: &str) {
        if self.unknown {
            return;
        }
        let arguments = json!({"file": path(session, file), "needFileNameList": true});
        let answer = ask(session, backend, "projectInfo", arguments);
        self.unknown = answer.is_none();
        let project = answer.unwrap_or_default();
        let root = paths::comparable(&path(session, ""));
        let inside = |name: &Value| {
            let name = paths::comparable(name.as_str()?);
            name.strip_prefix(&root).map(str::to_owned)
        };
        let configuration = inside(&project["configFileName"]);
        let names = project["fileNames"].as_array().into_iter().flatten();
        let files: BTreeSet<String> = names.filter_map(inside).collect();
        let directory = configuration.as_deref().and_then(directory_of);
        // One that is too large is loaded without its types.
        let untyped = project["languageServiceDisabled"] == true;
        let unsound = untyped || self.has_copy(session.root(), &files);
        self.unsound |= unsound;
        let knows = files.contains(&self.definition);
        if !knows {
            self.outside.push(file.to_owned());
        }
        if let Some(directory) = directory.filter(|_| knows && !unsound) {
            self.projects.push((directory, files));
        }
    }

    /// Whether nothing is known that would keep the server from tying a use in a file that it has read to the definition.
    pub fn is_sound(&self) -> bool {
        !self.unknown && !self.unsound
    }

    /// Whether a declaration file, or a script that git does not know, defines the same, by its name and that of its class.
    fn has_copy(&self, root: &Path, files: &BTreeSet<String>) -> bool {
        let mut built = files.iter().filter(|file| {
            has_extension(file, &SCRIPTS)
                && !format!("/{file}").contains("/node_modules/")
                && (file.contains(".d.") || !self.sources.contains(*file))
        });
        built.any(|file| {
            let bytes = std::fs::read(root.join(file)).unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes);
            let mut containers = self.containers.iter();
            let held = containers.any(|names| names.iter().all(|name| text.contains(name)));
            held && text.contains(&self.name) && may_define(&text, &self.name, true)
        })
    }

    /// Whether the file's own project is loaded, has it and knows the definition, so that the file need not be shown. Has
    /// the server read it as it is now.
    pub fn has_read(&self, session: &mut Session, backend: &lspctl::Backend, file: &str) -> bool {
        let own = project_of(session.root(), file);
        let mut projects = self.projects.iter();
        let loaded = projects.any(|(directory, files)| *directory == own && files.contains(file));
        if !loaded || !changed_lately(&session.root().join(file)) {
            return loaded;
        }
        let path = path(session, file);
        let arguments = json!({"file": path, "tmpfile": path});
        ask(session, backend, "reload", arguments).is_some()
    }
}

fn directory_of(file: &str) -> Option<String> {
    Some(Path::new(file).parent()?.to_str()?.to_owned())
}

/// Whether the file may have another content than some time ago. A moved one keeps its time of modification.
fn changed_lately(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return true;
    };
    let times = [metadata.modified().ok(), moved(&metadata)];
    let old = |time: SystemTime| time.elapsed().is_ok_and(|age| age > SEEN_AFTER);
    !times.into_iter().flatten().all(old)
}

#[cfg(unix)]
fn moved(metadata: &std::fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let seconds = u64::try_from(metadata.ctime()).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// Windows moves a file with all the times that can be asked for here. So every file may have been moved a moment ago.
#[cfg(not(unix))]
fn moved(_: &std::fs::Metadata) -> Option<SystemTime> {
    Some(SystemTime::now())
}

/// Whether the server knows the types in a Svelte component: it could parse it, and the component is written in TypeScript.
pub fn understands(session: &mut Session, backend: &lspctl::Backend, file: &str) -> bool {
    let text = std::fs::read_to_string(session.root().join(file)).unwrap_or_default();
    let mut scripts = text.split("<script").skip(1);
    let typed = scripts.all(|script| {
        let attributes = script.split('>').next().unwrap_or_default();
        attributes.contains("\"ts\"") || attributes.contains("'ts'")
    });
    let arguments = json!({"file": path(session, file)});
    let tree = typed.then(|| ask(session, backend, "navtree", arguments));
    let tree = tree.flatten().unwrap_or_default();
    let mut parts = tree["childItems"].as_array().into_iter().flatten();
    parts.any(|part| part["text"] == COMPONENT_FUNCTION)
}

/// What the server says of a file that it was shown, in the form of the LSP. typescript-language-server only publishes that,
/// some time later and without the version of the file it is about. With whether it checks types, which it does not in a
/// project that is too large for it. `None` when the server does not tell.
pub fn diagnostics(
    session: &mut Session,
    backend: &lspctl::Backend,
    file: &str,
) -> Option<(Vec<Value>, bool)> {
    let bytes = std::fs::read(session.root().join(file)).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let lengths: Vec<u64> = text
        .split('\n')
        .map(|line| line.trim_end_matches('\r').encode_utf16().count() as u64)
        .collect();
    let file = path(session, file);
    let arguments = json!({"file": file, "needFileNameList": false});
    let project = ask(session, backend, "projectInfo", arguments)?;
    let types = project["languageServiceDisabled"] != true;
    let requests = [
        "syntacticDiagnosticsSync",
        "semanticDiagnosticsSync",
        "suggestionDiagnosticsSync",
    ];
    let requests = if types { &requests[..] } else { &requests[..1] };
    let mut found = Vec::new();
    for request in requests {
        let answer = ask(session, backend, request, json!({"file": file}))?;
        for diagnostic in answer.as_array()? {
            found.push(in_lsp(diagnostic, &lengths)?);
        }
    }
    Some((found, types))
}

/// `lengths` are those of the lines.
fn in_lsp(diagnostic: &Value, lengths: &[u64]) -> Option<Value> {
    // tsserver counts lines and columns from 1, and places a bracket that the end of the file lacks behind the end of a line.
    let position = |place: &Value| {
        let line = place["line"].as_u64()?.checked_sub(1)?;
        let length = lengths.get(usize::try_from(line).ok()?)?;
        let character = place["offset"].as_u64()?.checked_sub(1)?.min(*length);
        Some(json!({"line": line, "character": character}))
    };
    let severity = match diagnostic["category"].as_str()? {
        "warning" => 2,
        "suggestion" => 4,
        _ => 1,
    };
    Some(json!({
        "range": {"start": position(&diagnostic["start"])?, "end": position(&diagnostic["end"])?},
        "severity": severity,
        "code": diagnostic["code"],
        "source": diagnostic["source"].as_str().unwrap_or("typescript"),
        "message": diagnostic["text"].as_str()?,
    }))
}

fn path(session: &Session, file: &str) -> String {
    format!("{}/{file}", session.workspace())
}

/// Ends the search for mistakes that typescript-language-server begins anew in all open files after each that it opens. The
/// next question waits until the file at hand is done, which takes a second for a route of SvelteKit. Nothing is lost:
/// `diagnostics` asks for them itself.
pub fn stop_checking(backend: &lspctl::Backend) {
    // A new search takes the place of the old one. tsserver has no answer to this request.
    let target = json!({"executionTarget": SEMANTIC, "expectsResult": false});
    let nothing = json!({"files": [], "delay": 0});
    // It only saves time, so it does not matter whether the server takes it.
    let _ = backend.execute_command(REQUEST, &[json!("geterr"), nothing, target]);
}

/// The body of tsserver's answer; `None` when the server passes on no such request, or refuses it.
fn ask(
    session: &mut Session,
    backend: &lspctl::Backend,
    request: &str,
    arguments: Value,
) -> Option<Value> {
    let target = json!({"executionTarget": SEMANTIC});
    let arguments = [json!(request), arguments, target];
    let answer = session.other(&|_| backend.execute_command(REQUEST, &arguments));
    let mut answer = answer.ok()?.result;
    (answer["success"] == true).then(|| answer["body"].take())
}
