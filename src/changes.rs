//! The uses that a change has forgotten: of what it removed, and of what its uses see differently.
//!
//! What has changed is told by git and by the text of both versions, because no server knows the old one. Who uses it is
//! told by the server, of the files as they are now.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

use serde_json::{Value, json};

use crate::backend::{self, Session};
use crate::definitions::{self, Definition};
use crate::mentions::is_word;
use crate::navigation::{MAX_LINE_CHARACTERS, Occurrence, PAGE, Spot, line_text};
use crate::output::{Completeness, Exit, Failure, Meta, Warning, without_middle};
use crate::projects::{self, COMPONENTS, has_extension, is_rust};
use crate::resolve::Target;
use crate::rust_text::{self, Candidate, Used, group_end};
use crate::symbols::{Symbol, SymbolKind, impl_of_trait, own_type};
use crate::text::Snapshot;
use crate::unresolved::{Line, Listed, Unresolved};
use crate::untyped;

/// Each costs a search.
const MAX_DEFINITIONS: usize = 50;
const MAX_LINES: usize = 100;
/// Of the old versions, each read by a git of its own.
const MAX_CHANGED_FILES: usize = 500;
const MAX_NAMED: usize = 20;

/// What a change has done to the files of the workspace.
#[derive(Default)]
struct Diff {
    /// The commit it is compared with.
    base: String,
    files: Vec<ChangedFile>,
    /// Those that could not be read, or were too many.
    left_out: usize,
    /// Those in other languages, of which nothing is known here.
    others: usize,
    /// Those of the repository that are not below the workspace.
    outside: usize,
}

struct ChangedFile {
    file: String,
    was: String,
    /// Empty when it is gone.
    now: String,
    /// The lines that are new, from 0; an empty range where some are gone.
    touched: Vec<Range<usize>>,
}

/// A definition that is no longer what its uses expect.
struct Change {
    how: How,
    /// The file that had it.
    from: String,
    was: Definition,
    /// The file that has it, and what it is there.
    now: Option<(String, Definition)>,
    /// It is a part of something that is gone too, whose uses matter more.
    minor: bool,
    /// Several others are called so, and which of them its uses find now is not known.
    guessed: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    Removed,
    /// Another file defines what is called so.
    Moved,
    /// Its uses see it differently.
    Changed,
}

#[derive(Default)]
struct Compared {
    changes: Vec<Change>,
    /// How many differ only in what no use sees.
    inside: usize,
}

pub fn changes(session: &mut Session, base: &str) -> Result<(Value, Meta), Failure> {
    let diff = Diff::since(session, base)?;
    let compared = compare(&diff.files);
    let touched: BTreeMap<&str, &[Range<usize>]> = diff
        .files
        .iter()
        .map(|file| (&*file.file, &*file.touched))
        .collect();
    let mut answer = Answer::default();
    for change in &compared.changes {
        if answer.definitions.len() == MAX_DEFINITIONS || !session.has_time() {
            answer.skipped.push(change.was.path.join("/"));
            continue;
        }
        let before = session.take_warnings();
        let found = change.left(session, &touched);
        answer.warnings.extend(before);
        let own = session.take_warnings().into_iter().map(|mut warning| {
            if warning.code == "uses_not_searched" {
                warning.message = format!("{}: {}", change.was.name(), warning.message);
            }
            warning
        });
        answer.warnings.extend(own);
        match found {
            Ok(found) => answer.add(change, found),
            // Such as that no server is configured for the file; those for others may answer.
            Err(failure) => answer.fail(change, failure),
        }
    }
    let nothing = answer.definitions.is_empty();
    if let Some(failure) = answer.failure.take().filter(|_| nothing) {
        return Err(failure);
    }
    Ok(answer.told(session, &diff, compared.inside))
}

impl Diff {
    fn since(session: &Session, base: &str) -> Result<Self, Failure> {
        let git = |arguments: &[&str]| -> Result<Vec<u8>, String> {
            let mut git = Command::new("git");
            // A repository may name programs for git to run here.
            git.args(["-c", "core.fsmonitor=false", "-c", "core.quotePath=false"]);
            git.args(arguments);
            projects::output(git.current_dir(session.root()), session.time_left())
        };
        let failed = |reason: String| {
            let message = format!("git does not tell what has changed: {reason}");
            Failure::new("no_changes_known", Exit::Input, message)
        };
        let commit = commit_of(base, &git).map_err(failed)?;
        let compare = |options: &[&str]| {
            let plain = ["--no-ext-diff", "--no-textconv", "--no-color", "--relative"];
            let plain = [&["diff"], &plain[..], &["--no-renames"], options];
            git(&[&plain.concat()[..], &[&*commit, "--"]].concat())
        };
        let names = compare(&["--name-status", "-z"]).map_err(failed)?;
        let prefixes = ["--src-prefix=a/", "--dst-prefix=b/"];
        let bare = ["-U0", "--inter-hunk-context=0", "--text"];
        let lines = compare(&[&bare[..], &prefixes].concat());
        let touched = touched_lines(&String::from_utf8_lossy(&lines.map_err(failed)?));
        let new = git(&["ls-files", "--others", "--exclude-standard", "-z"]).map_err(failed)?;
        let unmerged = git(&["diff", "--name-only", "--diff-filter=U", "--relative", "-z"]);
        let unmerged = String::from_utf8_lossy(&unmerged.map_err(failed)?).into_owned();

        let everywhere = git(&["diff", "--name-only", "--no-renames", "-z", &commit, "--"]);
        let count = |names: &[u8]| names.iter().filter(|byte| **byte == 0).count();
        let everywhere = count(&everywhere.map_err(failed)?);
        let mut diff = Self {
            base: commit.clone(),
            // Two fields for each.
            outside: everywhere.saturating_sub(count(&names) / 2),
            ..Self::default()
        };
        let names = String::from_utf8_lossy(&names).into_owned();
        let mut fields = names.split('\0');
        while let Some((status, file)) = fields.next().zip(fields.next()) {
            if definitions::code_of(file, "").is_none() {
                diff.others += 1;
                continue;
            }
            if diff.files.len() == MAX_CHANGED_FILES || !session.has_time() {
                diff.left_out += 1;
                continue;
            }
            let was = if status == "A" {
                Vec::new()
            } else {
                git(&["show", "--no-textconv", &format!("{commit}:./{file}")]).map_err(failed)?
            };
            let now = if status == "D" {
                Some(String::new())
            } else {
                read(session, file)
            };
            let Some(now) = now else {
                diff.left_out += 1;
                continue;
            };
            // One that is resolved stays unmerged until it is added.
            let in_conflict = unmerged.split('\0').any(|one| one == file)
                && now.lines().any(|line| line.starts_with("<<<<<<< "));
            if in_conflict {
                let message = format!("{file} has a merge conflict; resolve it first");
                return Err(failed(message));
            }
            diff.files.push(ChangedFile {
                file: file.to_owned(),
                was: String::from_utf8_lossy(&was).into_owned(),
                now,
                touched: touched.get(file).cloned().unwrap_or_default(),
            });
        }
        let all = 0..usize::MAX;
        for file in String::from_utf8_lossy(&new).split_terminator('\0') {
            if definitions::code_of(file, "").is_none() {
                diff.others += 1;
                continue;
            }
            let full = diff.files.len() == MAX_CHANGED_FILES || !session.has_time();
            let Some(now) = read(session, file).filter(|_| !full) else {
                diff.left_out += 1;
                continue;
            };
            diff.files.push(ChangedFile {
                file: file.to_owned(),
                was: String::new(),
                now,
                touched: vec![all.clone()],
            });
        }
        Ok(diff)
    }
}

