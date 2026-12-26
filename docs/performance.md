# Performance

What scia costs, measured against the budgets of [section 15 of the specification](scia-spec.md) and section 7.2 of the
[MVP plan](scia-mvp-plan.md). The samples behind every number are in [performance.json](performance.json), one run in
each element.

**The latest results are in the [benchmark report](benchmarks.md).** This file has the method, the figures of the first release and
what they led to, and the runs of agents.

## Method

`examples/measure.rs` runs the release binaries on throwaway workspaces, with a configuration, a state directory and an
environment of their own, and stops every Owner it started. Its head names the commands. Each series has 100 samples
of whole processes, from the start to the last byte read; percentiles are nearest-rank. Two programs under comparison
run in turn, each first in every other pair, against one Owner and one language server.

| | |
|---|---|
| Date and runs | 2026-12-24, three full runs one after another; a range below is the lowest and the highest of the three |
| scia | 0.0.1, commit `7aa41f4` |
| lspctl | 0.1.5, `b357e43`: the pinned library, and a release build of the command at the same commit |
| Language server, compiler | rust-analyzer 1.102.0-nightly (61893d5 2026-12-04), rustc of the same toolchain |
| Machine | Threadripper 9960X (24 cores, 48 threads), 251 GiB, CachyOS, Linux 7.3.6; workspaces on a tmpfs |
| Load | **not idle**: other builds ran on it, and the load average was between 42 and 81 at the start and the end of the runs. The specification asks for an idle host |

| Workspace | What it is |
|---|---|
| fixture | the small crate of the tests |
| generated | one file with 1000 functions that each use one more |
| clone | lspctl at `931b30c`; the symbol asked for, `ContractFailure`, has 345 references |

## Budgets

