//! The binary against `examples/fake_server.rs`, for what a real language server cannot be made to answer.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use scia::paths::canonical;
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
        canonical(self.directory.path()).unwrap().join(name)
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

    /// Makes it a server of other files than Rust.
    fn serves(&self, language: &str, extension: &str) {
        let config = self.path("config/lspctl/config.toml");
        let configured = std::fs::read_to_string(&config).unwrap();
        let other = configured
            .replace("\"rust\"", &format!("\"{language}\""))
            .replace(".rs", extension);
        std::fs::write(config, other).unwrap();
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

        let refused = |command: &[&str]| {
            let refused = fake.scia(command);
            let error = refused.refused(3, "ambiguous_symbol");
            places(&error["data"]["candidates"])
        };
        assert_eq!(refused(&["read", "push"]), all);
        assert_eq!(refused(&["rename", "Stack/push", "add"]), of_type);
        // A question means the type's own method, as a call does.
        for (selector, source) in [
            ("Stack/push", "pub fn push(&mut self, item: T) {}"),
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
fn an_offset_of_find_is_refused_with_another_kind() {
    let fake = makers();
    let first = fake.scia(&["find", "make", "--limit", "1"]).ok();
    let next = first["result"]["page"]["next"].as_str().unwrap();
    let kind = ["find", "make", "--kind", "function", "--offset", next];
    fake.scia(&kind).refused(5, "list_changed");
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

/// A place without an answer is counted, and is not mistaken for one that the server knows nothing about.
#[test]
fn a_place_without_an_answer_leaves_the_others_theirs() {
    let text = "fn target() {}\n";
    let uses = "fn caller() {\n    target();\n}\n";
    let mut fake = Fake::new(&[
        (LIB, text),
        ("src/slow.rs", uses),
        ("src/busy.rs", uses),
        ("src/unknown.rs", uses),
        ("src/known.rs", uses),
    ]);
    fake.capabilities["definitionProvider"] = json!(true);
    let definition = |file: &str| format!("textDocument/definition {}", fake.uri(file));
    let elsewhere = json!([{"uri": fake.uri("src/other.rs"), "range": range(text, "target")}]);
    let target = symbol(text, "target", FUNCTION, text.trim_end(), json!([]));
    fake.answers(&json!({
        fake.symbols_of(LIB): {"result": [target]},
        REFERENCES: {"result": [{"uri": fake.uri(LIB), "range": range(text, "target")}]},
        definition("src/slow.rs"): {"silent": "until_cancelled"},
        definition("src/busy.rs"): {"error": {"code": -32802, "message": "later"}},
        definition("src/unknown.rs"): {"result": []},
        definition("src/known.rs"): {"result": elsewhere},
    }));

    let refs = fake.scia(&["--timeout", "4s", "refs", "target", "--file", LIB]);

    let refs = refs.ok();
    let warnings = refs["meta"]["warnings"].as_array().unwrap();
    let told = |code: &str| {
        let told = warnings.iter().find(|one| one["code"] == code);
        told.unwrap_or_else(|| panic!("{refs}"))["message"].as_str()
    };
    let unresolved = told("unresolved_uses").unwrap();
    assert!(unresolved.starts_with("1 lines"), "{unresolved}");
    assert!(unresolved.contains("src/unknown.rs:2"), "{unresolved}");
    let cut = told("uses_not_searched").unwrap();
    assert!(cut.starts_with("2 more places"), "{cut}");
}

/// A TypeScript server may read the whole project again to tell a type, and it looks for mistakes in all open files
/// whenever it opens one, while the questions wait.
#[test]
fn a_script_is_opened_and_a_key_is_told_without_types() {
    const SCRIPT: &str = "src/a.ts";
    const HOVER: &str = "textDocument/hover";
    let text = "export class A {\n  title = 1;\n}\n";
    let key = "f({ title: 1 });\n";
    let member = "b.title;\n";
    let files = [
        (SCRIPT, text),
        ("src/key.ts", key),
        ("src/member.ts", member),
    ];
    let mut fake = Fake::new(&files);
    fake.serves("typescript", ".ts");
    fake.capabilities["definitionProvider"] = json!(true);
    fake.capabilities["hoverProvider"] = json!(true);
    fake.capabilities["executeCommandProvider"] =
        json!({"commands": ["typescript.tsserverRequest"]});
    let title = symbol(text, "title", 7, "title = 1;", json!([]));
    let class = symbol(text, "A", 5, text.trim_end(), json!([title]));
    let itself = json!([{"uri": fake.uri("src/key.ts"), "range": range(key, "title")}]);
    let key = format!("textDocument/definition {}", fake.uri("src/key.ts"));
    let any = json!({"contents": {"kind": "markdown", "value": "```typescript\nany\n```"}});
    fake.answers(&json!({
        fake.symbols_of(SCRIPT): {"result": [class]},
        DOCUMENT_SYMBOLS: {"result": []},
        REFERENCES: {"result": []},
        "textDocument/definition": {"result": []},
        key: {"result": itself},
        HOVER: {"result": any},
        "workspace/executeCommand": {"result": null},
    }));

    let refs = fake.scia(&["refs", "A/title", "--file", SCRIPT]).ok();

    let told = refs["meta"]["warnings"].to_string();
    assert!(told.contains("src/member.ts:1  "), "{refs}");
    assert!(!told.contains("src/key.ts"), "{refs}");
    let log = std::fs::read_to_string(fake.path("log")).unwrap();
    let requests = fake.asked();
    let hovers = requests.iter().filter(|(method, _)| method == HOVER);
    let hovers: Vec<_> = hovers.map(|(_, file)| file.as_str()).collect();
    assert_eq!(hovers, ["src/member.ts"], "{requests:?}");
    for shown in ["src/key.ts", "src/member.ts"] {
        assert!(requests.contains(&asked(DOCUMENT_SYMBOLS, shown)));
    }
    let stopped = log.find("\"geterr\"").unwrap();
    assert!(stopped < log.find("textDocument/definition").unwrap());
}

/// The Svelte server waits a second before it answers for one.
#[test]
fn the_symbols_of_components_are_asked_at_once_and_kept_when_the_time_runs_out() {
    const USED: &str = "src/Used.svelte";
    let text = "<script>\nexport function target() {}\n</script>\n";
    let user = "<script>\nfunction user() {\n    target();\n}\n</script>\n";
    let users = ["src/A.svelte", "src/B.svelte", "src/C.svelte"];
    let mut files = vec![(USED, text)];
    files.extend(users.map(|file| (file, user)));
    let mut fake = Fake::new(&files);
    // One of them is never answered, and there is no time to ask about it alone and go on.
    fake.configure("3s");
    fake.serves("svelte", ".svelte");
    fake.capabilities["hoverProvider"] = json!(true);
    let target = "export function target() {}";
    let target = symbol(text, "target", FUNCTION, target, json!([]));
    let function = "function user() {\n    target();\n}";
    let symbols = json!([symbol(user, "user", FUNCTION, function, json!([]))]);
    let uses = users.map(|file| json!({"uri": fake.uri(file), "range": range(user, "target")}));
    fake.answers(&json!({
        fake.symbols_of(USED): {"result": [target]},
        fake.symbols_of(users[0]): {"result": symbols, "after": fake.symbols_of(users[2])},
        fake.symbols_of(users[1]): {"silent": "until_cancelled"},
        fake.symbols_of(users[2]): {"result": symbols},
        REFERENCES: {"result": uses},
    }));

    let refs = ["refs", "target", "--file", USED, "--group-by", "symbol"];
    let answer = fake.scia(&[&refs[..], &["--timeout", "7s"]].concat()).ok();

    let items = answer["result"]["items"].as_array().unwrap().iter();
    let symbols: Vec<_> = items.map(|item| item["symbol"].as_str()).collect();
    assert_eq!(symbols, [Some("user"), None, Some("user")], "{answer}");
}

/// Each symbol has a session of its own.
#[test]
fn the_symbols_of_a_component_are_asked_once_for_all_that_is_asked_until_it_changes() {
    const USED: &str = "src/Used.svelte";
    const LATER: &str = "src/Later.svelte";
    const USER: &str = "src/User.svelte";
    let used = "<script>\nexport function one() {}\nexport function two() {}\n</script>\n";
    let later = "<script>\nexport function three() {}\n</script>\n";
    let user = "<script>\nfunction user() {\n    target();\n}\n</script>\n<!-- a -->\n";
    let mut fake = Fake::new(&[(USED, used), (LATER, later), (USER, user)]);
    fake.serves("svelte", ".svelte");
    fake.capabilities["hoverProvider"] = json!(true);
    let of = |text, name, definition: &str| symbol(text, name, FUNCTION, definition, json!([]));
    let (one, two) = ("export function one() {}", "export function two() {}");
    let three = of(later, "three", "export function three() {}");
    let function = "function user() {\n    target();\n}";
    let uses = json!([{"uri": fake.uri(USER), "range": range(user, "target")}]);
    let found = |file: &str, symbol: &Value| {
        let location = json!({"uri": fake.uri(file), "range": symbol["selectionRange"]});
        json!({"name": symbol["name"], "kind": FUNCTION, "location": location})
    };
    let (one, two) = (of(used, "one", one), of(used, "two", two));
    let written = user.replace("a -->", "b -->");
    let mut answers = json!({
        WORKSPACE_SYMBOLS: {"result": [found(USED, &one), found(USED, &two), found(LATER, &three)]},
        fake.symbols_of(USED): {"result": [one, two]},
        fake.symbols_of(LATER): {"result": [three]},
        fake.symbols_of(USER): {"result": [of(user, "user", function)]},
        REFERENCES: {"result": uses},
    });
    fake.answers(&answers);
    let refs = |names: &str| {
        let answer = fake.scia(&["refs", names, "--group-by", "symbol"]).ok();
        let symbols = answer["result"]["symbols"].as_array().unwrap().iter();
        let items: Vec<_> = symbols.map(|one| one["refs"]["items"][0].clone()).collect();

        let same = asked(DOCUMENT_SYMBOLS, USER);
        let requests = fake.asked();
        let count = requests.iter().filter(|one| **one == same).count();
        (items, count)
    };

    let (items, asked) = refs("one|two|three");
    assert_eq!(asked, 1);
    let symbols: Vec<_> = items.iter().map(|item| &item["symbol"]).collect();
    assert_eq!(symbols, ["user"; 3]);

    // The third is asked about when one of the others is done. What the other finds, before the change or after it, is
    // not told.
    let write = json!({"file": fake.path("workspace").join(USER), "text": written});
    answers[format!("{REFERENCES} {}", fake.uri(LATER))] = json!({"result": uses, "write": write});
    fake.answers(&answers);
    let (items, asked) = refs("one|two|three");
    assert!(asked > 1, "{asked}");
    assert_eq!(items[2]["symbol"], "user", "{items:?}");
    assert_eq!(items[2]["stale"], Value::Null, "{items:?}");
}

/// The Svelte server takes a second to tell them.
#[test]
fn a_question_about_a_place_in_a_component_asks_for_no_symbols_of_it() {
    const DEFINITION: &str = "textDocument/definition";
    const HOVER: &str = "textDocument/hover";
    const USED: &str = "src/Used.svelte";
    const USER: &str = "src/User.svelte";
    let used = "<script>\nexport function target() {}\n</script>\n";
    let user = "<script>\nfunction user() {\n    target();\n}\n</script>\n<!-- a -->\n";
    let mut fake = Fake::new(&[(USED, used), (USER, user)]);
    fake.serves("svelte", ".svelte");
    fake.capabilities["definitionProvider"] = json!(true);
    fake.capabilities["hoverProvider"] = json!(true);
    let function = "export function target() {}";
    let target = symbol(used, "target", FUNCTION, function, json!([]));
    let place = json!([{"uri": fake.uri(USED), "range": target["selectionRange"]}]);
    let mut answers = json!({
        DEFINITION: {"result": place},
        HOVER: {"result": {"contents": "a target"}},
        fake.symbols_of(USED): {"result": [target]},
        fake.symbols_of(USER): {"result": []},
    });
    fake.answers(&answers);
    let at = |command, position| fake.scia(&[command, "--file", USER, "--position", position]);

    assert_eq!(at("hover", "3:5").ok()["result"]["text"], "a target");
    let found = at("definition", "3:5").ok();
    let item = &found["result"]["items"][0];
    assert_eq!(
        (&item["file"], &item["path"]),
        (&json!(USED), &json!("target")),
        "{found}"
    );
    let requests = fake.asked();
    assert!(
        !requests.contains(&asked(DOCUMENT_SYMBOLS, USER)),
        "{requests:?}"
    );
    assert!(
        requests.contains(&asked(DOCUMENT_SYMBOLS, USED)),
        "{requests:?}"
    );

    at("definition", "9:1").refused(2, "invalid_position");
    // Written while the server is asked, as by a formatter: the answer is about what the server was shown.
    let written = user.replace("a -->", "b -->");
    let write = json!({"file": fake.path("workspace").join(USER), "text": written});
    answers[DEFINITION] = json!({"result": place, "write": write});
    fake.answers(&answers);
    at("definition", "3:5").ok();
}

/// They wait for each other only when they ask about the same file.
#[test]
fn a_component_that_is_never_answered_holds_up_no_other_symbol() {
    const SLOW: &str = "src/Slow.vue";
    const QUICK: &str = "src/Quick.svelte";
    const LATE: &str = "src/Late.svelte";
    let users = ["src/A.vue", "src/B.vue", "src/User.svelte"];
    let slow = "<script>\nexport function slow() {}\n</script>\n";
    let quick = "<script>\nexport function quick() {}\n</script>\n";
    let late = "<script>\nexport function late() {}\n</script>\n";
    let user = "<script>\nfunction user() {\n    target();\n}\n</script>\n";
    let mut files = vec![(SLOW, slow), (QUICK, quick), (LATE, late)];
    files.extend(users.map(|file| (file, user)));
    let mut fake = Fake::new(&files);
    fake.serves("svelte", ".svelte");
    let config = fake.path("config/lspctl/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let server = text.split("[servers.fake]").nth(1).unwrap();
    let server = server.split("[session]").next().unwrap();
    let route = "routes = [{ server = \"vue\", language_id = \"vue\", extensions = [\".vue\"] }, ";
    let text = text.replace("routes = [", route);
    std::fs::write(config, format!("{text}[servers.vue]{server}")).unwrap();
    fake.capabilities["hoverProvider"] = json!(true);
    let of = |text, name, definition: &str| symbol(text, name, FUNCTION, definition, json!([]));
    let slow = of(slow, "slow", "export function slow() {}");
    let quick = of(quick, "quick", "export function quick() {}");
    let late = of(late, "late", "export function late() {}");
    let function = "function user() {\n    target();\n}";
    let found = |file: &str, symbol: &Value| {
        let location = json!({"uri": fake.uri(file), "range": symbol["selectionRange"]});
        json!({"name": symbol["name"], "kind": FUNCTION, "location": location})
    };
    let names = [found(SLOW, &slow), found(QUICK, &quick), found(LATE, &late)];
    let uses = |files: &[&str]| -> Value {
        let one = |file: &&str| json!({"uri": fake.uri(file), "range": range(user, "target")});
        files.iter().map(one).collect()
    };
    fake.answers(&json!({
        WORKSPACE_SYMBOLS: {"result": names},
        fake.symbols_of(SLOW): {"result": [slow]},
        fake.symbols_of(QUICK): {"result": [quick]},
        fake.symbols_of(LATE): {"result": [late]},
        fake.symbols_of(users[0]): {"silent": "until_cancelled"},
        fake.symbols_of(users[1]): {"result": [of(user, "user", function)]},
        fake.symbols_of(users[2]): {"result": [of(user, "user", function)]},
        format!("{REFERENCES} {}", fake.uri(SLOW)): {"result": uses(&users[..2])},
        format!("{REFERENCES} {}", fake.uri(QUICK)): {"result": uses(&users[2..]), "logged": users[0]},
        // It gets this one in the last moment, from the question that waits for the first too.
        format!("{REFERENCES} {}", fake.uri(LATE)): {"result": uses(&users[1..2])},
    }));

    let refs = [
        "refs",
        "slow|quick|late",
        "--group-by",
        "symbol",
        "--timeout",
        "8s",
    ];
    let answer = fake.scia(&refs).ok();

    // `drop` stops the only one there is.
    let stop = [
        "backend",
        "session",
        "stop",
        "--workspace",
        ".",
        "--server",
        "vue",
    ];
    assert!(fake.scia(&stop).output.status.success());
    for other in &answer["result"]["symbols"].as_array().unwrap()[1..] {
        assert_eq!(other["status"], "ok", "{answer}");
        assert_eq!(other["refs"]["items"][0]["symbol"], "user", "{answer}");
    }
}

/// Only a server that is still loading would have more to say, and that of components waits a second each time.
#[test]
fn a_component_without_symbols_is_asked_about_once() {
    const EMPTY: &str = "src/Empty.svelte";
    let fake = Fake::new(&[(EMPTY, "text\n")]);
    fake.serves("svelte", ".svelte");
    fake.answers(&json!({DOCUMENT_SYMBOLS: {"result": []}}));

    let outline = fake.scia(&["outline", EMPTY]).ok();

    assert_eq!(outline["result"]["items"], json!([]));
    assert_eq!(fake.asked(), [asked(DOCUMENT_SYMBOLS, EMPTY)]);
}

/// In a large project there are hundreds of them, and most are in the examples of the documentation.
#[test]
fn unresolved_lines_of_code_come_first_and_can_all_be_had() {
    let text = "fn target() {}\n";
    let examples = format!(
        "/// ```\n{}/// ```\nfn example() {{}}\n",
        "/// target();\n".repeat(3)
    );
    let calls = format!("fn caller() {{\n{}}}\n", "    target();\n".repeat(21));
    let mut fake = Fake::new(&[
        (LIB, text),
        ("src/a.rs", &examples),
        ("src/z/calls.rs", &calls),
    ]);
    fake.capabilities["definitionProvider"] = json!(true);
    let target = symbol(text, "target", FUNCTION, text.trim_end(), json!([]));
    fake.answers(&json!({
        fake.symbols_of(LIB): {"result": [target]},
        REFERENCES: {"result": [{"uri": fake.uri(LIB), "range": range(text, "target")}]},
        "textDocument/definition": {"result": []},
    }));
    let told = |more: &[&str]| -> Vec<String> {
        let refs = [&["refs", "target", "--file", LIB], more].concat();
        let refs = fake.scia(&refs).ok();
        let mut warnings = refs["meta"]["warnings"].as_array().unwrap().iter();
        let told = warnings.find(|one| one["code"] == "unresolved_uses");
        let told = told.unwrap_or_else(|| panic!("{refs}"))["message"].as_str();
        told.unwrap().lines().map(str::to_owned).collect()
    };
    let code = (2..23).map(|line| format!("src/z/calls.rs:{line}  target();"));
    let documentation = (2..5).map(|line| format!("src/a.rs:{line}  /// target();"));
    let every: Vec<String> = code.chain(documentation).collect();

    let first = told(&[]);
    assert!(first[0].starts_with("24 lines hold"), "{first:?}");
    assert_eq!(first[1..21], every[..20]);
    let more = "and 4 more, 3 of them in doc comments: `refs --all` lists them all, `refs --in PATH` those of one file or directory";
    assert_eq!(first[21..], [more]);

    assert_eq!(told(&["--all"])[1..], every);

    let below = told(&["--in", "src/a.rs"]);
    assert!(below[0].starts_with("3 lines hold"), "{below:?}");
    assert_eq!(below[1..4], every[21..]);
    let outside = "and 21 outside of the path: `refs` without `--in` shows them";
    assert_eq!(below[4..], [outside]);

    let nothing_there = told(&["--in", LIB, "--count"]);
    assert!(nothing_there[0].starts_with("24 lines outside of the path hold `target`"));
}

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
fn the_warnings_of_several_symbols_leave_room_for_an_answer() {
    let text = "fn target() {}\nfn other() {}\n";
    let calls = "    target(); other();\n".repeat(30);
    let calls = format!("fn caller() {{\n{calls}}}\n");
    let more = format!("fn second() {{\n{}}}\n", "    target();\n".repeat(7));
    let files = [
        (LIB, text),
        ("src/calls.rs", &*calls),
        ("src/more.rs", &*more),
    ];
    let mut fake = Fake::new(&files);
    fake.capabilities["definitionProvider"] = json!(true);
    let defined = |name: &str| {
        let line = format!("fn {name}() {{}}");
        symbol(text, name, FUNCTION, &line, json!([]))
    };
    fake.answers(&json!({
        fake.symbols_of(LIB): {"result": [defined("target"), defined("other")]},
        REFERENCES: {"result": []},
        "textDocument/definition": {"result": []},
    }));
    let warned = |more: &[&str]| -> Vec<usize> {
        let refs = [&["refs", "target|other", "--file", LIB], more].concat();
        let answer = fake.scia(&refs).ok();
        let groups = answer["result"]["symbols"].as_array().unwrap().iter();
        let lines = groups.map(|group| {
            let mut warnings = group["meta"]["warnings"].as_array().unwrap().iter();
            let told = warnings.find(|one| one["code"] == "unresolved_uses");
            let told = told.unwrap_or_else(|| panic!("{group}"));
            told["message"].as_str().unwrap().lines().count()
        });
        lines.collect()
    };
    // The head, an even part of 20 lines, and how many more there are.
    assert_eq!(warned(&[]), [12, 12]);
    assert_eq!(warned(&["--all"]), [38, 31]);
    assert_eq!(warned(&["--max-output-bytes", "1800"]), [7, 7]);

    // With `--all` as many as fit, before a use is left out; of one symbol, too.
    let alone = ["--file", LIB, "--all", "--max-output-bytes", "1700"];
    let alone = fake.scia(&[&["refs", "target"][..], &alone].concat());
    assert!(alone.stdout().len() <= 1700);
    let alone = alone.ok();
    let mut warnings = alone["meta"]["warnings"].as_array().unwrap().iter();
    let lines = warnings.find(|one| one["code"] == "unresolved_uses");
    let message = lines.unwrap()["message"].as_str().unwrap();
    let shown = message.lines().count() - 2;
    assert!((20..37).contains(&shown), "{message}");
    let left = format!("\nand {} more that do not fit here: ", 37 - shown);
    assert!(message.contains(&left), "{message}");

    // Those left out before are counted with the others, and those outside of the path are told apart from them.
    let within = |bytes: &str| {
        let refs = [
            "refs",
            "target|other",
            "--file",
            LIB,
            "--in",
            "src/calls.rs",
        ];
        let answer = fake.scia(&[&refs[..], &["--max-output-bytes", bytes]].concat());
        let answer = answer.ok();
        let warnings = &answer["result"]["symbols"][0]["meta"]["warnings"];
        let mut warnings = warnings.as_array().unwrap().iter();
        let told = warnings.find(|one| one["code"] == "unresolved_uses");
        told.unwrap()["message"].as_str().unwrap().to_owned()
    };
    let cut = within("1900");
    let lines: Vec<&str> = cut.lines().collect();
    let [_, places @ .., rest, outside] = &lines[..] else {
        panic!("{cut}");
    };
    assert!((1..10).contains(&places.len()), "{cut}");
    let left = format!("and {} more that do not fit here: ", 30 - places.len());
    assert!(rest.starts_with(&left), "{cut}");
    assert!(outside.starts_with("and 7 outside of the path: "), "{cut}");
    let none = within("1500");
    let [first, outside] = none.lines().collect::<Vec<_>>()[..] else {
        panic!("{none}");
    };
    assert!(first.contains("they do not fit here"), "{none}");
    assert!(outside.starts_with("and 7 outside of the path: "), "{none}");
}

#[test]
fn the_sources_of_several_symbols_are_cut_last_and_in_equal_parts() {
    let body = "    target(1);\n".repeat(40);
    let long = format!("fn target() {{\n{body}}}");
    let text = format!("{long}\nfn other() {{\n    1;\n}}\n");
    let fake = Fake::new(&[(LIB, &text)]);
    let whole = |name: &str, source: &str| {
        let mut symbol = symbol(&text, name, FUNCTION, source, json!([]));
        let lines = source.lines().count();
        let start = symbol["range"]["start"]["line"].as_u64().unwrap();
        symbol["range"]["end"] = json!({"line": start + lines as u64 - 1, "character": 1});
        symbol
    };
    let uses: Vec<Value> = (1..=40)
        .map(|line| {
            let range = json!({"start": {"line": line, "character": 4}, "end": {"line": line, "character": 10}});
            json!({"uri": fake.uri(LIB), "range": range})
        })
        .collect();
    fake.answers(&json!({
        REFERENCES: {"result": uses},
        fake.symbols_of(LIB): {"result": [
            whole("target", &long),
            whole("other", "fn other() {\n    1;\n}"),
        ]},
    }));
    let ask = |bytes: &str| {
        let asked = ["inspect", "target|other|gone", "--file", LIB, "--source"];
        let limits = ["--refs", "100", "--max-output-bytes", bytes];
        let answer = fake.scia(&[&asked[..], &limits].concat());
        assert!(answer.stdout().len() <= bytes.parse().unwrap());
        let answer = answer.ok();
        let groups = answer["result"]["symbols"].as_array().unwrap().clone();
        assert_eq!(groups[2]["error"]["code"], "symbol_not_found");
        let sizes = |group: &Value| {
            let source = group["source"]["source"].as_str().unwrap();
            let uses = group["refs"]["items"].as_array().unwrap();
            (source.lines().count(), uses.len())
        };
        ([sizes(&groups[0]), sizes(&groups[1])], groups)
    };
    assert_eq!(ask("100000").0, [(42, 40), (3, 40)]);
    let (sizes, groups) = ask("6000");
    let [(42, first), (3, second)] = sizes else {
        panic!("{sizes:?}");
    };
    assert!((1..40).contains(&first) && first - second <= 1, "{sizes:?}");
    assert_eq!(groups[0]["refs"]["reason"], "output_budget");
    let (sizes, groups) = ask("2200");
    let [(lines, 0), (3, 0)] = sizes else {
        panic!("{sizes:?}");
    };
    assert!((3..42).contains(&lines), "{sizes:?}");
    let next = groups[0]["source"]["page"]["next"].as_str().unwrap();
    let rest = fake.scia(&["read", "target", "--file", LIB, "--offset", next]);
    let rest = rest.ok()["result"]["source"].take();
    assert_eq!(rest.as_str().unwrap().lines().count(), 42 - lines);

    let asked = [
        "inspect",
        "target|other",
        "--file",
        LIB,
        "--source",
        "--refs",
        "100",
    ];
    let limits = ["--format", "compact", "--max-output-bytes", "1024"];
    let shown = fake.scia(&[&asked[..], &limits].concat());
    let shown = shown.stdout();
    assert!(shown.len() <= 1024);
    let of_target =
        scia::output::of_each_symbol(shown, &["target".to_owned(), "other".to_owned()])[0];
    for told in [
        "! NOT COMPLETE: uses were left out; for all of them call `refs` with the same symbol\n",
        "for the next ones call `read` with the same symbol and offset ",
        "\nfn target() {\n",
    ] {
        assert!(of_target.contains(told), "{shown}");
    }
}

#[test]
fn a_long_line_and_many_candidates_cost_the_other_symbols_nothing() {
    let long = format!("const LONG: &str = \"{}\";", "x".repeat(5000));
    let same = "mod a { fn same() {} }\n".repeat(10);
    let text = format!("{long}\nfn other() {{}}\n{same}");
    let fake = Fake::new(&[(LIB, &text)]);
    let line = |number: usize| {
        let at = |character: usize| json!({"line": number, "character": character});
        json!({
            "name": "same", "kind": FUNCTION,
            "range": {"start": at(8), "end": at(20)},
            "selectionRange": {"start": at(11), "end": at(15)},
        })
    };
    let mut symbols = vec![
        symbol(&text, "LONG", 14, &long, json!([])),
        symbol(&text, "other", FUNCTION, "fn other() {}", json!([])),
    ];
    symbols.extend((2..12).map(line));
    fake.answers(&json!({fake.symbols_of(LIB): {"result": symbols}}));
    let ask = |bytes: &str| {
        let asked = ["inspect", "LONG|other|same", "--file", LIB, "--source"];
        let answer = fake.scia(&[&asked[..], &["--max-output-bytes", bytes]].concat());
        assert!(answer.stdout().len() <= bytes.parse().unwrap());
        answer.ok()["result"]["symbols"].take()
    };
    let candidates = |groups: &Value| groups[2]["error"]["candidates"].as_array().unwrap().len();
    let cut = ask("5000");
    assert_eq!(cut[0]["source"]["source"], "");
    assert_eq!(cut[0]["source"]["reason"], "output_budget");
    assert_eq!(cut[1]["source"]["source"], "fn other() {}");
    assert_eq!(candidates(&cut), 10);
    let least = ask("1900");
    assert!((1..10).contains(&candidates(&least)), "{least}");
    assert_eq!(least[2]["error"]["candidatesTruncated"], true);
}

#[test]
fn a_type_leads_to_its_file_among_many_that_define_the_name() {
    let files: Vec<(String, String)> = (0..30)
        .map(|number| {
            let text = format!("struct T{number};\nimpl T{number} {{\n    fn new() {{}}\n}}\n");
            (format!("src/t{number}.rs"), text)
        })
        .collect();
    let given: Vec<(&str, &str)> = files
        .iter()
        .map(|(file, text)| (&**file, &**text))
        .collect();
    let fake = Fake::new(&given);
    let (mut answers, mut hints) = (json!({}), Vec::new());
    for (number, (file, text)) in files.iter().enumerate() {
        let new = symbol(text, "new", FUNCTION, "fn new() {}", json!([]));
        let name = format!("impl T{number}");
        hints.push(json!({
            "name": "new",
            "kind": FUNCTION,
            "location": {"uri": fake.uri(file), "range": new["selectionRange"]},
        }));
        let whole = text[text.find("impl").unwrap()..].trim_end();
        let block = symbol(
            text,
            &name,
            OBJECT,
            whole.lines().next().unwrap(),
            json!([new]),
        );
        answers[fake.symbols_of(file)] = json!({"result": [block]});
    }
    answers[WORKSPACE_SYMBOLS] = json!({"result": hints});
    fake.answers(&answers);
    // The last of the files by name.
    let read = fake.scia(&["read", "T9/new"]).ok();
    assert_eq!(read["result"]["file"], "src/t9.rs");
    let any = fake.scia(&["read", "new"]);
    any.refused(3, "ambiguous_symbol");
}

#[test]
fn several_symbols_share_the_output_and_each_tells_how_to_go_on() {
    let text = "fn target() {}\nfn other() {}\n";
    let uses = "target(); other();\n".repeat(150);
    let fake = Fake::new(&[(LIB, text), (USES, &uses)]);
    let defined = |name: &str| {
        let line = format!("fn {name}() {{}}");
        symbol(text, name, FUNCTION, &line, json!([]))
    };
    let references: Vec<Value> = (0..150)
        .map(|line| {
            let range = json!({"start": {"line": line, "character": 0}, "end": {"line": line, "character": 6}});
            json!({"uri": fake.uri(USES), "range": range})
        })
        .collect();
    fake.answers(&json!({
        REFERENCES: {"result": references},
        fake.symbols_of(LIB): {"result": [defined("target"), defined("other")]},
        fake.symbols_of(USES): {"result": []},
    }));
    let ask =
        |symbol: &str, more: &[&str]| fake.scia(&[&["refs", symbol, "--file", LIB], more].concat());
    let sizes = |answer: &Value| -> Vec<usize> {
        let groups = answer["result"]["symbols"].as_array().unwrap().iter();
        let items = groups.map(|group| group["refs"]["items"].as_array().unwrap().len());
        items.collect()
    };
    assert_eq!(sizes(&ask("target|other", &[]).ok()), [150, 150]);

    let cut = ask("target|other", &["--max-output-bytes", "6000"]);
    assert!(cut.stdout().len() <= 6000);
    let cut = cut.ok();
    assert_eq!(cut["meta"]["truncationReason"], "max_output_bytes");
    let [first, second] = sizes(&cut)[..] else {
        panic!("{cut}");
    };
    assert!(first > 5 && first - second <= 1, "{first} {second}");
    let groups = &cut["result"]["symbols"];
    assert_eq!(
        (&groups[1]["status"], &groups[1]["refs"]["total"]),
        (&json!("partial"), &json!(150))
    );
    let next = groups[1]["refs"]["page"]["next"].as_str().unwrap();
    let rest = ask("other", &["--offset", next, "--all"]).ok();
    let rest = rest["result"]["items"].as_array().unwrap().len();
    assert_eq!(rest, 150 - second);

    let shown = ask(
        "target|other",
        &["--format", "compact", "--max-output-bytes", "3000"],
    );
    let shown = shown.stdout();
    assert!(shown.len() <= 3000);
    let told = scia::output::of_each_symbol(shown, &["target".to_owned(), "other".to_owned()]);
    assert_eq!(told.concat(), shown);
    for (told, name) in told.iter().zip(["symbol target\n", "symbol other\n"]) {
        assert!(told.contains(name), "{told}");
        let next = "; for the next ones call `refs` with this symbol alone and offset ";
        assert!(told.contains(next), "{told}");
        assert!(told.contains("\n150 references"), "{told}");
    }
    // With no room for a use there is still the number of them.
    let least = ask(
        "target|other",
        &["--format", "compact", "--max-output-bytes", "1024"],
    );
    assert!(
        least.stdout().contains("150 references"),
        "{}",
        least.stdout()
    );
    assert!(least.stdout().len() <= 1024);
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
    let fake = used(151);
    assert_eq!(cut(&fake, "100"), (100, json!(151), json!("limit")));
    // One more than the backend gives at once.
    let fake = used(1001);
    assert_eq!(
        cut(&fake, "1000"),
        (1000, Value::Null, json!("server_limit"))
    );
    let last = [
        "refs", "target", "--file", LIB, "--offset", "900", "--format", "compact",
    ];
    let last = fake.scia(&last);
    let told = "! NOT COMPLETE: uses 901-1000, and no more can be listed (server_limit); ";
    assert!(last.stdout().starts_with(told), "{}", last.stdout());
    // Whoever asks for more than that gets as much.
    assert_eq!(cut(&fake, "100000"), cut(&fake, "1000"));
    assert_eq!(cut(&fake, "10"), (10, Value::Null, json!("limit")));
    fake.scia(&["refs", "target", "--limit", "0"])
        .refused(2, "invalid_arguments");
    let count = fake.scia(&["refs", "target", "--file", LIB, "--count"]);
    let count = count.ok();
    assert_eq!(count["result"]["total"], Value::Null);
    assert_eq!(count["result"]["files"][0]["count"], 1000);
    assert_eq!(count["meta"]["truncationReason"], "server_limit");
    for lacking in [&["refs", "--count"][..], &["inspect", "--count"]] {
        let shown =
            fake.scia(&[lacking, &["target", "--file", LIB, "--format", "compact"]].concat());
        assert!(
            shown.stdout().starts_with("! NOT COMPLETE: "),
            "{}",
            shown.stdout()
        );
    }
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
        let answer = fake.scia(&[&INSPECT[..], &["--timeout", "8s"]].concat());
        let answer = answer.ok();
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
        // Only a question that is late is asked again.
        let is_late = answers[REFERENCES]["silent"] == "until_cancelled";
        assert_eq!(count(REFERENCES) > 1, is_late, "{requests:?}");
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

/// The first question about a common name in a large project takes a server longer than the backend waits.
#[test]
fn uses_that_are_not_ready_are_asked_for_again() {
    let fake = Fake::new(&[(LIB, ITSELF)]);
    fake.configure("1s");
    let mut answers = inspectable(&fake);
    late_once(&fake, &answers, REFERENCES);
    let answer = fake.scia(&["refs", "itself"]).ok();
    assert_eq!(answer["result"]["total"], 1, "{answer}");

    answers[REFERENCES] = json!({"silent": "until_cancelled"});
    fake.answers(&answers);
    let refused = fake.scia(&["refs", "itself", "--timeout", "3s"]);
    let refused = refused.refused(4, "timeout");
    assert_eq!(refused["retry"], "safe");
    assert!(refused["message"].as_str().unwrap().contains("--timeout"));

    let (fake, answers) = hierarchy(&["target", "alpha"], &[("alpha", "target")]);
    fake.configure("1s");
    late_once(&fake, &answers, &format!("{INCOMING} target"));
    let calls = fake.scia(&["calls", "target", "--file", LIB]).ok();
    assert_eq!(levels(&calls), ["1 alpha"]);
}

/// Has the server leave the first question of this kind without an answer, and answer all that come after it.
fn late_once(fake: &Fake, answers: &Value, question: &str) {
    let then = json!({"capabilities": fake.capabilities, "answers": answers}).to_string();
    let write = json!({"file": fake.path("script.json"), "text": then});
    let mut first = answers.clone();
    first[question] = json!({"silent": "until_cancelled", "write": write});
    fake.answers(&first);
}

/// Another try would last until the command is ended from outside, and with it the parts that are there.
#[test]
fn a_slow_question_is_not_repeated_without_the_time_for_it() {
    let fake = Fake::new(&[(LIB, ITSELF)]);
    fake.configure("6s");
    let mut answers = inspectable(&fake);
    answers[REFERENCES] = json!({"silent": "until_cancelled"});
    fake.answers(&answers);
    let inspect = fake.scia(&[&INSPECT[..], &["--timeout", "9s"]].concat());
    let of_references = fake.asked().into_iter();
    let of_references = of_references.filter(|(method, _)| method == REFERENCES);
    assert_eq!(of_references.count(), 1);
    let statuses = statuses(&inspect.ok());
    let ok = || ("ok".to_owned(), String::new());
    let late = ("unavailable".to_owned(), "timeout".to_owned());
    assert_eq!(statuses, [ok(), late, ok()]);

    // The command is ended before the backend gives the question up.
    let refused = fake.scia(&["refs", "itself", "--timeout", "1s"]);
    let refused = refused.refused(4, "timeout");
    assert_eq!(refused["retry"], "safe");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("same call again"), "{message}");
}

/// The answer to `apply --diagnostics` of a new text for `ITSELF`, which is written whatever the diagnostics do.
/// The server gives `before` until it is asked for them, and `after` from then on.
#[track_caller]
fn applied_with(fake: &Fake, before: &Value, after: &Value, options: &[&str]) -> Ran {
    std::fs::write(fake.path("workspace").join(LIB), ITSELF).unwrap();
    let mut answers = inspectable(fake);
    answers[DIAGNOSTICS] = after.clone();
    let then = json!({"capabilities": fake.capabilities, "answers": answers}).to_string();
    answers[DIAGNOSTICS] = before.clone();
    answers[DIAGNOSTICS]["write"] = json!({"file": fake.path("script.json"), "text": then});
    fake.answers(&answers);
    let digest = digest(ITSELF);
    let replace = [
        "replace",
        "itself",
        "--file",
        LIB,
        "--expected-digest",
        &digest,
        "--stdin",
    ];
    let new = "fn itself() {\n    itself(); // new\n}";
    let preview = fake.scia_with(&replace, new).ok();
    let id = preview["result"]["previewId"].as_str().unwrap();
    let ran = fake.scia(&[&["apply", id, "--diagnostics"], options].concat());
    assert_eq!(fake.text(LIB), format!("{new}\n"));
    ran
}

/// On the first line, which the edit of `applied_with` leaves alone.
fn reported(messages: &[&str]) -> Value {
    let place = json!({"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}});
    let item = |message| json!({"range": place, "severity": 1, "message": message});
    let items: Vec<Value> = messages.iter().map(item).collect();
    json!({"result": {"kind": "full", "items": items}})
}

#[test]
fn an_apply_is_told_whatever_becomes_of_the_diagnostics() {
    let mut fake = Fake::new(&[(LIB, ITSELF)]);
    fake.configure("2s");
    let error = json!({"error": {"code": -32603, "message": "broken"}});
    let late = json!({"silent": "until_cancelled"});
    let never = json!({"silent": "forever"});
    let good = reported(&["kept", "cured"]);
    let messages = |items: &Value| -> Vec<String> {
        let message = |item: &Value| item["message"].as_str().unwrap().to_owned();
        items.as_array().unwrap().iter().map(message).collect()
    };
    let answer = applied_with(&fake, &good, &reported(&["kept", "caused"]), &[]).ok();
    let delta = &answer["result"]["diagnostics"];
    assert_eq!(delta["status"], "ok", "{answer}");
    assert_eq!(messages(&delta["new"]), ["caused"]);
    assert_eq!(messages(&delta["gone"]), ["cured"]);
    assert_eq!(answer["meta"]["completeness"], "complete");

    let unknown = |fake: &Fake, before: &Value, after: &Value, reason: &str| {
        let answer = applied_with(fake, before, after, &[]).ok();
        assert_eq!(answer["result"]["outcome"], "applied");
        assert_eq!(answer["meta"]["completeness"], "partial");
        let expected = json!({
            "status": "unavailable",
            "reason": reason,
            "new": [],
            "gone": [],
            "unchecked": [{"file": LIB, "reason": reason}],
            "users": [],
            "moreUsers": 0,
        });
        assert_eq!(answer["result"]["diagnostics"], expected);
    };
    unknown(&fake, &error, &good, "backend_error");
    unknown(&fake, &late, &good, "timeout");
    unknown(&fake, &good, &error, "backend_error");
    unknown(&fake, &good, &late, "timeout");
    unknown(&fake, &good, &never, "backend_error");

    // None were published, which is not the same as none.
    fake.stop();
    fake.capabilities["diagnosticProvider"] = Value::Null;
    unknown(&fake, &good, &good, "diagnostics_unknown");
}

#[test]
fn an_apply_asks_about_so_many_files_and_only_while_there_is_time() {
    let text = "fn alpha() {}\n";
    let files: Vec<String> = (10..31).map(|at| format!("src/f{at}.rs")).collect();
    let sources: Vec<(&str, &str)> = files.iter().map(|file| (file.as_str(), text)).collect();
    let mut fake = Fake::new(&sources);
    fake.capabilities["renameProvider"] = json!(true);
    fake.configure("2s");
    let name = range(text, "alpha");
    let uses = |new: bool| -> Vec<Value> {
        let place = |file: &String| {
            let mut place = json!({"uri": fake.uri(file), "range": name});
            if new {
                place = json!({"range": name, "newText": "omega"});
            }
            place
        };
        files.iter().map(place).collect()
    };
    let edits: serde_json::Map<String, Value> = files
        .iter()
        .zip(uses(true))
        .map(|(file, edit)| (fake.uri(file), json!([edit])))
        .collect();
    let mut answers = json!({
        DOCUMENT_SYMBOLS: {"result": [symbol(text, "alpha", FUNCTION, text.trim_end(), json!([]))]},
        REFERENCES: {"result": uses(false)},
        "textDocument/rename": {"result": {"changes": edits}},
        DIAGNOSTICS: reported(&[]),
    });
    let first = files[0].as_str();
    let renamed = |answers: &Value, options: &[&str]| {
        fake.answers(answers);
        let preview = fake
            .scia(&["rename", "alpha", "omega", "--file", first])
            .ok();
        let id = preview["result"]["previewId"].as_str().unwrap().to_owned();
        let all = [&["apply", &id, "--diagnostics"], options].concat();
        fake.asked();
        let answer = fake.scia(&all).ok();
        assert_eq!(fake.text(first), "fn omega() {}\n");
        for file in &files {
            std::fs::write(fake.path("workspace").join(file), text).unwrap();
        }
        answer["result"]["diagnostics"].clone()
    };
    let delta = renamed(&answers, &[]);
    assert_eq!(
        (&delta["status"], &delta["reason"], &delta["unchecked"]),
        (
            &json!("partial"),
            &json!("file_limit"),
            &json!([{"file": files[20], "reason": "file_limit"}])
        )
    );

    // Each question would take the two seconds the backend gives it.
    answers[DIAGNOSTICS] = json!({"silent": "until_cancelled"});
    let delta = renamed(&answers, &["--timeout", "2s"]);
    assert_eq!(delta["status"], "unavailable");
    let asked = fake.asked();
    let asked = asked.iter().filter(|(method, _)| method == DIAGNOSTICS);
    assert_eq!(asked.count(), 1);
}

#[test]
fn an_apply_gives_up_diagnostics_for_its_limit_but_not_its_receipt() {
    let fake = Fake::new(&[(LIB, ITSELF)]);
    let long = |name: &str| -> Vec<String> {
        (0..40)
            .map(|at| format!("{name} {at} {}", "x".repeat(60)))
            .collect()
    };
    let (cured, caused) = (long("cured"), long("caused"));
    let [before, after] = [&cured, &caused].map(|messages| {
        let messages: Vec<&str> = messages.iter().map(String::as_str).collect();
        reported(&messages)
    });
    let ran = applied_with(&fake, &before, &after, &["--max-output-bytes", "4096"]);
    assert!(ran.stdout().len() <= 4096);
    let answer = ran.ok();
    let delta = &answer["result"]["diagnostics"];
    assert_eq!(delta["gone"], json!([]));
    assert!((1..40).contains(&delta["new"].as_array().unwrap().len()));
    assert_eq!(
        (&delta["status"], &delta["reason"]),
        (&json!("partial"), &json!("output_budget"))
    );
    assert!(answer["result"]["receiptId"].is_string());

    let compact = ["--format", "compact"];
    let ran = applied_with(
        &fake,
        &reported(&["cured"]),
        &reported(&["caused"]),
        &compact,
    );
    let lines =
        "diagnostics: ok\nnew  src/lib.rs:1:4  error  caused\ngone  src/lib.rs:1:4  error  cured\n";
    assert!(ran.stdout().contains(lines), "{}", ran.stdout());
    let ran = applied_with(&fake, &reported(&[]), &reported(&[]), &compact);
    let lines = "diagnostics: ok\nno new diagnostics in the changed files\n";
    assert!(ran.stdout().contains(lines), "{}", ran.stdout());
}

const ACTIONS: &str = "textDocument/codeAction";
const RESOLVE: &str = "codeAction/resolve";

#[test]
fn an_action_is_done_only_when_all_it_does_is_shown() {
    let other = "src/other.rs";
    let mut fake = Fake::new(&[(LIB, ITSELF), (other, "fn other() {}\n")]);
    fake.capabilities["codeActionProvider"] = json!({"resolveProvider": true});
    let edit = |file: &str| {
        let start = json!({"line": 0, "character": 0});
        let edit = json!({"range": {"start": start, "end": start}, "newText": "// new\n"});
        json!({"documentChanges": [{"textDocument": {"uri": fake.uri(file), "version": null}, "edits": [edit]}]})
    };
    let mut both = edit(LIB);
    both["documentChanges"]
        .as_array_mut()
        .unwrap()
        .extend(edit(other)["documentChanges"].as_array().unwrap().clone());
    let mut creates = edit(LIB);
    creates["documentChanges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind": "create", "uri": fake.uri("src/new.rs")}));
    let mut asks = edit(LIB);
    asks["changeAnnotations"] = json!({"1": {"label": "sure?", "needsConfirmation": true}});
    let mut never_asks = asks.clone();
    asks["documentChanges"][0]["edits"][0]["annotationId"] = json!("1");
    never_asks["documentChanges"][0]["edits"][0]["newText"] = json!("// other\n");
    let command = json!({"title": "c", "command": "server.does"});
    let offers = json!([
        {"title": "ready", "kind": "quickfix", "isPreferred": true, "edit": edit(LIB)},
        {"title": "later", "kind": "refactor.inline", "data": 1},
        {"title": "twice", "kind": "refactor"},
        {"title": "twice", "kind": "refactor.extract"},
        {"title": "off", "disabled": {"reason": "not here"}},
        {"title": "two\nlines \n", "edit": asks},
        {"title": "sure", "edit": never_asks},
        {"title": "both", "edit": both},
        {"title": "creates", "edit": creates},
        {"title": "more", "edit": edit(LIB), "command": command},
        command,
    ]);
    let mut answers = inspectable(&fake);
    answers[ACTIONS] = json!({"result": offers});
    answers[RESOLVE] = json!({"result": {"title": "later", "edit": edit(LIB)}});
    fake.answers(&answers);

    let place = ["--file", LIB, "--text", "itself();"];
    let listed = fake.scia(&[&["actions"], &place[..]].concat()).ok();
    assert_eq!(
        listed["result"]["items"],
        json!([
            {"title": "ready", "kind": "quickfix", "preferred": true},
            {"title": "later", "kind": "refactor.inline"},
            {"title": "twice", "kind": "refactor"},
            {"title": "twice", "kind": "refactor.extract"},
            {"title": "off", "unavailable": "not here"},
            {"title": "two\nlines \n"},
            {"title": "sure"},
            {"title": "both"},
            {"title": "creates"},
            {"title": "more"},
            {"title": "c", "unavailable": "it runs a command of the server's own"},
        ])
    );
    // The server is told what it found wrong there, and gets its own range back.
    let log = std::fs::read_to_string(fake.path("log")).unwrap();
    let asked = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|request| request["method"] == ACTIONS)
        .unwrap();
    assert_eq!(asked["params"]["range"], range(ITSELF, "itself();"));
    let diagnostics = &asked["params"]["context"]["diagnostics"];
    assert_eq!(diagnostics[0]["message"], "endless");

    // A server need not look at the kind.
    let kind = ["--kind", "refactor.extract"];
    let narrowed = fake.scia(&[&["actions"], &place[..], &kind].concat()).ok();
    assert_eq!(narrowed["result"]["items"].as_array().unwrap().len(), 1);

    let act = |title: &str| fake.scia(&[&["act", title], &place[..]].concat());
    let error = act("both").refused(5, "action_refused");
    assert_eq!(
        error["data"]["files"],
        json!([fake.path("workspace").join(other)])
    );
    act("off").refused(5, "action_refused");
    act("c").refused(5, "action_refused");
    act("twice").refused(3, "ambiguous_action");
    act("creates").refused(5, "mutation_refused");
    assert!(!fake.has_previews());

    let previewed = act("more").ok();
    assert_eq!(previewed["meta"]["warnings"][0]["code"], "command_not_run");
    let asking = act("two lines").ok();
    assert_eq!(asking["meta"]["warnings"][0]["code"], "needs_confirmation");
    // The annotation is there, but no edit refers to it.
    assert_eq!(act("sure").ok()["meta"]["warnings"], json!([]));
    for title in ["ready", "later"] {
        let preview = act(title).ok();
        assert_eq!(
            preview["result"]["files"],
            json!([{"file": LIB, "edits": 1}]),
            "{title}"
        );
    }

    // The server answers about other bytes than those the place was found in.
    let file = fake.path("workspace").join(LIB);
    answers[RESOLVE]["write"] = json!({"file": file, "text": format!("\n{ITSELF}")});
    fake.answers(&answers);
    act("later").refused(5, "source_changed");
    std::fs::write(&file, ITSELF).unwrap();

    answers[DIAGNOSTICS] = json!({"error": {"code": -32603, "message": "broken"}});
    fake.answers(&answers);
    let listed = fake.scia(&[&["actions"], &place[..]].concat()).ok();
    assert_eq!(listed["meta"]["completeness"], "partial");

    let error = act("missing").refused(3, "action_not_found");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("fixes may be missing"), "{message}");

    for resolved in [
        json!({"title": "later", "command": command}),
        json!({"title": "later", "edit": edit(LIB), "disabled": {"reason": "no more"}}),
    ] {
        answers[RESOLVE] = json!({"result": resolved});
        fake.answers(&answers);
        act("later").refused(5, "action_refused");
    }

    // The second of the two may be on the page that was not given.
    let many: Vec<Value> = (0..1001)
        .map(|at| json!({"title": at.to_string(), "edit": edit(LIB)}))
        .collect();
    answers[ACTIONS] = json!({"result": many});
    fake.answers(&answers);
    act("7").refused(3, "ambiguous_action");
}

#[test]
fn an_action_keeps_the_start_and_the_line_ends_of_a_file() {
    let text = "\u{feff}fn itself() {\r\n    itself();\r\n}\r\n";
    let mut fake = Fake::new(&[(LIB, text)]);
    fake.capabilities["codeActionProvider"] = json!(true);
    let edit = |line: u32| {
        let start = json!({"line": line, "character": 0});
        let edit = json!({"range": {"start": start, "end": start}, "newText": "// new\r\n"});
        json!({"changes": {fake.uri(LIB): [edit]}})
    };
    fake.answers(&json!({
        DIAGNOSTICS: reported(&[]),
        ACTIONS: {"result": [
            {"title": "first", "edit": edit(0)},
            {"title": "second", "edit": edit(1)},
        ]},
    }));
    let act = |title: &str, text: &str| fake.scia(&["act", title, "--file", LIB, "--text", text]);
    act("first", "itself();\n}").refused(5, "action_refused");
    act("second", "itself();\n}").ok();
    act("second", "}\r").refused(2, "invalid_position");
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
    assert_eq!(answer["result"]["total"], json!(null));
    assert_eq!(answer["result"]["items"], json!([]));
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

/// Each use would look forgotten, or none.
#[test]
fn a_change_is_not_judged_by_a_server_without_the_project() {
    let fake = Fake::new(&[(LIB, "fn alpha() {}\nfn beta() {}\n")]);
    std::fs::remove_dir(fake.path("workspace/.git")).unwrap();
    let author = ["-c", "user.name=t", "-c", "user.email=t@example.org"];
    let commit = ["-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "x"];
    for arguments in [
        vec!["init", "--quiet"],
        vec!["add", "."],
        [&author[..], &commit].concat(),
    ] {
        let mut git = Command::new("git");
        let ended = git.args(arguments).current_dir(fake.path("workspace"));
        assert!(ended.status().unwrap().success());
    }
    let status = json!({"health": "error", "quiescent": true, "message": FAILED});
    fake.answers(&json!({
        "initialized": {"status": status},
        DOCUMENT_SYMBOLS: {"result": []},
        REFERENCES: {"result": []},
    }));
    for now in ["fn alpha(a: u8) {}\nfn beta() {}\n", "fn beta() {}\n"] {
        std::fs::write(fake.path("workspace").join(LIB), now).unwrap();
        fake.scia(&["changes"]).refused(4, "project_not_loaded");
    }
}

/// Such a server answers, and knows nothing that a macro writes.
#[test]
#[cfg(unix)]
fn a_toolchain_beside_that_of_rustc_is_told() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let fake = used(1);
    for directory in ["path", "cargo/bin", "september", "december"] {
        std::fs::create_dir_all(fake.path(directory)).unwrap();
    }
    symlink(fake.path("december"), fake.path("linked")).unwrap();
    let rustc = |file: &str, script: String| {
        let file = fake.path(file);
        std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let toolchains = canonical(fake.directory.path()).unwrap();
    let toolchains = toolchains.display();
    rustc("path/rustc", format!("echo {toolchains}/december"));
    // As the proxy of rustup does it.
    let proxy = format!("echo {toolchains}/${{RUSTUP_TOOLCHAIN:-december}}");
    rustc("cargo/bin/rustc", proxy);

    let run = |toolchain: Option<&str>, arguments: &[&str]| {
        let mut scia = Command::new(env!("CARGO_BIN_EXE_scia"));
        scia.args(arguments)
            .current_dir(fake.path("workspace"))
            .env("XDG_CONFIG_HOME", fake.path("config"))
            .env("XDG_STATE_HOME", fake.path("state"))
            .env("CARGO_HOME", fake.path("cargo"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", fake.path("path").display()),
            )
            .env_remove("RUSTUP_TOOLCHAIN")
            .envs(toolchain.map(|name| ("RUSTUP_TOOLCHAIN", name)));
        Ran {
            output: scia.output().unwrap(),
        }
    };
    let problems = |toolchain: Option<&str>, options: &[&str]| {
        let result = run(toolchain, &[&["doctor"], options].concat()).ok()["result"].take();
        // The environment is a part of the session, so `Drop` finds none of these.
        run(
            toolchain,
            &["backend", "session", "stop", "--workspace", "."],
        );
        assert_eq!(result["ready"], true);
        result["problems"].clone()
    };
    let told = problems(Some("september"), &["--start"]);
    assert_eq!(told[0]["code"], "toolchains_differ", "{told}");
    let message = told[0]["message"].as_str().unwrap();
    assert!(message.contains("/september, and `rustc` in PATH is of"));

    for same in [None, Some(""), Some("december"), Some("linked")] {
        assert_eq!(problems(same, &["--start"]), json!([]), "{same:?}");
    }
    // No toolchain of that name: the server says itself that cargo fails.
    assert_eq!(problems(Some("missing"), &["--start"]), json!([]));
    // Without the server nothing is run.
    assert_eq!(problems(Some("september"), &[]), json!([]));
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

const PREPARE: &str = "textDocument/prepareCallHierarchy";
const INCOMING: &str = "callHierarchy/incomingCalls";

/// Functions of one line each in one file. `calls` says who calls whom, as the server would tell it.
fn hierarchy(names: &[&str], calls: &[(&str, &str)]) -> (Fake, Value) {
    let text: String = names
        .iter()
        .map(|name| format!("fn {name}() {{}}\n"))
        .collect();
    let mut fake = Fake::new(&[(LIB, &text)]);
    fake.capabilities["callHierarchyProvider"] = json!(true);
    let symbols: Vec<Value> = names
        .iter()
        .map(|name| {
            symbol(
                &text,
                name,
                FUNCTION,
                &format!("fn {name}() {{}}"),
                json!([]),
            )
        })
        .collect();
    let item = |name: &str| {
        let at = names.iter().position(|known| *known == name).unwrap();
        let mut item = symbols[at].clone();
        item["uri"] = json!(fake.uri(LIB));
        item["data"] = json!({"of": name});
        item
    };
    let mut answers = json!({
        DOCUMENT_SYMBOLS: {"result": symbols},
        PREPARE: {"result": [item(names[0])]},
    });
    for name in names {
        // Backwards, as no order is promised.
        let callers = calls.iter().rev().filter(|(_, called)| called == name);
        let found: Vec<Value> = callers
            .map(|(caller, _)| json!({"from": item(caller), "fromRanges": [item(caller)["range"]]}))
            .collect();
        answers[format!("{INCOMING} {name}")] = json!({"result": found});
    }
    fake.answers(&answers);
    (fake, answers)
}

/// The items as `DEPTH PATH`, with ` via PATH` when there is one.
fn levels(answer: &Value) -> Vec<String> {
    let items = answer["result"]["items"].as_array().unwrap();
    let shown = |item: &Value| {
        let via = item["via"].as_str().map(|via| format!(" via {via}"));
        let path = item["path"].as_str().unwrap();
        format!("{} {path}{}", item["depth"], via.unwrap_or_default())
    };
    items.iter().map(shown).collect()
}

fn asked_for_callers(fake: &Fake) -> usize {
    let asked = fake.asked();
    asked
        .iter()
        .filter(|(method, _)| method == INCOMING)
        .count()
}

#[test]
fn callers_are_listed_by_level_and_each_is_asked_about_once() {
    // `alpha` and `beta` call each other, and `target` calls one of them.
    let calls = [
        ("alpha", "target"),
        ("beta", "target"),
        ("target", "alpha"),
        ("beta", "alpha"),
        ("alpha", "beta"),
    ];
    let (fake, _) = hierarchy(&["target", "alpha", "beta"], &calls);
    let command = ["calls", "target", "--file", LIB];
    let direct = fake.scia(&command).ok();
    assert_eq!(levels(&direct), ["1 alpha", "1 beta"]);
    assert_eq!(direct["result"]["items"][0]["callLines"], json!([2]));
    // A server knows the code it has loaded, not every call there is.
    assert_eq!(direct["meta"]["completeness"], "unknown");
    assert_eq!(asked_for_callers(&fake), 1);

    let all = fake.scia(&[&command[..], &["--depth", "10"]].concat()).ok();
    let expected = [
        "1 alpha",
        "1 beta",
        "2 target via alpha",
        "2 beta via alpha",
        "2 alpha via beta",
    ];
    assert_eq!(levels(&all), expected);
    assert_eq!(all["meta"]["truncated"], false);
    assert_eq!(asked_for_callers(&fake), 3);

    let limited = [&command[..], &["--depth", "10", "--limit", "3"]].concat();
    let cut = fake.scia(&limited).ok();
    assert_eq!(levels(&cut), expected[..3]);
    assert_eq!(cut["meta"]["completeness"], "partial");
    assert_eq!(cut["meta"]["truncationReason"], "limit");
}

#[test]
fn a_wide_call_graph_costs_a_bounded_number_of_questions() {
    let names: Vec<String> = (0..120)
        .map(|number| format!("caller_{number:03}"))
        .collect();
    let mut all = vec!["target"];
    all.extend(names.iter().map(String::as_str));
    let calls: Vec<_> = all[1..].iter().map(|name| (*name, "target")).collect();
    let (fake, _) = hierarchy(&all, &calls);
    let command = [
        "calls", "target", "--file", LIB, "--depth", "2", "--limit", "200",
    ];
    let answer = fake.scia(&command).ok();
    assert_eq!(levels(&answer).len(), 120);
    assert_eq!(answer["meta"]["truncationReason"], "question_limit");
    assert_eq!(answer["meta"]["completeness"], "partial");
    assert_eq!(asked_for_callers(&fake), 100);
    // It is where the walk ended, not how many there are.
    let page = &answer["result"]["page"];
    assert_eq!(
        (&page["total"], &page["next"]),
        (&Value::Null, &Value::Null)
    );
    let shown = fake.scia(&[&command[..], &["--format", "compact"]].concat());
    let told = "! NOT COMPLETE: functions 1-120, and no more can be listed (question_limit); ";
    assert!(shown.stdout().starts_with(told), "{}", shown.stdout());

    // A short rest comes along.
    let direct = fake.scia(&command[..4]).ok();
    assert_eq!(levels(&direct).len(), 120);
    assert_eq!(direct["result"]["page"]["total"], 120);
}

#[test]
fn a_page_of_callers_is_refused_when_one_before_it_is_gone() {
    let names: Vec<String> = (0..30)
        .map(|number| format!("caller_{number:02}"))
        .collect();
    let mut all = vec!["target"];
    all.extend(names.iter().map(String::as_str));
    let calls: Vec<_> = all[1..].iter().map(|name| (*name, "target")).collect();
    let (fake, mut answers) = hierarchy(&all, &calls);
    let command = ["calls", "target", "--file", LIB, "--limit", "10"];
    let first = fake.scia(&command).ok();
    let next = first["result"]["page"]["next"].as_str().unwrap();
    // More are known to be there, not how many.
    assert_eq!(first["result"]["page"]["total"], Value::Null);
    let second = [&command[..], &["--offset", next]].concat();
    let page = fake.scia(&second).ok();
    assert_eq!(levels(&page)[0], "1 caller_10");
    let callers = answers[format!("{INCOMING} target")]["result"].as_array_mut();
    callers.unwrap().pop();
    fake.answers(&answers);
    fake.scia(&second).refused(5, "list_changed");
}

/// The page before was full, and nobody knew whether the functions still to be asked about call any.
#[test]
fn an_empty_last_page_of_callers_says_why_the_list_ends() {
    let command = ["calls", "target", "--file", LIB, "--depth", "2"];
    for (count, reason) in [(10, Value::Null), (100, json!("question_limit"))] {
        let names: Vec<String> = (0..count).map(|number| format!("c_{number:03}")).collect();
        let mut all = vec!["target"];
        all.extend(names.iter().map(String::as_str));
        let calls: Vec<_> = all[1..].iter().map(|name| (*name, "target")).collect();
        let (fake, _) = hierarchy(&all, &calls);
        let limit = [&command[..], &["--limit", "10"]].concat();
        let mut next = None;
        let mut pages = Vec::new();
        for _ in 0..=count / 10 {
            let offset = next
                .as_deref()
                .map_or(vec![], |next| vec!["--offset", next]);
            let page = fake.scia(&[&limit[..], &offset].concat()).ok();
            next = page["result"]["page"]["next"].as_str().map(str::to_owned);
            pages.push(page);
        }
        let listed: usize = pages.iter().map(|page| levels(page).len()).sum();
        assert_eq!(listed, count);
        let last = pages.last().unwrap();
        assert_eq!(last["result"]["items"], json!([]));
        assert_eq!((next, &last["meta"]["truncationReason"]), (None, &reason));
    }
}

#[test]
fn callers_that_were_found_before_the_time_was_over_are_given() {
    let names: Vec<String> = (0..30).map(|number| format!("c_{number:02}")).collect();
    let mut all = vec!["target"];
    all.extend(names.iter().map(String::as_str));
    let calls: Vec<_> = all[1..].iter().map(|name| (*name, "target")).collect();
    let (fake, mut answers) = hierarchy(&all, &calls);
    fake.configure("1s");
    answers[format!("{INCOMING} c_00")] = json!({"silent": "until_cancelled"});
    fake.answers(&answers);
    let command = [
        "calls",
        "target",
        "--file",
        LIB,
        "--timeout",
        "4s",
        "--depth",
        "2",
        "--max-output-bytes",
        "2000",
    ];
    let first = fake.scia(&command).ok();
    let shown = levels(&first).len();
    assert!(shown < 30, "{first}");
    let next = first["result"]["page"]["next"].as_str().unwrap();
    let second = fake
        .scia(&[&command[..8], &["--offset", next]].concat())
        .ok();
    assert_eq!(levels(&second).len(), 30 - shown);
    assert_eq!(second["meta"]["truncationReason"], "time_limit");
}

#[test]
fn a_caller_that_a_macro_names_is_listed_and_not_followed() {
    let calls = [("alpha", "target"), ("beta", "alpha")];
    let (fake, mut answers) = hierarchy(&["target", "alpha", "beta"], &calls);
    // Its place is that of the macro's call, which the outline does not have.
    let symbols = answers[DOCUMENT_SYMBOLS]["result"].as_array_mut().unwrap();
    symbols.remove(1);
    answers[format!("{INCOMING} target")]["result"][0]["from"]["name"] = json!("written");
    answers[INCOMING] = json!({"result": []});
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB];
    let direct = fake.scia(&command).ok();
    assert_eq!(levels(&direct), ["1 written"]);
    assert_eq!(direct["meta"]["warnings"], json!([]));
    assert!(direct["result"]["items"][0].get("stale").is_none());
    fake.asked();
    let deeper = fake.scia(&[&command[..], &["--depth", "2"]].concat()).ok();
    assert_eq!(levels(&deeper), ["1 written"]);
    assert_eq!(deeper["meta"]["completeness"], "partial");
    assert_eq!(deeper["meta"]["warnings"][0]["code"], "calls_not_followed");
    assert_eq!(asked_for_callers(&fake), 1);

    // No empty list when it is the function in question, of which nothing was asked.
    answers[PREPARE]["result"][0]["name"] = json!("written");
    fake.answers(&answers);
    fake.scia(&command).refused(3, "function_out_of_reach");
}

const OTHER: &str = "src/other.rs";

/// `target` in one file, and its caller `alpha` in another that is not open yet.
fn caller_elsewhere() -> (Fake, Value) {
    let (fake, mut answers) = hierarchy(&["target", "alpha", "beta"], &[("beta", "alpha")]);
    let text = "fn alpha() {}\n";
    std::fs::write(fake.path("workspace").join(OTHER), text).unwrap();
    let alpha = symbol(text, "alpha", FUNCTION, "fn alpha() {}", json!([]));
    answers[fake.symbols_of(OTHER)] = json!({"result": [alpha]});
    let mut item = alpha;
    item["uri"] = json!(fake.uri(OTHER));
    let range = item["range"].clone();
    answers[format!("{INCOMING} target")] =
        json!({"result": [{"from": item, "fromRanges": [range]}]});
    (fake, answers)
}

#[test]
fn a_function_that_took_the_place_of_a_caller_is_not_taken_for_it() {
    let (fake, mut answers) = caller_elsewhere();
    let text = "fn gamma() {}\n";
    let gamma = symbol(text, "gamma", FUNCTION, "fn gamma() {}", json!([]));
    answers[fake.symbols_of(OTHER)] = json!({"result": [gamma]});
    answers[format!("{INCOMING} target")]["write"] =
        json!({"file": fake.path("workspace").join(OTHER), "text": text});
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--depth", "2"];
    let answer = fake.scia(&command).ok();
    assert_eq!(levels(&answer), ["1 alpha"]);
    assert_eq!(answer["result"]["items"][0]["stale"], true);
    assert_eq!(answer["meta"]["completeness"], "partial");
    assert_eq!(asked_for_callers(&fake), 1);
}

#[test]
fn a_file_that_changes_between_two_questions_is_marked() {
    let calls = [("alpha", "target"), ("beta", "target")];
    let (fake, mut answers) = hierarchy(&["target", "alpha", "beta"], &calls);
    let text = "fn gamma() {}\n";
    let gamma = symbol(text, "gamma", FUNCTION, "fn gamma() {}", json!([]));
    let file = fake.path("workspace").join(OTHER);
    std::fs::write(&file, text).unwrap();
    answers[fake.symbols_of(OTHER)] = json!({"result": [gamma]});
    let mut item = gamma;
    item["uri"] = json!(fake.uri(OTHER));
    let found = json!([{"from": item, "fromRanges": []}]);
    let changed = json!({"file": file, "text": "fn delta() {}\n"});
    answers[format!("{INCOMING} alpha")] = json!({"result": found});
    answers[format!("{INCOMING} beta")] = json!({"result": found, "write": changed});
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--depth", "2"];
    let answer = fake.scia(&command).ok();
    let expected = ["1 alpha", "1 beta", "2 gamma via alpha", "2 gamma via beta"];
    assert_eq!(levels(&answer), expected);
    let items = answer["result"]["items"].as_array().unwrap();
    let stale: Vec<bool> = items.iter().map(|item| item["stale"] == true).collect();
    assert_eq!(stale, [false, false, false, true]);
    assert_eq!(answer["meta"]["completeness"], "partial");
}

#[test]
fn a_question_that_takes_too_long_costs_only_what_is_behind_it() {
    let calls = [("alpha", "target"), ("beta", "alpha")];
    let (fake, mut answers) = hierarchy(&["target", "alpha", "beta"], &calls);
    fake.configure("1s");
    answers[format!("{INCOMING} alpha")] = json!({"silent": "until_cancelled"});
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--timeout", "3s"];
    let answer = fake.scia(&[&command[..], &["--depth", "2"]].concat()).ok();
    assert_eq!(levels(&answer), ["1 alpha"]);
    assert_eq!(answer["meta"]["truncationReason"], "time_limit");
    // The page behind it is not reached, which is not the end of the list.
    let page = ["--depth", "2", "--offset", "1"];
    fake.scia(&[&command[..], &page].concat())
        .refused(4, "timeout");

    answers[format!("{INCOMING} target")] = json!({"silent": "until_cancelled"});
    fake.answers(&answers);
    fake.scia(&command).refused(4, "timeout");
}

#[test]
fn what_one_answer_about_calls_lacks_makes_the_whole_partial() {
    let calls = [("alpha", "target"), ("beta", "alpha")];
    let (fake, mut answers) = hierarchy(&["target", "alpha", "beta"], &calls);
    let status = json!({"health": "error", "quiescent": true, "message": "no cargo"});
    answers[format!("{INCOMING} alpha")]["status"] = status;
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--depth", "2"];
    let answer = fake.scia(&command).ok();
    assert_eq!(levels(&answer), ["1 alpha", "2 beta via alpha"]);
    assert_eq!(answer["meta"]["completeness"], "partial");
    assert_eq!(answer["meta"]["warnings"][0]["code"], "project_not_loaded");
}

#[test]
fn a_caller_in_several_entries_is_one_and_an_external_one_is_not_followed() {
    let (fake, mut answers) = hierarchy(&["target", "alpha"], &[("alpha", "target")]);
    let entry = answers[format!("{INCOMING} target")]["result"][0].clone();
    let mut entries: Vec<Value> = (0..25)
        .map(|line| {
            let at = json!({"line": line, "character": 0});
            json!({"from": entry["from"], "fromRanges": [{"start": at, "end": at}]})
        })
        .collect();
    let mut outside = entries[0].clone();
    outside["from"]["uri"] = json!("file:///nowhere/lib.rs");
    outside["from"]["name"] = json!("outside");
    entries.push(outside);
    // A second call in the first line, a third in one chain with it, and one that the server tells twice.
    let [second, third, fourth] = [9, 12, 15].map(|at| json!({"line": 0, "character": at}));
    let mut again = entries[0].clone();
    again["fromRanges"] = json!([
        {"start": second, "end": third},
        {"start": second, "end": fourth},
        entries[0]["fromRanges"][0],
    ]);
    entries.push(again);
    answers[format!("{INCOMING} target")] = json!({"result": entries});
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--depth", "3"];
    let answer = fake.scia(&command).ok();
    let mut found = levels(&answer);
    found.sort();
    assert_eq!(found, ["1 alpha", "1 outside"]);
    let items = answer["result"]["items"].as_array().unwrap();
    let alpha = items.iter().find(|item| item["path"] == "alpha").unwrap();
    assert_eq!(alpha["callLines"], json!((1..=20).collect::<Vec<_>>()));
    assert_eq!(alpha["callLinesTruncated"], true);
    assert_eq!(alpha["calls"], 27);
    // It was not asked about, and that is no gap.
    assert_eq!(answer["meta"]["completeness"], "unknown");
    assert_eq!(asked_for_callers(&fake), 2);
}

#[test]
fn callers_in_too_many_files_say_that_their_paths_are_short() {
    let (fake, mut answers) = hierarchy(&["target", "alpha"], &[("alpha", "target")]);
    let entry = answers[format!("{INCOMING} target")]["result"][0].clone();
    let entries: Vec<Value> = (10..31)
        .map(|number| {
            let file = format!("src/f{number}.rs");
            std::fs::write(fake.path("workspace").join(&file), fake.text(LIB)).unwrap();
            let mut entry = entry.clone();
            entry["from"]["uri"] = json!(fake.uri(&file));
            entry
        })
        .collect();
    let mut answer_of = |entries: &[Value]| {
        answers[format!("{INCOMING} target")] = json!({"result": entries});
        fake.answers(&answers);
        fake.scia(&["calls", "target", "--file", LIB]).ok()
    };
    let within = answer_of(&entries[..20]);
    assert_eq!(within["meta"]["completeness"], "unknown");
    let over = answer_of(&entries);
    assert_eq!(levels(&over).len(), 21);
    assert_eq!(over["meta"]["completeness"], "partial");
    assert_eq!(over["meta"]["warnings"][0]["code"], "paths_limited");
}

/// Else each answer that names it would try again, and use up the files that may be opened.
#[test]
fn a_file_that_cannot_be_read_is_tried_once() {
    let names: Vec<String> = (0..25)
        .map(|number| format!("caller_{number:03}"))
        .collect();
    let mut all = vec!["target", "last"];
    all.extend(names.iter().map(String::as_str));
    let calls: Vec<_> = names.iter().map(|name| (name.as_str(), "target")).collect();
    let (fake, mut answers) = hierarchy(&all, &calls);
    std::fs::write(fake.path("workspace").join(OTHER), b"fn \xff() {}\n").unwrap();
    let mut entry = answers[format!("{INCOMING} target")]["result"][0].clone();
    entry["from"]["uri"] = json!(fake.uri(OTHER));
    entry["from"]["name"] = json!("unreadable");
    for name in &names {
        answers[format!("{INCOMING} {name}")] = json!({"result": [entry]});
    }
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--depth", "2"];
    let answer = fake.scia(&command).ok();
    assert_eq!(levels(&answer).len(), 50);
    let warnings = answer["meta"]["warnings"].as_array().unwrap();
    let codes: Vec<_> = warnings.iter().map(|warning| &warning["code"]).collect();
    assert_eq!(codes, ["file_not_read"]);
}

/// The server's item names a place in the old text, and the file may hold another function there now.
#[test]
fn callers_are_not_followed_into_a_file_that_changed() {
    let calls = [("alpha", "target"), ("beta", "alpha")];
    let (fake, mut answers) = hierarchy(&["target", "alpha", "beta"], &calls);
    let text = format!("// new\n{}", fake.text(LIB));
    answers[format!("{INCOMING} alpha")]["write"] =
        json!({"file": fake.path("workspace").join(LIB), "text": text});
    fake.answers(&answers);
    let command = ["calls", "target", "--file", LIB, "--depth", "3"];
    fake.scia(&command).refused(5, "source_changed");
}

#[test]
fn an_answer_about_calls_that_makes_no_sense_is_no_empty_list() {
    let (mut fake, whole) = hierarchy(&["target", "alpha"], &[("alpha", "target")]);
    let command = ["calls", "target", "--file", LIB];
    let mut answers = whole.clone();
    answers[format!("{INCOMING} target")]["result"][0]["from"]["selectionRange"] = Value::Null;
    fake.answers(&answers);
    fake.scia(&command).refused(8, "malformed_server_result");

    let mut answers = whole.clone();
    answers[PREPARE] = json!({"result": null});
    fake.answers(&answers);
    fake.scia(&command).refused(3, "not_a_function");

    // The capabilities are those of the server's start.
    assert!(fake.stop().output.status.success());
    fake.capabilities["callHierarchyProvider"] = json!(false);
    fake.answers(&whole);
    fake.scia(&command).refused(4, "capability_unavailable");
}
