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
| Evidence | the digest names the bytes the server was shown; scia compares it with the bytes it read itself |
| URIs in results | normalised by the backend, so a file in the workspace starts with the workspace URI |
| Previews | `preview_edit` and `rename` refuse an edit of any file that is not expected in exactly the given state, and leave no preview behind |
| `apply` | writes only the recorded plan, on the recorded bytes, while the Owner that computed it is alive; a repeated one returns the first receipt with the outcome `already_applied` |
| `delivery` of a failed `apply` | `not_sent` and `not_applicable` mean that nothing was written; anything else is `apply_outcome_unknown`. The exception is in the gaps below |
| `deadline` | bounds only the wait before dispatch; a hung Owner is caught by scia's own watchdog, two seconds after `--timeout` |

## Measured

rust-analyzer 1.102.0-nightly (61893d5 2026-12-04), Linux.

| Fact | What scia does about it |
|---|---|
| `workspace/symbol` gives the range of the name only, and calls methods functions | candidates only say where to look; path, kind, lines and locator come from `documentSymbol` |
| it returns functions only when no type matched, unless the query has a `#` | appends `#` |
| it leaves out impl blocks and fields | "not found" suggests `--file` |
| it stops at 128 items and does not say so | 128 or more is a cut answer; a single hit in it is `ambiguous_symbol`, reason `incomplete_search` |
| while indexing it answers `[]` with success | waits until the server is idle before and after the question; else `partial` and `server_indexing` |
| progress tokens `rust-analyzer/flycheck/…` are `cargo check` | does not wait for them |
| requests fail with `content_modified`, `document_changed_during_query` or `document_changed_while_reading` while files change | asks again until the time limit |
| the Owner drops connections when several clients arrive at once (`owner_unavailable`) | connects again, up to 20 times |
| while it loads the workspace, also when it loads it again after an edit, it finds no symbols in any file | asks again until there are symbols or the server is idle; else `server_indexing` |
| a definition's range starts at its attributes and comments, a comment at the end of the line before included | replaces exactly what `read` shows; `insert --before` such a definition is `shared_line` |
| the references of a trait's method include its implementations and callers; those of an implementation leave out the callers through the trait | a rename from the implementation is refused with `unexpected_target`, and the message names the trait's method |
| `rustup`'s proxy does not work as the configured executable, because the backend follows its symlink to `rustup` | configure the path that `rustup which rust-analyzer` prints |

## Gaps in the pinned revision

| Missing | Used instead | Cost |
|---|---|---|
| progress in the evidence of a query | `sessions()` before and after the query | two more round trips, about 4 ms each |
| the server's `serverInfo` | the identifier rust-analyzer gives its diagnostics | a server that hides it is asked without `#` and may miss functions |
| the end of a progress that the Owner handles before its creation: about one start in ten then counts as busy for ever, with `Loading proc-macros` | nothing: a rename is refused with `incomplete_references`, whose message says how to restart the server | the whole `--timeout`, then a restart |
| whether a failure of the backend's records (`state_unavailable`, `state_capacity_exceeded`) came before or after the write: both say `not_applicable` | the message of the failed `apply` says that the files may have been written, and how to find out | the code and `retry` are still those of a refusal |

## Decisions

| Decision | Reason |
|---|---|
| Exit codes differ from lspctl's | an agent decides by them what to do next: 3 is "name the symbol better", so blocked configuration and trust move to 5, and start failures and timeouts to 4. lspctl's own category and code stay in `error.backend` |
| A backend `retry` of `unsafe` becomes `never` | scia's callers get three values, and an unsafe retry is not one to make unattended |
| Backend `data` over 4 KiB loses the copies of the edit and the record, then the ends of its lists, then everything; `omittedBytes` counts what is gone | some failures carry the server's whole answer, but the files a refusal names must reach the caller |
| An answer that names a preview or a receipt is never refused for its size | the refusal would hide a write that has happened |
| `rename` asks for the references first, then `prepareRename` | only the former waits for the index, without which the server refuses every rename |
| clap without default features | no colours and no suggestions: the reader is a program. `std` and `derive` build the parser, `help` and `usage` the help text, `error-context` names the argument that is wrong |
| `scia backend` passes on five command groups only | the rest would go around scia's checks |