| Budget | Measured | |
|---|---|---|
| One equal backend call, scia against lspctl: p95 at most 10 ms more | `outline` against `document-symbols`: 0.2 to 0.7 ms **less**; p95 of the paired differences 0.5 to 0.7 ms more | met |
| An answer from 1000 symbols: p95 at most 5 ms | 1.4 to 2.5 ms as JSON, 1.0 to 2.0 ms compact | met |
| An answer from 1000 references: p95 at most 5 ms | locations 2.8 to 3.7 ms, not proven; grouped with source 5.0 to 5.7 ms, see [below](#an-answer-from-1000-references) | **missed**; the owner accepted up to 6 ms for the grouped form |
| Exact lookup in 10 000 symbols: p95 at most 1 ms | 0.08 to 0.16 ms for `Type/method`, 0.04 ms for a unique name | met |
| Peak memory of scia, small answer: at most 24 MiB | 8.4 to 10.7 MiB for `find`, `read` and `refs` | met |
| Peak memory of scia, bounded `inspect`: at most 64 MiB | 8.9 to 10.7 MiB with 20 references, 19 MiB with 1000 | met |
| `outline`: at most 1 backend call | 1 | met |
| `refs`: at most 1 call, and 1 for each file needed, resolution apart | with `--file`: 1 to resolve and 1 for the references; `--group-by symbol` adds 1 for each of the 2 files | met but for Rust, where each 64 places that hold the name and are not listed cost 1 more: see [below](#the-uses-the-server-leaves-out) |
| Language server restarts in a warm run | 0: the same Owner generation and server process before and after | met |
| Owners for one workspace, after 1, 4 and 8 clients | 1 Owner, 1 language server | met |

The symbols are measured in the process: reading the server's answer, building the items and printing them, on a
synthetic answer with 100 `impl` blocks of nine methods. The time to receive and parse the backend's message is not in it.

### An answer from 1000 references

Building it cannot be called apart from the question to the server, so the same process ran it whole and ran its one
backend call alone, in turn. The table is processor time of that process, which leaves out waiting for the server and
for a core.

| Processor time, ms | Median of the paired differences | p95 whole minus p95 of the call | p95 of the paired differences |
|---|---|---|---|
| locations only | 3.3 to 4.0 | 3.9 to 4.8 | 6.8 to 7.9 |
| `--group-by symbol --include-source` | 4.9 to 5.5 | 6.6 to 6.9 | 7.7 to 9.1 |

- Then the path of every reference was still resolved on disk, also when all are in one file. Since commit `ff2b7e2` each
  file is resolved once. Three runs on it (load 19 to 65, samples not kept) give, in the order of the table: locations
  2.6 to 3.0, 2.8 to 3.7 and 5.8 to 6.7 ms; grouped 3.8 to 4.4, **5.0 to 5.7** and 7.6 to 8.3 ms.
- So the grouped form still misses the budget, by less than 1 ms on the milder p95. Locations alone meet it by that one
  and miss it by the other; the call that is subtracted varies by 2 to 3 ms itself, so this method cannot show that they
  meet it. Printing the JSON takes 0.5 ms of it; the rest was not profiled.
- On the wall a user meets more: `refs --limit 1000` took 23 to 32 ms (median of the pairs) longer than
  `lspctl references`. It asks for the symbols of the file as well, a call of about 21 ms here. The p95 is 60 to 116 ms
  apart, because some answers of the server, for either program, take about 65 ms longer than the others.

**Accepted on 2026-12-25:** the budget of the grouped form is 6 ms. It matters only at `--limit 1000`, twenty times the
default, and a millisecond is lost in the 20 ms and more that the server takes for such an answer. What it costs: nobody
has profiled the rest, so a further growth would start from an unknown place.

### The uses the server leaves out

What `refs` costs when it asks about each place that is not in the server's list. One run on the rust-analyzer workspace,
warm, with a load average of 10 on 48 threads.

| Name | Uses listed | Lines shown beside them | Calls | Time |
|---|---|---|---|---|
| a method of the planted type `Gauge`, rare name (`reset`, `percent`, `merge`, `advance`) | 0, 0, 0, 3 | 1, 1, 2, 5 | 5 or 6 | 0.1 to 0.2 s |
| `Gauge/finish`, a common name | 0 | 10 | 15 | 0.8 s |
| `Module/parent` | 15 | 4 | 18 | 0.4 to 0.5 s |
| `Module/krate` | 147 | 2 | 12 | 0.3 to 0.4 s |
| `Function/name`, the most common one tried | 40 | 39 | 30 | 0.7 s |

- **The first question about a name in a new server takes longer**, up to 14 s here (`Gauge/new`): rust-analyzer then
  infers the types of every file that holds the name, and keeps them.
- One call asks about 64 places. With a call for each place the same names took 2.6 to 16 s, and some places of
  `Function/name` were left out: the Owner reads and hashes every open file before and after each call, which is 8 ms.

Before this check, the answer for `finish`, `reset` and `percent` was "0 references" in a fraction of a second, and it was
wrong. **The owner put right answers before cost on 2026-12-25.**

## Where the time goes

The rows below are not one equal call each, so the budget does not judge them.

| Warm, fixture | Backend calls | scia p50 / p95, ms | lspctl p50 / p95, ms | p95 difference, ms |
|---|---|---|---|---|
| `version`: the process alone | 0 and 0 | 0.7 to 0.8 / 1.0 to 1.1 | 1.1 to 1.2 / 1.4 to 1.7 | −0.7 to −0.4 |
| `outline` and `document-symbols` | 1 and 1 | 3.8 to 4.1 / 4.6 to 5.1 | 4.1 to 4.5 / 5.0 to 5.9 | −0.7 to −0.2 |
| `refs --file` and `references` | 2 and 1 | 6.3 to 6.6 / 7.2 to 8.0 | 4.0 to 4.3 / 4.7 to 5.4 | 2.6 to 3.0 |
| `find` and `workspace-symbols` | 4 and 1 | 9.9 to 10.3 / 11.4 to 13.2 | 3.9 to 4.2 / 4.8 to 5.6 | 6.7 to 7.6 |

A round trip costs 2 to 3 ms, and that is nearly all scia adds. A name without `--file` costs three of them before the
file is even read: whether the server is idle, which server it is, and the search. `inspect` with source, references and
diagnostics makes 4 calls with `--file` and 6 without.

## Several clients

| `find`, 100 commands from each client | p50, ms | p95, ms | p99, ms | Failures |
|---|---|---|---|---|
| 1 client | 9.5 to 10.4 | 10.8 to 12.4 | 11.3 to 16.6 | 0 |
| 4 clients, one workspace | 12.4 to 13.0 | 13.8 to 14.6 | 14.7 to 15.2 | 0 |
| 8 clients, one workspace | 15.4 to 17.3 | 17.9 to 27.0 | 26.3 to 35.6 | 0 |
| 4 clients in 4 worktrees of one repository, cold start included | 12.1 to 12.8 | 13.9 to 14.9 | 15.9 to 17.3 | 0 |

- An answer that differs from the expected one counts as a failure. In the worktrees each client got only the symbol
  that exists in its own; there were 4 Owners with one language server each.
- The tail with 8 clients is not stable. Seven earlier runs, on the lspctl revision pinned before (`fa2ed6c`), gave a
  p95 between 22 and 135 ms, in bursts that hit all clients at once. Whether the machine or the backend caused them is not
  known, nor whether the new revision ended them.

Memory of the processes behind scia, once each:

| | Owner | rust-analyzer | its two macro servers |
|---|---|---|---|
| fixture | 11 MiB | 661 to 692 MiB | 27 MiB each |
| clone | 12 to 13 MiB | 1.5 GiB | 48 and 33 MiB |

## A larger workspace

Starting is rust-analyzer's work: loading the crates, building their scripts, indexing.

| Clone | |
|---|---|
| no Owner to the complete `find`, nothing built yet | 5.6 to 6.1 s |
| the same with the build scripts already built | 3.1 to 6.3 s |
| the first `refs` after that | 0.8 to 1.5 s |
| the same start on the fixture | 1.5 to 1.9 s |

| Warm, clone | Backend calls | p50, ms | p95, ms |
|---|---|---|---|
| `find ContractFailure` | 4 | 12.3 to 13.7 | 15.2, 18.7 and 82.2 |
| `read ContractFailure` | 4 | 11.7 to 12.9 | 13.2 to 14.9 |
| `refs ContractFailure` | 5 | 24.1 to 25.6 | 27.6 to 31.0 |
| `inspect ContractFailure --source --refs 20 --diagnostics` | 6 | 30.0 to 32.1 | 34.2 to 56.9 |

## What an agent reads

To find a definition, read it and list its first 50 uses, in bytes of output. There is no tokenizer in this, and no
prompt or tool description.

| | Calls | Fixture | Clone |
|---|---|---|---|
| lspctl | 4 | 4538 | 10 882 to 11 498 |
| scia, JSON | 3 | 1931 | 5905 |
| scia, `--format compact` | 3 | 405 | 2095 |
| `scia inspect`, JSON | 1 | 986 | 5279 |
| `scia inspect`, compact | 1 | 353 | 2082 |

The commands on the fixture; on the clone the name is `ContractFailure`:

```bash
lspctl workspace-symbols --query create
lspctl definition --file src/service.rs --line 7 --column 11      # gives the lines of the whole definition
sed -n 8,11p src/service.rs
lspctl references --file src/service.rs --line 7 --column 11 --include-declaration false --limit 50

scia find create
scia read UserService/create
scia refs UserService/create --limit 50

scia inspect UserService/create --source --refs 50
```

`inspect` needs the name to be known already, so it replaces the chain only then.

The answers of lspctl also list every open document with its digest, which is why their size grows with the session.

## Limits

- One machine under load, one language server, one language. The clone has 27 500 lines of Rust; Tokio, RMPX and a Rust and
  Svelte repository, which the specification names, were not measured.
- Peak memory comes from the kernel's account of the ended process. The largest of five runs counts.
- Processor use of the Owner and the server, and the time a request waits in the Owner's queue, were not measured
  apart; the latency under 4 and 8 clients contains the queue.

## Agents with scia, lspctl and Serena

45 runs of Claude Code (Opus 5.5, medium effort) on 2026-12-25: three tasks, three tools, five runs each, every run in a
fresh copy of lspctl with a cold language server. The three tools ran side by side, so they shared the load of the
machine, an average of 60 to 160. A script judged each result. Prompts and every run are in
[agent-comparison.json](agent-comparison.json).

| Tool | How it was given |
|---|---|
| scia, lspctl | the command and its own skill |
| Serena 2.1.0 | language server mode, its classic tools, its context for Claude Code, and the system prompt it prints for Claude Code. Its default interface for this agent, the REPL, was not measured |

Medians; the range is the fastest and the slowest of the five.

| Task | Tool | Right | Seconds | Tool calls | Input tokens | Cost |
|---|---|---|---|---|---|---|
| find the calls of two methods of the same name | scia | 5 of 5 | 18.7 (17 to 25) | 4 | 93 000 | $0.12 |
| | lspctl | 5 of 5 | 25.8 (17 to 54) | 5 | 120 000 | $0.15 |
| | Serena | 5 of 5 | 22.0 (17 to 29) | 5 | 91 000 | $0.16 |
| rename one of three functions of the same name | scia | 5 of 5 | 20.1 (16 to 28) | 4 | 96 000 | $0.12 |
| | lspctl | 5 of 5 | 44.5 (27 to 52) | 7 | 165 000 | $0.17 |
| | Serena | 5 of 5 | 26.4 (21 to 30) | 6 | 137 000 | $0.16 |
| change one function | scia | 5 of 5 | 21.9 (20 to 32) | 4 | 99 000 | $0.13 |
| | lspctl | 5 of 5 | 20.6 (18 to 34) | 6 | 118 000 | $0.14 |
| | Serena | 5 of 5 | **15.6** (15 to 27) | 4 | **86 000** | $0.13 |
| all 15 | scia | 15 of 15 | 21.1 | 4 | 96 000 | $0.12 |
| | lspctl | 15 of 15 | 26.5 | 6 | 139 000 | $0.15 |
| | Serena | 15 of 15 | 21.5 | 5 | 109 000 | $0.15 |

- **Wall time no worse than Serena's: met over all runs, by 2%, which is within the noise.** The target of 15% faster is not
  reached. scia was ahead in the rename and the search, and 6 seconds behind in the change of one function.
- **Context no more than Serena's: met over all runs, by 12%.** In two of the three tasks scia used slightly more. Part of
  Serena's tokens is the system prompt above.
- Input tokens count every turn again, cached or not. The output of the tools alone was larger with scia, 5.7 KB against
  3.7 KB, because it includes the skill.
- The agents with lspctl lost time to a language server that had not finished its index: they slept, or asked again.
- One run with Serena used only text search.
- **Text search does these tasks as well.** In four trials, one or two per task, Serena failed to start and the agent went on
  with `grep`, `sed` and ordinary edits: all four were right, in 15 to 19 seconds. They are too few to rank, but nothing here
  shows that a semantic tool pays off on tasks of this size.
- Five runs of three small tasks, one model and one crate are a first indication, not a statistic.
- **The MVP rests on these three tasks**, as the owner decided on 2026-12-25. The specification also names the navigation of
  traits, insertions, the refusal of a stale edit and a repair after a diagnostic; nothing here speaks for them, nor for the
  memory and processor use of the agents.

## Agents with scia and without, on a large workspace

30 runs of the same agent on 2026-12-25: three tasks on the sources of rust-analyzer (587 000 lines), five runs with scia and
five without, one of each side by side, at a load average of 110 to 350. The names are common ones on purpose, so this is the
ground a semantic tool is made for. The compiler gave the right answers: the method was marked deprecated, and each warning is
a use. Without scia the agent had text search, its editor and `cargo check`, and no language server: rust-analyzer was hidden,
since in trials the agent found one and wrote a client for it. Neither side was to build the workspace's own programs.

| Task | | Right | Seconds | Tool calls | Input tokens | Cost |
|---|---|---|---|---|---|---|
| list the 147 uses in 62 files of one of 36 methods `krate` | scia | 5 of 5 | **65** (50 to 82) | 11 | **284 000** | **$0.23** |
| | without | 3 of 5 | 210 (106 to 229) | 24 | 1 251 000 | $1.15 |
| rename one of 62 methods `ty`, 28 uses in 18 files | scia | 5 of 5 | 62 (49 to 94) | 7 | 207 000 | $0.16 |
| | without | 5 of 5 | 71 (38 to 91) | 8 | 194 000 | $0.16 |
| give a method one more parameter, 50 callers in 39 files | scia | 5 of 5 | 64 (48 to 91) | 10 | 275 000 | $0.19 |
| | without | 5 of 5 | **53** (48 to 87) | 9 | **176 000** | **$0.13** |

- **Finding every use of a common name is where scia pays off**: faster and cheaper in each of the five pairs, 3 times and
  5 times in the median, and always right. Of the two runs without it that failed, one missed a use, and one had the right
  answer but left a copy of the sources in the workspace.
- **A rename is a draw.** The agent without scia renames the definition and lets the compiler name the uses.
- **A new parameter goes better without scia**: the compiler lists every caller, and the agent with scia asks it anyway.
- So a compiler that reports every place is a good substitute. It helps only after a change that breaks the build: not to read
  code, not where the build is slow, and not in a language without such checks.
- Five runs, one model, one repository. The differences in the last two tasks are within what the runs vary among themselves.

### The same tasks after the changes these runs led to

The logs showed where the agents lost steps: a limit refused as too large, a name refused as ambiguous, uses counted by a
script, lines fetched with `sed`, and the first two steps spent on reading the skill. 30 more runs on the same day, model,
sources and prompts, with scia at `a1b7570`, at a load average of 20 to 140. "Skill" is as before; "block" is the text of
`scia skill install` in the project's CLAUDE.md, with no skill and no word about scia in the prompt.

| Task | | Right | Seconds | Tool calls | Input tokens | Cost |
|---|---|---|---|---|---|---|
| list the 147 uses | before | 5 of 5 | 65 (50 to 82) | 11 | 284 000 | $0.23 |
| | skill | 5 of 5 | **30** (29 to 32) | 3 | 83 000 | **$0.08** |
| | block | 5 of 5 | 33 (30 to 38) | 3 | 86 000 | $0.12 |
| rename, 28 uses | before | 5 of 5 | 62 (49 to 94) | 7 | 207 000 | $0.16 |
| | skill | 5 of 5 | 32 (29 to 41) | 5 | 125 000 | $0.07 |
| | block | 5 of 5 | **29** (27 to 38) | 4 | **103 000** | $0.07 |
| one more parameter, 50 callers | before | 5 of 5 | 64 (48 to 91) | 10 | 275 000 | $0.19 |
| | skill | 5 of 5 | 44 (40 to 50) | 7 | 160 000 | $0.12 |
| | block | 5 of 5 | 44 (39 to 51) | 7 | **154 000** | $0.12 |

- **Input tokens fell by 40 to 70% and the cost by a third to two thirds.** The seconds are not comparable as strictly: the
  machine was less busy.
- **The block does as well as the skill, and needs no hint in the prompt.** It saves the step that loads the skill, and is
  paid for in every session, also in one that never needs scia. The two cost the same but for the first task, where agents
  with the block looked at the list before they counted.
- Against the agent without scia, above, the rename is no longer a draw ($0.07 against $0.16), and the new parameter is one
  now ($0.12 against $0.13). Those runs were not repeated.
- **The changes were made for these three tasks**, so other tasks will gain less. `refs --count` nearly is the answer to the
  first one.
- The runs came before `--count` took a `--limit` beside it (2 of the 30 lost a step there), and before the texts told of
  `--max-output-bytes`.

### Six other tasks, and a second round of changes

The tasks above had shaped the changes, so six others were run on the same day, model and sources, three runs each, with
scia before this round (`1412660`), after it, and without scia. Load average 30 to 180, so the seconds say little. "After"
is `7608318`; the first task and the last were not run again on it, and are of `c98f687`, the commit before. Medians.

| Task | | Right | Tool calls | Input tokens | Cost |
|---|---|---|---|---|---|
| list the functions that call one of many methods `parent`, its file named | without | 3 of 3 | 6 | 152 000 | $0.14 |
| | block, before and after | 2 of 3, 3 of 3 | 3, **2** | 81 000, **58 000** | $0.10, **$0.05** |
| | skill, before and after | 3 of 3, 3 of 3 | 4, 3 | 101 000, 80 000 | $0.06, $0.06 |
| the same, no file named | without | 2 of 3 | 5 | 129 000 | $0.16 |
| | block, before and after | **1 of 3**, 3 of 3 | 3, 3 | 81 000, **78 000** | $0.09, $0.06 |
| | skill, before and after | 3 of 3, 3 of 3 | 4, 3 | 101 000, 80 000 | $0.07, **$0.05** |
| rename a method of a trait, its file named | without | 3 of 3 | 9 | 227 000 | $0.15 |
| | block, before and after | 3 of 3, 3 of 3 | 6, **3** | 148 000, **86 000** | $0.11, **$0.08** |
| | skill, before and after | 3 of 3, 3 of 3 | 6, 5 | 154 000, 131 000 | $0.11, $0.09 |
| the same, no file named | without | 3 of 3 | 6 | 147 000 | $0.15 |
| | block, before and after | 3 of 3, 3 of 3 | 4, 4 | **103 000**, 109 000 | $0.09, $0.09 |
| | skill, before and after | 3 of 3, 3 of 3 | 5, 5 | 128 000, 132 000 | $0.09, **$0.08** |
| which of eight methods are unused | without | 3 of 3 | 7 | 166 000 | $0.13 |
| | block, before and after | 3 of 3, 3 of 3 | 3, 4 | **84 000**, 103 000 | $0.09, $0.10 |
| | skill, before and after | 3 of 3, 3 of 3 | 4, 4 | 102 000, 105 000 | $0.09, **$0.08** |
| text: change a message (a control: no work for scia) | without | 3 of 3 | 6 | **94 000** | $0.06 |
| | block, before and after | 3 of 3, 3 of 3 | 5, 5 | 96 000, 97 000 | $0.06, $0.06 |
| | skill, before and after | 3 of 3, 3 of 3 | 6, 6 | 121 000, 122 000 | $0.06, $0.06 |

- **Where scia has work to do, it costs about half of what the agent pays without it**, on tasks that it was not tuned for
  before. The three wrong lists before this round came from scripts that looked for the function around a line, because the
  block did not say that `--group-by symbol` tells it.
- **All 138 runs with the versions of this round were right**, 54, 54 and 30 of them; before it 33 of 36, without scia 17
  of 18.
- **This round saved less than the one before**: three of the six tasks cost what they did.
- `Type/method` without a file used to be refused in a workspace of this size, because the server cuts its list; now it
  is found.
- **A warning at the end is not read.** In 21 of 36 runs the agent read a rename through `head`, and in 15 it fetched the
  warnings in a further step. They stand first now, and none of 18 runs took that step.
- The skill costs one more step than the block, to load it, also where scia has no work.
- Three runs of each kind tell a wrong answer from a right one, and not $0.08 from $0.09.

### Tasks with uses that the server leaves out

A small type was planted in the same workspace. Six of its ten methods are used only where the server does not look:
behind `cfg(windows)`, behind a feature, in a doctest, in `quote!`, and in macro bodies, once through another name of the
type. Five tasks: list the unused methods, delete them, rename two others, and add a parameter to one. A right answer keeps the
build of every platform and feature, and the doctests. Load average 40 to 170. Before is `07d864b`, after is `42b77da`.

| Right answers | Claude Opus 5.5 | Claude Haiku 5.5 | Together |
|---|---|---|---|
| without scia | 20 of 20 | 78 of 80 | 98 of 100 |
| skill, before and after | 19, **20** of 20 | 74, **80** of 80 | 93, **100** of 100 |
| block, before and after | 19, **20** of 20 | 74, **79** of 80 | 93, **99** of 100 |

- **Before this change scia made agents wrong more often than no scia did.** It said "0 references" of a method that is used,
  and some took its word: 14 of 200 answers were wrong. Seven called a used method unused, five deleted one, one missed an
  unused method, and one left callers behind.
- **After it 1 of 200 was wrong** (the difference is no chance: p below 0.001). There the agent saw the line, in a macro's body,
  and wrongly held that nothing calls the macro.
- **That scia now beats an agent with `rg` is not shown**: 199 of 200 against 98 of 100 may be chance (p = 0.26). These tasks are
  the ones where text search is at its best, because the names are few and rare.
- Cost with Opus: $0.16 with the skill, $0.19 with the block and without scia; 63, 62 and 45 seconds.
- An easier variant, where every variable was called `gauge`, told nothing apart: 30 of 30 right with the skill, the block
  and without, on the version before.
- Four of the earlier tasks, two runs each with the block and with the skill, were right on the new version too, 16 of 16.

## One search in several projects

Preliminary: 40 warm runs one after another on 2026-12-25, on a machine with a load average of 80, so only the comparison
counts. Four crates of 40 functions each, `find create`, release build.

| | p50 | p95 |
|---|---|---|
| one `find` with four `--workspace` | 32 ms | 36 ms |
| four `find`, one after another | 50 ms | 54 ms |

Peak memory was not measured, and neither was another number of workspaces at a time than two.

## Two agents at once in two worktrees

Two Claude Code agents (claude-opus-5-5, medium effort) started at the same moment in two git worktrees of the lspctl
repository, with one scia, one configuration, one state directory and no `lspctl` in `PATH`. Each renamed the same
function, to a name of its own, and wrote a doc comment on it. One run, to see that it works, not to compare anything.

| | Worktree a | Worktree b |
|---|---|---|
| Result | right, `cargo check --tests` passes | the same |
| The other agent's name or comment in it | none | none |
| Turns, seconds, cost | 9, 22 s, $0.13 | 9, 24 s, $0.13 |

Each worktree had an Owner of its own. A preview made in b and applied from a was refused (`mutation_refused`, exit
code 5), and nothing was written.

The same with two OpenCode agents (qwen3.8-flash-next), again one run: both right within 38 s, with nothing of the other
one in either worktree. One wrote the doc comment with `scia insert`, the other with an ordinary edit.

## After the fixes and the simplification of 2026-12-25

The same program on the commit before (`ab40dd8`) and after (`38782c6`) the changes found by the
[CodeScout cases](reuse-codescout.md), in turn, two runs each. The load average was between 178 and 292 on 48 threads,
from other work, so **the p95 of these runs prove nothing, and the budgets were not checked again**; they are not in
`performance.json`.

| | Before | After |
|---|---|---|
| Calls and bytes of `find`, `read`, `refs` and of `inspect`, both workspaces, both formats | | the same to the byte |
| Peak memory of one command, MiB | 8.1 to 18.6 | 8.1 to 18.8 |
| Median of the paired differences to lspctl, one equal call, ms | 1.1, -0.5 | -0.3, -0.2 |
| The same for `refs` on the fixture, ms | 4.3, 2.5 | 3.2, 2.8 |
| The same for an outline of 1000 symbols, ms | 2.6, 2.8 | 2.5, 2.8 |
| Failures of parallel clients | 0 | 0 |

## Not run

| | Why |
|---|---|
| Other models, agents and languages; lspctl and Serena on the large workspace | outside the agreed runs |
| Memory and processor use during the agent runs | not recorded |

The target of 20% less context than lspctl for find, read and refs is reached in bytes: 46 to 57% less as JSON, 81 to 91%
less in the compact form.
