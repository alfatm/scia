//! Measures the release build of scia against its budgets, and prints one JSON document. 64-bit Linux only.
//!
//! ```console
//! $ cargo build --release --locked
//! $ cargo run --release --locked --example measure -- --lspctl PATH --clone REPOSITORY > measured.json
//! ```
//!
//! `--lspctl` is a release build of the lspctl command at the commit `Cargo.toml` pins, so that both programs talk to
//! one Owner. Memory alone is measured in minutes, needs no lspctl, and depends little on what else the machine does:
//!
//! ```console
//! $ cargo run --release --locked --example measure -- memory REPOSITORY SYMBOL [REPOSITORY SYMBOL]… > memory.json
//! ```
//!
//! How fast symbols are found in a project of any size, which is used where it stands. Prepare a copy for this with
//! `cargo check`, so that its lock file is there and nothing is downloaded: the server builds in its `target`. A symbol that
//! several have the name of needs its path, `Type/method`:
//!
//! ```console
//! $ cargo run --release --locked --example measure -- project DIRECTORY SYMBOL [SYMBOL]… > project.json
//! ```
//!
//! `--clone` is a git repository with a larger Rust workspace; it is cloned, never touched. The workspaces,
//! the configuration and the state are temporary, and every Owner that was started is stopped at the end.

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn main() {
    linux::main();
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn main() {
    eprintln!("the measurements read /proc, so they need 64-bit Linux");
    std::process::exit(2);
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod linux {
    use std::collections::BTreeSet;
    use std::ffi::{OsStr, OsString, c_int, c_long};
    use std::hint::black_box;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::rc::Rc;
    use std::sync::Barrier;
    use std::time::{Duration, Instant};

    use lspctl::{Evidence, SourcePosition};
    use scia::backend::{Session, SourceFile};
    use scia::cli::{Parsed, parse};
    use scia::commands::symbol_item;
    use scia::navigation::{Occurrence, Refs, refs};
    use scia::output::{Completeness, Format, Meta, Report, Success};
    use scia::pages::Page;
    use scia::symbols::{Resolution, Selector, Symbol, from_document_symbols, resolve};
    use scia::text::{PositionEncoding, Snapshot};
    use scia::unresolved::Shown;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    const SAMPLES: usize = 100;
    /// Where a command may take a second.
    const SAMPLES_OF_A_PROJECT: usize = 20;
    const COLD_STARTS: usize = 3;
    const RECORDS: usize = 1000;
    const SERVICE: &str = "src/service.rs";
    /// The word that makes this program the parent of the one whose memory is measured.
    const PEAK: &str = "peak-memory-of";
    /// The word that makes this program a client of the Owner, in the environment that Owner belongs to.
    const REFERENCES: &str = "build-references";
    /// The word for the memory of every process behind an agent, and nothing else.
    const MEMORY: &str = "memory";
    /// The word for the times in a project that is prepared already.
    const PROJECT: &str = "project";
    /// How many agents work in one workspace, each with a `scia mcp` of its own.
    const AGENTS: usize = 8;

    pub fn main() {
        let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
        if arguments.first().is_some_and(|word| word == PEAK) {
            println!("{}", peak_of_child(&arguments[1..]));
            return;
        }
        if arguments.first().is_some_and(|word| word == REFERENCES) {
            let (locations, grouped) = (build_references(false), build_references(true));
            println!(
                "{}",
                json!({"locations": locations, "groupedWithSource": grouped})
            );
            return;
        }
        if cfg!(debug_assertions) {
            panic!("measure a release build: cargo run --release --example measure");
        }
        if arguments.first().is_some_and(|word| word == MEMORY) {
            let bench = Bench::new(None);
            let mut document = bench.versions();
            let (pairs, rest) = arguments[1..].as_chunks::<2>();
            assert!(rest.is_empty() && !pairs.is_empty(), "REPOSITORY SYMBOL");
            document["workspaces"] = pairs
                .iter()
                .map(|[repository, symbol]| {
                    let symbol = symbol.to_str().unwrap();
                    progress(symbol, || of_agents(&bench, repository.as_ref(), symbol))
                })
                .collect();
            println!("{document}");
            return;
        }
        if arguments.first().is_some_and(|word| word == PROJECT) {
            let [directory, symbols @ ..] = &arguments[1..] else {
                panic!("DIRECTORY SYMBOL");
            };
            let symbols: Vec<&str> = symbols.iter().map(|one| one.to_str().unwrap()).collect();
            let bench = Bench::new(None);
            let mut document = bench.versions();
            document["loadBefore"] = load();
            document["project"] = project(&bench, directory.as_ref(), &symbols);
            document["loadAfter"] = load();
            println!("{document}");
            return;
        }
        let option = |name: &str| {
            let at = arguments.iter().position(|word| word == name);
            let value = at.and_then(|at| arguments.get(at + 1));
            PathBuf::from(value.unwrap_or_else(|| panic!("{name} PATH is missing")))
        };
        let (lspctl, repository) = (option("--lspctl"), option("--clone"));

        let bench = Bench::new(Some(&lspctl));
        let load_before = load();
        let mut document = bench.versions();
        document["loadBefore"] = load_before;
        document["core"] = progress("core", core);
        document["fixture"] = progress("fixture", || fixture(&bench));
        document["worktrees"] = progress("worktrees", || worktrees(&bench));
        document["generated"] = progress("generated", || generated(&bench));
        document["clone"] = progress("clone", || clone(&bench, &repository));
        document["loadAfter"] = load();
        println!("{document}");
    }

    fn progress(name: &str, measure: impl FnOnce() -> Value) -> Value {
        eprintln!("{name} …");
        measure()
    }

    // The machine and the programs.

    struct Bench {
        directory: TempDir,
        scia: PathBuf,
        lspctl: PathBuf,
        /// The directory of cargo, rustc and rust-analyzer.
        toolchain: PathBuf,
    }

    /// A workspace whose Owner is stopped when it goes.
    struct Place<'a> {
        bench: &'a Bench,
        root: PathBuf,
    }

    struct Ran {
        milliseconds: f64,
        stdout: Vec<u8>,
        ok: bool,
    }

    impl Bench {
        /// Without lspctl only for what does not compare with it.
        fn new(lspctl: Option<&Path>) -> Self {
            let own = std::env::current_exe().unwrap();
            let release = own.parent().and_then(Path::parent).unwrap();
            let scia = release.join("scia");
            assert!(scia.is_file(), "first: cargo build --release --locked");
            let server = text(Command::new("rustup").args(["which", "rust-analyzer"]));
            let directory = tempfile::tempdir().unwrap();
            let config = directory.path().join("config/lspctl");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::create_dir_all(directory.path().join("state")).unwrap();
            let configuration = format!(
                "version = 1\n\
                 default_server = \"rust\"\n\
                 routes = [{{ server = \"rust\", language_id = \"rust\", extensions = [\".rs\"] }}]\n\
                 [servers.rust]\n\
                 executable = {}\n",
                json!(server)
            );
            std::fs::write(config.join("config.toml"), configuration).unwrap();
            let bench = Self {
                directory,
                scia,
                lspctl: lspctl
                    .map(|path| scia::paths::canonical(path).expect("--lspctl"))
                    .unwrap_or_default(),
                toolchain: Path::new(&server).parent().unwrap().to_owned(),
            };
            if lspctl.is_none() {
                return bench;
            }
            let commit = |answer: Value, at: &str| answer.pointer(at).cloned().unwrap();
            let ours = json(
                &bench
                    .command(&bench.scia, &["version"])
                    .output()
                    .unwrap()
                    .stdout,
            );
            let theirs = json(
                &bench
                    .command(&bench.lspctl, &["version"])
                    .output()
                    .unwrap()
                    .stdout,
            );
            assert_eq!(
                commit(ours, "/result/backend/commit"),
                commit(theirs, "/result/commit"),
                "--lspctl is another build, which would need an Owner of its own"
            );
            bench
        }

        /// The same few variables for both programs: the environment is part of an Owner's identity.
        fn command(&self, program: &Path, arguments: &[&str]) -> Command {
            let system = [
                self.toolchain.as_path(),
                "/usr/bin".as_ref(),
                "/bin".as_ref(),
            ];
            let mut command = Command::new(program);
            command
                .args(arguments)
                .env_clear()
                .env("HOME", std::env::var_os("HOME").unwrap_or_default())
                .env("PATH", std::env::join_paths(system).unwrap())
                .env("CARGO_NET_OFFLINE", "true")
                .env("XDG_CONFIG_HOME", self.directory.path().join("config"))
                .env("XDG_STATE_HOME", self.directory.path().join("state"))
                .current_dir(self.directory.path())
                .stdin(Stdio::null());
            command
        }

        fn place(&self, name: &str) -> Place<'_> {
            let root = scia::paths::canonical(self.directory.path())
                .unwrap()
                .join(name);
            Place { bench: self, root }
        }

        fn versions(&self) -> Value {
            let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
            let git = |arguments: &[&str]| {
                text(Command::new("git").args(arguments).current_dir(repository))
            };
            let tool =
                |name: &str| text(&mut self.command(&self.toolchain.join(name), &["--version"]));
            let scia = json(
                &self
                    .command(&self.scia, &["version"])
                    .output()
                    .unwrap()
                    .stdout,
            );
            json!({
                "date": text(Command::new("date").args(["-u", "+%FT%TZ"])),
                "commit": git(&["rev-parse", "HEAD"]),
                // Of what the binaries are built from.
                "modified": git(&["status", "--porcelain", "--", "src", "examples", "Cargo.toml", "Cargo.lock"]),
                "scia": scia["result"]["scia"],
                "lspctl": scia["result"]["backend"],
                "rustAnalyzer": tool("rust-analyzer"),
                "rustc": tool("rustc"),
                "cpu": field("/proc/cpuinfo", "model name"),
                "threads": std::thread::available_parallelism().unwrap().get(),
                "memory": field("/proc/meminfo", "MemTotal"),
                "os": field("/etc/os-release", "PRETTY_NAME"),
                "kernel": read("/proc/sys/kernel/osrelease").trim(),
                "samples": SAMPLES,
            })
        }
    }

    impl Place<'_> {
        fn run(&self, program: &Path, arguments: &[&str]) -> Ran {
            let mut command = self.bench.command(program, arguments);
            command.current_dir(&self.root).stderr(Stdio::inherit());
            let started = Instant::now();
            let output = command.output().unwrap();
            Ran {
                milliseconds: milliseconds(started),
                stdout: output.stdout,
                ok: output.status.success(),
            }
        }

        #[track_caller]
        fn good(&self, program: &Path, arguments: &[&str]) -> Ran {
            let ran = self.run(program, arguments);
            let answer = String::from_utf8_lossy(&ran.stdout);
            assert!(ran.ok, "{} {arguments:?}: {answer}", program.display());
            ran
        }

        #[track_caller]
        fn scia(&self, arguments: &[&str]) -> Value {
            json(&self.good(&self.bench.scia, arguments).stdout)
        }

        #[track_caller]
        fn lspctl(&self, arguments: &[&str]) -> Value {
            json(&self.good(&self.bench.lspctl, arguments).stdout)
        }

        /// What `--timings` tells of one command.
        fn timings(&self, arguments: &[&str]) -> Value {
            let all = [arguments, &["--timings"]].concat();
            self.scia(&all)["meta"]["timings"].take()
        }

        fn series(&self, arguments: &[&str]) -> Value {
            self.samples(arguments, SAMPLES)
        }

        fn samples(&self, arguments: &[&str], count: usize) -> Value {
            let sample = |_| self.good(&self.bench.scia, arguments).milliseconds;
            let samples = (0..count).map(sample).collect();
            json!({
                "command": arguments.join(" "),
                "backendCalls": self.timings(arguments)["backendCalls"],
                "ms": statistics(samples),
            })
        }

        /// Both commands in turn, and each of them first in every other pair.
        fn compare(&self, ours: &[&str], theirs: &[&str]) -> Value {
            let (mut scia, mut lspctl) = (Vec::new(), Vec::new());
            for round in 0..SAMPLES {
                for step in 0..2 {
                    if (round + step) % 2 == 0 {
                        scia.push(self.good(&self.bench.scia, ours).milliseconds);
                    } else {
                        lspctl.push(self.good(&self.bench.lspctl, theirs).milliseconds);
                    }
                }
            }
            let pairs = scia.iter().zip(&lspctl);
            let differences = pairs.map(|(ours, theirs)| ours - theirs).collect();
            let (scia, lspctl) = (statistics(scia), statistics(lspctl));
            let p95 = |of: &Value| of["p95"].as_f64().unwrap();
            json!({
                "scia": ours.join(" "),
                "lspctl": theirs.join(" "),
                "differenceOfP95": rounded(p95(&scia) - p95(&lspctl)),
                "pairedDifferenceMs": statistics(differences),
                "sciaMs": scia,
                "lspctlMs": lspctl,
            })
        }

        /// The time from no Owner to the whole answer, and what the command says of it.
        fn cold(&self, arguments: &[&str]) -> Value {
            let all = [arguments, &["--timeout", "10m", "--timings"]].concat();
            let start = |_| {
                self.stop();
                let ran = self.good(&self.bench.scia, &all);
                let mut answer = json(&ran.stdout);
                assert_eq!(answer["meta"]["warnings"], json!([]), "{answer}");
                let timings = answer["meta"]["timings"].take();
                let start = json!({"ms": rounded(ran.milliseconds), "timings": timings});
                (answer["result"].take(), start)
            };
            let (answers, starts): (Vec<Value>, Vec<Value>) = (0..COLD_STARTS).map(start).unzip();
            let warm = self.scia(arguments)["result"].take();
            assert!(answers.iter().all(|cold| *cold == warm), "{answers:?}");
            json!({"command": arguments.join(" "), "starts": starts})
        }

        /// The peak resident memory of the scia process alone, in KiB: the largest of a few runs.
        fn peak(&self, arguments: &[&str]) -> Value {
            let own = std::env::current_exe().unwrap();
            let scia = self.bench.scia.to_str().unwrap();
            let all = [&[PEAK, scia], arguments].concat();
            let peaks = (0..5).map(|_| {
                let ran = self.good(&own, &all);
                let peak = String::from_utf8(ran.stdout).unwrap();
                peak.trim().parse::<u64>().unwrap()
            });
            let answer = self.good(&self.bench.scia, arguments).stdout.len();
            json!({
                "command": arguments.join(" "),
                "peakKiB": peaks.max(),
                "answerBytes": answer,
            })
        }

        /// The Owners of this workspace by the process table, each with its language servers.
        fn owners(&self) -> Vec<(u32, Vec<u32>)> {
            let all = processes();
            let is_owner = |pid: u32| {
                let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let mut words = line.split(|byte| *byte == 0).skip(1);
                let (first, second) = (words.next(), words.next());
                first == Some(b"__owner")
                    && second == Some(self.root.as_os_str().as_encoded_bytes())
            };
            let servers = |owner: u32| {
                let children = all.iter().filter(|(_, parent)| *parent == owner);
                children.map(|(pid, _)| *pid).collect()
            };
            all.iter()
                .filter(|(pid, _)| is_owner(*pid))
                .map(|(pid, _)| (*pid, servers(*pid)))
                .collect()
        }

        fn processes(&self) -> Value {
            let owners = self.owners();
            let servers: usize = owners.iter().map(|(_, servers)| servers.len()).sum();
            json!({
                "owners": owners.len(),
                "languageServers": servers,
                "sessions": self.sessions().len(),
            })
        }

        /// Memory of the one Owner, of its language server, and of what that has started.
        fn memory(&self) -> Value {
            let owners = self.owners();
            let [(owner, servers)] = &owners[..] else {
                panic!("not one Owner: {owners:?}");
            };
            let [server] = servers[..] else {
                panic!("not one language server: {servers:?}");
            };
            let helpers: Vec<Value> = processes()
                .into_iter()
                .filter(|(_, parent)| *parent == server)
                .map(|(pid, _)| resident(pid))
                .collect();
            json!({
                "owner": resident(*owner),
                "languageServer": resident(server),
                "serverChildren": helpers,
            })
        }

        /// The processor time that the one Owner and its language server with its helpers have used, in milliseconds.
        fn cpu(&self) -> [f64; 2] {
            let owners = self.owners();
            let [(owner, servers)] = &owners[..] else {
                panic!("not one Owner: {owners:?}");
            };
            let helpers = processes()
                .into_iter()
                .filter(|(_, parent)| servers.contains(parent))
                .map(|(pid, _)| pid);
            let served = servers.iter().copied().chain(helpers);
            [cpu_milliseconds(*owner), served.map(cpu_milliseconds).sum()]
        }

        /// The Owner generations. An Owner too busy to reply is left out of the list, so an empty one is asked again.
        fn sessions(&self) -> BTreeSet<String> {
            let list = |_| {
                let list = self.scia(&["backend", "session", "list", "--workspace", "."]);
                let sessions = list["result"].as_array().unwrap().iter();
                sessions
                    .map(|session| {
                        let (owner, server) = (&session["ownerGeneration"], &session["serverPid"]);
                        format!("{} {server}", owner.as_str().unwrap())
                    })
                    .collect::<BTreeSet<_>>()
            };
            (0..20)
                .map(list)
                .find(|sessions| !sessions.is_empty())
                .unwrap_or_default()
        }

        fn stop(&self) {
            // Refused when none is running.
            self.run(
                &self.bench.scia,
                &["backend", "session", "stop", "--workspace", "."],
            );
        }
    }

    impl Drop for Place<'_> {
        fn drop(&mut self) {
            self.stop();
            let left = self.owners();
            if !left.is_empty() {
                eprintln!("not stopped in {}: {left:?}", self.root.display());
            }
        }
    }

    // The scenarios.

    fn fixture(bench: &Bench) -> Value {
        let place = bench.place("fixture");
        make_fixture(&place.root);
        let cold = place.cold(&["find", "create"]);
        // rust-analyzer computes much of an answer once, so the first of each kind is not a warm one.
        let refs = ["refs", "UserService/create", "--file", SERVICE];
        let first_refs = rounded(place.good(&bench.scia, &refs).milliseconds);
        let inspect = [
            "inspect",
            "UserService/create",
            "--file",
            SERVICE,
            "--source",
            "--refs",
            "20",
            "--diagnostics",
        ];
        place.scia(&inspect);

        let before = place.sessions();
        let mut result = json!({
            "cold": cold,
            "firstRefsMs": first_refs,
            "overhead": {
                "processOnly": place.compare(&["version"], &["version"]),
                "oneEqualCall": place.compare(
                    &["outline", SERVICE],
                    &["document-symbols", "--file", SERVICE],
                ),
                "find": place.compare(&["find", "create"], &["workspace-symbols", "--query", "create"]),
                "refs": place.compare(
                    &refs,
                    &[
                        "references", "--file", SERVICE, "--line", "7", "--column", "11",
                        "--include-declaration", "false",
                    ],
                ),
            },
            "calls": calls(&place, SERVICE, "UserService/create"),
            "callGraph": [
                place.series(&["calls", "labelled", "--file", SERVICE]),
                place.series(&["calls", "labelled", "--file", SERVICE, "--depth", "3"]),
                place.series(&["calls", "labelled", "--file", SERVICE, "--outgoing"]),
            ],
            "memory": [
                place.peak(&["find", "create"]),
                place.peak(&["read", "UserService/create"]),
                place.peak(&["refs", "UserService/create"]),
                place.peak(&inspect),
            ],
            // What the measuring itself cannot go below.
            "memoryFloor": place.peak(&["version"]),
            "chain": chain(&place, "create", "UserService/create"),
        });
        let parallel: Vec<Value> = [1, 4, 8]
            .map(|clients| {
                let places: Vec<&Place> = vec![&place; clients];
                let before = place.cpu();
                let mut ran = parallel(
                    &places,
                    |_| vec!["find", "create"],
                    |_, answer| answer["result"]["items"].as_array().map(Vec::len) == Some(2),
                );
                let after = place.cpu();
                let commands = (clients * SAMPLES) as f64;
                let used = |of: usize| rounded((after[of] - before[of]) / commands);
                ran["cpuMsPerCommand"] = json!({"owner": used(0), "languageServer": used(1)});
                ran
            })
            .into();
        let parallel = with_waits(parallel);
        result["parallel"] = json!(parallel);
        result["afterwards"] = place.processes();
        result["sameSession"] = json!(before.len() == 1 && place.sessions() == before);
        result["processMemory"] = place.memory();
        result
    }

    /// The backend calls of each command, next to the number of files its answer names.
    fn calls(place: &Place, file: &str, symbol: &str) -> Value {
        let in_file = [symbol, "--file", file];
        let commands: [Vec<&str>; 9] = [
            vec!["outline", file],
            vec!["find", symbol],
            [&["read"], &in_file[..]].concat(),
            vec!["read", symbol],
            [&["refs"], &in_file[..]].concat(),
            [&["refs"], &in_file[..], &["--group-by", "symbol"]].concat(),
            vec!["refs", symbol],
            [
                &["inspect"],
                &in_file[..],
                &["--source", "--refs", "20", "--diagnostics"],
            ]
            .concat(),
            vec![
                "inspect",
                symbol,
                "--source",
                "--refs",
                "20",
                "--diagnostics",
            ],
        ];
        let count = |command: Vec<&str>| {
            let answer = place.scia(&[&command[..], &["--timings"]].concat());
            let result = &answer["result"];
            let refs = result["items"]
                .as_array()
                .or(result["refs"]["items"].as_array());
            let files: BTreeSet<&str> = refs
                .into_iter()
                .flatten()
                .filter_map(|item| item["file"].as_str())
                .collect();
            json!({
                "command": command.join(" "),
                "backendCalls": answer["meta"]["timings"]["backendCalls"],
                "filesInAnswer": files.len(),
            })
        };
        commands.map(count).to_vec().into()
    }

    /// The bytes an agent reads to find a definition, read it and list its uses.
    fn chain(place: &Place, name: &str, symbol: &str) -> Value {
        let scia = |format: &[&str]| {
            let limit = ["--limit", "50"];
            let commands: [Vec<&str>; 3] = [
                [&["find", name], format].concat(),
                [&["read", symbol], format].concat(),
                [&["refs", symbol], &limit[..], format].concat(),
            ];
            commands
                .map(|command| {
                    let bytes = place.good(&place.bench.scia, &command).stdout.len();
                    (format!("scia {}", command.join(" ")), bytes)
                })
                .to_vec()
        };
        let inspect = |format: &[&str]| {
            let command = [&["inspect", symbol, "--source", "--refs", "50"], format].concat();
            let bytes = place.good(&place.bench.scia, &command).stdout.len();
            vec![(format!("scia {}", command.join(" ")), bytes)]
        };

        // Where scia found it is where the plain chain has to end up too.
        let read = place.scia(&["read", symbol])["result"].take();
        let file = read["file"].as_str().unwrap();
        let mut plain = Vec::new();
        let mut lspctl = |arguments: &[&str]| {
            let ran = place.good(&place.bench.lspctl, arguments);
            let command = format!("lspctl {}", arguments.join(" "));
            plain.push((command, ran.stdout.len()));
            json(&ran.stdout)["result"].take()
        };
        let found = lspctl(&["workspace-symbols", "--query", name]);
        let first = read["startLine"].as_u64().unwrap() - 1;
        let last = read["endLine"].as_u64().unwrap() - 1;
        let at = found
            .as_array()
            .unwrap()
            .iter()
            .filter(|found| found["location"]["uri"].as_str().unwrap().ends_with(file))
            .map(|found| &found["location"]["range"]["start"])
            .find(|at| (first..=last).contains(&at["line"].as_u64().unwrap()))
            .expect("the plain search finds the symbol too");
        // The name stands behind nothing but ASCII, so the units of the column do not matter.
        let (line, column) = (at["line"].to_string(), at["character"].to_string());
        let place_of = ["--file", file, "--line", &line, "--column", &column];
        let defined = lspctl(&[&["definition"], &place_of[..]].concat());
        let range = &defined[0]["targetRange"];
        assert_eq!(range["end"]["line"].as_u64(), Some(last), "{defined}");
        let uses = ["--include-declaration", "false", "--limit", "50"];
        lspctl(&[&["references"], &place_of[..], &uses].concat());
        let lines = format!("{},{}p", first + 1, last + 1);
        let source = place.good(Path::new("/usr/bin/sed"), &["-n", &lines, file]);
        plain.insert(2, (format!("sed -n {lines} {file}"), source.stdout.len()));

        let total = |commands: Vec<(String, usize)>| {
            let each = commands
                .iter()
                .map(|(command, bytes)| json!({"command": command, "bytes": bytes}));
            json!({
                "calls": commands.len(),
                "bytes": commands.iter().map(|(_, bytes)| bytes).sum::<usize>(),
                "commands": each.collect::<Vec<_>>(),
            })
        };
        let compact = ["--format", "compact"];
        json!({
            "sciaJson": total(scia(&[])),
            "sciaCompact": total(scia(&compact)),
            "sciaInspectJson": total(inspect(&[])),
            "sciaInspectCompact": total(inspect(&compact)),
            "lspctl": total(plain),
        })
    }

    /// One client per place, all at once, each with its commands one after another.
    fn parallel<'a>(
        places: &[&Place],
        command: impl Fn(usize) -> Vec<&'a str> + Sync,
        right: impl Fn(usize, &Value) -> bool + Sync,
    ) -> Value {
        let barrier = Barrier::new(places.len());
        let started = Instant::now();
        let client = |number: usize| {
            let place = &places[number];
            let arguments = command(number);
            barrier.wait();
            let ran = (0..SAMPLES).map(|_| place.run(&place.bench.scia, &arguments));
            ran.map(|ran| {
                let good = ran.ok && right(number, &json(&ran.stdout));
                (ran.milliseconds, good)
            })
            .collect::<Vec<_>>()
        };
        let ran: Vec<(f64, bool)> = std::thread::scope(|scope| {
            let client = &client;
            let clients: Vec<_> = (0..places.len())
                .map(|number| scope.spawn(move || client(number)))
                .collect();
            let ran = clients.into_iter().map(|client| client.join().unwrap());
            ran.flatten().collect()
        });
        let elapsed = started.elapsed().as_secs_f64();
        json!({
            "clients": places.len(),
            "command": command(0).join(" "),
            "failures": ran.iter().filter(|(_, good)| !good).count(),
            "commandsPerSecond": rounded(ran.len() as f64 / elapsed),
            "ms": statistics(ran.into_iter().map(|(milliseconds, _)| milliseconds).collect()),
        })
    }

    /// Adds what each percentile is above that of one client. The Owner answers one at a time and does not tell how long
    /// a request stood in its queue, so this stands for it; the fight of the clients for cores is in it too.
    fn with_waits(mut ran: Vec<Value>) -> Vec<Value> {
        let alone = ran[0]["ms"].clone();
        for series in &mut ran {
            let above = |name: &str| {
                let [with, without] = [&series["ms"], &alone].map(|of| of[name].as_f64().unwrap());
                rounded(with - without)
            };
            let above = json!({"p50": above("p50"), "p95": above("p95"), "p99": above("p99")});
            series["aboveOneClientMs"] = above;
        }
        ran
    }

    /// One `find` in all workspaces against one command for each, in turn.
    fn together(places: &[&Place]) -> Value {
        let roots = places.iter().map(|place| place.root.to_str().unwrap());
        let options: Vec<&str> = roots.flat_map(|root| ["--workspace", root]).collect();
        let arguments = [&["find", "only_in_"], &options[..]].concat();
        let (mut one, mut each) = (Vec::new(), Vec::new());
        for _ in 0..SAMPLES {
            one.push(
                places[0]
                    .good(&places[0].bench.scia, &arguments)
                    .milliseconds,
            );
            let separate = places.iter().map(|place| {
                let ran = place.good(&place.bench.scia, &["find", "only_in_"]);
                ran.milliseconds
            });
            each.push(separate.sum());
        }
        json!({
            "workspaces": places.len(),
            "oneCommandMs": statistics(one),
            "oneForEachMs": statistics(each),
            "memory": places[0].peak(&arguments),
        })
    }

    fn worktrees(bench: &Bench) -> Value {
        let repository = bench.place("repository");
        make_fixture(&repository.root);
        let git = |arguments: &[&str]| {
            let author = [
                "-c",
                "user.name=measure",
                "-c",
                "user.email=measure@localhost",
            ];
            let mut git = bench.command(Path::new("/usr/bin/git"), &author);
            text(git.args(arguments).current_dir(&repository.root));
        };
        git(&["add", "--all"]);
        git(&["commit", "--quiet", "--message", "fixture"]);
        let names: Vec<String> = (0..4).map(|number| format!("worktree-{number}")).collect();
        let places: Vec<Place> = names.iter().map(|name| bench.place(name)).collect();
        for (number, place) in places.iter().enumerate() {
            git(&[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &names[number],
                place.root.to_str().unwrap(),
            ]);
            let api = place.root.join("src/api.rs");
            let own = format!("{}\npub fn only_in_{number}() {{}}\n", read(&api));
            std::fs::write(api, own).unwrap();
        }
        let places: Vec<&Place> = places.iter().collect();
        // Every worktree is asked for the name they share, and must give only its own symbol.
        let right = |number: usize, answer: &Value| {
            let items = answer["result"]["items"].as_array().unwrap();
            answer["workspace"].as_str() == places[number].root.to_str()
                && items.len() == 1
                && items[0]["path"] == format!("only_in_{number}")
        };
        let command = |_| vec!["find", "only_in_", "--timeout", "2m"];
        let ran = parallel(&places, command, right);
        let processes: Vec<Value> = places.iter().map(|place| place.processes()).collect();
        let sessions: BTreeSet<String> = places.iter().flat_map(|place| place.sessions()).collect();
        // The first command of each client starts its Owner.
        json!({
            "parallelWithColdStart": ran,
            "together": together(&places),
            "afterwards": processes,
            "differentSessions": sessions.len(),
        })
    }

    /// One file with 1000 functions that each use one more.
    fn generated(bench: &Bench) -> Value {
        let place = bench.place("generated");
        std::fs::create_dir_all(place.root.join("src")).unwrap();
        let users = (0..RECORDS)
            .map(|number| format!("pub fn user_{number}() -> u32 {{\n    target()\n}}\n\n"));
        let library = format!(
            "pub fn target() -> u32 {{\n    1\n}}\n\n{}",
            users.collect::<String>()
        );
        let manifest = "[package]\nname = \"generated\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n";
        std::fs::write(place.root.join("src/lib.rs"), library).unwrap();
        std::fs::write(place.root.join("Cargo.toml"), manifest).unwrap();
        init(&place.root);

        let file = "src/lib.rs";
        let refs = ["refs", "target", "--file", file, "--limit", "1000"];
        let grouped = [&refs[..], &["--group-by", "symbol", "--include-source"]].concat();
        let plain = [
            "references",
            "--file",
            file,
            "--line",
            "0",
            "--column",
            "7",
            "--include-declaration",
            "false",
            "--limit",
            "1000",
        ];
        let count = |answer: &Value| answer["result"]["items"].as_array().unwrap().len();
        assert_eq!(
            count(&place.scia(&["outline", file, "--limit", "1000"])),
            RECORDS + 1
        );
        assert_eq!(count(&place.scia(&grouped)), RECORDS);
        assert_eq!(
            place.lspctl(&plain)["result"].as_array().unwrap().len(),
            RECORDS
        );
        let inspect = [
            "inspect",
            "target",
            "--file",
            file,
            "--source",
            "--refs",
            "1000",
            "--group-by",
            "symbol",
            "--diagnostics",
        ];
        json!({
            "outline": place.compare(&["outline", file, "--limit", "1000"], &["document-symbols", "--file", file]),
            "refs": place.compare(&refs, &plain),
            "refsGrouped": place.compare(&grouped, &plain),
            "refsInProcess": json(&place.good(&std::env::current_exe().unwrap(), &[REFERENCES]).stdout),
            "memory": [
                place.peak(&["outline", file, "--limit", "1000"]),
                place.peak(&grouped),
                place.peak(&inspect[..7]),
                place.peak(&inspect),
            ],
        })
    }

    /// Its commit.
    fn make_clone(place: &Place, repository: &Path) -> String {
        let git = |arguments: &[&OsStr]| text(Command::new("git").args(arguments));
        git(&[
            "clone".as_ref(),
            "--quiet".as_ref(),
            repository.as_os_str(),
            place.root.as_os_str(),
        ]);
        git(&[
            "-C".as_ref(),
            place.root.as_os_str(),
            "rev-parse".as_ref(),
            "HEAD".as_ref(),
        ])
    }

    fn rust_lines(root: &Path) -> u64 {
        let mut count = Command::new("sh");
        count.args(["-c", "git ls-files -z '*.rs' | xargs -0 cat | wc -l"]);
        text(count.current_dir(root)).parse().unwrap()
    }

    /// What an agent waits for that gets to know a project: the first answer, and each question after it.
    fn project(bench: &Bench, directory: &Path, symbols: &[&str]) -> Value {
        let root = scia::paths::canonical(directory).unwrap();
        let place = Place { bench, root };
        let cold = progress("cold", || place.cold(&["find", symbols[0]]));
        let of_symbol = |symbol: &&str| {
            let commands: [&[&str]; 4] = [
                &["find", symbol],
                &["refs", symbol],
                &["inspect", symbol, "--source", "--refs", "100"],
                &["calls", symbol],
            ];
            let one = |command: &&[&str]| {
                // The first asks the server what it has not worked out yet.
                let patient = [command, &["--timeout", "10m"][..]].concat();
                let first = place.good(&bench.scia, &patient).milliseconds;
                let mut series = place.samples(command, SAMPLES_OF_A_PROJECT);
                series["firstMs"] = json!(rounded(first));
                series["peakKiB"] = place.peak(command)["peakKiB"].take();
                series
            };
            progress(symbol, || {
                let commands: Vec<Value> = commands.iter().map(one).collect();
                let total = place.scia(&["refs", symbol])["result"]["total"].take();
                json!({"symbol": symbol, "references": total, "commands": commands})
            })
        };
        json!({
            "commit": text(Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&place.root)),
            "rustLines": rust_lines(&place.root),
            "cold": cold,
            "samplesOfEach": SAMPLES_OF_A_PROJECT,
            "symbols": symbols.iter().map(of_symbol).collect::<Vec<_>>(),
            "memory": place.memory(),
        })
    }

    /// The memory of each process while several agents work in one workspace over MCP.
    fn of_agents(bench: &Bench, repository: &Path, symbol: &str) -> Value {
        let place = bench.place(symbol);
        let commit = make_clone(&place, repository);
        let lines = rust_lines(&place.root);
        let alone = alone(bench, &place.root);
        // The answer comes when the index is complete.
        place.scia(&["find", symbol, "--timeout", "10m"]);
        let agents: Vec<Child> = (0..AGENTS)
            .map(|_| {
                let mut command = bench.command(&bench.scia, &["mcp"]);
                command.current_dir(&place.root);
                let piped = command.stdin(Stdio::piped()).stdout(Stdio::piped());
                piped.spawn().unwrap()
            })
            .collect();
        let mut agents: Vec<_> = agents
            .into_iter()
            .map(|mut agent| {
                let answers = BufReader::new(agent.stdout.take().unwrap()).lines();
                (agent, answers)
            })
            .collect();
        for tool in ["refs", "inspect"] {
            // All ask before the first is answered.
            for (agent, _) in &mut agents {
                let mut arguments = json!({"symbol": symbol});
                if tool == "inspect" {
                    arguments = json!({"symbol": symbol, "source": true, "refs": 50});
                }
                let request = json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": tool, "arguments": arguments},
                });
                writeln!(agent.stdin.as_mut().unwrap(), "{request}").unwrap();
            }
            for (_, answers) in &mut agents {
                let answer = json(answers.next().unwrap().unwrap().as_bytes());
                assert_eq!(answer["result"]["isError"], false, "{answer}");
            }
        }
        let servers: Vec<Value> = agents
            .iter()
            .map(|(agent, _)| resident(agent.id()))
            .collect();
        let shared = place.memory();
        for (mut agent, _) in agents {
            // It ends with its input.
            drop(agent.stdin.take());
            assert!(agent.wait().unwrap().success());
        }
        json!({
            "commit": commit,
            "symbol": symbol,
            "rustLines": lines,
            "commands": [
                place.peak(&["find", symbol]),
                place.peak(&["refs", symbol]),
                place.peak(&["inspect", symbol, "--source", "--refs", "50"]),
            ],
            "mcpOfEachAgent": servers,
            "shared": shared,
            "languageServerWithoutScia": alone,
        })
    }

    /// The memory of the language server when it has loaded the workspace for a client that is not scia and asks nothing.
    fn alone(bench: &Bench, root: &Path) -> Value {
        let program = bench.toolchain.join("rust-analyzer");
        let mut command = bench.command(&program, &[]);
        command.current_dir(root).stderr(Stdio::null());
        let piped = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut server = piped.spawn().unwrap();
        let mut requests = server.stdin.take().unwrap();
        let mut answers = BufReader::new(server.stdout.take().unwrap());
        let mut send = |message: Value| {
            let text = message.to_string();
            write!(requests, "Content-Length: {}\r\n\r\n{text}", text.len()).unwrap();
        };
        // Up to the first message that fits.
        let mut receive = |fits: &dyn Fn(&Value) -> bool| {
            let mut message = Value::Null;
            while !fits(&message) {
                let headers = answers.by_ref().lines().map(Result::unwrap);
                let length = headers
                    .take_while(|line| !line.is_empty())
                    .find_map(|line| line.strip_prefix("Content-Length: ")?.parse().ok());
                let mut body = vec![0; length.unwrap()];
                // The empty line behind the header that was found.
                answers.read_line(&mut String::new()).unwrap();
                answers.read_exact(&mut body).unwrap();
                message = json(&body);
            }
        };
        let uri = format!("file://{}", root.display());
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "processId": std::process::id(),
                "rootUri": uri,
                "workspaceFolders": [{"uri": uri, "name": "measured"}],
                "capabilities": {"experimental": {"serverStatusNotification": true}},
            }}),
        );
        receive(&|message| message["id"] == 1);
        send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
        receive(&|message| {
            message["method"] == "experimental/serverStatus"
                && message["params"]["quiescent"] == true
        });
        // It goes on to fill its caches, and says so to nobody who did not ask for progress.
        let mut before = -1.0;
        let mut now = cpu_milliseconds(server.id());
        while now > before {
            std::thread::sleep(Duration::from_secs(3));
            before = now;
            now = cpu_milliseconds(server.id());
        }
        let memory = resident(server.id());
        send(json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown"}));
        receive(&|message| message["id"] == 2);
        send(json!({"jsonrpc": "2.0", "method": "exit"}));
        assert!(server.wait().unwrap().success());
        memory
    }

    fn resident(pid: u32) -> Value {
        let status = format!("/proc/{pid}/status");
        json!({"now": field(&status, "VmRSS"), "peak": field(&status, "VmHWM")})
    }

    fn clone(bench: &Bench, repository: &Path) -> Value {
        let place = bench.place("clone");
        let commit = make_clone(&place, repository);
        let symbol = "ContractFailure";
        let cold = place.cold(&["find", symbol]);
        let refs = ["refs", symbol];
        let first_refs = rounded(place.good(&bench.scia, &refs).milliseconds);
        let inspect = [
            "inspect",
            symbol,
            "--source",
            "--refs",
            "20",
            "--diagnostics",
        ];
        place.scia(&inspect);
        let before = place.sessions();
        json!({
            "commit": commit,
            "cold": cold,
            "firstRefsMs": first_refs,
            "warm": [
                place.series(&["find", symbol]),
                place.series(&["read", symbol]),
                place.series(&refs),
                place.series(&inspect),
            ],
            "references": place.scia(&refs)["result"]["total"],
            "calls": calls(&place, "src/contract.rs", symbol),
            "memory": [
                place.peak(&["find", symbol]),
                place.peak(&["read", symbol]),
                place.peak(&refs),
                place.peak(&inspect),
            ],
            "chain": chain(&place, symbol, symbol),
            "sameSession": before.len() == 1 && place.sessions() == before,
            "processMemory": place.memory(),
        })
    }

    // The parts that need no server.

    fn core() -> Value {
        // 100 impl blocks with nine methods each, as rust-analyzer nests them.
        let (text, symbols) = document(RECORDS / 10);
        let uri = "file:///workspace/src/lib.rs";
        let build = |format: Format| {
            let started = Instant::now();
            let snapshot = Snapshot::from_text(text.clone());
            let normal = from_document_symbols(&symbols, uri, &snapshot, PositionEncoding::Utf8);
            let source = SourceFile {
                file: "src/lib.rs".to_owned(),
                uri: uri.to_owned(),
                snapshot: Rc::new(snapshot),
                symbols: normal.unwrap(),
                evidence: evidence(),
            };
            let item = |symbol: &Symbol| {
                let mut item = symbol_item(&source, symbol);
                item["depth"] = json!(symbol.depth() + 1);
                item
            };
            let items: Vec<Value> = source.symbols.iter().map(item).collect();
            assert_eq!(items.len(), RECORDS);
            black_box(answer(
                "outline",
                json!({"file": source.file, "items": items}),
                format,
            ));
            milliseconds(started)
        };
        let reference = |number: usize| {
            json!({
                "file": "src/lib.rs", "line": number + 1, "column": 5, "endLine": number + 1,
                "endColumn": 11, "symbol": format!("impl Type{number}/method"), "text": "target()",
            })
        };
        let references: Vec<Value> = (0..RECORDS).map(reference).collect();
        let list = |format: Format| {
            let result = json!({"total": RECORDS, "items": references.clone()});
            let started = Instant::now();
            black_box(answer("refs", result, format));
            milliseconds(started)
        };

        let (text, symbols) = document(1000);
        let snapshot = Snapshot::from_text(text);
        let symbols =
            from_document_symbols(&symbols, uri, &snapshot, PositionEncoding::Utf8).unwrap();
        assert_eq!(symbols.len(), 10_000);
        let look = |selector: &str| {
            let sample = |_| {
                let started = Instant::now();
                let selector = Selector::parse(selector).unwrap();
                let found = resolve(black_box(&symbols), std::slice::from_ref(&selector), None);
                let taken = milliseconds(started);
                assert!(matches!(found, Resolution::One(_)));
                taken
            };
            statistics((0..SAMPLES).map(sample).collect())
        };
        let series =
            |sample: &dyn Fn() -> f64| statistics((0..SAMPLES).map(|_| sample()).collect());
        json!({
            "records": RECORDS,
            "outlineJsonMs": series(&|| build(Format::Json)),
            "outlineCompactMs": series(&|| build(Format::Compact)),
            "printReferencesJsonMs": series(&|| list(Format::Json)),
            "printReferencesCompactMs": series(&|| list(Format::Compact)),
            "lookupSymbols": symbols.len(),
            "lookupQualifiedMs": look("Type999/method_8"),
            "lookupUniqueNameMs": look("only_999"),
        })
    }

    /// All that scia does for the 1000 references of the generated workspace once it knows the symbol, against the one
    /// backend call in it. The difference is the building of the answer.
    fn build_references(group: bool) -> Value {
        let line = "scia refs target --file src/lib.rs --timings";
        let words: Vec<OsString> = line.split(' ').map(OsString::from).collect();
        let Parsed::Run(cli) = parse(&words) else {
            panic!("refused: {line}");
        };
        let scia::cli::Command::Refs { target, .. } = &cli.command else {
            panic!("not refs: {line}");
        };
        let mut session = Session::open(&cli.options, None).unwrap();
        let place = Occurrence::named(&mut session, target).unwrap();
        let options = Refs {
            count: false,
            page: Page::first(RECORDS),
            within: None,
            group,
            source: group,
            declaration: false,
            unresolved: Shown::USUAL,
        };
        let backend = lspctl::Backend::open(Path::new(session.workspace()), None, None).unwrap();
        let at = SourcePosition { line: 0, column: 7 };
        let mut calls = Value::Null;
        let mut whole = || {
            let started = Clocks::now();
            let part = refs(&mut session, &place, &options).unwrap();
            let (result, meta) = part.answer(&session);
            calls = meta.timings.as_ref().unwrap()["backendCalls"].clone();
            black_box(print("refs", result, meta, Format::Json));
            started.taken()
        };
        let call = || {
            let started = Clocks::now();
            let found = backend.references(Path::new("src/lib.rs"), at, false, RECORDS);
            let taken = started.taken();
            assert_eq!(found.unwrap().result.as_array().unwrap().len(), RECORDS);
            taken
        };
        let (mut wholes, mut alone) = (Vec::new(), Vec::new());
        for round in 0..SAMPLES {
            if round % 2 == 0 {
                wholes.push(whole());
                alone.push(call());
            } else {
                alone.push(call());
                wholes.push(whole());
            }
        }
        // Whether the server is idle and the file of the symbol, then one in each round: nothing else is in the
        // difference.
        assert_eq!(calls, json!(SAMPLES + 2));
        let compared = |clock: fn(&Taken) -> f64| {
            let pairs = wholes.iter().zip(&alone);
            let differences = pairs.map(|(whole, alone)| clock(whole) - clock(alone));
            json!({
                "whole": statistics(wholes.iter().map(clock).collect()),
                "backendCall": statistics(alone.iter().map(clock).collect()),
                "pairedDifference": statistics(differences.collect()),
            })
        };
        json!({"wallMs": compared(|taken| taken.wall), "cpuMs": compared(|taken| taken.cpu)})
    }

    /// The time on the wall, and what this process computed in it: the latter leaves out the waiting for the server,
    /// and for a processor.
    struct Clocks {
        wall: Instant,
        cpu: f64,
    }

    struct Taken {
        wall: f64,
        cpu: f64,
    }

    impl Clocks {
        fn now() -> Self {
            Self {
                cpu: own_cpu_milliseconds(),
                wall: Instant::now(),
            }
        }

        fn taken(&self) -> Taken {
            Taken {
                wall: milliseconds(self.wall),
                cpu: own_cpu_milliseconds() - self.cpu,
            }
        }
    }

    fn answer(command: &'static str, result: Value, format: Format) -> Report {
        let meta = Meta {
            completeness: Completeness::Complete,
            ..Meta::without_server()
        };
        print(command, result, meta, format)
    }

    fn print(command: &'static str, result: Value, meta: Meta, format: Format) -> Report {
        let success = Success {
            command,
            workspace: Some("/workspace".to_owned()),
            result,
            meta,
        };
        // Without a limit, so that every record is printed and none is measured by its absence.
        let report = Report::success(success, format, usize::MAX);
        assert_eq!(report.exit, 0);
        report
    }

    /// The text of `blocks` impl blocks with nine methods each, and the server's answer about it.
    fn document(blocks: usize) -> (String, Value) {
        let mut text = String::new();
        let mut line = 0;
        let mut push = |new: &str| {
            text.push_str(new);
            text.push('\n');
            line += 1;
            line - 1
        };
        let range = |from: (u32, usize), to: (u32, usize)| {
            json!({
                "start": {"line": from.0, "character": from.1},
                "end": {"line": to.0, "character": to.1},
            })
        };
        let mut symbols = Vec::new();
        for block in 0..blocks {
            let first = push(&format!("impl Type{block} {{"));
            let mut methods = Vec::new();
            for method in 0..9 {
                let name = if method == 0 {
                    format!("only_{block}")
                } else {
                    format!("method_{method}")
                };
                let start = push(&format!("    pub fn {name}(&self) -> u32 {{"));
                push("        1");
                let end = push("    }");
                methods.push(json!({
                    "name": name, "kind": 6, "detail": "fn(&self) -> u32", "tags": [], "deprecated": false,
                    "range": range((start, 4), (end, 5)),
                    "selectionRange": range((start, 11), (start, 11 + name.len())),
                }));
            }
            let last = push("}");
            let name = format!("impl Type{block}");
            symbols.push(json!({
                "name": name, "kind": 19, "tags": [], "deprecated": false,
                "range": range((first, 0), (last, 1)),
                "selectionRange": range((first, 5), (first, name.len())),
                "children": methods,
            }));
        }
        (text, json!(symbols))
    }

    fn evidence() -> Evidence {
        Evidence {
            workspace_uri: "file:///workspace/".to_owned(),
            server: "rust".to_owned(),
            session_identity: String::new(),
            owner_generation: String::new(),
            position_encoding: PositionEncoding::Utf8,
            documents: Vec::new(),
            progress: Vec::new(),
            server_status: None,
            refresh_failures: Vec::new(),
        }
    }

    // Helpers.

    fn make_fixture(root: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rust-service");
        text(Command::new("cp").arg("-r").arg(source).arg(root));
        init(root);
    }

    fn init(root: &Path) {
        text(
            Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root),
        );
    }

    fn statistics(samples: Vec<f64>) -> Value {
        let mut sorted = samples.clone();
        sorted.sort_by(f64::total_cmp);
        // The nearest rank: a sample that was measured, never one between two.
        let percentile = |percent: usize| {
            let rank = (sorted.len() * percent).div_ceil(100).max(1);
            rounded(sorted[rank - 1])
        };
        json!({
            "n": sorted.len(),
            "p50": percentile(50),
            "p95": percentile(95),
            "p99": percentile(99),
            "raw": samples.into_iter().map(rounded).collect::<Vec<_>>(),
        })
    }

    fn rounded(milliseconds: f64) -> f64 {
        (milliseconds * 1000.0).round() / 1000.0
    }

    fn milliseconds(since: Instant) -> f64 {
        since.elapsed().as_secs_f64() * 1000.0
    }

    #[track_caller]
    fn text(command: &mut Command) -> String {
        let output = command.stderr(Stdio::inherit()).output().unwrap();
        assert!(
            output.status.success(),
            "{:?} failed",
            command.get_program()
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[track_caller]
    fn json(text: &[u8]) -> Value {
        serde_json::from_slice(text).unwrap()
    }

    fn read(path: impl AsRef<Path>) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// The value behind the first `name` of a file with one field in each line; empty when it has none.
    fn field(path: &str, name: &str) -> String {
        read(path)
            .lines()
            .filter_map(|line| line.split_once([':', '=']))
            .find(|(field, _)| field.trim() == name)
            .map(|(_, value)| value.trim().trim_matches('"').to_owned())
            .unwrap_or_default()
    }

    fn load() -> Value {
        let averages = read("/proc/loadavg");
        let averages = averages.split(' ').take(3);
        averages
            .map(|average| json!(average.parse::<f64>().unwrap()))
            .collect()
    }

    /// Every process with its parent.
    fn processes() -> Vec<(u32, u32)> {
        let entries = std::fs::read_dir("/proc").unwrap();
        let pids = entries.filter_map(|entry| entry.unwrap().file_name().to_str()?.parse().ok());
        pids.filter_map(|pid: u32| {
            // One that has ended meanwhile is no longer of interest.
            let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
            let parent = status.lines().find_map(|line| line.strip_prefix("PPid:"))?;
            Some((pid, parent.trim().parse().ok()?))
        })
        .collect()
    }

    /// Of all threads of a process, and of its children that have ended.
    fn cpu_milliseconds(pid: u32) -> f64 {
        const MILLISECONDS_IN_A_TICK: f64 = 10.0;
        let stat = read(format!("/proc/{pid}/stat"));
        // The name before the last parenthesis may hold spaces. utime, stime, cutime and cstime are the 14th to 17th.
        let (_, fields) = stat.rsplit_once(") ").unwrap();
        let ticks = fields.split(' ').skip(11).take(4);
        let ticks: f64 = ticks.map(|ticks| ticks.parse::<f64>().unwrap()).sum();
        ticks * MILLISECONDS_IN_A_TICK
    }

    unsafe extern "C" {
        fn clock_gettime(clock: c_int, time: *mut [c_long; 2]) -> c_int;
        fn wait4(pid: c_int, status: *mut c_int, options: c_int, usage: *mut Usage) -> c_int;
    }

    /// The processor time of all threads of this process, ended ones included.
    fn own_cpu_milliseconds() -> f64 {
        const CLOCK_PROCESS_CPUTIME_ID: c_int = 2;
        let mut time = [0; 2];
        // SAFETY: `time` has the layout of the kernel's 64-bit `struct timespec`, seconds and nanoseconds.
        let failed = unsafe { clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut time) };
        assert_eq!(failed, 0);
        time[0] as f64 * 1e3 + time[1] as f64 / 1e6
    }

    /// `struct rusage`: two times of two words each, the peak memory in KiB, and thirteen words more.
    #[repr(C)]
    #[derive(Default)]
    struct Usage {
        times: [c_long; 4],
        peak: c_long,
        rest: [c_long; 13],
    }

    /// Runs the program with no output, and gives its peak resident memory in KiB.
    ///
    /// A process inherits the peak of the one that started it, so this runs in a small process of its own.
    // It is waited for, by `wait4`.
    #[allow(clippy::zombie_processes)]
    fn peak_of_child(words: &[OsString]) -> c_long {
        let child = Command::new(&words[0])
            .args(&words[1..])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = c_int::try_from(child.id()).unwrap();
        let (mut status, mut usage) = (0, Usage::default());
        // SAFETY: both pointers are to values that live until the call returns, and `Usage` has the layout of the
        // kernel's `struct rusage`. The child is waited for only here.
        let ended = unsafe { wait4(pid, &mut status, 0, &mut usage) };
        assert_eq!((ended, status), (pid, 0), "the measured command failed");
        usage.peak
    }
}
