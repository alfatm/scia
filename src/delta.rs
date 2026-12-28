//! What an apply did to the diagnostics of the files it changed, and of those that use what it changed there.
//!
//! The write comes first: whatever goes wrong here is told as something not known, and never as a failure of the apply.

use std::time::Duration;

use serde_json::{Value, json};

use crate::backend::Session;
use crate::navigation::{PAGE, Scope, diagnostics};
use crate::output::Failure;
use crate::projects::{COMPONENTS, has_extension};
use crate::resolve::MAX_FILES;
use crate::users::Users;

/// The Svelte server watches the scripts that it does not answer for, and learns of a change this long after it at most.
const NOTICED: Duration = Duration::from_secs(1);

/// The diagnostics of one file, or why they are not known.
type Known = Result<Vec<Found>, &'static str>;

#[derive(Debug, Clone)]
struct Found {
    item: Value,
    /// The text of the line it begins on, without its indentation.
    line: String,
}

impl Found {
    fn says_the_same(&self, other: &Self) -> bool {
        ["severity", "code", "source", "message"]
            .iter()
            .all(|name| self.item[name] == other.item[name])
            && self.line == other.line
    }
}

/// The diagnostics before the apply.
pub struct Before {
    files: Result<Vec<(String, Known)>, &'static str>,
    /// How many of them only use what changes, and come last.
    users: usize,
    /// How many more there are.
    more_users: usize,
    /// Those that were found may not be all.
    lacking: bool,
}

impl Before {
    /// `files` are those the preview changes, and `users` those that use what it changes there.
    pub fn take(session: &mut Session, files: Result<Vec<String>, Failure>, users: Users) -> Self {
        let found = users.files.len();
        let files = files.map_err(|failure| failure.code).map(|files| {
            let written = files.into_iter().enumerate().map(|(at, file)| {
                let known = if at < MAX_FILES {
                    known(session, &file)
                } else {
                    Err("file_limit")
                };
                (file, known)
            });
            let mut all: Vec<_> = written.collect();
            let users = users.files.into_iter().take(MAX_FILES);
            all.extend(users.map(|file| {
                let known = known(session, &file);
                (file, known)
            }));
            all
        });
        Self {
            files,
            users: found.min(MAX_FILES),
            more_users: found.saturating_sub(MAX_FILES),
            lacking: users.lacking,
        }
    }

    /// `outcome` is that of the apply; when an earlier one has written, nobody knows the state before it.
    pub fn compare(self, session: &mut Session, outcome: &str) -> Value {
        let files = match self.files {
            _ if outcome != "applied" => Err("already_applied"),
            files => files,
        };
        let files = match files {
            Ok(files) => files,
            Err(reason) => return answer("unavailable", Some(reason), &Delta::default()),
        };
        session.forget_files();
        let first_user = files.len() - self.users;
        let components = files[first_user..].iter();
        if components
            .map(|(file, _)| file)
            .any(|file| has_extension(file, &COMPONENTS))
        {
            std::thread::sleep(NOTICED.min(session.time_left()));
        }
        let mut delta = Delta::default();
        let mut compared = 0;
        for (at, (file, before)) in files.into_iter().enumerate() {
            let after = before.and_then(|before| Ok((before, known(session, &file)?)));
            match after {
                Ok((before, after)) => {
                    compared += 1;
                    delta.add(before, after);
                    delta.users.extend((at >= first_user).then_some(file));
                }
                Err(reason) => delta
                    .unchecked
                    .push(json!({"file": file, "reason": reason})),
            }
        }
        delta.more_users = self.more_users;
        let reason = delta.unchecked.first().map(|file| file["reason"].clone());
        let reason = reason.as_ref().and_then(Value::as_str);
        let reason = reason
            .or((self.more_users > 0).then_some("file_limit"))
            .or(self.lacking.then_some("users_not_all_known"));
        let status = match reason {
            None => "ok",
            Some(_) if compared > 0 => "partial",
            Some(_) => "unavailable",
        };
        answer(status, reason, &delta)
    }
}

