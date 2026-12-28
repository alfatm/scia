//! The tool `repl` of `scia mcp --repl`: Python that asks scia, for questions whose names come from the answer before.
//!
//! The code runs in `python3`, one process for each session, so that agents that share this server do not share their
//! variables. A question of the code comes back here and runs scia like a call of the tool of that name.
//!
//! Python can write any file, whatever scia refuses. So a user has to ask for this tool.

use std::io::{BufRead, BufReader, Error, ErrorKind, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::cli::{default_bytes, parse_duration};
use crate::mcp::{Place, Tool};
use crate::output::Format;
use crate::schema::ANSWERS;

pub const NAME: &str = "repl";

/// Claude Code cuts longer ones.
pub const INSTRUCTIONS: &str = include_str!("../skills/repl.md");

const DESCRIPTION: &str = include_str!("../skills/repl-tool.md");

const PROGRAM: &str = include_str!("repl.py");

const PYTHON: &str = "python3";

/// The one that is longest unused ends when there would be more.
const MAX_SESSIONS: usize = 16;

const TIMEOUT: Duration = Duration::from_secs(110);

/// The code gets the whole answer, and what of it reaches the agent the code decides.
const ALL_BYTES: usize = 64 * 1024 * 1024;

/// What a function has like most others: a description names it once.
const COMMON: [&str; 7] = [
    "all",
    "limit",
    "max_output_bytes",
    "offset",
    "server",
    "timeout",
    "workspace",
];

type Asked<'a> = &'a dyn Fn(&Tool, &Map<String, Value>) -> Result<Value, String>;

#[derive(Default)]
pub struct Repl {
    /// The last used is the last.
    sessions: Mutex<Vec<Session>>,
    started: AtomicUsize,
}

#[derive(Clone)]
struct Session {
    id: String,
    python: Arc<Mutex<Python>>,
}

/// The process ends with it.
struct Python {
    child: Child,
    requests: ChildStdin,
    answers: BufReader<ChildStdout>,
}

/// What came of the code.
struct Outcome {
    text: String,
    failed: bool,
    /// The variables that the session has now.
    names: Vec<String>,
}

struct Call<'a> {
    code: &'a str,
    session: Option<&'a str>,
    timeout: Duration,
    bytes: usize,
}

/// The one tool, as the client gets it.
pub fn listed(tools: &[Tool]) -> Value {
    let functions: Vec<String> = tools.iter().map(signature).collect();
    let description = DESCRIPTION.replace("FUNCTIONS", &functions.join(", s."));
    let bytes = default_bytes(Format::Compact, NAME);
    json!({
        "name": NAME,
        "description": description.trim(),
        "inputSchema": {
            "type": "object",
            "properties": {
                "code": {"type": "string", "description": "Python"},
                "session": {"type": "string", "description": "The one an earlier answer named, to have its variables"},
                "timeout": {"type": "string", "description": format!("As 5m [default: {}s]", TIMEOUT.as_secs())},
                "max_output_bytes": {"type": "integer", "description": format!("[default: {bytes}]")},
            },
            "required": ["code"],
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true},
        "_meta": {"anthropic/alwaysLoad": true},
    })
}

fn signature(tool: &Tool) -> String {
    let own = tool.parameters.iter().map(|one| one.name.as_str());
    let own = own.filter(|name| !COMMON.contains(name));
    // `in` is a word of Python.
    let names: Vec<&str> = own
        .map(|name| if name == "in" { "in_" } else { name })
        .collect();
    format!("{}({})", tool.name(), names.join(", "))
}

