//! What the language server offers to do with a piece of code: the fixes of its diagnostics and its refactorings.
//!
//! The list and the choice are two commands, and the server keeps nothing between them, so an action is chosen by its
//! title from a new list. Only its edit is used, and only in the file it was asked about.

use std::borrow::Cow;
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
    rust_analyzer: bool,
}

const RUNS_A_COMMAND: &str = "it runs a command of the server's own";

/// rust-analyzer computes its own edits only when they are resolved. The compiler's it keeps from the last
/// `cargo check` as they were, and lspctl tells it of no save that would start another.
const FROM_CARGO_CHECK: &str =
    "it comes from an earlier cargo check, and the file may have changed since";

impl Offered {
    fn is_cut(&self) -> bool {
        let page = self.answer.result.page;
        page.is_some_and(|page| !page.complete)
    }

    /// Why an action cannot be done, as far as the list tells.
    fn unavailable<'a>(&self, action: &'a Value) -> Option<&'a str> {
        if let Some(reason) = disabled(action) {
            return Some(reason);
        }
        // An LSP `Command` stands in the list like an action.
        if action["command"].is_string() {
            return Some(RUNS_A_COMMAND);
        }
        (self.rust_analyzer && !action["edit"].is_null()).then_some(FROM_CARGO_CHECK)
    }
}

pub fn list(session: &mut Session, place: &RangeArgs) -> Result<Part, Failure> {
    let offered = offered(session, place)?;
    let shown = |action| shown(action, offered.unavailable(action));
    let items: Vec<Value> = offered.actions.iter().map(shown).collect();
    let result = json!({"file": offered.file.file, "items": items});
    let mut part = Part::new(result, Completeness::Complete, &offered.answer);
    if !offered.diagnosed {
        part.lacks("diagnostics_unknown");
    }
    if offered.is_cut() {
        part.truncated = Some("server_limit");
    }
    Ok(part)
}

