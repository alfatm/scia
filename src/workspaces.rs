//! One `find` in several workspaces: a session for each as if it had been asked alone, and one bounded answer.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::backend::canonical_root;
use crate::cli::Cli;
use crate::commands::{Answer, in_one_workspace};
use crate::output::{Completeness, Exit, Failure, Meta, Warning, meta_json, share, without_middle};

/// A server that has to start takes the machine for itself, so more at once would only slow each other down.
const AT_ONCE: usize = 2;

/// What a workspace gets to report its own timeout. Less than the process's watchdog allows, which would drop the answers
/// of the others.
const GRACE: Duration = Duration::from_secs(1);

/// Of one workspace's error, whose text a server may have written.
const MAX_MESSAGE_CHARACTERS: usize = 300;

struct Asked {
    /// The canonical root, or the path as it was given when there is none.
    name: String,
    answer: Option<Answer>,
}

/// `limit` is for the whole answer; each workspace is asked for as many, because the others may have none.
pub fn find(cli: &Cli, limit: usize) -> Answer {
    let asked = ask(cli);
    let count = asked.len();
    let mut groups = Vec::new();
    let mut failures = Vec::new();
    for Asked { name, answer } in asked {
        match answer.unwrap_or_else(|| Err(missing())) {
            Ok((mut result, meta)) => groups.push(json!({
                "workspace": name,
                "status": if meta.completeness == Completeness::Partial { "partial" } else { "ok" },
                "items": result["items"].take(),
                "meta": meta_json(&meta),
            })),
            Err(failure) => {
                let message = without_middle(&failure.message, MAX_MESSAGE_CHARACTERS);
                groups.push(json!({
                    "workspace": name,
                    "status": "failed",
                    "error": {"code": failure.code, "message": message, "retry": failure.retry},
                }));
                failures.push((name, failure));
            }
        }
    }
    if failures.len() == count {
        return Err(none_answered(&failures));
    }
    let groups = share(&groups, limit, "limit");
    let mut meta = Meta::without_server();
    let partial = groups.iter().any(|group| group["status"] != "ok");
    meta.completeness = if partial {
        Completeness::Partial
    } else {
        Completeness::Unknown
    };
    let mut reasons: Vec<&str> = groups
        .iter()
        .filter_map(|group| group["meta"]["truncationReason"].as_str())
        .flat_map(|reasons| reasons.split(','))
        .collect();
    reasons.sort_unstable();
    reasons.dedup();
    for reason in reasons {
        meta.truncate(reason);
    }
    if !failures.is_empty() {
        let message = format!(
            "{} of {count} workspaces gave no answer; `scia doctor --workspace PATH` tells what to do",
            failures.len()
        );
        meta.warnings.push(Warning {
            code: "workspaces_failed",
            message,
        });
    }
    Ok((json!({"workspaces": groups}), meta))
}

/// In the order of the command line. Several paths to one root are one workspace.
fn ask(cli: &Cli) -> Vec<Asked> {
    let deadline = Instant::now() + cli.options.timeout;
    let mut asked: Vec<Asked> = Vec::new();
    let mut waiting = VecDeque::new();
    for path in &cli.options.workspace {
        let root = canonical_root(path);
        let shown = root.as_ref().unwrap_or(path);
        let name = shown.display().to_string();
        if asked.iter().any(|known| known.name == name) {
            continue;
        }
        let answer = match root {
            Ok(root) => {
                waiting.push_back((asked.len(), root));
                None
            }
            Err(failure) => Some(Err(failure)),
        };
        asked.push(Asked { name, answer });
    }

    // An even part of the time for each: whoever takes longer keeps running, but no longer holds up the next.
    let patience = cli.options.timeout / u32::try_from(asked.len()).unwrap_or(u32::MAX);
    let end = deadline + GRACE;
    let mut unanswered = waiting.len();
    let (sender, receiver) = mpsc::channel();
    let start = |(at, root)| {
        let (cli, sender) = (cli.clone(), sender.clone());
        // Not joined: the backend's read from a hung Owner has no time limit.
        std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(|| ask_one(cli, root, deadline));
            // The receiver is gone only after the answer was given without this one.
            let _ = sender.send((at, answer.unwrap_or_else(|_| Err(stopped()))));
        });
    };
    waiting.drain(..AT_ONCE.min(waiting.len())).for_each(&start);
    while unanswered > 0 && Instant::now() < end {
        let left = end.saturating_duration_since(Instant::now());
        let wait = if waiting.is_empty() {
            left
        } else {
            left.min(patience)
        };
        let answered = receiver.recv_timeout(wait);
        if let Ok((at, answer)) = answered {
            asked[at].answer = Some(answer);
            unanswered -= 1;
        }
        waiting.pop_front().into_iter().for_each(&start);
    }
    asked
}

fn ask_one(mut cli: Cli, root: PathBuf, deadline: Instant) -> Answer {
    cli.options.workspace = vec![root];
    cli.options.timeout = deadline.saturating_duration_since(Instant::now());
    in_one_workspace(&cli, &mut None)
}

fn stopped() -> Failure {
    let message = "the question stopped without an answer";
    Failure::new("internal_error", Exit::Internal, message)
}

fn missing() -> Failure {
    Failure {
        retry: "safe",
        ..Failure::new(
            "timeout",
            Exit::Unavailable,
            "no answer in the time of the whole command; raise --timeout, or ask this workspace alone",
        )
    }
}

/// What all of them failed with is the failure of the command.
fn none_answered(failures: &[(String, Failure)]) -> Failure {
    let mut code = "workspaces_failed";
    let mut exit = Exit::Unavailable;
    if let [(_, first), rest @ ..] = failures
        && rest.iter().all(|(_, failure)| failure.code == first.code)
    {
        (code, exit) = (first.code, first.exit);
    }
    // The question only reads, so it is worth another try as soon as it is for one of them.
    let retry = ["safe", "after_change"]
        .into_iter()
        .find(|retry| failures.iter().any(|(_, failure)| failure.retry == *retry))
        .unwrap_or("never");
    let told: Vec<String> = failures
        .iter()
        .map(|(name, failure)| {
            let message = without_middle(&failure.message, MAX_MESSAGE_CHARACTERS);
            format!("{name}: {}: {message}", failure.code)
        })
        .collect();
    let message = format!("no workspace gave an answer; {}", told.join("; "));
    Failure {
        retry,
        ..Failure::new(code, exit, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_failure_of_all_is_the_one_they_share() {
        let failed = |code, exit, retry| {
            let failure = Failure {
                retry,
                ..Failure::new(code, exit, "why")
            };
            ("/w".to_owned(), failure)
        };
        let trust = || failed("trust_required", Exit::Conflict, "after_change");
        let same = none_answered(&[trust(), trust()]);
        assert_eq!((same.code, same.exit), ("trust_required", Exit::Conflict));
        assert_eq!(same.retry, "after_change");

        let timeout = failed("timeout", Exit::Unavailable, "safe");
        let mixed = none_answered(&[trust(), timeout]);
        let expected = ("workspaces_failed", Exit::Unavailable, "safe");
        assert_eq!((mixed.code, mixed.exit, mixed.retry), expected);
        assert!(
            mixed
                .message
                .contains("/w: trust_required: why; /w: timeout: why")
        );
    }
}
