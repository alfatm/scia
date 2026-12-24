//! One command's access to the language server: the workspace, each file once, and read-only queries.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use lspctl::{Evidence, QueryResult};
use serde_json::Value;

use crate::cli::GlobalOptions;
use crate::output::{Completeness, Exit, Failure, Meta, Warning};
use crate::resolve::still_indexing;
use crate::symbols::{Symbol, SymbolError, from_document_symbols};
use crate::text::{PositionEncoding, Snapshot, SnapshotError};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(50);

/// How often a refused connection is tried again. The Owner drops one when too many clients connect at the same moment.
const MAX_RECONNECTS: usize = 20;

/// Kept back from the time limit when waiting for the index, for the answer itself.
const RESERVE: Duration = Duration::from_secs(1);

pub struct Session {
    backend: lspctl::Backend,
    /// Canonical.
    root: PathBuf,
    root_text: String,
    deadline: Instant,
    files: BTreeMap<String, Rc<SourceFile>>,
    warnings: Vec<Warning>,
    /// The name of the server that answered last.
    server: Option<String>,
    server_is_rust_analyzer: OnceCell<bool>,
}

/// One file's bytes and symbols, both of the same moment.
pub struct SourceFile {
    /// Workspace-relative, `/` separated.
    pub file: String,
    pub uri: String,
    pub snapshot: Snapshot,
    pub symbols: Vec<Symbol>,
    pub evidence: Evidence,
}

pub struct Answer {
    pub result: QueryResult,
    /// False when the server was still indexing: what the answer lacks may exist.
    pub indexed: bool,
}

impl Session {
    pub fn open(options: &GlobalOptions) -> Result<Self, Failure> {
        let deadline = Instant::now() + options.timeout;
        let chosen = match &options.workspace {
            Some(path) => path.clone(),
            None => enclosing_workspace(&current_directory()?).ok_or_else(|| {
                let message = "no enclosing directory holds .git; pass --workspace PATH";
                Failure::new("workspace_not_found", Exit::Input, message)
            })?,
        };
        let root = chosen.canonicalize().map_err(|error| {
            let message = format!(
                "cannot open the workspace {}: {error}; pass --workspace PATH",
                chosen.display()
            );
            Failure::new("workspace_not_found", Exit::Input, message)
        })?;
        let backend =
            lspctl::Backend::open(&root, options.server.as_deref(), Some(options.timeout))?;
        Ok(Self {
            root_text: text_of(&root)?.to_owned(),
            backend,
            root,
            deadline,
            files: BTreeMap::new(),
            warnings: Vec::new(),
            server: options.server.clone(),
            server_is_rust_analyzer: OnceCell::new(),
        })
    }

    /// The canonical root, as answers and locators name it.
    pub fn workspace(&self) -> &str {
        &self.root_text
    }

    /// The `meta` of an answer; one that needed an index the server was still building is never better than partial.
    pub fn meta(&self, completeness: Completeness) -> Meta {
        let indexing = self
            .warnings
            .iter()
            .any(|warning| warning.code == "server_indexing");
        Meta {
            server: self.server.clone(),
            completeness: if indexing {
                Completeness::Partial
            } else {
                completeness
            },
            truncated: None,
            warnings: self.warnings.clone(),
        }
    }

    /// A warning with the same code is replaced.
    pub fn warn(&mut self, code: &'static str, message: String) {
        self.warnings.retain(|warning| warning.code != code);
        self.warnings.push(Warning { code, message });
    }

    /// The workspace-relative path of a FILE or DIR argument.
    ///
    /// The argument is relative to the current directory when that lies in the workspace, else to the workspace.
    pub fn argument(&self, argument: &str) -> Result<String, Failure> {
        let current = current_directory()?;
        let base = if current.starts_with(&self.root) {
            &current
        } else {
            &self.root
        };
        self.relative(&base.join(argument))
    }

