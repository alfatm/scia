//! The binary against `examples/fake_server.rs`, for what a real language server cannot be made to answer.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const DOCUMENT_SYMBOLS: &str = "textDocument/documentSymbol";
const WORKSPACE_SYMBOLS: &str = "workspace/symbol";

/// A workspace whose language server answers from a script. Its Owner is stopped at the end.
struct Fake {
    directory: TempDir,
    capabilities: Value,
}

struct Ran {
    output: Output,
}

impl Ran {
    fn stdout(&self) -> &str {
        std::str::from_utf8(&self.output.stdout).unwrap()
    }

    /// The one JSON line on stdout, which follows the schema, with nothing on stderr.
    #[track_caller]
    fn json(&self, exit: i32) -> Value {
        let stderr = String::from_utf8_lossy(&self.output.stderr);
        assert_eq!(stderr, "", "stdout: {}", self.stdout());
        assert_eq!(self.stdout().matches('\n').count(), 1);
        let envelope = serde_json::from_str(self.stdout()).unwrap();
        follows_the_schema(&envelope);
        assert_eq!(self.output.status.code(), Some(exit), "{envelope}");
        envelope
    }

    #[track_caller]
    fn ok(&self) -> Value {
        self.json(0)
    }

    #[track_caller]
    fn refused(&self, exit: i32, code: &str) -> Value {
        let mut envelope = self.json(exit);
        assert_eq!(envelope["error"]["code"], code, "{envelope}");
        envelope["error"].take()
    }
}

impl Fake {
    fn new(files: &[(&str, &str)]) -> Self {
        let capabilities = json!({
            "textDocumentSync": 1,
            "documentSymbolProvider": true,
            "workspaceSymbolProvider": true,
            "referencesProvider": true,
            "diagnosticProvider": {"interFileDependencies": false, "workspaceDiagnostics": false},
        });
        let fake = Self {
            directory: tempfile::tempdir().unwrap(),
            capabilities,
        };
        for directory in ["workspace/.git", "config/lspctl", "state"] {
            std::fs::create_dir_all(fake.path(directory)).unwrap();
        }
        for (file, text) in files {
            let file = fake.path("workspace").join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        fake.configure("30s");
        fake
    }

    /// Canonical, as the server is told.
    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().canonicalize().unwrap().join(name)
    }

    fn uri(&self, file: &str) -> String {
        format!("file://{}/{file}", self.path("workspace").display())
    }

    /// The key of the answer for one file.
    fn symbols_of(&self, file: &str) -> String {
        format!("{DOCUMENT_SYMBOLS} {}", self.uri(file))
    }

    /// `request_timeout` is the backend's, for a server that never answers.
    fn configure(&self, request_timeout: &str) {
        // Cargo builds the examples for `cargo test`, but not for `cargo test --test fake`.
        // How deep below the profile's directory it puts the test differs between its versions.
        let server = std::env::current_exe()
            .unwrap()
            .ancestors()
            .map(|directory| directory.join("examples/fake_server"))
            .find(|server| server.is_file())
            .expect("run `cargo build --examples` first");
        let text = format!(
            "version = 1\n\
             default_server = \"fake\"\n\
             routes = [{{ server = \"fake\", language_id = \"rust\", extensions = [\".rs\"] }}]\n\
             [servers.fake]\n\
             executable = {}\n\
             args = {}\n\
             [session]\n\
             request_timeout = \"{request_timeout}\"\n\
             cancellation_grace = \"100ms\"\n",
            json!(server),
            json!([self.path("script.json"), self.path("log")]),
        );
        std::fs::write(self.path("config/lspctl/config.toml"), text).unwrap();
    }

    /// What the server answers from now on, by method or by method and file.
    fn answers(&self, answers: &Value) {
        let script = json!({"capabilities": self.capabilities, "answers": answers});
        std::fs::write(self.path("script.json"), script.to_string()).unwrap();
    }

    fn scia(&self, arguments: &[&str]) -> Ran {
        self.scia_with(arguments, "")
    }

    fn scia_with(&self, arguments: &[&str], input: &str) -> Ran {
        let mut scia = Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(arguments)
            .current_dir(self.path("workspace"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that takes no text may have ended already.
        let _ = scia.stdin.take().unwrap().write_all(input.as_bytes());
        let output = scia.wait_with_output().unwrap();
        Ran { output }
    }

    /// The requests since the last call, without those of the server's start: the method, and the file if there is one.
    fn asked(&self) -> Vec<(String, String)> {
        let log = std::fs::read_to_string(self.path("log")).unwrap_or_default();
        std::fs::write(self.path("log"), "").unwrap();
        let root = self.uri("");
        log.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .map(|request: Value| {
                let uri = request["params"]["textDocument"]["uri"].as_str();
                let file = uri.and_then(|uri| uri.strip_prefix(&root));
                let method = request["method"].as_str().unwrap().to_owned();
                (method, file.unwrap_or_default().to_owned())
            })
            .filter(|(method, _)| method != "initialize")
            .collect()
    }

    /// The next command starts the server again.
    fn stop(&self) -> Ran {
        self.scia(&["backend", "session", "stop", "--workspace", "."])
    }

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.path("workspace").join(file)).unwrap()
    }

    fn has_previews(&self) -> bool {
        // The backend makes the directory with its first record.
        std::fs::read_dir(self.path("state/lspctl/mutation-v1/previews"))
            .is_ok_and(|mut previews| previews.next().is_some())
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let stopped = self.stop();
        if !stopped.output.status.success() {
            eprintln!("the Owner was not stopped: {}", stopped.stdout());
        }
    }
}

