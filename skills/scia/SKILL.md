---
name: scia
description: Finds, reads, renames and changes code by symbol through a language server, with the scia command line. Use to list or count every use of a function, method or type, to tell apart methods that share a name, for callers and implementations, for one definition out of a large file, for a rename across files, or to replace a whole function. Not for text, comments, configuration, a line you already know, or a changed signature in a compiled language, where the compiler lists the calls.
---

# scia

`scia` asks the project's language server, so it tells apart what only looks the same. This page is enough for ordinary
work. `--format compact` gives short lines for reading; without it a command gives one JSON object.

## The commands

```bash
scia inspect UserService/create --source --refs 100 --format compact  # the definition, and each use with its line; 'a|Type/b': of each
scia refs UserService/create --format compact                         # every use with its line; --in PATH: those in one place; 'a|Type/b': of each
scia refs UserService/create --group-by symbol --format compact       # also the innermost function around each use
scia refs UserService/create --count --format compact                 # how many uses each file has; 0: the server knows of none
scia calls UserService/create --depth 2 --format compact              # who calls it; --outgoing: what it calls
scia find create --kind method --format compact                       # symbols by a part of the name
scia outline src/service.rs --format compact                          # the symbols of a file; --tests: those of its `mod tests` too
scia implementations Repository/load --format compact

scia rename UserService/create register --format compact              # each edit command gives a preview …
scia replace UserService/create --format compact --stdin < new.rs     # … of the whole definition, doc comments too
scia insert --after UserService/create --format compact --stdin < more.rs
scia apply prv_0123456789abcdef0123456789abcdef                       # … and only this writes it
```

A symbol is `name`, `Type/method`, `Trait/method`, or `/name` for the top level of a file. You need not know its file;
`--file` is that of the definition, not one to look for uses in. When several fit, the answer lists them: take one with
`--file`, `--kind` or a longer path. No setup is needed: the first command starts the server and waits for its index.

## When

| Use scia for | Use something else for |
|---|---|
| the uses of a symbol, without lookalikes | text, messages, comments, documentation, configuration: `rg` |
| methods with the same name on different types | names in strings, such as `#[serde(default = "name")]`: `rg` |
| the implementations of a trait or interface | a file you need whole: read it |
| one definition out of a large file | a few characters, or a line you already know: an ordinary edit |
| a rename across files | a changed signature: edit the definition, then `scia changes` and the compiler list the uses left |
| replacing one whole function | deleting a few lines: an ordinary edit |
| deleting what nothing uses: `scia delete`; a missing import, an extraction, an inlining: `scia actions` | |

## Fewer steps

- Begin with the command that answers the question, not with `find`: `scia refs Type/method`, `scia rename Type/method …`.
- One `inspect` answers what `find`, `read` and `refs` do. The lines come with the uses: no need to open files.
- `NOT COMPLETE` on the first line: this is one page. Before you count, conclude or change every use, go on with the
  `--offset` that line gives until it says `the last page`; or ask only for what you need: `--in PATH`, `--count`.
- Look at the preview, and apply it. A rename leaves the lines under `still_mentioned` as they are: look at each, then
  `scia apply ID --mentions-checked`, and change the uses among them by hand.
- After an `apply` run the project's formatter and build once, and after a rename `rg -w OLD_NAME` in the same command.

## What a list may lack

- The first lines, those with `!`, tell what may be missing. For Rust `unresolved_uses` shows lines that hold the name and
  that the server does not know or has left out: inactive `cfg` and features, macro bodies, `quote!`, doctests, files of no
  crate. They are not in the list or its count. Read each. To explain code, the list with these lines is enough.
- `checked:` under the count: the server was asked about every other place that looks like a use, or has read the files that
  hold the name too, and they are other symbols, so add none of your own. If you doubt a line, ask `scia definition --file FILE --position LINE:COLUMN`.
- **Before you call something unused, delete it, or change its name or parameters**, run `rg -w NAME` too and account for each
  line that is not in the list. A use the list lacks may break only another platform, feature or doctest, so your own build
  passing does not prove that there is none. Say which uses you found that way.

## Exit codes

| Code | Meaning | Next |
|---|---|---|
| 0 | answered | read the lines with `!`: with them an empty list does not mean unused |
| 2 | wrong input | correct the command; `scia schema COMMAND` tells its arguments |
| 3 | no such symbol, or several | take a candidate from the answer, add `--file` or the type |
| 4 | the server cannot answer, or not yet | retry when `error.retry` is `safe`, else `scia doctor --start --format compact` |
| 5 | refused: a file changed, or the change is not safe | do what the message says, or make a new preview |
| 6 | files may have been written | never repeat; `scia receipt show ID`, then `scia recovery status` |
| 8 | scia or the server failed | go on without scia; when stderr says `the answer was lost about ID`, first `scia receipt show ID` |

`doctor` gives one `fix` per problem. Do that, except for `scia backend trust …`: it lets the project start a program, so
show it to the user and let them decide. Without a working server go on with `rg` and ordinary edits.

## Rules

- `partial`: something is missing, and the warnings say what. `server_indexing`: ask again, or raise `--timeout`; do not
  conclude that nothing exists. `project_not_loaded`: repair what the message names. `stale`: ask again.
- Keep the environment as it is: with another exported variable scia starts another server, with an index of its own.
- Work in the current git worktree. Do not pass another one with `--workspace`, and do not reuse its locators or previews.

## More, only when you need it

[QUERYING.md](QUERYING.md): several projects at once, places by line and column, diagnostics, what each warning means.
[EDITING.md](EDITING.md): a refused edit, deleting, the server's fixes and refactorings, an apply that was interrupted.
