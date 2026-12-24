# SCIA: Semantic Code Intelligence for Agents

A high-level layer over [lspctl](https://crates.io/crates/lspctl) that gives coding agents symbol-level navigation and
editing on top of language servers: find a symbol, its references and its body; replace, insert before or after a
symbol; instead of reading and editing code by lines and grep.

**Status:** early development. The published `0.0.x` releases reserve the name and have no API yet. From source, one
binary finds, lists and reads symbols through rust-analyzer; references, diagnostics and edits come next.

```console
$ scia find create --format compact
impl UserService/create  method  src/service.rs:8-11
impl OrderService/create  method  src/service.rs:20-23
$ scia outline src/service.rs --depth 1
$ scia read UserService/create
```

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
