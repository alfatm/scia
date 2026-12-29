//! One question asked in several workspaces or about several symbols: each as if it had been asked alone, in a session of
//! its own, and one bounded answer. One that fails costs the others nothing.

use std::collections::VecDeque;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::backend::{Shared, canonical_root, text_of, workspace_root};
use crate::cli::{Cli, Command, PlaceArgs};
use crate::commands::{Answer, in_one_workspace};
use crate::output::{
    Completeness, Exit, Failure, Meta, Warning, first, meta_json, share, without_middle,
};

/// A server that has to start takes the machine for itself, so more at once would only slow each other down.
const AT_ONCE: usize = 2;

/// What a question gets to report its own timeout. Less than the process's watchdog allows, which would drop the answers
/// of the others.
const GRACE: Duration = Duration::from_secs(1);

/// Of one error, whose text a server may have written.
const MAX_MESSAGE_CHARACTERS: usize = 300;

/// Of one name that fits several symbols.
const MAX_CANDIDATES: usize = 10;

/// What the questions differ in.
struct Kind {
    /// Of an entry of the answer.
    field: &'static str,
    failed: &'static str,
    plural: &'static str,
    advice: &'static str,
}

const WORKSPACES: Kind = Kind {
    field: "workspace",
    failed: "workspaces_failed",
    plural: "workspaces",
    advice: "`scia doctor --workspace PATH` tells what to do",
};

const SYMBOLS: Kind = Kind {
    field: "symbol",
    failed: "symbols_failed",
    plural: "symbols",
    advice: "what each lacks stands under its name",
};

/// With what the sessions in its workspace share.
type Question = (Cli, Arc<Shared>);

struct Asked {
    /// The canonical root, or the path as it was given when there is none; or the symbol.
    name: String,
    answer: Option<Answer>,
}

/// `limit` is for the whole answer; each workspace is asked for as many, because the others may have none.
pub fn find(cli: &Cli, limit: usize) -> Answer {
    // In the order of the command line. Several paths to one root are one workspace.
    let mut questions: Vec<(String, Result<Question, Failure>)> = Vec::new();
    for path in &cli.options.workspace {
        let root = canonical_root(path);
        let shown = root.as_ref().unwrap_or(path);
        let name = shown.display().to_string();
        if questions.iter().any(|(known, _)| *known == name) {
            continue;
        }
        let question = root.map(|root| {
            let mut alone = cli.clone();
            alone.options.workspace = vec![root];
            (alone, Arc::default())
        });
        questions.push((name, question));
    }
    let answered = |mut result: Value| json!({"items": result["items"].take()});
    let (groups, mut meta) = grouped(&WORKSPACES, ask(questions, cli.options.timeout), answered)?;
    let groups = share(&groups, limit, "limit");
    sum_up(&mut meta, &groups);
    Ok((json!({"workspaces": groups}), meta))
}

/// What `refs` or `inspect` says of each. `--limit` is for each symbol.
pub fn symbols(cli: &Cli, names: &[String], workspace: &mut Option<String>) -> Answer {
    let root = workspace_root(&cli.options)?;
    *workspace = Some(text_of(&root)?.to_owned());
    let shared = Arc::default();
    let questions = names.iter().map(|name| {
        let mut alone = cli.clone();
        if let Command::Refs {
            target: PlaceArgs { symbol: target, .. },
            among,
            ..
        }
        | Command::Inspect { target, among, .. } = &mut alone.command
        {
            target.symbol = Some(name.clone());
            *among = names.len();
        }
        (name.clone(), Ok((alone, Arc::clone(&shared))))
    });
    let mut asked = ask(questions.collect(), cli.options.timeout);
    let common = take_common(&mut asked);
    let (groups, mut meta) = grouped(&SYMBOLS, asked, |result| match cli.command {
        Command::Refs { .. } => json!({"refs": result}),
        // Its parts have names of their own.
        _ => result,
    })?;
    meta.warnings.splice(0..0, common);
    sum_up(&mut meta, &groups);
    Ok((json!({"symbols": groups}), meta))
}

/// An entry for each, with what `answered` makes of the result of one that has an answer. When none has, that is the
/// failure of the command.
fn grouped(
    kind: &Kind,
    asked: Vec<Asked>,
    answered: impl Fn(Value) -> Value,
) -> Result<(Vec<Value>, Meta), Failure> {
    let count = asked.len();
    let mut groups = Vec::new();
    let mut failures = Vec::new();
    for Asked { name, answer } in asked {
        let mut group = json!({kind.field: name, "status": "ok"});
        match answer.unwrap_or_else(|| Err(missing())) {
            Ok((result, meta)) => {
                if meta.completeness == Completeness::Partial {
                    group["status"] = json!("partial");
                }
                for (field, value) in answered(result).as_object().into_iter().flatten() {
                    group[field] = value.clone();
                }
                group["meta"] = meta_json(&meta);
            }
            Err(failure) => {
                group["status"] = json!("failed");
                group["error"] = told(&failure);
                failures.push((name, failure));
            }
        }
        groups.push(group);
    }
    if failures.len() == count {
        return Err(none_answered(kind, &failures));
    }
    let mut meta = Meta::without_server();
    if !failures.is_empty() {
        let (failed, plural, advice) = (failures.len(), kind.plural, kind.advice);
        meta.warnings.push(Warning {
            code: kind.failed,
            message: format!("{failed} of {count} {plural} gave no answer; {advice}"),
        });
    }
    Ok((groups, meta))
}

