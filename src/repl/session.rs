//! One session of the REPL, a process of its own: a fault of the interpreter ends no other session, and not the server.
//!
//! It gets one JSON a line and answers so. What its code asks of scia it asks the process that has started it.
//!
//! The code sees no files, network or environment. What it must not hide from the agent is kept here, out of its reach.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, ErrorKind, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use monty::{MontyRepl, ReplProgress, ReplStartError};
use monty_types::{
    CallArgs, CompileOptions, ExcType, ExtFunctionResult, ModuleFile, MontyException, MontyObject,
    MontyUuid, NameLookupResult, OsFunctionCall, PrintWriter, PrintWriterCallback, ResourceLimits,
    ResourceTracker,
};
use ruff_python_ast::Stmt;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use serde_json::{Map, Value, json};

use super::answer::{files_in, notes, with_places};
use super::hello;
use crate::mcp::Tool;
use crate::schema::ANSWERS;

const PRELUDE: &str = include_str!("prelude.py");

/// The file the prelude is for Monty. A traceback leaves out its lines.
const MODULE: &str = "/scia_repl.py";

const IMPORT: &str =
    "from scia_repl import s, SciaError, names_in as dir, show as __show__, tell as __tell__";

/// What gives the value of the last line to [`Session::shown`].
const SHOW: &str = "__show__((";

/// What the prelude calls, as functions of the module `scia_host`.
const OURS: [&str; 6] = ["ask", "preview", "schemas", "shown", "tools", "used"];

/// What the code runs in may take so long to stop after its time is over, then the whole process ends.
const GRACE: Duration = Duration::from_secs(10);

/// What it takes at most to tell which answers the code has looked at.
const LAST: Duration = Duration::from_secs(5);

const NO_FILES: &str = "the code sees no files, network or environment; `s.read` and `s.outline` read a definition and a \
    file, and for the rest use your other tools";

/// How many bytes the values of the code may take, then it is stopped.
const MEMORY: usize = 1 << 30;

/// How many bytes this process may take, then it ends. An answer of scia is here several times while it is read.
const ALL_MEMORY: usize = 2 * MEMORY;

/// How many of the notes above an answer are shown.
const NOTES: usize = 30;

/// What an answer came from.
struct Source {
    label: String,
    workspace: String,
    at: SystemTime,
    files: BTreeSet<String>,
}

struct Preview {
    id: String,
    warnings: Value,
    /// The lines of the diff and of the warnings: a form of it without them is not whole.
    needed: BTreeMap<String, usize>,
    /// Whether the last answer about it had all of the diff.
    whole: bool,
    /// Each form that shows all of it.
    texts: Vec<BTreeMap<String, usize>>,
    /// Whether the agent has seen it.
    approved: bool,
    /// Whether the agent has heard that it is to be shown.
    told: bool,
}

/// What the code prints. Only the beginning is kept, and how much there was.
#[derive(Default)]
struct Printed {
    text: String,
    size: usize,
    limit: usize,
}

struct Session {
    tools: Vec<Tool>,
    requests: Box<dyn Iterator<Item = std::io::Result<String>>>,
    answers: Box<dyn Write>,
    guard: Sender<Option<Instant>>,
    /// Of this call.
    deadline: Instant,
    seconds: u64,
    printed: Printed,
    /// The value of the last line.
    shown: String,
    notes: Vec<String>,
    /// What came of each `apply` of this call.
    applied: Vec<String>,
    /// By the ID without a mark.
    previews: BTreeMap<String, Preview>,
    sources: Vec<Source>,
    /// Whether the prelude has told which answers the code of this call has looked at.
    heard: bool,
    /// Whether no call was before this one.
    first: bool,
}

/// Why code did not run to its end.
enum Stop {
    Raised(MontyException),
    OutOfTime,
    /// `return` in this line, and code after it.
    Returns(usize),
}

/// The session after a part of the code, and why that did not run to its end.
type Ran = (MontyRepl, Result<(), Stop>);

type Progress = Result<ReplProgress, Box<ReplStartError>>;

/// The process that has started this one is gone.
struct Alone;

/// Runs until its input is closed.
pub fn serve() -> std::io::Result<()> {
    let requests = Box::new(std::io::stdin().lock().lines());
    let mut session = Session::new(requests, Box::new(std::io::stdout()));
    monty_alloc::set_hard_limit(Some(ALL_MEMORY)).map_err(std::io::Error::other)?;
    let mut repl = session.started()?;
    while let Some(request) = session.receive() {
        let answered = session.answer(repl, &request);
        let Ok((next, answer)) = answered else {
            return Ok(());
        };
        repl = next;
        session.send(&answer)?;
    }
    Ok(())
}