/// Checks an envelope against `assets/schema.json`, and its result against the definition of its command.
#[track_caller]
fn follows_the_schema(envelope: &Value) {
    let schema: Value = serde_json::from_str(include_str!("../assets/schema.json")).unwrap();
    let mut parts = vec![("failure".to_owned(), envelope)];
    if envelope["ok"] == true {
        let command = envelope["command"].as_str().unwrap().replace(' ', "%20");
        parts = vec![
            ("success".to_owned(), envelope),
            (command, &envelope["result"]),
        ];
    }
    for (definition, value) in parts {
        let url = "https://scia.invalid/schema.json";
        let mut schemas = boon::Schemas::new();
        let mut compiler = boon::Compiler::new();
        compiler.add_resource(url, schema.clone()).unwrap();
        let compiled = compiler
            .compile(&format!("{url}#/$defs/{definition}"), &mut schemas)
            .unwrap();
        let valid = schemas.validate(value, compiled);
        assert!(valid.is_ok(), "{}\n{envelope}", valid.unwrap_err());
    }
}

/// The LSP range, in UTF-16, of the only place where `snippet` stands in `text`.
#[track_caller]
fn range(text: &str, snippet: &str) -> Value {
    assert_eq!(text.matches(snippet).count(), 1, "{snippet:?}");
    let start = text.find(snippet).unwrap();
    let at = |byte: usize| {
        let before = &text[..byte];
        let line = before.rsplit('\n').next().unwrap();
        json!({"line": before.matches('\n').count(), "character": line.encode_utf16().count()})
    };
    json!({"start": at(start), "end": at(start + snippet.len())})
}

/// A `DocumentSymbol` for a definition that holds its name for the first time where the name stands.
#[track_caller]
fn symbol(text: &str, name: &str, kind: u32, definition: &str, children: Value) -> Value {
    let mut selection = range(text, definition);
    let before = &definition[..definition.find(name).unwrap_or(0)];
    assert!(!before.contains('\n'));
    let start = selection["start"]["character"].as_u64().unwrap() + before.len() as u64;
    selection["start"]["character"] = json!(start);
    selection["end"] = selection["start"].clone();
    selection["end"]["character"] = json!(start + name.len() as u64);
    json!({
        "name": name,
        "kind": kind,
        "range": range(text, definition),
        "selectionRange": selection,
        "children": children,
    })
}

const MODULE: u32 = 2;
const METHOD: u32 = 6;
const FUNCTION: u32 = 12;
const OBJECT: u32 = 19;
const STRUCT: u32 = 23;

fn digest(text: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(text)))
}

/// Every order of the list that starts elsewhere, and the reverse of each.
fn orders(items: &[Value]) -> Vec<Vec<Value>> {
    let mut orders = Vec::new();
    for start in 0..items.len() {
        let mut order = items.to_vec();
        order.rotate_left(start);
        orders.push(order.clone());
        order.reverse();
        orders.push(order);
    }
    orders
}

const LIB: &str = "src/lib.rs";

/// The commands that need the whole range of `alpha`: none may give text or make a preview.
#[track_caller]
fn refuses_to_read_or_edit(fake: &Fake, exit: i32, code: &str, case: &str) {
    let before = fake.text(LIB);
    let digest = digest(&before);
    let expected = ["--file", LIB, "--expected-digest", &digest, "--stdin"];
    let commands: [&[&str]; 4] = [
        &["read", "alpha"],
        &["read", "alpha", "--file", LIB],
        &[&["replace", "alpha"], &expected[..]].concat(),
        &[&["insert", "--after", "alpha"], &expected[..]].concat(),
    ];
    for command in commands {
        let ran = fake.scia_with(command, "fn beta() {}");
        let answer = ran.json(exit);
        assert_eq!(answer["error"]["code"], code, "{case}: {answer}");
        assert!(!fake.has_previews(), "{case}: {command:?}");
    }
    assert_eq!(fake.text(LIB), before, "{case}");
}

/// `find` still says where the symbol is, but gives nothing that an edit would take.
#[track_caller]
fn finds_a_location_only(answer: &Value) {
    let items = answer["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{answer}");
    assert_eq!(items[0]["path"], "alpha");
    assert_eq!(items[0]["precision"], "location-only");
    assert!(items[0].get("locator").is_none(), "{answer}");
}

#[test]
fn a_symbol_known_by_its_location_is_found_but_not_read_or_edited() {
    let text = "fn alpha() {\n    1;\n}\n";
    let fake = Fake::new(&[(LIB, text)]);
    let location = json!({"uri": fake.uri(LIB), "range": range(text, "alpha")});
    let flat = json!([{"name": "alpha", "kind": FUNCTION, "location": location}]);
    fake.answers(&json!({
        WORKSPACE_SYMBOLS: {"result": flat},
        DOCUMENT_SYMBOLS: {"result": flat},
    }));
    finds_a_location_only(&fake.scia(&["find", "alpha"]).ok());
    finds_a_location_only(&fake.scia(&["find", "alpha", "--file", LIB]).ok());
    refuses_to_read_or_edit(&fake, 4, "definition_range_unknown", "flat");

    // Nor does a locator made by hand from that location open the way.
    let start = text.find("alpha").unwrap();
    let locator = json!({
        "workspace": fake.path("workspace"),
        "file": LIB,
        "startByte": start,
        "endByte": start + "alpha".len(),
        "digest": digest(text),
    });
    let locator = locator.to_string();
    fake.scia_with(&["replace", "--locator", &locator, "--stdin"], "beta")
        .refused(5, "stale_locator");
    assert!(!fake.has_previews());
}

