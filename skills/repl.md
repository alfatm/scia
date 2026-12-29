**For a question about a symbol use the tool `repl`, not grep.** Its functions ask the project's language server, so they tell
apart what only looks the same: the definition, the uses, the callers and the implementations of a symbol, a rename, and the
replacement of a whole function. Use text search for text, and an ordinary edit for a few characters.

- Put the whole question into one piece of Python: `a = {c.path for c in s.calls("x")}`, then `a - b`. Only what you print and
  the value of the last line come back to you. There is no `return` and no `await`. It is a sandbox with a part of Python's
  library, as `json` and `re`: it sees no files and no other programs.
- `session` is a name you choose for your task. Calls with the same one share their variables, so go on with a list you have
  instead of asking again or typing it in. After an edit ask again: a list is as old as the call that made it.
- The lines at the top that begin with `!` are true whatever your code has filtered out. `NOT COMPLETE` and `FAILED`: a list
  lacks something, so do not count or conclude from it. `unresolved_uses`: places where the server does not know what the name
  is, such as inactive `cfg`, macro bodies and doctests. Print the `unresolved` of that answer: each may be a use.
- Else take the lists as they are: no text search, and no use added of your own. Before you call something unused, delete it,
  or change its name or parameters, search the text for the whole word too (`rg -w NAME`).
- A refusal of scia is an exception, `SciaError`, and its text begins with the reason. `ambiguous_symbol` lists what fits: take one
  with `file=`, `kind=` or a longer path. On `backend_unavailable`, `backend_blocked` or `trust_required` ask
  `s.doctor(start=True)` and do what it says.
- `s.rename`, `s.replace`, `s.insert`, `s.delete` and `s.act` only preview. Print the preview, look at it, and write it with
  `s.apply(p.previewId)` in the next call. When a rename lists lines under `still_mentioned`, it leaves them as they are: look
  at each, then apply with `mentions_checked=True`, and change the uses among them by hand.
- After an `apply` run the formatter and build. After `recovery_required`, `apply_outcome_unknown` or `session_ended` files may
  have been written: do not repeat it, ask `s.recovery_status()`.
- To change a signature, edit the definition and its uses, then ask `s.changes()`: it lists the uses that you have not touched.
- In another worktree or project pass its absolute path as `workspace=` to every function.
