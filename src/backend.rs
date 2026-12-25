//! One command's access to the language server: the workspace, each file once, and read-only queries.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use lspctl::{DocumentEvidence, Evidence, QueryResult};
use serde_json::{Value, json};

use crate::cli::GlobalOptions;
use crate::output::{Completeness, Exit, Failure, Meta, Warning};
use crate::resolve::still_indexing;
use crate::symbols::{Symbol, SymbolError, from_document_symbols};
use crate::text::{Snapshot, SnapshotError};

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(50);

/// How many polls in a row have to show a server idle. While it loads a workspace rust-analyzer pauses for up to 130 ms
/// between two stages, and an answer given then lacks everything.
const SETTLED_POLLS: usize = 10;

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
    /// The Owner generation that answered last.
    generation: Option<String>,
    server_is_rust_analyzer: OnceCell<bool>,
    /// The Owner generations last seen without work an answer depends on; `None` before the first look.
    idle: Option<BTreeSet<String>>,
    timings: Timings,
    report_timings: bool,
    opened_at: Instant,
}

/// What a command cost. Calls count every round trip to the backend, repeated ones and status reads too.
#[derive(Debug, Default)]
struct Timings {
    backend_calls: usize,
    files_read: usize,
    waited_for_index: Duration,
}

/// One file's bytes and symbols, both of the same moment.
pub struct SourceFile {
    /// Workspace-relative, `/` separated.
    pub file: String,
    pub uri: String,
    pub snapshot: Rc<Snapshot>,
    pub symbols: Vec<Symbol>,
    pub evidence: Evidence,
}

/// The text the positions of an answer are read in.
#[derive(Debug, Clone)]
pub struct Text {
    /// `None` when the file cannot be read.
    pub snapshot: Option<Rc<Snapshot>>,
    /// The server was shown other bytes than these.
    pub stale: bool,
}

pub struct Answer {
    pub result: QueryResult,
    /// False when the server was still indexing: what the answer lacks may exist.
    pub indexed: bool,
    /// False when the server lost open files it could not read again.
    pub refreshed: bool,
}

impl Session {
    /// `limit` is the backend's own, for the time before it sends or writes anything.
    pub fn open(options: &GlobalOptions, limit: Option<Duration>) -> Result<Self, Failure> {
        let opened_at = Instant::now();
        let deadline = opened_at + options.timeout;
        let root = workspace_root(options)?;
        let backend = lspctl::Backend::open(&root, options.server.as_deref(), limit)?;
        Ok(Self {
            root_text: text_of(&root)?.to_owned(),
            backend,
            root,
            deadline,
            files: BTreeMap::new(),
            warnings: Vec::new(),
            server: options.server.clone(),
            generation: None,
            server_is_rust_analyzer: OnceCell::new(),
            idle: None,
            timings: Timings::default(),
            report_timings: options.timings,
            opened_at,
        })
    }

    /// The canonical root, as answers and locators name it.
    pub fn workspace(&self) -> &str {
        &self.root_text
    }

    /// The `meta` of an answer; one the server gave without its whole index or all its files is never better than
    /// partial.
    pub fn meta(&self, completeness: Completeness) -> Meta {
        let lacking = self
            .warnings
            .iter()
            .any(|warning| matches!(warning.code, "server_indexing" | "refresh_incomplete"));
        let timings = self.report_timings.then(|| {
            json!({
                "backendCalls": self.timings.backend_calls,
                "filesRead": self.timings.files_read,
                "waitedForIndexMs": milliseconds(self.timings.waited_for_index),
                "elapsedMs": milliseconds(self.opened_at.elapsed()),
            })
        });
        Meta {
            server: self.server.clone(),
            completeness: if lacking {
                Completeness::Partial
            } else {
                completeness
            },
            truncated: None,
            warnings: self.warnings.clone(),
            timings,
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

    /// The absolute path in a file URI; another kind of URI stays as it is.
    pub fn path_of_uri(&self, uri: &str) -> String {
        uri.strip_prefix("file://")
            .and_then(percent_decoded)
            .unwrap_or_else(|| uri.to_owned())
    }

    /// Whether the backend itself showed the file to the server, so that its bytes are known.
    pub fn was_shown(&self, evidence: &Evidence, file: &str) -> bool {
        self.shown(evidence, file).is_some()
    }

    /// `None` when the backend had not opened the file.
    fn shown<'a>(&self, evidence: &'a Evidence, file: &str) -> Option<&'a DocumentEvidence> {
        evidence
            .documents
            .iter()
            .find(|document| self.file_of_uri(&document.uri).as_deref() == Some(file))
    }