#[test]
fn a_range_that_is_not_in_the_file_refuses_the_whole_command() {
    // The emoji is two UTF-16 units, at 5 and 6 of the second line.
    let text = "fn alpha() {\n    \"🚀\";\n}\n";
    let fake = Fake::new(&[(LIB, text)]);
    let place = |line: u32, character: u32| json!({"line": line, "character": character});
    let whole = json!({"start": place(0, 0), "end": place(2, 1)});
    let name = range(text, "alpha");
    let found = json!([{
        "name": "alpha",
        "kind": FUNCTION,
        "location": {"uri": fake.uri(LIB), "range": name},
    }]);
    let answer = |range: &Value, selection: &Value| {
        let symbol =
            json!({"name": "alpha", "kind": FUNCTION, "range": range, "selectionRange": selection});
        fake.answers(&json!({
            WORKSPACE_SYMBOLS: {"result": found},
            DOCUMENT_SYMBOLS: {"result": [symbol]},
        }));
    };
    answer(&whole, &name);
    let read = fake.scia(&["read", "alpha"]).ok();
    assert_eq!(read["result"]["source"], text.trim_end());

    let to = |end: Value| json!({"start": place(0, 0), "end": end});
    for (case, range, selection) in [
        ("a line past the end", to(place(9, 0)), name.clone()),
        (
            "a column past the end of its line",
            to(place(2, 2)),
            name.clone(),
        ),
        (
            "an end inside a surrogate pair",
            to(place(1, 6)),
            name.clone(),
        ),
        (
            "a start inside a surrogate pair",
            json!({"start": place(1, 6), "end": place(2, 1)}),
            json!({"start": place(1, 7), "end": place(1, 8)}),
        ),
        (
            "a reversed range",
            json!({"start": place(2, 1), "end": place(0, 0)}),
            name.clone(),
        ),
        (
            "a reversed name",
            whole.clone(),
            json!({"start": name["end"], "end": name["start"]}),
        ),
    ] {
        answer(&range, &selection);
        refuses_to_read_or_edit(&fake, 8, "malformed_server_result", case);
        let answer = fake.scia(&["find", "alpha"]).ok();
        finds_a_location_only(&answer);
        assert_eq!(answer["meta"]["warnings"][0]["code"], "file_not_read");
    }
}

const STACK: &str = "\
pub struct Stack<T>(Vec<T>);
impl<T> Stack<T> {
    pub fn push(&mut self, item: T) {}
    pub fn pop(&mut self) {}
}
impl<T> Run for Stack<T> {
    fn push(&mut self) {}
}
mod inner {
    pub fn push() {}
}
twins!(push);
";

/// The symbols of `STACK`, as a server gives them that puts what a macro makes where the macro is called.
fn stack_symbols() -> Vec<Value> {
    let block = |head: &str| {
        let start = STACK.find(head).unwrap();
        &STACK[start..start + STACK[start..].find("\n}\n").unwrap() + 2]
    };
    let of = |name, kind, definition, children| symbol(STACK, name, kind, definition, children);
    let method = |name, definition| of(name, METHOD, definition, json!([]));
    let twin = |kind| of("push", kind, "twins!(push);", json!([]));
    vec![
        of("Stack", STRUCT, "pub struct Stack<T>(Vec<T>);", json!([])),
        of(
            "impl<T> Stack<T>",
            OBJECT,
            block("impl<T> Stack"),
            json!([
                method("push", "pub fn push(&mut self, item: T) {}"),
                method("pop", "pub fn pop(&mut self) {}"),
            ]),
        ),
        of(
            "impl<T> Run for Stack<T>",
            OBJECT,
            block("impl<T> Run"),
            json!([method("push", "fn push(&mut self) {}")]),
        ),
        of(
            "inner",
            MODULE,
            block("mod inner"),
            json!([of("push", FUNCTION, "pub fn push() {}", json!([]))]),
        ),
        twin(FUNCTION),
        twin(STRUCT),
    ]
}

/// `path kind file:startLine` of each item.
fn places(items: &Value) -> Vec<String> {
    let place = |item: &Value| {
        let field = |name: &str| item[name].as_str().unwrap().to_owned();
        let line = &item["startLine"];
        format!(
            "{} {} {}:{line}",
            field("path"),
            field("kind"),
            field("file")
        )
    };
    items.as_array().unwrap().iter().map(place).collect()
}

