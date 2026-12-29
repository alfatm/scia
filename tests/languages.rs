//! Rust, TypeScript and Svelte in one repository, against their real servers.
//!
//! The servers need Node, so these tests run only when asked to:
//!
//! ```sh
//! mkdir -p target/language-servers && cp assets/language-servers/*.json target/language-servers/
//! npm ci --ignore-scripts --prefix target/language-servers
//! cargo test --test languages -- --ignored
//! ```
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use scia::paths::canonical;
use serde_json::{Value, json};
use tempfile::TempDir;

const SERVICE: &str = "packages/api/src/service.ts";
const TEST: &str = "packages/api/tests/service.test.ts";
const USE: &str = "packages/ui/src/use.ts";
const APP: &str = "packages/ui/src/App.svelte";

const FILES: [(&str, &str); 11] = [
    (".gitignore", "node_modules\ndist\n"),
    (
        "Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    ),
    (
        "src/lib.rs",
        "pub struct UserService;\n\npub fn only_rust() -> UserService {\n    UserService\n}\n",
    ),
    ("packages/api/tsconfig.json", TSCONFIG),
    (
        SERVICE,
        "export class UserService {\n  create(name: string): string {\n    return name;\n  }\n}\n\nexport const greet = (name: string): string => `hello ${name}`;\n",
    ),
    // Outside of what `tsconfig.json` includes.
    (
        TEST,
        "import { UserService } from \"../src/service\";\nnew UserService().create(\"test\");\n",
    ),
    ("packages/ui/tsconfig.json", TSCONFIG),
    // The Svelte plugin works only in a project that depends on Svelte.
    (
        "packages/ui/package.json",
        "{\"devDependencies\": {\"svelte\": \"5\"}}\n",
    ),
    (
        USE,
        "import { UserService } from \"../../api/src/service\";\nexport const made = new UserService().create(\"ui\");\n",
    ),
    (
        APP,
        "<script lang=\"ts\">\n  import { UserService } from \"../../api/src/service\";\n  const service = new UserService();\n  let user = $state(service.create(\"я\"));\n  function again(name: string) {\n    user = service.create(name);\n  }\n</script>\n\n<button onclick={() => again(\"x\")}>{user}</button>\n",
    ),
    ("packages/ui/dist/built.ts", "export class UserService {}\n"),
];

const TSCONFIG: &str = r#"{
  "compilerOptions": {"strict": true, "module": "esnext", "target": "es2024", "moduleResolution": "bundler", "noEmit": true},
  "include": ["src"]
}
"#;

#[derive(Debug, Clone, Copy, PartialEq)]
enum TypeScript {
    /// `typescript-language-server`, which can read Svelte files with a plugin.
    Six { plugin: bool },
    /// The server inside TypeScript itself.
    Seven,
}

struct Fixture {
    directory: TempDir,
}

impl Fixture {
    fn new(typescript: TypeScript) -> Self {
        let fixture = Self {
            directory: tempfile::tempdir().unwrap(),
        };
        for directory in ["config/lspctl", "state"] {
            std::fs::create_dir_all(fixture.path(directory)).unwrap();
        }
        let configuration = configuration(typescript);
        std::fs::write(fixture.path("config/lspctl/config.toml"), configuration).unwrap();
        for (file, text) in FILES {
            let path = fixture.path("mono").join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let modules = fixture.path("mono/packages/ui/node_modules");
        std::fs::create_dir(&modules).unwrap();
        std::os::unix::fs::symlink(servers().join("svelte"), modules.join("svelte")).unwrap();
        let git = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(fixture.path("mono"))
            .status();
        assert!(git.unwrap().success());
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        canonical(self.directory.path()).unwrap().join(name)
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.path("mono").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.path("mono").join(file)).unwrap()
    }

    fn run(&self, arguments: &[&str]) -> Output {
        self.run_in("mono", arguments)
    }

    fn run_in(&self, directory: &str, arguments: &[&str]) -> Output {
        self.command(directory, arguments).output().unwrap()
    }

    fn command(&self, directory: &str, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_scia"));
        command
            .args(arguments)
            .current_dir(self.path(directory))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .stdin(Stdio::null());
        command
    }

    #[track_caller]
    fn scia(&self, arguments: &[&str]) -> Value {
        let output = self.run(&[arguments, &["--timeout", "2m"]].concat());
        let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(envelope["ok"], true, "{envelope}");
        envelope
    }

    /// `file:line` of each item.
    #[track_caller]
    fn places(&self, arguments: &[&str]) -> Vec<String> {
        let answer = self.scia(arguments);
        let line = |item: &Value| match &item["startLine"] {
            Value::Null => item["line"].clone(),
            line => line.clone(),
        };
        let items = answer["result"]["items"].as_array().unwrap().iter();
        items
            .map(|item| format!("{}:{}", item["file"].as_str().unwrap(), line(item)))
            .collect()
    }

    /// Previews a rename and applies it.
    #[track_caller]
    fn rename(&self, arguments: &[&str]) {
        let preview = self.scia(&[&["rename"], arguments].concat());
        let id = preview["result"]["previewId"].as_str().unwrap();
        self.scia(&["apply", id]);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for server in ["rust", "typescript", "svelte"] {
            let session = ["backend", "session", "stop", "--workspace", "."];
            // One that was not started cannot be stopped.
            self.run(&[&session[..], &["--server", server]].concat());
        }
        let left = self.run(&["backend", "session", "list"]);
        let left: Value = serde_json::from_slice(&left.stdout).unwrap_or_default();
        if !std::thread::panicking() {
            assert_eq!(left["result"], json!([]), "{left}");
        }
    }
}

fn servers() -> PathBuf {
    let modules =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/language-servers/node_modules");
    assert!(
        modules.is_dir(),
        "the start of this file says how to install the servers"
    );
    modules
}

fn configuration(typescript: TypeScript) -> String {
    let servers = servers();
    let (executable, arguments, options) = match typescript {
        TypeScript::Seven => (
            "typescript-7/bin/tsc",
            "[\"--lsp\", \"--stdio\"]",
            String::new(),
        ),
        TypeScript::Six { plugin } => {
            let plugins = format!(
                "[{{ name = \"typescript-svelte-plugin\", location = {} }}]",
                json!(servers)
            );
            let options = format!(
                "initialization_options = {{ tsserver = {{ fallbackPath = {} }}, plugins = {} }}\n",
                json!(servers.join("typescript/lib")),
                if plugin { &plugins } else { "[]" },
            );
            (".bin/typescript-language-server", "[\"--stdio\"]", options)
        }
    };
    let rust_analyzer = Command::new("rustup")
        .args(["which", "rust-analyzer"])
        .output()
        .unwrap();
    let rust_analyzer = String::from_utf8(rust_analyzer.stdout).unwrap();
    format!(
        "version = 1\n\
         default_server = \"rust\"\n\
         routes = [\n\
           {{ server = \"rust\", language_id = \"rust\", extensions = [\".rs\"] }},\n\
           {{ server = \"typescript\", language_id = \"typescript\", extensions = [\".ts\"] }},\n\
           {{ server = \"svelte\", language_id = \"svelte\", extensions = [\".svelte\"] }},\n\
         ]\n\
         [servers.rust]\n\
         executable = {}\n\
         [servers.typescript]\n\
         executable = {}\n\
         args = {arguments}\n\
         {options}\
         [servers.svelte]\n\
         executable = {}\n\
         args = [\"--stdio\"]\n",
        json!(rust_analyzer.trim()),
        json!(servers.join(executable)),
        json!(servers.join(".bin/svelteserver")),
    )
}

