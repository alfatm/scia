//! The binary against a real rust-analyzer.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use scia::paths::canonical;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// The workspace and its one Owner, shared by the tests that run at the same time; the last one to finish stops it.
static SHARED: Mutex<Weak<Fixture>> = Mutex::new(Weak::new());

struct Fixture {
    directory: TempDir,
    /// The answer of the very first command, which had to start the server.
    first: Value,
}

struct Ran {
    output: Output,
    /// Passed on to the backend, whose answers are not scia's.
    passed_on: bool,
}

impl Ran {
    fn exit(&self) -> i32 {
        self.output.status.code().expect("scia was killed")
    }

    fn stdout(&self) -> &str {
        std::str::from_utf8(&self.output.stdout).unwrap()
    }

    /// The one JSON line on stdout, with nothing on stderr.
    fn json(&self) -> Value {
        let stderr = String::from_utf8_lossy(&self.output.stderr);
        assert_eq!(stderr, "", "stdout: {}", self.stdout());
        assert_eq!(self.stdout().matches('\n').count(), 1);
        let envelope = serde_json::from_str(self.stdout()).unwrap();
        if !self.passed_on {
            follows_the_schema(&envelope).unwrap_or_else(|error| panic!("{error}\n{envelope}"));
        }
        envelope
    }

    #[track_caller]
    fn ok(&self) -> Value {
        let envelope = self.json();
        assert_eq!(
            (self.exit(), &envelope["ok"]),
            (0, &json!(true)),
            "{envelope}"
        );
        envelope
    }

    #[track_caller]
    fn refused(&self, exit: i32, code: &str) -> Value {
        let mut envelope = self.json();
        assert_eq!(
            (self.exit(), &envelope["error"]["code"]),
            (exit, &json!(code)),
            "{envelope}"
        );
        envelope["error"].take()
    }
}

impl Fixture {
    fn shared() -> Arc<Self> {
        // A test that failed while it held the lock left nothing half done in the Weak.
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        let running = shared.upgrade();
        running.unwrap_or_else(|| {
            let fixture = Arc::new(Self::start());
            *shared = Arc::downgrade(&fixture);
            fixture
        })
    }

    fn start() -> Self {
        Self::start_with(|_| ())
    }

    /// Its own workspace and Owner, for a test that edits files or counts calls. `prepare` gets the workspace before
    /// the server does.
    fn start_with(prepare: impl Fn(&Path)) -> Self {
        let mut fixture = Self::cold_with(prepare);
        fixture.first = fixture.scia(&["find", "create"]).ok();
        fixture
    }

    /// A workspace of its own, for a test that changes files; its server is not started yet.
    fn cold() -> Self {
        Self::cold_with(|_| ())
    }

    fn cold_with(prepare: impl Fn(&Path)) -> Self {
        let fixture = Self {
            directory: tempfile::tempdir().unwrap(),
            first: Value::Null,
        };
        let workspace = fixture.workspace();
        copy(&source(), &workspace);
        prepare(&workspace);
        std::fs::write(workspace.join("edited.rs"), "fn before() {}\n").unwrap();
        std::fs::write(fixture.path("outside.rs"), "fn outside() {}\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(fixture.path("outside.rs"), workspace.join("link.rs")).unwrap();
        // Git for Windows would write other line ends than the tests have.
        for arguments in [
            &["init", "--quiet"][..],
            &["config", "core.autocrlf", "false"],
        ] {
            let mut git = Command::new("git");
            let git = git.args(arguments).current_dir(&workspace).status();
            assert!(git.unwrap().success());
        }

        std::fs::create_dir_all(fixture.path("config/lspctl")).unwrap();
        std::fs::create_dir_all(fixture.path("state")).unwrap();
        fixture.configure(&configuration(&rust_analyzer()));
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn workspace(&self) -> PathBuf {
        self.path("workspace")
    }

    fn scia(&self, arguments: &[&str]) -> Ran {
        self.scia_in(&self.workspace(), arguments)
    }

    fn scia_in(&self, directory: &Path, arguments: &[&str]) -> Ran {
        self.scia_with(directory, arguments, "")
    }

    fn command(&self, directory: &Path, arguments: &[&str]) -> Command {
        let mut scia = Command::new(env!("CARGO_BIN_EXE_scia"));
        scia.args(arguments)
            .current_dir(directory)
            .envs(self.directories())
            .env("PATH", path_without_lspctl())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        scia
    }

    fn scia_with(&self, directory: &Path, arguments: &[&str], input: &str) -> Ran {
        let mut scia = self.command(directory, arguments).spawn().unwrap();
        // A command that takes no text may have ended already.
        let _ = scia.stdin.take().unwrap().write_all(input.as_bytes());
        let output = scia.wait_with_output().unwrap();
        // One that scia refuses itself is refused as `backend`.
        let passed_on = arguments[0] == "backend" && arguments[1] == "session";
        Ran { output, passed_on }
    }

    /// Writes the user's configuration.
    fn configure(&self, text: &str) {
        std::fs::write(self.path("config/lspctl/config.toml"), text).unwrap();
    }

    /// Where the backend looks, on Windows by names of its own.
    fn directories(&self) -> [(&'static str, PathBuf); 4] {
        let (config, state) = (self.path("config"), self.path("state"));
        [
            ("XDG_CONFIG_HOME", config.clone()),
            ("XDG_STATE_HOME", state.clone()),
            ("APPDATA", config),
            ("LOCALAPPDATA", state),
        ]
    }

    fn doctor(&self, arguments: &[&str]) -> Value {
        self.scia(&[&["doctor"], arguments].concat()).ok()["result"].take()
    }

    /// `skill install` with a home of its own, and `variables` that move the clients' directories.
    fn install(&self, arguments: &[&str], variables: &[(&str, &Path)]) -> Ran {
        let home = self.path("home");
        std::fs::create_dir_all(&home).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(["skill", "install", "--target"])
            .args(arguments)
            .current_dir(self.workspace())
            .env("HOME", &home)
            .env("USERPROFILE", home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .envs(variables.iter().copied())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        Ran {
            output,
            passed_on: false,
        }
    }

    /// Whether the backend has ever started an Owner here: it leaves a record and locks.
    fn has_owner_files(&self) -> bool {
        ["endpoints", "launches", "locks"].iter().any(|name| {
            let directory = self.path("state/lspctl/owners").join(name);
            std::fs::read_dir(directory).is_ok_and(|mut entries| entries.next().is_some())
        })
    }

    /// `arguments` with `--stdin`, and the text for it.
    fn edit(&self, arguments: &[&str], input: &str) -> Ran {
        let all = [arguments, &["--stdin"]].concat();
        self.scia_with(&self.workspace(), &all, input)
    }

    fn locator(&self, selector: &str, file: &str) -> String {
        let read = self.scia(&["read", selector, "--file", file]).ok();
        read["result"]["locator"].to_string()
    }

    #[track_caller]
    fn apply(&self, preview: &Value) -> Value {
        let id = preview["result"]["previewId"].as_str().unwrap();
        let applied = self.scia(&["apply", id]).ok();
        // A second apply inside the one command would answer `already_applied`.
        assert_eq!(applied["result"]["outcome"], "applied");
        assert_eq!(applied["result"]["filesystemState"], "changed");
        assert_eq!(applied["result"]["sessionSynchronized"], true);
        applied
    }

    fn rename(&self, arguments: &[&str]) -> Ran {
        self.scia(&[&["rename"], arguments].concat())
    }

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.workspace().join(file)).unwrap()
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.workspace().join(file), text).unwrap();
    }

    fn stop(&self) {
        self.scia(&["backend", "session", "stop", "--workspace", "."])
            .ok();
    }

    /// The previews the backend holds, of every workspace.
    fn previews(&self) -> Vec<PathBuf> {
        let directory = self.path("state/lspctl/mutation-v1/previews");
        // The backend makes the directory with its first record.
        let entries = std::fs::read_dir(directory).into_iter().flatten();
        entries.map(|entry| entry.unwrap().path()).collect()
    }

    /// The SHA-256 of every file in the workspace and beside it, without what git and cargo keep there.
    fn digests(&self) -> BTreeMap<PathBuf, String> {
        let mut digests = BTreeMap::new();
        digest_files(&self.workspace(), &mut digests);
        digests.insert("outside.rs".into(), digest(&self.path("outside.rs")));
        digests
    }

    /// Runs cargo on the workspace, with its output elsewhere.
    #[track_caller]
    fn cargo(&self, command: &str) {
        let output = Command::new(own_cargo().unwrap_or(Path::new("cargo")))
            .args([command, "--offline", "--quiet"])
            .current_dir(self.workspace())
            .env("CARGO_TARGET_DIR", self.path("target"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "cargo {command}: {stderr}");
    }

    /// The list leaves out an Owner that is too busy to reply, so an empty one is asked for again.
    fn generations(&self) -> Vec<String> {
        let list = || {
            let list = self.scia(&["backend", "session", "list", "--workspace", "."]);
            let sessions = list.ok()["result"].take();
            let generation =
                |session: &Value| session["ownerGeneration"].as_str().map(str::to_owned);
            sessions
                .as_array()
                .unwrap()
                .iter()
                .filter_map(generation)
                .collect::<Vec<_>>()
        };
        (0..50)
            .map(|_| list())
            .find(|generations| !generations.is_empty())
            .expect("no Owner is running")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let stopped = self.scia(&["backend", "session", "stop", "--workspace", "."]);
        if !stopped.output.status.success() {
            eprintln!("the Owner was not stopped: {}", stopped.stdout());
        }
    }
}

/// Checks an envelope against `assets/schema.json`, and its result against the definition of its command.
fn follows_the_schema(envelope: &Value) -> Result<(), String> {
    let schema = include_str!("../assets/schema.json");
    let schema: Value = serde_json::from_str(schema).unwrap();
    if envelope["ok"] == false {
        return follows(&schema, "/$defs/failure", envelope);
    }
    follows(&schema, "/$defs/success", envelope)?;
    let command = envelope["command"].as_str().unwrap().replace(' ', "%20");
    follows(&schema, &format!("/$defs/{command}"), &envelope["result"])
}

fn follows(schema: &Value, pointer: &str, value: &Value) -> Result<(), String> {
    let url = "https://scia.invalid/schema.json";
    let mut schemas = boon::Schemas::new();
    let mut compiler = boon::Compiler::new();
    compiler.add_resource(url, schema.clone()).unwrap();
    let compiled = compiler
        .compile(&format!("{url}#{pointer}"), &mut schemas)
        .map_err(|error| format!("{error:#}"))?;
    schemas
        .validate(value, compiled)
        .map_err(|error| format!("{error:#}"))
}

fn digest(file: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(file).unwrap()))
}

fn digest_files(directory: &Path, digests: &mut BTreeMap<PathBuf, String>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if !path.is_dir() {
            let digest = digest(&path);
            digests.insert(path, digest);
        } else if !path.ends_with(".git") && !path.ends_with("target") {
            digest_files(&path, digests);
        }
    }
}

fn source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rust-service")
}

fn fixture_text(file: &str) -> String {
    std::fs::read_to_string(source().join(file)).unwrap()
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if !entry.file_type().unwrap().is_dir() {
            std::fs::copy(entry.path(), target).unwrap();
        } else if entry.file_name() != "target" {
            copy(&entry.path(), &target);
        }
    }
}

/// The real binary: the backend follows symlinks, and rustup's proxy only works under the proxy's own name.
fn rust_analyzer() -> String {
    // Where neither of them runs, as under wine.
    let given = std::env::var("SCIA_TEST_RUST_ANALYZER");
    if let Ok(given) = given {
        return given;
    }
    let asked = [["rustup", "which"], ["mise", "which"]]
        .iter()
        .filter_map(|[tool, which]| {
            Command::new(tool)
                .args([which, "rust-analyzer"])
                .output()
                .ok()
        })
        .find(|output| output.status.success());
    let output = asked.expect(
        "these tests need rust-analyzer: rustup component add rust-analyzer, or install it with mise",
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The cargo that has built the tests, unless that was on another system.
fn own_cargo() -> Option<&'static Path> {
    let cargo = Path::new(env!("CARGO"));
    let runs_here = cargo.extension().unwrap_or_default() == std::env::consts::EXE_EXTENSION;
    runs_here.then_some(cargo)
}

/// Scia must not need the lspctl binary. The toolchain that runs the tests comes first, for rust-analyzer.
fn path_without_lspctl() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let toolchain = own_cargo().map(|cargo| cargo.parent().unwrap().to_owned());
    let directories = toolchain
        .into_iter()
        .chain(std::env::split_paths(&path))
        .filter(|directory| !directory.join("lspctl").exists());
    std::env::join_paths(directories).unwrap()
}

/// `path file:startLine` of each item.
fn places(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            format!(
                "{} {}:{}",
                item["path"].as_str().unwrap(),
                item["file"].as_str().unwrap(),
                item["startLine"]
            )
        })
        .collect()
}

const BOTH_CREATE: [&str; 2] = [
    "impl UserService/create src/service.rs:8",
    "impl OrderService/create src/service.rs:20",
];

#[test]
fn the_first_command_on_a_cold_server_gives_the_full_answer() {
    let fixture = Fixture::shared();
    assert_eq!(places(&fixture.first["result"]["items"]), BOTH_CREATE);
    assert_eq!(fixture.first["meta"]["completeness"], "unknown");
    assert_eq!(fixture.first["meta"]["warnings"], json!([]));
}

#[test]
fn later_commands_reuse_the_owner() {
    let fixture = Fixture::shared();
    let before = fixture.generations();
    fixture.scia(&["find", "create"]).ok();
    fixture.scia(&["outline", "src/api.rs"]).ok();
    assert_eq!(before.len(), 1);
    assert_eq!(fixture.generations(), before);
}

#[test]
fn find_gives_the_whole_definition_of_an_exact_name() {
    let fixture = Fixture::shared();
    let answer = fixture.scia(&["find", "labelled"]).ok();
    let items = &answer["result"]["items"];
    assert_eq!(items.as_array().unwrap().len(), 1);
    let item = &items[0];
    assert_eq!(item["path"], "labelled");
    assert_eq!(item["kind"], "function");
    assert_eq!(
        (&item["startLine"], &item["endLine"]),
        (&json!(42), &json!(44))
    );
    assert_eq!(
        (&item["match"], &item["precision"]),
        (&json!("exact"), &json!("definition"))
    );
    assert_eq!(item["locator"]["file"], "src/service.rs");
}

#[test]
fn find_keeps_symbols_of_the_same_name_apart() {
    let fixture = Fixture::shared();
    let find = |arguments: &[&str]| {
        let all = [&["find"], arguments].concat();
        let answer = fixture.scia(&all).ok();
        (
            places(&answer["result"]["items"]),
            answer["meta"]["truncationReason"].clone(),
        )
    };
    let one = |place: &str| (vec![place.to_owned()], Value::Null);
    assert_eq!(
        find(&["UserService/create"]).0,
        [BOTH_CREATE[0], "UserService/created src/service.rs:4"]
    );
    assert_eq!(
        find(&["OrderService/cre", "--kind", "method"]),
        one(BOTH_CREATE[1])
    );
    // The server calls these functions in one answer and methods in the other.
    assert_eq!(find(&["create", "--kind", "method"]).0, BOTH_CREATE);
    assert_eq!(find(&["create", "--kind", "function"]).0.len(), 0);
    assert_eq!(find(&["create", "--scope", "tests"]).0.len(), 0);
    assert_eq!(
        find(&["create", "--limit", "1"]),
        (vec![BOTH_CREATE[0].to_owned()], json!("limit"))
    );
}

#[test]
fn find_in_one_file_is_complete() {
    let fixture = Fixture::shared();
    let answer = fixture
        .scia(&["find", "create", "--file", "src/service.rs"])
        .ok();
    assert_eq!(answer["meta"]["completeness"], "complete");
    let places = places(&answer["result"]["items"]);
    assert_eq!(places[..2], BOTH_CREATE);
    assert_eq!(places[2], "UserService/created src/service.rs:4");
}

#[test]
fn a_function_is_found_although_a_type_matches_too() {
    let fixture = Fixture::shared();
    let answer = fixture.scia(&["find", "re"]).ok();
    let places = places(&answer["result"]["items"]);
    assert!(places.contains(&"Repository src/service.rs:26".to_owned()));
    assert!(
        places.contains(&"register src/api.rs:3".to_owned()),
        "{places:?}"
    );
}

#[test]
fn an_ambiguous_name_is_refused_with_its_candidates() {
    let fixture = Fixture::shared();
    let error = fixture
        .scia(&["read", "create"])
        .refused(3, "ambiguous_symbol");
    assert_eq!(places(&error["data"]["candidates"]), BOTH_CREATE);
    assert_eq!(error["data"]["candidatesTruncated"], false);
    fixture
        .scia(&["read", "no_such_symbol"])
        .refused(3, "symbol_not_found");
}

#[test]
fn what_stands_in_a_function_is_the_last_candidate() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "pub fn fill() {\n    fn shelf() {}\n    shelf();\n}\npub fn empty() {\n    fn shelf() {}\n    shelf();\n}\npub struct Shop {\n    pub shelf: u8,\n}\n";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
    });
    let error = fixture
        .scia(&["read", "shelf"])
        .refused(3, "ambiguous_symbol");
    let candidates = error["data"]["candidates"].as_array().unwrap();
    let paths = candidates.iter().map(|one| one["path"].as_str().unwrap());
    let paths: Vec<&str> = paths.collect();
    assert_eq!(paths, ["Shop/shelf", "fill/shelf", "empty/shelf"]);
    let message = error["message"].as_str().unwrap();
    let only = "only Shop/shelf in src/crlf.rs is not inside of a function";
    assert!(message.contains(only), "{message}");
    fixture.scia(&["read", "Shop/shelf"]).ok();
}

#[test]
fn a_scope_called_workspace_is_all_of_it() {
    let fixture = Fixture::shared();
    let find = fixture.scia(&["find", "create", "--scope", "workspace"]);
    let refs = fixture.scia(&["refs", "UserService/create", "--in", "all"]);
    let whole = fixture.scia(&["refs", "UserService/create"]).ok();
    let (find, refs) = (find.ok(), refs.ok());
    assert_eq!(places(&find["result"]["items"]), BOTH_CREATE);
    assert_eq!(refs["result"]["items"], whole["result"]["items"]);
    for answer in [find, refs] {
        let mut warnings = answer["meta"]["warnings"].as_array().unwrap().iter();
        assert!(
            warnings.any(|one| one["code"] == "whole_workspace"),
            "{answer}"
        );
    }
    let missing = fixture.scia(&["find", "create", "--scope", "workspaces"]);
    let refusal = missing.refused(2, "file_not_found");
    let message = refusal["message"].as_str().unwrap();
    assert!(message.contains("leave it out for the whole"), "{message}");
}

#[test]
fn a_question_takes_the_types_own_method_and_an_edit_takes_none() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "pub struct Two;\npub trait Sized2 {\n    fn size(&self) -> u8;\n}\npub trait Wide {\n    fn size(&self) -> u8;\n    fn width(&self) -> u8;\n}\npub trait Broad {\n    fn width(&self) -> u8;\n}\nimpl Sized2 for Two {\n    fn size(&self) -> u8 {\n        1\n    }\n}\nimpl Two {\n    pub fn size(&self) -> u8 {\n        2\n    }\n}\nimpl Wide for Two {\n    fn size(&self) -> u8 {\n        3\n    }\n    fn width(&self) -> u8 {\n        3\n    }\n}\nimpl Broad for Two {\n    fn width(&self) -> u8 {\n        4\n    }\n}\nimpl Two {\n    pub fn default() -> Two {\n        Two\n    }\n}\npub struct Other;\nimpl Default for Other {\n    fn default() -> Other {\n        Other\n    }\n}\n";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
    });
    let read = fixture.scia(&["read", "Two/size"]).ok();
    assert_eq!(read["result"]["path"], "impl Two/size");
    let warning = &read["meta"]["warnings"][0];
    assert_eq!(warning["code"], "trait_methods_left_out");
    let message = warning["message"].as_str().unwrap();
    for other in ["impl Sized2 for Two/size", "impl Wide for Two/size"] {
        assert!(message.contains(other), "{message}");
    }
    // Two traits have it and the type itself does not; and a bare name says nothing of the type.
    for selector in ["Two/width", "size", "default"] {
        let refused = fixture.scia(&["read", selector]);
        refused.refused(3, "ambiguous_symbol");
    }
    let replaced = fixture.edit(&["replace", "Two/size"], "fn size() {}");
    replaced.refused(3, "ambiguous_symbol");
    for edit in [
        &["rename", "Two/size", "bytes"][..],
        &["delete", "Two/size"],
    ] {
        fixture.scia(edit).refused(3, "ambiguous_symbol");
    }
}

#[test]
fn a_name_among_more_than_the_server_lists_is_still_found() {
    let fixture = Fixture::cold_with(|workspace| {
        let mut text = String::from("pub struct Late;\nimpl Late {\n    pub fn create() {}\n}\n");
        text.push_str(
            "pub struct Twice {\n    pub create: u8,\n}\nimpl Twice {\n    pub fn create(&self) {}\n}\n",
        );
        // The server stops at 128 names that hold the one asked for.
        for number in 0..200 {
            text.push_str(&format!("pub fn create_{number}() {{}}\n"));
            text.push_str(&format!("pub fn c_r_e_a_t_e_m_a_d_e_{number}() {{}}\n"));
        }
        text.push_str("macro_rules! made {\n    ($name:ident) => {\n        pub fn $name() {}\n    };\n}\nmade!(create_made);\n");
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
    });
    for path in ["Late/create", "UserService/create"] {
        let read = fixture.scia(&["read", path]).ok();
        assert_eq!(read["result"]["path"], format!("impl {path}"));
    }
    let refused = fixture.scia(&["read", "Twice/create"]);
    let error = refused.refused(3, "ambiguous_symbol");
    assert_eq!(error["data"]["candidates"].as_array().unwrap().len(), 2);
    let method = fixture.scia(&["read", "Twice/create", "--kind", "method"]);
    assert_eq!(method.ok()["result"]["path"], "impl Twice/create");
    // A macro may write it, which neither the cut list nor the text shows.
    let missing = |arguments: &[&str]| {
        let error = fixture.scia(arguments).refused(3, "symbol_not_found");
        error["message"].as_str().unwrap().contains("list was cut")
    };
    assert!(missing(&["read", "Nobody/create"]));
    assert!(missing(&["refs", "create_made"]));
    // Here nothing was cut.
    assert!(!missing(&["refs", "nothing_like_it"]));
    assert!(!missing(&[
        "read",
        "Nobody/create",
        "--file",
        "src/crlf.rs"
    ]));
}

/// The server lists what has the letters in this order, by the alphabet, and stops at 128.
#[test]
fn a_part_of_a_name_is_found_behind_all_that_only_looks_like_it() {
    let fixture = Fixture::cold_with(|workspace| {
        // The mark at the start of a file is no part of the first word.
        let mut text = String::from("\u{feff}pub fn login_first() {}\n");
        for number in 0..200 {
            text.push_str(&format!("pub fn a_l_o_g_i_n_{number}() {{}}\n"));
        }
        // The server lists `a_a_login`, and calls it a function.
        text.push_str(
            "pub struct A;\nimpl A {\n    pub fn a_a_login(&self) {}\n}\n\
             pub struct LoginForm {\n    pub login_name: u8,\n}\n\
             impl LoginForm {\n    pub fn do_login(&self) {}\n    pub fn login_new() {}\n}\n\
             pub enum Way {\n    ByLogin,\n}\npub fn r#login_raw() {}\n\
             macro_rules! made {\n    ($name:ident) => {\n        pub fn $name() {}\n    };\n}\nmade!(login_made);\n\
             mod inner {\n    pub fn kept() {}\n}\npub use inner::kept as login_kept;\n",
        );
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
        // Another checkout may stand in such a directory.
        std::fs::create_dir(workspace.join(".other")).unwrap();
        let other = "pub fn login_elsewhere() {}\n";
        std::fs::write(workspace.join(".other/lib.rs"), other).unwrap();
    });
    let found = |arguments: &[&str]| {
        let answer = fixture.scia(&[&["find"], arguments].concat()).ok();
        // Another may be written by a macro.
        assert_eq!(answer["result"]["page"]["total"], Value::Null);
        assert_eq!(answer["meta"]["truncationReason"], "server_limit");
        let items = answer["result"]["items"].as_array().unwrap().iter();
        let paths = items.map(|item| {
            assert_eq!(item["precision"], "definition", "{item}");
            item["path"].as_str().unwrap().to_owned()
        });
        paths.collect::<Vec<_>>()
    };
    let all = [
        "login_first",
        "LoginForm",
        "impl LoginForm/login_new",
        "r#login_raw",
        "impl A/a_a_login",
        "impl LoginForm/do_login",
        "Way/ByLogin",
    ];
    assert_eq!(found(&["login"]), all);
    assert_eq!(found(&["login", "--kind", "enum-member"]), all[6..]);
    // With a path the symbols of the file are listed, fields too.
    let of_type = ["LoginForm/login_name", all[2], all[5]];
    assert_eq!(found(&["LoginForm/login"]), of_type);
    assert!(found(&["login", "--scope", "tests"]).is_empty());
}

#[test]
fn a_part_of_a_method_is_found_when_many_files_have_the_name() {
    let fixture = Fixture::cold_with(|workspace| {
        for number in 0..30 {
            let mut text = format!("pub struct Late{number};\nimpl Late{number} {{\n");
            text.push_str("    pub fn login_now() {}\n    pub fn a_a_login(&self) {}\n}\n");
            if number == 29 {
                text.push_str("pub fn login_top() {}\n");
            }
            for other in 0..5 {
                text.push_str(&format!("pub fn a_l_o_g_i_n_{other}() {{}}\n"));
            }
            std::fs::write(workspace.join(format!("src/many_{number:02}.rs")), text).unwrap();
        }
        let modules = (0..30).map(|number| format!("pub mod many_{number:02};\n"));
        std::fs::write(workspace.join("src/crlf.rs"), "").unwrap();
        std::fs::write(workspace.join("src/lib.rs"), modules.collect::<String>()).unwrap();
    });
    let found = |arguments: &[&str]| {
        let found = fixture.scia(&[&["find"], arguments].concat()).ok();
        places(&found["result"]["items"])
    };
    let of_type = [
        "impl Late29/login_now src/many_29.rs:3",
        "impl Late29/a_a_login src/many_29.rs:4",
    ];
    assert_eq!(found(&["Late29/login"]), of_type);
    assert_eq!(found(&["/login"]), ["login_top src/many_29.rs:6"]);

    // The server calls the methods functions, and not all files are opened to tell.
    let of_kind = |kind| {
        let all = found(&["login", "--kind", kind, "--all"]);
        let methods = all.iter().filter(|place| place.contains("/a_a_login "));
        (methods.count(), all.len())
    };
    assert_eq!(of_kind("method"), (30, 30));
    assert_eq!(of_kind("function"), (0, 31));
}

/// Agents write a name as the language does.
#[test]
fn the_notation_of_a_language_names_the_same_symbol() {
    let fixture = Fixture::shared();
    for name in ["UserService::create", "UserService.create"] {
        for file in [&[][..], &["--file", "src/service.rs"]] {
            let read = fixture.scia(&[&["read", name], file].concat()).ok();
            assert_eq!(read["result"]["path"], "impl UserService/create", "{name}");
        }
        let found = fixture.scia(&["find", name]).ok();
        let expected = [BOTH_CREATE[0], "UserService/created src/service.rs:4"];
        assert_eq!(places(&found["result"]["items"]), expected, "{name}");
    }
    let refused = fixture.scia(&["read", "Nobody::create"]);
    refused.refused(3, "symbol_not_found");
}