#[test]
fn the_order_of_the_servers_answers_changes_nothing() {
    let fake = Fake::new(&[(LIB, STACK), ("src/other.rs", "fn push_all() {}\n")]);
    let symbols = stack_symbols();
    let other = symbol(
        "fn push_all() {}\n",
        "push_all",
        FUNCTION,
        "fn push_all() {}",
        json!([]),
    );
    let hint = |file: &str, symbol: &Value, container: &str| {
        json!({
            "name": symbol["name"],
            "kind": symbol["kind"],
            "containerName": container,
            "location": {"uri": fake.uri(file), "range": symbol["selectionRange"]},
        })
    };
    let hints = [
        hint(LIB, &symbols[1]["children"][0], "Stack"),
        hint(LIB, &symbols[2]["children"][0], "Stack"),
        hint(LIB, &symbols[3]["children"][0], "inner"),
        hint(LIB, &symbols[4], ""),
        hint(LIB, &symbols[5], ""),
        hint("src/other.rs", &other, ""),
    ];
    // So neither list has orders that are not tried.
    assert_eq!(symbols.len(), hints.len());
    for (hints, symbols) in orders(&hints).into_iter().zip(orders(&symbols)) {
        fake.answers(&json!({
            WORKSPACE_SYMBOLS: {"result": hints},
            fake.symbols_of(LIB): {"result": symbols},
            fake.symbols_of("src/other.rs"): {"result": [other]},
        }));
        let of_type = [
            "impl<T> Stack<T>/push method src/lib.rs:3",
            "impl<T> Run for Stack<T>/push method src/lib.rs:7",
        ];
        let all = [
            of_type[0],
            of_type[1],
            "inner/push function src/lib.rs:10",
            "push function src/lib.rs:12",
            "push struct src/lib.rs:12",
        ];
        let found = |arguments: &[&str]| {
            let answer = fake.scia(&[&["find"], arguments].concat()).ok();
            places(&answer["result"]["items"])
        };
        assert_eq!(found(&["push", "--file", LIB]), all);
        assert_eq!(found(&["Stack/push"]), of_type);
        // The two at the same place cannot be told apart, so they are hints only.
        let in_workspace = [&all[..], &["push_all function src/other.rs:1"]].concat();
        assert_eq!(found(&["push"]), in_workspace);

        let refused = |selector: &str| {
            let refused = fake.scia(&["read", selector]);
            let error = refused.refused(3, "ambiguous_symbol");
            places(&error["data"]["candidates"])
        };
        assert_eq!(refused("push"), all);
        assert_eq!(refused("Stack/push"), of_type);
        for (selector, source) in [
            ("inner/push", "pub fn push() {}"),
            ("impl<T> Run for Stack<T>/push", "fn push(&mut self) {}"),
        ] {
            let read = fake.scia(&["read", selector]).ok();
            assert_eq!(read["result"]["source"], source);
        }
        let read = fake.scia(&["read", "Stack/pop", "--file", LIB]).ok();
        assert_eq!(read["result"]["path"], "impl<T> Stack<T>/pop");
    }
}

#[test]
fn two_symbols_of_one_name_without_ranges_stay_two() {
    let fake = Fake::new(&[(LIB, "")]);
    let hints = ["A", "B"].map(|container| {
        json!({"name": "make", "kind": METHOD, "containerName": container, "location": {"uri": fake.uri(LIB)}})
    });
    // The second one twice, as a file that belongs to two crates is listed.
    let hints = [&hints[..], &hints[1..]].concat();
    for hints in orders(&hints) {
        // The file has a symbol, or the server would be asked again until it is idle.
        let other = json!({"name": "other", "kind": MODULE, "range": range("", ""), "selectionRange": range("", "")});
        fake.answers(&json!({
            WORKSPACE_SYMBOLS: {"result": hints},
            DOCUMENT_SYMBOLS: {"result": [other]},
        }));
        let answer = fake.scia(&["find", "make"]).ok();
        let items = answer["result"]["items"].as_array().unwrap();
        let paths: Vec<&Value> = items.iter().map(|item| &item["path"]).collect();
        assert_eq!(paths, ["A/make", "B/make"]);
    }
}

/// Three files with one symbol `make` each, and one outside the workspace.
fn makers() -> Fake {
    let text = "fn make() {}\n";
    let files = ["src/a.rs", "src/deep/b.rs", "src/deeper/c.rs"];
    let fake = Fake::new(&files.map(|file| (file, text)));
    let kinds = [FUNCTION, STRUCT, FUNCTION];
    let mut hints: Vec<Value> = files
        .iter()
        .zip(kinds)
        .map(|(file, kind)| {
            let location = json!({"uri": fake.uri(file), "range": range(text, "make")});
            json!({"name": "make", "kind": kind, "location": location})
        })
        .collect();
    let outside = json!({"uri": "file:///elsewhere/make.rs", "range": range(text, "make")});
    hints.push(json!({"name": "make", "kind": FUNCTION, "location": outside}));
    let mut answers = json!({WORKSPACE_SYMBOLS: {"result": hints}});
    for (file, kind) in files.iter().zip(kinds) {
        let symbol = symbol(text, "make", kind, "fn make() {}", json!([]));
        answers[fake.symbols_of(file)] = json!({"result": [symbol]});
    }
    fake.answers(&answers);
    fake
}

/// A request without a document, or about one.
fn asked(method: &str, file: &str) -> (String, String) {
    (method.to_owned(), file.to_owned())
}

