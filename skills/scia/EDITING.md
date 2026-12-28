# Edits

Every edit is a preview first. scia refuses when it is in doubt, and nothing is written before `apply`.

## Replace or insert

Name the symbol. The new text comes from standard input or from a file.

```bash
scia replace UserService/create --stdin < new.rs
scia insert --after UserService/create --from-file more.rs
scia insert --before UserService/create --from-file more.rs
```

- `replace` replaces exactly what `read` shows, its doc comments and attributes included. Give the whole definition.
  `replace` and `insert` both refuse empty text: `scia delete` deletes.
- Your text gets the line ends of the file, and one line end at its end is dropped, as is a BOM. The indentation
  of the first line may be there or not. Indent the other lines yourself.
- `insert` adds no blank line: begin the text with one for `--after`, end it with one for `--before`.
  Doc comments and attributes belong to the definition, so `--before` puts the text above them.
- `shared_line`: other code, such as a comma, stands on the same line. Replace the enclosing definition instead,
  or use an ordinary edit when there is none.
- In TypeScript the definition of `export const a = 1;` is `a = 1`, without what stands around it: replace what `read` shows.
- `definition_range_unknown`: the server gives only the place of the name. Use an ordinary edit.
- The definition goes as it stands now, so look in the preview for lines you have not seen. Where somebody else edits
  the same files, let scia refuse such an edit: pass the `result.locator` of `scia read` with `--locator`, as it is, or
  the digest of the file you read with `--expected-digest`, next to SYMBOL and `--file`.

## Rename

```bash
scia rename UserService/create register
scia rename Repository/load fetch --file src/service.rs
```

It changes every use the server knows, in all files at once, and that is never proven to be all of them
(`completeness` is `unknown`, warning `rename_scope`). What stays: uses in the bodies of `macro_rules!` (the arguments of a
macro call are covered), behind an inactive `cfg` or feature and in doctests, which `still_mentioned` shows first; and
comments, doc links, strings and files that the server does not read, which `old_name_in_text` lists. After the apply change by hand those
of them that mean this symbol and leave the others, and build: your own
build does not show a use on another platform or behind a feature. To rename a method of a trait, name the trait's method and
not one implementation.

- `incomplete_references`: the server does not know all uses yet: retry, or raise `--timeout`. When the message names
  files that were not searched, this rename cannot be done by scia: change the uses there by hand. When it names
  `--mentions-checked`, look with `rg -w` first and run it again with that.
- `still_mentioned`: the name stands where the server does not know what it is, for example behind an inactive `cfg`, in a
  macro body, on a value of type `any`, or in a Svelte component without the plugin. The preview is ready, and leaves those lines as they are. Look at
  each, then run `scia apply ID --mentions-checked`, and change the ones that are uses yourself. An apply without that is
  refused and writes nothing. Do not rename with `sed` instead.
- `old_name_in_text`: it holds nothing up. First come the lines that name the type too, then those in the files that the
  rename changes. When it says `and N more`, see the others with the `rg -w` that it names. When there are none
  `rename_scope` says so. Files that git ignores, and those of another repository within this one, are not searched.
- `external_references`: the symbol is also used or declared outside the workspace.
- `rename_refused`: the message says why, for example that the new name is not valid, or that an impl block has no name.
- Renaming a file, or a module that has its own file, is not supported.

## Delete

```bash
scia delete never_called --file src/service.rs
```

It takes a Rust function, type, trait or constant that is not `pub`, with its doc comments, attributes, and the comments
right above it. In TypeScript, JavaScript and Svelte it takes a function, class, type, enum or constant at the top level of a
file, exported or not, and a method of a class, with its `/** … */`.

- `still_used`: `uses` lists where, also in tests. Change those first, or leave the code.
- `still_mentioned`: the server knows of no use, but the name stands on the lines under `mentions`. It does not see macro
  bodies, code behind an inactive `cfg`, names in strings such as `#[serde(default = "name")]`, and every use of a file
  that two crates share, such as `tests/common/mod.rs`. Hidden directories and files other than `.rs` are not searched. Look at each line (`mentionsTruncated`: `rg -w NAME` has the
  rest). Only when none means this definition, run it again with `--mentions-checked`.
  In scripts the lines are uses through a value of type `any`, strings, comments, other files, and lines that take all that
  the file exports, such as `Object.values(all)` after `import * as all`: that one is a use although the name is not in it.
- `delete_refused`: something out of sight may use it, and the message says what. When you know that nothing does, use an
  ordinary edit.

