//! Makes scia ready for every project of its user in one step: gets the language servers, writes the backend's
//! configuration, and lets the agents that are installed know of `scia mcp`.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use crate::cli::{Client, GlobalOptions};
use crate::doctor::{Problem, SVELTE_PLUGIN, configuration, installed, real};
use crate::mcp::register;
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

pub fn run(options: &GlobalOptions) -> Result<(Value, Meta), Failure> {
    // Nothing here is about the project scia was called in, nor may that project's own configuration have a say.
    let nowhere = std::env::temp_dir();
    let backend = lspctl::Backend::open(&nowhere, None, Some(options.timeout))?;
    let user_config = |problems: &mut Vec<Problem>| {
        let (files, servers) = configuration(&backend, &nowhere, problems);
        files.user.map(|path| (path, servers))
    };
    let mut problems = Vec::new();
    let Some((path, mut servers)) = user_config(&mut problems) else {
        let told = problems
            .pop()
            .map_or_else(String::new, |problem| problem.message);
        return Err(refused(format!("the configuration cannot be read: {told}")));
    };
    let mut missing = Vec::new();
    let mut action = "kept";
    if !path.exists() {
        let found = find(&nowhere, &mut missing);
        if found.is_empty() {
            let message = "no language server is there, and none could be installed: rust-analyzer takes rustup, those of TypeScript and Svelte take npm; install one of the two and run it again";
            return Err(refused(message.to_owned()));
        }
        write_new(&path, &text(&found))?;
        action = "written";
        problems.clear();
        servers = user_config(&mut problems).map_or_else(Vec::new, |(_, servers)| servers);
    }

    let mut clients = Vec::new();
    let mut failed = Vec::new();
    for client in [Client::Claude, Client::Opencode] {
        let registration = register(client, true, &nowhere);
        let (succeeded, said) = match registration.outcome {
            Ok(outcome) => outcome,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => (false, error.to_string()),
        };
        // Claude Code refuses a name it has; OpenCode writes the same again.
        let known = said.contains("already exists");
        if !succeeded && !known {
            failed.push(format!("`{}` failed: {said}", registration.line));
            continue;
        }
        clients.push(json!({
            "client": client.name(),
            "action": if known { "kept" } else { "connected" },
            "command": registration.line,
            "said": said,
        }));
    }
    if !failed.is_empty() {
        let message = format!(
            "{} was {action}, but {}; when that is settled run it again",
            path.display(),
            failed.join("; ")
        );
        return Err(refused(message));
    }

    let next = if clients.is_empty() {
        "found neither claude nor opencode: add to your agent the MCP server on standard input and output with the command `scia` and the argument `mcp`"
    } else {
        "start a new session of your agent, in any project"
    };
    let servers: Vec<Value> = servers
        .iter()
        .map(|server| json!({"name": server.name, "executable": server.executable}))
        .collect();
    let problems: Vec<Value> = problems.iter().map(Problem::json).collect();
    let result = json!({
        "config": {"path": path, "action": action},
        "servers": servers,
        "notFound": missing,
        "problems": problems,
        "clients": clients,
        "next": next,
    });
    Ok((result, Meta::without_server()))
}

fn refused(message: String) -> Failure {
    Failure {
        retry: "after_change",
        ..Failure::new("setup_incomplete", Exit::Unavailable, message)
    }
}

/// Each server with its program, installed if need be. `missing` gets the programs that could not be had.
fn find(directory: &Path, missing: &mut Vec<&'static str>) -> Vec<(&'static Language, String)> {
    let rust = from_rustup(directory).or_else(|| program(RUST.program, directory));
    // Before those in PATH: together they are the versions that were tested, with the plugin for Svelte.
    let modules = from_npm(directory);
    let on_node = |language: &Language| {
        let ours = modules.as_ref().and_then(|modules| {
            let path = real(&modules.join(".bin").join(language.program))?;
            path.to_str().map(str::to_owned)
        });
        ours.or_else(|| program(language.program, directory))
    };
    let mut found = Vec::new();
    for (language, program) in [
        (&RUST, rust),
        (&TYPESCRIPT, on_node(&TYPESCRIPT)),
        (&SVELTE, on_node(&SVELTE)),
    ] {
        match program {
            Some(program) => found.push((language, program)),
            None => missing.push(language.program),
        }
    }
    found
}

/// In PATH, or behind a shim of mise.
fn program(name: &str, directory: &Path) -> Option<String> {
    let direct = installed(name).and_then(|path| path.to_str().map(str::to_owned));
    direct.or_else(|| printed("mise", &["which", name], directory))
}

/// The one of the user's own toolchain, with the sources of the standard library, which it cannot do without. What is
/// there already stays, also without a network.
fn from_rustup(directory: &Path) -> Option<String> {
    // When it fails rustup says why on standard error, and there may be a rust-analyzer all the same.
    let _ = ran(
        "rustup",
        &["component", "add", RUST.program, "rust-src"],
        directory,
    );
    printed("rustup", &["which", RUST.program], directory)
}

/// The `node_modules` with the servers of TypeScript and Svelte, in a directory of scia's own.
fn from_npm(directory: &Path) -> Option<PathBuf> {
    let set = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = set
        .filter(|path| path.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")))
        .filter(|path| path.is_absolute())?;
    let own = data.join("scia/language-servers");
    // So that nothing is left behind without npm.
    if !ran("npm", &["--version"], directory) {
        return None;
    }
    eprintln!(
        "installing the language servers of TypeScript and Svelte into {}",
        own.display()
    );
    fs::create_dir_all(&own).ok()?;
    for (name, text) in NODE_SERVERS {
        fs::write(own.join(name), text).ok()?;
    }
    let install = [
        "ci",
        "--omit=dev",
        "--ignore-scripts",
        "--no-audit",
        "--no-fund",
    ];
    let arguments = [&install[..], &["--prefix", own.to_str()?]].concat();
    let installed = ran("npm", &arguments, directory);
    installed.then(|| own.join("node_modules"))
}

/// Whether it did what it was told. If not, it has said why on standard error.
fn ran(program: &str, arguments: &[&str], directory: &Path) -> bool {
    let status = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
    status.is_ok_and(|status| status.success())
}

/// The program whose path a proxy prints, unless that is a proxy too.
fn printed(proxy: &str, arguments: &[&str], directory: &Path) -> Option<String> {
    let output = Command::new(proxy)
        .args(arguments)
        .current_dir(directory)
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

/// Never over a file that is there, nor through a symlink.
fn write_new(path: &Path, text: &str) -> Result<(), Failure> {
    let failure = |error| refused(format!("cannot write {}: {error}", path.display()));
    fs::create_dir_all(path.parent().unwrap_or(path)).map_err(failure)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(failure)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    if written.is_err() {
        // Half a file would be kept by the next run. The first error is the one to report.
        let _ = fs::remove_file(path);
    }
    written.map_err(failure)
}
