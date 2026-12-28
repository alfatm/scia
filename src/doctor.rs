//! Whether scia can work here, and the next step for each thing in its way. Without `--start` nothing is started, and
//! project configuration is never trusted: only its user may do that.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use lspctl::{ServerSetup, ServerStatus};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::backend::{
    Gap, NOT_LOADED_FIX, Session, current_directory, failed_to_load, partly_loaded,
    session_is_done, text_of, workspace_root,
};
use crate::cli::GlobalOptions;
use crate::output::{Completeness, Exit, Failure, Meta, command_that_stops};
use crate::paths;
use crate::projects::{PROJECT_FILES, Routes, named, svelte_projects};
use crate::schema;
use crate::setup::text_for_rust;

/// What makes a TypeScript server read Svelte components.
pub const SVELTE_PLUGIN: &str = "typescript-svelte-plugin";

const PROJECT_CONFIG: &str = ".lspctl.toml";

/// Programs that act by the name they are called with, and what prints the program behind them. The backend follows
/// the symlink, so it would start the proxy under its own name.
const PROXIES: [(&str, &str); 2] = [
    ("rustup", "rustup which rust-analyzer"),
    ("mise", "mise which NAME"),
];

pub struct Problem {
    code: String,
    pub message: String,
    pub fix: String,
}

impl Problem {
    pub fn new(code: &str, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            fix: fix.into(),
        }
    }

    pub fn json(&self) -> Value {
        json!({"code": self.code, "message": self.message, "fix": self.fix})
    }
}

pub struct Server {
    pub name: String,
    default: bool,
    extensions: Vec<String>,
    pub executable: Option<PathBuf>,
    /// The code of the problem that keeps it from being started.
    pub refusal: Option<String>,
}

/// The two files the configuration is read from; the user's is unknown when the backend stopped at the other one.
pub struct Files {
    pub user: Option<PathBuf>,
    project: PathBuf,
}

impl Files {
    /// Those a declaration can be in.
    fn named(&self) -> String {
        let user = self.user.iter().filter(|path| path.exists());
        let project = Some(&self.project).into_iter().filter(|path| path.exists());
        let files: Vec<String> = user
            .chain(project)
            .map(|path| path.display().to_string())
            .collect();
        files.join(" or ")
    }
}

