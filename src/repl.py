# Runs the code of the tool `repl`. `scia mcp --repl` starts one of these for each session, sends it one JSON a line, and
# answers what the code asks of scia in between.
import ast
import collections
import faulthandler
import fcntl
import json
import linecache
import os
import pprint
import re
import signal
import sys
import tempfile
import threading
import time
import traceback
import types

# What the code runs in may take so long to stop after its time is over, then the whole process ends.
GRACE = 10
# How many of the notes above an answer are shown, and how long one may be.
NOTES, NOTE = 30, 400
# A line of a warning that names one of the source.
PLACE = re.compile(r"\s*(\S.*?):(\d+)  (.*)")
# How many lines the warning about uses that the server does not know has, and how many of them stand in such files.
FOREIGN = re.compile(r"(\d+) lines hold .* (\d+) of them, the last, in files that git leaves out;")
# The list that a loop over an answer goes through, the first that is there.
LISTS = ("items", "symbols", "files", "refs")
# What agents call a field of another name, when the answer has none of the first.
OTHERS = {"line": ("startLine",), "symbol": ("path",), "uses": ("items",)}
# The parts of an `inspect`, and what has the whole of each.
PARTS = {"source": "read", "refs": "refs", "diagnostics": "diagnostics"}
# Of no use to a reader of one line.
UNSHOWN = {"locator", "endLine", "endColumn", "startLine", "line", "column", "file", "path", "kind", "text", "symbol"}
UNSHOWN |= {"precision", "match", "schemaVersion"}


class SciaError(Exception):
    """scia has refused or failed; `code` names the reason, and `data` what it has besides."""

    def __init__(self, code, message, data=None):
        super().__init__(f"{code}: {message}")
        self.code, self.data = code, data


class OutOfTime(BaseException):
    """No `Exception`, so that code which goes on after any error does not go on after this one."""


class Source:
    """What an answer came from."""

    def __init__(self, label, workspace):
        self.label, self.workspace = label, workspace
        self.at = time.time()
        self.files = set()
        self.checked = state.moment()

    def check(self):
        """Tells, once in each later call and after each `apply`, when a file that the answer names has changed since."""
        if self.checked == state.moment():
            return
        self.checked = state.moment()
        for file in sorted(self.files):
            try:
                changed = os.stat(os.path.join(self.workspace, file)).st_mtime > self.at
            except OSError:
                changed = True
            if changed:
                note(f"{self.label} was answered before {file} was changed: ask again")
                return


class Node:
    """An object of an answer. Its fields are attributes and keys; a loop goes through the list it has."""

    __slots__ = ("_fields", "_schema", "_source")

    def __init__(self, fields, schema, source):
        self._fields, self._schema, self._source = fields, schema, source

    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        if name in self._fields:
            return self[name]
        known = fields_of(self._schema)
        other = next((other for other in OTHERS.get(name, ()) if other in self._fields), None)
        if name not in known and other:
            return self[other]
        # As the answer about several symbols has it, for each.
        if name not in known and name == "refs" and "total" in self._fields:
            return self
        if name not in known and name == "name" and "path" in self._fields:
            return self._fields["path"].rsplit("/", 1)[-1]
        if name not in known:
            raise AttributeError(f"there is no field {name!r}; there are: {', '.join(self._fields)}")
        # A flag that is not set, a name that this one does not have, or a list of another form of the answer.
        return None

    def __dir__(self):
        return [*self._fields, "get", "keys"]

    def __getitem__(self, key):
        if isinstance(key, (int, slice)):
            return list(self)[key]
        self._source.check()
        return wrap(self._fields[key], fields_of(self._schema).get(key, {}), self._source)

    def get(self, key, default=None):
        return self[key] if key in self._fields else default

    def keys(self):
        self._source.check()
        return self._fields.keys()

    def __contains__(self, key):
        return key in self._fields

    def __iter__(self):
        name = next((name for name in LISTS if name in self._fields), None)
        if name is None:
            raise TypeError(f"there is no list to go through; there are: {', '.join(self._fields)}")
        return iter(self[name])

    def __len__(self):
        return len(list(iter(self)))

    def __bool__(self):
        return len(self) > 0 if any(name in self._fields for name in LISTS) else True

    def __eq__(self, other):
        self._source.check()
        return self._fields == other._fields if isinstance(other, Node) else NotImplemented

    def __hash__(self):
        return hash(json.dumps(self._fields, sort_keys=True))

    def __repr__(self):
        self._source.check()
        return in_line(self._fields)

    def __str__(self):
        self._source.check()
        return in_full(self._fields) or "the server has nothing to say"