/// A rename takes the only hit for the one that is meant, so none may be left out.
#[test]
fn a_second_definition_is_never_overlooked_when_the_server_cuts_its_list() {
    let fixture = Fixture::cold_with(|workspace| {
        let mut text = String::from("pub trait Make<T> {\n    fn create();\n}\npub struct Late;\n");
        text.push_str("impl Late {\n    pub fn create() {}\n}\n");
        text.push_str("pub struct Circle {\n    pub create: u8,\n}\n");
        for number in 0..200 {
            text.push_str(&format!("pub fn create_{number}() {{}}\n"));
        }
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
        let other = "impl Make<[u8; 32]> for Late {\n    fn create() {}\n}\npub struct Early;\nimpl Early {\n    pub fn create() {}\n}\n";
        std::fs::write(
            workspace.join("src/ignored.rs"),
            format!(
                "use crate::crlf::*;\npub enum Shape {{\n    Circle {{ create: u8 }},\n}}\n{other}"
            ),
        )
        .unwrap();
        std::fs::write(workspace.join(".gitignore"), "ignored.rs\n").unwrap();
    });
    for twice in ["Late/create", "Circle/create"] {
        let refused = fixture.scia(&["rename", twice, "made"]);
        let error = refused.refused(3, "ambiguous_symbol");
        let candidates = error["data"]["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 2, "{twice}");
    }

    // The file belongs to no crate: that no use is known means nothing.
    let unknown = fixture.scia(&["refs", "Early/create", "--count"]).ok();
    assert_eq!(unknown["result"]["total"], Value::Null);
    assert_eq!(unknown["meta"]["completeness"], "partial");
    assert_eq!(unknown["meta"]["warnings"][0]["code"], "definition_unknown");
}

/// In a path of the code stands the module, which is the file and in no name that the server gives.
#[test]
fn a_module_in_the_path_is_the_file_of_a_symbol() {
    let fixture = Fixture::start_with(|workspace| {
        let put = |file: &str, text: &str| {
            let file = workspace.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let library = "pub mod crlf;\npub mod service;\npub mod left;\npub mod right;\npub mod both { pub fn share() {} }\n";
        put("src/lib.rs", library);
        put("src/api.rs", "");
        put("tests/service.rs", "");
        put("src/crlf.rs", "");
        let made = "pub struct Made;\nimpl Made {\n    pub fn name(&self) {}\n    pub fn only(&self) {}\n}\n";
        put(
            "src/left.rs",
            &format!("pub mod deep;\npub fn share() {{}}\n{made}"),
        );
        let of_traits = "\
pub mod both;
use crate::left::Made;
pub fn share() {}
pub trait Named { fn name(&self); fn told(&self); }
pub trait Loud { fn told(&self); }
impl Named for Made { fn name(&self) {} fn told(&self) {} }
";
        put("src/right.rs", of_traits);
        let deep = "use super::Made;\npub fn share() {}\nimpl crate::right::Loud for Made { fn told(&self) {} }\n";
        put("src/left/deep.rs", deep);
        put("src/right/both.rs", "pub fn share() {}\n");
    });
    for (asked, file) in [
        ("left::share", "src/left.rs"),
        ("left/share", "src/left.rs"),
        ("crate::right::share", "src/right.rs"),
        ("rust_service::left::share()", "src/left.rs"),
        ("deep::share", "src/left/deep.rs"),
        ("left::deep::share", "src/left/deep.rs"),
        ("left::Made::only", "src/left.rs"),
        ("crate::left::Made", "src/left.rs"),
    ] {
        let read = fixture.scia(&["read", asked]).ok();
        assert_eq!(read["result"]["file"], file, "{asked}: {read}");
        let named = fixture.scia(&["read", asked, "--file", file]).ok();
        assert_eq!(named["result"], read["result"], "{asked}");
    }
    let refs = fixture.scia(&["refs", "left::share"]).ok();
    let by_file = fixture
        .scia(&["refs", "share", "--file", "src/left.rs"])
        .ok();
    assert_eq!(refs["result"], by_file["result"]);
    let found = fixture.scia(&["find", "left::sha"]).ok();
    let files: Vec<_> = found["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| &item["file"])
        .collect();
    assert_eq!(files, ["src/left.rs"], "{found}");

    for wrong in [
        "other::share",
        "right::Made",
        "crate::deep::share",
        "/left/share",
        "left::Made::share",
    ] {
        fixture
            .scia(&["read", wrong])
            .refused(3, "symbol_not_found");
    }
    let files = |refused: &Value| -> Vec<String> {
        let candidates = refused["data"]["candidates"].as_array().unwrap().iter();
        candidates
            .map(|one| one["file"].as_str().unwrap().to_owned())
            .collect()
    };
    // A module in a file, and one in its own.
    let both = fixture
        .scia(&["read", "both::share"])
        .refused(3, "ambiguous_symbol");
    assert_eq!(files(&both), ["src/lib.rs", "src/right/both.rs"]);
    // The type is one, and its traits are implemented in other modules.
    let twice = fixture
        .scia(&["read", "deep::Made::told"])
        .refused(3, "ambiguous_symbol");
    assert_eq!(files(&twice), ["src/left/deep.rs", "src/right.rs"]);
    let renamed = fixture
        .scia(&["rename", "left::Made::name", "made"])
        .refused(3, "ambiguous_symbol");
    assert_eq!(files(&renamed), ["src/left.rs", "src/right.rs"]);
    let own = fixture.scia(&["read", "left::Made::name"]).ok();
    assert_eq!(own["result"]["file"], "src/left.rs");
    assert_eq!(own["meta"]["warnings"][0]["code"], "namesakes_left_out");
}

/// A `pub use` may give the path another meaning. So an edit takes no symbol by its module while another has the name, and
/// who reads is told of the others.
#[test]
fn a_module_in_the_path_is_no_proof_where_others_have_the_name() {
    let fixture = Fixture::start_with(|workspace| {
        let put = |file: &str, text: &str| {
            let file = workspace.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let library = "\
pub mod crlf;
pub mod service;
pub mod shape;
pub mod parser;
pub mod other;
pub mod twice;
pub mod made;
pub mod flags;
mod cli;
pub use cli::run;
pub use shape::Shape;
";
        put("src/lib.rs", library);
        put("src/api.rs", "");
        put("src/crlf.rs", "");
        put("src/cli.rs", "pub fn run() {}\n");
        let program = "fn run() {}\nfn go() {}\nfn main() { rust_service::run(); run(); go(); }\n";
        put("src/main.rs", program);
        put("src/bin/tool.rs", "fn go() {}\nfn main() { go(); }\n");
        // The type's own method stands in another file than that of a trait.
        let shape = "mod ops;\npub struct Shape;\npub trait Named { fn name(&self); }\nimpl Named for Shape { fn name(&self) {} }\n";
        put("src/shape/mod.rs", shape);
        let ops = "use super::Shape;\nimpl Shape { pub fn name(&self) {} pub fn grow(&self) {} }\n";
        put("src/shape/ops.rs", ops);
        // One for each of two arguments.
        let made = "mod more;\npub struct Made<T>(T);\nimpl Made<u8> { pub fn get(&self) {} }\n";
        put("src/made.rs", made);
        let more = "impl super::Made<u16> { pub fn get(&self) {} }\n";
        put("src/made/more.rs", more);
        let twice =
            "pub struct Shape;\nimpl Shape { pub fn name(&self) {}\n pub fn turn(&self) {} }\n";
        put("src/twice.rs", twice);
        put("src/parser/mod.rs", "mod imp;\npub use imp::parse;\n");
        // A method is no namesake of a function.
        let imp = "pub fn parse() {}\npub struct Only;\nimpl Only { pub fn only() {} }\n";
        put("src/parser/imp.rs", imp);
        put("src/other.rs", "pub mod parser;\n");
        let other = "pub fn parse() {}\npub fn only() {}\npub fn limit() {}\n";
        put("src/other/parser.rs", other);
        let flags =
            "macro_rules! made { ($name:ident) => { pub fn $name() {} }; }\nmade!(limit);\n";
        put("src/flags.rs", flags);
        let test = "fn parse() {}\nfn helper() {}\n#[test]\nfn it() { parse(); helper(); }\n";
        put("tests/parser.rs", test);
        put("tests/service.rs", "");
    });
    let files = |refused: &Value| -> Vec<String> {
        let candidates = refused["data"]["candidates"].as_array().unwrap().iter();
        let files = candidates.map(|one| one["file"].as_str().unwrap().to_owned());
        let files: std::collections::BTreeSet<_> = files.collect();
        files.into_iter().collect()
    };
    let three = ["src/shape/mod.rs", "src/shape/ops.rs", "src/twice.rs"];
    let parsers = [
        "src/other/parser.rs",
        "src/parser/imp.rs",
        "tests/parser.rs",
    ];
    for (asked, candidates) in [
        ("shape::Shape::name", &three[..]),
        ("twice::Shape::name", &three),
        ("made::Made::get", &["src/made.rs", "src/made/more.rs"]),
        ("crate::go", &["src/bin/tool.rs", "src/main.rs"]),
        ("crate::run", &["src/cli.rs", "src/main.rs"]),
        ("cli::run", &["src/cli.rs", "src/main.rs"]),
        ("parser::parse", &parsers),
        // A macro has written the other.
        ("parser::limit", &["src/other/parser.rs"]),
    ] {
        let refused = fixture.scia(&["rename", asked, "renamed"]);
        let refused = refused.refused(3, "ambiguous_symbol");
        assert_eq!(files(&refused), candidates, "{asked}: {refused}");
    }
    for asked in ["parser::only", "twice::Shape::turn"] {
        let preview = fixture.scia(&["rename", asked, "renamed"]).ok();
        assert!(preview["result"]["previewId"].is_string(), "{preview}");
    }

    for (asked, file, others) in [
        (
            "twice::Shape::name",
            "src/twice.rs",
            &["src/shape/mod.rs", "src/shape/ops.rs"][..],
        ),
        ("cli::run", "src/cli.rs", &["src/main.rs"]),
        ("parser::limit", "src/other/parser.rs", &["src/flags.rs"]),
    ] {
        let read = fixture.scia(&["read", asked]).ok();
        assert_eq!(read["result"]["file"], file, "{asked}");
        let warning = &read["meta"]["warnings"][0];
        assert_eq!(warning["code"], "namesakes_left_out", "{asked}");
        for other in others {
            let message = warning["message"].as_str().unwrap();
            assert!(message.contains(other), "{asked}: {message}");
        }
    }
    for (asked, file) in [("cli::run", "src/cli.rs"), ("parse", "src/parser/imp.rs")] {
        let preview = fixture.scia(&["rename", asked, "renamed", "--file", file]);
        let preview = preview.ok();
        assert!(preview["result"]["previewId"].is_string(), "{preview}");
    }
    // Which of the impls is meant is not known: that of the trait stands in the module, and each argument has its own.
    // And the server lists `parse` and `run` for the modules that bring them.
    for asked in [
        "shape::Shape::name",
        "made::Made::get",
        "crate::go",
        "parser::parse",
        "crate::run",
    ] {
        fixture
            .scia(&["read", asked])
            .refused(3, "ambiguous_symbol");
    }

    for (asked, name, file) in [
        (
            "rust_service::Shape::grow",
            "Shape/grow",
            "src/shape/ops.rs",
        ),
        ("shape::Shape::grow", "Shape/grow", "src/shape/ops.rs"),
        ("rust_service::only", "only", "src/other/parser.rs"),
        ("parser::helper", "helper", "tests/parser.rs"),
    ] {
        let refused = fixture.scia(&["rename", asked, "renamed"]);
        let refused = refused.refused(3, "symbol_not_found");
        let message = refused["message"].as_str().unwrap();
        let place = format!("without the modules {name} is in {file}");
        assert!(message.contains(&place), "{asked}: {message}");
    }
}

/// The same, where the other is hidden behind a namesake in its own file, or is no plain item.
#[test]
fn others_of_the_name_are_seen_whatever_they_are() {
    let fixture = Fixture::start_with(|workspace| {
        let put = |file: &str, text: &str| {
            let file = workspace.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        let library = "pub mod crlf;\npub mod service;\npub mod parser;\npub mod other;\npub mod kinds;\npub mod consts;\npub mod both;\n";
        put("src/lib.rs", library);
        put("src/api.rs", "");
        put("src/crlf.rs", "");
        put("tests/service.rs", "");
        // The method is listed, and what the module brings is not.
        let parser = "mod imp;\npub use imp::turn;\npub struct P;\nimpl P { pub fn turn(&self) {} }\nunsafe extern \"C\" { pub fn shut(); }\n";
        put("src/parser/mod.rs", parser);
        put("src/parser/imp.rs", "pub fn turn() {}\n");
        put("src/other.rs", "pub mod parser;\npub mod ffi;\n");
        put("src/other/parser.rs", "pub fn turn() {}\n");
        put("src/other/ffi.rs", "pub fn shut() {}\n");
        let kinds = "pub enum Kind { Red }\npub trait Loud { fn told(&self) {} }\n";
        put("src/kinds.rs", kinds);
        let consts = "pub struct Kind;\n#[allow(non_upper_case_globals)]\nimpl Kind { pub const Red: u8 = 0; }\npub trait Loud { fn told(&self) {} }\n";
        put("src/consts.rs", consts);
        put(
            "src/both.rs",
            "pub fn share() {}\npub mod both { pub fn share() {} }\n",
        );
    });
    for asked in ["parser::turn", "ffi::shut", "kinds::Kind::Red"] {
        let refused = fixture.scia(&["rename", asked, "renamed"]);
        refused.refused(3, "ambiguous_symbol");
    }
    fixture
        .scia(&["read", "parser::turn"])
        .refused(3, "ambiguous_symbol");
    for (asked, other) in [
        ("ffi::shut", "src/parser/mod.rs"),
        ("kinds::Kind::Red", "src/consts.rs"),
        ("kinds::Loud::told", "src/consts.rs"),
    ] {
        let read = fixture.scia(&["read", asked]).ok();
        let warning = &read["meta"]["warnings"][0];
        assert_eq!(warning["code"], "namesakes_left_out", "{asked}");
        assert!(
            warning["message"].as_str().unwrap().contains(other),
            "{warning}"
        );
    }
    // With its file it is the one that stands so in the text, as ever.
    let inner = fixture
        .scia(&["read", "both/share", "--file", "src/both.rs"])
        .ok();
    assert_eq!(inner["result"]["startLine"], 2);
}

/// With so many of the name the text tells which files are read, and none that counts may be left out.
#[test]
fn a_module_is_found_among_many_files_with_the_name() {
    let fixture = Fixture::cold_with(|workspace| {
        let mut library = String::from(
            "pub mod wanted;\npub mod inside;\npub mod beside;\npub mod hinge;\npub mod hinges;\npub mod told;\npub mod crlf;\npub mod service;\n",
        );
        for number in 0..30 {
            library.push_str(&format!("pub mod m{number};\n"));
            let text =
                format!("pub struct Type{number};\nimpl Type{number} {{ pub fn open() {{}} }}\n");
            std::fs::write(workspace.join(format!("src/m{number}.rs")), text).unwrap();
        }
        std::fs::write(workspace.join("src/lib.rs"), library).unwrap();
        let wanted = "pub fn open() {}\npub struct Door;\nimpl Door { pub fn open() {} }\n";
        std::fs::write(workspace.join("src/wanted.rs"), wanted).unwrap();
        let told =
            "pub trait Open { fn open(); }\nimpl Open for crate::wanted::Door { fn open() {} }\n";
        std::fs::write(workspace.join("src/told.rs"), told).unwrap();
        let hinge = "impl crate::hinges::Hinge { pub fn open() {} }\n";
        std::fs::write(workspace.join("src/hinge.rs"), hinge).unwrap();
        let hinges = "pub struct Hinge;\npub trait Turn { fn open(); }\nmacro_rules! turn { ($name:ident) => { impl Turn for $name { fn open() {} } }; }\nturn!(Hinge);\n";
        std::fs::write(workspace.join("src/hinges.rs"), hinges).unwrap();
        let inside = "pub mod inner {\n    pub struct Lid;\n    impl Lid { pub fn open() {} }\n}\n";
        std::fs::write(workspace.join("src/inside.rs"), inside).unwrap();
        let beside = "use crate::told::Open;\nuse crate::inside::*;\nimpl Open for inner::Lid { fn open() {} }\n";
        std::fs::write(
            workspace.join("src/beside.rs"),
            beside.replace("inner::Lid", "crate::inside::Lid"),
        )
        .unwrap();
    });
    // The impl of the trait for it is in a file that names no `inner`.
    let lid = ["rename", "inside::inner::Lid::open", "shut"];
    let error = fixture.scia(&lid).refused(3, "ambiguous_symbol");
    assert_eq!(
        error["data"]["candidates"].as_array().unwrap().len(),
        2,
        "{error}"
    );
    // Only the text that calls the macro tells of the other, and the server.
    let by_macro = ["rename", "hinge::Hinge::open", "shut"];
    let error = fixture.scia(&by_macro).refused(3, "ambiguous_symbol");
    assert_eq!(error["data"]["reason"], "incomplete_search", "{error}");
    // One of many types in a module `inner`: what it stands in leaves the others out.
    let deep = fixture.scia(&["read", "inner::Lid::open"]).ok();
    assert_eq!(deep["result"]["file"], "src/inside.rs");
    let read = fixture.scia(&["read", "wanted::open"]).ok();
    assert_eq!(read["result"]["file"], "src/wanted.rs");
    let twice = ["rename", "crate::wanted::Door::open", "shut"];
    let error = fixture.scia(&twice).refused(3, "ambiguous_symbol");
    assert_eq!(
        error["data"]["candidates"].as_array().unwrap().len(),
        2,
        "{error}"
    );
}

/// Sources that were downloaded into the project are searched, and stand behind the project's own.
#[test]
fn lines_of_files_that_git_leaves_out_come_last() {
    let fixture = Fixture::cold_with(|workspace| {
        let calls = "    service.create(\"x\");\n".repeat(12);
        let text = format!("fn loose(service: &UserService) {{\n{calls}}}\n");
        for file in ["downloaded/a.rs", "a_clone/a.rs", "src/loose.rs"] {
            let file = workspace.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, &text).unwrap();
        }
        std::fs::write(workspace.join(".gitignore"), "/target\n/downloaded\n").unwrap();
        let clone = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(workspace.join("a_clone"))
            .status();
        assert!(clone.unwrap().success());
    });
    let told = |more: &[&str]| -> Vec<String> {
        let refs = [&["refs", "UserService/create"], more].concat();
        let refs = fixture.scia(&refs).ok();
        let mut warnings = refs["meta"]["warnings"].as_array().unwrap().iter();
        let told = warnings.find(|one| one["code"] == "unresolved_uses");
        let told = told.unwrap_or_else(|| panic!("{refs}"))["message"].as_str();
        told.unwrap().lines().map(str::to_owned).collect()
    };
    let first = told(&[]);
    assert!(first[0].starts_with("36 lines hold"), "{first:?}");
    let own = first[1..]
        .iter()
        .take_while(|line| line.starts_with("src/loose.rs:"));
    assert_eq!(own.count(), 12, "{first:?}");
    let more = "and 16 more, 16 of them in files that git leaves out: ";
    assert!(first[21].starts_with(more), "{first:?}");
    let all = told(&["--all"]);
    assert_eq!(all.len(), 37);
    let last = "24 of them, the last, in files that git leaves out; look at each:";
    assert!(all[0].ends_with(last), "{all:?}");
    let mut repl = Repl::new(&fixture);
    let code = "r = s.refs('UserService/create')\n[{u.file for u in l} for l in (r.unresolved, r.foreign)] + [len(r.foreign)]";
    let split = repl.answer("a", code);
    assert!(split.contains("\n[{'src/loose.rs'}, {"), "{split}");
    assert!(split.ends_with(", 24]"), "{split}");
    let several = "r = s.refs(['UserService/create', 'OrderService/create'])\n\
               ([(len(one.unresolved), len(one.foreign)) for one in r], len(r.unresolved))";
    let each = repl.answer("a", several);
    assert!(each.contains("([(12, 0), (12, 0)], 12)"), "{each}");
    assert!(
        each.contains(" unresolved_uses: 36 lines") && each.contains("and 24 more"),
        "{each}"
    );
    repl.end();

    // They would hide what an answer in numbers says, and stay behind when their directory is named.
    let numbers = told(&["--all", "--count"]);
    assert_eq!(numbers.len(), 14, "{numbers:?}");
    assert!(!numbers[1..13].iter().any(|line| line.contains("a.rs")));
    let more =
        "and 24 more, 24 of them in files that git leaves out: `refs --all` for this symbol alone";
    assert!(numbers[13].starts_with(more), "{numbers:?}");
    let inside = told(&["--all", "--count", "--in", "downloaded"]);
    let shown = inside.iter().filter(|line| line.starts_with("downloaded/"));
    assert_eq!(shown.count(), 12, "{inside:?}");
    let outside = "and 24 outside of the path, 12 of them in files that git leaves out: `refs --all` for this symbol alone, without `--in` and `--count`";
    assert!(inside[13].starts_with(outside), "{inside:?}");

    let both = fixture.scia(&["refs", "UserService/create|UserService/created", "--all"]);
    let both = both.ok();
    let create = &both["result"]["symbols"][0]["meta"]["warnings"][0]["message"];
    let lines: Vec<&str> = create.as_str().unwrap().lines().collect();
    assert_eq!(lines, numbers, "{both}");

    std::fs::remove_file(fixture.workspace().join("src/loose.rs")).unwrap();
    let foreign = told(&["--count"]);
    let [only] = foreign.as_slice() else {
        panic!("{foreign:?}")
    };
    assert!(only.starts_with("24 lines hold"), "{only}");
    let all = "all of them in files that git leaves out: `refs --all` for this symbol alone";
    assert!(only.contains(all), "{only}");
}

/// The server knows nothing of code behind an inactive `cfg`, in a macro's body, in an example of the documentation and
/// in a file of no crate: it leaves these uses out and does not say so.
#[test]
fn uses_that_the_server_does_not_know_are_named() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "\
//! ```
//! service.create(\"example\");
//! ```
use crate::service::UserService;
#[cfg(any())]
fn off<'a, T>(service: &'a UserService, _: T) -> Result<(), T> {
    service.create(\"off\");
    Ok(())
}
macro_rules! made {
    ($service:expr) => {
        $service.create(\"macro\")
    };
}
pub(crate) use made;
pub struct Other;
impl Other {
    pub fn create(&self) {}
    pub fn twice(&self) {
        self.create();
    }
}
use crate::near::Near;
type Far = Near;
#[cfg(any())]
const FAR: fn() = Far::create;
fn broken(service: &UserService) {
    service.create(\"known\");
    crate::nowhere::get().create(\"broken\");
}
struct Pipe;
impl Pipe {
    #[cfg(not(target_os = \"none\"))]
    fn open(&self) {}
    #[cfg(target_os = \"none\")]
    fn open(&self) {}
}
macro_rules! count { () => { 0 }; ($h:tt $($t:tt)*) => { 1 + count!($($t)*) }; }
fn counted() -> usize { count!(a b) }
";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
        let near = "pub use crate::service::UserService as Near;\n";
        std::fs::write(workspace.join("src/near.rs"), near).unwrap();
        let loose = "fn loose(service: &UserService) { service.create(\"loose\"); }\n";
        std::fs::write(workspace.join("src/loose.rs"), loose).unwrap();
    });
    let expected = [
        "src/crlf.rs:2  //! service.create(\"example\");",
        "src/crlf.rs:7  service.create(\"off\");",
        "src/crlf.rs:12  $service.create(\"macro\")",
        "src/crlf.rs:26  const FAR: fn() = Far::create;",
        "src/crlf.rs:29  crate::nowhere::get().create(\"broken\");",
        "src/loose.rs:1  fn loose(service: &UserService) { service.create(\"loose\"); }",
    ];
    for command in [
        &["refs", "UserService/create"][..],
        &["calls", "UserService/create"],
        &[
            "rename",
            "UserService/create",
            "enrol",
            "--mentions-checked",
        ],
    ] {
        let answer = fixture.scia(command).ok();
        let warnings = answer["meta"]["warnings"].as_array().unwrap();
        let told = warnings.iter().find(|one| one["code"] == "unresolved_uses");
        let told = told.unwrap()["message"].as_str().unwrap();
        let mut lines: Vec<&str> = told.lines().skip(1).collect();
        lines.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(lines, expected, "{command:?}");
    }
    let renamed = fixture
        .scia(&["rename", "UserService/create", "enrol"])
        .ok();
    let mut lines = left_as_they_are(&renamed);
    lines.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(lines, expected);

    // The same method for another platform.
    let pipe = ["refs", "--file", "src/crlf.rs", "--position", "34:8"];
    let pipe = fixture.scia(&pipe).ok();
    let told = pipe["meta"]["warnings"][0]["message"].as_str().unwrap();
    assert!(
        told.ends_with("src/crlf.rs:36  fn open(&self) {}"),
        "{told}"
    );

    // The declaration of a module is no use, although the server names its file as the definition.
    let module = ["refs", "--file", "src/crlf.rs", "--position", "4:12"];
    let module = fixture.scia(&module).ok();
    let warnings = module["meta"]["warnings"].to_string();
    assert!(!warnings.contains("mod service"), "{warnings}");

    // In its own definition.
    let count = ["rename", "count", "cnt", "--file", "src/crlf.rs"];
    left_as_they_are(&fixture.scia(&count).ok());

    // Whatever it knows is no doubt.
    let known = fixture.scia(&["refs", "Repository/load"]).ok();
    assert_eq!(known["meta"]["warnings"], json!([]));
}

/// The lines that a rename says it leaves, each as `FILE:LINE  TEXT`. Its preview then asks at the apply.
fn left_as_they_are(renamed: &Value) -> Vec<String> {
    assert!(id(renamed).ends_with("-unchecked"), "{renamed}");
    let warnings = renamed["meta"]["warnings"].as_array().unwrap();
    let told = warnings.iter().find(|one| one["code"] == "still_mentioned");
    let told = told.unwrap()["message"].as_str().unwrap();
    told.lines().skip(1).map(str::to_owned).collect()
}

/// `self.size()` in a method that takes `&self` reaches the trait's method, and looks like a forgotten use of the other.
#[test]
fn calls_of_a_namesake_from_a_trait_are_named() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "\
pub struct Two;
pub trait Sized2 {
    fn size(&self) -> u8;
    fn twice(&self) -> u8;
}
impl Two {
    pub fn size(self) -> u8 {
        2
    }
}
impl Sized2 for Two {
    fn size(&self) -> u8 {
        1
    }
    fn twice(&self) -> u8 {
        self.size() + 1
    }
}
pub fn own(two: Two) -> u8 {
    two.size()
}
pub fn another(wide: &str) -> usize {
    wide.bytes().size()
}
";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
    });
    let refs = fixture.scia(&["refs", "Two/size"]).ok();
    assert_eq!(spots(&refs["result"]["items"]), ["src/crlf.rs:20:9"]);
    let elsewhere = &refs["result"]["elsewhere"];
    // The definitions in the trait and in its implementation, and the call of the latter; an iterator has no `size`.
    assert_eq!(elsewhere["total"], 3);
    assert_eq!(elsewhere["unknown"], 1);
    let namesake = json!({
        "file": "src/crlf.rs",
        "line": 16,
        "path": "impl Sized2 for Two/size",
        "text": "self.size() + 1",
    });
    assert_eq!(elsewhere["namesakes"], json!([namesake]));

    // Only how many there are, and in which files.
    let counted = fixture.scia(&["inspect", "Two/size", "--count"]).ok();
    let refs = &counted["result"]["refs"];
    assert_eq!(refs["files"], json!([{"file": "src/crlf.rs", "count": 1}]));
    assert_eq!(refs["elsewhere"], *elsewhere);

    // A call through the trait may reach these, and the server names only the trait's method.
    for of_trait in ["Sized2/twice", "Two/twice"] {
        let refs = fixture.scia(&["refs", of_trait]).ok();
        assert_eq!(refs["result"]["elsewhere"], Value::Null, "{of_trait}");
    }

    // The file of a use is no place to find the definition in.
    let wrong = ["refs", "UserService/create", "--file", "src/crlf.rs"];
    let error = fixture.scia(&wrong).refused(3, "symbol_not_found");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.ends_with("it is defined in src/service.rs"),
        "{message}"
    );
}

/// The server knows the name in the second crate, and still lists the uses of the first alone.
#[test]
fn uses_that_the_server_leaves_out_are_named() {
    let fixture = Fixture::cold_with(|workspace| {
        std::fs::create_dir(workspace.join("tests/common")).unwrap();
        std::fs::write(
            workspace.join("tests/common/mod.rs"),
            "pub fn helper() {}\n",
        )
        .unwrap();
        for file in ["one", "two"] {
            let text = "mod common;\n#[test]\nfn t() {\n    common::helper();\n}\n";
            std::fs::write(workspace.join(format!("tests/{file}.rs")), text).unwrap();
        }
    });
    let refs = ["refs", "helper", "--file", "tests/common/mod.rs"];
    let answer = fixture.scia(&refs).ok();
    let listed = answer["result"]["items"].as_array().unwrap();
    let mut lines: Vec<String> = spots(&json!(listed));
    let warnings = answer["meta"]["warnings"].as_array().unwrap();
    let told = warnings.iter().find(|one| one["code"] == "unresolved_uses");
    let told = told.unwrap()["message"].as_str().unwrap();
    lines.extend(told.lines().skip(1).map(str::to_owned));
    assert_eq!(lines.len(), 2, "{lines:?}");
    for file in ["tests/one.rs:4", "tests/two.rs:4"] {
        assert!(lines.iter().any(|line| line.starts_with(file)), "{lines:?}");
    }
    let rename = ["rename", "helper", "aid", "--file", "tests/common/mod.rs"];
    left_as_they_are(&fixture.scia(&rename).ok());
}

/// The preview is there at once, and is not written before the caller says that it has looked at the lines.
#[test]
fn a_rename_that_leaves_lines_is_confirmed_at_the_apply() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "pub fn count() -> u8 {\n    1\n}\nmacro_rules! twice {\n    () => { count() * 2 };\n}\n";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
    });
    let read = || std::fs::read_to_string(fixture.workspace().join("src/crlf.rs")).unwrap();
    let before = read();
    let rename = ["rename", "count", "number", "--file", "src/crlf.rs"];
    let preview = fixture.scia(&rename).ok();
    assert_eq!(
        left_as_they_are(&preview),
        ["src/crlf.rs:5  () => { count() * 2 };"]
    );

    let compact = fixture.scia(&[&rename[..], &["--format", "compact"]].concat());
    let last = compact
        .stdout()
        .trim_end()
        .lines()
        .last()
        .unwrap()
        .to_owned();
    let (_, command) = last.split_once("write it with: scia ").unwrap();
    let unused = command.split(' ').nth(1).unwrap();
    assert_eq!(command, format!("apply {unused} --mentions-checked"));
    assert!(unused.ends_with("-unchecked"));
    fixture.scia(&["preview", "discard", unused]).ok();

    // Whoever comes back to the preview is asked too.
    let shown = fixture.scia(&["preview", "show", id(&preview)]).ok();
    assert_eq!(id(&shown), id(&preview));

    let error = fixture.scia(&["apply", id(&preview)]);
    let error = error.refused(5, "still_mentioned");
    let command = format!("scia apply {} --mentions-checked", id(&preview));
    assert!(error["message"].as_str().unwrap().contains(&command));
    assert_eq!(read(), before);

    let applied = ["apply", id(&preview), "--mentions-checked"];
    fixture.scia(&applied).ok();
    let after = before.replacen("count", "number", 1);
    assert_eq!(read(), after);
    // The ID that the caller holds finds the receipt.
    fixture.scia(&["receipt", "show", id(&preview)]).ok();
    // "Nothing was written" would be wrong now, and of an ID that nobody knows.
    let again = fixture.scia(&["apply", id(&preview)]).ok();
    assert_eq!(again["result"]["outcome"], "already_applied");
    let unknown = format!("prv_{}-unchecked", "0".repeat(32));
    let unknown = fixture.scia(&["apply", &unknown]);
    assert!(
        !unknown.stdout().contains("still_mentioned"),
        "{}",
        unknown.stdout()
    );

    // Who has looked before is not asked again.
    let back = ["rename", "number", "count", "--file", "src/crlf.rs"];
    let sure = fixture
        .scia(&[&back[..], &["--mentions-checked"]].concat())
        .ok();
    fixture.scia(&["apply", id(&sure)]).ok();
    assert_eq!(read(), before);
}

/// It is no use and holds nothing up, but whoever is not told leaves a comment that speaks of what is no longer there.
#[test]
fn a_rename_names_the_text_that_keeps_the_old_name() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "\
/// Counts, see [`count`].
///
/// ```
/// rust_service::crlf::count();
/// ```
pub fn count() -> u8 {
    1
}
/// No other counts.
pub fn told() -> &'static str {
    count();
    \"é count\"
}
pub struct Shop;
impl Shop {
    pub fn sell(&self) {} // to sell
}
";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
        let guide = "It can count.\nRecount.\n\nPeople sell.\nCall `Shop::sell`.\n";
        std::fs::write(workspace.join("GUIDE.md"), guide).unwrap();
        std::fs::write(workspace.join("image.bin"), b"\0 count sell").unwrap();
    });
    let in_text = |renamed: &Value| -> Vec<String> {
        let warnings = renamed["meta"]["warnings"].as_array().unwrap();
        let told = warnings
            .iter()
            .find(|one| one["code"] == "old_name_in_text");
        let told = told.unwrap()["message"].as_str().unwrap().lines().skip(1);
        told.map(str::to_owned).collect()
    };
    let count = ["rename", "count", "number", "--file", "src/crlf.rs"];
    let renamed = fixture.scia(&count).ok();
    // The example is a use, which has to be looked at.
    let example = "src/crlf.rs:4  /// rust_service::crlf::count();";
    assert_eq!(left_as_they_are(&renamed), [example]);
    let expected = [
        "src/crlf.rs:1  /// Counts, see [`count`].",
        "src/crlf.rs:12  \"é count\"",
        "GUIDE.md:1  It can count.",
    ];
    assert_eq!(in_text(&renamed), expected);
    let checked = [&count[..], &["--mentions-checked"]].concat();
    assert_eq!(in_text(&fixture.scia(&checked).ok()), expected);

    // What names the type too comes first, and the preview is written without a question.
    let renamed = fixture.scia(&["rename", "Shop/sell", "trade"]).ok();
    let expected = [
        "GUIDE.md:5  Call `Shop::sell`.",
        "src/crlf.rs:16  pub fn sell(&self) {} // to sell",
        "GUIDE.md:4  People sell.",
    ];
    assert_eq!(in_text(&renamed), expected);
    fixture.apply(&renamed);
    assert!(fixture.text("GUIDE.md").contains("Shop::sell"));
}