/// `workspace` is set as soon as it is known, for a failure after that.
pub fn examine(
    options: &GlobalOptions,
    start: bool,
    workspace: &mut Option<String>,
) -> Result<(Value, Meta), Failure> {
    let mut problems = Vec::new();
    let found = workspace_root(options);
    let in_workspace = found.is_ok();
    let root = match found {
        Ok(root) => root,
        Err(failure) if options.workspace.is_empty() => {
            let fix = "run scia inside a git worktree, or pass --workspace PATH";
            problems.push(Problem::new(failure.code, failure.message, fix));
            current_directory()?
        }
        Err(failure) => return Err(failure),
    };
    let root_text = text_of(&root)?.to_owned();
    *workspace = Some(root_text.clone());
    let backend = lspctl::Backend::open(&root, options.server.as_deref(), Some(options.timeout))?;

    let (files, servers) = configuration(&backend, &root, &mut problems);
    let mut asked = options.server.clone();
    if in_workspace && asked.is_none() {
        // What is wrong with the configuration is among the problems already.
        let setup = backend.setup().ok();
        let routes = setup.map(|setup| Routes::new(&setup.servers));
        asked = routes.and_then(|routes| routes.default_in(&root, options.timeout));
    }
    let chosen = chosen(&servers, asked.as_deref());
    if !servers.is_empty() && chosen.is_none() {
        problems.push(no_choice(&servers, options.server.as_deref(), &files));
    }
    if in_workspace {
        problems.extend(svelte_problem(&root, &servers, &files, options.timeout));
    }
    let mut startable = in_workspace && chosen.is_some_and(|server| server.refusal.is_none());

    let mut meta = Meta::without_server();
    let mut capabilities = None;
    if start && startable {
        let started = started(options);
        match started {
            Ok((providers, answered)) => {
                capabilities = Some(supported(&providers));
                meta = answered;
                let rust = |server: &Server| server.extensions.iter().any(|known| known == ".rs");
                if chosen.is_some_and(rust) {
                    problems.extend(toolchain_problem(&root));
                }
            }
            Err(failure) => {
                startable = false;
                let name = chosen.map_or("", |server| server.name.as_str());
                problems.push(start_problem(&failure, name));
            }
        }
    }

    let recovery = backend.recovery_status()?;
    let recovery_required = recovery["required"].as_bool().ok_or_else(|| {
        let message = "the backend does not tell whether a recovery is pending";
        Failure::new("malformed_backend_answer", Exit::Internal, message)
    })?;
    if recovery_required {
        problems.push(Problem::new(
            "recovery_required",
            "an apply is running, or was interrupted and may have left files half written",
            format!("scia recovery status --workspace {}", quoted(&root_text)),
        ));
    }

    let listed = backend.sessions()?;
    for session in listed.as_array().into_iter().flatten() {
        let status = ServerStatus::deserialize(&session["serverStatus"]).ok();
        let name = session["server"].as_str().unwrap_or_default();
        if let Some(told) = partly_loaded(status.as_ref()) {
            let message = format!("{name} may not know all of the project: {told}");
            problems.push(Problem::new(
                "project_partly_loaded",
                message,
                NOT_LOADED_FIX,
            ));
        }
        let Some(Gap::NotLoaded(told)) = failed_to_load(status.as_ref()) else {
            continue;
        };
        startable &= chosen.is_none_or(|chosen| chosen.name != name);
        let message = format!("{name} could not load the project: {told}");
        problems.push(Problem::new("project_not_loaded", message, NOT_LOADED_FIX));
    }

    let problems: Vec<Value> = problems.iter().map(Problem::json).collect();
    let servers: Vec<Value> = servers
        .iter()
        .map(|server| {
            json!({
                "name": server.name,
                "default": server.default,
                "extensions": server.extensions,
                "executable": server.executable,
                "refusal": server.refusal,
            })
        })
        .collect();
    let mut result = json!({
        "ready": startable && !recovery_required,
        "problems": problems,
        "build": {"scia": env!("CARGO_PKG_VERSION"), "backend": lspctl::build_info()},
        "config": {
            "user": {
                "path": files.user,
                "exists": files.user.as_ref().map(|path| path.exists()),
            },
            "project": {"path": files.project, "exists": files.project.exists()},
        },
        "servers": servers,
        "sessions": sessions(&listed),
        "recoveryRequired": recovery_required,
    });
    if let Some(capabilities) = capabilities {
        result["capabilities"] = json!(capabilities);
    }
    Ok((result, meta))
}

/// rust-analyzer asks the `rustc` in PATH for its toolchain, but builds with the cargo of rustup, which goes by
/// RUSTUP_TOOLCHAIN. The procedural macros of another toolchain cannot be loaded, and the server does not say so. Without
/// that variable it tells cargo the toolchain itself.
fn toolchain_problem(root: &Path) -> Option<Problem> {
    std::env::var_os("RUSTUP_TOOLCHAIN")?;
    let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let cargo_home = cargo_home.or_else(|| Some(std::env::home_dir()?.join(".cargo")))?;
    let building = sysroot(&cargo_home.join("bin").join("rustc"), root)?;
    let loading = sysroot(Path::new("rustc"), root)?;
    if building == loading {
        return None;
    }
    let (building, loading) = (building.display(), loading.display());
    Some(Problem::new(
        "toolchains_differ",
        format!(
            "RUSTUP_TOOLCHAIN makes cargo build with {building}, and `rustc` in PATH is of {loading}: rust-analyzer then cannot load the procedural macros, and knows nothing of what they write, such as methods made by an attribute"
        ),
        "start scia without RUSTUP_TOOLCHAIN, or with that of `rustc`. A program that has been open since the toolchain changed, such as an editor or an agent, hands on the old one: start it again",
    ))
}

/// Where the toolchain of a `rustc` lies, whatever name it was asked for by. None is installed for the question.
fn sysroot(rustc: &Path, root: &Path) -> Option<PathBuf> {
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .current_dir(root)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let sysroot = String::from_utf8(output.stdout).ok()?;
    paths::canonical(Path::new(sysroot.trim())).ok()
}