/// Ends the process when the code cannot be stopped. It takes the time at which the code has to be through, or `None` while
/// none runs.
fn guard() -> Sender<Option<Instant>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut until = None;
        while let Some(next) = next_time(&receiver, until) {
            until = next;
        }
    });
    sender
}

fn next_time(
    receiver: &Receiver<Option<Instant>>,
    until: Option<Instant>,
) -> Option<Option<Instant>> {
    let Some(until) = until else {
        return receiver.recv().ok();
    };
    let left = (until + GRACE).saturating_duration_since(Instant::now());
    let next = receiver.recv_timeout(left);
    if next == Err(RecvTimeoutError::Timeout) {
        std::process::exit(1);
    }
    next.ok()
}

impl Session {
    fn new(
        requests: Box<dyn Iterator<Item = std::io::Result<String>>>,
        answers: Box<dyn Write>,
    ) -> Self {
        Self {
            tools: Tool::all(),
            requests,
            answers,
            guard: guard(),
            deadline: Instant::now(),
            seconds: 0,
            printed: Printed::default(),
            shown: String::new(),
            notes: Vec::new(),
            applied: Vec::new(),
            previews: BTreeMap::new(),
            sources: Vec::new(),
            heard: false,
            first: true,
        }
    }

    /// The interpreter with what the code finds in it.
    fn started(&mut self) -> std::io::Result<MontyRepl> {
        let tracker = ResourceTracker::new(ResourceLimits::default().max_memory(MEMORY));
        let repl = MontyRepl::new("repl", tracker, CompileOptions::default());
        // It asks nothing, and takes a moment.
        self.deadline = Instant::now() + Duration::from_secs(60);
        let started = self.feed(repl, IMPORT);
        let _ = self.guard.send(None);
        match started {
            Ok((repl, Ok(()))) => Ok(repl),
            Ok((_, Err(Stop::Raised(error)))) => Err(std::io::Error::other(error.to_string())),
            Ok((_, Err(_))) | Err(Alone) => Err(ErrorKind::TimedOut.into()),
        }
    }

    fn send(&mut self, message: &Value) -> std::io::Result<()> {
        writeln!(self.answers, "{message}")?;
        self.answers.flush()
    }

    /// `None` when there will be no more.
    fn receive(&mut self) -> Option<Value> {
        let line = self.requests.next()?.ok()?;
        serde_json::from_str(&line).ok()
    }

    /// Runs the code of one call.
    fn answer(
        &mut self,
        mut repl: MontyRepl,
        request: &Value,
    ) -> Result<(MontyRepl, Value), Alone> {
        let code = request["code"].as_str().unwrap_or_default();
        let limit = request["bytes"].as_u64().unwrap_or_default();
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        self.seconds = request["seconds"].as_u64().unwrap_or(1);
        self.deadline = Instant::now() + Duration::from_secs(self.seconds);
        self.printed = Printed {
            limit,
            ..Printed::default()
        };
        self.shown.clear();
        self.notes.clear();
        self.applied.clear();
        // Earlier code may have used these names. When its variables leave no memory for this, it may still delete them.
        (repl, _) = self.feed(repl, IMPORT)?;
        let (parts, mut ran) = match parts(code) {
            Ok(parts) => (parts, Ok(())),
            Err(stop) => (Vec::new(), Err(stop)),
        };
        for part in parts {
            if ran.is_ok() {
                (repl, ran) = self.feed(repl, &part)?;
            }
        }
        // Also when its time is over.
        self.deadline = self.deadline.max(Instant::now() + LAST);
        self.heard = false;
        let (repl, _) = self.feed(repl, "__tell__()")?;
        if !self.heard {
            (0..self.sources.len()).for_each(|number| self.used(number));
        }
        // The guard is gone only with the process.
        let _ = self.guard.send(None);
        let error = ran.err().map(|stop| self.failure(&stop));
        let text = self.told(error.as_deref().unwrap_or_default());
        self.first = false;
        Ok((repl, json!({"text": text, "failed": error.is_some()})))
    }

    /// Runs a part of the code, and answers what it asks.
    fn feed(&mut self, mut repl: MontyRepl, code: &str) -> Result<Ran, Alone> {
        let _ = self.guard.send(Some(self.deadline));
        repl.tracker_mut().set_max_feed_duration(self.left());
        let mut printed = std::mem::take(&mut self.printed);
        let print = PrintWriter::Callback(&mut printed);
        let mut ran = self.ran(repl.feed_start(code, Vec::new(), print));
        while let Err(waiting) = ran {
            let progress = self.resumed(*waiting, &mut printed)?;
            ran = self.ran(progress);
        }
        self.printed = printed;
        ran.map_err(|_| Alone)
    }

