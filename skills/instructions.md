## Code by symbol: `scia`

`scia` asks the language server, so it tells apart what only looks the same. Use it for the definition, the uses, the
callers or the implementations of one symbol, for a rename, and to replace a whole function. Use `rg` for text, and an
ordinary edit for a few characters.

```bash
scia inspect Type/method --source --refs 50 --format compact   # the definition, and each use with its line
scia refs Type/method --limit 1000 --format compact            # every use; --count: only how many per file
scia calls name --depth 2 --format compact                     # who calls it; --outgoing: what it calls
scia find part_of_name --format compact                        # also: outline FILE, implementations Trait/method
scia rename Type/method new_name --format compact              # a preview; nothing is written yet
scia replace Type/method --format compact --stdin < new.rs     # a preview; also insert --before or --after
scia apply prv_…                                               # writes the preview
```

- A symbol is `name`, `Type/method` or `/name` for the top level of a file; `--file FILE` narrows it.
- The first command starts the server and waits for it. No setup; only when one fails with exit code 4, run
  `scia doctor --start --format compact` and do what it says.
- `only the first N listed`: the answer reached its size limit; `--max-output-bytes 60000` gives more.
- A list without `! partial` is all the server knows: do not search for it again with `rg`. It lacks the bodies of
  `macro_rules!` and code behind an inactive `cfg`.
- To change a signature, edit the definition and let the compiler list the calls to change: that is shorter than `refs`.
- After an `apply` run the project's formatter and build. Exit code 6: files may have been written, so do not repeat it,
  run `scia recovery status`.
