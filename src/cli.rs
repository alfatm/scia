//! The command line.

// What clap generates for `Command` holds the arguments of all commands at once, and runs once.
#![allow(unknown_lints, reason = "the stable clippy does not have the next one")]
#![allow(clippy::large_unopt_stack_frames)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use lspctl::SourcePosition;

use crate::output::{Exit, Failure, Format, Report};
use crate::pages::{Offset, Page};
use crate::symbols::{SourceLocator, SymbolKind};

const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// The compact form of what gives a list: 150 lines of code fit, so that a page ends where its last use does.
const LIST_BYTES: usize = 24 * 1024;

/// Each may cost a language server of its own.
const MAX_WORKSPACES: usize = 8;

/// Of one question. Each gets an even part of the output, which is only a few lines when there are more.
const MAX_SYMBOLS: usize = 20;

/// Symbol-level code navigation for coding agents, on top of language servers.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "scia",
    version,
    disable_help_subcommand = true,
    arg_required_else_help = false,
    after_help = "`scia backend session|trust|capabilities|recovery|state …` manages the language servers behind it.\n`scia mcp` alone serves the commands as tools to an MCP client over standard input and output.\n`scia hint` is for the hook of Claude Code that `setup` installs."
)]
pub struct Cli {
    #[command(flatten)]
    pub options: GlobalOptions,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Args)]
pub struct GlobalOptions {
    /// Root of the code to work on; `find` takes up to 8 of them [default: the enclosing git worktree]
    #[arg(long, global = true, value_name = "PATH")]
    pub workspace: Vec<PathBuf>,
    /// Language server to ask, by its name in the backend's configuration
    #[arg(long, global = true, value_name = "NAME")]
    pub server: Option<String>,
    /// Time limit of the whole command, except of `apply` and `setup`: 500ms, 30s, 5m
    #[arg(long, global = true, value_name = "DURATION", default_value = "110s", value_parser = parse_duration)]
    pub timeout: Duration,
    /// One JSON object, or lines for reading, which `setup` and `gain` give unless told otherwise
    #[arg(long, global = true, value_enum, default_value = "json")]
    pub format: Format,
    /// Largest output, at least 1024 [default: 1048576 for json; for compact 16384, or 24576 for a list]
    #[arg(long, global = true, value_name = "N", value_parser = parse_max_bytes)]
    pub max_output_bytes: Option<usize>,
    /// Add what the command cost to `meta.timings`
    #[arg(long, global = true)]
    pub timings: bool,
}

impl Cli {
    /// `None` for `apply`, which may be writing source files when the time runs out, and for `setup`, which may be
    /// downloading a language server.
    pub fn time_limit(&self) -> Option<Duration> {
        let unlimited = matches!(self.command, Command::Apply { .. } | Command::Setup { .. });
        (!unlimited).then_some(self.options.timeout)
    }

    pub fn max_bytes(&self) -> usize {
        // JSON has room for whole lists anyway.
        let format = if self.command.wants_all() {
            Format::Json
        } else {
            self.options.format
        };
        let default = default_bytes(format, self.command.name());
        self.options.max_output_bytes.unwrap_or(default)
    }
}

/// The largest output of a command, unless told otherwise.
pub fn default_bytes(format: Format, command: &str) -> usize {
    match (format, command) {
        (Format::Compact, "refs" | "calls" | "changes" | "outline" | "inspect") => LIST_BYTES,
        _ => format.default_bytes(),
    }
}

/// How a command names one definition.
#[derive(Debug, Clone, Args)]
pub struct SymbolArgs {
    /// name, Type/method, or /name at the top level
    pub symbol: Option<String>,
    /// The symbol's file
    #[arg(long)]
    pub file: Option<String>,
    /// function, method, struct, …
    #[arg(long, value_parser = parse_kind, requires = "symbol")]
    pub kind: Option<SymbolKind>,
    /// A locator from an earlier answer, instead of SYMBOL
    #[arg(long, value_name = "JSON", value_parser = parse_locator, conflicts_with_all = ["symbol", "file", "kind"])]
    pub locator: Option<SourceLocator>,
}

/// How a command names one definition, or one occurrence of any name.
#[derive(Debug, Clone, Args)]
pub struct PlaceArgs {
    #[command(flatten)]
    pub symbol: SymbolArgs,
    /// A place in FILE, alone or with its SYMBOL; numbers from 1, the column in characters
    #[arg(long, value_name = "LINE:COLUMN", value_parser = parse_position, requires = "file", conflicts_with = "locator")]
    pub position: Option<SourcePosition>,
}

/// The symbols of `a|b`; `None` for a single one. An agent has them from a text search: `a\|b` and `a\(|b(`.
pub fn names_in(symbol: &str) -> Option<Vec<String>> {
    // In the name that a server gives to `it("a|b", …)` the bar belongs to the text.
    let quotes = ["\"", "`", "('"];
    if !symbol.contains('|') || quotes.iter().any(|quote| symbol.contains(quote)) {
        return None;
    }
    let mut names: Vec<String> = Vec::new();
    for part in symbol.split('|') {
        let part = part.replace('\\', "");
        let name = part.trim();
        let bare = |name: &str| name.trim_end_matches(['(', ')', ' ']).to_owned();
        let known = names.iter().any(|known| bare(known) == bare(name));
        if !bare(name).is_empty() && !known {
            names.push(name.to_owned());
        }
    }
    Some(names)
}

