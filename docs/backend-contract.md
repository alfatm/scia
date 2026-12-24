# Backend contract

What scia takes from [lspctl](https://github.com/alfatm/lspctl) without checking it, and what it learned by measuring.
Read this again whenever the pin moves.

Pinned revision: `7c37a97b0554188d6380dba15d1aafef0f3de88c` (lspctl 0.1.5, as a library).

## Relied on, not checked

| Subject | What scia relies on |
|---|---|
| Owner | one background process per workspace, server and environment; started by the first command, reused by later ones, stopped when idle |
| Environment | the whole child environment is part of the Owner's identity (without `PWD`, `OLDPWD`, `SHLVL`, `_` and prompts): another variable means another Owner and another index |
| Trust and configuration | both are lspctl's, in lspctl's places; scia has none of its own |
| Progress | `Evidence.progress` is the work running when the answer arrived, not when it was asked for; `capabilities` and `published-diagnostics` leave it empty whatever the server does |
| Refresh | a question about a position, `workspace/symbol` and diagnostics first show the server every open file as it is on disk; what could not be read is in `refresh_failures` |
| Evidence | the digest names the bytes the server was shown; scia compares it with the bytes it read itself |
| URIs in results | normalised by the backend, so a file in the workspace starts with the workspace URI |
| `deadline` | bounds only the wait before dispatch; a hung Owner is caught by scia's own watchdog, two seconds after `--timeout` |

## Measured

rust-analyzer 1.102.0-nightly (61893d5 2026-12-04), Linux.

| Fact | What scia does about it |
|---|---|
| `workspace/symbol` gives the range of the name only, and calls methods functions | candidates only say where to look; path, kind, lines and locator come from `documentSymbol` |
| it returns functions only when no type matched, unless the query has a `#` | appends `#` |
| it leaves out impl blocks and fields | "not found" suggests `--file` |
| it stops at 128 items and does not say so | 128 or more is a cut answer; a single hit in it is `ambiguous_symbol`, reason `incomplete_search` |
| while indexing it answers `[]` with success | waits until the server is idle before the question and at the answer; else `partial` and `server_indexing` |
| progress tokens `rust-analyzer/flycheck/…` are `cargo check` | does not wait for them |
| requests fail with `content_modified`, `document_changed_during_query` or `document_changed_while_reading` while files change | asks again until the time limit |
| the Owner drops connections when several clients arrive at once (`owner_unavailable`) | connects again, up to 20 times |
| `rustup`'s proxy does not work as the configured executable, because the backend follows its symlink to `rustup` | configure the path that `rustup which rust-analyzer` prints |

| `workspace/diagnostic` is not supported | `diagnostics --all` is `capability_unavailable` |
| its diagnostics are its own checks, not those of `cargo check` | warns `native_diagnostics_only` |

## The state before a question

An index finished between a question and its answer leaves `Evidence.progress` empty, although the answer was computed
without that index. So scia also needs to know that the server was idle before it asked. The evidence of the last
`documentSymbol` answer tells that for free. Only a command whose first question is `workspace/symbol` reads
`sessions()` for it: one more round trip, which `meta.timings.backendCalls` counts.

## Positions in files the server read by itself

An answer may point into a file the backend never opened. Scia reads that file after the answer, but there is no digest
to compare with, so an edit in between is noticed only when the range no longer exists. Of an opened file every change
is noticed, and marked `stale`.

## Gaps in the pinned revision

| Gap | Effect | How often |
|---|---|---|
| the Owner handles `$/progress` at once but queues `window/workDoneProgress/create`; when the `end` overtakes the `create`, the token stays in `progress` until the Owner stops | every later answer waits for the whole `--timeout` and is `partial` with `server_indexing`; `scia backend session stop --workspace .` clears it | 1 in 360 to 1 in 20 cold starts, the more loaded the machine the more often; always `rustAnalyzer/Loading proc-macros` |

## Decisions

| Decision | Reason |
|---|---|
| Exit codes differ from lspctl's | an agent decides by them what to do next: 3 is "name the symbol better", so blocked configuration and trust move to 5, and start failures and timeouts to 4. lspctl's own category and code stay in `error.backend` |
| `capability_unavailable` keeps the backend's name | `inspect` gives the code as the reason of an `unsupported` part |
| `refs`, `definition` and the like are never `complete` | a server knows the code it has loaded, not every use there is |
| A backend `retry` of `unsafe` becomes `never` | scia's callers get three values, and an unsafe retry is not one to make unattended |
| Backend `data` over 4 KiB becomes `{"omittedBytes": N}` | some failures carry the server's whole answer |
| clap without default features | no colours and no suggestions: the reader is a program. `std` and `derive` build the parser, `help` and `usage` the help text, `error-context` names the argument that is wrong |
| `scia backend` passes on five command groups only | the rest would go around scia's checks |
