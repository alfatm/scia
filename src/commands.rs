//! The commands: each opens one session (`find` one for each workspace it is given, `refs` one for each symbol), resolves or searches once, and gives
//! one answer.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::backend::{Session, Shared, SourceFile};
use crate::calls::Calls;
use crate::changes::changes;
use crate::cli::{Cli, Command, McpCommand, PlaceArgs, SkillCommand, SymbolArgs, names_in};
use crate::inspect::inspect;
use crate::navigation::{self, Occurrence, Refs, Scope};
use crate::output::{Completeness, Exit, Failure, Format, Meta, Report, SCHEMA_VERSION, Success};
use crate::pages::{Known, Offset, Page, is_in};
use crate::projects::{is_rust, no_server};
use crate::resolve::{
    MAX_FILES, Search, Target, bare, parse_selector, range_unknown, readings, resolve_to_read,
    search_workspace, tell_first,
};
use crate::symbols::{
    MatchRank, Precision, Selector, SourceLocator, Symbol, SymbolKind, WorkspaceCandidate,
    last_part, rank,
};
use crate::text::{LspRange, PositionEncoding, Snapshot};
use crate::unresolved::Shown;
use crate::{actions, doctor, edit, gain, mcp, remove, rust_text, schema, setup, several, skill};

/// The `result` and the `meta`.
pub type Answer = Result<(Value, Meta), Failure>;

pub fn run(cli: &Cli) -> Report {
    let options = &cli.options;
    let command = cli.command.name();
    let mut workspace = None;
    let mut max_bytes = cli.max_bytes();
    let answer = match &cli.command {
        Command::Version => Ok(version()),
        Command::Schema { command } => schema::describe(command),
        Command::Gain { days, line } => gain::told(*days, *line),
        Command::Doctor { start } => doctor::examine(options, *start, &mut workspace),
        Command::Setup { repl, remove } => {
            // As below.
            max_bytes = usize::MAX;
            if *remove {
                remove::run(options)
            } else {
                setup::run(options, *repl)
            }
        }
        Command::Skill {
            command:
                SkillCommand::Install {
                    target,
                    user,
                    force,
                },
        } => {
            // A refusal for its size would hide that the files were written.
            max_bytes = usize::MAX;
            skill::install(options, *target, *user, *force, &mut workspace)
        }
        Command::Mcp {
            command: McpCommand::Install { target, user, repl },
        } => {
            // As above.
            max_bytes = usize::MAX;
            mcp::install(options, *target, *user, *repl, &mut workspace)
        }
        Command::Find {
            pattern,
            limit,
            all,
            ..
        } if options.workspace.len() > 1 => {
            let page = Page::asked(None, *limit, *all);
            parse_selector(pattern).and_then(|_| several::find(cli, page.limit))
        }
        Command::Refs {
            target: PlaceArgs { symbol: target, .. },
            ..
        }
        | Command::Inspect { target, .. } => match target.symbol.as_deref().and_then(names_in) {
            Some(names) => several::symbols(cli, &names, &mut workspace),
            None => in_one_workspace(cli, &mut workspace, Arc::default()),
        },
        _ => in_one_workspace(cli, &mut workspace, Arc::default()),
    };
    match answer {
        Ok((result, meta)) => Report::success(
            Success {
                command,
                workspace,
                result,
                meta,
            },
            options.format,
            max_bytes,
        ),
        Err(failure) => Report::failure(
            Some(command),
            workspace.as_deref(),
            &failure,
            options.format,
            max_bytes,
        ),
    }
}

/// `workspace` becomes the root as soon as it is known, for a failure too.
pub fn in_one_workspace(cli: &Cli, workspace: &mut Option<String>, shared: Arc<Shared>) -> Answer {
    let mut session = Session::sharing(&cli.options, cli.time_limit(), shared)?;
    *workspace = Some(session.workspace().to_owned());
    let answer = answer(&mut session, &cli.command, cli.options.format);
    answer.map_err(|failure| {
        let blocked = failure.code == "backend_blocked";
        let configured = !blocked || session.routes().map_or(true, |routes| routes.has_servers());
        if configured { failure } else { no_server() }
    })
}

