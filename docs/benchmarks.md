# Benchmark report

The latest result of every benchmark, and a journal of the runs. How it was measured, the older figures and what they led to
are in [performance.md](performance.md).

The figures below are of scia 1.1.1 on 2026-12-26: three full runs one after another, a range is the lowest and the highest of
the three. The machine is a Threadripper 9960X (48 threads, 251 GiB) with rust-analyzer 1.102.0-nightly (2026-12-04). **It was
not idle**, with a load average of 17 to 45, so the times are upper bounds. Memory does not depend on the load.

## Memory

Eight agents work in one workspace at the same time, each through a `scia mcp` of its own, and each has asked for the uses and
the definition of a symbol.

| Resident memory | 92 lines of Rust | 24,000 lines: scia | 587,000 lines: rust-analyzer |
|---|---|---|---|
| `scia mcp`, for each agent | 6.9 to 7.3 MiB | 6.7 to 7.2 MiB | 6.9 to 7.3 MiB |
| the Owner, scia's background process, one for the workspace | 10 to 11 MiB | 14 to 17 MiB | 50 to 54 MiB |
| **all of scia, with eight agents** | **67 to 68 MiB** | **70 to 74 MiB** | **106 to 111 MiB** |
| rust-analyzer, one for the workspace | 668 to 724 MiB | 1.6 GiB | 2.5 GiB |
| its macro servers | 53 MiB | 85 MiB | 0.2 GiB |
| rust-analyzer **without scia**, loaded and asked nothing | 588 to 623 MiB | 1.5 GiB | 2.2 to 2.3 GiB |

- **The memory is rust-analyzer's.** scia is 4% of the whole on the large workspace with eight agents, and 2% with one.
- **rust-analyzer takes 80 to 95% of its share before the first question**, with any client: it keeps the analysis of the project and
  of all its dependencies. The questions of the agents
  add up to 0.3 GiB.
- **More agents cost 7 MiB each**, because they share the server. More worktrees cost a rust-analyzer each.
- Without a question for 10 minutes the Owner stops the server and itself. Only `scia mcp` stays, as long as the agent does.
- An editor that has the same project open runs a rust-analyzer of its own.

A single command, while it runs:

| Peak memory of `scia` | Budget | Measured |
|---|---|---|
| `find`, `read`, `refs`, up to 28,000 lines | 24 MiB | 9.7 to 12.2 MiB |
| `find`, `refs` in 587,000 lines | 24 MiB | 20.4 to 20.8 MiB |
| `inspect` with 20 uses | 64 MiB | 10.2 to 11.9 MiB |
| `inspect` with 1000 uses | 64 MiB | 19.2 to 19.8 MiB |

## Speed

| Warm command | p50, ms | p95, ms |
|---|---|---|
| `find` in the small crate | 10.0 to 11.0 | 11.0 to 12.0 |
| `calls`, 1 level and 3 levels | 13.1 to 14.1, 27.4 to 28.5 | 14.6 to 16.0, 29.4 to 30.8 |
| `find` in 28,000 lines | 12.2 to 13.2 | 14.5 to 20.7 |
| `read` | 11.9 to 12.8 | 13.4 to 14.2 |
| `refs`, 345 uses | 28.9 to 29.7 | 31.4 to 33.5 |
| `inspect` with source, 20 uses and diagnostics | 34.6 to 35.5 | 37.0 to 38.6 |

| From nothing running to the whole answer | Seconds |
|---|---|
| the small crate | 1.7 to 1.9 |
| 28,000 lines, nothing built yet | 5.4 to 5.5 |
| the same, its build scripts already built | 3.4 |

| Clients at once, `find` | p95, ms | Longer than one client, p95 | Processor time of a command: Owner, rust-analyzer | Failures |
|---|---|---|---|---|
| 1 | 11.0 to 12.0 | | 1.5 to 1.9 ms, 0.7 to 0.8 ms | 0 |
| 4 | 13.7 to 14.4 | 1.9 to 2.8 ms | 1.7 to 1.9 ms, 0.7 to 0.8 ms | 0 |
| 8 | 17.3 to 18.1 | 5.7 to 6.3 ms | 1.8 to 1.9 ms, 0.8 ms | 0 |
| 4, each in a worktree of its own, cold start included | 13.3 to 13.9 | | | 0 |

One `find` in four workspaces takes 28 to 30 ms (p95), and four commands one after another 43 to 46 ms.

## Budgets of speed

| Budget, p95 | Measured | |
|---|---|---|
| one equal call, scia against lspctl: at most 10 ms more | 0.2 to 0.5 ms less | met |
| an answer from 1000 symbols: at most 5 ms | JSON 2.5 to 2.7 ms, compact 1.2 to 3.0 ms | met |
| an answer from 1000 uses, places only: at most 5 ms | 2.9 to 3.8 ms of processor time | met |
| the same with the source and the function around each: at most 5 ms, up to 6 ms accepted by the owner | 4.8 to 5.5 ms | accepted |
| a symbol among 10,000: at most 1 ms | 0.1 ms | met |
| restarts of the language server in a warm run: none | none | met |

**`refs` costs more than in 0.0.1**: in the small crate 9 to 10 ms more than the bare question to the server, where it was 3. It
now looks for the lines that hold the name and are in no list of uses, and asks the server about them. That is the price of
the warning about uses the server does not know.

## Agents

Input tokens of Claude Code (Opus 5.5) in 587,000 lines, medians of three to five runs, with the text of `scia skill install`
in the project's CLAUDE.md, against the same agent without scia. Measured on 2026-12-25.

| Task | Without scia | With scia | |
|---|---|---|---|
| list all 147 uses of a method | 1,251,000, right in 3 of 5 | 86,000, right in 5 of 5 | −93% |
| who calls a method, its file named | 152,000 | 58,000 | −62% |
| the same, no file named | 129,000, right in 2 of 3 | 78,000, right in 3 of 3 | −40% |
| rename a method with 28 uses | 194,000 | 103,000 | −47% |
| rename a method of a trait, its file named | 227,000 | 86,000 | −62% |
| the same, no file named | 147,000 | 109,000 | −26% |
| which of eight methods are unused | 166,000 | 103,000 | −38% |
| one more parameter for a function | 176,000 | 154,000 | −13% |
| change a text, no work for scia | 94,000 | 97,000 | +3% |

The list and the rename of 28 uses are tasks that scia was improved on.

### scia against text search

Haiku 5.5 with `scia mcp`, and the same agent without scia, which has `rg`, its own search and the compiler. Measured on
2026-12-26 on the same 587,000 lines; medians of the input tokens. What the tasks ask is in
[agent-comparison.json](agent-comparison.json).

| Task | Without scia: right, tokens | With scia | Tokens |
|---|---|---|---|
| list all 147 uses of a method (`h1`) | 3 of 9, 1,908,000 | 35 of 35, 131,000 | −93% |
| which of eight methods are unused (`h7`) | 8 of 10, 902,000 | 20 of 20, 174,000 | −81% |
| who calls a method, its file named (`h4`) | 13 of 15, 306,000 | 18 of 20, 140,000 | −54% |
| the same, no file named (`h9`) | 12 of 14, 312,000 | 20 of 20, 225,000 | −28% |
| rename a method of a trait, no file named (`h8`) | 14 of 14, 254,000 | 24 of 24, 194,000 | −24% |
| **all of them** | **50 of 62 right** | **117 of 119 right** | **−77%** of the sum |
| change a text, no work for scia (`h6`) | 5 of 5, 57,000 | 10 of 10, 63,000 | +10% |

What goes wrong, and what scia does about it:

| Error | Without scia | With scia | Why |
|---|---|---|---|
| counts a call of another method with the same name | 4 answers, each with `self.krate(f.db)`, which calls a trait's method | none | text shows the name and not whose it is. The server knows, and the answer says so of every place that looks like a use |
| calls a method unused that the task did not ask about | 2 answers, both `TypeOrConstParam::parent` | none | the agent sorts the hits of all methods called `parent` itself, and mixes up their types. scia is asked about each of the eight by name |
| leaves out a use in a list | 4 answers, two of them with the first error too | none | the agent goes through hundreds of hits by hand; scia gives the whole list with its lines |
| names the wrong function around a use | 4 answers | 1 | the agent guesses the function from a few lines. scia names it with `group_by`; in the one answer it did, and the agent wrote another after reading the code itself |
| leaves out the fence that the task asks for | none | 1 | nothing to do with scia |