fn warnings(answer: &Value) -> Vec<&str> {
    let warnings = answer["meta"]["warnings"].as_array().unwrap().iter();
    warnings
        .map(|warning| warning["code"].as_str().unwrap())
        .collect()
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_name_is_found_in_every_language_before_any_file_was_opened() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        // What git ignores is not searched, and the Svelte plugin does not list a component's symbol twice.
        assert_eq!(
            fixture.places(&["find", "UserService"]),
            [format!("{SERVICE}:1"), "src/lib.rs:1".to_owned()]
        );
        assert_eq!(fixture.places(&["find", "again"]), [format!("{APP}:5")]);
        assert_eq!(fixture.places(&["find", "only_rust"]), ["src/lib.rs:3"]);
        let read = fixture.scia(&["read", "greet"]);
        assert_eq!(read["result"]["file"], SERVICE);
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_setup_writes_is_all_that_the_three_languages_need() {
    let fixture = Fixture::new(TypeScript::Seven);
    let config = fixture.path("config/lspctl/config.toml");
    std::fs::remove_file(&config).unwrap();
    // The npm that is run last gets the servers of these tests, and no agent of this machine is told of scia.
    let programs = fixture.path("programs");
    std::fs::create_dir(&programs).unwrap();
    let npm = format!(
        "[ \"$1\" = ci ] || exit 0; for last; do :; done; ln -s '{}' \"$last/node_modules\"",
        servers().display()
    );
    for (name, script) in [("npm", npm.as_str()), ("claude", ""), ("opencode", "")] {
        let path = programs.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap();
    let path = std::iter::once(programs).chain(std::env::split_paths(&path));
    let output = Command::new(env!("CARGO_BIN_EXE_scia"))
        .arg("setup")
        .env("XDG_CONFIG_HOME", fixture.path("config"))
        .env("XDG_STATE_HOME", fixture.path("state"))
        .env("XDG_DATA_HOME", fixture.path("data"))
        .env("CLAUDE_CONFIG_DIR", fixture.path("claude"))
        .env("PATH", std::env::join_paths(path).unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    let create = ["refs", "UserService/create", "--file", SERVICE];
    assert_eq!(
        fixture.places(&create),
        [
            format!("{TEST}:2"),
            format!("{APP}:4"),
            format!("{APP}:6"),
            format!("{USE}:2")
        ]
    );
    assert_eq!(warnings(&fixture.scia(&create)), [""; 0]);
    assert_eq!(fixture.places(&["find", "again"]), [format!("{APP}:5")]);
    assert_eq!(fixture.places(&["find", "only_rust"]), ["src/lib.rs:3"]);
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_project_without_rust_is_no_failure_of_the_default_server() {
    // One configuration serves all projects of the user, and Rust is its default.
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    std::fs::remove_file(fixture.path("mono/Cargo.toml")).unwrap();
    std::fs::remove_file(fixture.path("mono/src/lib.rs")).unwrap();

    let nothing = fixture.scia(&["find", "NoSuchThing"]);
    assert_eq!(nothing["result"]["items"], json!([]));
    for arguments in [
        &["find", "NoSuchThing"][..],
        &["find", "UserService"],
        &["refs", "UserService/create"],
        &["rename", "UserService/create", "make"],
        &["doctor", "--start"],
    ] {
        let answer = fixture.scia(arguments);
        assert_ne!(answer["meta"]["completeness"], "partial", "{answer}");
        assert!(!warnings(&answer).contains(&"project_not_loaded"));
    }
    let doctor = fixture.scia(&["doctor", "--start"]);
    assert_eq!(doctor["result"]["ready"], true, "{doctor}");
    assert_eq!(doctor["result"]["problems"], json!([]));

    // Nobody asked for a server that has nothing to do here.
    let sessions = fixture.run(&["backend", "session", "list"]);
    let sessions: Value = serde_json::from_slice(&sessions.stdout).unwrap();
    let sessions = sessions["result"].as_array().unwrap().iter();
    let started: Vec<&Value> = sessions.map(|session| &session["server"]).collect();
    assert!(!started.contains(&&json!("rust")), "{started:?}");
}

/// The server of Rust is asked for any name, and most answers would begin with what it could not load.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_another_language_could_not_load_is_told_only_where_it_matters() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    fixture.write("build.rs", "fn main() {\n    panic!(\"no\");\n}\n");
    fixture.write("packages/ui/src/note.ts", "// nobody\n");
    let rust = fixture.scia(&["refs", "only_rust"]);
    assert!(warnings(&rust).contains(&"project_partly_loaded"), "{rust}");
    let script = fixture.scia(&["refs", "greet"]);
    assert!(warnings(&script).is_empty(), "{script}");
    // What is left of an answer may be empty.
    for limit in [["--scope", "src"], ["--kind", "struct"]] {
        let none = fixture.scia(&[&["find", "greet"][..], &limit].concat());
        assert_eq!(none["result"]["items"], json!([]), "{none}");
        assert!(warnings(&none).contains(&"project_partly_loaded"), "{none}");
    }
    // A comment has it, and no server.
    let nobody = fixture.scia(&["find", "nobody"]);
    assert_eq!(nobody["result"]["items"], json!([]), "{nobody}");
    assert!(
        warnings(&nobody).contains(&"project_partly_loaded"),
        "{nobody}"
    );
    // Both languages have it.
    let both = fixture.scia(&["find", "UserService"]);
    assert!(warnings(&both).contains(&"project_partly_loaded"), "{both}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_are_found_in_projects_that_were_not_opened() {
    let create = ["refs", "UserService/create", "--file", SERVICE];
    let scripts = [format!("{TEST}:2"), format!("{USE}:2")];
    for typescript in [TypeScript::Six { plugin: false }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        assert_eq!(fixture.places(&create), scripts);
        // Without the plugin the server cannot know what stands in the component, and scia says so.
        let answer = fixture.scia(&create);
        assert_eq!(warnings(&answer), ["other_languages"]);
        let told = answer["meta"]["warnings"][0]["message"].as_str().unwrap();
        assert!(told.contains(APP), "{told}");
        assert_ne!(answer["result"]["searched"]["whole"], true, "{answer}");
    }
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let app = [format!("{APP}:4"), format!("{APP}:6")];
    let all = [&scripts[..1], &app[..], &scripts[1..]].concat();
    assert_eq!(fixture.places(&create), all);
    let answer = fixture.scia(&create);
    assert_eq!(warnings(&answer), [""; 0]);
    assert_eq!(answer["result"]["searched"]["whole"], true, "{answer}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_in_typescript_reaches_into_svelte() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let before: Vec<String> = [SERVICE, TEST, USE, APP]
        .map(|file| fixture.text(file))
        .into();

    // Twice: the second one starts from what the first has written.
    for (old, new) in [("create", "make"), ("make", "build")] {
        let method = format!("UserService/{old}");
        fixture.rename(&[&method, new, "--file", SERVICE]);
    }

    for (file, before) in [SERVICE, TEST, USE, APP].into_iter().zip(before) {
        assert_eq!(
            fixture.text(file),
            before.replace("create", "build"),
            "{file}"
        );
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_in_svelte_starts_at_the_name() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let before = fixture.text(APP);

    // The place in the markup is one of those renamed, and no text that keeps the old name.
    let preview = fixture.scia(&["rename", "again", "repeat", "--file", APP]);
    assert_eq!(warnings(&preview), ["rename_scope"], "{preview}");
    fixture.rename(&["again", "repeat", "--file", APP]);

    assert_eq!(fixture.text(APP), before.replace("again", "repeat"));

    // The value of a store: the server renames `$person`, and `person` is a part of that.
    let store = "packages/ui/src/Store.svelte";
    let text = "<script lang=\"ts\">\n  import { writable } from \"svelte/store\";\n  const person = writable(\"a\");\n</script>\n\n<p>{$person}</p>\n";
    fixture.write(store, text);
    let preview = fixture.scia(&["rename", "person", "guest", "--file", store]);
    assert_eq!(warnings(&preview), ["rename_scope"], "{preview}");
}

/// The server of Rust does not read the script that calls it, and says nothing of it.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_in_rust_names_the_uses_in_scripts() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let text = "import { only_rust } from \"core\";\nonly_rust();\n";
    fixture.write("packages/ui/src/wasm.ts", text);

    let preview = fixture.scia(&["rename", "only_rust", "make", "--file", "src/lib.rs"]);

    let told = preview["meta"]["warnings"].to_string();
    for line in ["wasm.ts:1  import", "wasm.ts:2  only_rust();"] {
        assert!(told.contains(line), "{told}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_names_the_text_that_keeps_the_old_name() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let text = "import { greet } from \"./service\";\n// To greet.\nexport const a = `é ${greet(\"x\")}`;\nexport const b = 'greet';\n";
        fixture.write("packages/api/src/text.ts", text);
        fixture.write("README.md", "Regreet, then greet.\n");

        let preview = fixture.scia(&["rename", "greet", "welcome", "--file", SERVICE]);

        let told = preview["meta"]["warnings"].as_array().unwrap();
        let told = told.iter().find(|one| one["code"] == "old_name_in_text");
        let told = told.unwrap()["message"].as_str().unwrap();
        let lines: Vec<&str> = told.lines().skip(1).collect();
        let expected = [
            "packages/api/src/text.ts:2  // To greet.",
            "packages/api/src/text.ts:4  export const b = 'greet';",
            "README.md:1  Regreet, then greet.",
        ];
        assert_eq!(lines, expected, "{typescript:?}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn callers_in_other_projects_are_pointed_to() {
    // The first renames, after which tsserver ends a file one column behind its last line.
    for (typescript, method) in [
        (TypeScript::Six { plugin: false }, "make"),
        (TypeScript::Seven, "create"),
    ] {
        let fixture = Fixture::new(typescript);
        fixture.write(
            "packages/api/src/near.ts",
            "import { UserService } from \"./service\";\nnew UserService().create(\"near\");\n",
        );
        if method != "create" {
            let rename = ["UserService/create", method, "--file", SERVICE];
            fixture.rename(&[&rename[..], &["--mentions-checked"]].concat());
        }
        let selector = format!("UserService/{method}");

        let calls = fixture.scia(&["calls", &selector, "--file", SERVICE]);

        let items = calls["result"]["items"].as_array().unwrap();
        assert_eq!(items[0]["file"], "packages/api/src/near.ts", "{calls}");
        assert!(items.iter().all(|item| item["stale"].is_null()), "{calls}");
        // Whatever the server does not list is named.
        let listed = |file| items.iter().any(|item| item["file"] == file);
        let told = calls["meta"]["warnings"].to_string();
        for file in [TEST, USE] {
            assert!(listed(file) || told.contains(file), "{calls}");
        }
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn more_files_than_are_shown_at_once_are_all_searched_and_renamed() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    // No project includes them, so the server knows only those it was shown.
    let tests: Vec<String> = (0..30)
        .map(|index| format!("packages/api/tests/more{index:02}.test.ts"))
        .collect();
    for file in &tests {
        fixture.write(file, &fixture.text(TEST));
    }
    let create = ["refs", "UserService/create", "--file", SERVICE];

    let found = fixture.places(&[&create[..], &["--limit", "100"]].concat());
    for file in &tests {
        assert!(found.contains(&format!("{file}:2")), "{file}: {found:?}");
    }

    fixture.rename(&["UserService/create", "make", "--file", SERVICE]);
    for file in &tests {
        assert!(fixture.text(file).contains(".make("), "{file}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_across_projects_and_languages_are_found_or_pointed_to() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    fixture.write(USE, "export const other = 1;\n");
    let create = ["refs", "UserService/create", "--file", SERVICE];
    assert_eq!(
        fixture.places(&create),
        [format!("{TEST}:2"), format!("{APP}:4"), format!("{APP}:6")]
    );

    // The Svelte server looks only in the project of the component, and scia says so.
    fixture.write(
        "packages/ui/src/Lib.svelte",
        "<script module lang=\"ts\">\n  export function shared() {\n    return 1;\n  }\n</script>\n",
    );
    fixture.write("packages/web/tsconfig.json", TSCONFIG);
    fixture.write(
        "packages/web/src/page.ts",
        "import { shared } from \"../../ui/src/Lib.svelte\";\nshared();\n",
    );
    let shared = fixture.scia(&["refs", "shared", "--file", "packages/ui/src/Lib.svelte"]);
    assert_eq!(warnings(&shared), ["other_projects"]);
    let told = shared["meta"]["warnings"][0]["message"].as_str().unwrap();
    assert!(told.contains("packages/web/src/page.ts"), "{told}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_of_a_default_export_are_found_under_another_name() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    fixture.write(
        "packages/api/src/maker.ts",
        "export default function produce() {}\n",
    );
    fixture.write(
        "packages/ui/src/use.ts",
        "import other from \"../../api/src/maker\";\nother();\n",
    );
    let found = fixture.places(&["refs", "produce", "--file", "packages/api/src/maker.ts"]);
    assert!(found.contains(&format!("{USE}:2")), "{found:?}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_server_that_does_not_start_spoils_only_its_own_answers() {
    let fixture = Fixture::new(TypeScript::Seven);
    let path = fixture.path("config/lspctl/config.toml");
    let configuration = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        configuration.replace("typescript-7/bin/tsc", "missing"),
    )
    .unwrap();

    // No TypeScript file holds this name.
    assert_eq!(fixture.places(&["find", "only_rust"]), ["src/lib.rs:3"]);
    let answer = fixture.scia(&["find", "UserService"]);
    assert_eq!(answer["result"]["items"][0]["file"], "src/lib.rs");
    assert_eq!(answer["meta"]["completeness"], "partial");
    assert_eq!(warnings(&answer), ["server_not_searched"]);

    // One match of what was searched may not be the only one.
    let refused = fixture.run(&["read", "UserService"]);
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "ambiguous_symbol", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("typescript"), "{message}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_component_with_typed_properties_is_readable() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let component = "packages/ui/src/Typed.svelte";
    fixture.write(
        component,
        "<script lang=\"ts\">\n  let { label }: { label: string } = $props();\n  function shout() {\n    return label;\n  }\n</script>\n\n<p>{shout()}</p>\n",
    );
    let read = fixture.scia(&["read", "shout", "--file", component]);
    let source = read["result"]["source"].as_str().unwrap();
    assert!(source.starts_with("function shout"), "{read}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_workspace_may_be_deep_in_its_repository() {
    let fixture = Fixture::new(TypeScript::Seven);
    let find = ["find", "UserService", "--workspace", ".", "--timeout", "2m"];
    let output = fixture.run_in("mono/packages/api", &find);
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    let stop = ["backend", "session", "stop", "--workspace", "."];
    for server in ["rust", "typescript", "svelte"] {
        fixture.run_in(
            "mono/packages/api",
            &[&stop[..], &["--server", server]].concat(),
        );
    }
    assert_eq!(
        answer["result"]["items"][0]["file"], "src/service.ts",
        "{answer}"
    );
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_member_is_not_looked_for_where_its_class_is_not_named() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    // More than are read, and each defines the name.
    for index in 0..25 {
        let file = format!("packages/ui/src/Other{index:02}.svelte");
        let text = "<script lang=\"ts\">\n  let { create } = $props();\n</script>\n";
        fixture.write(&file, text);
    }

    let found = fixture.scia(&["inspect", "UserService/create"]);

    assert_eq!(found["result"]["target"]["file"], SERVICE, "{found}");
}

/// The server calls the namespace itself `Outer.Inner`.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_name_with_a_dot_is_a_path_or_the_name_of_a_namespace() {
    let file = "packages/api/src/names.ts";
    for version in [TypeScript::Six { plugin: false }, TypeScript::Seven] {
        let fixture = Fixture::new(version);
        fixture.write(
            file,
            "export namespace Outer.Inner {\n  export function made() {}\n}\n",
        );
        // Text that seems to define the name keeps the search away from the files that do not.
        fixture.write(
            "packages/api/src/box.ts",
            "export class InnerBox {}\nexport class Inner {}\n",
        );
        for place in [&[][..], &["--file", file]] {
            for (names, path, line) in [
                (&["Outer.Inner", "Outer/Inner"][..], "Outer.Inner", 1),
                (
                    &["Outer.Inner/made", "Outer.Inner.made"],
                    "Outer.Inner/made",
                    2,
                ),
            ] {
                for name in names {
                    let read = fixture.scia(&[&["read", name], place].concat());
                    assert_eq!(read["result"]["path"], path, "{name} {read}");
                    let found = fixture.places(&[&["find", name], place].concat());
                    assert_eq!(found, [format!("{file}:{line}")], "{name}");
                }
            }
        }
        let own = fixture.scia(&["read", "Inner"]);
        assert_eq!(own["result"]["path"], "Inner", "{own}");

        let by_slash = fixture.places(&["refs", "UserService/create"]);
        assert_eq!(fixture.places(&["refs", "UserService.create"]), by_slash);
        assert!(!by_slash.is_empty());

        // Two symbols have this name now.
        fixture.write(
            file,
            "export namespace Outer {\n  export function Inner() {}\n}\nexport namespace Outer.Inner {\n  export const made = 1;\n}\n",
        );
        let both = fixture.run(&["read", "Outer.Inner"]);
        let both: Value = serde_json::from_slice(&both.stdout).unwrap();
        assert_eq!(both["error"]["code"], "ambiguous_symbol", "{both}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_name_defined_in_two_projects_is_found_in_both() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let files = ["packages/api/src/gadget.ts", "packages/ui/src/gadget.ts"];
        for file in files {
            fixture.write(file, "export class Gadget {}\n");
        }
        let places = files.map(|file| format!("{file}:1"));
        // Twice, since one server searches the project of the file it was shown last.
        for _ in 0..2 {
            assert_eq!(fixture.places(&["find", "Gadget"]), places);
        }
        let refused = fixture.run(&["rename", "Gadget", "Widget"]);
        let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(refused["error"]["code"], "ambiguous_symbol", "{refused}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn the_field_of_a_type_comes_before_what_functions_and_values_hold() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let file = "packages/api/src/gadget.ts";
        let text = "export const made = () => {\n  const gear = 1;\n  return { gear };\n};\nexport const plain = { gear: 2 };\nexport interface Gadget {\n  gear: number;\n}\n";
        fixture.write(file, text);
        let refused = fixture.run(&["read", "gear"]);
        let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
        let error = &refused["error"];
        assert_eq!(error["code"], "ambiguous_symbol", "{refused}");
        let first = &error["data"]["candidates"][0];
        assert_eq!(first["path"], "Gadget/gear", "{refused}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("only Gadget/gear in"), "{message}");

        // The field of a class, although it stands in the constructor.
        let text = "export class Engine {\n  constructor(private readonly gear: number) {}\n}\nexport interface Gadget {\n  gear: number;\n}\n";
        fixture.write(file, text);
        let refused = fixture.run(&["read", "gear"]);
        let refused = String::from_utf8(refused.stdout).unwrap();
        assert!(refused.contains("ambiguous_symbol"), "{refused}");
        assert!(!refused.contains("only Gadget"), "{refused}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_a_component_defines_is_inside_of_no_value() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let file = "packages/ui/src/Spin.svelte";
    let text = "<script lang=\"ts\">\n  function turn() {\n    const spin = 1;\n    return spin;\n  }\n  export function spin() {}\n</script>\n\n<button onclick={turn}>{spin}</button>\n";
    fixture.write(file, text);
    let refused = fixture.run(&["read", "spin", "--file", file]);
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    let candidates = refused["error"]["data"]["candidates"].as_array().unwrap();
    let paths: Vec<&Value> = candidates.iter().map(|one| &one["path"]).collect();
    assert_eq!(paths, ["script/spin", "script/turn/spin"], "{refused}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_definition_among_many_uses_is_found_and_among_many_others_is_not_guessed() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let file = |index| format!("packages/api/e2e/a{index:02}.ts");
    for index in 0..90 {
        let using = "import { UserService } from \"../src/service\";\nexport const all = { UserService, make: 1 };\n";
        fixture.write(&file(index), using);
    }
    let read = fixture.scia(&["read", "UserService", "--kind", "class"]);
    assert_eq!(read["result"]["file"], SERVICE);

    for index in 0..90 {
        fixture.write(&file(index), "class Gadget {}\n");
    }
    fixture.write("packages/api/src/gadget.ts", "export class Gadget {}\n");
    let refused = fixture.run(&["read", "Gadget"]);
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "ambiguous_symbol", "{refused}");
    assert_eq!(refused["error"]["data"]["reason"], "incomplete_search");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_that_no_server_looks_into_are_pointed_to() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let using = fixture.text(TEST);
    let told = |arguments: &[&str], code: &str, file: &str| {
        let answer = fixture.scia(arguments);
        let warnings = answer["meta"]["warnings"].as_array().unwrap();
        let warning = warnings.iter().find(|warning| warning["code"] == code);
        let message = warning.map(|warning| warning["message"].to_string());
        assert!(
            message.is_some_and(|message| message.contains(file)),
            "{answer}"
        );
    };
    // No server is configured for `.tsx`, and this one stands in no project.
    fixture.write("packages/api/tests/view.tsx", &using);
    let create = ["refs", "UserService/create", "--file", SERVICE];
    told(&create, "other_languages", "view.tsx");

    let component = "packages/ui/src/Lib.svelte";
    fixture.write(
        component,
        "<script module lang=\"ts\">\n  export function shared() {\n    return 1;\n  }\n</script>\n",
    );
    fixture.write(
        "packages/ui/tests/lib.test.ts",
        "import { shared } from \"../src/Lib.svelte\";\nshared();\n",
    );
    let shared = ["refs", "shared", "--file", component];
    told(&shared, "other_languages", "lib.test.ts");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_definition_that_no_server_answers_for_is_pointed_to() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    // No server is configured for `.tsx` and `.vue`.
    let view = "packages/ui/tests/view.tsx";
    fixture.write(
        view,
        "export function Viewed() {}\nexport const used = made;\n",
    );
    fixture.write(
        "lib/Shown.vue",
        "<script>\nexport function shownThing() {}\n</script>\n",
    );
    for (name, file) in [("viewed", view), ("shownThing", "lib/Shown.vue")] {
        let answer = fixture.scia(&["find", name]);
        assert_eq!(answer["result"]["items"], json!([]));
        assert_eq!(warnings(&answer), ["other_languages"], "{answer}");
        assert!(told_of_others(&answer).contains(file), "{answer}");
    }
    let refused = fixture.run(&["refs", "Viewed"]);
    let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(refused["error"]["code"], "symbol_not_found", "{refused}");
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains(view), "{message}");

    // It only uses `made`; and what is not asked for is not told.
    assert_eq!(warnings(&fixture.scia(&["find", "made"])), [""; 0]);
    let elsewhere = ["find", "viewed", "--scope", "packages/api"];
    assert_eq!(warnings(&fixture.scia(&elsewhere)), [""; 0]);
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_project_is_read_with_its_own_typescript() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let own = fixture.path("mono/node_modules/typescript");
    let theirs = servers().join("typescript");
    std::fs::create_dir_all(own.join("lib")).unwrap();
    std::fs::copy(theirs.join("package.json"), own.join("package.json")).unwrap();
    for file in std::fs::read_dir(theirs.join("lib")).unwrap() {
        let file = file.unwrap();
        std::os::unix::fs::symlink(file.path(), own.join("lib").join(file.file_name())).unwrap();
    }
    let program = own.join("lib/tsserver.js");
    let started = fixture.path("started");
    let script = format!(
        "require('fs').writeFileSync({}, '');\nrequire({});\n",
        json!(started),
        json!(theirs.join("lib/tsserver.js"))
    );
    std::fs::remove_file(&program).unwrap();
    std::fs::write(&program, script).unwrap();

    let create = ["refs", "UserService/create", "--file", SERVICE];
    assert_eq!(fixture.places(&create).len(), 4);
    assert!(started.exists());
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_constructor_is_used_by_the_name_of_its_class() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    fixture.write(
        "packages/api/src/built.ts",
        "export class Built {\n  constructor() {}\n}\n",
    );
    fixture.write(
        USE,
        "import { Built } from \"../../api/src/built\";\nnew Built();\n",
    );
    let file = "packages/api/src/built.ts";
    let found = fixture.places(&["refs", "Built/constructor", "--file", file]);
    assert!(found.contains(&format!("{USE}:2")), "{found:?}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_names_the_components_the_server_does_not_read() {
    let fixture = Fixture::new(TypeScript::Six { plugin: false });
    // A longer word is no mention.
    fixture.write("packages/ui/src/Other.svelte", "<p>createUser</p>\n");
    let rename = ["rename", "UserService/create", "make", "--file", SERVICE];

    let asking = fixture.scia(&rename);
    let told = asking["meta"]["warnings"].as_array().unwrap();
    let told = told.iter().find(|one| one["code"] == "still_mentioned");
    let message = told.unwrap()["message"].as_str().unwrap();
    let places = message.lines().skip(1);
    let places: Vec<&str> = places.filter_map(|line| line.split("  ").next()).collect();
    assert_eq!(places, [format!("{APP}:4"), format!("{APP}:6")]);
    assert!(message.contains("typescript-svelte-plugin"), "{message}");

    // What the caller has looked at stays, and is named again.
    let before = fixture.text(APP);
    let preview = fixture.scia(&[&rename[..], &["--mentions-checked"]].concat());
    let codes = warnings(&preview);
    assert!(codes.contains(&"other_languages"), "{preview}");
    fixture.scia(&["apply", preview["result"]["previewId"].as_str().unwrap()]);
    assert_eq!(fixture.text(APP), before);
    assert!(fixture.text(USE).contains(".make("));

    // `greet` stands in no component.
    fixture.rename(&["greet", "welcome", "--file", SERVICE]);
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_the_server_reads_is_not_warned_of() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let create = ["refs", "UserService/create", "--file", SERVICE];
    let other = "packages/ui/src/Other.svelte";
    fixture.write(other, "<p>create</p>\n");
    // More than are shown to the server, in a project that includes them.
    for index in 0..120 {
        let file = format!("packages/ui/src/other{index:03}.ts");
        fixture.write(&file, "export const other = { create: 1 };\n");
    }

    let answer = fixture.scia(&create);
    // `create` stands in the component as text, which is said and asks for nothing.
    assert_eq!(warnings(&answer), [""; 0], "{answer}");
    let searched = &answer["result"]["searched"];
    assert_eq!(searched["components"]["files"], json!([other]), "{answer}");
    assert_eq!(searched["whole"], true, "{answer}");
    let uses = [
        format!("{TEST}:2"),
        format!("{APP}:4"),
        format!("{APP}:6"),
        format!("{USE}:2"),
    ];
    assert_eq!(fixture.places(&create), uses);

    // The server learns of a change by itself only later, and scia does not wait for that.
    fixture.write(other, &fixture.text(APP));
    let more = fixture.places(&create);
    let new = more.iter().filter(|place| place.starts_with(other));
    assert_eq!(new.count(), 2, "{more:?}");
}

/// An edit of a definition, with what the apply says of the diagnostics.
fn replaced(fixture: &Fixture, symbol: &str, file: &str, new: &str) -> Value {
    fixture.write("new.txt", new);
    let replace = ["replace", symbol, "--file", file, "--from-file", "new.txt"];
    let preview = fixture.scia(&replace);
    let id = preview["result"]["previewId"].as_str().unwrap();
    let applied = fixture.scia(&["apply", id, "--diagnostics"]);
    applied["result"]["diagnostics"].clone()
}

fn lines_of(items: &Value) -> Vec<String> {
    let items = items.as_array().unwrap().iter();
    let lines = items.map(|item| format!("{}:{}", item["file"].as_str().unwrap(), item["line"]));
    let mut lines: Vec<String> = lines.collect();
    // First come the files whose use the server knows, and the servers do not know the same.
    lines.sort_unstable();
    lines
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn an_apply_names_the_errors_where_the_changed_symbol_is_used() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let create = |new: &str| replaced(&fixture, "UserService/create", SERVICE, new);
        let broken = [
            format!("{TEST}:2"),
            format!("{APP}:4"),
            format!("{APP}:6"),
            format!("{USE}:2"),
        ];

        let delta = create("  create(name: number): string {\n    return `${name}`;\n  }");
        assert_eq!(delta["status"], "ok", "{typescript:?} {delta}");
        assert_eq!(lines_of(&delta["new"]), broken, "{typescript:?}");
        assert_eq!(delta["users"].as_array().unwrap().len(), 3, "{delta}");

        let delta = create("  create(name: string): string {\n    return name;\n  }");
        assert_eq!(delta["new"], json!([]), "{typescript:?} {delta}");
        assert_eq!(lines_of(&delta["gone"]), broken, "{typescript:?}");

        // What it returns is declared and still true, so nobody is asked.
        let delta = create("  create(name: string): string {\n    return name + name;\n  }");
        assert_eq!(delta["users"], json!([]), "{typescript:?} {delta}");

        // Its type is that of its value, and an error in its own file is no less told.
        let user = "packages/ui/src/length.ts";
        let text = "import { greet } from \"../../api/src/service\";\nexport const length: number = greet(\"a\").length;\n";
        fixture.write(user, text);
        let greet = "greet = (name: string) => 7";
        let delta = replaced(&fixture, "greet", SERVICE, greet);
        let errors = lines_of(&delta["new"]);
        assert!(
            errors.contains(&format!("{user}:2")),
            "{typescript:?} {delta}"
        );
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn an_apply_names_the_errors_where_the_changed_component_is_used() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let card = "packages/ui/src/Card.svelte";
    let page = "packages/ui/src/Page.svelte";
    fixture.write(card, "<script lang=\"ts\">\n  interface Props {\n    title: string;\n  }\n  let { title }: Props = $props();\n</script>\n\n<p>{title}</p>\n");
    fixture.write(page, "<script lang=\"ts\">\n  import Card from \"./Card.svelte\";\n</script>\n\n<Card title=\"a\" />\n");

    let delta = replaced(
        &fixture,
        "Props",
        card,
        "interface Props {\n    title: number;\n  }",
    );

    assert_eq!(lines_of(&delta["new"]), [format!("{page}:5")], "{delta}");
    assert_eq!(delta["users"], json!([page]));

    // By way of a script that gives it on.
    let barrel = "packages/ui/src/card/index.ts";
    fixture.write(
        barrel,
        "export { default as Card } from \"../Card.svelte\";\n",
    );
    let other = "packages/ui/src/Other.svelte";
    fixture.write(other, "<script lang=\"ts\">\n  import { Card } from \"./card\";\n</script>\n\n<Card title={1} />\n");
    let delta = replaced(
        &fixture,
        "Props",
        card,
        "interface Props {\n    title: string;\n  }",
    );
    assert_eq!(lines_of(&delta["new"]), [format!("{other}:5")], "{delta}");
    assert_eq!(delta["users"], json!([other, page, barrel]));
}

/// Whoever makes a value of a type names the type, and need not name the member that has changed.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn an_apply_follows_a_change_to_who_can_see_it() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let user = "packages/api/src/user.ts";
    let text = "export interface User {\n  name: string;\n  age?: number;\n}\nconst first = () => 1;\nexport const second = () => first();\nexport default { first };\n";
    fixture.write(user, text);
    let made = "packages/api/src/made.ts";
    fixture.write(made, "import { type User, second } from \"./user\";\nexport const user: User = { name: \"a\" };\nexport const two: number = second();\n");
    // They only hold the word, and the server knows that.
    for index in 0..25 {
        let file = format!("packages/ui/src/Word{index}.svelte");
        fixture.write(
            &file,
            "<script lang=\"ts\">\n  let age = 1;\n</script>\n\n<p>{age}</p>\n",
        );
    }

    let delta = replaced(&fixture, "User/age", user, "age: number;");
    assert_eq!(lines_of(&delta["new"]), [format!("{made}:2")], "{delta}");
    assert_eq!(
        (&delta["users"], &delta["moreUsers"]),
        (&json!([made]), &json!(0))
    );

    let delta = replaced(&fixture, "/first", user, "first = () => \"a\"");
    assert_eq!(lines_of(&delta["new"]), [format!("{made}:3")], "{delta}");
    // Who takes it from the default export is not known.
    assert_eq!(delta["reason"], "users_not_all_known");

    // The missing bracket is told, although tsserver places it outside of the file.
    let last = "packages/api/src/last.ts";
    fixture.write(last, "export function last() {\n  return 1;\n}\n");
    let delta = replaced(
        &fixture,
        "last",
        last,
        "export function last() {\n  return 1;",
    );
    let messages = delta["new"].to_string();
    assert!(messages.contains("'}' expected"), "{delta}");
}

/// typescript-language-server publishes them some time later, and does not say of which text.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn diagnostics_of_a_script_are_those_of_its_present_text() {
    let fixture = Fixture::new(TypeScript::Six { plugin: false });
    let diagnostics = ["diagnostics", "--file", USE];
    let answer = fixture.scia(&diagnostics);
    assert_eq!(answer["result"]["freshness"], "fresh", "{answer}");
    assert_eq!(answer["result"]["items"], json!([]));

    fixture.write(USE, "// é\nexport const made: number = /* é */ \"a\";\n");
    let answer = fixture.scia(&diagnostics);
    let expected = json!([{
        "file": USE, "line": 2, "column": 14, "endLine": 2, "endColumn": 18,
        "severity": "error", "code": 2322, "source": "typescript",
        "message": "Type 'string' is not assignable to type 'number'.",
    }]);
    assert_eq!(answer["result"]["items"], expected, "{answer}");
    assert_eq!(answer["result"]["freshness"], "fresh");
}

/// The Svelte server ends an interface before its last bracket.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_definition_in_a_component_is_replaced_as_a_whole() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let card = "packages/ui/src/Card.svelte";
    let definitions = [
        ("Shape", "export interface Shape {\n    side: number;\n  }"),
        ("Props", "interface Props {\n    title: \"}\"; // }\n  }"),
        ("Empty", "interface Empty {}"),
        ("Box", "class Box {\n    size = 1;\n  }"),
        (
            "show",
            "function show(props: Props) {\n    return props;\n  }",
        ),
    ];
    let [shape, rest @ ..] = definitions.map(|(_, text)| text);
    let rest = rest.join("\n  ");
    let text = format!(
        "<script module lang=\"ts\">\n  {shape}\n</script>\n\n<script lang=\"ts\">\n  {rest}\n  let {{ title }}: Props = $props();\n</script>\n"
    );
    fixture.write(card, &text);

    for (name, whole) in definitions {
        let read = fixture.scia(&["read", name, "--file", card]);
        assert_eq!(read["result"]["source"], whole, "{read}");
    }
}

/// What a deletion is refused with.
#[track_caller]
fn not_deleted(fixture: &Fixture, symbol: &str, file: &str) -> (String, Value) {
    let delete = ["delete", symbol, "--file", file, "--timeout", "2m"];
    let answer = fixture.run(&delete);
    let answer: Value = serde_json::from_slice(&answer.stdout).unwrap();
    assert_eq!(answer["ok"], false, "{symbol}: {answer}");
    let error = &answer["error"];
    (error["code"].as_str().unwrap().to_owned(), error.clone())
}

/// `file:line` of the lines that a refusal lists.
fn mentioned(fixture: &Fixture, symbol: &str, file: &str) -> Vec<String> {
    let (code, error) = not_deleted(fixture, symbol, file);
    assert_eq!(code, "still_mentioned", "{symbol}: {error}");
    lines_of(&error["data"]["mentions"])
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn an_unused_definition_of_a_script_is_deleted_with_its_comment() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let tools = "packages/api/src/tools.ts";
        let kept = "export const used = 1;\n";
        let deleted = [
            (
                "arrow",
                "/** Adds. */\nexport const arrow = (a: number) => {\n  return a + 1;\n};\n",
            ),
            // It mentions and calls itself.
            (
                "anew",
                "/**\n * See {@link anew}.\n */\n// eslint-disable-next-line no-empty\nexport function anew(): void {\n  anew();\n}\n",
            ),
            ("Shape", "export type Shape = {\n  side: number;\n};\n"),
            ("Side", "export interface Side {\n  side: number;\n}\n"),
            ("Kind", "export enum Kind {\n  One,\n}\n"),
            ("Box", "export class Box {\n  side = 1;\n  grow() {}\n}\n"),
            ("words", "const words = [\"a\", \"b\"]\n"),
        ];
        let texts = deleted.map(|(_, text)| text);
        fixture.write(tools, &format!("{kept}\n{}", texts.join("\n")));
        let user = "import { used } from \"../../api/src/tools\";\nexport const more = used;\n";
        fixture.write("packages/ui/src/more.ts", user);
        for (at, (symbol, _)) in deleted.iter().enumerate() {
            let preview = fixture.scia(&["delete", symbol, "--file", tools]);
            assert_eq!(preview["meta"]["completeness"], "unknown", "{preview}");
            assert!(warnings(&preview).contains(&"delete_scope"), "{preview}");
            let id = preview["result"]["previewId"].as_str().unwrap();
            fixture.scia(&["apply", id]);
            let left = texts[at + 1..].join("\n");
            let gap = if left.is_empty() { "" } else { "\n" };
            assert_eq!(
                fixture.text(tools),
                format!("{kept}{gap}{left}"),
                "{symbol}"
            );
        }
    }
}

/// The server lists none of these uses.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_a_script_may_still_use_is_shown_before_it_is_deleted() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let tools = "packages/api/src/tools.ts";
        fixture.write(
            tools,
            "export function start() {}\nexport function byName() {}\nexport function typed() {}\nfunction hidden() {}\nexport class Port {\n  send() {}\n  close() {}\n  private own() {}\n  private inner() {}\n}\nexport const table = 1;\n",
        );
        fixture.write(
            "packages/ui/src/any.ts",
            "import * as tools from \"../../api/src/tools\";\nconst all: any = tools;\nall.start();\nexport const name = \"byName\";\ntools.typed();\n// hidden, and own\n",
        );
        let any = |line: u32| format!("packages/ui/src/any.ts:{line}");
        // The second line gives everything to a value without a type.
        assert_eq!(mentioned(&fixture, "start", tools), [any(2), any(3)]);
        assert_eq!(mentioned(&fixture, "byName", tools), [any(2), any(4)]);
        assert_eq!(mentioned(&fixture, "table", tools), [any(2)]);
        let (code, error) = not_deleted(&fixture, "typed", tools);
        assert_eq!(code, "still_used", "{error}");
        assert_eq!(lines_of(&error["data"]["uses"]), [any(5)]);

        // An object of the same shape: no server connects the two.
        let port = "import { Port } from \"../../api/src/tools\";\nconst send = (port: { send(): void }) => port.send();\nsend(new Port());\n";
        fixture.write("packages/ui/src/port.ts", port);
        let lines = ["packages/ui/src/port.ts:2", "packages/ui/src/port.ts:3"];
        assert_eq!(mentioned(&fixture, "Port/send", tools), lines);

        // What is only declared private can be reached so.
        let inner = "import { Port } from \"../../api/src/tools\";\nnew Port()[\"inner\"]();\n";
        fixture.write("packages/ui/src/inner.ts", inner);
        let line = ["packages/ui/src/inner.ts:2"];
        assert_eq!(mentioned(&fixture, "Port/inner", tools), line);

        for symbol in ["hidden", "Port/close"] {
            fixture.scia(&["delete", symbol, "--file", tools]);
        }
        let checked = ["delete", "start", "--file", tools, "--mentions-checked"];
        let preview = fixture.scia(&checked);
        let id = preview["result"]["previewId"].as_str().unwrap();
        fixture.scia(&["apply", id]);
        assert!(!fixture.text(tools).contains("start"));
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_is_used_out_of_sight_of_a_script_is_not_deleted() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let page = "packages/ui/src/routes/+page.ts";
    fixture.write(
        page,
        "export const load = () => ({});\nfunction rest() {}\n",
    );
    // A test alone does not load it.
    fixture.write(
        "packages/ui/src/routes/page.test.ts",
        "import \"./+page\";\n",
    );
    let given_on = "packages/ui/src/lib/parts.ts";
    fixture.write(given_on, "export const part = 1;\n");
    fixture.write(
        "packages/ui/src/lib/index.ts",
        "export * from \"./parts\";\n",
    );
    let forms = "packages/ui/src/lib/forms.ts";
    let text = "export const kept = 1;\nconst one = 1, two = 2;\nconst { left } = { left: 1 };\nconst made = new Map();\nexport default function main() {}\n@mark\nclass Marked {}\nclass Child extends Map {\n  onOpen() {}\n}\nclass Plain {\n  toJSON() {}\n  size = 1;\n}\nclass Counted {\n  static all = new Map();\n}\nnamespace Inner {\n  export const inside = 1;\n}\nfunction mark(...all: unknown[]): any {}\n@mark\nclass Component {\n  onInit() {}\n}\nfunction over(a: string): void;\nfunction over(a: unknown) {}\ntype Pair = 1;\nconst Pair = 1;\nconst list = [1]\nfunction between() {}\n[2].forEach(over);\nclass Generic<T extends string> {\n  lonely() {}\n}\nexport { Component, Generic };\n";
    fixture.write(forms, text);
    fixture.write(
        "packages/ui/src/lib/kept.ts",
        "import { kept } from \"./forms\";\nkept;\n",
    );
    fixture.write("packages/ui/src/global.d.ts", "interface Shared {}\n");
    fixture.write("packages/ui/src/page.js", "function clicked() {}\n");
    let card = "packages/ui/src/Card.svelte";
    fixture.write(
        card,
        "<script lang=\"ts\">\n  export function focus() {}\n</script>\n",
    );
    for (symbol, file, reason) in [
        ("load", page, "apart from tests no import"),
        ("part", given_on, "lib/index.ts gives on all"),
        ("one", forms, "together with others"),
        ("left", forms, "together with others"),
        ("made", forms, "a part of it is computed"),
        ("main", forms, "the default export"),
        ("Marked", forms, "a decorator"),
        ("Child/onOpen", forms, "Child extends another class"),
        ("Plain/toJSON", forms, "the language itself"),
        ("Plain/size", forms, "of the kind field"),
        ("Counted", forms, "a part of it is computed"),
        ("Component/onInit", forms, "a decorator of Component"),
        ("between", forms, "no `;`"),
        ("Inner/inside", forms, "Inner needs it"),
        ("Shared", "packages/ui/src/global.d.ts", "only declares"),
        ("focus", card, "a component exports it"),
    ] {
        let (code, error) = not_deleted(&fixture, symbol, file);
        assert_eq!(code, "delete_refused", "{symbol}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(reason), "{symbol}: {message}");
    }
    let pair = ["delete", "Pair", "--file", forms, "--kind", "constant"];
    let pair: Value = serde_json::from_slice(&fixture.run(&pair).stdout).unwrap();
    assert_eq!(pair["error"]["code"], "delete_refused", "{pair}");
    fixture.scia(&["delete", "rest", "--file", page]);
    fixture.scia(&["delete", "Generic/lonely", "--file", forms]);
    // Once somebody imports the index, its files are parts of a program.
    let user = "import { kept } from \"./lib\";\n";
    fixture.write("packages/ui/src/user.ts", user);
    // Without its last export the file is no module, and the index could not give it on.
    let index = "packages/ui/src/lib/index.ts:1";
    assert_eq!(mentioned(&fixture, "part", given_on), [index]);
    // What looks like an extension is a part of the name.
    let handler = "packages/ui/src/handlers/user.handler.ts";
    fixture.write(handler, "export const handle = 1;\n");
    let loader = "export const load = (name: string) => import(`./handlers/${name}.handler`);\n";
    fixture.write("packages/ui/src/loader.ts", loader);
    let loader = "packages/ui/src/loader.ts:1";
    assert_eq!(mentioned(&fixture, "handle", handler), [loader]);
    fixture.write(given_on, "export const part = 1;\nexport const more = 1;\n");
    fixture.scia(&["delete", "part", "--file", given_on]);
}

/// What an alias or the name of a package stands for only the server knows.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn who_takes_a_whole_script_is_found_behind_an_alias() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let tsconfig = TSCONFIG.replace(
            "\"noEmit\": true",
            "\"noEmit\": true, \"paths\": {\"parts/*\": [\"./src/widgets/*\"]}",
        );
        fixture.write("packages/ui/tsconfig.json", &tsconfig);
        let widget = "packages/ui/src/widgets/button.ts";
        fixture.write(widget, "export const lonely = 1;\n");
        let debug = "packages/ui/src/debug.ts";
        fixture.write(debug, "export const lonely = 1;\n");
        fixture.write("packages/ui/node_modules/debug/index.d.ts", "export {};\n");
        fixture.write(
            "packages/api/package.json",
            "{\"name\": \"@m/api\", \"types\": \"src/index.ts\"}\n",
        );
        let entry = "packages/api/src/index.ts";
        fixture.write(entry, "export const lonely = 1;\n");
        let modules = fixture.path("mono/packages/ui/node_modules/@m");
        std::fs::create_dir(&modules).unwrap();
        std::os::unix::fs::symlink(fixture.path("mono/packages/api"), modules.join("api")).unwrap();
        fixture.write(
            "packages/ui/src/whole.ts",
            "import * as button from \"parts/button\";\nimport * as api from \"@m/api\";\nimport * as debug from \"debug\";\nObject.values(button);\nObject.values(api);\nObject.values(debug);\n",
        );
        let whole = |line: u32| [format!("packages/ui/src/whole.ts:{line}")];
        assert_eq!(mentioned(&fixture, "lonely", widget), whole(4));
        let named = "packages/api/package.json:1".to_owned();
        let lines = [vec![named], whole(5).to_vec()].concat();
        assert_eq!(mentioned(&fixture, "lonely", entry), lines);
        // The package of this name is another module.
        let (code, error) = not_deleted(&fixture, "lonely", debug);
        assert_eq!(code, "delete_refused", "{error}");

        fixture.write(
            "packages/ui/src/glob.ts",
            "export const all = (import.meta as any).glob;\nimport.meta.glob(\"./widgets/*.ts\");\n",
        );
        let lines = [
            vec!["packages/ui/src/glob.ts:2".to_owned()],
            whole(4).to_vec(),
        ]
        .concat();
        assert_eq!(mentioned(&fixture, "lonely", widget), lines);
    }
}

/// Another package is given the declarations that were built, and the server takes them for other symbols.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_use_of_the_built_copy_is_shown() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let package = "{\"name\": \"@m/api\", \"types\": \"dist/index.d.ts\"}\n";
        fixture.write("packages/api/package.json", package);
        let tools = "packages/api/src/tools.ts";
        fixture.write(
            tools,
            "export function lonely() {}\nexport const other = 1;\n",
        );
        fixture.write("packages/api/src/index.ts", "export * from \"./tools\";\n");
        fixture.write(
            "packages/api/dist/index.d.ts",
            "export * from \"./tools\";\n",
        );
        fixture.write(
            "packages/api/dist/tools.d.ts",
            "export declare function lonely(): void;\nexport declare const other = 1;\n",
        );
        let modules = fixture.path("mono/packages/ui/node_modules/@m");
        std::fs::create_dir(&modules).unwrap();
        std::os::unix::fs::symlink(fixture.path("mono/packages/api"), modules.join("api")).unwrap();
        let user = "packages/ui/src/built.ts";
        fixture.write(user, "import { lonely } from \"@m/api\";\nlonely();\n");
        assert_eq!(mentioned(&fixture, "lonely", tools), [format!("{user}:1")]);
        let rename = fixture.scia(&["rename", "lonely", "alone", "--file", tools]);
        let told = rename["meta"]["warnings"].to_string();
        assert!(told.contains(&format!("{user}:1")), "{rename}");
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_definition_in_a_component_is_deleted() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let card = "packages/ui/src/Card.svelte";
    let head = "<script lang=\"ts\">\n  let shown = $state(1);\n";
    let text = format!(
        "{head}  function click() {{}}\n  function named() {{}}\n\n  // Kept.\n  function lonely() {{\n    shown = 2;\n  }}\n</script>\n\n<button onclick={{click}} title=\"named\">{{shown}}</button>\n"
    );
    fixture.write(card, &text);
    let (code, error) = not_deleted(&fixture, "click", card);
    assert_eq!(code, "still_used", "{error}");
    assert_eq!(mentioned(&fixture, "named", card), [format!("{card}:12")]);
    let preview = fixture.scia(&["delete", "lonely", "--file", card]);
    let id = preview["result"]["previewId"].as_str().unwrap();
    fixture.scia(&["apply", id]);
    let lonely = "  function lonely() {\n    shown = 2;\n  }\n";
    assert_eq!(fixture.text(card), text.replace(lonely, ""));
}

/// Why the answer cannot be trusted with a component.
fn told_of_others(answer: &Value) -> String {
    let mut told = answer["meta"]["warnings"].as_array().unwrap().iter();
    let told = told.find(|one| one["code"] == "other_languages");
    told.map_or_else(String::new, |one| {
        one["message"].as_str().unwrap().to_owned()
    })
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_component_without_types_is_pointed_to() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let untyped = "packages/ui/src/Untyped.svelte";
    let text = "<script>\n  let { service } = $props();\n  service.create(\"a\");\n</script>\n";
    fixture.write(untyped, text);

    let uses = fixture.scia(&["refs", "UserService/create", "--file", SERVICE]);

    let told = told_of_others(&uses);
    assert!(told.contains(untyped), "{uses}");
    assert_ne!(uses["result"]["searched"]["whole"], true, "{uses}");
}

/// That the server reads a component does not mean that it knows the type of everything there, and a rename is written.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_does_not_trust_what_the_server_makes_of_a_component() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let any = "packages/ui/src/Any.svelte";
    let text = "<script lang=\"ts\">\n  let { service }: any = $props();\n  service.create(\"a\");\n</script>\n";
    fixture.write(any, text);

    let uses = fixture.scia(&["refs", "UserService/create", "--file", SERVICE]);
    assert_eq!(
        uses["result"]["searched"]["components"]["files"],
        json!([any]),
        "{uses}"
    );
    let calls = fixture.scia(&["calls", "UserService/create", "--file", SERVICE]);
    assert_eq!(
        calls["result"]["searched"]["components"]["files"],
        json!([any]),
        "{calls}"
    );

    let rename = ["rename", "UserService/create", "make", "--file", SERVICE];
    let rename = fixture.scia(&rename);
    let id = rename["result"]["previewId"].as_str().unwrap();
    assert!(id.ends_with("-unchecked"), "{rename}");
    let told = rename["meta"]["warnings"].to_string();
    assert!(told.contains(&format!("{any}:3")), "{rename}");
}

/// That all was read is told only where no use can be missing in silence.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn files_of_a_project_without_the_definition_are_pointed_to() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let port = "packages/ui/src/port.ts";
    let text = "export interface Port {\n  send(): void;\n}\nexport class Tcp implements Port {\n  send() {}\n}\n";
    fixture.write(port, text);
    let whole = |arguments: &[&str]| -> bool {
        let answer = fixture.scia(arguments);
        answer["result"]["searched"]["whole"] == true
    };
    assert!(whole(&["refs", "Tcp/send"]));
    // A position may be that of a use, and the project of a use says nothing of the others.
    assert!(!whole(&["refs", "--file", port, "--position", "5:3"]));
    assert!(!whole(&["calls", "Tcp/send"]));

    // It imports the interface alone, so its project knows nothing of the class.
    fixture.write("packages/ui/src/port.ts", "import type { Port } from \"./types\";\nexport class Tcp implements Port {\n  send() {}\n}\n");
    fixture.write(
        "packages/ui/src/types.ts",
        "export interface Port {\n  send(): void;\n}\n",
    );
    let outside = "packages/tool/run.ts";
    fixture.write(outside, "import type { Port } from \"../ui/src/types\";\nexport const run = (port: Port) => port.send();\n");
    let answer = fixture.scia(&["refs", "Tcp/send"]);
    let outside_the_project = &answer["result"]["searched"]["outside"]["files"];
    assert_eq!(*outside_the_project, json!([outside]), "{answer}");
}

/// The server takes the built declaration for another method.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_of_a_built_copy_are_pointed_to() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    fixture.write(
        "packages/api/package.json",
        "{\"name\": \"@m/api\", \"types\": \"dist/service.d.ts\"}\n",
    );
    let copy = "export declare class UserService {\n  create(name: string): string;\n}\n";
    fixture.write("packages/api/dist/service.d.ts", copy);
    let modules = fixture.path("mono/packages/ui/node_modules/@m");
    std::fs::create_dir(&modules).unwrap();
    std::os::unix::fs::symlink(fixture.path("mono/packages/api"), modules.join("api")).unwrap();
    let script = "import { UserService } from \"@m/api\";\nnew UserService().create(\"b\");\n";
    fixture.write("packages/ui/src/built.ts", script);
    let refs = ["refs", "UserService/create", "--file", SERVICE];
    let uses = fixture.scia(&refs);
    assert_ne!(uses["result"]["searched"]["whole"], true, "{uses}");

    let built = "packages/ui/src/Built.svelte";
    let text = "<script lang=\"ts\">\n  import { UserService } from \"@m/api\";\n  new UserService().create(\"b\");\n</script>\n";
    fixture.write(built, text);

    let uses = fixture.scia(&["refs", "UserService/create", "--file", SERVICE]);
    let told = told_of_others(&uses);
    assert!(told.contains(built), "{uses}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_file_that_another_project_includes_does_not_stand_for_its_own() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    fixture.write("packages/admin/tsconfig.json", TSCONFIG);
    let main = "import { made } from \"../../ui/src/use\";\nimport { UserService } from \"../../api/src/service\";\nnew UserService().create(made);\n";
    fixture.write("packages/admin/src/main.ts", main);

    let found = fixture.places(&["refs", "UserService/create", "--file", SERVICE]);

    assert!(found.contains(&format!("{APP}:4")), "{found:?}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_rename_does_not_advise_a_plugin_that_works() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    // The plugin cannot parse it, and the server then knows no use in it.
    let text = "packages/ui/src/Broken.svelte";
    fixture.write(text, "{#if true}<p>{greet}</p>\n");

    let preview = fixture.scia(&["rename", "greet", "welcome", "--file", SERVICE]);

    let told = preview["meta"]["warnings"].as_array().unwrap();
    let told = told.iter().find(|one| one["code"] == "still_mentioned");
    let message = told.unwrap()["message"].as_str().unwrap();
    assert!(message.contains(&format!("{text}:1")), "{message}");
    assert!(!message.contains("typescript-svelte-plugin"), "{message}");
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn doctor_tells_what_keeps_the_server_from_reading_components() {
    let problems = |fixture: &Fixture| -> Vec<String> {
        let doctor = fixture.scia(&["doctor"]);
        assert_eq!(doctor["result"]["ready"], true, "{doctor}");
        let problems = doctor["result"]["problems"].as_array().unwrap().iter();
        problems
            .map(|problem| problem["code"].as_str().unwrap().to_owned())
            .collect()
    };
    let lacking = Fixture::new(TypeScript::Six { plugin: false });
    assert_eq!(problems(&lacking), ["svelte_plugin_missing"]);
    // A project may name the plugin itself.
    let named = TSCONFIG.replace(
        "\"strict\": true",
        "\"plugins\": [{\"name\": \"typescript-svelte-plugin\"}]",
    );
    lacking.write("packages/ui/tsconfig.json", &named);
    assert_eq!(problems(&lacking), [""; 0]);

    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    assert_eq!(problems(&fixture), [""; 0]);
    std::fs::remove_file(fixture.path("mono/packages/ui/node_modules/svelte")).unwrap();
    assert_eq!(problems(&fixture), ["svelte_not_installed"]);
}

/// The server lists no use through a value without a type. It says so only when it is asked about the place.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_through_a_value_without_a_type_are_told() {
    // Each line with whether it may be a use.
    let lines = [
        ("import { lost } from \"./missing\";", false),
        ("import { create } from \"./missing\";", true),
        ("import { type create as b1 } from \"./missing\";", true),
        ("import type create from \"./missing\";", true),
        ("import { default as create } from \"./missing\";", true),
        ("export { create } from \"./missing\";", true),
        ("import * as ns from \"./missing\";", false),
        ("declare const a: any; let v;", false),
        ("declare const r: Record<string, () => void>;", false),
        ("class Other { create() {} }", false),
        ("new Other().create();", false),
        ("r.create();", false),
        ("// a.create();", false),
        ("// import { create } from \"./missing\";", false),
        ("const s = \"a.create\";", false),
        ("const o = { create: 1, a };", false),
        ("function g(a: any, create: any) {}", false),
        ("const h = ({ create }: { create: any }) => 1;", false),
        ("a?.create();", true),
        ("a!.create--;", true),
        ("a.", false),
        ("  create();", true),
        ("a /* x */ . /* y */ create();", true),
        ("a. // create", false),
        ("  create();", true),
        ("lost().create();", true),
        ("ns.create();", true),
        ("let n: ns.create;", true),
        ("const t = `// ${a.create()}`;", true),
        ("[\"see // here\", a.create()];", true),
        ("/* c */ a.create();", true),
        ("const { create: b } = a;", true),
        ("const { x = \"{\", create: c } = a;", true),
        ("const f = ({ create }: any) => 1;", true),
        ("({ create: v } = a);", true),
        ("lost({ create: a });", false),
        ("new Other().create(); a.create();", true),
        ("JSON.parse(\"\").create();", true),
    ];
    let file = "packages/ui/src/untyped.ts";
    let text: Vec<&str> = lines.iter().map(|(line, _)| *line).collect();
    let numbered = lines.iter().zip(1..).filter(|((_, may), _)| *may);
    let expected: Vec<String> = numbered
        .map(|((line, _), number)| format!("{file}:{number}  {}", line.trim()))
        .collect();
    let told = |answer: &Value, code: &str| -> Vec<String> {
        let mut told = answer["meta"]["warnings"].as_array().unwrap().iter();
        let told = told.find(|one| one["code"] == code);
        let message = told.map_or("", |one| one["message"].as_str().unwrap());
        message.lines().skip(1).map(str::to_owned).collect()
    };
    for version in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(version);
        fixture.write(file, &(text.join("\n") + "\n"));
        let uses = fixture.scia(&["refs", "UserService/create", "--file", SERVICE]);
        // A warning shows 20 lines.
        let shown = told(&uses, "unresolved_uses");
        assert_eq!(shown[..20], expected[..20], "{uses}");
        assert_eq!(shown.len(), 21, "{uses}");
        let more = format!(
            "and {} more: `refs --all` lists them all, `refs --in PATH` those of one file or directory",
            expected.len() - 20
        );
        assert_eq!(shown[20], more);
        let all = ["refs", "UserService/create", "--file", SERVICE, "--all"];
        assert_eq!(told(&fixture.scia(&all), "unresolved_uses"), expected);

        let rename = ["rename", "UserService/create", "make", "--file", SERVICE];
        let rename = fixture.scia(&rename);
        let id = rename["result"]["previewId"].as_str().unwrap();
        assert!(id.ends_with("-unchecked"), "{rename}");
        assert!(!told(&rename, "still_mentioned").is_empty(), "{rename}");
    }
}

/// The server begins the name of a private member at its `#`.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_symbol_may_stand_beside_the_position_of_a_private_member() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let file = "packages/ui/src/hidden.ts";
    let text = "export class Safe {\n  #code = 1;\n  open() {\n    return this.#code;\n  }\n}\nexport const code = 2;\n";
    fixture.write(file, text);
    let error = |symbol: &str, at: &str| {
        let output = fixture.run(&["refs", symbol, "--file", file, "--position", at]);
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        answer["error"]["code"].clone()
    };
    for at in ["2:3", "4:17", "4:18"] {
        assert_eq!(error("Safe/#code", at), json!(null), "{at}");
    }
    assert_eq!(error("Safe/#code", "7:14"), "position_mismatch");
    assert_eq!(error("Safe/open", "4:18"), "position_mismatch");
}

/// These have a container, and a value without a type may still have them. A constructor is called by the name of its class.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn whatever_can_be_a_member_is_looked_for_in_values_without_a_type() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let file = "packages/ui/src/members.ts";
    let text = "export enum Level { Low }\nexport namespace Space { export function run() {} }\n\
        export function hook() {\n  function reload() {}\n  return { reload };\n}\n\
        export type Job = { state: string };\nexport class Tool { constructor() {} }\n";
    fixture.write(file, text);
    let uses = "declare const a: any;\na.Low;\na.run();\na.reload();\na.state;\nnew a.Tool();\n";
    fixture.write("packages/ui/src/untyped.ts", uses);
    for (symbol, line) in [("Level/Low", 2), ("Space/run", 3), ("Tool/constructor", 6)] {
        let uses = fixture.scia(&["refs", symbol, "--file", file]);
        let place = format!("packages/ui/src/untyped.ts:{line}  ");
        assert!(
            uses["meta"].to_string().contains(&place),
            "{symbol}: {uses}"
        );
    }
    for (at, line) in [("4:12", 4), ("7:21", 5)] {
        let uses = fixture.scia(&["refs", "--file", file, "--position", at]);
        let place = format!("packages/ui/src/untyped.ts:{line}  ");
        assert!(uses["meta"].to_string().contains(&place), "{at}: {uses}");
    }
}

/// A use that the server lists in a component says nothing of the others there.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_component_with_a_known_use_may_have_others() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let mixed = "packages/ui/src/Mixed.svelte";
    let text = |script: &str| {
        format!(
            "<script{script}>\n  import {{ UserService }} from \"../../api/src/service\";\n  const typed = new UserService(); let other = JSON.parse(\"\");\n  /* я𝒳 */ typed.create(\"a\");\n  other.create(\"b\");\n</script>\n"
        )
    };
    fixture.write(mixed, &text(" lang=\"ts\""));
    let rename = ["rename", "UserService/create", "make", "--file", SERVICE];
    let rename = fixture.scia(&rename);
    let told = rename["meta"]["warnings"].to_string();
    assert!(told.contains(&format!("{mixed}:5  ")), "{rename}");
    assert!(!told.contains(&format!("{mixed}:4  ")), "{rename}");
    let id = rename["result"]["previewId"].as_str().unwrap();
    assert!(id.ends_with("-unchecked"), "{rename}");

    fixture.write(mixed, &text(""));
    let uses = fixture.scia(&["refs", "UserService/create", "--file", SERVICE]);
    let told = uses["meta"]["warnings"].to_string();
    assert!(told.contains(&format!("{mixed}:5  ")), "{uses}");
}

/// The server keeps 128 files open and forgets the uses in a closed one of no project.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn uses_in_many_files_of_no_project_are_not_lost_the_second_time() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    for index in 0..90 {
        let file = format!("packages/ui/src/any{index:03}.ts");
        fixture.write(
            &file,
            "declare const a: any;\nexport const b = a.create();\n",
        );
    }
    let text = fixture.text(TEST);
    for index in 0..60 {
        fixture.write(&format!("packages/api/tests/more{index:03}.test.ts"), &text);
    }
    let create = ["refs", "UserService/create", "--file", SERVICE, "--all"];
    let first = fixture.places(&create);
    assert!(first.len() >= 60, "{first:?}");
    for _ in 0..3 {
        assert_eq!(fixture.places(&create), first);
    }
}