fn answer(session: &mut Session, command: &Command, format: Format) -> Answer {
    if asks_about_all_files(command) {
        // Before the first call, which may start the server.
        session.look_for_idle()?;
    }
    match command {
        Command::Version
        | Command::Schema { .. }
        | Command::Doctor { .. }
        | Command::Setup { .. }
        | Command::Gain { .. }
        | Command::Skill { .. }
        | Command::Mcp { .. } => {
            let message = format!("{} opens no session", command.name());
            Err(Failure::new("internal_error", Exit::Internal, message))
        }
        Command::Find {
            pattern,
            file,
            scope,
            kind,
            limit,
            offset,
            all,
        } => {
            let selector = parse_selector(pattern)?;
            let scope = place(session, scope.as_deref())?;
            let find = Find {
                pattern,
                selector,
                scope,
                kind: *kind,
                page: Page::asked(*offset, *limit, *all),
            };
            find.run(session, file.as_deref())
        }
        Command::Outline {
            file,
            depth,
            tests,
            page,
        } => outline(session, file, *depth, *tests, page.page()),
        Command::Read { target, offset, .. } => read(session, target, offset.unwrap_or_default()),
        Command::Refs {
            target,
            page,
            within,
            group_by,
            include_source,
            count,
            include_declaration,
            among,
        } => {
            let within = place(session, within.as_deref())?;
            let options = Refs {
                page: page.page(),
                within,
                count: *count,
                group: group_by.is_some(),
                // Who reads the places reads their lines next, one step later.
                source: *include_source || format == Format::Compact,
                declaration: *include_declaration,
                unresolved: Shown::of(*among, *count),
            };
            let occurrence = Occurrence::named(session, target)?;
            Ok(navigation::refs(session, &occurrence, &options)?.answer(session))
        }
        Command::Changes { base } => changes(session, base),
        Command::Calls {
            target,
            outgoing,
            depth,
            page,
        } => {
            let options = Calls {
                outgoing: *outgoing,
                depth: *depth,
                page: page.page(),
            };
            let occurrence = Occurrence::named(session, target)?;
            Ok(options.of(session, &occurrence)?.answer(session))
        }
        Command::Definition { target } => {
            navigation::go_to(session, target, lspctl::Backend::definition)
        }
        Command::Declaration { target } => {
            navigation::go_to(session, target, lspctl::Backend::declaration)
        }
        Command::TypeDefinition { target } => {
            navigation::go_to(session, target, lspctl::Backend::type_definition)
        }
        Command::Implementations { target } => navigation::implementations(session, target),
        Command::Hover { target } => navigation::hover(session, target),
        Command::Diagnostics { target, all, limit } => {
            let scope = if *all {
                Scope::Workspace
            } else if let (None, None, Some(file)) = (&target.symbol, &target.locator, &target.file)
            {
                let file = session.argument(file)?;
                Scope::File(session.file(&file)?.file.clone())
            } else {
                Scope::Symbol(resolve_to_read(session, target)?)
            };
            let part = navigation::diagnostics(session, &scope, usize::from(*limit))?;
            Ok(part.answer(session))
        }
        Command::Inspect {
            target,
            source,
            refs,
            group_by,
            count,
            diagnostics,
            among,
        } => {
            let target = resolve_to_read(session, target)?;
            let refs = uses_wanted(*refs, *count).map(|limit| Refs {
                page: Page::first(usize::from(limit)),
                within: None,
                count: *count,
                group: group_by.is_some(),
                source: true,
                declaration: false,
                unresolved: Shown::of(*among, *count),
            });
            Ok(inspect(session, target, *source, refs, *diagnostics))
        }
        Command::Actions { place } => Ok(actions::list(session, place)?.answer(session)),
        Command::Act { .. }
        | Command::Replace(_)
        | Command::Insert { .. }
        | Command::Rename { .. }
        | Command::Delete { .. }
        | Command::Preview { .. }
        | Command::Apply { .. }
        | Command::Receipt { .. }
        | Command::Recovery { .. } => edit::run(session, command),
    }
}