/// What the program in Python is told of the functions before the first call.
fn hello(tools: &[Tool]) -> Value {
    let tools: Vec<Value> = tools
        .iter()
        .map(|tool| {
            let parameters: Vec<Value> = tool
                .parameters
                .iter()
                .map(|one| json!([one.name, one.schema["description"]]))
                .collect();
            let positional = tool
                .parameters
                .iter()
                .filter(|one| matches!(one.place, Place::Positional | Place::StandardInput));
            let positional: Vec<&str> = positional.map(|one| one.name.as_str()).collect();
            json!({
                "name": tool.name(),
                "command": tool.command,
                "description": tool.description,
                "parameters": parameters,
                "positional": positional,
                "common": COMMON,
            })
        })
        .collect();
    json!({"schemas": ANSWERS, "tools": tools})
}

impl<'a> Call<'a> {
    fn new(given: &'a Map<String, Value>) -> Result<Self, String> {
        let known = ["code", "session", "timeout", "max_output_bytes"];
        let unknown = given.keys().find(|name| !known.contains(&name.as_str()));
        if let Some(unknown) = unknown {
            let known = known.join(", ");
            return Err(format!(
                "{NAME} has no parameter {unknown:?}; it takes {known}"
            ));
        }
        let code = given.get("code").and_then(Value::as_str);
        let timeout = match given.get("timeout").and_then(Value::as_str) {
            Some(text) => parse_duration(text).map_err(|why| format!("\"timeout\": {why}"))?,
            None => TIMEOUT,
        };
        let bytes = given.get("max_output_bytes").and_then(Value::as_u64);
        Ok(Self {
            code: code.ok_or_else(|| format!("{NAME} needs \"code\", a text"))?,
            session: given
                .get("session")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty()),
            timeout,
            bytes: match bytes {
                Some(bytes) => usize::try_from(bytes)
                    .unwrap_or(ALL_BYTES)
                    .clamp(1, ALL_BYTES),
                None => default_bytes(Format::Compact, NAME),
            },
        })
    }
}

impl Repl {
    /// The answer to the agent, and whether it is a failure.
    pub fn call(&self, given: &Map<String, Value>, tools: &[Tool], ask: Asked) -> (String, bool) {
        let ran = Call::new(given).and_then(|call| self.run(&call, tools, ask));
        match ran {
            Ok(outcome) => (outcome.text, outcome.failed),
            Err(message) => (format!("error {message}"), true),
        }
    }

    fn run(&self, call: &Call, tools: &[Tool], ask: Asked) -> Result<Outcome, String> {
        let known = call.session.map(|id| self.known(id)).transpose()?;
        let is_new = known.is_none();
        let session = match known {
            Some(session) => session,
            None => self.start(tools)?,
        };
        let ran = match session.python.try_lock() {
            Ok(mut python) => python.run(call, tools, ask),
            Err(TryLockError::WouldBlock) => {
                let id = session.id;
                return Err(format!("session_busy: another call still runs in {id}"));
            }
            Err(TryLockError::Poisoned(_)) => Err(Error::from(ErrorKind::BrokenPipe)),
        };
        let mut outcome = ran.map_err(|error| {
            self.forget(&session.id);
            format!(
                "session_ended: Python has stopped ({error}), and the variables are gone. If the code called `apply`, \
                 files may have been written: do not repeat it, ask `s.recovery_status()`"
            )
        })?;
        if is_new && !outcome.names.is_empty() {
            let (id, names) = (&session.id, outcome.names.join(", "));
            outcome.text = format!("session {id} keeps {names}\n{}", outcome.text);
            self.keep(session);
        }
        Ok(outcome)
    }

    fn known(&self, id: &str) -> Result<Session, String> {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let place = sessions.iter().position(|session| session.id == id);
        let place = place.ok_or_else(|| {
            format!(
                "session_unknown: there is no session {id:?}, or not any more, and its variables are gone: leave \
                 `session` out, and set them again"
            )
        })?;
        let session = sessions.remove(place);
        sessions.push(session.clone());
        Ok(session)
    }

