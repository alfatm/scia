//! One command's access to the language server: the workspace, each file once, and read-only queries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lspctl::{DocumentEvidence, Evidence, QueryResult, ServerStatus, SourcePosition};
use serde_json::{Value, json};

use crate::cli::GlobalOptions;
use crate::definitions::code_of;
use crate::output::{Completeness, Exit, Failure, Meta, Warning};
use crate::paths;
use crate::projects::{self, COMPONENTS, Routes, has_extension};
use crate::symbols::{Symbol, SymbolError, end_with_their_bracket, from_document_symbols};
use crate::text::{Snapshot, SnapshotError};
use crate::tsserver;

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(50);
/// A question that takes longer has probably waited for something else that the server does.
const SLOW: Duration = Duration::from_millis(200);

/// How many polls in a row have to show a server idle that does not itself say when it is done: one may pause between two
/// stages of loading a workspace, and an answer given then lacks everything.
const SETTLED_POLLS: usize = 10;

const PARTLY_LOADED_CHARACTERS: usize = 200;

/// Kept back from the time limit when waiting for the index, for the answer itself.
const RESERVE: Duration = Duration::from_secs(1);

/// How many components are asked about in one question, and the least time that has to be left for it.
const AT_ONCE: usize = 10;
const TIME_AT_ONCE: Duration = Duration::from_secs(5);

const TOO_SLOW: &str = "the language server did not answer in the time that the backend gives it for one question. Make the same call again: what the server has worked out by now it often keeps";
const WITH_MORE_TIME: &str = "With `--timeout 5m` scia asks again by itself";

/// What the server said of components, for all sessions that one command has in a workspace: that of Svelte waits a
/// second before it answers. Whether a file is still the same is looked at each time.
#[derive(Default)]
pub struct Shared {
    told: Mutex<Told>,
    done: Condvar,
}

#[derive(Default)]
struct Told {
    answers: BTreeMap<String, QueryResult>,
    /// The files that a session is asking about now.
    asked: BTreeSet<String>,
}

impl Shared {
    fn told(&self) -> MutexGuard<'_, Told> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Those of the files that no other session is asking about.
    fn claim(self: &Arc<Self>, files: &[&str]) -> Claim {
        let mut told = self.told();
        let free = files
            .iter()
            .filter(|file| told.asked.insert((**file).to_owned()));
        Claim {
            files: free.map(|file| (*file).to_owned()).collect(),
            shared: Arc::clone(self),
        }
    }

    /// The file, once no other session is asking about it. `None` when the time runs out first.
    fn claim_when_free(self: &Arc<Self>, file: &str, time: Duration) -> Option<Claim> {
        let is_asked = |told: &mut Told| told.asked.contains(file);
        let waited = self.done.wait_timeout_while(self.told(), time, is_asked);
        let (mut told, _) = waited.unwrap_or_else(PoisonError::into_inner);
        let free = told.asked.insert(file.to_owned());
        free.then(|| Claim {
            files: vec![file.to_owned()],
            shared: Arc::clone(self),
        })
    }
}

/// Files that one session asks about, until this is dropped.
struct Claim {
    files: Vec<String>,
    shared: Arc<Shared>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut told = self.shared.told();
        for file in &self.files {
            told.asked.remove(file);
        }
        self.shared.done.notify_all();
    }
}

pub struct Session {
    backend: lspctl::Backend,
    /// Canonical.
    root: PathBuf,
    root_text: String,
    deadline: Instant,
    files: BTreeMap<String, Rc<SourceFile>>,
    shared: Arc<Shared>,
    warnings: Vec<Warning>,
    /// The name of the server that answered last.
    server: Option<String>,
    /// The Owner generation that answered last.
    generation: Option<String>,
    /// The one that the command line names.
    chosen: Option<String>,
    limit: Option<Duration>,
    routes: Option<Rc<Routes>>,
    /// By the name of the server.
    rust_analyzers: BTreeMap<String, bool>,
    /// The Owner generations last seen without work an answer depends on, and whether the server itself said that it is
    /// done; `None` before the first look.
    idle: Option<BTreeMap<String, bool>>,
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

/// Why a server answers "nothing" about what exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gap {
    Indexing,
    /// With the server's own words.
    NotLoaded(String),
}

