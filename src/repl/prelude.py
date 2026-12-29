# What the code of the tool `repl` finds in its session: `s`, with a function for each command, and the answers it gives.
# Monty runs this as a module, and `session.rs` has the module `scia_host`.
import json

import scia_host

# The list that a loop over an answer goes through, the first that is there.
LISTS = ("items", "symbols", "files", "refs")
# What agents call a field of another name, when the answer has none of the first.
OTHERS = {"line": "startLine", "symbol": "path", "uses": "items", "unresolved_uses": "unresolved"}
# Of no use to a reader of one line.
UNSHOWN = {"locator", "endLine", "endColumn", "startLine", "line", "column", "file", "path", "kind", "text", "symbol"}
UNSHOWN |= {"precision", "match", "schemaVersion"}
# How long a line of a value may be.
WIDTH = 150

schemas = json.loads(scia_host.schemas())["$defs"]
known = {}
# The numbers of the answers that the code has looked at and `session.rs` has not heard of: nothing can be called from within
# `__len__` or a field.
looked_at = set()

SciaError = RuntimeError


class Answer:
    """An object of an answer. Its fields are attributes and keys; a loop goes through the list it has."""

    def __init__(self, fields, schema, number):
        self._fields, self._schema, self._number, self._made = fields, schema, number, {}

    def _field(self, name):
        fields = self._fields
        if name in fields:
            return self[name]
        other = OTHERS.get(name, name)
        if other == "items" and "files" in fields and "total" in fields:
            raise AttributeError("`count=True` left the uses out; without it `items` has them, and `total` is there too")
        if name not in fields_of(self._schema):
            if other in fields:
                return self[other]
            if other == "unresolved":
                return None
            # As the answer about several symbols has it, for each.
            if name == "refs" and "total" in fields:
                return self
            if name == "name" and "path" in fields:
                return fields["path"].rsplit("/", 1)[-1]
            raise AttributeError(f"there is no field {name!r}; there are: {', '.join(fields)}")
        # A flag that is not set, a name that this one does not have, or a list of another form of the answer.
        return None

    def __getitem__(self, key):
        looked_at.add(self._number)
        if isinstance(key, (int, slice)):
            return self._list()[key]
        if key not in self._made:
            self._made[key] = wrap(self._fields[key], fields_of(self._schema).get(key, {}), self._number)
        made = self._made[key]
        # The code may change its list, and not the answer.
        return list(made) if isinstance(made, list) else made

    def _list(self):
        for name in LISTS:
            if name in self._fields:
                return self[name]
        raise TypeError(f"there is no list to go through; there are: {', '.join(self._fields)}")

    def get(self, key, default=None):
        """Refuses a name that no such answer has: a default for it would read as "there is none"."""
        if key in self._fields:
            return self[key]
        value = self._field(key)
        return default if value is None else value

    def keys(self):
        looked_at.add(self._number)
        return self._fields.keys()

    def as_dict(self):
        """For `json.dumps`, which takes no other object, and there is no class that is a `dict`."""
        looked_at.add(self._number)
        # The code may change its own, and not the answer.
        return json.loads(json.dumps(self._fields))

    def __contains__(self, key):
        return key in self._fields

    def __iter__(self):
        return iter(self._list())

    def __len__(self):
        return len(self._list())

    def __bool__(self):
        return len(self) > 0 if any(name in self._fields for name in LISTS) else True

    def __eq__(self, other):
        looked_at.add(self._number)
        return isinstance(other, Answer) and self._fields == other._fields

    def __hash__(self):
        return hash(json.dumps(self._fields, sort_keys=True))

    def __repr__(self):
        looked_at.add(self._number)
        return in_line(self._fields)

    def __str__(self):
        looked_at.add(self._number)
        return in_full(self._fields) or "the server has nothing to say"


def resolved(schema):
    """The schema a reference leads to."""
    while "$ref" in schema:
        schema = schemas.get(schema["$ref"].rsplit("/", 1)[-1], {})
    return schema


def fields_of(schema):
    """Of an object, with those of all its variants."""
    schema = resolved(schema)
    if id(schema) not in known:
        fields = dict(schema.get("properties", {}))
        for variant in [*schema.get("oneOf", []), *schema.get("anyOf", []), *schema.get("allOf", [])]:
            fields.update(fields_of(variant))
        # With the schema, so that no other gets its place.
        known[id(schema)] = (schema, fields)
    return known[id(schema)][1]


def wrap(value, schema, number):
    if isinstance(value, dict):
        return Answer(value, schema, number)
    if isinstance(value, list):
        of_items = resolved(schema).get("items", {})
        return [wrap(item, of_items, number) for item in value]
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


def name_field(name):
    return property(lambda self: self._field(name))


def name_fields(schema):
    """Monty asks no `__getattr__`, so each field that some answer has is named."""
    if isinstance(schema, dict):
        properties = schema.get("properties")
        for name in properties if isinstance(properties, dict) else ():
            setattr(Answer, name, name_field(name))
        for part in schema.values():
            name_fields(part)
    elif isinstance(schema, list):
        for part in schema:
            name_fields(part)


