//! Changes to source files. scia writes none itself: the backend makes a guarded preview, and applies exactly that one.
//!
//! Every doubt is a refusal, and no call that may have made a preview or written is repeated.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::ops::Range;
use std::path::Path;

use lspctl::{Evidence, ExpectedTarget, SourcePosition};
use serde_json::{Value, json};

use crate::actions;
use crate::backend::{Answer, Gap, Session, SourceFile};
use crate::cli::{Command, EditArgs, PreviewCommand, ReceiptCommand, TextArgs};
use crate::delete::delete;
use crate::delta::Before;
use crate::doctor::{configuration, svelte_problem};
use crate::mentions::Mentions;
use crate::navigation::Occurrence;
use crate::old_name::Renamed;
use crate::output::{Completeness, Exit, Failure, Meta, Warning};
use crate::projects::{COMPONENTS, SCRIPTS, has_extension};
use crate::resolve::{
    Target, inside, parse_selector, range_unknown, readings, resolve_locator, resolve_target,
};
use crate::symbols::{Precision, SourceLocator, SymbolKind};
use crate::text::{LspRange, Position, Snapshot, SnapshotError};
use crate::unresolved::Unresolved;
use crate::users;

const MAX_TEXT_BYTES: u64 = 1024 * 1024;

/// Ends the ID of a preview that leaves lines as they are which may be uses. So `apply` knows of them without a record,
/// and asks whether the caller has looked: a warning beside a ready preview is easy to pass over.
pub const UNCHECKED: &str = "-unchecked";

/// The backend's own largest page.
pub const MAX_REFERENCES: usize = 1000;

/// `command` is one of those that change files or show such changes.
pub fn run(session: &mut Session, command: &Command) -> Result<(Value, Meta), Failure> {
    let mut warnings = Vec::new();
    let mut completeness = Completeness::Complete;
    let result = match command {
        Command::Replace(edit) => range(session, edit, Place::Instead)?,
        Command::Insert { side, edit } if side.before => range(session, edit, Place::Before)?,
        Command::Insert { edit, .. } => range(session, edit, Place::After)?,
        Command::Rename {
            names,
            file,
            kind,
            locator,
            mentions_checked,
        } => {
            let target = rename_target(session, names, file.as_deref(), *kind, locator.as_ref())?;
            completeness = Completeness::Unknown;
            let new_name = names.last().map_or("", String::as_str);
            let (preview, scope) = rename(session, &target, new_name, *mentions_checked)?;
            warnings.extend(scope);
            preview
        }
        Command::Act { title, place } => {
            let (preview, warning) = actions::choose(session, title, place)?;
            warnings.extend(warning);
            preview
        }
        Command::Delete {
            target,
            mentions_checked,
        } => {
            let (preview, scope) = delete(session, target, *mentions_checked)?;
            completeness = Completeness::Unknown;
            warnings.push(scope);
            preview
        }
        Command::Preview {
            command: PreviewCommand::Show { id },
        } => {
            let preview = session.once(|backend| backend.preview_show(own_id(id)));
            let mut shown = show(session, &preview.map_err(advised)?)?;
            shown["previewId"] = json!(id);
            shown
        }
        Command::Preview {
            command: PreviewCommand::Discard { id },
        } => {
            let discarded = session.once(|backend| backend.preview_discard(own_id(id)));
            json!({
                "previewId": text(&discarded.map_err(advised)?, "previewId")?,
                "discarded": true,
            })
        }
        Command::Apply {
            id: given,
            mentions_checked,
            diagnostics,
        } => {
            let id = own_id(given);
            if given != id && !mentions_checked {
                let receipt = session.once(|backend| backend.receipt_show(id));
                // Then the apply writes nothing, and says so.
                let written = receipt.is_ok_and(|receipt| receipt["outcome"] == "applied");
                if !written {
                    let preview = session.once(|backend| backend.preview_show(id));
                    preview.map_err(advised)?;
                    return Err(unchecked(given));
                }
            }
            let before = diagnostics.then(|| {
                let preview = session.once(|backend| backend.preview_show(id));
                let preview = preview.map_err(advised);
                let users = preview
                    .as_ref()
                    .map(|preview| users::of_preview(session, preview));
                let files = preview.as_ref().map_err(Failure::clone);
                let files = files.and_then(|preview| previewed_files(session, preview));
                Before::take(session, files, users.unwrap_or_default())
            });
            let answer = session.once(|backend| backend.apply(id));
            let answer = answer.map_err(|failure| apply_failure(id, failure))?;
            warnings = backend_warnings(&answer);
            let mut result = applied(session, &answer["result"]).map_err(|failure| Failure {
                message: format!(
                    "{}; the files may have been written: {}",
                    failure.message,
                    what_happened(id)
                ),
                ..failure
            })?;
            if let Some(before) = before {
                let outcome = result["outcome"].as_str().unwrap_or_default();
                let delta = before.compare(session, outcome);
                if delta["status"] != "ok" {
                    completeness = Completeness::Partial;
                }
                result["diagnostics"] = delta;
            }
            result
        }
        Command::Receipt {
            command: ReceiptCommand::Show { id },
        } => {
            let receipt = session.once(|backend| backend.receipt_show(own_id(id)));
            receipt_answer(session, &receipt.map_err(advised)?)?
        }
        Command::Recovery { .. } => {
            let status = session.once(lspctl::Backend::recovery_status);
            recovery(session, &status.map_err(advised)?)?
        }
        _ => {
            let message = format!("{} is no edit", command.name());
            return Err(Failure::new("internal_error", Exit::Internal, message));
        }
    };
    let mut meta = session.meta(completeness);
    meta.warnings.extend(warnings);
    Ok((result, meta))
}

/// The ID as the backend knows it.
fn own_id(id: &str) -> &str {
    id.strip_suffix(UNCHECKED).unwrap_or(id)
}

fn unchecked(id: &str) -> Failure {
    let message = format!(
        "nothing was written: the rename leaves lines as they are that hold the old name, and its answer lists them under `still_mentioned`; look at each, then run `scia apply {id} --mentions-checked`, and change those that are uses by hand"
    );
    Failure::new("still_mentioned", Exit::Conflict, message)
}

