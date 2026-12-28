//! The tool `repl` of `scia mcp --repl`: Python that asks scia, for questions whose names come from the answer before.
//!
//! The code runs in `python3`, one process for each session, so that agents that share this server do not share their
//! variables. A question of the code comes back here and runs scia like a call of the tool of that name.
//!
//! Python can write any file, whatever scia refuses. So a user has to ask for this tool.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::cli::{default_bytes, parse_duration};
use crate::mcp::{Parameter, Place, Tool};
use crate::output::Format;
use crate::paths;
use crate::schema::ANSWERS;

pub const NAME: &str = "repl";

/// Claude Code cuts longer ones.
pub const INSTRUCTIONS: &str = include_str!("../skills/repl.md");

const DESCRIPTION: &str = include_str!("../skills/repl-tool.md");

const PROGRAM: &str = include_str!("repl.py");

const PYTHON: &str = "python3";

/// `None` where there can be a REPL: its time limits and pipes are those of Unix.
pub const REFUSAL: Option<&str> = if cfg!(unix) {
    None
} else {
    Some("--repl does not work on Windows; leave it out, and there is a tool for each command")
};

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

/// The agent names its session, because agents that run at the same time have one server and no name of their own there.
#[derive(Default)]
pub struct Repl {
    /// The last used is the last.
    sessions: Mutex<Vec<Session>>,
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
}

struct Call<'a> {
    code: &'a str,
    session: &'a str,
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
                "session": {
                    "type": "string",
                    "description": "A name of your own for this task, as `callers-of-apply`: calls with the same one share their variables",
                },
                "timeout": {"type": "string", "description": format!("As 5m [default: {}s]", TIMEOUT.as_secs())},
                "max_output_bytes": {"type": "integer", "description": format!("[default: {bytes}]")},
            },
            "required": ["code", "session"],
        },
        "annotations": {"readOnlyHint": false, "destructiveHint": true, "openWorldHint": true},
        "_meta": {"anthropic/alwaysLoad": true},
    })
}

fn signature(tool: &Tool) -> String {
    // `in` is a word of Python.
    let names: Vec<&str> = own(tool)
        .into_iter()
        .map(|name| if name == "in" { "in_" } else { name })
        .collect();
    format!("{}({})", tool.name(), names.join(", "))
}