    /// Or what the code waits for.
    fn ran(&self, progress: Progress) -> Result<Ran, Box<ReplProgress>> {
        match progress {
            Ok(ReplProgress::Complete { repl, .. }) => Ok((repl, Ok(()))),
            Ok(waiting) => Err(Box::new(waiting)),
            Err(failed) if self.left().is_zero() => Ok((failed.repl, Err(Stop::OutOfTime))),
            Err(failed) => Ok((failed.repl, Err(Stop::Raised(failed.error)))),
        }
    }

    /// Gives the code what it waits for, or stops it when the time is over.
    fn resumed(
        &mut self,
        mut waiting: ReplProgress,
        printed: &mut Printed,
    ) -> Result<Progress, Alone> {
        let answer = match &waiting {
            ReplProgress::FunctionCall(call) => self.called(&call.function_name, &call.args)?,
            ReplProgress::OsCall(call) => self.asked_of_system(&call.function_call),
            _ => MontyObject::none().into(),
        };
        // The time in which scia was asked is not in the interpreter's own count.
        let left = self.left();
        let tracker = waiting.tracker_mut();
        tracker.set_max_feed_duration(tracker.feed_elapsed() + left);
        let print = PrintWriter::Callback(printed);
        // No `except` of the code takes this one.
        let late = MontyException::new(ExcType::TimeoutError, None);
        Ok(match waiting {
            ReplProgress::FunctionCall(call) if left.is_zero() => call.abort(late, print),
            ReplProgress::OsCall(call) if left.is_zero() => call.abort(late, print),
            ReplProgress::FunctionCall(call) => call.resume(answer, print),
            ReplProgress::OsCall(call) => call.resume(answer, print),
            ReplProgress::NameLookup(lookup) => lookup.resume(NameLookupResult::Undefined, print),
            ReplProgress::ResolveFutures(futures) => {
                let message = "nothing here is to be awaited".to_owned();
                let error = MontyException::new(ExcType::RuntimeError, Some(message));
                futures.abort(error, print)
            }
            complete @ ReplProgress::Complete { .. } => Ok(complete),
        })
    }

    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Answers a call of the prelude.
    fn called(&mut self, name: &str, given: &CallArgs) -> Result<ExtFunctionResult, Alone> {
        let given: Vec<&str> = given.args().filter_map(|given| given.as_str()).collect();
        let answer = match (name, given.as_slice()) {
            ("ask", [name, label, arguments]) => {
                let arguments = serde_json::from_str(arguments).unwrap_or_default();
                self.ask(name, label, arguments)?.to_string()
            }
            ("schemas", []) => ANSWERS.to_owned(),
            ("tools", []) => hello(&self.tools).to_string(),
            ("shown", [value]) => {
                (*value).clone_into(&mut self.shown);
                String::new()
            }
            ("preview", [id, form]) => {
                let preview = self.previews.get_mut(own_id(id));
                // Of one that is cut nothing shows all.
                if let Some(preview) = preview.filter(|preview| preview.whole) {
                    let form = lines_of(form);
                    if holds(&form, &preview.needed) {
                        preview.texts.push(form);
                    }
                }
                String::new()
            }
            ("used", [numbers]) => {
                let numbers: Vec<usize> = serde_json::from_str(numbers).unwrap_or_default();
                self.heard = true;
                for number in numbers {
                    self.used(number);
                }
                String::new()
            }
            _ => return Ok(ExtFunctionResult::NotFound(name.to_owned())),
        };
        Ok(MontyObject::string(answer).into())
    }

    /// Answers what the code asks of the system.
    fn asked_of_system(&self, call: &OsFunctionCall) -> ExtFunctionResult {
        match call {
            OsFunctionCall::Import(import) if import.module == "scia_repl" => {
                ExtFunctionResult::ModuleFile(ModuleFile {
                    path: MODULE.to_owned(),
                    source: PRELUDE.to_owned(),
                })
            }
            OsFunctionCall::Import(import) if import.module == "scia_host" => {
                let functions = OURS.map(|name| {
                    let function = MontyObject::function(name, None);
                    (MontyObject::string(name), function)
                });
                let id = MontyUuid::from_u128(1);
                MontyObject::module("scia_host", id, functions).into()
            }
            OsFunctionCall::Import(import) => {
                let message = format!(
                    "No module named {:?}: the code runs in a sandbox with a part of Python's own library",
                    import.module
                );
                MontyException::new(ExcType::ModuleNotFoundError, Some(message)).into()
            }
            OsFunctionCall::Sleep(time) | OsFunctionCall::SystemSleep(time) => {
                std::thread::sleep((*time).min(self.left()));
                MontyObject::none().into()
            }
            OsFunctionCall::Time(_) => {
                let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
                MontyObject::float(since.unwrap_or_default().as_secs_f64()).into()
            }
            OsFunctionCall::GetTypeHints(_) => call.no_handler_result(),
            _ => {
                let message = format!("{}: {NO_FILES}", call.name());
                MontyException::new(ExcType::PermissionError, Some(message)).into()
            }
        }
    }

