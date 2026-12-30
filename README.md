# SCIA: Semantic Code Intelligence for Agents

**A coding agent finds code by its text, and text does not tell whose a name is.** In a workspace with 36 methods called `krate`
it counts calls of the wrong one, loses real ones among hundreds of hits, and pays for reading them all. scia asks the
language server, as an editor does. And it says where that one has no answer, because an agent takes a short list for a whole one.

- **The right symbol.** `Type/method`, and not every line with that word: its definition, uses, callers and implementations in one
  or two calls.
- **The gaps are told.** Language servers leave out switched-off `cfg`s, some macros, doctests and values without a type. scia looks
  at the other places where the name stands and shows the lines that may be uses. A rename that leaves such lines is written only
  after the agent says that it has looked at them. [What it cannot tell](https://github.com/alfatm/scia/blob/main/docs/backend-contract.md) is written down too.
- **Safe edits.** Every change is a preview first. What is written is exactly that preview, and nothing if a file has changed since. After an
  interrupted write nothing more is written until you settle it; one command undoes it, unless it stopped in the middle of a file.
- **Nothing to look after.** One binary: no index to build or refresh, no database, no model, no account. `scia setup` does the rest.

| The same agent and tasks, up to 587,000 lines | Without scia | With scia |
|---|---|---|
| right answers, Haiku 5.5, five tasks in Rust | 50 of 62 | **117 of 119** |
| right answers, Qwen 4 35B on a server of one's own, fourteen tasks in Rust, TypeScript and Svelte | 64 of 70 | **70 of 70** |
| input tokens of these, medians added up | 3.7 and 16.1 million | **0.9 and 5.4 million** |

scia was improved on some of these tasks, so expect less than that. Most of the gain is in the large workspace; where there is
none is told [below](#what-it-saves), and what other tools do better [here](#compared-with-others). scia is built on a [fork](https://github.com/alfatm/lspctl) of
[lspctl](https://crates.io/crates/lspctl). Rust, TypeScript and Svelte are
tested, on Linux x86_64. It builds for macOS and Windows, where nobody has worked with it yet
([what was tried](https://github.com/alfatm/scia/blob/main/docs/compatibility.md)).

## Install

```sh
cargo install scia --locked && scia setup
```

That is all: start a new session of your agent, in any project. The setup is one for all of them, and each is served by the
servers of the languages it has. It takes Rust 1.98 or newer with rustup, and npm with Node 22.22.2
or newer for TypeScript and Svelte. With [mise](https://mise.jdx.dev): `mise use --global cargo:scia`, then `scia setup`.

| `scia setup` | How |
|---|---|
| installs the language servers | rust-analyzer as a component of rustup; those of TypeScript and Svelte with npm, 60 MB, into `~/.local/share/scia` and nowhere else |
| configures them | writes `~/.config/lspctl/config.toml`, on Windows `%APPDATA%\lspctl\config.toml`. One that you wrote yourself is left as it is |
| connects Claude Code and OpenCode, for all projects | by their own command, `claude mcp add` and `opencode mcp add`. T3 Code runs these two, so it has scia as well |
| reminds both of them | an agent that knows the tools still goes on with `grep`. When it has searched the code for a symbol that the project defines, one line tells it which question to `refs` answers that, at most three times for each agent. It blocks nothing and starts no server. It is a plugin: in `~/.claude/skills/scia-hint`, off with `claude plugin disable scia-hint@skills-dir`, and in `~/.config/opencode/plugins/scia-hint`, off with `"plugins": ["-scia-hint"]` in `opencode.json` |

Run it again after a change of the Rust toolchain or an update of scia, or to get what was missing the first time. A server that
works stays when a newer one cannot be had. `scia doctor --start --format compact` in a project tells whether everything works there.

To remove it: `scia setup --remove && cargo uninstall scia`. That takes back all of the table but rust-analyzer, which your
editor may use too. What you have written or changed yourself stays, and so do the counts of `scia gain` and the receipts of
edits: the answer names each. When something could not be taken back, it says what, and the program stays.

## What it saves

Where the work is to find every place, the agent spends far fewer tokens, 40 to 60% fewer in most of these
tasks. Claude Code in a workspace of 587,000 lines, against the same agent with text search and the compiler:

| Task | Input tokens |
|---|---|
| find who calls one of many methods of the same name | 40 to 60% fewer |
| rename a method with a common name | 25 to 60% fewer |
| tell which of eight methods are unused | about 40% fewer |
| list all 147 uses of a method | 93% fewer; all five lists were right, against three of five without scia; a fourth was right too, but a copy of the sources was left behind |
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
hits. scia was improved on these five tasks.

**Where it gains little:** for a name that is rare `rg` does as well: about a type planted in the same workspace 98 of 100 answers
were right with it and 199 of 200 with scia, which may be chance. And in three projects of 100,000 to 300,000 lines, on six tasks
that scia was not improved on, the same model was right in 72 of 72 runs with scia and in 72 of 72 without. With scia the runs
cost about 20% less in Rust and TypeScript, and no less in Svelte.

**With a local model** the picture is the same. Qwen 4 35B in OpenCode without scia never got the list of 147 uses right in five
runs, and always with it. Without that list it is 65 of 65 against 64 of 65, for 56% fewer tokens, nearly all of them saved in the large
workspace.

**Large alone is not enough.** In [bevy](https://github.com/bevyengine/bevy), 590,000 lines that scia had never been tried on, the
same model was right in 20 of 20 runs without scia and in 53 of 55 with it, on four tasks about methods of the same name. The present
version took 63% fewer input tokens and no less time. The lists themselves were right: of 1,723 uses of 16 methods that the compiler
knows scia gave 1,674, nothing wrong among them, and named the other 49 as lines to look at. scia itself answers there in 0.05 to 1.1
seconds, after 8 seconds for the start; the first question about a very common name takes half a minute.

### Which tools matter most

**Operational tools** work on your code: 18 of the 22. One is hot when agents call it often and it saves them much. Heat is one
times the other, in percent:

| Heat | Tool | Runs that call it | Input tokens in these tasks, on average | What it is for |
|---|---|---|---|---|
| **20, hot** | `refs` | 45% | 44% fewer | every use of a symbol. The largest gain in right answers too: the list of 147 uses |
| **19, hot** | `inspect` | 49% | 40% fewer | the definition, its uses and errors in one answer |
| **4, warm** | `calls` | 11% | 37% fewer | who calls a function, over several levels |
| **2, warm** | `rename` with `apply` | 16% | 11% fewer, none in Svelte | a rename in two calls instead of an edit at each use |
| helper | `definition`, `find` | 12% and 8% | no gain of their own | settle a doubtful line, find a name |
| cold | `hover`, `read`, `outline`, `implementations`, `act` | 3% or fewer | too few runs to tell | |
| not measured | `replace`, `insert`, `delete`, `actions`, `diagnostics`, `changes` | none | | no task asked for them |

**Maintenance tools** look after scia itself, its server, previews and receipts. They save no tokens and have no heat: they are
for the time when something is in the way.

| Tool | When | Runs that call it |
|---|---|---|
| `doctor` | the language server does not answer, or is not set up | 8% |
| `preview_show` | the diff of a preview has to be seen again, or did not fit into the answer | none |
| `receipt_show` | what did an `apply` write? | none |
| `recovery_status` | an `apply` was interrupted, or its answer was lost | none |

From 904 runs with scia and 237 without, of Haiku 5.5 on twelve tasks and Qwen 4 35B on fourteen; each task counts the same,
and so does each model. Most of these tasks ask for uses or callers and three for a rename, so other work has another order.
A run often calls several tools, and each one with a heat is credited with what the whole run saved.

The descriptions of the tools take about 5,000 tokens where the client loads them all at the start.

### What it has saved you

`scia mcp` counts on your machine what it spares your agents, and `scia gain` tells it, for the last 30 days or `--days N`.
`scia gain --line` is the same in one line, for a status line. In Claude Code, in `~/.claude/settings.json`:

```json
"statusLine": {"type": "command", "command": "scia gain --line"}
```

It is an estimate, since what an agent would have read without scia nobody knows. You can check it by hand:

| Counted | How |
|---|---|
| saved | what `git grep --untracked -nwIF NAME` prints for the name an agent asks about with `refs`, `inspect` or `calls`: in the file or directory it asks for with `in`, and with `-c` instead of `-n` when it asks for numbers. Once for each name in a session, also when it reads only the first page. A line counts for at most 500 bytes and a name for at most 250,000 |
| taken off | the answers of scia to these questions, its instructions, and the descriptions of its tools: in Claude Code of those that it loads, in other clients of all |
| a token | 4 bytes |
| places of other symbols told apart | what looks like a use in Rust, and of which the language server says that it is another symbol of that name |

Against [what the runs of our benchmarks saved](https://github.com/alfatm/scia/blob/main/docs/benchmarks.md#what-scia-gain-counts-against-what-the-runs-saved)
this is too low in Rust, in the large workspace two to fifty times with Haiku 5.5, and too high in the project with Svelte, where
they saved little or nothing. The answers of the other tools are not counted, neither for scia nor against it.

The counts are kept by day and project in `~/.local/state/scia/gain.json`, without the names that were asked about. Nothing is
sent anywhere. Delete the file to start again.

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

## Compared with others

Read from their documentation and sources on 2026-12-27, SpannerCG on 2026-12-29. "Not told" means that we found nothing of the kind there.

| | scia | [Serena](https://github.com/oraios/serena) 2.1, with language servers | [agent-lsp](https://github.com/blackwell-systems/agent-lsp) 0.30 | [LSP tool](https://code.claude.com/docs/en/tools-reference#lsp-tool-behavior) of Claude Code | [codegraph](https://github.com/colbymchenry/codegraph), [codebase-memory-mcp](https://github.com/DeusData/codebase-memory-mcp), [GitNexus](https://github.com/abhigyanpatwari/GitNexus), [SpannerCG](https://github.com/cloudspannerecosystem/spannercg) |
|---|---|---|---|---|---|
| Who says whose a name is | the language server | the language server | the language server | the language server | an index of their own from the syntax, some with types worked out by themselves; SpannerCG: a compiler, where it is given a SCIP file |
| Uses the language server does not know | **each line is shown** | not told | after a rename, the files that still hold the name | not told | seen as text is, as there is no server |
| Rename | **always a preview; not written before the lines it leaves are looked at** | writes at once | writes at once, a preview if asked | none | GitNexus: a preview, then exactly that. The others: none |
| Replace, insert, delete a symbol | yes | yes | yes | no | no |
| Errors after an edit | in the changed files | on request | yes, also before writing | yes, by itself | no |
| Languages | **3** tested | over 40 | 36 tested | by plugin | dozens; codebase-memory-mcp 165 |
| "How does this work?" in one call | no | no | no | no | **yes** |
| To keep | nothing | a project folder with settings and notes | a cache of answers | nothing | an index; SpannerCG can keep it in a Spanner database for a whole team |
| Licence | MIT or Apache-2.0 | GPL-3.0 or later, JetBrains plugin paid | MIT | part of Claude Code | MIT; GitNexus is for non-commercial use |

**Take scia when** a missed use costs more than a refusal: a large workspace, names that many types share, a rename or a removal, a
small or local model that is lost among hundreds of hits.

**Take something else when**

- your language is not Rust, TypeScript or Svelte: Serena and agent-lsp have dozens;
- you want to move files and types, or debug: Serena with a JetBrains IDE;
- you mostly ask how an unknown project works: codegraph and its like answer that in one call;
- you ask about repositories that you have not checked out: SpannerCG has one index for a whole team, of what was last indexed and
  without your own changes;
- the project is small, or its names are unique: text search is as right, and the compiler lists the callers of a changed function.

**What is measured and what is not.** With agents we have compared scia with text search, and with Serena 2.1.0 only on three small tasks:
[both were right in 15 of 15](https://github.com/alfatm/scia/blob/main/docs/performance.md#agents-with-scia-lspctl-and-serena), at about the same
speed. The others were not run on our tasks, and figures from different tests do not compare.

That a language server alone is not enough, others have found too. In [an independent preprint](https://arxiv.org/abs/2608.13568)
text search did every rename in several files. Agents whose LSP tool gave places only failed three quarters of them by missing a
call, and showing the line of each use closed most of that gap, but not all: a rename also has comments and strings to change.
So scia shows the lines, names the places the server does not know, and lists the comments, strings and
text files that keep the old name after a rename.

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
| `refs SYMBOL [--in PATH] [--limit N] [--group-by symbol] [--include-source] [--include-declaration]`, `refs SYMBOL --count` | the uses the server knows of, each with its line in the compact form; or how many each file has. A Svelte component goes by the name of its file. `'a\|Type/b'` as SYMBOL asks about up to 20 at once |
| `definition`, `declaration`, `type-definition`, `implementations SYMBOL` | places in the code; an implementation also names the file of its type when that is another one |
| `hover SYMBOL` | type, signature and documentation |
| `diagnostics (--file FILE \| SYMBOL \| --all) [--limit N]` | what the server finds wrong, and whether that is `fresh`, `stale` or `unknown` |
| `calls SYMBOL [--outgoing] [--depth N] [--limit N]` | who calls a function, or what it calls, up to 10 calls away |
| `changes [BASE]` | the uses that your change has forgotten: of what it removed, moved or gave another signature. Without BASE what is not committed, with `main` the whole branch |
| `inspect SYMBOL [--source] [--refs N [--group-by symbol]] [--diagnostics]` | all of it in one answer, each part with its own status |

SYMBOL is `name`, `Type/method`, also as `Type::method` or `Type.method`, or `/name` for the top level of a file, narrowed
by `--file` and `--kind`; or `--locator JSON` from an earlier answer. In Rust the path of the module may stand before it, as in
`crate::output::share`: that of the file which defines it, for no `pub use` is followed. When others have the name you are told of
them (`namesakes_left_out`), and an edit refuses. `refs`, `calls`, `hover` and the four that give places also take `--file FILE --position LINE:COLUMN`; a SYMBOL beside it must be what stands there. Lines and columns start at 1, and a column counts characters. `--timings` adds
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

`refs 'a|Type/b'` and `inspect 'a|Type/b'` are the same for up to 20 symbols: `result.symbols` has an entry for each with its
own `status`, and there `--limit` and `--refs` are for each of them. What does not fit is cut from all of them alike, the uses
first and the sources last, and each tells how to get the rest.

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
| `rename SYMBOL NEW_NAME` | refused unless every file it touches was among the symbol's references and is unchanged. It reaches the uses the server knows, not comments, strings or text files: the lines there that keep the old name are listed (`old_name_in_text`), to be changed by hand. When the name also stands where the server does not know what it is, as in macro bodies, behind an inactive `cfg` or in files it does not look into, the answer lists those lines (`still_mentioned`), and `apply` writes only with `--mentions-checked`: after you have looked |
| `actions --file FILE (--text CODE \| --position L:C [--end L:C]) [--kind KIND]` | lists the fixes and refactorings the server offers for that code, such as an import, an extraction or an inlining |
| `act TITLE`, with the same place | previews one of them. Refused when it changes other files or only runs a command of the server's (`action_refused`) |
| `delete SYMBOL` | refused when the server knows a use (`still_used` lists them), when the name stands anywhere else in the Rust files (`still_mentioned`; `--mentions-checked` goes on after you have looked), and for what may be used out of its sight: what is `pub`, implements a trait, or has an attribute such as `#[test]` or `#[no_mangle]` (`delete_refused`). In TypeScript, JavaScript and Svelte it shows the places that the server cannot judge, such as a use through `any`, and refuses for example a default export, what has a decorator, and what a file exports that only tests import |
| `preview show ID`, `preview discard ID` | show the diff and why it can no longer be applied; drop it |
| `apply ID [--diagnostics]` | refused when a file changed or the language server was restarted since the preview; a second apply writes nothing; `--diagnostics` tells which ones the change added to and removed from the files it wrote and, in TypeScript and Svelte, from those that use what it changed |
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

A new version of scia may refuse to talk to the background servers of an older one. The refusal then holds the command that stops
them, and after ten idle minutes they end by themselves.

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

### One tool that runs Python

`scia setup --repl`, or `scia mcp install --repl`, connects `scia mcp --repl` instead: one tool, `repl`, in which the agent
writes Python and the commands are functions of `s`. It is for questions whose names come from the answer before:

```python
applied = {c.path for c in s.calls("Document/apply")}
applied - {c.path for c in s.calls("Document/append_changes_to_history")}
```

| | |
|---|---|
| What the agent gets | what the code prints, and the value of its last line. The lists stay in Python |
| Variables | stay for the next call with the same `session`, a name that the agent chooses, so that agents which share the server do not share them. They end with the server; of more than 16 sessions the longest unused ends |
| What a list lacks | stands above the answer whatever the code keeps: `NOT COMPLETE`, a symbol that was not found, places the server does not know, a file that has changed since the list was made |
| An edit | is written by `s.apply` only when its whole preview was printed in an earlier call of that session. What came of it stands above the answer |
| Limits | 110 seconds for a call (`timeout`), 16 KiB of output (`max_output_bytes`), 1 GiB of memory for the variables of a session, one call at a time in a session |
| It takes | nothing: the Python is [Monty](https://github.com/pydantic/monty), and it is a part of scia |
| The code sees | the functions of `s`, and a part of Python's own library, such as `json`, `re` and `math`: no files, no network, no environment, no other programs. It changes files only by `s.apply` |

It is not the default because it was not better than the tools. OpenCode has a tool of its own that runs code and calls the tools
of `scia mcp` from there, so it needs this one less.

**With small models it was no better, and no worse**: Qwen 4 35B had 15 right answers of 20 against 16 with the tools, for 24%
more tokens, and Haiku 5.5 had 19 against 15, for 5% more, all of the difference in one task. It saved where one list is taken
from another ([measured](docs/benchmarks.md#the-repl-against-the-tools)). Larger models were not measured.

### The skill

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
| `just answers`, `just answers accept` | compares what scia says to about fifty questions with `tests/snapshots`, in a container with fixed servers; writes the new answers there, for you to read in `git diff`. Needs Docker |
| `just bench-agents MODEL` | an agent on four tasks, with scia and with text search: right answers, time and tokens, within ten minutes; `--tasks edit-tasks.json` has fifteen changes that real projects have made, `silent-tasks.json` seven tasks in which no compiler names what was forgotten. With Claude Code it costs up to a dollar |

`scia` is one file, and only `scia setup` downloads anything. Once the language servers and the dependencies of your project
are on the machine, scia works offline.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