/// Agents write `workspace` for the scope that is all of it.
pub fn is_everywhere(scope: &str) -> bool {
    ["all", "project", "repository", "workspace"].contains(&scope)
}

/// The file or directory to which the answer is limited.
fn place(session: &mut Session, asked: Option<&str>) -> Result<Option<String>, Failure> {
    let Some(asked) = asked else {
        return Ok(None);
    };
    let found = session.argument(asked);
    let missing = |failure: &Failure| failure.code == "file_not_found";
    if is_everywhere(asked) && found.as_ref().is_err_and(missing) {
        let message = format!("{asked:?} is no path here, so this is about the whole workspace");
        session.warn("whole_workspace", message);
        return Ok(None);
    }
    let found = found.map_err(|failure| {
        if !missing(&failure) {
            return failure;
        }
        let message = format!(
            "{}; {asked:?} should be a file or directory: leave it out for the whole workspace, and ask for what a type has as Type/method",
            failure.message
        );
        Failure { message, ..failure }
    });
    found.map(Some)
}

/// How many uses `inspect` lists, if it is to ask for them at all: a count needs none in the list.
fn uses_wanted(refs: Option<u16>, count: bool) -> Option<u16> {
    refs.filter(|limit| *limit > 0).or(count.then_some(0))
}

/// Whether the answer depends on files that the command does not name.
fn asks_about_all_files(command: &Command) -> bool {
    match command {
        Command::Inspect {
            refs,
            count,
            diagnostics,
            ..
        } => uses_wanted(*refs, *count).is_some() || *diagnostics,
        Command::Refs { .. }
        | Command::Changes { .. }
        | Command::Calls { .. }
        | Command::Definition { .. }
        | Command::Declaration { .. }
        | Command::TypeDefinition { .. }
        | Command::Implementations { .. }
        | Command::Hover { .. }
        | Command::Diagnostics { .. }
        | Command::Actions { .. }
        | Command::Act { .. }
        | Command::Rename { .. }
        | Command::Delete { .. } => true,
        _ => false,
    }
}

fn version() -> (Value, Meta) {
    let result = json!({
        "scia": env!("CARGO_PKG_VERSION"),
        "schemaVersion": SCHEMA_VERSION,
        "backend": lspctl::build_info(),
    });
    (result, Meta::without_server())
}

struct Find<'a> {
    pattern: &'a str,
    selector: Selector,
    /// Workspace-relative directory; empty is the whole workspace.
    scope: Option<String>,
    kind: Option<SymbolKind>,
    page: Page,
}

/// The order of the answer: the best match first, then by place.
type Place = (MatchRank, String, usize);

