#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use scia::cli::{self, Cli, Parsed};
use scia::commands;
use scia::edit;
use scia::output::{Exit, Failure, Format, Report};
use serde_json::json;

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
    match cli::parse(&arguments) {
        Parsed::Run(cli) => finish(&watched(*cli)),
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
        eprintln!("scia: run `scia recovery status` for the values. {advice}");
    }
    exit
}

/// Runs the command on its own thread, because the backend's read from a hung Owner has no time limit.
fn watched(cli: Cli) -> Report {
    let options = cli.options.clone();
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
                "the backend did not answer in time",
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
        options.format,
        options.max_bytes(),
    )
}

fn finish(report: &Report) -> ExitCode {
    // A reader that closed the pipe has nobody left to tell.
    let _ = if report.on_stderr {
        std::io::stderr().write_all(report.text.as_bytes())
    } else {
        std::io::stdout().write_all(report.text.as_bytes())
    };
    ExitCode::from(report.exit)
}