/// The commit from which the current one has gone on: where a branch left `base`.
fn commit_of(
    base: &str,
    git: &impl Fn(&[&str]) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let named = format!("{base}^{{commit}}");
    let commit = git(&["rev-parse", "--verify", "--end-of-options", &named])
        .map_err(|reason| format!("{base:?} is no commit here ({reason})"))?;
    let commit = String::from_utf8_lossy(&commit).trim().to_owned();
    let common = git(&["merge-base", &commit, "HEAD"])?;
    let common = String::from_utf8_lossy(&common).trim().to_owned();
    if common.is_empty() {
        return Err(format!("{base:?} and HEAD have no commit in common"));
    }
    Ok(common)
}

/// `None` for what is no readable file, such as a link to nothing.
fn read(session: &Session, file: &str) -> Option<String> {
    let bytes = std::fs::read(session.root().join(file)).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The new lines of each file, by a diff without context.
fn touched_lines(diff: &str) -> BTreeMap<String, Vec<Range<usize>>> {
    let mut touched: BTreeMap<String, Vec<Range<usize>>> = BTreeMap::new();
    let mut file = String::new();
    // How many lines of the hunk are still to come: one of them may look like a header.
    let mut inside = 0;
    for line in diff.lines() {
        if inside > 0 {
            // `\ No newline at end of file` is no line.
            inside -= usize::from(line.starts_with(['+', '-']));
        } else if let Some(name) = line.strip_prefix("+++ ") {
            // Git ends a name with blanks with a tab.
            let name = name.trim_end_matches('\t');
            file = name.strip_prefix("b/").unwrap_or_default().to_owned();
        } else if let Some((was, now)) = hunk(line) {
            inside = was.len() + now.len();
            touched.entry(file.clone()).or_default().push(now);
        }
    }
    touched
}

/// Whether one of the lines is new, or some between them are gone.
fn is_touched(touched: Option<&[Range<usize>]>, lines: &Range<usize>) -> bool {
    let mut touched = touched.unwrap_or_default().iter();
    touched.any(|new| new.start < lines.end && lines.start < new.end)
}

/// The old and the new lines in `@@ -1,2 +3,4 @@`, from 0.
fn hunk(line: &str) -> Option<(Range<usize>, Range<usize>)> {
    let mut sides = line.strip_prefix("@@ -")?.split(' ');
    let side = |text: &str| {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        let (start, count): (usize, usize) = (start.parse().ok()?, count.parse().ok()?);
        // With no lines the number is that of the line before.
        let start = if count == 0 { start } else { start - 1 };
        Some(start..start + count)
    };
    Some((
        side(sides.next()?)?,
        side(sides.next()?.strip_prefix('+')?)?,
    ))
}

fn compare(files: &[ChangedFile]) -> Compared {
    let mut compared = Compared::default();
    let mut gone: Vec<(&str, Definition)> = Vec::new();
    let mut new: Paths<(&str, Definition)> = BTreeMap::new();
    for file in files {
        let was = by_path(definitions::of(&file.file, &file.was));
        let mut now = by_path(definitions::of(&file.file, &file.now));
        for (path, was) in was {
            let Some(now) = now.remove(&path) else {
                gone.extend(was.into_iter().map(|one| (&*file.file, one)));
                continue;
            };
            // Several of one path are overloads, or versions for other platforms.
            let mut rest: Vec<&Definition> = now.iter().collect();
            let mut lost = Vec::new();
            for one in &was {
                match rest.iter().position(|other| other.serves(one)) {
                    Some(at) => {
                        rest.remove(at);
                    }
                    None => lost.push(one),
                }
            }
            let inside = lost.is_empty() && bodies(&was, &file.was) != bodies(&now, &file.now);
            compared.inside += usize::from(inside);
            for (index, was) in lost.into_iter().enumerate() {
                let now = rest.get(index).copied().or(now.first());
                compared.changes.push(Change {
                    how: How::Changed,
                    from: file.file.clone(),
                    was: was.clone(),
                    now: now.map(|one| (file.file.clone(), one.clone())),
                    minor: false,
                    guessed: false,
                });
            }
        }
        for (path, now) in now {
            let now = now.into_iter().map(|one| (&*file.file, one));
            new.entry(path).or_default().extend(now);
        }
    }

    // Where what is gone from a file may be now. A module is often called like the function in it.
    let all = |path: &[String], kind: SymbolKind| -> Vec<&(&str, Definition)> {
        let all = || new.get(path).into_iter().flatten();
        let same: Vec<_> = all().filter(|(_, one)| one.kind == kind).collect();
        if same.is_empty() {
            all().collect()
        } else {
            same
        }
    };
    let left: BTreeSet<(&str, Vec<String>)> = gone
        .iter()
        .map(|(file, was)| (*file, normalised(&was.path)))
        .collect();
    for (file, was) in gone {
        let found = all(&normalised(&was.path), was.kind);
        // One of several would be a guess.
        let now = found.first().filter(|_| found.len() == 1).copied();
        let holder = holder(&was.path);
        let holder_left = left.contains(&(file, holder.clone()));
        let moved_with = now.is_some_and(|(to, now)| {
            let mut holders = new.get(&holder).into_iter().flatten();
            holder_left && now.serves(&was) && holders.any(|(other, _)| to == other)
        });
        // Its uses find it through what holds it.
        if moved_with {
            continue;
        }
        compared.changes.push(Change {
            how: if now.is_some() {
                How::Moved
            } else {
                How::Removed
            },
            from: file.to_owned(),
            now: now.map(|(file, now)| ((*file).to_owned(), now.clone())),
            guessed: now.is_none() && !found.iter().all(|(_, one)| one.serves(&was)),
            was,
            minor: holder_left,
        });
    }
    // The uses of what implements a trait are those of the trait.
    let of_trait = |one: &Definition| {
        let block = one.path.iter().rev().nth(1);
        block.and_then(|block| impl_of_trait(block)) == Some(true)
    };
    compared.changes.retain(|change| !of_trait(&change.was));
    let order = |change: &Change| (change.minor, change.from.clone(), change.was.range.start);
    compared.changes.sort_by_key(order);
    compared
}

/// The texts without blanks.
fn bodies(all: &[Definition], text: &str) -> Vec<String> {
    let texts = all.iter().map(|one| &text[one.range.clone()]);
    texts
        .map(|text| text.split_whitespace().collect())
        .collect()
}

type Paths<T> = BTreeMap<Vec<String>, Vec<T>>;

fn by_path(definitions: Vec<Definition>) -> Paths<Definition> {
    let mut paths: Paths<Definition> = BTreeMap::new();
    for definition in definitions {
        let path = normalised(&definition.path);
        if definition.name() == "_" {
            continue;
        }
        paths.entry(path).or_default().push(definition);
    }
    paths
}

/// With the type alone for its impl blocks, which may get other bounds.
fn normalised(path: &[String]) -> Vec<String> {
    let part = |part: &String| match own_type(part) {
        Some(own) => format!("impl {own}"),
        None => part.clone(),
    };
    path.iter().map(part).collect()
}

/// The path of the type or module that something stands in; for an impl block that of its type.
fn holder(path: &[String]) -> Vec<String> {
    let (_, holder) = path.split_last().unwrap_or((const { &String::new() }, &[]));
    let mut holder = normalised(holder);
    if let Some(last) = holder.last_mut() {
        *last = last.strip_prefix("impl ").unwrap_or(last).to_owned();
    }
    holder
}

/// What is left of the uses of one definition.
#[derive(Default)]
struct Left {
    /// How many uses the server knows, without imports.
    uses: Option<usize>,
    lines: Vec<(Line, Option<Doubt>)>,
    /// Why there may be more.
    lacking: bool,
}

/// Why a line may be no use.
#[derive(Clone, Copy, PartialEq, PartialOrd, Eq, Ord)]
enum Doubt {
    /// The server does not know what stands there.
    Unknown,
    /// Nor anything else in the file: it is for another platform, or belongs to no project.
    Unloaded,
}

impl Change {
    fn left(
        &self,
        session: &mut Session,
        touched: &BTreeMap<&str, &[Range<usize>]>,
    ) -> Result<Left, Failure> {
        let now = self.now.as_ref();
        let sees_other = now.is_some_and(|(_, now)| !now.serves(&self.was));
        // Those who import it, or name it by its path, may not find it any longer.
        let hidden = |now: &Definition| {
            now.reach() < self.was.reach() || now.is_default() != self.was.is_default()
        };
        let hidden = now.is_none_or(|(_, now)| hidden(now)) || self.how == How::Moved;
        let mut left = Left::default();
        if hidden {
            left = self.still_named(session)?;
            left.lacking |= self.guessed;
        }
        if let Some((file, now)) = now.filter(|_| sees_other) {
            let used = self.not_changed_with_it(session, (file, now), touched, hidden)?;
            let known: BTreeSet<_> = left.lines.iter().map(|(line, _)| line.at()).collect();
            let more = used.lines.into_iter();
            let more: Vec<_> = more
                .filter(|(line, _)| !known.contains(&line.at()))
                .collect();
            left.lines.extend(more);
            left.uses = used.uses;
            left.lacking |= used.lacking;
            left.lines.sort_by_key(|(_, doubt)| *doubt);
        }
        Ok(left)
    }

    /// The lines that name what is no longer there.
    fn still_named(&self, session: &mut Session) -> Result<Left, Failure> {
        let mut keys = 0;
        let mut short = Vec::new();
        let mut unresolved = if is_rust(&self.from) {
            let used = Used {
                name: self.was.name(),
                kind: Some(self.was.kind),
                own_type: self.was.own_type(),
            };
            // The file may be gone.
            let there = session.root().join(&self.from).is_file();
            let file = there.then(|| self.from.clone());
            let file = file.or_else(|| rust_text::any_file(session));
            if let Some(file) = file {
                wait_for_index(session, &file)?;
            }
            let listed = Listed {
                spots: &[],
                whole: false,
                defined: Vec::new(),
                left_out: &[],
                gone: true,
            };
            let start = lspctl::SourcePosition { line: 0, column: 0 };
            if self.was.kind == SymbolKind::Field {
                short = self.in_short(session)?;
            }
            let mut found = Unresolved::of(session, &used, ("", start), &listed)?;
            let others = std::mem::take(&mut found.others_there);
            short.extend(self.misled(session, others));
            found
        } else {
            let (served, others) = projects::files_holding(session, self.was.name())?;
            let mut found = untyped::Untyped::default();
            // One question is for one server.
            for (scripts, components) in served
                .iter()
                .map(|files| (&files[..], &[][..]))
                .chain([(&[][..], &others[..])])
            {
                if let Some(first) = scripts.first() {
                    wait_for_index(session, first)?;
                }
                let files = untyped::Files {
                    scripts,
                    components,
                    gone: true,
                };
                let more = untyped::of(session, self.was.name(), &files, &[])?;
                found.lines.extend(more.lines);
                found.unasked += more.unasked;
                keys += more.keys;
            }
            Unresolved::untyped(found)
        };
        unresolved.warn_of_unasked(session);
        let component = has_extension(&self.from, &COMPONENTS);
        let keys = if self.was.kind == SymbolKind::Field || component {
            keys
        } else {
            0
        };
        if keys > 0 {
            let message = format!(
                "{keys} objects or elements have a `{}` too, and the server does not tell whose it is; the type checker refuses those of what had it",
                self.was.name()
            );
            session.warn("uses_not_searched", message);
        }
        let mut lines = std::mem::take(&mut unresolved.lines);
        let known: BTreeSet<_> = lines.iter().map(Line::at).collect();
        short.retain(|line| !known.contains(&line.at()));
        lines.append(&mut short);
        let unloaded = unloaded(session, &lines);
        let doubt = |line: Line| {
            let doubt = unloaded.contains(&line.file).then_some(Doubt::Unloaded);
            (line, doubt)
        };
        let mut lines: Vec<_> = lines.into_iter().map(doubt).collect();
        lines.sort_by_key(|(_, doubt)| *doubt);
        Ok(Left {
            uses: None,
            lines,
            lacking: unresolved.is_cut() || keys > 0,
        })
    }

    /// The lines that can mean only what is gone, though the server takes the name for something else: a method for the
    /// field that is called so, or the other way round, and a constant in a pattern for a new variable.
    fn misled(&self, session: &Session, others: Vec<(Candidate, Spot)>) -> Vec<Line> {
        let name = self.was.name();
        let function = format!("fn {name}");
        let mut texts: BTreeMap<String, String> = BTreeMap::new();
        let mut is_function = |spot: &Spot| {
            let text = texts.entry(spot.file.clone()).or_insert_with(|| {
                let text = std::fs::read(session.root().join(&spot.file)).unwrap_or_default();
                String::from_utf8_lossy(&text).into_owned()
            });
            let line = usize::try_from(spot.name.start.line).unwrap_or(usize::MAX);
            text.lines()
                .nth(line)
                .is_some_and(|line| line.contains(&function))
        };
        let constant = matches!(
            self.was.kind,
            SymbolKind::Constant | SymbolKind::EnumMember | SymbolKind::Struct
        ) && name.starts_with(char::is_uppercase);
        let misled = |(place, spot): &(Candidate, Spot)| match self.was.kind {
            SymbolKind::Method | SymbolKind::Function if place.member && place.called => {
                !is_function(spot)
            }
            SymbolKind::Field if place.member && !place.called => is_function(spot),
            _ if constant => {
                let itself = (&place.file, place.line) == (&spot.file, spot.name.start.line);
                itself && !place.defines && !place.member
            }
            _ => false,
        };
        let others = others.into_iter().filter(misled);
        others.map(|(place, _)| Line::of(&place)).collect()
    }

    /// Where a field that is gone is named like a variable, `T { field }`: the server takes it for the variable.
    fn in_short(&self, session: &mut Session) -> Result<Vec<Line>, Failure> {
        let mut around = self.was.path.iter().rev().skip(1).map(String::as_str);
        let holder = around.next().unwrap_or_default();
        let of = around
            .next()
            .filter(|of| of.starts_with(char::is_uppercase));
        let found = rust_text::in_short(session, (of, holder), self.was.name());
        let found = found.map_err(|reason| {
            let message = format!("the sources were not searched: {reason}");
            Failure::new("timeout", Exit::Unavailable, message)
        })?;
        Ok(found.iter().map(Line::of).collect())
    }

    fn not_changed_with_it(
        &self,
        session: &mut Session,
        (file, now): (&str, &Definition),
        touched: &BTreeMap<&str, &[Range<usize>]>,
        hidden: bool,
    ) -> Result<Left, Failure> {
        let source = session.file(file)?;
        let text = source.snapshot.text().to_owned();
        let named = |symbol: &&Symbol| symbol.selection.start == now.name.start;
        let symbol = source.symbols.iter().find(named).cloned();
        let occurrence = match symbol {
            Some(symbol) => Occurrence::of(&Target {
                file: source,
                symbol,
                locator: None,
                left_out: Vec::new(),
            })?,
            // The server lists it under another place, or not at all.
            None => {
                let at = source.snapshot.scalar_position(now.name.start);
                let (line, column) = at.unwrap_or_default();
                Occurrence::at(source, lspctl::SourcePosition { line, column })?
            }
        };
        let everywhere = occurrence.ask_everywhere(session, true, |backend, file, at| {
            backend.references(file, at, false, PAGE)
        })?;
        refuse_gap(&everywhere.answer)?;
        let unresolved = occurrence.unresolved(session, &everywhere)?;
        unresolved.warn_of_unasked(session);
        let is_touched = |file: &str, lines| is_touched(touched.get(file).copied(), &lines);

        let mut left = Left {
            lacking: everywhere.unsearched.is_some()
                || !everywhere.whole_page()
                || !everywhere.others.is_empty()
                || unresolved.is_cut(),
            ..Left::default()
        };
        // What is only seen less far has not changed for those who see it.
        let seen = now.answers(&self.was).then(|| {
            let known = definitions::of(file, &text);
            let library = file
                .find("src/")
                .map(|at| session.root().join(&file[..at]).join("src/lib.rs"));
            let library = library.is_some_and(|library| library.is_file());
            Seen::of(file, now, &known, library)
        });
        let evidence = &everywhere.answer.result.evidence;
        let mut uses = 0;
        let mut codes: BTreeMap<&str, Option<Code>> = BTreeMap::new();
        for spot in everywhere.spots.iter().filter(|spot| !spot.external) {
            let code = codes
                .entry(&spot.file)
                .or_insert_with(|| Code::of(session, &spot.file, evidence));
            let line = usize::try_from(spot.name.start.line).unwrap_or_default();
            let at = code.as_ref().and_then(|code| {
                let name = code
                    .snapshot
                    .byte_range(spot.name, evidence.position_encoding)?;
                Some((code, name))
            });
            let Some((code, name)) = at else {
                uses += 1;
                let line = Line {
                    file: spot.file.clone(),
                    number: spot.name.start.line + 1,
                    text: String::new(),
                };
                left.lines.push((line, None));
                continue;
            };
            if !hidden && is_import(&spot.file, &code.code, &name) {
                continue;
            }
            uses += 1;
            if seen.as_ref().is_some_and(|seen| seen.from(&spot.file)) {
                continue;
            }
            let text = code.snapshot.text();
            let after = definitions::code_behind(&spot.file, part_of(&text[name.end..]));
            let element = is_element(&spot.file, &text[..name.start]);
            let end = if element {
                lines_of_element(&after)
            } else {
                lines_of_call(&after)
            };
            let lines = line..line + end;
            if !is_touched(&spot.file, lines) {
                let (text, _) = line_text(&code.snapshot, name.start);
                let line = Line {
                    file: spot.file.clone(),
                    number: spot.name.start.line + 1,
                    text,
                };
                left.lines.push((line, None));
            }
        }
        left.lines.dedup_by(|(next, _), (line, _)| {
            (&next.file, next.number) == (&line.file, line.number)
        });
        let unloaded = unloaded(session, &unresolved.lines);
        let mut unknown = Vec::new();
        for line in unresolved.lines {
            let at = usize::try_from(line.number)
                .unwrap_or_default()
                .saturating_sub(1);
            if !is_touched(&line.file, at..at + 1) {
                let known = !unloaded.contains(&line.file);
                let doubt = if known {
                    Doubt::Unknown
                } else {
                    Doubt::Unloaded
                };
                unknown.push((line, Some(doubt)));
            }
        }
        unknown.sort_by_key(|(_, doubt)| *doubt);
        left.lines.append(&mut unknown);
        left.uses = Some(uses);
        Ok(left)
    }
}

/// A file that uses stand in, with its text without comments and strings, and for a component without its markup.
struct Code {
    snapshot: Rc<Snapshot>,
    code: String,
}

impl Code {
    fn of(session: &mut Session, file: &str, evidence: &lspctl::Evidence) -> Option<Self> {
        let snapshot = session.text(file, evidence).snapshot?;
        let code = definitions::code_of(file, snapshot.text())?;
        Some(Self { snapshot, code })
    }
}

/// From where a definition is still seen that is not seen as far as before.
struct Seen {
    file: String,
    /// In Rust the directory with what stands below its module.
    below: Option<String>,
    /// There is a library beside the program, which is a crate of its own.
    library: bool,
}

impl Seen {
    fn of(file: &str, now: &Definition, known: &[Definition], library: bool) -> Self {
        let is_module = |one: &Definition| {
            one.kind == SymbolKind::Module
                && now.path.len() > one.path.len()
                && now.path.starts_with(&one.path)
        };
        // Not by the rest of the file, when it stands in a module of its own there.
        let nested = known.iter().any(is_module);
        let (directory, name) = file.rsplit_once('/').unwrap_or(("", file));
        let below = match (now.reach(), name) {
            _ if nested || !is_rust(file) => None,
            // The whole crate, whose other targets stand in `tests` and the like.
            (2, _) if directory == "src" || directory.starts_with("src/") => Some("src".to_owned()),
            (2, _) => directory
                .find("/src/")
                .or(directory.ends_with("/src").then_some(directory.len() - 4))
                .map(|at| directory[..at + 4].to_owned()),
            (_, "lib.rs" | "main.rs" | "mod.rs") => Some(directory.to_owned()),
            _ => file.strip_suffix(".rs").map(str::to_owned),
        };
        Self {
            file: if nested {
                String::new()
            } else {
                file.to_owned()
            },
            below,
            library,
        }
    }

    fn from(&self, file: &str) -> bool {
        let program = self.library && file.ends_with("src/main.rs") || file.contains("src/bin/");
        let below = self
            .below
            .as_ref()
            .and_then(|below| file.strip_prefix(&**below));
        file == self.file || !program && below.is_some_and(|rest| rest.starts_with('/'))
    }
}

/// How far a call is followed, in bytes.
const LONGEST_CALL: usize = 20_000;

fn part_of(text: &str) -> &str {
    let mut end = text.len().min(LONGEST_CALL);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Whether a name behind this is that of an element in markup.
fn is_element(file: &str, before: &str) -> bool {
    let markup = has_extension(file, &["tsx", "jsx", "js"]) || has_extension(file, &COMPONENTS);
    let outside = before.strip_suffix('<');
    markup && outside.is_some_and(|outside| !outside.ends_with(is_word))
}

/// On how many lines the name of an element stands with its attributes.
fn lines_of_element(after: &str) -> usize {
    let mut at = generics(after);
    while let Some(first) = after[at..].chars().next() {
        at += match first {
            '>' => break,
            '{' | '(' | '[' => group_end(&after[at..]),
            _ => first.len_utf8(),
        };
    }
    1 + after[..at].matches('\n').count()
}

/// On how many lines the name stands with its arguments and with what goes on behind them.
fn lines_of_call(after: &str) -> usize {
    let bare = after.strip_prefix("::").unwrap_or(after);
    let bare = &bare[generics(bare)..];
    let end = if bare.starts_with('(') {
        after.len() - bare.len() + group_end(bare)
    } else {
        0
    };
    let next = after[end..].trim_start();
    // `.unwrap()` in a line of its own.
    let goes_on = next.starts_with(['.', '?']) && !next.starts_with("..");
    let end = if goes_on {
        after.len() - next.len()
    } else {
        end
    };
    1 + after[..end].matches('\n').count()
}

/// How long the `<…>` is that the code begins with.
fn generics(code: &str) -> usize {
    let mut depth = 0_usize;
    let mut last = ' ';
    for (at, character) in code.char_indices() {
        match character {
            '<' => depth += 1,
            '>' if !['-', '='].contains(&last) => depth = depth.saturating_sub(1),
            ';' => return 0,
            _ => {}
        }
        if depth == 0 {
            return if at > 0 { at + 1 } else { 0 };
        }
        last = character;
    }
    0
}

/// Whether the name is imported there: that needs no change when only the definition did.
fn is_import(file: &str, code: &str, name: &Range<usize>) -> bool {
    let of_list = |other: char| is_word(other) || " \r\n\t:{},#*$".contains(other);
    let before = &code[..name.start];
    let list = &before[before.trim_end_matches(of_list).len()..];
    let mut words = list.split(|other| !is_word(other)).rev();
    if is_rust(file) {
        return words.any(|word| word == "use");
    }
    let exported = list
        .rsplit_once("export")
        .map(|(_, names)| names.trim_start());
    let exported = exported.map(|names| names.strip_prefix("type ").unwrap_or(names));
    // `const { a } = require("b")`.
    let line = code[name.end..].lines().next().unwrap_or_default();
    let required = line.contains("= require(") || line.contains("= await import(");
    words.any(|word| word == "import")
        || exported.is_some_and(|names| names.trim_start().starts_with('{'))
        || required
}

/// The Rust files of the lines in which the server does not even know what a definition defines.
fn unloaded(session: &mut Session, lines: &[Line]) -> BTreeSet<String> {
    let files: BTreeSet<&String> = lines.iter().map(|line| &line.file).collect();
    let mut asked = Vec::new();
    for file in files.into_iter().filter(|file| is_rust(file)) {
        let text = std::fs::read(session.root().join(file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let known = definitions::of(file, &text);
        if let Some(first) = known.first() {
            let before = &text[..first.name.start];
            let line = before.matches('\n').count();
            let column = before
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .count();
            let at = lspctl::SourcePosition {
                line: u32::try_from(line).unwrap_or(u32::MAX),
                column: u32::try_from(column).unwrap_or(u32::MAX),
            };
            asked.push((file.as_str(), at));
        }
    }
    let answers = session.definitions(&asked);
    let nothing = |answer: &Value| answer.as_array().map_or(answer.is_null(), Vec::is_empty);
    let unknown = asked.iter().zip(answers).filter_map(|((file, _), answer)| {
        let answer = answer?;
        nothing(&answer).then(|| (*file).to_owned())
    });
    unknown.collect()
}

/// `Session::definitions` does not wait for it, and before it the server knows nothing.
fn wait_for_index(session: &mut Session, file: &str) -> Result<(), Failure> {
    let answer = session.query(|backend| backend.document_symbols(Path::new(file)))?;
    refuse_gap(&answer)
}

/// A server without its project knows no use, and each would look forgotten.
fn refuse_gap(answer: &backend::Answer) -> Result<(), Failure> {
    match &answer.gap {
        Some(gap) => Err(gap.refusal()),
        None => Ok(()),
    }
}

/// What the command says, as it is found out.
#[derive(Default)]
struct Answer {
    definitions: Vec<Value>,
    items: Vec<Value>,
    /// Of all lines, also of those that are not shown.
    left: usize,
    /// The paths of the definitions that were not looked into.
    skipped: Vec<String>,
    /// Why, for the first of them that no server answers for.
    failure: Option<Failure>,
    warnings: Vec<Warning>,
    lacking: bool,
}

impl Answer {
    fn add(&mut self, change: &Change, found: Left) {
        let how = match change.how {
            How::Removed => "removed",
            How::Moved => "moved",
            How::Changed => "changed",
        };
        let index = self.definitions.len();
        let mut definition = json!({
            "path": change.was.path.join("/"),
            "change": how,
            "file": change.from,
            "was": shown(&change.was.head),
            "left": found.lines.len(),
        });
        if let Some((file, now)) = &change.now {
            definition["file"] = json!(file);
            definition["now"] = json!(shown(&now.head));
        }
        if change.how == How::Moved {
            definition["from"] = json!(change.from);
        }
        if let Some(uses) = found.uses {
            definition["uses"] = json!(uses);
        }
        if found.lacking {
            definition["partial"] = json!(true);
        }
        self.definitions.push(definition);
        self.lacking |= found.lacking;
        self.left += found.lines.len();
        for (line, doubt) in found.lines {
            if self.items.len() == MAX_LINES {
                break;
            }
            let mut item = json!({
                "definition": index,
                "file": line.file,
                "line": line.number,
                "text": line.text,
            });
            if let Some(doubt) = doubt {
                let unloaded = doubt == Doubt::Unloaded;
                item["doubt"] = json!(if unloaded { "unloaded" } else { "unknown" });
            }
            self.items.push(item);
        }
    }

    fn fail(&mut self, change: &Change, failure: Failure) {
        let message = format!("{}: {}", change.from, failure.message);
        self.skipped.push(change.was.path.join("/"));
        self.warnings.push(Warning {
            code: "server_not_searched",
            message,
        });
        self.failure.get_or_insert(failure);
    }

    fn told(self, session: &mut Session, diff: &Diff, inside: usize) -> (Value, Meta) {
        // Each search has its own, and one of the same kind would take the place of the one before.
        let mut told: Vec<Warning> = Vec::new();
        for warning in self.warnings {
            let same = told.iter_mut().find(|known| known.code == warning.code);
            match same {
                Some(known) if known.message.lines().any(|line| line == warning.message) => {}
                Some(known) => known.message = format!("{}\n{}", known.message, warning.message),
                None => told.push(warning),
            }
        }
        for warning in told {
            session.warn(warning.code, warning.message);
        }
        let mut result = json!({
            "base": diff.base,
            "files": diff.files.len(),
            "otherFiles": diff.others,
            "outside": diff.outside,
            "definitions": self.definitions,
            "changedInside": inside,
            "left": self.left,
            "items": self.items,
        });
        if !self.skipped.is_empty() {
            let first = &self.skipped[..self.skipped.len().min(MAX_NAMED)];
            result["skipped"] = json!({"total": self.skipped.len(), "definitions": first});
        }
        if diff.left_out > 0 {
            result["filesLeftOut"] = json!(diff.left_out);
        }
        let mut meta = session.meta(Completeness::Unknown);
        if self.lacking {
            meta.completeness = Completeness::Partial;
        }
        let cut = !self.skipped.is_empty() || diff.left_out > 0;
        if cut || self.items.len() < self.left {
            meta.truncate("limit");
        }
        (result, meta)
    }
}

/// A large alias may be a page long.
fn shown(head: &str) -> String {
    without_middle(head, MAX_LINE_CHARACTERS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_lines_are_read_from_a_diff_without_context() {
        let diff = "diff --git a/a b.rs b/a b.rs\n--- a/a b.rs\t\n+++ b/a b.rs\t\n@@ -1 +1,2 @@ fn a() {\n-x\n+++ b/c.rs\n+@@ -9 +9 @@\n@@ -7,2 +7,0 @@\n-x\n-y\n\\ No newline at end of file\ndiff --git a/d.rs b/d.rs\n--- /dev/null\n+++ b/d.rs\n@@ -0,0 +1 @@\n+z\n";
        let touched = touched_lines(diff);
        let told: Vec<_> = touched
            .iter()
            .map(|(file, lines)| (&**file, &**lines))
            .collect();
        let new = 0..1;
        assert_eq!(told, [("a b.rs", &[0..2, 7..7][..]), ("d.rs", &[new])]);
    }

    #[test]
    fn a_call_goes_to_its_last_bracket_and_what_hangs_on_it() {
        for (after, lines) in [
            (";\n(\n)", 1),
            ("(a, b);\n", 1),
            ("(\n  a,\n  b,\n)\n", 4),
            ("::<A>(\n  a)", 2),
            ("(a)\n  .unwrap()", 2),
            (" {\n  a\n}", 1),
            (")\n", 1),
            // The bracket of what comes next is none of its own.
            ("<u8>,\n}\nfn a(\n) {}", 1),
            (" < b;\nfn a(\n) {}", 1),
            ("<A, fn() -> B>(\n  a)", 2),
        ] {
            assert_eq!(lines_of_call(after), lines, "{after}");
        }
    }

    #[test]
    fn an_element_goes_to_the_end_of_its_attributes() {
        for (after, lines) in [
            ("/>\n<b\n/>", 1),
            ("\n  a={() => 1}\n  b\n>\n</A>", 4),
            ("<T>\n  a\n/>", 3),
            (">\n(a)", 1),
        ] {
            assert_eq!(lines_of_element(after), lines, "{after}");
        }
        assert!(is_element("a.tsx", "return <"));
        for (file, before) in [
            ("a.tsx", "useState<"),
            ("a.ts", "return <"),
            ("a.tsx", "</"),
        ] {
            assert!(!is_element(file, before), "{before}");
        }
    }

    #[test]
    fn what_is_seen_less_far_is_still_seen_nearby() {
        let seen = |file: &str, now: &str, library: bool, from: &str| {
            let known = definitions::of(file, now);
            let last = known.last().unwrap();
            Seen::of(file, last, &known, library).from(from)
        };
        for (file, now, from, sees) in [
            ("src/a.rs", "fn b() {}", "src/a.rs", true),
            ("src/a.rs", "fn b() {}", "src/a/c.rs", true),
            ("src/a/mod.rs", "fn b() {}", "src/a/c.rs", true),
            ("src/a.rs", "fn b() {}", "src/ab.rs", false),
            ("src/lib.rs", "fn b() {}", "src/c.rs", true),
            ("src/lib.rs", "fn b() {}", "tests/c.rs", false),
            ("src/a.rs", "mod c { fn b() {} }", "src/a.rs", false),
            ("d/src/a.rs", "pub(crate) fn b() {}", "d/src/c.rs", true),
            ("d/src/a.rs", "pub(crate) fn b() {}", "e/src/c.rs", false),
            ("src/a.rs", "pub(crate) fn b() {}", "tests/c.rs", false),
            ("src/a.rs", "pub(crate) fn b() {}", "src/main.rs", false),
            ("a.ts", "function b() {}", "a.ts", true),
            ("a.ts", "function b() {}", "a/c.ts", false),
        ] {
            assert_eq!(seen(file, now, true, from), sees, "{file} {now} {from}");
        }
        assert!(seen(
            "src/a.rs",
            "pub(crate) fn b() {}",
            false,
            "src/main.rs"
        ));
    }

    #[test]
    fn an_import_is_no_use() {
        for (file, before) in [
            ("a.rs", "fn b() {}\npub use crate::a::{\n    c, "),
            ("a.ts", "f()\nimport { a, "),
            ("a.ts", "import type { "),
            ("a.svelte", "<script>\nimport "),
            ("a.ts", "export { "),
            ("a.ts", "export type { a, "),
            ("a.ts", "import { important, "),
            ("a.rs", "use crate::users::"),
            ("a.rs", "pub(crate) use a::{self, b::"),
        ] {
            let at = before.len()..before.len();
            assert!(is_import(file, before, &at), "{before}");
        }
        for (file, before) in [
            ("a.rs", "use a::b;\nfn c() { "),
            ("a.rs", "use a::b;\n"),
            ("a.ts", "import { a } from 'b'\n"),
            ("a.ts", "import 'b'\n"),
            ("a.ts", "export default "),
            ("a.ts", "export class A extends "),
            ("a.ts", "let imports: "),
            ("a.rs", "fn a(users: "),
        ] {
            let at = before.len()..before.len();
            assert!(!is_import(file, before, &at), "{before}");
        }
    }

    /// Each file with its old and its new text; an empty new one is gone.
    fn told(files: &[(&str, &str, &str)]) -> (Vec<String>, usize) {
        let file = |(file, was, now): &(&str, &str, &str)| ChangedFile {
            file: (*file).to_owned(),
            was: (*was).to_owned(),
            now: (*now).to_owned(),
            touched: Vec::new(),
        };
        let compared = compare(&files.iter().map(file).collect::<Vec<_>>());
        let told = compared.changes.iter().map(|change| {
            let how = match change.how {
                How::Removed => "-",
                How::Moved => ">",
                How::Changed => "~",
            };
            let now = change.now.as_ref();
            let to = now.map_or("", |(file, _)| file);
            format!("{how}{}:{}:{to}", change.from, change.was.path.join("/"))
        });
        (told.collect(), compared.inside)
    }

    #[test]
    fn only_what_its_uses_see_is_a_change() {
        for (was, now) in [
            ("fn a() { 1 }", "// b\nfn a() { 1 }"),
            ("fn a(b: u8) {}", "pub fn a(c: u8) {}"),
            ("struct A { b: u8 }", "struct A { b: u8, c: u8 }"),
            ("enum A { B }", "enum A { B, C }"),
            ("impl A { fn b() {} }", "impl A where B: C { fn b() {} }"),
            ("impl B for A { fn b() {} }", ""),
            (
                "impl B for A { fn b(c: u8) {} }",
                "impl B for A { fn b() {} }",
            ),
        ] {
            assert_eq!(told(&[("a.rs", was, now)]).0, [""; 0], "{now}");
        }
        assert_eq!(
            told(&[("a.rs", "fn a() { 1 }", "fn a() { 2 }")]),
            (vec![], 1)
        );
        for (was, now, change) in [
            ("fn a(b: u8) {}", "fn a(b: u16) {}", "~a.rs:a:a.rs"),
            ("pub fn a() {}", "fn a() {}", "~a.rs:a:a.rs"),
            ("fn a() {}", "fn b() {}", "-a.rs:a:"),
            (
                "struct A { b: u8 }",
                "struct A { b: u16 }",
                "~a.rs:A/b:a.rs",
            ),
            ("enum A { B { c: u8 } }", "enum A { B }", "-a.rs:A/B/c:"),
            (
                "#[cfg(a)] fn b() {} #[cfg(c)] fn b() {}",
                "#[cfg(a)] fn b() {} #[cfg(c)] fn b(d: u8) {}",
                "~a.rs:b:a.rs",
            ),
            (
                "fn b() {} fn b(c: u8) {}",
                "fn b() {} fn b(c: u16) {}",
                "~a.rs:b:a.rs",
            ),
        ] {
            assert_eq!(told(&[("a.rs", was, now)]).0, [change], "{now}");
        }
    }

    #[test]
    fn lines_are_touched_when_they_are_new_or_some_between_them_are_gone() {
        for (new, touched) in [
            (4..5, true),
            (2..4, false),
            (6..7, false),
            // Gone right before the first, between the two, and right behind the last.
            (4..4, false),
            (5..5, true),
            (6..6, false),
        ] {
            assert_eq!(
                is_touched(Some(std::slice::from_ref(&new)), &(4..6)),
                touched,
                "{new:?}"
            );
        }
        assert!(!is_touched(None, &(4..6)));
    }

    /// What is only called so must not stand for what is gone.
    #[test]
    fn a_namesake_elsewhere_hides_nothing() {
        for (was, now, change) in [
            (
                "impl A { fn b() {} }",
                "impl C { fn b() {} }",
                "-a.rs:impl A/b:",
            ),
            (
                "struct A { b: u8 } struct C {}",
                "struct A {} struct C { b: u8 }",
                "-a.rs:A/b:",
            ),
            (
                "enum A { B } enum C {}",
                "enum A {} enum C { B }",
                "-a.rs:A/B:",
            ),
            ("fn a() {} mod b {}", "mod b { fn a() {} }", "-a.rs:a:"),
        ] {
            assert_eq!(told(&[("a.rs", was, now)]).0, [change], "{now}");
        }
        // Two are called so, and either may be meant.
        let two = [
            ("a.rs", "fn a() {}", ""),
            ("b.rs", "", "fn a() {}"),
            ("c.rs", "", "fn a() {}"),
        ];
        assert_eq!(told(&two).0, ["-a.rs:a:"]);
        // The members come behind what matters more.
        let all = [
            ("a.rs", "struct A { b: u8 }", ""),
            ("b.rs", "fn c() {}", ""),
        ];
        assert_eq!(told(&all).0, ["-a.rs:A:", "-b.rs:c:", "-a.rs:A/b:"]);
    }

    #[test]
    fn what_goes_to_another_file_is_moved() {
        let moved = |was: &str, now: &str| told(&[("a.ts", was, ""), ("b.ts", "", now)]).0;
        assert_eq!(
            moved("function a() {}", "export function a() {}"),
            [">a.ts:a:b.ts"]
        );
        // Its methods are found through the class.
        assert_eq!(
            moved("class A { b() {} }", "class A { b() {} }"),
            [">a.ts:A:b.ts"]
        );
        assert_eq!(
            moved("class A { b() {} }", "class A { b(c: 1) {} }"),
            [">a.ts:A:b.ts", ">a.ts:A/b:b.ts"]
        );
        assert_eq!(
            moved("class A { b() {} }", "class C { b() {} }"),
            ["-a.ts:A:", "-a.ts:A/b:"]
        );
    }
}
