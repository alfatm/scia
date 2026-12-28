#!/usr/bin/env python3
"""Runs Claude Code or OpenCode with `scia mcp` on tasks with a known answer, and judges each answer. With Claude Code every
run is paid for.

    agents.py --work DIR --repo rust-analyzer=CLONE --scia old=/path/scia --scia new=/path/scia \\
        --model claude-haiku-5-5 --tasks h1,h7,h9 --runs 1-5 --stop-at 2 --out runs.jsonl

The prompts and the answers of the tasks `h…` are in ../agent-comparison.json, those of `n…` in unseen-tasks.json, those of
`p…` in paged-tasks.json, those of `b…` in bevy-tasks.json, those of `m…` in mixed-tasks.json, those of `c…` in
chained-tasks.json, the right changes in agents/. A clone must hold the commit of its
repository in REPOS. Each run has a copy of the sources, a cold language server and a state directory of its own; the user's
settings, memory and other MCP servers are left out. `--scia none=` is the same agent without scia. `RUSTUP_TOOLCHAIN` must be the toolchain that
`rustc` in PATH belongs to, or unset: rust-analyzer cannot load the proc macros that another one has built, and then knows
less. The variants run in a random order, `--jobs` at a time. After `--minutes` no run is started; the same command goes on with
what `--out` does not hold yet. `--hint NAME` gives the variant of that name the hook that `scia setup` installs, `--note NAME=FILE` the text of the
file behind the question.
A model with a slash, `--model PROVIDER/MODEL`, is run by OpenCode, which takes from the user's configuration its provider and
nothing else.
"""
import argparse, json, os, random, re, shutil, subprocess, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHANGES = ("h6", "h8", "n4", "n6")  # Judged by the sources and not by the answer.
RULES = "\nDo not build or run the programs of this workspace, only check them. Work only in the current directory. Do not commit."
SCIA = "mcp__scia__"
HINT = "The scia tool `"
# What would reach outside of the task, or needs a person.
CLOSED = ("webfetch", "websearch", "subagent", "skill", "question", "automation", "generate_image", "generate_video")

recorded = json.loads((HERE.parent / "agent-comparison.json").read_text())
unseen = json.loads((HERE / "unseen-tasks.json").read_text())
TASKS = {**recorded["large"]["scenarios"], **recorded["largeSecondCycle"]["scenarios"]}
TASKS = {name: {**TASKS[name], "repo": "rust-analyzer"} for name in ("h1", "h4", "h6", "h7", "h8", "h9")} | unseen["tasks"]
bevy = json.loads((HERE / "bevy-tasks.json").read_text())
for name in ("paged", "mixed", "chained"):
    TASKS |= json.loads((HERE / f"{name}-tasks.json").read_text())["tasks"]
TASKS |= bevy["tasks"]
CHECK = ["cargo", "check", "--workspace", "--tests"]
REPOS = {"rust-analyzer": {"commit": "d62a2bf7df6be6a5af200f49a30055429cce1989", "prepare": [CHECK]}, **unseen["repos"], **bevy["repos"]}


def sh(*command, cwd=None):
    return subprocess.run(command, cwd=cwd, check=True, capture_output=True, text=True).stdout


def prepare(work, clones, tasks):
    for name in {TASKS[task]["repo"] for task in tasks}:
        template = work / f"template-{name}"
        if not template.exists():
            # Under its own name only when it is whole.
            unready = work / f"unready-{name}"
            shutil.rmtree(unready, ignore_errors=True)
            sh("git", "clone", "-q", "--no-hardlinks", clones[name], str(unready))
            sh("git", "checkout", "-q", REPOS[name]["commit"], cwd=unready)
            for command in REPOS[name]["prepare"]:
                sh(*command, cwd=unready)
            unready.rename(template)
    for task in set(CHANGES) & set(tasks):
        right = work / f"right-{task}"
        if not right.exists():
            sh("git", "clone", "-q", str(work / f"template-{TASKS[task]['repo']}"), str(right))
            sh("git", "apply", str(HERE / "agents" / f"{task}.patch"), cwd=right)


def changed(directory):
    lines = sh("git", "status", "--porcelain", "-uall", cwd=directory).splitlines()
    return {line[3:] for line in lines}


def code(path, comments):
    """Without white space and commas; without `comments` also without these, but with the expectations of tests, which are
    `//^^^ error: …`."""
    if not path.exists():
        return None
    lines = [line for line in path.read_text().splitlines() if comments or not re.match(r"\s*//(?!\^)", line)]
    return re.sub(r"[\s,]", "", "\n".join(lines))