#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_change_tells_which_uses_it_has_forgotten() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        // Its server lists no use in a component.
        let plugin = typescript != TypeScript::Seven;
        let git = |arguments: &[&str]| {
            let author = ["-c", "user.name=t", "-c", "user.email=t@example.org"];
            let mut git = Command::new("git");
            let git = git.args(author).args(["-c", "commit.gpgsign=false"]);
            let ended = git.args(arguments).current_dir(fixture.path("mono"));
            assert!(ended.status().unwrap().success());
        };
        let commit = || {
            git(&["add", "."]);
            git(&["commit", "--quiet", "-m", "x"]);
        };
        git(&["init", "--quiet"]);
        commit();
        let left = || {
            let answer = fixture.scia(&["changes"]);
            let list = |name: &str| answer["result"][name].as_array().unwrap().clone();
            let changes = list("definitions").into_iter();
            let changes =
                changes.map(|one| format!("{} {}", one["path"], one["change"]).replace('"', ""));
            let lines = list("items").into_iter();
            let lines =
                lines.map(|item| format!("{}:{}", item["file"].as_str().unwrap(), item["line"]));
            (changes.collect::<Vec<_>>(), lines.collect::<Vec<_>>())
        };
        let service = fixture.text(SERVICE);

        // Two parameters, and one call that has followed.
        fixture.write(
            SERVICE,
            &service.replace(
                "create(name: string)",
                "create(name: string, again: boolean)",
            ),
        );
        fixture.write(
            USE,
            &fixture
                .text(USE)
                .replace("create(\"ui\")", "create(\"ui\", true)"),
        );
        let (changes, lines) = left();
        assert_eq!(changes, ["UserService/create changed"], "{typescript:?}");
        let in_component = [format!("{APP}:4"), format!("{APP}:6")];
        let own = vec![format!("{TEST}:2")];
        let all = if plugin {
            [own, in_component.to_vec()].concat()
        } else {
            own
        };
        assert_eq!(sorted(lines), sorted(all), "{typescript:?}");

        // A method that is gone, and a class that is.
        fixture.write(SERVICE, &service.replace("create(", "make("));
        let (changes, lines) = left();
        assert_eq!(changes, ["UserService/create removed"]);
        let all = [
            format!("{TEST}:2"),
            format!("{USE}:2"),
            format!("{APP}:4"),
            format!("{APP}:6"),
        ];
        assert_eq!(sorted(lines), sorted(all.to_vec()), "{typescript:?}");
        fixture.write(
            SERVICE,
            &service.replace("class UserService", "class Users"),
        );
        let (changes, lines) = left();
        assert_eq!(
            changes,
            ["UserService removed", "UserService/create removed"]
        );
        for (file, line) in [(TEST, 1), (USE, 1), (APP, 2)] {
            assert!(
                lines.contains(&format!("{file}:{line}")),
                "{typescript:?} {lines:?}"
            );
        }
        assert!(
            !lines.iter().any(|line| line.contains("built")),
            "{lines:?}"
        );

        fixture.write(SERVICE, &service);
        let beside = |name: &str| SERVICE.replace("service.ts", name);
        let (opts, uses) = (beside("opts.ts"), beside("draw.ts"));
        const OPTS: &str = "export interface Opts { title: string; size: number }\nexport function draw(opts: Opts) {}\nexport default function make() {}\n";
        fixture.write(&opts, OPTS);
        fixture.write(
            &uses,
            "import make, { draw } from './opts'\nconst size = 1\ndraw({ title: 'a', size })\ndraw({ title: ':(', size: 2 })\n// import the thing here\nmake()\n",
        );
        commit();
        // Which types those objects have the server does not say, so the answer does.
        fixture.write(&opts, &OPTS.replace("; size: number", ""));
        let answer = fixture.scia(&["changes"]);
        let gone = &answer["result"]["definitions"][0];
        assert_eq!(
            (&gone["path"], &gone["partial"]),
            (&json!("Opts/size"), &json!(true))
        );
        let warning = answer["meta"]["warnings"].to_string();
        assert!(
            warning.contains("size: 2 objects or elements"),
            "{typescript:?} {answer}"
        );

        // Of what a component takes, and what a constructor makes a field.
        let card = "packages/ui/src/Card.svelte";
        let page = "packages/ui/src/Page.svelte";
        fixture.write(card, "<script lang=\"ts\">\n  let { wide, title }: { wide: boolean; title: string } = $props()\n</script>\n<b>{title}{wide}</b>\n");
        fixture.write(page, "<script lang=\"ts\">\n  import Card from './Card.svelte'\n</script>\n<Card wide title=\"a\" />\n");
        let own = beside("own.ts");
        fixture.write(&own, "export class Own {\n  constructor(private api: string, private b: string) {}\n  go() { return this.api + this.b }\n}\n");
        fixture.write(&opts, OPTS);
        commit();
        fixture.write(
            &own,
            &fixture.text(&own).replace("private api: string, ", ""),
        );
        let (changes, lines) = left();
        assert_eq!(changes, ["Own/constructor changed", "Own/api removed"]);
        assert_eq!(lines, [format!("{own}:3")], "{typescript:?}");
        git(&["checkout", "--quiet", "HEAD", "--", "."]);
        fixture.write(card, "<script lang=\"ts\">\n  let { title }: { title: string } = $props()\n</script>\n<b>{title}</b>\n");
        let answer = fixture.scia(&["changes"]);
        let gone = &answer["result"]["definitions"][0];
        assert_eq!(gone["path"], "wide", "{answer}");
        assert!(
            gone["left"] != 0 || gone["partial"] == true,
            "{typescript:?} {answer}"
        );
        git(&["checkout", "--quiet", "HEAD", "--", "."]);

        // The import finds no default any longer, and what is called by its name is unknown to the server.
        fixture.write(
            &opts,
            &OPTS.replace("default function make()", "function make(a: 1)"),
        );
        let (changes, lines) = left();
        assert_eq!(changes, ["make changed"]);
        assert_eq!(lines, [format!("{uses}:1")], "{typescript:?}");
        fixture.write(&opts, &OPTS.replace("make()", "make(a: 1)"));
        let (_, lines) = left();
        assert_eq!(lines, [format!("{uses}:6")], "{typescript:?}");
    }
}

