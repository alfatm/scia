## Code by symbol: `scia`

`scia` asks the language server, so it tells apart what only looks the same. Use it for the definition, the uses, the
callers or the implementations of one symbol, for a rename, and to replace a whole function. Use `rg` for text, and an
ordinary edit for a few characters.

```bash
scia inspect Type/method --source --refs 50 --format compact   # the definition, and each use with its line
scia refs Type/method --limit 1000 --format compact            # every use with its line, in one step
scia refs Type/method --group-by symbol --format compact       # also the innermost fn around each use
scia refs Type/method --count --format compact                 # only how many per file; 0 references: unused
scia calls name --depth 2 --format compact                     # who calls it; --outgoing: what it calls
scia find part_of_name --format compact                        # also: outline FILE, implementations Trait/method
scia rename Type/method new_name --format compact              # a preview; nothing is written yet
scia replace Type/method --format compact --stdin < new.rs     # a preview; also insert --before or --after
scia apply prv_…                                               # writes the preview
```

- A symbol is `name`, `Type/method`, `Trait/method` or `/name` for the top level of a file. You need not know its file.
  When several fit, the answer lists them: take one with `--file`, `--kind` or a longer path.
- The first command starts the server and waits for it. No setup; only when one fails with exit code 4, run
  `scia doctor --start --format compact` and do what it says.
- `only the first N listed`: the answer reached its size limit; `--max-output-bytes 60000` gives more.
- Do not check a list with `rg`: what may be missing is told in the first lines, those with `!`, such as the lines in macro
  bodies that may use the name. Untold is what the build leaves out or makes: code behind an inactive `cfg`, doctests,
  `quote!`; and in a macro body a type that another file gives another name.
- To change a signature, edit the definition and let the compiler list the calls to change: the build has the last word.
- After an `apply` run the project's formatter and build, and after a rename `rg -w OLD_NAME` for comments and strings, all
  in one command. Exit code 6: files may have been written, so do not repeat it, run `scia recovery status`.