/// Of the entry that failed.
fn told(failure: &Failure) -> Value {
    let message = without_middle(&failure.message, MAX_MESSAGE_CHARACTERS);
    let mut error = json!({"code": failure.code, "message": message, "retry": failure.retry});
    let candidates = &failure.data["candidates"];
    let count = candidates.as_array().map_or(0, Vec::len);
    if count > 0 {
        error["candidates"] = first(candidates, count.min(MAX_CANDIDATES));
        let more = count > MAX_CANDIDATES || failure.data["candidatesTruncated"] == true;
        error["candidatesTruncated"] = json!(more);
    }
    error
}

/// The answer is no better than its worst entry, and is cut where one of them is.
fn sum_up(meta: &mut Meta, groups: &[Value]) {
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
}

/// Takes the warnings that all answers have out of them: they are about the workspace, not about one of the symbols.
/// Not how many places of a name were left out, which may only be the same number.
fn take_common(asked: &mut [Asked]) -> Vec<Warning> {
    let answers = asked.iter_mut().filter_map(|one| one.answer.as_mut());
    let mut metas: Vec<&mut Meta> = answers
        .filter_map(|answer| answer.as_mut().ok())
        .map(|(_, meta)| meta)
        .collect();
    let [first, rest @ ..] = metas.as_slice() else {
        return Vec::new();
    };
    if rest.is_empty() {
        return Vec::new();
    }
    let in_all = |warning: &&Warning| rest.iter().all(|meta| meta.warnings.contains(warning));
    let common = first.warnings.iter().filter(in_all);
    let common: Vec<Warning> = common
        .filter(|warning| warning.code != "uses_not_searched")
        .cloned()
        .collect();
    for meta in &mut metas {
        meta.warnings.retain(|warning| !common.contains(warning));
    }
    common
}

fn ask(questions: Vec<(String, Result<Question, Failure>)>, time: Duration) -> Vec<Asked> {
    let deadline = Instant::now() + time;
    let mut asked: Vec<Asked> = Vec::new();
    let mut waiting = VecDeque::new();
    for (name, question) in questions {
        let answer = match question {
            Ok(question) => {
                waiting.push_back((asked.len(), question));
                None
            }
            Err(failure) => Some(Err(failure)),
        };
        asked.push(Asked { name, answer });
    }

    // An even part of the time for each: whoever takes longer keeps running, but no longer holds up the next.
    let patience = time / u32::try_from(asked.len()).unwrap_or(u32::MAX);
    let end = deadline + GRACE;
    let mut unanswered = waiting.len();
    let (sender, receiver) = mpsc::channel();
    let start = |(at, (cli, shared))| {
        let sender = sender.clone();
        // Not joined: the backend's read from a hung Owner has no time limit.
        std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(|| ask_one(cli, deadline, shared));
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

fn ask_one(mut cli: Cli, deadline: Instant, shared: Arc<Shared>) -> Answer {
    cli.options.timeout = deadline.saturating_duration_since(Instant::now());
    in_one_workspace(&cli, &mut None, shared)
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
            "no answer in the time of the whole command; raise --timeout, or ask this one alone",
        )
    }
}

/// What all of them failed with is the failure of the command.
fn none_answered(kind: &Kind, failures: &[(String, Failure)]) -> Failure {
    let (mut code, mut exit) = (kind.failed, Exit::Unavailable);
    if let [(_, first), rest @ ..] = failures {
        if rest.iter().all(|(_, failure)| failure.code == first.code) {
            code = first.code;
        }
        if rest.iter().all(|(_, failure)| failure.exit == first.exit) {
            exit = first.exit;
        }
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
    let message = format!(
        "none of the {} gave an answer; {}",
        kind.plural,
        told.join("; ")
    );
    let lists = failures
        .iter()
        .map(|(_, failure)| &failure.data["candidates"]);
    let candidates: Vec<&Value> = lists.filter_map(Value::as_array).flatten().collect();
    let more = |(_, failure): &(String, Failure)| failure.data["candidatesTruncated"] == true;
    let data = if candidates.is_empty() {
        Value::Null
    } else {
        json!({"candidates": candidates, "candidatesTruncated": failures.iter().any(more)})
    };
    Failure {
        retry,
        data,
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
        let same = none_answered(&WORKSPACES, &[trust(), trust()]);
        assert_eq!((same.code, same.exit), ("trust_required", Exit::Conflict));
        assert_eq!(same.retry, "after_change");

        let timeout = failed("timeout", Exit::Unavailable, "safe");
        let mixed = none_answered(&WORKSPACES, &[trust(), timeout]);
        let expected = ("workspaces_failed", Exit::Unavailable, "safe");
        assert_eq!((mixed.code, mixed.exit, mixed.retry), expected);
        assert!(
            mixed
                .message
                .contains("/w: trust_required: why; /w: timeout: why")
        );
    }

    #[test]
    fn only_what_is_said_of_the_workspace_is_said_once() {
        let answered = |codes: &[&'static str]| {
            let mut meta = Meta::without_server();
            meta.warnings = codes
                .iter()
                .map(|code| Warning {
                    code,
                    message: "of 3".to_owned(),
                })
                .collect();
            Asked {
                name: "a".to_owned(),
                answer: Some(Ok((Value::Null, meta))),
            }
        };
        let mut asked = [
            answered(&["loading", "uses_not_searched", "one"]),
            answered(&["loading", "uses_not_searched"]),
        ];
        let codes = |warnings: &[Warning]| -> Vec<&str> {
            warnings.iter().map(|warning| warning.code).collect()
        };
        assert_eq!(codes(&take_common(&mut asked)), ["loading"]);
        let left = asked.map(|one| codes(&one.answer.unwrap().unwrap().1.warnings));
        assert_eq!(
            left,
            [&["uses_not_searched", "one"][..], &["uses_not_searched"]]
        );
    }
}