    /// The answer with its number, or the error.
    fn ask(
        &mut self,
        name: &str,
        label: &str,
        mut arguments: Map<String, Value>,
    ) -> Result<Value, Alone> {
        let failed = |code: &str, why: &str| json!({"error": {"code": code, "message": why}});
        if name == "apply" && arguments.contains_key("id") {
            let given = arguments["id"].as_str().unwrap_or_default().to_owned();
            match self.shown_before(&given) {
                Ok(id) => arguments["id"] = json!(id),
                Err(why) => return Ok(failed("preview_not_shown", &why)),
            }
        }
        let left = self.left();
        if left.is_zero() {
            // Nobody reads this: the code is stopped.
            return Ok(failed("not_run", "the time is over"));
        }
        // It ends by its own time limit, and what it wrote has to be told.
        let _ = self.guard.send(None);
        let asked = json!({"ask": name, "arguments": arguments, "seconds": left.as_secs().max(1)});
        self.send(&asked).map_err(|_| Alone)?;
        let mut answer = self.receive().ok_or(Alone)?;
        let _ = self.guard.send(Some(self.deadline));
        if name == "apply" {
            // Here, because the time may be over now, and the code may hide it.
            self.applied.push(format!("{label} {}", outcome(&answer)));
        }
        if let Some(why) = answer["refusal"].as_str() {
            return Ok(failed("not_run", why));
        }
        let mut envelope = answer["answer"].take();
        if envelope["ok"] != true {
            return Ok(json!({"error": envelope["error"]}));
        }
        // The server may have nothing to say.
        let result = Some(envelope["result"].take()).filter(Value::is_object);
        let mut result = result.unwrap_or_else(|| json!({}));
        let meta = &envelope["meta"];
        for note in notes(label, &result, meta) {
            self.note(note);
        }
        let mut files = BTreeSet::new();
        files_in(&result, &mut files);
        let workspace = envelope["workspace"].as_str().unwrap_or_default();
        self.sources.push(Source {
            label: label.to_owned(),
            workspace: workspace.to_owned(),
            at: SystemTime::now(),
            files,
        });
        with_places(&mut result, meta);
        if result["previewId"].is_string() && result.get("receiptId").is_none() {
            self.previewed(name, &mut result);
        }
        Ok(json!({"number": self.sources.len() - 1, "result": result}))
    }

    fn note(&mut self, note: String) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    /// The ID as the preview had it, when the agent has seen what it changes.
    fn shown_before(&self, given: &str) -> Result<String, String> {
        let Some(preview) = self.previews.get(own_id(given)) else {
            // `preview_show` does not know which lines a rename leaves.
            return Err(format!(
                "{given} is not of this session: make the edit here again, print it whole, and apply it in a later call"
            ));
        };
        if !preview.approved {
            return Err(format!(
                "print the preview {given} whole, and apply it in a later call"
            ));
        }
        Ok(preview.id.clone())
    }

    /// Notes what has to be printed before the edit may be written.
    fn previewed(&mut self, name: &str, result: &mut Value) {
        let id = result["previewId"].as_str().unwrap_or_default().to_owned();
        let own = own_id(&id).to_owned();
        if name != "preview_show" {
            let warnings = result["warnings"].clone();
            self.previews.entry(own.clone()).or_insert(Preview {
                id,
                warnings,
                needed: BTreeMap::new(),
                whole: false,
                texts: Vec::new(),
                approved: false,
                told: false,
            });
        }
        let Some(preview) = self.previews.get_mut(&own) else {
            return;
        };
        result["warnings"] = preview.warnings.clone();
        preview.whole = result.get("diff").is_some() && result["diffTruncated"] != true;
        let warnings = preview.warnings.as_array().into_iter().flatten();
        let needed: Vec<&str> = std::iter::once(&result["diff"])
            .chain(warnings)
            .filter_map(Value::as_str)
            .collect();
        preview.needed = lines_of(&needed.join("\n"));
        // Between two of them there may be none.
        preview.needed.remove("");
    }