#[test]
fn find_filters_and_cuts_before_it_opens_a_file() {
    let fake = makers();
    for (arguments, files, reason) in [
        (
            &[][..],
            &["src/a.rs", "src/deep/b.rs", "src/deeper/c.rs"][..],
            Value::Null,
        ),
        (&["--scope", "src/deep"], &["src/deep/b.rs"], Value::Null),
        (&["--kind", "struct"], &["src/deep/b.rs"], Value::Null),
        (
            &["--kind", "function", "--scope", "src/deep"],
            &[],
            Value::Null,
        ),
        (&["--limit", "1"], &["src/a.rs"], json!("limit")),
        (
            &["--limit", "3"],
            &["src/a.rs", "src/deep/b.rs", "src/deeper/c.rs"],
            Value::Null,
        ),
    ] {
        fake.asked();
        let answer = fake.scia(&[&["find", "make"], arguments].concat()).ok();
        let items = answer["result"]["items"].as_array().unwrap();
        let found: Vec<&Value> = items.iter().map(|item| &item["file"]).collect();
        assert_eq!(found, files, "{arguments:?}");
        // `complete` would say that there is no other one.
        let completeness = if reason.is_null() {
            "unknown"
        } else {
            "partial"
        };
        let meta = &answer["meta"];
        assert_eq!(meta["completeness"], completeness);
        assert_eq!(meta["truncationReason"], reason);
        assert_eq!(meta["warnings"][0]["code"], "external_symbols_omitted");
        let opened = files.iter().map(|file| asked(DOCUMENT_SYMBOLS, file));
        let expected: Vec<_> = [asked(WORKSPACE_SYMBOLS, "")]
            .into_iter()
            .chain(opened)
            .collect();
        assert_eq!(fake.asked(), expected, "{arguments:?}");
    }
}

#[test]
fn an_outline_asks_the_server_once() {
    let fake = makers();
    // The first one starts the server.
    for _ in 0..2 {
        let answer = fake.scia(&["outline", "src/a.rs"]).ok();
        assert_eq!(answer["result"]["items"][0]["path"], "make");
        assert_eq!(fake.asked(), [asked(DOCUMENT_SYMBOLS, "src/a.rs")]);
    }
}

#[test]
fn a_search_that_failed_is_no_empty_list() {
    let mut fake = makers();
    fake.configure("2s");
    // `read` would call it a symbol that does not exist.
    let all = ["find", "read", "refs", "inspect"];
    let refused = |fake: &Fake, commands: &[&str], exit: i32, code: &str| {
        for command in commands {
            fake.scia(&[command, "make"]).refused(exit, code);
        }
    };
    let error = json!({"code": -32603, "message": "broken"});
    fake.answers(&json!({WORKSPACE_SYMBOLS: {"error": error}}));
    refused(&fake, &all, 8, "backend_error");
    fake.answers(&json!({WORKSPACE_SYMBOLS: {"silent": "until_cancelled"}}));
    refused(&fake, &all[..2], 4, "timeout");
    // The backend ends a server that does not answer a cancellation either, and the next command starts another.
    fake.answers(&json!({WORKSPACE_SYMBOLS: {"silent": "forever"}}));
    refused(&fake, &all[..1], 8, "backend_error");
    fake.answers(&json!({WORKSPACE_SYMBOLS: {"result": {"items": []}}}));
    refused(&fake, &all, 8, "backend_error");

    // A file that cannot be asked about costs `find` its details, and `outline` everything.
    let hint =
        json!([{"name": "make", "kind": FUNCTION, "location": {"uri": fake.uri("src/a.rs")}}]);
    for (failing, exit, code) in [
        (json!({"error": error}), 8, "backend_error"),
        (json!({"silent": "until_cancelled"}), 4, "timeout"),
    ] {
        fake.answers(&json!({
            WORKSPACE_SYMBOLS: {"result": hint},
            DOCUMENT_SYMBOLS: failing,
        }));
        let answer = fake.scia(&["find", "make"]).ok();
        assert_eq!(answer["result"]["items"][0]["precision"], "location-only");
        assert_eq!(answer["meta"]["completeness"], "unknown");
        assert_eq!(answer["meta"]["warnings"][0]["code"], "file_not_read");
        fake.scia(&["outline", "src/a.rs"]).refused(exit, code);
    }

    fake.stop();
    fake.capabilities["workspaceSymbolProvider"] = json!(false);
    fake.answers(&json!({}));
    refused(&fake, &all, 4, "capability_unavailable");
}

const REFERENCES: &str = "textDocument/references";
const DIAGNOSTICS: &str = "textDocument/diagnostic";
const USES: &str = "src/uses.rs";

/// `target` in one file, and `count` uses of it in the one function of another file.
fn used(count: usize) -> Fake {
    let text = "fn target() {}\n";
    let calls = "    target();\n".repeat(count);
    let uses = format!("fn caller() {{\n{calls}}}\n");
    let fake = Fake::new(&[(LIB, text), (USES, &uses)]);
    let target = symbol(text, "target", FUNCTION, text.trim_end(), json!([]));
    let caller = symbol(&uses, "caller", FUNCTION, uses.trim_end(), json!([]));
    // Backwards, as no order is promised.
    let references: Vec<Value> = (1..=count)
        .rev()
        .map(|line| {
            let range = json!({"start": {"line": line, "character": 4}, "end": {"line": line, "character": 10}});
            json!({"uri": fake.uri(USES), "range": range})
        })
        .collect();
    fake.answers(&json!({
        REFERENCES: {"result": references},
        fake.symbols_of(LIB): {"result": [target]},
        fake.symbols_of(USES): {"result": [caller]},
    }));
    fake
}

