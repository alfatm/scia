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
        let stopped = self.scia(&["backend", "session", "stop", "--workspace", "."]);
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

const FUNCTION: u32 = 12;

fn digest(text: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(text)))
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