    /// Refuses an answer about a file that is no longer the one its position was taken from.
    pub fn require_same_bytes(
        &self,
        source: &SourceFile,
        evidence: &Evidence,
    ) -> Result<(), Failure> {
        let shown = self.shown(evidence, &source.file);
        if shown.is_some_and(|document| document.digest == source.snapshot.digest()) {
            return Ok(());
        }
        Err(source_changed(format!(
            "{} changed after the symbol was found in it",
            source.file
        )))
    }

    /// The text of a file an answer points into, read after that answer unless these very bytes are already here.
    pub fn text(&mut self, file: &str, evidence: &Evidence) -> Text {
        let shown = self.shown(evidence, file).map(|document| &document.digest);
        let known = self
            .files
            .get(file)
            .filter(|known| shown.is_some_and(|digest| digest == known.snapshot.digest()));
        if let Some(known) = known {
            return Text {
                snapshot: Some(Rc::clone(&known.snapshot)),
                stale: false,
            };
        }
        self.text_on_disk(file, evidence)
    }

    /// The file's text as it is now.
    pub fn text_on_disk(&mut self, file: &str, evidence: &Evidence) -> Text {
        let snapshot = match self.read_snapshot(file) {
            Ok(snapshot) => Some(Rc::new(snapshot)),
            Err(error) => {
                self.warn("file_not_read", format!("{file}: {error}"));
                None
            }
        };
        let now = snapshot.as_ref().map(|snapshot| snapshot.digest());
        let stale = self
            .shown(evidence, file)
            .is_some_and(|document| Some(document.digest.as_str()) != now);
        Text { snapshot, stale }
    }

    fn read_snapshot(&mut self, file: &str) -> Result<Snapshot, SnapshotError> {
        self.timings.files_read += 1;
        Snapshot::read(&self.root.join(file), MAX_FILE_BYTES)
    }