fn answer(status: &str, reason: Option<&str>, delta: &Delta) -> Value {
    let mut answer = json!({
        "status": status,
        "new": delta.new,
        "gone": delta.gone,
        "unchecked": delta.unchecked,
        "users": delta.users,
        "moreUsers": delta.more_users,
    });
    if let Some(reason) = reason {
        answer["reason"] = json!(reason);
    }
    answer
}

fn known(session: &mut Session, file: &str) -> Known {
    let in_time = session.has_time();
    if !in_time {
        return Err("timeout");
    }
    // Without the symbols, which the Svelte server gives only after a second.
    let part = diagnostics(session, &Scope::File(file.to_owned()), PAGE);
    let part = part.map_err(|failure| failure.code)?;
    let text = std::fs::read(session.root().join(file)).map_err(|_| "file_not_read")?;
    let text = String::from_utf8_lossy(&text);
    let (_, reason) = part.status();
    if let Some(reason) = reason {
        return Err(reason);
    }
    let lines: Vec<&str> = text.lines().collect();
    let items = part.result["items"].as_array().into_iter().flatten();
    let found = items.map(|item| {
        let number = item["line"].as_u64().unwrap_or_default();
        let line = usize::try_from(number)
            .ok()
            .and_then(|number| lines.get(number.checked_sub(1)?));
        Found {
            item: item.clone(),
            line: line.map_or("", |line| line.trim()).to_owned(),
        }
    });
    Ok(found.collect())
}

#[derive(Default)]
struct Delta {
    new: Vec<Value>,
    gone: Vec<Value>,
    unchecked: Vec<Value>,
    /// The files that were compared because they use what changed.
    users: Vec<String>,
    /// How many of those were not.
    more_users: usize,
}

impl Delta {
    /// An edit moves the lines behind it, so a diagnostic is known again by what it says and by the text of its line. One
    /// on a line that was edited is both new and gone: whether it is still the same mistake, nobody can tell.
    fn add(&mut self, mut before: Vec<Found>, mut after: Vec<Found>) {
        after.retain(|new| {
            let same = before.iter().position(|old| old.says_the_same(new));
            if let Some(at) = same {
                before.remove(at);
            }
            same.is_none()
        });
        self.new.extend(after.into_iter().map(|found| found.item));
        self.gone.extend(before.into_iter().map(|found| found.item));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(number: u32, message: &str, line: &str) -> Found {
        Found {
            item: json!({"file": "a.rs", "line": number, "severity": "error", "message": message}),
            line: line.to_owned(),
        }
    }

    fn lines(items: &[Value]) -> Vec<u64> {
        let line = |item: &Value| item["line"].as_u64().unwrap();
        items.iter().map(line).collect()
    }

    #[test]
    fn a_diagnostic_that_only_moved_is_neither_new_nor_gone() {
        let cases = [
            // (before, after, new, gone)
            (
                vec![found(1, "m", "a")],
                vec![found(9, "m", "a")],
                vec![],
                vec![],
            ),
            // Its own line was edited, and it may be about something else there.
            (
                vec![found(1, "m", "a")],
                vec![found(1, "m", "b")],
                vec![1],
                vec![1],
            ),
            (
                vec![found(1, "m", "a")],
                vec![found(1, "n", "a")],
                vec![1],
                vec![1],
            ),
            // The second of two that say the same is the new one, wherever it stands.
            (
                vec![found(5, "m", "old")],
                vec![found(2, "m", "added"), found(8, "m", "old")],
                vec![2],
                vec![],
            ),
            (
                vec![found(2, "m", "cut"), found(8, "m", "old")],
                vec![found(5, "m", "old")],
                vec![],
                vec![2],
            ),
            // Each counts once.
            (
                vec![found(1, "m", "a")],
                vec![found(1, "m", "a"), found(2, "m", "a")],
                vec![2],
                vec![],
            ),
        ];
        for (at, (before, after, new, gone)) in cases.into_iter().enumerate() {
            let mut delta = Delta::default();
            delta.add(before, after);
            assert_eq!((lines(&delta.new), lines(&delta.gone)), (new, gone), "{at}");
        }
    }
}
