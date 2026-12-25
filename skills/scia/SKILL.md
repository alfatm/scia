---
name: scia
description: Finds, reads, renames and changes code by symbol through a language server, with the scia command line. Use for the callers of a function, methods that share a name, the implementations of a trait or interface, a whole definition without its file, a rename across files, or replacing a function. Not for text, comments, configuration or a line you already know.
---

# scia

`scia` asks the project's language server, so it tells apart what only looks the same. Every command gives one JSON
object on stdout; `--format compact` gives short lines, and is the better choice for reading.

## When

| Use scia for | Use `rg`, a file read or an ordinary edit for |
|---|---|
| methods with the same name on different types | text, messages, comments, documentation |
| the uses of a symbol, without lookalikes | configuration, scripts, generated files |
| the implementations of a trait or interface | the bodies of `macro_rules!`, or code behind a disabled feature |
| one definition out of a large file | a file you need whole |
| a rename across files | a line you already know |
| replacing one whole function | a few characters inside a function |
| a missing import, an extraction, an inlining, through `scia actions` | a small change you can type |
| deleting a function or type that nothing uses | deleting what is `pub`, or a few lines |

## First, once per workspace

```bash
scia doctor --start --format compact
```

It starts the server and waits for its index. `not ready` comes with one `fix` per problem. Do that, except for
`scia backend trust …`: it lets the project start a program, so show it to the user and let them decide. Without a
working server, go on with `rg` and ordinary edits.

## The chain

```bash
scia find create --kind method --format compact
scia inspect UserService/create --refs 20 --group-by symbol --diagnostics --format compact
scia read UserService/create
scia rename UserService/create register
scia preview show prv_0123456789abcdef0123456789abcdef
scia apply prv_0123456789abcdef0123456789abcdef
```

find → inspect → read → edit → `preview show` → `apply` → the project's own build and tests. An edit command writes
nothing: it gives a `previewId`, and only `apply` writes. Read [QUERYING.md](QUERYING.md) for questions and
[EDITING.md](EDITING.md) before the first edit.

A symbol is `name`, `Type/method`, or `/name` for the top level of a file; `--file` and `--kind` narrow it.

## Exit codes

| Code | Meaning | Next |
|---|---|---|
| 0 | answered | look at `meta` before you trust an empty or short list |
| 2 | wrong input | correct the command; `scia schema COMMAND` tells its arguments |
| 3 | no such symbol, or several | take a candidate from `error.data`, add `--file` or the type |
| 4 | the server cannot answer, or not yet | retry when `error.retry` is `safe`, else `scia doctor`, else `rg` |
| 5 | refused: a file changed, or the change is not safe | read the symbol again and make a new preview |
| 6 | files may have been written | never repeat; `scia receipt show ID`, then `scia recovery status` |
| 8 | scia or the server failed | go on without scia; when stderr says `the answer was lost about ID`, first `scia receipt show ID` |

## Rules

- `partial`: something is missing, and `meta.warnings` or `meta.truncationReason` says what. `unknown`: the list is
  what the server knows, not a proof that there is no more. `stale`: a file changed meanwhile, ask again.
- `server_indexing`: the index is not finished. Ask again, or raise `--timeout`; do not conclude that nothing exists.
- `project_not_loaded`: the server knows nothing of the project. Repair what the message names, do not work around it.
- Never repeat an `apply` whose outcome is unknown.
- Keep the environment as it is: with another exported variable scia starts another server, with an index of its own.
- Work in the current git worktree: scia takes the one around the current directory. Do not pass another worktree with
  `--workspace`, and do not reuse its locators or previews.