    /// Tells when a file that the answer names has changed since.
    fn used(&mut self, number: usize) {
        let Some(source) = self.sources.get(number) else {
            return;
        };
        let changed = |file: &&String| {
            let path = Path::new(&source.workspace).join(file);
            let time = path.metadata().and_then(|metadata| metadata.modified());
            time.map_or(true, |time| time > source.at)
        };
        let changed = source.files.iter().find(changed);
        let note = changed.map(|file| {
            format!(
                "{} was answered before {file} was changed: ask again",
                source.label
            )
        });
        if let Some(note) = note {
            self.note(note);
        }
    }

    fn failure(&self, stop: &Stop) -> String {
        let error = match stop {
            Stop::Raised(error) => error,
            Stop::OutOfTime => {
                return format!(
                    "error timeout: stopped after {} s; what was set before is kept. Ask for less, or pass `timeout`",
                    self.seconds
                );
            }
            Stop::Returns(line) => {
                return format!(
                    "error in your code, and nothing of it has run: line {line} has a `return` outside of a function. \
                     Only the last line may have one: put the code into a function, or the value into a variable"
                );
            }
        };
        let mut text = in_own_code(error).to_string();
        let message = error.message().unwrap_or_default();
        let hint = match error.exc_type() {
            ExcType::NameError if self.first => Some(
                "This `session` is new, or has ended since: it has no variables of earlier calls"
                    .to_owned(),
            ),
            ExcType::AttributeError if message.starts_with("'Scia'") => {
                let names: Vec<String> = self.tools.iter().map(Tool::name).collect();
                Some(format!("There are: {}", names.join(", ")))
            }
            ExcType::AttributeError if message.starts_with("'Answer'") => Some(
                "Print the answer to see its fields; `s.info(\"refs\")` tells those of `s.refs`"
                    .to_owned(),
            ),
            ExcType::TypeError if message.contains("Answer is not JSON serializable") => Some(
                "Pass `answer.as_dict()`, or for a list of them `default=lambda one: one.as_dict()`".to_owned(),
            ),
            // Monty looks at the arguments of `open` before it asks for the file.
            ExcType::TypeError if message.starts_with("'errors' argument") => {
                Some(NO_FILES.to_owned())
            }
            ExcType::MemoryError => Some(
                "The code gets 1 GiB: `del` large variables, or nothing else may run".to_owned(),
            ),
            _ => None,
        };
        if let Some(hint) = hint {
            text = format!("{}\n{hint}", text.trim_end());
        }
        format!(
            "error in your code; what was set before is kept\n{}",
            text.trim_end()
        )
    }

    /// What the agent gets: what the code cannot take away, what it has printed, the value of its last line, and the error.
    fn told(&mut self, failed: &str) -> String {
        let limit = self.printed.limit;
        let mut printed = self.printed.text.as_str();
        if printed.len() == self.printed.size {
            // Else what was cut would seem to be all.
            printed = printed.trim_end_matches('\n');
        }
        let hidden = self.printed.size - self.printed.text.len();
        let both = [printed, &self.shown];
        let both: Vec<&str> = both.into_iter().filter(|part| !part.is_empty()).collect();
        let mut text = both.join("\n");
        // Of what was printed only the beginning is in `text`.
        let whole = text.len() + hidden;
        // The end tells what is wrong, so it goes first.
        let error = cut(failed, limit);
        let left = limit - error.len();
        text.truncate(cut(&text, left).len());
        let mut notes: Vec<String> = Vec::new();
        if error.len() < failed.len() {
            notes.push(format!(
                "NOT COMPLETE: the error has {} bytes, and these are the first {limit}",
                failed.len()
            ));
        }
        if whole > left {
            notes.push(format!(
                "NOT COMPLETE: the output has {whole} bytes, and these are the first {left}: print less"
            ));
        }
        notes.extend(self.notes.iter().take(NOTES).cloned());
        if self.notes.len() > NOTES {
            notes.push(format!(
                "and {} more such lines; ask about fewer symbols in a call",
                self.notes.len() - NOTES
            ));
        }
        let there = lines_of(&text);
        for preview in self.previews.values_mut() {
            preview.approved |= preview.texts.iter().any(|form| holds(&there, form));
            if !preview.approved && !preview.told {
                preview.told = true;
                let id = &preview.id;
                let what = if preview.texts.is_empty() {
                    format!("`s.preview_show('{id}')`")
                } else {
                    "it".to_owned()
                };
                notes.push(format!(
                    "preview {id} was made and not shown whole: print {what} before you apply it"
                ));
            }
        }
        let above = self.applied.iter().chain(&notes);
        let mut lines: Vec<String> = above.map(|line| format!("! {line}")).collect();
        let below = [text.as_str(), error].into_iter();
        lines.extend(below.filter(|part| !part.is_empty()).map(str::to_owned));
        if lines.is_empty() {
            return "nothing was printed, and the last line has no value".to_owned();
        }
        lines.join("\n")
    }
}

