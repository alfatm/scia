#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use scia::cli::{self, Cli, Command, Parsed};
use scia::commands;
use scia::edit;
use scia::hint;
use scia::mcp;
use scia::output::{Exit, Failure, Format, Report};
use scia::repl;
use serde_json::json;

/// Without it nothing keeps the code of the REPL from taking all memory of the machine.
#[global_allocator]
static ALLOCATOR: monty_alloc::LimitedAllocator = monty_alloc::LimitedAllocator;

const BACKEND_GROUPS: [&str; 5] = ["session", "trust", "capabilities", "recovery", "state"];

/// The backend's own exit code when a recovery is pending or was refused.
const BACKEND_RECOVERY: u8 = 7;

/// What the command itself gets to report its own timeout before the watchdog does it.
const GRACE: Duration = Duration::from_secs(2);

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().collect();
    let owner = lspctl::owner_entrypoint(&arguments);
    if let Some(code) = owner {
        return code;
    }
    if arguments.get(1).is_some_and(|word| word == "backend") {
        return backend(&arguments);
    }
    let words: Vec<_> = arguments.iter().skip(1).collect();
    match words.as_slice() {
        [mcp] if *mcp == "mcp" => return serve(false),
        [mcp, repl] if *mcp == "mcp" && *repl == "--repl" => return serve(true),
        words if words == repl::SESSION => return ended(repl::session::serve()),
        _ => {}
    }
    if arguments.len() == 2 && arguments[1] == "hint" {
        let said = hint::run();
        if let Some(said) = said {
            // Without it the agent goes on as it would have.
            let _ = writeln!(std::io::stdout(), "{said}");
        }
        return ExitCode::SUCCESS;
    }
    match cli::parse(&arguments) {
        Parsed::Run(cli) => {
            let applied = match &cli.command {
                Command::Apply { id, .. } => Some(id.clone()),
                _ => None,
            };
            let report = watched(*cli);
            finish(&Report {
                record: report.record.or(applied),
                ..report
            })
        }
        Parsed::Exit(report) => finish(&report),
    }
}

fn backend(arguments: &[OsString]) -> ExitCode {
    let rest = &arguments[2..];
    let known = rest
        .first()
        .is_some_and(|group| BACKEND_GROUPS.iter().any(|known| group == known));
    if !known {
        let failure = Failure::new(
            "invalid_arguments",
            Exit::Input,
            format!("scia backend takes one of: {}", BACKEND_GROUPS.join(", ")),
        );
        return finish(&Report::failure(
            Some("backend"),
            None,
            &failure,
            Format::Json,
            usize::MAX,
        ));
    }
    let exit = lspctl::run_cli(
        std::iter::once(OsString::from("lspctl"))
            .chain(rest.iter().cloned())
            .collect(),
    );
    let rolls_back = rest.iter().take(2).eq(["recovery", "rollback"]);
    if rolls_back && exit == ExitCode::from(BACKEND_RECOVERY) {
        // The backend has written its answer itself, and it does not tell the way out of `recovery_failed`.
        let advice = edit::recovery_advice("TRANSACTION_ID", "DIGEST");
        let _ = writeln!(
            std::io::stderr(),
            "scia: run `scia recovery status` for the values. {advice}"
        );
    }
    exit
}

fn serve(repl: bool) -> ExitCode {
    ended(mcp::serve(repl))
}

fn ended(served: std::io::Result<()>) -> ExitCode {
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "scia: the MCP server stopped: {error}");
            ExitCode::from(Exit::Internal as u8)
        }
    }
}

/// Runs the command on its own thread, because the backend's read from a hung Owner has no time limit.
fn watched(cli: Cli) -> Report {
    let (format, max_bytes) = (cli.options.format, cli.max_bytes());
    let command = cli.command.clone();
    let limit = cli.time_limit();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        // The receiver is gone only after the watchdog has already answered.
        let _ = sender.send(commands::run(&cli));
    });
    let answer = match limit {
        Some(limit) => receiver.recv_timeout(limit.saturating_add(GRACE)),
        None => receiver.recv().map_err(RecvTimeoutError::from),
    };
    let failure = match answer {
        Ok(report) => return report,
        Err(RecvTimeoutError::Timeout) => Failure {
            retry: "safe",
            data: json!({"delivery": "unknown"}),
            ..Failure::new(
                "timeout",
                Exit::Unavailable,
                "the backend did not answer in time. Make the same call again, with a longer `--timeout` if that is refused too: what the server has worked out by now it often keeps",
            )
        },
        Err(RecvTimeoutError::Disconnected) => Failure::new(
            "internal_error",
            Exit::Internal,
            "the command stopped without an answer",
        ),
    };
    Report::failure(
        Some(command.name()),
        None,
        &edit::interrupted(&command, failure),
        format,
        max_bytes,
    )
}

fn finish(report: &Report) -> ExitCode {
    let text = report.text.as_bytes();
    if report.on_stderr {
        // There is no other place left to tell of a failure.
        let _ = std::io::stderr().write_all(text);
        return ExitCode::from(report.exit);
    }
    let mut stdout = std::io::stdout();
    let written = stdout.write_all(text).and_then(|()| stdout.flush());
    match written {
        // A reader that closed the pipe has nobody left to tell.
        Err(error) if error.kind() != ErrorKind::BrokenPipe => {
            let record = report.record.as_deref();
            let about = record.map_or(String::new(), |id| format!(" about {id}"));
            let _ = writeln!(
                std::io::stderr(),
                "scia: the answer was lost{about}: cannot write to standard output: {error}"
            );
            ExitCode::from(Exit::Internal as u8)
        }
        _ => ExitCode::from(report.exit),
    }
}
