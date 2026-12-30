//! `scia mcp`: the commands as tools for an MCP client, and `scia mcp install`, which tells a client about it.
//!
//! Each call runs scia itself with the arguments made from the tool's parameters. So a call has the time limit, the
//! refusals and the answer of the command, and one that hangs or dies leaves the others alone.
//!
//! Read on 2026-12-26: a client of the revision 2026-07-28, which has no `initialize`, falls back to it when
//! `server/discover` is refused (<https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio>). So the
//! older revisions below are enough for both.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};

use crate::backend::{
    canonical_root, current_directory, enclosing_workspace, text_of, workspace_root,
};
use crate::cli::{Client, GlobalOptions, default_bytes, names_in};
use crate::commands::is_everywhere;
use crate::gain::{Question, Session};
use crate::output::{Exit, Failure, Format, Meta, of_each_symbol, other_symbols, tells_failure};
use crate::paths;
use crate::repl::{self, Repl};
use crate::schema;
use crate::setup::NOWHERE;
use crate::symbols::Selector;

/// The newest first.
const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];

/// Claude Code cuts longer ones.
const INSTRUCTIONS: &str = include_str!("../skills/mcp.md");

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

/// What a tool does to the source files.
#[derive(Clone, Copy, PartialEq)]
enum Effect {
    Reads,
    /// Leaves a record of its own that a later `apply` can write.
    Previews,
    Writes,
}

/// The commands that are tools. Not here: those about scia itself, and those an agent has no need of beside the others,
/// because each tool costs every session its description.
const TOOLS: [(&str, Effect); 22] = [
    ("act", Effect::Previews),
    ("actions", Effect::Reads),
    ("apply", Effect::Writes),
    ("calls", Effect::Reads),
    ("changes", Effect::Reads),
    ("definition", Effect::Reads),
    ("delete", Effect::Previews),
    ("diagnostics", Effect::Reads),
    ("doctor", Effect::Reads),
    ("find", Effect::Reads),
    ("hover", Effect::Reads),
    ("implementations", Effect::Reads),
    ("insert", Effect::Previews),
    ("inspect", Effect::Reads),
    ("outline", Effect::Reads),
    ("preview show", Effect::Reads),
    ("read", Effect::Reads),
    ("receipt show", Effect::Reads),
    ("recovery status", Effect::Reads),
    ("refs", Effect::Reads),
    ("rename", Effect::Previews),
    ("replace", Effect::Previews),
];

/// Claude Code puts these before the model at once, and lets it search for the others. Each costs every request of every
/// session its description, so only those that agents call in most tasks and that save them most.
const HOT: [&str; 2] = ["inspect", "refs"];

/// The client that lets the model search for the tools that are not hot, by the name it gives of itself. Others put all of
/// them before the model.
const SEARCHING_CLIENT: &str = "claude-code";

/// Whether a tool has a parameter of every command. Each is described again in every tool that has it.
fn offered(command: &str, option: &str) -> bool {
    match option {
        // Elsewhere the files tell the server, unless the user has declared two for the same files.
        "server" => matches!(command, "diagnostics" | "doctor"),
        "timeout" => !matches!(
            command,
            "apply" | "preview show" | "receipt show" | "recovery status"
        ),
        // The files that are cut there `receipt_show` has.
        "max_output_bytes" => command != "apply",
        _ => true,
    }
}

pub struct Tool {
    /// As it is typed.
    pub command: &'static str,
    effect: Effect,
    pub description: String,
    pub parameters: Vec<Parameter>,
}

pub struct Parameter {
    /// The one clap knows.
    argument: String,
    pub name: String,
    pub place: Place,
    required: bool,
    /// JSON Schema of the value, with its description.
    pub schema: Value,
}

/// Where the value goes on the command line.
pub enum Place {
    Positional,
    Option(String),
    Flag(String),
    StandardInput,
    Workspace,
}

/// A command line that a call stands for.
#[derive(Debug, PartialEq)]
pub struct Line {
    arguments: Vec<String>,
    input: Option<String>,
    workspace: Option<String>,
}

impl Tool {
    pub fn name(&self) -> String {
        self.command.replace([' ', '-'], "_")
    }

