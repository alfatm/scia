# Changelog

## Unreleased

- **scia builds for macOS and Windows, and on Windows it answers.** There a path had one form in scia and another in git, cargo and the
  servers, so lines that may be uses were listed twice or as unknown; npm and the servers it installs were not found. It was tried
  under wine, not on Windows, and on macOS not at all ([what was tried](docs/compatibility.md#platforms)).
- **`scia setup --remove` takes back what `scia setup` has done**: the connection to Claude Code and OpenCode, the hints, the
  configuration and the language servers of npm. What you have written or changed yourself stays, and the answer names it. It fails
  when something could not be taken back, so `scia setup --remove && cargo uninstall scia` leaves no agent with a program that is gone.
- `scia --version` prints the version.
- **`scia mcp --repl` is one tool that runs Python**, with the commands as functions: `s.refs("Type/method")`. An agent can loop,
  filter and join in one call, and only what it prints comes back. What a list lacks is told whatever the code keeps, and an edit
  is written only after its preview was shown. `scia setup --repl` connects it. The Python is a part of scia
  ([Monty](https://github.com/pydantic/monty)): it needs no other, and its code sees no files, network or programs.
- What another language's server could not load is no longer told above an answer in which that language has no part: in a project of
  TypeScript with a little Rust each answer began with it.
- **A Svelte component is known by its name**: `refs Button` and `inspect Button` give the uses of `Button.svelte`, where before there
  was no such symbol. Two components of the name are refused with their files. Lines that import it only as the program runs,
  `import("./Button.svelte")`, are listed to look at, and files of other packages that import the name are told.
- **Uses of a common name in SvelteKit take seconds and not most of a minute.** `refs` of a member called `height` or `title` in a
  project of 250 components took up to 45 seconds each time, of which nearly all was the TypeScript server working out types that
  nobody needs. The lists are the same.
- **What names the function of each use in Svelte takes a second or two, and not one for each file**: `refs --group-by symbol`, which
  `s.refs` of the REPL always asks for, `calls` and `find`. The uses of 13 members of a class, one question each, took 74 seconds and
  take 23. One question about several symbols, `refs "a|b" --group-by symbol`, asks about each file once: all members of five classes,
  20 in a question, took 287 seconds and take 80. A component without any symbol took 11 seconds, and takes one.
- **`hover` of a position in a Svelte component, and `definition` of what stands in a script or a package, take some 30 milliseconds**
  where they took a second. `definition` of what stands in another component takes one second and not two; in the same component it
  takes a second, as before.
- A component with an `{@attach}` can be read. Before, every question about it was refused with `malformed_server_result`.
- A scope that is no path, and `diagnostics` of a whole project from a server that tells only those of one file, are refused with what
  to do instead.
- **scia takes Rust 1.98 to build**, where it was 1.89, and its binary is 34 MB instead of 15, both because of that Python.
- **An ambiguous name lists first what an agent mostly means**: the field of a type or what stands at the top level, and last what is
  inside of functions and values. When only one stands in none, the refusal names it.
- **`scia mcp` tells the agent at the start in which directory it works and for which kinds of files**, where before the agent had
  to try.
- `--scope workspace`, and `--in` with it, is the whole workspace, with a warning; also `project`, `repository` and `all`.
- `--kind Method` is taken as `method`.
- `refs --count` and `refs` of several symbols list the uses in files that git leaves out when there are only a few, not their number.
- The diff of a preview has its files in the order of their names. A server gives them in another order each time.
- **`rename` lists the lines that keep the old name in comments, strings, documentation and code of another language** (`old_name_in_text`), where before it told you to
  search for them. Lines that name the type too, such as `Store::put`, come first. They hold nothing up: after the `apply`
  change those that mean the symbol. When there are none the answer says so.
- **`apply --diagnostics` finds the errors in the files that use what you changed**, in TypeScript and Svelte. A changed parameter
  breaks the callers, which stand in other files, and only those that the edit wrote were compared before. The preview of such an
  edit names the option. For Rust `cargo check` still answers that.
- **`delete` works in TypeScript, JavaScript and Svelte.** It takes a function, class, type, enum or constant at the top level of a
  file, and a method of a class, with the documentation above it. What the server cannot see is shown first (`still_mentioned`):
  uses through a value of type `any`, in strings, by an object of the same shape, and lines that take all that a file exports,
  such as `import * as all`. It refuses what may be used from outside, for example what a file exports that nothing but a test
  imports, as SvelteKit's `+page.ts`, and what has an effect when the file is loaded.
- **An answer about several symbols is no longer full of downloaded sources.** `refs 'a|b|…' --all` listed each line with the name in
  files that git leaves out: 140,000 of the 150,000 bytes for 20 methods in helix, which now take 15,000. For several symbols, and
  with `--count`, such lines are only counted; those of your own files are shown as before.
- **`implementations` names the file in which the type is defined** when it is another one than that of the `impl`. Agents looked for
  the type's own methods beside the `impl` and took them for missing.
- **A symbol may stand beside `--position`**, where it was refused. When it is not certain that it stands there, the
  answer is `position_mismatch`.

## 1.4.1

Only corrections of answers.

- **`find` no longer loses Rust symbols in a project with many names.** rust-analyzer stops at 128 names that have the letters in
  this order, and those that hold the word itself were often not among them: `find set` gave 1 function of 12 in scia's own
  code. What the files define is now added. Such a list still says `NOT COMPLETE`, because a macro may write more.
- `symbol_not_found` says when the server's list was cut: a name that a macro writes may then be missing.
- `find 'a|b'` is refused instead of answered with an empty list: ask for each name by itself.
- **A symbol is found while a build runs.** A build script that replaces Rust files took one away between the listing and the
  reading; the search ended there, and `refs "Type/new"` could say `symbol_not_found`. Now all is read again. `delete` was refused
  with `search_incomplete` for the same reason.
- **Uses are found in a workspace that the repository around it ignores**, and in submodules when the workspace is a directory below
  the top of the repository. Those in projects of TypeScript and Svelte that the server had not loaded were left out.
- **A use of what another package was built from is shown** by `refs`, `rename` and `changes`. In a repository of several packages one may
  read the declarations in `dist` of another, and the server takes the function there for a different one.
- **`replace` of an interface in a Svelte component no longer leaves a `}` behind.** The server ends such an interface before its
  last bracket.
- **Diagnostics of TypeScript are up to date with the server that `scia setup` installs.** It only publishes them, some time later,
  so `scia diagnostics` called them `unknown` and `apply --diagnostics` had nothing to compare.
- `act` no longer says that rust-analyzer asks for a look at every edit: only when a part of it is one to confirm.
- When another build of scia has left its background server running, the refusal holds the command that stops it.

## 1.4.0

- **`refs` takes several symbols at once**, as a text search does: `refs 'follow_move|Order/create'`, in the MCP tool too. Each has
  its own list, count and warnings, and a name that is not found or fits several symbols costs the others nothing.
- **`inspect` takes several symbols at once too.** `inspect 'follow_move|Order/create' --source` gives the definitions that agents
  read with `grep -A30` and `sed`. What does not fit is cut from all of them alike, and the sources last.
- **An answer is cut where it was refused for its size.** `refs --all` for a common name was `output_too_large` when the lines that
  may be no uses did not fit. Now it shows as many of them as fit and says how many more there are.
- **Two questions of agents that were refused are answered.** `refs` and `inspect` with `count` and `group_by` give the counts, and
  `inspect` with `refs: 0` leaves the uses out.
- **A Rust symbol can be named with its module**, as the code does: `output::share`, `crate::output::share` or
  `package::output::Type::method`. When others have the name the answer says where, and an edit refuses until you name the file.
  A path through a `pub use` is refused, and the refusal tells which files have the symbol, unless they are many.
- **`calls` says how many calls there are**: `18 calls in 17 functions` above the list, and `2 calls at 140, 155` in a row. The depth
  stands only in rows that are not direct callers. In JSON each item has `calls`.
- **What was checked stands above the number of uses, and not between it and the list.** A model took `do not count them` for the
  list itself.
- **Your own code comes first among the lines that the server knows nothing about.** Those in files that git leaves out, such as
  downloaded sources, come last.
- **More names lead to their symbol.** `Type/new` is found however many types have a `new`; before, scia read 20 of the files and
  refused when there were more. `width(` is the function where a field has the same name. A constant that a macro writes, such as
  a flag of `bitflags!`, can be asked for by name in `refs` and `definition`.
- **Claude Code and OpenCode are reminded of scia when they search for a symbol with `grep`.** Agents that knew the tools did
  not use them. After such a search one line now names the question to `refs` that answers it, for a subagent and for another
  worktree too, and with the type when `registers.push(` or the other names tell which `push` is meant. At most three times for
  each agent, not after it has asked scia, only for symbols that the project defines, and without starting a server. Run `scia
  setup` again to get it. `claude plugin disable scia-hint@skills-dir` turns it off, and `"plugins": ["-scia-hint"]` in
  `opencode.json`.

## 1.3.0

- **`scia changes` finds the uses that a change has forgotten**, also as a tool of `scia mcp`. It reads from git which definitions
  were removed, moved to another file or got another signature or type, and lists the uses that were not touched. A method with
  the same name on another type is not among them, and lines that your own build does not see are: another platform, a feature, a
  macro, a Svelte component. `scia changes main` looks at the whole branch.
- **`scia gain` tells how many tokens scia has saved your agents**, by an estimate that you can check, and how many places of
  other symbols with the same name it has told apart. `scia gain --line` is for the status line of Claude Code. `scia mcp` counts
  on your machine, by day and project, and sends nothing.
- **Claude Code has `refs` and `inspect` at once**, without a search for tools first. The others are found by that search as
  before. It costs about 1,000 tokens in each request; `"alwaysLoad": false` in the entry of the server turns it off.
- **The first question about a common name in a large project gets its answer**, when `--timeout` leaves the time. `refs`, `calls`
  and `inspect` gave up after 30 seconds whatever `--timeout` said, and said not to try again. Now they ask again by themselves
  until `--timeout` is over, and a refusal says that the same call may be repeated.
- **`--timeout` is 110 seconds by default, and not 30.** A project of 590,000 lines needs about 40 for its first answer, and was
  refused it. A server that hangs is noticed later too: give a shorter `--timeout` where that matters.
- **`definition` says what it is for at a call**: with its file and position it tells whose method is called. An agent that did not
  know took the type from the text, and was wrong.
- **Lines that the language server knows nothing about are told in a useful order**: code first, examples in doc comments last.
  `refs --all` shows all of them and not only 20, and `refs --in PATH` those below the path, with the number of the others.

## 1.2.1

- **A symbol may be written as the language writes it**: `Type::method` and `Type.method` are the same as `Type/method`. Agents
  write it so, and were told that there is no such symbol. A function in TypeScript's `namespace A.B` is found as `A.B.f` too. When
  such a name fits two symbols, the answer names both and takes neither.

## 1.2.0

**After the update** run `scia setup` again: the first two changes are in the configuration that it writes. A language server
that the old version has started answers no question of the new one (`owner_build_incompatible`): it stops by itself when it is
idle, and `scia doctor --start` gives the command that stops it at once.

**A script that calls `rename` has to change.** It is no longer refused for lines that it leaves as they are. It gives its preview
at once, lists the lines under `still_mentioned`, and `apply` writes it only with `--mentions-checked`. The ID of such a preview
ends with `-unchecked`.

- **A TypeScript project is read with its own TypeScript**, and with that of scia only when it has none. Before, 6.0.3 was
  used everywhere, and told of errors that the project's build does not have, such as `Cannot find name 'process'`. The
  `typescript` in the `node_modules` of a project is code that runs, as its `build.rs` and `svelte.config.js` did before.
- **`.jsx` files are served.** Before, `find` did not know what they define, and a `rename` that touched one was refused.
- `find` names the files that may define the name and that no language server is configured for, such as `.vue`, instead of
  answering only `no symbols`. A `symbol_not_found` names them too. Not with Rust alone configured, where no text is searched.
- **`scia setup` loses nothing that worked.** Without npm in `PATH`, or when npm could not get newer servers, it took those of
  TypeScript and Svelte out of the configuration, and the second case deleted them. Now they stay, and the answer says
  `server_not_updated`.
- `scia setup` tells when the sources of the Rust standard library could not be installed (`rust_src_not_installed`), and
  keeps every earlier configuration, not only the last.
- `scia setup` names the file with the text that it has replaced: copy from there what you had added. An empty configuration,
  as an interrupted setup could leave, is written again.
- TypeScript and Svelte need Node 22.22.2 or newer; it said 22.
- **Long answers come in pages.** `refs`, `calls` and `outline` give 100 lines, or up to 150 when that is all; `refs` and
  `calls` gave 50 before, and `outline` everything. The first line says `NOT COMPLETE` and names the `--offset` of the next
  page, for `find` and a long `read` too. A page of a list that has changed is refused (`list_changed`). In JSON `page`
  tells which part the answer has, and `page.next` is the next offset.
- `--all` gives everything at once instead of pages, for `refs`, `calls`, `outline`, `find` and `read`; in MCP `all: true`.
- `refs` tells which files the uses on the next pages are in, and `--in PATH` gives those of one file or directory.
- `outline` shows a Rust `mod tests` as one line with how much is in it; `--tests` lists that too.
- **Far fewer false alarms about Svelte components and large TypeScript projects.** `refs` and `calls` sent the agent to
  every component and to all files over 100 that hold the name, although the server had read them. Now they do so only for
  those that it has not read, cannot parse or that are written without types. For the others `checked:` says in one line
  which uses the server cannot know.  `rename` still lists every line,
  because it is written.
- **`refs` and `rename` show the lines of scripts where a TypeScript value has no type**, such as `job.status()` with
  `job: any` or from an import that failed. The server leaves them out without a word. `refs` lists them under
  `unresolved_uses`. `rename` lists them under `still_mentioned`, and `apply` then asks for `--mentions-checked`. In a Svelte
  component where the server knows one use, `rename` lists the other lines where the name may be a member, and so does `refs`
  when the component is written without types.
- **`refs` and `rename` lose no uses in many files outside of a project.** With more than 128 such files that hold the name,
  a second `refs` left some out without a word, because the language server had closed them.
- **`refs` on TypeScript says when nothing is left to search**: that the server has read every script and component in which git
  finds the name, which of them to look into because their project does not know the definition, and which uses no server
  can know. In JSON `searched`.
- **`Class/member` without a file is found faster in a project with components**: only files that name the class are read. In
  one project a question took 1 second instead of 15, and one that was refused because too many files held the name is answered.
- **For Rust a list of uses says what the other places are**: how many only look like a use, and which call a trait's method of
  the same name.
- `inspect --count` tells how many uses there are, and in which files, without listing them. A `symbol_not_found` for a file
  names the one that defines the symbol.
- `scia doctor` tells when `RUSTUP_TOOLCHAIN` is not the toolchain of `rustc` (`toolchains_differ`): rust-analyzer then lists
  fewer uses without a word.
- The descriptions of the MCP tools are a quarter shorter, and tell an agent when they are worth more than a text search.

## 1.1.1

- **A project without Rust is no longer told that Rust could not load it.** With the one configuration that `scia setup`
  writes for all projects, `refs` and `rename` in TypeScript or Svelte gave a false `project_not_loaded`, `find` failed for a
  name that does not exist, and `scia doctor --start` was not ready.

## 1.1.0

- **`scia setup` makes scia ready in one step, for all projects**: it installs the language servers of Rust, TypeScript and
  Svelte, writes their configuration unless you have one of your own, and connects Claude Code and OpenCode to `scia mcp`.

## 1.0.0

The first release.

**What it does.** One command for coding agents that finds, reads and changes code by symbol, through language servers:

- `find`, `outline`, `read`, `refs`, `calls`, `inspect`, `definition`, `implementations`, `hover`, `diagnostics`;
- `replace`, `insert`, `rename`, `delete`, `actions` and `act`, each a preview first, which `apply` writes exactly;
- a skill for Claude Code and OpenCode: `scia skill install`;
- the commands that ask and edit as MCP tools: `scia mcp`, and `scia mcp install` for Claude Code and OpenCode.

An edit is refused, not guessed, when its target is ambiguous, when a file changed since it was read, and when a rename or
a deletion would leave a line behind that the server does not know.

**What it was tried with.** Rust, TypeScript and Svelte, on Linux x86_64. macOS and Windows are not tried.
[docs/compatibility.md](https://github.com/alfatm/scia/blob/main/docs/compatibility.md) has the whole list.

**What to know before you use it.**

- The language server is not included, and is told in a configuration file; `scia doctor` says what is missing.
- `refs` and `rename` reach what the server knows. For Rust the lines it does not know are shown beside the list; names in
  strings, doc links and generated code are not.
- `delete` takes Rust only.
- The first question about a workspace waits for the server's index, from seconds to minutes.