impl Find<'_> {
    fn run(&self, session: &mut Session, file: Option<&str>) -> Result<(Value, Meta), Failure> {
        if let Some(file) = file {
            let file = session.argument(file)?;
            let mut found = Vec::new();
            if self.in_scope(&file) {
                let source = session.file(&file)?;
                self.collect(session, &source, &mut found);
            }
            let mut meta = session.meta(Completeness::Complete);
            let (result, cut) = self.sorted(found)?;
            if cut {
                meta.truncate("limit");
            }
            return Ok((result, meta));
        }
        let name = self.selector.name();
        let mut search = search_workspace(session, name, None)?;
        if search.external > 0 {
            let message = format!("{} symbols outside the workspace", search.external);
            session.warn("external_symbols_omitted", message);
        }
        if let Some(message) = search.not_served(|file| self.in_scope(file)) {
            session.warn("other_languages", message);
        }
        let idle = std::mem::take(&mut search.idle);
        search.candidates.retain(|(file, _)| self.in_scope(file));
        let in_text = if search.full {
            self.in_text(session, &mut search)
        } else {
            Vec::new()
        };
        let (cut, gap, servers) = (search.cut.take(), search.gap.take(), search.servers);
        let (mut result, reasons) = if self.selector.is_path() {
            self.nested(session, &search, &in_text, name)?
        } else {
            self.named(session, search, in_text)?
        };
        let empty = result["items"].as_array().is_none_or(Vec::is_empty);
        if let Some(gap) = gap.filter(|_| empty) {
            return Err(gap.refusal());
        }
        if empty {
            tell_first(session, idle);
        }
        if cut.is_some() || reasons.contains(&"file_limit") {
            result["page"]["total"] = Value::Null;
        }
        let mut meta = session.meta(Completeness::Unknown);
        if servers > 1 {
            meta.server = None;
        }
        if let Some(cut) = cut {
            meta.truncate(cut.reason);
        }
        for reason in reasons {
            meta.truncate(reason);
        }
        Ok((result, meta))
    }

    fn in_scope(&self, file: &str) -> bool {
        let scope = self.scope.as_deref();
        scope.is_none_or(|scope| is_in(scope, file))
    }

    /// What the text of the files defines and the server's list does not hold. The server matches any name with these
    /// letters in this order, so its list may be full before the names that hold the part itself. The answer stays a cut
    /// one, because the text does not show all, such as what a macro writes.
    fn in_text(&self, session: &Session, search: &mut Search) -> Vec<(String, WorkspaceCandidate)> {
        let encoding = PositionEncoding::Utf8;
        let mut found = Vec::new();
        for in_file in rust_text::defined_with(session, bare(self.selector.name())) {
            // One outside of the workspace, behind a link, cannot be read.
            let Ok(file) = session.relative(&session.root().join(&in_file.file)) else {
                continue;
            };
            if !self.in_scope(&file) {
                continue;
            }
            let readings = readings(session, &self.selector, &file);
            let snapshot = Snapshot::from_text(in_file.text);
            for definition in in_file.definitions {
                let name = definition.name();
                // The server gives the name without the mark of a raw identifier, and its place with it.
                let marked = snapshot.text()[..definition.name.start].ends_with("r#");
                let start = definition.name.start - if marked { 2 } else { 0 };
                let place = start..definition.name.end;
                if self.selector.is_path() {
                    let mut readings = readings.iter();
                    if !readings.any(|one| one.with_name(name).matches_path(&definition.path)) {
                        continue;
                    }
                } else {
                    let listed = search.candidates.iter_mut().find(|(known, candidate)| {
                        let range = candidate.range;
                        let range =
                            range.and_then(|at| snapshot.byte_range(at, candidate.encoding));
                        *known == file && range.as_ref() == Some(&place)
                    });
                    if let Some((_, candidate)) = listed {
                        // The server calls it a function.
                        if definition.kind == SymbolKind::Method {
                            candidate.kind = SymbolKind::Method;
                        }
                        continue;
                    }
                }
                let end = |byte| snapshot.position(byte, encoding);
                let range = end(place.start).zip(end(place.end));
                let candidate = WorkspaceCandidate {
                    name: name.to_owned(),
                    container: definition.path.iter().rev().nth(1).cloned(),
                    kind: definition.kind,
                    // Its file is known.
                    uri: String::new(),
                    range: range.map(|(start, end)| LspRange { start, end }),
                    encoding,
                };
                found.push((file.clone(), candidate));
            }
        }
        found
    }

    /// A pattern with a path matches the symbols of the files its last name was found in.
    fn nested(
        &self,
        session: &mut Session,
        search: &Search,
        in_text: &[(String, WorkspaceCandidate)],
        name: &str,
    ) -> Result<(Value, Vec<&'static str>), Failure> {
        let files: BTreeSet<&str> = search
            .candidates
            .iter()
            .filter(|(_, candidate)| rank(&candidate.name, name).is_some())
            .map(|(file, _)| file.as_str())
            .collect();
        // These do hold a symbol of the path, so they come on top of those that may.
        let sure: BTreeSet<&str> = in_text.iter().map(|(file, _)| file.as_str()).collect();
        let some = files.iter().take(MAX_FILES);
        let read: BTreeSet<&str> = some.chain(sure.iter().take(MAX_FILES)).copied().collect();
        let mut found = Vec::new();
        session.read_ahead(read.iter().copied());
        for file in &read {
            let source = if files.contains(file) {
                Some(session.file(file)?)
            } else {
                session.file_if_readable(file)
            };
            if let Some(source) = source {
                self.collect(session, &source, &mut found);
            }
        }
        let mut reasons = Vec::new();
        if files.union(&sure).count() > read.len() {
            reasons.push("file_limit");
        }
        let (result, cut) = self.sorted(found)?;
        if cut {
            reasons.push("limit");
        }
        Ok((result, reasons))
    }

    /// A plain name matches the server's candidates; the best of them are then looked up in their files.
    fn named(
        &self,
        session: &mut Session,
        search: Search,
        in_text: Vec<(String, WorkspaceCandidate)>,
    ) -> Result<(Value, Vec<&'static str>), Failure> {
        let mut ranked: Vec<(MatchRank, String, WorkspaceCandidate)> = search
            .candidates
            .into_iter()
            .chain(in_text)
            .filter_map(|(file, candidate)| {
                Some((rank(&candidate.name, self.pattern)?, file, candidate))
            })
            .filter(|(_, _, candidate)| self.may_be_kind(candidate.kind))
            .collect();
        ranked.sort_by(|left, right| {
            let key = |(rank, file, candidate): &(MatchRank, String, WorkspaceCandidate)| {
                let range = candidate.range.map(|range| (range.start, range.end));
                let (name, container) = (candidate.name.clone(), candidate.container.clone());
                (
                    *rank,
                    file.clone(),
                    range,
                    name,
                    candidate.kind.name(),
                    container,
                )
            };
            key(left).cmp(&key(right))
        });
        ranked.dedup_by(|(_, file, candidate), (_, kept_file, kept)| {
            // Of two kinds, or of two containers with no range to compare, are two symbols and not one listed twice.
            (&*file, &candidate.name, candidate.kind, candidate.range)
                == (&*kept_file, &kept.name, kept.kind, kept.range)
                && (candidate.range.is_some() || candidate.container == kept.container)
        });

        let places: Vec<_> = ranked
            .iter()
            .map(|(_, file, candidate)| {
                let line = candidate.range.map(|range| range.start.line);
                (file, &candidate.name, line, self.kind)
            })
            .collect();
        self.page.check(&places)?;

        let mut items = Vec::new();
        let mut reasons = Vec::new();
        let mut files = BTreeSet::new();
        let mut unknown_kinds = false;
        let (skipped, mut passed, mut more) = (self.page.skipped(), 0, false);
        for (rank, file, candidate) in &ranked {
            let full = items.len() == self.page.limit;
            if full && self.kind.is_none() {
                more = true;
                break;
            }
            // With a kind to look for, only the file tells whether an earlier page had it.
            if self.kind.is_none() && passed < skipped {
                passed += 1;
                continue;
            }
            let source = if files.contains(file) || files.len() < MAX_FILES {
                files.insert(file);
                session.file_if_readable(file)
            } else {
                None
            };
            let symbol = source.as_deref().and_then(|source| {
                let symbol = refined(source, candidate)?;
                Some((source, symbol))
            });
            let kind = symbol.map_or(candidate.kind, |(_, symbol)| symbol.kind);
            unknown_kinds |= symbol.is_none() && self.kind.is_some_and(is_callable);
            if self.kind.is_some_and(|wanted| wanted != kind) {
                continue;
            }
            if full {
                more = true;
                break;
            }
            if passed < skipped {
                passed += 1;
                continue;
            }
            items.push(match symbol {
                Some((source, symbol)) => found_item(session.workspace(), source, symbol, *rank),
                None => candidate_item(file, candidate, *rank),
            });
        }
        if more {
            reasons.push("limit");
        }
        if unknown_kinds {
            reasons.push("file_limit");
        }
        let count = passed + items.len();
        // Refuses a page behind the last one.
        self.page.range(count, more)?;
        let total = (!more && !unknown_kinds).then_some(count);
        let page = Page::told(&(skipped..count), Known::of(&places), total, more);
        Ok((json!({"items": items, "page": page}), reasons))
    }

    /// Servers call a method a function in one answer and a method in the other, so these are told apart only later.
    fn may_be_kind(&self, kind: SymbolKind) -> bool {
        self.kind
            .is_none_or(|wanted| wanted == kind || (is_callable(wanted) && is_callable(kind)))
    }

    /// Adds the file's symbols that match the pattern and the kind.
    fn collect(&self, session: &Session, source: &SourceFile, found: &mut Vec<(Place, Value)>) {
        let readings = readings(session, &self.selector, &source.file);
        for symbol in &source.symbols {
            if self.kind.is_some_and(|kind| kind != symbol.kind) {
                continue;
            }
            if let Some(rank) = self.symbol_rank(symbol, &readings) {
                let place = (rank, source.file.clone(), symbol.range.start);
                found.push((place, found_item(session.workspace(), source, symbol, rank)));
            }
        }
    }

    /// Only the last segment of a path may match in part.
    fn symbol_rank(&self, symbol: &Symbol, readings: &[Selector]) -> Option<MatchRank> {
        let name = last_part(symbol.name());
        let mut readings = readings.iter();
        let by_path = rank(name, self.selector.name())
            .filter(|_| readings.any(|one| one.with_name(name).matches(symbol)));
        if self.pattern.contains('/') {
            return by_path;
        }
        // `api.users` may also be a part of a longer name, such as the title of a test.
        by_path.or_else(|| rank(symbol.name(), self.pattern))
    }

    /// The page of them, and whether it leaves some to the next.
    fn sorted(&self, mut found: Vec<(Place, Value)>) -> Result<(Value, bool), Failure> {
        found.sort_by(|(left, _), (right, _)| left.cmp(right));
        let count = found.len();
        let places: Vec<_> = found
            .iter()
            .map(|((_, file, _), item)| (file, item["path"].as_str()))
            .collect();
        self.page.check(&places)?;
        let range = self.page.range(count, false)?;
        let cut = range.end < count;
        let page = Page::told(&range, Known::of(&places), Some(count), cut);
        let items: Vec<Value> = found.drain(range).map(|(_, item)| item).collect();
        Ok((json!({"items": items, "page": page}), cut))
    }
}