/// What was not searched may hold a use, so the list proves less, and a rename would guess.
#[cfg(unix)]
#[test]
fn sources_that_cannot_be_searched_are_no_proof() {
    let fixture = Fixture::cold_with(|workspace| {
        std::os::unix::fs::symlink("circle.rs", workspace.join("src/circle.rs")).unwrap();
    });
    let refs = fixture.scia(&["refs", "UserService/create"]).ok();
    let warning = &refs["meta"]["warnings"][0];
    assert_eq!(warning["code"], "uses_not_searched");
    assert_eq!(refs["result"]["elsewhere"], Value::Null);
    assert!(warning["message"].as_str().unwrap().contains("circle.rs"));
    let rename = ["rename", "UserService/create", "enrol"];
    let error = fixture.scia(&rename).refused(4, "incomplete_references");
    assert!(error["message"].as_str().unwrap().contains("circle.rs"));
    fixture
        .scia(&[&rename[..], &["--mentions-checked"]].concat())
        .ok();
}

#[test]
fn two_definitions_that_only_a_locator_tells_apart_can_both_be_named() {
    let fixture = Fixture::cold_with(|workspace| {
        let twins = "#[cfg(unix)]\npub fn twin() {}\n#[cfg(not(unix))]\npub fn twin() {}\n";
        std::fs::write(workspace.join("src/crlf.rs"), twins).unwrap();
    });
    let error = fixture
        .scia(&["read", "/twin"])
        .refused(3, "ambiguous_symbol");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("--locator"), "{message}");
    let command = message
        .split('`')
        .find(|part| part.starts_with("scia find"));
    let words = command.unwrap().split(' ').skip(1);
    let words: Vec<&str> = words.map(|word| word.trim_matches('\'')).collect();
    let found = fixture.scia(&words).ok()["result"].take();
    let sources: Vec<Value> = found["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|twin| {
            let locator = twin["locator"].to_string();
            fixture.scia(&["read", "--locator", &locator]).ok()["result"]["source"].take()
        })
        .collect();
    let expected =
        ["#[cfg(unix)]", "#[cfg(not(unix))]"].map(|cfg| format!("{cfg}\npub fn twin() {{}}"));
    assert_eq!(sources, expected);

    let error = fixture
        .scia(&["read", "create"])
        .refused(3, "ambiguous_symbol");
    let message = error["message"].as_str().unwrap();
    assert!(!message.contains("--locator"), "{message}");
}

#[test]
fn a_type_name_reads_the_struct_alone() {
    let fixture = Fixture::shared();
    let result = fixture.scia(&["read", "UserService"]).ok()["result"].take();
    assert_eq!(result["kind"], "struct");
    assert!(
        result["source"]
            .as_str()
            .unwrap()
            .ends_with("created: u32,\n}")
    );
}

#[test]
fn outline_lists_paths_and_depths_in_source_order() {
    let fixture = Fixture::shared();
    let outline = |arguments: &[&str]| -> Vec<(String, u64)> {
        let all = [&["outline", "src/service.rs"], arguments].concat();
        let answer = fixture.scia(&all).ok();
        assert_eq!(answer["meta"]["completeness"], "complete");
        let items = answer["result"]["items"].as_array().unwrap();
        items
            .iter()
            .map(|item| {
                (
                    item["path"].as_str().unwrap().to_owned(),
                    item["depth"].as_u64().unwrap(),
                )
            })
            .collect()
    };
    let all = outline(&[]);
    let expected = [
        ("UserService", 1),
        ("UserService/created", 2),
        ("impl UserService", 1),
        ("impl UserService/create", 2),
    ];
    assert_eq!(
        all[..4],
        expected.map(|(path, depth)| (path.to_owned(), depth))
    );
    let top: Vec<_> = all.into_iter().filter(|(_, depth)| *depth == 1).collect();
    assert_eq!(top.len(), 9);
    assert_eq!(outline(&["--depth", "1"]), top);
}

#[test]
fn read_gives_the_exact_bytes() {
    let fixture = Fixture::shared();
    let read = |selector: &str| fixture.scia(&["read", selector]).ok()["result"].take();

    let text = fixture_text("src/service.rs");
    let start = text.find("pub fn create(&mut self, name").unwrap();
    let end = start + text[start..].find("\n    }\n").unwrap() + "\n    }".len();
    let unicode = read("UserService/create");
    assert_eq!(unicode["source"], text[start..end]);
    assert_eq!(
        (&unicode["startLine"], &unicode["endLine"]),
        (&json!(8), &json!(11))
    );
    assert_eq!(unicode["locator"]["startByte"], start);
    assert_eq!(unicode["locator"]["endByte"], end);

    // The whole file is one function, and its last line has no line end.
    let crlf = fixture_text("src/crlf.rs");
    assert_eq!(crlf.matches("\r\n").count(), 3);
    assert_eq!(read("windows_line")["source"], crlf);
}

#[test]
fn a_locator_is_stale_after_an_edit() {
    let fixture = Fixture::shared();
    let found = fixture
        .scia(&["find", "before", "--file", "edited.rs"])
        .ok();
    let locator = found["result"]["items"][0]["locator"].to_string();
    let read = || fixture.scia(&["read", "--locator", &locator]);
    assert_eq!(read().ok()["result"]["source"], "fn before() {}");

    // The function itself keeps its bytes and its place.
    let edited = fixture.workspace().join("edited.rs");
    std::fs::write(edited, "fn before() {}\nfn after() {}\n").unwrap();
    read().refused(5, "stale_locator");

    let mut elsewhere: Value = serde_json::from_str(&locator).unwrap();
    elsewhere["workspace"] = json!("/elsewhere");
    fixture
        .scia(&["read", "--locator", &elsewhere.to_string()])
        .refused(5, "workspace_mismatch");
}

#[test]
fn files_outside_the_workspace_are_refused() {
    let fixture = Fixture::shared();
    let outside = fixture.path("outside.rs");
    let mut files = vec!["../outside.rs", outside.to_str().unwrap()];
    if cfg!(unix) {
        files.push("link.rs");
    }
    for file in files {
        fixture
            .scia(&["outline", file])
            .refused(5, "outside_workspace");
        fixture
            .scia(&["read", "outside", "--file", file])
            .refused(5, "outside_workspace");
    }
    fixture
        .scia(&["outline", "src/missing.rs"])
        .refused(2, "file_not_found");
}

#[test]
fn a_file_is_relative_to_the_current_directory_inside_the_workspace_only() {
    let fixture = Fixture::shared();
    let workspace = fixture.workspace();
    let inside = fixture.scia_in(&workspace.join("src"), &["outline", "api.rs"]);
    assert_eq!(inside.ok()["result"]["file"], "src/api.rs");
    let root = workspace.to_str().unwrap();
    let elsewhere = fixture.scia_in(
        &fixture.path("state"),
        &["outline", "src/api.rs", "--workspace", root],
    );
    assert_eq!(elsewhere.ok()["result"]["file"], "src/api.rs");
}

#[test]
fn a_file_is_taken_from_the_root_too_and_refused_when_it_fits_two() {
    let fixture = Fixture::cold_with(|workspace| {
        std::fs::create_dir_all(workspace.join("src/tests")).unwrap();
        std::fs::write(workspace.join("src/tests/service.rs"), "fn here() {}\n").unwrap();
    });
    let inside = fixture.workspace().join("src");
    let outline = |file: &str| fixture.scia_in(&inside, &["outline", file]);
    // As the answers name it.
    assert_eq!(outline("src/api.rs").ok()["result"]["file"], "src/api.rs");
    let refused = outline("tests/service.rs").refused(2, "ambiguous_file");
    let message = refused["message"].as_str().unwrap();

    let here = outline("./tests/service.rs").ok();
    assert_eq!(here["result"]["file"], "src/tests/service.rs");
    let root = canonical(&fixture.workspace()).unwrap();
    let absolute = root.join("tests/service.rs");
    let absolute = absolute.to_str().unwrap();
    assert!(message.contains(absolute) && message.contains("./tests/service.rs"));
    assert_eq!(outline(absolute).ok()["result"]["file"], "tests/service.rs");
    outline("missing.rs").refused(2, "file_not_found");

    for scope in [".", "src"] {
        let found = fixture.scia_in(&inside, &["find", "create", "--scope", scope]);
        assert_eq!(found.ok()["result"]["items"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn a_small_budget_gives_a_valid_answer_marked_as_cut() {
    let fixture = Fixture::shared();
    let ran = fixture.scia(&["outline", "src/service.rs", "--max-output-bytes", "1024"]);
    assert!(ran.stdout().len() <= 1024);
    let answer = ran.ok();
    assert_eq!(answer["meta"]["truncated"], true);
    assert_eq!(answer["meta"]["truncationReason"], "max_output_bytes");
    let kept = answer["result"]["items"].as_array().unwrap().len();
    assert!((1..16).contains(&kept));
}

#[test]
fn compact_answers_are_lines_with_relative_paths() {
    let fixture = Fixture::shared();
    let found = fixture.scia(&["find", "create", "--format", "compact"]);
    assert_eq!(
        found.stdout(),
        "impl UserService/create  method  src/service.rs:8-11\n\
         impl OrderService/create  method  src/service.rs:20-23\n"
    );
    let none = fixture.scia(&["find", "no_such_name", "--format", "compact"]);
    assert_eq!(
        (none.exit(), none.stdout().lines().next()),
        (0, Some("! no symbols"))
    );
    let refused = fixture.scia(&["read", "create", "--format", "compact"]);
    let lines: Vec<&str> = refused.stdout().lines().collect();
    assert_eq!((refused.exit(), lines.len()), (3, 3));
    assert!(lines[0].starts_with("error ambiguous_symbol: "));
    assert_eq!(
        lines[1],
        "impl UserService/create  method  src/service.rs:8"
    );
}

#[test]
fn version_needs_no_workspace_and_backend_takes_only_its_groups() {
    let fixture = Fixture::shared();
    let outside = fixture.path("state");
    let version = fixture.scia_in(&outside, &["version"]).ok();
    assert_eq!(version["result"]["scia"], env!("CARGO_PKG_VERSION"));
    let short = fixture.scia_in(&outside, &["--version"]);
    assert_eq!(
        short.stdout(),
        format!("scia {}\n", env!("CARGO_PKG_VERSION"))
    );
    let commit = version["result"]["backend"]["commit"].as_str().unwrap();
    assert_eq!(commit.len(), 40);
    assert!(include_str!("../Cargo.toml").contains(&format!("rev = \"{commit}\"")));
    fixture
        .scia_in(&outside, &["find", "create"])
        .refused(2, "workspace_not_found");
    fixture
        .scia(&["backend", "apply"])
        .refused(2, "invalid_arguments");
}

/// `file:line:column` of each item.
fn spots(items: &Value) -> Vec<String> {
    let spot = |item: &Value| {
        let file = item["file"].as_str().unwrap();
        format!("{file}:{}:{}", item["line"], item["column"])
    };
    items.as_array().unwrap().iter().map(spot).collect()
}

/// One-based line and character column of the only `needle`, with the column of `name` in it.
fn position(text: &str, needle: &str, name: &str) -> String {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(needle));
    let (line, content) = lines.next().unwrap();
    assert!(lines.next().is_none(), "{needle} is not unique");
    let at = content.find(needle).unwrap() + needle.find(name).unwrap();
    format!("{}:{}", line + 1, content[..at].chars().count() + 1)
}

fn uses_of_create() -> [String; 3] {
    let tests = fixture_text("tests/service.rs");
    [
        format!(
            "src/api.rs:{}",
            position(&fixture_text("src/api.rs"), "service.create(", "create")
        ),
        format!(
            "tests/service.rs:{}",
            position(&tests, "users.create(\"Анна\")", "create")
        ),
        format!(
            "tests/service.rs:{}",
            position(&tests, "users.create(\"Eve\")", "create")
        ),
    ]
}

#[test]
fn refs_give_the_exact_places_of_one_symbol_only() {
    let fixture = Fixture::shared();
    let answer = fixture.scia(&["refs", "UserService/create"]).ok();
    let result = &answer["result"];
    assert_eq!(spots(&result["items"]), uses_of_create());
    // The emoji before the call is one column, not two or four.
    assert_eq!(uses_of_create()[2], "tests/service.rs:22:42");
    assert_eq!(result["total"], 3);
    assert_eq!(result["items"][2]["endLine"], 22);
    assert_eq!(result["items"][2]["endColumn"], 48);
    assert_eq!(answer["meta"]["completeness"], "unknown");

    let declared = fixture
        .scia(&["refs", "UserService/create", "--include-declaration"])
        .ok();
    assert_eq!(
        spots(&declared["result"]["items"])[1],
        "src/service.rs:8:12"
    );
    assert_eq!(declared["result"]["total"], 4);
}

#[test]
fn refs_can_be_counted_by_file() {
    let fixture = Fixture::shared();
    let count = ["refs", "UserService/create", "--count"];
    let answer = fixture.scia(&count).ok();
    assert_eq!(
        answer["result"],
        json!({"total": 3, "files": [
            {"file": "src/api.rs", "count": 1},
            {"file": "tests/service.rs", "count": 2},
        ], "elsewhere": {"total": 2, "unknown": 0, "namesakes": []}})
    );
    assert_eq!(answer["meta"]["truncated"], false);
    // Agents give both, and a count needs no limit.
    let limited = [&count[..], &["--limit", "1"]].concat();
    assert_eq!(fixture.scia(&limited).ok()["result"], answer["result"]);
    let grouped = [&count[..], &["--group-by", "symbol"]].concat();
    assert_eq!(fixture.scia(&grouped).ok()["result"], answer["result"]);
    let inspect = ["inspect", "UserService/create", "--count"];
    let counted = fixture.scia(&inspect).ok();
    assert_eq!(counted["result"]["refs"]["total"], 3);
    assert!(counted["result"]["refs"].get("items").is_none());
    for more in [
        &["--group-by", "symbol"][..],
        &["--group-by", "symbol", "--refs", "5"],
        &["--refs", "0"],
    ] {
        let asked = [&inspect[..], more].concat();
        assert_eq!(
            fixture.scia(&asked).ok()["result"],
            counted["result"],
            "{more:?}"
        );
    }
}

#[test]
fn inspect_with_no_uses_wanted_is_inspect_without_them() {
    let fixture = Fixture::shared();
    let bare = ["inspect", "UserService/create", "--source"];
    let answer = fixture.scia(&bare).ok();
    assert!(answer["result"].get("refs").is_none(), "{answer}");
    for more in [
        &["--refs", "0"][..],
        &["--refs", "0", "--group-by", "symbol"],
    ] {
        let asked = [&bare[..], more].concat();
        assert_eq!(
            fixture.scia(&asked).ok()["result"],
            answer["result"],
            "{more:?}"
        );
    }
    // Nor is the server asked more than for the definition alone, which one file answers.
    let calls = |more: &[&str]| {
        let asked = [&bare[..], &["--file", SERVICE, "--timings"], more].concat();
        fixture.scia(&asked).ok()["meta"]["timings"]["backendCalls"].clone()
    };
    assert_eq!(calls(&["--refs", "0"]), calls(&[]));
    // What is no wish for uses at all is refused as before.
    let alone = [&bare[..], &["--group-by", "symbol"]].concat();
    fixture.scia(&alone).refused(2, "invalid_arguments");
}

#[test]
fn places_come_with_their_lines_where_they_are_read() {
    let fixture = Fixture::shared();
    let line = "service.create(name)";
    let inspected = fixture
        .scia(&["inspect", "UserService/create", "--refs", "100000"])
        .ok();
    assert_eq!(inspected["result"]["refs"]["items"][0]["text"], line);
    let refs = ["refs", "UserService/create"];
    let bare = fixture.scia(&refs).ok();
    assert!(bare["result"]["items"][0].get("text").is_none());
    let compact = [&refs[..], &["--format", "compact"]].concat();
    let compact = fixture.scia(&compact);
    assert!(compact.stdout().contains(line), "{}", compact.stdout());
}

#[test]
fn refs_can_name_the_symbol_and_the_line_of_each_use() {
    let fixture = Fixture::shared();
    let all = [
        "refs",
        "UserService/create",
        "--group-by",
        "symbol",
        "--include-source",
    ];
    let answer = fixture.scia(&all).ok();
    let items = answer["result"]["items"].as_array().unwrap();
    let symbols: Vec<_> = items.iter().map(|item| &item["symbol"]).collect();
    assert_eq!(
        symbols,
        [
            "register",
            "users_are_numbered",
            "a_call_may_follow_an_emoji"
        ]
    );
    assert_eq!(items[0]["text"], "service.create(name)");
    assert!(items[0].get("textTruncated").is_none());

    let cut = fixture
        .scia(&["refs", "UserService/create", "--limit", "1"])
        .ok();
    assert_eq!(spots(&cut["result"]["items"]), uses_of_create()[..1]);
    assert_eq!(cut["result"]["total"], 3);
    assert_eq!(cut["meta"]["truncated"], true);
    assert_eq!(cut["meta"]["truncationReason"], "limit");
}

#[test]
fn grouping_stops_at_twenty_files_and_says_so() {
    let fixture = Fixture::start_with(|workspace| {
        for number in 0..21 {
            let text = "#[test]\nfn uses() {\n    rust_service::service::UserService::default().create(\"x\");\n}\n";
            std::fs::write(workspace.join(format!("tests/many_{number:02}.rs")), text).unwrap();
        }
    });
    let answer = fixture
        .scia(&["refs", "UserService/create", "--group-by", "symbol"])
        .ok();
    let items = answer["result"]["items"].as_array().unwrap();
    // The files are `src/api.rs`, 21 of these, and `tests/service.rs` with two uses.
    assert_eq!(items.len(), 24);
    let named = items
        .iter()
        .take_while(|item| item["symbol"].is_string())
        .count();
    assert_eq!(named, 20);
    assert!(items[20..].iter().all(|item| item.get("symbol").is_none()));
    assert_eq!(answer["meta"]["completeness"], "partial");
    assert_eq!(answer["meta"]["warnings"][0]["code"], "grouping_limited");
}

/// Asks for page after page as each answer says, and gives what `field` had on them.
fn pages(fixture: &Fixture, arguments: &[&str], field: &str) -> Vec<Value> {
    let mut offset = "0".to_owned();
    let mut pages = Vec::new();
    while !offset.is_empty() {
        let mut answer = fixture
            .scia(&[arguments, &["--offset", &offset]].concat())
            .ok();
        let next = answer["result"]["page"]["next"].as_str();
        assert_eq!(answer["meta"]["truncated"], next.is_some(), "{answer}");
        offset = next.unwrap_or_default().to_owned();
        pages.push(answer["result"][field].take());
        assert!(pages.len() < 100, "the pages do not end");
    }
    pages
}

fn joined(pages: &[Value]) -> Vec<Value> {
    let items = pages.iter().flat_map(|page| page.as_array().unwrap());
    items.cloned().collect()
}

#[test]
fn the_pages_of_a_long_answer_add_up_to_all_of_it() {
    let fixture = Fixture::start_with(|workspace| {
        let mut text = String::new();
        for number in 0..160 {
            text.push_str(&format!("#[test]\nfn use_{number:03}() {{\n    rust_service::service::UserService::default().create(\"x\");\n}}\n"));
        }
        text.push_str("fn long() {\n");
        for number in 0..200 {
            text.push_str(&format!("    let _name_{number} = \"текст {number}\";\n"));
        }
        text.push_str("}\nmod tests {\n    fn one() {}\n    fn two() {}\n}\n");
        std::fs::write(workspace.join("tests/many.rs"), text).unwrap();
        let method = "struct Other;\nimpl Other {\n    fn use_0_method(&self) {}\n}\n";
        std::fs::write(workspace.join("tests/method.rs"), method).unwrap();
    });
    let refs = ["refs", "UserService/create"];
    let whole = fixture.scia(&[&refs[..], &["--limit", "1000"]].concat());
    let whole = whole.ok()["result"].take();
    assert_eq!(whole["total"], 163);
    let page = &whole["page"];
    let list = page["list"].as_str().unwrap().to_owned();
    let next = format!("100/{list}");
    assert_eq!(
        *page,
        json!({"offset": 0, "total": 163, "list": list, "left": []})
    );
    let parts = pages(&fixture, &refs, "items");
    assert_eq!(parts.len(), 2);
    assert_eq!(json!(joined(&parts)), whole["items"]);

    // Who can use a long answer gets it in one step, and from an offset on all the rest.
    let all = fixture.scia(&[&refs[..], &["--all", "--limit", "5"]].concat());
    assert_eq!(all.ok()["result"], whole);
    let rest = fixture.scia(&[&refs[..], &["--all", "--offset", "5"]].concat());
    assert_eq!(rest.ok()["result"]["items"].as_array().unwrap().len(), 158);

    // The first page tells where the rest is, and one place can be asked for alone.
    let first = fixture.scia(&refs).ok()["result"].take();
    let left =
        json!([{"file": "tests/many.rs", "count": 61}, {"file": "tests/service.rs", "count": 2}]);
    assert_eq!(
        first["page"],
        json!({"offset": 0, "total": 163, "list": list, "next": next, "left": left})
    );
    for (path, total) in [
        ("tests/service.rs", 2),
        ("tests", 162),
        ("src/service.rs", 0),
    ] {
        let some = fixture.scia(&[&refs[..], &["--in", path]].concat());
        let some = some.ok()["result"].take();
        assert_eq!(some["total"], total, "{path}");
        assert_eq!(some["in"], json!({"path": path, "of": 163}));
    }

    // Read with `head`, it still tells that it is not all.
    let shown = |arguments: &[&str]| {
        let all = [arguments, &["--format", "compact"]].concat();
        let ran = fixture.scia(&all);
        assert_eq!(ran.exit(), 0, "{}", ran.stdout());
        ran.stdout().to_owned()
    };
    let compact = shown(&refs);
    assert!(
        compact.starts_with(&format!("! NOT COMPLETE: uses 1-100 of 163; for the next ones make the same call with offset {next}\n")),
        "{compact}"
    );
    assert!(compact.contains("\nnot shown: tests/many.rs 61, tests/service.rs 2; "));
    let last = shown(&[&refs[..], &["--offset", &next]].concat());
    assert!(last.starts_with("uses 101-163 of 163: the last page\n"));
    let inspected = shown(&["inspect", "UserService/create", "--refs", "100"]);
    assert!(inspected.starts_with(&format!("! NOT COMPLETE: uses 1-100 of 163; for the next ones call `refs` with the same symbol and offset {next}\n")), "{inspected}");

    for (offset, exit, code) in [
        ("100/163-0", 5, "list_changed"),
        ("163", 2, "offset_past_end"),
    ] {
        let page = [&refs[..], &["--offset", offset]].concat();
        fixture.scia(&page).refused(exit, code);
    }

    let calls = ["calls", "UserService/create"];
    let whole = fixture.scia(&[&calls[..], &["--limit", "1000"]].concat());
    let parts = pages(&fixture, &calls, "items");
    assert_eq!(parts.len(), 2);
    let names = |items: &Value| -> Vec<Value> {
        let items = items.as_array().unwrap().iter();
        items.map(|item| item["callLines"].clone()).collect()
    };
    let paged = names(&json!(joined(&parts)));
    assert_eq!(paged, names(&whole.ok()["result"]["items"]));
    assert_eq!(paged.len(), 163);

    let outline = ["outline", "tests/many.rs"];
    let folded = joined(&pages(&fixture, &outline, "items"));
    let tests = folded.last().unwrap();
    assert_eq!((folded.len(), &tests["folded"]), (162, &json!(2)));
    let open = [&outline[..], &["--tests"]].concat();
    assert_eq!(joined(&pages(&fixture, &open, "items")).len(), 164);

    let read = ["read", "long", "--file", "tests/many.rs"];
    let whole = fixture.scia(&read).ok();
    assert_eq!(whole["result"]["page"]["next"], Value::Null);
    let whole = whole["result"]["source"].clone();
    let all = [&read[..], &["--all"]].concat();
    assert_eq!(fixture.scia(&all).ok()["result"]["source"], whole);
    assert_eq!(whole.as_str().unwrap().lines().count(), 202);
    let small = [&read[..], &["--max-output-bytes", "1024"]].concat();
    let parts = pages(&fixture, &small, "source");
    assert!(parts.len() > 2);
    let parts: Vec<&str> = parts.iter().map(|part| part.as_str().unwrap()).collect();
    assert_eq!(parts.concat(), whole);

    let find = ["find", "use_0", "--limit", "30"];
    for kind in [
        &["--file", "tests/many.rs"][..],
        &["--kind", "function"],
        &[],
    ] {
        let parts = pages(&fixture, &[&find[..], kind].concat(), "items");
        let paths: Vec<Value> = joined(&parts)
            .iter()
            .map(|item| item["path"].clone())
            .collect();
        let mut expected: Vec<Value> = (0..100).map(|at| json!(format!("use_{at:03}"))).collect();
        if kind.is_empty() {
            expected.push(json!("impl Other/use_0_method"));
        }
        assert_eq!(paths, expected);
    }
    let all = fixture.scia(&["find", "use_0", "--all"]).ok();
    assert_eq!(all["result"]["items"].as_array().unwrap().len(), 101);
    let two = [
        "find",
        "use_0",
        "--all",
        "--workspace",
        ".",
        "--workspace",
        "src/..",
    ];
    assert_eq!(fixture.scia(&two).exit(), 0);
    // The method is no function, so there is no page behind the last function.
    let functions = ["find", "use_0", "--kind", "function", "--limit", "100"];
    let functions = fixture.scia(&functions).ok();
    assert_eq!(functions["result"]["page"]["next"], Value::Null);

    // One use gone and one new leave as many as before, and the one that moved up would be on no page.
    let many = fixture.workspace().join("tests/many.rs");
    let text = std::fs::read_to_string(&many).unwrap();
    let call = "    rust_service::service::UserService::default().create(\"x\");\n";
    let text = text
        .replacen(call, "", 1)
        .replace("fn one() {}", &format!("fn one() {{\n{call}}}"));
    std::fs::write(&many, text).unwrap();
    assert_eq!(fixture.scia(&refs).ok()["result"]["total"], 163);
    fixture
        .scia(&[&refs[..], &["--offset", &next]].concat())
        .refused(5, "list_changed");
}

#[test]
fn refs_after_an_edit_on_disk_have_the_new_positions() {
    let fixture = Fixture::start();
    let refs = || {
        let answer = fixture
            .scia(&["refs", "UserService/create", "--group-by", "symbol"])
            .ok();
        spots(&answer["result"]["items"])
    };
    assert_eq!(refs(), uses_of_create());

    let api = fixture.workspace().join("src/api.rs");
    let text = std::fs::read_to_string(&api).unwrap();
    let text = format!(
        "// 🚀\n{}",
        text.replace("    service.create", "  service.create")
    );
    std::fs::write(&api, text).unwrap();
    assert_eq!(refs()[0], "src/api.rs:5:11");
}

#[test]
fn a_position_names_the_occurrence_that_stands_there() {
    let fixture = Fixture::shared();
    let at = position(&fixture_text("src/api.rs"), "service.create(", "create");
    let target = ["--file", "src/api.rs", "--position", &at];
    let refs = fixture.scia(&[&["refs"][..], &target].concat()).ok();
    assert_eq!(spots(&refs["result"]["items"]), uses_of_create());
    let definition = fixture.scia(&[&["definition"][..], &target].concat()).ok();
    let item = &definition["result"]["items"][0];
    assert_eq!(item["path"], "impl UserService/create");
    assert_eq!((&item["line"], &item["column"]), (&json!(8), &json!(12)));
    fixture
        .scia(&["hover", "--file", "src/api.rs", "--position", "4:99"])
        .refused(2, "invalid_position");
}

#[test]
fn a_symbol_beside_a_position_must_stand_there() {
    let fixture = Fixture::shared();
    let call = position(&fixture_text("src/api.rs"), "service.create(", "create");
    let service = fixture_text("src/service.rs");
    let own = position(&service, "pub fn create(&mut self, name", "create");
    let other = position(&service, "pub fn create(&mut self) ->", "create");
    let refs = |symbol: &str, file: &str, at: &str| {
        fixture.scia(&["refs", symbol, "--file", file, "--position", at])
    };
    let (api, service) = ("src/api.rs", "src/service.rs");
    for symbol in [
        "create",
        "UserService/create",
        "crate::service::UserService::create",
    ] {
        for (file, at) in [(api, &call), (service, &own)] {
            let found = refs(symbol, file, at).ok();
            assert_eq!(
                spots(&found["result"]["items"]),
                uses_of_create(),
                "{symbol}"
            );
        }
    }
    // Another name, no name, and another type's method of the same name: at its definition and at a call.
    for (symbol, file, at) in [
        ("created", api, &*call),
        ("create", api, "2:1"),
        ("UserService/create", service, &other),
        ("OrderService/create", api, &call),
        ("/create", api, &call),
    ] {
        refs(symbol, file, at).refused(2, "position_mismatch");
    }
    let kind = |kind: &str| {
        let place = ["--file", api, "--position", &call, "--kind", kind];
        fixture.scia(&[&["definition", "create"][..], &place].concat())
    };
    kind("method").ok();
    kind("struct").refused(2, "position_mismatch");
}

/// One name for a field and a variable: the server lists the uses of the variable.
#[test]
fn a_field_in_the_short_form_is_not_certain_to_be_the_symbol_of_that_name() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "\
pub struct Size {
    pub size: u32,
}
impl Size {
    pub fn of(size: u32) -> Self {
        Self { size }
    }
    pub fn read(&self) -> u32 {
        self.size
    }
}
";
        std::fs::write(workspace.join("src/api.rs"), text).unwrap();
    });
    let refs = |symbol: &str, at: &str| {
        fixture.scia(&["refs", symbol, "--file", "src/api.rs", "--position", at])
    };
    refs("Size/size", "6:16").refused(2, "position_mismatch");
    refs("Size/size", "9:14").ok();
    // The name in the head of an impl block is that of the type.
    refs("api::Size", "4:6").ok();
}

