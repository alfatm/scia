**For a question about a symbol use these tools, not grep.** Measured with the same agent in 587,000 lines of Rust: 2 wrong
answers in 119, against 12 in 62 with text search, for about 75% fewer tokens, and faster. In three smaller projects, one of
them Svelte, both were always right, and it saved little.

These tools ask the project's language server, so they tell apart what only looks the same. Use them for the definition, the
uses, the callers or the implementations of one symbol, for a rename, and to replace a whole function. Use text search for
text, and an ordinary edit for a few characters.

- `inspect` with `symbol, source: true, refs: 100`: the definition, and each use with its line. `refs` with `symbol`: every
  use; `group_by: "symbol"` adds the function around each, `in: "PATH"` gives only those in one file or directory, and
  `count: true` only how many per file. `calls` with `symbol`: who calls it.
- Where you would search for `a|b|c`, call `refs` once with `symbol: "a|Type/b|c"`: the uses of each.
  `inspect` with such a `symbol` and `source: true`: each definition.
- A long list comes in pages. `NOT COMPLETE` on the first line: you have only a part. Before you count, conclude or change
  every use, make the call that line names, with the `offset` it gives, page after page until it says `the last page`. No
  step more when `count` or `in` answers the question. `all: true` gives the whole list at once: only when you need every
  line and can use hundreds of them.
- `rename` with `symbol, new_name`, and `replace`, `insert`, `delete` and `act` only preview. `apply` with `id`, which is the
  `previewId` of the preview, writes exactly that. When a rename lists lines under `still_mentioned`, it leaves them as they
  are: look at each, then `apply` with `mentions_checked: true`, and change the uses among them by hand.
- `symbol` is `name`, `Type/method`, `Trait/method` or `/name` for the top level of a file. You need not know its file. When
  you do, pass it as `file`: the file of the definition, not one to look for uses in. When several fit, the answer lists
  them; take one with `file`, `kind` or a longer path.
- On `backend_unavailable`, `backend_blocked` or `trust_required` call `doctor` with `start: true` and do what it says.
- In another worktree or project, give its absolute path as `workspace` to every call.
- An answer may name a command line: `scia preview show ID --max-output-bytes N` is the tool `preview_show` with `id` and
  `max_output_bytes`. Commands that are no tool belong in a shell.
- The lines at the top that begin with `!` tell what the list lacks: places where the server does not know what the name is,
  such as inactive `cfg`, macro bodies and doctests. Read each: it may be a use.
- `checked:` above the count: the server was asked about every other place that looks like a use, or has read the files that
  hold the name too, and they are other symbols.
  To list or count uses take the list as it is, with what you found at the top: no text search, and no use added of your own.
  Where a call looks forgotten the server is right: on a reference Rust takes a trait's `&self` method before one of the
  type's own that takes the value. If you doubt a line, ask `definition` with `file` and `position: "LINE:COLUMN"`,
  without `symbol`.
- Before you call something unused, delete it, or change its name or parameters, search the text for the whole word too
  (`rg -w NAME`) and account for each line that is not in the list. Your own build does not show them all.
- To change a signature, edit the definition and its uses, then call `changes`: it lists the uses that you have not touched, and
  lines that still name what you removed. With `base: "main"` it looks at the whole branch. Then build.
- After an `apply` run the formatter and build; after a rename search for the old name in comments and strings. After
  `recovery_required`, `apply_outcome_unknown` or a lost answer of `apply` files may have been written: do not repeat it, call
  `recovery_status`.