/// What is reported for a command that gave no answer: of an apply whose thread died nobody knows whether it has
/// written.
pub fn interrupted(command: &Command, failure: Failure) -> Failure {
    match command {
        Command::Apply { id, .. } => Failure {
            data: failure.data,
            ..unknown_outcome(id, &failure.message, None)
        },
        _ => failure,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Instead,
    Before,
    After,
}

fn range(session: &mut Session, edit: &EditArgs, place: Place) -> Result<Value, Failure> {
    let input = input(&edit.text)?;
    let target = edit_target(session, edit)?;
    let (file, symbol) = (&target.file, &target.symbol);
    if symbol.precision != Precision::Definition {
        return Err(range_unknown(symbol));
    }
    let source = file.snapshot.text();
    let enclosed = symbol.depth() > 0;
    let (range, new_text) = change(source, &symbol.range, &input, place, enclosed)?;
    let edit = range_edit(file, range, new_text);
    let expected = [ExpectedTarget {
        path: file.file.clone().into(),
        digest: file.snapshot.digest().to_owned(),
    }];
    let preview = session.once(|backend| backend.preview_edit(&edit, &file.evidence, &expected));
    created(session, preview.map_err(advised)?.as_ref())
}

/// The new text as UTF-8, at most `MAX_TEXT_BYTES`.
fn input(from: &TextArgs) -> Result<String, Failure> {
    let refused = |message: String| Failure::new("invalid_input", Exit::Input, message);
    if let Some(path) = &from.from_file {
        return Snapshot::read(path, MAX_TEXT_BYTES)
            .map(|snapshot| snapshot.text().to_owned())
            .map_err(|error| refused(format!("{}: {error}", path.display())));
    }
    let mut bytes = Vec::new();
    let read = std::io::stdin()
        .take(MAX_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| refused(format!("standard input: {}", SnapshotError::Read(error))))?;
    if read as u64 > MAX_TEXT_BYTES {
        let message = format!("standard input is larger than {MAX_TEXT_BYTES} bytes");
        return Err(refused(message));
    }
    String::from_utf8(bytes).map_err(|_| refused("standard input is not valid UTF-8".to_owned()))
}

/// The definition as it is now, or with a locator or a digest only as the caller has read it. A name alone is enough:
/// the preview shows what would go, and `apply` writes it on these bytes only.
fn edit_target(session: &mut Session, edit: &EditArgs) -> Result<Target, Failure> {
    let symbol = edit.symbol.as_deref().unwrap_or_default();
    if edit.locator.is_none() && edit.expected_digest.is_none() {
        return resolve_target(session, symbol, edit.file.as_deref(), edit.kind);
    }
    let Some(locator) = &edit.locator else {
        let file = edit.file.as_deref().unwrap_or_default();
        let path = session.argument(file)?;
        let source = session.file(&path)?;
        if edit.expected_digest.as_deref() != Some(source.snapshot.digest()) {
            return Err(Failure {
                retry: "after_change",
                data: json!({"actualDigest": source.snapshot.digest()}),
                ..Failure::new(
                    "source_changed",
                    Exit::Conflict,
                    format!("{path} is not the text you read; run `scia read` again"),
                )
            });
        }
        return resolve_target(session, symbol, Some(file), edit.kind);
    };
    let selector = edit.symbol.as_deref().map(parse_selector).transpose()?;
    let file = edit
        .file
        .as_deref()
        .map(|file| session.argument(file))
        .transpose()?;
    let target = resolve_locator(session, locator)?;
    let same_symbol = selector.is_none_or(|selector| {
        let mut readings = readings(session, &selector, &target.file.file).into_iter();
        readings.any(|one| one.matches(&target.symbol))
    });
    let same_file = file.is_none_or(|file| file == target.file.file);
    if !(same_symbol && same_file) {
        let message = format!(
            "the locator names {} in {}, not the symbol you gave",
            target.symbol.qualified(),
            target.file.file
        );
        return Err(Failure::new("locator_mismatch", Exit::Conflict, message));
    }
    Ok(target)
}

/// The bytes to replace, and what to put there. `definition` starts after the indentation of its first line, and is
/// `enclosed` when it stands in another one.
fn change(
    source: &str,
    definition: &Range<usize>,
    input: &str,
    place: Place,
    enclosed: bool,
) -> Result<(Range<usize>, String), Failure> {
    let before = source[..definition.start]
        .rsplit('\n')
        .next()
        .unwrap_or_default();
    let before = before.strip_prefix('\u{feff}').unwrap_or(before);
    let after = source[definition.end..]
        .split('\n')
        .next()
        .unwrap_or_default();
    let line_end = line_end(source, definition.start);
    let text = with_line_ends(input, line_end);
    if text.trim().is_empty() {
        let message = match place {
            Place::Instead => "the new text is empty; `scia delete` deletes a definition",
            Place::Before | Place::After => "the new text is empty: there is nothing to insert",
        };
        return Err(Failure::new("invalid_input", Exit::Input, message));
    }
    // Only an indentation may be dropped, never the text of other code on that line.
    let indented = before.trim().is_empty();
    let unindented = if indented {
        text.strip_prefix(before).unwrap_or(&text)
    } else {
        &text
    };
    match place {
        Place::Instead => Ok((definition.clone(), unindented.to_owned())),
        Place::Before if !indented => Err(shared_line("before", before, enclosed)),
        Place::Before => {
            let at = definition.start;
            Ok((at..at, format!("{unindented}{line_end}{before}")))
        }
        Place::After if !after.trim().is_empty() => Err(shared_line("after", after, enclosed)),
        Place::After => {
            let at = definition.end;
            Ok((at..at, format!("{line_end}{text}")))
        }
    }
}

pub fn shared_line(side: &str, code: &str, enclosed: bool) -> Failure {
    let advice = if enclosed {
        "replace the enclosing definition"
    } else {
        "use an ordinary edit"
    };
    let shown: String = code.trim().chars().take(40).collect();
    let message = format!(
        "`{shown}` stands {side} the definition on the same line, and this edit would break it; {advice} instead"
    );
    Failure::new("shared_line", Exit::Conflict, message)
}

/// The end of the line `at` lies on; when that is the last line, the end of the file's first.
fn line_end(source: &str, at: usize) -> &'static str {
    let own = source[at..].find('\n').map(|found| at + found);
    let end = own.or_else(|| source.find('\n'));
    if end.is_some_and(|end| source[..end].ends_with('\r')) {
        "\r\n"
    } else {
        "\n"
    }
}

/// Without a BOM, which only the start of a file has, and without one line end at its end, because the range of a
/// definition has none.
fn with_line_ends(input: &str, line_end: &str) -> String {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    text.replace("\r\n", "\n").replace('\n', line_end)
}