    fn start(&self, tools: &[Tool]) -> Result<Session, String> {
        let number = self.started.fetch_add(1, Ordering::Relaxed);
        let python = Python::start(tools).map_err(|error| {
            format!("python_not_started: `{PYTHON}`: {error}; without it use `scia mcp`, which has a tool for each command")
        })?;
        Ok(Session {
            // Another server, before this one or beside it, may have had the same number.
            id: format!("{}-{number}", std::process::id()),
            python: Arc::new(Mutex::new(python)),
        })
    }

    fn keep(&self, session: Session) {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.push(session);
        if sessions.len() > MAX_SESSIONS {
            sessions.remove(0);
        }
    }

    fn forget(&self, id: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.retain(|session| session.id != id);
    }
}

impl Python {
    fn start(tools: &[Tool]) -> std::io::Result<Self> {
        // Isolated: a module of the project must not take the place of one of Python's.
        let mut child = Command::new(PYTHON)
            .args(["-I", "-X", "utf8", "-c", PROGRAM])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let (requests, answers) = pipes.ok_or(ErrorKind::BrokenPipe)?;
        let mut python = Self {
            child,
            requests,
            answers: BufReader::new(answers),
        };
        python.send(&hello(tools))?;
        Ok(python)
    }

    fn send(&mut self, message: &Value) -> std::io::Result<()> {
        writeln!(self.requests, "{message}")?;
        self.requests.flush()
    }

    /// `None` when the process has ended.
    fn receive(&mut self) -> std::io::Result<Option<Value>> {
        let mut line = String::new();
        self.answers.read_line(&mut line)?;
        if line.is_empty() {
            return Ok(None);
        }
        Ok(serde_json::from_str(&line)?)
    }

    /// Answers what the code asks until it is through.
    fn run(&mut self, call: &Call, tools: &[Tool], ask: Asked) -> std::io::Result<Outcome> {
        let seconds = call.timeout.as_secs().max(1);
        self.send(&json!({"code": call.code, "seconds": seconds, "bytes": call.bytes}))?;
        while let Some(mut message) = self.receive()? {
            if let Some(text) = message["text"].as_str() {
                let names = message["names"].as_array().into_iter().flatten();
                return Ok(Outcome {
                    text: text.to_owned(),
                    failed: message["failed"] == true,
                    names: names.filter_map(Value::as_str).map(str::to_owned).collect(),
                });
            }
            let name = message["ask"].take();
            let tool = tools.iter().find(|tool| Value::from(tool.name()) == name);
            let answer = match (tool, message["arguments"].take()) {
                (Some(tool), Value::Object(given)) => {
                    ask(tool, &whole(tool, given, &message["seconds"]))
                }
                _ => Err(format!("no function is called {name}")),
            };
            self.send(&match answer {
                Ok(answer) => json!({"answer": answer}),
                Err(why) => json!({"refusal": why}),
            })?;
        }
        Err(ErrorKind::UnexpectedEof.into())
    }
}

impl Drop for Python {
    fn drop(&mut self) {
        // It may have ended already.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Asks for the whole answer, where an agent that reads it itself would get a page.
fn whole(tool: &Tool, mut given: Map<String, Value>, seconds: &Value) -> Map<String, Value> {
    let has = |name: &str| tool.parameters.iter().any(|one| one.name == name);
    // In `find` that is each name in which the letters of the pattern stand somewhere, and in `diagnostics` the project.
    let pages = has("all") && has("offset") && tool.command != "find";
    if pages
        && !["limit", "offset", "all"]
            .iter()
            .any(|name| given.contains_key(*name))
    {
        given.insert("all".to_owned(), json!(true));
    }
    // Which function a use stands in is what most code goes on with.
    if tool.command == "refs" && !given.contains_key("count") && !given.contains_key("group_by") {
        given.insert("group_by".to_owned(), json!("symbol"));
    }
    if has("max_output_bytes") && !given.contains_key("max_output_bytes") {
        given.insert("max_output_bytes".to_owned(), json!(ALL_BYTES));
    }
    if has("timeout") && !given.contains_key("timeout") {
        given.insert("timeout".to_owned(), json!(format!("{seconds}s")));
    }
    given
}