def as_json(_encoder, value):
    """So that `json.dumps` of the code takes an answer."""
    if not isinstance(value, Node):
        raise TypeError(f"Object of type {type(value).__name__} is not JSON serializable")
    value._source.check()
    return value._fields


def resolved(schema):
    """The schema a reference leads to."""
    while "$ref" in schema:
        schema = state.schemas.get(schema["$ref"].rsplit("/", 1)[-1], {})
    return schema


def fields_of(schema):
    """Of an object, with those of all its variants."""
    schema = resolved(schema)
    fields = dict(schema.get("properties", {}))
    for variant in [*schema.get("oneOf", []), *schema.get("anyOf", []), *schema.get("allOf", [])]:
        fields.update(fields_of(variant))
    return fields


def wrap(value, schema, source):
    if isinstance(value, dict):
        return Node(value, schema, source)
    if isinstance(value, list):
        of_items = resolved(schema).get("items", {})
        return [wrap(item, of_items, source) for item in value]
    return value


def in_line(fields):
    """One item, as scia prints it: where it is, and what stands there."""
    if not isinstance(fields, dict):
        return fields if isinstance(fields, str) else json.dumps(fields, ensure_ascii=False)
    first = fields.get("line", fields.get("startLine"))
    place = fields.get("file")
    if place and first:
        last = fields.get("endLine", first)
        place += f":{first}"
        if "column" in fields:
            place += f":{fields['column']}"
        elif last != first:
            place += f"-{last}"
    elif first:
        place = f"{first}-{fields.get('endLine', first)}"
    parts = [fields.get("path"), fields.get("kind"), place, fields.get("text")]
    if "symbol" in fields:
        parts.append(f"in {fields['symbol']}" if place else fields["symbol"])
    for name, value in fields.items():
        if name in UNSHOWN or value is None:
            continue
        if isinstance(value, str) and len(value) > 200:
            value = f"<{len(value)} characters>"
        elif isinstance(value, list) and len(json.dumps(value)) > 200:
            value = f"<{len(value)} items>"
        elif isinstance(value, dict):
            value = f"({in_line(value)})" if len(json.dumps(value)) <= 200 else "{" + ", ".join(value) + "}"
        parts.append(f"{name}={value}")
    return "  ".join(str(part) for part in parts if part)


def in_full(fields, indent=""):
    if not any(isinstance(value, (list, dict)) or "\n" in str(value) for value in fields.values()):
        return indent + in_line(fields)
    lines = []
    for name, value in sorted(fields.items(), key=lambda field: isinstance(field[1], (dict, list))):
        # What a page lacks and the warnings stand above the answer, these in short. Of an edit they have to be read.
        above = ("meta", "page", "unresolved", "foreign", "warnings")[: 4 if "previewId" in fields else 5]
        if name == "locator" or name in above or value is None or (value == [] and name not in LISTS):
            continue
        if name == "elsewhere":
            if value["total"]:
                others = "other places look like a use, and the server says that each is another symbol"
                lines.append(f"{indent}checked: {value['total']} {others}")
        elif isinstance(value, dict):
            lines += [f"{indent}{name}:", in_full(value, indent + "  ")]
        elif isinstance(value, list):
            lines.append(f"{indent}{name}: {len(value)}")
            for item in value:
                nested = isinstance(item, dict) and any(isinstance(item.get(key), dict) for key in LISTS)
                lines.append(in_full(item, indent + "  ") if nested else f"{indent}  {in_line(item)}")
        elif isinstance(value, str) and "\n" in value:
            lines += [f"{indent}{name}:", value.rstrip("\n")]
        else:
            lines.append(f"{indent}{name}: {value}")
    return "\n".join(lines)