pub fn range_edit(file: &SourceFile, range: Range<usize>, new_text: String) -> Value {
    // A place that does not exist becomes null, which the backend refuses.
    let position = |byte| -> Option<Position> {
        file.snapshot
            .position(byte, file.evidence.position_encoding)
    };
    json!({"documentChanges": [{
        "textDocument": {"uri": file.uri, "version": null},
        "edits": [{
            "range": {"start": position(range.start), "end": position(range.end)},
            "newText": new_text,
        }],
    }]})
}

fn rename_target(
    session: &mut Session,
    names: &[String],
    file: Option<&str>,
    kind: Option<SymbolKind>,
    locator: Option<&SourceLocator>,
) -> Result<Target, Failure> {
    match (locator, names) {
        (Some(locator), [_]) => resolve_locator(session, locator),
        (None, [symbol, _]) => resolve_target(session, symbol, file, kind),
        _ => {
            let message = "use rename SYMBOL NEW_NAME, or rename --locator JSON NEW_NAME";
            Err(Failure::new("invalid_arguments", Exit::Input, message))
        }
    }
}

/// What the rename does not reach. `left` is the text that keeps the old name, or with `local` that of the file.
fn rename_scope(
    target: &Target,
    name: &str,
    local: bool,
    left: Result<Mentions, Failure>,
) -> Vec<Warning> {
    let missed = if target.file.file.ends_with(".rs") {
        "a file or target added since it started, or lines it does not know, as behind an inactive cfg"
    } else {
        "untyped code in components, or a file of no project"
    };
    let (rest, left) = match left {
        Err(failure) => {
            let rest = format!(
                ", and look once with `rg -w {name}` for comments and strings: {}",
                failure.message
            );
            (rest, None)
        }
        Ok(left) if left.total > 0 => (String::new(), Some(left)),
        Ok(_) if local => (
            format!("; no comment or string in the file holds {name}"),
            None,
        ),
        Ok(_) => {
            let rest = format!(
                "; no comment or string holds {name}, and no file that the server does not read, but for those that git ignores"
            );
            (rest, None)
        }
    };
    let message = format!(
        "the server renames only the uses it knows: not {missed}; after the apply build the project{rest}"
    );
    let mut warnings = vec![Warning {
        code: "rename_scope",
        message,
    }];
    warnings.extend(left.map(|left| {
        let message = format!(
            "{name} stands on {} lines in comments, strings and files that the server does not read, and the rename leaves them as they are; after the apply change by hand those that mean {}, and no others:{}",
            left.total,
            target.symbol.qualified(),
            left.listed(name)
        );
        Warning {
            code: "old_name_in_text",
            message,
        }
    }));
    warnings
}

/// `checked` is the caller's word that it has looked at the lines that the rename leaves as they are.
fn rename(
    session: &mut Session,
    target: &Target,
    new_name: &str,
    checked: bool,
) -> Result<(Value, Vec<Warning>), Failure> {
    if target.symbol.is_impl_block() {
        let message = format!(
            "{} is an impl block and has no name of its own: name the type instead",
            target.symbol.qualified()
        );
        return Err(Failure::new("rename_refused", Exit::Conflict, message));
    }
    let source = &target.file;
    let place = source
        .snapshot
        .scalar_position(target.symbol.selection.start);
    let (line, column) = place.ok_or_else(|| range_unknown(&target.symbol))?;
    let at = SourcePosition { line, column };
    let file = Path::new(&source.file);
    let occurrence = Occurrence::of(target)?;
    // First, because it waits for the index: before that the server knows nothing to rename.
    let references = occurrence.ask_everywhere(session, false, |backend, file, at| {
        backend.references(file, at, true, MAX_REFERENCES)
    })?;
    let unresolved = occurrence.unresolved(session, &references)?;
    if let Some(unsearched) = &references.unsearched {
        return Err(incomplete(unsearched));
    }
    let (others, uses) = (references.others, references.spots);
    let references = references.answer;
    complete(&references)?;
    let paged = references.result.page.is_some();
    if !paged {
        return Err(incomplete(
            "the backend does not say whether the list is whole",
        ));
    }
    prepare(session, target, at)?;
    let implementations = session.query(|backend| backend.implementation(file, at));
    let implementations = supported(implementations)?;
    if let Some(implementations) = &implementations {
        complete(implementations)?;
    }

    let left = if checked {
        unresolved.warn(session, occurrence.name());
        false
    } else {
        warn_of_mentions(session, target, &others, &unresolved)?
    };

    let mut files = BTreeSet::from([source.file.clone()]);
    let answers = [Some(&references), implementations.as_ref()];
    for answer in answers.into_iter().flatten() {
        for uri in location_uris(&answer.result.result)? {
            let file = inside(session, uri).ok_or_else(|| external(uri))?;
            files.insert(file);
        }
    }
    let mut digests = BTreeMap::new();
    for file in files {
        let digest = if file == source.file {
            source.snapshot.digest().to_owned()
        } else {
            session.digest(&file)?
        };
        digests.insert(file, digest);
    }
    for answer in answers.into_iter().flatten() {
        require_shown(session, &answer.result.evidence, &digests)?;
    }
    let renamed = Renamed {
        symbol: &target.symbol,
        file: &source.file,
        uses: &uses,
        encoding: references.result.evidence.position_encoding,
        touched: &digests.keys().cloned().collect(),
        told: &unresolved.lines,
        // Every line of these is told, unless the caller has looked at them.
        told_files: if checked { &[] } else { &others },
    };
    let local = renamed.is_local(&source.symbols);
    let left_in_text = renamed.left_in_text(session, local);
    let scope = rename_scope(target, renamed.name(), local, left_in_text);
    let expected: Vec<ExpectedTarget> = digests
        .into_iter()
        .map(|(file, digest)| ExpectedTarget {
            path: file.into(),
            digest,
        })
        .collect();

    let preview = session.once(|backend| backend.rename(file, at, new_name, &expected));
    let preview = preview.map_err(|failure| {
        if failure.code == "server_error" {
            rename_refused(advised(failure))
        } else {
            advised(failure)
        }
    })?;
    let mut answer = created(session, preview.as_ref())?;
    if let Some(id) = answer["previewId"].as_str().filter(|_| left) {
        answer["previewId"] = json!(format!("{id}{UNCHECKED}"));
    }
    Ok((answer, scope))
}

