//! What the language server offers to do with a piece of code: the fixes of its diagnostics and its refactorings.
//!
//! The list and the choice are two commands, and the server keeps nothing between them, so an action is chosen by its
//! title from a new list. Only its edit is used, and only in the file it was asked about.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

use lspctl::{ExpectedTarget, SourcePosition};
use serde_json::{Value, json};

use crate::backend::{Answer, Session, SourceFile};
use crate::cli::RangeArgs;
use crate::edit::{advised, created};
use crate::navigation::{PAGE, Part, diagnostics_touching, holds};
use crate::output::{Completeness, Exit, Failure, Warning};
use crate::resolve::inside;

/// How many places of a text a refusal names.
const SHOWN_PLACES: usize = 20;

/// The actions for one range, as the server gave them.
struct Offered {
    file: Rc<SourceFile>,
    actions: Vec<Value>,
    answer: Answer,
    /// Whether the server was told what it found wrong in the range.
    diagnosed: bool,
}

pub fn list(session: &mut Session, place: &RangeArgs) -> Result<Part, Failure> {
    let offered = offered(session, place)?;
    let items: Vec<Value> = offered.actions.iter().map(shown).collect();
    let result = json!({"file": offered.file.file, "items": items});
    let mut part = Part::new(result, Completeness::Complete, &offered.answer);
    if !offered.diagnosed {
        part.lacks("diagnostics_unknown");
    }
    if offered
        .answer
        .result
        .page
        .is_some_and(|page| !page.complete)
    {
        part.truncated = Some("server_limit");
    }
    Ok(part)
}

/// A preview of what the action with this title changes.
pub fn choose(
    session: &mut Session,
    title: &str,
    place: &RangeArgs,
) -> Result<(Value, Option<Warning>), Failure> {
    let offered = offered(session, place)?;
    if let Some(gap) = &offered.answer.gap {
        return Err(gap.refusal());
    }
    let named = |action: &&Value| action["title"] == title;
    let chosen: Vec<&Value> = offered.actions.iter().filter(named).collect();
    let action = match chosen[..] {
        [action] => action,
        [] => {
            let message = format!(
                "the server offers no {title:?} there; `scia actions` with the same place lists what it offers"
            );
            return Err(Failure::new("action_not_found", Exit::Resolution, message));
        }
        _ => {
            let message = format!(
                "the server offers {} actions with the title {title:?}; narrow them with --kind, or use an ordinary edit",
                chosen.len()
            );
            return Err(Failure::new("ambiguous_action", Exit::Resolution, message));
        }
    };
    if let Some(reason) = disabled(action) {
        return Err(refused(title, &format!("the server says: {reason}")));
    }
    if is_command(action) {
        return Err(refused(title, "it runs a command of the server's own"));
    }

    let file = &offered.file;
    let resolved;
    let (action, evidence) = if action["edit"].is_null() {
        let path = Path::new(&file.file);
        resolved = session.query(|backend| backend.resolve_code_action(path, action))?;
        session.require_same_bytes(file, &resolved.result.evidence)?;
        (&resolved.result.result, &resolved.result.evidence)
    } else {
        (action, &offered.answer.result.evidence)
    };
    let edit = &action["edit"];
    let runs = !action["command"].is_null();
    if edit.is_null() {
        let reason = if runs {
            "it runs a command of the server's own"
        } else {
            "the server gives no edit for it"
        };
        return Err(refused(title, reason));
    }
    let elsewhere: Vec<String> = touched(edit)?
        .into_iter()
        .filter(|uri| inside(session, uri).as_ref() != Some(&file.file))
        .map(|uri| session.path_of_uri(uri))
        .collect();
    if !elsewhere.is_empty() {
        let reason = "it changes other files too, and scia cannot tell that these are as the server has seen them";
        return Err(Failure {
            data: json!({"files": elsewhere}),
            ..refused(title, reason)
        });
    }
    let expected = [ExpectedTarget {
        path: file.file.clone().into(),
        digest: file.snapshot.digest().to_owned(),
    }];
    let preview = session.once(|backend| backend.preview_edit(edit, evidence, &expected));
    let result = created(session, preview.map_err(advised)?.as_ref())?;
    let warning = runs.then(|| Warning {
        code: "command_not_run",
        message:
            "the server would also run a command of its own after this edit, which scia does not do"
                .to_owned(),
    });
    Ok((result, warning))
}

fn offered(session: &mut Session, place: &RangeArgs) -> Result<Offered, Failure> {
    let file = session.argument(&place.file)?;
    let file = session.file(&file)?;
    let range = range(&file, place)?;
    let known = diagnostics_touching(session, &file, &range);
    let diagnosed = known.is_ok();
    let mut context = json!({"diagnostics": known.unwrap_or_default(), "triggerKind": 1});
    if let Some(kind) = &place.kind {
        context["only"] = json!([kind]);
    }
    let path = Path::new(&file.file);
    let at = positions(&file, &range)?;
    let answer = session.query(|backend| backend.code_actions(path, at.clone(), &context, PAGE))?;
    session.require_same_bytes(&file, &answer.result.evidence)?;
    let actions = answer.result.result.as_array().cloned();
    let mut actions = actions.ok_or_else(|| malformed("a list of actions"))?;
    if !actions.iter().all(|action| action["title"].is_string()) {
        return Err(malformed("an action's title"));
    }
    if let Some(kind) = &place.kind {
        // A server need not look at `only`.
        actions.retain(|action| is_of_kind(action["kind"].as_str().unwrap_or_default(), kind));
    }
    Ok(Offered {
        file,
        actions,
        answer,
        diagnosed,
    })
}

