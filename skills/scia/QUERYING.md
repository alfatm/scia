# Questions

## Find the symbol

```bash
scia find create --format compact
scia find UserService/cre --kind method --scope src --limit 50
scia outline src/service.rs --depth 1 --format compact
```

`find` takes a part of one name, not `a|b`; in a path such as `Type/method` only the last name may be a part. It searches the
server's index, which leaves out fields and, in Rust, impl blocks: name their file with `--file`. In a repository of
several languages it asks every server whose files hold the name. A name that fits several
symbols is refused with the candidates (exit code 3). The one exception is in Rust: `Type/method` means the type's own
method when traits of the type have one of that name too, as in a call. `trait_methods_left_out` names the others: look at them, another type of the same name may be among them.
A command that edits refuses this case as well.
In Rust the path of the module tells namesakes apart too: `output::share`, `crate::output::share`, `package::output::Type::method`. The module is the
file with the definition. scia follows no `pub use`: such a path is refused, and the answer names the files that have the symbol, unless they are many. When others
have the name, `namesakes_left_out` tells where: look whether a `pub use` leads to one of them. A command that edits refuses this case: pass the `file`, and for one of
the others leave the module out.
The helpers of `tests/` are found by `crate::…` or without a module.

In several projects at once, up to 8, and only with `find`:

```bash
scia find UserService --workspace ../backend --workspace ../shared-sdk
```

`result.workspaces` holds one entry for each, with its own `status`, `items` and `meta`, and `file` relative to its
`workspace`. One that is `failed` says nothing about what it holds. `--limit` and `--timeout` are for all of them
together. To go on, name the one workspace: `scia read UserService --workspace ../backend`.

## Read it

```bash
scia read UserService/create
scia read UserService/create --file src/service.rs --kind method
scia inspect UserService/create --source --refs 20 --diagnostics
scia hover UserService/create --format compact
```

`read` gives the whole definition with its doc comments, and `result.locator`: the file, the bytes and their digest. Pass
the locator back as it is instead of a name; it is refused once the file has changed.

`inspect` finds the symbol once and gives each part a `status`: `ok`, `partial`, `stale`, `unsupported` or
`unavailable`, with a `reason`. Each use comes with its line. It costs less than the same commands one by one. `--group-by symbol` names the function
or type each use stands in, here and in `refs`.

## Follow it

```bash
scia refs UserService/create --format compact
scia refs UserService/create --count
scia refs UserService/create --group-by symbol
scia refs UserService/create --in tests
scia refs 'register|UserService/create' --format compact
scia calls UserService/create --depth 3 --format compact
scia calls UserService/create --outgoing
scia implementations Repository/load --format compact
scia declaration UserService/create
scia definition --file src/api.rs --position 4:13
scia type-definition --file src/api.rs --position 4:5
```

`--position LINE:COLUMN` asks about what stands at a place; both numbers start at 1, and a column counts characters.
A symbol beside it must be what stands there, or the answer is `position_mismatch`.
`implementations` ends a line with `type in FILE:LINE` when a type that is named by its path is defined in another file than the `impl`. For its own methods ask for `Type/method`: they may stand in a third one.
The uses of a trait's method include the calls through the trait; those of one implementation do not.

`refs 'a|Type/b'` answers for up to 20 symbols, as a text search for `a|b` does, and tells the uses of each apart. `inspect`
with such a name and `--source` gives the definition of each.
`result.symbols` holds one entry for each, with its own `status`, `refs` and `meta`; one that is `failed` says nothing of its
uses, only why, and costs the others nothing. `--limit` is for each, the size of the output for all together, and the
other options are for all. To go on with a long list ask for that symbol alone, with the `--offset` its entry gives.

`calls` follows functions only, level by level: `depth` is the distance, `via` the function in between, `calls` how many
there are, `callLines` their lines. `--outgoing` turns it round; what is `external` is named and not followed. A function that is only
named, as in `map(create)`, counts as called. A call the server does not know, as in a macro's body, is under `unresolved_uses`. A call outside any
function, as in a `const` or a type, is not listed: before you change or delete something, ask `refs` for its uses.

## Check a change for uses it has forgotten

```bash
scia changes --format compact        # what is not committed
scia changes main --format compact   # the whole branch, since it left main, with what is not committed
```

It reads from git which definitions were removed, moved to another file, or got another signature, type, order of parameters
or narrower visibility, and asks the server for their uses. It lists those that the change has not touched, and lines that
still name what is gone. `?` marks a line that may be no use: look at it. A call counts as touched when any of its lines is
new, right or not, so build and test all the same.

Files with a merge conflict are refused, and a default import that finds nothing hides the calls behind it: mend it, then ask
again. It does not tell of:

- a changed body or value: the uses may mean something else now, but nothing names them. The first line counts them;
- a method that is gone and whose calls now find one of the same name through `Deref` or a trait;
- a name in a string, and a renamed file of a component;
- a removed implementation of a trait or `derive`, implementations of a changed trait method, other bounds of an `impl`, and a
  new `#[cfg]`;
- added fields, variants and required methods of a trait, and a constructor for a class that had none;
- `export *` and `pub use a::*`, a default export without a name or of a name, `exports.a = …`;
- in TypeScript, members that are quoted, mapped or an index or call signature, and the second name of `const a = 1, b = 2`.

The first three no compiler finds, the others it does. Of a removed TypeScript member or property of a component the answer
counts the objects and elements that still have one called so, since the server does not tell whose they are: run `tsc` or
`svelte-check`.