/// Calls the plugin as OpenCode does, and prints how many parts the agent gets from each tool call: two with a reminder.
const OPENCODE: &str = r#"
const [server, directory] = process.argv.slice(1)
const plugin = (await import(server)).default
let after
await plugin.setup({
  location: { directory },
  tool: { hook: async (name, hook) => { if (name === "execute.after") after = hook } },
})
const parts = []
for (const [sessionID, tool, codemode] of JSON.parse(process.env.CALLS)) {
  const content = [{ type: "text", text: "src/lib.rs:3:pub fn only_rust() -> UserService {" }]
  const input = { command: "grep -rn only_rust src" }
  const event = { sessionID, tool, codemode, input, status: "completed", result: { content } }
  await after(event)
  if (event.result.content[0] !== content[0]) throw new Error("the output is lost")
  parts.push(event.result.content.length)
}
console.log(JSON.stringify(parts))
"#;

#[test]
#[ignore = "needs Node"]
fn the_plugin_of_opencode_reminds_and_never_costs_an_answer() {
    let directory = tempfile::tempdir().unwrap();
    let home = canonical(directory.path()).unwrap();
    std::fs::create_dir_all(home.join("project/src")).unwrap();
    std::fs::create_dir(home.join("programs")).unwrap();
    let (_, text) = FILES[2];
    std::fs::write(home.join("project/src/lib.rs"), text).unwrap();
    for arguments in [&["init", "--quiet"][..], &["add", "."]] {
        let mut git = Command::new("git");
        let git = git.args(arguments).current_dir(home.join("project"));
        assert!(git.status().unwrap().success());
    }
    let scia = home.join("programs/scia");
    let path = std::env::var("PATH").unwrap();
    let path = format!("{}:{path}", home.join("programs").display());
    let parts = |calls: Value| {
        let server = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/opencode-hint/server.js"
        );
        let output = Command::new("node")
            .args(["--input-type=module", "--eval", OPENCODE, server])
            .arg(home.join("project"))
            .env("CALLS", calls.to_string())
            .env("PATH", &path)
            .env("XDG_RUNTIME_DIR", &home)
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{told}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_scia"), &scia).unwrap();
    // A program of `execute` does not see the reminder, so it uses none up.
    let calls = json!([
        ["a", "shell", true],
        ["a", "shell", true],
        ["a", "shell", true],
        ["a", "shell", false],
        ["a", "read", false],
        ["b", "scia_refs", true],
        ["b", "shell", false],
    ]);
    assert_eq!(parts(calls), json!([1, 1, 1, 2, 1, 1, 1]));

    std::fs::remove_file(&scia).unwrap();
    for script in ["echo no JSON", "echo {}", "exit 1", "sleep 30; echo late"] {
        std::fs::write(&scia, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&scia, PermissionsExt::from_mode(0o755)).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            parts(json!([["c", "shell", false]])),
            json!([1]),
            "{script}"
        );
        assert!(started.elapsed().as_secs() < 15, "{script}");
    }
}

fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

/// No server lists a component among the symbols, and an agent asks for it as for any other definition.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_component_is_known_by_the_name_of_its_file() {
    for typescript in [TypeScript::Six { plugin: true }, TypeScript::Seven] {
        let fixture = Fixture::new(typescript);
        let file = |name: &str| format!("packages/ui/src/{name}");
        let button = file("Button.svelte");
        fixture.write(
            &button,
            "<script lang=\"ts\">\n  let { label }: { label: string } = $props();\n</script>\n\n<b>{label}</b>\n",
        );
        fixture.write(
            &file("Page.svelte"),
            "<script lang=\"ts\">\n  import Button from \"./Button.svelte\";\n</script>\n\n<Button label=\"a\" />\n",
        );
        fixture.write(
            &file("lazy.ts"),
            "export const button = () => import(\"./Button.svelte\");\nexport const data = import.meta.glob(\"./*.json\");\n",
        );

        let place = ["refs", "--file", &button, "--position", "1:1"];
        let uses = [file("Page.svelte:2"), file("Page.svelte:5")];
        assert_eq!(fixture.places(&place), uses);
        for named in [
            &["refs", "Button"][..],
            &["refs", "Button", "--file", &button],
            &["refs", "Button", "--kind", "file"],
            &["refs", "Button", "--kind", "component"],
            &["refs", "Button", "--file", &button, "--position", "1:1"],
        ] {
            assert_eq!(fixture.places(named), uses, "{named:?}");
            // The server names no use in a file that imports it when it runs.
            let told = fixture.scia(named)["meta"]["warnings"].to_string();
            assert!(told.contains(&file("lazy.ts:1  ")), "{told}");
            assert!(!told.contains(&file("lazy.ts:2  ")), "{told}");
        }
        assert_eq!(
            fixture.places(&["definition", "Button"]),
            [format!("{button}:1")]
        );
        let inspect = ["inspect", "Button", "--source", "--refs", "9"];
        let inspected = fixture.scia(&inspect);
        assert_eq!(inspected["result"]["target"]["kind"], "file");
        assert_eq!(inspected["result"]["refs"]["total"], 2, "{inspected}");
        let source = inspected["result"]["source"]["source"].as_str().unwrap();
        assert_eq!(source, fixture.text(&button));

        // Its file is no definition that an edit could take.
        let edit = fixture.run(&["delete", "Button"]);
        assert!(String::from_utf8_lossy(&edit.stdout).contains("symbol_not_found"));

        // Which of two is meant nobody knows, nor whether it is the class of that name.
        fixture.write("packages/ui/src/old/Button.svelte", "<b>old</b>\n");
        let two = fixture.run(&["refs", "Button"]);
        let two: Value = serde_json::from_slice(&two.stdout).unwrap();
        assert_eq!(two["error"]["code"], "ambiguous_symbol", "{two}");
        let files = two["error"]["data"]["candidates"].as_array().unwrap();
        let files: Vec<_> = files.iter().map(|one| &one["file"]).collect();
        assert_eq!(files, [&json!(button), &json!(file("old/Button.svelte"))]);
        assert_eq!(fixture.places(&["refs", "Button", "--file", &button]), uses);
        fixture.write(&file("UserService.svelte"), "<b>user</b>\n");
        let class = fixture.run(&["refs", "UserService", "--file", SERVICE]);
        assert!(class.status.success());
        let class = fixture.run(&["refs", "UserService"]);
        let class = String::from_utf8_lossy(&class.stdout).into_owned();
        assert!(class.contains("UserService.svelte"), "{class}");
    }
}

