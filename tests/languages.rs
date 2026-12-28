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
        self.directory.path().canonicalize().unwrap().join(name)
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
        Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(arguments)
            .current_dir(self.path(directory))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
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
        "<script module lang=\"ts\">\n  {shape}\n</script>\n\n<script lang=\"ts\">\n  {rest}\n</script>\n"
    );
    fixture.write(card, &text);

    for (name, whole) in definitions {
        let read = fixture.scia(&["read", name, "--file", card]);
        assert_eq!(read["result"]["source"], whole, "{read}");
    }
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
    let home = directory.path().canonicalize().unwrap();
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