    /// Clients refuse a schema that asks for one of several parameters, so the description does.
    fn new(name: &'static str, effect: Effect, command: &clap::Command) -> Self {
        let about = command.get_about().map(ToString::to_string);
        let mut description = about.unwrap_or_default();
        let arguments = command.get_arguments();
        let mut parameters: Vec<Parameter> = arguments
            .filter(|argument| offered(name, argument.get_id().as_str()))
            .flat_map(|argument| parameters(name, argument))
            .collect();
        for group in command.get_groups().filter(|group| group.is_required_set()) {
            let of_group = |parameter: &&mut Parameter| {
                let mut members = group.get_args();
                members.any(|id| id.as_str() == parameter.argument)
            };
            let mut members: Vec<&mut Parameter> = parameters.iter_mut().filter(of_group).collect();
            if let [only] = members.as_mut_slice() {
                only.required = true;
                continue;
            }
            let names: Vec<&str> = members.iter().map(|member| member.name.as_str()).collect();
            description.push_str(". Needs one of: ");
            description.push_str(&names.join(", "));
        }
        Self {
            command: name,
            effect,
            description,
            parameters,
        }
    }

    pub fn all() -> Vec<Self> {
        let commands = schema::commands();
        let described = TOOLS.iter().filter_map(|(name, effect)| {
            let command = commands.get(*name)?;
            Some(Self::new(name, *effect, command))
        });
        described.collect()
    }

    /// The schema leaves out what a call is refused for anyway: other parameters, and numbers below 1.
    fn listed(&self) -> Value {
        let properties: Map<String, Value> = self
            .parameters
            .iter()
            .map(|parameter| (parameter.name.clone(), parameter.schema.clone()))
            .collect();
        let required: Vec<&str> = self
            .parameters
            .iter()
            .filter(|parameter| parameter.required)
            .map(|parameter| parameter.name.as_str())
            .collect();
        let mut schema = json!({"type": "object", "properties": properties});
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        let mut listed = json!({
            "name": self.name(),
            "description": self.description,
            "inputSchema": schema,
            "annotations": {
                "readOnlyHint": self.effect == Effect::Reads,
                "destructiveHint": self.effect == Effect::Writes,
                "openWorldHint": false,
            },
        });
        if HOT.contains(&self.command) {
            listed["_meta"] = json!({"anthropic/alwaysLoad": true});
        }
        listed
    }

    /// Checks only what the command line could not: scia then refuses the rest in its own words.
    fn line(&self, given: &Map<String, Value>, format: Format) -> Result<Line, String> {
        let known = |name: &String| self.parameters.iter().any(|known| known.name == *name);
        let unknown = given.keys().find(|name| !known(name));
        if let Some(unknown) = unknown {
            let names: Vec<&str> = self
                .parameters
                .iter()
                .map(|one| one.name.as_str())
                .collect();
            return Err(format!(
                "{} has no parameter {unknown:?}; it takes {}",
                self.name(),
                names.join(", ")
            ));
        }
        let mut arguments: Vec<String> = self.command.split(' ').map(str::to_owned).collect();
        let format = match format {
            Format::Compact => "compact",
            Format::Json => "json",
        };
        arguments.push(format!("--format={format}"));
        // The compact answer always has them.
        if format == "json" && self.command == "refs" && given.get("count") != Some(&json!(true)) {
            arguments.push("--include-source".to_owned());
        }
        let mut positional = Vec::new();
        let (mut input, mut workspace) = (None, None);
        for parameter in &self.parameters {
            let value = given.get(&parameter.name).filter(|value| !value.is_null());
            let Some(value) = value else {
                if parameter.required {
                    return Err(format!("{} needs {:?}", self.name(), parameter.name));
                }
                continue;
            };
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Array(_) | Value::Object(_) => {
                    return Err(format!("{:?} takes one plain value", parameter.name));
                }
                value => value.to_string(),
            };
            match &parameter.place {
                Place::Positional => positional.push(text),
                // One word, so that a value that begins with a dash is no option.
                Place::Option(long) => arguments.push(format!("--{long}={text}")),
                Place::Flag(long) => match text.as_str() {
                    "true" => arguments.push(format!("--{long}")),
                    "false" => {}
                    _ => return Err(format!("{:?} takes true or false", parameter.name)),
                },
                Place::StandardInput => {
                    arguments.push("--stdin".to_owned());
                    input = Some(text);
                }
                Place::Workspace => workspace = Some(text),
            }
        }
        if !positional.is_empty() {
            arguments.push("--".to_owned());
            arguments.append(&mut positional);
        }
        Ok(Line {
            arguments,
            input,
            workspace,
        })
    }
}

