//! The commands: each opens one session (`find` one for each workspace it is given), resolves or searches once, and gives
//! one answer.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::backend::{Session, SourceFile};
use crate::calls::Calls;
use crate::cli::{Cli, Command, McpCommand, SkillCommand, SymbolArgs};
use crate::inspect::inspect;
use crate::navigation::{self, Occurrence, Refs, Scope};
use crate::output::{Completeness, Exit, Failure, Format, Meta, Report, SCHEMA_VERSION, Success};
use crate::projects::no_server;
use crate::resolve::{
    MAX_FILES, Search, Target, parse_selector, range_unknown, resolve_to_read, search_workspace,
};
use crate::symbols::{
    MatchRank, Precision, Selector, SourceLocator, Symbol, SymbolKind, WorkspaceCandidate, rank,
};
use crate::{actions, doctor, edit, mcp, schema, setup, skill, workspaces};

/// The `result` and the `meta`.
pub type Answer = Result<(Value, Meta), Failure>;

pub fn run(cli: &Cli) -> Report {
    let options = &cli.options;
    let command = cli.command.name();
    let mut workspace = None;
    let mut max_bytes = options.max_bytes();
    let answer = match &cli.command {
        Command::Version => Ok(version()),
        Command::Schema { command } => schema::describe(command),
        Command::Doctor { start } => doctor::examine(options, *start, &mut workspace),
        Command::Setup => {
            // As below.
            max_bytes = usize::MAX;
            setup::run(options)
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
            command: McpCommand::Install { target, user },
        } => {
            // As above.
            max_bytes = usize::MAX;
            mcp::install(options, *target, *user, &mut workspace)
        }
        Command::Find { pattern, limit, .. } if options.workspace.len() > 1 => {
            parse_selector(pattern).and_then(|_| workspaces::find(cli, usize::from(*limit)))
        }
        _ => in_one_workspace(cli, &mut workspace),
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
pub fn in_one_workspace(cli: &Cli, workspace: &mut Option<String>) -> Answer {
    let mut session = Session::open(&cli.options, cli.time_limit())?;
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
        | Command::Setup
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
        } => {
            parse_selector(pattern)?;
            let scope = scope
                .as_deref()
                .map(|scope| session.argument(scope))
                .transpose()?;
            let find = Find {
                pattern,
                scope,
                kind: *kind,
                limit: usize::from(*limit),
            };
            find.run(session, file.as_deref())
        }
        Command::Outline { file, depth } => outline(session, file, *depth),
        Command::Read { target } => read(session, target),
        Command::Refs {
            target,
            limit,
            group_by,
            include_source,
            count,
            include_declaration,
        } => {
            let options = Refs {
                limit: usize::from(*limit),
                count: *count,
                group: group_by.is_some(),
                // Who reads the places reads their lines next, one step later.
                source: *include_source || format == Format::Compact,
                declaration: *include_declaration,
            };
            let occurrence = Occurrence::named(session, target)?;
            Ok(navigation::refs(session, &occurrence, &options)?.answer(session))
        }
        Command::Calls {
            target,
            outgoing,
            depth,
            limit,
        } => {
            let options = Calls {
                outgoing: *outgoing,
                depth: *depth,
                limit: usize::from(*limit),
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
                Scope::File(session.file(&file)?)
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
        } => {
            let target = resolve_to_read(session, target)?;
            let limit = refs.or(count.then_some(0));
            let refs = limit.map(|limit| Refs {
                limit: usize::from(limit),
                count: *count,
                group: group_by.is_some(),
                source: true,
                declaration: false,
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

/// Whether the answer depends on files that the command does not name.
fn asks_about_all_files(command: &Command) -> bool {
    match command {
        Command::Inspect {
            refs,
            count,
            diagnostics,
            ..
        } => refs.is_some() || *count || *diagnostics,
        Command::Refs { .. }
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
    /// Workspace-relative directory; empty is the whole workspace.
    scope: Option<String>,
    kind: Option<SymbolKind>,
    limit: usize,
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
                self.collect(session.workspace(), &source, &mut found);
            }
            let mut meta = session.meta(Completeness::Complete);
            return Ok((self.items(found, &mut meta), meta));
        }
        let name = self.pattern.rsplit('/').next().unwrap_or_default();
        let mut search = search_workspace(session, name, None)?;
        if search.external > 0 {
            let message = format!("{} symbols outside the workspace", search.external);
            session.warn("external_symbols_omitted", message);
        }
        search.candidates.retain(|(file, _)| self.in_scope(file));
        let (cut, gap, servers) = (search.cut.take(), search.gap.take(), search.servers);
        let (items, reasons) = if self.pattern.contains('/') {
            self.nested(session, &search, name)?
        } else {
            self.named(session, search)
        };
        if let Some(gap) = gap.filter(|_| items.is_empty()) {
            return Err(gap.refusal());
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
        Ok((json!({"items": items}), meta))
    }

    fn in_scope(&self, file: &str) -> bool {
        self.scope.as_deref().is_none_or(|scope| {
            scope.is_empty()
                || file
                    .strip_prefix(scope)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// A pattern with a path matches the symbols of the files its last name was found in.
    fn nested(
        &self,
        session: &mut Session,
        search: &Search,
        name: &str,
    ) -> Result<(Vec<Value>, Vec<&'static str>), Failure> {
        let files: BTreeSet<&str> = search
            .candidates
            .iter()
            .filter(|(_, candidate)| rank(&candidate.name, name).is_some())
            .map(|(file, _)| file.as_str())
            .collect();
        let mut found = Vec::new();
        for file in files.iter().take(MAX_FILES) {
            let source = session.file(file)?;
            self.collect(session.workspace(), &source, &mut found);
        }
        let mut reasons = Vec::new();
        if files.len() > MAX_FILES {
            reasons.push("file_limit");
        }
        if found.len() > self.limit {
            reasons.push("limit");
        }
        Ok((self.sorted(found), reasons))
    }

    /// A plain name matches the server's candidates; the best of them are then looked up in their files.
    fn named(&self, session: &mut Session, search: Search) -> (Vec<Value>, Vec<&'static str>) {
        let mut ranked: Vec<(MatchRank, String, WorkspaceCandidate)> = search
            .candidates
            .into_iter()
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

        let mut items = Vec::new();
        let mut reasons = Vec::new();
        let mut files = BTreeSet::new();
        let mut unknown_kinds = false;
        for (rank, file, candidate) in &ranked {
            if items.len() == self.limit {
                reasons.push("limit");
                break;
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
            if self.kind.is_some_and(|wanted| wanted != kind) {
                unknown_kinds |= symbol.is_none();
                continue;
            }
            items.push(match symbol {
                Some((source, symbol)) => found_item(session.workspace(), source, symbol, *rank),
                None => candidate_item(file, candidate, *rank),
            });
        }
        if unknown_kinds {
            reasons.push("file_limit");
        }
        (items, reasons)
    }

    /// Servers call a method a function in one answer and a method in the other, so these are told apart only later.
    fn may_be_kind(&self, kind: SymbolKind) -> bool {
        let callable = |kind| {
            matches!(
                kind,
                SymbolKind::Function | SymbolKind::Method | SymbolKind::Constructor
            )
        };
        self.kind
            .is_none_or(|wanted| wanted == kind || (callable(wanted) && callable(kind)))
    }

    /// Adds the file's symbols that match the pattern and the kind.
    fn collect(&self, workspace: &str, source: &SourceFile, found: &mut Vec<(Place, Value)>) {
        for symbol in &source.symbols {
            if self.kind.is_some_and(|kind| kind != symbol.kind) {
                continue;
            }
            if let Some(rank) = self.symbol_rank(symbol) {
                let place = (rank, source.file.clone(), symbol.range.start);
                found.push((place, found_item(workspace, source, symbol, rank)));
            }
        }
    }

    /// Only the last segment of a path may match in part.
    fn symbol_rank(&self, symbol: &Symbol) -> Option<MatchRank> {
        let Some((ancestors, name)) = self.pattern.rsplit_once('/') else {
            return rank(symbol.name(), self.pattern);
        };
        let rank = rank(symbol.name(), name)?;
        let selector = Selector::parse(&format!("{ancestors}/{}", symbol.name())).ok()?;
        selector.matches(symbol).then_some(rank)
    }

    fn sorted(&self, mut found: Vec<(Place, Value)>) -> Vec<Value> {
        found.sort_by(|(left, _), (right, _)| left.cmp(right));
        found
            .into_iter()
            .take(self.limit)
            .map(|(_, item)| item)
            .collect()
    }

    fn items(&self, found: Vec<(Place, Value)>, meta: &mut Meta) -> Value {
        if found.len() > self.limit {
            meta.truncate("limit");
        }
        json!({"items": self.sorted(found)})
    }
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
) -> Result<(Value, Meta), Failure> {
    let file = session.argument(file)?;
    let source = session.file(&file)?;
    let shown = |symbol: &&Symbol| depth.is_none_or(|depth| symbol.depth() < usize::from(depth));
    let item = |symbol: &Symbol| {
        let mut item = symbol_item(&source, symbol);
        item["depth"] = json!(symbol.depth() + 1);
        if let Some(detail) = &symbol.detail {
            item["detail"] = json!(detail);
        }
        item
    };
    let items: Vec<Value> = source.symbols.iter().filter(shown).map(item).collect();
    let result = json!({"file": source.file, "items": items});
    Ok((result, session.meta(Completeness::Complete)))
}

/// The bytes of the whole definition.
pub fn definition_text(target: &Target) -> Result<&str, Failure> {
    let symbol = &target.symbol;
    (symbol.precision == Precision::Definition)
        .then(|| target.file.snapshot.slice(&symbol.range))
        .flatten()
        .ok_or_else(|| range_unknown(symbol))
}

fn read(session: &mut Session, target: &SymbolArgs) -> Result<(Value, Meta), Failure> {
    let target = resolve_to_read(session, target)?;
    let (source, symbol) = (&target.file, &target.symbol);
    let text = definition_text(&target)?;
    let mut result = symbol_item(source, symbol);
    result["file"] = json!(source.file);
    result["precision"] = json!(symbol.precision);
    result["locator"] = json!(target.locator);
    result["source"] = json!(text);
    Ok((result, session.meta(Completeness::Complete)))
}