Build after the apply; in TypeScript and Svelte `scia apply ID --diagnostics` tells what no longer compiles.

## Fixes and refactorings of the server

```bash
scia actions --file src/service.rs --position 12:16 --kind quickfix --format compact
scia act 'Import `std::collections::HashMap`' --file src/service.rs --position 12:16
scia act 'Extract into function' --file src/service.rs --text 'a + b * c'
```

`actions` lists what the server offers for one place, `act` previews the one with exactly that title. Use them for a
missing import, a `match` with missing arms, an extraction or an inlining; type a small change yourself.

- The place is `--text`, code that stands in the file once, for an extraction; or `--position`, for a fix the `line` and
  `column` of its diagnostic, for an inlining the name.
- The server picks new names itself, such as `fun_name`: rename afterwards.
- `action_refused`: it changes other files, runs a command inside the server, or is a fix from an earlier `cargo check`
  (`unavailable` in the list says so before). Use an ordinary edit.
- For TypeScript only the fixes work; its refactorings are commands of the server, and `act` refuses them.
- `needs_confirmation`: the server itself doubts the edit. Read the diff twice.

## Look, then apply

```bash
scia preview show prv_0123456789abcdef0123456789abcdef
scia apply prv_0123456789abcdef0123456789abcdef --diagnostics
scia preview discard prv_0123456789abcdef0123456789abcdef
```

Read the whole diff. That of a `rename` has in the compact form only the changed lines, and `preview show` has those
around them too. With `diffTruncated` the warning gives the command that shows all of it. `unchanged` means that
the edit changes nothing, and there is no preview.

`apply` writes exactly the preview. It is refused (exit code 5) when a file changed since, or the language server was
restarted: read the symbol again and make a new preview. Never force an old one by hand. That of a rename is also refused
with `still_mentioned`, when it leaves lines that you have to look at first: see "Rename".

With `--diagnostics` the answer has what the change added (`new`) and removed (`gone`) in the files it wrote. Fix the
`new` ones first; one on a line you edited is under both. An empty `new` is no build: these are the server's own checks,
and rust-analyzer finds only a part of the compiler's errors.

For TypeScript and Svelte it covers the files that use what the edit changed too, also by way of something else in the same
file, and `users` names them: use it there for each edit that a caller may notice. `moreUsers` counts those beyond the first
20, which it did not check. A file that depends on the change by way of a third is not among them, so the project's own check
has the last word. For Rust build instead: a changed parameter breaks files
that this does not look into.

With a `status` other than `ok` the files under `unchecked` are not known, or there may be more users
(`users_not_all_known`), and empty lists mean nothing for them; the apply itself is done all the same.

Let it end by itself: `--timeout` does not bound it, and a killed `apply` leaves some files written and others not.

One edit at a time: after an `apply` every locator of a file it changed is stale.

## When the outcome is unknown

`apply_outcome_unknown` (exit code 6) means that the files may have been written. Do not run `apply` again, and do not
make the same edit another way. Ask what happened:

```bash
scia receipt show prv_0123456789abcdef0123456789abcdef
scia recovery status
```

The same holds when stdout could not be written (exit code 8): the line on stderr, `the answer was lost about prv_…`,
names the ID to ask for.

A receipt with the outcome `applied` means it is done. When there is no receipt and `required` is `false`, nothing was
written, unless the user has settled a recovery since: check `git diff`, then make a new preview. The old one may stay
reserved for ever (`application_busy`).

When `recovery status` says `required: true`, an apply was interrupted, and every later one here is refused
(`recovery_required`). Stop and show the user the answer with its `next`; they decide.

With `filesystemState` `changed` everything is written and `accept-current` is all it takes; with `in_transition` the
apply may still be running, so ask again first. Else:

1. `scia backend recovery rollback TRANSACTION_ID --manifest-digest DIGEST` puts the old text back.
2. Only when that is refused with `recovery_failed`, as after a kill in the middle of a file: copy
   `.lspctl-TRANSACTION_ID` in the workspace if git does not have the old text, then
   `scia backend recovery accept-current` with the same arguments. It leaves the files as they are, deletes that
   directory and lets applies work again.
3. Put the files that `recovery status` listed right by hand, for example from git.

Both commands take the files only as the last `recovery status` saw them. After any change to them
(`recovery_conflict`) run it again and use the new digest.

## Afterwards

Run the project's own formatter, build and tests: scia checks that the bytes are the planned ones, not that the program
is right.