    /// The canonical path relative to the workspace, `/` separated; the root itself is empty.
    pub fn relative(&self, path: &Path) -> Result<String, Failure> {
        let canonical = path.canonicalize().map_err(|error| {
            let message = format!("cannot open {}: {error}", path.display());
            Failure::new("file_not_found", Exit::Input, message)
        })?;
        let relative = canonical.strip_prefix(&self.root).map_err(|_| {
            let message = format!("{} is outside the workspace", path.display());
            Failure::new("outside_workspace", Exit::Conflict, message)
        })?;
        let text = text_of(relative)?;
        Ok(if std::path::MAIN_SEPARATOR == '/' {
            text.to_owned()
        } else {
            text.replace(std::path::MAIN_SEPARATOR, "/")
        })
    }

    /// The decoded workspace-relative path in a file URI; `None` when it points elsewhere.
    pub fn file_of_uri(&self, uri: &str) -> Option<String> {
        percent_decoded(uri.strip_prefix(self.backend.workspace_uri())?)
    }

    /// Reads and queries a file once per command. `path` is relative to the workspace.
    pub fn file(&mut self, path: &str) -> Result<Rc<SourceFile>, Failure> {
        let file = self.relative(&self.root.join(path))?;
        if let Some(known) = self.files.get(&file) {
            return Ok(Rc::clone(known));
        }
        let regular = self.root.join(&file).is_file();
        if !regular {
            let message = format!("{path} is not a regular file");
            return Err(Failure::new("not_a_file", Exit::Input, message));
        }
        let mut source = self.read_file(&file)?;
        if source.is_none() {
            source = self.read_file(&file)?;
        }
        let source = Rc::new(source.ok_or_else(|| Failure {
            retry: "safe",
            ..Failure::new(
                "source_changed",
                Exit::Conflict,
                format!("{file} keeps changing while it is read"),
            )
        })?);
        self.files.insert(file, Rc::clone(&source));
        Ok(source)
    }

    /// `None` when the bytes on disk are not the ones the server was shown.
    fn read_file(&mut self, file: &str) -> Result<Option<SourceFile>, Failure> {
        let ask = |backend: &lspctl::Backend| backend.document_symbols(Path::new(file));
        let mut answer = self.call(&ask)?;
        // rust-analyzer finds no symbols in any file while it loads the workspace, also when it loads it again.
        let mut idle_polls = 0;
        while has_no_symbols(&answer) && idle_polls < 2 {
            if Instant::now() + RESERVE >= self.deadline {
                return Err(still_indexing());
            }
            std::thread::sleep(POLL);
            let idle = self.idle_generations()?;
            idle_polls = if idle.contains(&answer.evidence.owner_generation) {
                idle_polls + 1
            } else {
                0
            };
            answer = self.call(&ask)?;
        }
        let evidence = answer.evidence;
        let document = evidence
            .documents
            .iter()
            .find(|document| self.file_of_uri(&document.uri).as_deref() == Some(file))
            .ok_or_else(|| {
                let message = format!("the backend gave no evidence for {file}");
                Failure::new("malformed_server_result", Exit::Internal, message)
            })?;
        let read = Snapshot::read(&self.root.join(file), MAX_FILE_BYTES);
        let snapshot = match read {
            Ok(snapshot) if snapshot.digest() == document.digest => snapshot,
            Ok(_) | Err(SnapshotError::Read(_)) => return Ok(None),
            Err(error) => return Err(unsupported_file(file, &error)),
        };
        let uri = document.uri.clone();
        let encoding = encoding(&evidence);
        let symbols = from_document_symbols(&answer.result, &uri, &snapshot, encoding)
            .map_err(|error| malformed(&error))?;
        Ok(Some(SourceFile {
            file: file.to_owned(),
            uri,
            snapshot,
            symbols,
            evidence,
        }))
    }