def shown(value):
    """The value of the last line."""
    if isinstance(value, (str, Node)):
        return str(value)
    if isinstance(value, (list, tuple)) and value and all(isinstance(item, (str, Node)) for item in value):
        # Of an edit all has to be seen.
        in_short = [isinstance(item, Node) and "previewId" not in item for item in value]
        return "\n".join(repr(item) if short else str(item) for item, short in zip(value, in_short))
    return pprint.pformat(value, width=150, compact=True, sort_dicts=False)


def note(text):
    if text not in state.notes:
        state.notes.append(text)


def range_of(page):
    return f"{page['offset']} to {page['next'].split('/')[0]} of {page.get('total') or 'more'}"


def lacks(result, meta):
    """What is missing in an answer, or in that about one of several symbols."""
    found = []
    page = result.get("page") or {}
    if page.get("next"):
        bytes_only = "output_budget" in (meta.get("truncationReason") or "")
        more = "a larger `max_output_bytes`" if bytes_only else "`all=True`"
        found.append(f"NOT COMPLETE: only {range_of(page)}; pass {more}, or `offset={page['next']!r}`")
    for name, command in PARTS.items():
        part = result.get(name)
        if not isinstance(part, dict) or "status" not in part:
            continue
        page = part.get("page") or {}
        if page.get("next"):
            found.append(f"NOT COMPLETE: of `.{name}` only {range_of(page)}; `s.{command}` of the same symbol has all")
        elif part["status"] != "ok":
            found.append(f"NOT COMPLETE: its `.{name}` is {part['status']}: {part.get('reason')}")
    if meta.get("truncated") and not found:
        found.append(f"NOT COMPLETE: cut by {meta.get('truncationReason')}")
    short = [item["path"] for item in result.get("items") or [] if item.get("callLinesTruncated")]
    if short:
        found.append(f"NOT COMPLETE: `.callLines` of {', '.join(short)[:NOTE]} has fewer lines than `.calls` counts")
    # Of `changes`.
    skipped = result.get("skipped")
    if isinstance(skipped, dict):
        names = ", ".join(skipped["definitions"])
        found.append(f"NOT COMPLETE: {skipped['total']} more changed definitions were not looked into, as {names}")
    if result.get("filesLeftOut"):
        found.append(f"NOT COMPLETE: {result['filesLeftOut']} more changed files were not looked into")
    if isinstance(result.get("left"), int) and result["left"] > len(result.get("items", ())):
        found.append(f"NOT COMPLETE: only {len(result['items'])} of {result['left']} lines are here")
    if isinstance(result.get("outside"), int) and result["outside"]:
        found.append(f"{result['outside']} changed files are not below this workspace, and not looked into")
    if not found and meta.get("completeness") == "partial":
        found.append("NOT COMPLETE: scia could not look everywhere")
    if result.get("freshness", "fresh") != "fresh":
        found.append(f"the diagnostics are {result['freshness']}: they may be of an earlier text")
    for of in (result, result.get("refs")):
        searched = of.get("searched") if isinstance(of, dict) else None
        outside = searched.get("outside") if isinstance(searched, dict) else None
        if outside:
            where = f"{outside['total']} files of projects that do not know the definition"
            found.append(f"{where} hold `{searched['name']}`, as {', '.join(outside['files'])}: search their text")
    return found


def warn(label, result, meta):
    """What the list lacks, which no filter of the code may hide."""
    several = is_of_several(result)
    # Whether scia looked everywhere is told of each symbol.
    for text in lacks(result, {**meta, "completeness": None} if several else meta):
        note(f"{label} {text}")
    for warning in meta.get("warnings", []):
        first, _, rest = warning["message"].partition("\n")
        where = "`.warnings`"
        if warning["code"] == "unresolved_uses":
            where = "`.unresolved`"
            if FOREIGN.match(first):
                where += ", and those that git leaves out in `.foreign`"
            first, rest = in_python(first), in_python(rest)
        more = f"; the lines are in its {where}" if rest else ""
        # Of many only the first are there.
        last = rest.rpartition("\n")[2]
        if last.startswith("and "):
            more += f", {last}"
        note(f"{label} {warning['code']}: {first.rstrip(':;')[:NOTE]}{more}")
    for one in result["symbols"] if several else []:
        if "error" in one:
            error = one["error"]
            note(f"{label} {one['symbol']} FAILED: {error.get('code')}: {error.get('message', '')[:NOTE]}")
        else:
            warn(f"{label} {one['symbol']}", one, one.get("meta") or {})


