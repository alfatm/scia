These tools ask the project's language server, so they tell apart what only looks the same. Use them for the definition, the
uses, the callers or the implementations of one symbol, for a rename, and to replace a whole function. Use text search for
text, and an ordinary edit for a few characters.

- `inspect` with `source: true, refs: 50`: the definition, and each use with its line. `refs`: every use; with
  `group_by: "symbol"` also the function around each; with `count: true` only how many per file. `calls`: who calls it.
- `rename`, `replace`, `insert`, `delete` and `act` only preview. `apply` with the `previewId` writes exactly that.
- A symbol is `name`, `Type/method`, `Trait/method` or `/name` for the top level of a file. You need not know its file: when
  several fit, the answer lists them.
- On `backend_unavailable`, `backend_blocked` or `trust_required` call `doctor` with `start: true` and do what it says.
- In another worktree or project, give its absolute path as `workspace` to every call.
- An answer may name a command line: `scia preview show` is the tool `preview_show`, `--limit` its parameter. Other commands
  belong in a shell.
- `only the first N listed`: a larger `max_output_bytes`, such as 45000, or `limit` gives more.
- Read each line with `!`: it is what the list lacks, such as uses in inactive `cfg`, macro bodies and doctests.
- Before you call something unused, delete it, or change its name or parameters, search the text for the whole word too
  (`rg -w NAME`) and account for each line that is not in the list. Your own build does not show them all.
- To change a signature, edit the definition: the compiler lists the calls it sees, the text search the others.
- After an `apply` run the formatter and build; after a rename search for the old name in comments and strings. After
  `recovery_required`, `apply_outcome_unknown` or a lost answer of `apply` do not repeat it: call `recovery_status`.