#[test]
fn an_implementation_names_the_file_of_a_type_that_is_defined_elsewhere() {
    let fixture = Fixture::cold_with(|workspace| {
        let service = workspace.join("src/service.rs");
        let text = std::fs::read_to_string(&service).unwrap();
        let more = "
pub struct Near<T>(T);
impl<T> Repository for Near<T> {
    fn load(&self, _: u32) -> Option<String> {
        None
    }
}
impl Repository for crate::api::Far<u8> {
    fn load(&self, _: u32) -> Option<String> {
        None
    }
}
impl Repository for String {
    fn load(&self, _: u32) -> Option<String> {
        None
    }
}
type Short = crate::api::Aliased;
impl Repository for Short {
    fn load(&self, _: u32) -> Option<String> {
        None
    }
}
mod inner {
    pub struct Twice;
}
impl Repository for crate::api::Twice {
    fn load(&self, _: u32) -> Option<String> {
        None
    }
}
";
        std::fs::write(&service, text + more).unwrap();
        let api = workspace.join("src/api.rs");
        let text = std::fs::read_to_string(&api).unwrap();
        std::fs::write(
            &api,
            format!("pub struct Far<T>(pub T);\npub struct Aliased;\npub struct Twice;\n{text}"),
        )
        .unwrap();
    });
    let found = fixture.scia(&["implementations", "Repository"]).ok();
    let items = found["result"]["items"].as_array().unwrap();
    let of = |path: &str| {
        let item = items.iter().find(|item| item["path"] == path);
        &item.unwrap_or_else(|| panic!("no {path} in {found}"))["type"]
    };
    assert!(of("impl Repository for UserService").is_null());
    assert!(of("impl Repository for Near<T>").is_null());
    let far = of("impl Repository for crate::api::Far<u8>");
    assert_eq!(*far, json!({"file": "src/api.rs", "line": 1}));
    for (path, line) in [("Short", 2), ("crate::api::Twice", 3)] {
        let place = of(&format!("impl Repository for {path}"));
        assert_eq!(*place, json!({"file": "src/api.rs", "line": line}));
    }
    assert_eq!(found["meta"]["warnings"], json!([]));
    let string = of("impl Repository for String");
    assert_eq!(string["external"], true, "{string}");
    let text = fixture.scia(&["implementations", "Repository", "--format", "compact"]);
    let text = text.stdout();
    assert!(
        text.contains("Far<u8>  object  type in src/api.rs:1\n"),
        "{text}"
    );
}

/// The server is asked about 50 of them, and the answer says which it knows nothing of.
#[test]
fn implementations_whose_type_was_not_looked_up_are_named() {
    let fixture = Fixture::cold_with(|workspace| {
        let each = |text: &dyn Fn(usize) -> String| (0..51).map(text).collect::<String>();
        let types = each(&|at| format!("pub struct Far{at};\n"));
        let impls = each(&|at| format!("impl crate::Marker for crate::api::Far{at} {{}}\n"));
        std::fs::write(workspace.join("src/api.rs"), types).unwrap();
        let root = workspace.join("src/lib.rs");
        let text = std::fs::read_to_string(&root).unwrap();
        std::fs::write(&root, format!("{text}pub trait Marker {{}}\n{impls}")).unwrap();
    });
    let found = fixture.scia(&["implementations", "Marker"]).ok();
    let items = found["result"]["items"].as_array().unwrap();
    let placed = items.iter().filter(|item| item["type"].is_object());
    assert_eq!((items.len(), placed.count()), (51, 50));
    let told = "for 1 of the implementations it was not found out in which file the type is defined, such as `impl crate::Marker for crate::api::Far50`";
    let warning = json!({"code": "types_not_located", "message": told});
    assert_eq!(found["meta"]["warnings"], json!([warning]));
}

#[test]
fn navigation_goes_between_a_trait_and_its_implementations() {
    let fixture = Fixture::shared();
    let paths = |arguments: &[&str]| -> Vec<Value> {
        let answer = fixture.scia(arguments).ok();
        let items = answer["result"]["items"].as_array().unwrap();
        items.iter().map(|item| item["path"].clone()).collect()
    };
    assert_eq!(
        paths(&["implementations", "Repository/load"]),
        [
            "impl Repository for UserService/load",
            "impl Repository for OrderService/load"
        ]
    );
    let own = "impl Repository for UserService/load";
    let file = ["--file", "src/service.rs"];
    assert_eq!(
        paths(&[&["declaration", own][..], &file].concat()),
        ["Repository/load"]
    );
    assert_eq!(paths(&[&["definition", own][..], &file].concat()), [own]);
    let api = fixture_text("src/api.rs");
    let variable = position(&api, "service.create(", "service");
    assert_eq!(
        paths(&[
            "type-definition",
            "--file",
            "src/api.rs",
            "--position",
            &variable
        ]),
        ["UserService"]
    );
}

#[test]
fn calls_go_up_to_the_callers_and_down_to_what_is_called() {
    let fixture = Fixture::shared();
    let calls = |arguments: &[&str]| {
        let answer = fixture.scia(&[&["calls"], arguments].concat()).ok();
        let items = answer["result"]["items"].as_array().unwrap().clone();
        (answer["result"]["symbol"].clone(), items)
    };
    let service = fixture_text("src/service.rs");
    let line_of = |text: &str, needle: &str| {
        let at = position(text, needle, needle);
        at.split(':').next().unwrap().parse::<u64>().unwrap()
    };
    let (_, callers) = calls(&["labelled", "--depth", "2"]);
    let create = &callers[0];
    assert_eq!(create["path"], "impl UserService/create");
    assert_eq!(create["kind"], "method");
    assert_eq!(create["depth"], 1);
    assert!(create.get("via").is_none());
    let call = line_of(&service, "labelled(\"");
    assert_eq!(create["callLines"], json!([call]));
    let register = callers.iter().find(|item| item["path"] == "register");
    let register = register.unwrap();
    assert_eq!(register["file"], "src/api.rs");
    assert_eq!(register["depth"], 2);
    assert_eq!(register["via"], "impl UserService/create");

    let own = "impl Repository for UserService/load";
    let (_, called) = calls(&[own, "--file", "src/service.rs", "--outgoing"]);
    let then = called.iter().find(|item| item["path"] == "then").unwrap();
    assert_eq!(then["external"], true);
    let call = line_of(&service, "format!(\"user {id}\")");
    assert_eq!(then["callLines"], json!([call]));

    // The call at a place is that of the function it names.
    let at = position(&fixture_text("src/api.rs"), "service.create(", "create");
    let (symbol, called) = calls(&["--file", "src/api.rs", "--position", &at, "--outgoing"]);
    assert_eq!(symbol, "impl UserService/create");
    assert_eq!(called[0]["path"], "labelled");

    let compact = fixture.scia(&[
        "calls",
        "UserService/create",
        "--outgoing",
        "--format",
        "compact",
    ]);
    let text = compact.stdout();
    let (head, first) = text.split_once('\n').unwrap();
    assert!(
        head.starts_with("impl UserService/create calls: "),
        "{text}"
    );
    assert!(first.starts_with("  src/"), "{text}");
    assert!(!text.contains("depth"), "{text}");
    let levels = ["calls", "labelled", "--depth", "2", "--format", "compact"];
    let answer = fixture.scia(&levels);
    let text = answer.stdout();
    let register = text.lines().find(|line| line.contains("  register  "));
    let register = register.unwrap();
    assert!(register.starts_with("  src/api.rs:"), "{text}");
    assert!(
        register.ends_with("  depth 2, via impl UserService/create"),
        "{text}"
    );
    fixture
        .scia(&["calls", "UserService", "--file", "src/service.rs"])
        .refused(3, "not_a_function");
}

#[test]
fn a_definition_outside_the_workspace_is_named_and_not_opened() {
    let fixture = Fixture::shared();
    let text = fixture_text("src/service.rs");
    let at = position(&text, "-> Option<String>;", "Option");
    let answer = fixture
        .scia(&["definition", "--file", "src/service.rs", "--position", &at])
        .ok();
    let item = &answer["result"]["items"][0];
    let file = item["file"].as_str().unwrap();
    assert!(
        Path::new(file).is_absolute() && file.ends_with("option.rs"),
        "{file}"
    );
    assert_eq!(item["external"], true);
    assert!(item["line"].is_u64());
    for field in ["column", "endLine", "path"] {
        assert!(item.get(field).is_none(), "{item}");
    }
}

#[test]
fn hover_gives_the_signature() {
    let fixture = Fixture::shared();
    let answer = fixture.scia(&["hover", "UserService/create"]).ok();
    let result = &answer["result"];
    assert_eq!(result["path"], "impl UserService/create");
    assert_eq!(result["markup"], "markdown");
    let text = result["text"].as_str().unwrap();
    assert!(text.contains("pub fn create(&mut self, name: &str) -> String"));
}

#[test]
fn diagnostics_follow_the_file_on_disk() {
    let fixture = Fixture::start();
    let file = fixture.workspace().join("src/service.rs");
    let healthy = std::fs::read_to_string(&file).unwrap();
    let broken = healthy.replace("    42\n", "    \"🦀\"\n");
    assert_ne!(healthy, broken);
    let diagnostics = |target: &[&str]| {
        let all = [&["diagnostics"], target].concat();
        let answer = fixture.scia(&all).ok();
        let result = &answer["result"];
        assert_eq!(result["freshness"], "fresh", "{answer}");
        assert_eq!(result["source"], "pull-document");
        assert_eq!(
            answer["meta"]["warnings"][0]["code"],
            "native_diagnostics_only"
        );
        result["items"].as_array().unwrap().clone()
    };
    assert_eq!(diagnostics(&["--file", "src/service.rs"]), [Value::Null; 0]);

    std::fs::write(&file, &broken).unwrap();
    let found = diagnostics(&["--file", "src/service.rs"]);
    assert_eq!(found.len(), 1, "{found:?}");
    let at = position(&broken, "    \"🦀\"", "\"");
    assert_eq!(spots(&json!(found)), [format!("src/service.rs:{at}")]);
    assert_eq!(found[0]["severity"], "error");
    assert_eq!(found[0]["code"], "E0308");
    assert!(found[0]["message"].as_str().unwrap().contains("u32"));
    assert_eq!(diagnostics(&["never_called"]), found);
    assert_eq!(diagnostics(&["labelled"]), [Value::Null; 0]);

    std::fs::write(&file, &healthy).unwrap();
    assert_eq!(diagnostics(&["--file", "src/service.rs"]), [Value::Null; 0]);
}

#[test]
fn workspace_diagnostics_are_refused_and_not_empty() {
    let fixture = Fixture::shared();
    let error = fixture
        .scia(&["diagnostics", "--all"])
        .refused(4, "capability_unavailable");
    assert_eq!(error["backend"]["code"], "capability_unavailable");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("name it with --file"), "{message}");
    fixture
        .scia(&["diagnostics"])
        .refused(2, "invalid_arguments");
}

#[test]
fn inspect_answers_everything_with_one_resolution() {
    let fixture = Fixture::start();
    let parts = [
        "inspect",
        "UserService/create",
        "--source",
        "--refs",
        "20",
        "--diagnostics",
        "--timings",
    ];
    let in_file = [&parts[..], &["--file", "src/service.rs"]].concat();
    // Whether the server is idle, one file, the references, what stands at the other places of `create`, the
    // doubtful ones at once and then the plain ones, the diagnostics, and the capabilities.
    let answer = fixture.scia(&in_file).ok();
    let calls = |answer: &Value| answer["meta"]["timings"]["backendCalls"].as_u64().unwrap();
    assert!(calls(&answer) <= 7, "{answer}");
    let result = &answer["result"];
    assert_eq!(result["target"]["path"], "impl UserService/create");
    assert_eq!(result["target"]["locator"]["file"], "src/service.rs");
    for part in ["source", "refs", "diagnostics"] {
        assert_eq!(result[part]["status"], "ok", "{answer}");
    }
    assert_eq!(spots(&result["refs"]["items"]), uses_of_create());
    assert_eq!(result["diagnostics"]["freshness"], "fresh");
    let read = fixture.scia(&["read", "UserService/create"]).ok();
    assert_eq!(result["source"]["source"], read["result"]["source"]);

    let grouped = [&parts[..], &["--group-by", "symbol"]].concat();
    let grouped = fixture.scia(&grouped).ok();
    assert_eq!(grouped["result"]["refs"]["items"][0]["symbol"], "register");

    // Also the workspace symbols.
    let searched = fixture.scia(&parts).ok();
    assert!(calls(&searched) <= 8, "{searched}");
    assert_eq!(&searched["result"], result);

    let bare = fixture.scia(&["inspect", "UserService/create"]).ok();
    let fields: Vec<_> = bare["result"].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["target"]);
    assert!(bare["meta"].get("timings").is_none());

    for arguments in [&in_file[..], &parts] {
        let small = [arguments, &["--max-output-bytes", "1200"]].concat();
        let ran = fixture.scia(&small);
        assert!(ran.stdout().len() <= 1200);
        let cut = ran.ok();
        assert_eq!(cut["meta"]["truncated"], true);
        assert_eq!(cut["result"]["refs"]["status"], "partial");
        assert_eq!(cut["result"]["refs"]["reason"], "output_budget");
    }
}

const STACK: &str = "src/stack.rs";
const SERVICE: &str = "src/service.rs";
const NEW_CREATE: &str = "    pub fn create(&mut self, name: &str) -> String {
        let number = self.created + 1; // 🚀
        self.created = number;
        labelled(\"Пользователь 🚀\", name, number)
    }
";

/// The bytes of the definition that starts with `head` and ends with a brace at `indentation`.
fn definition<'a>(text: &'a str, head: &str, indentation: &str) -> &'a str {
    let start = text.find(head).unwrap();
    let close = format!("\n{indentation}}}");
    let end = start + text[start..].find(&close).unwrap() + close.len();
    &text[start..end]
}

fn id(answer: &Value) -> &str {
    answer["result"]["previewId"].as_str().unwrap()
}

#[test]
fn a_replacement_is_previewed_then_written_exactly_once() {
    let fixture = Fixture::cold();
    let before = fixture.digests();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = [
        "replace",
        "UserService/create",
        "--file",
        SERVICE,
        "--locator",
        &locator,
    ];
    let preview = fixture.edit(&replace, NEW_CREATE).ok();
    assert_eq!(fixture.digests(), before);
    assert_eq!(fixture.previews().len(), 1);
    assert_eq!(
        preview["result"]["files"],
        json!([{"file": SERVICE, "edits": 1}])
    );
    let diff = preview["result"]["diff"].as_str().unwrap();
    assert!(diff.starts_with("--- src/service.rs\n+++ src/service.rs\n@@ "));
    assert!(diff.contains("\n-        self.created += 1;\n"));
    assert!(diff.contains("\n+        self.created = number;\n"));

    let mut shown = fixture.scia(&["preview", "show", id(&preview)]).ok();
    let stale = shown["result"].as_object_mut().unwrap().remove("stale");
    assert_eq!(stale, Some(json!([])));
    assert_eq!(shown["result"], preview["result"]);
    assert_eq!(fixture.digests(), before);

    let applied = fixture.apply(&preview);
    let old = fixture_text(SERVICE);
    let expected = old.replace(
        definition(&old, "pub fn create(&mut self, name", "    "),
        NEW_CREATE.trim(),
    );
    assert_eq!(fixture.text(SERVICE), expected);
    let written = fixture.digests();
    let changed = written
        .iter()
        .filter(|(file, digest)| before.get(*file) != Some(digest));
    assert_eq!(changed.count(), 1);
    assert_eq!(written.len(), before.len());

    let again = fixture.scia(&["apply", id(&preview)]).ok();
    assert_eq!(again["result"]["outcome"], "already_applied");
    assert_eq!(again["result"]["receiptId"], applied["result"]["receiptId"]);
    assert_eq!(fixture.digests(), written);
    let receipt = applied["result"]["receiptId"].as_str().unwrap();
    let receipt = fixture.scia(&["receipt", "show", receipt]).ok();
    assert_eq!(receipt["result"]["outcome"], "applied");
    assert_eq!(receipt["result"]["files"], applied["result"]["files"]);
    assert!(receipt["result"]["appliedAt"].is_string());
    let recovery = fixture.scia(&["recovery", "status"]).ok();
    assert_eq!(
        recovery["result"],
        json!({"required": false, "transactions": []})
    );
    fixture.cargo("test");
}

#[test]
fn an_apply_tells_which_diagnostics_it_added_and_removed() {
    let fixture = Fixture::start();
    // Old, and moved by every edit above it.
    let old = "\nfn old() -> u32 {\n    \"old\"\n}\n";
    fixture.write(SERVICE, &(fixture_text(SERVICE) + old));
    let apply = |new: &str| {
        let locator = fixture.locator("UserService/create", SERVICE);
        let preview = fixture.edit(&["replace", "--locator", &locator], new).ok();
        let id = id(&preview).to_owned();
        let applied = fixture.scia(&["apply", &id, "--diagnostics"]).ok();
        assert_eq!(applied["result"]["outcome"], "applied");
        (id, applied["result"]["diagnostics"].clone())
    };
    let broken = NEW_CREATE.replace("self.created = number;", "self.created = \"many\";\n");
    let (id, delta) = apply(&broken);
    let text = fixture.text(SERVICE);
    let at = position(&text, "self.created = \"many\"", "\"");
    assert_eq!(spots(&delta["new"]), [format!("{SERVICE}:{at}")], "{delta}");
    assert_eq!(delta["new"][0]["code"], "E0308");
    let nothing = json!([]);
    assert_eq!(
        (&delta["status"], &delta["gone"], &delta["unchecked"]),
        (&json!("ok"), &nothing, &nothing)
    );

    // The state before that apply is gone, and "nothing new" would be a lie.
    let again = fixture.scia(&["apply", &id, "--diagnostics"]).ok();
    let unknown = &again["result"]["diagnostics"];
    assert_eq!(
        (&unknown["status"], &unknown["reason"]),
        (&json!("unavailable"), &json!("already_applied"))
    );
    assert_eq!(again["meta"]["completeness"], "partial");

    let (_, fixed) = apply(NEW_CREATE);
    assert_eq!((&fixed["new"], &fixed["gone"]), (&nothing, &delta["new"]));
}

#[test]
fn edits_keep_every_other_byte() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("windows_line", "src/crlf.rs");
    let new = "/// Two\n/// lines.\npub fn windows_line(text: &str) -> String {\n    text.to_owned()\n}\n";
    let by_locator = ["replace", "--locator", &locator];
    fixture.apply(&fixture.edit(&by_locator, new).ok());
    let expected = new.trim_end().replace('\n', "\r\n");
    assert_eq!(fixture.text("src/crlf.rs"), expected);

    // After wide characters on the same line, where the encodings count differently.
    fixture.write(
        "edited.rs",
        "const A: &str = \"я🦀\"; fn before() {}\nfn last() {}",
    );
    let digest = format!("sha256:{}", digest(&fixture.workspace().join("edited.rs")));
    let digest = [
        "before",
        "--file",
        "edited.rs",
        "--expected-digest",
        &digest,
    ];
    let by_digest = [&["replace"], &digest[..]].concat();
    // Other code stands before it on its line, and nothing encloses it.
    let insert = [&["insert", "--before"], &digest[..]].concat();
    let error = fixture
        .edit(&insert, "fn new() {}")
        .refused(5, "shared_line");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.ends_with("use an ordinary edit instead"),
        "{message}"
    );
    fixture.apply(&fixture.edit(&by_digest, "fn after() {}").ok());
    let edited = "const A: &str = \"я🦀\"; fn after() {}\nfn last() {}";
    assert_eq!(fixture.text("edited.rs"), edited);

    let locator = fixture.locator("last", "edited.rs");
    let same = fixture.edit(&["replace", "--locator", &locator], "fn last() {}\n");
    assert_eq!(same.ok()["result"], json!({"unchanged": true}));
}

#[test]
fn insertions_stand_on_lines_of_their_own() {
    let fixture = Fixture::cold();
    let old = fixture_text(SERVICE);
    let create = definition(&old, "pub fn create(&mut self, name", "    ");
    let one = "    pub fn one(&self) -> u32 {\n        1\n    }\n";

    let locator = fixture.locator("UserService/create", SERVICE);
    let before = ["insert", "--before", "--locator", &locator];
    fixture.apply(&fixture.edit(&before, &format!("{one}\n")).ok());
    let expected = old.replace(create, &format!("{}\n\n    {create}", one.trim()));
    assert_eq!(fixture.text(SERVICE), expected);
    fixture.cargo("check");

    let locator = fixture.locator("UserService/create", SERVICE);
    let after = ["insert", "--after", "--locator", &locator];
    let two = one.replace("one", "two");
    fixture.apply(&fixture.edit(&after, &format!("\n{two}")).ok());
    let expected = expected.replace(create, &format!("{create}\n\n{}", two.trim_end()));
    assert_eq!(fixture.text(SERVICE), expected);
    fixture.cargo("check");

    let digests = fixture.digests();
    let locator = fixture.locator("UserService/created", SERVICE);
    fixture
        .edit(
            &["insert", "--after", "--locator", &locator],
            "    more: u32",
        )
        .refused(5, "shared_line");
    fixture
        .edit(&["insert", "--after", "--locator", &locator], " \n")
        .refused(2, "invalid_input");
    assert_eq!(fixture.digests(), digests);
    assert_eq!(fixture.previews().len(), 0);
}

#[test]
fn the_comment_of_the_line_before_is_no_part_of_a_definition() {
    let fixture = Fixture::cold();
    let old = "pub struct Size {\n    pub a: u32, // metres\n    pub b: u32,\n}\n\nfn one() {} // first\nfn two() {}\n";
    fixture.write("edited.rs", old);
    let read = fixture.scia(&["read", "Size/b", "--file", "edited.rs"]);
    let read = read.ok()["result"].take();
    assert_eq!(
        (&read["source"], &read["startLine"]),
        (&json!("pub b: u32"), &json!(3))
    );
    let outline = fixture.scia(&["outline", "edited.rs"]).ok();
    let lines = outline["result"]["items"].as_array().unwrap().iter();
    let lines: Vec<_> = lines.map(|item| item["startLine"].clone()).collect();
    assert_eq!(lines, [1, 2, 3, 6, 7]);

    let mut text = old.to_owned();
    for (symbol, command, new, before, after) in [
        (
            "Size/b",
            &["replace"][..],
            "pub c: u64",
            "pub b: u32",
            "pub c: u64",
        ),
        (
            "Size/c",
            &["insert", "--before"],
            "/// Doc.\npub b: u8,",
            "    pub c: u64",
            "    /// Doc.\npub b: u8,\n    pub c: u64",
        ),
        (
            "two",
            &["replace"],
            "fn three() {}",
            "fn two() {}",
            "fn three() {}",
        ),
        (
            "three",
            &["insert", "--before"],
            "fn two() {}\n",
            "fn three() {}",
            "fn two() {}\nfn three() {}",
        ),
    ] {
        let locator = fixture.locator(symbol, "edited.rs");
        let edit = [command, &["--locator", &locator]].concat();
        fixture.apply(&fixture.edit(&edit, new).ok());
        text = text.replace(before, after);
        assert_eq!(fixture.text("edited.rs"), text, "{command:?} {symbol}");
    }
}

/// The crate with `stack.rs`, whose names stand side by side in several impls.
fn with_stacks(workspace: &Path) {
    let fixtures = source().parent().unwrap().to_owned();
    std::fs::copy(fixtures.join("stack.rs"), workspace.join("src/stack.rs")).unwrap();
    let library = workspace.join("src/lib.rs");
    let text = std::fs::read_to_string(&library).unwrap();
    std::fs::write(library, format!("{text}pub mod stack;\n")).unwrap();
}

#[test]
fn edits_reach_the_named_one_of_methods_with_the_same_name() {
    let fixture = Fixture::cold_with(with_stacks);
    let before = fixture.digests();
    let mut text = fixture.text(STACK);
    // The first of two in the file, then the last of two, each with its comment and attribute.
    for (symbol, head, new) in [
        (
            "impl Stack<T>/peek",
            "/// The top, for",
            "/// The top 🦀.\n    pub fn peek(&self) -> Option<T> {\n        self.items.iter().next_back().cloned()\n    }",
        ),
        (
            "impl Seen for Queue<T>/seen",
            "/// All of the queue.",
            "/// Every item.\n    fn seen(&self) -> usize {\n        self.items.iter().count()\n    }",
        ),
    ] {
        let old = definition(&text, head, "    ").to_owned();
        let locator = fixture.locator(symbol, STACK);
        let replace = ["replace", "--locator", &locator];
        fixture.apply(&fixture.edit(&replace, new).ok());
        text = text.replace(&old, new);
        assert_eq!(fixture.text(STACK), text, "{symbol}");
    }

    // The name stays in a string, in comments, and on the other type.
    let preview = fixture.rename(&["impl Stack<T>/peek", "top", "--file", STACK]);
    fixture.apply(&preview.ok());
    let kept = text.matches("peek").count();
    let text = text
        .replacen("pub fn peek(", "pub fn top(", 1)
        .replace("self.peek()", "self.top()")
        .replace("stack.peek()", "stack.top()");
    assert_eq!(text.matches("peek").count(), kept - 3);
    assert_eq!(fixture.text(STACK), text);

    let mut after = fixture.digests();
    let file = fixture.workspace().join(STACK);
    after.insert(file.clone(), before[&file].clone());
    assert_eq!(after, before, "another file has changed");
    // Checks the tests as well as the library, and that the edited methods still do what they did.
    fixture.cargo("test");
}

#[test]
fn an_unused_definition_is_deleted_with_its_lines() {
    let fixture = Fixture::start();
    let old = fixture_text(SERVICE);
    let start = old.find("\n#[allow(dead_code)]\nfn never_called").unwrap();
    let preview = fixture.scia(&["delete", "never_called"]).ok();
    assert_eq!(fixture.text(SERVICE), old);
    assert_eq!(preview["meta"]["completeness"], "unknown");
    assert_eq!(preview["meta"]["warnings"][0]["code"], "delete_scope");
    fixture.apply(&preview);
    assert_eq!(fixture.text(SERVICE), old[..start]);

    // A function that only calls itself is unused; the macro's body is no use to the server, but is mentioned.
    let more = "\npub(crate) fn again(n: u32) -> u32 {\n    again(n)\n}\n\nmacro_rules! hidden {\n    () => {\n        again(1)\n    };\n}\n";
    fixture.write(SERVICE, &format!("{}{more}", &old[..start]));
    let error = fixture
        .scia(&["delete", "again"])
        .refused(5, "still_mentioned");
    let text = fixture.text(SERVICE);
    let line = text[..text.find("        again(1)").unwrap()]
        .matches('\n')
        .count()
        + 1;
    assert_eq!(
        error["data"]["mentions"],
        json!([{"file": SERVICE, "line": line, "text": "again(1)"}])
    );
    let preview = fixture
        .scia(&["delete", "again", "--mentions-checked"])
        .ok();
    fixture.apply(&preview);
    let left = &more[more.find("\nmacro_rules").unwrap()..];
    assert_eq!(fixture.text(SERVICE), format!("{}{left}", &old[..start]));
    fixture.cargo("test");
}

#[test]
fn what_something_may_still_use_is_not_deleted() {
    let fixture = Fixture::start_with(|workspace| {
        let own = "\
#[cfg(any())]
fn inactive() {}
#[unsafe(no_mangle)]
extern \"C\" fn exported() {}
#[test]
fn tested() {}
struct Pair {
    left: u32,
}
impl Pair {
    fn lonely(&self) -> u32 {
        self.left
    }
}
trait Shape {
    fn area(&self);
}
const SIZE: ( ) = assert!(true);
const LENGTH: [(); 0] = [(); 1 - 1];
fn nests() {
    #[unsafe(no_mangle)]
    extern \"C\" fn plugin() {}
}
fn holder() {
    impl Shape for Pair {
        fn area(&self) {}
    }
}
mod inner {}
fn one() {} fn two() {}
pub(crate) fn shared() {}
";
        std::fs::write(workspace.join("src/own.rs"), own).unwrap();
        // Both crates of the package have the file, and the server answers for one of them.
        std::fs::write(
            workspace.join("src/main.rs"),
            "mod both;\nfn main() {\n    both::for_main();\n    both::for_lib();\n}\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join("src/both.rs"),
            "pub(crate) fn for_main() {}\npub(crate) fn for_lib() {}\n",
        )
        .unwrap();
        std::fs::write(workspace.join("src/unlinked.rs"), "fn stray() {}\n").unwrap();
        let lib = workspace.join("src/lib.rs");
        let text = std::fs::read_to_string(&lib).unwrap();
        let text = format!("{text}mod both;\nmod own;\nfn uses() {{\n    own::shared();\n}}\n");
        std::fs::write(lib, text).unwrap();
    });
    let before = fixture.digests();
    let delete = |symbol: &str, file: &str| fixture.scia(&["delete", symbol, "--file", file]);
    let own = "src/own.rs";
    for (symbol, file, reason) in [
        ("register", "src/api.rs", "it is `pub`"),
        (
            "impl Repository for UserService/load",
            SERVICE,
            "the trait of its impl block",
        ),
        ("impl UserService", SERVICE, "only functions"),
        ("UserService/created", SERVICE, "only functions"),
        ("inactive", own, "does not list its own definition"),
        (
            "stray",
            "src/unlinked.rs",
            "does not list its own definition",
        ),
        ("exported", own, "the attribute `unsafe`"),
        ("tested", own, "the attribute `test`"),
        ("main", "src/main.rs", "a program starts"),
        ("Shape/area", own, "Shape needs it"),
        ("holder", own, "it holds other items"),
        ("nests", own, "it holds other items"),
        ("SIZE", own, "its type holds `()`"),
        ("LENGTH", own, "its type holds `()`"),
        ("inner", own, "only functions"),
    ] {
        let error = delete(symbol, file).refused(5, "delete_refused");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(reason), "{symbol}: {message}");
    }
    delete("one", own).refused(5, "shared_line");

    let error = delete("labelled", SERVICE).refused(5, "still_used");
    let text = fixture_text(SERVICE);
    let at = position(&text, "        labelled(", "labelled");
    assert_eq!(error["data"]["total"], 1);
    assert_eq!(spots(&error["data"]["uses"]), [format!("{SERVICE}:{at}")]);
    assert_eq!(
        error["data"]["uses"][0]["symbol"],
        "impl UserService/create"
    );
    let error = delete("shared", own).refused(5, "still_used");
    assert_eq!(error["data"]["uses"][0]["file"], "src/lib.rs");
    for symbol in ["for_main", "for_lib"] {
        let error = delete(symbol, "src/both.rs").json();
        let code = &error["error"]["code"];
        assert!(
            code == "still_used" || code == "still_mentioned",
            "{symbol}: {error}"
        );
    }
    // The impl blocks use the type.
    delete("Pair", own).refused(5, "still_used");

    assert_eq!(fixture.previews(), Vec::<PathBuf>::new());
    assert_eq!(fixture.digests(), before);
    delete("Pair/lonely", own).ok();
}