/// Which part of a long list.
#[derive(Debug, Clone, Copy, Args)]
pub struct PageArgs {
    /// Items on a page, at most 1000; from 100 on, a rest of up to 50 comes along
    #[arg(long, value_name = "N", default_value = "100", value_parser = parse_items)]
    pub limit: u16,
    /// Where the next page begins, as the answer before gave it, such as 100/315-3fa9c1
    #[arg(long, value_name = "OFFSET")]
    pub offset: Option<Offset>,
    /// Everything at once instead of pages, whatever --limit says; the output may then be 1048576 bytes long
    #[arg(long)]
    pub all: bool,
}

impl PageArgs {
    pub fn page(self) -> Page {
        Page::asked(self.offset, self.limit, self.all)
    }
}

/// A piece of one file.
#[derive(Debug, Clone, Args)]
pub struct RangeArgs {
    /// The file the code is in
    #[arg(long)]
    pub file: String,
    /// The code itself, which stands in FILE only once
    #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    pub text: Option<String>,
    /// Where the code begins, both numbers from 1, the column in characters
    #[arg(long, value_name = "LINE:COLUMN", value_parser = parse_position)]
    pub position: Option<SourcePosition>,
    /// Where it ends, after its last character; without it the place is a point
    #[arg(long, value_name = "LINE:COLUMN", value_parser = parse_position, requires = "position")]
    pub end: Option<SourcePosition>,
    /// Only actions of this kind and those below it: quickfix, refactor, refactor.extract, source.organizeImports, …
    #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GroupBy {
    Symbol,
}

fn one_symbol() -> ArgGroup {
    ArgGroup::new("target")
        .args(["symbol", "locator"])
        .required(true)
}

/// A symbol next to a position is compared with what stands there.
fn one_place() -> ArgGroup {
    ArgGroup::new("target")
        .args(["symbol", "locator", "position"])
        .required(true)
        .multiple(true)
}

/// A symbol next to a locator is compared with what the locator names.
fn one_or_both() -> ArgGroup {
    one_symbol().multiple(true)
}

fn one_range() -> ArgGroup {
    ArgGroup::new("range")
        .args(["text", "position"])
        .required(true)
}

fn diagnosed() -> ArgGroup {
    ArgGroup::new("target")
        .args(["symbol", "locator", "file", "all"])
        .required(true)
        .multiple(true)
}

/// A caller that wants everything asks for more than there can be: it gets the most there is, and `truncated` when that
/// is not all.
fn parse_items(text: &str) -> Result<u16, String> {
    up_to(text, 1000)
}

fn parse_symbols(text: &str) -> Result<u16, String> {
    up_to(text, 200)
}

/// Agents write 0 for "no uses", next to the parts that they do want.
fn parse_uses(text: &str) -> Result<u16, String> {
    if text == "0" {
        Ok(0)
    } else {
        parse_items(text)
    }
}

