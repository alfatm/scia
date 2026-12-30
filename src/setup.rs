//! Makes scia ready for every project of its user in one step: gets the language servers, writes the backend's
//! configuration, and lets the agents that are installed know of `scia mcp`.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;

use serde_json::{Value, json};

use crate::cli::{Client, GlobalOptions};
use crate::doctor::{Problem, SVELTE_PLUGIN, Server, configuration, installed, real};
use crate::mcp::{Registration, register};
use crate::output::{Exit, Failure, Meta};
use crate::paths;
use crate::skill::install_hint;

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
        ("javascriptreact", &[".jsx"]),
    ],
};

const SVELTE: Language = Language {
    name: "svelte",
    program: "svelteserver",
    arguments: &["--stdio"],
    routes: &[("svelte", &[".svelte"])],
};

/// The extensions of all of them.
pub fn extensions() -> &'static [&'static str] {
    static ALL: LazyLock<Vec<&str>> = LazyLock::new(|| {
        let routes = [RUST, TYPESCRIPT, SVELTE].map(|language| language.routes);
        let extensions = routes
            .into_iter()
            .flatten()
            .map(|(_, extensions)| *extensions);
        extensions.flatten().copied().collect()
    });
    &ALL
}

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

/// The oldest Node that all of them support.
const NODE: &str = "22.22.2";

const AGAIN: &str = "when that is settled, run `scia setup` again";

/// The first line of a configuration that is scia's to replace. Any other is its user's, and stays.
const OURS: &str = "# Written by `scia setup`, which replaces it each time it runs. Delete this line to keep it as it is.\n";

/// Where to run what is not about a project: nobody but the administrator can put a configuration there.
pub const NOWHERE: &str = "/";