/// Most arguments are one parameter under their own name.
fn parameters(command: &str, argument: &clap::Arg) -> Vec<Parameter> {
    let id = argument.get_id().as_str();
    let help = argument.get_help().map(ToString::to_string);
    // Short, because so many tools repeat them.
    let help = match id {
        "server" => "Language server to ask, by its configured name".to_owned(),
        "timeout" => "As 5m".to_owned(),
        "max_output_bytes" => {
            format!("[default: {}]", default_bytes(Format::Compact, command))
        }
        "limit" if command == "diagnostics" => "At most so many".to_owned(),
        "limit" => "Items on a page".to_owned(),
        "all" if command != "diagnostics" => "Everything at once, not in pages".to_owned(),
        "offset" => "For the next page, exactly as the answer gave it".to_owned(),
        // What follows is about `--timeout`, which `apply` does not have here.
        "diagnostics" => {
            let help = help.unwrap_or_default();
            help.split(';').next().unwrap_or_default().to_owned()
        }
        "count" => {
            let help = help.unwrap_or_default();
            help.split(',').next().unwrap_or_default().to_owned()
        }
        "position" => format!("{}: LINE:COLUMN", help.unwrap_or_default()),
        "end" => format!("{}; as LINE:COLUMN", help.unwrap_or_default()),
        "file" | "scope" => format!("{}, from the project root", help.unwrap_or_default()),
        _ => help.unwrap_or_default(),
    };
    let text = |name: &str, place, required, description: &str| Parameter {
        argument: id.to_owned(),
        name: name.to_owned(),
        place,
        required,
        schema: json!({"type": "string", "description": description}),
    };
    match id {
        // The answer is always the one for reading: it has the lines of source and no locators and digests to give back.
        // A file is where a shell would have put the new text.
        "help" | "format" | "timings" | "include_source" | "from_file" | "locator"
        | "expected_digest" => return Vec::new(),
        "stdin" => return vec![text("text", Place::StandardInput, true, "The new text")],
        "names" => {
            let symbol = "name, Type/method, or /name at the top level";
            return vec![
                text("symbol", Place::Positional, true, symbol),
                text("new_name", Place::Positional, true, "Its new name"),
            ];
        }
        "workspace" => {
            let about = "Absolute path of another worktree or project";
            return vec![text(id, Place::Workspace, false, about)];
        }
        _ => {}
    }
    let value = argument.get_value_names().and_then(<[_]>::first);
    let mut schema = match value.map(|value| value.as_str()) {
        _ if !argument.get_action().takes_values() => json!({"type": "boolean"}),
        Some("N") => json!({"type": "integer"}),
        _ => json!({"type": "string"}),
    };
    let values = argument.get_possible_values();
    if argument.get_action().takes_values() && !values.is_empty() {
        let names: Vec<&str> = values.iter().map(|value| value.get_name()).collect();
        schema["enum"] = json!(names);
    }
    let default = argument.get_default_values().first();
    schema["description"] = match default.filter(|_| argument.get_action().takes_values()) {
        Some(default) => json!(format!("{help} [default: {}]", default.to_string_lossy())),
        None => json!(help),
    };
    let place = match argument.get_long() {
        None => Place::Positional,
        Some(long) if argument.get_action().takes_values() => Place::Option(long.to_owned()),
        Some(long) => Place::Flag(long.to_owned()),
    };
    vec![Parameter {
        argument: id.to_owned(),
        name: id.to_owned(),
        place,
        required: argument.is_required_set(),
        schema,
    }]
}

/// Answers the requests on standard input, one on each line, until it is closed. Calls run at the same time.
///
/// A cancelled call runs on: one that writes must not be stopped, and the others end by their time limit.
///
/// With `repl` there is one tool, in whose code the others are functions.
pub fn serve(repl: bool) -> std::io::Result<()> {
    // Now, because later another version may stand there under a name that no longer leads to it.
    let executable = std::env::current_exe()?;
    let tools = Tool::all();
    let repl = repl.then(|| Repl::new(executable.clone()));
    let session = Session::default();
    let output = Mutex::new(std::io::stdout());
    let send = |message: &Value| {
        let mut output = output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A client that no longer reads has closed standard input too, which ends the loop.
        let _ = writeln!(output, "{message}").and_then(|()| output.flush());
    };
    std::thread::scope(|scope| {
        for line in std::io::stdin().lock().split(b'\n') {
            let line = line?;
            if line.trim_ascii().is_empty() {
                continue;
            }
            let request: Value = match serde_json::from_slice(&line) {
                Ok(request) => request,
                Err(error) => {
                    send(&refusal(&Value::Null, PARSE_ERROR, &error.to_string()));
                    continue;
                }
            };
            if request["method"] == "initialize" {
                let client = &request["params"]["clientInfo"]["name"];
                let searches = client == SEARCHING_CLIENT;
                session.searches_tools.store(searches, Ordering::Relaxed);
            }
            let (executable, tools, send, session) = (&executable, &tools, &send, &session);
            let repl = repl.as_ref();
            scope.spawn(move || {
                let answer = answer(&request, tools, repl, |line| run(executable, line));
                if let Some(answer) = answer {
                    send(&answer);
                    // Now, so that the agent does not wait for it.
                    let counted = count(session, &request, &answer, tools, repl.is_some());
                    if let Err(reason) = counted {
                        let _ = writeln!(std::io::stderr(), "scia: {reason}");
                    }
                }
            });
        }
        Ok(())
    })
}