fn up_to(text: &str, most: u16) -> Result<u16, String> {
    if text.is_empty() || !text.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err("it must be a whole number".to_owned());
    }
    // All that can fail now is that the number is too large.
    let count: u16 = text.parse().unwrap_or(most);
    if count == 0 {
        return Err("it must be at least 1".to_owned());
    }
    Ok(count.min(most))
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Find symbols by a part of their name, or by a path such as Type/method
    Find {
        /// A part of a name, or a path whose last name may be a part
        pattern: String,
        /// Only this file's symbols
        #[arg(long)]
        file: Option<String>,
        /// Only files in this directory
        #[arg(long, value_name = "DIR")]
        scope: Option<String>,
        /// function, method, struct, …
        #[arg(long, value_parser = parse_kind)]
        kind: Option<SymbolKind>,
        /// Largest number of symbols, at most 200
        #[arg(long, value_name = "N", default_value = "20", value_parser = parse_symbols)]
        limit: u16,
        /// Where the next symbols begin, as the answer before gave it
        #[arg(long, value_name = "OFFSET")]
        offset: Option<Offset>,
        /// Everything at once instead of the best, whatever --limit says; the output may then be 1048576 bytes long
        #[arg(long)]
        all: bool,
    },
    /// List the symbols of one file
    Outline {
        /// A file in the workspace
        file: String,
        /// Levels to show; 1 is the top level only
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..))]
        depth: Option<u16>,
        /// List what is in a Rust module `tests` too, instead of only how much
        #[arg(long)]
        tests: bool,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Print the full definition of one symbol
    #[command(group = one_symbol())]
    Read {
        #[command(flatten)]
        target: SymbolArgs,
        /// Lines to skip, as the answer before gave it when it was too long
        #[arg(long, value_name = "OFFSET")]
        offset: Option<Offset>,
        /// The whole definition at once, up to 1048576 bytes
        #[arg(long)]
        all: bool,
    },
    /// List the uses that the language server knows of a symbol, or of several in one call: a|Type/b
    #[command(group = one_place())]
    Refs {
        #[command(flatten)]
        target: PlaceArgs,
        #[command(flatten)]
        page: PageArgs,
        /// Only the uses in this file or directory; --file is where the symbol is defined
        #[arg(long = "in", id = "in", value_name = "PATH")]
        within: Option<String>,
        /// Name the definition each use stands in
        #[arg(long, value_enum)]
        group_by: Option<GroupBy>,
        /// Add the line of each use; `--format compact` always has it
        #[arg(long)]
        include_source: bool,
        /// Only how many uses each file has, of all of them whatever --limit says
        #[arg(long, conflicts_with_all = ["include_source", "offset"])]
        count: bool,
        /// List the symbol's own definition too
        #[arg(long)]
        include_declaration: bool,
        /// How many symbols one question is about: their warnings share the lines that they show.
        #[arg(skip = 1_usize)]
        among: usize,
    },
    /// List the uses that a change has forgotten: of what it removed, moved or gave another signature or type
    Changes {
        /// The branch or commit it began from, such as main; HEAD is what is not committed
        #[arg(value_name = "BASE", default_value = "HEAD")]
        base: String,
    },
    /// List who calls a function, or what it calls, as far as the language server knows
    #[command(group = one_place())]
    Calls {
        #[command(flatten)]
        target: PlaceArgs,
        /// What it calls, instead of who calls it
        #[arg(long)]
        outgoing: bool,
        /// How many calls away from the function; 1 is the direct ones
        #[arg(long, value_name = "N", default_value = "1", value_parser = clap::value_parser!(u8).range(1..=10))]
        depth: u8,
        #[command(flatten)]
        page: PageArgs,
    },
    /// Show where a symbol is defined, or, with the file and position of a call, whose method it calls
    #[command(group = one_place())]
    Definition {
        #[command(flatten)]
        target: PlaceArgs,
    },
    /// Show where a symbol is declared, such as the trait's method of an impl's
    #[command(group = one_place())]
    Declaration {
        #[command(flatten)]
        target: PlaceArgs,
    },
    /// Show where the type of a symbol is defined
    #[command(group = one_place())]
    TypeDefinition {
        #[command(flatten)]
        target: PlaceArgs,
    },
    /// List the implementations of a trait, interface or method
    #[command(group = one_place())]
    Implementations {
        #[command(flatten)]
        target: PlaceArgs,
    },
    /// Show the type, signature and documentation of a symbol
    #[command(group = one_place())]
    Hover {
        #[command(flatten)]
        target: PlaceArgs,
    },
    /// List the language server's diagnostics of a file, a symbol, or the workspace
    #[command(group = diagnosed())]
    Diagnostics {
        #[command(flatten)]
        target: SymbolArgs,
        /// The whole workspace, where the server supports it
        #[arg(long, conflicts_with_all = ["symbol", "file", "kind", "locator"])]
        all: bool,
        /// Largest number of items, at most 1000
        #[arg(long, value_name = "N", default_value = "50", value_parser = parse_items)]
        limit: u16,
    },
    /// Show a symbol, or several (a|Type/b), with source, uses and diagnostics
    #[command(group = one_symbol())]
    #[command(group = ArgGroup::new("uses").args(["refs", "count"]).multiple(true))]
    Inspect {
        #[command(flatten)]
        target: SymbolArgs,
        /// Add the full definition
        #[arg(long)]
        source: bool,
        /// Add up to N uses, each with its line; at most 1000
        #[arg(long, value_name = "N", value_parser = parse_uses)]
        refs: Option<u16>,
        /// Name the definition each use stands in
        #[arg(long, value_enum, requires = "uses")]
        group_by: Option<GroupBy>,
        /// Add only how many uses each file has, of all of them
        #[arg(long)]
        count: bool,
        /// Add the diagnostics in the definition
        #[arg(long)]
        diagnostics: bool,
        /// As that of `refs`.
        #[arg(skip = 1_usize)]
        among: usize,
    },
    /// List what the language server offers to do with a piece of code: fixes, imports, extractions and the like
    #[command(group = one_range())]
    Actions {
        #[command(flatten)]
        place: RangeArgs,
    },
    /// Preview one of the offers that `scia actions` lists for the same place
    #[command(group = one_range())]
    Act {
        /// The whole `title` of the action
        title: String,
        #[command(flatten)]
        place: RangeArgs,
    },
    /// Preview the replacement of one whole definition; `scia apply` then writes it
    #[command(group = one_or_both())]
    Replace(EditArgs),
    /// Preview new text before or after one definition, on lines of its own
    ///
    /// No blank line is added around the text: put the ones you want into it.
    #[command(group = one_or_both())]
    Insert {
        #[command(flatten)]
        side: SideArgs,
        #[command(flatten)]
        edit: EditArgs,
    },
    /// Preview the rename of one symbol at every use the language server knows; `scia apply` then writes it
    Rename {
        /// The symbol and its new name; with --locator only the new name
        #[arg(required = true, num_args = 1..=2, value_names = ["SYMBOL", "NEW_NAME"])]
        names: Vec<String>,
        /// The symbol's file
        #[arg(long)]
        file: Option<String>,
        /// function, method, struct, …
        #[arg(long, value_parser = parse_kind)]
        kind: Option<SymbolKind>,
        /// A locator from an earlier answer, instead of SYMBOL
        #[arg(long, value_name = "JSON", value_parser = parse_locator, conflicts_with_all = ["file", "kind"])]
        locator: Option<SourceLocator>,
        /// You have looked at what the server does not know; `apply` asks nothing
        #[arg(long)]
        mentions_checked: bool,
    },
    /// Preview the deletion of one unused definition; in Rust not of a `pub` one
    #[command(group = one_symbol())]
    Delete {
        #[command(flatten)]
        target: SymbolArgs,
        /// Go on although the name stands elsewhere, after a look at the lines that `still_mentioned` lists
        #[arg(long)]
        mentions_checked: bool,
    },
    /// Show or discard a preview
    Preview {
        #[command(subcommand)]
        command: PreviewCommand,
    },
    /// Write exactly what a preview shows; a second apply of the same ID writes nothing
    ///
    /// --timeout does not bound it: ended in the middle, it would leave some files written and others not.
    Apply {
        /// The `previewId` of a preview
        id: String,
        /// You have looked at the lines under `still_mentioned`
        #[arg(long)]
        mentions_checked: bool,
        /// Tell which diagnostics came and went in the files written, in TypeScript and Svelte also in users of it
        #[arg(long)]
        diagnostics: bool,
    },
    /// Show what an apply did
    Receipt {
        #[command(subcommand)]
        command: ReceiptCommand,
    },
    /// Show applies that were interrupted
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    /// Tell whether scia can work here, and the next step for each problem
    Doctor {
        /// Start the language server, wait for its index, and tell which commands it supports
        #[arg(long)]
        start: bool,
    },
    /// Make scia ready for all your projects: install and configure the language servers, unless you have a configuration
    /// of your own, and connect Claude Code and OpenCode to `scia mcp`
    Setup {
        /// Connect them to `scia mcp --repl`: one tool that runs Python, instead of one for each command
        #[arg(long)]
        repl: bool,
        /// Take back what it has done, and leave what is yours: a configuration that you wrote or changed, and rust-analyzer
        #[arg(long, conflicts_with = "repl")]
        remove: bool,
    },
    /// Tell how many tokens `scia mcp` has saved the agents on this machine, by estimate
    Gain {
        /// How many days back, with today
        #[arg(long, value_name = "N", default_value = "30", value_parser = clap::value_parser!(u16).range(1..=3650))]
        days: u16,
        /// One line only, for the status line of an agent
        #[arg(long)]
        line: bool,
    },
    /// Describe the arguments and the answer of a command; without COMMAND list the commands
    Schema {
        /// A command, such as `find` or `preview show`
        #[arg(value_name = "COMMAND", num_args = 0..=2)]
        command: Vec<String>,
    },
    /// Install the instructions that teach a coding agent to use scia
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// Serve the commands as tools to an MCP client over standard input and output, or with --repl as functions of one
    /// tool that runs Python; `mcp install` adds it to a client
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Show the versions of scia and its backend
    Version,
}

