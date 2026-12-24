# SCIA: Semantic Code Intelligence for Agents

A high-level layer over [lspctl](https://crates.io/crates/lspctl) that gives coding agents symbol-level navigation and
editing on top of language servers: find a symbol, its references and its body; replace, insert before or after a
symbol; instead of reading and editing code by lines and grep.

**Status:** early development. The published `0.0.x` releases reserve the name and have no API yet. From source, one
binary finds, lists, reads and changes symbols through rust-analyzer; references and diagnostics come next.

```console
$ scia find create --format compact
impl UserService/create  method  src/service.rs:8-11
impl OrderService/create  method  src/service.rs:20-23
$ scia outline src/service.rs --depth 1
$ scia read UserService/create
```

The default output is one JSON object. A name that fits several symbols is refused with the candidates, never guessed.

A change is a preview first. Nothing is written until `apply`, which writes exactly what the preview shows:

```console
$ scia replace --locator "$LOCATOR" --stdin < new.rs    # LOCATOR is result.locator of `scia read`
$ scia insert --after --locator "$LOCATOR" --from-file more.rs
$ scia rename UserService/create register
$ scia preview show prv_…
$ scia apply prv_…
```

| Command | What it does |
|---|---|
| `replace`, `insert --before`, `insert --after` | need the locator, or the symbol, `--file` and `--expected-digest`; refused when the file is no longer the one that was read |
| `rename SYMBOL NEW_NAME` | refused unless every file it touches was among the symbol's references and is unchanged |
| `preview show ID`, `preview discard ID` | show the diff and why it can no longer be applied; drop it |
| `apply ID` | refused when a file changed or the language server was restarted since the preview; a second apply writes nothing |
| `receipt show ID`, `recovery status` | tell what an apply did, and which one was interrupted |

The new text keeps the line ends of the file. Its own line end at the end is dropped, and so is the first line's
indentation when it is the one already there; nothing else is reindented, and no blank line is added.

`apply_outcome_unknown` (exit code 6) means that the files may have been written: run `receipt show`, then
`recovery status`, and do not apply again.

The language server is configured as for lspctl, in `~/.config/lspctl/config.toml`; no `lspctl` binary is needed:

```toml
version = 1
default_server = "rust"
routes = [{ server = "rust", language_id = "rust", extensions = [".rs"] }]

[servers.rust]
executable = "/path/that/rustup-which-rust-analyzer/prints"
```

`scia backend session list` and `scia backend session stop --workspace .` manage the background server. What scia
expects from lspctl is in [docs/backend-contract.md](docs/backend-contract.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