/// The parameters that need no name, in this order: what a command is about, the new text, and the rest of its own.
fn own(tool: &Tool) -> Vec<&str> {
    let mut own: Vec<&Parameter> = tool
        .parameters
        .iter()
        .filter(|one| !COMMON.contains(&one.name.as_str()))
        .collect();
    own.sort_by_key(|one| match one.place {
        Place::Positional => 0,
        Place::StandardInput => 1,
        _ => 2,
    });
    own.into_iter().map(|one| one.name.as_str()).collect()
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
            json!({
                "name": tool.name(),
                "command": tool.command,
                "description": tool.description,
                "parameters": parameters,
                "positional": own(tool),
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
        let text = |name: &str| {
            let text = given.get(name).and_then(Value::as_str);
            text.ok_or_else(|| format!("{NAME} needs {name:?}, a text"))
        };
        let timeout = match given.get("timeout") {
            Some(Value::Null) | None => TIMEOUT,
            Some(Value::Number(seconds)) => parse_duration(&format!("{seconds}s"))
                .map_err(|why| format!("\"timeout\": {why}"))?,
            Some(given) => parse_duration(given.as_str().unwrap_or_default())
                .map_err(|why| format!("\"timeout\": {why}"))?,
        };
        let bytes = match given.get("max_output_bytes") {
            Some(Value::Null) | None => default_bytes(Format::Compact, NAME),
            Some(given) => given
                .as_u64()
                .and_then(|bytes| usize::try_from(bytes).ok())
                .ok_or("\"max_output_bytes\" takes a whole number")?,
        };
        Ok(Self {
            code: text("code")?,
            session: text("session")?,
            timeout,
            bytes,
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
        let id = call.session;
        let session = self.session(id, tools).map_err(|error| {
            format!("python_not_started: `{PYTHON}`: {error}; without it use `scia mcp`, which has a tool for each command")
        })?;
        // Behind another call of that name, which ends by its own time limit.
        let ran = match session.python.lock() {
            Ok(mut python) => python.run(call, tools, ask),
            Err(_) => Err(ErrorKind::BrokenPipe.into()),
        };
        ran.map_err(|error| {
            let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            // Another call may have started one of that name since.
            sessions.retain(|known| !Arc::ptr_eq(&known.python, &session.python));
            format!(
                "session_ended: Python has stopped ({error}), and the variables are gone. If the code called `apply`, \
                 files may have been written: do not repeat it, ask `s.recovery_status()`"
            )
        })
    }

    /// The one of that name, or a new one.
    fn session(&self, id: &str, tools: &[Tool]) -> std::io::Result<Session> {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let known = sessions.iter().position(|session| session.id == id);
        let session = match known {
            Some(place) => sessions.remove(place),
            None => Session {
                id: id.to_owned(),
                python: Arc::new(Mutex::new(Python::start(tools)?)),
            },
        };
        if sessions.len() == MAX_SESSIONS {
            sessions.remove(0);
        }
        sessions.push(session.clone());
        Ok(session)
    }
}

/// Why nobody should be told of the REPL here.
pub fn refusal() -> Option<String> {
    let there = || paths::command(PYTHON).arg("--version").output();
    match REFUSAL {
        Some(why) => Some(why.to_owned()),
        None if there().is_ok_and(|told| told.status.success()) => None,
        None => Some(format!(
            "--repl takes `{PYTHON}`, which is not there; install it, or leave --repl out"
        )),
    }
}

impl Python {
    fn start(tools: &[Tool]) -> std::io::Result<Self> {
        if let Some(why) = REFUSAL {
            return Err(std::io::Error::new(ErrorKind::Unsupported, why));
        }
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
                return Ok(Outcome {
                    text: text.to_owned(),
                    failed: message["failed"] == true,
                });
            }
            let name = message["ask"].take();
            let tool = tools.iter().find(|tool| name == tool.name().as_str());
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
    if tool.command == "refs"
        && given.get("count") != Some(&json!(true))
        && !given.contains_key("group_by")
    {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// An agent writes its first code by what these texts say.
    #[test]
    fn the_texts_name_functions_and_fields_as_they_are() {
        let tools = Tool::all();
        let functions: BTreeSet<String> = tools.iter().map(Tool::name).collect();
        let answers: Value = serde_json::from_str(ANSWERS).unwrap();
        let fields = |of: &str| answers["$defs"][of]["properties"].clone();
        for text in [INSTRUCTIONS, DESCRIPTION] {
            let calls = text.split("s.").skip(1);
            let named = calls.filter_map(|rest| {
                let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
                rest[end..].starts_with('(').then(|| rest[..end].to_owned())
            });
            let mut named: BTreeSet<String> = named.collect();
            named.remove("info");
            assert!(named.len() > 3 && named.is_subset(&functions), "{named:?}");
            assert!((1..=4096).contains(&text.len()));
        }
        for (letter, item) in [("u.", "referenceItem"), ("c.", "callItem")] {
            let named = DESCRIPTION.split([' ', '{', '[', '(', ',', ':', '}', '\n']);
            let named: Vec<&str> = named.filter_map(|word| word.strip_prefix(letter)).collect();
            assert!(named.len() > 3, "{named:?}");
            for name in named {
                assert!(fields(item)[name].is_object(), "{letter}{name}");
            }
        }
        // It is put before every session.
        let size = listed(&tools).to_string().len();
        assert!(size < 4_000, "{size} bytes");
    }
}