/// Warns of the lines where the server does not look, or does not know what the name means: the rename leaves a use there
/// as it is. Whether there are any.
fn warn_of_mentions(
    session: &mut Session,
    target: &Target,
    others: &[String],
    unresolved: &Unresolved,
) -> Result<bool, Failure> {
    let mut mentions = Mentions::default();
    for line in &unresolved.lines {
        mentions.add_line(&line.file, line.number as usize, &line.text);
    }
    for file in others {
        let bytes = std::fs::read(Path::new(session.workspace()).join(file));
        let bytes = bytes.map_err(|error| incomplete(&format!("{file}: {error}")))?;
        let text = String::from_utf8_lossy(&bytes);
        mentions.add(file, &text, target.symbol.name(), None);
    }
    if mentions.total == 0 {
        let unsearched = |cut: &String| {
            let message = "after you have looked with `rg -w`, --mentions-checked goes on";
            Err(incomplete(&format!("{cut}; {message}")))
        };
        // What the server was not asked about is told, and stops nothing.
        unresolved.warn(session, target.symbol.name());
        return unresolved.cut.as_ref().map_or(Ok(false), unsearched);
    }
    let mut message = format!(
        "{} stands on {} lines that the server does not know or leaves out, and the rename leaves them as they are; look at each, apply with --mentions-checked, and then change those that are uses by hand",
        target.symbol.name(),
        mentions.total
    );
    let components = others.iter().any(|file| has_extension(file, &COMPONENTS));
    let lacking = if components && has_extension(&target.file.file, &SCRIPTS) {
        lacks_svelte_plugin(session)?
    } else {
        false
    };
    if lacking {
        message.push_str(
            ". With typescript-svelte-plugin the server finds the uses in Svelte components itself: `scia doctor` tells what is missing",
        );
    }
    message.push(':');
    message.push_str(&mentions.listed(target.symbol.name()));
    session.warn("still_mentioned", message);
    unresolved.warn_of_unasked(session);
    Ok(true)
}

/// Whether `doctor` has something to say about it.
fn lacks_svelte_plugin(session: &mut Session) -> Result<bool, Failure> {
    let backend = session.default_backend()?;
    let (files, servers) = configuration(&backend, session.root(), &mut Vec::new());
    let problem = svelte_problem(session.root(), &servers, &files, session.time_left());
    Ok(problem.is_some())
}

/// Asks the server whether the symbol can be renamed, when it can say so.
fn prepare(session: &mut Session, target: &Target, at: SourcePosition) -> Result<(), Failure> {
    let (source, symbol) = (&target.file, &target.symbol);
    let file = Path::new(&source.file);
    let answer = session.query(|backend| backend.prepare_rename(file, at));
    let answer = supported(answer).map_err(|failure| {
        if backend_code(&failure) == Some("server_error") {
            rename_refused(failure)
        } else {
            failure
        }
    })?;
    let Some(answer) = answer else {
        // Nothing would then prove that a location is that of the name.
        return if symbol.precision == Precision::Definition {
            Ok(())
        } else {
            Err(range_unknown(symbol))
        };
    };
    complete(&answer)?;
    let refused = |message: String| Failure::new("rename_refused", Exit::Conflict, message);
    // The backend gives the server's one answer, or its null, as a list.
    let [result] = answer
        .result
        .result
        .as_array()
        .map_or(&[][..], Vec::as_slice)
    else {
        let message = format!("the server does not rename {}", symbol.qualified());
        return Err(refused(message));
    };
    let named = if result["defaultBehavior"] == true {
        source.snapshot.slice(&symbol.selection) == Some(symbol.name())
    } else {
        let range = result.get("range").unwrap_or(result);
        let range: Option<LspRange> = serde_json::from_value(range.clone()).ok();
        let encoding = answer.result.evidence.position_encoding;
        range.and_then(|range| source.snapshot.byte_range(range, encoding))
            == Some(symbol.selection.clone())
    };
    if !named {
        let message = format!(
            "the server would rename another place than the name of {}",
            symbol.qualified()
        );
        return Err(refused(message));
    }
    Ok(())
}

fn rename_refused(failure: Failure) -> Failure {
    Failure {
        code: "rename_refused",
        exit: Exit::Conflict,
        message: format!("the server refuses the rename: {}", failure.message),
        ..failure
    }
}

/// `None` when the server does not have the request.
fn supported(answer: Result<Answer, Failure>) -> Result<Option<Answer>, Failure> {
    match answer {
        Err(failure) if backend_code(&failure) == Some("capability_unavailable") => Ok(None),
        answer => answer.map(Some),
    }
}

fn backend_code(failure: &Failure) -> Option<&str> {
    failure.backend.as_ref()?["code"].as_str()
}

/// Refuses an answer that may lack a use of the symbol.
pub fn complete(answer: &Answer) -> Result<(), Failure> {
    let result = &answer.result;
    match &answer.gap {
        None => {}
        Some(Gap::Indexing) => {
            return Err(Failure {
                retry: "safe",
                ..incomplete(
                    "the language server is still indexing; retry, or raise --timeout; when it never ends, restart it with `scia backend session stop --workspace PATH --server NAME`",
                )
            });
        }
        Some(gap) => return Err(gap.refusal()),
    }
    if result.page.is_some_and(|page| !page.complete) {
        return Err(incomplete(&format!(
            "there are more than {MAX_REFERENCES} references"
        )));
    }
    if !result.evidence.refresh_failures.is_empty() {
        let mut failure = incomplete("the server could not read some open files again");
        failure.data = json!({"files": result.evidence.refresh_failures.len()});
        return Err(failure);
    }
    Ok(())
}

fn incomplete(reason: &str) -> Failure {
    let message = format!("the uses of the symbol are not all known: {reason}");
    Failure::new("incomplete_references", Exit::Unavailable, message)
}

fn external(uri: &str) -> Failure {
    let message = "the symbol is also used or declared outside the workspace";
    Failure {
        data: json!({"uri": uri}),
        ..Failure::new("external_references", Exit::Conflict, message)
    }
}

/// Refuses when the server answered from other bytes than those that were read.
fn require_shown(
    session: &Session,
    evidence: &Evidence,
    digests: &BTreeMap<String, String>,
) -> Result<(), Failure> {
    for document in &evidence.documents {
        let file = inside(session, &document.uri);
        let Some((file, digest)) = file.and_then(|file| digests.get_key_value(&file)) else {
            continue;
        };
        if *digest != document.digest {
            return Err(Failure {
                retry: "safe",
                ..Failure::new(
                    "source_changed",
                    Exit::Conflict,
                    format!("{file} changed while the rename was prepared; run it again"),
                )
            });
        }
    }
    Ok(())
}

