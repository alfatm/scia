# Backend contract

What scia takes from [lspctl](https://github.com/alfatm/lspctl) without checking it, and what it learned by measuring.
Read this again whenever the pin moves.

Pinned revision: `be17b69e33bd018aba47ef09ea496789ea059a38` (lspctl 0.1.5 with our changes, `scia-lspctl` 0.2.2).

## Relied on, not checked

| Subject | What scia relies on |
|---|---|
| Owner | one background process per workspace, server and environment; started by the first command, reused by later ones, stopped when idle |
| Environment | the whole child environment is part of the Owner's identity (without `PWD`, `OLDPWD`, `SHLVL`, `_` and prompts): another variable means another Owner and another index |
| Trust and configuration | both are lspctl's, in lspctl's places; scia has none of its own |
| `setup` | judges a server as a query would, and starts none. A refusal for missing trust carries the words of the command that settles it in `requiredCommand` |
| `sessions`, `recovery_status` | start no Owner, but make lspctl's empty state directories; so `scia doctor` does too |
| Progress | `Evidence.progress` is the work running when the answer arrived, not when it was asked for; `capabilities` and `published-diagnostics` leave it empty whatever the server does |
| Refresh | a question about a position, `workspace/symbol` and diagnostics first show the server every open file as it is on disk; what could not be read is in `refresh_failures` |
| Evidence | the digest names the bytes the server was shown; scia compares it with the bytes it read itself |
| URIs in results | normalised by the backend, so a file in the workspace starts with the workspace URI |
| Previews | `preview_edit` and `rename` refuse an edit of any file that is not expected in exactly the given state, and leave no preview behind |
| `apply` | writes only the recorded plan, on the recorded bytes, while the Owner that computed it is alive; a repeated one returns the first receipt with the outcome `already_applied` |
| `delivery` of a failed `apply` | `not_sent` and `not_applicable` mean that nothing was written; anything else is `apply_outcome_unknown`. The exception: `state_unavailable`, `state_capacity_exceeded` and `stored_state_version_unsupported` say `not_applicable` also when the backend's records fail after the write, so they count as unknown too |
| `deadline` | bounds only the wait before dispatch, and an `apply` up to its first write; an Owner that is silent for 10 seconds ends a call by itself, and scia's own watchdog ends every command but `apply` two seconds after `--timeout` |
| An `apply` that was killed | the backend's journal knows it: `recovery status` lists it, and every later apply in the workspace is refused until it is settled. One that was killed before its journal was written leaves only a preview that stays reserved (`application_busy`), and no file changed |
| `recovery rollback` | restores the old text only when every write is proven. After a kill in the middle of one file it is refused with `recovery_failed` |
| `recovery accept-current` | the way out then. Like the rollback it takes the files only as the last `recovery status` has recorded them; after a change to them (`recovery_conflict`) a new status gives a new digest. It deletes `.lspctl-TRANSACTION_ID` with the old text |

## Measured

rust-analyzer 1.102.0-nightly (61893d5 2026-12-04), Linux.

| Fact | What scia does about it |
|---|---|
| `workspace/symbol` gives the range of the name only, and calls methods functions | candidates only say where to look; path, kind, lines and locator come from `documentSymbol` |
| it returns functions only when no type matched, unless the query has a `#` | appends `#` |
| it leaves out impl blocks and fields | "not found" suggests `--file` |
| it stops at 128 items and does not say so | 128 or more is a cut answer. For a path or an exact name the Rust files whose text may define it are read instead, up to 80, so that `Type/method` is found in a large workspace. What a macro writes is not in the text, so when nothing is found `symbol_not_found` says that the list was cut. Only beyond that a single hit is `ambiguous_symbol`, reason `incomplete_search`. Files that git ignores are read too; hidden directories and what cargo has built are not, because other checkouts of the project stand there. `find` asks for a part of a name, and the server matches any name with these letters in this order: `set` had one hit among its 128. The definitions in the text of the files that git does not ignore are added, however many. The answer stays `server_limit`, because what a macro writes is not in the text. The other way round, what stands in the call of a macro that drops it is listed, as `location-only` |
| it answers a question about a file of no loaded crate, or about code behind an inactive `cfg`, with an empty list | when `refs` finds nothing, it asks for the definition as well; if that is not listed either, the answer is `partial` with `definition_unknown`, and no number of uses is given |
| while indexing it answers `[]` with success | waits until the server is idle before the question and at the answer; else `partial` and `server_indexing` |
| progress tokens `rust-analyzer/flycheck/…` are `cargo check` | does not wait for them |
| a definition's range starts at the comments of the code before it on the same line (`a: u32, // metres`) | leaves out those that end that line; a comment that ends on the definition's own line counts as its own |
| requests fail with `content_modified`, `document_changed_during_query` or `document_changed_while_reading` while files change | asks again until the time limit |
| while it loads the workspace, also when it loads it again after an edit, it finds no symbols in any file | asks again until there are symbols or the server is idle; else `server_indexing` |
| the references of a trait's method include its implementations and callers; those of an implementation leave out the callers through the trait | a rename from an implementation is refused with `unexpected_target` when a caller's file is not among its references, and the message names the trait's method; otherwise it renames the trait's method everywhere |
| it answers the rename of an impl block with that of its type, and the rename of a module with that of its file too | refuses both: `rename_refused` names the type, `unexpected_target` says that renaming a file, or a module that has its own file, is not supported |
| `rustup`'s proxy does not work as the configured executable, because the backend follows its symlink to `rustup` | configure the path that `rustup which rust-analyzer` prints |
| the shims of `mise` are symlinks to `mise`, with the same effect | `doctor` reports both as `executable_is_proxy` |
| it offers the fixes of its own diagnostics whether or not the question names them, but `Inline variable` only for a point at the name, not for a range around it | tells the server the diagnostics all the same, because others need them; the skill says which place to give |
| it goes on offering the fixes of its last `cargo check`, at the places they had then, after the file has changed; lspctl reports no save, so no new check starts | knows them by the edit they come with, where its own are computed on demand, and does none: `unavailable` in the list, `action_refused` |
| it puts an import before a byte order mark, which breaks the file | refuses an action that edits the very start of such a file |
| `workspace/diagnostic` is not supported | `diagnostics --all` is `capability_unavailable` |
| it leaves out of every list, without a word, the uses behind an inactive `cfg` or feature, in macro bodies and `quote!`, in doctests, in files of no crate, and in code whose types it cannot infer: there `definition` answers nothing. Of a file that two crates share it lists the uses in one crate, and `definition` knows the others | searches the text for places that may use the name, asks `definition` about them, and shows the lines it does not know or has not listed: `unresolved_uses` |
| `incomingCalls` counts a function that is only named. It leaves out a call outside any function (a `const`, a `static`, a type), which `references` has | says so in the skill; `calls` is never `complete` |
| its diagnostics are its own checks, not those of `cargo check` | warns `native_diagnostics_only` |

### TypeScript and Svelte

typescript-language-server 6.1.0 with TypeScript 6.0.3 and typescript-svelte-plugin 0.3.56, the server inside TypeScript
7.1.2, svelte-language-server 0.19.3, Linux.

| Fact | What scia does about it |
|---|---|
| before it was shown a file, the first refuses `workspace/symbol` with "No Project" and the second answers `[]`; later both know only the projects of the files they were shown, for references too, and the first answers `workspace/symbol` for the project of the file it used last alone | [shows them files first](#what-a-server-is-shown-first) |
| typescript-language-server misplaces every range in a `.svelte` file once that is opened with it, although it reads it right by itself, with the plugin | the fork never opens a file with a server it is not routed to; a rename there needs its expected bytes, and each edit must replace a name that is also replaced in a file that was opened |
| without the plugin it knows no use in a component, and does not say so | warns `other_languages` with the files that hold the name |
| a component that the plugin cannot parse is an empty class to the server: it names no use there, and does not say so | for `refs` and `calls` asks for the outline of each component that holds the name. Without the function `$$render`, which the plugin makes of every one that it can parse, `other_languages` names the component |
| it names no use whose type it does not know: `any`, an import it cannot resolve, also one that failed before the module was written, a built `.d.ts` in place of the source | for components the line `checked:` says so, [see below](#components-that-the-typescript-server-reads); in scripts `refs` and `rename` [name the lines](#uses-through-a-value-without-a-type) |
| it learns of a change on disk by watching, some time after it | has it read a file again (`reload`) that holds the name, is not shown and has changed in the last minute |
| the plugin works only in a project that has `svelte` in its `node_modules` | `doctor` names such projects (`svelte_not_installed`), and tells when no configuration names the plugin (`svelte_plugin_missing`) |
| `incomingCalls` covers only the project of the function; `references` covers all that are loaded | compares the two, and warns `callers_missing` with the files that only the references name |
| after a file was opened with other text, a range that ends the file ends one column behind its last line | takes the end of the line, which is what LSP says, but only where a range is shown and not where text is changed |
| `workspace/symbol` gives the whole definition as the range, not the name | finds the definition by either |
| the range of `export const a = 1;` is `a = 1` | nothing: `read` shows it, `replace` replaces just that, and `insert` refuses with `shared_line` |
| it publishes diagnostics some time later and without the version of the file | asks tsserver itself for them (`semanticDiagnosticsSync` and the two others), and they are `fresh`. When it does not tell, the published ones are given with `freshness` `unknown`. In a project that is too large for it to check types, only the mistakes in the syntax are known, and they are `unknown` too |
| typescript-language-server looks for mistakes in all open files again after each that it opens, and a question waits until the file at hand is done | ends that search (`geterr` without files) before many questions, and after one that took longer than 200 ms |
| the Svelte plugin keeps a second program for the routes of SvelteKit, `+page.ts`, and builds it anew for the first `hover` in each: a second in a project of 250 components | shows a script by a question for its symbols, which needs no types, and asks for no type where the place and the colon behind it tell that it is the key of an object |
| extractions and other refactorings come as a command of its own | `act` refuses them with `action_refused`; its quick fixes work. TypeScript 7 offers no refactorings |
| the Svelte server waits a second before it answers `documentSymbol` | uses `hover` to show it a file, and asks for the symbols of up to ten components at once (`symbols_of`), so a list of 20 files takes two seconds. All symbols of one `a\|b` share the answers: a file is asked about again only when it has changed. Only of components: another server works while it is asked, and the time for one question would be for all of the files. A component without symbols is not asked about again, as a Rust file is while the server loads. `hover`, `definition`, `declaration` and `type-definition` of a position in a component do not ask for its symbols first, as they do in a script: they need only its text. For `path` and `kind` of what they find they ask for those of its file |
| it learns of a changed script only by watching the files, some 100 ms later | `apply --diagnostics` waits a second, once, before it asks about a component that uses what changed |
| the range of an interface in the script of an instance ends before its last bracket | adds that bracket: a `replace` left it behind, and the component was broken |
| it gives the whole definition as the place of its name | looks for the name in its head. When that holds the word twice or not at all, `refs`, `calls` and `rename` refuse with `name_position_unknown`: a question about another word would get an answer that looks right |
| it looks for uses only in the project of the component, whatever else it was shown | warns `other_projects` with the files of the others that hold the name; for a component as a whole only those that import it, for its name is often one of JavaScript's, as `Map` |
| for typed `$props()` it lists a `$$ComponentProps` that lies outside of the file, and for an `{@attach}` an `<unknown>` | leaves out a symbol whose name starts with `$$` or is `<unknown>` and whose range is invalid; any other such range makes the file unreadable |
| no server lists a component as a symbol, but a question about the first character of its file is one about the component, re-exports included | to `refs`, `inspect` and what else only reads, `Name` is also the component `Name.svelte`, of the kind `file`, for which `--kind component` stands too. When a symbol has the name too, or two files, it is ambiguous |
| of a component that is imported as the program runs, `import("./A.svelte")`, it names no use | `refs` reads the imports in the text, and lists under `unresolved_uses` each such line, and the other imports in files without a listed use |

## What a server is shown first

rust-analyzer loads the workspace by itself. Any other server knows only the projects it was shown a file of, so scia
first looks with `git grep`, which leaves out what git ignores, for the files that hold the name as text.

**Definitions** (a name without a file): scripts and components that look as if they define it are read, up to 80, and
their symbols are the answer. The key of an object literal and a name in an export list are no definitions. When none
looks so, or the files are of another language, the server is asked by `workspace/symbol` after one file of each project
was shown, up to 20.

**Uses** (`refs`, `calls`, `implementations`, `rename`): files that hold the name are shown, one of each project
(`tsconfig.json`, `jsconfig.json`) before the second of any. That loads the projects, and also finds uses in files that no
project includes, such as tests.

typescript-language-server passes on the questions of tsserver's own protocol, among them that for the files of a
project (`projectInfo`). For `refs` and `calls` a file need not be shown when its own project is loaded, includes it,
includes the definition too, and holds no copy of that: a use of a built `.d.ts` is none of its source to the server,
which does not say so. What is left is shown as follows, and so is everything to a server that passes on no such
question, as that of TypeScript 7:

| Case | Behaviour |
|---|---|
| more than 20 files use the name | 20 are shown first. Those that the answer leaves out are shown next, up to 80, and the question is asked again |
| some were still not shown, or more than 80 files may define the name | `partial` (`projects_not_searched`), and a rename is refused |
| a script or component whose extension no server is configured for | `other_languages` when it holds the name; for `find` when its text may define it, and `symbol_not_found` names it too. Not with Rust alone configured: then no text is searched |
| a constructor is asked about | the files that hold the name of its class are shown too |
| a project uses the name only in files of another server | one of the project's own files is shown, which loads it |
| the file has a default export | the files that hold the name of its module are shown too, since an importer chooses the name |
| a name exported again under another one (`export { a as b }`) | not followed: a project that knows only the new name may be missing |
| submodules | searched, when `.gitmodules` is in the workspace's own directory; what is new and not yet added there is not |
| the text search fails or takes longer than `--timeout` (`text_search_failed`) | a search by name asks the default server alone, and a single match is refused as ambiguous when several servers are configured; uses are `partial`; a rename is refused |

Of `Class/member` only those scripts and components are read that name the class too.

When a name is given without a file, and several servers are configured, each one whose files hold the name is asked, and
answers for its own files only. One that fails costs the answer its part (`server_not_searched`), and a single match is
then no proof that there is no other: it is refused as ambiguous until `--file` says which is meant. Only when none
answers is the failure the answer.

### Components that the TypeScript server reads

Most components that hold a common name use another thing of that name, and an agent that is sent to all of them checks a right
answer again. That the server reads a component does not mean that it knows the type of everything there, though.

| Question | A Svelte component that is read in this sense, can be parsed and has only `lang="ts"` scripts | Any other component |
|---|---|---|
| `refs`, `calls` | `checked:` (`searched.components`): the server has read it and knows no use there. After that, which uses are in no list: through `any` or a failed import (in scripts `refs` warns of these), of a built copy, of an export under another name, in a string, as an event, of another type of the same shape | `other_languages`: look there |
| `rename`, `implementations` | as any other: a rename is written, and what is left out in silence breaks the program | the same; the rename is `-unchecked` |

`refs` says that the server has read every file in which git finds the name (`searched.whole`) only when all of this holds:

| Condition | Else |
|---|---|
| each file was shown to the server, or its project includes it; not after a second round of showing, whose projects are not looked at | nothing is known of a project that was not asked about |
| every component that holds the name is read in the sense above | the server lists only some of the uses there |
| no project that was loaded has a built copy of the definition, or is too large for types (`languageServiceDisabled`) | a use of the copy is none of the definition |
| the symbol was asked about by its name | at a position there may be a use, or an alias of another name |
| the symbol is defined in a script | svelteserver looks only in the project of the component |

It then also names the files of projects that lack the definition (`searched.outside`): a test outside of `include` may call it through
an interface or a base class, and a plain script as a global, and the server lists neither.

Without this line agents searched the text after a full answer, because they did not know whether it covers markup and tests. It is no warning because agents took one for a gap in the list, and gave it as the reason to search the text again.

Rejected: to name in those components only the lines that may be uses, by the form of the text and by taking away the uses of all
other definitions of the name. Each rule for that was found to leave out real uses in silence: in code without types, of a built
copy of the definition, of an import that did not resolve.

### Uses through a value without a type

`anyJob.status()` may call the `status` that is asked about. The server does not list it and does not say so. Asked about that
place it knows no definition, and its hover is `any`; in a comment or a string there is no hover at all. So the server tells code
from prose, and scia needs no parser: it only looks for places where a member may stand (after a dot, in an
import, or in `{ name }` that takes something out of a value) and asks about each that is not listed.

| Question | Lines like these in scripts |
|---|---|
| `refs`, its first page | `unresolved_uses` |
| `rename` | `still_mentioned`, and the preview is `-unchecked` |
| `calls`, `implementations` | not named |

In a component that has a listed use, and that `refs` cannot call checked, both name by the text alone the lines where another
member of that name stands. A listed use says nothing of the others there. One without a listed use is named as a whole
(`other_languages`).

| Limit | Reason |
|---|---|
| in components the server is not asked | the positions there [are misplaced](#typescript-and-svelte) |
| not for `a["name"]` and other names in strings, an attribute of a JSX element without a type, `({ name } = value)` into a variable that exists, or a member that overrides one of an unresolved base class | the server gives nothing there, or names something else |
| 100 files, 1,000 places, and 200 of them without a definition | the backend keeps 128 files open, and answers for the last ones one by one. The rest is told as a number (`uses_not_searched`), and refuses no rename: only a very common name reaches it, and all its uses that have a type are listed |

A line may well be a use of something else, and is when the symbol is a parameter or a variable of a function. It is shown
nevertheless: what is left out in silence breaks the program.

## The state before a question

An index finished between a question and its answer leaves `Evidence.progress` empty, although the answer was computed
without that index. So scia also needs to know that the server was idle before it asked. A command whose answer depends on
the index reads `sessions()` for it before its first call: one more round trip, which `meta.timings.backendCalls` counts.

Progress alone does not tell that a server is idle: rust-analyzer pauses for up to 130 ms between the stages of loading a
workspace, and what it answers then lacks everything, without a sign of it. It says itself when it is done
(`Evidence.server_status`, `quiescent`), and that is what counts. A server that never says so has to stay idle for half
a second when it was not idle at that first look.

## A project the server could not load

A server whose `cargo` does not run, for example because mise does not trust the directory of a new worktree, starts,
ends its work, and answers every question with an empty list and success. Its `health` tells it:

| `health` | scia |
|---|---|
| `error` | `project_not_loaded`: refuses where the answer would be that a symbol does not exist, and every rename; an empty list of references is `partial` with the warning; `doctor` is not `ready` |
| `warning` | `project_partly_loaded`: a warning with the server's words. It is no refusal, because it may be as harmless as a `cargo check` that does not start, or cost the uses inside macros |

A server that sends no status can still fail in silence.

## Positions in files the server read by itself

An answer may point into a file the backend never opened. Scia reads that file after the answer, but there is no digest
to compare with, so an edit in between is noticed only when the range no longer exists. Of an opened file every change
is noticed, and marked `stale`.

A file that was never opened and changes, or is new, reaches the server only by its own watch on the directories: lspctl
sends no file notifications (its decision 0003). On a tmpfs such as `/tmp` rust-analyzer does not watch `src/`, and its
answers then miss the change without a sign of it. Scia cannot notice that either; `outline FILE` opens the file, which
keeps it fresh from then on.

## A workspace that was moved

An Owner belongs to a directory, not only to its path: a project put where another one was before gets an Owner of its
own. The Owner of the directory that was moved away stays until its idle time is over, and until then `sessions()` of
the new project lists both.

## An Owner of another build

`sessions()` lists it like any other, without its build; only a query is refused with `owner_build_incompatible`. A query
could also start an Owner, so `scia doctor` finds this problem with `--start` only.

## Decisions

| Decision | Reason |
|---|---|
| Exit codes differ from lspctl's | an agent decides by them what to do next: 3 is "name the symbol better", so blocked configuration and trust move to 5, and start failures and timeouts to 4. lspctl's own category and code stay in `error.backend` |
| `capability_unavailable` keeps the backend's name | `inspect` gives the code as the reason of an `unsupported` part |
| `refs`, `definition` and the like are never `complete`, and neither is `rename` | a server knows the code it has loaded, not every use there is |
| The backend's `invalid_source_position` is `source_changed`, exit code 5 | scia sends only places it has just read in the file, so one that does not exist is gone because the file changed, and no mistake of the caller's |
| A refusal is cut to `--max-output-bytes` too, in the middle of its longest messages, but for those of `recovery` | it may quote a server's message of any length; the words that settle an interrupted apply must reach the caller whole |
| The library keeps the backend's own `ParsedInvocation` below its typed methods | it is a list of named values, not a command line that is parsed again, and configuration, trust, queries and mutations all take it. Types of its own would change them all, or add a second way in, and the fork would drift further from upstream for no caller's gain |
| scia converts positions and hashes text itself, a few lines each | the backend's own are private, and look for the line from the start of the text for every position, where scia keeps an index of the lines; the digests are compared in every edit, so a difference refuses and never writes |
| A backend `retry` of `unsafe` becomes `never` | scia's callers get three values, and an unsafe retry is not one to make unattended |
| Backend `data` over 4 KiB loses the copies of the edit and the record, then the ends of its lists, then everything; `omittedBytes` counts what is gone | some failures carry the server's whole answer, but the files a refusal names must reach the caller |
| `refs`, `calls` and `outline` give 100 items, and up to 150 when that is all; the first line of a cut answer says so and how to go on | a model makes little use of a longer list, and pays for it again in every later step. In the ablations of SWE-agent (arXiv 2405.15793) a window of 100 lines did better than 30 or the whole file, and paging through search results without an overview did worse than no search: so the first page also tells which files the rest is in. A rest of up to 50 comes along, because one more step costs an agent more than those lines |
| `--all` gives a list or a definition whole, and no answer advises it | a model that can use hundreds of lines pays more for the steps between pages than for the lines. The one that cannot is the one that takes advice, so only the instructions name it, with its price |
| No page is kept: each asks the server again, and `100/315-3fa9c1` names the list the page before was of: how many items it knew, and a digest of them | scia has no state of its own. A page is refused when the list no longer begins with those items, because one that moved up would be on neither page. The length alone did not show one use gone and another new, and is not known for `calls` and `find`. The digest takes what tells items apart (file and line; for `outline` the path; for `read` the text), so an edit within a line does not end the paging, and one that moves lines does. A plain number is taken unchecked |
| An answer that names a preview or a receipt is never refused for its size | the refusal would hide a write that has happened |
| `--timeout` does not bound `apply`: scia gives the backend no deadline for it and waits for the answer without a limit | an end in the middle of the writing leaves some files written and others not. A caller that must stop kills the process, which the journal is made for |
| `apply --diagnostics` compares the first 20 of the files the apply changed and, for scripts and components, the first 20 that use what it changed there. It is off by default, and the preview of such an edit names it | a changed parameter breaks its callers, and no other command says so at once in TypeScript. In Rust it stays with the changed files: `cargo check` answers that better than rust-analyzer. Files that depend on a changed type by way of a third are not looked for, because that has no bound. Each file costs two questions before the write and two after it |
| A function that declares what it returns has no users to ask when only its body changes; without such a declaration it has | its type is then that of its body. With a member goes the type that holds it, and with any of them what the same file builds on it. A rename asks nobody: it writes every file with a use |
| What no name leads to, such as a changed `export default { … }` or the second name of one `const`, makes the answer `partial` with `users_not_all_known` | "no new diagnostics" would be read as "nobody is broken" |
| tsserver places a missing last bracket behind the end of a line | takes the end of the line: a place outside of the file would make the whole answer `stale` |
| Whatever goes wrong with these diagnostics is told in their own part, and never as a failure of the apply | the write has happened, and a refusal would hide it. The questions before the write can only cost the apply when they bring the server down: the preview is then stale, and nothing is written |
| A diagnostic is known again by its severity, code, source and message, and by the text of its line | an edit moves all lines behind it, so its place says nothing. One on an edited line is both new and gone, because the same words may be about another mistake there |
| `--timeout` ends these diagnostics between two questions, and a question that is open takes as long as the backend's `request_timeout` | the backend takes no limit for one question. A server that hangs thus delays the answer to a finished apply, or the write itself, by that long at most twice |
| `act` takes the title of an action, and asks the server for the list again | the server keeps no list between two commands, and a number in it could mean another action by then. Two of one title are refused |
| The text search decides which servers are asked, not only the default one | "no symbol" from the Rust server alone would be wrong in a repository that also has TypeScript, and starting every server for every name would cost seconds and gigabytes |
| `other_languages` names no Rust files, and no scripts when the component that is asked about exports nothing | nothing there can use the name. For all others it only says that the name stands there: a false alarm costs one `rg`, a missed use breaks a build |
| When the name stands as a word in a file the server does not look into, `rename` gives its preview with these lines (`still_mentioned`), and `apply` refuses it without `--mentions-checked` | a warning beside a ready preview is easy to pass over, and an incomplete rename shows only in a later build, or never. So the question comes before the write, not before the preview, which writes nothing: refusing the preview cost every caller a second `rename` (34 of 35 runs of Haiku). The ID of such a preview ends with `-unchecked`: scia keeps no record of its own, and `apply` in a new process has to know. A caller that cuts the ending off gets no question. A list of lines spares the caller a search of its own; what is a use there, it has to change itself |
| A search by name reads the symbols of the files that look as if they define it, instead of asking `workspace/symbol` | typescript-language-server answers that for one project only, that of the file it used last, and it uses files by itself. The cost: a definition is missed where only a part of a pattern is renamed, `const { part: name }`, if other files look like definitions |
| `act` refuses an action that changes any other file | the digests that guard a preview must be those the server has seen, and it names them for the files it was shown only. Showing it the others and asking again would lift this; most fixes, extractions and inlinings need one file |
| A command that comes with an action is not run, with `command_not_run` when the edit stands on its own | a command can do anything, and nothing of it could be shown before |
| `delete` has no way to force it, and refuses what is `pub`, belongs to a trait or a type, holds an impl block, or has an attribute that is not known to be harmless | an empty list of references does not prove that nothing uses it. An ordinary edit remains for a caller that knows better |
| `delete` searches the `.rs` files of the workspace for the name too, through links as well, but not in hidden directories and cargo's `target`, and refuses on any other line that has it until the caller says `--mentions-checked` | rust-analyzer answers for one crate when two share a file, and sees no macro bodies, inactive `cfg` or names in strings. A warning beside a ready preview is easy to pass over. The cost is one more call for a common name |
| In scripts and components `delete` shows as `still_mentioned` what the server cannot judge: places behind a value of type `any`, strings, comments and other files with the name, and the lines that take all that the file exports. For a method that is every line with its name | the server does not say that it knows no type there, and does not connect a class with an object type of the same shape that it is given for. Of a function or a type every other place in the code has a definition that the server names, so a namesake costs nothing there |
| A use in a script that the server leads to a `.d.ts` in the workspace which git ignores is shown like one that the server does not know | it is most often what the compiler has written of the symbol, and the server takes it for another one; a namesake in such a file is shown too, because only a reader can tell. A declaration that git keeps may be another symbol, and is taken for one |
| `delete` of the last export of a file shows every import of that file | without it the file is no module, and `export * from` it is an error that names nothing of what was deleted |
| In scripts and components `delete` refuses a default export, what a component exports, what has a decorator or whose class has one, a member of a class that extends another, what has several declarations, a value that is computed when the file is loaded, and what a file exports of which no import was found but in a test | nothing in the sources would show the use: a framework loads `+page.ts` by its path, the users of a package its `index.ts`, and a call that is deleted no longer has its effect. Who imports a file is read from the text, and the server is asked what an alias or the name of a package stands for. One that begins with a word and does not end with the name of the file is not found: when nothing else imports the file, what it exports is refused, and else an import of all of it by that alias is missed. A call that loads files by a pattern (`import.meta.glob`) is shown |
| `delete` asks for the references with the declaration, and refuses when that is not among them | for code behind an inactive `cfg`, or in a file no module names, the server's list is as empty as for unused code |
| `delete` does not look for the uses again at the apply | a preview holds only the files it changes, so nothing in it could notice a use written into another file since. The build does, and `apply --diagnostics` in scripts |
| `refs`, `inspect` and `calls` show such lines beside the list, not in it | nobody knows whether such a line is a use: in the list it could be false, and left out it makes "0 references" false. Eight planted uses of six methods were missed in silence before |
| The server is asked about each place of the name that is not listed. First come those in macros, examples and files with a `cfg`, one in each file, and all in files it has not loaded, then the others. Each of these rounds gets at most half of the time that is left. Places without an answer by then are counted in the answer; those in plain code stop no `rename` | the server answers some 2000 places a second once it has inferred the types, so the limit cuts only the first question about a common name in a large workspace, or a very short `--timeout`. Asking one question for each file misses uses in code that does not compile, as in the middle of an edit |
| These places are asked about 64 at once (`definitions` of lspctl) | lspctl reads and hashes every open file, up to 128, before and after each query, which made one of these questions take 8 ms and a common name 12 seconds. The check stays, once for each 64 |
| The text only sorts out what cannot be a use: for a method, a word without a dot or a path before it, and one behind the name of another type; in a macro any word may become one | it need not know what is switched off or what a macro makes, because the server is asked. Not found: names in strings, names that a macro puts together, code a build script writes, files that are not `.rs`, and a name that another platform gives another meaning (`#[cfg(windows)] use win as sys`). So the skill asks for `rg -w` before a deletion or a changed name |
| `rename` lists lines the server does not know under `still_mentioned` too, and refuses (`incomplete_references`) when there are none but not all could be asked about | as for files it does not look into. What was not searched cannot be shown, so there the caller has to look before there is a preview |
| `rename` asks for the references first, then `prepareRename` | only the former waits for the index, without which the server refuses every rename |
| A `find` in several workspaces asks two at a time within one time limit, one more whenever the last to start has had its even part of the time, and takes the items of each in turn up to `--limit` | a server that starts takes gigabytes and every core, but two that hang must not cost the others their answers. By rank alone, a project with many matches would push the others out of the answer |
| When some of them fail, the answer is a success with `failed` entries; when all do, a refusal, with the code they share or `workspaces_failed` | what was found is worth having, and the caller must see that the rest was not searched. An entry leaves out the backend's own words, which `scia doctor --workspace PATH` gives |
| `find` in several workspaces takes no `--file` and no `--scope` | a relative path would mean another place in each |
| `refs 'a\|b'` and `inspect 'a\|b'` ask about each symbol in a session of its own, two at a time, and share out the output as `find` does between workspaces | each answer is the one the symbol gets alone, with its own warnings and pages, and a name that fits several symbols costs the others nothing. A quarter of the text searches of agents for names alone hold several, and answering them one by one was a reason to stay with `grep`. Of their searches for definitions 43% name several and 68% want the lines below, so `inspect` takes several and `read`, which is for one, points to it. The price: files that two symbols share are read twice |
| `find 'a\|b'` is refused | no name of a definition holds a `\|`, so the empty list it gave looked like an answer. Nobody was seen to ask it, and an answer for each would be a third shape of the result. The price: a part of a test's title with a bar needs the quote before it, `("a\|b` |
| What does not fit is given up in this order: lines that may be no uses beyond 20, uses, diagnostics, the rest of these lines, sources, candidates | an answer with a part missing, which says so, costs one more call, and a refusal costs all of it: agents that asked with `--all` got nothing, although every use had fitted. A use has a next page. Those lines have none, but `--in PATH` lists them |
| When more than 20 files define the name, those that do not name the type of `Type/method` are left out by their text | a server lists by the name alone, and every other type has a `new`. The text only leaves out what cannot be it |
| A Rust path may begin with modules: a file is the module that its place in the crate says. It is no proof: a question takes the symbol of that file and names the others that have the name (`namesakes_left_out`), an edit refuses while there are others, and both refuse when the server lists the name for the module itself | agents write names as the code does, and the server names no module. A `pub use`, a `#[path]` or a path in the manifest may give the path another meaning. To find these in the text was tried and always missed some, and then a rename would change the wrong symbol |
| `module::Type::method` in an impl of a trait, or of a type with arguments, is refused while other impls have the method | an impl may stand in any file, and more than one can be meant |
| `width(` is never a field | a getter named as its field is common in Rust, and who writes the parenthesis means the call |
| A symbol that the server lists by name but not in its file is asked about by its place, in `refs` and `definition`, when that name stands there | a macro writes it, as the flags of `bitflags!`. A name that the macro makes up has only the place of its call, and an answer would be about the macro. Nothing shows where its definition ends, so what needs the text refuses and tells the place |
| `scia hint` is told of each shell command of an agent in Claude Code and OpenCode, and speaks only after a search that has found, in code, a name with one definition in the project. A method that several types have is named with its type when the search tells which: `registers.(push\|first)(`, or only one type has all of them. It reads the text of the command and asks git for the definition, never a language server | a wrong hint teaches the agent to skip the next, so it says nothing when in doubt: of a field, of a variant without its enum, of a method when the type is not clear, and when git needs more than a second for all searches of the command. A server that nobody asked for would cost gigabytes |
| It speaks three times for each agent, not after the agent has asked scia, and does not forbid the search | an agent that has not followed three has its reason, and a search for a name in comments and docs is right. To one that uses scia it says nothing new |
| The hook is a plugin of its own, in the directory of Claude Code's skills and in that of OpenCode's plugins | a client loads it from there by itself, so `setup` need not write it into the settings of its user, who turns it off in the client. That for OpenCode only passes on what the hook of Claude Code gets: what to say is decided in one place |
| `calls` follows a function only while its file still has the bytes the server's item came from; else it refuses with `source_changed`. Of a file nobody had opened before the answer it can only check that the function's name still stands at its place | the item goes back to the server as it came, and its place could hold another function by then |
| `calls` lists each call between two functions, but asks about each function once, at most 100 of them, and none outside the workspace | cycles end, and the cost has a bound that does not depend on the graph. A cut answer names its limit |
| A function whose name does not stand at its place is listed and not followed, with `calls_not_followed`; asked about directly it is `function_out_of_reach` | a macro names it, and the server could take its place for the macro. An empty list would say that nothing calls it |
| `--timeout` is 110 seconds by default | the first answer in a cold project of 590,000 lines takes about 40, and an agent that is refused its first question goes back to text search. Not two minutes: Claude Code then moves a call to the background, and scia ends a command only two seconds after its limit. The price: a server that hangs holds up an agent for that long |
| `refs`, `calls` and `inspect` ask for uses and callers again when the backend has ended the question for its `request_timeout`, as long as more of `--timeout` is left than the last try took. Else it is a `timeout` with `retry: safe` | the first question about a common name in 590,000 lines takes rust-analyzer more than the 30 seconds of one question, and it keeps what it has worked out. A try that outlives `--timeout` would lose the whole answer. The price: with a server that keeps nothing the time is spent in vain |
| When the time runs out between two questions of `calls`, or the backend ends one for its `request_timeout` and there is no time for another try, the answer is what was found, with `time_limit`. A question still open two seconds after `--timeout` refuses the whole command, as everywhere | what was found is worth having |
| clap without default features | no colours and no suggestions: the reader is a program. `std` and `derive` build the parser, `help` and `usage` the help text, `error-context` names the argument that is wrong |
| `assets/schema.json` is written by hand | the answers are built as JSON, so a derived schema would need types that exist for nothing else. The tests check every answer they get against it |
| `scia backend` passes on five command groups only | the rest would go around scia's checks |