def in_python(text):
    """With a call of the REPL for the options of the command line at its end."""
    said, options, _ = text.rpartition(": `refs")
    return f"{said}: `s.refs` of this symbol alone, without `in_`, has them all" if options else text


def is_of_several(result):
    symbols = result.get("symbols")
    return bool(symbols) and all("status" in one for one in symbols)


def with_places(result, meta):
    """With what the server does not know as lists."""
    warnings = meta.get("warnings", [])
    texts = [warning["message"] for warning in warnings if warning["code"] == "unresolved_uses"]
    lists = dict(zip(("unresolved", "foreign"), unresolved("\n".join(texts))))
    result = {**result, "warnings": [warning["message"] for warning in warnings], **lists}
    if not is_of_several(result):
        return result
    # Those of a name that several of them have are told once, for all. Each gets its own, and the whole has every one.
    result["symbols"] = symbols = list(result["symbols"])
    for at, one in enumerate(symbols):
        if "error" in one:
            continue
        one = symbols[at] = with_places(one, one.get("meta") or {})
        name = re.compile(rf"\b{re.escape(one['symbol'].rsplit('/', 1)[-1])}\b")
        for key, shared in lists.items():
            result[key] = result[key] + [place for place in one[key] if place not in result[key]]
            one[key] = one[key] + [place for place in shared if name.search(place["text"])]
    return result


def files_in(value, found):
    if isinstance(value, dict):
        if isinstance(value.get("file"), str):
            found.add(value["file"])
        for field in value.values():
            files_in(field, found)
    elif isinstance(value, list):
        for item in value:
            files_in(item, found)


class Tool:
    def __init__(self, about):
        self.about = {**about, "parameters": dict(about["parameters"])}
        self.__doc__ = about["description"]

    def __call__(self, *given, **named):
        name, places = self.about["name"], self.about["positional"]
        if len(given) > len(places):
            takes = f"only {', '.join(places)}" if places else "nothing"
            raise TypeError(f"s.{name} takes {takes} without a name; `s.info({name!r})` tells the others")
        arguments = dict(zip(places, given))
        for key, value in named.items():
            if value is None:
                continue
            # `in` is a word of Python.
            key = key.rstrip("_")
            if key in arguments:
                raise TypeError(f"s.{name} got {key} twice")
            # There is only one way to group them.
            arguments[key] = "symbol" if key == "group_by" and value is True else value
        arguments = {key: plain(name, key, value) for key, value in arguments.items()}
        if name == "apply" and "id" in arguments:
            arguments["id"] = shown_before(str(arguments["id"]))
        return ask(name, self.about["command"], arguments)

    def __repr__(self):
        return about_tool(self.about)


def plain(name, key, value):
    """What stands in a command line for this value."""
    if isinstance(value, (list, tuple, set)):
        return "|".join(str(plain(name, key, one)) for one in value)
    if key == "timeout" and isinstance(value, int):
        return f"{value}s"
    if not isinstance(value, Node):
        return value
    if key == "id" and "previewId" in value:
        return value["previewId"]
    raise TypeError(f"s.{name} takes a text as {key}, not the whole answer: pass one of its fields, as `.path`")


def own_id(preview):
    # A rename that lists other mentions has a mark behind the ID.
    return preview.removesuffix("-unchecked")


def shown_before(given):
    """The ID as the preview had it, when the agent has seen what it changes."""
    preview = state.previews.get(own_id(given))
    if preview is None:
        # `preview_show` does not know which lines a rename leaves.
        why = f"{given} is not of this session: make the edit here again, print it whole, and apply it in a later call"
        raise SciaError("preview_not_shown", why)
    if not preview.approved:
        raise SciaError("preview_not_shown", f"print the preview {given} whole, and apply it in a later call")
    return preview.id