/// The files of a `Location[]` or `LocationLink[]`.
fn location_uris<'a>(result: &'a Value) -> Result<Vec<&'a str>, Failure> {
    let malformed = || {
        let message = "the language server gave a location without a file";
        Failure::new("malformed_server_result", Exit::Internal, message)
    };
    let locations = result.as_array().ok_or_else(malformed)?;
    let uri = |location: &'a Value| location["uri"].as_str().or(location["targetUri"].as_str());
    locations
        .iter()
        .map(|location| uri(location).ok_or_else(malformed))
        .collect()
}

/// The answer of a command that asked for a new preview; `None` when the edit changes nothing.
pub fn created(session: &Session, preview: Option<&Value>) -> Result<Value, Failure> {
    let Some(preview) = preview else {
        return Ok(json!({"unchanged": true}));
    };
    let stale = preview["staleReasons"].as_array();
    if stale.is_some_and(|reasons| !reasons.is_empty()) {
        return Err(Failure {
            retry: "safe",
            ..Failure::new(
                "source_changed",
                Exit::Conflict,
                "a file changed while the preview was made; run the command again",
            )
        });
    }
    preview_answer(session, preview)
}

fn show(session: &Session, preview: &Value) -> Result<Value, Failure> {
    let reasons = list(preview, "staleReasons")?;
    let reason = |reason: &Value| {
        let mut shown = json!({"code": reason["code"], "message": reason["message"]});
        if let Some(path) = reason["path"].as_str() {
            shown["file"] = json!(relative(session, path));
        }
        shown
    };
    let stale: Vec<Value> = reasons.iter().map(reason).collect();
    // The backend gives no diff against a file that is no longer the one it was made for.
    let mut answer = if stale.is_empty() {
        preview_answer(session, preview)?
    } else {
        preview_head(session, preview)?
    };
    answer["stale"] = json!(stale);
    Ok(answer)
}

fn preview_answer(session: &Session, preview: &Value) -> Result<Value, Failure> {
    let mut answer = preview_head(session, preview)?;
    let operations = list(&preview["plan"], "operations")?;
    // Between a rename of a file and the edits of it the order has a meaning.
    let only_text = operations
        .iter()
        .all(|operation| operation["edits"].is_array());
    let texts = operations
        .iter()
        .filter(|operation| operation["edits"].is_array());
    let paths = texts.filter_map(|operation| operation["path"].as_str());
    let names: Vec<_> = paths.map(|path| (path, relative(session, path))).collect();
    let diff = named_diff(text(preview, "diff")?, &names, only_text);
    answer["diff"] = json!(diff);
    Ok(answer)
}

/// The diff with these names of its files for their paths, both in the order of the steps; `sorted` by them, because a server gives the files of a rename in
/// another order each time.
fn named_diff(diff: &str, names: &[(&str, String)], sorted: bool) -> String {
    let mut starts: Vec<(usize, usize, &String)> = Vec::new();
    let mut from = 0;
    for (path, name) in names {
        // Both lines and the hunk after them, so that no line of the source itself is taken for a header.
        let header = format!("--- {path}\n+++ {path}\n");
        let start = diff[from..].find(&format!("{header}@@ "));
        if let Some(start) = start {
            starts.push((from + start, header.len(), name));
            from += start + header.len();
        }
    }
    let ends = starts.iter().skip(1).map(|(start, ..)| *start);
    let ends = ends.chain([diff.len()]);
    let mut parts: Vec<(&String, &str)> = starts
        .iter()
        .zip(ends)
        .map(|((start, header, name), end)| (*name, &diff[start + header..end]))
        .collect();
    if sorted {
        parts.sort_by_key(|(name, _)| *name);
    }
    let before = &diff[..starts.first().map_or(diff.len(), |(start, ..)| *start)];
    let parts = parts
        .iter()
        .map(|(name, hunks)| format!("--- {name}\n+++ {name}\n{hunks}"));
    parts.fold(before.to_owned(), |diff, part| diff + &part)
}

/// `{previewId, expiresAt, files}`
fn preview_head(session: &Session, preview: &Value) -> Result<Value, Failure> {
    let mut files: BTreeMap<String, usize> = BTreeMap::new();
    for operation in list(&preview["plan"], "operations")? {
        let edits = operation["edits"].as_array().map_or(0, Vec::len);
        let paths = ["path", "oldPath", "newPath"].map(|name| operation[name].as_str());
        for path in paths.into_iter().flatten() {
            *files.entry(relative(session, path)).or_default() += edits;
        }
    }
    if files.is_empty() {
        return Err(malformed_answer("plan.operations[].path"));
    }
    let files: Vec<Value> = files
        .into_iter()
        .map(|(file, edits)| json!({"file": file, "edits": edits}))
        .collect();
    Ok(json!({
        "previewId": text(preview, "previewId")?,
        "expiresAt": text(preview, "expiresAt")?,
        "files": files,
    }))
}

/// The files the preview changes, as answers name them.
fn previewed_files(session: &Session, preview: &Value) -> Result<Vec<String>, Failure> {
    let head = preview_head(session, preview)?;
    let files = list(&head, "files")?.iter();
    files
        .map(|file| Ok(text(file, "file")?.to_owned()))
        .collect()
}

fn applied(session: &Session, result: &Value) -> Result<Value, Failure> {
    let synchronized = result["sessionSynchronized"].as_bool();
    Ok(json!({
        "previewId": text(result, "previewId")?,
        "receiptId": text(result, "receiptId")?,
        "outcome": text(result, "outcome")?,
        "filesystemState": text(result, "filesystemState")?,
        "sessionSynchronized": synchronized.ok_or_else(|| malformed_answer("sessionSynchronized"))?,
        "files": manifest_files(session, result, "manifest")?,
    }))
}

fn receipt_answer(session: &Session, receipt: &Value) -> Result<Value, Failure> {
    let outcome = text(receipt, "outcome")?;
    let mut answer = json!({
        "receiptId": text(receipt, "receiptId")?,
        // The receipt of a recovery has none.
        "previewId": receipt["previewId"],
        "outcome": outcome,
        "filesystemState": text(receipt, "filesystemState")?,
        "files": manifest_files(session, receipt, "observedManifest")?,
    });
    if outcome == "applied" {
        answer["appliedAt"] = json!(text(receipt, "completedAt")?);
    }
    Ok(answer)
}