impl Gap {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Indexing => "server_indexing",
            Self::NotLoaded(_) => "project_not_loaded",
        }
    }

    /// The refusal of a command that would otherwise say that there is nothing.
    pub fn refusal(&self) -> Failure {
        let (retry, message) = match self {
            Self::Indexing => (
                "safe",
                "the language server is still indexing and has not found the symbol yet; retry, or raise --timeout".to_owned(),
            ),
            Self::NotLoaded(told) => ("after_change", not_loaded(told)),
        };
        Failure {
            retry,
            ..Failure::new(self.code(), Exit::Unavailable, message)
        }
    }

    fn warning(&self) -> String {
        match self {
            Self::Indexing => {
                "the language server is still indexing; results may be missing".to_owned()
            }
            Self::NotLoaded(told) => not_loaded(told),
        }
    }
}

fn not_loaded(told: &str) -> String {
    format!(
        "the language server could not load the project and knows little or nothing of it: {told} {NOT_LOADED_FIX}"
    )
}

pub const NOT_LOADED_FIX: &str = "Make the project's own tool work in this directory and environment, for Rust `cargo metadata`, then run `scia backend session stop --workspace . --server NAME` and ask again";

pub struct Answer {
    pub result: QueryResult,
    /// Why the server may not know all of the project: what the answer lacks may exist.
    pub gap: Option<Gap>,
    /// False when the server lost open files it could not read again.
    pub refreshed: bool,
}

impl Session {
    /// `limit` is the backend's own, for the time before it sends or writes anything.
    pub fn open(options: &GlobalOptions, limit: Option<Duration>) -> Result<Self, Failure> {
        Self::sharing(options, limit, Arc::default())
    }

    /// As `open`, for one of several sessions with the same servers.
    pub fn sharing(
        options: &GlobalOptions,
        limit: Option<Duration>,
        shared: Arc<Shared>,
    ) -> Result<Self, Failure> {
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
            shared,
            warnings: Vec::new(),
            server: options.server.clone(),
            generation: None,
            chosen: options.server.clone(),
            limit,
            routes: None,
            rust_analyzers: BTreeMap::new(),
            idle: None,
            timings: Timings::default(),
            report_timings: options.timings,
            opened_at,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Does what reads files only to say more about an answer: the server that gave it stays the one that is told.
    pub fn aside<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        let server = self.server.clone();
        let done = read(self);
        self.server = server;
        done
    }

    /// The server that the command line names.
    pub fn chosen_server(&self) -> Option<&str> {
        self.chosen.as_deref()
    }

    /// The server that answers questions about the file.
    pub fn server_for(&self, file: &str, routes: &Routes) -> Option<String> {
        let server = self.chosen_server().or_else(|| routes.server_of(file));
        server.map(str::to_owned)
    }

    /// The server for questions that name no file.
    pub fn default_server(&mut self) -> Result<Option<String>, Failure> {
        if self.chosen.is_some() {
            return Ok(self.chosen.clone());
        }
        let routes = self.routes()?;
        Ok(routes.default_in(&self.root, self.time_left()))
    }

    /// Asks the server for questions that name no file.
    pub fn default_backend(&mut self) -> Result<lspctl::Backend, Failure> {
        let server = self.default_server()?;
        Ok(lspctl::Backend::open(
            &self.root,
            server.as_deref(),
            self.limit,
        )?)
    }

    /// Which server answers for which files, read once in a command.
    pub fn routes(&mut self) -> Result<Rc<Routes>, Failure> {
        if let Some(known) = &self.routes {
            return Ok(Rc::clone(known));
        }
        let setup = self.backend.setup()?;
        let routes = Rc::new(Routes::new(&setup.servers));
        Ok(Rc::clone(self.routes.insert(routes)))
    }