It reads Rust, TypeScript, JavaScript, Vue, Svelte and Astro, looks into 50 definitions and shows 100 lines. `NOT COMPLETE`
names the definitions it has not looked into: ask `refs` for those that still exist, and `rg -w` for the others.

## Check it

```bash
scia diagnostics --file src/service.rs --format compact
scia diagnostics UserService/create
```

`freshness` is `fresh`, `stale` or `unknown`; an empty list proves something only when it is `fresh`. For Rust these are
rust-analyzer's own checks: `cargo check` finds more, so it has the last word. For TypeScript up to 6 it is always
`unknown`: run `tsc` or `svelte-check`.

## Keep the answer small

- `--format compact` for reading, JSON when you need a locator or a `previewId`.
- `refs --count` when only the number matters, or which files it touches.
- `refs`, `calls` and `outline` give pages of 100, and up to 150 when that is all; `find` gives the 20 best matches. `--limit N`
  changes that; more than the largest N there is counts as that one.
- The next page is the same command with the `--offset` that the answer names, in JSON `page.next`. `100/315-3fa9c1` means: go
  on after 100 of 315, and the end stands for which 315. When the list has changed, the page is refused with `list_changed`:
  begin again without it. `unresolved_uses` and `checked:` stand only on the first page.
- `--all` gives everything at once, for `refs`, `calls`, `outline`, `find` and `read`, or with `--offset` all that is left. Take
  it when you need every line and can use hundreds of them. It lifts the limit of the output to 1048576 bytes too, but not the
  limits of the server, such as 1000 uses: `NOT COMPLETE` then still says so.
- `--max-output-bytes N` cuts an answer to N bytes: at least 1024, by default 16384 for compact, 24576 for a list there, and
  1048576 for JSON. A cut answer says `truncated`, and `--offset` goes on from there, in `read` too, where it counts lines.
  Lines of `unresolved_uses` go first and without that word: the warning itself counts those that do not fit.
- `refs` gives the line of each use in the compact form, and in JSON only with `--include-source`.

## What an answer may lack

| Sign | Meaning |
|---|---|
| `completeness: complete` | nothing is missing from what was asked |
| `completeness: unknown` | all that the server knows; it knows only the code it has loaded |
| `completeness: partial` | something is missing: see `warnings` and `truncationReason` |
| `stale` on an item | the file is not the one the server was shown; ask again |
| `server_indexing` | the index was not finished in time; ask again or raise `--timeout` |
| `project_not_loaded` | the server could not load the project, so "nothing found" means nothing; the message says what to repair |
| `project_partly_loaded` | the server loaded it, but complains: uses in macros or of dependencies may be missing. Check with `rg` |
| `whole_workspace` | `--scope workspace` or `--in workspace` is no path there: the answer is about all of it |
| `other_languages`, `other_projects` | the server cannot look into the named files, for example components, or none is configured for them: `rg` there |
| `unresolved_uses` | Rust: these lines hold the name and are not in the list or its count, because the server does not know what it is there (inactive `cfg` and features, macro bodies, `quote!`, doctests, files of no crate, code that does not compile) or has left it out (a file that two crates share): look at each. The first 20 are shown, those in doc comments after the code, and those in files that git leaves out, such as downloaded sources, last; `refs --all` shows them all, `refs --in PATH` the first 20 below that path and how many there are elsewhere. For several symbols, and with `--count`, those in files that git leaves out are only counted. Not told: names in strings, a name that a macro puts together, code that a build script writes, files that are not `.rs`, and a name that means something else on another platform. TypeScript, `refs` only: in these lines of scripts the name is taken from a value whose type the server does not know (`any`, a failed import), so it may be this symbol: look at each |
| `checked:`, in JSON `elsewhere` | Rust, not for what belongs to a trait: the server was asked about each other place that looks like a use. `total` of them are another symbol for it, `unknown` are the lines of `unresolved_uses`, and `namesakes` are calls of a trait's method that has the same name. A file that two crates share was asked about in one of them |
| `checked:`, in JSON `searched` | TypeScript, `refs` only for all files: the server has read every script and component in which git finds the name (`whole`), or at least the components that it names, and knows no other use there. So do not search them again, but look into the files that it names as those of projects without the definition (`outside`). Look with `rg` only where you see that the symbol is used in a way that is in no list: through `any` or a failed import in a component (for scripts see `unresolved_uses`), by an export under another name, by its name in a string or as an event, or by another type of the same shape |
| `types_not_located` | `implementations`: for these it was not found out whether the type is defined in the file of the `impl`: the server did not say, or there are more than 50 to ask it about |
| `uses_not_searched` | some places that hold the name were not looked into: do what the message says. When it speaks of code that does not compile, repair that and ask again |
| `definition_unknown` | no use was found, but the server does not know the definition either: its file is in no loaded project, or the code is switched off. It says nothing about uses: `rg` |
| `callers_missing` | `calls` covers one TypeScript project; `refs` has the uses in the others |
| `projects_not_searched`, `server_not_searched`, `text_search_failed` | only a part of the projects or languages was searched: give `--file` |
| `capability_unavailable` | this server cannot do it; `scia doctor --start` lists what it can |

An empty list with `partial`, or with lines under `unresolved_uses`, is not "unused". Before a deletion, or a changed
parameter, run `rg -w NAME` too and account for each line that is not in the list.

The server may not notice a file that you wrote or changed yourself and that scia has not opened yet, above all below
`/tmp`: `scia outline FILE` shows it to the server.

The arguments of a command and the JSON Schema of its answer:

```bash
scia schema
scia schema refs
```