fn recovery(session: &Session, status: &Value) -> Result<Value, Failure> {
    let required = status["required"].as_bool();
    let mut transactions = Vec::new();
    for transaction in list(status, "transactions")? {
        let mut shown = json!({"kind": text(transaction, "kind")?});
        for name in [
            "transactionId",
            "receiptId",
            "filesystemState",
            "manifestDigest",
            "problems",
        ] {
            if let Some(value) = transaction.get(name) {
                shown[name] = value.clone();
            }
        }
        if let Some(path) = transaction["path"].as_str() {
            shown["record"] = json!(path);
        }
        if transaction.get("observedManifest").is_some() {
            shown["files"] = json!(manifest_files(session, transaction, "observedManifest")?);
        }
        transactions.push(shown);
    }
    let required = required.ok_or_else(|| malformed_answer("required"))?;
    let mut answer = json!({"required": required, "transactions": transactions});
    if required {
        answer["next"] = json!(recovery_next(&transactions));
    }
    Ok(answer)
}

fn recovery_next(transactions: &[Value]) -> String {
    // Both commands are refused while there is a single record that cannot be read.
    if transactions.iter().any(|shown| shown["kind"] != "valid") {
        return UNREADABLE_RECORD.to_owned();
    }
    let first = transactions.first().unwrap_or(&Value::Null);
    let value = |name: &str, unknown| first[name].as_str().unwrap_or(unknown).to_owned();
    let transaction = value("transactionId", "TRANSACTION_ID");
    let digest = value("manifestDigest", "DIGEST");
    match first["filesystemState"].as_str() {
        // The backend refuses a rollback then.
        Some("changed") => format!(
            "The apply has written every file and was interrupted while it cleaned up: nothing needs repair. `scia backend recovery accept-current {transaction} --manifest-digest {digest}` lets applies work again."
        ),
        Some("in_transition") => format!(
            "An apply may still be running: wait for it, then run `scia recovery status` again. If this stays, it was interrupted. {}",
            recovery_advice(&transaction, &digest)
        ),
        _ => recovery_advice(&transaction, &digest),
    }
}

const UNREADABLE_RECORD: &str = "The file that `scia recovery status` names under `record` should tell of an interrupted apply, but cannot be read. No apply and no recovery command works while it is there. Show this to the user: the user decides whether to move that file away, after a look at what the apply left behind.";

/// The way out after an apply that was interrupted. The backend takes either command only while the files are as the
/// last `recovery status` has recorded them.
pub fn recovery_advice(transaction: &str, digest: &str) -> String {
    format!(
        "Show this to the user: the user decides. `scia backend recovery rollback {transaction} --manifest-digest {digest}` puts the old text back. When it is refused with `recovery_failed`, as after a kill in the middle of a file, `scia backend recovery accept-current {transaction} --manifest-digest {digest}` leaves the files as they are and lets applies work again; put the files that `scia recovery status` lists right by hand, for example from git. It also deletes `.lspctl-{transaction}` in the workspace, which holds their old text: copy that first when git does not have it. After every change to these files run `scia recovery status` again, because the digest changes with them."
    )
}

/// `{file, digest?}` of each entry; a file that is not there has no digest.
fn manifest_files(session: &Session, record: &Value, name: &str) -> Result<Vec<Value>, Failure> {
    list(record, name)?
        .iter()
        .map(|entry| {
            let mut file = json!({"file": relative(session, text(entry, "path")?)});
            if let Some(digest) = entry["contentDigest"].as_str() {
                file["digest"] = json!(digest);
            }
            Ok(file)
        })
        .collect()
}

fn relative(session: &Session, path: &str) -> String {
    let inside = Path::new(path).strip_prefix(session.workspace()).ok();
    inside
        .and_then(Path::to_str)
        .unwrap_or(path)
        .replace(std::path::MAIN_SEPARATOR, "/")
}

fn backend_warnings(answer: &Value) -> Vec<Warning> {
    let warning = |warning: &Value| {
        let message = warning["message"].as_str().unwrap_or_default();
        match warning["code"].as_str() {
            Some("session_synchronization_failed") => Warning {
                code: "session_synchronization_failed",
                message: message.to_owned(),
            },
            code => Warning {
                code: "backend_warning",
                message: format!("{}: {message}", code.unwrap_or("unnamed")),
            },
        }
    };
    let warnings = answer["warnings"].as_array().into_iter().flatten();
    warnings.map(warning).collect()
}

fn text<'a>(record: &'a Value, name: &str) -> Result<&'a str, Failure> {
    record[name].as_str().ok_or_else(|| malformed_answer(name))
}

fn list<'a>(record: &'a Value, name: &str) -> Result<&'a [Value], Failure> {
    let list = record[name].as_array().map(Vec::as_slice);
    list.ok_or_else(|| malformed_answer(name))
}

fn malformed_answer(name: &str) -> Failure {
    let message = format!("the backend's answer has no valid {name}");
    Failure::new("malformed_backend_answer", Exit::Internal, message)
}

/// A refusal says that nothing was written; anything else leaves that open.
fn apply_failure(id: &str, failure: lspctl::Failure) -> Failure {
    let refused = matches!(failure.delivery.as_str(), "not_sent" | "not_applicable");
    // The backend's records can fail after its write too, and it does not say which it was.
    let records = matches!(
        failure.code.as_str(),
        "state_unavailable" | "state_capacity_exceeded" | "stored_state_version_unsupported"
    );
    let failure = advised(failure);
    if !refused || records {
        return unknown_outcome(id, &failure.message, failure.backend);
    }
    failure
}

fn unknown_outcome(id: &str, reason: &str, backend: Option<Value>) -> Failure {
    let message = format!(
        "it is not known whether {id} was applied ({reason}); do not apply it again: {}",
        what_happened(id)
    );
    Failure {
        backend,
        ..Failure::new("apply_outcome_unknown", Exit::Recovery, message)
    }
}

fn what_happened(id: &str) -> String {
    format!(
        "run `scia receipt show {id}`, then `scia recovery status`; if neither shows the apply, nothing was written, unless a recovery was settled since: check `git diff`, then make a new preview"
    )
}

/// The failure in scia's terms, with what to do next.
pub fn advised(failure: lspctl::Failure) -> Failure {
    let advice = advice(&failure);
    let mut failure = Failure::from(failure);
    if let Some(advice) = advice {
        failure.message = format!("{} {advice}", failure.message);
    }
    if failure.code == "source_changed" {
        failure.retry = "safe";
    }
    if backend_code(&failure) == Some("application_busy") {
        // The backend calls it safe, but a preview stays reserved for ever when its apply was killed.
        failure.retry = "after_change";
    }
    failure
}