    /// Asks this server, also about files that others answer for.
    pub fn backend_of(&self, server: &str) -> Result<lspctl::Backend, Failure> {
        Ok(lspctl::Backend::open(&self.root, Some(server), self.limit)?)
    }

    /// Opens a file with the server. False when it does not take it.
    pub fn show(&mut self, backend: &lspctl::Backend, file: &str) -> bool {
        // Any question does. One for symbols needs no types, and tsserver works out those of the whole project anew for a
        // file that it has just opened. The Svelte server answers one for symbols only after a second.
        let symbols =
            |session: &mut Self| session.call(&|_| backend.document_symbols(Path::new(file)));
        let start = SourcePosition { line: 0, column: 0 };
        let hover = |session: &mut Self| session.call(&|_| backend.hover(Path::new(file), start));
        let script = projects::has_extension(file, &projects::SCRIPTS);
        let shown = if script { symbols(self) } else { hover(self) };
        match shown {
            Err(failure) if failure.code == "capability_unavailable" => {
                let shown = if script { hover(self) } else { symbols(self) };
                shown.is_ok()
            }
            shown => shown.is_ok(),
        }
    }

    /// The canonical root, as answers and locators name it.
    pub fn workspace(&self) -> &str {
        &self.root_text
    }

    /// The `meta` of an answer; one the server gave without its whole index or all its files is never better than
    /// partial.
    pub fn meta(&self, completeness: Completeness) -> Meta {
        let lacking = self.warnings.iter().any(|warning| {
            matches!(
                warning.code,
                "server_indexing" | "project_not_loaded" | "refresh_incomplete"
            )
        });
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

    /// A warning with the same code is replaced where it stands.
    pub fn warn(&mut self, code: &'static str, message: String) {
        let same = self
            .warnings
            .iter_mut()
            .find(|warning| warning.code == code);
        match same {
            Some(warning) => warning.message = message,
            None => self.warnings.push(Warning { code, message }),
        }
    }

    /// The warnings until now, which the answer then does not have.
    pub fn take_warnings(&mut self) -> Vec<Warning> {
        std::mem::take(&mut self.warnings)
    }

    /// The workspace-relative path of a FILE or DIR argument.
    ///
    /// In a directory of the workspace it may be meant from there, as in a shell, or from the root, as answers name files.
    /// One that fits both is refused, unless it begins with `./` or `../`.
    pub fn argument(&self, argument: &str) -> Result<String, Failure> {
        let current = current_directory()?;
        let from_root = self.root.join(argument);
        if !current.starts_with(&self.root) {
            return self.relative(&from_root);
        }
        let here = current.join(argument);
        let first = Path::new(argument).components().next();
        if matches!(first, Some(Component::CurDir | Component::ParentDir)) {
            return self.relative(&here);
        }
        match (paths::canonical(&here), paths::canonical(&from_root)) {
            (Ok(one), Ok(other)) if one != other => Err(Failure::new(
                "ambiguous_file",
                Exit::Input,
                format!(
                    "{argument} fits two places: write ./{argument} for {}, or {} for the one from the root",
                    here.display(),
                    from_root.display()
                ),
            )),
            (Err(_), Ok(_)) => self.relative(&from_root),
            _ => self.relative(&here),
        }
    }

    /// The canonical path relative to the workspace, `/` separated; the root itself is empty.
    pub fn relative(&self, path: &Path) -> Result<String, Failure> {
        let canonical = paths::canonical(path).map_err(|error| {
            let message = format!("cannot open {}: {error}", path.display());
            Failure::new("file_not_found", Exit::Input, message)
        })?;
        let relative = canonical.strip_prefix(&self.root).map_err(|_| {
            let message = format!("{} is outside the workspace", path.display());
            Failure::new("outside_workspace", Exit::Conflict, message)
        })?;
        text_of(relative).map(paths::slashed)
    }

    /// The decoded workspace-relative path in a file URI; `None` when it points elsewhere.
    pub fn file_of_uri(&self, uri: &str) -> Option<String> {
        let root = local_path(self.backend.workspace_uri())?;
        local_path(uri)?.strip_prefix(&root).map(str::to_owned)
    }

    /// The absolute path in a file URI; another kind of URI stays as it is.
    pub fn path_of_uri(&self, uri: &str) -> String {
        local_path(uri).unwrap_or_else(|| uri.to_owned())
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
        self.require_bytes(&source.file, &source.snapshot, evidence)
    }

    pub fn require_bytes(
        &self,
        file: &str,
        snapshot: &Snapshot,
        evidence: &Evidence,
    ) -> Result<(), Failure> {
        let shown = self.shown(evidence, file);
        if shown.is_some_and(|document| document.digest == snapshot.digest()) {
            return Ok(());
        }
        Err(source_changed(format!(
            "{file} changed after the symbol was found in it"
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

    /// The text of a file whose symbols nobody needs. `file` is relative to the workspace.
    pub fn text_alone(&mut self, file: &str) -> Result<Rc<Snapshot>, Failure> {
        self.must_be_regular(file)?;
        let snapshot = self.read_snapshot(file);
        snapshot
            .map(Rc::new)
            .map_err(|error| unsupported_file(file, &error))
    }

    fn must_be_regular(&self, file: &str) -> Result<(), Failure> {
        let regular = self.root.join(file).is_file();
        if regular {
            return Ok(());
        }
        let message = format!("{file} is not a regular file");
        Err(Failure::new("not_a_file", Exit::Input, message))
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

    /// To be called after a write: what was read before it is no longer what the files hold.
    pub fn forget_files(&mut self) {
        self.files.clear();
    }

    /// Asks for several components at once, before `file` is called for each: the Svelte server waits a second before it
    /// answers for one, and for ten no longer. Other servers work all the time, and the limit for one question would be
    /// for all of the files. What is wrong with a file is told by `file`.
    pub fn read_ahead<'a>(&mut self, files: impl IntoIterator<Item = &'a str>) {
        let unread = |file: &&str| has_extension(file, &COMPONENTS) && !self.has_read(file);
        let mut files: Vec<_> = files.into_iter().filter(unread).collect();
        files.retain(|file| !self.take_shared(file));
        for some in files.chunks(AT_ONCE) {
            // For the answers that others wait for, `file` waits too.
            let claim = self.shared.claim(some);
            let mut some: Vec<&String> = claim.files.iter().collect();
            some.retain(|file| !self.take_shared(file));
            // A server that has not answered in time may be ended, with all that it knows.
            if some.len() < 2 || self.time_left() < TIME_AT_ONCE {
                continue;
            }
            let asked: Vec<_> = some.iter().map(Path::new).collect();
            self.timings.backend_calls += 1;
            let answers = self.backend.symbols_of(&asked, self.time_left());
            for (file, answer) in some.iter().zip(answers.unwrap_or_default()) {
                if let Ok(answer) = answer {
                    self.stayed_idle(&answer.evidence);
                    self.share(file, &answer);
                    self.keep(file, answer);
                }
            }
        }
    }

    /// Whether the file is one that another session has asked about, and still as it was then.
    fn take_shared(&mut self, file: &str) -> bool {
        let known = self.shared.told().answers.get(file).cloned();
        known.is_some_and(|answer| self.keep(file, answer))
    }

    fn share(&self, file: &str, answer: &QueryResult) {
        if has_extension(file, &COMPONENTS) {
            let mut told = self.shared.told();
            told.answers.insert(file.to_owned(), answer.clone());
        }
    }

    /// Whether the file is still as the server was shown it.
    fn keep(&mut self, file: &str, answer: QueryResult) -> bool {
        let source = self.source_of(file, answer);
        let Ok(Some(source)) = source else {
            return false;
        };
        self.files.insert(file.to_owned(), Rc::new(source));
        true
    }

    /// Whether `file` has it without a question.
    pub fn has_read(&self, file: &str) -> bool {
        self.files.contains_key(file)
    }

    /// Reads and queries a file once per command. `path` is relative to the workspace.
    pub fn file(&mut self, path: &str) -> Result<Rc<SourceFile>, Failure> {
        let file = self.relative(&self.root.join(path))?;
        if let Some(known) = self.files.get(&file) {
            self.server = Some(known.evidence.server.clone());
            return Ok(Rc::clone(known));
        }
        self.must_be_regular(&file)?;
        let _claim = if has_extension(&file, &COMPONENTS) {
            // Not only for `time_left`: that is when the others get their answers at the latest.
            let time = self.deadline.saturating_duration_since(Instant::now());
            let claim = self.shared.claim_when_free(&file, time);
            Some(claim.ok_or_else(too_slow)?)
        } else {
            None
        };
        self.take_shared(&file);
        if let Some(known) = self.files.get(&file) {
            self.server = Some(known.evidence.server.clone());
            return Ok(Rc::clone(known));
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
        // rust-analyzer finds no symbols in any file while it loads the workspace, also when it loads it again. A component
        // may have none, and each question about one takes a second.
        let may_load = !has_extension(file, &COMPONENTS);
        let mut idle_polls = 0;
        while may_load && has_no_symbols(&answer) && idle_polls < SETTLED_POLLS {
            if Instant::now() + RESERVE >= self.deadline {
                return Err(Gap::Indexing.refusal());
            }
            std::thread::sleep(POLL);
            let idle = self.idle_generations()?;
            idle_polls = settled_polls(&idle, &answer.evidence.owner_generation, idle_polls);
            answer = self.call(&ask)?;
        }
        // That it is idle now proves nothing: this call may have started it, and it may only pause.
        self.stayed_idle(&answer.evidence);
        self.share(file, &answer);
        self.source_of(file, answer)
    }

    /// The file with what the server says are its symbols. `None` when the bytes on disk are not the ones it was shown.
    fn source_of(
        &mut self,
        file: &str,
        answer: QueryResult,
    ) -> Result<Option<SourceFile>, Failure> {
        let evidence = answer.evidence;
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
        let mut symbols = from_document_symbols(&answer.result, &uri, &snapshot, encoding)
            .map_err(|error| malformed(&error))?;
        if has_extension(file, &COMPONENTS) {
            let code = code_of(file, snapshot.text()).unwrap_or_default();
            end_with_their_bracket(&code, &mut symbols);
        }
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
        let mut gap = None;
        while !indexed {
            let settled = self.wait_for_index(&result.evidence.owner_generation)?;
            if !settled {
                gap = Some(Gap::Indexing);
                break;
            }
            result = self.call(&call)?;
            indexed = self.stayed_idle(&result.evidence);
        }
        let gap = failed_to_load(result.evidence.server_status.as_ref()).or(gap);
        if let Some(gap) = &gap {
            self.warn(gap.code(), gap.warning());
        }
        if let Some(told) = partly_loaded(result.evidence.server_status.as_ref()) {
            // In every answer, so only its beginning; `doctor` has the rest.
            let told: String = told.chars().take(PARTLY_LOADED_CHARACTERS).collect();
            let message = format!("results may be missing, the language server says: {told}");
            self.warn("project_partly_loaded", message);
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
            gap,
            refreshed: lost == 0,
        })
    }

    /// Where the server says that what stands at each place is defined, in the order of the places; `Null` where it says
    /// nothing or refuses, and `None` where that is not known: half of the time that was left was over, which keeps the
    /// rest for what the command has more to ask, or the question failed otherwise. For many small questions after one of
    /// `query`, which has waited for the index.
    pub fn definitions(&mut self, places: &[(&str, SourcePosition)]) -> Vec<Option<Value>> {
        let now = Instant::now();
        let until = now + self.deadline.saturating_duration_since(now) / 2;
        let mut found = vec![None; places.len()];
        let mut waiting: Vec<usize> = (0..places.len()).rev().collect();
        let routes = self.routes().ok();
        let first = places.first().zip(routes);
        let server = first.and_then(|((file, _), routes)| self.server_for(file, &routes));
        while !waiting.is_empty() && Instant::now() < until {
            let batch = waiting.split_off(waiting.len().saturating_sub(lspctl::MAX_PLACES));
            let asked = batch.iter().map(|index| {
                let (file, at) = places[*index];
                (Path::new(file), at)
            });
            self.timings.backend_calls += 1;
            let asked: Vec<_> = asked.collect();
            let time = until.saturating_duration_since(Instant::now());
            let before = waiting.len();
            if let Some(server) = &server {
                self.stop_checking(server);
            }
            match self.backend.definitions(&asked, time) {
                Ok(answers) => {
                    for (index, answer) in batch.into_iter().zip(answers) {
                        match answer {
                            Ok(answer) => found[index] = Some(answer),
                            Err(failure) if failure.code == "server_error" => {
                                found[index] = Some(Value::Null);
                            }
                            failed if is_transient(&failed) => waiting.push(index),
                            Err(_) => {}
                        }
                    }
                }
                failed if is_transient(&failed) => waiting.extend(batch),
                Err(_) => {}
            }
            if waiting.len() > before {
                std::thread::sleep(POLL);
            }
        }
        found
    }

    /// Whether there is time for another question, with some kept back for the answer itself.
    pub fn has_time(&self) -> bool {
        Instant::now() + RESERVE < self.deadline
    }

    /// The answer to a question that may take long in a large project, as the first one about a common name does. When
    /// the backend waits no longer, it is asked again: rust-analyzer keeps what it has worked out. Not when there is less
    /// time left than the last try took, because a command that ends in the middle of a question loses all it has.
    pub fn patiently(
        &mut self,
        ask: impl Fn(&mut Self) -> Result<Answer, Failure>,
    ) -> Result<Answer, Failure> {
        let mut began = Instant::now();
        let mut answer = ask(self);
        while is_slow(&answer) && self.time_left() > began.elapsed() {
            began = Instant::now();
            answer = ask(self);
        }
        let slow = is_slow(&answer);
        answer.map_err(|failure| {
            let message = if slow {
                format!("{}. {WITH_MORE_TIME}", failure.message)
            } else {
                failure.message
            };
            Failure { message, ..failure }
        })
    }

    /// The time for work before the answer.
    pub fn time_left(&self) -> Duration {
        let left = self.deadline.saturating_duration_since(Instant::now());
        left.saturating_sub(RESERVE)
    }

    /// Looks which Owners are idle, once in a command: one that is not seen here has to settle. A command that depends on
    /// the index looks before its first call, because that may start the server, and a server that has just started pauses.
    pub fn look_for_idle(&mut self) -> Result<(), Failure> {
        if self.idle.is_none() {
            self.idle = Some(self.idle_generations()?);
        }
        Ok(())
    }

    fn is_idle(&self, generation: &str) -> bool {
        let idle = self.idle.as_ref();
        idle.is_some_and(|idle| idle.contains_key(generation))
    }

    /// Whether the Owner was idle both before the question and when it answered.
    fn stayed_idle(&mut self, evidence: &Evidence) -> bool {
        if let Some(idle) = &mut self.idle
            && !is_done(&evidence.progress, quiescent(evidence))
        {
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
            idle_polls = settled_polls(&idle, generation, idle_polls);
            self.idle = Some(idle);
            if idle_polls >= SETTLED_POLLS {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The Owner generations of this workspace that run no work an answer depends on. One the backend does not list
    /// counts as busy: it leaves out an Owner that is slow to reply.
    fn idle_generations(&mut self) -> Result<BTreeMap<String, bool>, Failure> {
        self.timings.backend_calls += 1;
        let sessions = self.backend.sessions()?;
        Ok(sessions
            .as_array()
            .into_iter()
            .flatten()
            .filter(|session| session_is_done(session))
            .filter_map(|session| {
                let generation = session["ownerGeneration"].as_str()?.to_owned();
                Some((generation, session["serverStatus"]["quiescent"] == true))
            })
            .collect())
    }

    /// Asks again while files change under the question, and when the Owner refused the connection. Only for calls that
    /// change nothing.
    fn call(
        &mut self,
        call: &impl Fn(&lspctl::Backend) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<QueryResult, Failure> {
        self.timings.backend_calls += 1;
        let began = Instant::now();
        let mut answer = call(&self.backend);
        while is_transient(&answer) && Instant::now() + POLL < self.deadline {
            std::thread::sleep(POLL);
            self.timings.backend_calls += 1;
            answer = call(&self.backend);
        }
        let answer = answer.map_err(|failure| {
            let lost = failure.code == "transport_failed";
            let slow = failure.code == "request_timeout";
            let failure = Failure::from(failure);
            // The backend cannot know that the lost request only read.
            let retry = if lost || slow { "safe" } else { failure.retry };
            let message = if slow {
                TOO_SLOW.to_owned()
            } else {
                failure.message
            };
            Failure {
                retry,
                message,
                ..failure
            }
        })?;
        self.server = Some(answer.evidence.server.clone());
        self.generation = Some(answer.evidence.owner_generation.clone());
        if began.elapsed() > SLOW {
            self.stop_checking(&answer.evidence.server);
        }
        Ok(answer)
    }

    /// Ends what a server for scripts does unasked, so that the next questions need not wait for it.
    fn stop_checking(&mut self, server: &str) {
        let routes = self.routes();
        let scripts = routes.is_ok_and(|routes| routes.server_of("a.ts") == Some(server));
        let backend = self.backend_of(server).ok().filter(|_| scripts);
        if let Some(backend) = backend {
            self.timings.backend_calls += 1;
            tsserver::stop_checking(&backend);
        }
    }

    /// A question that is none about a symbol, and does not depend on the index. It must change nothing.
    pub fn other(
        &mut self,
        call: &impl Fn(&lspctl::Backend) -> Result<QueryResult, lspctl::Failure>,
    ) -> Result<QueryResult, Failure> {
        self.call(call)
    }

    /// Starts the server unless it runs, waits for its index, and gives what it declared it can do.
    pub fn start(&mut self) -> Result<Value, Failure> {
        // The first question of a cold server, because it can only be answered after the index was begun: right after
        // its start a server looks idle.
        self.look_for_idle()?;
        projects::show_any(self)?;
        let backend = self.default_backend()?;
        let asked = self.query(|_| backend.workspace_symbols("scia", 1));
        let unsupported = asked
            .as_ref()
            .is_err_and(|failure| failure.code == "capability_unavailable");
        if !unsupported {
            asked?;
        }
        let mut capabilities = self.call(&|_| backend.capabilities())?;
        if unsupported {
            let settled = self.wait_for_index(&capabilities.evidence.owner_generation)?;
            if !settled {
                self.warn(Gap::Indexing.code(), Gap::Indexing.warning());
            }
        }
        Ok(capabilities.result["providers"].take())
    }

    /// Whether the rules measured on rust-analyzer apply to the server.
    pub fn is_rust_analyzer(&mut self, server: &str) -> Result<bool, Failure> {
        if let Some(known) = self.rust_analyzers.get(server) {
            return Ok(*known);
        }
        let backend = self.backend_of(server)?;
        let capabilities = self.call(&|_| backend.capabilities())?;
        let name = &capabilities.result["initializeResult"]["serverInfo"]["name"];
        let answer = name == "rust-analyzer";
        self.rust_analyzers.insert(server.to_owned(), answer);
        Ok(answer)
    }
}

/// For a file that another session has been asking about for all of the time.
fn too_slow() -> Failure {
    Failure {
        retry: "safe",
        ..Failure::new("timeout", Exit::Unavailable, TOO_SLOW)
    }
}

fn has_no_symbols(answer: &QueryResult) -> bool {
    answer.result.as_array().is_none_or(Vec::is_empty)
}

/// How many polls in a row have now shown the generation idle; enough of them when the server itself says that it is done.
fn settled_polls(idle: &BTreeMap<String, bool>, generation: &str, before: usize) -> usize {
    match idle.get(generation) {
        None => 0,
        Some(false) => before + 1,
        Some(true) => SETTLED_POLLS,
    }
}

fn quiescent(evidence: &Evidence) -> Option<bool> {
    let status = evidence.server_status.as_ref();
    status.map(|status| status.quiescent)
}

/// What the server complains of although it loaded the project, such as dependencies or macros it cannot see into.
pub fn partly_loaded(status: Option<&ServerStatus>) -> Option<&str> {
    let status = status.filter(|status| status.health == "warning")?;
    Some(status.message.as_deref().unwrap_or_default())
}

pub fn failed_to_load(status: Option<&ServerStatus>) -> Option<Gap> {
    let status = status.filter(|status| status.health == "error")?;
    Some(Gap::NotLoaded(status.message.clone().unwrap_or_default()))
}

/// Whether a session as the backend lists it runs no work an answer depends on. One that is initializing has not begun.
pub fn session_is_done(session: &Value) -> bool {
    let progress = session["progress"].as_array();
    session["state"] != "initializing"
        && progress.is_some_and(|progress| {
            is_done(progress, session["serverStatus"]["quiescent"].as_bool())
        })
}

/// `cargo check` runs under progress too, but no answer waits for it.
fn is_done(progress: &[Value], quiescent: Option<bool>) -> bool {
    quiescent != Some(false)
        && progress.iter().all(|work| {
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

/// Whether the server had no answer in the time of one question, see `call`.
fn is_slow(answer: &Result<Answer, Failure>) -> bool {
    let slow = |failure: &Failure| failure.code == "timeout" && failure.retry == "safe";
    answer.as_ref().is_err_and(slow)
}

fn is_transient<T>(answer: &Result<T, lspctl::Failure>) -> bool {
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
    let chosen = match options.workspace.first() {
        Some(path) => path.clone(),
        None => enclosing_workspace(&current_directory()?).ok_or_else(|| {
            let message = "no enclosing directory holds .git; pass --workspace PATH";
            Failure::new("workspace_not_found", Exit::Input, message)
        })?,
    };
    canonical_root(&chosen)
}

pub fn canonical_root(path: &Path) -> Result<PathBuf, Failure> {
    paths::canonical(path).map_err(|error| {
        let message = format!(
            "cannot open the workspace {}: {error}; pass --workspace PATH",
            path.display()
        );
        Failure::new("workspace_not_found", Exit::Input, message)
    })
}

pub fn current_directory() -> Result<PathBuf, Failure> {
    std::env::current_dir()
        .and_then(|path| paths::canonical(&path))
        .map_err(|error| {
            let message =
                format!("cannot read the current directory: {error}; pass --workspace PATH");
            Failure::new("workspace_not_found", Exit::Input, message)
        })
}

/// `.git` is a directory in a repository and a file in a git worktree; either way the root is the directory holding it.
pub fn enclosing_workspace(start: &Path) -> Option<PathBuf> {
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

/// The path in a file URI. A server may write the drive of Windows otherwise than the backend does.
fn local_path(uri: &str) -> Option<String> {
    let path = percent_decoded(uri.strip_prefix("file://")?)?;
    Some(paths::comparable(&path))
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
        let done = |progress: &[Value]| is_done(progress, None);
        assert!(done(&progress(&[])));
        assert!(done(&progress(&["rust-analyzer/flycheck/0"])));
        assert!(!done(&progress(&[
            "rust-analyzer/flycheck/0",
            "rustAnalyzer/Indexing"
        ])));
        assert!(!done(&[json!({"token": 7})]));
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
            server_status: None,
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
        session.idle = Some(BTreeMap::from([("gen_1".to_owned(), false)]));
        assert!(session.stayed_idle(&idle));
        assert!(!session.stayed_idle(&busy));
        // The index was finished between this question and its answer.
        assert!(!session.stayed_idle(&idle));

        // It runs no work, but says itself that it is not done.
        session.idle = Some(BTreeMap::from([("gen_1".to_owned(), true)]));
        let mut pausing = idle;
        pausing.server_status = Some(ServerStatus {
            health: "ok".to_owned(),
            quiescent: false,
            message: None,
        });
        assert!(!session.stayed_idle(&pausing));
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