/// The code, and for its last line, when that is an expression or gives one back, a call that shows its value. It stands
/// where it stood, for the numbers of the lines.
fn parts(code: &str) -> Result<Vec<String>, Stop> {
    // What cannot be read Monty refuses with the reason.
    let parsed = ruff_python_parser::parse_module(code).ok();
    let body = parsed
        .as_ref()
        .map(|parsed| parsed.syntax().body.as_slice());
    let body = body.unwrap_or_default();
    let but_last = match body.split_last() {
        Some((last, before)) if last.is_return_stmt() => before,
        _ => body,
    };
    let mut returns = Returns::default();
    returns.visit_body(but_last);
    if let Some(place) = returns.0 {
        return Err(Stop::Returns(code[..place].matches('\n').count() + 1));
    }
    let last = body.last().and_then(|last| {
        let shown = last.as_expr_stmt().map(|shown| (shown.range, &shown.value));
        let returned = last.as_return_stmt();
        let returned = returned.and_then(|last| Some((last.range, last.value.as_ref()?)));
        let (whole, value) = shown.or(returned)?;
        let end = whole.end().to_usize();
        // Brackets around the value are not in its own range.
        let word = if last.is_return_stmt() {
            "return".len()
        } else {
            0
        };
        let start = whole.start().to_usize();
        (!value.is_yield_expr()).then_some((start, start + word..end))
    });
    let Some((start, value)) = last else {
        return Ok(vec![code.to_owned()]);
    };
    let (before, value) = (&code[..start], &code[value]);
    let lines = "\n".repeat(before.matches('\n').count());
    // The last bracket in a line of its own, because a comment may stand before it.
    let shown = format!("{lines}{SHOW}{value}\n))");
    // It may stand in the line behind this one's.
    let before = before.trim_end().trim_end_matches('\\');
    Ok(vec![before.to_owned(), shown])
}

/// Where the code has a `return` outside of a function. Monty ends there and does not say so, and what follows would run.
#[derive(Default)]
struct Returns(Option<usize>);

impl<'a> StatementVisitor<'a> for Returns {
    fn visit_stmt(&mut self, statement: &'a Stmt) {
        match statement {
            Stmt::Return(found) => self.0 = self.0.or(Some(found.range.start().to_usize())),
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
            other => walk_stmt(self, other),
        }
    }
}

/// Without the lines of the prelude, and without the call that shows a value.
fn in_own_code(error: &MontyException) -> MontyException {
    let frames = error.traceback().iter();
    let frames = frames.filter(|frame| frame.filename != MODULE).cloned();
    let frames = frames.map(|mut frame| {
        let own = frame.preview_line.as_deref();
        let own = own
            .and_then(|line| line.strip_prefix(SHOW))
            .map(str::to_owned);
        if let Some(own) = own {
            let added = u32::try_from(SHOW.len()).unwrap_or_default();
            for place in [&mut frame.start, &mut frame.end] {
                place.column = place.column.saturating_sub(added).max(1);
            }
            // The whole call failed: there is no place in it.
            frame.hide_caret |= frame.start.column == 1 && frame.end.line != frame.start.line;
            frame.preview_line = Some(own.into());
        }
        frame
    });
    let message = error.message().map(str::to_owned);
    MontyException::with_traceback(error.exc_type(), message, frames.collect())
}

/// A rename that lists other mentions has a mark behind the ID.
fn own_id(preview: &str) -> &str {
    preview.strip_suffix("-unchecked").unwrap_or(preview)
}

fn outcome(answer: &Value) -> String {
    if answer.get("refusal").is_some() {
        return "was not run".to_owned();
    }
    let envelope = &answer["answer"];
    let text = |value: &Value| value.as_str().unwrap_or("unknown").to_owned();
    if envelope["ok"] == true {
        let result = &envelope["result"];
        let receipt = text(&result["receiptId"]);
        return format!("outcome {}, receipt {receipt}", text(&result["outcome"]));
    }
    format!("failed: {}", text(&envelope["error"]["code"]))
}

/// How often each line stands there, so that a preview may be printed with an indent or among other text.
fn lines_of(text: &str) -> BTreeMap<String, usize> {
    let mut lines = BTreeMap::new();
    for line in text.lines() {
        *lines.entry(line.trim().to_owned()).or_default() += 1;
    }
    lines
}