- **Time:** 15 runs without scia and 14 with it, in one random order, so under the same load: 55 against 38 seconds for `h4`, 60 against 43
  for `h9`, 42 against 32 for `h8`. That is a quarter to a third less. The other runs without scia had a busier machine and do not compare.
- The sum of the medians is mostly that of the first two tasks; a question with few answers saves less.
- scia was improved on these very tasks, so expect less than that of others: [the next table](#tasks-that-scia-was-not-improved-on)
  has some. The runs with it are of three versions of one day.
- Nothing here says that the first line of the instructions, which names these figures to the agent, changes what it does: it came
  together with the new `rename`.
- The rename takes two calls of scia since its preview comes at once, in 9 of 9 runs; before it was three in 34 of 35.

### Tasks that scia was not improved on

Haiku 5.5 again, on 2026-12-26, with `8a28c7c`: six tasks in three projects that scia had never been tried on, chosen before the first run.
The right answers come from the compilers: the definition is marked as deprecated or renamed, and each message is a use.
Twelve runs of each task with scia and twelve without, all in one random order. Medians. The tasks are in
[unseen-tasks.json](benchmarks/unseen-tasks.json).

| Task | Right, without and with | Tokens without | With | | Seconds without | With |
|---|---|---|---|---|---|---|
| helix, Rust, 109,000 lines: list the 41 uses of a method with a common name (`n1`) | 12 and 12 of 12 | 348,000 | 299,000 | −14% | 59 | 57 |
| the same: who reaches a method in at most three calls (`n2`) | 12 and 12 | 162,000 | 121,000 | −26% | 37 | 37 |
| typeorm, TypeScript, 306,000 lines: list the 31 uses of a method that two classes have (`n3`) | 12 and 12 | 126,000 | 112,000 | −11% | 37 | 24 |
| the same: rename one of two such methods (`n4`) | 12 and 12 | 141,000 | 133,000 | −6% | 40 | 32 |
| chat-ui, Svelte, 191,000 lines: list the 23 uses of a getter (`n5`) | 12 and 12 | 121,000 | 162,000 | +34% | 21 | 32 |
| the same: rename a method that three classes have (`n6`) | 12 and 12 | 160,000 | 180,000 | +13% | 34 | 39 |
| **all of them** | **72 and 72 of 72** | | | **−5%** of the sum | | **−3%** of the sum |

- **In code of this size scia makes this agent no better.** There are a few dozen hits and not a thousand, and the variables have
  telling names, such as `sidePane.view`, so text search is enough.
- **What it saves here is small.** Over all six tasks the sum of the medians is lower by 5% for input tokens (95% range by bootstrap: 19%
  lower to 5% higher), 3% for time (12% lower to 5% higher), 25% for output tokens (20 to 33%) and 14% for cost (7 to 22%).
  In Rust and TypeScript alone cost is 21% lower (14 to 31%). For one task the input tokens differ beyond chance only in `n2` and,
  at the limit, in `n5`.
- **In Svelte it saves nothing.** In `n5` it took more tokens and more time. The list was right and whole, but came with warnings that
  the name also stands in 25 components and 123 other files, and agents went on to search them. How much of the difference that
  makes is not measured: the 3 of 12 agents that did not use scia also read more than those that had none. For fifteen
  other symbols of the same project scia's list was that of the compiler too, and 14 of the 15 had the first of these warnings.
- In `n6` 8 of 12 agents did not use scia at all, although its instructions ask for it. They read 180,000 tokens, and the four that
  did 162,000.
- In `n1` 38 lines are of a feature that is off, so the server does not know them. The agent checked these, and the whole list with them.
- The size of the code is not the only difference between the two tables, and within this one the larger projects gain no more: the
  names and the languages differ too.

#### The two Svelte tasks again

After `8a28c7c` `refs` and `calls` no longer send the agent to components that the TypeScript server has read. Ten runs of each task and
version, in one random order. All 60 were right. Medians.

| Task | | Without scia | `8a28c7c` | After |
|---|---|---|---|---|
| list the 23 uses of a getter (`n5`) | input tokens | 150,000 | 154,000 | 152,000 |
| | output tokens | 5,300 | 3,900 | 3,700 |
| | seconds | 23 | 26 | 28 |
| | searched the text after scia's answer | | 8 of 10 | 10 of 10 |
| rename a method that three classes have (`n6`) | input tokens | 176,000 | 240,000 | 183,000 |
| | output tokens | 4,700 | 5,500 | 3,000 |
| | seconds | 30 | 36 | 34 |
| | used scia | | 3 of 10 | 9 of 10 |

- **The agent gains nothing from it in `n5`.** The warnings that sent it to 25 components and 123 files are gone, but it searches the
  text as before. It says why: the line that is left tells which uses the server cannot know, and it takes that for a gap in the list.
- That scia costs a third more tokens in `n5`, as in the table above, did not repeat: the difference is 1% here (28% lower to 33%
  higher). It is slower than text search there, by 22% (3 to 44%).
- In `n6` the new version took 45% fewer output tokens than the old one (7 to 59%), because more agents used `rename`. Why
  more did is not known: they choose before the first answer, and what they read until then differs in one sentence.
- **The command itself is faster**: 1.2 seconds instead of 15 for the getter of `n5` with a running server, and an answer in 0.9
  seconds where it refused after 28 (`SidePaneStore/close`). The lists for the fifteen other symbols are still those of the compiler, and
  2 of them are sent to a component, not 14.

On 2026-12-27 that line became one that begins with `checked:` and says that the server knows no use in those components. Later that day
it also said, where that is so, that every script and component in which git finds the name was read. How `n5` changed over the four
versions, for the agents that used scia; all answers were right:

| What `refs` says beside the full list | Runs | Text searches after it, mean | None after it | Input tokens, median |
|---|---|---|---|---|
| two warnings: 25 components and 123 files were not looked into | 18 | 3.1 | 1 | 160,000 |
| one warning: which uses the server cannot know in the components | 18 | 2.6 | 1 | 155,000 |
| `checked:` it has read the components and knows no use there | 18 | 1.4 | 3 | 124,000 |
| `checked:` it has read every file with the name, but look into this one | 8 | 1.1 | 1 | 122,000 |

- **The agent believes an answer that says what it covers, and still looks once.** One wrote: "The note says it also checked the Svelte
  markup, but I'll confirm with a text search, since that is cheap." In code of this size it is.
- The rows are of several sets of runs. Next to each other in one random order were the second and third row (2.5 and 1.4 searches) and the
  third and fourth (1.5 and 1.1). In neither pair do the medians of tokens and time differ beyond chance.

In TypeScript the same line does more. `n3`, the 31 uses of a method that two classes have, in typeorm; eight runs of each in one random
order, all right, medians:

| `n3` | Without scia | `8a28c7c` | `6cbd419`, which says that all was read |
|---|---|---|---|
| input tokens | 198,000 | 104,000 | 81,000 |
| output tokens | 11,200 | 4,600 | 3,400 |
| seconds | 44 | 23 | 19 |
| cost, cents | 1.4 | 0.7 | 0.6 |
| text searches after the answer, mean | | 2.3 | 0.9 |
| no search after it | | 0 of 8 | 4 of 8 |

- Against text search `6cbd419` takes 59% fewer input tokens (24 to 74%), 58% less time (39 to 66%) and costs 58% less (41 to 73%).
- Against `8a28c7c` it takes 19% less time (4 to 36%); the input tokens differ within chance. It also has long lists in pages.

Tried and not kept: to tell besides what each other `.name` is, by the server's definition at each place. With ten runs of each task the
searches after the answer went from 0.9 to 0.5 in `n3` and from 1.1 to 1.4 in `n5`, and tokens and time did not differ beyond chance. A
review found real uses among the places it called no use, where a value has no type and the text looked like a comment, and answers that
took ten times as long.

### Through MCP, version against version

The same tasks with `scia mcp` in the settings that `scia setup` makes, and no other word about scia. "Before" is 1.1.2, "after"
has shorter tools and instructions, which name the parameters as they are. Measured on 2026-12-26 with
`agents.py`, which `just bench-agents` has replaced and git still has at `4aec163`: Haiku 5.5 with 45 and 25 runs, Opus 5.5 with 15 and 15. Medians.

| Task | Haiku before: right, input tokens | Haiku after | Opus before | Opus after |
|---|---|---|---|---|
| list all 147 uses of a method | 8 of 10, 346,000 | 3 of 5, 369,000 | 3 of 3, 64,000 | 3 of 3, 44,000 |
| who calls a method, no file named | 10 of 10, 160,000 | 5 of 5, 199,000 | 3 of 3, 60,000 | 3 of 3, 61,000 |
| which of eight methods are unused | 10 of 10, 202,000 | 5 of 5, 190,000 | 3 of 3, 86,000 | 3 of 3, 107,000 |
| rename a method of a trait, no file named | 10 of 10, 218,000 | 5 of 5, 190,000 | 3 of 3, 119,000 | 3 of 3, 119,000 |
| change a text, no work for scia | 5 of 5, 62,000 | 5 of 5, 62,000 | 3 of 3, 75,000 | 3 of 3, 74,000 |
| all | 43 of 45 | 23 of 25 | 15 of 15 | 15 of 15 |
| calls refused for a parameter that does not exist | 27 | 1 | 0 | 0 |

- **The shorter texts save no tokens that these runs could show.** Claude Code loads the description of a tool only when it needs
  it. What they changed is the refused calls.
- **The runs are too few to call the two equal.** They would have shown a plain loss, not one of a few percent.
- Every wrong list has the same cause: the agent finds a line by text, and takes it for a use that the server missed. All cases are in
  [the list of agents' errors](scia-agent-errors-todo.md).
- Since then a list of uses also says what the other places are that look like one. The same tasks on Haiku, on the same day:

  | Task | Before that | With it |
  |---|---|---|
  | list all 147 uses of a method | 4 of 5, 144,000 | 30 of 30, 129,000 |
  | who calls a method, its file named | 4 of 5, 210,000 | 14 of 15, 171,000 |
  | the same, no file named | 5 of 5, 193,000 | 15 of 15, 220,000 |
  | which of eight methods are unused | 5 of 5, 199,000 | 15 of 15, 182,000 |
  | rename a method of a trait, no file named | 5 of 5, 222,000 | 15 of 15, 216,000 |
  | change a text, no work for scia | 5 of 5, 62,000 | 5 of 5, 62,000 |

  The one wrong answer of 95 has the right functions, without the fence that the task asks for. The gain is in right answers;
  the runs show none in tokens.
- Opus ran with the texts just before a review corrected three sentences; Haiku "after" is the final text.
- These figures do not compare with the table above: the client ran here without the user's settings and with fewer tools.

### Long lists in pages

A list of uses came whole, up to the size limit; now it comes in pages of 100, and the first page tells which files the rest is in.
Haiku 5.5 through MCP on 2026-12-26 and 27, right answers and the median of input tokens. The two tasks in bold were written for this,
about a method with 293 uses; the lists of the others fit one page, or nearly.

| Task | Runs each | Before | In pages |
|---|---|---|---|
| **which of 293 uses pass a fixed edition** | 12 | 12, 454,000 | 12, 347,000 |
| **which functions of one crate call it** | 12 | 12, 306,000 | 12, 252,000 |
| list all 147 uses of a method | 12 | 10, 193,000 | 10, 101,000 |
| which of eight methods are unused | 28 | 27, 155,000 | 28, 223,000 |
| who calls a method, no file named | 12 | 11, 114,000 | 12, 139,000 |
| list 41 uses in helix | 28 | 27, 321,000 | 28, 308,000 |
| uses of a getter in Svelte | 12 | 12, 172,000 | 12, 157,000 |
| change a text, no work for scia | 12 | 12, 61,000 | 12, 62,000 |
| all | 128 | 123 | 126 |

- **On the long lists 23 % fewer input tokens and 20 % less money** (95 % intervals: 1 to 39 and 7 to 31), with every answer right in
  both. On the other tasks no difference shows: 9 % fewer tokens, between 21 fewer and 6 more.
- **No agent asked for a second page.** They took the overview by file and then `in`, or `count`. So what helps is a short first page
  that says where the rest is; `offset` is there so that nothing is out of reach, and no run has tried it.
- One task went the other way: the eight unused methods cost 33 % more tokens (8 to 62) and 14 % more money (0 to 30). What scia
  answered there is the same in both; the agents searched the text more often. Of eight tasks one may do so by chance, and the
  instruction may also have made them more careful.
- A shorter instruction on pages did no better: 31 of 32 right against 32 of 32, and no fewer tokens where the lists are short. It was dropped.

### A local model: Qwen 4 through OpenCode

`swift-qwen4-35b-a3b`, an open model of 35 billion parameters on a server of one's own, in OpenCode 2.4.1, on 2026-12-27: all
fourteen tasks above with scia 1.2.0 through MCP and without scia, five runs of each, in one random order. Medians.

| Task | Right, without and with | Tokens without | With | | Seconds without | With |
|---|---|---|---|---|---|---|
| rust-analyzer, Rust, 587,000 lines: list all 147 uses of a method (`h1`) | **0** and **5** of 5 | 6,083,000 | 1,032,000 | −83% | 280 | 121 |
| who calls a method, its file named (`h4`) | 5 and 5 | 1,455,000 | 266,000 | −82% | 78 | 36 |
| which of eight methods are unused (`h7`) | 5 and 5 | 2,085,000 | 353,000 | −83% | 82 | 42 |
| rename a method of a trait (`h8`) | 5 and 5 | 589,000 | 382,000 | −35% | 49 | 49 |
| who calls a method, no file named (`h9`) | 5 and 5 | 722,000 | 342,000 | −53% | 56 | 39 |
| a long list, by function (`p1`) | 5 and 5 | 2,007,000 | 981,000 | −51% | 79 | 60 |
| a long list, by file (`p2`) | 5 and 5 | 681,000 | 207,000 | −70% | 42 | 38 |
| helix, Rust (`n1`) | 5 and 5 | 773,000 | 452,000 | −42% | 46 | 66 |
| the same (`n2`) | 4 and 5 | 332,000 | 301,000 | −9% | 38 | 57 |
| typeorm, TypeScript (`n3`) | 5 and 5 | 313,000 | 229,000 | −27% | 59 | 42 |
| the same (`n4`) | 5 and 5 | 466,000 | 280,000 | −40% | 57 | 76 |
| chat-ui, Svelte (`n5`) | 5 and 5 | 251,000 | 241,000 | −4% | 28 | 39 |
| the same (`n6`) | 5 and 5 | 237,000 | 260,000 | +9% | 32 | 41 |
| change a text, no work for scia (`h6`) | 5 and 5 | 64,000 | 69,000 | +9% | 24 | 20 |
| **all of them** | **64 and 70 of 70** | | | **−66%** of the sum | | **−24%** of the sum |

- **With scia every answer was right.** Without it `h1` was wrong in all five runs, each time with the use that Haiku trips over too:
  `self.krate(f.db)` in `display.rs`, which calls a trait's method. The sixth wrong answer, in `n2`, has the right content and leaves out
  the fence that the task asks for.
- **Apart from `h1` there is no difference in what is right**: 65 of 65 with scia and 64 of 65 without.
- **What it saves is in the large workspace.** Over all tasks it is 66% of the input tokens (95% range by bootstrap: 59 to 78%), and 56%
  without `h1` (44 to 71%). In the three smaller projects it is 26%, and with five runs that may be chance (50% less to 9% more).
- **Time** is 24% less over all tasks (7 to 39%), most of it from `h1`. In the smaller projects the runs with scia took 24% longer at the
  median, which may be chance too (8% less to 53% more); a cold language server is part of each.
- **The model does use it**, in 62 of the 65 runs where there is work for it, although OpenCode shows it the tools only when it looks
  for them: they are called from a script, and it has to search for their names first.
- The tokens are not those of the tables above: OpenCode has other tools and instructions than Claude Code.

**A name as the language writes it.** In 23 of the 70 runs the model wrote `Module::parent` or `RelationMetadata.getEntityValue`, and scia 1.2.0
said that there is no such symbol: 21 of its 39 refusals. Now it takes this for `Module/parent`. In twelve more runs of `h9`, `n3` and
`n4` such names stood in five, and none was refused; before, it was eleven refusals in fifteen runs. All twelve answers are right. What
that does to tokens and time is not known: other work had the machine then.

### A large project scia had never been tried on: bevy

[bevy](https://github.com/bevyengine/bevy) 0.19.1, 590,000 lines of Rust with many macros, features and methods of the same name.
The tasks were written before any run, and the answers come from the compiler. Qwen 4 as above, five runs of each, medians.

| Task | Right, without and with | Input tokens without | With | | Seconds without | With |
|---|---|---|---|---|---|---|
| which functions call `World::despawn` (`b1`) | 5 and 5 | 909,000 | 379,000 | −58% | 34 | 44 |
| the 81 calls of `EntityCommands::despawn`, by file (`b2`) | 5 and 5 | 1,089,000 | 636,000 | −42% | 34 | 63 |
| whose method each of twelve calls reaches (`b3`) | 5 and **4** | 679,000 | 347,000 | −49% | 29 | 33 |
| which functions call `GlobalTransform::transform_point` (`b4`) | 5 and 5 | 311,000 | 314,000 | +1% | 40 | 52 |
| **all of them** | **20 and 19 of 20** | | | **−44%** of the sum | | **+40%** of the sum |

- **scia brought no more right answers here.** The model found every call by text search too, in a project that is as large as the one
  where it never got the 147 uses right. So the size alone does not decide it. There one call that reaches a trait's method misled it, and
  here nothing did.
- **The one wrong answer is with scia**, in two of the twelve places. The agent had not asked about them and took the type from the
  text. Asked with `file` and `position`, `definition` names the right method for both.
  Its description did not say so. Now it does, and `b3` was right in 20 of 20 more runs, 16 of which asked in this way; before it was
  three of five. That the text made the answers right is likely and not proven: 4 of 5 against 20 of 20 may be chance.
- **All four tasks again with that version**: 34 of 35 right, 63% fewer input tokens than without scia (42 to 78%), and 33% more time,
  which may be chance (27% less to 70% more). One run of `b1` left out a function. scia had listed it, and the agent lost it on the
  way to its answer: the name differs from that of its neighbour only by an ending.
- **Opus 5.5 in Claude Code had `b1` right in 5 of 5** with the same version. scia gave it the same 41 lines; it took them as they
  were, with one or two looks at the code, where Qwen made about 30 calls to check them. So the list is enough for a right answer.
  Five runs do not tell how often either model slips.
- **Tokens** in the table are 44% fewer (95% range by bootstrap: 2 to 67%). **Time** is 40% more, which may be chance (16% less to 78% more); a cold
  start of about eight seconds is part of each run with scia.
- **The first version of one answer was wrong, and not scia.** The compiler had kept silent about one call of `b2`, which both arms
  had named. It was asked again without the attribute that silenced it, and the first run of each arm was judged again.

How fast scia is there, by `examples/measure.rs`, 20 samples of each warm command:

| | First, s | p50, ms | p95, ms |
|---|---|---|---|
| `find` from nothing running, three starts | 8.0 to 8.3, of which 6.9 to 7.1 for the index | | |
| `find` | 0.05 to 0.2 | 44 to 174 | 48 to 817 |
| `refs`, 7 uses | 0.3 | 167 | 173 |
| `refs`, 80 uses | 3.1 | 262 | 283 |
| `refs`, 815 uses of `World::spawn` | **31.7** | 946 | 1,026 |
| `inspect` of the same, with source and 100 uses | 1.0 | 908 | 1,031 |
| `calls` of the same | 1.1 | 1,067 | 1,463 |

- **The first question about a common name takes half a minute**, since rust-analyzer looks at every place that holds the word. Together
  with a cold start it was over the 30 seconds that scia waited by default, and `--timeout 5m` did not help. Now it does: 41 seconds
  for `refs` or `calls` from nothing running, and with 30 seconds the second call has the answer after 10. Since then the default is
  110 seconds, and the first call has it after 43.
- **Memory**: scia's commands 10 to 28 MiB, its background process 44 MiB, rust-analyzer 6.7 GiB.
- **What is listed is right.** For 16 methods of six common names the compiler knows 1,723 uses. scia lists 1,674 of them and nothing
  that is no use. It names the other 49 as lines that the server does not know: they are in macros and in code of features that are
  switched off. For `World::spawn` those are 31 among 413 such lines, most of them examples in the documentation, so an agent will
  hardly read them all; `refs --all` gives them, and up to now only 20 were shown.

### Several symbols at once, and the reminder after a text search

Two questions as in the brief of a real piece of work, each with the calls of four methods of common names (`push`, `write`,
`remove`), a word in the documentation and a text in the code, in [helix](https://github.com/helix-editor/helix), 108,000 lines of
Rust. The answers come from the compiler. Qwen 4 through OpenCode, where a plugin stands for the hook of Claude Code.

| Task | Right, 1.3.0 and now | Tool calls, mean | Input tokens, mean |
|---|---|---|---|
| calls of four methods of `Registers` (`m1`) | 5 of 5, 19 of 19 | 16.4, 12.8 | 217,000, 173,000 |
| calls of four methods of `Compositor` and `Editor` (`m2`) | 5 of 5, 20 of 20 | 15.6, 11.6 | 102,000, 110,000 |

- **It takes fewer calls. That it takes fewer tokens is not shown**: the runs of one version differ by more than the versions do.
- **What the reminder brings is not measured.** This model used scia in 48 of the 49 runs anyway, and the reminder is for agents
  that do not. It came before the first call of scia in only two runs, and in both the next calls were to scia.
- **After a call of scia it only cost tokens**, so it is silent then: 6 such reminders in ten runs before that, none in
  ten after.
- **The names it gives are right.** Of 359 that it gave in helix `refs` refused 11, nearly all in code that is not compiled. Before
  the names were checked so, it refused 64 of 349, and most of those were faults of `refs` itself.
- **It costs the agent nothing to notice**: 1 ms in the median and 0.7 s at most in 1,628 real searches of agents, and it spoke
  after 197 of them.

### Definitions of several symbols, and what the reminder brings

In helix again. `m3` asks what the bodies of nine methods call, whose names other types have too. `m4` asks for the calls of `m2`, and
its prompt begins with a text search, after which the reminder speaks. 186 runs, 185 right; the wrong one had no reminder.

| `m3`, input tokens | Without scia, median | With scia, median |
|---|---|---|
| Qwen 4 | 89,000 (21 runs) | 43,000 (36 runs) |
| Haiku 5.5 | 57,000 (17 runs) | 34,000 (4 runs) |

| `m4` | Runs | Right | Input tokens, mean | Tool calls, mean |
|---|---|---|---|---|
| Qwen 4, no reminder | 10 | 9 | 148,000 | 11.2 |
| Qwen 4, the reminder | 10 | 10 | 95,000 | 7.9 |
| Qwen 4, the reminder with a command line too | 10 | 10 | 133,000 | 10.0 |
| Haiku 5.5, no reminder | 8 | 8 | 84,000 | 6.6 |
| Haiku 5.5, the reminder | 8 | 8 | 76,000 | 6.5 |

- **Definitions cost half through scia**, but the agents chose the tool themselves, so a part of it may be their choice of way.
- **Most of Haiku's runs of `m3` did without scia**, 17 of 21: one `grep` for all names and seven parallel reads. They were right.
- **The reminder helped Qwen and did nothing for Haiku**, which called scia in all runs of `m1`, `m2` and `m4` without it. Agents that
  do not call scia have long briefs of other work, and no task here is like that.
- **Not kept: a command line in the reminder.** Three of ten Qwen runs then used scia in the shell, and looked after its
  server there too.
- **Not kept: a reminder after a search for `fn name`.** It came in 15 runs and none followed it: the line is known by then, and
  reading there is one step.

### The last changes before 1.4.0

Whether three changes made anything worse: `count` with `group_by` and `refs: 0` are answered, a symbol can be named with its
module, and lines of files that git leaves out come last. `old` is without them, `new` with them. Qwen 4 through OpenCode, 8 runs
of each task with each version, one at a time.

| Task | Right, old and new | Input tokens, median | Tool calls, mean |
|---|---|---|---|
| list the uses of a method with a common name (`n1`) | 8 and 8 of 8 | 187,000, 190,000 | 15.3, 18.6 |
| who reaches a method in at most three calls (`n2`) | 8 and 8 | 165,000, 199,000 | 18.9, 21.0 |
| calls of four methods (`m2`) | 8 and 7 | 98,000, 95,000 | 13.9, 14.0 |
| rename a method of a trait (`h8`) | 8 and 8 | 407,000, 445,000 | 25.9, 25.8 |
| who calls a method, no file named (`h9`) | 8 and 8 | 168,000, 169,000 | 24.9, 24.9 |

- **Nothing shows that they made answers worse, and nothing shows that they made them better.** Of one version the dearest run
  of a task cost 1.5 to 12 times the cheapest, more than the versions differ.
- **The answers themselves are the same.** Of 40 questions like those of these tasks, put to both versions without a model, 36 have
  the same answer to the byte. The other four name `hir::HasContainer`: the old version refuses them, the new one answers. What
  the model is told of the tools is the same too. The input tokens are 6% more, which chance alone gives in 64 of 100 such
  comparisons.
- **The one wrong answer is not of these changes.** `calls` said `at 140, 155`, two calls, and the agent wrote one.
- **The dearest run of `n1`, 929,000 tokens, misread an answer that both versions give alike.** `checked: 62 other places … do not
  count them` stands right above the list of uses, and the agent took the list for those places.
- **`refs: 0` was refused twice by the old version** and is answered by the new one. In all there were 15 refusals and 11.
- **The agents hardly name modules.** One run of 40 wrote `hir::Module::parent` by itself, and got its answer.

### Whether an answer is read right

Both faults above are of how scia prints its answer, so this asks only that: the answer stands in the prompt, the model has no
tool, and is asked how many calls or uses each file has. Qwen 4 again.

| Answer | Read right before | Read right now |
|---|---|---|
| `calls` for four methods, 33 calls in the crates, one function with two | 1 of 22 | 22 of 22 |
| `refs --all` for a method with 41 uses and 38 lines that the server does not know | 5 of 22 | 22 of 22 |

- **One row was counted as one call**, whatever stood after `at`. To leave out the depth at its start changed nothing, 1 of 30.
  `2 calls at 140, 155` in the row brought 55 of 66, the same number at the start of the row 19 of 34, and in the row and as a
  total in the heading, `18 calls in 17 functions`, 35 of 35.
- **`checked: 62 other places … do not count them` was taken for the list below it.** The model then said that there are no uses,
  or counted the lines that the server does not know. Now this stands above the number of the uses.
- **Agents are hurt less than this**, since they ask in several ways and read the code: 21 more runs of `m2` and `n1`, 11 of them with
  the old answers, were all right.
- It is one model, and one answer of each kind. The first 122 answers, about ways to print a row, are not among the samples.

### Two tools at once instead of a search for them

Claude Code shows the model only the names of the tools of a server, and the model has to look a tool up before it knows the
parameters. Since `1403a37` `refs` and `inspect`, which are called most, are marked to be there from the start. Haiku 5.5, ten runs
of each task and version:

| Task | Right, before and after | Runs with scia | Searches for tools | Input tokens, mean |
|---|---|---|---|---|
| `n5`, uses in Svelte | 9, 10 | 8, 10 | 8, 0 | −29% (95% −46 to −9) |
| `n6`, a rename in Svelte | 10, 10 | 10, 10 | 7, 4 | −17% (−29 to −3) |
| `h9`, callers in 587,000 lines | 9, 10 | 10, 10 | 7, 0 | +13% (−7 to +40) |
| `h6`, which needs no scia | 10, 10 | 0, 0 | 0, 0 | +11% (+6 to +20) |

- **Kept.** The search is gone where these two are enough, and no answer got worse. 40 right of 40 against 38 may be chance.
- **It is paid for where scia is not needed**: about 1,000 tokens in each request, $0.0003 in a run of `h6`. All 40 runs together cost
  the same, $0.25 and $0.26.
- With `rename`, `apply` and `calls` marked as well the price would double, for tools that few of the runs call.

### Questions whose names come from the answer before

Would one call that asks several questions and computes the answer from them be worth building? Four questions of that kind in helix,
answered by the compiler, for scia as it is and for the same with a page on how to pipe its JSON through `jq` in a shell. Qwen 4,
five runs of each.

| Task | Right, today and `jq` | Tool calls, mean | Input tokens, mean | Seconds, mean |
|---|---|---|---|---|
| `c1`: 29 functions that call one method and not another | 5, 5 | 25.0, 15.2 | 700,000, 194,000 | 49, 38 |
| `c2`: 13 implementations of a trait, uses of the `new` of each | 2, 3 | 23.2, 16.6 | 274,000, 178,000 | 38, 46 |
| `c3`: functions of two files that only tests use, or nobody | 5, 5 | 11.2, 18.8 | 227,000, 336,000 | 35, 48 |
| `c4`: uses of each of 20 methods of a type | 5, 5 | 18.4, 30.4 | 582,000, 652,000 | 62, 89 |

- **Not shown to be needed.** It helped where one list is taken from another, `c1`. Where one call names all symbols already, `c3` and
  `c4`, it took more calls and more time.
- **The wrong answers are not about steps.** All five say that `Info` has no `new`: the agent looked for one in the file of the `impl`,
  and the type is defined in another crate. In the runs that asked `refs` for all the names, that was counted right. Two of the five
  wrong lists lack more, both without a call of `refs`.
- **What costs is the size of the answer.** `refs` with `count` for the 20 methods is 13,500 bytes of JSON, with `all` too 150,000, and
  140,000 of them are lines that the server does not know. Of these lines 1,139 of 1,217 are in sources that git ignores. The
  answers of scia had 50,000 characters a run in `c3` and `c4`, in the median, against 9,000 and 17,000 with `jq`.
- **OpenCode calls the tools of a server in code**, so its model could join several calls already, and did. In Claude Code only a shell can,
  and it was not measured.
- The compiler tells nothing of a use in a function with `#[allow(deprecated)]`, nor of a recursive call. Both were missing in the
  expected answers at first, and scia had them.

The same questions, without `c1`, after two changes that these runs led to: for several symbols the lines of files that git leaves
out are only counted, and `implementations` names the file of a type that is defined elsewhere. Five runs of each.

| Task | Right, before and after | Tool calls, mean | Input tokens, mean | Seconds, mean | Characters of scia's answers in a run, median |
|---|---|---|---|---|---|
| `c2` | 2, 3 | 23.2, 17.6 | 274,000, 216,000 | 38, 43 | 0, 19,400 |
| `c3` | 5, 5 | 11.2, 15.8 | 227,000, 274,000 | 35, 47 | 51,500, 25,400 |
| `c4` | 5, 4 | 18.4, 18.8 | 582,000, 505,000 | 62, 74 | 53,300, 41,500 |

- **The answers are shorter; that the runs are cheaper is not shown.** 12 of 15 are right, as before. `c2` and `c4` took fewer tokens
  and `c3` more, and all took longer. Five runs of each do not tell that from chance.
- **A loop goes past it.** One agent in `c4` called `refs` for each of the 20 names by itself, with `all`, in its own code, and got
  all the lines again, 51,000 characters. For one symbol `all` means all.
- **Two of the three wrong answers are from runs that never called scia.** Of all 55 runs of this section 43 of 47 are right with a
  call of scia, and 4 of 8 without. The agents chose that themselves, so it is no proof.
- **That the file of the type helps is not shown.** One of the five agents in `c2` called `implementations`, and it was right.

### The REPL against the tools

The same four questions, for the tools of `scia mcp` and for the one tool of `scia mcp --repl`. OpenCode gave the model both as Claude Code
does, each tool by itself. Qwen 4, five runs of each.

| Task | Right, tools and REPL | Tool calls, mean | Input tokens, mean | Seconds, mean | Characters of scia's answers in a run, median |
|---|---|---|---|---|---|
| `c1`: one list without another | 5, 5 | 24.0, 20.6 | 372,000, 296,000 | 36, 36 | 79,600, 15,500 |
| `c2`: uses of the `new` of 13 types | 2, 1 | 24.0, 20.8 | 339,000, 434,000 | 40, 43 | 16,200, 0 |
| `c3`: what only tests use | 5, 5 | 15.8, 16.0 | 257,000, 403,000 | 37, 49 | 24,700, 35,600 |
| `c4`: uses of 20 methods | 4, 4 | 15.8, 22.6 | 411,000, 569,000 | 60, 89 | 26,300, 44,800 |

- **For this model the REPL is not better.** 15 of 20 are right against 16, for 24% more input tokens and 25% more time. That is why it
  stays a choice, and `scia mcp` the default.
- **It helps where it was meant to**, when one list is taken from another: in `c1` the agent saw a fifth of the characters and used 20%
  fewer tokens.
- **Elsewhere the agent prints the lists anyway**, to check them by eye, and spends calls on learning what the fields are.
- **The wrong answers are those of before.** All seven in `c2` miss `Info`, whose type is in another crate. Three of the four of the REPL
  did not call scia, nor did two of the three of the tools. In `c4` one agent lost a method when it typed the list of names again.
- 15 runs of the REPL with earlier builds are not in the table: 14 were right. With them it is 29 of 35.
- Haiku in Claude Code came out the other way: [below](#before-the-next-release-nothing-worse-and-what-it-brings).

### Before the next release: nothing worse, and what it brings

`just bench-agents` on its four tasks in helix: `c1`, one list without another, `c2`, uses of the `new` of 13 types, `c3`, what only
tests use, and `r1`, a rename. Sums of the medians of the tasks.

| Agent | Compared | Runs of each | Right | Seconds | Input tokens |
|---|---|---|---|---|---|
| Qwen 4 | 1.4.0, `0f42c61` | 12 | 11, 11 | 109, 106 | 1,380,000, 1,046,000 |
| Qwen 4 | `0f42c61`, with the first form of the fix below | 9 | 8, 9 | 112, 130 | 1,400,000, 1,303,000 |
| Qwen 4 | text search, scia | 12 | 11, 12 | 124, 115 | 1,702,000, 1,076,000 |
| Haiku 5.5 | tools, REPL | 20 | 15, 19 | 107, 156 | 553,000, 583,000 |

- **No loss since 1.4.0 is seen.** So few runs would show a plain one, not one of a few percent, and in 5 of the 12 runs with `0f42c61`,
  all three of `c2` among them, the agent called none of its tools. That the answers themselves are no worse is what `just answers` shows.
- **scia against text search: as many right answers, for a third fewer tokens in all.** One run between them is chance. The first two
  rounds were with `0f42c61`, the third with `36b6ce5`, and there scia read 20% more: in its `c2` the agent called no tool of scia.
- **On Haiku the REPL is not worse than the tools.** All of the difference is in `c2`: 0 of 5 against 4 of 5. The other three tasks are
  15 of 15 on both sides. It takes half as much time again, most of it in `c3`, and costs the same: $0.15 against $0.14.
- **Every wrong answer of the tools misses the uses of `Info/new`.** In three runs the agent looked for the types by text, took `Info` for a
  type without a `new`, because it is defined in another crate, and never asked. With the REPL all five asked for the
  `implementations`, which name that file.
- **In the other two scia was wrong.** To the first question after the start of the server it said `symbol_not_found` for types that are
  there: the build script of helix replaced a file while scia read the sources. That is fixed. Without these two runs the tools have 15 of 18.

**After the move from the system's Python to Monty it is not worse**, as far as one portion of ten minutes can show: Qwen 4 was right in 7
of 7 runs, and in 6 of 7 with the old one, for 4% more input tokens and in 106 seconds instead of 152. In two of its runs the old
one was not called at all, so the time says little.

### Fifteen changes that real projects have made

Each task is a commit of nushell, ruff, immich, excalidraw or rust-analyzer: the agent gets the version before it and a
description of the change, and is judged by the compiler, the tests of the project, those of the authors included, and a search for
what must be gone. [edit-tasks.json](benchmarks/edit-tasks.json) has all of them; `--prove` has shown of each that the solution
passes and no change does not. Three were chosen because the changed name is one that many types share, such as `params` or
`getById`. Qwen 4, one run of each variant in each task. The new scia is the one whose first call is refused less often, and which
says at the start what it serves.

| Sums of the fifteen | Without scia | Tools, old | REPL, old | Tools, new | REPL, new |
|---|---|---|---|---|---|
| right, says the judge | 14 | 15 | 15 | 15 | 15 |
| right, by reading each diff without knowing the variant | 14 | 15 | 15 | 15 | 14 |
| seconds | 1,628 | 1,595 | 1,144 | 1,303 | 1,219 |
| tokens, without `column-span` | 30,848,000 | 32,428,000 | 26,363,000 | 33,192,000 | 45,704,000 |
| runs in which scia was called | – | 4 | 4 | 7 | 7 |

- **scia has made no edit better here that can be shown.** The one miss without scia is `column-span`, where the agent waited for a check
  that hung until its ten minutes were over; the one of the new REPL is a span in the same task that no test sees. Neither has to do
  with a question to scia, and one run of each cannot tell a rate.
- **The agent calls the new scia more often**, in 14 runs of 30 against 8. That is what the change was for, but with these numbers it
  may still be chance.
- **More calls are not less work.** In the three tasks with shared names all variants need the same time, 142 to 160 seconds, for the
  compiler lists every use that was forgotten. A search for the name and `cargo check` do what `refs` does. scia saves where nothing
  names the places, and even there [not always](#seven-tasks-in-which-no-compiler-names-what-was-forgotten).
- **The tokens of the new REPL are one run**: `class-literal` took 20,052,000, with 125 reads where the others needed about 20.
  Without this task the new REPL has 25,652,000, the others 20,377,000 to 28,809,000.
- **In `bound-element` the agents did better than the authors**, who left one use of the removed field in `App.tsx`, where the compiler
  does not object, and with it the field in the state. The solution of this task is therefore a corrected one.
- What still went wrong in the calls is in the [list of errors](scia-agent-errors-todo.md#в-правках-настоящих-проектов).

### Seven tasks in which no compiler names what was forgotten

After the fifteen changes the question was where scia helps at all. These are six questions and one change in ruff, prettier, eslint
and immich, where nothing complains about a place that was left out: the callers of a method whose signature stays, who takes
a new enum variant for an old one, dead members, props that nobody passes, plain JavaScript
([silent-tasks.json](benchmarks/silent-tasks.json)). The right answers do not come from scia: each member and prop was renamed
alone and `svelte-check` asked, the method was renamed and `cargo check` asked, and the rest was read. In the change,
some of 21,974 tests of prettier fail for each file that is put back alone. Qwen 4, three runs of each variant.

| Right, median seconds, median tokens | Without scia | Tools | REPL |
|---|---|---|---|
| `behaviour`: callers of a method that ten others share the name with, Rust | 3 of 3, 54 s, 1,010k | 3 of 3, **16 s, 196k** | 3 of 3, 33 s, 528k |
| `dead-members` of five classes, TypeScript and Svelte | 2 of 3, 70 s, 2,937k | **3 of 3**, 268 s, 1,749k | **3 of 3**, 304 s, 3,300k |
| `dead-utilities`, JavaScript | 2 of 3, 29 s, 755k | 2 of 3, 79 s, 1,409k | 3 of 3, 77 s, 719k |
| `next-line-callers` through five functions of one name, JavaScript | 3 of 3, 13 s, 55k | 3 of 3, 19 s, 131k | 3 of 3, 16 s, 58k |
| `silent-variant`, Rust | 2 of 3, 71 s, 1,058k | 3 of 3, 85 s, 1,210k | 2 of 3, 57 s, 929k |
| `swap-parameters`, a change, JavaScript | 3 of 3, 45 s, 317k | 3 of 3, 55 s, 868k | 3 of 3, 58 s, 461k |
| `unused-props` of eight components, Svelte | 3 of 3, 29 s, 683k | **1 of 3**, 58 s, 1,855k | 2 of 3, 32 s, 1,220k |
| all | 18 of 21, 311 s | 18 of 21, 580 s | 19 of 21, 577 s |

- **No variant is better over all of them.** One more right answer in 21 is chance.
- **scia pays where many types share the name.** In `behaviour` it takes a fifth of the tokens, less than a third of them in each
  run against any without scia, and by the median a third of the time. Where the name is rare, as in `silent-variant` and the JavaScript tasks, a text search is as good and faster.
- **Without being told to, the agent called scia in 15 of 21 runs with the tools and in 8 of 21 with the REPL.** Where it did, the answer
  was right in 13 and in 8. The two wrong ones are both `unused-props`: scia did not know a Svelte component by its name
  and refused all 16 questions about one, after which the agent went on by hand and got one prop wrong, or was not done in ten
  minutes.
- **In Svelte scia is slow where the name is common.** In `dead-members` nearly all of the time is its own: about 40 seconds for the
  uses of `TimelineMonth/height`, for the word stands in many files, and the TypeScript server works out types anew for each route.
  The one wrong answer without scia called a getter unused that a page reads.
- Both are in the [list of errors](scia-agent-errors-todo.md#где-компилятор-забытых-мест-не-показывает), as E51 and E52.

**Both were then changed, and the two tasks in Svelte run again** ([runs](benchmarks/2026-12-29-svelte.json)):

| Right, median seconds, median tokens | Tools, before | Tools, after | REPL, before | REPL, after |
|---|---|---|---|---|
| `unused-props` | 1 of 3, 58 s, 1,855k | 3 of 3, 42 s, 1,299k | 2 of 3, 32 s, 1,220k | 3 of 3, 42 s, 1,352k |
| `dead-members` | 3 of 3, 268 s, 1,749k | 2 of 2, 113 s, 2,620k | 3 of 3, 304 s, 3,300k | 2 of 2, 358 s, 1,818k |

- **With the tools the agent now gets its answers about components**: all that name one and its file, but for eight calls with
  `kind: "component"`, which was refused and is taken since.
- **The three right answers of the REPL in `unused-props` say nothing of scia**, for none of them called it. Of the two runs with the tools in
  `dead-members` one did not either, in 81 seconds; the other took 145, of which 106 were spent waiting for scia.
- **In the REPL the wait is as long as before**: 271 of 302 seconds and 383 of 415. The questions themselves are faster, 52 seconds instead
  of 166 for six of them on servers that have just started. But the REPL also asks which function each use stands in, and
  the Svelte server waits a second before it answers that for a file. It is E53 of the list.

**Then scia learned to ask the Svelte server about ten files at once**, and `dead-members` ran once more
([runs](benchmarks/2026-12-29-at-once.json)). All five are right:

| Seconds of the run, of them waiting for scia | Before | After |
|---|---|---|
| tools | 145 (106), 81 (0) | 173 (107), 139 (with calls at the same time), 63 (0) |
| REPL | 302 (271), 415 (383) | 131 (96), 422 (372) |

- **The questions are faster, the runs not surely.** On servers that have just started, 13 members of one class with the function
  around each use take 23 seconds instead of 74, callers 4 instead of 18, and a search for 60 names 3 instead of 20. Two runs a side
  that lie between 131 and 422 seconds tell nothing about the whole.
- **The REPL run of 422 seconds went through all members of the five classes about three times**, each time for another print of the same uses.
- **What was left is the function around each use**, which in none of the four REPL runs, before and after, the agent looked at. Each
  member of a question was asked about in a session of its own, and what one had read the next one read again. Now they share it.

One pass through all members of the five classes, 20 in a question, as the REPL asks it, on servers that have just started; the 1,011
uses are the same each time:

| At first | Ten components at once | Shared by all members of a question | Without the functions |
|---|---|---|---|
| 287 s | 121 s | 80 and 83 s | 46 s |

No agent has run with the last change yet.

The runs of Qwen through `just bench-agents` of 2026-12-28 and of the REPL in Monty had a flaw that these do not: they worked below
the directory of scia, and OpenCode gave the agent scia's own AGENTS.md, in every variant alike. The variants can still be compared
with each other; how readily the agent turns to scia may be too high there.

### What `scia gain` counts, against what the runs saved

`scia gain` takes the size of a text search for the name as what an agent would have read. The runs with and without scia of
all the days tell how far off that is. Thousands of tokens, before the answers and the descriptions of scia are taken off:

| Task and name | The search | Saved by Haiku 5.5, median | Saved by Qwen 4 35B, median |
|---|---|---|---|
| `h1` `krate`, 587,000 lines of Rust | 35 | 1,760 | 5,051 |
| `h4` and `h9` `parent`, the same | 59 | 161 and 156 | 1,189 and 377 |
| `h8` `container`, the same | 12 | 48 | 206 |
| `p1` and `p2` `display`, the same | 17 | not run | 1,025 and 474 |
| `n1` `apply`, Rust | 7 | 33 | 321 |
| `n3` `getEntityValue`, TypeScript | 5 | 57 | 3 |
| `n4` `setEntityValue`, TypeScript | 1 | 9 | 200 |
| `n5` `view`, Svelte | 12 | −12 | 10 |
| `n6` `refresh`, Svelte | 3 | −28 | −22 |

It is too low wherever there is much to save, and too high in the Svelte project, where there is little or nothing. A fixed share,
such as the 44% of the README, would be wrong in both.

## Not measured

| What | Why |
|---|---|
| whether the reminder brings agents in Claude Code to scia | needs paid runs, or some days of ordinary work with it |
| Opus without scia beside Opus with MCP | needs paid runs; the table of 2026-12-25 is of scia as a command |
| other tools on the same tasks | needs paid runs |
| the REPL with a larger model | needs paid runs |
| times on an idle machine | the machine has not been idle |
| memory of the TypeScript and Svelte servers | the benchmark is for Rust only |

## Journal

| Date | scia | What | Runs | Load average | Samples |
|---|---|---|---|---|---|
| 2026-12-29 | `0c1c473`: ten components at once | `dead-members`, through MCP and in the REPL, Qwen 4 35B in OpenCode, free | 5 | not taken | [at once](benchmarks/2026-12-29-at-once.json) |
| 2026-12-29 | `109bf63`: components by their name, common names faster | the two tasks in Svelte of the seven, through MCP and in the REPL, Qwen 4 35B in OpenCode, free | 10 | not taken | [svelte](benchmarks/2026-12-29-svelte.json) |
| 2026-12-29 | `08cd1d9`: where no compiler helps | seven tasks in ruff, prettier, eslint and immich, without scia, through MCP and in the REPL, and seven of the fifteen changes again, Qwen 4 35B in OpenCode, free | 63 and 7 | 4 to 80 | [silent](benchmarks/2026-12-29-silent.json) |
| 2026-12-29 | `92b74d6` and `1c68ca8`: changes of real projects | fifteen commits of five projects, without scia, through MCP and in the REPL, before and after the changes to the first call, Qwen 4 35B in OpenCode, free | 75 | not taken | [edits](benchmarks/2026-12-29-edits.json) |
| 2026-12-29 | `11872ba` and the REPL in Monty | four tasks in helix in the REPL, Qwen 4 35B in OpenCode, free | 14 | 5 to 14 | [monty](benchmarks/2026-12-29-monty.json) |
| 2026-12-28 | 1.4.0, `0f42c61`, `8ed700f` and `36b6ce5`: before the next release | four tasks in helix, without scia, through MCP and in the REPL, Qwen 4 35B in OpenCode, free, and Haiku 5.5, $0.29 | 66 and 40 | not taken | [agents](benchmarks/2026-12-28-agents.json) |
| 2026-12-28 | `dfeb2f0` and `b7ffe1b`: the REPL against the tools | four questions in helix through MCP, Qwen 4 35B in OpenCode, free | 40 | 2 to 202 | [repl](benchmarks/2026-12-28-repl.json) |
| 2026-12-28 | `738787f` and `fff528e`: shorter answers about several symbols | three of these questions, the same setting | 15 | 36 to 339 | [chained](benchmarks/2026-12-28-chained.json), `less` |
| 2026-12-28 | `40fb709`: names from the answer before, and `jq` | four questions in helix through MCP, Qwen 4 35B in OpenCode, free | 40 | 2 to 121 | [chained](benchmarks/2026-12-28-chained.json) |
| 2026-12-28 | `8be13f4` and `2bd9221`: whether an answer is read right | two answers in the prompt, and `m2` and `n1` in helix through MCP, Qwen 4 35B in OpenCode, free | 349 and 21 | 1 to 7 | [reading](benchmarks/2026-12-28-reading.json) |
| 2026-12-28 | `927d782` and `aa5c55e`: the last changes before 1.4.0 | five tasks in helix and rust-analyzer through MCP, Qwen 4 35B in OpenCode, free | 80 | 2 to 202 | [modules](benchmarks/2026-12-28-modules.json) |
| 2026-12-27 | `bb838f5` and `5929a89`: several definitions and the reminder | four mixed tasks in helix through MCP, Qwen 4 35B in OpenCode, free, and Haiku 5.5, $0.71 | 99 and 87 | 1 to 84 | [several](benchmarks/2026-12-27-several.json) |
| 2026-12-27 | 1.3.0, and up to `8ab0662`: several symbols and the reminder | two mixed tasks in helix through MCP, Qwen 4 35B in OpenCode, free | 49 in all | 1 to 46 | [mixed](benchmarks/2026-12-27-mixed.json) |
| 2026-12-27 | `d269c8e` | `b1` in bevy through MCP, Opus 5.5, $0.66 | 5 | 9 to 17 | [bevy](benchmarks/2026-12-27-bevy.json), `claude-opus-5-5` |
| 2026-12-27 | `7272075` and after: whose method a call calls | the four tasks in bevy through MCP, Qwen 4 35B in OpenCode, free | 35 | 10 to 184 | [bevy](benchmarks/2026-12-27-bevy.json), `whose` |
| 2026-12-27 | up to `d2b5f73`: questions that are asked again | four tasks in bevy, without scia and through MCP, Qwen 4 35B in OpenCode, free; speed in bevy | 40, and 1 of the speed | 8 to 142; speed 9 to 74 | [bevy](benchmarks/2026-12-27-bevy.json) |
| 2026-12-27 | `4839905` and `1403a37`: two tools at once | `n5`, `n6`, `h9` and `h6` through MCP, Haiku 5.5, $0.51 | 80 in all | 9 to 213 | [hot](benchmarks/2026-12-27-hot.json) |
| 2026-12-27 | 1.2.0, and `4839905`: `Type::method` | all fourteen tasks, without scia and through MCP, Qwen 4 35B in OpenCode, free | 152 in all | 15 to 732 | [qwen4](benchmarks/2026-12-27-qwen4.json) |
| 2026-12-27 | `8a28c7c`, `6cbd419` and one not kept | `n3` and `n5` through MCP, and `n3` without scia, Haiku 5.5, $0.44 | 64 in all | 26 to 121 | [trust](benchmarks/2026-12-27-trust.json) |
| 2026-12-27 | `6b61c8e` and two after: what was read, as `checked:` | `n5` through MCP, Haiku 5.5, $0.32 | 40 in all | 22 to 101 | [checked](benchmarks/2026-12-27-checked.json) |
| 2026-12-27 | after 1.1.2, `69d150d` and `04a4ea5` | long lists in pages, before and after, through MCP, Haiku 5.5, $3.93 | 312 in all | 12 to 591 | [pages](benchmarks/2026-12-27-pages.json) |
| 2026-12-26 | `8a28c7c` and after: what the server has read | the two Svelte tasks, without scia and through MCP, Haiku 5.5, $0.51 | 60 in all | 13 to 33 | [svelte](benchmarks/2026-12-26-svelte.json) |
| 2026-12-26 | after 1.1.2, `8a28c7c` | six new tasks in three projects, without scia and through MCP, Haiku 5.5, $1.42 | 144 in all | 14 to 589 | [unseen](benchmarks/2026-12-26-unseen.json) |
| 2026-12-26 | after 1.1.2: a preview of a rename at once | agents without scia and through MCP, Haiku 5.5, $2.45 | 101 in all | 18 to 312 | [haiku-with-and-without](benchmarks/2026-12-26-haiku-with-and-without.json) |
| 2026-12-26 | after 1.1.2: what the other places are | agents through MCP, Haiku 5.5, $1.57 | 175 in all | 11 to 252 | [haiku-errors](benchmarks/2026-12-26-haiku-errors.json) |
| 2026-12-26 | 1.1.2 and four later texts | agents through MCP, Haiku 5.5 and Opus 5.5, $5.77 | 195 in all | 9 to 72 | [mcp-agents](benchmarks/2026-12-26-mcp-agents.json) |
| 2026-12-26 | 1.1.1, `d2b1b12` | memory of eight agents in three workspaces | 3 | 19 to 65 | [memory](benchmarks/2026-12-26-memory.json) |
| 2026-12-26 | 1.1.1, `d2b1b12` | everything else that `examples/measure.rs` measures | 3 | 17 to 45 | [full](benchmarks/2026-12-26-full.json) |
| 2026-12-25 | 0.0.1, several commits | agents with scia and without, and with lspctl and Serena | [in performance.md](performance.md#agents-with-scia-lspctl-and-serena) | 20 to 350 | [agent-comparison.json](agent-comparison.json) |
| 2026-12-24 | 0.0.1, `7aa41f4` | everything `examples/measure.rs` measured then | 3 | 42 to 81 | [performance.json](performance.json) |

A new run gets a line here and its samples a file in `benchmarks/`, and the tables above get its figures. The samples of older
runs stay.

```bash
cargo build --release --locked
# memory: any git repositories with a Rust workspace, each with a symbol that is defined there
cargo run --release --locked --example measure -- memory REPOSITORY SYMBOL [REPOSITORY SYMBOL]… > memory.json
# speed in a project of any size, prepared with cargo check
cargo run --release --locked --example measure -- project DIRECTORY SYMBOL [SYMBOL]… > project.json
# the rest: a release build of lspctl at the commit Cargo.toml pins, and a clone of lspctl at 931b30c
cargo run --release --locked --example measure -- --lspctl PATH --clone REPOSITORY > full.json
# an agent on four tasks in helix, with text search and with scia; ends within ten minutes, and a second call adds to the first.
# With Claude Code it is paid for, one dollar at most; a model of OpenCode has a slash in its name.
just bench-agents claude-haiku-5-5
# or variants of scia against each other
just bench-agents MODEL "tools=target/release/scia mcp" "repl=target/release/scia mcp --repl"
# the changes of real projects, a run of up to ten minutes; needs about 180 GB of disk, most of it shared, and pnpm and node 24 through mise
just bench-agents MODEL --tasks edit-tasks.json --rounds 1
# questions and a change where no compiler names what was forgotten
just bench-agents MODEL --tasks silent-tasks.json --rounds 3
# whether the judge tells right from wrong, without a model
just bench-agents --prove --tasks edit-tasks.json
```
