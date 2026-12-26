#!/usr/bin/env python3
"""Runs Claude Code with `scia mcp` on tasks with a known answer, and judges each answer. Every run is paid for.

    agents.py --work DIR --repo rust-analyzer=CLONE --scia old=/path/scia --scia new=/path/scia \\
        --model claude-haiku-5-5 --tasks h1,h7,h9 --runs 1-5 --stop-at 2 --out runs.jsonl

The prompts and the answers of the tasks `h…` are in ../agent-comparison.json, those of `n…` in unseen-tasks.json, those of
`p…` in paged-tasks.json, the right changes in agents/. A clone must hold the commit of its repository in REPOS.
Each run has a copy of the sources, a cold language server and a state directory of its own; the user's settings, memory and
other MCP servers are left out. `--scia none=` is the same agent without scia. `RUSTUP_TOOLCHAIN` must be the toolchain that
`rustc` in PATH belongs to, or unset: rust-analyzer cannot load the proc macros that another one has built, and then knows
less. The variants run in a random order, three at a time.
"""
import argparse, json, os, random, re, shutil, subprocess, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHANGES = ("h6", "h8", "n4", "n6")  # Judged by the sources and not by the answer.
RULES = "\nDo not build or run the programs of this workspace, only check them. Work only in the current directory. Do not commit."
SCIA = "mcp__scia__"

recorded = json.loads((HERE.parent / "agent-comparison.json").read_text())
unseen = json.loads((HERE / "unseen-tasks.json").read_text())
TASKS = {**recorded["large"]["scenarios"], **recorded["largeSecondCycle"]["scenarios"]}
TASKS = {name: {**TASKS[name], "repo": "rust-analyzer"} for name in ("h1", "h4", "h6", "h7", "h8", "h9")} | unseen["tasks"]
TASKS |= json.loads((HERE / "paged-tasks.json").read_text())["tasks"]
CHECK = ["cargo", "check", "--workspace", "--tests"]
REPOS = {"rust-analyzer": {"commit": "d62a2bf7df6be6a5af200f49a30055429cce1989", "prepare": [CHECK]}, **unseen["repos"]}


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
    blocks = re.findall(r"```(?:json)?\s*\n(.*?)```", answer, re.S)
    try:
        got = pairs(json.loads(blocks[-1]))
    except (IndexError, ValueError, AttributeError, TypeError) as error:
        return False, f"no readable answer: {error}"
    want = pairs(TASKS[task]["expected"])
    return got == want, "" if got == want else f"missing {sorted(want - got)} extra {sorted(got - want)}"


def read(log):
    """The calls, their results, and the last event."""
    calls, results, end = {}, {}, {}
    for line in log.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        end = event if event.get("type") == "result" else end
        message = event.get("message")
        for part in (message.get("content") or []) if isinstance(message, dict) else []:
            if isinstance(part, dict) and part.get("type") == "tool_use":
                calls[part["id"]] = part
            elif isinstance(part, dict) and part.get("type") == "tool_result":
                results[part["tool_use_id"]] = part
    return calls, results, end


def refusals(calls, results):
    found = []
    for id, result in results.items():
        tool = calls.get(id, {}).get("name", "")
        if result.get("is_error") and tool.startswith(SCIA):
            text = result["content"]
            text = text if isinstance(text, str) else " ".join(part.get("text", "") for part in text)
            found.append(f"{tool.removeprefix(SCIA)}: {text[:160]}")
    return found