#[test]
fn an_offer_of_the_server_becomes_a_preview() {
    let fixture = Fixture::start_with(|workspace| {
        let own = "// 🦀\nfn total() -> usize {\n    let words: HashMap<u8, u8> = HashMap::new();\n    let sum = 1 + 2;\n    sum + words.len()\n}\n";
        std::fs::write(workspace.join("src/own.rs"), own).unwrap();
        let lib = workspace.join("src/lib.rs");
        let text = std::fs::read_to_string(&lib).unwrap();
        std::fs::write(lib, format!("{text}mod own;\n")).unwrap();
    });
    let own = "src/own.rs";
    let actions = |place: &[&str]| {
        let all = [&["actions", "--file", own], place].concat();
        let answer = fixture.scia(&all).ok();
        assert_eq!(answer["meta"]["completeness"], "complete", "{answer}");
        answer["result"]["items"].as_array().unwrap().clone()
    };
    let titles = |items: &[Value]| -> Vec<String> {
        let title = |item: &Value| item["title"].as_str().unwrap().to_owned();
        items.iter().map(title).collect()
    };
    let act = |title: &str, place: &[&str]| {
        fixture.scia(&[&["act", title, "--file", own], place].concat())
    };

    // The place of the diagnostic, as `diagnostics` gives it.
    let import = "Import `std::collections::HashMap`";
    let fixes = actions(&["--position", "3:16", "--end", "3:23", "--kind", "quickfix"]);
    assert!(titles(&fixes).contains(&import.to_owned()), "{fixes:?}");
    assert!(fixes.iter().all(|fix| fix["kind"] == "quickfix"));
    let before = fixture.text(own);
    let preview = act(import, &["--position", "3:16", "--end", "3:23"]).ok();
    assert_eq!(fixture.text(own), before);
    fixture.apply(&preview);
    let imported = fixture.text(own);
    assert!(imported.contains("use std::collections::HashMap;\n"));
    assert!(imported.ends_with(&before[before.find("fn total").unwrap()..]));

    let extract = ["--text", "1 + 2", "--kind", "refactor.extract"];
    let offers = titles(&actions(&extract));
    assert!(
        offers.contains(&"Extract into function".to_owned()),
        "{offers:?}"
    );
    fixture.apply(&act("Extract into function", &extract).ok());
    let extracted = fixture.text(own);
    assert!(extracted.contains("let sum = sum();"), "{extracted}");
    assert!(extracted.contains("fn sum() -> usize {\n    1 + 2\n}"));

    let name = position(&extracted, "    let sum", "sum");
    fixture.apply(&act("Inline variable", &["--position", &name]).ok());
    let inlined = fixture.text(own);
    assert!(inlined.contains("    sum() + words.len()\n"), "{inlined}");
    fixture.cargo("check");
}

#[test]
fn a_fix_from_an_earlier_cargo_check_is_not_done() {
    let fixture = Fixture::cold_with(|workspace| {
        let lib = workspace.join("src/lib.rs");
        let text = std::fs::read_to_string(&lib).unwrap();
        let own = "pub fn own() -> u32 {\n    let mut kept = 1;\n    kept\n}\n";
        std::fs::write(lib, format!("{text}{own}")).unwrap();
    });
    let place = ["--file", "src/lib.rs", "--text", "mut kept"];
    let list = [&["actions", "--kind", "quickfix"], &place[..]].concat();
    // The server runs the check in the background when it starts.
    let started = std::time::Instant::now();
    let mut checked = Vec::new();
    while checked.is_empty() && started.elapsed().as_secs() < 60 {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let listed = fixture.scia(&list).ok();
        let items = listed["result"]["items"].as_array().unwrap();
        let late = items.iter().filter(|item| !item["unavailable"].is_null());
        checked = late.cloned().collect();
    }
    let title = checked[0]["title"].as_str().unwrap();
    let act = [&["act", title], &place[..]].concat();
    let error = fixture.scia(&act).refused(5, "action_refused");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("earlier cargo check"), "{message}");
}

#[test]
fn a_place_for_actions_is_one_place() {
    let fixture = Fixture::shared();
    let actions = |place: &[&str]| fixture.scia(&[&["actions", "--file", SERVICE], place].concat());
    let error = actions(&["--text", "self.created += 1;"]).refused(3, "ambiguous_text");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("2 times, on the lines 9, 21;"),
        "{message}"
    );
    actions(&["--text", "nowhere"]).refused(3, "text_not_found");
    actions(&["--position", "9999:1"]).refused(2, "invalid_position");
    actions(&["--position", "3:5", "--end", "3:4"]).refused(2, "invalid_position");
    actions(&[]).refused(2, "invalid_arguments");
    let act = [
        "act",
        "Extract into moon",
        "--file",
        SERVICE,
        "--text",
        "fn labelled(",
    ];
    fixture.scia(&act).refused(3, "action_not_found");
}

#[test]
fn neighbours_in_a_windows_file_with_wide_characters_keep_their_bytes() {
    let fixture = Fixture::cold();
    let wide = "// Привет 🦀\r\nconst A: &str = \"я🦀\"; fn one() {}\r\n";
    let mut text = format!("{wide}fn two() {{}}\r\nfn three() {{}}");
    fixture.write("edited.rs", &text);
    for (symbol, old, new) in [
        ("two", "fn two() {}", "fn two() {\n    // 🦀\n}\n"),
        ("three", "fn three() {}", "/// Я.\nfn three() {\n}\n"),
        ("one", "fn one() {}", "fn one() {\n}\n"),
    ] {
        let locator = fixture.locator(symbol, "edited.rs");
        let replace = ["replace", "--locator", &locator];
        fixture.apply(&fixture.edit(&replace, new).ok());
        text = text.replace(old, &new.trim_end().replace('\n', "\r\n"));
        assert_eq!(fixture.text("edited.rs"), text, "{symbol}");
    }
}

#[test]
fn an_edit_that_names_only_the_symbol_shows_what_goes() {
    let fixture = Fixture::cold();
    // What somebody wrote since the caller has read it is in the diff.
    let changed = fixture_text(SERVICE).replace("self.created += 1", "self.created += 2");
    fixture.write(SERVICE, &changed);
    let replace = ["replace", "UserService/create"];
    let preview = fixture.edit(&replace, NEW_CREATE).ok();
    let diff = preview["result"]["diff"].as_str().unwrap();
    let gone = diff.lines().filter(|line| line.starts_with('-'));
    let gone: Vec<&str> = gone.collect();
    assert!(gone.iter().any(|line| line.contains("+= 2")), "{diff}");
    fixture.apply(&preview);
    assert!(fixture.text(SERVICE).contains(NEW_CREATE));

    let insert = [
        "insert",
        "--after",
        "UserService/create",
        "--kind",
        "method",
    ];
    fixture.apply(&fixture.edit(&insert, "\n    // mine").ok());
    let expected = format!("{NEW_CREATE}\n    // mine\n");
    assert!(fixture.text(SERVICE).contains(&expected));

    let digests = fixture.digests();
    for (arguments, exit, code) in [
        (&["replace", "create"][..], 3, "ambiguous_symbol"),
        (&["replace", "--file", SERVICE], 2, "invalid_arguments"),
        (&["insert", "--after"], 2, "invalid_arguments"),
    ] {
        fixture.edit(arguments, NEW_CREATE).refused(exit, code);
    }
    assert_eq!(fixture.digests(), digests);
}

#[test]
fn an_edit_takes_the_notation_of_a_language_beside_a_locator() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("UserService/create", SERVICE);
    let edit = |name| fixture.edit(&["replace", name, "--locator", &locator], NEW_CREATE);
    edit("OrderService::create").refused(5, "locator_mismatch");
    edit("UserService::create").ok();
}

#[test]
fn an_edit_of_a_text_that_was_not_read_is_refused() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("UserService/create", SERVICE);
    let digest = serde_json::from_str::<Value>(&locator).unwrap()["digest"].take();
    let digest = digest.as_str().unwrap();
    let unread = ["UserService/create", "--file", SERVICE];
    let by_locator = ["--locator", locator.as_str()];
    let refused = |arguments: &[&[&str]], exit, code| {
        let digests = fixture.digests();
        for command in [&["replace"][..], &["insert", "--before"]] {
            let all = [command, &arguments.concat()].concat();
            fixture.edit(&all, NEW_CREATE).refused(exit, code);
        }
        assert_eq!(fixture.digests(), digests);
        assert_eq!(fixture.previews().len(), 0);
    };

    refused(
        &[&["OrderService/create"], &by_locator],
        5,
        "locator_mismatch",
    );
    refused(
        &[&["--file", "src/api.rs"], &by_locator],
        5,
        "locator_mismatch",
    );
    let empty = [&["replace"], &by_locator[..]].concat();
    fixture.edit(&empty, "\n").refused(2, "invalid_input");

    // The definition itself keeps its bytes and its place.
    fixture.write(SERVICE, &format!("{}\n", fixture_text(SERVICE)));
    refused(&[&by_locator], 5, "stale_locator");
    refused(
        &[&unread, &["--expected-digest", digest]],
        5,
        "source_changed",
    );
}

#[test]
fn a_preview_does_not_outlive_its_files_or_its_server() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator];
    let preview = fixture.edit(&replace, NEW_CREATE).ok();
    fixture.write(SERVICE, &format!("{}// mine\n", fixture_text(SERVICE)));
    let digests = fixture.digests();
    let apply = || {
        let error = fixture.scia(&["apply", id(&preview)]);
        let error = error.refused(5, "mutation_refused");
        assert_eq!(error["backend"]["code"], "preview_stale");
    };
    apply();
    let shown = fixture.scia(&["preview", "show", id(&preview)]).ok();
    assert_eq!(shown["result"]["stale"][0]["file"], SERVICE);
    assert!(shown["result"].get("diff").is_none());
    assert_eq!(fixture.digests(), digests);

    // The bytes are the right ones again, but not the server that computed the edit.
    fixture.write(SERVICE, &fixture_text(SERVICE));
    let digests = fixture.digests();
    fixture.stop();
    apply();
    fixture.scia(&["outline", "src/api.rs"]).ok();
    apply();
    assert_eq!(fixture.digests(), digests);

    // The locator names bytes, not a server.
    fixture.apply(&fixture.edit(&replace, NEW_CREATE).ok());
    assert!(fixture.text(SERVICE).contains(NEW_CREATE));
}

#[test]
fn a_rename_reaches_every_file_that_uses_the_symbol() {
    let fixture = Fixture::cold();
    let before = fixture.digests();
    let rename = [
        "UserService/create",
        "enrol",
        "--file",
        SERVICE,
        "--kind",
        "method",
    ];
    let preview = fixture.rename(&rename).ok();
    assert_eq!(fixture.digests(), before);
    assert_eq!(fixture.previews().len(), 1);
    // The server renames only what it has loaded, so the list may be short; what the preview itself holds is known.
    let meta = &preview["meta"];
    assert_eq!(meta["completeness"], "unknown");
    assert_eq!(meta["warnings"][0]["code"], "rename_scope");
    let warning = meta["warnings"][0]["message"].as_str().unwrap();
    assert!(
        warning.contains("no comment or string holds create"),
        "{warning}"
    );
    assert_eq!(meta["warnings"].as_array().unwrap().len(), 1, "{meta}");
    let shown = fixture.scia(&["preview", "show", id(&preview)]).ok();
    assert_eq!(shown["meta"]["completeness"], "complete");
    fixture.apply(&preview);
    let service = fixture_text(SERVICE).replace("create(&mut self, name", "enrol(&mut self, name");
    let api = fixture_text("src/api.rs").replace("service.create", "service.enrol");
    let tests = fixture_text("tests/service.rs").replace("users.create", "users.enrol");
    assert_eq!(fixture.text(SERVICE), service);
    assert_eq!(fixture.text("src/api.rs"), api);
    assert_eq!(fixture.text("tests/service.rs"), tests);

    let locator = fixture.locator("Repository/load", SERVICE);
    let preview = fixture.rename(&["--locator", &locator, "fetch"]);
    let preview = preview.ok();
    assert_eq!(
        preview["result"]["files"],
        json!([{"file": "src/api.rs", "edits": 1}, {"file": SERVICE, "edits": 3}])
    );
    fixture.apply(&preview);
    assert_eq!(
        fixture.text(SERVICE),
        service.replace("fn load(", "fn fetch(")
    );
    assert_eq!(fixture.text("src/api.rs"), api.replace(".load(", ".fetch("));
    assert_eq!(fixture.text("tests/service.rs"), tests);
    fixture.cargo("test");
}

#[test]
fn a_rename_that_cannot_be_trusted_is_refused() {
    let fixture = Fixture::cold();
    let digests = fixture.digests();
    let error = fixture
        .rename(&["UserService/create", "1x"])
        .refused(5, "rename_refused");
    assert!(error["message"].as_str().unwrap().contains("1x"));

    let implementation = ["impl UserService", "Users", "--file", SERVICE];
    let error = fixture.rename(&implementation).refused(5, "rename_refused");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("name the type instead"), "{message}");

    // The server renames the file along with the module.
    let module = ["crlf", "windows", "--file", "src/lib.rs"];
    let error = fixture.rename(&module).refused(5, "mutation_refused");
    assert_eq!(error["backend"]["code"], "unexpected_target");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("a module that has its own file, is not supported"),
        "{message}"
    );

    // The server does not list the callers of the trait's method as references of its implementation.
    let load = [
        "impl Repository for UserService/load",
        "fetch",
        "--file",
        SERVICE,
    ];
    let error = fixture.rename(&load);
    let error = error.refused(5, "mutation_refused");
    assert_eq!(error["backend"]["code"], "unexpected_target");
    let unexpected = error["backend"]["data"]["unexpected"].as_array().unwrap();
    assert!(Path::new(unexpected[0].as_str().unwrap()).ends_with("src/api.rs"));
    assert_eq!(unexpected.len(), 1);
    fixture
        .scia(&["rename", "UserService/create"])
        .refused(2, "invalid_arguments");
    assert_eq!(fixture.previews().len(), 0);
    assert_eq!(fixture.digests(), digests);

    let preview = fixture.rename(&["UserService/create", "enrol"]).ok();
    let mine = format!("{}// mine\n", fixture_text("tests/service.rs"));
    fixture.write("tests/service.rs", &mine);
    let digests = fixture.digests();
    let error = fixture.scia(&["apply", id(&preview)]);
    let error = error.refused(5, "mutation_refused");
    assert_eq!(error["backend"]["code"], "preview_stale");
    assert_eq!(fixture.digests(), digests);
}

#[test]
fn a_long_diff_is_cut_and_shown_whole_by_the_command_it_names() {
    let fixture = Fixture::cold();
    let limit = ["--max-output-bytes", "1024"];
    let cut = fixture.rename(&[&["UserService/create", "enrol"], &limit[..]].concat());
    assert!(cut.stdout().len() <= 1024);
    let cut = cut.ok();
    assert_eq!(cut["result"]["diffTruncated"], true);
    let warnings = cut["meta"]["warnings"].as_array().unwrap();
    let warning = warnings
        .iter()
        .find(|warning| warning["code"] == "diff_truncated")
        .unwrap();
    let command = warning["message"].as_str().unwrap().split('`').nth(1);
    let words: Vec<&str> = command.unwrap().split(' ').skip(1).collect();
    let whole = fixture.scia(&words).ok();
    let (kept, diff) = (&cut["result"]["diff"], &whole["result"]["diff"]);
    let (kept, diff) = (kept.as_str().unwrap(), diff.as_str().unwrap());
    assert!(diff.starts_with(kept) && kept.len() < diff.len());
    assert!(diff.contains("+++ tests/service.rs"));
}

#[test]
fn a_preview_of_another_workspace_is_refused() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator];
    let preview = fixture.edit(&replace, NEW_CREATE).ok();
    let other = fixture.path("other");
    copy(&source(), &other);
    std::fs::create_dir(other.join(".git")).unwrap();
    let digests = fixture.digests();
    let mut others = BTreeMap::new();
    digest_files(&other, &mut others);
    for command in [
        &["preview", "show"][..],
        &["preview", "discard"],
        &["apply"],
    ] {
        let error = fixture.scia_in(&other, &[command, &[id(&preview)]].concat());
        let error = error.refused(5, "mutation_refused");
        assert_eq!(error["backend"]["code"], "preview_foreign", "{command:?}");
    }
    let mut after = BTreeMap::new();
    digest_files(&other, &mut after);
    assert_eq!(after, others);
    assert_eq!(fixture.digests(), digests);

    let discarded = fixture.scia(&["preview", "discard", id(&preview)]).ok();
    assert_eq!(
        discarded["result"],
        json!({"previewId": id(&preview), "discarded": true})
    );
    let error = fixture.scia(&["apply", id(&preview)]);
    let error = error.refused(5, "mutation_refused");
    assert_eq!(error["backend"]["code"], "preview_unknown");
    assert_eq!(fixture.digests(), digests);
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_workspace_is_never_written_through() {
    let fixture = Fixture::cold();
    let digests = fixture.digests();
    let digest = format!("sha256:{}", digest(&fixture.path("outside.rs")));
    let locator = json!({
        "workspace": canonical(&fixture.workspace()).unwrap(),
        "file": "link.rs",
        "startByte": 0,
        "endByte": 15,
        "digest": digest,
    });
    let locator = locator.to_string();
    let outside = ["outside", "--file", "link.rs"];
    for proof in [
        &[&outside[..], &["--expected-digest", &digest]].concat(),
        &["--locator", locator.as_str()][..],
    ] {
        for command in [&["replace"][..], &["insert", "--after"]] {
            fixture
                .edit(&[command, proof].concat(), "fn mine() {}")
                .refused(5, "outside_workspace");
        }
    }
    fixture
        .scia(&["rename", "outside", "mine", "--file", "link.rs"])
        .refused(5, "outside_workspace");
    assert_eq!(fixture.digests(), digests);
}

/// A function that `count` files use, one use in each.
fn widely_used(workspace: &Path, count: usize) {
    let many = workspace.join("src/many");
    std::fs::create_dir(&many).unwrap();
    let mut modules = "pub fn widely_used() -> u32 {\n    1\n}\n".to_owned();
    for number in 0..count {
        modules.push_str(&format!("pub mod m{number};\n"));
        let user = "pub fn user() -> u32 {\n    super::widely_used()\n}\n";
        std::fs::write(many.join(format!("m{number}.rs")), user).unwrap();
    }
    std::fs::write(workspace.join("src/many.rs"), modules).unwrap();
    let library = workspace.join("src/lib.rs");
    let text = std::fs::read_to_string(&library).unwrap();
    std::fs::write(library, format!("{text}pub mod many;\n")).unwrap();
}

/// How many files of `widely_used` hold `text`.
fn users_with(fixture: &Fixture, text: &str) -> usize {
    let users = std::fs::read_dir(fixture.workspace().join("src/many")).unwrap();
    users
        .map(|user| std::fs::read_to_string(user.unwrap().path()).unwrap())
        .filter(|user| user.contains(text))
        .count()
}

/// scia does not connect again by itself: that nobody is turned away is the backend's promise.
#[test]
fn clients_that_start_together_share_one_owner() {
    let fixture = Fixture::cold();
    let workspace = fixture.workspace();
    let clients: Vec<_> = (0..8)
        .map(|_| {
            let mut scia = fixture.command(&workspace, &["find", "UserService"]);
            scia.spawn().unwrap()
        })
        .collect();
    for client in clients {
        let output = client.wait_with_output().unwrap();
        let passed_on = false;
        let answer = Ran { output, passed_on }.ok();
        let items = answer["result"]["items"].as_array().unwrap();
        assert!(
            items.iter().any(|item| item["path"] == "UserService"),
            "{answer}"
        );
    }
    assert_eq!(fixture.generations().len(), 1);
}

/// `src/service.rs` after `count` edits of `UserService/create`. Each adds a use of `labelled` and with it a line, so
/// an answer tells which of these texts it is about. Every second one has an error.
fn service_after(count: usize) -> String {
    let old = fixture_text(SERVICE);
    let create = definition(&old, "pub fn create(&mut self, name", "    ");
    let more = "        let _ = labelled(\"🚀\", name, 0);\n".repeat(count);
    let error = ["", "        let _: u32 = \"🦀\";\n"][count % 2];
    let body = "        self.created += 1;\n";
    old.replace(
        create,
        &create.replace(body, &format!("{more}{error}{body}")),
    )
}

/// The questions about `UserService/create`, each with what its answer has to say while the file holds `text`.
fn truths(text: &str) -> [(&'static [&'static str], Value); 4] {
    let create = definition(text, "pub fn create(&mut self, name", "    ");
    let start = text.find(create).unwrap();
    let line = |at: usize| text[..at].matches('\n').count() + 1;
    let lines = [line(start), line(start + create.len())];
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(text)));
    let spots_of = |needle: &str, name: &str| -> Vec<String> {
        let numbered = text.lines().enumerate();
        let uses = numbered.filter(|(_, line)| line.contains(needle) && !line.contains("fn "));
        uses.map(|(number, line)| {
            let at = line.find(needle).unwrap() + needle.find(name).unwrap();
            let column = line[..at].chars().count() + 1;
            format!("{SERVICE}:{}:{column}", number + 1)
        })
        .collect()
    };
    [
        (
            &["find", "UserService/create"],
            json!([[lines[0], lines[1], digest]]),
        ),
        (
            &["read", "UserService/create"],
            json!([lines[0], lines[1], digest, create]),
        ),
        (&["refs", "labelled"], json!(spots_of("labelled(", "l"))),
        (
            &["diagnostics", "--file", SERVICE],
            json!(spots_of("= \"🦀\"", "\"")),
        ),
    ]
}

/// What an answer says, in the form of `truths`.
fn said(answer: &Value) -> Value {
    let result = &answer["result"];
    let found = |item: &Value| {
        let digest = &item["locator"]["digest"];
        json!([item["startLine"], item["endLine"], digest])
    };
    match answer["command"].as_str().unwrap() {
        "find" => result["items"]
            .as_array()
            .unwrap()
            .iter()
            // `created` begins with the name too.
            .filter(|item| item["match"] == "exact")
            .map(found)
            .collect(),
        "read" => {
            let mut said = found(result);
            said.as_array_mut().unwrap().push(result["source"].clone());
            said
        }
        _ => json!(spots(&result["items"])),
    }
}

/// Replaces `UserService/create` by what it is in `text`.
fn edit_create(fixture: &Fixture, text: &str) {
    let create = definition(text, "pub fn create(&mut self, name", "    ");
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator];
    fixture.apply(&fixture.edit(&replace, create).ok());
    assert_eq!(fixture.text(SERVICE), text);
}

/// Every command is a client of its own, so what one of them knows cannot help the next.
#[test]
fn a_client_sees_what_another_client_or_program_wrote() {
    let fixture = Fixture::start();
    for (count, by_scia) in [(0, false), (1, true), (2, true), (3, false), (4, false)] {
        let text = service_after(count);
        if by_scia {
            edit_create(&fixture, &text);
        } else {
            fixture.write(SERVICE, &text);
        }
        for (question, truth) in truths(&text) {
            let answer = fixture.scia(question).ok();
            assert_eq!(said(&answer), truth, "{question:?} after edit {count}");
        }
    }
    assert_eq!(fixture.generations().len(), 1);
}

#[test]
fn what_a_client_prepared_before_another_clients_apply_is_refused() {
    let fixture = Fixture::start();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator];
    let one_file = fixture.edit(&replace, NEW_CREATE).ok();
    let many_files = fixture.rename(&["UserService/create", "enrol"]).ok();

    // The other client leaves `create` its bytes and its place, and the server knows the new text.
    let other = fixture.locator("never_called", SERVICE);
    let text = "#[allow(dead_code)]\nfn never_called() -> u32 {\n    43\n}";
    let edit = fixture.edit(&["replace", "--locator", &other], text);
    fixture.apply(&edit.ok());
    let digests = fixture.digests();

    fixture
        .edit(&replace, NEW_CREATE)
        .refused(5, "stale_locator");
    for preview in [&one_file, &many_files] {
        let error = fixture.scia(&["apply", id(preview)]);
        let error = error.refused(5, "mutation_refused");
        assert_eq!(error["backend"]["code"], "preview_stale");
    }
    assert_eq!(fixture.digests(), digests);
}

/// Whether the server learns of the write by itself depends on the file system, see `docs/backend-contract.md`.
#[test]
fn a_write_to_a_file_nobody_opened_is_found_or_not_ruled_out() {
    let fixture = Fixture::start();
    let old = uses_of_create();
    let refs = || fixture.scia(&["refs", "UserService/create"]).ok();
    assert_eq!(spots(&refs()["result"]["items"]), old);

    let api = "src/api.rs";
    let more =
        "pub fn again(users: &mut UserService) -> String {\n    users.create(\"again\")\n}\n";
    let text = format!("{}\n{more}", fixture_text(api));
    fixture.write(api, &text);
    let mut new = old.to_vec();
    let at = position(&text, "users.create(\"again\")", "create");
    new.insert(1, format!("{api}:{at}"));

    let answer = refs();
    let told = spots(&answer["result"]["items"]);
    assert!(told == new || told == old, "{answer}");
    assert_ne!(answer["meta"]["completeness"], "complete", "{answer}");
    let found = fixture.scia(&["find", "again"]).ok();
    let known = found["result"]["items"] != json!([]);
    assert!(
        known || found["meta"]["completeness"] != "complete",
        "{found}"
    );

    fixture.scia(&["outline", api]).ok();
    assert_eq!(spots(&refs()["result"]["items"]), new);
    let found = fixture.scia(&["find", "again"]).ok();
    assert_eq!(places(&found["result"]["items"]), ["again src/api.rs:11"]);
}

#[test]
fn answers_during_applies_are_about_one_state_of_the_file() {
    const EDITS: usize = 6;
    let fixture = Fixture::start();
    let texts: Vec<_> = (0..=EDITS).map(service_after).collect();
    let truths: Vec<_> = texts.iter().map(|text| truths(text)).collect();
    let applied = AtomicUsize::new(0);
    let answers = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let writer = Arc::new(scope.spawn(|| {
            for (count, text) in texts.iter().enumerate().skip(1) {
                // Else a fast writer is done before the readers have begun.
                let enough = answers.load(Ordering::SeqCst) + 4;
                let limit = Instant::now() + Duration::from_secs(60);
                while answers.load(Ordering::SeqCst) < enough {
                    assert!(Instant::now() < limit, "the readers get no answers");
                    std::thread::sleep(Duration::from_millis(1));
                }
                edit_create(&fixture, text);
                applied.store(count, Ordering::SeqCst);
            }
        }));
        let (fixture, truths) = (&fixture, &truths);
        let (applied, answers) = (&applied, &answers);
        for question in 0..4 {
            let writer = Arc::clone(&writer);
            scope.spawn(move || {
                while !writer.is_finished() {
                    // An apply that ended before the question was asked is no news any more.
                    let oldest = applied.load(Ordering::SeqCst);
                    let ran = fixture.scia(truths[0][question].0);
                    let answer = ran.json();
                    if answer["ok"] == false {
                        let retry = &answer["error"]["retry"];
                        assert!(retry == "safe" || retry == "after_change", "{answer}");
                        continue;
                    }
                    let said = said(&answer);
                    let mut possible = truths[oldest..].iter().map(|truths| &truths[question].1);
                    assert!(
                        possible.any(|truth| *truth == said),
                        "after {oldest} edits: {answer}"
                    );
                    answers.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    assert_eq!(fixture.text(SERVICE), texts[EDITS]);
}

#[test]
fn an_apply_writes_every_file_however_short_the_time_limit() {
    let fixture = Fixture::cold_with(|workspace| widely_used(workspace, 110));
    let preview = fixture.rename(&["widely_used", "renamed"]).ok();
    let started = Instant::now();
    let applied = fixture
        .scia(&["apply", id(&preview), "--timeout", "100ms"])
        .ok();
    // Else the limit and its two seconds of grace were never in the way, and this proves nothing: use more files.
    assert!(started.elapsed() > Duration::from_millis(2500));
    assert_eq!(applied["result"]["outcome"], "applied");
    assert_eq!(users_with(&fixture, "super::renamed()"), 110);
    assert!(fixture.text("src/many.rs").contains("fn renamed()"));
}

#[cfg(target_os = "linux")]
#[test]
fn an_answer_that_cannot_be_written_is_not_lost_in_silence() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator, "--stdin"];
    let full = |arguments: &[&str]| {
        let mut scia = fixture.command(&fixture.workspace(), arguments);
        let full = std::fs::File::options().write(true).open("/dev/full");
        let mut scia = scia.stdout(full.unwrap()).spawn().unwrap();
        let _ = scia.stdin.take().unwrap().write_all(NEW_CREATE.as_bytes());
        let output = scia.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(8), "{arguments:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.contains("the answer was lost"), "{stderr}");
        stderr
    };
    assert!(!full(&["version"]).contains("prv_"));
    let lost = full(&replace);
    let record = fixture.previews().remove(0);
    let preview = record.file_stem().unwrap().to_str().unwrap();
    assert!(lost.contains(preview), "{lost}");
    assert!(full(&["apply", preview]).contains(preview));
    assert!(fixture.text(SERVICE).contains(NEW_CREATE));
    // A refused apply has no receipt to name, but the caller still has to know which one it was.
    let unknown = format!("prv_{}", "0".repeat(32));
    assert!(full(&["apply", &unknown]).contains(&unknown));

    // Nobody reads a closed pipe, so there is nobody to tell.
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator, "--stdin"];
    let mut scia = fixture.command(&fixture.workspace(), &replace);
    let mut scia = scia.spawn().unwrap();
    drop(scia.stdout.take());
    drop(scia.stdin.take());
    let output = scia.wait_with_output().unwrap();
    assert_eq!((output.status.code(), output.stderr), (Some(2), vec![]));
}

/// Starts the apply, and kills it as soon as `reached` holds.
fn kill_apply(fixture: &Fixture, preview: &Value, reached: impl Fn() -> bool) {
    let mut apply = fixture.command(&fixture.workspace(), &["apply", id(preview)]);
    let mut apply = apply.spawn().unwrap();
    while !reached() {
        assert!(apply.try_wait().unwrap().is_none(), "the apply has ended");
        std::thread::sleep(Duration::from_millis(1));
    }
    apply.kill().unwrap();
    let ended = apply.wait().unwrap();
    assert_eq!(
        ended.code(),
        if cfg!(windows) { Some(1) } else { None },
        "the apply has ended before it was killed"
    );
}

#[cfg(unix)]
#[test]
fn an_apply_killed_before_it_wrote_needs_only_a_new_preview() {
    let fixture = Fixture::cold();
    let digests = fixture.digests();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator];
    let preview = fixture.edit(&replace, NEW_CREATE).ok();
    // The backend reads the journals after it has reserved the preview, and waits at this one.
    let journals = fixture.path("state/lspctl/mutation-v1/transactions");
    let journal = journals.join(format!("txn_{}.json", "0".repeat(32)));
    pipe(&journal);
    let record = fixture.previews().remove(0);
    let reserved = || std::fs::read_to_string(&record).unwrap();
    kill_apply(&fixture, &preview, || {
        reserved().contains("\"reserved\":true")
    });
    std::fs::remove_file(&journal).unwrap();

    let error = fixture.scia(&["apply", id(&preview)]);
    let error = error.refused(5, "mutation_refused");
    assert_eq!(error["backend"]["code"], "application_busy");
    assert_eq!(error["retry"], "after_change");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains(&format!("scia receipt show {}", id(&preview))));
    assert!(message.ends_with("then make a new preview"), "{message}");
    fixture
        .scia(&["receipt", "show", id(&preview)])
        .refused(5, "backend_blocked");
    let recovery = fixture.scia(&["recovery", "status"]).ok();
    assert_eq!(
        recovery["result"],
        json!({"required": false, "transactions": []})
    );
    assert_eq!(fixture.digests(), digests);
    fixture.apply(&fixture.edit(&replace, NEW_CREATE).ok());
}