class Preview:
    def __init__(self, given, warnings):
        self.id, self.warnings = given, warnings
        # Each form that shows all of it.
        self.texts = []
        self.approved = self.told = False


def ask(name, command, arguments):
    label = f"s.{name}({', '.join(repr(value) for value in arguments.values())[:120]})"
    with state.lock:
        if state.closed:
            raise SciaError("not_run", state.closed)
        # Code that goes on after `OutOfTime` too must not go on asking.
        if time.monotonic() >= state.deadline:
            raise OutOfTime
        # An answer that nobody waits for would be taken for that of the next question.
        state.asking = threading.current_thread() is threading.main_thread()
        faulthandler.cancel_dump_traceback_later()
        try:
            left = max(1, int(state.deadline - time.monotonic()))
            send({"ask": name, "arguments": arguments, "seconds": left})
            answer = receive()
            if name == "apply":
                # Here, because the time may be over now, and the code does not get to see it.
                state.applied.append(f"{label} {outcome(answer)}")
        finally:
            state.asking = False
            guard()
    if "refusal" in answer:
        raise SciaError("not_run", answer["refusal"])
    envelope = answer["answer"]
    if not envelope["ok"]:
        error = envelope["error"]
        data = error.get("data")
        told = error["message"] + ("\n" + in_full(data) if data else "")
        raise SciaError(error["code"], told, data)
    # The server may have nothing to say.
    result, meta = envelope["result"] or {}, envelope["meta"]
    warn(label, result, meta)
    source = Source(label, envelope.get("workspace") or os.getcwd())
    files_in(result, source.files)
    result = with_places(result, meta)
    if "previewId" in result and "receiptId" not in result:
        own = own_id(result["previewId"])
        if name != "preview_show":
            state.previews.setdefault(own, Preview(result["previewId"], result["warnings"]))
        preview = state.previews.get(own)
        if preview:
            result["warnings"] = preview.warnings
        if preview and "diff" in result and not result.get("diffTruncated"):
            preview.texts.append(lines_of(in_full(result)))
    return Node(result, state.schemas.get(command, {}), source)


def lines_of(text):
    """How often each stands there, so that a preview may be printed with an indent or among other text."""
    return collections.Counter(line.strip() for line in text.split("\n"))


def outcome(answer):
    if "refusal" in answer:
        return "was not run"
    envelope = answer["answer"]
    if envelope["ok"]:
        return f"outcome {envelope['result']['outcome']}, receipt {envelope['result']['receiptId']}"
    return f"failed: {envelope['error']['code']}"


def unresolved(text):
    """The lines of the warning: those of the project's own files, which stand first, and those of files that git leaves out."""
    places = [PLACE.fullmatch(line) for line in text.split("\n")[1:]]
    places = [{"file": place[1], "line": int(place[2]), "text": place[3]} for place in places if place]
    count = FOREIGN.match(text)
    own = int(count[1]) - int(count[2]) if count else len(places)
    return places[:own], places[own:]


def signature(about):
    return f"s.{about['name']}({', '.join(python_name(name) for name in about['positional'])})"


def python_name(name):
    return name + "_" if name == "in" else name


def about_tool(about):
    lines = [signature(about), f"  {about['description']}"]
    for name, description in about["parameters"].items():
        lines.append(f"  {python_name(name)}: {description}")
    lines.append("  Its answer:")
    lines += outline(state.schemas.get(about["command"], {}), "    ", ())
    return "\n".join(lines)


def outline(schema, indent, above):
    """The fields of an object, and of those in it, once each."""
    lines = []
    for name, field in fields_of(schema).items():
        target = resolved(field)
        is_list = target.get("type") == "array"
        inner = resolved(target.get("items", {})) if is_list else target
        about = field.get("description") or target.get("description")
        lines.append(f"{indent}{name}{'[]' if is_list else ''}" + (f": {about}" if about else ""))
        if fields_of(inner) and name not in ("locator", "page") and id(inner) not in above:
            lines += outline(inner, indent + "  ", (*above, id(inner)))
    return lines


