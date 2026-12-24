//! The command line.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, Parser, Subcommand};

use crate::output::{Exit, Failure, Format, Report};
use crate::symbols::{SourceLocator, SymbolKind};

const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// Symbol-level code navigation for coding agents, on top of language servers.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "scia",
    disable_help_subcommand = true,
    arg_required_else_help = false,
    after_help = "`scia backend session|trust|capabilities|recovery|state …` manages the language servers behind it."
)]
pub struct Cli {
    #[command(flatten)]
    pub options: GlobalOptions,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Args)]
pub struct GlobalOptions {
    /// Root of the code to work on [default: the enclosing git worktree]
    #[arg(long, global = true, value_name = "PATH")]
    pub workspace: Option<PathBuf>,
    /// Language server to ask, by its name in the backend's configuration
    #[arg(long, global = true, value_name = "NAME")]
    pub server: Option<String>,
    /// Time limit of the whole command: 500ms, 30s, 2m
    #[arg(long, global = true, value_name = "DURATION", default_value = "30s", value_parser = parse_duration)]
    pub timeout: Duration,
    #[arg(long, global = true, value_enum, default_value = "json")]
    pub format: Format,
    /// Largest output, at least 1024 [default: 1048576 for json, 16384 for compact]
    #[arg(long, global = true, value_name = "N", value_parser = parse_max_bytes)]
    pub max_output_bytes: Option<usize>,
}

impl GlobalOptions {
    pub fn max_bytes(&self) -> usize {
        self.max_output_bytes.unwrap_or(self.format.default_bytes())
    }
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Find symbols by a part of their name, or by a path such as Type/method
    Find {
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
        #[arg(long, value_name = "N", default_value = "20", value_parser = clap::value_parser!(u16).range(1..=200))]
        limit: u16,
    },
    /// List the symbols of one file
    Outline {
        file: String,
        /// Levels to show; 1 is the top level only
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..))]
        depth: Option<u16>,
    },
    /// Print the full definition of one symbol
    Read {
        /// name, Type/method, or /name for the top level of a file
        #[arg(required_unless_present = "locator")]
        symbol: Option<String>,
        #[arg(long)]
        file: Option<String>,
        /// function, method, struct, …
        #[arg(long, value_parser = parse_kind)]
        kind: Option<SymbolKind>,
        /// A locator from an earlier answer, instead of SYMBOL
        #[arg(long, value_name = "JSON", value_parser = parse_locator, conflicts_with_all = ["symbol", "file", "kind"])]
        locator: Option<SourceLocator>,
    },
    /// Preview the replacement of one whole definition; `scia apply` then writes it
    Replace(EditArgs),
    /// Preview new text before or after one definition, on lines of its own
    ///
    /// No blank line is added around the text: put the ones you want into it.
    Insert {
        #[command(flatten)]
        place: PlaceArgs,
        #[command(flatten)]
        edit: EditArgs,
    },
    /// Preview the rename of one symbol in every file that uses it; `scia apply` then writes it
    Rename {
        /// The symbol and its new name; with --locator only the new name
        #[arg(required = true, num_args = 1..=2, value_names = ["SYMBOL", "NEW_NAME"])]
        names: Vec<String>,
        #[arg(long)]
        file: Option<String>,
        /// function, method, struct, …
        #[arg(long, value_parser = parse_kind)]
        kind: Option<SymbolKind>,
        /// A locator from an earlier answer, instead of SYMBOL
        #[arg(long, value_name = "JSON", value_parser = parse_locator, conflicts_with_all = ["file", "kind"])]
        locator: Option<SourceLocator>,
    },
    /// Show or discard a preview
    Preview {
        #[command(subcommand)]
        command: PreviewCommand,
    },
    /// Write exactly what a preview shows; a second apply of the same ID writes nothing
    Apply { id: String },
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
    /// Show the versions of scia and its backend
    Version,
}

#[derive(Debug, Clone, Args)]
pub struct EditArgs {
    /// name, Type/method, or /name for the top level of a file
    pub symbol: Option<String>,
    #[arg(long)]
    pub file: Option<String>,
    /// The locator that `scia read` gave; the edit is refused when the file has changed since
    #[arg(long, value_name = "JSON", value_parser = parse_locator, conflicts_with = "expected_digest")]
    pub locator: Option<SourceLocator>,
    /// Digest of the file as you read it, instead of a locator; needs SYMBOL and --file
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
pub struct PlaceArgs {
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
    Show { id: String },
    /// Delete a preview; no source file changes
    Discard { id: String },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ReceiptCommand {
    /// ID is the one of the preview or of the receipt
    Show { id: String },
}

#[derive(Debug, Clone, Subcommand)]
pub enum RecoveryCommand {
    Status,
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Find { .. } => "find",
            Self::Outline { .. } => "outline",
            Self::Read { .. } => "read",
            Self::Replace(_) => "replace",
            Self::Insert { .. } => "insert",
            Self::Rename { .. } => "rename",
            Self::Preview {
                command: PreviewCommand::Show { .. },
            } => "preview show",
            Self::Preview {
                command: PreviewCommand::Discard { .. },
            } => "preview discard",
            Self::Apply { .. } => "apply",
            Self::Receipt { .. } => "receipt show",
            Self::Recovery { .. } => "recovery status",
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
    let error = match Cli::try_parse_from(arguments) {
        Ok(cli) => return Parsed::Run(Box::new(cli)),
        Err(error) => error,
    };
    let text = error.render().to_string();
    if error.kind() == ErrorKind::DisplayHelp {
        return Parsed::Exit(Report {
            text,
            exit: 0,
            on_stderr: false,
        });
    }
    let failure = Failure::new("invalid_arguments", Exit::Input, complaint(&text));
    let format = requested_format(arguments);
    let mut report = Report::failure(None, None, &failure, format, format.default_bytes());
    report.on_stderr = format == Format::Compact;
    Parsed::Exit(report)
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

fn parse_duration(text: &str) -> Result<Duration, String> {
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
    SymbolKind::parse(text).ok_or_else(|| {
        "use a symbol kind, such as function, method, struct, enum, interface or module".to_owned()
    })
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
        assert_eq!(refusal(&["scia", "read"]).exit, 2);
        assert_eq!(refusal(&["scia", "read", "--locator", "{}"]).exit, 2);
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
