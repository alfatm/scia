# Changelog

## 1.0.0

The first release, on GitHub only: `scia 0.0.1` on crates.io is a placeholder.

**What it does.** One command for coding agents that finds, reads and changes code by symbol, through language servers:

- `find`, `outline`, `read`, `refs`, `calls`, `inspect`, `definition`, `implementations`, `hover`, `diagnostics`;
- `replace`, `insert`, `rename`, `delete`, `actions` and `act`, each a preview first, which `apply` writes exactly;
- a skill for Claude Code and OpenCode: `scia skill install`;
- the commands that ask and edit as MCP tools: `scia mcp`, and `scia mcp install` for Claude Code and OpenCode.

An edit is refused, not guessed, when its target is ambiguous, when a file changed since it was read, and when a rename or
a deletion would leave a line behind that the server does not know.

**What it was tried with.** Rust, TypeScript and Svelte, on Linux x86_64. The archive runs on Ubuntu 24.04 and Arch, and on
what has glibc 2.39 or newer; elsewhere build it from the source, as the README tells. macOS and Windows are not tried.
[docs/compatibility.md](https://github.com/alfatm/scia/blob/main/docs/compatibility.md) has the whole list.

**What to know before you use it.**

- The language server is not included, and is told in a configuration file; `scia doctor` says what is missing.
- `refs` and `rename` reach what the server knows. For Rust the lines it does not know are shown beside the list; names in
  strings, doc links and generated code are not.
- `delete` takes Rust only.
- The first question about a workspace waits for the server's index, from seconds to minutes.