/// The Svelte server looks in the project of the component, and does not tell what it leaves out.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn what_else_takes_a_component_is_told() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let package = r#"{"name": "@mono/ui", "exports": {".": "./src/index.ts", "./*": "./src/*"}, "devDependencies": {"svelte": "5"}}"#;
    let page = |path: &str| format!("<script lang=\"ts\">\n  {path};\n</script>\n");
    let chip = "packages/ui/src/Chip.svelte";
    let both = "import type Chip from \"./Chip.svelte\";\nexport const chip = () => import(\"./Chip.svelte\");\nexport type Own = Chip;\n";
    for (file, text) in [
        ("packages/ui/package.json", package),
        (
            "packages/ui/src/index.ts",
            "export { default as Chip } from \"./Chip.svelte\";\n",
        ),
        (chip, "<b>chip</b>\n"),
        ("packages/ui/src/Tag.svelte", "<b>tag</b>\n"),
        ("packages/ui/src/both.ts", both),
        ("apps/web/tsconfig.json", TSCONFIG),
        (
            "apps/web/src/Named.svelte",
            &page("import { Chip } from \"@mono/ui\""),
        ),
        (
            "apps/web/src/Loaded.svelte",
            &page("import Mark from \"@mono/ui/Chip.svelte\""),
        ),
        (
            "apps/web/src/Tagged.svelte",
            &page("import Tag from \"@mono/ui/Tag.svelte\""),
        ),
        ("apps/web/src/own.ts", "export const own = [\"Chip\"];\n"),
        ("packages/ui/src/my-thing.svelte", "<b>thing</b>\n"),
        (
            "packages/ui/src/Thing.svelte",
            &page("import Thing from \"./my-thing.svelte\""),
        ),
    ] {
        fixture.write(file, text);
    }
    let modules = fixture.path("mono/apps/web/node_modules/@mono");
    std::fs::create_dir_all(&modules).unwrap();
    std::os::unix::fs::symlink(fixture.path("mono/packages/ui"), modules.join("ui")).unwrap();

    let answer = fixture.scia(&["refs", "Chip"]);
    let warnings = answer["meta"]["warnings"].as_array().unwrap();
    let told = |code: &str| {
        let of_code = warnings.iter().filter(|one| one["code"] == code);
        let messages: Vec<_> = of_code
            .map(|one| one["message"].as_str().unwrap())
            .collect();
        messages.concat()
    };
    let others = told("other_projects");
    assert!(others.contains("apps/web/src/Named.svelte"), "{answer}");
    let all = answer["meta"]["warnings"].to_string();
    // The file has a use that the server lists, and one more.
    assert!(all.contains("both.ts:2  "), "{all}");
    assert!(all.contains("Loaded.svelte:2  "), "{all}");
    for other in ["Tagged.svelte", "own.ts", "both.ts:1 "] {
        assert!(!all.contains(other), "{other}: {all}");
    }

    let thing = "packages/ui/src/Thing.svelte:2";
    assert_eq!(fixture.places(&["refs", "my-thing"]), [thing]);

    // What the file defines may have the name too, and the kind tells them apart.
    fixture.write(
        chip,
        "<script lang=\"ts\">\n  interface Chip {\n    a: string;\n  }\n  let { a }: Chip = $props();\n</script>\n{a}\n",
    );
    let named = ["refs", "Chip", "--file", chip];
    let two: Value = serde_json::from_slice(&fixture.run(&named).stdout).unwrap();
    assert_eq!(two["error"]["code"], "ambiguous_symbol", "{two}");
    assert!(!two.to_string().contains("--locator"), "{two}");
    let inner = fixture.places(&[&named[..], &["--kind", "interface"]].concat());
    assert_eq!(inner, [format!("{chip}:5")]);
    let whole = fixture.places(&[&named[..], &["--kind", "file"]].concat());
    assert!(
        whole.contains(&"packages/ui/src/both.ts:1".to_owned()),
        "{whole:?}"
    );
}