#[test]
fn many_references_in_one_file_cost_no_more_than_one() {
    let refs = [
        "refs",
        "target",
        "--file",
        LIB,
        "--timings",
        "--limit",
        "200",
    ];
    let grouped = [&refs[..], &["--group-by", "symbol", "--include-source"]].concat();
    // Each with a server that has not seen the file of the uses.
    let cost = |count: usize, arguments: &[&str]| {
        let fake = used(count);
        let answer = fake.scia(arguments).ok();
        assert_eq!(answer["result"]["total"], count);
        assert_eq!(answer["meta"]["truncated"], false);
        let items = answer["result"]["items"].as_array().unwrap();
        let lines: Vec<_> = items.iter().map(|item| item["line"].as_u64()).collect();
        assert_eq!(lines, (2..count as u64 + 2).map(Some).collect::<Vec<_>>());
        let read = answer["meta"]["timings"]["filesRead"].as_u64().unwrap();
        (items.clone(), fake.asked(), read)
    };
    let resolution = asked(DOCUMENT_SYMBOLS, LIB);
    let (_, requests, read) = cost(150, &refs);
    assert_eq!(requests, [resolution.clone(), asked(REFERENCES, LIB)]);
    assert_eq!(read, 2);

    let (items, requests, read) = cost(150, &grouped);
    for item in items {
        assert_eq!(
            (&item["symbol"], &item["text"]),
            (&json!("caller"), &json!("target();"))
        );
    }
    let enrichment = asked(DOCUMENT_SYMBOLS, USES);
    assert_eq!(requests, [resolution, asked(REFERENCES, LIB), enrichment]);
    assert_eq!(read, cost(1, &grouped).2);
}

#[test]
fn a_cut_list_of_references_tells_the_total_or_that_it_is_unknown() {
    let cut = |fake: &Fake, limit: &str| {
        let answer = fake
            .scia(&["refs", "target", "--file", LIB, "--limit", limit])
            .ok();
        let (result, meta) = (&answer["result"], &answer["meta"]);
        assert_eq!(meta["completeness"], "partial");
        assert_eq!(meta["truncated"], true);
        let items = result["items"].as_array().unwrap().len();
        (
            items,
            result["total"].clone(),
            meta["truncationReason"].clone(),
        )
    };
    let fake = used(150);
    assert_eq!(cut(&fake, "100"), (100, json!(150), json!("limit")));
    // One more than the backend gives at once.
    let fake = used(1001);
    assert_eq!(
        cut(&fake, "1000"),
        (1000, Value::Null, json!("server_limit"))
    );
    assert_eq!(cut(&fake, "10"), (10, Value::Null, json!("limit")));
}

/// One function that calls itself, so that every part of `inspect` is about the file it was resolved in.
const ITSELF: &str = "fn itself() {\n    itself();\n}\n";

