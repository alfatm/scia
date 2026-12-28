Runs Python in which `s` asks the project's language server: uses, callers, implementations, definitions, renames. You get what the code prints and the value of its last line; lists that stay in variables cost you nothing. So put a whole question into one call: loop, filter, join and count in the code.

s.FUNCTIONS

A symbol is `name`, `Type/method` or `/name` for the top level of a file; `refs` and `inspect` also take a list of up to 20. An answer is an object: loop over it, or read its fields, which are also printed.
{u.symbol for u in s.refs("Type/method")}  # u.file, u.line, u.text, u.symbol: the definition it stands in, None in none
[c.path for c in s.calls("run")]  # c.file, c.line, c.kind, c.calls: how many, c.callLines
{one.symbol: one.refs.total for one in s.refs(["Tree/get", "Tree/insert"], count=True)}
s.implementations("Trait"); s.outline("src/a.rs"); s.find("name"); s.inspect("run", source=True)
`s.info("refs")` tells the parameters of a function and all fields of its answer.
