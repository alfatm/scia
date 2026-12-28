//! What scia answers, to the letter: an agent reads the text, so no part of it may change unnoticed.
//!
//! `just answers` compares with the answers in `tests/snapshots`, `just answers accept` writes them anew, and git shows what
//! has changed. Both run in a container without a network, because the answers depend on the versions of the servers.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// Where `answers/Dockerfile` puts the language servers.
const SERVERS: &str = "/servers/node_modules";

/// A copy of the shop at the same place in each run, and what was asked and answered there.
struct Shop {
    root: PathBuf,
    transcript: String,
}

impl Shop {
    fn new(name: &str) -> Self {
        let root = Path::new("/tmp/answers").join(name);
        copy(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shop"),
            &root.join("shop"),
        );
        std::fs::create_dir_all(root.join("config/lspctl")).unwrap();
        std::fs::write(root.join("config/lspctl/config.toml"), configuration()).unwrap();
        let shop = Self {
            root,
            transcript: String::new(),
        };
        let workspace = shop.workspace();
        std::fs::rename(workspace.join("gitignore"), workspace.join(".gitignore")).unwrap();
        let modules = workspace.join("packages/web/node_modules");
        std::fs::create_dir(&modules).unwrap();
        std::os::unix::fs::symlink(format!("{SERVERS}/svelte"), modules.join("svelte")).unwrap();
        shop.git(&["init", "--quiet", "--initial-branch=main"]);
        shop.git(&["add", "."]);
        shop.git(&["commit", "--quiet", "--message=shop"]);
        // Else all answers would be the same refusal, and be accepted.
        let (text, code) = shop.run(&["doctor", "--start"].map(str::to_owned), "");
        assert!(code == 0 && text.starts_with("ready"), "{text}");
        shop
    }

    fn workspace(&self) -> PathBuf {
        self.root.join("shop")
    }