/// The answers of a server that can do all that `inspect` asks for.
fn inspectable(fake: &Fake) -> Value {
    let name = json!({"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}});
    let call = json!({"start": {"line": 1, "character": 4}, "end": {"line": 1, "character": 10}});
    let symbol = json!([{
        "name": "itself",
        "kind": FUNCTION,
        "range": range(ITSELF, ITSELF.trim_end()),
        "selectionRange": name,
    }]);
    let hint = json!([{"name": "itself", "kind": FUNCTION, "location": {"uri": fake.uri(LIB), "range": name}}]);
    let diagnostic = json!({"range": call, "severity": 2, "message": "endless"});
    json!({
        WORKSPACE_SYMBOLS: {"result": hint},
        DOCUMENT_SYMBOLS: {"result": symbol},
        REFERENCES: {"result": [{"uri": fake.uri(LIB), "range": call}]},
        DIAGNOSTICS: {"result": {"kind": "full", "items": [diagnostic]}},
    })
}

const INSPECT: [&str; 8] = [
    "inspect",
    "itself",
    "--source",
    "--refs",
    "9",
    "--group-by",
    "symbol",
    "--diagnostics",
];

/// `status` and `reason` of the source, the references and the diagnostics. What a part that is there holds is checked.
#[track_caller]
fn statuses(answer: &Value) -> [(String, String); 3] {
    let result = &answer["result"];
    assert_eq!(result["target"]["path"], "itself");
    ["source", "refs", "diagnostics"].map(|name| {
        let part = &result[name];
        let field = |name: &str| part[name].as_str().unwrap_or_default().to_owned();
        if part["status"] == "ok" {
            let (content, expected) = match name {
                "source" => (&part["source"], json!(ITSELF.trim_end())),
                "refs" => (&part["items"][0]["symbol"], json!("itself")),
                _ => (&part["items"][0]["message"], json!("endless")),
            };
            assert_eq!(content, &expected);
        }
        (field("status"), field("reason"))
    })
}

#[test]
fn each_part_of_inspect_fails_alone() {
    let mut fake = Fake::new(&[(LIB, ITSELF)]);
    fake.configure("2s");
    let ok = || ("ok".to_owned(), String::new());
    let not = |status: &str, reason: &str| (status.to_owned(), reason.to_owned());
    let inspect = |fake: &Fake, answers: &Value| {
        fake.asked();
        fake.answers(answers);
        let answer = fake.scia(&INSPECT).ok();
        let statuses = statuses(&answer);
        let good = statuses.iter().all(|(status, _)| status == "ok");
        assert_eq!(
            answer["meta"]["completeness"] == "partial",
            !good,
            "{answer}"
        );
        // However the parts end, the symbol is looked for once.
        let requests = fake.asked();
        let count = |wanted: &str| {
            requests
                .iter()
                .filter(|(method, _)| method == wanted)
                .count()
        };
        assert_eq!(
            (count(WORKSPACE_SYMBOLS), count(DOCUMENT_SYMBOLS)),
            (1, 1),
            "{requests:?}"
        );
        statuses
    };
    let whole = inspectable(&fake);
    assert_eq!(inspect(&fake, &whole), [ok(), ok(), ok()]);

    let error = json!({"error": {"code": -32603, "message": "broken"}});
    let late = json!({"silent": "until_cancelled"});
    // The server is ended, and the diagnostics come from the next one.
    let never = json!({"silent": "forever"});
    for (method, failing, reason) in [
        (REFERENCES, &error, "backend_error"),
        (DIAGNOSTICS, &error, "backend_error"),
        (REFERENCES, &late, "timeout"),
        (DIAGNOSTICS, &late, "timeout"),
        (REFERENCES, &never, "backend_error"),
    ] {
        let mut answers = whole.clone();
        answers[method] = failing.clone();
        let failed = not("unavailable", reason);
        let expected = if method == REFERENCES {
            [ok(), failed, ok()]
        } else {
            [ok(), ok(), failed]
        };
        assert_eq!(inspect(&fake, &answers), expected, "{method}");
    }

    // The file changes while the server works on a part, and stays another one for the next. The line of the name is
    // then too short for the place it had, which is no mistake of the caller's.
    let file = fake.path("workspace").join(LIB);
    let stale = || not("stale", "source_changed");
    for (method, expected) in [
        (REFERENCES, [ok(), stale(), stale()]),
        (DIAGNOSTICS, [ok(), ok(), stale()]),
    ] {
        let mut answers = whole.clone();
        answers[method]["write"] = json!({"file": file, "text": format!("\n{ITSELF}")});
        assert_eq!(inspect(&fake, &answers), expected, "{method}");
        std::fs::write(&file, ITSELF).unwrap();
    }

    fake.stop();
    fake.capabilities["referencesProvider"] = json!(false);
    let unsupported = not("unsupported", "capability_unavailable");
    assert_eq!(inspect(&fake, &whole), [ok(), unsupported, ok()]);

    // Diagnostics that cannot be asked for may still be sent, so that none came says nothing.
    fake.stop();
    fake.capabilities["referencesProvider"] = json!(true);
    fake.capabilities["diagnosticProvider"] = Value::Null;
    let unknown = not("partial", "diagnostics_unknown");
    assert_eq!(inspect(&fake, &whole), [ok(), ok(), unknown]);
}

/// Text of which JSON escapes nearly every character, and that is several bytes to one character elsewhere.
fn escaped(length: usize) -> String {
    "\"\\\t\u{1}\u{7f}🚀".chars().cycle().take(length).collect()
}

/// Runs the command with a limit. What it prints is never longer, and is an answer or a refusal that says so.
#[track_caller]
fn fits(fake: &Fake, command: &[&str], format: &str, limit: usize) -> bool {
    let number = limit.to_string();
    let all = [
        command,
        &["--format", format, "--max-output-bytes", &number],
    ]
    .concat();
    let ran = fake.scia(&all);
    assert!(ran.stdout().len() <= limit, "{limit}: {}", ran.stdout());
    let fitting = ran.output.status.success();
    if format == "json" {
        let envelope = ran.json(if fitting { 0 } else { 2 });
        let code = &envelope["error"]["code"];
        assert!(fitting || code == "output_too_large", "{envelope}");
    } else {
        assert!(fitting || ran.stdout().starts_with("error output_too_large: "));
    }
    fitting
}

#[test]
fn no_answer_is_longer_than_its_limit() {
    let body = format!("    \"{}\n", escaped(150)).repeat(300);
    let text = format!("fn long() {{ // {}\n{body}}}\n", escaped(1500));
    let fake = Fake::new(&[(LIB, &text)]);
    let mut long = symbol(&text, "long", FUNCTION, text.trim_end(), json!([]));
    long["detail"] = json!(escaped(1500));
    let name = long["selectionRange"].clone();
    fake.answers(&json!({
        DOCUMENT_SYMBOLS: {"result": [long]},
        REFERENCES: {"result": [{"uri": fake.uri(LIB), "range": name}]},
        DIAGNOSTICS: {"result": {"kind": "full", "items": [
            {"range": name, "severity": 1, "message": escaped(1500)},
        ]}},
    }));
    let read = fake.scia(&["read", "long", "--file", LIB]).ok();
    assert_eq!(read["result"]["source"], text.trim_end());

    let inspect = [
        "inspect",
        "long",
        "--file",
        LIB,
        "--source",
        "--refs",
        "9",
        "--diagnostics",
    ];
    let read = ["read", "long", "--file", LIB];
    let outline = ["outline", LIB];
    // A compact outline shows no details, so it has nothing here that is too long.
    assert!(fits(&fake, &outline, "compact", 1024));
    for (command, format) in [
        (&read[..], "json"),
        (&read, "compact"),
        (&outline, "json"),
        (&inspect, "json"),
        (&inspect, "compact"),
    ] {
        // The first limit that is enough, by halves.
        let (mut below, mut enough) = (1024, 32 * 1024);
        assert!(!fits(&fake, command, format, below), "{command:?} {format}");
        assert!(fits(&fake, command, format, enough), "{command:?} {format}");
        while below + 1 < enough {
            let middle = usize::midpoint(below, enough);
            let fitting = fits(&fake, command, format, middle);
            if fitting {
                enough = middle;
            } else {
                below = middle;
            }
        }
    }
}

#[test]
fn no_refusal_is_longer_than_its_limit() {
    let fake = Fake::new(&[(LIB, "")]);
    let error = json!({"code": -32603, "message": escaped(5000)});
    fake.answers(&json!({WORKSPACE_SYMBOLS: {"error": error}}));
    let whole = fake.scia(&["read", "long"]).refused(8, "backend_error");
    assert_eq!(whole["message"], escaped(5000));
    for format in ["json", "compact"] {
        let limit = ["--format", format, "--max-output-bytes", "1024"];
        let ran = fake.scia(&[&["read", "long"], &limit[..]].concat());
        assert!(ran.stdout().len() <= 1024, "{} bytes", ran.stdout().len());
        assert!(ran.stdout().contains("backend_error"));
        if format == "json" {
            ran.refused(8, "backend_error");
        }
    }
}

const FAILED: &str = "Failed to load workspaces.";

#[test]
fn a_project_the_server_could_not_load_is_not_an_empty_one() {
    let text = "fn alpha() {}\n";
    let fake = Fake::new(&[(LIB, text)]);
    let alpha = symbol(text, "alpha", FUNCTION, "fn alpha() {}", json!([]));
    let status = json!({"health": "error", "quiescent": true, "message": FAILED});
    fake.answers(&json!({
        "initialized": {"status": status},
        WORKSPACE_SYMBOLS: {"result": []},
        DOCUMENT_SYMBOLS: {"result": [alpha]},
        REFERENCES: {"result": []},
    }));
    for command in ["find", "read", "refs", "inspect"] {
        let error = fake.scia(&[command, "alpha"]);
        let error = error.refused(4, "project_not_loaded");
        assert!(error["message"].as_str().unwrap().contains(FAILED));
        assert_eq!(error["retry"], "after_change");
    }
    // What the file alone tells is still told.
    let read = fake.scia(&["read", "alpha", "--file", LIB]).ok();
    assert_eq!(read["meta"]["completeness"], "complete");

    let refs = ["refs", "alpha", "--file", LIB];
    let answer = fake.scia(&refs).ok();
    assert_eq!(answer["result"], json!({"total": null, "items": []}));
    assert_eq!(answer["meta"]["completeness"], "partial");
    assert_eq!(answer["meta"]["warnings"][0]["code"], "project_not_loaded");
    let compact = fake.scia(&[&refs[..], &["--format", "compact"]].concat());
    assert!(compact.stdout().contains("! warning project_not_loaded: "));

    fake.scia(&["rename", "alpha", "beta", "--file", LIB])
        .refused(4, "project_not_loaded");
    assert!(!fake.has_previews());

    let doctor = fake.scia(&["doctor"]).ok();
    assert_eq!(doctor["result"]["ready"], false);
    let problem = &doctor["result"]["problems"][0];
    assert_eq!(problem["code"], "project_not_loaded");
    assert!(problem["message"].as_str().unwrap().contains(FAILED));
}

#[test]
fn what_the_server_complains_of_is_told_with_its_answers() {
    let fake = used(2);
    let told = format!("no dependencies {}", "x".repeat(400));
    let status = json!({"health": "warning", "quiescent": true, "message": told});
    fake.answers(&json!({
        REFERENCES: {"result": [], "status": status},
        DOCUMENT_SYMBOLS: {"result": [symbol(&fake.text(LIB), "target", FUNCTION, "fn target() {}", json!([]))]},
    }));
    let refs = fake.scia(&["refs", "target", "--file", LIB]).ok();
    let warning = &refs["meta"]["warnings"][0];
    assert_eq!(warning["code"], "project_partly_loaded");
    let message = warning["message"].as_str().unwrap();
    assert!(message.contains("no dependencies") && message.len() < 300);
    // It may be harmless, so it stops nothing.
    let doctor = fake.scia(&["doctor"]).ok();
    assert_eq!(doctor["result"]["ready"], true);
    let problem = &doctor["result"]["problems"][0];
    assert_eq!(problem["code"], "project_partly_loaded");
    assert!(problem["message"].as_str().unwrap().contains(&told));
}

/// It runs no work that it reports, as rust-analyzer between two stages of loading.
#[test]
fn a_server_that_says_it_is_not_done_is_waited_for() {
    let text = "fn alpha() {}\n";
    let fake = Fake::new(&[(LIB, text)]);
    let status = |quiescent: bool| json!({"health": "ok", "quiescent": quiescent, "message": null});
    fake.answers(&json!({WORKSPACE_SYMBOLS: {"result": [], "status": status(false)}}));
    let find = ["find", "alpha", "--timeout", "2s"];
    // A server that has just started, and one that runs.
    for _ in 0..2 {
        fake.scia(&find).refused(4, "server_indexing");
    }
    let location = json!({"uri": fake.uri(LIB), "range": range(text, "alpha")});
    let hint = json!([{"name": "alpha", "kind": FUNCTION, "location": location}]);
    let alpha = symbol(text, "alpha", FUNCTION, "fn alpha() {}", json!([]));
    fake.answers(&json!({
        WORKSPACE_SYMBOLS: {"result": hint},
        DOCUMENT_SYMBOLS: {"result": [alpha], "status": status(true)},
    }));
    fake.scia(&["outline", LIB]).ok();
    let found = fake.scia(&find).ok();
    assert_eq!(found["result"]["items"][0]["path"], "alpha");
    assert!(found["meta"]["warnings"].as_array().unwrap().is_empty());
}