name_fields(schemas)
for name in (*OTHERS, "refs", "name", "unresolved", "foreign", "warnings"):
    setattr(Answer, name, name_field(name))


class Tool:
    def __init__(self, about):
        self.about = about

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
            if key == "count" and isinstance(value, int) and not isinstance(value, bool):
                # Meant is how many to list, and the code gets all of them.
                continue
            # There is only one way to group them.
            arguments[key] = "symbol" if key == "group_by" and value is True else value
        arguments = {key: plain(name, key, value) for key, value in arguments.items()}
        label = f"s.{name}({', '.join(repr(value) for value in arguments.values())[:120]})"
        if name == "apply":
            # Before it changes the files.
            tell()
        answer = json.loads(scia_host.ask(name, label, json.dumps(arguments, allow_nan=False)))
        if "error" in answer:
            error = answer["error"]
            told = in_full(error["data"]) if error.get("data") else ""
            raise SciaError(f"{error['code']}: {error['message']}" + (told and f"\n{told}"))
        result = answer["result"]
        if "previewId" in result and "receiptId" not in result:
            scia_host.preview(result["previewId"], in_full(result))
        return Answer(result, schemas.get(self.about["command"], {}), answer["number"])

    def __repr__(self):
        lines = [signature(self.about), f"  {self.about['description']}"]
        for name, description in self.about["parameters"]:
            lines.append(f"  {python_name(name)}: {description}")
        lines.append("  Its answer:")
        lines += outline(schemas.get(self.about["command"], {}), "    ", ())
        return "\n".join(lines)


def plain(name, key, value):
    """What stands in a command line for this value."""
    if isinstance(value, (list, tuple, set)):
        return "|".join(str(plain(name, key, one)) for one in value)
    if key == "timeout" and isinstance(value, int):
        return f"{value}s"
    if not isinstance(value, Answer):
        return value
    if key == "id" and "previewId" in value:
        return value["previewId"]
    raise TypeError(f"s.{name} takes a text as {key}, not the whole answer: pass one of its fields, as `.path`")


def python_name(name):
    return name + "_" if name == "in" else name


def signature(about):
    return f"s.{about['name']}({', '.join(python_name(name) for name in about['positional'])})"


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

    def info(self, *names):
        """The parameters and the answers of these commands, or all commands in short."""
        if not names:
            return "\n".join(f"{signature(tool.about)}  {tool.about['description']}" for tool in tools.values())
        names = [name.about["name"] if isinstance(name, Tool) else name for name in names]
        for name in names:
            if name not in tools:
                raise AttributeError(f"scia has no {name!r}; there are: {', '.join(tools)}")
        return "\n\n".join(repr(tools[name]) for name in names)


s = Scia()
tools = {about["name"]: Tool(about) for about in json.loads(scia_host.tools())}
for name in tools:
    setattr(s, name, tools[name])


def in_lines(value, indent=" "):
    """A value over several lines when one would be long."""
    text = repr(value)
    if len(indent) + len(text) <= WIDTH or not value or not isinstance(value, (dict, list, tuple, set)):
        return text
    if isinstance(value, dict):
        parts = [f"{key!r}: {in_lines(one, indent + ' ')}" for key, one in value.items()]
        return "{" + (",\n" + indent).join(parts) + "}"
    lines, line = [], ""
    for one in value:
        part = in_lines(one, indent + " ")
        if line and len(indent) + len(line) + len(part) > WIDTH:
            lines.append(line)
            line = ""
        line = f"{line}, {part}" if line else part
    text = (",\n" + indent).join([*lines, line])
    if isinstance(value, list):
        return f"[{text}]"
    return f"{{{text}}}" if isinstance(value, set) else f"({text})"


def show(value):
    """The value of the last line."""
    if value is None:
        return
    if isinstance(value, (str, Answer)):
        text = str(value)
    elif isinstance(value, (list, tuple)) and value and all(isinstance(item, (str, Answer)) for item in value):
        # Of an edit all has to be seen.
        in_short = [isinstance(item, Answer) and "previewId" not in item for item in value]
        text = "\n".join(repr(item) if short else str(item) for item, short in zip(value, in_short))
    else:
        text = in_lines(value)
    scia_host.shown(text)


def names_in(value=None):
    """Monty has no `dir`, and agents ask it for the fields of an answer."""
    if isinstance(value, Answer):
        return sorted([*value.keys(), "as_dict", "get", "keys"])
    if isinstance(value, Scia):
        return sorted([*tools, "info"])
    raise TypeError("dir tells only the fields of an answer, and the functions of `s`")


def tell():
    """Which answers were looked at: one may be older than a file it names."""
    scia_host.used(json.dumps(sorted(looked_at)))
    looked_at.clear()