class Scia:
    """The commands of scia; `s.info("refs")` tells the parameters and the answer of one."""

    def __getattr__(self, name):
        tool = state.tools.get(name)
        if tool is None:
            raise AttributeError(f"scia has no {name!r}; there are: {', '.join(state.tools)}")
        return tool

    def __dir__(self):
        return [*state.tools, "info"]

    def info(self, *names):
        """The parameters and the answers of these commands, or all commands in short."""
        if not names:
            tools = [tool.about for tool in state.tools.values()]
            return "\n".join(f"{signature(about)}  {about['description']}" for about in tools)
        names = [getattr(name, "about", {}).get("name", name) for name in names]
        return "\n\n".join(repr(getattr(self, str(name))) for name in names)


class State:
    def __init__(self, hello):
        self.lock = threading.Lock()
        # As text, so that the fields keep the order they are explained in.
        self.schemas = json.loads(hello["schemas"])["$defs"]
        self.tools = {about["name"]: Tool(about) for about in hello["tools"]}
        self.call = 0
        self.deadline = 0.0
        # Whether the code runs, and may be stopped, and whether it waits for an answer, which it has to read first.
        self.running = self.asking = False
        # Why nothing can be asked now.
        self.closed = "nothing has been called yet"
        self.notes = []
        # What came of each `apply` of this call.
        self.applied = []
        self.previews = {}

    def moment(self):
        return self.call, len(self.applied)


def send(message):
    # Before anything of it is sent. What JSON does not have, as `nan`, is an error of the code.
    line = json.dumps(message, ensure_ascii=False, allow_nan=False)
    outgoing.write(line + "\n")
    outgoing.flush()


def receive():
    line = incoming.readline()
    if not line:
        # `scia mcp` has ended.
        os._exit(0)
    return json.loads(line)


def guard():
    """Ends the process when the code cannot be stopped, however often it asks."""
    left = max(0.1, state.deadline + GRACE - time.monotonic())
    # The code may have replaced `sys.stderr`.
    faulthandler.dump_traceback_later(left, exit=True, file=printed_to)


def out_of_time(_signal, _frame):
    if state.running and not state.asking:
        raise OutOfTime


def in_child():
    """A copy of this process has the pipes too, and would take the answers of the first."""
    state.lock = threading.Lock()
    state.closed = "a copy of the process cannot ask scia: use threads"
    # Timers are not copied.
    signal.signal(signal.SIGALRM, signal.SIG_DFL)
    signal.setitimer(signal.ITIMER_REAL, max(0.1, state.deadline - time.monotonic()))


def execute(code):
    """Runs the code; the value of its last line, when that is an expression."""
    name = f"<call {state.call}>"
    linecache.cache[name] = (len(code), None, code.splitlines(True), name)
    tree = ast.parse(code, name)
    last = tree.body.pop() if tree.body and isinstance(tree.body[-1], ast.Expr) else None
    space["s"] = s
    exec(compile(tree, name, "exec"), space)
    if last is not None:
        return eval(compile(ast.Expression(last.value), name, "eval"), space)
    return None


def failure(error, seconds):
    if isinstance(error, OutOfTime):
        return f"error timeout: stopped after {seconds} s; what was set before is kept. Ask for less, or pass `timeout`"
    # Without the frames of this file.
    frames = [frame for frame in traceback.extract_tb(error.__traceback__) if frame.filename != "<string>"]
    text = "".join(traceback.format_list(frames) + traceback.format_exception_only(type(error), error)).rstrip()
    if isinstance(error, SyntaxError) and "'return' outside function" in str(error):
        text += "\nThe answer is the value of the last line: leave out `return`"
    if isinstance(error, NameError) and state.call == 1:
        text += "\nThis `session` is new, or has ended since: it has no variables of earlier calls"
    return "error in your code; what was set before is kept\n" + text


def cut(text, limit):
    return text.encode("utf-8", "replace")[:limit].decode("utf-8", "ignore")


def size_of(text):
    return len(text.encode("utf-8", "replace"))


def fresh_output():
    """The code may have closed or replaced that of the call before."""
    os.dup2(printed_to, 1)
    os.dup2(printed_to, 2)
    sys.stdout = os.fdopen(1, "w", buffering=1, encoding="utf-8", errors="backslashreplace", closefd=False)
    sys.stderr = sys.stdout
    return sys.stdout


