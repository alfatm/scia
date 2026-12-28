//! Compares a coding agent with itself on the tasks of `docs/benchmarks/agent-tasks.json`: with text search, with scia, or with
//! two versions of scia. Prints one table and ends by itself within ten minutes.
//!
//! ```console
//! $ just bench-agents MODEL [NAME=COMMAND]… [--minutes 10] [--rounds 100] [--dollars 1]
//! $ just bench-agents claude-haiku-5-5 "tools=target/release/scia mcp" "repl=target/release/scia mcp --repl"
//! ```
//!
//! A model with a slash, `PROVIDER/MODEL`, is run by OpenCode, one run at a time, any other by Claude Code, which is paid for, and
//! all variants at once. COMMAND serves MCP; an empty one, `search=`, is the agent without scia. Without variants these are
//! `search=` and `scia=target/release/scia mcp`.
//!
//! All is kept in `target/agents`: a workspace for each variant, where the server is warm and the files are put back after
//! each run, a log of each run, and `runs.jsonl`. A comparison is one task, given once to each variant. The table is of all
//! comparisons of this model, these builds and these tasks, so that a second call adds to the first. A cell has the right
//! answers and the medians of the time and of the tokens that the model has read; `all` has the sums of those. The tokens are of
//! the comparisons in which no run was cut for its time.
//!
//! The time includes the start of the servers, but not the download of the repository, which is done once.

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

    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const USAGE: &str = "agents MODEL [NAME=COMMAND]… [--minutes 10] [--rounds 100] [--dollars 1]";
    const RULES: &str = "\nDo not build or run the programs of this workspace, only check them. Work only in the current directory. Do not commit.";
    /// The longest run; one that takes longer is wrong.
    const RUN: u64 = 240;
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
    }

    struct Variant {
        name: String,
        /// Empty without scia.
        command: Vec<String>,
        /// Rows of another one are not in the table.
        build: String,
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
            let tasks = with_patches()?;
            for variant in &mut given.variants {
                variant.find(&tasks)?;
            }
            Ok(given)
        });
        let given = match given {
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
        let mut outcome = compare(&given);
        for variant in &given.variants {
            outcome = outcome.and(variant.stop());
        }
        // What was measured before an error counts.
        let rows = fs::read_to_string(kept().join("runs.jsonl")).unwrap_or_default();
        let rows: Vec<Value> = rows
            .lines()
            .filter_map(|row| serde_json::from_str(row).ok())
            .collect();
        print!("{}", table(&rows, &given));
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
        };
        while let Some(word) = words.next() {
            if word.starts_with("--") {
                let value = words.next().ok_or(format!("{word} needs a value"))?;
                match word.as_str() {
                    "--minutes" => given.minutes = value.parse()?,
                    "--rounds" => given.rounds = value.parse()?,
                    "--dollars" => given.dollars = value.parse()?,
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
        if given.model.is_empty() {
            return Err("MODEL is missing".into());
        }
        if given.variants.is_empty() {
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
        fn find(&mut self, tasks: &[u8]) -> Fallible<()> {
            let mut digest = Sha256::new().chain_update(tasks);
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
            kept().join("variants").join(&self.name)
        }

        fn workspace(&self) -> PathBuf {
            self.directory().join("helix")
        }

        /// Under this name, so that what the agent types in a shell has the same version and state as its tools.
        fn scia(&self) -> PathBuf {
            self.directory().join("bin/scia")
        }

        fn program(&self) -> PathBuf {
            self.directory().join("scia")
        }

        fn prepare(&self, given: &Given, commit: &str) -> Fallible<()> {
            let (directory, workspace) = (self.directory(), self.workspace());
            for name in ["bin", "tmp", "config", "opencode/config/opencode"] {
                fs::create_dir_all(directory.join(name))?;
            }
            if !workspace.exists() {
                let unready = directory.join("unready");
                let _ = fs::remove_dir_all(&unready);
                let from = kept().join("helix");
                run(Command::new("cp")
                    .arg("-a")
                    .arg("--reflink=auto")
                    .args([&from, &unready]))?;
                fs::rename(unready, &workspace)?;
            }
            // An interrupted run may have left changes.
            put_back(&workspace, commit)?;
            // The server builds the crates of its workspace, which an agent without it would have to wait for.
            build(&workspace)?;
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

        fn agent(&self, given: &Given, prompt: &str, seconds: u64) -> Fallible<Command> {
            let directory = self.directory();
            // Ends when this program does, for a run may cost money.
            let mut agent = Command::new("setpriv");
            // Ends with 124, or with 137 when the agent had to be killed.
            agent.args(["--pdeathsig", "TERM", "timeout", "--kill-after=5"]);
            agent.arg(seconds.to_string());
            agent.current_dir(self.workspace()).stdin(Stdio::null());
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
                agent.args(["--model", &given.model, prompt]);
                for kind in ["CONFIG", "DATA", "STATE", "CACHE"] {
                    let own = directory.join("opencode").join(kind.to_lowercase());
                    agent.env(format!("XDG_{kind}_HOME"), own);
                }
                agent.env("OPENCODE_DISABLE_CLAUDE_CODE", "1");
                // It works in this directory, whatever the one is that it was started in.
                agent.env("PWD", self.workspace());
            } else {
                let servers =
                    self.server(|command| json!({"command": command[0], "args": command[1..]}));
                let servers = json!({"mcpServers": servers}).to_string();
                let tools = "Bash,Read,Edit,Write,Grep,Glob,ToolSearch,mcp__scia";
                let closed = "Agent,Task,Workflow,WebFetch,WebSearch,Skill";
                agent.args(["claude", "--print", prompt, "--model", &given.model]);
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
        fn stop(&self) -> Fallible<()> {
            let _ = fs::remove_dir_all(self.directory().join("opencode/config"));
            if self.command.is_empty() || !self.scia().exists() {
                return Ok(());
            }
            // The agent may have asked about the scripts of the repository too.
            for server in ["typescript", "svelte", "rust"] {
                let mut stop = Command::new(self.scia());
                stop.args(["backend", "session", "stop", "--workspace", "."]);
                stop.args(["--server", server])
                    .current_dir(self.workspace());
                let stopped = run(&mut stop);
                if server == "rust" {
                    stopped?;
                }
            }
            Ok(())
        }
    }

    /// Where mise looks for its tools, which it would otherwise do below the directories that a variant has of its own.
    fn toolchains() -> Fallible<[(&'static str, String); 4]> {
        let home = std::env::var("HOME")?;
        Ok([
            ("MISE_CONFIG_DIR", format!("{home}/.config/mise")),
            ("MISE_DATA_DIR", format!("{home}/.local/share/mise")),
            ("MISE_STATE_DIR", format!("{home}/.local/state/mise")),
            ("MISE_CACHE_DIR", format!("{home}/.cache/mise")),
        ])
    }

    fn kept() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/agents")
    }

    fn run(command: &mut Command) -> Fallible<String> {
        command.env_remove("RUSTUP_TOOLCHAIN").stdin(Stdio::null());
        let output = command.output()?;
        if output.status.success() {
            return Ok(String::from_utf8(output.stdout)?);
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

    fn tasks() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/benchmarks")
    }

    /// All that decides what an agent is asked and which answer is right.
    fn with_patches() -> Fallible<Vec<u8>> {
        let mut all = fs::read(tasks().join("agent-tasks.json"))?;
        let given: Value = serde_json::from_slice(&all)?;
        let named = given["tasks"].as_object().into_iter().flatten();
        for patch in named.filter_map(|(_, task)| task["patch"].as_str()) {
            all.extend(fs::read(tasks().join(patch))?);
        }
        Ok(all)
    }

    fn compare(given: &Given) -> Fallible<()> {
        let tasks = fs::read_to_string(tasks().join("agent-tasks.json"))?;
        let tasks: Value = serde_json::from_str(&tasks)?;
        let repository = |name: &str| tasks["repository"][name].as_str().ok_or("no repository");
        let (url, commit) = (repository("url")?, repository("commit")?);
        clone(url, commit)?;
        let until = Instant::now() + Duration::from_secs_f64(given.minutes * 60.0);
        for variant in &given.variants {
            variant.prepare(given, commit)?;
        }
        let tasks: Vec<(&String, &Value)> =
            tasks["tasks"].as_object().into_iter().flatten().collect();
        let (mut longest, mut spent) = (Duration::ZERO, 0.0);
        for number in 0..given.rounds * tasks.len() {
            let began = Instant::now();
            let dollars = given.of_a_run() * given.variants.len() as f64;
            if until.saturating_duration_since(began) <= longest || spent + dollars > given.dollars
            {
                break;
            }
            let task = tasks[number % tasks.len()];
            let comparison = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let once = |variant| once(given, variant, task, commit, until, comparison);
            // Not always the same one first, in no task.
            let first = (number + number / tasks.len()) % given.variants.len();
            let (later, sooner) = given.variants.split_at(first);
            let order = sooner.iter().chain(later);
            let rows: Vec<Fallible<Option<Value>>> = if given.provider().is_some() {
                order.map(once).collect()
            } else {
                std::thread::scope(|scope| {
                    let runs: Vec<_> = order.map(|one| scope.spawn(move || once(one))).collect();
                    runs.into_iter().map(|run| run.join().unwrap()).collect()
                })
            };
            let rows: Vec<Option<Value>> = rows.into_iter().collect::<Fallible<_>>()?;
            // Without all of them only the quick runs would count.
            let Some(rows) = rows.into_iter().collect::<Option<Vec<Value>>>() else {
                eprintln!("{}: not counted, the time is over", task.0);
                break;
            };
            let file = kept().join("runs.jsonl");
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)?;
            for row in rows {
                spent += row["dollars"].as_f64().unwrap_or_default();
                writeln!(file, "{row}")?;
            }
            longest = longest.max(began.elapsed());
        }
        Ok(())
    }

    /// Once, with all that the server needs built.
    fn clone(url: &str, commit: &str) -> Fallible<()> {
        let (ready, unready) = (kept().join("helix"), kept().join("unready"));
        if ready.exists() {
            return Ok(());
        }
        eprintln!("downloading and building {url}, only this once");
        fs::create_dir_all(&unready)?;
        git(&unready, &["init", "--quiet"])?;
        git(&unready, &["fetch", "--quiet", "--depth=1", url, commit])?;
        git(&unready, &["checkout", "--quiet", "--force", commit])?;
        build(&unready)?;
        fs::rename(unready, ready)?;
        Ok(())
    }

    fn build(workspace: &Path) -> Fallible<()> {
        let mut check = Command::new("cargo");
        check.args(["check", "--quiet", "--workspace", "--tests"]);
        run(check.current_dir(workspace))?;
        Ok(())
    }

    /// None when the time of the whole benchmark was over before the agent was ready.
    fn once(
        given: &Given,
        variant: &Variant,
        (name, task): (&String, &Value),
        commit: &str,
        until: Instant,
        comparison: u64,
    ) -> Fallible<Option<Value>> {
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        if left == 0 {
            return Ok(None);
        }
        let log = kept().join(format!("logs/{comparison}-{name}-{}.jsonl", variant.name));
        let prompt = task["prompt"].as_str().ok_or("no prompt")?.to_owned() + RULES;
        let mut agent = variant.agent(given, &prompt, RUN.min(left))?;
        let began = Instant::now();
        let status = agent.stdout(fs::File::create(&log)?).status()?;
        let seconds = began.elapsed().as_secs();
        let cut = matches!(status.code(), Some(124 | 137));
        let judged = judge(&variant.workspace(), commit, task);
        put_back(&variant.workspace(), commit)?;
        if cut && left < RUN {
            return Ok(None);
        }
        let read = if given.provider().is_some() {
            read_opencode
        } else {
            read_claude
        };
        // Not as text, because it may end in the middle of a character.
        let ended = read(&String::from_utf8_lossy(&fs::read(&log)?));
        let ended = ended.map_err(|error| format!("{error}: {}", log.display()))?;
        let end = if cut { "timeout" } else { &ended.end };
        if end.is_empty() {
            return Err(format!("{status}, and no end: {}", log.display()).into());
        }
        let why = match judged? {
            _ if cut => "too slow".to_owned(),
            Some(why) => why,
            None if task["patch"].is_string() => String::new(),
            None => compare_answer(&ended.answer, &task["expected"]),
        };
        let right = why.is_empty();
        let said = if right { "right" } else { &why };
        let asked = ended
            .tools
            .iter()
            .filter(|(name, _)| name.contains("scia_"));
        let asked: usize = asked.map(|(_, calls)| calls).sum();
        eprintln!(
            "{name} {}: {seconds} s, {asked} calls of scia, {said}",
            variant.name
        );
        // What a cut run has used stands in no log.
        let dollars = if cut { given.of_a_run() } else { ended.dollars };
        Ok(Some(json!({
            "comparison": comparison, "model": given.model, "task": name, "variant": variant.name,
            "build": variant.build, "end": end, "right": right, "why": why, "seconds": seconds,
            "inputTokens": (!cut).then_some(ended.input_tokens),
            "outputTokens": (!cut).then_some(ended.output_tokens),
            "dollars": dollars, "tools": ended.tools,
        })))
    }

    /// What is wrong with the sources that the agent has left.
    fn judge(workspace: &Path, commit: &str, task: &Value) -> Fallible<Option<String>> {
        unlock(workspace);
        // Also what it has committed.
        git(workspace, &["reset", "--quiet", commit])?;
        let got = changed(workspace)?;
        put_back(workspace, commit)?;
        if let Some(patch) = task["patch"].as_str() {
            let patch = tasks().join(patch).display().to_string();
            git(workspace, &["apply", &patch])?;
        }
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

    fn table(rows: &[Value], given: &Given) -> String {
        // The comparisons of each task, with one row for each variant.
        let mut tasks: BTreeMap<&str, BTreeMap<u64, Vec<&Value>>> = BTreeMap::new();
        for variant in &given.variants {
            let same = |row: &&Value| {
                row["model"] == given.model
                    && row["variant"] == *variant.name
                    && row["build"] == *variant.build
            };
            for row in rows.iter().filter(same) {
                let task = tasks.entry(row["task"].as_str().unwrap_or_default());
                let comparison = row["comparison"].as_u64().unwrap_or_default();
                task.or_default().entry(comparison).or_default().push(row);
            }
        }
        for comparisons in tasks.values_mut() {
            comparisons.retain(|_, rows| rows.len() == given.variants.len());
        }
        let names: Vec<&str> = given.variants.iter().map(|one| one.name.as_str()).collect();
        let lines = "|---".repeat(names.len());
        let mut table = format!("| task | {} |\n|---{lines}|\n", names.join(" | "));
        let mut all: Vec<Cell> = names.iter().map(|_| Cell::default()).collect();
        for (task, comparisons) in tasks {
            let of = |at: usize| comparisons.values().map(move |rows| rows[at]);
            // The tokens of a cut run are not known, and without it the others would seem to read more.
            let read = |rows: &&Vec<&Value>| rows.iter().all(|row| row["inputTokens"].is_u64());
            let tokens = |at: usize| {
                let whole = comparisons.values().filter(read);
                median(whole.map(|rows| &rows[at]["inputTokens"]))
            };
            let cells =
                (0..names.len()).map(|at| Cell::of(&of(at).collect::<Vec<_>>(), tokens(at)));
            let cells: Vec<Cell> = cells.collect();
            all.iter_mut()
                .zip(&cells)
                .for_each(|(all, cell)| all.add(cell));
            table += &line(task, &cells);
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
            for wrong in [
                "a=b",
                "m,n",
                "m,a=,a=b",
                "m,a/b=c",
                "m,--minutes",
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

        #[test]
        fn the_table_has_only_whole_comparisons_of_this_model_and_these_builds() {
            let mut given = given("m,search=,scia=a mcp").unwrap();
            given.variants[1].build = "new".to_owned();
            let row = |comparison: u64,
                       model: &str,
                       task: &str,
                       build: &str,
                       right: bool,
                       seconds: u64| {
                let variant = if build.is_empty() { "search" } else { "scia" };
                json!({"comparison": comparison, "model": model, "task": task, "variant": variant, "build": build,
                    "right": right, "seconds": seconds, "inputTokens": 1000 * seconds, "dollars": 0.01})
            };
            let cut = |mut row: Value| {
                row["inputTokens"] = Value::Null;
                row
            };
            let rows = [
                row(1, "m", "c1", "", true, 30),
                row(1, "m", "c1", "new", true, 10),
                row(2, "m", "c1", "", false, 40),
                cut(row(2, "m", "c1", "new", false, 240)),
                row(3, "m", "c2", "", true, 5),
                row(3, "m", "c2", "new", true, 6),
                row(6, "m", "c3", "", true, 5),
                cut(row(6, "m", "c3", "new", false, 240)),
                // None of these has both.
                row(4, "m", "c1", "", true, 1),
                row(4, "m", "c1", "old", true, 1),
                row(5, "n", "c1", "", true, 1),
                row(5, "n", "c1", "new", true, 1),
            ];
            let expected = "| task | search | scia |\n|---|---|---|\n\
                | c1 | 1 of 2, 35 s, 30k, $0.02 | 1 of 2, 125 s, 10k, $0.02 |\n\
                | c2 | 1 of 1, 5 s, 5k, $0.01 | 1 of 1, 6 s, 6k, $0.01 |\n\
                | c3 | 1 of 1, 5 s, –, $0.01 | 0 of 1, 240 s, –, $0.01 |\n\
                | all | 3 of 4, 45 s, 35k, $0.04 | 2 of 4, 371 s, 16k, $0.04 |\n";
            assert_eq!(table(&rows, &given), expected);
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
            let read_only = json!({});
            assert_eq!(judge(place, first.trim(), &read_only).unwrap(), None);
            fs::write(place.join("a.rs"), "fn b() {}\n").unwrap();
            git(place, &["add", "."]).unwrap();
            commit().unwrap();
            let wrong = Some("wrong changes: a.rs".to_owned());
            assert_eq!(judge(place, first.trim(), &read_only).unwrap(), wrong);
            // And all is as before, also after a git that was killed.
            fs::write(place.join(".git/index.lock"), "").unwrap();
            assert_eq!(judge(place, first.trim(), &read_only).unwrap(), None);
        }
    }
}
