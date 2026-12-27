# SCIA: Semantic Code Intelligence for Agents

A high-level layer over a [fork](https://github.com/alfatm/lspctl) of [lspctl](https://crates.io/crates/lspctl) that
gives coding agents symbol-level navigation and editing on top of language servers: find a symbol, its references and its
body; replace, insert before or after a symbol; instead of reading and editing code by lines and grep.

One binary finds, lists, reads and changes symbols and answers questions about them. Rust, TypeScript and Svelte are
tested, on Linux x86_64; what else was tried is in [docs/compatibility.md](https://github.com/alfatm/scia/blob/main/docs/compatibility.md).

## Install

```sh
cargo install scia --locked && scia setup
```

That is all: start a new session of your agent, in any project. The setup is one for all of them, and each is served by the
servers of the languages it has. It takes Rust 1.89 or newer with rustup, and npm with Node 22.22.2
or newer for TypeScript and Svelte. With [mise](https://mise.jdx.dev): `mise use --global cargo:scia`, then `scia setup`.

| `scia setup` | How |
|---|---|
| installs the language servers | rust-analyzer as a component of rustup; those of TypeScript and Svelte with npm, 60 MB, into `~/.local/share/scia` and nowhere else |
| configures them | writes `~/.config/lspctl/config.toml`. One that you wrote yourself is left as it is |
| connects Claude Code and OpenCode, for all projects | by their own command, `claude mcp add` and `opencode mcp add`. T3 Code runs these two, so it has scia as well |

Run it again after a change of the Rust toolchain or an update of scia, or to get what was missing the first time. A server that
works stays when a newer one cannot be had. `scia doctor --start --format compact` in a project tells whether everything works there.

**What you get:** where the work is to find every place, the agent spends far fewer tokens, 40 to 60% fewer in most of these
tasks. Claude Code in a workspace of 587,000 lines, against the same agent with text search and the compiler:

| Task | Input tokens |
|---|---|
| find who calls one of many methods of the same name | 40 to 60% fewer |
| rename a method with a common name | 25 to 60% fewer |
| tell which of eight methods are unused | about 40% fewer |
| list all 147 uses of a method | 93% fewer; all five lists were right, against three of five without scia |
| add a parameter to a function, change a text | no gain: the compiler and text search do that as well |

These are medians of three to five runs. scia was improved on the list and the rename of a common name, so expect less than
their best figures. The agent was Opus 5.5, and ran scia as a command, with the text of `scia skill install` in its CLAUDE.md.

**Fewer wrong answers in a large workspace.** A small model, Haiku 5.5, through MCP as `scia setup` connects it, on five such
tasks in the same 587,000 lines:

| | With text search | With scia |
|---|---|---|
| right answers | 50 of 62 | 117 of 119 |
| the list of all 147 uses | 3 of 9 | 35 of 35 |
| input tokens, medians of the five tasks added up | 3.7 million | 0.9 million |

Text search shows the name and not whose it is, so the agent counts calls of a namesake and loses real ones among hundreds of
hits.

**Where it gains little:** in three projects of 100,000 to 300,000 lines, on six tasks that scia was not improved on, the same
model was right in 72 of 72 runs with scia and in 72 of 72 without. With scia the runs cost about 20% less in Rust and
TypeScript, and no less in Svelte.

The descriptions of the tools take about 5,000 tokens where the client loads them all at the start.

**What it takes:** scia itself is small. The gigabytes you may see belong to rust-analyzer, which needs them for any client,
an editor too. Eight agents at work in that same workspace of 587,000 lines:

| Process | Memory |
|---|---|
| `scia mcp`, for each agent | 7 MiB |
| the background process of scia, one for all eight | 50 MiB |
| rust-analyzer, one for all eight | 2.5 GiB, of which 2.2 GiB before anybody asks it anything, also without scia |
| its macro servers | 0.2 GiB |

Each worktree has a rust-analyzer of its own, and so does an editor. The one of scia ends after 10 minutes without a question;
`scia backend session list` shows them, `… stop` ends one now. All results:
[docs/benchmarks.md](https://github.com/alfatm/scia/blob/main/docs/benchmarks.md).

## Use

```console
$ scia find create --format compact
impl UserService/create  method  src/service.rs:8-11
impl OrderService/create  method  src/service.rs:20-23
$ scia outline src/service.rs --depth 1
$ scia read UserService/create
$ scia refs UserService/create --format compact
3 references (LSP scope)
  src/api.rs:4:13  service.create(name)
  tests/service.rs:7:22  assert_eq!(users.create("Анна"), "Пользователь 🚀 Анна #1");
  tests/service.rs:22:42  let (_rocket, first) = ("🚀 я", users.create("Eve"));
```

| Command | Answer |
|---|---|
| `find PATTERN`, `outline FILE [--tests]`, `read SYMBOL` | symbols by name, the symbols of a file, one full definition |
| `refs SYMBOL [--in PATH] [--limit N] [--group-by symbol] [--include-source] [--include-declaration]`, `refs SYMBOL --count` | the uses the server knows of, each with its line in the compact form; or how many each file has |
| `definition`, `declaration`, `type-definition`, `implementations SYMBOL` | places in the code |
| `hover SYMBOL` | type, signature and documentation |
| `diagnostics (--file FILE \| SYMBOL \| --all) [--limit N]` | what the server finds wrong, and whether that is `fresh`, `stale` or `unknown` |
| `calls SYMBOL [--outgoing] [--depth N] [--limit N]` | who calls a function, or what it calls, up to 10 calls away |
| `inspect SYMBOL [--source] [--refs N [--group-by symbol]] [--diagnostics]` | all of it in one answer, each part with its own status |

SYMBOL is `name`, `Type/method`, also as `Type::method` or `Type.method`, or `/name` for the top level of a file, narrowed
by `--file` and `--kind`; or `--locator JSON` from an earlier answer. `refs`, `calls`, `hover` and the four that give places
also take `--file FILE --position LINE:COLUMN`. Lines and columns start at 1, and a column counts characters. `--timings` adds
what a command cost.

A long list comes in pages of 100. The first line of the compact form then says `NOT COMPLETE` and names the `--offset` of
the next page, and `refs` tells which files the other uses are in. If the list has changed since, the next page is refused
instead of leaving a use out. `--all` gives everything at once instead, for `refs`, `calls`, `outline`, `find` and `read`: for a
model that can use hundreds of lines, or for a script.

FILE is taken from the current directory or from the root of the project, as answers name it. One that fits a different file
in each is refused (`ambiguous_file`): begin it with `./` for the current directory, or write the whole path.

`find PATTERN --workspace A --workspace B` asks up to 8 projects at once and answers for each on its own, in
`result.workspaces`: one that fails is marked `failed` and costs the others nothing. `--limit`, `--timeout` and
`--max-output-bytes` are for the whole answer. Every other command works in one workspace.

The default output is one JSON object. A name that fits several symbols is refused with the candidates, never guessed.
Only a question about a Rust `Type/method` takes the type's own method before those of its traits, as a call does, and
warns of the others, which may also be of another type of that name (`trait_methods_left_out`); an edit refuses there too.

A change is a preview first. Nothing is written until `apply`, which writes exactly what the preview shows:

```console
$ scia replace UserService/create --stdin < new.rs
$ scia insert --after UserService/create --from-file more.rs
$ scia rename UserService/create register
$ scia delete never_called
$ scia act 'Extract into function' --file src/service.rs --text '1 + 2'
$ scia preview show prv_…
$ scia apply prv_…
```

| Command | What it does |
|---|---|
| `replace`, `insert --before`, `insert --after` | take the definition as it stands now. With `--locator` from `scia read`, or with `--file` and `--expected-digest`, they are refused when the file is no longer the one that was read |
| `rename SYMBOL NEW_NAME` | refused unless every file it touches was among the symbol's references and is unchanged. It reaches the uses the server knows, not doc links or strings, and says so (`rename_scope`). When the name also stands where the server does not know what it is, as in macro bodies, behind an inactive `cfg` or in files it does not look into, the answer lists those lines (`still_mentioned`), and `apply` writes only with `--mentions-checked`: after you have looked |
| `actions --file FILE (--text CODE \| --position L:C [--end L:C]) [--kind KIND]` | lists the fixes and refactorings the server offers for that code, such as an import, an extraction or an inlining |
| `act TITLE`, with the same place | previews one of them. Refused when it changes other files or only runs a command of the server's (`action_refused`) |
| `delete SYMBOL` | refused when the server knows a use (`still_used` lists them), when the name stands anywhere else in the Rust files (`still_mentioned`; `--mentions-checked` goes on after you have looked), and for what may be used out of its sight: what is `pub`, implements a trait, or has an attribute such as `#[test]` or `#[no_mangle]` (`delete_refused`). Rust only |
| `preview show ID`, `preview discard ID` | show the diff and why it can no longer be applied; drop it |
| `apply ID [--diagnostics]` | refused when a file changed or the language server was restarted since the preview; a second apply writes nothing; `--diagnostics` tells which ones the change added to and removed from the files it wrote |
| `receipt show ID`, `recovery status` | tell what an apply did, and which one was interrupted |

The new text gets the line ends of the file. A BOM and its own line end at the end are dropped, and so is the first
line's indentation when it is the one already there; nothing else is reindented, and no blank line is added.

`apply_outcome_unknown` (exit code 6) means that the files may have been written: run `receipt show`, then
`recovery status`, and do not apply again. An interrupted apply blocks every later one in the workspace; `next` in the
answer of `recovery status` gives the commands that settle it.

## Setup by hand

`scia doctor` tells whether scia can work here, with the next step for each problem, and starts nothing.
`scia doctor --start` starts the language server, waits for its index, and lists the commands it supports. Neither trusts
a project's own configuration: that takes a `scia backend trust …` of yours.

Over an older version of scia, stop its background servers first (`scia backend session list`, then `… stop`): the new one
refuses to talk to them. They also end by themselves when idle.

What `scia setup` writes can be written by hand, as for lspctl, in `~/.config/lspctl/config.toml`; no `lspctl` binary is
needed. `scia setup` replaces only a file that begins with its own line, and keeps the old text as `config.toml.old`,
or `config.toml.old.2` and so on where that holds another one:

```toml
version = 1
default_server = "rust"
routes = [{ server = "rust", language_id = "rust", extensions = [".rs"] }]

[servers.rust]
executable = "/path/that/rustup-which-rust-analyzer/prints"
```

With TypeScript and Svelte beside it, one table for each server and a route for its files:

```toml
version = 1
default_server = "rust"
routes = [
  { server = "rust", language_id = "rust", extensions = [".rs"] },
  { server = "typescript", language_id = "typescript", extensions = [".ts", ".mts", ".cts"] },
  { server = "typescript", language_id = "typescriptreact", extensions = [".tsx"] },
  { server = "typescript", language_id = "javascript", extensions = [".js", ".mjs", ".cjs"] },
  { server = "typescript", language_id = "javascriptreact", extensions = [".jsx"] },
  { server = "svelte", language_id = "svelte", extensions = [".svelte"] },
]

[servers.rust]
executable = "/path/to/rust-analyzer"

[servers.typescript]
executable = "/path/to/typescript-language-server"
args = ["--stdio"]

[servers.typescript.initialization_options]
tsserver = { fallbackPath = "/path/to/typescript-6/lib" }
plugins = [{ name = "typescript-svelte-plugin", location = "/path/to/the/node_modules/that/holds/it" }]

[servers.svelte]
executable = "/path/to/svelteserver"
args = ["--stdio"]
```

| Choice | What it means |
|---|---|
| `typescript-svelte-plugin` | without it, uses in components are missing from every answer about a `.ts` file, scia warns of it (`other_languages`), and a rename leaves them as they are and asks you to look (`still_mentioned`). It works only in a project with `svelte` in its `node_modules`. `scia doctor` tells when either is missing |
| `fallbackPath` | the TypeScript for a workspace that has none the server can use in the `node_modules` of its root, or of a directory above. A project with its own is read with that, so its types and errors are those of its build; it is code of the project that runs, as its `build.rs` and `svelte.config.js` do. `path` instead puts this one before it |
| TypeScript 7 instead: `executable = "/path/to/tsc"`, `args = ["--lsp", "--stdio"]` | faster, with diagnostics that are certain, but it takes no plugin: for projects without components |
| `default_server` | only decides who is asked first; a name is looked for with every server whose files hold it. In a project without a file of the default one, the server with the most files takes its place |

### Tell the agent

`scia setup` connects MCP for all projects, and that is enough. **MCP** gives the commands that ask and edit as tools,
without a shell; every session pays for their descriptions, about 5,000 tokens where the client loads all tools at the
start. **The skill** is the other way, for an agent with a shell, which runs the commands above; what
[docs/performance.md](https://github.com/alfatm/scia/blob/main/docs/performance.md) measured is this one.

| Agent | Skill | MCP |
|---|---|---|
| OpenCode | `scia skill install --target opencode` | `scia mcp install --target opencode` |
| Claude Code | `scia skill install --target claude` | `scia mcp install --target claude` |
| T3 Code | as for the agent it runs, with `--user` | the same |
| Codex, not tried | | `codex mcp add scia -- scia mcp` |
| any other | the text of `scia skill install` in its AGENTS.md | a local server on standard input and output: command `scia`, argument `mcp` |

Each is for this project; `--user` makes it for all of yours. The files of a project reach another worktree only when they
are committed. T3 Code makes a new worktree for a thread, hence `--user` there.

`scia mcp install` runs the client's own command, `opencode mcp add` or `claude mcp add`, and shows it in its answer, so the
client writes its own configuration. The client starts `scia` by that name: it has to be in the `PATH` the client sees. A
tool works in the project the client was opened in; `workspace` names another. `file` is relative to its root, as in the
answers, which are always the compact ones. `rename`, `replace`, `insert`, `delete` and `act` write nothing: `apply` does.

The skill teaches a coding agent when to use scia, and how:

| Command | Where the files go |
|---|---|
| `scia skill install --target claude` | `.claude/skills/scia` in the project |
| `scia skill install --target claude --user` | `~/.claude/skills/scia`, or below `CLAUDE_CONFIG_DIR` |
| `scia skill install --target opencode` | `.opencode/skills/scia` in the project |
| `scia skill install --target opencode --user` | `~/.config/opencode/skills/scia`, or below `XDG_CONFIG_HOME` |

Its answer also has `instructions`, a short block for the project's CLAUDE.md or AGENTS.md: an agent that always has them
in its context can start without loading the skill.

A later install updates the files, but keeps one you have changed and says so (`skill_modified`); `--force` overwrites it.

`scia schema` lists the commands, the exit codes and the envelope of every answer; `scia schema COMMAND` gives the
arguments of one command and the JSON Schema of its result.

`scia backend session list` and `scia backend session stop --workspace . --server NAME` manage the background server. What scia
expects from lspctl is in [docs/backend-contract.md](https://github.com/alfatm/scia/blob/main/docs/backend-contract.md).

## Development

A release is `publish-plz update`, a commit, then `publish-plz publish -- --locked`; in the fork first when its version has changed.

| Recipe | What it does |
|---|---|
| `just lint`, `just fix` | checks; repairs what can be repaired without a decision. They need `cargo-deny`, `cargo-sort` and `cargo-machete` |
| `just test`, `just test-languages` | the tests; those with the TypeScript and Svelte servers, which need npm |

`scia` is one file, and only `scia setup` downloads anything. Once the language servers and the dependencies of your project
are on the machine, scia works offline.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
