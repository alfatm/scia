//! SCIA: Semantic Code Intelligence for Agents.
//!
//! A high-level layer over a fork of [`lspctl`](https://crates.io/crates/lspctl) that gives coding agents symbol-level
//! navigation and editing (find a symbol, its references, its body; replace or insert at a symbol) instead of
//! line- and grep-level access.
//!
//! The interface is the `scia` command. This library is a part of it, and may change in any release.

#![forbid(unsafe_code)]
// A failure is built at most once per command, on its way out.
#![allow(clippy::result_large_err)]

pub mod actions;
pub mod backend;
pub mod calls;
mod changes;
pub mod cli;
pub mod commands;
mod definitions;
pub mod delete;
mod delete_in_script;
pub mod delta;
pub mod doctor;
pub mod edit;
pub mod gain;
pub mod hint;
mod importers;
pub mod inspect;
pub mod mcp;
mod mentions;
mod modules;
pub mod navigation;
mod old_name;
pub mod output;
pub mod pages;
pub mod paths;
mod projects;
pub mod remove;
pub mod repl;
pub mod resolve;
mod rust_text;
pub mod schema;
pub mod setup;
pub mod several;
pub mod skill;
pub mod symbols;
pub mod text;
mod tsserver;
pub mod unresolved;
mod untyped;
mod users;
