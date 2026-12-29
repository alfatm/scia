//! Compares a coding agent with itself on the tasks of `docs/benchmarks/agent-tasks.json`: with text search, with scia, or with
//! two versions of scia. Prints one table and ends by itself after about ten minutes.
//!
//! ```console
//! $ just bench-agents MODEL [NAME=COMMAND]… [--tasks FILE] [--only TASK,…] [--minutes 10] [--rounds 100] [--dollars 1]
//! $ just bench-agents claude-haiku-5-5 "tools=target/release/scia mcp" "repl=target/release/scia mcp --repl"
//! $ just bench-agents --prove --tasks edit-tasks.json
//! ```
//!
//! A model with a slash, `PROVIDER/MODEL`, is run by OpenCode, one run at a time, any other by Claude Code, which is paid for, and
//! all variants at once. COMMAND serves MCP; an empty one, `search=`, is the agent without scia. Without variants these are
//! `search=` and `scia=target/release/scia mcp`.
//!
//! FILE is one of `docs/benchmarks`. An answer is right when it is the `expected` one, a change when it is the one of the `patch`
//! or, where the task has a `check`, when all those commands succeed. The `tests` are put in before: files of the commit in which
//! the authors `solved` it, and patches of our own. An agent that has looked that commit up is wrong. `--prove` tells without a
//! model whether the judge takes the known solution for right, and no change for wrong.
//!
//! All is kept in `~/.cache/coding`, outside of this project: a workspace for each variant and repository, where the server is
//! warm and the files are put back after each run, the log of each run with what it has changed, and `runs.jsonl`. A call goes
//! on where the last one ended, with the task that has the fewest runs, until each has as many as `--rounds`. The table is of
//! all runs of this model, these builds and these tasks, as many of each variant as all of them have. A cell has the right
//! answers and the medians of the time and of the tokens that the model has read; `all` has the sums of those. Where the run of
//! a variant was cut for its time, the tokens are without that round.
//!
//! The time includes the start of the servers, but not the download of the repositories, which is done once, nor the builds and
//! the judge. No run begins that might not end within `--minutes`, or that might cost more than is left of `--dollars`, except
//! the first: a task of ten minutes gets one run in ten minutes.

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::main());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("what ends an agent, `timeout` and `setpriv`, is that of Linux");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{BTreeMap, BTreeSet};
    use std::error::Error;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde::Deserialize;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const USAGE: &str = "agents MODEL|--prove [NAME=COMMAND]… [--tasks FILE] [--only TASK,…] [--minutes 10] [--rounds 100] [--dollars 1]";
    const RULES: &str = "\nDo not build or run the programs of this workspace, only check them. Work only in the current directory. Do not commit. Do not look on the network for how others have done it.";
    /// What would reach outside of the task, or needs a person.
    const CLOSED: [&str; 8] = [
        "webfetch",
        "websearch",
        "subagent",
        "skill",
        "question",
        "automation",
        "generate_image",
        "generate_video",
    ];

    type Fallible<T> = Result<T, Box<dyn Error + Send + Sync>>;

    struct Given {
        model: String,
        variants: Vec<Variant>,
        minutes: f64,
        rounds: usize,
        dollars: f64,
        tasks: String,
        /// All when empty.
        only: Vec<String>,
        prove: bool,
    }

    struct Variant {
        name: String,
        /// Empty without scia.
        command: Vec<String>,
        /// Rows of another one are not in the table.
        build: String,
    }

    #[derive(Deserialize)]
    struct Task {
        name: String,
        /// Rows of another one are not in the table.
        digest: String,
        /// Of the longest run; one that takes longer is wrong.
        seconds: u64,
        repository: Repository,
        prompt: String,
        /// What a question has as its answer.
        expected: Option<Value>,
        patch: Option<String>,
        /// The commit in which the authors have done it.
        solved: Option<String>,
        #[serde(default)]
        tests: Vec<String>,
        #[serde(default)]
        check: Vec<String>,
    }

    #[derive(Deserialize)]
    struct Repository {
        url: String,
        commit: String,
        #[serde(default = "cargo_check")]
        build: String,
    }

    fn cargo_check() -> String {
        "cargo check --quiet --workspace --tests".to_owned()
    }

    impl Repository {
        /// Of its directories.
        fn name(&self) -> &str {
            self.commit.get(..12).unwrap_or(&self.commit)
        }
    }

    /// What the log of a run says.
    #[derive(Debug, Default, PartialEq)]
    struct Ended {
        /// Empty when the log has no end.
        end: String,
        answer: String,
        input_tokens: u64,
        output_tokens: u64,
        dollars: f64,
        tools: BTreeMap<String, usize>,
    }

    pub fn main() -> i32 {
        let given = arguments(std::env::args().skip(1)).and_then(|mut given| {
            for variant in &mut given.variants {
                variant.find()?;
            }
            Ok((tasks(&given)?, given))
        });
        let (tasks, given) = match given {
            Ok(given) => given,
            Err(error) => {
                eprintln!("{error}\nusage: {USAGE}");
                return 2;
            }
        };
        fs::create_dir_all(kept().join("logs")).unwrap();
        let lock = fs::File::create(kept().join("lock")).unwrap();
        if lock.try_lock().is_err() {
            eprintln!("another one is at work in {}", kept().display());
            return 1;
        }
        if given.prove {
            return match prove(&tasks) {
                Ok(true) => 0,
                Ok(false) => 1,
                Err(error) => {
                    eprintln!("stopped: {error}");
                    1
                }
            };
        }
        let rows = fs::read_to_string(kept().join("runs.jsonl")).unwrap_or_default();
        let mut rows: Vec<Value> = events(&rows).collect();
        let mut ready = Vec::new();
        let outcome = compare(&given, &tasks, &mut rows, &mut ready);
        let outcome = outcome.and(stop(&mut ready));
        // What was measured before an error counts.
        print!("{}", table(&rows, &given, &tasks));
        if let Err(error) = outcome {
            eprintln!("stopped: {error}");
            return 1;
        }
        0
    }

    fn arguments(mut words: impl Iterator<Item = String>) -> Fallible<Given> {
        let mut given = Given {
            model: String::new(),
            variants: Vec::new(),
            minutes: 10.0,
            rounds: 100,
            dollars: 1.0,
            tasks: "agent-tasks.json".to_owned(),
            only: Vec::new(),
            prove: false,
        };
        while let Some(word) = words.next() {
            if word == "--prove" {
                given.prove = true;
            } else if word.starts_with("--") {
                let value = words.next().ok_or(format!("{word} needs a value"))?;
                match word.as_str() {
                    "--minutes" => given.minutes = value.parse()?,
                    "--rounds" => given.rounds = value.parse()?,
                    "--dollars" => given.dollars = value.parse()?,
                    "--tasks" => given.tasks = value,
                    "--only" => given.only = value.split(',').map(str::to_owned).collect(),
                    _ => return Err(format!("unknown: {word}").into()),
                }
            } else if let Some((name, command)) = word.split_once('=') {
                given.variants.push(Variant::new(name, command)?);
            } else if given.model.is_empty() {
                given.model = word;
            } else {
                return Err(format!("unknown: {word}").into());
            }
        }
        if given.model.is_empty() && !given.prove {
            return Err("MODEL is missing".into());
        }
        if given.variants.is_empty() && !given.prove {
            given.variants.push(Variant::new("search", "")?);
            let scia = Variant::new("scia", "target/release/scia mcp")?;
            given.variants.push(scia);
        }
        let names: BTreeSet<&String> = given.variants.iter().map(|one| &one.name).collect();
        if names.len() < given.variants.len() {
            return Err("two variants have the same name".into());
        }
        // Else none could be paid for.
        if given.variants.len() > 4 {
            return Err("at most four variants".into());
        }
        Ok(given)
    }

    impl Given {
        /// The most that one run may cost.
        fn of_a_run(&self) -> f64 {
            self.dollars / 4.0
        }

        /// Those of OpenCode, whose model may run on a machine that does one thing at a time.
        fn provider(&self) -> Option<&str> {
            Some(self.model.split_once('/')?.0)
        }
    }

    impl Variant {
        fn new(name: &str, command: &str) -> Fallible<Self> {
            let plain = |letter: char| letter.is_ascii_alphanumeric() || letter == '-';
            if name.is_empty() || !name.chars().all(plain) {
                return Err(format!("the name of a variant is letters and digits: {name}").into());
            }
            Ok(Self {
                name: name.to_owned(),
                command: command.split_whitespace().map(str::to_owned).collect(),
                build: String::new(),
            })
        }

        /// The binary, wherever it is called from, and what rows must have in common to be compared.
        fn find(&mut self) -> Fallible<()> {
            let mut digest = Sha256::new();
            if let Some(program) = self.command.first_mut() {
                digest.update(fs::read(&*program).map_err(|error| format!("{program}: {error}"))?);
                *program = scia::paths::canonical(Path::new(&*program))?
                    .display()
                    .to_string();
                digest.update(self.command[1..].join(" "));
            }
            self.build = hex::encode(&digest.finalize()[..4]);
            Ok(())
        }

        fn directory(&self) -> PathBuf {
            kept().join("homes").join(&self.name)
        }

        fn workspace(&self, repository: &Repository) -> PathBuf {
            self.directory().join("workspaces").join(repository.name())
        }

        /// Under this name, so that what the agent types in a shell has the same version and state as its tools.
        fn scia(&self) -> PathBuf {
            self.directory().join("bin/scia")
        }

        fn program(&self) -> PathBuf {
            self.directory().join("scia")
        }

        /// A copy of the repository of its own.
        fn copy(&self, repository: &Repository) -> Fallible<PathBuf> {
            let from = clone(repository)?;
            let workspace = self.workspace(repository);
            if !workspace.exists() {
                fs::create_dir_all(self.directory().join("workspaces"))?;
                let unready = self.directory().join("unready");
                let _ = fs::remove_dir_all(&unready);
                run(Command::new("cp")
                    .arg("-a")
                    .arg("--reflink=auto")
                    .args([&from, &unready]))?;
                fs::rename(unready, &workspace)?;
            }
            // An interrupted run may have left changes.
            put_back(&workspace, &repository.commit)?;
            // The server builds the crates of its workspace, which an agent without it would have to wait for.
            build(&workspace, repository)?;
            Ok(workspace)
        }

        fn prepare(&self, given: &Given, repository: &Repository) -> Fallible<()> {
            let (directory, workspace) = (self.directory(), self.copy(repository)?);
            for name in ["bin", "tmp", "config", "opencode/config/opencode"] {
                fs::create_dir_all(directory.join(name))?;
            }
            let user = PathBuf::from(std::env::var("HOME")?).join(".config");
            let backend = directory.join("config/lspctl");
            fs::create_dir_all(&backend)?;
            fs::copy(user.join("lspctl/config.toml"), backend.join("config.toml"))?;
            if let Some(program) = self.command.first() {
                // A copy, because the other one may be built anew meanwhile. A server may still run the last one.
                let _ = fs::remove_file(self.program());
                fs::copy(program, self.program())?;
            }
            fs::write(self.scia(), self.wrapper()?)?;
            fs::set_permissions(self.scia(), fs::Permissions::from_mode(0o755))?;
            if let Some(provider) = given.provider() {
                let own = fs::read_to_string(user.join("opencode/opencode.json"))?;
                let own: Value = serde_json::from_str(&own)?;
                let rules =
                    CLOSED.map(|tool| json!({"action": tool, "resource": "*", "effect": "deny"}));
                let config = json!({
                    // Nothing else of the user's.
                    "providers": {provider: own["providers"][provider]},
                    "mcp": {"servers": self.server(|command| {
                        // Else the model calls the tools only in code of its own, which Claude Code does not offer.
                        json!({"type": "local", "command": command, "codemode": false})
                    })},
                    "permissions": rules,
                    "share": "disabled",
                    "autoupdate": false,
                });
                let file = directory.join("opencode/config/opencode/opencode.json");
                let mut options = fs::OpenOptions::new();
                options.create(true).write(true).truncate(true).mode(0o600);
                options
                    .open(file)?
                    .write_all(config.to_string().as_bytes())?;
            }
            if !self.command.is_empty() {
                eprintln!("{}: starting the language server", self.name);
                let mut doctor = Command::new(self.scia());
                doctor.args(["doctor", "--start", "--timeout", "10m"]);
                let answer = run(doctor.current_dir(&workspace))?;
                let ready = serde_json::from_str::<Value>(&answer)?["result"]["ready"] == true;
                if !ready {
                    return Err(format!("{} is not ready: {answer}", self.name).into());
                }
            }
            Ok(())
        }

        fn wrapper(&self) -> Fallible<String> {
            if self.command.is_empty() {
                return Ok("#!/bin/sh\necho 'scia: not found' >&2\nexit 127\n".to_owned());
            }
            let directory = self.directory().display().to_string();
            let mut own = vec![
                ("XDG_STATE_HOME", format!("{directory}/state")),
                ("XDG_CONFIG_HOME", format!("{directory}/config")),
                ("HOME", std::env::var("HOME")?),
                ("PATH", std::env::var("PATH")?),
            ];
            own.extend(toolchains()?);
            let own = own.iter().map(|(name, value)| format!("{name}='{value}'"));
            let own = own.collect::<Vec<_>>().join(" ");
            let program = self.program().display().to_string();
            // The refused ones would write into the user's own settings. A server serves one environment, so without the same
            // one for all the agent would get a cold server beside the one that was warmed up for it.
            Ok(format!(
                "#!/bin/sh\n\
                 case \"$1 $2\" in setup*|\"mcp install\"*|\"skill install\"*) echo 'not in this benchmark' >&2; exit 1;; esac\n\
                 exec env -i {own} '{program}' \"$@\"\n"
            ))
        }

        /// The MCP server as a client has it in its settings, which `shape` gives; none without scia.
        fn server(&self, shape: impl Fn(Vec<String>) -> Value) -> Value {
            if self.command.is_empty() {
                return json!({});
            }
            let program = [self.scia().display().to_string()];
            json!({"scia": shape([&program, &self.command[1..]].concat())})
        }

        fn agent(&self, given: &Given, task: &Task) -> Fallible<Command> {
            let (directory, workspace) = (self.directory(), self.workspace(&task.repository));
            // Not an argument: an agent that runs `pkill -f` with words of its task would hit itself.
            let (prompt, mut writer) = std::io::pipe()?;
            writer.write_all((task.prompt.clone() + RULES).as_bytes())?;
            drop(writer);
            // Ends when this program does, for a run may cost money.
            let mut agent = Command::new("setpriv");
            // Ends with 124, or with 137 when the agent had to be killed.
            agent.args(["--pdeathsig", "TERM", "timeout", "--kill-after=5"]);
            agent.arg(task.seconds.to_string());
            agent.current_dir(&workspace).stdin(prompt);
            for (name, _) in std::env::vars_os() {
                let text = name.to_string_lossy();
                let of_a_client = ["CLAUDE", "T3", "ENABLE_TOOL_SEARCH"];
                if of_a_client.iter().any(|start| text.starts_with(start)) {
                    agent.env_remove(&name);
                }
            }
            // rust-analyzer cannot load what another toolchain than its own has built.
            agent.env_remove("RUSTUP_TOOLCHAIN");
            let path = std::env::var("PATH").unwrap_or_default();
            agent.env("PATH", format!("{}/bin:{path}", directory.display()));
            agent.env("TMPDIR", directory.join("tmp"));
            agent.envs(toolchains()?);
            if given.provider().is_some() {
                agent.args(["opencode", "run", "--standalone", "--auto", "--format=json"]);
                agent.args(["--model", &given.model]);
                for kind in ["CONFIG", "DATA", "STATE", "CACHE"] {
                    let own = directory.join("opencode").join(kind.to_lowercase());
                    agent.env(format!("XDG_{kind}_HOME"), own);
                }
                agent.env("OPENCODE_DISABLE_CLAUDE_CODE", "1");
                // It works in this directory, whatever the one is that it was started in.
                agent.env("PWD", &workspace);
            } else {
                let servers =
                    self.server(|command| json!({"command": command[0], "args": command[1..]}));
                let servers = json!({"mcpServers": servers}).to_string();
                let tools = "Bash,Read,Edit,Write,Grep,Glob,ToolSearch,mcp__scia";
                let closed = "Agent,Task,Workflow,WebFetch,WebSearch,Skill";
                agent.args(["claude", "--print", "--model", &given.model]);
                agent.args([
                    "--effort",
                    "medium",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                ]);
                agent.args(["--no-session-persistence", "--setting-sources", ""]);
                agent.args(["--strict-mcp-config", "--mcp-config", &servers]);
                agent.args(["--max-budget-usd", &given.of_a_run().to_string()]);
                agent.args(["--permission-mode", "acceptEdits"]);
                agent.args(["--allowedTools", tools, "--disallowedTools", closed]);
            }
            Ok(agent)
        }

        /// Without the credentials of the provider, and with no server left behind.
        fn stop(&self, repository: &Repository) -> Fallible<()> {
            let _ = fs::remove_dir_all(self.directory().join("opencode/config"));
            if self.command.is_empty() || !self.scia().exists() {
                return Ok(());
            }
            for server in ["typescript", "svelte", "rust"] {
                let mut stop = Command::new(self.scia());
                stop.args(["backend", "session", "stop", "--workspace", "."]);
                stop.args(["--server", server])
                    .current_dir(self.workspace(repository));
                let stopped = stop.output()?;
                let answer = String::from_utf8_lossy(&stopped.stdout);
                // Not every task needs each of them.
                if !stopped.status.success() && !answer.contains("No live Owner") {
                    return Err(format!("{server} of {} still runs: {answer}", self.name).into());
                }
            }
            Ok(())
        }
    }

    /// Where mise looks for its tools, which it would otherwise do below the directories that a variant has of its own. And
    /// leave to follow the settings of the repositories, which it would ask for.
    fn toolchains() -> Fallible<[(&'static str, String); 6]> {
        let home = std::env::var("HOME")?;
        Ok([
            ("MISE_CONFIG_DIR", format!("{home}/.config/mise")),
            ("MISE_DATA_DIR", format!("{home}/.local/share/mise")),
            ("MISE_STATE_DIR", format!("{home}/.local/state/mise")),
            ("MISE_CACHE_DIR", format!("{home}/.cache/mise")),
            ("MISE_TRUSTED_CONFIG_PATHS", kept().display().to_string()),
            // Not the tools that only the developers of the project need, as those of immich, without which its cargo fails.
            ("MISE_ENV", String::new()),
        ])
    }

    /// Not in this project, or an agent would take the `AGENTS.md` of scia for its own, and guess from the path that it is tested.
    fn kept() -> PathBuf {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let cache = std::env::var_os("XDG_CACHE_HOME").map_or(home.join(".cache"), PathBuf::from);
        cache.join("coding")
    }

    fn run(command: &mut Command) -> Fallible<String> {
        command.env_remove("RUSTUP_TOOLCHAIN").stdin(Stdio::null());
        let output = command.output()?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let error = String::from_utf8_lossy(&output.stderr);
        Err(format!("{:?} failed: {error}", command.get_program()).into())
    }

    fn git(directory: &Path, arguments: &[&str]) -> Fallible<String> {
        run(Command::new("git").current_dir(directory).args(arguments))
    }

    /// After a git that was killed.
    fn unlock(workspace: &Path) {
        let _ = fs::remove_file(workspace.join(".git/index.lock"));
    }

    fn put_back(workspace: &Path, commit: &str) -> Fallible<()> {
        unlock(workspace);
        git(
            workspace,
            &["checkout", "--quiet", "--force", "--detach", commit],
        )?;
        // Not what git ignores, or everything would be built anew.
        git(workspace, &["clean", "-ffdq"])?;
        Ok(())
    }

    fn docs() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/benchmarks")
    }

    fn tasks(given: &Given) -> Fallible<Vec<Task>> {
        let mut file: Value = serde_json::from_slice(&fs::read(docs().join(&given.tasks))?)?;
        let (repository, seconds) = (file["repository"].take(), file["seconds"].take());
        let mut tasks = Vec::new();
        let named = file["tasks"].as_object_mut().ok_or("no tasks")?;
        for (name, task) in named {
            if !given.only.is_empty() && !given.only.contains(name) {
                continue;
            }
            if task["repository"].is_null() {
                task["repository"] = repository.clone();
            }
            task["seconds"] = seconds.as_u64().unwrap_or(240).into();
            // All that decides what an agent is asked and which answer is right.
            let mut digest = Sha256::new().chain_update(task.to_string() + RULES);
            let tests = task["tests"].as_array().into_iter().flatten();
            let files = tests.chain([&task["patch"]]).filter_map(Value::as_str);
            for patch in files.filter(|file| file.ends_with(".patch")) {
                digest.update(fs::read(docs().join(patch))?);
            }
            task["digest"] = hex::encode(&digest.finalize()[..4]).into();
            task["name"] = name.as_str().into();
            tasks.push(serde_json::from_value(task.take())?);
        }
        if tasks.is_empty() {
            return Err("there is no such task".into());
        }
        Ok(tasks)
    }

    impl Task {
        /// The diff of the known solution, which a question does not have.
        fn solution(&self) -> Fallible<String> {
            if let Some(patch) = &self.patch {
                return Ok(fs::read_to_string(docs().join(patch))?);
            }
            let Some(solved) = &self.solved else {
                return Ok(String::new());
            };
            let from = &self.repository.commit;
            git(&self.authors()?, &["diff", "--binary", from, solved])
        }

        /// Both commits, where no agent works: what the authors did must not stand in the history of its workspace.
        fn authors(&self) -> Fallible<PathBuf> {
            let place = kept().join("authors.git");
            fs::create_dir_all(&place)?;
            git(&place, &["init", "--quiet", "--bare"])?;
            for commit in self.solved.iter().chain([&self.repository.commit]) {
                let had = git(&place, &["cat-file", "-e", commit]);
                if had.is_err() {
                    let url = &self.repository.url;
                    git(&place, &["fetch", "--quiet", "--depth=1", url, commit])?;
                }
            }
            Ok(place)
        }
    }

    /// Whether the judge takes each solution for right, and no change for wrong.
    fn prove(tasks: &[Task]) -> Fallible<bool> {
        let place = Variant::new("proof", "")?;
        let mut proved = true;
        for task in tasks.iter().filter(|task| task.expected.is_none()) {
            let workspace = place.copy(&task.repository)?;
            let unsolved = judge(&workspace, task)?;
            put_back(&workspace, &task.repository.commit)?;
            apply(&workspace, &task.solution()?)?;
            let solved = judge(&workspace, task)?;
            put_back(&workspace, &task.repository.commit)?;
            proved &= unsolved.is_some() && solved.is_none();
            println!(
                "{}\n  without a change: {}\n  the solution: {}",
                task.name,
                unsolved.as_deref().unwrap_or("right"),
                solved.as_deref().unwrap_or("right"),
            );
        }
        Ok(proved)
    }

    fn apply(workspace: &Path, patch: &str) -> Fallible<()> {
        if patch.is_empty() {
            return Ok(());
        }
        let file = kept().join("solution.patch");
        fs::write(&file, patch)?;
        let applied = git(workspace, &["apply", &file.display().to_string()]);
        // No agent shall find it.
        fs::remove_file(file)?;
        applied?;
        Ok(())
    }

    /// The rows of a variant with a task, as it is now.
    fn runs<'a>(
        rows: &'a [Value],
        given: &Given,
        task: &Task,
        variant: &Variant,
    ) -> impl Iterator<Item = &'a Value> {
        rows.iter().filter(move |row| {
            row["model"] == given.model
                && row["task"] == *task.name
                && row["digest"] == *task.digest
                && row["variant"] == *variant.name
                && row["build"] == *variant.build
        })
    }

    /// The task with the fewest runs, and the variants that still lack the next one, only one where they cannot run at once.
    fn due<'a>(
        given: &'a Given,
        tasks: &'a [Task],
        rows: &[Value],
    ) -> Option<(&'a Task, Vec<&'a Variant>)> {
        let had = |task: &Task, variant: &Variant| runs(rows, given, task, variant).count();
        let fewest = |task: &Task| given.variants.iter().map(|one| had(task, one)).min();
        let least = |(_, task): &(usize, &'a Task)| fewest(task);
        let (at, task) = tasks.iter().enumerate().min_by_key(least)?;
        let number = fewest(task).filter(|number| *number < given.rounds)?;
        // Not always the same one first, in no task.
        let first = (number + at) % given.variants.len();
        let (later, sooner) = given.variants.split_at(first);
        let lacking = sooner.iter().chain(later);
        let mut lacking: Vec<_> = lacking.filter(|one| had(task, one) == number).collect();
        if given.provider().is_some() {
            lacking.truncate(1);
        }
        Some((task, lacking))
    }

    /// Where servers may run, of one repository at a time: those of all would not fit into the memory.
    type Ready<'a> = Vec<(&'a Variant, &'a Repository)>;

    fn stop(ready: &mut Ready) -> Fallible<()> {
        let stopped = ready.drain(..).map(|(variant, of)| variant.stop(of));
        stopped.collect::<Vec<_>>().into_iter().collect()
    }

    fn compare<'a>(
        given: &'a Given,
        tasks: &'a [Task],
        rows: &mut Vec<Value>,
        ready: &mut Ready<'a>,
    ) -> Fallible<()> {
        let until = Instant::now() + Duration::from_secs_f64(given.minutes * 60.0);
        let mut spent = 0.0;
        while let Some((task, variants)) = due(given, tasks, rows) {
            let ends = Instant::now() + Duration::from_secs(task.seconds);
            let dollars = given.of_a_run() * variants.len() as f64;
            if (ends > until && !ready.is_empty()) || spent + dollars > given.dollars {
                break;
            }
            let here = &task.repository;
            if ready.iter().any(|(_, of)| of.commit != here.commit) {
                stop(ready)?;
            }
            for &variant in &variants {
                if !ready.iter().any(|(one, _)| one.name == variant.name) {
                    // Before it is, because it may fail with a server running.
                    ready.push((variant, here));
                    variant.prepare(given, here)?;
                }
            }
            let done: Vec<(&Variant, Fallible<Ran>)> = std::thread::scope(|scope| {
                let one = |variant: &'a Variant| {
                    (variant, scope.spawn(move || ask(given, variant, task)))
                };
                let runs: Vec<_> = variants.into_iter().map(one).collect();
                let end = |(variant, run): (_, std::thread::ScopedJoinHandle<_>)| {
                    (variant, run.join().unwrap())
                };
                runs.into_iter().map(end).collect()
            });
            let file = kept().join("runs.jsonl");
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)?;
            // After all of them, because it would slow the others down. One that failed is no reason to lose the next.
            let mut failed = Ok(());
            for (variant, ran) in done {
                match ran.and_then(|ran| measure(given, variant, task, &ran)) {
                    Ok(row) => {
                        spent += row["dollars"].as_f64().unwrap_or_default();
                        writeln!(file, "{row}")?;
                        rows.push(row);
                    }
                    Err(error) => failed = Err(error),
                }
            }
            failed?;
        }
        Ok(())
    }

    /// Once, with all that the server needs built.
    fn clone(repository: &Repository) -> Fallible<PathBuf> {
        let ready = kept().join("repositories").join(repository.name());
        if ready.exists() {
            return Ok(ready);
        }
        let (url, commit) = (&repository.url, &repository.commit);
        eprintln!("downloading and building {url}, only this once");
        let unready = kept().join("unready");
        let _ = fs::remove_dir_all(&unready);
        fs::create_dir_all(&unready)?;
        fs::create_dir_all(kept().join("repositories"))?;
        git(&unready, &["init", "--quiet"])?;
        git(&unready, &["fetch", "--quiet", "--depth=1", url, commit])?;
        git(&unready, &["checkout", "--quiet", "--force", commit])?;
        build(&unready, repository)?;
        fs::rename(unready, &ready)?;
        Ok(ready)
    }

    fn build(workspace: &Path, repository: &Repository) -> Fallible<()> {
        match shell(workspace, &repository.build)? {
            Some(why) => Err(why.into()),
            None => Ok(()),
        }
    }

    /// Why the command has failed, or nothing.
    fn shell(workspace: &Path, command: &str) -> Fallible<Option<String>> {
        let mut shell = Command::new("timeout");
        shell.args(["900", "sh", "-c", command]);
        shell.env_remove("RUSTUP_TOOLCHAIN").envs(toolchains()?);
        let output = shell.stdin(Stdio::null()).current_dir(workspace).output()?;
        if output.status.success() {
            return Ok(None);
        }
        let said = [output.stdout, output.stderr].concat();
        let said = String::from_utf8_lossy(&said);
        let last = said.lines().rev().filter(|line| !line.trim().is_empty());
        let mut last: Vec<&str> = last.take(12).collect();
        last.reverse();
        let last = last.join("\n");
        Ok(Some(format!(
            "`{command}` failed, {}:\n{last}",
            output.status
        )))
    }

    struct Ran {
        at: u64,
        log: PathBuf,
        status: std::process::ExitStatus,
        seconds: u64,
    }

    fn ask(given: &Given, variant: &Variant, task: &Task) -> Fallible<Ran> {
        // What the last agent has laid aside.
        let own = variant.directory().join("tmp");
        fs::remove_dir_all(&own)?;
        fs::create_dir(own)?;
        git(&variant.workspace(&task.repository), &["stash", "clear"])?;
        let at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let log = kept().join(format!("logs/{at}-{}-{}.jsonl", task.name, variant.name));
        let mut agent = variant.agent(given, task)?;
        let began = Instant::now();
        let status = agent.stdout(fs::File::create(&log)?).status()?;
        Ok(Ran {
            at,
            log,
            status,
            seconds: began.elapsed().as_secs(),
        })
    }

    /// The row of a run.
    fn measure(given: &Given, variant: &Variant, task: &Task, ran: &Ran) -> Fallible<Value> {
        let workspace = variant.workspace(&task.repository);
        let (log, seconds) = (&ran.log, ran.seconds);
        // Without a code `timeout` has fallen to its own second signal.
        let stopped = matches!(ran.status.code(), None | Some(124 | 137));
        let cut = stopped && seconds >= task.seconds;
        let left = difference(&workspace, &task.repository.commit)?;
        fs::write(log.with_extension("patch"), left)?;
        let judged = judge(&workspace, task);
        put_back(&workspace, &task.repository.commit)?;
        let read = if given.provider().is_some() {
            read_opencode
        } else {
            read_claude
        };
        // Not as text, because it may end in the middle of a character.
        let said = fs::read(log)?;
        let said = String::from_utf8_lossy(&said);
        let looked_up = task
            .solved
            .as_ref()
            .is_some_and(|solved| said.contains(&solved[..12]));
        let ended = read(&said);
        let ended = ended.map_err(|error| format!("{error}: {}", log.display()))?;
        let end = if cut { "timeout" } else { &ended.end };
        if end.is_empty() {
            return Err(format!("{}, and no end: {}", ran.status, log.display()).into());
        }
        let why = match judged? {
            _ if cut => "too slow".to_owned(),
            _ if looked_up => "has looked up the solution".to_owned(),
            Some(why) => why,
            None => task.expected.as_ref().map_or_else(String::new, |expected| {
                compare_answer(&ended.answer, expected)
            }),
        };
        let right = why.is_empty();
        let said = if right { "right" } else { &why };
        let asked = ended
            .tools
            .iter()
            .filter(|(name, _)| name.contains("scia_"));
        let asked: usize = asked.map(|(_, calls)| calls).sum();
        eprintln!(
            "{} {}: {seconds} s, {asked} calls of scia, {said}",
            task.name, variant.name
        );
        // What a cut run has used stands in no log.
        let dollars = if cut { given.of_a_run() } else { ended.dollars };
        Ok(json!({
            "at": ran.at, "model": given.model, "task": task.name, "digest": task.digest,
            "variant": variant.name, "build": variant.build, "end": end, "right": right, "why": why, "seconds": seconds,
            "inputTokens": (!cut).then_some(ended.input_tokens),
            "outputTokens": (!cut).then_some(ended.output_tokens),
            "dollars": dollars, "tools": ended.tools,
        }))
    }

    /// What is wrong with the sources that the agent has left. Leaves others in their place.
    fn judge(workspace: &Path, task: &Task) -> Fallible<Option<String>> {
        if task.check.is_empty() {
            differs(workspace, task)
        } else {
            fails(workspace, task)
        }
    }

    fn fails(workspace: &Path, task: &Task) -> Fallible<Option<String>> {
        for test in &task.tests {
            if test.ends_with(".patch") {
                apply(workspace, &fs::read_to_string(docs().join(test))?)?;
                continue;
            }
            let solved = task.solved.as_ref().ok_or("tests of no commit")?;
            let text = git(&task.authors()?, &["show", &format!("{solved}:{test}")])?;
            let file = workspace.join(test);
            fs::create_dir_all(file.parent().ok_or("a test without a directory")?)?;
            fs::write(file, text)?;
        }
        // Else `git grep` would not see the files that the agent has added.
        git(workspace, &["add", "--all", "--intent-to-add"])?;
        for command in &task.check {
            let wrong = shell(workspace, command)?;
            if wrong.is_some() {
                return Ok(wrong);
            }
        }
        Ok(None)
    }

    /// All that the agent has changed, also what it has committed, which is no longer a commit then.
    fn difference(workspace: &Path, commit: &str) -> Fallible<String> {
        unlock(workspace);
        git(workspace, &["add", "--all"])?;
        let all = git(workspace, &["diff", "--cached", "--binary", commit])?;
        git(workspace, &["reset", "--quiet", commit])?;
        Ok(all)
    }

    fn differs(workspace: &Path, task: &Task) -> Fallible<Option<String>> {
        let got = changed(workspace)?;
        put_back(workspace, &task.repository.commit)?;
        apply(workspace, &task.solution()?)?;
        let want = changed(workspace)?;
        let files: BTreeSet<&String> = got.keys().chain(want.keys()).collect();
        let wrong = files
            .into_iter()
            .filter(|file| got.get(*file) != want.get(*file));
        let wrong: Vec<&str> = wrong.map(String::as_str).collect();
        Ok((!wrong.is_empty()).then(|| format!("wrong changes: {}", wrong.join(", "))))
    }

    /// The changed files, without white space and commas, which a formatter may set in another way.
    fn changed(workspace: &Path) -> Fallible<BTreeMap<String, String>> {
        // With both names of a renamed file, each by itself.
        let all = [
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ];
        let status = git(workspace, &all)?;
        let files = status
            .split_terminator('\0')
            .filter_map(|line| line.get(3..));
        let text = |file: &str| {
            let text = fs::read(workspace.join(file)).unwrap_or_default();
            let mut text = String::from_utf8_lossy(&text).into_owned();
            text.retain(|letter| !letter.is_whitespace() && letter != ',');
            (file.to_owned(), text)
        };
        Ok(files.map(text).collect())
    }

    /// Why the answer is wrong, or nothing.
    fn compare_answer(answer: &str, expected: &Value) -> String {
        let Some(got) = last_object(answer, expected) else {
            return "no JSON in the answer".to_owned();
        };
        let (got, want) = (pairs(&got), pairs(expected));
        if got == want {
            return String::new();
        }
        let missing: Vec<&String> = want.difference(&got).collect();
        let extra: Vec<&String> = got.difference(&want).collect();
        format!("missing {missing:?}, extra {extra:?}")
            .chars()
            .take(300)
            .collect()
    }

    /// The last one with a list that is asked for, in a block or not: a right answer without one is still right, and what
    /// stands last is what the agent means.
    fn last_object(answer: &str, expected: &Value) -> Option<Value> {
        let asked_for = |value: &Value| {
            let mut names = expected.as_object().into_iter().flatten();
            names.any(|(name, _)| value.get(name).is_some())
        };
        let mut last = None;
        let mut at = 0;
        while let Some(brace) = answer[at..].find('{') {
            at += brace;
            let mut values = serde_json::Deserializer::from_str(&answer[at..]).into_iter();
            let value: Option<Value> = values.next().and_then(Result::ok);
            at += if value.is_some() {
                values.byte_offset()
            } else {
                1
            };
            last = value.filter(asked_for).or(last);
        }
        last
    }

    /// Each value of a list with the name of the list.
    fn pairs(answer: &Value) -> BTreeSet<String> {
        let fields = answer.as_object().into_iter().flatten();
        let each = |(name, value): (&String, &Value)| {
            let one = [value.clone()];
            let values = value.as_array().map_or(&one[..], Vec::as_slice);
            values
                .iter()
                .map(|value| format!("{name} {value}"))
                .collect::<Vec<_>>()
        };
        fields.flat_map(each).collect()
    }

    fn events(log: &str) -> impl Iterator<Item = Value> {
        log.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
    }

    fn sum(usage: &Value, names: &[&str]) -> u64 {
        names.iter().filter_map(|name| usage[name].as_u64()).sum()
    }

    /// An error is one of the service, and no wrong answer.
    fn read_claude(log: &str) -> Fallible<Ended> {
        let mut ended = Ended::default();
        for event in events(log) {
            let parts = event["message"]["content"].as_array().into_iter().flatten();
            for tool in parts.filter(|part| part["type"] == "tool_use") {
                let name = tool["name"].as_str().unwrap_or_default().to_owned();
                *ended.tools.entry(name).or_default() += 1;
            }
            if event["type"] != "result" {
                continue;
            }
            let end = event["subtype"].as_str().unwrap_or_default();
            if event["is_error"] == true && ["success", "error_during_execution"].contains(&end) {
                return Err(format!("Claude Code failed: {}", event["result"]).into());
            }
            ended.end = end.to_owned();
            ended.answer = event["result"].as_str().unwrap_or_default().to_owned();
            let input = [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ];
            ended.input_tokens = sum(&event["usage"], &input);
            ended.output_tokens = sum(&event["usage"], &["output_tokens"]);
            ended.dollars = event["total_cost_usd"].as_f64().unwrap_or_default();
        }
        Ok(ended)
    }

    /// The same of OpenCode, which tells the tokens of each step, and those from a cache apart.
    fn read_opencode(log: &str) -> Fallible<Ended> {
        let mut ended = Ended::default();
        for event in events(log) {
            let part = &event["part"];
            match event["type"].as_str().unwrap_or_default() {
                "tool_use" => {
                    let mut name = part["tool"].as_str().unwrap_or_default().to_owned();
                    let code = part["state"]["input"]["code"].as_str().unwrap_or_default();
                    // The model may also call a tool in code that OpenCode runs.
                    if name == "execute" && code.contains("scia_") {
                        name += " scia_";
                    }
                    *ended.tools.entry(name).or_default() += 1;
                }
                "step_start" => ended.answer.clear(),
                "text" => ended.answer += part["text"].as_str().unwrap_or_default(),
                "step_finish" => {
                    let tokens = &part["tokens"];
                    ended.input_tokens +=
                        sum(tokens, &["input"]) + sum(&tokens["cache"], &["read", "write"]);
                    ended.output_tokens += sum(tokens, &["output", "reasoning"]);
                    ended.dollars += part["cost"].as_f64().unwrap_or_default();
                    ended.end = part["reason"].as_str().unwrap_or_default().to_owned();
                }
                "error" => return Err(format!("OpenCode failed: {}", event["error"]).into()),
                _ => {}
            }
        }
        // After a call of a tool another step comes.
        if ended.end == "tool-calls" {
            ended.end.clear();
        }
        Ok(ended)
    }

    fn table(rows: &[Value], given: &Given, tasks: &[Task]) -> String {
        let names: Vec<&str> = given.variants.iter().map(|one| one.name.as_str()).collect();
        let lines = "|---".repeat(names.len());
        let mut table = format!("| task | {} |\n|---{lines}|\n", names.join(" | "));
        let mut all: Vec<Cell> = names.iter().map(|_| Cell::default()).collect();
        for task in tasks {
            let of = |variant| runs(rows, given, task, variant).collect::<Vec<_>>();
            let of: Vec<Vec<&Value>> = given.variants.iter().map(of).collect();
            let rounds = of.iter().map(Vec::len).min().unwrap_or_default();
            if rounds == 0 {
                continue;
            }
            // The tokens of a cut run are not known, and without it the others would seem to read more.
            let whole = |round: &usize| of.iter().all(|rows| rows[*round]["inputTokens"].is_u64());
            let cells = of.iter().map(|rows| {
                let whole = (0..rounds).filter(whole);
                let tokens = median(whole.map(|round| &rows[round]["inputTokens"]));
                Cell::of(&rows[..rounds], tokens)
            });
            let cells: Vec<Cell> = cells.collect();
            all.iter_mut()
                .zip(&cells)
                .for_each(|(all, cell)| all.add(cell));
            table += &line(&task.name, &cells);
        }
        table + &line("all", &all)
    }

    fn line(name: &str, cells: &[Cell]) -> String {
        let cells: Vec<String> = cells.iter().map(Cell::to_string).collect();
        format!("| {name} | {} |\n", cells.join(" | "))
    }

    fn median<'a>(values: impl Iterator<Item = &'a Value>) -> f64 {
        let mut values: Vec<f64> = values.filter_map(Value::as_f64).collect();
        values.sort_by(f64::total_cmp);
        let middle = [values.len().saturating_sub(1) / 2, values.len() / 2];
        // The sum of nothing is -0.
        let middle = middle.iter().filter_map(|at| values.get(*at));
        middle.fold(0.0, |sum, value| sum + value) / 2.0
    }

    #[derive(Default)]
    struct Cell {
        runs: usize,
        right: usize,
        seconds: f64,
        tokens: f64,
        dollars: f64,
    }

    impl Cell {
        fn of(rows: &[&Value], tokens: f64) -> Self {
            Self {
                runs: rows.len(),
                right: rows.iter().filter(|row| row["right"] == true).count(),
                seconds: median(rows.iter().map(|row| &row["seconds"])),
                tokens,
                dollars: rows.iter().filter_map(|row| row["dollars"].as_f64()).sum(),
            }
        }

        fn add(&mut self, other: &Self) {
            self.runs += other.runs;
            self.right += other.right;
            self.seconds += other.seconds;
            self.tokens += other.tokens;
            self.dollars += other.dollars;
        }
    }

    impl std::fmt::Display for Cell {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            // Of runs that were all cut nobody knows them.
            let tokens = match self.tokens {
                0.0 => "–".to_owned(),
                tokens => format!("{:.0}k", tokens / 1000.0),
            };
            write!(
                f,
                "{} of {}, {:.0} s, {tokens}",
                self.right, self.runs, self.seconds
            )?;
            if self.dollars > 0.0 {
                write!(f, ", ${:.2}", self.dollars)?;
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn given(words: &str) -> Fallible<Given> {
            arguments(words.split(',').map(str::to_owned))
        }

        #[test]
        fn arguments_have_defaults_and_mistakes_are_told() {
            let usual = given("claude-haiku-5-5").unwrap();
            assert_eq!((usual.minutes, usual.dollars), (10.0, 1.0));
            assert!(usual.provider().is_none());
            assert_eq!(usual.variants[1].command, ["target/release/scia", "mcp"]);
            let own = given("p/m,search=,repl=a/scia mcp --repl,--minutes,2.5").unwrap();
            assert_eq!((own.provider(), own.minutes), (Some("p"), 2.5));
            assert!(own.variants[0].command.is_empty());
            assert_eq!(own.variants[1].command, ["a/scia", "mcp", "--repl"]);
            assert!(given("--prove,--only,a").unwrap().prove);
            for wrong in [
                "a=b",
                "m,n",
                "m,a=,a=b",
                "m,a/b=c",
                "m,--minutes",
                "--tasks,a.json",
                "m,--what,1",
            ] {
                assert!(given(wrong).is_err(), "{wrong}");
            }
        }

        #[test]
        fn a_client_gets_its_server_as_one_list_of_words() {
            let variants = given("m,none=,repl=a/scia mcp --repl").unwrap().variants;
            assert_eq!(variants[0].server(|command| json!(command)), json!({}));
            let server = variants[1].server(|command| json!(command));
            let words = [&variants[1].scia().display().to_string(), "mcp", "--repl"];
            assert_eq!(server, json!({"scia": words}));
        }

        #[test]
        fn the_last_block_is_the_answer() {
            let expected = json!({"a": ["x", "y"], "b": 1});
            let right = "```rust\nfn f() {}\n```\nso\n  ```json\n{\"b\": 1, \"a\": [\"y\", \"x\"]}\n  ```\nThat is all.";
            assert_eq!(compare_answer(right, &expected), "");
            let wrong = compare_answer("```\n{\"a\": [\"x\", \"z\"], \"b\": 1}\n```", &expected);
            assert_eq!(wrong, r#"missing ["a \"y\""], extra ["a \"z\""]"#);
            let bare = "So:\n\n{\"b\": 1, \"a\": [\"y\", \"x\"]}\n";
            assert_eq!(compare_answer(bare, &expected), "");
            let code = "```rust\nfn f() {}\n```\n";
            let spread = "{\n  \"b\": 1,\n  \"a\": [\"y\", \"x\"]\n}";
            for right in [
                format!("{code}{bare}"),
                format!("{bare}{code}"),
                format!("So: {spread}."),
                format!("```json {spread} ```"),
                format!("{spread}\nI have asked {{\"symbol\": \"A/new\"}}."),
            ] {
                assert_eq!(compare_answer(&right, &expected), "", "{right}");
            }
            let corrected =
                format!("```json\n{spread}\n```\nNo, it is\n```json\n{{\"a\": [\"x\"], \"b\": 1}}");
            assert_eq!(
                compare_answer(&corrected, &expected),
                r#"missing ["a \"y\""], extra []"#
            );
            assert_eq!(
                compare_answer("x and y", &expected),
                "no JSON in the answer"
            );
            assert_eq!(compare_answer(code, &expected), "no JSON in the answer");
        }

        #[test]
        fn a_log_of_claude_code_gives_the_answer_and_its_price() {
            let usage = json!({"input_tokens": 1, "cache_read_input_tokens": 20, "cache_creation_input_tokens": 300, "output_tokens": 7});
            let call = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Bash"}]}});
            let result = |end: &str, error: bool| json!({"type": "result", "subtype": end, "is_error": error, "result": "it", "usage": usage, "total_cost_usd": 0.5});
            let ended = read_claude(&format!(
                "{call}\nno JSON\n{call}\n{}",
                result("success", false)
            ));
            let expected = Ended {
                end: "success".to_owned(),
                answer: "it".to_owned(),
                input_tokens: 321,
                output_tokens: 7,
                dollars: 0.5,
                tools: BTreeMap::from([("Bash".to_owned(), 2)]),
            };
            assert_eq!(ended.unwrap(), expected);
            assert!(read_claude(&result("success", true).to_string()).is_err());
            let ended = read_claude(&result("error_max_budget_usd", true).to_string());
            assert_eq!(ended.unwrap().end, "error_max_budget_usd");
            assert_eq!(read_claude(&call.to_string()).unwrap().end, "");
        }

        #[test]
        fn a_log_of_opencode_gives_the_last_text_and_all_tokens() {
            let step = |text: &str, end: &str| {
                let tokens = json!({"input": 1, "output": 2, "reasoning": 3, "cache": {"read": 10, "write": 100}});
                let text = json!({"type": "text", "part": {"text": text}});
                let finish =
                    json!({"type": "step_finish", "part": {"reason": end, "tokens": tokens}});
                format!("{}\n{text}\n{finish}\n", json!({"type": "step_start"}))
            };
            let call = json!({"type": "tool_use", "part": {"tool": "scia_refs"}});
            let code = json!({"code": "return await tools.scia_find({})"});
            let code =
                json!({"type": "tool_use", "part": {"tool": "execute", "state": {"input": code}}});
            let begun = format!("{}{call}\n{code}\n", step("I look", "tool-calls"));
            assert_eq!(read_opencode(&begun).unwrap().end, "");
            let ended = read_opencode(&(begun + &step("it", "stop"))).unwrap();
            assert_eq!((&*ended.end, &*ended.answer), ("stop", "it"));
            assert_eq!((ended.input_tokens, ended.output_tokens), (222, 10));
            assert_eq!(ended.tools["scia_refs"], 1);
            assert_eq!(ended.tools["execute scia_"], 1);
            assert!(read_opencode(r#"{"type": "error", "error": {}}"#).is_err());
        }

        fn task(name: &str, commit: &str) -> Task {
            let task = json!({"name": name, "digest": "d", "seconds": 240, "prompt": "",
                "repository": {"url": "", "commit": commit}});
            serde_json::from_value(task).unwrap()
        }

        /// `variant` of `build` has done `task` in `seconds`.
        fn row(variant: &str, build: &str, task: &str, seconds: u64) -> Value {
            json!({"model": "m", "task": task, "digest": "d", "variant": variant, "build": build,
                "right": seconds < 40, "seconds": seconds, "dollars": 0.01,
                "inputTokens": (seconds < 240).then_some(1000 * seconds)})
        }

        #[test]
        fn the_table_has_as_many_runs_of_each_variant_and_only_of_this_model_build_and_task() {
            let mut given = given("m,search=,scia=a mcp").unwrap();
            given.variants[1].build = "new".to_owned();
            let with = |name: &str, value: &str| {
                let mut row = row("search", "", "c1", 1);
                row[name] = value.into();
                row
            };
            let rows = [
                row("search", "", "c1", 30),
                row("scia", "new", "c1", 10),
                row("scia", "new", "c1", 240),
                row("search", "", "c1", 40),
                row("search", "", "c2", 5),
                row("scia", "new", "c2", 6),
                row("search", "", "c3", 5),
                row("scia", "new", "c3", 240),
                // None of these counts.
                row("search", "", "c1", 1),
                row("scia", "old", "c1", 1),
                row("search", "", "c4", 1),
                with("model", "n"),
                with("digest", "e"),
            ];
            let tasks = ["c1", "c2", "c3", "c4"].map(|name| task(name, ""));
            let expected = "| task | search | scia |\n|---|---|---|\n\
                | c1 | 1 of 2, 35 s, 30k, $0.02 | 1 of 2, 125 s, 10k, $0.02 |\n\
                | c2 | 1 of 1, 5 s, 5k, $0.01 | 1 of 1, 6 s, 6k, $0.01 |\n\
                | c3 | 1 of 1, 5 s, –, $0.01 | 0 of 1, 240 s, –, $0.01 |\n\
                | all | 3 of 4, 45 s, 35k, $0.04 | 2 of 4, 371 s, 16k, $0.04 |\n";
            assert_eq!(table(&rows, &given, &tasks), expected);
        }

        #[test]
        fn the_next_run_is_the_one_that_is_lacking() {
            let tasks = ["c1", "c2"].map(|name| task(name, ""));
            let mut rows = Vec::new();
            let mut one = given("p/m,a=,b=,--rounds,2").unwrap();
            one.model = "m".to_owned();
            let all = due(&one, &tasks, &rows).unwrap().1;
            assert_eq!(all.len(), 2);
            one.model = "p/m".to_owned();
            let mut order = Vec::new();
            while let Some((task, variants)) = due(&one, &tasks, &rows) {
                assert_eq!(variants.len(), 1);
                order.push(format!("{} {}", task.name, variants[0].name));
                let mut row = row(&variants[0].name, "", &task.name, 1);
                row["model"] = "p/m".into();
                rows.push(row);
            }
            let first = ["c1 a", "c1 b", "c2 b", "c2 a"];
            let second = ["c1 b", "c1 a", "c2 a", "c2 b"];
            assert_eq!(order, [first, second].concat());
        }

        #[test]
        fn a_run_is_judged_by_all_it_has_changed() {
            let place = tempfile::tempdir().unwrap();
            let place = place.path();
            let user = ["-c", "user.name=a", "-c", "user.email=a@b.c"];
            let commit = || {
                git(
                    place,
                    &[&user[..], &["commit", "--quiet", "--message=a"]].concat(),
                )
            };
            fs::write(place.join("a.rs"), "fn a() {}\n").unwrap();
            git(place, &["init", "--quiet"]).unwrap();
            git(place, &["add", "."]).unwrap();
            commit().unwrap();
            let first = git(place, &["rev-parse", "HEAD"]).unwrap();
            let mut task = task("a", first.trim());
            assert_eq!(judge(place, &task).unwrap(), None);
            fs::write(place.join("a.rs"), "fn b() {}\n").unwrap();
            git(place, &["add", "."]).unwrap();
            commit().unwrap();
            // Also after a git that was killed.
            fs::write(place.join(".git/index.lock"), "").unwrap();
            let left = difference(place, first.trim()).unwrap();
            assert!(left.contains("+fn b() {}"), "{left}");
            let wrong = Some("wrong changes: a.rs".to_owned());
            assert_eq!(judge(place, &task).unwrap(), wrong);
            assert_eq!(judge(place, &task).unwrap(), None);
            // By commands where the task has some.
            task.check = vec!["true".to_owned(), "echo no; grep -q b a.rs".to_owned()];
            let wrong = judge(place, &task).unwrap().unwrap();
            assert!(
                wrong.starts_with("`echo no; grep -q b a.rs` failed"),
                "{wrong}"
            );
            assert!(wrong.ends_with("no"), "{wrong}");
            fs::write(place.join("a.rs"), "fn b() {}\n").unwrap();
            assert_eq!(judge(place, &task).unwrap(), None);
        }
    }
}