/// The server a command would ask: the named one, or the default.
fn chosen<'a>(servers: &'a [Server], name: Option<&str>) -> Option<&'a Server> {
    servers.iter().find(|server| match name {
        Some(name) => server.name == name,
        None => server.default,
    })
}

fn no_choice(servers: &[Server], asked: Option<&str>, files: &Files) -> Problem {
    let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
    match asked {
        Some(asked) => Problem::new(
            "server_unknown",
            format!("no server {asked} is declared in {}", files.named()),
            format!("pass --server with one of: {}", names.join(", ")),
        ),
        None => Problem::new(
            "default_server_missing",
            format!("{} names no default_server", files.named()),
            format!(
                "add `default_server = {}` at the top of {}, or pass --server",
                json!(names[0]),
                files.named()
            ),
        ),
    }
}

pub fn configuration(
    backend: &lspctl::Backend,
    root: &Path,
    problems: &mut Vec<Problem>,
) -> (Files, Vec<Server>) {
    let setup = match backend.setup() {
        Ok(setup) => setup,
        Err(failure) => {
            let project = root.join(PROJECT_CONFIG);
            let broken = failure.data["path"].as_str().map(PathBuf::from);
            problems.push(unreadable(&failure));
            let user = broken.filter(|path| *path != project);
            return (Files { user, project }, Vec::new());
        }
    };
    // On Windows the backend has put both separators into it.
    let user_config: PathBuf = setup.user_config.components().collect();
    let files = Files {
        user: Some(user_config.clone()),
        project: setup.project_config,
    };
    if files.named().is_empty() {
        problems.push(Problem::new(
            "configuration_missing",
            format!(
                "no language server is configured; {} does not exist",
                user_config.display()
            ),
            format!(
                "`scia setup` writes it, and installs the language servers. By hand write this to {}, here for Rust:\n{}",
                user_config.display(),
                minimal_configuration()
            ),
        ));
        return (files, Vec::new());
    }
    if setup.servers.is_empty() {
        problems.push(Problem::new(
            "server_missing",
            format!("{} declares no language server", files.named()),
            format!(
                "declare one in {}, for Rust:\n{}",
                files.named(),
                minimal_configuration()
            ),
        ));
        return (files, Vec::new());
    }
    let servers: Vec<Server> = setup
        .servers
        .into_iter()
        .map(|server| examined(server, &files, problems))
        .collect();
    (files, servers)
}

/// Why the TypeScript server does not know what the Svelte components use. It says nothing about it itself.
pub fn svelte_problem(
    root: &Path,
    servers: &[Server],
    files: &Files,
    time: Duration,
) -> Option<Problem> {
    let scripts = servers.iter().find(|server| {
        let mut extensions = server.extensions.iter();
        extensions.any(|extension| extension.eq_ignore_ascii_case(".ts"))
    })?;
    // Without git the other commands say so.
    let projects = svelte_projects(root, time).ok()?;
    if projects.is_empty() {
        return None;
    }
    let configured = |path: &Path| {
        let text = std::fs::read_to_string(path);
        text.is_ok_and(|text| text.contains(SVELTE_PLUGIN))
    };
    let lacking = |project: &&String| {
        let directory = root.join(project);
        !PROJECT_FILES
            .iter()
            .any(|name| configured(&directory.join(name)))
    };
    let in_config = files.user.iter().chain([&files.project]);
    if !in_config.into_iter().any(|path| configured(path))
        && projects.iter().any(|project| lacking(&project))
    {
        return Some(Problem::new(
            "svelte_plugin_missing",
            format!(
                "{} finds no uses in Svelte components without {SVELTE_PLUGIN}, so a rename in a script leaves the uses there, and only lists the lines that hold the name",
                scripts.name
            ),
            format!(
                "install {SVELTE_PLUGIN} and name it in `plugins` of the initialization_options of {} in {}; the server of TypeScript 7 takes no plugins, use typescript-language-server",
                scripts.name,
                files.named()
            ),
        ));
    }
    let uninstalled: Vec<String> = projects
        .into_iter()
        .filter(|project| {
            let directory = root.join(project);
            let mut above = directory.ancestors();
            !above.any(|directory| directory.join("node_modules/svelte").is_dir())
        })
        .map(|project| {
            if project.is_empty() {
                ".".to_owned()
            } else {
                project
            }
        })
        .collect();
    (!uninstalled.is_empty()).then(|| {
        Problem::new(
            "svelte_not_installed",
            format!(
                "{SVELTE_PLUGIN} does nothing in a project without `svelte` in its node_modules: {}",
                named(&uninstalled)
            ),
            "install the dependencies of the project",
        )
    })
}