/// Whether the edit holds operations on whole files.
fn has_unsupported(data: &Value) -> bool {
    let unsupported = data["unsupported"].as_array();
    unsupported.is_some_and(|operations| !operations.is_empty())
}

fn advice(failure: &lspctl::Failure) -> Option<String> {
    let named = |name: &str| failure.data[name].as_str();
    let advice = match failure.code.as_str() {
        "unexpected_target" if has_unsupported(&failure.data) => {
            "Nothing was written. The server wants to rename, create or delete a file with it, and renaming a file, or a module that has its own file, is not supported: use ordinary edits."
        }
        "unexpected_target" => {
            "Nothing was written. Files under `changed` were edited meanwhile: run the command again. Files under `unexpected` were not among the references: when this is an implementation, rename the method where its trait or interface declares it; else use `scia replace`."
        }
        "proposal_stale" => {
            "Nothing was written. The file or the language server changed meanwhile: run `scia read` and start again."
        }
        "preview_stale" => {
            "Nothing was written. `scia preview show` names the files that changed; if it names none, the language server was restarted. Read the code again and make a new preview."
        }
        "preview_unknown" => {
            "It has expired, was discarded or is already applied: `scia receipt show` with this ID tells which; else make a new preview."
        }
        "state_record_unknown" => {
            "No finished apply has this ID; `scia recovery status` shows one that was interrupted."
        }
        "preview_foreign" | "receipt_foreign" => "Name its workspace with --workspace.",
        "preview_unguarded" => "It was not made by scia: make a new one with scia.",
        "server_edit_unguarded" => {
            "Nothing was written. The server wants to change files on its own: change this symbol with `scia replace`."
        }
        "resource_limit_exceeded" => {
            return Some(match named("setting") {
                Some(setting) => {
                    format!("Raise {setting} in the configuration of lspctl, and run it again.")
                }
                None => "Make a smaller change.".to_owned(),
            });
        }
        "server_selection_failed" => {
            return named("path").map(|path| {
                format!("The language server has no route for {path}: add its extension to `routes` in the configuration of lspctl.")
            });
        }
        "application_busy" => {
            let id = named("previewId").unwrap_or("ID");
            return Some(format!(
                "Another apply of this preview is running or was interrupted: {}",
                what_happened(id)
            ));
        }
        "application_cancelled" => "Nothing was written; the same preview can be applied again.",
        "workspace_lock_timeout" => {
            "This call wrote nothing, but another apply is running in the workspace: when it has ended, run `scia preview show` with this ID to see whether it can still be applied."
        }
        "rolled_back" => "Every file is as it was before: make a new preview.",
        "recovery_required" => {
            return Some(format!(
                "Run `scia recovery status` for the values. {}",
                recovery_advice("TRANSACTION_ID", "DIGEST")
            ));
        }
        "recovery_evidence_invalid" => UNREADABLE_RECORD,
        "document_changed_during_query" | "document_changed_while_reading" | "content_modified" => {
            "Nothing was written; run the command again."
        }
        _ => return None,
    };
    Some(advice.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The source after the change; `[` and `]` mark the definition in `marked`.
    fn changed(marked: &str, input: &str, place: Place) -> Result<String, &'static str> {
        let start = marked.find('[').unwrap();
        let end = marked.find(']').unwrap() - 1;
        let mut source = marked.replace(['[', ']'], "");
        let (range, text) =
            change(&source, &(start..end), input, place, true).map_err(|failure| failure.code)?;
        source.replace_range(range, &text);
        Ok(source)
    }

    #[test]
    fn the_files_of_a_diff_come_in_the_order_of_their_names() {
        // The first file has a line that looks like the header of the other one.
        let b = "--- /w/b.rs\n+++ /w/b.rs\n@@ -1,2 +1,2 @@\n--- /w/a.rs\n+++ /w/a.rs\n x\n";
        let a = "--- /w/a.rs\n+++ /w/a.rs\n@@ -1 +1 @@\n-old\n+new\n";
        let names = [
            ("/w/b.rs", "b.rs".to_owned()),
            ("/w/a.rs", "a.rs".to_owned()),
        ];
        let named_a = a.replacen("/w/", "", 2);
        let named_b = b.replacen("/w/", "", 2);
        let expected = [&*named_a, &*named_b].concat();
        assert_eq!(named_diff(&[b, a].concat(), &names, true), expected);
        // With the rename of a file the order is that of the steps.
        let diff = ["rename /w/c.rs -> /w/b.rs\n", b, a].concat();
        let expected = ["rename /w/c.rs -> /w/b.rs\n", &named_b, &named_a].concat();
        assert_eq!(named_diff(&diff, &names, false), expected);
        // Two steps in one file, and one of them without a change.
        let names = [names[1].clone(), names[1].clone()];
        let twice = named_diff(&[a, a].concat(), &names, true);
        assert_eq!(twice, named_a.repeat(2));
        assert_eq!(named_diff(a, &names, true), named_a);
    }

    #[test]
    fn a_new_text_keeps_the_line_ends_and_the_indentation_of_the_file() {
        use Place::{After, Before, Instead};
        let table = [
            // One line end at the end is dropped, a second one is the caller's.
            ("[f]\n", "g\n", Instead, "g\n"),
            ("[f]\n", "g\n\n", Instead, "g\n\n"),
            ("[f]", "g\r\n", Instead, "g"),
            // CRLF is taken over, and not doubled.
            ("a\r\n[f]\r\n", "g\nh\n", Instead, "a\r\ng\r\nh\r\n"),
            ("a\r\n[f]\r\n", "g\r\nh", Instead, "a\r\ng\r\nh\r\n"),
            // And taken out where the file has none.
            ("a\n[f]\n", "g\r\nh\r\n", Instead, "a\ng\nh\n"),
            ("a\n[f]\n", "g\r\nh\r\n", Before, "a\ng\nh\nf\n"),
            ("a\n[f]\n", "g\r\nh\r\n", After, "a\nf\ng\nh\n"),
            // A BOM is the file's alone, and does not hide the indentation.
            ("  [f]\n", "\u{feff}  g\n", Instead, "  g\n"),
            ("\u{feff}[f]\n", "\u{feff}g\n", Before, "\u{feff}g\nf\n"),
            ("[f]\n", "\u{feff}g\n", After, "f\ng\n"),
            // In a mixed file the definition's first line decides, and on the last line the file's first.
            ("a\r\n[f\n]\r\n", "g\nh", Instead, "a\r\ng\nh\r\n"),
            ("a\n[f\r\n}]\n", "g\nh", Instead, "a\ng\r\nh\n"),
            ("a\r\nb\n[f]", "g\nh", Instead, "a\r\nb\ng\r\nh"),
            // The indentation that is there already is dropped once, and only from the first line.
            ("  [f]\n", "  g\n  h", Instead, "  g\n  h\n"),
            ("  [f]\n", "    g", Instead, "    g\n"),
            ("  [f]\n", "g", Instead, "  g\n"),
            ("\t[f]\n", "  g", Instead, "\t  g\n"),
            ("a; [f]\n", "a; g", Instead, "a; a; g\n"),
            ("  [f]\n", "  g\n", Before, "  g\n  f\n"),
            ("  [f]\r\n", "g\n", Before, "  g\r\n  f\r\n"),
            ("\u{feff}[f]\n", "g", Before, "\u{feff}g\nf\n"),
            ("  [f]\n", "  g\n", After, "  f\n  g\n"),
            ("a\r\n[f]", "g\n", After, "a\r\nf\r\ng"),
            ("[f]\n", "\ng\n", After, "f\n\ng\n"),
        ];
        for (source, input, place, expected) in table {
            let case = format!("{source:?} {input:?} {place:?}");
            assert_eq!(
                changed(source, input, place).as_deref(),
                Ok(expected),
                "{case}"
            );
        }
        for input in ["", "\n", " \r\n", "\u{feff}\n"] {
            for place in [Instead, Before, After] {
                assert_eq!(changed("[f]", input, place), Err("invalid_input"));
            }
        }
    }

    #[test]
    fn an_insertion_never_shares_a_line_with_other_code() {
        use Place::{After, Before, Instead};
        let table = [
            ("a; [f]\n", true, false),
            ("/* a */ [f]\n", true, false),
            ("[f],\n", false, true),
            ("[f];\n", false, true),
            ("[f] // a\n", false, true),
            ("{ [f] }", true, true),
            ("a\n \t[f] \t\r\nb", false, false),
            ("[f]", false, false),
        ];
        for (source, before, after) in table {
            let shared = |place| changed(source, "g", place) == Err("shared_line");
            assert_eq!(
                (shared(Before), shared(After)),
                (before, after),
                "{source:?}"
            );
            assert!(!shared(Instead), "{source:?}");
        }
    }

    #[test]
    fn a_shared_line_is_left_to_the_enclosing_definition_or_to_an_ordinary_edit() {
        for (enclosed, advice) in [
            (true, "replace the enclosing definition instead"),
            (false, "use an ordinary edit instead"),
        ] {
            for place in [Place::Before, Place::After] {
                let failure = change("a; f; b", &(3..4), "g", place, enclosed).unwrap_err();
                assert_eq!(failure.code, "shared_line");
                assert!(failure.message.ends_with(advice), "{}", failure.message);
            }
        }
    }

    fn backend_failure(category: &str, code: &str, delivery: &str) -> lspctl::Failure {
        lspctl::Failure {
            exit_code: 1,
            category: category.to_owned(),
            code: code.to_owned(),
            message: "m".to_owned(),
            stage: "s".to_owned(),
            delivery: delivery.to_owned(),
            retry: "safe".to_owned(),
            data: json!({}),
            server_error: None,
            partial_result: None,
        }
    }

    #[test]
    fn an_apply_that_may_have_written_has_an_unknown_outcome() {
        for (category, delivery) in [
            ("unavailable", "sent"),
            ("internal", "uncertain"),
            ("recovery", "sent"),
            ("mutation", "a new word"),
        ] {
            let failure = apply_failure("prv_1", backend_failure(category, "c", delivery));
            assert_eq!(
                (failure.code, failure.exit, failure.retry),
                ("apply_outcome_unknown", Exit::Recovery, "never")
            );
            assert_eq!(failure.backend.unwrap()["delivery"], delivery);
            let show = failure.message.find("scia receipt show prv_1").unwrap();
            let status = failure.message.find("scia recovery status").unwrap();
            assert!(show < status);
        }
        for (category, code, delivery, expected, exit) in [
            (
                "mutation",
                "preview_stale",
                "not_applicable",
                "mutation_refused",
                5,
            ),
            (
                "unavailable",
                "owner_unavailable",
                "not_sent",
                "backend_unavailable",
                4,
            ),
            (
                "recovery",
                "recovery_required",
                "not_applicable",
                "recovery_required",
                6,
            ),
        ] {
            let failure = apply_failure("prv_1", backend_failure(category, code, delivery));
            assert_eq!((failure.code, failure.exit as u8), (expected, exit));
        }
        // The backend gives the same answer when its records fail before the write and after it.
        let records = backend_failure("unavailable", "state_unavailable", "not_applicable");
        let failure = apply_failure("prv_1", records);
        assert_eq!(
            (failure.code, failure.retry),
            ("apply_outcome_unknown", "never")
        );
    }

    #[test]
    fn only_an_apply_without_an_answer_has_an_unknown_outcome() {
        let died = || Failure::new("internal_error", Exit::Internal, "m");
        let timeout = || Failure::new("timeout", Exit::Unavailable, "m");
        let id = "prv_1".to_owned();
        let apply = interrupted(
            &Command::Apply {
                id: id.clone(),
                mentions_checked: false,
                diagnostics: false,
            },
            died(),
        );
        assert_eq!(
            (apply.code, apply.exit),
            ("apply_outcome_unknown", Exit::Recovery)
        );
        let show = Command::Preview {
            command: PreviewCommand::Show { id },
        };
        assert_eq!(interrupted(&show, timeout()).code, "timeout");
    }

    #[test]
    fn the_next_step_fits_how_far_the_interrupted_apply_came() {
        let next = |state: &str| {
            let transaction = json!({
                "kind": "valid",
                "transactionId": "txn_1",
                "manifestDigest": "sha256:1",
                "filesystemState": state,
            });
            recovery_next(&[transaction])
        };
        let partial = next("partial");
        assert_eq!(partial, recovery_advice("txn_1", "sha256:1"));
        assert!(next("in_transition").starts_with("An apply may still be running"));
        assert!(next("in_transition").ends_with(&partial));
        let changed = next("changed");
        assert!(changed.contains("accept-current txn_1 --manifest-digest sha256:1"));
        assert!(!changed.contains("rollback"));
    }
}
