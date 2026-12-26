//! Makes scia ready for every project of its user in one step: gets the language servers, writes the backend's
//! configuration, and lets the agents that are installed know of `scia mcp`.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::cli::{Client, GlobalOptions};
use crate::doctor::{Problem, SVELTE_PLUGIN, configuration, installed, real};
use crate::mcp::{Registration, register};
use crate::output::{Exit, Failure, Meta};

/// A language server that is found by the name of its program.
struct Language {
    name: &'static str,
    program: &'static str,
    arguments: &'static [&'static str],
    /// The language id and the extensions of the files that go to it.
    routes: &'static [(&'static str, &'static [&'static str])],
}

const RUST: Language = Language {
    name: "rust",
    program: "rust-analyzer",
    arguments: &[],
    routes: &[("rust", &[".rs"])],
};

const TYPESCRIPT: Language = Language {
    name: "typescript",
    program: "typescript-language-server",
    arguments: &["--stdio"],
    routes: &[
        ("typescript", &[".ts", ".mts", ".cts"]),
        ("typescriptreact", &[".tsx"]),
        ("javascript", &[".js", ".mjs", ".cjs"]),
    ],
};

const SVELTE: Language = Language {
    name: "svelte",
    program: "svelteserver",
    arguments: &["--stdio"],
    routes: &[("svelte", &[".svelte"])],
};

/// The servers that need Node, in the versions the tests ask.
const NODE_SERVERS: [(&str, &str); 2] = [
    (
        "package.json",
        include_str!("../assets/language-servers/package.json"),
    ),
    (
        "package-lock.json",
        include_str!("../assets/language-servers/package-lock.json"),
    ),
];

/// The first line of a configuration that is scia's to replace. Any other is its user's, and stays.
const OURS: &str = "# Written by `scia setup`, which replaces it each time it runs. Delete this line to keep it as it is.\n";

/// Where to run what is not about a project: nobody but the administrator can put a configuration there.
pub const NOWHERE: &str = "/";

pub fn run(options: &GlobalOptions) -> Result<(Value, Meta), Failure> {
    let backend = lspctl::Backend::open(Path::new(NOWHERE), None, Some(options.timeout))?;
    let mut problems = Vec::new();
    let (files, mut servers) = configuration(&backend, Path::new(NOWHERE), &mut problems);
    let path = files.user.ok_or_else(|| refused(&problems))?;
    let old = fs::read_to_string(&path);
    let ours = match &old {
        Ok(old) => old.starts_with(OURS),
        Err(error) => error.kind() == ErrorKind::NotFound,
    };
    let mut lacking = Vec::new();
    if ours {
        let found = find(&mut lacking);
        if found.is_empty() {
            return Err(refused(&lacking));
        }
        write(&path, old.ok().as_deref(), &text(&found)).map_err(|error| {
            let message = format!("cannot write {}: {error}", path.display());
            failure(message)
        })?;
        problems.clear();
        (_, servers) = configuration(&backend, Path::new(NOWHERE), &mut problems);
    }
    // An agent would be told of tools that cannot answer.
    if servers.iter().all(|server| server.refusal.is_some()) {
        return Err(refused(&problems));
    }
    problems.extend(lacking);

    let clients: Vec<Value> = [Client::Claude, Client::Opencode]
        .into_iter()
        .filter_map(connected)
        .collect();
    let next = if clients.iter().any(|client| client["action"] != "failed") {
        "start a new session of your agent, in any project"
    } else {
        "connected neither claude nor opencode: add to your agent the MCP server on standard input and output with the command `scia` and the argument `mcp`"
    };
    let servers: Vec<Value> = servers
        .iter()
        .map(|server| json!({"name": server.name, "executable": server.executable}))
        .collect();
    let problems: Vec<Value> = problems.iter().map(Problem::json).collect();
    let result = json!({
        "config": {"path": path, "action": if ours { "written" } else { "kept" }},
        "servers": servers,
        "problems": problems,
        "clients": clients,
        "next": next,
    });
    Ok((result, Meta::without_server()))
}

fn failure(message: String) -> Failure {
    Failure {
        retry: "after_change",
        ..Failure::new("setup_incomplete", Exit::Unavailable, message)
    }
}

fn refused(problems: &[Problem]) -> Failure {
    let told: Vec<String> = problems
        .iter()
        .map(|problem| format!("{}; {}", problem.message, problem.fix))
        .collect();
    failure(told.join("\n"))
}

/// `None` for a client that is not installed.
fn connected(client: Client) -> Option<Value> {
    let Registration { line, outcome } = register(client, true, Path::new(NOWHERE));
    let (succeeded, said) = match outcome {
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => (false, error.to_string()),
        Ok(outcome) => outcome,
    };
    // Claude Code refuses a name it has; OpenCode writes the same again.
    let action = match succeeded {
        true => "connected",
        false if said.contains("already exists") => "kept",
        false => "failed",
    };
    Some(json!({"client": client.name(), "action": action, "command": line, "said": said}))
}

/// Each server with its program, installed if need be. `lacking` gets what could not be had, and why.
fn find(lacking: &mut Vec<Problem>) -> Vec<(&'static Language, String)> {
    let rust = from_rustup().or_else(|| program(RUST.program));
    // Before those in PATH: together they are the versions that were tested, with the plugin for Svelte.
    let modules = from_npm();
    let on_node = |language: &Language| {
        let ours = modules.as_ref().ok().and_then(|modules| {
            let path = real(&modules.join(".bin").join(language.program))?;
            path.to_str().map(str::to_owned)
        });
        ours.or_else(|| program(language.program))
    };
    let mut found = Vec::new();
    for (language, program) in [
        (&RUST, rust),
        (&TYPESCRIPT, on_node(&TYPESCRIPT)),
        (&SVELTE, on_node(&SVELTE)),
    ] {
        if let Some(program) = program {
            found.push((language, program));
            continue;
        }
        let why = match &modules {
            Err(why) if language.name != RUST.name => why.as_str(),
            _ => "rustup is not there, or could not add it",
        };
        lacking.push(Problem::new(
            "server_not_installed",
            format!("no {} for {}: {why}", language.program, language.name),
            "when that is settled, run `scia setup` again",
        ));
    }
    found
}