    fn git(&self, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=a", "-c", "user.email=a@b.c"])
            .args(arguments)
            .current_dir(self.workspace())
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Runs `scia` with these words and writes down what it says.
    fn ask(&mut self, line: &str) -> String {
        self.ask_with(line, "")
    }

    fn ask_with(&mut self, line: &str, input: &str) -> String {
        let words = line.split(' ').map(str::to_owned);
        let (text, code) = self.run(&words.collect::<Vec<_>>(), input);
        let failed = if code == 0 {
            String::new()
        } else {
            format!("(exit {code})\n")
        };
        self.tell(line, &format!("{text}{failed}"));
        text
    }

    fn run(&self, words: &[String], input: &str) -> (String, i32) {
        let plain = words[0] != "mcp" && !words.iter().any(|word| word.starts_with("--format"));
        let mut scia = Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(words)
            .args(plain.then_some("--format=compact"))
            .current_dir(self.workspace())
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // One that refuses its arguments does not read it.
        let _ = scia.stdin.take().unwrap().write_all(input.as_bytes());
        let output = scia.wait_with_output().unwrap();
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (text, output.status.code().unwrap())
    }

    fn tell(&mut self, line: &str, text: &str) {
        self.transcript
            .push_str(&format!("$ scia {line}\n{text}\n"));
    }

    /// Applies what this command previews, once with each of these options.
    fn change(&mut self, line: &str, input: &str, applies: &[&str]) {
        let preview = self.ask_with(line, input);
        let id = preview
            .split_whitespace()
            .find(|word| word.starts_with("prv_"));
        let id = id.unwrap_or_else(|| panic!("no preview: {preview}"));
        for options in applies {
            self.ask(format!("apply {id} {options}").trim_end());
        }
    }

    /// Of all questions as one text, so that one comparison shows every difference.
    fn compare(self, name: &str) {
        for server in ["rust", "typescript", "svelte"] {
            let stop = [
                "backend",
                "session",
                "stop",
                "--workspace",
                ".",
                "--server",
                server,
            ];
            let stop = Command::new(env!("CARGO_BIN_EXE_scia"))
                .args(stop)
                .current_dir(self.workspace())
                .env("XDG_CONFIG_HOME", self.root.join("config"))
                .env("XDG_STATE_HOME", self.root.join("state"))
                .output();
            stop.unwrap();
        }
        let mut settings = insta::Settings::clone_current();
        settings.set_omit_expression(true);
        settings.set_prepend_module_to_snapshot(false);
        settings.add_filter(r"prv_[0-9a-f]{32}", "ID");
        settings.add_filter(r"expiresAt  \S+", "expiresAt  TIME");
        settings.bind(|| insta::assert_snapshot!(name, self.transcript));
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// As `scia setup` writes it.
fn configuration() -> String {
    format!(
        r#"version = 1
default_server = "rust"
routes = [
  {{ server = "rust", language_id = "rust", extensions = [".rs"] }},
  {{ server = "typescript", language_id = "typescript", extensions = [".ts"] }},
  {{ server = "svelte", language_id = "svelte", extensions = [".svelte"] }},
]
[servers.rust]
executable = "{SERVERS}/.bin/rust-analyzer"
[servers.typescript]
executable = "{SERVERS}/.bin/typescript-language-server"
args = ["--stdio"]
initialization_options = {{ tsserver = {{ fallbackPath = "{SERVERS}/typescript/lib" }}, plugins = [{{ name = "typescript-svelte-plugin", location = "{SERVERS}" }}] }}
[servers.svelte]
executable = "{SERVERS}/.bin/svelteserver"
args = ["--stdio"]
"#
    )
}

#[test]
#[ignore = "runs in a container: just answers"]
fn questions_about_rust() {
    let mut shop = Shop::new("rust");
    for line in [
        "find add",
        "find nothing_like_it",
        "outline src/stock.rs",
        "read Stock/take",
        "definition Stock/add",
        "hover Stock/add",
        "refs Stock/add",
        "refs Stock/add --group-by=symbol",
        "refs Stock/add --count",
        "refs Stock/add --in=tests",
        "refs Stock/add --limit=2",
        "refs Stock/add --format=json",
        "refs Stock/add|Basket/add|Stock/gone",
        "refs Stock/forgotten",
        "refs --file=src/lib.rs --position=13:12",
        "calls Stock/add",
        "calls Stock/add --depth=2",
        "calls buy --outgoing",
        "implementations Priced",
        "implementations Priced/price",
        "inspect Stock/add --source --refs=20 --diagnostics",
        "inspect buy|cancel --source",
        "diagnostics --all",
        "refs add",
        "refs Stock/gone",
        "refs add --file=src/gone.rs",
        "refs Basket/add --file=src/lib.rs --position=13:12",
    ] {
        shop.ask(line);
    }
    shop.compare("rust");
}

#[test]
#[ignore = "runs in a container: just answers"]
fn questions_about_scripts() {
    let mut shop = Shop::new("scripts");
    for line in [
        "find place",
        "outline packages/api/src/orders.ts",
        "outline packages/web/src/Shop.svelte",
        "read Orders/place",
        "refs Orders/place",
        "refs Orders/place --group-by=symbol --count",
        "refs Orders/place|Places/place|Orders/last",
        "calls Orders/place",
        "implementations Named",
        "hover label",
        "inspect label --source --refs=20 --diagnostics",
        "diagnostics --file=packages/web/src/Shop.svelte",
        "refs unused",
    ] {
        shop.ask(line);
    }
    shop.compare("scripts");
}

#[test]
#[ignore = "runs in a container: just answers"]
fn edits() {
    let mut shop = Shop::new("edits");
    shop.ask("delete Stock/add");
    shop.ask("delete Basket");
    shop.change("delete Stock/forgotten", "", &[""]);
    shop.change("rename Stock/add put", "", &["", "--mentions-checked"]);
    let len = "    pub fn len(&self, all: bool) -> usize {\n        self.goods.len()\n    }\n";
    shop.change("replace Stock/len --stdin", len, &["--diagnostics"]);
    shop.change(
        "insert Stock/len --before --stdin",
        "    pub fn new() -> Self {\n        Self::default()\n    }\n\n",
        &[""],
    );
    shop.ask("changes");
    shop.change(
        "rename Orders/place order",
        "",
        &["--mentions-checked --diagnostics"],
    );
    let label =
        "export function label(named: Named, long: boolean): string {\n  return named.name;\n}";
    shop.change("replace label --stdin", label, &["--diagnostics"]);
    shop.change("delete unused", "", &[""]);
    shop.ask("changes");
    let written = shop.git(&["diff"]);
    shop.transcript.push_str(&format!("$ git diff\n{written}"));
    shop.compare("edits");
}

/// What a client puts before the model, and the tool that runs Python.
#[test]
#[ignore = "runs in a container: just answers"]
fn mcp() {
    let mut shop = Shop::new("mcp");
    let call = |name: &str, arguments: Value| json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}});
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});
    let code = "add = {c.path for c in s.calls('Stock/add')}\nsorted(add - {c.path for c in s.calls('Basket/add')})";
    let whole = "s.refs(['Stock/add', 'Basket/add'])";
    let sessions = [
        (
            "mcp",
            vec![
                list.clone(),
                call("refs", json!({"symbol": "Stock/add"})),
                call("refs", json!({"name": "add"})),
            ],
        ),
        (
            "mcp --repl",
            vec![
                list,
                call("repl", json!({"session": "a", "code": code})),
                call("repl", json!({"session": "a", "code": whole})),
                call(
                    "repl",
                    json!({"session": "a", "code": "s.refs('Stock/gone')"}),
                ),
            ],
        ),
    ];
    for (line, requests) in sessions {
        for request in requests {
            let words = line.split(' ').map(str::to_owned).collect::<Vec<_>>();
            // One by one, because calls of one server run at the same time.
            let (answer, _) = shop.run(&words, &format!("{request}\n"));
            let answer: Value = serde_json::from_str(&answer).unwrap();
            let text = answer["result"]["content"][0]["text"]
                .as_str()
                .map(str::to_owned);
            let text =
                text.unwrap_or_else(|| serde_json::to_string_pretty(&answer["result"]).unwrap());
            shop.tell(
                &format!("{line} <<< {}", request["params"]),
                &format!("{text}\n"),
            );
        }
    }
    shop.compare("mcp");
}