#[test]
fn an_apply_killed_while_it_wrote_can_be_settled_as_it_advises() {
    let fixture = Fixture::cold_with(|workspace| widely_used(workspace, 60));
    let preview = fixture.rename(&["widely_used", "renamed"]).ok();
    kill_apply(&fixture, &preview, || users_with(&fixture, "renamed") >= 3);
    let written = users_with(&fixture, "renamed");
    assert!(written < 60);
    // The backend takes a file back only when it is the one it wrote. After a kill in the middle of one it does not
    // know; an edit makes that certain.
    let many = fixture.workspace().join("src/many");
    let user = std::fs::read_dir(&many)
        .unwrap()
        .map(|user| user.unwrap().path())
        .find(|user| std::fs::read_to_string(user).unwrap().contains("renamed"));
    let user = user.unwrap();
    std::fs::write(&user, "// mine\n").unwrap();

    let locator = fixture.locator("before", "edited.rs");
    let replace = ["replace", "--locator", &locator];
    let later = fixture.edit(&replace, "fn after() {}").ok();
    let error = fixture.scia(&["apply", id(&later)]);
    let error = error.refused(6, "recovery_required");
    let status = fixture.scia(&["recovery", "status"]).ok()["result"].take();
    assert_eq!(status["required"], true);
    let transaction = status["transactions"][0]["transactionId"].as_str().unwrap();
    let digest = status["transactions"][0]["manifestDigest"]
        .as_str()
        .unwrap();
    for (text, transaction, digest) in [
        (&error["message"], "TRANSACTION_ID", "DIGEST"),
        (&status["next"], transaction, digest),
    ] {
        let text = text.as_str().unwrap();
        for action in ["rollback", "accept-current"] {
            let command = format!(
                "`scia backend recovery {action} {transaction} --manifest-digest {digest}`"
            );
            assert!(text.contains(&command), "{text}");
        }
        assert!(text.contains("the user decides"), "{text}");
    }

    let settle = |action, digest| {
        let words = ["backend", "recovery", action, transaction];
        let ran = fixture.scia(&[&words[..], &["--manifest-digest", digest]].concat());
        let answer: Value = serde_json::from_str(ran.stdout()).unwrap();
        (answer, String::from_utf8(ran.output.stderr).unwrap())
    };
    let (refused, advice) = settle("rollback", digest);
    assert_eq!(refused["error"]["code"], "recovery_failed", "{refused}");
    assert_eq!(advice.lines().count(), 1);
    assert!(
        advice.contains("scia backend recovery accept-current"),
        "{advice}"
    );
    std::fs::write(&user, "// repaired\n").unwrap();
    let (refused, _) = settle("accept-current", digest);
    assert_eq!(refused["error"]["code"], "recovery_conflict", "{refused}");
    let status = fixture.scia(&["recovery", "status"]).ok()["result"].take();
    let digest = status["transactions"][0]["manifestDigest"]
        .as_str()
        .unwrap();
    let (accepted, advice) = settle("accept-current", digest);
    assert_eq!((&accepted["ok"], advice.as_str()), (&json!(true), ""));

    let status = fixture.scia(&["recovery", "status"]).ok();
    assert_eq!(
        status["result"],
        json!({"required": false, "transactions": []})
    );
    let again = fixture.edit(&replace, "fn after() {}").ok();
    fixture.apply(&again);
}

/// Whether the backend has recorded the end of every write it has begun, and has begun one.
#[cfg(target_os = "linux")]
fn all_writes_are_proven(workspace: &Path) -> bool {
    let entries = std::fs::read_dir(workspace).unwrap();
    let progress = entries
        .map(|entry| entry.unwrap().path().join("commit-progress.json"))
        .find(|progress| progress.exists());
    let Some(progress) = progress else {
        return false;
    };
    let progress: Value = serde_json::from_slice(&std::fs::read(progress).unwrap()).unwrap();
    let effects = progress["effects"].as_array().unwrap();
    !effects.is_empty() && effects.iter().all(|effect| !effect["after"].is_null())
}

/// Stops every thread of the process, or lets them run again.
#[cfg(target_os = "linux")]
fn pause(process: u32, paused: bool) {
    let signal = if paused { "-STOP" } else { "-CONT" };
    let sent = Command::new("kill")
        .args([signal, &process.to_string()])
        .status();
    assert!(sent.unwrap().success());
    let limit = Instant::now() + Duration::from_secs(60);
    let stopped = || {
        let tasks = std::fs::read_dir(format!("/proc/{process}/task")).unwrap();
        tasks.into_iter().all(|task| {
            // A thread may end between the list and the read.
            let status = std::fs::read_to_string(task.unwrap().path().join("status"));
            status.is_ok_and(|status| status.contains("State:\tT") || status.contains("State:\tZ"))
        })
    };
    // A signal is sent before it has an effect.
    while paused && !stopped() {
        assert!(Instant::now() < limit, "the process does not stop");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The kill has to fall between two files: in the middle of one the backend cannot prove what it wrote, and refuses.
#[cfg(target_os = "linux")]
#[test]
fn an_apply_killed_between_two_files_is_rolled_back() {
    let fixture = Fixture::cold_with(|workspace| widely_used(workspace, 60));
    let digests = fixture.digests();
    let rename = || fixture.rename(&["widely_used", "renamed"]).ok();
    let preview = rename();
    let workspace = fixture.workspace();
    let mut apply = fixture.command(&workspace, &["apply", id(&preview)]);
    let mut apply = apply.spawn().unwrap();
    let limit = Instant::now() + Duration::from_secs(60);
    let mut between = false;
    while !between {
        assert!(apply.try_wait().unwrap().is_none(), "the apply has ended");
        assert!(Instant::now() < limit, "never seen between two files");
        std::thread::sleep(Duration::from_millis(1));
        if users_with(&fixture, "renamed") >= 3 {
            pause(apply.id(), true);
            between = all_writes_are_proven(&workspace);
            pause(apply.id(), between);
        }
    }
    apply.kill().unwrap();
    assert_eq!(apply.wait().unwrap().code(), None);
    let written = users_with(&fixture, "renamed");
    assert!((3..60).contains(&written), "{written}");

    let status = fixture.scia(&["recovery", "status"]).ok()["result"].take();
    assert_eq!(status["required"], true);
    let transaction = &status["transactions"][0];
    let [transaction, digest] =
        ["transactionId", "manifestDigest"].map(|name| transaction[name].as_str().unwrap());
    let rollback = [
        "backend",
        "recovery",
        "rollback",
        transaction,
        "--manifest-digest",
        digest,
    ];
    assert!(
        status["next"]
            .as_str()
            .unwrap()
            .contains(&rollback.join(" "))
    );
    let answer: Value = serde_json::from_str(fixture.scia(&rollback).stdout()).unwrap();
    assert_eq!(answer["outcome"], "restored", "{answer}");
    // Nor is anything left of the copies the backend had made in the workspace.
    assert_eq!(fixture.digests(), digests);
    let status = fixture.scia(&["recovery", "status"]).ok();
    assert_eq!(
        status["result"],
        json!({"required": false, "transactions": []})
    );

    fixture.apply(&rename());
    assert_eq!(users_with(&fixture, "super::renamed()"), 60);
}

/// The backend waits without a limit for a record that is a pipe, as it would for a disk that does not answer.
#[cfg(unix)]
#[test]
fn a_command_that_writes_nothing_ends_at_its_time_limit() {
    let fixture = Fixture::cold();
    let locator = fixture.locator("UserService/create", SERVICE);
    let replace = ["replace", "--locator", &locator];
    let preview = fixture.edit(&replace, NEW_CREATE).ok();
    let record = fixture.previews().remove(0);
    std::fs::remove_file(&record).unwrap();
    pipe(&record);
    fixture
        .scia(&["preview", "show", id(&preview), "--timeout", "500ms"])
        .refused(4, "timeout");
}

#[cfg(unix)]
fn pipe(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(made.success());
}

/// `code` of each problem.
fn problems(doctor: &Value) -> Vec<&str> {
    let problems = doctor["problems"].as_array().unwrap();
    problems
        .iter()
        .map(|problem| problem["code"].as_str().unwrap())
        .collect()
}

fn configuration(executable: &str) -> String {
    format!(
        "version = 1\n\
         default_server = \"rust\"\n\
         routes = [{{ server = \"rust\", language_id = \"rust\", extensions = [\".rs\"] }}]\n\
         [servers.rust]\n\
         executable = {}\n",
        json!(executable)
    )
}

#[test]
fn an_answer_that_breaks_the_schema_is_noticed() {
    let fixture = Fixture::cold();
    let version = fixture.scia(&["version"]).ok();
    let mut more = version.clone();
    more["result"]["surprise"] = json!(1);
    assert!(follows_the_schema(&more).is_err());
    let mut less = version.clone();
    less["meta"].as_object_mut().unwrap().remove("completeness");
    assert!(follows_the_schema(&less).is_err());
    let refused = json!({"schemaVersion": 1, "ok": false, "command": null, "error": {"code": "c"}});
    assert!(follows_the_schema(&refused).is_err());
}

#[test]
fn schema_lists_the_commands_and_describes_one() {
    let fixture = Fixture::shared();
    let outside = fixture.path("state");
    let list = fixture.scia_in(&outside, &["schema"]).ok()["result"].take();
    let commands = list["commands"].as_array().unwrap();
    for name in ["find", "preview show", "skill install"] {
        assert!(
            commands.iter().any(|command| command["name"] == name),
            "{name}"
        );
        let words: Vec<&str> = [&["schema"][..], &name.split(' ').collect::<Vec<_>>()].concat();
        let one = fixture.scia_in(&outside, &words).ok()["result"].take();
        assert_eq!(one["command"], name);
    }
    fixture
        .scia_in(&outside, &["schema", "preview"])
        .refused(2, "invalid_arguments");

    // What an agent gets is enough to check an answer, without the file it came from.
    let find = fixture.scia_in(&outside, &["schema", "find"]).ok()["result"].take();
    let answer = &fixture.first;
    follows(&find["result"], "", &answer["result"]).unwrap();
    assert!(follows(&find["result"], "", &json!({"items": [{}]})).is_err());
    follows(&list["envelope"]["success"], "", answer).unwrap();
}

#[test]
fn doctor_without_configuration_gives_the_text_to_write() {
    let fixture = Fixture::cold();
    let config = fixture.path("config").join("lspctl").join("config.toml");
    std::fs::remove_file(&config).unwrap();
    let before = fixture.digests();
    // "no symbols" would be an answer, and nobody was asked.
    let asked = [
        &["find", "create"][..],
        &["read", "OrderService/create"],
        &["outline", "src/service.rs"],
        &["diagnostics", "--all"],
    ];
    for arguments in asked {
        let refused = fixture.scia(arguments).refused(4, "backend_unavailable");
        assert!(refused["message"].as_str().unwrap().contains("scia doctor"));
    }
    let doctor = fixture.doctor(&["--start"]);
    assert_eq!(doctor["ready"], false);
    assert_eq!(problems(&doctor), ["configuration_missing"]);
    let user = &doctor["config"]["user"];
    assert_eq!(Path::new(user["path"].as_str().unwrap()), config);
    assert_eq!(user["exists"], false);
    assert_eq!(fixture.digests(), before);
    assert!(!config.exists() && !fixture.has_owner_files());

    // The text works as it is, but for the executable where that was not found.
    let fix = doctor["problems"][0]["fix"].as_str().unwrap();
    let (place, text) = fix.split_once('\n').unwrap();
    assert!(place.contains(config.to_str().unwrap()));
    fixture.configure(&text.replace(
        "\"/path/to/rust-analyzer\"",
        &json!(rust_analyzer()).to_string(),
    ));
    let configured = fixture.doctor(&[]);
    assert_eq!(configured["ready"], true, "{configured}");
}

#[test]
fn doctor_names_each_problem_of_a_server_and_starts_none() {
    let fixture = Fixture::cold();
    let good = configuration(&rust_analyzer());
    let missing = configuration("/no/such/server");
    for (config, code, fix) in [
        (
            missing.as_str(),
            "server_executable_unavailable",
            "[servers.rust]",
        ),
        ("version = 1\n", "server_missing", "[servers.rust]"),
        (
            &good.replace("default_server = \"rust\"\n", ""),
            "default_server_missing",
            "default_server = \"rust\"",
        ),
        ("version = [\n", "invalid_configuration", "config.toml:1"),
        (
            &good.replace("routes", "# routes"),
            "route_missing",
            "routes",
        ),
    ] {
        fixture.configure(config);
        let doctor = fixture.doctor(&[]);
        assert_eq!(problems(&doctor), [code], "{doctor}");
        let given = doctor["problems"][0]["fix"].as_str().unwrap();
        assert!(given.contains(fix), "{given}");
        assert_eq!(doctor["ready"], code == "route_missing", "{doctor}");
    }
    fixture.configure(&missing);
    let doctor = fixture.doctor(&["--start"]);
    assert_eq!(
        doctor["servers"],
        json!([{
            "name": "rust",
            "default": true,
            "extensions": [".rs"],
            "executable": null,
            "refusal": "server_executable_unavailable",
        }])
    );
    assert!(doctor.get("capabilities").is_none());
    fixture.configure(&good);
    let doctor = fixture.doctor(&["--server", "python"]);
    assert_eq!(
        (problems(&doctor), &doctor["ready"]),
        (vec!["server_unknown"], &json!(false))
    );
    assert!(!fixture.has_owner_files());
}

#[cfg(unix)]
#[test]
fn doctor_knows_rustups_proxy_behind_its_symlink() {
    let fixture = Fixture::cold();
    std::fs::write(fixture.path("rustup"), "").unwrap();
    let link = fixture.path("rust-analyzer");
    std::os::unix::fs::symlink(fixture.path("rustup"), &link).unwrap();
    fixture.configure(&configuration(link.to_str().unwrap()));
    let doctor = fixture.doctor(&["--start"]);
    assert_eq!(doctor["ready"], false);
    assert_eq!(problems(&doctor), ["executable_is_proxy"]);
    let fix = doctor["problems"][0]["fix"].as_str().unwrap();
    assert!(fix.contains("`rustup which rust-analyzer`"), "{fix}");
    assert!(!fixture.has_owner_files());
}

#[test]
fn doctor_leaves_the_trust_in_a_project_to_the_user() {
    let fixture = Fixture::cold();
    fixture.write(".lspctl.toml", "version = 1\n[servers.rust]\nargs = []\n");
    let doctor = fixture.doctor(&["--start"]);
    assert_eq!(doctor["ready"], false);
    assert_eq!(problems(&doctor), ["project_trust_required"]);
    assert_eq!(doctor["config"]["project"]["exists"], true);
    let fix = doctor["problems"][0]["fix"].as_str().unwrap();
    let words = fix.split(' ').map(|word| word.trim_matches('\''));
    let words: Vec<&str> = words.collect();
    assert_eq!(words[..4], ["scia", "backend", "trust", "grant"]);
    assert!(!fixture.has_owner_files());
    // Still refused: doctor has not granted it.
    assert_eq!(problems(&fixture.doctor(&[])), ["project_trust_required"]);

    let output = Command::new(env!("CARGO_BIN_EXE_scia"))
        .args(&words[1..])
        .envs(fixture.directories())
        .output()
        .unwrap();
    assert!(output.status.success(), "{fix}");
    assert_eq!(fixture.doctor(&[])["ready"], true);
}

#[test]
fn doctor_starts_the_server_only_when_asked() {
    let fixture = Fixture::cold();
    let cold = fixture.doctor(&[]);
    assert_eq!((&cold["ready"], problems(&cold)), (&json!(true), vec![]));
    assert_eq!(cold["servers"][0]["executable"], json!(rust_analyzer()));
    assert_eq!(cold["sessions"], json!([]));
    assert_eq!(cold["recoveryRequired"], false);
    assert!(cold.get("capabilities").is_none() && !fixture.has_owner_files());

    let answer = fixture.scia(&["doctor", "--start"]).ok();
    let warm = &answer["result"];
    assert_eq!(warm["ready"], true);
    assert_eq!(answer["meta"]["warnings"], json!([]));
    assert_eq!(warm["capabilities"]["rename"], true);
    assert!(fixture.has_owner_files());
    assert_eq!(warm["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(
        (
            &warm["sessions"][0]["server"],
            &warm["sessions"][0]["indexing"]
        ),
        (&json!("rust"), &json!(false))
    );
    // The index is there: the next command finds everything at once.
    let found = fixture.scia(&["find", "create", "--timings"]).ok();
    assert_eq!(places(&found["result"]["items"]), BOTH_CREATE);
    assert_eq!(found["meta"]["timings"]["waitedForIndexMs"], 0);

    let compact = fixture.scia(&["doctor", "--format", "compact"]);
    let lines: Vec<&str> = compact.stdout().lines().collect();
    assert_eq!((compact.exit(), lines.len(), lines[0]), (0, 2, "ready"));
    assert!(lines[1].starts_with("server rust  default  "));
}

#[test]
fn a_pending_recovery_is_not_ready() {
    let fixture = Fixture::cold();
    // The backend counts a record it cannot read as one to recover.
    let records = fixture.path("state/lspctl/mutation-v1/transactions");
    std::fs::create_dir_all(&records).unwrap();
    let record = records.join(format!("txn_{}.json", "0".repeat(32)));
    std::fs::write(record, "{").unwrap();
    let doctor = fixture.doctor(&[]);
    assert_eq!(
        (&doctor["ready"], &doctor["recoveryRequired"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(problems(&doctor), ["recovery_required"]);
    // The backend refuses both recovery commands while the record is there, so naming them would lead nowhere.
    let status = fixture.scia(&["recovery", "status"]).ok()["result"].take();
    let next = status["next"].as_str().unwrap();
    assert!(
        next.contains("`record`") && !next.contains("rollback"),
        "{next}"
    );
}

#[test]
fn a_server_that_does_not_start_is_a_problem_and_not_a_failure() {
    let fixture = Fixture::cold();
    let no_server = canonical(Path::new(env!("CARGO_BIN_EXE_scia"))).unwrap();
    fixture.configure(&configuration(no_server.to_str().unwrap()));
    let doctor = fixture.doctor(&["--start"]);
    assert_eq!(doctor["ready"], false);
    assert_eq!(problems(&doctor), ["initialization_failed"]);
}

#[test]
fn doctor_works_outside_git_and_starts_nothing_there() {
    let fixture = Fixture::cold();
    let outside = fixture.path("home");
    std::fs::create_dir_all(&outside).unwrap();
    let answer = fixture.scia_in(&outside, &["doctor", "--start"]).ok();
    let doctor = &answer["result"];
    assert_eq!(answer["workspace"], json!(canonical(&outside).unwrap()));
    assert_eq!(problems(doctor), ["workspace_not_found"]);
    assert_eq!(doctor["ready"], false);
    assert!(!fixture.has_owner_files());
    fixture
        .scia(&["doctor", "--workspace", "/no/such/directory"])
        .refused(2, "workspace_not_found");
}

const SKILL_FILES: [&str; 3] = ["SKILL.md", "QUERYING.md", "EDITING.md"];

fn actions(installed: &Value) -> Vec<&str> {
    let files = installed["result"]["files"].as_array().unwrap();
    let names: Vec<_> = files.iter().map(|file| &file["file"]).collect();
    assert_eq!(names, SKILL_FILES);
    files
        .iter()
        .map(|file| file["action"].as_str().unwrap())
        .collect()
}

#[test]
fn the_skill_goes_where_each_client_looks() {
    let fixture = Fixture::cold();
    let elsewhere = fixture.path("elsewhere");
    let moved = |name| [(name, elsewhere.as_path())];
    let none: [(&str, &Path); 0] = [];
    for (arguments, variables, directory) in [
        (&["claude"][..], &none[..], "workspace/.claude/skills/scia"),
        (&["opencode"], &none, "workspace/.opencode/skills/scia"),
        (&["claude", "--user"], &none, "home/.claude/skills/scia"),
        (
            &["opencode", "--user"],
            &none,
            "home/.config/opencode/skills/scia",
        ),
        (
            &["claude", "--user"],
            &moved("CLAUDE_CONFIG_DIR"),
            "elsewhere/skills/scia",
        ),
        (
            &["opencode", "--user"],
            &moved("XDG_CONFIG_HOME"),
            "elsewhere/opencode/skills/scia",
        ),
    ] {
        let first = fixture.install(arguments, variables).ok();
        assert_eq!(actions(&first), ["written"; 3]);
        let directory = canonical(fixture.directory.path()).unwrap().join(directory);
        let told = Path::new(first["result"]["directory"].as_str().unwrap());
        assert_eq!(canonical(told).unwrap(), directory);
        let mut present: Vec<String> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        present.sort();
        assert_eq!(
            present,
            [".scia-skill.json", "EDITING.md", "QUERYING.md", "SKILL.md"]
        );
        for file in SKILL_FILES {
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/scia");
            assert_eq!(digest(&directory.join(file)), digest(&source.join(file)));
        }
        let second = fixture.install(arguments, variables).ok();
        assert_eq!(actions(&second), ["unchanged"; 3]);
    }
}

#[test]
fn a_skill_file_the_user_changed_is_kept() {
    let fixture = Fixture::cold();
    fixture.install(&["claude"], &[]).ok();
    let directory = fixture.workspace().join(".claude/skills/scia");
    let (skill, editing) = (directory.join("SKILL.md"), directory.join("EDITING.md"));
    std::fs::write(&skill, "mine").unwrap();
    std::fs::remove_file(&editing).unwrap();
    let before = fixture.digests();
    let error = fixture
        .install(&["claude"], &[])
        .refused(5, "skill_modified");
    assert_eq!(error["data"]["files"], json!(["SKILL.md"]));
    // The missing file is not written either.
    assert_eq!(fixture.digests(), before);

    let forced = fixture.install(&["claude", "--force"], &[]).ok();
    assert_eq!(actions(&forced), ["written", "unchanged", "written"]);
    assert_ne!(std::fs::read_to_string(&skill).unwrap(), "mine");

    // One that scia installed, by what the manifest tells, is replaced by the text of this version.
    let old = "an older text";
    std::fs::write(&skill, old).unwrap();
    let manifest = directory.join(".scia-skill.json");
    let mut recorded: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest).unwrap()).unwrap();
    recorded["files"]["SKILL.md"] = json!(format!("sha256:{}", digest(&skill)));
    std::fs::write(&manifest, recorded.to_string()).unwrap();
    let updated = fixture.install(&["claude"], &[]).ok();
    assert_eq!(actions(&updated), ["written", "unchanged", "unchanged"]);

    // Without the manifest nothing vouches for it.
    std::fs::write(&skill, old).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    fixture
        .install(&["claude"], &[])
        .refused(5, "skill_modified");
    assert_eq!(std::fs::read_to_string(&skill).unwrap(), old);
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_project_is_not_followed() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::cold();
    let outside = fixture.path("shared");
    std::fs::create_dir_all(&outside).unwrap();
    let claude = fixture.workspace().join(".claude");
    symlink(&outside, &claude).unwrap();
    for arguments in [&["claude"][..], &["claude", "--force"]] {
        fixture
            .install(arguments, &[])
            .refused(5, "outside_workspace");
    }
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    std::fs::remove_file(&claude).unwrap();
    let directory = claude.join("skills/scia");
    std::fs::create_dir_all(&directory).unwrap();
    symlink(fixture.path("outside.rs"), directory.join("SKILL.md")).unwrap();
    fixture
        .install(&["claude", "--force"], &[])
        .refused(5, "outside_workspace");
    assert_eq!(
        std::fs::read_to_string(fixture.path("outside.rs")).unwrap(),
        "fn outside() {}\n"
    );
}

#[test]
fn a_flag_that_a_macro_writes_and_a_getter_are_asked_about_by_name() {
    let fixture = Fixture::cold_with(|workspace| {
        let text = "\
macro_rules! same {
    ($($all:tt)*) => { $($all)* };
}
pub struct Flag(pub u8);
same! {
impl Flag {
    pub const MADE: Flag = Flag(1);
}
}
pub struct Both {
    width: u8,
}
impl Both {
    pub fn width(&self) -> u8 {
        self.width
    }
}
pub fn uses(both: &Both) -> u8 {
    Flag::MADE.0 + both.width()
}
macro_rules! maker {
    ($name:ident) => {
        impl $name {
            pub fn made_up() {}
        }
    };
}
maker!(Both);
pub fn more() {
    Both::made_up()
}
";
        std::fs::write(workspace.join("src/crlf.rs"), text).unwrap();
    });
    let lines = |arguments: &[&str]| -> Vec<u64> {
        let answer = fixture.scia(&[&["refs"], arguments].concat()).ok();
        let items = answer["result"]["items"].as_array().unwrap().iter();
        items.map(|item| item["line"].as_u64().unwrap()).collect()
    };
    assert_eq!(lines(&["Flag/MADE"]), [19]);
    assert_eq!(lines(&["Both::width("]), [19]);
    assert_eq!(lines(&["Both/width()"]), [19]);
    let either = fixture.scia(&["refs", "Both/width"]);
    either.refused(3, "ambiguous_symbol");
    // The server has only the place of the macro's call for it, and knows nothing of what a longer path names.
    for unknown in ["Both/made_up", "Wrong/Flag/MADE", "/MADE", "/uses/MADE"] {
        let refused = fixture.scia(&["refs", unknown]);
        refused.refused(3, "symbol_not_found");
    }
    let other = fixture.scia(&["read", "uses", "--kind", "struct"]);
    let other = other.refused(3, "symbol_not_found");
    assert!(!other["message"].as_str().unwrap().contains("macro"));
    // The text of the definition is not known.
    let read = fixture.scia(&["read", "Flag/MADE"]);
    let read = read.refused(3, "symbol_not_found");
    let message = read["message"].as_str().unwrap();
    assert!(
        message.contains("src/crlf.rs, line 7, column 15"),
        "{message}"
    );
}

#[test]
fn several_symbols_are_answered_as_each_alone() {
    let fixture = Fixture::shared();
    let names = [
        "UserService/create",
        "OrderService(",
        "NoSuchThing",
        "create",
    ];
    // As in a text search, and one of them twice.
    let asked = "UserService/create\\|OrderService\\(|NoSuchThing|create||OrderService()";
    for more in [
        &[][..],
        &["--count"],
        &["--in", "src/api.rs"],
        &["--limit", "1"],
    ] {
        let answer = fixture.scia(&[&["refs", asked], more].concat()).ok();
        let groups = answer["result"]["symbols"].as_array().unwrap();
        let of: Vec<&Value> = groups.iter().map(|group| &group["symbol"]).collect();
        assert_eq!(of, names);
        for (group, name) in groups.iter().zip(names) {
            let alone = fixture.scia(&[&["refs", name], more].concat());
            if group["status"] == "failed" {
                let code = group["error"]["code"].as_str().unwrap();
                let refused = alone.refused(3, code);
                assert_eq!(group["error"]["candidates"], refused["data"]["candidates"]);
                continue;
            }
            let alone = alone.ok();
            assert_eq!(group["refs"], alone["result"], "{name} {more:?}");
            assert_eq!(group["meta"]["completeness"], alone["meta"]["completeness"]);
        }
        let failed: Vec<bool> = groups
            .iter()
            .map(|group| group["status"] == "failed")
            .collect();
        assert_eq!(failed, [false, false, true, true]);
        assert_eq!(answer["meta"]["completeness"], "partial");
        assert_eq!(answer["meta"]["warnings"][0]["code"], "symbols_failed");
    }

    for more in [
        &[][..],
        &["--source", "--refs", "1", "--diagnostics"],
        &["--count"],
    ] {
        let answer = fixture.scia(&[&["inspect", asked], more].concat()).ok();
        let groups = answer["result"]["symbols"].as_array().unwrap();
        for (group, name) in groups.iter().zip(names) {
            let alone = fixture.scia(&[&["inspect", name], more].concat());
            if group["status"] == "failed" {
                let code = group["error"]["code"].as_str().unwrap();
                alone.refused(3, code);
                continue;
            }
            let alone = alone.ok()["result"].take();
            for part in ["target", "source", "refs", "diagnostics"] {
                assert_eq!(group[part], alone[part], "{name} {more:?}");
            }
        }
        let of: Vec<&Value> = groups.iter().map(|group| &group["symbol"]).collect();
        assert_eq!(of, names);
    }
    for command in ["read", "calls", "definition", "hover"] {
        let refused = fixture.scia(&[command, "UserService|OrderService"]);
        let refused = refused.refused(2, "invalid_arguments");
        let message = refused["message"].as_str().unwrap();
        assert!(message.contains("`inspect`"), "{message}");
    }

    let none = fixture.scia(&["refs", "NoSuchThing|create"]);
    let none = none.refused(3, "symbols_failed");
    assert!(
        none["data"]["candidates"].as_array().unwrap().len() > 1,
        "{none}"
    );
    let same = fixture.scia(&["refs", "NoSuchThing|NorThis"]);
    same.refused(3, "symbol_not_found");
    let many: Vec<String> = (0..21).map(|number| format!("a{number}")).collect();
    for refused in [
        &["refs", "|"][..],
        &["refs", "a|b", "--offset", "100"],
        &["find", "create|labelled"],
        &["find", "a|b", "--workspace", ".", "--workspace", "src"],
        &["refs", &many.join("|")],
        &["inspect", &many.join("|")],
    ] {
        fixture.scia(refused).refused(2, "invalid_arguments");
    }
}

/// What the hook of a client gets for this call.
#[test]
fn an_agent_is_told_of_refs_after_a_text_search_and_not_for_ever() {
    let fixture = Fixture::cold();
    let runtime = fixture.path("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let asked_with = std::cell::Cell::new("Bash");
    let hint = |agent: Option<&str>, command: &str, output: &str| -> Value {
        let mut input = json!({
            "session_id": "s",
            "cwd": fixture.workspace(),
            "hook_event_name": "PostToolUse",
            "tool_name": asked_with.get(),
            "tool_input": {"command": command},
            "tool_response": {"stdout": output},
        });
        if let Some(agent) = agent {
            input["agent_id"] = json!(agent);
        }
        let mut scia = fixture
            .command(&fixture.workspace(), &["hint"])
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("CLAUDE_PROJECT_DIR", fixture.workspace())
            .spawn()
            .unwrap();
        write!(scia.stdin.take().unwrap(), "{input}").unwrap();
        let output = scia.wait_with_output().unwrap();
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        if output.stdout.is_empty() {
            return Value::Null;
        }
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let search = (
        "grep -rn OrderService src",
        "src/api.rs:1:use OrderService;\n",
    );
    assert_eq!(hint(None, "cat src/api.rs", search.1), Value::Null);
    for _ in 0..3 {
        let said = hint(None, search.0, search.1);
        let said = &said["hookSpecificOutput"];
        assert_eq!(said["hookEventName"], "PostToolUse");
        let text = said["additionalContext"].as_str().unwrap();
        assert!(
            text.contains(r#"`refs` with {"symbol": "OrderService"}"#),
            "{text}"
        );
    }
    assert_eq!(hint(None, search.0, search.1), Value::Null);
    // A subagent has not read what the one that started it was told.
    assert_ne!(hint(Some("a1"), search.0, search.1), Value::Null);

    // Who has asked scia is not reminded of it.
    asked_with.set("mcp__scia__refs");
    assert_eq!(hint(Some("a1"), "", ""), Value::Null);
    asked_with.set("Bash");
    assert_eq!(hint(Some("a1"), search.0, search.1), Value::Null);
    assert_eq!(hint(Some("a2"), "ls; scia refs create", ""), Value::Null);
    assert_eq!(hint(Some("a2"), search.0, search.1), Value::Null);
    assert_eq!(hint(Some("a3"), "ls scia", ""), Value::Null);
    assert_ne!(hint(Some("a3"), search.0, search.1), Value::Null);
}

#[test]
fn an_mcp_client_reads_renames_and_writes() {
    let fixture = Fixture::cold();
    // Where the client was opened. The files are those of the root all the same.
    let mut scia = fixture
        .command(&fixture.workspace().join("src"), &["mcp"])
        .spawn()
        .unwrap();
    let mut requests = scia.stdin.take().unwrap();
    let mut answers = BufReader::new(scia.stdout.take().unwrap()).lines();
    let mut ask = |method: &str, params: Value| -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params});
        writeln!(requests, "{request}").unwrap();
        let answer: Value = serde_json::from_str(&answers.next().unwrap().unwrap()).unwrap();
        assert_eq!(
            (&answer["id"], &answer["error"]),
            (&json!(7), &Value::Null),
            "{answer}"
        );
        answer["result"].clone()
    };
    let started = ask("initialize", json!({"protocolVersion": "2025-06-18"}));
    assert_eq!(started["serverInfo"]["name"], "scia");
    let told = started["instructions"].as_str().unwrap();
    let first = told.lines().next().unwrap();
    assert!(
        first.starts_with("**scia works in /") && first.contains("`.rs`"),
        "{first}"
    );
    let tools = ask("tools/list", json!({}));
    assert!(
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "refs")
    );

    let mut call = |tool: &str, arguments: Value| -> (String, Value) {
        let mut answer = ask("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = answer["content"][0]["text"].as_str().unwrap().to_owned();
        (text, answer["isError"].take())
    };
    let symbol = "OrderService/create";
    let (refs, failed) = call("refs", json!({"symbol": symbol}));
    assert_eq!(failed, false, "{refs}");
    assert!(refs.contains("orders.create()"), "{refs}");
    let elsewhere =
        json!({"symbol": symbol, "file": "src/service.rs", "workspace": fixture.workspace()});
    for given in [
        json!({"symbol": symbol, "file": "src/service.rs"}),
        elsewhere,
    ] {
        let (read, failed) = call("read", given);
        assert_eq!(failed, false, "{read}");
        assert!(read.contains("self.created"), "{read}");
    }
    let (missing, failed) = call("read", json!({"symbol": "NoSuchThing"}));
    assert_eq!(failed, true, "{missing}");
    assert!(missing.contains("symbol_not_found"), "{missing}");

    let before = fixture.digests();
    let (preview, failed) = call("rename", json!({"symbol": symbol, "new_name": "open"}));
    assert_eq!(failed, false, "{preview}");
    assert_eq!(fixture.digests(), before);
    let id = preview
        .split_whitespace()
        .find(|word| word.starts_with("prv_"));
    let (applied, failed) = call("apply", json!({"id": id.unwrap()}));
    assert_eq!(failed, false, "{applied}");
    assert!(fixture.text("tests/service.rs").contains("orders.open()"));

    // The client ends it by closing its input.
    drop(requests);
    assert!(scia.wait().unwrap().success());
}

#[test]
fn what_mcp_has_saved_is_counted_once_for_a_name_and_told() {
    let fixture = Fixture::cold();
    let gain = |arguments: &[&str]| fixture.scia(&[&["gain"], arguments].concat());
    let told = || gain(&["--format", "json"]).ok()["result"].take();
    assert_eq!(told()["questions"], 0);

    // The sizes of the answers of one session, and the places they rule out.
    let session = |client: &str, calls: &[(&str, Value)]| -> (usize, u64) {
        let mut scia = fixture
            .command(&fixture.workspace(), &["mcp"])
            .spawn()
            .unwrap();
        let mut requests = scia.stdin.take().unwrap();
        let mut answers = BufReader::new(scia.stdout.take().unwrap()).lines();
        let mut ask = |method: &str, params: Value| -> Value {
            let request = json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params});
            writeln!(requests, "{request}").unwrap();
            serde_json::from_str(&answers.next().unwrap().unwrap()).unwrap()
        };
        ask("initialize", json!({"clientInfo": {"name": client}}));
        ask("tools/list", json!({}));
        let (mut size, mut others) = (0, 0);
        for (tool, arguments) in calls {
            let answer = ask("tools/call", json!({"name": tool, "arguments": arguments}));
            let text = answer["result"]["content"][0]["text"].as_str().unwrap();
            size += text.len();
            others = others.max(scia::output::other_symbols(text));
        }
        drop(requests);
        assert!(scia.wait().unwrap().success());
        (size, others)
    };
    let search = |arguments: &[&str]| -> usize {
        let output = Command::new("git")
            .args(["grep", "--untracked", "-wIF"])
            .args(arguments)
            .current_dir(fixture.workspace())
            .output()
            .unwrap();
        output.stdout.len()
    };

    let (size, others) = session(
        "claude-code",
        &[
            (
                "refs",
                json!({"symbol": "UserService/create", "in": "src/api.rs"}),
            ),
            ("refs", json!({"symbol": "UserService/create"})),
            (
                "refs",
                json!({"symbol": "OrderService::create", "workspace": fixture.workspace()}),
            ),
            (
                "inspect",
                json!({"symbol": "UserService/create", "refs": 100}),
            ),
            ("refs", json!({"symbol": "NoSuch/create"})),
            ("refs", json!({"symbol": "NoSuch|OrderService"})),
        ],
    );
    let first = told();
    let whole = search(&["-n", "create"]) + search(&["-n", "OrderService"]);
    assert_eq!(first["questions"], 5, "{first}");
    assert_eq!(first["searchTokens"], whole / 4, "{first}");
    assert_eq!(first["answerTokens"], size / 4, "{first}");
    assert!(others > 0);
    assert_eq!(first["otherSymbols"], others, "{first}");
    let hot = first["descriptionTokens"].as_u64().unwrap();
    assert!((1_000..2_500).contains(&hot), "{first}");
    assert_eq!(first["projects"].as_array().unwrap().len(), 1, "{first}");

    // Another session, whose client loads every tool, and which asks only for numbers.
    session(
        "opencode",
        &[(
            "refs",
            json!({"symbol": "UserService/create", "count": true}),
        )],
    );
    let second = told();
    let both = whole + search(&["-c", "create"]);
    assert_eq!(second["searchTokens"], both / 4, "{second}");
    let all = second["descriptionTokens"].as_u64().unwrap() - hot;
    assert!(all > 4_000, "{second}");
    // One that looks up a tool reads it once.
    let read = ("read", json!({"symbol": "UserService/create"}));
    session("claude-code", &[read.clone(), read]);
    let third = told()["descriptionTokens"].as_u64().unwrap() - hot - all;
    assert!((hot + 100..hot + 400).contains(&third), "{hot} {third}");

    let line = String::from_utf8(gain(&["--line"]).output.stdout).unwrap();
    assert!(
        line.starts_with("scia: ") && line.lines().count() == 1,
        "{line}"
    );
    let kept = std::fs::read_to_string(fixture.path("state/scia/gain.json")).unwrap();
    assert!(!kept.contains("create"), "{kept}");
}

#[cfg(unix)]
#[test]
fn a_client_is_told_of_the_mcp_server_by_its_own_command() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::cold();
    let programs = fixture.path("programs");
    std::fs::create_dir(&programs).unwrap();
    let install = |arguments: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(["mcp", "install", "--target"])
            .args(arguments)
            .current_dir(fixture.workspace().join("src"))
            .env("PATH", &programs)
            .output()
            .unwrap();
        Ran {
            output,
            passed_on: false,
        }
    };
    let absent = install(&["claude"]).refused(4, "client_refused");
    let line = "claude mcp add --scope project scia -- scia mcp";
    assert!(absent["message"].as_str().unwrap().contains(line));

    let client = |name: &str, script: &str| {
        let path = programs.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    };
    client("claude", "echo \"$PWD $*\"");
    client("opencode", "echo \"$PWD $*\"");
    let root = canonical(&fixture.workspace()).unwrap();
    let project = |arguments: &str| format!("{} {arguments}", root.display());
    let said = |arguments: &[&str]| {
        let mut answer = install(arguments).ok();
        answer["result"]["said"].take()
    };
    assert_eq!(
        said(&["claude"]),
        project("mcp add --scope project scia -- scia mcp")
    );
    assert_eq!(said(&["opencode"]), project("mcp add scia -- scia mcp"));
    let ends = |said: Value, end: &str| said.as_str().unwrap().ends_with(end);
    assert!(ends(
        said(&["claude", "--user"]),
        " mcp add --scope user scia -- scia mcp"
    ));
    assert!(ends(
        said(&["opencode", "--user"]),
        " mcp add --global scia -- scia mcp"
    ));
    assert_eq!(
        said(&["opencode", "--repl"]),
        project("mcp add scia -- scia mcp --repl")
    );

    client("claude", "echo already there >&2; exit 1");
    let refused = install(&["claude"]).refused(4, "client_refused");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("already there")
    );
}