fn is_callable(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Function | SymbolKind::Method | SymbolKind::Constructor
    )
}

/// The definition the server's candidate stands for: its place is that of the name, or for tsserver of the whole.
fn refined<'a>(source: &'a SourceFile, candidate: &WorkspaceCandidate) -> Option<&'a Symbol> {
    let range = candidate.range?;
    let place = source.snapshot.byte_range(range, candidate.encoding)?;
    let mut matches = source.symbols.iter().filter(|symbol| {
        symbol.selection == place || symbol.range == place && symbol.name() == candidate.name
    });
    let (first, second) = (matches.next(), matches.next());
    first.filter(|_| second.is_none())
}

fn found_item(workspace: &str, source: &SourceFile, symbol: &Symbol, rank: MatchRank) -> Value {
    let mut item = symbol_item(source, symbol);
    item["file"] = json!(source.file);
    item["match"] = json!(rank);
    item["precision"] = json!(symbol.precision);
    let locator = SourceLocator::new(workspace, &source.file, symbol, &source.snapshot);
    if let Some(locator) = locator {
        item["locator"] = json!(locator);
    }
    item
}

fn candidate_item(file: &str, candidate: &WorkspaceCandidate, rank: MatchRank) -> Value {
    let path = match &candidate.container {
        Some(container) => format!("{container}/{}", candidate.name),
        None => candidate.name.clone(),
    };
    let mut item = json!({
        "path": path,
        "kind": candidate.kind,
        "file": file,
        "match": rank,
        "precision": Precision::LocationOnly,
    });
    if let Some(range) = candidate.range {
        item["startLine"] = json!(u64::from(range.start.line) + 1);
    }
    item
}