/// A preview of what the action with this title changes.
pub fn choose(
    session: &mut Session,
    title: &str,
    place: &RangeArgs,
) -> Result<(Value, Vec<Warning>), Failure> {
    let offered = offered(session, place)?;
    if let Some(gap) = &offered.answer.gap {
        return Err(gap.refusal());
    }
    if offered.is_cut() {
        let message =
            "the server offers too many actions to tell them apart; narrow them with --kind";
        return Err(Failure::new("ambiguous_action", Exit::Resolution, message));
    }
    // The compact form shows a title of several lines as one.
    let wanted = one_line(title);
    let named = |action: &&Value| {
        let title = action["title"].as_str().map(one_line);
        title.as_ref() == Some(&wanted)
    };
    let chosen: Vec<&Value> = offered.actions.iter().filter(named).collect();
    let action = match chosen[..] {
        [action] => action,
        [] => {
            let mut message = format!(
                "the server offers no {title:?} there; `scia actions` with the same place lists what it offers"
            );
            if !offered.diagnosed {
                message.push_str("; its diagnostics could not be read, and fixes may be missing");
            }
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
    if let Some(reason) = offered.unavailable(action) {
        return Err(refused(title, reason));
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
    if let Some(reason) = disabled(action) {
        return Err(refused(title, reason));
    }
    let edit = &action["edit"];
    let runs = !action["command"].is_null();
    if edit.is_null() {
        let reason = if runs {
            RUNS_A_COMMAND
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
    if file.snapshot.text().starts_with('\u{feff}') && begins_the_file(edit) {
        let reason = "the file begins with a byte order mark, and the edit would go before it";
        return Err(refused(title, reason));
    }
    let expected = [ExpectedTarget {
        path: file.file.clone().into(),
        digest: file.snapshot.digest().to_owned(),
    }];
    let preview = session.once(|backend| backend.preview_edit(edit, evidence, &expected));
    let result = created(session, preview.map_err(advised)?.as_ref())?;
    let mut warnings = Vec::new();
    if runs {
        let message = "the server would also run a command of its own after this edit, which scia does not do";
        warnings.push(Warning {
            code: "command_not_run",
            message: message.to_owned(),
        });
    }
    // rust-analyzer sends the annotation of an edit outside of the workspace with each one, also when no part refers to it.
    let steps = || edit["documentChanges"].as_array().into_iter().flatten();
    let edits = steps()
        .filter_map(|step| step["edits"].as_array())
        .flatten();
    let used: Vec<&str> = steps()
        .chain(edits)
        .filter_map(|part| part["annotationId"].as_str())
        .collect();
    let annotations = edit["changeAnnotations"].as_object().into_iter().flatten();
    let doubtful: Vec<&str> = annotations
        .filter(|(id, annotation)| {
            used.contains(&id.as_str()) && annotation["needsConfirmation"] == true
        })
        .map(|(_, annotation)| annotation["label"].as_str().unwrap_or("no reason given"))
        .collect();
    if !doubtful.is_empty() {
        let doubtful = doubtful.join("; ");
        warnings.push(Warning {
            code: "needs_confirmation",
            message: format!("the server asks for a look at this edit first: {doubtful}"),
        });
    }
    Ok((result, warnings))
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
    let rust_analyzer = session.is_rust_analyzer(&answer.result.evidence.server)?;
    Ok(Offered {
        file,
        actions,
        answer,
        diagnosed,
        rust_analyzer,
    })
}

/// Where the text begins, also inside an earlier match: `1 + 1` stands in `1 + 1 + 1` twice.
fn places(source: &str, text: &str) -> Vec<usize> {
    let starts = source.char_indices().map(|(at, _)| at);
    starts
        .filter(|at| source[*at..].starts_with(text))
        .collect()
}

fn one_line(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The bytes the caller means.
fn range(file: &SourceFile, place: &RangeArgs) -> Result<Range<usize>, Failure> {
    let source = file.snapshot.text();
    if let Some(text) = &place.text {
        let text = if source.contains("\r\n") {
            Cow::Owned(text.replace("\r\n", "\n").replace('\n', "\r\n"))
        } else {
            Cow::Borrowed(text.as_str())
        };
        let places = places(source, &text);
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
        let (line, column) = place.ok_or_else(|| {
            let message = "the place begins or ends inside a line end";
            Failure::new("invalid_position", Exit::Input, message)
        })?;
        Ok(SourcePosition { line, column })
    };
    Ok(position(range.start)?..position(range.end)?)
}

fn shown(action: &Value, unavailable: Option<&str>) -> Value {
    let mut item = json!({"title": action["title"]});
    if action["kind"].is_string() {
        item["kind"] = action["kind"].clone();
    }
    if action["isPreferred"] == true {
        item["preferred"] = json!(true);
    }
    if let Some(reason) = unavailable {
        item["unavailable"] = json!(reason);
    }
    item
}

fn disabled(action: &Value) -> Option<&str> {
    let disabled = action
        .get("disabled")
        .filter(|disabled| !disabled.is_null())?;
    Some(disabled["reason"].as_str().unwrap_or("it is disabled"))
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

fn begins_the_file(edit: &Value) -> bool {
    let changes = edit["changes"].as_object().into_iter().flatten();
    let changes = changes.map(|(_, edits)| edits);
    let documents = edit["documentChanges"].as_array().into_iter().flatten();
    let mut edits = documents
        .map(|document| &document["edits"])
        .chain(changes)
        .filter_map(Value::as_array)
        .flatten();
    let start = json!({"line": 0, "character": 0});
    edits.any(|edit| edit["range"]["start"] == start)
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
    fn matches_that_overlap_are_two_places() {
        assert_eq!(places("1 + 1 + 1", "1 + 1"), [0, 4]);
        assert_eq!(places("я🦀я", "🦀"), [2]);
        assert_eq!(places("a", "ab"), [0; 0]);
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
