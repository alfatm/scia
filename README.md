# SCIA: Semantic Code Intelligence for Agents

A high-level layer over [lspctl](https://crates.io/crates/lspctl) that gives coding agents symbol-level navigation and
editing on top of language servers: find a symbol, its references and its body; replace, insert before or after a
symbol; instead of reading and editing code by lines and grep.

**Status:** early development. The published `0.0.x` releases reserve the name and have no API yet. From source, one
binary finds, lists and reads symbols and answers questions about them through rust-analyzer; edits come next.

```console
$ scia find create --format compact
impl UserService/create  method  src/service.rs:8-11
impl OrderService/create  method  src/service.rs:20-23
$ scia outline src/service.rs --depth 1
$ scia read UserService/create
$ scia refs UserService/create --include-source --format compact
3 references (LSP scope)
  src/api.rs:4:13  service.create(name)
  tests/service.rs:7:22  assert_eq!(users.create("Анна"), "Пользователь 🚀 Анна #1");
  tests/service.rs:22:42  let (_rocket, first) = ("🚀 я", users.create("Eve"));
```

| Command | Answer |
|---|---|
| `find PATTERN`, `outline FILE`, `read SYMBOL` | symbols by name, the symbols of a file, one full definition |
| `refs SYMBOL [--limit N] [--group-by symbol] [--include-source] [--include-declaration]` | the uses the server knows of |
| `definition`, `declaration`, `type-definition`, `implementations SYMBOL` | places in the code |
| `hover SYMBOL` | type, signature and documentation |
| `diagnostics (--file FILE \| SYMBOL \| --all) [--limit N]` | what the server finds wrong, and whether that is `fresh`, `stale` or `unknown` |
| `inspect SYMBOL [--source] [--refs N] [--diagnostics]` | all of it in one answer, each part with its own status |

SYMBOL is `name`, `Type/method`, or `/name` for the top level of a file, narrowed by `--file` and `--kind`; or
`--locator JSON` from an earlier answer. `refs`, `hover` and the four that give places also take
`--file FILE --position LINE:COLUMN`. Lines and columns start at 1, and a column counts characters. `--timings` adds
what a command cost.

The default output is one JSON object. A name that fits several symbols is refused with the candidates, never guessed.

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