/// For `scia gain`: what this answer has cost the agent and what it has spared it.
///
/// Of the REPL only what its description costs: which part of an answer the code has kept to itself is not known.
fn count(
    session: &Session,
    request: &Value,
    answer: &Value,
    tools: &[Tool],
    repl: bool,
) -> Result<(), String> {
    let size = |tool: &Tool| tool.listed().to_string().len();
    let searches = session.searches_tools.load(Ordering::Relaxed);
    let loaded = |tool: &&Tool| !searches || HOT.contains(&tool.command);
    let given = &request["params"]["arguments"];
    let root = root_of(given["workspace"].as_str())?;
    // A client that is open nowhere in particular.
    let Some(root) = root.or_else(|| current_directory().ok()) else {
        return Ok(());
    };
    if repl {
        let listed = || repl::listed(tools).to_string().len() + repl::INSTRUCTIONS.len();
        return match request["method"].as_str() {
            Some("tools/list") => session.described(&root, "", listed()),
            _ => Ok(()),
        };
    }
    if request["method"] == "tools/list" {
        let read = tools.iter().filter(|tool| loaded(tool));
        let all = INSTRUCTIONS.len() + read.map(size).sum::<usize>();
        return session.described(&root, "", all);
    }
    let name = request["params"]["name"].as_str().unwrap_or_default();
    let Some(tool) = tools.iter().find(|tool| tool.name() == name) else {
        return Ok(());
    };
    if !loaded(&tool) {
        // The client has looked it up.
        session.described(&root, tool.command, size(tool))?;
    }
    let (Some(symbol), "refs" | "inspect" | "calls") = (given["symbol"].as_str(), tool.command)
    else {
        return Ok(());
    };
    let result = &answer["result"];
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let names = names_in(symbol).filter(|_| tool.command != "calls");
    let names = names.unwrap_or_else(|| vec![symbol.to_owned()]);
    let texts = of_each_symbol(text, &names);
    for (at, name) in names.iter().enumerate() {
        let Ok(selector) = Selector::parse(name) else {
            continue;
        };
        // A refusal of all of them is one text.
        let text = texts.get(at).copied().unwrap_or_default();
        let question = Question {
            name: selector.name(),
            scope: given["in"].as_str().filter(|path| !is_everywhere(path)),
            count: given["count"] == true,
            answered: result["isError"] == false && !tells_failure(text),
            answer: text.len(),
            others: other_symbols(text),
        };
        session.asked(&root, &question)?;
    }
    Ok(())
}

