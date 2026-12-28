## Code by symbol: `scia`

`scia` asks the language server, so it tells apart what only looks the same. Use it for the definition, the uses, the
callers or the implementations of one symbol, for a rename, and to replace a whole function. Use `rg` for text, and an
ordinary edit for a few characters.

```bash
scia inspect Type/method --source --refs 100 --format compact  # the definition, and each use with its line
scia refs Type/method --format compact                         # every use with its line; --in PATH: those in one place
scia refs Type/method --group-by symbol --format compact       # also the innermost fn around each use
scia refs Type/method --count --format compact                 # only how many per file
scia refs 'name|Type/method' --format compact                  # the uses of several, each by itself
scia inspect 'name|Type/method' --source --format compact      # the definitions of several
scia calls name --depth 2 --format compact                     # who calls it; --outgoing: what it calls
scia find part_of_name --format compact                        # also: outline FILE, implementations Trait/method
scia rename Type/method new_name --format compact              # a preview; nothing is written yet
scia replace Type/method --format compact --stdin < new.rs     # a preview; also insert --before or --after
scia apply prv_…                                               # writes the preview
```

- A symbol is `name`, `Type/method`, `Trait/method` or `/name` for the top level of a file. You need not know its file.
  `--file` is the file of the definition, not one to look for uses in. When several fit, the answer lists them: take one with `--file`, `--kind` or a longer path.
- The first command starts the server and waits for it. No setup; only when one fails with exit code 4, run
  `scia doctor --start --format compact` and do what it says.
- A long list comes in pages. `NOT COMPLETE` on the first line: you have only a part. Before you count, conclude or change
  every use, run the command that line names with the `--offset` it gives, page after page until it says `the last page`.
  When only one place matters, `--in PATH`; when only the number, `--count`. `--all` gives the whole list at once: only when
  you need every line and can use hundreds of them.
- The first lines, those with `!`, show what a list or count lacks, such as the lines where the server does not know what the
  name is: inactive `cfg` and features, macro bodies, `quote!`, doctests. Read each: it may be a use.
- `checked:` above the count: the server was asked about every other place that looks like a use, or has read the files that
  hold the name too, and they are other symbols.
  To list or count uses take the list as it is: no text search, and no use added of your own. If you doubt a line, ask
  `scia definition --file FILE --position LINE:COLUMN`.
- Before you call something unused, delete it, or change its name or parameters, run `rg -w NAME` too and account for each line
  that is not in the list. Your own build does not show a use on another platform, behind a feature or in a doctest.
- To change a signature, edit the definition and its uses, then run `scia changes --format compact`: it lists the uses that you
  have not touched, and lines that still name what you removed. `scia changes main` looks at the whole branch. Then build.
- A rename leaves the lines under `still_mentioned` as they are: look at each, then `scia apply ID --mentions-checked`, and
  change the uses among them by hand.
- After an `apply` run the project's formatter and build, and after a rename `rg -w OLD_NAME` for comments and strings, all
  in one command. Exit code 6: files may have been written, so do not repeat it, run `scia recovery status`.