pub fn run(options: &GlobalOptions, repl: bool) -> Result<(Value, Meta), Failure> {
    let backend = lspctl::Backend::open(Path::new(NOWHERE), None, Some(options.timeout))?;
    let mut problems = Vec::new();
    let (files, mut servers) = configuration(&backend, Path::new(NOWHERE), &mut problems);
    let path = files.user.ok_or_else(|| refused(&problems))?;
    let old = fs::read_to_string(&path);
    let ours = match &old {
        Ok(old) => is_ours(old),
        Err(error) => error.kind() == ErrorKind::NotFound,
    };
    let mut lacking = Vec::new();
    let mut kept = None;
    if ours {
        let found = find(&servers, &mut lacking);
        if found.is_empty() {
            return Err(refused(&lacking));
        }
        kept = write(&path, old.ok().as_deref(), &text(&found)).map_err(|error| {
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
        .filter_map(|client| connected(client, repl))
        .collect();
    let words = if repl {
        "arguments `mcp --repl`"
    } else {
        "argument `mcp`"
    };
    let next = if clients.iter().any(|client| client["action"] != "failed") {
        "start a new session of your agent, in any project".to_owned()
    } else {
        format!(
            "connected neither claude nor opencode: add to your agent the MCP server on standard input and output with the command `scia` and the {words}"
        )
    };
    let servers: Vec<Value> = servers
        .iter()
        .map(|server| json!({"name": server.name, "executable": server.executable}))
        .collect();
    let problems: Vec<Value> = problems.iter().map(Problem::json).collect();
    let mut config = json!({"path": path, "action": if ours { "written" } else { "kept" }});
    if let Some(kept) = kept {
        config["old"] = json!(kept);
    }
    let result = json!({
        "config": config,
        "servers": servers,
        "problems": problems,
        "clients": clients,
        "next": next,
    });
    Ok((result, Meta::without_server()))
}

/// Whether `setup` may replace a configuration, or take it away. Nothing is what an interrupted write may leave.
pub fn is_ours(text: &str) -> bool {
    text.starts_with(OURS) || text.trim().is_empty()
}

/// What `setup` writes when it finds these servers.
pub fn written_for(servers: &[Server]) -> String {
    let languages = [&RUST, &TYPESCRIPT, &SVELTE].into_iter();
    let found: Vec<_> = languages
        .filter_map(|language| {
            let server = servers.iter().find(|server| server.name == language.name)?;
            let program = server.executable.as_ref()?.to_str()?;
            Some((language, program.to_owned()))
        })
        .collect();
    format!("{OURS}{}", text(&found))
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

/// Without the hook all tools are there, so what comes in its way is told and no failure.
fn hinted(client: Client) -> Value {
    match install_hint(client) {
        Ok((directory, true)) => json!({"action": "written", "directory": directory}),
        Ok((directory, false)) => json!({"action": "kept", "directory": directory}),
        Err(failure) => json!({"action": "failed", "said": failure.message}),
    }
}

/// Whether the server that the client knows is the one with the REPL.
fn has_repl(client: Client) -> bool {
    let told = paths::command(client.name())
        .args(["mcp", "get", "scia"])
        .current_dir(NOWHERE)
        .stdin(Stdio::null())
        .output();
    told.is_ok_and(|told| String::from_utf8_lossy(&told.stdout).contains("--repl"))
}

/// `None` for a client that is not installed.
fn connected(client: Client, repl: bool) -> Option<Value> {
    let Registration { line, outcome } = register(client, true, repl, Path::new(NOWHERE));
    let (succeeded, mut said) = match outcome {
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => (false, error.to_string()),
        Ok(outcome) => outcome,
    };
    // Claude Code refuses a name it has; OpenCode writes the same again.
    let action = match succeeded {
        true => "connected",
        false if !said.contains("already exists") => "failed",
        false if !repl || has_repl(client) => "kept",
        false => {
            let name = client.name();
            said.push_str(&format!(
                "; it has the tools, not the REPL: run `{name} mcp remove --scope user scia`, then `scia setup --repl` again"
            ));
            "failed"
        }
    };
    let mut told =
        json!({"client": client.name(), "action": action, "command": line, "said": said});
    if action != "failed" {
        told["hint"] = hinted(client);
    }
    Some(told)
}

/// Each server with its program, installed if need be. `before` are those of the configuration that is replaced: one that
/// works is not lost because its installer is not there now. `lacking` gets what could not be had, and why.
fn find(before: &[Server], lacking: &mut Vec<Problem>) -> Vec<(&'static Language, String)> {
    let rust = from_rustup(lacking).or_else(|| program(RUST.program));
    let own = own_directory();
    let not_installed = own
        .as_ref()
        .map_or_else(|why| Some((*why).to_owned()), |own| from_npm(own).err());
    // Before those in PATH: together they are the versions that were tested, with the plugin for Svelte. An earlier set
    // is that too.
    let own = own.ok().filter(|own| is_installed(own));
    let in_own = |language: &Language| {
        let program = real(&program_in(own.as_ref()?, language))?;
        program.to_str().map(str::to_owned)
    };
    let mut found = Vec::new();
    for language in [&RUST, &TYPESCRIPT, &SVELTE] {
        let is_rust = language.name == RUST.name;
        let why = match &not_installed {
            Some(why) if !is_rust => why.as_str(),
            _ => "rustup is not there, or could not add it",
        };
        let own = if is_rust { None } else { in_own(language) };
        let earlier_set = own.is_some() && not_installed.is_some();
        let now = if is_rust {
            rust.clone()
        } else {
            own.or_else(|| program(language.program))
        };
        let stays = earlier_set || now.is_none();
        let Some(program) = now.or_else(|| working(before, language)) else {
            lacking.push(Problem::new(
                "server_not_installed",
                format!("no {} for {}: {why}", language.program, language.name),
                AGAIN,
            ));
            continue;
        };
        if stays {
            lacking.push(Problem::new(
                "server_not_updated",
                format!("{program} stays, which may be an old one: {why}"),
                AGAIN,
            ));
        }
        found.push((language, program));
    }
    found
}

/// The program of the language's server, when it can be started.
fn working(servers: &[Server], language: &Language) -> Option<String> {
    let mut working = servers.iter().filter(|server| server.refusal.is_none());
    let server = working.find(|server| server.name == language.name)?;
    server.executable.as_ref()?.to_str().map(str::to_owned)
}

/// In PATH, or behind a shim of mise.
fn program(name: &str) -> Option<String> {
    let direct = installed(name).and_then(|path| path.to_str().map(str::to_owned));
    direct.or_else(|| printed("mise", &["which", name]))
}

/// The one of the user's own toolchain, with the sources of the standard library, which it cannot do without. What is
/// there already stays, also without a network.
fn from_rustup(lacking: &mut Vec<Problem>) -> Option<String> {
    let added = ran("rustup", &["component", "add", RUST.program, "rust-src"]);
    let server = printed("rustup", &["which", RUST.program])?;
    // A toolchain that rustup did not install takes no components, and may have them all the same.
    let toolchain = Path::new(&server).ancestors().nth(2);
    let sources = toolchain.is_some_and(|own| own.join("lib/rustlib/src/rust/library").is_dir());
    if !added && !sources {
        lacking.push(Problem::new(
            "rust_src_not_installed",
            "rust-analyzer does not know the standard library: rustup could not add rust-src, and says why above",
            AGAIN,
        ));
    }
    Some(server)
}

/// Where scia keeps the servers of TypeScript and Svelte, and nothing else.
pub fn own_directory() -> Result<PathBuf, &'static str> {
    let set = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = set
        .filter(|path| path.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".local/share")))
        .filter(|path| path.is_absolute())
        .ok_or("the home directory is not known; set HOME")?;
    Ok(data.join("scia/language-servers"))
}

fn program_in(directory: &Path, language: &Language) -> PathBuf {
    let programs = directory.join("node_modules").join(".bin");
    programs.join(paths::script_of(language.program))
}

/// Whether npm has finished there, whatever it was asked for: it writes its own list last.
fn is_installed(directory: &Path) -> bool {
    directory.join("node_modules/.package-lock.json").is_file()
}

/// Whether all is there that this scia asks for.
fn is_complete(directory: &Path) -> bool {
    let same = |(name, text): (&str, &str)| {
        fs::read_to_string(directory.join(name)).is_ok_and(|present| present == text)
    };
    let mut programs = [&TYPESCRIPT, &SVELTE].into_iter();
    NODE_SERVERS.into_iter().all(same)
        && is_installed(directory)
        && programs.all(|language| program_in(directory, language).is_file())
}

/// Puts the servers of TypeScript and Svelte into `own`; or says why it could not, and then leaves there what was.
fn from_npm(own: &Path) -> Result<(), String> {
    if !own.exists() {
        // Another run may have ended between the two steps of `put_in_place`.
        let _ = fs::rename(own.with_extension("old"), own);
    }
    if is_complete(own) {
        return Ok(());
    }
    // So that nothing is left behind without npm.
    let there = ran("npm", &["--version"]);
    if !there {
        return Err(format!("it takes npm, with Node {NODE} or newer"));
    }
    eprintln!(
        "installing the language servers of TypeScript and Svelte into {}",
        own.display()
    );
    // Beside it, because `npm ci` begins by deleting all that is there.
    let new = own.with_extension("new");
    let installed = install(&new).and_then(|()| {
        put_in_place(&new, own)
            .map_err(|error| format!("cannot replace {}: {error}", own.display()))
    });
    if installed.is_err() {
        let _ = fs::remove_dir_all(&new);
    }
    installed
}

fn install(directory: &Path) -> Result<(), String> {
    let unwritable = |error| format!("cannot write into {}: {error}", directory.display());
    removed(directory).map_err(unwritable)?;
    fs::create_dir_all(directory).map_err(unwritable)?;
    for (name, text) in NODE_SERVERS {
        fs::write(directory.join(name), text).map_err(unwritable)?;
    }
    let install = [
        "ci",
        "--omit=dev",
        "--ignore-scripts",
        // Its user may have switched that off.
        "--bin-links=true",
        "--no-audit",
        "--no-fund",
    ];
    let prefix = directory.to_str().ok_or("the home directory is no UTF-8")?;
    let installed = ran("npm", &[&install[..], &["--prefix", prefix]].concat());
    if !installed {
        return Err("npm could not install it, and says why above".to_owned());
    }
    if !is_complete(directory) {
        return Err("npm says that it installed it, but it is not there".to_owned());
    }
    Ok(())
}

fn put_in_place(new: &Path, own: &Path) -> io::Result<()> {
    let old = own.with_extension("old");
    removed(&old)?;
    let replaces = own.exists();
    if replaces {
        fs::rename(own, &old)?;
    }
    let placed = fs::rename(new, own);
    if placed.is_err() && replaces {
        fs::rename(&old, own)?;
    }
    placed?;
    // What is left is deleted by the next installation.
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

/// Deletes a directory that need not be there.
fn removed(directory: &Path) -> io::Result<()> {
    match fs::remove_dir_all(directory) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whether it did what it was told. If not, it has said why on standard error.
fn ran(program: &str, arguments: &[&str]) -> bool {
    let status = paths::command(program)
        .args(arguments)
        .current_dir(NOWHERE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status();
    status.is_ok_and(|status| status.success())
}

/// The program whose path a proxy prints, unless that is a proxy too.
fn printed(proxy: &str, arguments: &[&str]) -> Option<String> {
    let output = paths::command(proxy)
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
        options.push_str(&format!(
            "tsserver = {{ fallbackPath = {} }}\n",
            json!(library)
        ));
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

/// The `old` text is kept beside it, in the file that this gives: somebody may have added to it all the same.
fn write(path: &Path, old: Option<&str>, text: &str) -> io::Result<Option<PathBuf>> {
    let text = format!("{OURS}{text}");
    if old == Some(text.as_str()) {
        return Ok(None);
    }
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    let mut kept = None;
    if let Some(old) = old.filter(|old| !old.trim().is_empty()) {
        kept = Some(keep(path, old)?);
    }
    // Half a file would be taken for its user's. What is only linked stays so.
    match paths::canonical(path) {
        Ok(file) => replace(&file, &text)?,
        Err(_) if path.is_symlink() => fs::write(path, text)?,
        Err(_) => replace(path, &text)?,
    }
    Ok(kept)
}

/// Copies the text of the configuration to a place beside it, which this gives.
pub fn keep(path: &Path, text: &str) -> io::Result<PathBuf> {
    let place = place_for(path, text);
    fs::write(&place, text)?;
    like(path, &place)?;
    Ok(place)
}

fn replace(file: &Path, text: &str) -> io::Result<()> {
    // Its directory may be closed to its user, or the file mounted by itself.
    swap(file, text).or_else(|_| fs::write(file, text))
}

/// Replaces the file as a whole, or leaves it as it is.
pub fn swap(file: &Path, text: &str) -> io::Result<()> {
    let new = file.with_extension(format!("{}.tmp", std::process::id()));
    let written = fs::write(&new, text).and_then(|()| like(file, &new));
    let replaced = written.and_then(|()| fs::rename(&new, file));
    if replaced.is_err() {
        let _ = fs::remove_file(&new);
    }
    replaced
}

/// The copies of what `setup` has replaced.
pub fn olds(path: &Path) -> Vec<PathBuf> {
    let beside = path
        .parent()
        .and_then(|directory| fs::read_dir(directory).ok());
    let beside = beside
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    let first = path.with_extension("toml.old");
    let is_old = |file: &PathBuf| *file == first || file.file_stem() == first.file_name();
    let mut olds: Vec<_> = beside.filter(is_old).collect();
    olds.sort();
    olds
}

/// Gives `file` the permissions of the one that it is a copy of, if that is there.
fn like(original: &Path, file: &Path) -> io::Result<()> {
    match fs::metadata(original) {
        Ok(metadata) => fs::set_permissions(file, metadata.permissions()),
        Err(_) => Ok(()),
    }
}

/// `config.toml.old`, or with a number where that holds another text, which may be the only copy.
fn place_for(path: &Path, old: &str) -> PathBuf {
    let first = path.with_extension("toml.old");
    // A link may lead to the very file that is about to be replaced.
    let holds_another = |file: &PathBuf| {
        file.is_symlink() || fs::read(file).map_or(file.exists(), |held| held != old.as_bytes())
    };
    let numbered = (2..).map(|number: u32| path.with_extension(format!("toml.old.{number}")));
    let mut places = std::iter::once(first.clone()).chain(numbered);
    places.find(|file| !holds_another(file)).unwrap_or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_node_that_setup_asks_for_is_that_of_the_servers() {
        let lock: Value = serde_json::from_str(NODE_SERVERS[1].1).unwrap();
        let server = &lock["packages"]["node_modules/typescript-language-server"];
        assert_eq!(server["engines"]["node"], format!(">={NODE}"));
    }
}
