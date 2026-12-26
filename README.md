# SCIA: Semantic Code Intelligence for Agents

A high-level layer over a [fork](https://github.com/alfatm/lspctl) of [lspctl](https://crates.io/crates/lspctl) that
gives coding agents symbol-level navigation and editing on top of language servers: find a symbol, its references and its
body; replace, insert before or after a symbol; instead of reading and editing code by lines and grep.

One binary finds, lists, reads and changes symbols and answers questions about them. Rust, TypeScript and Svelte are
tested, on Linux x86_64; what else was tried is in [docs/compatibility.md](https://github.com/alfatm/scia/blob/main/docs/compatibility.md).

## Install

| With | Command | What you get |
|---|---|---|
| [mise](https://mise.jdx.dev) | `mise use --global github:alfatm/scia` | the built binary, for Linux x86_64 with glibc 2.39 or newer: Ubuntu 24.04, Arch |
| mise and Rust 1.89 or newer | `mise use --global 'cargo:alfatm/scia@tag:v1.0.0'` | built here, for any other Linux |
| Rust alone | `cargo install --git https://github.com/alfatm/scia --tag v1.0.0 --locked` | the same |
| neither | the archive and `SHA256SUMS` from the [releases](https://github.com/alfatm/scia/releases), then the commands below | the built binary |

Not `cargo install scia`: on crates.io there is only a placeholder of that name.

Over an older version, stop its background servers first (`scia backend session list`, then `… stop`): the new one refuses
to talk to them. They also end by themselves when idle.

```console
$ sha256sum --check SHA256SUMS
$ tar --extract --gzip --file scia-*.tar.gz
$ install -D scia-*/scia ~/.local/bin/scia    # any directory in PATH
$ scia doctor                                 # what is missing, such as the language server: see Setup
```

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
| `find PATTERN`, `outline FILE`, `read SYMBOL` | symbols by name, the symbols of a file, one full definition |
| `refs SYMBOL [--limit N] [--group-by symbol] [--include-source] [--include-declaration]`, `refs SYMBOL --count` | the uses the server knows of, each with its line in the compact form; or how many each file has |
| `definition`, `declaration`, `type-definition`, `implementations SYMBOL` | places in the code |
| `hover SYMBOL` | type, signature and documentation |
| `diagnostics (--file FILE \| SYMBOL \| --all) [--limit N]` | what the server finds wrong, and whether that is `fresh`, `stale` or `unknown` |
| `calls SYMBOL [--outgoing] [--depth N] [--limit N]` | who calls a function, or what it calls, up to 10 calls away |
| `inspect SYMBOL [--source] [--refs N [--group-by symbol]] [--diagnostics]` | all of it in one answer, each part with its own status |

SYMBOL is `name`, `Type/method`, or `/name` for the top level of a file, narrowed by `--file` and `--kind`; or
`--locator JSON` from an earlier answer. `refs`, `calls`, `hover` and the four that give places also take
`--file FILE --position LINE:COLUMN`. Lines and columns start at 1, and a column counts characters. `--timings` adds
what a command cost.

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
| `rename SYMBOL NEW_NAME` | refused unless every file it touches was among the symbol's references and is unchanged. It reaches the uses the server knows, not doc links or strings, and says so (`rename_scope`). Refused too when the name stands where the server does not know what it is, as in macro bodies, behind an inactive `cfg` or in files it does not look into (`still_mentioned` lists the lines; `--mentions-checked` goes on after you have looked) |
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

## Setup

`scia doctor` tells whether scia can work here, with the next step for each problem, and starts nothing.
`scia doctor --start` starts the language server, waits for its index, and lists the commands it supports. Neither trusts
a project's own configuration: that takes a `scia backend trust …` of yours.

The language server is configured as for lspctl, in `~/.config/lspctl/config.toml`; no `lspctl` binary is needed:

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
  { server = "svelte", language_id = "svelte", extensions = [".svelte"] },
]

[servers.rust]
executable = "/path/to/rust-analyzer"

[servers.typescript]
executable = "/path/to/typescript-language-server"
args = ["--stdio"]

[servers.typescript.initialization_options]
tsserver = { path = "/path/to/typescript-6/lib" }
plugins = [{ name = "typescript-svelte-plugin", location = "/path/to/the/node_modules/that/holds/it" }]

[servers.svelte]
executable = "/path/to/svelteserver"
args = ["--stdio"]
```

| Choice | What it means |
|---|---|
| `typescript-svelte-plugin` | without it, uses in components are missing from every answer about a `.ts` file, scia warns of it (`other_languages`), and a rename stops at them (`still_mentioned`). It works only in a project with `svelte` in its `node_modules`. `scia doctor` tells when either is missing |
| TypeScript 7 instead: `executable = "/path/to/tsc"`, `args = ["--lsp", "--stdio"]` | faster, with diagnostics that are certain, but it takes no plugin: for projects without components |
| `default_server` | only decides who is asked first; a name is looked for with every server whose files hold it |

### Tell the agent

There are two ways, and one is enough. **The skill** is for an agent with a shell, which runs the commands above; what
[docs/performance.md](https://github.com/alfatm/scia/blob/main/docs/performance.md) measured is this way. **MCP** gives
the commands that ask and edit as tools, without a shell; every session pays for their descriptions, about 5,000 tokens where the client loads
all tools at the start.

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

## Build and package

`just` lists the recipes. They need `cargo-deny`, `cargo-sort`, `cargo-machete`, `shellcheck`, `jq` and GNU tar.

| Recipe | What it does |
|---|---|
| `just lint`, `just fix` | checks; repairs what can be repaired without a decision |
| `just test`, `just test-languages` | the tests; those with the TypeScript and Svelte servers, which need npm |
| `just package` | writes the archive to `dist/`. Only its `cargo fetch` needs the network |
| `just smoke` | takes the archive through a small job on a clean Ubuntu and a clean Arch, in docker |
| `just verify` | all of these and the oldest Rust that is promised; publishes nothing |
| `just publish` | `verify`, then a question, then the release on GitHub. The version comes from `Cargo.toml`, the notes from `CHANGELOG.md` |

The same checkout and toolchain give the same archive.

| File | What it holds |
|---|---|
| `scia-<version>-<host triple>.tar.gz` | `scia`, this README, both licences, `THIRD-PARTY-NOTICES`: the licences of every crate in the binary, and `RUST-LIBRARY-NOTICES.html`: those of the Rust standard library |
| `SHA256SUMS` | the checksum of the archive; check it with `sha256sum --check SHA256SUMS` |

It fails when a crate comes with a licence that is not on its list, or without the text of its licence.

`scia` is one file and downloads nothing. The language server is installed apart (`rustup component add rust-analyzer`);
once it and the dependencies of your project are on the machine, scia works offline.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