/// What `scia setup` answers in a home of its own, where only the given programs can be run.
#[cfg(unix)]
fn setup_in(home: &Path) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_scia"))
        .args(["setup", "--format", "json"])
        .current_dir(home)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("XDG_STATE_HOME", home.join("state"))
        .env("PATH", home.join("programs"))
        .output()
        .unwrap();
    let mut envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    envelope["result"].take()
}

#[cfg(unix)]
fn put_program(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = format!("#!/bin/sh\nPATH=/usr/bin:/bin\n{script}\n");
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn setup_that_fails_again_loses_nothing_that_worked() {
    let directory = tempfile::tempdir().unwrap();
    let home = canonical(directory.path()).unwrap();
    let program = |name: &str| home.join("programs").join(name);
    let toolchain = home.join("toolchain");
    let rust_analyzer = toolchain.join("bin/rust-analyzer");
    put_program(&rust_analyzer, "");
    let rustup = |added: &str| {
        let which = format!(
            "[ $1 = component ] && exit {added}; echo {}",
            rust_analyzer.display()
        );
        put_program(&program("rustup"), &which);
    };
    rustup("0");
    let npm = "[ $1 = ci ] || exit 0
for last; do :; done
rm -rf $last/node_modules; [ -e $HOME/offline ] && exit 1
mkdir -p $last/node_modules/.bin && cd $last/node_modules && touch .package-lock.json
for name in typescript-language-server svelteserver; do cp $0 .bin/$name; done";
    put_program(&program("npm"), npm);
    let config = home.join(".config/lspctl/config.toml");
    let text = || std::fs::read_to_string(&config).unwrap();
    let codes = |answer: &Value| {
        let problems = answer["problems"].as_array().unwrap().iter();
        problems
            .map(|problem| problem["code"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(codes(&setup_in(&home)), [""; 0]);
    let complete = text();

    // Another scia asks for other versions, which npm cannot get, or is not there to get.
    let own = home.join(".local/share/scia/language-servers");
    let lock = own.join("package-lock.json");
    std::fs::write(&lock, "{}").unwrap();
    std::fs::write(home.join("offline"), "").unwrap();
    let not_updated = ["server_not_updated"; 2];
    assert_eq!(codes(&setup_in(&home)), not_updated);
    assert_eq!(text(), complete);
    std::fs::rename(program("npm"), home.join("npm")).unwrap();
    assert_eq!(codes(&setup_in(&home)), not_updated);
    assert_eq!(text(), complete);
    std::fs::rename(home.join("npm"), program("npm")).unwrap();

    // Then it can, and leaves nothing beside it.
    std::fs::remove_file(home.join("offline")).unwrap();
    assert_eq!(codes(&setup_in(&home)), [""; 0]);
    assert_ne!(std::fs::read_to_string(&lock).unwrap(), "{}");
    let beside = std::fs::read_dir(own.parent().unwrap()).unwrap();
    assert_eq!(beside.count(), 1);

    // The server is there without the sources of the standard library, unless they are there all the same.
    rustup("1");
    assert_eq!(codes(&setup_in(&home)), ["rust_src_not_installed"]);
    std::fs::create_dir_all(toolchain.join("lib/rustlib/src/rust/library")).unwrap();
    assert_eq!(codes(&setup_in(&home)), [""; 0]);
    // One that nobody could look for now may be of an old toolchain.
    std::fs::rename(program("rustup"), home.join("rustup")).unwrap();
    assert_eq!(codes(&setup_in(&home)), ["server_not_updated"]);
    assert_eq!(text(), complete);
    std::fs::rename(home.join("rustup"), program("rustup")).unwrap();

    // A run that was stopped while it replaced the set.
    std::fs::rename(&own, own.with_extension("old")).unwrap();
    std::fs::rename(program("npm"), home.join("npm")).unwrap();
    assert_eq!(codes(&setup_in(&home)), [""; 0]);
    assert_eq!(text(), complete);

    // Without a set of its own it takes the server that is in PATH now, not the one that was.
    std::fs::rename(&own, home.join("set")).unwrap();
    for version in ["first", "second"] {
        let server = home.join(version).join("typescript-language-server");
        put_program(&server, "");
        let link = program("typescript-language-server");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&server, &link).unwrap();
        assert_eq!(codes(&setup_in(&home)), ["server_not_installed"]);
        assert!(text().contains(server.to_str().unwrap()), "{}", text());
    }
    std::fs::remove_file(program("typescript-language-server")).unwrap();

    // An npm that says it did it, and did not.
    put_program(&program("npm"), "");
    std::fs::remove_file(&config).unwrap();
    let answer = setup_in(&home);
    assert_eq!(codes(&answer), ["server_not_installed"; 2]);
    let message = answer["problems"][0]["message"].as_str().unwrap();
    assert!(message.contains("npm says"), "{message}");
    std::fs::rename(home.join("set"), &own).unwrap();
    for extension in ["toml.old", "toml.old.2", "toml.old.3"] {
        let _ = std::fs::remove_file(config.with_extension(extension));
    }

    // Each text that somebody may have written is kept once.
    let edited = |note: &str| {
        let edited = format!("{complete}# {note}\n");
        std::fs::write(&config, &edited).unwrap();
        let old = setup_in(&home)["config"]["old"].take();
        assert_eq!(
            std::fs::read_to_string(old.as_str().unwrap()).unwrap(),
            edited
        );
        assert_eq!(text(), complete);
        edited
    };
    let (first, second) = (edited("first"), edited("second"));
    edited("first");
    let kept = |extension: &str| std::fs::read_to_string(config.with_extension(extension)).ok();
    assert_eq!(kept("toml.old"), Some(first));
    assert_eq!(kept("toml.old.2"), Some(second));
    assert_eq!(kept("toml.old.3"), None);

    // What an interrupted write may leave is nobody's.
    std::fs::write(&config, "").unwrap();
    let answer = setup_in(&home);
    assert_eq!(
        answer["config"],
        json!({"path": config, "action": "written"})
    );
    assert_eq!(text(), complete);

    // Who keeps the file elsewhere keeps the link to it.
    let elsewhere = home.join("dotfiles.toml");
    std::fs::rename(&config, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &config).unwrap();
    std::fs::write(&config, format!("{complete}# linked\n")).unwrap();
    setup_in(&home);
    assert!(config.is_symlink());
    assert_eq!(text(), complete);

    // Not even a link in the place of the copy costs the text, and nobody else may read it now.
    use std::os::unix::fs::PermissionsExt;
    let first = config.with_extension("toml.old");
    std::fs::remove_file(&first).unwrap();
    std::os::unix::fs::symlink(&config, &first).unwrap();
    let edited = format!("{complete}# mine\n");
    std::fs::write(&config, &edited).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
    let old = setup_in(&home)["config"]["old"].take();
    assert_eq!(
        std::fs::read_to_string(old.as_str().unwrap()).unwrap(),
        edited
    );
    for file in [old.as_str().unwrap(), elsewhere.to_str().unwrap()] {
        let mode = std::fs::metadata(file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }
}

/// A home where nothing is installed but the programs that a test puts there.
#[cfg(unix)]
struct Machine {
    home: PathBuf,
    _directory: tempfile::TempDir,
}

#[cfg(unix)]
impl Machine {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let home = canonical(directory.path()).unwrap();
        std::fs::create_dir(home.join("programs")).unwrap();
        Self {
            home,
            _directory: directory,
        }
    }

    /// A program that notes how it was called.
    fn program(&self, name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = self.home.join("programs").join(name);
        let text = format!(
            "#!/bin/sh\nPATH=/usr/bin:/bin\necho \"${{0##*/}} $*\" >> {}/calls\n{script}\n",
            self.home.display()
        );
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        path
    }

    /// The calls since it was last asked.
    fn calls(&self) -> Vec<String> {
        let file = self.home.join("calls");
        let calls = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        calls.lines().map(str::to_owned).collect()
    }

    fn setup(&self, arguments: &[&str]) -> Ran {
        let mut output = Command::new(env!("CARGO_BIN_EXE_scia"))
            .arg("setup")
            .args(arguments)
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("PATH", self.home.join("programs"))
            .output()
            .unwrap();
        // What takes long is told beside the answer.
        let told = String::from_utf8(std::mem::take(&mut output.stderr)).unwrap();
        assert!(told.is_empty() || told.starts_with("installing the language servers"));
        Ran {
            output,
            passed_on: false,
        }
    }
}

/// Installs what `scia setup` wants of it.
#[cfg(unix)]
const NPM: &str = "[ $1 = ci ] || exit 0
for last; do :; done
cd $last && ls package.json package-lock.json > /dev/null || exit 1
mkdir -p node_modules/.bin node_modules/typescript/lib node_modules/typescript-svelte-plugin
touch node_modules/.package-lock.json node_modules/typescript/lib/tsserver.js
for name in typescript-language-server svelteserver; do
  mkdir node_modules/$name; cp $0 node_modules/$name/run.js; ln -s ../$name/run.js node_modules/.bin/$name
done";

#[cfg(unix)]
#[test]
fn setup_takes_back_all_that_it_has_done_and_nothing_else() {
    let machine = Machine::new();
    let home = &machine.home;
    let rust_analyzer = home.join("toolchains/rust-analyzer");
    std::fs::create_dir(home.join("toolchains")).unwrap();
    std::fs::copy(machine.program("claude", ""), &rust_analyzer).unwrap();
    let rustup = format!("[ $1 = component ] || echo {}", rust_analyzer.display());
    machine.program("rustup", &rustup);
    machine.program("npm", NPM);
    machine.program("opencode", "");
    let opencode = home.join(".config/opencode/opencode.json");
    let config = home.join(".config/lspctl/config.toml");
    let own = home.join(".local/share/scia");
    let hints = [
        home.join(".claude/skills/scia-hint"),
        home.join(".config/opencode/plugins/scia-hint"),
    ];
    let set_up = || {
        machine.setup(&["--format", "json"]).ok();
        // As OpenCode itself writes it.
        let entry = r#"{"mcp": {"servers": {"a": 1, "scia": {"command": ["scia", "mcp"]}}}}"#;
        std::fs::write(&opencode, entry).unwrap();
        machine.calls();
    };
    let items = |items: &Value| {
        let items = items.as_array().unwrap().iter();
        let told = items.map(|item| {
            let field = |name: &str| item[name].as_str().unwrap_or_default().to_owned();
            (field("what"), field("action"), field("said"))
        });
        told.collect::<Vec<_>>()
    };
    let remove = || machine.setup(&["--remove", "--format", "json"]);
    let done = || items(&remove().ok()["result"]["items"]);
    let known = |entry: &str| {
        format!("[ $2 = get ] && printf '  Scope: User config\\n  {entry}\\n' && exit 0\n:")
    };
    let known_as_added = known("Command: scia\\n  Args: mcp");
    let removed = |what: String| (what, "removed".to_owned(), String::new());
    let shown = |path: &Path| path.display().to_string();
    const GET: &str = "claude mcp get scia";
    const CLAUDE: &str = "claude mcp remove --scope user scia";

    set_up();
    machine.program("claude", &known_as_added);
    let told = done();
    let expected = [
        removed(CLAUDE.to_owned()),
        removed(format!("the MCP server `scia` in {}", opencode.display())),
        removed(shown(&hints[0])),
        removed(shown(&hints[1])),
        removed(shown(&config)),
        removed(shown(&own.join("language-servers"))),
    ];
    assert_eq!(told[..6], expected);
    let kept: Vec<_> = told[6..]
        .iter()
        .map(|(what, action, _)| (what, action))
        .collect();
    assert_eq!(kept[0], (&"rust-analyzer".to_owned(), &"kept".to_owned()));
    assert!(kept.iter().all(|(_, action)| *action == "kept"), "{kept:?}");
    assert_eq!(machine.calls(), [GET, CLAUDE]);
    for gone in [&hints[0], &hints[1], &config, &own] {
        assert!(!gone.exists(), "{}", gone.display());
    }
    let left = std::fs::read_to_string(&opencode).unwrap();
    assert_eq!(left, r#"{"mcp": {"servers": {"a": 1}}}"#);
    assert!(rust_analyzer.exists());

    // Once more there is nothing to do, and that is no failure.
    machine.program("claude", "echo 'No MCP server named \"scia\".' >&2; exit 1");
    let told = done();
    assert!(
        told.iter().all(|(_, action, _)| action == "kept"),
        "{told:?}"
    );

    // What was changed since is not lost, and one failure does not keep the rest.
    machine.program("claude", "");
    set_up();
    machine.program(
        "claude",
        &format!("{known_as_added}\necho broken >&2; exit 1"),
    );
    let complete = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("{complete}# mine\n")).unwrap();
    std::fs::write(hints[0].join("hooks/hooks.json"), "{}").unwrap();
    std::fs::write(hints[1].join("mine.js"), "").unwrap();
    let commented = r#"{"mcp": {"scia": {"command": ["scia", "mcp"]}} // mine
}"#;
    std::fs::write(&opencode, commented).unwrap();
    let answer = String::from_utf8(machine.setup(&["--remove"]).output.stdout).unwrap();
    assert!(answer.starts_with("error remove_incomplete: not all"));
    let copy = config.with_extension("toml.old");
    for told in [
        format!("failed  {CLAUDE}\n  broken"),
        format!("failed  the MCP server `scia` in {}", opencode.display()),
        format!("removed  {}\n  without the directory", hints[1].display()),
        format!("removed  {}\n", config.display()),
        format!("so a copy is in {}\n", copy.display()),
        format!("removed  {}", own.join("language-servers").display()),
        format!("kept  {}\n", copy.display()),
    ] {
        assert!(answer.contains(&told), "{told}: {answer}");
    }
    let copy = std::fs::read_to_string(copy).unwrap();
    assert_eq!(copy, format!("{complete}# mine\n"));
    assert_eq!(std::fs::read_to_string(&opencode).unwrap(), commented);
    assert!(hints[0].join("hooks/hooks.json").exists());
    assert!(hints[1].join("mine.js").exists() && !hints[1].join("server.js").exists());

    // One who cannot be asked is told of while the hint shows that it was connected.
    std::fs::remove_file(home.join("programs/claude")).unwrap();
    std::fs::remove_file(&opencode).unwrap();
    for _ in 0..2 {
        let refused = remove().refused(4, "remove_incomplete");
        assert_eq!(items(&refused["data"]["items"])[0].0, GET);
    }
    // Its changed plugin stays when the rest is gone.
    machine.program("claude", &known_as_added);
    let told = done();
    assert_eq!((&*told[1].0, &*told[1].1), ("the hint for claude", "kept"));

    // What its user has configured stays, and so do the servers that it names.
    machine.program("claude", "");
    set_up();
    machine.program("claude", &known("Command: /my/scia\\n  Args: mcp"));
    let (_, of_user) = complete.split_once('\n').unwrap();
    std::fs::write(&config, of_user).unwrap();
    let told = done();
    assert_eq!(told[0].1, "kept");
    assert_eq!(machine.calls(), [GET]);
    let action = |what: &Path| {
        told.iter()
            .find(|told| told.0 == shown(what))
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(action(&config), "kept");
    assert_eq!(action(&own.join("language-servers")), "kept");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), of_user);
    assert!(own.join("language-servers/node_modules").exists());

    let shown = machine.setup(&["--remove"]).output;
    let shown = String::from_utf8(shown.stdout).unwrap();
    let first = "kept  the MCP server `scia` of claude";
    assert_eq!(shown.lines().next(), Some(first), "{shown}");
}

#[cfg(unix)]
#[test]
fn setup_makes_scia_ready_for_all_projects_in_one_step() {
    let machine = Machine::new();
    let home = machine.home.clone();
    let programs = home.join("programs");
    let program = |name: &str, script: &str| machine.program(name, script);
    let calls = || machine.calls();
    let setup = |arguments: &[&str]| machine.setup(arguments);
    let config = home.join(".config/lspctl/config.toml");
    let text = || std::fs::read_to_string(&config).unwrap();
    let json = ["--format", "json"];
    const CLAUDE: &str = "claude mcp add --scope user scia -- scia mcp";
    const OPENCODE: &str = "opencode mcp add --global scia -- scia mcp";

    // With no server an agent would be told of tools that cannot answer.
    program("claude", "");
    setup(&json).refused(4, "setup_incomplete");
    assert_eq!(calls(), [""; 0]);
    assert!(!config.exists());

    // What cannot be had now is told, and costs nothing else.
    let rust_analyzer = home.join("rust-analyzer");
    std::fs::copy(program("typescript-language-server", ""), &rust_analyzer).unwrap();
    std::fs::remove_file(programs.join("typescript-language-server")).unwrap();
    let rustup = format!("[ $1 = component ] || echo {}", rust_analyzer.display());
    program("rustup", &rustup);
    program("npm", "[ $1 != ci ]");
    program("opencode", "echo broken >&2; exit 1");
    let output = setup(&[]).output;
    let shown = String::from_utf8(output.stdout).unwrap();
    let own = home.join(".local/share/scia/language-servers");
    let plugin = home.join(".claude/skills/scia-hint");
    let lacks = |program: &str, language: &str| {
        format!(
            "! server_not_installed: no {program} for {language}: npm could not install it, and says why above; fix: when that is settled, run `scia setup` again"
        )
    };
    let expected = [
        &format!("{}  written", config.display()),
        &format!("  server rust  {}", rust_analyzer.display()),
        &lacks("typescript-language-server", "typescript"),
        &lacks("svelteserver", "svelte"),
        &format!("claude  connected  {CLAUDE}"),
        &format!("  hint after a text search  written  {}", plugin.display()),
        "    off with `claude plugin disable scia-hint@skills-dir`",
        &format!("opencode  failed  {OPENCODE}"),
        "broken",
        "next: start a new session of your agent, in any project",
    ];
    assert_eq!(shown.lines().collect::<Vec<_>>(), expected);
    let npm = "npm ci --omit=dev --ignore-scripts --bin-links=true --no-audit --no-fund --prefix";
    let npm = format!("{npm} {}.new", own.display());
    let rustup = [
        "rustup component add rust-analyzer rust-src",
        "rustup which rust-analyzer",
    ];
    let rest = ["npm --version", &npm, CLAUDE, OPENCODE];
    assert_eq!(calls(), [&rustup[..], &rest].concat());

    // The next run gets it, before a server in PATH that nobody has tested.
    let first = text();
    program("typescript-language-server", "");
    program("npm", NPM);
    program("claude", "echo scia already exists >&2; exit 1");
    program("opencode", "");
    let answer = setup(&json).ok()["result"].take();
    assert_eq!(calls(), [&rustup[..], &rest].concat());
    assert_eq!(answer["problems"], json!([]));
    let actions = answer["clients"].as_array().unwrap().iter();
    let actions: Vec<&Value> = actions.map(|client| &client["action"]).collect();
    assert_eq!(actions, ["kept", "connected"]);
    let hint = |answer: &Value, client: usize| answer["clients"][client]["hint"].clone();
    let expected = json!({"action": "kept", "directory": plugin});
    assert_eq!(hint(&answer, 0), expected);
    let for_opencode = home.join(".config/opencode/plugins/scia-hint");
    let expected = json!({"action": "written", "directory": for_opencode});
    assert_eq!(hint(&answer, 1), expected);
    assert!(for_opencode.join("server.js").is_file());
    // What its user has changed there stays.
    std::fs::write(plugin.join("hooks/hooks.json"), "{}").unwrap();
    let modules = own.join("node_modules");
    let run = |name: &str| modules.join(name).join("run.js");
    assert_eq!(
        answer["servers"],
        json!([
            {"name": "rust", "executable": rust_analyzer},
            {"name": "svelte", "executable": run("svelteserver")},
            {"name": "typescript", "executable": run("typescript-language-server")},
        ])
    );
    for option in [
        format!(
            "name = \"typescript-svelte-plugin\", location = {}",
            json!(modules)
        ),
        // Only for a project that has none of its own.
        format!(
            "tsserver = {{ fallbackPath = {} }}",
            json!(modules.join("typescript/lib"))
        ),
        "language_id = \"javascriptreact\", extensions = [\".jsx\"]".to_owned(),
    ] {
        assert!(text().contains(&option), "{}", text());
    }
    let old = std::fs::read_to_string(config.with_extension("toml.old")).unwrap();
    assert_eq!(old, first);

    // What is installed is not fetched again, and stays when npm is not there.
    let complete = text();
    std::fs::rename(programs.join("npm"), home.join("npm")).unwrap();
    let answer = setup(&json).ok()["result"].take();
    assert_eq!(answer["problems"], json!([]));
    assert_eq!(hint(&answer, 0)["action"], "failed", "{answer}");
    let said = hint(&answer, 0)["said"].as_str().unwrap().to_owned();
    assert!(
        said.contains("hooks/hooks.json") && said.ends_with("remove them to get those of scia")
    );
    let shown = String::from_utf8(setup(&[]).output.stdout).unwrap();
    let off = "    off with `\"plugins\": [\"-scia-hint\"]` in opencode.json";
    assert!(shown.lines().any(|line| line == off), "{shown}");
    assert_eq!(hint(&answer, 1)["action"], "kept", "{answer}");
    let hooks = std::fs::read_to_string(plugin.join("hooks/hooks.json"));
    assert_eq!(hooks.unwrap(), "{}");
    assert_eq!(text(), complete);
    calls();

    // A configuration of the user's own stays, and no agent is connected to one that does not work.
    let (_, own) = first.split_once('\n').unwrap();
    std::fs::write(&config, own).unwrap();
    let answer = setup(&json).ok()["result"].take();
    assert_eq!(answer["config"], json!({"path": config, "action": "kept"}));
    assert_eq!(calls(), [CLAUDE, OPENCODE]);
    assert_eq!(text(), own);

    // A client that has scia with the tools keeps those until its user takes them away.
    let repl = ["--repl", "--format", "json"];
    for (interface, action) in [("mcp", "failed"), ("mcp --repl", "kept")] {
        let script = format!(
            "[ $2 = get ] && echo Args: {interface} && exit 0\necho scia already exists >&2; exit 1"
        );
        program("claude", &script);
        let answer = setup(&repl).ok()["result"].take();
        let claude = &answer["clients"][0];
        assert_eq!(claude["action"], action, "{answer}");
        let advised = claude["said"]
            .as_str()
            .unwrap()
            .contains("claude mcp remove");
        assert_eq!(advised, action == "failed", "{answer}");
        assert_eq!(
            answer["clients"][1]["command"],
            format!("{OPENCODE} --repl")
        );
    }
    calls();
    std::fs::write(&config, "version = ").unwrap();
    let refused = setup(&json).refused(4, "setup_incomplete");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains(config.to_str().unwrap()), "{message}");
    assert_eq!(calls(), [""; 0]);
    assert_eq!(text(), "version = ");
}