/// What the backend says about a server, and what it cannot see: that the executable is a proxy.
fn examined(server: ServerSetup, files: &Files, problems: &mut Vec<Problem>) -> Server {
    let (executable, problem) = match server.executable {
        Ok(path) => {
            let problem = proxy_problem(&server.name, &path, files);
            (Some(path), problem)
        }
        Err(failure) => (None, Some(refusal(&server.name, &failure, files))),
    };
    let refusal = problem.as_ref().map(|problem| problem.code.clone());
    problems.extend(problem);
    if server.extensions.is_empty() {
        problems.push(Problem::new(
            "route_missing",
            format!("no route sends files to {}", server.name),
            format!(
                "add an entry to `routes` for {} in {}, with its language_id and extensions",
                server.name,
                files.named()
            ),
        ));
    }
    Server {
        name: server.name,
        default: server.default,
        extensions: server.extensions,
        executable,
        refusal,
    }
}

fn proxy_problem(server: &str, executable: &Path, files: &Files) -> Option<Problem> {
    let (proxy, which) = proxy(executable)?;
    Some(Problem::new(
        "executable_is_proxy",
        format!(
            "the executable of {server} is {proxy} ({}), which is no language server under its own name",
            executable.display()
        ),
        format!(
            "set `executable` of [servers.{server}] in {} to the path that `{which}` prints",
            files.named()
        ),
    ))
}

/// `executable` with its symlinks followed.
fn proxy(executable: &Path) -> Option<(&'static str, &'static str)> {
    let name = executable.file_name()?.to_str()?;
    let name = name
        .strip_suffix(std::env::consts::EXE_SUFFIX)
        .unwrap_or(name);
    let named = PROXIES.into_iter().find(|(proxy, _)| *proxy == name);
    // Where rustup could make no symlinks, as often on Windows, its proxies are itself under other names.
    let rustup = format!("rustup{}", std::env::consts::EXE_SUFFIX);
    let state = |file: &Path| {
        let metadata = file.metadata().ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    };
    let of_rustup = state(&executable.with_file_name(rustup));
    let is_rustup = of_rustup.is_some() && of_rustup == state(executable);
    named.or_else(|| is_rustup.then_some(PROXIES[0]))
}

fn refusal(server: &str, failure: &lspctl::Failure, files: &Files) -> Problem {
    let command = &failure.data["requiredCommand"];
    let (message, fix) = match (failure.code.as_str(), trust_command(command)) {
        ("server_executable_unavailable", _) => (
            format!(
                "the executable of {server} is not there: {}",
                failure.data["declared"].as_str().unwrap_or_default()
            ),
            format!(
                "install the language server, or correct `executable` of [servers.{server}] in {}",
                files.named()
            ),
        ),
        ("server_declaration_incomplete", _) => (
            format!("{server} has no executable"),
            format!(
                "add `executable` to [servers.{server}] in {}",
                files.named()
            ),
        ),
        (_, Some(command)) => (
            format!(
                "{server}: {} Only the user may decide to trust {}",
                failure.message,
                files.project.display()
            ),
            command,
        ),
        _ => (
            format!("{server}: {}", failure.message),
            format!("correct [servers.{server}] in {}", files.named()),
        ),
    };
    Problem::new(&failure.code, message, fix)
}

/// The backend gives the command as the words after its own name.
fn trust_command(words: &Value) -> Option<String> {
    let words: Vec<String> = words
        .as_array()?
        .iter()
        .map(|word| word.as_str().map(quoted))
        .collect::<Option<_>>()?;
    Some(format!("scia backend {}", words.join(" ")))
}