    /// One read-only backend call that needs the index: waits out indexing.
    pub fn query(
        &mut self,
        call: impl Fn(&lspctl::Backend) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<Answer, Failure> {
        // The state is read before and after: an index finished in between answered an incomplete question.
        let mut idle_before = self.idle_generations()?;
        let mut result = self.call(&call)?;
        let mut idle_after = self.idle_generations()?;
        while !(idle_before.contains(&result.evidence.owner_generation)
            && idle_after.contains(&result.evidence.owner_generation))
        {
            let settled = self.wait_for_index(&result.evidence.owner_generation)?;
            let Some(idle) = settled else {
                let message = "the language server is still indexing; results may be missing";
                self.warn("server_indexing", message.to_owned());
                return Ok(Answer {
                    result,
                    indexed: false,
                });
            };
            idle_before = idle;
            result = self.call(&call)?;
            idle_after = self.idle_generations()?;
        }
        Ok(Answer {
            result,
            indexed: true,
        })
    }

    /// One call that makes a preview, writes, or reads the backend's records. It is never repeated: `call` can run only
    /// once, and `query`, which asks again, takes no answer but a `QueryResult`.
    pub fn once<T>(
        &self,
        call: impl FnOnce(&lspctl::Backend) -> Result<T, lspctl::Failure>,
    ) -> Result<T, lspctl::Failure> {
        call(&self.backend)
    }

    /// The digest of a file's bytes as they are now. `file` is relative to the workspace.
    pub fn digest(&self, file: &str) -> Result<String, Failure> {
        Snapshot::read(&self.root.join(file), MAX_FILE_BYTES)
            .map(|snapshot| snapshot.digest().to_owned())
            .map_err(|error| unsupported_file(file, &error))
    }

    /// Returns once two polls in a row show the generation idle, since a server pauses between the stages of its
    /// indexing; `None` when the time runs out first.
    fn wait_for_index(&self, generation: &str) -> Result<Option<BTreeSet<String>>, Failure> {
        let mut idle_polls = 0;
        while Instant::now() + RESERVE < self.deadline {
            std::thread::sleep(POLL);
            let idle = self.idle_generations()?;
            idle_polls = if idle.contains(generation) {
                idle_polls + 1
            } else {
                0
            };
            if idle_polls == 2 {
                return Ok(Some(idle));
            }
        }
        Ok(None)
    }

    /// The Owner generations of this workspace that run no work an answer depends on. One the backend does not list
    /// counts as busy: it leaves out an Owner that is slow to reply.
    fn idle_generations(&self) -> Result<BTreeSet<String>, Failure> {
        let sessions = self.backend.sessions()?;
        Ok(sessions
            .as_array()
            .into_iter()
            .flatten()
            .filter(|session| is_idle(session))
            .filter_map(|session| session["ownerGeneration"].as_str())
            .map(str::to_owned)
            .collect())
    }

    /// Asks again while files change under the question, and when the Owner refused the connection. Only for calls that
    /// change nothing.
    fn call(
        &mut self,
        call: &impl Fn(&lspctl::Backend) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<QueryResult, Failure> {
        let mut answer = call(&self.backend);
        let mut tries = 0;
        while is_transient(&answer, tries) && Instant::now() + POLL < self.deadline {
            tries += 1;
            std::thread::sleep(POLL);
            answer = call(&self.backend);
        }
        let answer = answer?;
        self.server = Some(answer.evidence.server.clone());
        Ok(answer)
    }

    /// Whether the rules measured on rust-analyzer apply to the server that answers workspace queries.
    pub fn server_is_rust_analyzer(&mut self) -> Result<bool, Failure> {
        if let Some(known) = self.server_is_rust_analyzer.get() {
            return Ok(*known);
        }
        let capabilities = self.call(&lspctl::Backend::capabilities)?;
        let answer = declares_rust_analyzer(&capabilities.result);
        Ok(*self.server_is_rust_analyzer.get_or_init(|| answer))
    }
}

/// The pinned backend passes on neither the server's `serverInfo` nor its executable, so the name is the one the server
/// itself puts on its diagnostics.
fn declares_rust_analyzer(capabilities: &Value) -> bool {
    capabilities["providers"]["diagnostics"]["options"]["identifier"] == "rust-analyzer"
}

fn has_no_symbols(answer: &QueryResult) -> bool {
    answer.result.as_array().is_none_or(Vec::is_empty)
}

/// `cargo check` runs under progress too, but no answer waits for it.
fn is_idle(session: &Value) -> bool {
    let matters = |work: &Value| {
        !work["token"]
            .as_str()
            .is_some_and(|token| token.starts_with("rust-analyzer/flycheck/"))
    };
    session["progress"]
        .as_array()
        .is_some_and(|progress| !progress.iter().any(matters))
}

fn is_transient(answer: &Result<QueryResult, lspctl::Failure>, tries: usize) -> bool {
    answer
        .as_ref()
        .is_err_and(|failure| match failure.code.as_str() {
            "content_modified"
            | "document_changed_during_query"
            | "document_changed_while_reading" => true,
            "owner_unavailable" => tries < MAX_RECONNECTS,
            _ => false,
        })
}

fn unsupported_file(file: &str, error: &SnapshotError) -> Failure {
    let message = format!("{file}: {error}");
    Failure::new("unsupported_file", Exit::Unavailable, message)
}

pub fn encoding(evidence: &Evidence) -> PositionEncoding {
    match evidence.position_encoding {
        lspctl::PositionEncoding::Utf8 => PositionEncoding::Utf8,
        lspctl::PositionEncoding::Utf16 => PositionEncoding::Utf16,
    }
}

pub fn malformed(error: &SymbolError) -> Failure {
    let message = format!("the language server's symbols cannot be read: {error:?}");
    Failure::new("malformed_server_result", Exit::Internal, message)
}

fn current_directory() -> Result<PathBuf, Failure> {
    std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| {
            let message =
                format!("cannot read the current directory: {error}; pass --workspace PATH");
            Failure::new("workspace_not_found", Exit::Input, message)
        })
}

/// `.git` is a directory in a repository and a file in a git worktree; either way the root is the directory holding it.
fn enclosing_workspace(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|directory| directory.join(".git").exists())
        .map(Path::to_owned)
}