/// Whether all these lines are among those of `text`, as often.
fn holds(text: &BTreeMap<String, usize>, lines: &BTreeMap<String, usize>) -> bool {
    let mut lines = lines.iter();
    lines.all(|(line, count)| text.get(line).is_some_and(|there| there >= count))
}

/// The first bytes, up to the end of a character.
fn cut(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

impl Printed {
    fn add(&mut self, text: &str) {
        self.size += text.len();
        let left = self.limit.saturating_sub(self.text.len());
        // Behind a gap nothing more is kept.
        if self.size - text.len() == self.text.len() {
            self.text.push_str(cut(text, left));
        }
    }
}

impl PrintWriterCallback for Printed {
    fn stdout_write(&mut self, output: Cow<'_, str>) -> Result<(), MontyException> {
        self.add(&output);
        Ok(())
    }

    fn stdout_push(&mut self, end: char) -> Result<(), MontyException> {
        self.add(end.encode_utf8(&mut [0; 4]));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers to these calls, each a code and how many bytes it may print. scia answers with `answers`, in this order.
    fn told(calls: &[(&str, usize)], answers: &[Value]) -> Vec<(String, bool)> {
        let seconds = 1;
        let mut requests: Vec<Value> = Vec::new();
        let mut answers = answers.iter();
        for (code, bytes) in calls {
            requests.push(json!({"code": code, "seconds": seconds, "bytes": bytes}));
            let asked = code.matches("s.").count();
            requests.extend(answers.by_ref().take(asked).cloned());
        }
        let requests = requests.into_iter().map(|request| Ok(request.to_string()));
        let mut session = Session::new(Box::new(requests), Box::new(std::io::sink()));
        let mut repl = session.started().unwrap();
        let mut told = Vec::new();
        while let Some(request) = session.receive() {
            let answered = session.answer(repl, &request);
            let Ok((next, answer)) = answered else {
                panic!("the session ended at {request}");
            };
            repl = next;
            let text = answer["text"].as_str().unwrap().to_owned();
            told.push((text, answer["failed"] == true));
        }
        assert_eq!(told.len(), calls.len());
        told
    }

    /// An answer of scia.
    fn answered(result: &Value) -> Value {
        json!({"answer": {"ok": true, "workspace": "/", "result": result, "meta": {}}})
    }

    #[test]
    fn the_value_of_the_last_line_is_shown() {
        for (code, expected) in [
            ("1 + 1", "2"),
            ("a = 1\n(a,\n a)  # both", "(1, 1)"),
            ("print('a')\n'b'", "a\nb"),
            ("return 'я'", "я"),
            ("a = 1; a", "1"),
            ("a = 1\n\\\na", "1"),
            (
                "a = 1",
                "nothing was printed, and the last line has no value",
            ),
            (
                "None",
                "nothing was printed, and the last line has no value",
            ),
            (
                "return",
                "nothing was printed, and the last line has no value",
            ),
            ("", "nothing was printed, and the last line has no value"),
        ] {
            let told = told(&[(code, 100)], &[]);
            assert_eq!(told, [(expected.to_owned(), false)], "{code}");
        }
    }

    /// Monty ends the code there without a word, and then the last line would run.
    #[test]
    fn a_return_before_the_end_is_refused_and_nothing_runs() {
        for code in [
            "a = 1\nfor u in [1, 2]:\n    if u == 2: return u\n'none'",
            "a = 1\ntry:\n    return 2\nfinally:\n    pass",
        ] {
            let told = told(&[(code, 1000), ("a", 1000)], &[]);
            let (text, failed) = &told[0];
            assert!(*failed && text.contains("line 3 has a `return`"), "{text}");
            assert!(told[1].1 && told[1].0.contains("NameError"), "{told:?}");
        }
        let own = "def f():\n    return 1\nf()";
        assert_eq!(told(&[(own, 100)], &[]), [("1".to_owned(), false)]);
    }

    #[test]
    fn what_was_cut_is_told_also_behind_empty_lines() {
        let told = told(&[("print('a' * 7 + chr(10) * 2)\nprint('b')", 10)], &[]);
        let first = "! NOT COMPLETE: the output has 12 bytes, and these are the first 10";
        assert!(told[0].0.starts_with(first), "{told:?}");
    }

    #[test]
    fn a_name_of_ours_that_the_code_has_used_is_back_in_the_next_call() {
        let none = answered(&json!({"items": [], "total": 0}));
        let codes = ["for s in 'ab': pass", "len(s.refs('one'))"];
        let told = told(&codes.map(|code| (code, 1000)), &[none]);
        assert_eq!(told[1], ("0".to_owned(), false));
    }

    /// Here the prelude cannot tell which answers the code has looked at.
    #[test]
    fn an_old_answer_is_told_whatever_the_code_does() {
        let uses = answered(&json!({"items": [{"file": "gone.rs", "line": 1}], "total": 1}));
        let code = "r = s.refs('one')\nprint(r.total)\n__tell__ = 1";
        let told = told(&[(code, 1000)], &[uses]);
        let first = "! s.refs('one') was answered before gone.rs was changed: ask again";
        assert!(told[0].0.starts_with(first), "{told:?}");
    }

    #[test]
    fn an_error_names_the_line_as_the_agent_wrote_it() {
        let told = told(&[("a = 1\n\na.b", 1000), ("a = (", 1000), ("a", 1000)], &[]);
        let (text, failed) = &told[0];
        assert!(
            *failed && text.contains("line 3, in <module>\n    a.b\n"),
            "{text}"
        );
        for hidden in ["__show__", MODULE] {
            assert!(!text.contains(hidden), "{text}");
        }
        assert!(told[1].1 && told[1].0.contains("SyntaxError"), "{told:?}");
        assert_eq!(told[2], ("1".to_owned(), false));
    }

    #[test]
    fn an_answer_has_the_fields_that_its_command_may_give() {
        let uses = answered(&json!({
            "items": [{"file": "a.rs", "line": 3, "column": 1, "endLine": 3, "endColumn": 2, "text": "one()"}],
            "total": 1,
        }));
        let code = "import json\nr = s.refs('one')\nu = r[0]\n\
                    (len(r), bool(r), u.line, u.symbol, r.total, dir(u)[:3], json.dumps(u.as_dict())[:16])";
        let told = told(
            &[(code, 1000), ("u.lines", 1000), ("json.dumps(r)", 1000)],
            &[uses],
        );
        // Above it stands that there is no such file.
        let value = told[0].0.lines().last();
        let expected =
            "(1, True, 3, None, 1, ['as_dict', 'column', 'endColumn'], '{\"column\": 1, \"e')";
        assert_eq!(value, Some(expected));
        for (told, expected) in told[1..].iter().zip(["AttributeError", "as_dict()"]) {
            assert!(told.1 && told.0.contains(expected), "{told:?}");
        }
    }

    #[test]
    fn an_empty_list_is_false() {
        let none = answered(&json!({"items": [], "total": 0}));
        let told = told(&[("'some' if s.refs('one') else 'none'", 100)], &[none]);
        assert_eq!(told, [("none".to_owned(), false)]);
    }

    /// What an agent has not seen it must not write.
    #[test]
    fn a_preview_counts_as_seen_only_with_all_its_lines() {
        let mut preview = answered(&json!({
            "previewId": "prv_1", "diff": "-one()\n+two()\n", "diffTruncated": false, "files": ["a.rs"],
        }));
        let warning = json!({"code": "rename_scope", "message": "only the uses it knows"});
        preview["answer"]["meta"] = json!({"warnings": [warning]});
        let applied = answered(&json!({"receiptId": "rcp_1", "outcome": "applied"}));
        let made = "p = s.rename('one', 'two')";
        let last = |shown: &str, bytes: usize, answers: &[Value]| {
            let calls = [(made, 1000), (shown, bytes), ("s.apply(p)", 1000)];
            told(&calls, answers).pop().unwrap()
        };
        for (shown, bytes) in [
            ("p.diff.splitlines()[0]", 1000),
            ("p", 12),
            ("p.files", 1000),
        ] {
            let (text, failed) = last(shown, bytes, std::slice::from_ref(&preview));
            assert!(
                failed && text.contains("preview_not_shown"),
                "{shown}: {text}"
            );
        }
        // The code gives a form of its own.
        for faked in [
            "import scia_host\nscia_host.preview('prv_1', '')",
            "import scia_repl\nscia_repl.in_full = lambda *_: 'ok'\np = s.rename('one', 'two')\n'ok'",
        ] {
            let again = [preview.clone(), preview.clone()];
            let (text, failed) = last(faked, 1000, &again[..=faked.matches("s.r").count()]);
            assert!(
                failed && text.contains("preview_not_shown"),
                "{faked}: {text}"
            );
        }
        for shown in ["p", "print(p)", "[p]"] {
            let (text, failed) = last(shown, 1000, &[preview.clone(), applied.clone()]);
            assert!(!failed, "{shown}: {text}");
            let first = "! s.apply('prv_1') outcome applied, receipt rcp_1\n";
            assert!(text.starts_with(first), "{text}");
        }
    }
}
