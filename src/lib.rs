//! SCIA: Semantic Code Intelligence for Agents.
//!
//! A high-level layer over [`lspctl`](https://crates.io/crates/lspctl) that gives coding agents symbol-level
//! navigation and editing (find a symbol, its references, its body; replace or insert at a symbol) instead of
//! line- and grep-level access.
//!
//! Early development: this release reserves the name and has no API yet.

#![forbid(unsafe_code)]