def pairs(answer):
    if isinstance(answer, list):
        return set(answer)
    every = ((file, value) for file, values in answer.items() for value in (values if isinstance(values, list) else [values]))
    return set(every)


def judge(work, task, directory, answer):
    files = changed(directory)
    if task in CHANGES:
        right = work / f"right-{task}"
        # The prompts of `n…` say that comments stay as they are.
        comments = task.startswith("n")
        wrong = sorted(f for f in files | changed(right) if code(directory / f, comments) != code(right / f, comments))
        return not wrong, f"differs: {wrong}" if wrong else ""
    if files:
        return False, f"left changes: {sorted(files)}"
    # Of any language, or the end of a block of code would be taken for the start of the next one.
    blocks = re.findall(r"^[ \t]*```[^\n]*\n(.*?)^[ \t]*```", answer, re.S | re.M)
    try:
        got = pairs(json.loads(blocks[-1]))
    except (IndexError, ValueError, AttributeError, TypeError) as error:
        return False, f"no readable answer: {error}"
    want = pairs(TASKS[task]["expected"])
    return got == want, "" if got == want else f"missing {sorted(want - got)} extra {sorted(got - want)}"


def events_of(log):
    for line in log.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict):
            yield event


def read_opencode(log):
    """The same as `read` gives, in its form. OpenCode counts what it has read from a cache apart."""
    calls, results, end, text = {}, {}, {}, []
    usage = {"input_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 0}
    for event in events_of(log):
        part = event.get("part") or {}
        if event["type"] == "tool_use":
            state = part.get("state") or {}
            name = part["tool"]
            name = SCIA + name.removeprefix("scia_") if name.startswith("scia_") else name
            calls[part["id"]] = {"name": name, "input": state.get("input")}
            results[part["id"]] = {"content": state.get("output") or state.get("error") or "",
                "is_error": state.get("status") == "error"}
        elif event["type"] == "text":
            text.append(part.get("text") or "")
        elif event["type"] == "step_start":
            text = []
        elif event["type"] == "step_finish":
            tokens = part.get("tokens") or {}
            cache = tokens.get("cache") or {}
            usage["input_tokens"] += tokens.get("input") or 0
            usage["cache_read_input_tokens"] += cache.get("read") or 0
            usage["cache_creation_input_tokens"] += cache.get("write") or 0
            usage["output_tokens"] += (tokens.get("output") or 0) + (tokens.get("reasoning") or 0)
            end = {"subtype": part.get("reason")}
        elif event["type"] == "error":
            end = {"subtype": "error"}
    return calls, results, end | {"usage": usage, "result": "".join(text)}


def read(log):
    """The calls, their results, and the last event."""
    calls, results, end = {}, {}, {}
    for event in events_of(log):
        end = event if event.get("type") == "result" else end
        message = event.get("message")
        for part in (message.get("content") or []) if isinstance(message, dict) else []:
            if isinstance(part, dict) and part.get("type") == "tool_use":
                calls[part["id"]] = part
            elif isinstance(part, dict) and part.get("type") == "tool_result":
                results[part["tool_use_id"]] = part
    return calls, results, end


def scia_calls(calls):
    """How often each tool of scia is called; in the code that OpenCode runs, as often as it stands there; in a shell as
    `shell refs`."""
    found = [call["name"].removeprefix(SCIA) for call in calls.values() if call["name"].startswith(SCIA)]
    for call in calls.values():
        if call["name"] == "execute":
            code = (call.get("input") or {}).get("code") or ""
            # As `tools.scia.refs(`, `tools["scia"].refs(`, `tools["scia"]["refs"](` or `tools["scia.refs"](`.
            code = re.sub(r"""["'\]]""", "", code).replace("[", ".")
            found += re.findall(r"tools\.scia\.(\w+)\(", code)
        elif call["name"] in ("Bash", "shell"):
            command = (call.get("input") or {}).get("command") or ""
            found += [f"shell {name}" for name in re.findall(r"(?:^|[;&|(\n]) *scia (\w+)", command)]
    return {tool: found.count(tool) for tool in sorted(set(found))}


def refusals(calls, results):
    found = []
    for id, result in results.items():
        tool = calls.get(id, {}).get("name", "")
        # OpenCode calls the tools of a server in code, whose failure is only text.
        failed = tool == "execute" and result["content"].removeprefix("Error: ").startswith("error ")
        if failed or result.get("is_error") and tool.startswith(SCIA):
            text = result["content"]
            text = text if isinstance(text, str) else " ".join(part.get("text", "") for part in text)
            found.append(f"{tool.removeprefix(SCIA)}: {text[:160]}")
    return found


class Bench:
    def __init__(self, given):
        self.given, self.spent, self.lock = given, 0.0, threading.Lock()
        self.until = time.time() + given.minutes * 60
        self.logs = given.work / "logs"
        self.logs.mkdir(parents=True, exist_ok=True)

    def run(self, task, arm, scia, number):
        given = self.given
        with self.lock:
            if self.spent >= given.stop_at or time.time() >= self.until:
                return
        name = f"{given.model.replace('/', '-')}-{task}-{arm}-{number}"
        directory, state = given.work / "runs" / name, given.work / "runs" / f"{name}.state"
        state.mkdir(parents=True)
        sh("cp", "-a", str(given.work / f"template-{TASKS[task]['repo']}"), str(directory))
        # A wrapper, so that what the agent types in a shell has the same version and state as its tools.
        path = state / "bin"
        path.mkdir()
        wrapper = path / "scia"
        # These would write into the user's own settings.
        closed = 'case "$1 $2" in setup*|"mcp install"*|"skill install"*) echo "not in this benchmark" >&2; exit 1;; esac'
        run = f'{closed}\nexport XDG_STATE_HOME="{state}"\nexec "{scia}" "$@"' if scia else "echo scia: not found >&2; exit 127"
        wrapper.write_text(f"#!/bin/sh\n{run}\n")
        wrapper.chmod(0o755)
        hidden = ("CLAUDE", "T3", "ENABLE_TOOL_SEARCH")
        env = {key: value for key, value in os.environ.items() if not key.startswith(hidden)}
        env["PATH"] = f"{path}:{env['PATH']}"
        servers = {"mcpServers": {"scia": {"command": str(wrapper), "args": ["mcp"]}} if scia else {}}
        prompt = TASKS[task]["prompt"] + RULES + given.notes.get(arm, "")
        command = ["claude", "-p", prompt, "--model", given.model, "--effort", "medium",
            "--output-format", "stream-json", "--verbose", "--include-hook-events", "--no-session-persistence", "--setting-sources", "",
            "--strict-mcp-config", "--mcp-config", json.dumps(servers), "--max-budget-usd", str(given.run_budget),
            "--permission-mode", "acceptEdits", "--allowedTools", "Bash,Read,Edit,Write,Grep,Glob,ToolSearch,mcp__scia",
            "--disallowedTools", "Agent,Task,Workflow,WebFetch,WebSearch,Skill"]
        if arm in given.hint:
            command += ["--plugin-dir", str(HERE.parent.parent / "assets/claude-hint")]
        reader = read
        if "/" in given.model:
            reader, command = read_opencode, self.opencode(prompt, scia and wrapper, directory, state, env)
            if arm in given.hint:
                plugin = state / "opencode/config/opencode/plugins/scia-hint"
                plugin.mkdir(parents=True)
                shutil.copy(HERE.parent.parent / "assets/opencode-hint/server.js", plugin)
        load, began = os.getloadavg()[0], time.time()
        log = self.logs / f"{name}.jsonl"
        with open(log, "w") as output:
            try:
                subprocess.run(command, cwd=directory, env=env, stdin=subprocess.DEVNULL, stdout=output, timeout=900)
            except subprocess.TimeoutExpired:
                pass
        seconds = round(time.time() - began, 1)
        calls, results, end = reader(log.read_text())
        ok, why = judge(given.work, task, directory, end.get("result") or "")
        tools = {}
        for call in calls.values():
            tools[call["name"]] = tools.get(call["name"], 0) + 1
        usage = end.get("usage") or {}
        read_from = ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")
        row = {"model": given.model, "scenario": task, "arm": arm, "run": number, "ok": ok, "why": why,
            "end": end.get("subtype", "timeout"), "seconds": seconds, "load": round(load), "cost": end.get("total_cost_usd") or 0,
            "inputTokens": sum(usage.get(key) or 0 for key in read_from), "outputTokens": usage.get("output_tokens"),
            "toolCalls": len(calls), "hints": sum(HINT in line for line in log.read_text().splitlines()), "tools": tools, "sciaCalls": scia_calls(calls), "refusals": refusals(calls, results)}
        with self.lock:
            self.spent += row["cost"]
            with open(given.out, "a") as out:
                out.write(json.dumps(row, ensure_ascii=False) + "\n")
            print(name, "right" if ok else f"WRONG {why[:200]}", f"{seconds} s", f"${self.spent:.2f} so far", flush=True)
        self.clean(directory, wrapper, env)

    def opencode(self, prompt, wrapper, workspace, state, env):
        """The command, for an OpenCode that finds nothing of the user's but the provider of the model."""
        own = json.loads((Path.home() / ".config/opencode/opencode.json").read_text())
        provider = self.given.model.split("/", 1)[0]
        servers = {"scia": {"type": "local", "command": [str(wrapper), "mcp"]}} if wrapper else {}
        if servers and self.given.direct:
            # Else the model calls the tools only in code of its own, which Claude Code does not offer.
            servers["scia"]["codemode"] = False
        rules = [{"action": tool, "resource": "*", "effect": "deny"} for tool in CLOSED]
        config = {"providers": {provider: own["providers"][provider]}, "mcp": {"servers": servers}, "permissions": rules,
            "share": "disabled", "autoupdate": False}
        for kind in ("CONFIG", "DATA", "STATE", "CACHE"):
            env[f"XDG_{kind}_HOME"] = str(state / "opencode" / kind.lower())
        env["OPENCODE_DISABLE_CLAUDE_CODE"] = "1"
        # It works in this directory, whatever the one is that it was started in.
        env["PWD"] = str(workspace)
        env["TMPDIR"] = str(state / "tmp")
        (state / "tmp").mkdir()
        directory = state / "opencode/config/opencode"
        directory.mkdir(parents=True)
        # The language servers that `scia setup` has configured.
        shutil.copytree(Path.home() / ".config/lspctl", directory.parent / "lspctl")
        (directory / "opencode.json").write_text(json.dumps(config))
        return ["opencode", "run", "--standalone", "--auto", "--format", "json", "--model", self.given.model,
            prompt]

    def clean(self, directory, wrapper, env):
        """A repository may have several languages, as rust-analyzer has with its editor plugin."""
        for server in ("rust", "typescript", "svelte"):
            stop = [str(wrapper), "backend", "session", "stop", "--workspace", str(directory), "--server", server]
            subprocess.run(stop, env=env, capture_output=True)
        # What the server has started may still be writing.
        shutil.rmtree(directory, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--work", type=lambda path: Path(path).resolve(), required=True)
    parser.add_argument("--repo", action="append", required=True, metavar="NAME=CLONE")
    parser.add_argument("--scia", action="append", required=True, metavar="NAME=PATH")
    parser.add_argument("--hint", action="append", default=[], metavar="NAME")
    parser.add_argument("--note", action="append", default=[], metavar="NAME=FILE")
    parser.add_argument("--model", required=True)
    parser.add_argument("--direct", action="store_true", help="OpenCode gives the model each tool by itself, as Claude Code does")
    parser.add_argument("--tasks", default=",".join(TASKS))
    parser.add_argument("--runs", default="1-5")
    parser.add_argument("--stop-at", type=float, required=True, help="dollars, after which no run is started")
    parser.add_argument("--minutes", type=float, default=10, help="after which no run is started")
    parser.add_argument("--jobs", type=int, default=1, help="runs at a time")
    parser.add_argument("--run-budget", type=float, default=0.5, help="dollars for one run")
    parser.add_argument("--out", type=Path, required=True)
    given = parser.parse_args()
    given.work.mkdir(parents=True, exist_ok=True)
    notes = (note.split("=", 1) for note in given.note)
    given.notes = {arm: "\n\n" + Path(path).read_text() for arm, path in notes}
    tasks = given.tasks.split(",")
    prepare(given.work, dict(clone.split("=", 1) for clone in given.repo), tasks)
    bench = Bench(given)
    first, last = map(int, given.runs.split("-"))
    arms = [arm.split("=", 1) for arm in given.scia]
    rows = map(json.loads, given.out.read_text().splitlines()) if given.out.exists() else []
    done = {(row["model"], row["scenario"], row["arm"], row["run"]) for row in rows}
    with ThreadPoolExecutor(given.jobs) as pool:
        waiting = []
        for number in range(first, last + 1):
            block = [(task, arm, path and Path(path).resolve(), number) for task in tasks for arm, path in arms
                if (given.model, task, arm, number) not in done]
            random.shuffle(block)
            waiting += [pool.submit(bench.run, *job) for job in block]
        for run in waiting:
            run.result()


if __name__ == "__main__":
    main()
