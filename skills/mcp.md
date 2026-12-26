These tools ask the project's language server, so they tell apart what only looks the same. Use them for the definition,
the uses, the callers or the implementations of one symbol, for a rename, and to replace a whole function. Use text search
for text, and an ordinary edit for a few characters.

- `inspect` with `source: true, refs: 50`: the definition, and each use with its line, in one answer. `refs`: every use; with
  `group_by: "symbol"` also the innermost function around each; with `count: true` only how many per file. `calls`: who
  calls it. `find`: symbols by a part of their name. `outline`: those of one file.
- `rename`, `replace`, `insert`, `delete` and `act` only make a preview and write nothing. `apply` with the `previewId`
  writes exactly that.
- A symbol is `name`, `Type/method`, `Trait/method` or `/name` for the top level of a file. You need not know its file. When
  several fit, the answer lists them: take one with `file`, `kind` or a longer path.
- The first call starts the server and waits for it. On `backend_unavailable`, `backend_blocked` or `trust_required` call
  `doctor` with `start: true` and do what it says.
- In another worktree than the one you were started in, give its absolute path as `workspace` to every call.
- An answer may name a command line: `scia preview show` is the tool `preview_show`, and `--group-by symbol` its parameter
  `group_by`. `scia backend …` and other commands that are no tool belong in a shell; without one, ask the user to run them.
- `only the first N listed`: the answer reached its size limit; a larger `max_output_bytes`, such as 45000, or `limit` gives
  more.
- The first lines, those with `!`, show what a list or count lacks, such as the lines where the server does not know what
  the name is: inactive `cfg` and features, macro bodies, `quote!`, doctests. Read each: it may be a use.
- Before you call something unused, delete it, or change its name or parameters, search the text for the whole word too, as
  with `rg -w NAME`, and account for each line that is not in the list. Your own build does not show a use on another
  platform, behind a feature or in a doctest.
- To change a signature, edit the definition and let the compiler list the calls it sees; the others are those of the text
  search.
- After an `apply` run the project's formatter and build, and after a rename search for the old name in comments and
  strings. After `recovery_required`, `apply_outcome_unknown` or a lost answer of `apply` files may have been written: do not
  repeat it, call `recovery_status`.