/// `{path, kind, startLine, endLine?}`: a symbol known only by its location has no known end.
pub fn symbol_item(source: &SourceFile, symbol: &Symbol) -> Value {
    let mut item = json!({"path": symbol.qualified(), "kind": symbol.kind});
    if let Some((first, last)) = source.snapshot.display_lines(&symbol.range) {
        item["startLine"] = json!(first);
        if symbol.precision == Precision::Definition {
            item["endLine"] = json!(last);
        }
    }
    item
}

fn outline(
    session: &mut Session,
    file: &str,
    depth: Option<u16>,
    tests: bool,
    page: Page,
) -> Result<(Value, Meta), Failure> {
    let file = session.argument(file)?;
    let source = session.file(&file)?;
    let shown = |symbol: &&Symbol| depth.is_none_or(|depth| symbol.depth() < usize::from(depth));
    let mut symbols: Vec<&Symbol> = source.symbols.iter().filter(shown).collect();
    let mut folded = Vec::new();
    if !tests && is_rust(&file) {
        folded = test_modules(&symbols);
        symbols.retain(|symbol| !folded.iter().any(|(module, _)| holds(module, symbol)));
    }
    let item = |symbol: &&Symbol| {
        let mut item = symbol_item(&source, symbol);
        item["depth"] = json!(symbol.depth() + 1);
        if let Some(detail) = &symbol.detail {
            item["detail"] = json!(detail);
        }
        let mut modules = folded.iter();
        if let Some((_, count)) = modules.find(|(module, _)| std::ptr::eq(*module, *symbol)) {
            item["folded"] = json!(count);
        }
        item
    };
    let count = symbols.len();
    let paths: Vec<String> = symbols.iter().map(|symbol| symbol.qualified()).collect();
    page.check(&paths)?;
    let range = page.range(count, false)?;
    let mut meta = session.meta(Completeness::Complete);
    let cut = range.end < count;
    if cut {
        meta.truncate("limit");
    }
    let told = Page::told(&range, Known::of(&paths), Some(count), cut);
    let items: Vec<Value> = symbols[range].iter().map(item).collect();
    let result = json!({"file": source.file, "items": items, "page": told});
    Ok((result, meta))
}