/// The bytes the caller means.
fn range(file: &SourceFile, place: &RangeArgs) -> Result<Range<usize>, Failure> {
    let source = file.snapshot.text();
    if let Some(text) = &place.text {
        let places: Vec<usize> = source.match_indices(text).map(|(at, _)| at).collect();
        return match places[..] {
            [at] => Ok(at..at + text.len()),
            [] => {
                let message = format!("{} does not hold the text", file.file);
                Err(Failure::new("text_not_found", Exit::Resolution, message))
            }
            _ => {
                let mut lines: Vec<String> = places
                    .iter()
                    .map(|at| (source[..*at].matches('\n').count() + 1).to_string())
                    .collect();
                lines.truncate(SHOWN_PLACES);
                let message = format!(
                    "the text stands in {} {} times, on the lines {}; give more of it, or --position",
                    file.file,
                    places.len(),
                    lines.join(", ")
                );
                Err(Failure::new("ambiguous_text", Exit::Resolution, message))
            }
        };
    }
    let invalid = |message: String| Failure::new("invalid_position", Exit::Input, message);
    let byte = |at: SourcePosition| {
        if !holds(&file.snapshot, at) {
            let (line, column) = (u64::from(at.line) + 1, u64::from(at.column) + 1);
            return Err(invalid(format!(
                "{} has no position {line}:{column}",
                file.file
            )));
        }
        let line = source.split_inclusive('\n').take(at.line as usize);
        let start: usize = line.map(str::len).sum();
        let before = source[start..].chars().take(at.column as usize);
        Ok(start + before.map(char::len_utf8).sum::<usize>())
    };
    let start = place.position.ok_or_else(|| {
        let message = "use --text TEXT, or --position LINE:COLUMN with or without --end";
        Failure::new("invalid_arguments", Exit::Input, message)
    })?;
    let start_byte = byte(start)?;
    let end_byte = place.end.map_or(Ok(start_byte), byte)?;
    if end_byte < start_byte {
        return Err(invalid("--end is before --position".to_owned()));
    }
    Ok(start_byte..end_byte)
}

fn positions(file: &SourceFile, range: &Range<usize>) -> Result<Range<SourcePosition>, Failure> {
    let position = |byte| -> Result<SourcePosition, Failure> {
        let place = file.snapshot.scalar_position(byte);
        let (line, column) = place.ok_or_else(|| malformed("a position"))?;
        Ok(SourcePosition { line, column })
    };
    Ok(position(range.start)?..position(range.end)?)
}

fn shown(action: &Value) -> Value {
    let mut item = json!({"title": action["title"]});
    if action["kind"].is_string() {
        item["kind"] = action["kind"].clone();
    }
    if action["isPreferred"] == true {
        item["preferred"] = json!(true);
    }
    let reason = disabled(action);
    let refusal =
        reason.or_else(|| is_command(action).then_some("it runs a command of the server's own"));
    if let Some(refusal) = refusal {
        item["unavailable"] = json!(refusal);
    }
    item
}

fn disabled(action: &Value) -> Option<&str> {
    let disabled = action
        .get("disabled")
        .filter(|disabled| !disabled.is_null())?;
    Some(disabled["reason"].as_str().unwrap_or("it is disabled"))
}

/// An LSP `Command`, which stands in the list like an action and has nothing to resolve.
fn is_command(action: &Value) -> bool {
    action["command"].is_string()
}

/// Kinds are paths: `refactor` holds `refactor.extract`.
fn is_of_kind(kind: &str, wanted: &str) -> bool {
    let rest = kind.strip_prefix(wanted);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// The files an edit changes. One that creates, renames or deletes files is left to the backend's refusal.
fn touched(edit: &Value) -> Result<BTreeSet<&str>, Failure> {
    let keyed = edit["changes"].as_object().into_iter().flatten();
    let mut files: BTreeSet<&str> = keyed.map(|(uri, _)| uri.as_str()).collect();
    for change in edit["documentChanges"].as_array().into_iter().flatten() {
        if change.get("kind").is_none() {
            let uri = change["textDocument"]["uri"].as_str();
            files.insert(uri.ok_or_else(|| malformed("the file of an edit"))?);
        }
    }
    Ok(files)
}

fn refused(title: &str, reason: &str) -> Failure {
    let message = format!("{title:?} is not done: {reason}; use an ordinary edit");
    Failure::new("action_refused", Exit::Conflict, message)
}

fn malformed(what: &str) -> Failure {
    let message = format!("the language server's answer has no valid {what}");
    Failure::new("malformed_server_result", Exit::Internal, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_holds_those_below_it_only() {
        for (kind, wanted, expected) in [
            ("refactor.extract", "refactor", true),
            ("refactor", "refactor", true),
            ("refactoring", "refactor", false),
            ("refactor", "refactor.extract", false),
            ("", "quickfix", false),
        ] {
            assert_eq!(is_of_kind(kind, wanted), expected, "{kind} {wanted}");
        }
    }

    #[test]
    fn every_file_of_an_edit_is_named() {
        let edit = json!({
            "changes": {"file:///a": []},
            "documentChanges": [
                {"textDocument": {"uri": "file:///b", "version": 1}, "edits": []},
                {"kind": "create", "uri": "file:///c"},
            ],
        });
        let files = touched(&edit).unwrap();
        assert_eq!(files, BTreeSet::from(["file:///a", "file:///b"]));
        assert!(touched(&json!({"documentChanges": [{"edits": []}]})).is_err());
    }
}
