//! Rust, TypeScript and Svelte in one repository, against their real servers.
//!
//! The servers need Node, so these tests run only when asked to:
//!
//! ```sh
//! mkdir -p target/language-servers && cp tests/fixtures/language-servers/*.json target/language-servers/
//! npm ci --ignore-scripts --prefix target/language-servers
//! cargo test --test languages -- --ignored
//! ```
#![cfg(unix)]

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

#[derive(Clone, Copy, PartialEq)]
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

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.path("mono").join(file)).unwrap()
    }

    fn run(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_scia"))
            .args(arguments)
            .current_dir(self.path("mono"))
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
        self.run(&["backend", "session", "stop", "--workspace", "."]);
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
                "initialization_options = {{ tsserver = {{ path = {} }}, plugins = {} }}\n",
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
#[ignore = "needs the servers of tests/fixtures/language-servers"]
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
#[ignore = "needs the servers of tests/fixtures/language-servers"]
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
    }
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let app = [format!("{APP}:4"), format!("{APP}:6")];
    let all = [&scripts[..1], &app[..], &scripts[1..]].concat();
    assert_eq!(fixture.places(&create), all);
    assert_eq!(warnings(&fixture.scia(&create)), [""; 0]);
}

#[test]
#[ignore = "needs the servers of tests/fixtures/language-servers"]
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
#[ignore = "needs the servers of tests/fixtures/language-servers"]
fn a_rename_in_svelte_starts_at_the_name() {
    let fixture = Fixture::new(TypeScript::Six { plugin: true });
    let before = fixture.text(APP);

    fixture.rename(&["again", "repeat", "--file", APP]);

    assert_eq!(fixture.text(APP), before.replace("again", "repeat"));
}

#[test]
#[ignore = "needs the servers of tests/fixtures/language-servers"]
fn callers_in_other_projects_are_pointed_to() {
    // The first renames, after which tsserver ends a file one column behind its last line.
    for (typescript, method) in [
        (TypeScript::Six { plugin: false }, "make"),
        (TypeScript::Seven, "create"),
    ] {
        let fixture = Fixture::new(typescript);
        std::fs::write(
            fixture.path("mono/packages/api/src/near.ts"),
            "import { UserService } from \"./service\";\nnew UserService().create(\"near\");\n",
        )
        .unwrap();
        if method != "create" {
            fixture.rename(&["UserService/create", method, "--file", SERVICE]);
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