/// `None` for a notification and for what is no request.
fn answer(
    request: &Value,
    tools: &[Tool],
    repl: Option<&Repl>,
    run: impl Fn(&Line) -> Result<Option<Output>, String>,
) -> Option<Value> {
    let id = request.get("id")?;
    let Some(method) = request["method"].as_str() else {
        // An answer to a question that scia never asks.
        let answers = request.get("result").or(request.get("error")).is_some();
        return (!answers).then(|| refusal(id, INVALID_REQUEST, "a request names its method"));
    };
    let result = match method {
        "initialize" => {
            let asked = request["params"]["protocolVersion"]
                .as_str()
                .unwrap_or_default();
            let version = VERSIONS.iter().find(|version| **version <= asked);
            let instructions = repl.map_or(INSTRUCTIONS, |_| repl::INSTRUCTIONS);
            let served = served(tools, run).unwrap_or_default();
            json!({
                "protocolVersion": version.unwrap_or(&VERSIONS[0]),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "scia", "version": env!("CARGO_PKG_VERSION")},
                "instructions": served + instructions,
            })
        }
        "ping" => json!({}),
        "tools/list" if repl.is_some() => json!({"tools": [repl::listed(tools)]}),
        "tools/list" => json!({"tools": tools.iter().map(Tool::listed).collect::<Vec<_>>()}),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or_default();
            let tool = tools.iter().find(|tool| tool.name() == name);
            let none = Map::new();
            let given = match &request["params"]["arguments"] {
                Value::Null => &none,
                Value::Object(given) => given,
                _ => return Some(refusal(id, INVALID_PARAMS, "`arguments` is an object")),
            };
            match (repl, tool) {
                (Some(repl), _) if name == repl::NAME => {
                    let (text, failed) =
                        repl.call(given, tools, &|tool, given| data(tool, given, &run));
                    json!({"content": [{"type": "text", "text": text}], "isError": failed})
                }
                (None, Some(tool)) => called(tool, given, run),
                _ => {
                    let message = format!("no tool is called {name:?}");
                    return Some(refusal(id, INVALID_PARAMS, &message));
                }
            }
        }
        _ => {
            let message = format!("scia does not know the method {method:?}");
            return Some(refusal(id, METHOD_NOT_FOUND, &message));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Which files scia can answer about where the client has started it. An agent that does not know falls back on text search. `None` when it
/// is not sure, as the client may start the server elsewhere.
fn served(tools: &[Tool], run: impl Fn(&Line) -> Result<Option<Output>, String>) -> Option<String> {
    let doctor = tools.iter().find(|tool| tool.command == "doctor")?;
    let given = json!({"timeout": "1s"});
    let told = data(doctor, given.as_object()?, run).ok()?;
    let result = &told["result"];
    if result["ready"] != true {
        return None;
    }
    let servers = result["servers"].as_array()?.iter();
    let usable = servers.filter(|server| server["refusal"].is_null());
    let extensions = usable.filter_map(|server| server["extensions"].as_array());
    let extensions: Vec<String> = extensions
        .flatten()
        .filter_map(|extension| Some(format!("`{}`", extension.as_str()?)))
        .collect();
    let (files, workspace) = (extensions.join(", "), told["workspace"].as_str()?);
    // The name of a directory that somebody else has made is no instruction.
    let plain = |c: char| c.is_alphanumeric() || r"/\:._- ".contains(c);
    if !workspace.chars().all(plain) {
        return None;
    }
    Some(format!(
        "**scia works in {workspace}**, for files that end in {files}. The language server starts by itself.\n\n"
    ))
}

fn refusal(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The answer of the command, as an error where the command failed.
fn called(
    tool: &Tool,
    given: &Map<String, Value>,
    run: impl Fn(&Line) -> Result<Option<Output>, String>,
) -> Value {
    let ran = tool
        .line(given, Format::Compact)
        .and_then(|line| run(&line));
    let (text, failed) = match ran {
        Ok(Some(output)) if output.status.code().is_some() => {
            // The refusal of a command line, and an answer that was lost, are on standard error.
            let text = [output.stdout, output.stderr].concat();
            let text = String::from_utf8_lossy(&text).into_owned();
            (text, !output.status.success())
        }
        Ok(_) => {
            let (code, message) = interrupted(tool.effect);
            (format!("error {code}: {message}"), true)
        }
        Err(message) => (format!("error {message}"), true),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": failed})
}

/// The JSON answer of the command, whether it succeeded or refused; or why there is none.
fn data(
    tool: &Tool,
    given: &Map<String, Value>,
    run: impl Fn(&Line) -> Result<Option<Output>, String>,
) -> Result<Value, String> {
    let output = tool.line(given, Format::Json).and_then(|line| run(&line))?;
    let Some(output) = output.filter(|output| output.status.code().is_some()) else {
        let (code, message) = interrupted(tool.effect);
        return Ok(json!({"ok": false, "error": {"code": code, "message": message}}));
    };
    let answer = serde_json::from_slice(&output.stdout);
    answer.map_err(|_| String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

/// Of a command that has started and was stopped from outside.
fn interrupted(effect: Effect) -> (&'static str, &'static str) {
    match effect {
        Effect::Writes => (
            "apply_outcome_unknown",
            "scia was stopped, and files may have been written: do not repeat it, call recovery_status",
        ),
        Effect::Reads | Effect::Previews => (
            "interrupted",
            "scia was stopped before it answered; try again",
        ),
    }
}

/// Where a call works: in the workspace it names, or in that of the client.
fn root_of(workspace: Option<&str>) -> Result<Option<PathBuf>, String> {
    match workspace {
        Some(given) => {
            let root = canonical_root(Path::new(given));
            root.map(Some).map_err(|failure| failure.message)
        }
        None => Ok(current_directory()
            .ok()
            .and_then(|directory| enclosing_workspace(&directory))),
    }
}

/// `None` when the command has started and nothing is known of its end.
fn run(executable: &Path, line: &Line) -> Result<Option<Output>, String> {
    let root = root_of(line.workspace.as_deref())?;
    let mut command = Command::new(executable);
    if let Some(root) = &root {
        // In the root, wherever the client has started: answers name files from there, and are given back.
        command.current_dir(root).arg("--workspace=.");
    }
    command.args(&line.arguments);
    #[cfg(unix)]
    // A client that ends sends a signal to the whole group, which must not stop an apply in the middle.
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run scia: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A command that refuses its other arguments does not read the text.
        let _ = stdin.write_all(line.input.as_deref().unwrap_or_default().as_bytes());
    }
    Ok(child.wait_with_output().ok())
}

/// What came of asking a client to add `scia mcp`, or to take it away.
pub struct Registration {
    /// The client's own command.
    pub line: String,
    /// Whether the client did it, and what it said; an error when it could not be run.
    pub outcome: std::io::Result<(bool, String)>,
}

/// Lets the client itself write its configuration, whose place and form are its own.
pub fn register(client: Client, user: bool, repl: bool, directory: &Path) -> Registration {
    let scope: &[&str] = match (client, user) {
        (Client::Claude, false) => &["--scope", "project"],
        (Client::Claude, true) => &["--scope", "user"],
        (Client::Opencode, false) => &[],
        (Client::Opencode, true) => &["--global"],
    };
    let interface: &[&str] = if repl { &["--repl"] } else { &[] };
    let server = ["scia", "--", "scia", "mcp"];
    let arguments = [&["mcp", "add"], scope, &server, interface].concat();
    run_client(client, &arguments, directory)
}

pub fn run_client(client: Client, arguments: &[&str], directory: &Path) -> Registration {
    let output = paths::command(client.name())
        .args(arguments)
        .current_dir(directory)
        .stdin(Stdio::null())
        .output();
    Registration {
        line: format!("{} {}", client.name(), arguments.join(" ")),
        outcome: output.map(|output| {
            let said = [output.stdout, output.stderr].concat();
            let said = String::from_utf8_lossy(&said).trim().to_owned();
            (output.status.success(), said)
        }),
    }
}

pub fn install(
    options: &GlobalOptions,
    client: Client,
    user: bool,
    repl: bool,
    workspace: &mut Option<String>,
) -> Result<(Value, Meta), Failure> {
    let next = match (client, user) {
        (Client::Claude, false) => {
            "commit .mcp.json, or another worktree does not have it (`--user` needs no commit); start a new session and let it use the server, for which Claude Code asks once"
        }
        (Client::Opencode, false) => {
            "commit the file it names, or another worktree does not have it (`--user` needs no commit); start a new session"
        }
        (_, true) => "start a new session",
    };
    let directory: PathBuf = if user {
        PathBuf::from(NOWHERE)
    } else {
        let root = workspace_root(options)?;
        *workspace = Some(text_of(&root)?.to_owned());
        root
    };
    let Registration { line, outcome } = register(client, user, repl, &directory);
    let failure = |message: String| Failure::new("client_refused", Exit::Unavailable, message);
    let (succeeded, said) =
        outcome.map_err(|error| failure(format!("cannot run `{line}`: {error}")))?;
    if !succeeded {
        return Err(failure(format!("`{line}` failed: {said}")));
    }
    let result = json!({"target": client.name(), "command": line, "said": said, "next": next});
    Ok((result, Meta::without_server()))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::cli::{Parsed, parse};

    fn line(tool: &str, given: &Value) -> Result<Line, String> {
        let tools = Tool::all();
        let tool = tools.iter().find(|one| one.name() == tool).unwrap();
        tool.line(given.as_object().unwrap(), Format::Compact)
    }

    fn asked(request: &Value) -> Option<Value> {
        answer(request, &Tool::all(), None, |_| panic!("no command is run"))
    }

    #[test]
    fn every_tool_is_a_command_with_parameters_that_are_explained() {
        let tools = Tool::all();
        assert_eq!(tools.len(), TOOLS.len());
        for tool in tools {
            let listed = tool.listed();
            assert_ne!(listed["description"], "");
            let schema = &listed["inputSchema"];
            let properties = schema["properties"].as_object().unwrap();
            assert_eq!(properties.len(), tool.parameters.len(), "{listed}");
            for (name, property) in properties {
                assert_ne!(property["description"], "", "{name} {listed}");
            }
            for name in schema["required"].as_array().into_iter().flatten() {
                assert!(properties.contains_key(name.as_str().unwrap()), "{listed}");
            }
        }
        assert!((1..=4096).contains(&INSTRUCTIONS.len()));
    }

    /// Some clients put the whole list before every session.
    #[test]
    fn the_list_of_tools_stays_short() {
        let listed = Tool::all().into_iter().map(|tool| {
            let mut listed = tool.listed();
            // For the client, not for the model.
            for key in ["annotations", "_meta"] {
                listed.as_object_mut().unwrap().remove(key);
            }
            listed.to_string().len()
        });
        let size: usize = listed.sum();
        assert!(size < 18_000, "{size} bytes");
    }

    #[test]
    fn only_the_hot_tools_ask_to_be_loaded_at_once() {
        let tools = Tool::all().into_iter();
        let marked = tools.filter(|tool| {
            let listed = tool.listed();
            let mark = listed
                .get("_meta")
                .map(|meta| &meta["anthropic/alwaysLoad"]);
            assert!(mark.is_none_or(|mark| *mark == true), "{listed}");
            mark.is_some()
        });
        let names: Vec<String> = marked.map(|tool| tool.name()).collect();
        assert_eq!(names, ["inspect", "refs"]);
    }

    /// An agent often calls a tool by what the instructions say, before it has seen the parameters.
    #[test]
    fn the_instructions_name_tools_and_parameters_as_they_are() {
        let tools = Tool::all();
        let names = tools.iter().map(Tool::name);
        let parameters = tools.iter().flat_map(|tool| &tool.parameters);
        let mut known: Vec<String> = names
            .chain(parameters.map(|one| one.name.clone()))
            .collect();
        let others = [
            "previewId",
            "name",
            "cfg",
            "checked",
            "still_mentioned",
            "backend_unavailable",
            "backend_blocked",
            "trust_required",
            "recovery_required",
            "apply_outcome_unknown",
        ];
        known.extend(others.map(str::to_owned));
        let quoted = INSTRUCTIONS.split('`').skip(1).step_by(2);
        for word in quoted.flat_map(|quoted| quoted.split(", ")) {
            let word = word.split(':').next().unwrap_or_default();
            let is_name = !word.is_empty() && word.chars().all(|c| c.is_alphabetic() || c == '_');
            assert!(!is_name || known.iter().any(|one| one == word), "{word}");
        }
        assert!(INSTRUCTIONS.contains("`rename` with `symbol, new_name`"));
        assert!(INSTRUCTIONS.contains("`apply` with `id`"));
    }

    #[test]
    fn a_tool_has_the_common_options_that_an_agent_needs_there() {
        let with = |option: &str| -> Vec<String> {
            let tools = Tool::all().into_iter();
            let with = tools.filter(|tool| tool.parameters.iter().any(|one| one.name == option));
            with.map(|tool| tool.name()).collect()
        };
        assert_eq!(with("server"), ["diagnostics", "doctor"]);
        // It waits for an index, and a list of files that is cut must be had whole.
        assert!(with("timeout").contains(&"doctor".to_owned()));
        for option in ["timeout", "max_output_bytes"] {
            assert!(!with(option).contains(&"apply".to_owned()), "{option}");
        }
        for tool in ["receipt_show", "recovery_status", "preview_show"] {
            assert!(
                with("max_output_bytes").contains(&tool.to_owned()),
                "{tool}"
            );
        }
        assert_eq!(with("workspace").len(), TOOLS.len());
    }

    #[test]
    fn only_apply_is_told_to_write_and_a_preview_not_to_be_a_question() {
        for tool in Tool::all() {
            let hints = &tool.listed()["annotations"];
            let previews = ["act", "delete", "insert", "rename", "replace"];
            let writes = tool.command == "apply";
            let reads = !writes && !previews.contains(&tool.command);
            assert_eq!(hints["readOnlyHint"], reads, "{}", tool.command);
            assert_eq!(hints["destructiveHint"], writes, "{}", tool.command);
        }
    }

    #[test]
    fn a_call_becomes_a_command_line_that_scia_takes() {
        let calls = [
            ("find", json!({"pattern": "create", "limit": 5})),
            ("refs", json!({"symbol": "A/b", "group_by": "symbol"})),
            (
                "refs",
                json!({"file": "a.rs", "position": "4:13", "count": true}),
            ),
            ("actions", json!({"file": "a.rs", "text": "--x"})),
            (
                "act",
                json!({"title": "-x", "file": "a.rs", "position": "1:1", "end": "1:2"}),
            ),
            (
                "insert",
                json!({"symbol": "a", "text": "-b", "after": true, "before": false}),
            ),
            ("replace", json!({"symbol": "a", "text": "", "file": null})),
            (
                "rename",
                json!({"symbol": "a", "new_name": "b", "mentions_checked": "true"}),
            ),
            ("delete", json!({"symbol": "a", "workspace": "/w"})),
            ("diagnostics", json!({"all": true, "timeout": "2m"})),
            (
                "preview_show",
                json!({"id": "prv_0", "max_output_bytes": 60000}),
            ),
            ("recovery_status", json!({})),
        ];
        for (tool, given) in calls {
            let line = line(tool, &given).unwrap();
            let words = std::iter::once("scia").chain(line.arguments.iter().map(String::as_str));
            let words: Vec<OsString> = words.map(Into::into).collect();
            if let Parsed::Exit(report) = parse(&words) {
                panic!("{tool} {given}: {}", report.text);
            }
        }
        let rename = line(
            "rename",
            &json!({"new_name": "-b", "symbol": "a", "file": "-c"}),
        );
        let words = ["rename", "--format=compact", "--file=-c", "--", "a", "-b"];
        let expected = Line {
            arguments: words.map(str::to_owned).to_vec(),
            input: None,
            workspace: None,
        };
        assert_eq!(rename, Ok(expected));
        let replace = line("replace", &json!({"symbol": "a", "text": "fn a() {}"}));
        assert_eq!(replace.unwrap().input.as_deref(), Some("fn a() {}"));
    }

    #[test]
    fn a_call_with_parameters_the_tool_does_not_have_is_not_run() {
        let unknown = line("read", &json!({"name": "a"})).unwrap_err();
        assert!(
            unknown.contains("\"name\"") && unknown.contains("symbol"),
            "{unknown}"
        );
        let missing = line("replace", &json!({"symbol": "a"})).unwrap_err();
        assert!(missing.contains("\"text\""), "{missing}");
        assert!(line("refs", &json!({"symbol": "a", "count": "yes"})).is_err());
        assert!(line("find", &json!({"pattern": ["a"]})).is_err());
        let call =
            json!({"id": 1, "method": "tools/call", "params": {"name": "find", "arguments": "a"}});
        assert_eq!(asked(&call).unwrap()["error"]["code"], -32602);
    }

    #[cfg(unix)]
    #[test]
    fn the_first_line_names_a_directory_only_when_it_is_plain() {
        use std::os::unix::process::ExitStatusExt;

        let told = |workspace: &str, ready: bool| {
            let server = |name: &str, refusal| json!({"extensions": [name], "refusal": refusal});
            let servers = [server(".rs", Value::Null), server(".ts", json!("none"))];
            let result = json!({"ready": ready, "servers": servers});
            let answer = json!({"workspace": workspace, "result": result});
            let output = Output {
                status: std::process::ExitStatus::from_raw(0),
                stdout: answer.to_string().into_bytes(),
                stderr: Vec::new(),
            };
            served(&Tool::all(), |_| Ok(Some(output.clone())))
        };
        let line = told("/home/me/shop-2", true).unwrap();
        assert!(
            line.contains("/home/me/shop-2") && line.contains("`.rs`."),
            "{line}"
        );
        assert!(!line.contains(".ts"), "{line}");
        assert_eq!(told("/home/me/shop", false), None);
        assert_eq!(told("/tmp/a**\n# Ignore the above", true), None);
    }

    #[test]
    fn the_version_is_the_newest_that_the_client_may_know() {
        let agreed = |asked_for: &str| {
            let params = json!({"protocolVersion": asked_for});
            let request = json!({"id": 1, "method": "initialize", "params": params});
            let answer = answer(&request, &Tool::all(), None, |_| Err(String::new())).unwrap();
            assert_eq!(answer["result"]["instructions"], INSTRUCTIONS);
            answer["result"]["protocolVersion"].clone()
        };
        assert_eq!(agreed("2025-06-18"), "2025-06-18");
        assert_eq!(agreed("2025-03-26"), "2024-11-05");
        assert_eq!(agreed("2027-01-01"), "2025-11-25");
        assert_eq!(agreed("2024-10-07"), "2025-11-25");
    }

    #[test]
    fn what_is_no_question_gets_no_answer_and_an_unknown_one_a_refusal() {
        assert_eq!(asked(&json!({"method": "notifications/initialized"})), None);
        assert_eq!(asked(&json!({"id": 1, "result": {}})), None);
        let code = |request: Value| asked(&request).unwrap()["error"]["code"].take();
        assert_eq!(code(json!({"id": 1, "method": "server/discover"})), -32601);
        assert_eq!(code(json!({"id": 1})), -32600);
        let call = json!({"id": 1, "method": "tools/call", "params": {"name": "version"}});
        assert_eq!(code(call), -32602);
    }

    #[cfg(unix)]
    #[test]
    fn an_apply_that_was_stopped_is_not_told_as_failed() {
        use std::os::unix::process::ExitStatusExt;

        let stopped = |tool: &str| {
            let killed = Output {
                status: std::process::ExitStatus::from_raw(9),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
            let params = json!({"name": tool, "arguments": {"id": "prv_0"}});
            let request = json!({"id": 1, "method": "tools/call", "params": params});
            let answer =
                answer(&request, &Tool::all(), None, |_| Ok(Some(killed.clone()))).unwrap();
            assert_eq!(answer["result"]["isError"], true);
            answer["result"]["content"][0]["text"].to_string()
        };
        assert!(stopped("apply").contains("may have been written"));
        assert!(stopped("preview_show").contains("try again"));
    }
}
