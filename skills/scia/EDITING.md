# Edits

Every edit is a preview first. scia refuses when it is in doubt, and nothing is written before `apply`.

## Replace or insert

Read the symbol, and pass its `result.locator` back as it is. The new text comes from standard input or from a file.

```bash
scia read UserService/create
scia replace --locator "$LOCATOR" --stdin < new.rs
scia insert --after --locator "$LOCATOR" --from-file more.rs
scia insert --before --locator "$LOCATOR" --from-file more.rs
```

- `replace` replaces exactly what `read` shows, its doc comments and attributes included. Give the whole definition.
  Empty text is refused: delete code with an ordinary edit.
- The line ends of the file are kept, and one line end at the end of your text is dropped. The indentation of the first
  line may be there or not. Indent the other lines yourself.
- `insert` adds no blank line: begin the text with one for `--after`, end it with one for `--before`.
- `shared_line`: other code, such as a comma, stands on the same line. Replace the enclosing definition instead.
- `definition_range_unknown`: the server gives only the place of the name. Use an ordinary edit.
- Instead of a locator, SYMBOL with `--file` and `--expected-digest` works too, with the digest of the file you read.

## Rename

```bash
scia rename UserService/create register
scia rename Repository/load fetch --file src/service.rs
```

It changes every use the server knows, in all files at once, and that is never proven to be all of them
(`completeness` is `unknown`, warning `rename_scope`). What stays: code in macro bodies and behind an inactive `cfg`,
doc links and doctests, comments and strings, and any file or target added since the server started. After the apply look
for the old name with `rg -w OLD_NAME`, and build. To rename a method of a trait, name the trait's method and not one
implementation.

- `incomplete_references`: the server does not know all uses yet. Retry, or raise `--timeout`.
- `external_references`: the symbol is also used or declared outside the workspace.
- `rename_refused`: the server says why, for example that the new name is not valid.

## Look, then apply

```bash
scia preview show prv_0123456789abcdef0123456789abcdef
scia apply prv_0123456789abcdef0123456789abcdef
scia preview discard prv_0123456789abcdef0123456789abcdef
```

Read the whole diff. With `diffTruncated` the warning gives the command that shows all of it. `unchanged` means that
the edit changes nothing, and there is no preview.

`apply` writes exactly the preview. It is refused (exit code 5) when a file changed since, or the language server was
restarted: read the symbol again and make a new preview. Never force an old one by hand.

Let it end by itself: `--timeout` does not bound it, and a killed `apply` leaves some files written and others not.

One edit at a time: after an `apply` every locator of a file it changed is stale.

## When the outcome is unknown

`apply_outcome_unknown` (exit code 6) means that the files may have been written. Do not run `apply` again, and do not
make the same edit another way. Ask what happened:

```bash
scia receipt show prv_0123456789abcdef0123456789abcdef
scia recovery status
```

A receipt with the outcome `applied` means it is done. When `recovery status` says `required: true`, stop and show it
to the user.

## Afterwards

Run the project's own formatter, build and tests: scia checks that the bytes are the planned ones, not that the program
is right.
