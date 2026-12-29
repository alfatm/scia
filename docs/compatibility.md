# Compatibility

What scia was tried with, and what nobody has tried. The state on 2026-12-28. "Not tried" is no "does not work",
but nothing here vouches for it.

## Platforms

| Platform | State |
|---|---|
| Linux x86_64, glibc | tested: Ubuntu 24.04 and 26.04, Arch, CachyOS |
| Linux on other architectures, musl | not tried |
| Windows x86_64 | built, and run under wine 11 and not on Windows: the tests of the library and of the command line pass with rust-analyzer (all at once, one of the hundred may miss the time allowed for the start of a server; alone it passes), `scia setup` installs and configures all three servers, TypeScript answers and is edited, and the tests of `--repl` pass. For wine, three checks of lspctl were switched off that it cannot meet: that its files are private to the user, that a file keeps its time of creation, and alternate data streams. So nobody has seen these work with scia. Not tried at all: a workspace on a network share or in WSL seen from Windows, and paths longer than 259 characters |
| macOS, arm64 and x86_64 | built on Linux, not run |
| A sandbox without a network | works, as long as the loopback interface is up: the client and the Owner talk over it. With it down, every query ends in `timeout`, which does not name the reason |
| A workspace on a tmpfs | works, but rust-analyzer may miss changes to files that scia never opened ([acceptance](acceptance.md#files-changed-behind-the-servers-back)) |

## Toolchains

| Component | State |
|---|---|
| Building scia | stable 1.101.0, nightly 1.102.0 (2026-12-04), and 1.98.0, which `rust-version` promises (2026-12-29) |
| lspctl | only the commit that `Cargo.toml` pins, on crates.io as `scia-lspctl`. An Owner of another build is refused with `backend_unavailable` and the command that stops it, and never stopped by itself |
| A standalone `lspctl` beside scia | not needed. Its Owners are of another build, so one of them on the same workspace has to be stopped first |

## Language servers

| Server | State |
|---|---|
| rust-analyzer | tested: that of stable 1.101.0 and 1.102.0-nightly (2026-12-04 and 2026-12-05). What it cannot do is in the [backend contract](backend-contract.md#measured) |
| typescript-language-server 6.1.0 with TypeScript 6.0.3 | tested, with and without typescript-svelte-plugin 0.3.56. No refactorings, no `fresh` diagnostics |
| the same with the project's own TypeScript | the language tests passed with 5.9.3 (2026-12-27); `refs` was tried with 5.4.5. With 7, which the server cannot use, it takes that of `fallbackPath` |
| the server of TypeScript 7.1.2 (`tsc --lsp --stdio`) | tested. It takes no plugin, so it sees no Svelte component |
| svelte-language-server 0.19.3 | tested; a second for each component |
| Any other server that lspctl can start | not tried |

What each command needs of a server; `scia doctor --start` lists the commands a server supports. Without it the command is
refused with `capability_unavailable`, or marked `unsupported` as a part of `inspect`.

| Command | Capabilities |
|---|---|
| `find` | workspace symbols; with `--file`, document symbols |
| `outline`, `read`, `replace`, `insert` | document symbols with ranges. A server that gives only locations is good for `find`, and refused for the rest |
| `refs` | document symbols, references |
| `calls` | document symbols, call hierarchy |
| `definition`, `declaration`, `type-definition`, `implementations`, `hover` | document symbols and the capability of that name |
| `diagnostics` | pull diagnostics, or those the server publishes. `--all` needs workspace diagnostics, which rust-analyzer lacks |
| `rename` | document symbols, references, rename |

`delete` takes Rust, TypeScript, JavaScript and Svelte. The rest works alike in every tested language, within what the
[backend contract](backend-contract.md#typescript-and-svelte) lists. `tests/languages.rs` holds the proofs and says how to run them; they need Node.

## Agents

| Client | State |
|---|---|
| Claude Code 2.1.346 | tested with the skill, also two at once in two worktrees |
| OpenCode | tested the same way, one run |
| T3 Code | tested with an agent in a worktree of its own; it needs no change |
| Pi and other clients | no skill target; the command line is the same |
| MCP, protocol 2024-11-05, 2025-06-18 and 2025-11-25 | OpenCode 2.4.1 and Claude Code start `scia mcp` in the directory of the project, and have worked through it in hundreds of [runs](benchmarks.md). Revision 2026-07-28 only by its fall back to `initialize`. A cancelled call runs on: `apply` to its end, the others to their time limit |

## Serena

Level A of the [specification](scia-spec.md), the same work by other commands, holds for finding, reading, references,
definitions, implementations, hover, diagnostics, replacing, inserting and renaming in Rust. Levels B and C, its tool
names and its answers, are not claimed.

## Contract

| Subject | Promise |
|---|---|
| The command line, the JSON answers with `schemaVersion` 1, the codes of errors and warnings | no 1.x takes one away or changes its meaning; new ones may come. `scia schema` describes them, and every test checks its answers against it |
| Compact answers | for reading, without a promise of format |
| Exit codes | 0, 2, 3, 4, 5, 6, 8, listed by `scia schema` |
| The Rust library `scia` | none: it is a part of the command and may change in any release |
| State on disk: Owners, previews, receipts | no promise between versions; settle an interrupted apply before you install another |
