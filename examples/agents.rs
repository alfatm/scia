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
//! each run, a log of each run, and `runs.jsonl`. The table is of all its rows with this model and these builds, so that a second
//! call adds to the first.

#[cfg(unix)]
fn main() {
    std::process::exit(unix::main());
}

#[cfg(not(unix))]
fn main() {
    eprintln!("the wrapper around scia is a shell script, so this needs Linux or macOS");
    std::process::exit(2);
}

#[cfg(unix)]
mod unix {
    use std::collections::{BTreeMap, BTreeSet};
    use std::error::Error;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const USAGE: &str = "agents MODEL [NAME=COMMAND]… [--minutes 10] [--rounds 100] [--dollars 1]";
    const RULES: &str = "\nDo not build or run the programs of this workspace, only check them. Work only in the current directory. Do not commit.";
    /// The longest run; one that takes longer is wrong.
    const RUN: u64 = 240;
    /// The most that one run may cost.
    const RUN_DOLLARS: f64 = 0.5;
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
            for variant in &mut given.variants {
                variant.find()?;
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
        let outcome = compare(&given);
        for variant in &given.variants {
            variant.stop();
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
        Ok(given)
    }

    impl Given {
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
                build: "none".to_owned(),
            })
        }

        /// The binary, wherever it is called from.
        fn find(&mut self) -> Fallible<()> {
            if let Some(program) = self.command.first_mut() {
                let binary = fs::read(&*program).map_err(|error| format!("{program}: {error}"))?;
                *program = fs::canonicalize(&*program)?.display().to_string();
                let arguments = self.command[1..].join(" ");
                let digest = Sha256::new().chain_update(binary).chain_update(arguments);
                self.build = hex::encode(&digest.finalize()[..4]);
            }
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

        fn prepare(&self, given: &Given, commit: &str) -> Fallible<()> {
            let (directory, workspace) = (self.directory(), self.workspace());
            for name in ["bin", "tmp", "config", "opencode/config/opencode"] {
                fs::create_dir_all(directory.join(name))?;
            }
            if !workspace.exists() {
                let unready = directory.join("unready");
                let from = kept().join("helix");
                run(Command::new("cp")
                    .arg("-a")
                    .arg("--reflink=auto")
                    .args([&from, &unready]))?;
                fs::rename(unready, &workspace)?;
            }
            // An interrupted run may have left changes.
            put_back(&workspace, commit)?;
            let user = PathBuf::from(std::env::var("HOME")?).join(".config");
            let backend = directory.join("config/lspctl");
            fs::create_dir_all(&backend)?;
            fs::copy(user.join("lspctl/config.toml"), backend.join("config.toml"))?;
            fs::write(self.scia(), self.wrapper())?;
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
                fs::write(file, config.to_string())?;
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

        fn wrapper(&self) -> String {
            let Some(program) = self.command.first() else {
                return "#!/bin/sh\necho 'scia: not found' >&2\nexit 127\n".to_owned();
            };
            let directory = self.directory().display().to_string();
            // The refused ones would write into the user's own settings.
            format!(
                "#!/bin/sh\n\
                 case \"$1 $2\" in setup*|\"mcp install\"*|\"skill install\"*) echo 'not in this benchmark' >&2; exit 1;; esac\n\
                 export XDG_STATE_HOME='{directory}/state' XDG_CONFIG_HOME='{directory}/config'\n\
                 exec '{program}' \"$@\"\n"
            )
        }

        /// The MCP server as a client has it in its settings, which `shape` gives; none without scia.
        fn server(&self, shape: impl Fn(Vec<String>) -> Value) -> Value {
            if self.command.is_empty() {
                return json!({});
            }
            let program = [self.scia().display().to_string()];
            json!({"scia": shape([&program, &self.command[1..]].concat())})
        }

        fn agent(&self, given: &Given, prompt: &str, seconds: u64, dollars: f64) -> Command {
            let directory = self.directory();
            // Ends with 124, or with 137 when the agent had to be killed.
            let mut agent = Command::new("timeout");
            agent.arg("--kill-after=5").arg(seconds.to_string());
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
                agent.env("TMPDIR", directory.join("tmp"));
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
                agent.args(["--max-budget-usd", &dollars.to_string()]);
                agent.args(["--permission-mode", "acceptEdits"]);
                agent.args(["--allowedTools", tools, "--disallowedTools", closed]);
            }
            agent
        }

        /// Without the credentials of the provider, and with no server left behind.
        fn stop(&self) {
            let _ = fs::remove_dir_all(self.directory().join("opencode/config"));
            if !self.command.is_empty() && self.workspace().exists() {
                let mut stop = Command::new(self.scia());
                stop.args([
                    "backend",
                    "session",
                    "stop",
                    "--workspace",
                    ".",
                    "--server",
                    "rust",
                ]);
                let _ = run(stop.current_dir(self.workspace()));
            }
        }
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

    fn put_back(workspace: &Path, commit: &str) -> Fallible<()> {
        git(workspace, &["checkout", "--quiet", "--force", commit])?;
        // Not what git ignores, or everything would be built anew.
        git(workspace, &["clean", "-fdq"])?;
        Ok(())
    }

    fn tasks() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/benchmarks")
    }

    fn compare(given: &Given) -> Fallible<()> {
        let tasks = fs::read_to_string(tasks().join("agent-tasks.json"))?;
        let tasks: Value = serde_json::from_str(&tasks)?;
        let repository = |name: &str| tasks["repository"][name].as_str().ok_or("no repository");
        let (url, commit) = (repository("url")?, repository("commit")?);
        clone(url, commit)?;
        for variant in &given.variants {
            variant.prepare(given, commit)?;
        }
        let tasks: Vec<(&String, &Value)> =
            tasks["tasks"].as_object().into_iter().flatten().collect();
        let until = Instant::now() + Duration::from_secs_f64(given.minutes * 60.0);
        let (mut longest, mut spent) = (Duration::ZERO, 0.0);
        for number in 0..given.rounds * tasks.len() {
            let began = Instant::now();
            if until.saturating_duration_since(began) <= longest || spent >= given.dollars {
                break;
            }
            let task = tasks[number % tasks.len()];
            let once = |variant| once(given, variant, task, commit, until, given.dollars - spent);
            // Not always the same one first.
            let first = number % given.variants.len();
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
        fs::create_dir_all(kept().join("logs"))?;
        if ready.exists() {
            return Ok(());
        }
        eprintln!("downloading and building {url}, only this once");
        fs::create_dir_all(&unready)?;
        git(&unready, &["init", "--quiet"])?;
        git(&unready, &["fetch", "--quiet", "--depth=1", url, commit])?;
        git(&unready, &["checkout", "--quiet", "--force", commit])?;
        let mut check = Command::new("cargo");
        run(check
            .args(["check", "--workspace", "--tests"])
            .current_dir(&unready))?;
        fs::rename(unready, ready)?;
        Ok(())
    }

    /// None when the time of the whole benchmark was over before the agent was ready.
    fn once(
        given: &Given,
        variant: &Variant,
        (name, task): (&String, &Value),
        commit: &str,
        until: Instant,
        dollars: f64,
    ) -> Fallible<Option<Value>> {
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        if left == 0 {
            return Ok(None);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let log = kept().join(format!("logs/{now}-{name}-{}.jsonl", variant.name));
        let prompt = task["prompt"].as_str().ok_or("no prompt")?.to_owned() + RULES;
        let mut agent = variant.agent(given, &prompt, RUN.min(left), dollars.min(RUN_DOLLARS));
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
        eprintln!("{name} {}: {seconds} s, {said}", variant.name);
        Ok(Some(json!({
            "model": given.model, "task": name, "variant": variant.name, "build": variant.build, "end": end,
            "right": right, "why": why, "seconds": seconds, "inputTokens": ended.input_tokens,
            "outputTokens": ended.output_tokens, "dollars": ended.dollars, "tools": ended.tools,
        })))
    }

    /// What is wrong with the sources that the agent has left.
    fn judge(workspace: &Path, commit: &str, task: &Value) -> Fallible<Option<String>> {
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
        // Of any language, or the end of a block would be taken for the start of the next one.
        let fences: Vec<(usize, &str)> = answer
            .split_inclusive('\n')
            .scan(0, |at, line| {
                *at += line.len();
                Some((*at, line))
            })
            .filter(|(_, line)| line.trim_start().starts_with("```"))
            .collect();
        let Some([(from, _), (to, fence)]) = fences.as_chunks::<2>().0.last() else {
            return "no block in the answer".to_owned();
        };
        let got: Value = match serde_json::from_str(&answer[*from..to - fence.len()]) {
            Ok(got) => got,
            Err(error) => return format!("no JSON in the answer: {error}"),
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
                    let name = part["tool"].as_str().unwrap_or_default().to_owned();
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
        let ours: Vec<&Value> = rows
            .iter()
            .filter(|row| row["model"] == given.model)
            .collect();
        let tasks: BTreeSet<&str> = ours.iter().filter_map(|row| row["task"].as_str()).collect();
        let names: Vec<&str> = given.variants.iter().map(|one| one.name.as_str()).collect();
        let mut table = format!(
            "| task | {} |\n|---{}|\n",
            names.join(" | "),
            "|---".repeat(names.len())
        );
        for task in tasks.into_iter().map(Some).chain([None]) {
            let cells = given.variants.iter().map(|variant| {
                let of_variant = |row: &&&Value| {
                    row["variant"] == *variant.name
                        && row["build"] == *variant.build
                        && task.is_none_or(|task| row["task"] == task)
                };
                cell(&ours.iter().filter(of_variant).copied().collect::<Vec<_>>())
            });
            let cells: Vec<String> = cells.collect();
            table += &format!("| {} | {} |\n", task.unwrap_or("all"), cells.join(" | "));
        }
        table
    }

    /// Right answers, and the medians of the time and of the tokens that the model has read.
    fn cell(rows: &[&Value]) -> String {
        if rows.is_empty() {
            return "–".to_owned();
        }
        let median = |name: &str| {
            let mut values: Vec<u64> = rows.iter().filter_map(|row| row[name].as_u64()).collect();
            values.sort_unstable();
            values.get(values.len() / 2).copied().unwrap_or_default()
        };
        let right = rows.iter().filter(|row| row["right"] == true).count();
        let dollars: f64 = rows.iter().filter_map(|row| row["dollars"].as_f64()).sum();
        let mut cell = format!(
            "{right} of {}, {} s, {}k",
            rows.len(),
            median("seconds"),
            median("inputTokens") / 1000
        );
        if dollars > 0.0 {
            cell += &format!(", ${dollars:.2}");
        }
        cell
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
            assert_eq!(
                compare_answer("x and y", &expected),
                "no block in the answer"
            );
            assert!(compare_answer("```\nx\n```", &expected).starts_with("no JSON"));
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
            let begun = format!("{}{call}\n", step("I look", "tool-calls"));
            assert_eq!(read_opencode(&begun).unwrap().end, "");
            let ended = read_opencode(&(begun + &step("it", "stop"))).unwrap();
            assert_eq!((&*ended.end, &*ended.answer), ("stop", "it"));
            assert_eq!((ended.input_tokens, ended.output_tokens), (222, 10));
            assert_eq!(ended.tools["scia_refs"], 1);
            assert!(read_opencode(r#"{"type": "error", "error": {}}"#).is_err());
        }

        #[test]
        fn the_table_has_only_rows_of_this_model_and_these_builds() {
            let given = given("m,search=,scia=a mcp").unwrap();
            let row = |model: &str, variant: &str, build: &str, right: bool, seconds: u64| {
                json!({"model": model, "task": "c1", "variant": variant, "build": build, "right": right,
                    "seconds": seconds, "inputTokens": 1000 * seconds, "dollars": 0.01})
            };
            let rows = [
                row("m", "search", "none", true, 30),
                row("m", "search", "none", false, 90),
                row("m", "search", "none", true, 40),
                row("n", "search", "none", true, 1),
                row("m", "scia", "of before", true, 1),
            ];
            let cells = "2 of 3, 40 s, 40k, $0.03 | –";
            let expected = format!(
                "| task | search | scia |\n|---|---|---|\n| c1 | {cells} |\n| all | {cells} |\n"
            );
            assert_eq!(table(&rows, &given), expected);
        }
    }
}
