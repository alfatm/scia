//! The binary against a real rust-analyzer.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use serde_json::{Value, json};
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
        serde_json::from_str(self.stdout()).unwrap()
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
        let mut fixture = Self {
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
        let git = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&workspace)
            .status()
            .unwrap();
        assert!(git.success());

        std::fs::create_dir_all(fixture.path("config/lspctl")).unwrap();
        std::fs::create_dir_all(fixture.path("state")).unwrap();
        let config = format!(
            "version = 1\n\
             default_server = \"rust\"\n\
             routes = [{{ server = \"rust\", language_id = \"rust\", extensions = [\".rs\"] }}]\n\
             [servers.rust]\n\
             executable = {}\n",
            json!(rust_analyzer())
        );
        std::fs::write(fixture.path("config/lspctl/config.toml"), config).unwrap();
        fixture.first = fixture.scia(&["find", "create"]).ok();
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
        let output = Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(arguments)
            .current_dir(directory)
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("PATH", path_without_lspctl())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        Ran { output }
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

/// Scia must not need the lspctl binary. The toolchain that runs the tests comes first, for rust-analyzer.
fn path_without_lspctl() -> OsString {
    let toolchain = Path::new(env!("CARGO")).parent().unwrap().to_owned();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let directories = std::iter::once(toolchain)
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
        file.starts_with('/') && file.ends_with("option.rs"),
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
    // One file, the references, the diagnostics, and the capabilities.
    let answer = fixture.scia(&in_file).ok();
    let calls = |answer: &Value| answer["meta"]["timings"]["backendCalls"].as_u64().unwrap();
    assert!(calls(&answer) <= 4, "{answer}");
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

    // Also the workspace symbols, and whether the server was idle before that first question.
    let searched = fixture.scia(&parts).ok();
    assert!(calls(&searched) <= 6, "{searched}");
    assert_eq!(&searched["result"], result);

    let bare = fixture.scia(&["inspect", "UserService/create"]).ok();
    let fields: Vec<_> = bare["result"].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["target"]);
    assert!(bare["meta"].get("timings").is_none());

    for arguments in [&in_file[..], &parts] {
        let small = [arguments, &["--max-output-bytes", "1024"]].concat();
        let ran = fixture.scia(&small);
        assert!(ran.stdout().len() <= 1024);
        let cut = ran.ok();
        assert_eq!(cut["meta"]["truncated"], true);
        assert_eq!(cut["result"]["refs"]["status"], "partial");
        assert_eq!(cut["result"]["refs"]["reason"], "output_budget");
    }
}