/// One word for a POSIX shell.
pub fn quoted(word: &str) -> String {
    let plain =
        |character: char| character.is_ascii_alphanumeric() || "_-./:=@%+,".contains(character);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

fn unreadable(failure: &lspctl::Failure) -> Problem {
    let problem = &failure.data["problems"][0];
    let detail = problem["message"].as_str().unwrap_or_default();
    let place = failure.data["path"].as_str().map(|path| {
        let line = problem["line"].as_u64();
        line.map_or_else(|| path.to_owned(), |line| format!("{path}:{line}"))
    });
    let message = format!("{} {detail}", failure.message);
    let fix = match place {
        Some(place) => format!("correct {place}"),
        None => "correct the configuration of the language servers".to_owned(),
    };
    Problem::new(&failure.code, message.trim_end(), fix)
}

/// Ready to be written when the server is found, else with a placeholder and what to put there.
fn minimal_configuration() -> String {
    let found = installed("rust-analyzer");
    match found.as_deref().and_then(Path::to_str) {
        Some(executable) => text_for_rust(executable),
        None => format!(
            "# executable: the path that `rustup which rust-analyzer` prints\n{}",
            text_for_rust("/path/to/rust-analyzer")
        ),
    }
}

/// The first of that name in PATH that is no proxy. The proxies are not asked: that could download a toolchain.
pub fn installed(name: &str) -> Option<PathBuf> {
    let files = paths::files_of(name);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|directory| directory.is_absolute())
        .find_map(|directory| files.iter().find_map(|file| real(&directory.join(file))))
}

/// The file `path` leads to, unless that is a proxy.
pub fn real(path: &Path) -> Option<PathBuf> {
    let path = paths::canonical(path).ok()?;
    (path.is_file() && proxy(&path).is_none()).then_some(path)
}

fn started(options: &GlobalOptions) -> Result<(Value, Meta), Failure> {
    let mut session = Session::open(options, Some(options.timeout))?;
    let providers = session.start()?;
    Ok((providers, session.meta(Completeness::Complete)))
}

/// The backend tells an Owner of another build only when it is asked something.
fn start_problem(failure: &Failure, server: &str) -> Problem {
    let backend = failure.backend.as_ref();
    let code = backend.and_then(|backend| backend["code"].as_str());
    let code = code.unwrap_or(failure.code);
    let fix = match code {
        "owner_build_incompatible" => {
            command_that_stops(backend.map_or(&Value::Null, |backend| &backend["data"]))
        }
        "request_timeout" | "queue_deadline_exceeded" => {
            "run it again with a larger --timeout".to_owned()
        }
        _ => format!("run the executable of {server} by hand to see why it does not start"),
    };
    Problem::new(code, format!("{server}: {}", failure.message), fix)
}

fn sessions(listed: &Value) -> Vec<Value> {
    let shown = |session: &Value| {
        let text = |name: &str| session[name].as_str().unwrap_or("unknown").to_owned();
        json!({
            "server": text("server"),
            "ownerGeneration": text("ownerGeneration"),
            "state": text("state"),
            "indexing": session["progress"].is_array() && !session_is_done(session),
        })
    };
    listed.as_array().into_iter().flatten().map(shown).collect()
}

/// What a server must provide for a command to answer; `None` for one that asks no server.
fn needs(command: &str) -> Option<&'static [&'static str]> {
    Some(match command {
        "find" => &["workspaceSymbols"],
        // Diagnostics that cannot be asked for are taken as the server publishes them.
        "outline" | "read" | "inspect" | "diagnostics" | "replace" | "insert" => {
            &["documentSymbols"]
        }
        "refs" | "delete" | "changes" => &["documentSymbols", "references"],
        "actions" | "act" => &["documentSymbols", "codeActions"],
        "calls" => &["documentSymbols", "callHierarchy"],
        "definition" => &["documentSymbols", "definition"],
        "declaration" => &["documentSymbols", "declaration"],
        "type-definition" => &["documentSymbols", "typeDefinition"],
        "implementations" => &["documentSymbols", "implementation"],
        "hover" => &["documentSymbols", "hover"],
        "rename" => &["documentSymbols", "references", "rename"],
        _ => return None,
    })
}