def flush(*streams):
    for stream in streams:
        try:
            stream.flush()
        except (AttributeError, OSError, ValueError):
            # Closed, or no stream at all.
            pass


def answer(request):
    stream = fresh_output()
    seconds, limit = request["seconds"], request["bytes"]
    state.call += 1
    state.notes, state.applied = [], []
    state.deadline = time.monotonic() + seconds
    state.closed = ""
    failed, value = "", ""
    guard()
    signal.signal(signal.SIGALRM, out_of_time)
    signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGALRM})
    try:
        state.running = True
        # Again each second, for code that goes on after any exception.
        signal.setitimer(signal.ITIMER_REAL, seconds, 1)
        result = execute(request["code"])
        if result is not None:
            value = shown(result)
        state.running = False
    except BaseException as error:
        state.running = False
        failed = failure(error, seconds)
    signal.setitimer(signal.ITIMER_REAL, 0)
    flush(sys.stdout, sys.stderr, stream)
    if os.getpid() != process:
        os._exit(1 if failed else 0)
    # A thread that runs on asks no more, and what it has asked is answered first.
    with state.lock:
        state.closed = "the call that started this thread has ended"
    faulthandler.cancel_dump_traceback_later()
    size = os.fstat(printed_to).st_size
    printed = os.pread(printed_to, limit + 1, 0).decode("utf-8", "replace")
    os.ftruncate(printed_to, 0)
    # The end tells what is wrong, so it goes first.
    error = cut(failed, limit)
    left = limit - size_of(error)
    text = "\n".join(part for part in (printed.rstrip("\n"), value) if part)
    # Of what was printed only the beginning is in `text`.
    whole = max(size, size_of(text))
    text = cut(text, left)
    notes = state.notes[:NOTES]
    if len(state.notes) > NOTES:
        notes.append(f"and {len(state.notes) - NOTES} more such lines; ask about fewer symbols in a call")
    if whole > left:
        notes.insert(0, f"NOT COMPLETE: the output has {whole} bytes, and these are the first {left}: print less")
    if error != failed:
        notes.insert(0, f"NOT COMPLETE: the error has {size_of(failed)} bytes, and these are the first {limit}")
    there = lines_of(text)
    for preview in state.previews.values():
        preview.approved = preview.approved or any(form <= there for form in preview.texts)
        if not preview.approved and not preview.told:
            preview.told = True
            what = "it" if preview.texts else f"`s.preview_show({preview.id!r})`"
            notes.append(f"preview {preview.id} was made and not shown whole: print {what} before you apply it")
    # Whatever the code has made of it.
    lines = [f"! {line}" for line in [*state.applied, *notes]]
    text = "\n".join([*lines, *filter(None, (text, error))])
    return {"text": text or "nothing was printed, and the last line has no value", "failed": bool(failed)}


# The code gets a file for its output and no input, so that nothing of it, or of a program it runs, stands between the
# messages.
incoming = os.fdopen(os.dup(0), "r", encoding="utf-8")
# A lone half of a character that the code has made cannot be sent.
outgoing = os.fdopen(os.dup(1), "w", encoding="utf-8", errors="replace")
nothing = os.open(os.devnull, os.O_RDONLY)
os.dup2(nothing, 0)
with tempfile.TemporaryFile() as output:
    # So that a program that runs on writes behind what is there, also after the file was emptied.
    fcntl.fcntl(output, fcntl.F_SETFL, fcntl.fcntl(output, fcntl.F_GETFL) | os.O_APPEND)
    printed_to = os.dup(output.fileno())
fresh_output()
process = os.getpid()

state = State(receive())
s = Scia()
# The code is `__main__`, as in any script; this file stays reachable from here only.
own, module = sys.modules["__main__"], types.ModuleType("__main__")
sys.modules["__main__"] = module
space = module.__dict__
space.update(s=s, SciaError=SciaError, __builtins__=__builtins__)
json.JSONEncoder.default = as_json
os.register_at_fork(after_in_child=in_child)
try:
    for line in incoming:
        send(answer(json.loads(line)))
finally:
    # Without waiting for threads of the code.
    os._exit(0)