/// The modules of tests, each with how many of the symbols are in it: who asks what a file has seldom means those, and
/// they are often most of it.
fn test_modules<'a>(symbols: &[&'a Symbol]) -> Vec<(&'a Symbol, usize)> {
    let named = |symbol: &&&Symbol| {
        symbol.kind == SymbolKind::Module && matches!(symbol.name(), "tests" | "test")
    };
    let modules = symbols.iter().filter(named);
    modules
        .map(|module| {
            let inside = symbols.iter().filter(|symbol| holds(module, symbol));
            (*module, inside.count())
        })
        .filter(|(_, count)| *count > 0)
        .collect()
}

fn holds(module: &Symbol, symbol: &Symbol) -> bool {
    symbol.depth() > module.depth()
        && module.range.start <= symbol.range.start
        && symbol.range.end <= module.range.end
}

/// The bytes of the whole definition.
pub fn definition_text(target: &Target) -> Result<&str, Failure> {
    let symbol = &target.symbol;
    (symbol.precision == Precision::Definition)
        .then(|| target.file.snapshot.slice(&symbol.range))
        .flatten()
        .ok_or_else(|| range_unknown(symbol))
}

fn read(
    session: &mut Session,
    target: &SymbolArgs,
    offset: Offset,
) -> Result<(Value, Meta), Failure> {
    let target = resolve_to_read(session, target)?;
    let (source, symbol) = (&target.file, &target.symbol);
    let text = definition_text(&target)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let count = lines.len();
    // Whole, however long: only the output limit cuts it.
    let page = Page {
        offset,
        limit: count.max(1),
    };
    page.check(&lines)?;
    let range = page.range(count, false)?;
    let start: usize = lines[..range.start].iter().map(|line| line.len()).sum();
    let mut result = symbol_item(source, symbol);
    result["file"] = json!(source.file);
    result["precision"] = json!(symbol.precision);
    result["locator"] = json!(target.locator);
    result["source"] = json!(text[start..]);
    if start > 0 {
        result["sourceTruncated"] = json!(true);
    }
    result["page"] = Page::told(&range, Known::of(&lines), Some(count), false);
    Ok((result, session.meta(Completeness::Complete)))
}