fn supported(providers: &Value) -> BTreeMap<String, bool> {
    let provides = |name: &&str| providers[*name]["state"] == "supported";
    schema::commands()
        .into_keys()
        .filter_map(|command| {
            let supported = needs(&command)?.iter().all(provides);
            Some((command, supported))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(code: &str, data: Value) -> lspctl::Failure {
        lspctl::Failure {
            exit_code: 3,
            category: "blocked".to_owned(),
            code: code.to_owned(),
            message: "Refused.".to_owned(),
            stage: "s".to_owned(),
            delivery: "not_sent".to_owned(),
            retry: "after_change".to_owned(),
            data,
            server_error: None,
            partial_result: None,
        }
    }

    #[test]
    fn every_command_that_asks_a_server_tells_what_it_needs() {
        let without: Vec<String> = schema::commands()
            .into_keys()
            .filter(|command| needs(command).is_none())
            .collect();
        assert_eq!(
            without,
            [
                "apply",
                "doctor",
                "gain",
                "mcp install",
                "preview discard",
                "preview show",
                "receipt show",
                "recovery status",
                "schema",
                "setup",
                "skill install",
                "version"
            ]
        );
    }

    #[test]
    fn a_command_is_supported_only_with_everything_it_needs() {
        let supported = supported(&json!({
            "documentSymbols": {"state": "supported"},
            "references": {"state": "supported"},
            "rename": {"state": "unsupported"},
            "hover": {"state": "invalid"},
        }));
        for (command, expected) in [
            ("read", true),
            ("refs", true),
            ("rename", false),
            ("hover", false),
            ("find", false),
        ] {
            assert_eq!(supported[command], expected, "{command}");
        }
        assert!(!supported.contains_key("version"));
    }

    #[test]
    fn a_trust_refusal_becomes_the_command_the_backend_asks_for() {
        let files = Files {
            user: None,
            project: PathBuf::from("/w/.lspctl.toml"),
        };
        let words = json!([
            "trust",
            "revoke",
            "--workspace",
            "/my work/it's",
            "--server",
            "rust"
        ]);
        let denied = failure("project_trust_denied", json!({"requiredCommand": words}));
        let problem = refusal("rust", &denied, &files);
        assert_eq!(problem.code, "project_trust_denied");
        assert_eq!(
            problem.fix,
            r"scia backend trust revoke --workspace '/my work/it'\''s' --server rust"
        );
    }

    #[test]
    fn an_owner_of_another_build_is_to_be_stopped() {
        let incompatible = failure(
            "owner_build_incompatible",
            json!({"ownerGeneration": "gen_1"}),
        );
        let problem = start_problem(&incompatible.into(), "rust");
        assert_eq!(problem.code, "owner_build_incompatible");
        assert_eq!(problem.fix, "scia backend session stop gen_1");
    }

    #[test]
    fn a_proxy_is_known_by_its_whole_name() {
        assert!(proxy(Path::new("/bin/rustup")).is_some());
        assert!(proxy(Path::new("/bin/mise")).is_some());
        assert!(proxy(Path::new("/rustup/bin/rust-analyzer")).is_none());
        let programs = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
            programs.path().join(name)
        };
        std::fs::write(file("rustup"), "a proxy").unwrap();
        std::fs::hard_link(file("rustup"), file("rust-analyzer")).unwrap();
        assert_eq!(proxy(&file("rust-analyzer")), Some(PROXIES[0]));
        std::fs::write(file("other"), "a server").unwrap();
        assert_eq!(proxy(&file("other")), None);
    }

    #[test]
    fn a_session_is_indexing_while_it_runs_more_than_cargo_check() {
        let session = |token: &str| {
            json!([{
                "server": "rust",
                "ownerGeneration": "gen_1",
                "state": "ready",
                "progress": [{"token": token}],
            }])
        };
        let indexing = |token| sessions(&session(token))[0]["indexing"].clone();
        assert_eq!(indexing("rustAnalyzer/Indexing"), true);
        assert_eq!(indexing("rust-analyzer/flycheck/0"), false);
    }
}