/// In PATH, or behind a shim of mise.
fn program(name: &str) -> Option<String> {
    let direct = installed(name).and_then(|path| path.to_str().map(str::to_owned));
    direct.or_else(|| printed("mise", &["which", name]))
}

/// The one of the user's own toolchain, with the sources of the standard library, which it cannot do without. What is
/// there already stays, also without a network.
fn from_rustup() -> Option<String> {
    // When it fails rustup says why on standard error, and there may be a rust-analyzer all the same.
    let _ = ran("rustup", &["component", "add", RUST.program, "rust-src"]);
    printed("rustup", &["which", RUST.program])
}

/// The `node_modules` with the servers of TypeScript and Svelte, in a directory of scia's own; or why there is none.
fn from_npm() -> Result<PathBuf, String> {
    // So that nothing is left behind without npm.
    let there = ran("npm", &["--version"]);
    if !there {
        return Err("it takes npm, with Node 22 or newer".to_owned());
    }
    let set = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = set
        .filter(|path| path.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")))
        .filter(|path| path.is_absolute())
        .ok_or("the home directory is not known; set HOME")?;
    let own = data.join("scia/language-servers");
    let modules = own.join("node_modules");
    let same = |(name, text): (&str, &str)| {
        fs::read_to_string(own.join(name)).is_ok_and(|present| present == text)
    };
    // npm writes its own list last, and `npm ci` begins by deleting all that is there.
    let complete =
        NODE_SERVERS.into_iter().all(same) && modules.join(".package-lock.json").is_file();
    if complete {
        return Ok(modules);
    }
    eprintln!(
        "installing the language servers of TypeScript and Svelte into {}",
        own.display()
    );
    let unwritable = |error| format!("cannot write into {}: {error}", own.display());
    fs::create_dir_all(&own).map_err(unwritable)?;
    for (name, text) in NODE_SERVERS {
        fs::write(own.join(name), text).map_err(unwritable)?;
    }
    let install = [
        "ci",
        "--omit=dev",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ];
    let prefix = own.to_str().ok_or("the home directory is no UTF-8")?;
    let installed = ran("npm", &[&install[..], &["--prefix", prefix]].concat());
    installed
        .then_some(modules)
        .ok_or_else(|| "npm could not install it, and says why above".to_owned())
}

/// Whether it did what it was told. If not, it has said why on standard error.
fn ran(program: &str, arguments: &[&str]) -> bool {
    let status = Command::new(program)
        .args(arguments)
        .current_dir(NOWHERE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
    status.is_ok_and(|status| status.success())
}

/// The program whose path a proxy prints, unless that is a proxy too.
fn printed(proxy: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new(proxy)
        .args(arguments)
        .current_dir(NOWHERE)
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    real(&path)?.to_str().map(str::to_owned)
}

/// The configuration for that server alone.
pub fn text_for_rust(executable: &str) -> String {
    text(&[(&RUST, executable.to_owned())])
}

/// JSON writes strings, and arrays of them, as TOML does.
fn text(found: &[(&Language, String)]) -> String {
    let default = found.first().map_or("", |(language, _)| language.name);
    let mut text = format!(
        "version = 1\ndefault_server = {}\nroutes = [\n",
        json!(default)
    );
    for (language, _) in found {
        for (id, extensions) in language.routes {
            text.push_str(&format!(
                "  {{ server = {}, language_id = {}, extensions = {} }},\n",
                json!(language.name),
                json!(id),
                json!(extensions)
            ));
        }
    }
    text.push_str("]\n");
    for (language, executable) in found {
        text.push_str(&format!(
            "\n[servers.{}]\nexecutable = {}\n",
            language.name,
            json!(executable)
        ));
        if !language.arguments.is_empty() {
            text.push_str(&format!("args = {}\n", json!(language.arguments)));
        }
        if language.name == TYPESCRIPT.name {
            text.push_str(&typescript_options(Path::new(executable)));
        }
    }
    text
}

/// What npm has put beside the server: a TypeScript for the projects that have none, and what reads Svelte components.
fn typescript_options(executable: &Path) -> String {
    let mut above = executable.ancestors();
    let Some(modules) = above.find(|directory| directory.ends_with("node_modules")) else {
        return String::new();
    };
    let mut options = String::new();
    let library = modules.join("typescript/lib");
    // TypeScript 7 has no such file, and the server cannot work with it.
    if library.join("tsserver.js").is_file() {
        options.push_str(&format!("tsserver = {{ path = {} }}\n", json!(library)));
    }
    if modules.join(SVELTE_PLUGIN).is_dir() {
        options.push_str(&format!(
            "plugins = [{{ name = {}, location = {} }}]\n",
            json!(SVELTE_PLUGIN),
            json!(modules)
        ));
    }
    if options.is_empty() {
        return options;
    }
    format!("\n[servers.typescript.initialization_options]\n{options}")
}

/// The `old` text is kept beside it: somebody may have added to it all the same.
fn write(path: &Path, old: Option<&str>, text: &str) -> io::Result<()> {
    let text = format!("{OURS}{text}");
    if old == Some(text.as_str()) {
        return Ok(());
    }
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    if let Some(old) = old {
        fs::write(path.with_extension("toml.old"), old)?;
    }
    fs::write(path, text)
}