#[derive(Debug, Clone, Args)]
pub struct EditArgs {
    /// name, Type/method, or /name at the top level
    pub symbol: Option<String>,
    /// The symbol's file
    #[arg(long)]
    pub file: Option<String>,
    /// function, method, struct, …
    #[arg(long, value_parser = parse_kind, requires = "symbol", conflicts_with = "locator")]
    pub kind: Option<SymbolKind>,
    /// The locator that `scia read` gave; the edit is refused when the file has changed since
    #[arg(long, value_name = "JSON", value_parser = parse_locator, conflicts_with = "expected_digest")]
    pub locator: Option<SourceLocator>,
    /// Digest of the file as you read it, instead of a locator, to be refused when it has changed since; needs SYMBOL and --file
    #[arg(long, value_name = "SHA256", value_parser = parse_digest, requires_all = ["symbol", "file"])]
    pub expected_digest: Option<String>,
    #[command(flatten)]
    pub text: TextArgs,
}

#[derive(Debug, Clone, Args)]
#[group(required = true, multiple = false)]
pub struct TextArgs {
    /// Read the new text from standard input
    #[arg(long)]
    pub stdin: bool,
    /// Read the new text from a file
    #[arg(long, value_name = "PATH")]
    pub from_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Args)]
#[group(required = true, multiple = false)]
pub struct SideArgs {
    /// Before the first line of the definition, its attributes and doc comments included
    #[arg(long)]
    pub before: bool,
    /// After the last line of the definition
    #[arg(long)]
    pub after: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum PreviewCommand {
    /// Show the diff of a preview, and why it can no longer be applied
    Show {
        /// The `previewId` of a preview
        id: String,
    },
    /// Delete a preview; no source file changes
    Discard {
        /// The `previewId` of a preview
        id: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ReceiptCommand {
    /// Show what one apply did
    Show {
        /// The ID of the preview or of the receipt
        id: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum RecoveryCommand {
    /// Show whether an apply was interrupted, and which files it touched
    Status,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SkillCommand {
    /// Write the skill's files for one client; files you changed are kept
    Install {
        /// The client that will read the skill
        #[arg(long, value_enum)]
        target: Client,
        /// For all your projects instead of this one
        #[arg(long)]
        user: bool,
        /// Overwrite files that were changed, or that scia did not install
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum McpCommand {
    /// Add `scia mcp` to the MCP servers of one client, by the client's own command
    Install {
        /// The client that will start the server
        #[arg(long, value_enum)]
        target: Client,
        /// For all your projects instead of this one
        #[arg(long)]
        user: bool,
        /// Add `scia mcp --repl`: one tool that runs Python, instead of one for each command
        #[arg(long)]
        repl: bool,
    },
}

/// A coding agent that reads skills and starts MCP servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Client {
    Claude,
    Opencode,
}

impl Client {
    /// As `--target` takes it, which is also the name of its program.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Opencode => "opencode",
        }
    }
}

impl Command {
    fn wants_all(&self) -> bool {
        match self {
            Self::Find { all, .. } | Self::Read { all, .. } => *all,
            Self::Outline { page, .. } | Self::Refs { page, .. } | Self::Calls { page, .. } => {
                page.all
            }
            _ => false,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Find { .. } => "find",
            Self::Outline { .. } => "outline",
            Self::Read { .. } => "read",
            Self::Refs { .. } => "refs",
            Self::Changes { .. } => "changes",
            Self::Calls { .. } => "calls",
            Self::Definition { .. } => "definition",
            Self::Declaration { .. } => "declaration",
            Self::TypeDefinition { .. } => "type-definition",
            Self::Implementations { .. } => "implementations",
            Self::Hover { .. } => "hover",
            Self::Diagnostics { .. } => "diagnostics",
            Self::Inspect { .. } => "inspect",
            Self::Replace(_) => "replace",
            Self::Insert { .. } => "insert",
            Self::Actions { .. } => "actions",
            Self::Act { .. } => "act",
            Self::Rename { .. } => "rename",
            Self::Delete { .. } => "delete",
            Self::Preview {
                command: PreviewCommand::Show { .. },
            } => "preview show",
            Self::Preview {
                command: PreviewCommand::Discard { .. },
            } => "preview discard",
            Self::Apply { .. } => "apply",
            Self::Receipt { .. } => "receipt show",
            Self::Recovery { .. } => "recovery status",
            Self::Doctor { .. } => "doctor",
            Self::Setup { .. } => "setup",
            Self::Gain { .. } => "gain",
            Self::Schema { .. } => "schema",
            Self::Skill { .. } => "skill install",
            Self::Mcp { .. } => "mcp install",
            Self::Version => "version",
        }
    }
}

pub enum Parsed {
    Run(Box<Cli>),
    /// Help, or the command line was refused.
    Exit(Report),
}

pub fn parse(arguments: &[OsString]) -> Parsed {
    let parsed = Cli::try_parse_from(arguments).and_then(|cli| {
        let refusal = refused_workspaces(&cli, arguments).or_else(|| refused_symbols(&cli.command));
        refusal.map_or(Ok(cli), |message| {
            Err(Cli::command().error(ErrorKind::ArgumentConflict, message))
        })
    });
    let error = match parsed {
        Ok(mut cli) => {
            let for_a_person = matches!(cli.command, Command::Setup { .. } | Command::Gain { .. });
            if for_a_person && !names_format(arguments) {
                cli.options.format = Format::Compact;
            }
            return Parsed::Run(Box::new(cli));
        }
        Err(error) => error,
    };
    let text = error.render().to_string();
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        return Parsed::Exit(Report {
            text,
            exit: 0,
            on_stderr: false,
            record: None,
        });
    }
    let failure = Failure::new("invalid_arguments", Exit::Input, complaint(&text));
    let format = requested_format(arguments);
    let mut report = Report::failure(None, None, &failure, format, format.default_bytes());
    report.on_stderr = format == Format::Compact;
    Parsed::Exit(report)
}

/// Why the command cannot work in the workspaces it was given.
fn refused_workspaces(cli: &Cli, arguments: &[OsString]) -> Option<String> {
    let given = cli.options.workspace.len();
    // Clap keeps only one side of a global option that stands both before and after the command's name.
    let written = arguments
        .iter()
        .take_while(|argument| *argument != "--")
        .filter(|argument| {
            let bytes = argument.as_encoded_bytes();
            bytes == b"--workspace" || bytes.starts_with(b"--workspace=")
        })
        .count();
    if written.max(given) <= 1 {
        return None;
    }
    let Command::Find {
        file,
        scope,
        offset,
        ..
    } = &cli.command
    else {
        let name = cli.command.name();
        return Some(format!(
            "{name} works in one workspace; only find takes several --workspace"
        ));
    };
    if written > given {
        return Some("put every --workspace on the same side of the word find".to_owned());
    }
    if file.is_some() || scope.is_some() {
        return Some("--file and --scope name a place in one workspace, not in several".to_owned());
    }
    if offset.is_some() {
        return Some("--offset goes on in one workspace: ask each alone".to_owned());
    }
    (given > MAX_WORKSPACES)
        .then(|| format!("find takes at most {MAX_WORKSPACES} --workspace, not {given}"))
}

/// Why the command cannot answer for all the symbols it was given.
fn refused_symbols(command: &Command) -> Option<String> {
    let (symbol, position, offset) = match command {
        Command::Refs { target, page, .. } => (&target.symbol.symbol, target.position, page.offset),
        Command::Inspect { target, .. } => (&target.symbol, None, None),
        Command::Find { pattern, .. } => {
            return names_in(pattern).map(|_| {
                "find takes one part of a name, not a|b: ask for each by itself. A bar in the title of a test needs \
                 the quote before it, as in (\"a|b"
                    .to_owned()
            });
        }
        Command::Read { target, .. }
        | Command::Calls {
            target: PlaceArgs { symbol: target, .. },
            ..
        }
        | Command::Definition {
            target: PlaceArgs { symbol: target, .. },
        }
        | Command::Declaration {
            target: PlaceArgs { symbol: target, .. },
        }
        | Command::TypeDefinition {
            target: PlaceArgs { symbol: target, .. },
        }
        | Command::Implementations {
            target: PlaceArgs { symbol: target, .. },
        }
        | Command::Hover {
            target: PlaceArgs { symbol: target, .. },
        } => {
            let name = command.name();
            let several = target.symbol.as_deref().and_then(names_in);
            return several.map(|_| {
                format!("{name} takes one symbol; `inspect` and `refs` take several, as a|b")
            });
        }
        _ => return None,
    };
    let count = names_in(symbol.as_deref()?)?.len();
    if position.is_some() {
        return Some("--position is the place of one symbol: ask for it alone".to_owned());
    }
    if offset.is_some() {
        return Some("--offset goes on with the uses of one symbol: ask for it alone".to_owned());
    }
    match count {
        0 => Some("no symbol stands around the `|`".to_owned()),
        1..=MAX_SYMBOLS => None,
        _ => Some(format!(
            "{} takes at most {MAX_SYMBOLS} symbols, not {count}",
            command.name()
        )),
    }
}

/// Clap's text without its usage and hints, on one line.
fn complaint(text: &str) -> String {
    let text = text.strip_prefix("error: ").unwrap_or(text);
    let end = ["\n\nUsage:", "\n\nFor more information"]
        .iter()
        .filter_map(|mark| text.find(mark))
        .min()
        .unwrap_or(text.len());
    text[..end].split_whitespace().collect::<Vec<_>>().join(" ")
}

fn names_format(arguments: &[OsString]) -> bool {
    arguments.iter().any(|argument| {
        let bytes = argument.as_encoded_bytes();
        bytes == b"--format" || bytes.starts_with(b"--format=")
    })
}

/// The format the caller asked for on a command line clap has refused.
fn requested_format(arguments: &[OsString]) -> Format {
    let compact = arguments
        .iter()
        .any(|argument| argument == "--format=compact")
        || arguments
            .windows(2)
            .any(|pair| pair[0] == "--format" && pair[1] == "compact");
    if compact {
        Format::Compact
    } else {
        Format::Json
    }
}

pub(crate) fn parse_duration(text: &str) -> Result<Duration, String> {
    let digits = text.trim_end_matches(|character: char| !character.is_ascii_digit());
    let unit_ms = match &text[digits.len()..] {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        _ => return Err("use a number and ms, s or m".to_owned()),
    };
    digits
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| digits.parse::<u64>().ok()?.checked_mul(unit_ms))
        .flatten()
        .map(Duration::from_millis)
        .filter(|duration| !duration.is_zero() && *duration <= MAX_TIMEOUT)
        .ok_or_else(|| "use a whole number, more than zero and at most 24 hours".to_owned())
}

fn parse_max_bytes(text: &str) -> Result<usize, String> {
    text.parse()
        .ok()
        .filter(|bytes| *bytes >= 1024)
        .ok_or_else(|| "use a number of at least 1024".to_owned())
}

fn parse_kind(text: &str) -> Result<SymbolKind, String> {
    let name = text.to_ascii_lowercase();
    // One goes by the name of its file, and has the kind of that.
    let name = if name == "component" { "file" } else { &name };
    SymbolKind::parse(name).ok_or_else(|| {
        "use a symbol kind, such as function, method, struct, enum, interface or module".to_owned()
    })
}

/// From the one-based numbers people and compilers use to the backend's zero-based ones.
fn parse_position(text: &str) -> Result<SourcePosition, String> {
    let number = |text: &str| text.parse::<u32>().ok()?.checked_sub(1);
    text.split_once(':')
        .and_then(|(line, column)| {
            Some(SourcePosition {
                line: number(line)?,
                column: number(column)?,
            })
        })
        .ok_or_else(|| "use LINE:COLUMN, both numbers from 1".to_owned())
}

fn parse_locator(text: &str) -> Result<SourceLocator, String> {
    serde_json::from_str(text).map_err(|error| error.to_string())
}

fn parse_digest(text: &str) -> Result<String, String> {
    let digits = text.strip_prefix("sha256:").unwrap_or_default();
    let valid = digits.len() == 64
        && digits
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    valid
        .then(|| text.to_owned())
        .ok_or_else(|| "use sha256: and 64 lowercase hex digits, as in a locator".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bar_parts_symbols_but_not_the_text_in_one() {
        let names = |symbol| names_in(symbol).unwrap_or_default();
        assert_eq!(names("a\\|T/b\\(|a("), ["a", "T/b("]);
        assert_eq!(names("Args<'a>/push|b"), ["Args<'a>/push", "b"]);
        for one in ["a", "it(\"a|b\") callback", "it('a|b') callback", "`a|b`"] {
            assert_eq!(names_in(one), None, "{one}");
        }
    }

    fn parsed(words: &[&str]) -> Parsed {
        let arguments: Vec<OsString> = words.iter().map(OsString::from).collect();
        parse(&arguments)
    }

    fn refusal(words: &[&str]) -> Report {
        match parsed(words) {
            Parsed::Exit(report) => report,
            Parsed::Run(cli) => panic!("{cli:?}"),
        }
    }

    #[test]
    fn durations_need_a_unit_and_a_positive_whole_number() {
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("24m"), Ok(Duration::from_secs(24 * 60)));
        for text in [
            "",
            "s",
            "30",
            "0s",
            "-1s",
            "+1s",
            "1.5s",
            "1h",
            "1 s",
            "1441m",
            "99999999999999999999s",
            "18446744073709551615m",
        ] {
            assert!(parse_duration(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_refused_command_line_is_one_envelope_or_one_line() {
        let json = refusal(&["scia", "find"]);
        assert_eq!((json.exit, json.on_stderr), (2, false));
        let envelope: serde_json::Value = serde_json::from_str(&json.text).unwrap();
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], "invalid_arguments");
        assert!(
            envelope["error"]["message"]
                .as_str()
                .unwrap()
                .contains("<PATTERN>")
        );

        let compact = refusal(&["scia", "find", "--format", "compact"]);
        assert_eq!((compact.exit, compact.on_stderr), (2, true));
        assert_eq!(compact.text.matches('\n').count(), 1);
        assert_eq!(refusal(&["scia"]).exit, 2);
    }

    #[test]
    fn only_find_takes_several_workspaces_and_none_is_dropped_in_silence() {
        let two = ["--workspace", "a", "--workspace=b"];
        let find = [&["scia", "find", "x"][..], &two].concat();
        for words in [&find, &[&["scia"], &two[..], &["find", "x"]].concat()] {
            let Parsed::Run(cli) = parsed(words) else {
                panic!("{words:?}");
            };
            assert_eq!(cli.options.workspace, ["a", "b"].map(PathBuf::from));
        }
        let eight = ["--workspace=a"; 8];
        assert!(matches!(
            parsed(&[&find[..3], &eight].concat()),
            Parsed::Run(_)
        ));

        let split = [&["scia", "--workspace", "a", "find", "x"][..], &two[2..]].concat();
        let around = ["scia", "--workspace=a", "refs", "x", "--workspace=b"];
        for (words, reason) in [
            (split.clone(), "same side"),
            (around.to_vec(), "refs works in one workspace"),
            ([&["scia", "read", "x"], &two[..]].concat(), "read works"),
            ([&["scia", "apply", "x"], &two[..]].concat(), "apply works"),
            ([&find[..], &["--file", "a.rs"]].concat(), "--file"),
            ([&find[..], &["--scope", "src"]].concat(), "--scope"),
            ([&find[..], &["--offset", "20"]].concat(), "--offset"),
            ([&find[..], &eight[1..]].concat(), "at most 8"),
        ] {
            let refused = refusal(&words);
            assert_eq!(refused.exit, 2, "{words:?}");
            assert!(refused.text.contains(reason), "{}", refused.text);
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let mut words: Vec<OsString> = split.iter().map(OsString::from).collect();
            words.splice(1..3, [OsString::from_vec(b"--workspace=/x\xff".to_vec())]);
            assert!(matches!(parse(&words), Parsed::Exit(refused) if refused.exit == 2));
        }
        // After `--` it is the pattern, not the option.
        let pattern = ["scia", "find", "--workspace=a", "--", "--workspace"];
        assert!(matches!(parsed(&pattern), Parsed::Run(_)));
    }

    #[test]
    fn who_wants_all_gets_it_without_a_smaller_limit_of_its_own() {
        let largest = |words: &[&str]| match parsed(words) {
            Parsed::Run(cli) => cli.max_bytes(),
            Parsed::Exit(refused) => panic!("{}", refused.text),
        };
        for command in ["find", "outline", "read", "refs", "calls"] {
            let words = ["scia", command, "x", "--format", "compact"];
            assert!(largest(&words) < 32 * 1024, "{command}");
            let all = [&words[..], &["--all"]].concat();
            assert_eq!(largest(&all), 1024 * 1024, "{command}");
            let limited = [&all[..], &["--max-output-bytes", "2000"]].concat();
            assert_eq!(largest(&limited), 2000, "{command}");
        }
    }

    #[test]
    fn help_is_plain_text() {
        for words in [["scia", "--help"], ["scia", "find"]] {
            let words = [&words[..], &["--help"]].concat();
            let help = refusal(&words);
            assert_eq!((help.exit, help.on_stderr), (0, false));
            assert!(help.text.contains("Usage: scia"));
        }
    }

    #[test]
    fn a_locator_excludes_every_other_way_to_name_the_symbol() {
        let locator =
            r#"{"workspace":"/w","file":"a.rs","startByte":0,"endByte":1,"digest":"sha256:0"}"#;
        assert!(matches!(
            parsed(&["scia", "read", "--locator", locator]),
            Parsed::Run(_)
        ));
        for other in [&["name"][..], &["--file", "a.rs"], &["--kind", "method"]] {
            let words = [&["scia", "read", "--locator", locator], other].concat();
            assert_eq!(refusal(&words).exit, 2, "{other:?}");
        }
        let position = ["scia", "refs", "--locator", locator, "--position", "1:1"];
        assert_eq!(refusal(&position).exit, 2);
        assert_eq!(refusal(&["scia", "read"]).exit, 2);
        assert_eq!(refusal(&["scia", "read", "--locator", "{}"]).exit, 2);
    }

    #[test]
    fn a_position_is_one_based_and_needs_its_file() {
        let at = |line, column| Ok(SourcePosition { line, column });
        assert_eq!(parse_position("1:1"), at(0, 0));
        assert_eq!(parse_position("10:27"), at(9, 26));
        for text in ["", "3", "0:1", "1:0", "1:", ":1", "1:2:3", "-1:1"] {
            assert!(parse_position(text).is_err(), "{text:?}");
        }
        let position = ["scia", "refs", "--file", "a.rs", "--position", "1:1"];
        assert!(matches!(parsed(&position), Parsed::Run(_)));
        let beside = |name| [&position[..], &[name]].concat();
        assert!(matches!(parsed(&beside("name")), Parsed::Run(_)));
        assert_eq!(refusal(&beside("a|b")).exit, 2);
        let title = ["scia", "find", "it(\"a|b\") callback"];
        assert!(matches!(parsed(&title), Parsed::Run(_)));
        for words in [&["--position", "1:1"][..], &["--file", "a.rs"], &[]] {
            let words = [&["scia", "refs"], words].concat();
            assert_eq!(refusal(&words).exit, 2, "{words:?}");
        }
    }

    #[test]
    fn diagnostics_without_a_target_name_the_three_there_are() {
        let refused = refusal(&["scia", "diagnostics"]);
        assert_eq!(refused.exit, 2);
        for target in ["--file", "SYMBOL", "--all"] {
            assert!(refused.text.contains(target), "{}", refused.text);
        }
        assert_eq!(
            refusal(&["scia", "diagnostics", "--all", "--file", "a.rs"]).exit,
            2
        );
    }

    #[test]
    fn an_edit_takes_one_text_one_place_and_one_proof() {
        let locator =
            r#"{"workspace":"/w","file":"a.rs","startByte":0,"endByte":1,"digest":"sha256:0"}"#;
        let digest = format!("sha256:{}", "a".repeat(64));
        let runs = |words: &[&str]| matches!(parsed(words), Parsed::Run(_));
        let by_digest = ["--expected-digest", digest.as_str()];
        assert!(runs(&["scia", "replace", "--locator", locator, "--stdin"]));
        assert!(runs(
            &[
                &["scia", "replace", "f", "--file", "a.rs", "--stdin"][..],
                &by_digest
            ]
            .concat()
        ));
        assert!(runs(&[
            "scia",
            "insert",
            "f",
            "--after",
            "--from-file",
            "x",
            "--locator",
            locator
        ]));
        for words in [
            &["replace", "--locator", locator][..],
            &[
                "replace",
                "--locator",
                locator,
                "--stdin",
                "--from-file",
                "x",
            ],
            &["replace", "f", "--stdin", by_digest[0], by_digest[1]],
            &[
                "replace",
                "--file",
                "a.rs",
                "--stdin",
                by_digest[0],
                by_digest[1],
            ],
            &[
                "replace",
                "f",
                "--file",
                "a.rs",
                "--stdin",
                by_digest[0],
                "sha256:0",
            ],
            &["insert", "--locator", locator, "--stdin"],
            &[
                "insert",
                "--locator",
                locator,
                "--stdin",
                "--before",
                "--after",
            ],
            &["rename"],
            &["rename", "a", "b", "c"],
            &["rename", "b", "--locator", locator, "--file", "a.rs"],
        ] {
            assert_eq!(refusal(&[&["scia"], words].concat()).exit, 2, "{words:?}");
        }
    }
}