fn text_of(path: &Path) -> Result<&str, Failure> {
    path.to_str().ok_or_else(|| {
        let message = format!("the path {} is not valid UTF-8", path.display());
        Failure::new("unsupported_path", Exit::Input, message)
    })
}

fn percent_decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut parts = text.split('%');
    bytes.extend_from_slice(parts.next()?.as_bytes());
    for part in parts {
        let byte = part.get(..2)?;
        bytes.extend(hex::decode(byte).ok()?);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_git_worktree_is_its_own_workspace() {
        let temporary = tempfile::tempdir().unwrap();
        let repository = temporary.path().join("repository");
        let worktree = repository.join("trees/one");
        std::fs::create_dir_all(repository.join(".git/worktrees/one")).unwrap();
        std::fs::create_dir_all(worktree.join("src/deep")).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: ../../.git/worktrees/one\n").unwrap();
        assert_eq!(
            enclosing_workspace(&worktree.join("src/deep")),
            Some(worktree)
        );
        assert_eq!(
            enclosing_workspace(&repository.join("trees")),
            Some(repository)
        );
    }

    #[test]
    fn only_cargo_check_may_run_in_an_idle_server() {
        let session = |tokens: &[&str]| {
            let progress: Vec<Value> = tokens.iter().map(|token| json!({"token": token})).collect();
            json!({"progress": progress})
        };
        assert!(is_idle(&session(&[])));
        assert!(is_idle(&session(&["rust-analyzer/flycheck/0"])));
        assert!(!is_idle(&session(&[
            "rust-analyzer/flycheck/0",
            "rustAnalyzer/Indexing"
        ])));
        assert!(!is_idle(&json!({"progress": [{"token": 7}]})));
        assert!(!is_idle(&json!({})));
    }

    #[test]
    fn uris_are_decoded_or_refused() {
        assert_eq!(
            percent_decoded("src/%D1%8F%20a.rs").as_deref(),
            Some("src/я a.rs")
        );
        for broken in ["%", "%2", "%zz", "%FF"] {
            assert_eq!(percent_decoded(broken), None, "{broken}");
        }
    }
}