    /// `file` for an answer that can do without it: a file that cannot be read costs its items their detail, not the
    /// whole answer.
    pub fn file_if_readable(&mut self, file: &str) -> Option<Rc<SourceFile>> {
        match self.file(file) {
            Ok(source) => Some(source),
            Err(failure) => {
                let message = format!("{file}: {}", failure.message);
                self.warn("file_not_read", message);
                None
            }
        }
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
        let source =
            Rc::new(source.ok_or_else(|| {
                source_changed(format!("{file} keeps changing while it is read"))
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
        while has_no_symbols(&answer) && idle_polls < SETTLED_POLLS {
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
        let idle = self.idle.get_or_insert_default();
        if is_idle(&evidence.progress) {
            idle.insert(evidence.owner_generation.clone());
        } else {
            idle.remove(&evidence.owner_generation);
        }
        let document = self.shown(&evidence, file).ok_or_else(|| {
            let message = format!("the backend gave no evidence for {file}");
            Failure::new("malformed_server_result", Exit::Internal, message)
        })?;
        let read = self.read_snapshot(file);
        let snapshot = match read {
            Ok(snapshot) if snapshot.digest() == document.digest => Rc::new(snapshot),
            Ok(_) | Err(SnapshotError::Read(_)) => return Ok(None),
            Err(error) => return Err(unsupported_file(file, &error)),
        };
        let uri = document.uri.clone();
        let encoding = evidence.position_encoding;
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
        // The evidence tells the progress at the moment of the answer. An index finished between the question and that
        // moment answered an incomplete question, so the state before the question counts too.
        self.look_for_idle()?;
        let busy = self.generation.clone().filter(|known| !self.is_idle(known));
        if let Some(generation) = busy {
            // When the time runs out here, it does so again below, where the answer gets its warning.
            self.wait_for_index(&generation)?;
        }
        let mut result = self.call(&call)?;
        let mut indexed = self.stayed_idle(&result.evidence);
        while !indexed {
            let settled = self.wait_for_index(&result.evidence.owner_generation)?;
            if !settled {
                self.warn_indexing();
                break;
            }
            result = self.call(&call)?;
            indexed = self.stayed_idle(&result.evidence);
        }
        let lost = result.evidence.refresh_failures.len();
        if lost > 0 {
            let message = format!(
                "the server lost {lost} open files that could not be read again; results in them may be missing"
            );
            self.warn("refresh_incomplete", message);
        }
        Ok(Answer {
            result,
            indexed,
            refreshed: lost == 0,
        })
    }

    /// Looks which Owners are idle, once in a command: one that is not seen here has to settle. A command that searches
    /// looks before its first call, because that may start the server, and a server that has just started pauses.
    pub fn look_for_idle(&mut self) -> Result<(), Failure> {
        if self.idle.is_none() {
            self.idle = Some(self.idle_generations()?);
        }
        Ok(())
    }

    fn is_idle(&self, generation: &str) -> bool {
        let idle = self.idle.as_ref();
        idle.is_some_and(|idle| idle.contains(generation))
    }

    /// Whether the Owner was idle both before the question and when it answered.
    fn stayed_idle(&mut self, evidence: &Evidence) -> bool {
        if !is_idle(&evidence.progress) {
            let idle = self.idle.get_or_insert_default();
            idle.remove(&evidence.owner_generation);
        }
        self.is_idle(&evidence.owner_generation)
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

    /// Returns once the generation has stayed idle for `SETTLED_POLLS`; false when the time runs out first.
    fn wait_for_index(&mut self, generation: &str) -> Result<bool, Failure> {
        let started = Instant::now();
        let settled = self.poll_until_idle(generation);
        self.timings.waited_for_index += started.elapsed();
        settled
    }

    fn poll_until_idle(&mut self, generation: &str) -> Result<bool, Failure> {
        let mut idle_polls = 0;
        while Instant::now() + RESERVE < self.deadline {
            std::thread::sleep(POLL);
            let idle = self.idle_generations()?;
            idle_polls = if idle.contains(generation) {
                idle_polls + 1
            } else {
                0
            };
            self.idle = Some(idle);
            if idle_polls == SETTLED_POLLS {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The Owner generations of this workspace that run no work an answer depends on. One the backend does not list
    /// counts as busy: it leaves out an Owner that is slow to reply.
    fn idle_generations(&mut self) -> Result<BTreeSet<String>, Failure> {
        self.timings.backend_calls += 1;
        let sessions = self.backend.sessions()?;
        Ok(sessions
            .as_array()
            .into_iter()
            .flatten()
            .filter(|session| {
                session["progress"]
                    .as_array()
                    .is_some_and(|progress| is_idle(progress))
            })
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
        self.timings.backend_calls += 1;
        let mut answer = call(&self.backend);
        while is_transient(&answer) && Instant::now() + POLL < self.deadline {
            std::thread::sleep(POLL);
            self.timings.backend_calls += 1;
            answer = call(&self.backend);
        }
        let answer = answer.map_err(|failure| {
            let lost = failure.code == "transport_failed";
            let failure = Failure::from(failure);
            // The backend cannot know that the lost request only read.
            let retry = if lost { "safe" } else { failure.retry };
            Failure { retry, ..failure }
        })?;
        self.server = Some(answer.evidence.server.clone());
        self.generation = Some(answer.evidence.owner_generation.clone());
        Ok(answer)
    }

    /// Starts the server unless it runs, waits for its index, and gives what it declared it can do.
    pub fn start(&mut self) -> Result<Value, Failure> {
        // The first question of a cold server, because it can only be answered after the index was begun: right after
        // its start a server looks idle.
        let asked = self.query(|backend| backend.workspace_symbols("scia", 1));
        let unsupported = asked
            .as_ref()
            .is_err_and(|failure| failure.code == "capability_unavailable");
        if !unsupported {
            asked?;
        }
        let mut capabilities = self.call(&lspctl::Backend::capabilities)?;
        if unsupported {
            let settled = self.wait_for_index(&capabilities.evidence.owner_generation)?;
            if !settled {
                self.warn_indexing();
            }
        }
        Ok(capabilities.result["providers"].take())
    }

    fn warn_indexing(&mut self) {
        let message = "the language server is still indexing; results may be missing";
        self.warn("server_indexing", message.to_owned());
    }

    /// Whether the rules measured on rust-analyzer apply to the server that answers workspace queries.
    pub fn server_is_rust_analyzer(&mut self) -> Result<bool, Failure> {
        if let Some(known) = self.server_is_rust_analyzer.get() {
            return Ok(*known);
        }
        let capabilities = self.call(&lspctl::Backend::capabilities)?;
        let name = &capabilities.result["initializeResult"]["serverInfo"]["name"];
        let answer = name == "rust-analyzer";
        Ok(*self.server_is_rust_analyzer.get_or_init(|| answer))
    }
}

fn has_no_symbols(answer: &QueryResult) -> bool {
    answer.result.as_array().is_none_or(Vec::is_empty)
}

/// `cargo check` runs under progress too, but no answer waits for it.
pub fn is_idle(progress: &[Value]) -> bool {
    progress.iter().all(|work| {
        work["token"]
            .as_str()
            .is_some_and(|token| token.starts_with("rust-analyzer/flycheck/"))
    })
}

fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn source_changed(message: String) -> Failure {
    Failure {
        retry: "safe",
        ..Failure::new("source_changed", Exit::Conflict, message)
    }
}

fn is_transient(answer: &Result<QueryResult, lspctl::Failure>) -> bool {
    answer.as_ref().is_err_and(|failure| {
        matches!(
            failure.code.as_str(),
            "content_modified" | "document_changed_during_query" | "document_changed_while_reading"
        )
    })
}

fn unsupported_file(file: &str, error: &SnapshotError) -> Failure {
    let message = format!("{file}: {error}");
    Failure::new("unsupported_file", Exit::Unavailable, message)
}

pub fn malformed(error: &SymbolError) -> Failure {
    let message = format!("the language server's symbols cannot be read: {error:?}");
    Failure::new("malformed_server_result", Exit::Internal, message)
}

/// The canonical root of the code to work on: the one asked for, or the git worktree around the current directory.
pub fn workspace_root(options: &GlobalOptions) -> Result<PathBuf, Failure> {
    let chosen = match &options.workspace {
        Some(path) => path.clone(),
        None => enclosing_workspace(&current_directory()?).ok_or_else(|| {
            let message = "no enclosing directory holds .git; pass --workspace PATH";
            Failure::new("workspace_not_found", Exit::Input, message)
        })?,
    };
    chosen.canonicalize().map_err(|error| {
        let message = format!(
            "cannot open the workspace {}: {error}; pass --workspace PATH",
            chosen.display()
        );
        Failure::new("workspace_not_found", Exit::Input, message)
    })
}

pub fn current_directory() -> Result<PathBuf, Failure> {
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

pub fn text_of(path: &Path) -> Result<&str, Failure> {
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
        let progress = |tokens: &[&str]| -> Vec<Value> {
            tokens.iter().map(|token| json!({"token": token})).collect()
        };
        assert!(is_idle(&progress(&[])));
        assert!(is_idle(&progress(&["rust-analyzer/flycheck/0"])));
        assert!(!is_idle(&progress(&[
            "rust-analyzer/flycheck/0",
            "rustAnalyzer/Indexing"
        ])));
        assert!(!is_idle(&[json!({"token": 7})]));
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

    fn session(root: &Path) -> Session {
        let words = ["scia", "version", "--workspace", root.to_str().unwrap()];
        let arguments: Vec<_> = words.iter().map(std::ffi::OsString::from).collect();
        match crate::cli::parse(&arguments) {
            crate::cli::Parsed::Run(cli) => Session::open(&cli.options, cli.time_limit()).unwrap(),
            crate::cli::Parsed::Exit(report) => panic!("{report:?}"),
        }
    }

    fn evidence(documents: Vec<DocumentEvidence>, progress: Vec<Value>) -> Evidence {
        Evidence {
            workspace_uri: String::new(),
            server: "rust".to_owned(),
            session_identity: String::new(),
            owner_generation: "gen_1".to_owned(),
            position_encoding: lspctl::PositionEncoding::Utf8,
            documents,
            progress,
            refresh_failures: vec![],
        }
    }

    #[test]
    fn an_answer_counts_only_when_the_server_was_idle_before_the_question_too() {
        let temporary = tempfile::tempdir().unwrap();
        let mut session = session(temporary.path());
        let idle = evidence(vec![], vec![]);
        let busy = evidence(vec![], vec![json!({"token": "rustAnalyzer/Indexing"})]);
        assert!(!session.stayed_idle(&idle));
        session.idle = Some(BTreeSet::from(["gen_1".to_owned()]));
        assert!(session.stayed_idle(&idle));
        assert!(!session.stayed_idle(&busy));
        // The index was finished between this question and its answer.
        assert!(!session.stayed_idle(&idle));
    }

    #[test]
    fn a_text_is_stale_when_the_server_was_shown_other_bytes() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::write(temporary.path().join("a.rs"), "new").unwrap();
        let mut session = session(temporary.path());
        let shown = |session: &Session, file: &str, text: &str| DocumentEvidence {
            uri: format!("{}{file}", session.backend.workspace_uri()),
            digest: Snapshot::from_text(text.to_owned()).digest().to_owned(),
            version: 1,
        };
        let same = evidence(vec![shown(&session, "a.rs", "new")], vec![]);
        assert!(!session.text("a.rs", &same).stale);
        let other = evidence(vec![shown(&session, "a.rs", "old")], vec![]);
        assert!(session.text("a.rs", &other).stale);
        // Never opened by the backend, so there is nothing to compare with.
        assert!(!session.text("a.rs", &evidence(vec![], vec![])).stale);
        let gone = evidence(vec![shown(&session, "gone.rs", "old")], vec![]);
        let text = session.text("gone.rs", &gone);
        assert!(text.stale && text.snapshot.is_none());
    }
}
