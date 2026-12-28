//! What an apply did to the diagnostics of the files it changed.
//!
//! The write comes first: whatever goes wrong here is told as something not known, and never as a failure of the apply.

use serde_json::{Value, json};

use crate::backend::Session;
use crate::navigation::{PAGE, Scope, diagnostics};
use crate::output::Failure;
use crate::resolve::MAX_FILES;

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
}

impl Before {
    /// `files` are those the preview changes.
    pub fn take(session: &mut Session, files: Result<Vec<String>, Failure>) -> Self {
        let files = files.map_err(|failure| failure.code).map(|files| {
            let known = |(at, file): (usize, String)| {
                let known = if at < MAX_FILES {
                    known(session, &file)
                } else {
                    Err("file_limit")
                };
                (file, known)
            };
            files.into_iter().enumerate().map(known).collect()
        });
        Self { files }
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
        let mut delta = Delta::default();
        let mut compared = 0;
        for (file, before) in files {
            let after = before.and_then(|before| Ok((before, known(session, &file)?)));
            match after {
                Ok((before, after)) => {
                    compared += 1;
                    delta.add(before, after);
                }
                Err(reason) => delta
                    .unchecked
                    .push(json!({"file": file, "reason": reason})),
            }
        }
        let reason = delta.unchecked.first().map(|file| file["reason"].clone());
        let reason = reason.as_ref().and_then(Value::as_str);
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
    let part = session.file(file).and_then(|source| {
        let part = diagnostics(session, &Scope::File(source.file.clone()), PAGE)?;
        Ok((source, part))
    });
    let (source, part) = part.map_err(|failure| failure.code)?;
    let (_, reason) = part.status();
    if let Some(reason) = reason {
        return Err(reason);
    }
    let lines: Vec<&str> = source.snapshot.text().lines().collect();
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