impl Fixture {
    #[track_caller]
    fn commit(&self) {
        for arguments in [&["add", "."][..], &["commit", "--quiet", "-m", "x"]] {
            let git = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org"])
                .args(["-c", "commit.gpgsign=false"])
                .args(arguments)
                .current_dir(self.workspace())
                .status();
            assert!(git.unwrap().success());
        }
    }

    fn replace(&self, file: &str, old: &str, new: &str) {
        let text = self.text(file);
        assert!(text.contains(old), "{old}");
        self.write(file, &text.replace(old, new));
    }

    /// What `changes` says of each definition, and `file:line` of what is left.
    #[track_caller]
    fn left(&self, arguments: &[&str]) -> (Vec<String>, Vec<String>) {
        let answer = self.scia(&[&["changes"], arguments].concat()).ok();
        let list = |name: &str| answer["result"][name].as_array().unwrap().clone();
        let field = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let changes = list("definitions");
        let changes = changes
            .iter()
            .map(|one| format!("{} {}", field(&one["path"]), field(&one["change"])));
        let lines = list("items");
        let lines = lines
            .iter()
            .map(|item| format!("{}:{}", field(&item["file"]), item["line"]));
        (changes.collect(), lines.collect())
    }
}

const NOTHING: ([&str; 0], [&str; 0]) = ([], []);

fn both<'a>((changes, lines): &'a (Vec<String>, Vec<String>)) -> (Vec<&'a str>, Vec<&'a str>) {
    let all = |list: &'a [String]| list.iter().map(String::as_str).collect();
    (all(changes), all(lines))
}

/// As git for Windows checks files out.
#[test]
fn the_line_ends_of_a_checkout_are_no_change() {
    const SERVICE: &str = "src/service.rs";
    let fixture = Fixture::cold();
    let git = |arguments: &[&str]| {
        let mut git = Command::new("git");
        let git = git.args(arguments).current_dir(fixture.workspace());
        assert!(git.status().unwrap().success());
    };
    fixture.commit();
    git(&["config", "core.autocrlf", "true"]);
    std::fs::remove_file(fixture.workspace().join(SERVICE)).unwrap();
    git(&["checkout", "--quiet", "--", SERVICE]);
    assert!(fixture.text(SERVICE).contains("\r\n"));
    assert_eq!(
        both(&fixture.left(&[])),
        (NOTHING.0.to_vec(), NOTHING.1.to_vec())
    );
    fixture.replace(
        SERVICE,
        "pub fn create(&mut self, name",
        "pub fn add(&mut self, name",
    );
    let left = fixture.left(&[]);
    assert_eq!(
        both(&left).0,
        ["impl UserService/create removed"],
        "{left:?}"
    );
}

#[test]
fn a_change_tells_which_uses_it_has_forgotten() {
    const SERVICE: &str = "src/service.rs";
    const API: &str = "src/api.rs";
    const TEST: &str = "tests/service.rs";
    let fixture = Fixture::cold();
    let refused = fixture.scia(&["changes"]).refused(2, "no_changes_known");
    assert!(
        refused["message"].as_str().unwrap().contains("HEAD"),
        "{refused}"
    );
    fixture.commit();
    // Without a server: there is nothing to ask it.
    let left = fixture.left(&[]);
    assert_eq!(both(&left), (NOTHING.0.to_vec(), NOTHING.1.to_vec()));
    fixture.replace(SERVICE, "    42\n", "    43\n");
    let left = fixture.left(&[]);
    assert_eq!(both(&left), (NOTHING.0.to_vec(), NOTHING.1.to_vec()));
    assert!(!fixture.has_owner_files());

    // The other `create` keeps its name, and its use stays out of the list.
    fixture.replace(
        SERVICE,
        "pub fn create(&mut self, name",
        "pub fn add(&mut self, name",
    );
    fixture.replace(
        TEST,
        "(\"🚀 я\", users.create(\"Eve\"))",
        "(\"🚀 я\", users.add(\"Eve\"))",
    );
    let left = fixture.left(&[]);
    assert_eq!(
        both(&left),
        (
            vec!["impl UserService/create removed"],
            vec!["src/api.rs:4", "tests/service.rs:7"]
        )
    );

    fixture.replace(API, "service.create", "service.add");
    fixture.replace(TEST, "users.create", "users.add");
    let left = fixture.left(&[]);
    assert_eq!(
        both(&left),
        (vec!["impl UserService/create removed"], vec![])
    );
    fixture.commit();

    // The import needs no change, and one call has got its argument, in a line of its own.
    fixture.replace(API, "id: u32) -> String", "id: u32, none: &str) -> String");
    fixture.replace(
        TEST,
        "find(&users, 2)",
        "find(\n        &users,\n        2,\n        \"\",\n    )",
    );
    let left = fixture.left(&[]);
    assert_eq!(
        both(&left),
        (vec!["find changed"], vec!["tests/service.rs:20"])
    );
    // Since the commit before, with what is not committed yet.
    let left = fixture.left(&["HEAD~1"]);
    assert_eq!(
        both(&left),
        (
            vec!["find changed", "impl UserService/create removed"],
            vec!["tests/service.rs:20"]
        )
    );
    for base in ["none", "--output=x", "HEAD:src"] {
        fixture
            .scia(&["changes", "--", base])
            .refused(2, "no_changes_known");
    }
    assert!(!fixture.workspace().join("x").exists());

    let told = fixture.scia(&["changes", "--format", "compact"]);
    let told = told.stdout();
    assert!(
        told.contains("  now  pub fn find(repository: &dyn Repository, id: u32, none: &str)"),
        "{told}"
    );
    assert!(
        told.contains("  tests/service.rs:20  assert_eq!(find(&orders, 2), \"none\");"),
        "{told}"
    );

    // A new file is new as a whole, and what it took from another has moved.
    std::fs::remove_file(fixture.workspace().join(API)).unwrap();
    fixture.write("src/apis.rs", "pub fn register() {}\n");
    fixture.replace("src/lib.rs", "pub mod api;", "pub mod apis;");
    let left = fixture.left(&[]);
    assert_eq!(
        both(&left),
        (
            vec!["register moved", "find removed", "api removed"],
            vec![
                "tests/service.rs:1",
                "tests/service.rs:8",
                "tests/service.rs:1",
                "tests/service.rs:9",
                "tests/service.rs:20",
                "tests/service.rs:1"
            ]
        )
    );
}

/// Each kind of it once, with what the answer says when it does not know.
#[test]
fn what_a_change_has_forgotten_is_told_with_its_doubts() {
    const SHAPES: &str = "src/users.rs";
    const USES: &str = "src/uses.rs";
    const CALLS: &str = "use crate::users::{Conf, Other, area};\nuse crate::users::find;\n\npub fn call() {\n    println!();\n    let _ = find(1);\n    let old = 1;\n    let _ = Conf { name: 1, old };\n    let _ = Other { old };\n    let conf = Conf::again(old);\n    let _ = conf.old;\n    let _ = area(1, 2);\n}\n";
    let many = |count: u32| -> String {
        (0..count)
            .map(|n| format!("pub fn f{n}() {{}}\n"))
            .collect()
    };
    let fixture = Fixture::cold_with(|workspace| {
        let write = |file: &str, text: &str| std::fs::write(workspace.join(file), text).unwrap();
        let root = std::fs::read_to_string(workspace.join("src/lib.rs")).unwrap();
        write(
            "src/lib.rs",
            &format!("{root}pub mod users;\npub mod uses;\npub mod many;\n"),
        );
        write(
            SHAPES,
            "pub struct Conf {\n    pub name: u32,\n    pub old: u32,\n}\n\nimpl Conf {\n    pub fn again(old: u32) -> Self {\n        Self { name: 1, old }\n    }\n}\n\npub struct Other {\n    pub old: u32,\n}\n\npub fn find(id: u32) -> u32 {\n    id\n}\n\npub fn area(width: u32, height: u32) -> u32 {\n    width + height\n}\n",
        );
        write(USES, CALLS);
        write(
            "src/orphan.rs",
            "fn none() {\n    let _ = crate::users::find(3);\n}\n",
        );
        write("src/many.rs", &many(60));
        write("view.js", "export function view(a) {}\n");
        write("notes.py", "a = 1\n");
    });
    fixture.commit();
    let told = |answer: &Value| -> Vec<String> {
        let items = answer["result"]["items"].as_array().unwrap().iter();
        let told = items.map(|item| {
            let doubt = item["doubt"].as_str().unwrap_or("use");
            format!(
                "{}:{} {doubt}",
                item["file"].as_str().unwrap(),
                item["line"]
            )
        });
        told.collect()
    };
    let codes = |answer: &Value| -> Vec<String> {
        let warnings = answer["meta"]["warnings"].as_array().unwrap().iter();
        warnings
            .map(|warning| warning["code"].as_str().unwrap().to_owned())
            .collect()
    };
    let reset = |file: &str| {
        let git = Command::new("git")
            .args(["checkout", "--quiet", "HEAD", "--", file])
            .current_dir(fixture.workspace())
            .status();
        assert!(git.unwrap().success());
    };
    let compact = || {
        let told = fixture.scia(&["changes", "--format", "compact"]);
        told.stdout().to_owned()
    };

    // Nothing at all, and what is not read.
    assert!(
        compact().starts_with("nothing is changed since "),
        "{}",
        compact()
    );
    fixture.replace("notes.py", "1", "2");
    let answer = fixture.scia(&["changes"]).ok();
    assert_eq!(
        (&answer["result"]["files"], &answer["result"]["otherFiles"]),
        (&json!(0), &json!(1))
    );
    reset("notes.py");

    // The line above the call is gone, which does not change the call. `use` stands in `users` too.
    fixture.replace(SHAPES, "find(id: u32)", "find(id: u64)");
    fixture.replace(USES, "    println!();\n", "");
    let answer = fixture.scia(&["changes"]).ok();
    assert_eq!(
        told(&answer),
        ["src/uses.rs:5 use", "src/orphan.rs:2 unloaded"],
        "{answer}"
    );
    assert_eq!(answer["result"]["definitions"][0]["uses"], 1);
    reset(USES);
    reset(SHAPES);

    // A field that is named like a variable where it is given.
    fixture.replace(
        SHAPES,
        "    pub name: u32,\n    pub old: u32,\n",
        "    pub name: u32,\n",
    );
    let answer = fixture.scia(&["changes"]).ok();
    assert_eq!(
        told(&answer),
        [
            "src/uses.rs:11 use",
            "src/users.rs:7 use",
            "src/uses.rs:8 use"
        ],
        "{answer}"
    );
    reset(SHAPES);

    // No compiler tells this one.
    fixture.replace(SHAPES, "width: u32, height: u32", "height: u32, width: u32");
    assert_eq!(
        told(&fixture.scia(&["changes"]).ok()),
        ["src/uses.rs:12 use"]
    );

    // One without a server does not keep the others back, and is told.
    fixture.replace("view.js", "view(a)", "view(a, b)");
    let answer = fixture.scia(&["changes"]).ok();
    assert_eq!(told(&answer), ["src/uses.rs:12 use"]);
    assert_eq!(
        answer["result"]["skipped"],
        json!({"total": 1, "definitions": ["view"]})
    );
    assert!(
        codes(&answer).contains(&"server_not_searched".to_owned()),
        "{answer}"
    );
    assert_eq!(answer["meta"]["truncated"], true);
    // Alone it is the answer.
    reset(SHAPES);
    fixture.scia(&["changes"]).refused(5, "backend_blocked");
    reset("view.js");

    // The server takes each for what is called so and is still there.
    let own = "pub struct Size {\n    pub size: u8,\n}\n\nimpl Size {\n    pub fn size(&self) -> u8 {\n        self.size\n    }\n}\n\npub const OLD: u8 = 1;\n";
    fixture.write("src/many.rs", own);
    fixture.write(
        USES,
        "use crate::many::*;\n\npub fn call(of: &Size) -> u8 {\n    match of.size {\n        OLD => of.size(),\n        _ => 2,\n    }\n}\n",
    );
    fixture.commit();
    for (old, new, line) in [
        ("    pub fn size(&self)", "    pub fn sized(&self)", 5),
        ("pub size: u8", "pub sized: u8", 4),
        ("pub const OLD: u8 = 1;", "", 5),
    ] {
        fixture.replace("src/many.rs", old, new);
        let answer = fixture.scia(&["changes"]).ok();
        let line = format!("{USES}:{line} use");
        assert!(told(&answer).contains(&line), "{old}: {answer}");
        reset("src/many.rs");
    }

    // What sees it as before has nothing to change.
    fixture.write(
        USES,
        "use crate::many::OLD;\n\npub fn call() -> u8 {\n    OLD\n}\n",
    );
    fixture.write(
        "src/many.rs",
        &format!("{own}pub fn call() -> u8 {{\n    OLD\n}}\n"),
    );
    fixture.commit();
    fixture.replace("src/many.rs", "pub const OLD", "const OLD");
    let answer = fixture.scia(&["changes"]).ok();
    let left = told(&answer);
    assert!(left.contains(&"src/uses.rs:1 use".to_owned()), "{answer}");
    assert!(!left.iter().any(|line| line.contains("many")), "{answer}");
    fixture.replace("src/many.rs", "const OLD", "pub(crate) const OLD");
    assert_eq!(told(&fixture.scia(&["changes"]).ok()), [""; 0]);
    reset("src/many.rs");

    fixture.write(USES, CALLS);
    fixture.commit();

    // Moved and changed at once: the import and the call are two things to mend.
    let users = fixture.text(SHAPES);
    let (rest, area) = users.split_once("pub fn area").unwrap();
    fixture.write(SHAPES, rest);
    fixture.write(
        "src/area.rs",
        &format!("pub fn area{}", area.replace("height: u32", "height: u64")),
    );
    fixture.replace(
        "src/lib.rs",
        "pub mod users;",
        "pub mod area;\npub mod users;",
    );
    let use_it = |uses: &str| {
        uses.replace(", area}", "}")
            .replace("users::find;", "users::find;\nuse crate::area::area;")
    };
    fixture.write(USES, &use_it(&fixture.text(USES)));
    let answer = fixture.scia(&["changes"]).ok();
    assert_eq!(
        answer["result"]["definitions"][0]["change"], "moved",
        "{answer}"
    );
    assert_eq!(told(&answer), ["src/uses.rs:13 use"], "{answer}");
    for file in [SHAPES, USES, "src/lib.rs"] {
        reset(file);
    }
    std::fs::remove_file(fixture.workspace().join("src/area.rs")).unwrap();

    // More than is looked into, and a file that cannot be read.
    fixture.write("src/many.rs", &many(60));
    fixture.commit();
    fixture.write("src/many.rs", &many(5));
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere", fixture.workspace().join("src/none.rs")).unwrap();
    let answer = fixture.scia(&["changes"]).ok();
    assert_eq!(
        answer["result"]["definitions"].as_array().unwrap().len(),
        50
    );
    assert_eq!(answer["result"]["skipped"]["total"], 5);
    #[cfg(unix)]
    assert_eq!(answer["result"]["filesLeftOut"], 1);
    reset("src/many.rs");

    // As a merge leaves a file in conflict.
    let git = |arguments: &[&str], input: &str| -> String {
        let mut git = Command::new("git")
            .args(arguments)
            .current_dir(fixture.workspace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        git.stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let ended = git.wait_with_output().unwrap();
        assert!(ended.status.success());
        String::from_utf8(ended.stdout).unwrap()
    };
    let blob = git(&["rev-parse", &format!("HEAD:{SHAPES}")], "");
    let blob = blob.trim();
    let stages = [1, 2, 3].map(|stage| format!("100644 {blob} {stage}\t{SHAPES}\n"));
    let none = "0".repeat(40);
    git(
        &["update-index", "--index-info"],
        &format!("0 {none}\t{SHAPES}\n{}", stages.concat()),
    );
    fixture.replace(SHAPES, "find(id: u32)", "find(id: u64)");
    // It is resolved, though not added yet.
    fixture.scia(&["changes"]).ok();
    fixture.replace(SHAPES, "pub fn find", "<<<<<<< HEAD\npub fn find");
    let refused = fixture.scia(&["changes"]).refused(2, "no_changes_known");
    assert!(
        refused["message"].as_str().unwrap().contains(SHAPES),
        "{refused}"
    );
}

/// `scia mcp --repl` with one client.
struct Repl {
    scia: std::process::Child,
    requests: std::process::ChildStdin,
    answers: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Repl {
    fn new(fixture: &Fixture) -> Self {
        let mut scia = fixture
            .command(&fixture.workspace().join("src"), &["mcp", "--repl"])
            .spawn()
            .unwrap();
        Self {
            requests: scia.stdin.take().unwrap(),
            answers: BufReader::new(scia.stdout.take().unwrap()).lines(),
            scia,
        }
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params});
        writeln!(self.requests, "{request}").unwrap();
        serde_json::from_str(&self.answers.next().unwrap().unwrap()).unwrap()
    }

    fn call(&mut self, arguments: Value) -> (String, bool) {
        let answer = self.ask(
            "tools/call",
            json!({"name": "repl", "arguments": arguments}),
        );
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (text, result["isError"].as_bool().unwrap())
    }

    /// Of code that must not fail.
    fn answer(&mut self, session: &str, code: &str) -> String {
        let (text, failed) = self.call(json!({"code": code, "session": session}));
        assert!(!failed, "{text}");
        text
    }

    fn end(mut self) {
        drop(self.requests);
        assert!(self.scia.wait().unwrap().success());
    }
}

#[test]
fn code_in_the_repl_asks_scia_and_keeps_its_variables() {
    let fixture = Fixture::cold();
    let mut repl = Repl::new(&fixture);
    let tools = repl.ask("tools/list", json!({}))["result"]["tools"].take();
    assert_eq!(tools.as_array().unwrap().len(), 1, "{tools}");
    let refused = repl.ask("tools/call", json!({"name": "refs", "arguments": {}}));
    assert_eq!(refused["error"]["code"], -32602);

    // The places are those of the command itself.
    let expected = fixture
        .scia(&["refs", "UserService/create", "--group-by=symbol"])
        .ok();
    let items = expected["result"]["items"].as_array().unwrap();
    let expected: Vec<String> = items
        .iter()
        .map(|item| format!("{}:{} {}", item["file"], item["line"], item["symbol"]))
        .collect();
    let expected = expected
        .join("\n")
        .replace('"', "")
        .replace(" null", " None");
    let session = "a";
    let listed = repl.answer(session,
        "uses = s.refs('UserService/create')\nfor u in uses:\n    print(f'{u.file}:{u.line} {u.symbol}')",
    );
    assert!(!expected.is_empty());
    assert_eq!(listed, expected);
    let counted = repl.answer(
        session,
        "len(uses), uses.total, len({u.file for u in uses})",
    );
    assert!(
        counted.starts_with(&format!("({}, {}, ", items.len(), items.len())),
        "{counted}"
    );

    // Another agent has the same server, and not these variables.
    let (other, failed) = repl.call(json!({"code": "uses", "session": "b"}));
    assert!(
        failed && other.contains("NameError") && other.contains("`session` is new"),
        "{other}"
    );
    let (gone, failed) = repl.call(json!({"code": "1"}));
    assert!(failed && gone.contains("needs \"session\""), "{gone}");

    let two = repl.answer(
        session,
        "{one.symbol: one.refs.total for one in s.refs(['UserService/create', 'OrderService/create'])}",
    );
    assert!(
        two.contains(&format!("'UserService/create': {}", items.len())),
        "{two}"
    );
    let named =
        "[u.symbol for u in s.refs('UserService/create', count=False)] == [u.symbol for u in uses]";
    assert_eq!(repl.answer(session, named), "True");
    // A flag that is not set, a field of another form of the answer, and one that no answer has.
    assert_eq!(
        repl.answer(session, "print(uses[0].external, uses.files)"),
        "None None"
    );
    let text = items[0]["file"].as_str().unwrap();
    let line = usize::try_from(items[0]["line"].as_u64().unwrap()).unwrap();
    let line = fixture
        .text(text)
        .lines()
        .nth(line - 1)
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(repl.answer(session, "uses[0].text"), line);
    for (code, expected) in [
        (
            "uses[0].name",
            "there is no field 'name'; there are: column, endColumn",
        ),
        // An empty list for these would read as "there is no use".
        ("uses.get('lines', [])", "there is no field 'lines'"),
        (
            "s.inspect('UserService/create', refs=5).refs.unresolved_uses",
            "there is no field 'unresolved_uses'",
        ),
        (
            "s.inspect('UserService/create', count=5)",
            "\"count\" takes true or false",
        ),
        (
            "s.refs('UserService/create', count=True).uses",
            "without it `items` has them",
        ),
        (
            "s.find('create', scope='UserService')",
            "\"UserService\" should be a file or directory",
        ),
        ("s.refs('NoSuchThing')", "Error: symbol_not_found: "),
        ("s.refs('create', name='a')", "refs has no parameter"),
        ("s.reefs('create')", "There are: act, actions, "),
        (
            "s.apply('prv_0', False, False, 1)",
            "s.apply takes only id, mentions_checked, diagnostics",
        ),
    ] {
        let (text, failed) = repl.call(json!({"code": code, "session": session}));
        assert!(failed && text.contains(expected), "{code}: {text}");
    }
    // As a signature shows them, and by names that agents have for a field.
    let code = "o = s.outline('src/service.rs')\nn = [f for f in o if f.name == 'create'][0]\n\
         n.line == n.startLine, n.symbol == n.path, len(s.refs('UserService/create', 'src/service.rs', 'method'))";
    let expected = format!("(True, True, {})", items.len());
    assert_eq!(repl.answer(session, code), expected);
    // A number means how many to list, and code has no use for less than all.
    let code = "u = s.refs('UserService/create', count=5)\n\
                len(u.uses) == len(u.get('uses')) == uses.total, u.get('files', 1), u.unresolved_uses == u.unresolved";
    assert_eq!(repl.answer(session, code), "(True, 1, True)");
    let code = "bool(uses), uses.refs.total == uses.total, \\\n\
                len(s.refs('UserService/create', kind='Method', timeout=60)) == len(uses)";
    let (text, failed) = repl.call(json!({"code": code, "session": session, "timeout": 60}));
    assert!(!failed && text == "(True, True, True)", "{text}");
    assert_eq!(
        repl.answer(session, "return uses.total"),
        items.len().to_string()
    );
    let known = repl.answer(session, "s.info('refs')");
    for part in [
        "in_: Only the uses",
        "total: null when",
        "      symbol: the definition",
    ] {
        assert!(known.contains(part), "{part}: {known}");
    }
    repl.end();
}

#[test]
fn what_an_answer_in_the_repl_lacks_is_told_whatever_the_code_keeps() {
    let fixture = Fixture::cold();
    let mut repl = Repl::new(&fixture);
    let session = "a";
    let text = repl.answer(session, "n = len(s.refs('UserService/create', limit=1))\nn");
    let (first, rest) = text.split_once('\n').unwrap();
    assert!(
        first.starts_with("! ") && first.contains("NOT COMPLETE: only 0 to 1 of"),
        "{text}"
    );
    assert_eq!(rest, "1");
    let text = repl.answer(session, "_ = s.refs('UserService/create|NoSuchThing')");
    assert!(
        text.contains("NoSuchThing FAILED: symbol_not_found"),
        "{text}"
    );
    let text = repl.answer(session, "_ = s.inspect('UserService/create', refs=1)");
    assert!(
        text.contains("of `.refs` only 0 to 1 of") && text.contains("`s.refs` of the same symbol"),
        "{text}"
    );
    // Also when the code fails.
    let (text, failed) = repl
        .call(json!({"code": "s.refs('UserService/create', limit=1)\n1/0", "session": session}));
    assert!(
        failed && text.contains("NOT COMPLETE") && text.contains("ZeroDivisionError"),
        "{text}"
    );

    let (text, _) = repl
        .call(json!({"code": "print('я' * 5000)", "session": session, "max_output_bytes": 1000}));
    assert!(
        text.starts_with("! NOT COMPLETE: the output has 10001 "),
        "{text}"
    );
    // What was cut does not come up in the next answer.
    let text = repl.answer(session, "print('a' * 40000)");
    assert!(text.starts_with("! NOT COMPLETE"), "{text}");
    assert_eq!(repl.answer(session, "print('b')"), "b");
    repl.end();
}

#[test]
fn an_edit_in_the_repl_is_written_only_after_it_was_shown() {
    let fixture = Fixture::cold();
    let before = fixture.digests();
    let mut repl = Repl::new(&fixture);
    let (text, failed) = repl.call(json!({
        "code": "p = s.rename('OrderService/create', 'open')\ns.apply(p.previewId)",
    "session": "b",
    }));
    assert!(failed && text.contains("preview_not_shown"), "{text}");
    assert_eq!(fixture.digests(), before);

    let session = "a";
    let text = repl.answer(
        session,
        "uses = s.refs('OrderService/create')\np = s.rename('OrderService/create', 'open')",
    );
    assert!(text.contains("was made and not shown whole"), "{text}");
    let apply = json!({"code": "s.apply(p.previewId)", "session": session});
    let (text, failed) = repl.call(apply.clone());
    assert!(failed && text.contains("preview_not_shown"), "{text}");
    // A part is not enough.
    let (text, _) = repl.call(json!({"code": "p", "session": session, "max_output_bytes": 100}));
    assert!(text.contains("NOT COMPLETE"), "{text}");
    let (text, failed) = repl.call(apply.clone());
    assert!(failed && text.contains("preview_not_shown"), "{text}");

    let text = repl.answer(session, "p");
    assert!(text.contains("orders.open()"), "{text}");
    assert_eq!(fixture.digests(), before);
    let made = repl.answer(session, "print('ID', p.previewId)");
    let id = made.rsplit(' ').next().unwrap().to_owned();
    for (session, code) in [
        ("b", format!("s.apply('{id}')")),
        // It would not tell which lines the rename leaves.
        ("b", format!("print(s.preview_show('{id}'))\ns.info()")),
        ("b", format!("s.apply('{id}')")),
        (
            "c",
            "q = s.rename('OrderService/create', 'begin')\nprint(str(q)[:40])\nprint(q.files)"
                .to_owned(),
        ),
        ("c", "s.apply(q)".to_owned()),
    ] {
        let (text, failed) = repl.call(json!({"code": code, "session": session}));
        assert_eq!(failed, code.starts_with("s.apply"), "{code}: {text}");
        assert!(!failed || text.contains("preview_not_shown"), "{text}");
    }
    // However it is printed.
    for code in [
        "import textwrap\nprint(textwrap.indent(str(s.preview_show(q.previewId)), '  '))",
        "r = s.rename('OrderService/create', 'start')\n['made', r]",
    ] {
        let text = repl.answer("c", code);
        assert!(
            text.contains("orders.") && !text.contains("not shown whole"),
            "{code}: {text}"
        );
    }
    assert_eq!(fixture.digests(), before);

    // Whatever comes after it, the agent has to hear of it.
    let late = "s.apply(p, diagnostics=True)\nwhile True:\n    pass";
    let (text, failed) = repl.call(json!({"code": late, "session": session, "timeout": "5s"}));
    assert!(
        failed && text.contains("error timeout") && text.contains("outcome applied, receipt"),
        "{text}"
    );
    assert!(!text.contains("not shown whole"), "{text}");
    assert!(fixture.text("tests/service.rs").contains("orders.open()"));
    // Also when the code hides that it has failed.
    let text = repl.answer(
        "c",
        "try:\n    s.apply(q)\nexcept Exception:\n    pass\n'all applied'",
    );
    assert!(
        text.starts_with("! s.apply(") && text.contains(" failed: "),
        "{text}"
    );
    for code in ["len(uses)", "uses", "repr(uses)", "uses.keys()"] {
        let text = repl.answer(session, code);
        assert!(
            text.contains("was answered before tests/service.rs was changed: ask again"),
            "{code}: {text}"
        );
    }
    repl.end();
}

#[test]
fn code_in_the_repl_that_does_not_end_is_stopped_and_keeps_its_variables() {
    let fixture = Fixture::cold();
    let mut repl = Repl::new(&fixture);
    let session = "a";
    repl.answer(session, "a = 1");
    let endless = "b = 2\nwhile True:\n    try:\n        pass\n    except Exception:\n        pass";
    let (text, failed) = repl.call(json!({"code": endless, "session": session, "timeout": "1s"}));
    assert!(
        failed && text.contains("error timeout: stopped after 1 s"),
        "{text}"
    );
    assert_eq!(repl.answer(session, "a + b"), "3");
    // No `except` keeps it from that.
    let stubborn = "for _ in range(2):\n    try:\n        while True:\n            pass\n    except:\n        b += 1\n\
                    while True:\n    pass";
    let (text, _) = repl.call(json!({"code": stubborn, "session": session, "timeout": "1s"}));
    assert!(text.contains("error timeout"), "{text}");
    assert_eq!(repl.answer(session, "b"), "2");

    let none = repl.answer(session, "s.find('zzzq')");
    assert!(none.contains("items: 0"), "{none}");

    // It sees nothing but scia, and what cannot be sent does not end the session.
    for (code, expected, fails) in [
        ("open('src/service.rs')", "the code sees no files", true),
        (
            "open('src/service.rs', errors='replace')",
            "the code sees no files",
            true,
        ),
        ("import os\nos.environ", "network or environment", true),
        ("import subprocess", "No module named \"subprocess\"", true),
        (
            "import time\ntime.sleep(0.01)\ntime.time() > 1",
            "True",
            false,
        ),
        ("s.refs('create', limit=float('nan'))", "ValueError", true),
        (
            "s.refs(s.outline('src/service.rs')[0])",
            "pass one of its fields",
            true,
        ),
    ] {
        let (text, failed) = repl.call(json!({"code": code, "session": session}));
        assert!(failed == fails && text.contains(expected), "{code}: {text}");
    }
    let (text, _) = repl.call(json!({
        "code": "print('a' * 5000)\nraise ValueError('b' * 900)", "session": session, "max_output_bytes": 1000,
    }));
    assert!(text.contains("bbb") && text.len() < 1500, "{text}");
    assert_eq!(repl.answer(session, "a"), "1");

    // It gets a part of the memory of the machine, and can make room again.
    for (code, expected) in [
        ("10 ** 10 ** 10", "MemoryError"),
        (
            "l = []\nwhile True:\n    l.append('x' * 100000)",
            "`del` large variables",
        ),
    ] {
        let (text, failed) = repl.call(json!({"code": code, "session": session}));
        assert!(failed && text.contains(expected), "{code}: {text}");
    }
    repl.answer(session, "del l");
    assert_eq!(repl.answer(session, "a"), "1");

    // One step that the interpreter cannot leave ends the process.
    let stuck = json!({"code": "3 ** 10 ** 9", "session": session, "timeout": "1s"});
    let (text, failed) = repl.call(stuck);
    assert!(
        failed && text.contains("session_ended") && text.contains("recovery_status"),
        "{text}"
    );
    let (text, failed) = repl.call(json!({"code": "a", "session": session}));
    assert!(failed && text.contains("NameError"), "{text}");
    repl.end();
}