/// Then nobody knows whether a component has the name, and what the servers know is still told.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn a_text_search_that_fails_keeps_what_the_servers_know() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let git = fixture.path("bin/git");
    std::fs::create_dir(fixture.path("bin")).unwrap();
    std::fs::write(&git, "#!/bin/sh\nexit 128\n").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();
    let path = format!("{}:{path}", fixture.path("bin").display());
    let refs = ["refs", "UserService", "--timeout", "2m"];
    let answer = fixture.command("mono", &refs).env("PATH", path).output();
    let answer: Value = serde_json::from_slice(&answer.unwrap().stdout).unwrap();
    assert_eq!(answer["error"]["code"], "ambiguous_symbol", "{answer}");
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("cannot search the files"), "{message}");
}

/// tsserver checks no types in a project with more than 20 MB of JavaScript.
#[test]
#[ignore = "needs the servers of assets/language-servers"]
fn mistakes_in_the_syntax_are_told_without_types() {
    let fixture = Fixture::new(TypeScript::Six { plugin: false });
    let with_scripts = TSCONFIG.replace("\"strict\"", "\"allowJs\": true, \"strict\"");
    fixture.write("packages/api/tsconfig.json", &with_scripts);
    let large = format!("/*{}*/\n", "x".repeat(21 << 20));
    fixture.write("packages/api/src/large.js", &large);
    fixture.write(SERVICE, "export const made: number = \"a\";\nconst x = ;\n");
    let answer = fixture.scia(&["diagnostics", "--file", SERVICE]);
    let items = answer["result"]["items"].as_array().unwrap();
    let lines: Vec<_> = items.iter().map(|item| &item["line"]).collect();
    assert_eq!(lines, [2], "{answer}");
    assert_eq!(answer["result"]["freshness"], "unknown");
}