class Bench:
    def __init__(self, given):
        self.given, self.spent, self.lock = given, 0.0, threading.Lock()
        self.logs = given.work / "logs"
        self.logs.mkdir(parents=True, exist_ok=True)

    def run(self, task, arm, scia, number):
        given = self.given
        with self.lock:
            if self.spent >= given.stop_at:
                return
        name = f"{given.model}-{task}-{arm}-{number}"
        directory, state = given.work / "runs" / name, given.work / "runs" / f"{name}.state"
        state.mkdir(parents=True)
        sh("cp", "-a", str(given.work / f"template-{TASKS[task]['repo']}"), str(directory))
        # A wrapper, so that what the agent types in a shell has the same version and state as its tools.
        path = state / "bin"
        path.mkdir()
        wrapper = path / "scia"
        run = f'export XDG_STATE_HOME="{state}"\nexec "{scia}" "$@"' if scia else "echo scia: not found >&2; exit 127"
        wrapper.write_text(f"#!/bin/sh\n{run}\n")
        wrapper.chmod(0o755)
        hidden = ("CLAUDE", "T3", "ENABLE_TOOL_SEARCH")
        env = {key: value for key, value in os.environ.items() if not key.startswith(hidden)}
        env["PATH"] = f"{path}:{env['PATH']}"
        servers = {"mcpServers": {"scia": {"command": str(wrapper), "args": ["mcp"]}} if scia else {}}
        command = ["claude", "-p", TASKS[task]["prompt"] + RULES, "--model", given.model, "--effort", "medium",
            "--output-format", "stream-json", "--verbose", "--no-session-persistence", "--setting-sources", "",
            "--strict-mcp-config", "--mcp-config", json.dumps(servers), "--max-budget-usd", str(given.run_budget),
            "--permission-mode", "acceptEdits", "--allowedTools", "Bash,Read,Edit,Write,Grep,Glob,ToolSearch,mcp__scia",
            "--disallowedTools", "Agent,Task,Workflow,WebFetch,WebSearch,Skill"]
        load, began = os.getloadavg()[0], time.time()
        log = self.logs / f"{name}.jsonl"
        with open(log, "w") as output:
            try:
                subprocess.run(command, cwd=directory, env=env, stdin=subprocess.DEVNULL, stdout=output, timeout=900)
            except subprocess.TimeoutExpired:
                pass
        seconds = round(time.time() - began, 1)
        calls, results, end = read(log.read_text())
        ok, why = judge(given.work, task, directory, end.get("result") or "")
        tools = {}
        for call in calls.values():
            tools[call["name"]] = tools.get(call["name"], 0) + 1
        usage = end.get("usage") or {}
        read_from = ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")
        row = {"model": given.model, "scenario": task, "arm": arm, "run": number, "ok": ok, "why": why,
            "end": end.get("subtype", "timeout"), "seconds": seconds, "load": round(load), "cost": end.get("total_cost_usd") or 0,
            "inputTokens": sum(usage.get(key) or 0 for key in read_from), "outputTokens": usage.get("output_tokens"),
            "toolCalls": len(calls), "tools": tools, "refusals": refusals(calls, results)}
        self.clean(directory, wrapper, env)
        with self.lock:
            self.spent += row["cost"]
            with open(given.out, "a") as out:
                out.write(json.dumps(row, ensure_ascii=False) + "\n")
            print(name, "right" if ok else f"WRONG {why[:200]}", f"{seconds} s", f"${self.spent:.2f} so far", flush=True)

    def clean(self, directory, wrapper, env):
        """A repository may have several languages, as rust-analyzer has with its editor plugin."""
        for server in ("rust", "typescript", "svelte"):
            stop = [str(wrapper), "backend", "session", "stop", "--workspace", str(directory), "--server", server]
            subprocess.run(stop, env=env, capture_output=True)
        shutil.rmtree(directory)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--work", type=lambda path: Path(path).resolve(), required=True)
    parser.add_argument("--repo", action="append", required=True, metavar="NAME=CLONE")
    parser.add_argument("--scia", action="append", required=True, metavar="NAME=PATH")
    parser.add_argument("--model", required=True)
    parser.add_argument("--tasks", default=",".join(TASKS))
    parser.add_argument("--runs", default="1-5")
    parser.add_argument("--stop-at", type=float, required=True, help="dollars, after which no run is started")
    parser.add_argument("--run-budget", type=float, default=0.5, help="dollars for one run")
    parser.add_argument("--out", type=Path, required=True)
    given = parser.parse_args()
    given.work.mkdir(parents=True, exist_ok=True)
    tasks = given.tasks.split(",")
    prepare(given.work, dict(clone.split("=", 1) for clone in given.repo), tasks)
    bench = Bench(given)
    first, last = map(int, given.runs.split("-"))
    arms = [arm.split("=", 1) for arm in given.scia]
    with ThreadPoolExecutor(3) as pool:
        waiting = []
        for number in range(first, last + 1):
            block = [(task, arm, path and Path(path).resolve(), number) for task in tasks for arm, path in arms]
            random.shuffle(block)
            waiting += [pool.submit(bench.run, *job) for job in block]
        for run in waiting:
            run.result()


if __name__ == "__main__":
    main()
