//! From a selector or a locator to the one symbol a command is about.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;

use serde_json::{Value, json};

use crate::backend::{Gap, Session, SourceFile, malformed};
use crate::cli::SymbolArgs;
use crate::doctor::quoted;
use crate::output::{Exit, Failure};
use crate::projects::{PROJECTS_NOT_SEARCHED, prepare, servers_for};
use crate::symbols::{
    Resolution, Selector, SourceLocator, Symbol, SymbolKind, WorkspaceCandidate,
    from_workspace_symbols, resolve,
};

/// How many files one command asks the server about when it searches the workspace.
pub const MAX_FILES: usize = 20;
const MAX_CANDIDATES: usize = 20;

/// The backend's own largest page.
const SEARCH_LIMIT: usize = 1000;
/// rust-analyzer stops here and does not say so.
const RUST_ANALYZER_LIMIT: usize = 128;

/// The one symbol a command is about. Every command resolves exactly once.
pub struct Target {
    pub file: Rc<SourceFile>,
    pub symbol: Symbol,
    pub locator: Option<SourceLocator>,
}

/// Why a search may lack something.
pub struct Cut {
    pub reason: &'static str,
    pub message: String,
}

/// A `workspace/symbol` answer: hints where to look.
pub struct Search {
    /// With the workspace-relative file of each.
    pub candidates: Vec<(String, WorkspaceCandidate)>,
    /// How many lie outside the workspace.
    pub external: usize,
    pub cut: Option<Cut>,
    pub gap: Option<Gap>,
    /// How many servers were asked.
    pub servers: usize,
}

pub fn search_workspace(session: &mut Session, name: &str) -> Result<Search, Failure> {
    session.look_for_idle()?;
    let servers = servers_for(session, bare(name))?;
    let several = servers.len() > 1;
    let mut search = Search {
        candidates: Vec::new(),
        external: 0,
        cut: None,
        gap: None,
        servers: 0,
    };
    let mut failed: Option<Failure> = None;
    for (server, files) in servers {
        let searched = search_server(session, name, server.clone(), files, several, &mut search);
        if let Err(failure) = searched {
            let message = format!("{server} may know more, but failed: {}", failure.message);
            session.warn("server_not_searched", message.clone());
            search.cut = Some(Cut {
                reason: "server_not_searched",
                message,
            });
            // That of the default server, which comes first.
            failed.get_or_insert(failure);
        }
    }
    match failed {
        Some(failure) if search.servers == 0 => Err(failure),
        _ => Ok(search),
    }
}

fn search_server(
    session: &mut Session,
    name: &str,
    server: String,
    files: Vec<String>,
    several: bool,
    search: &mut Search,
) -> Result<(), Failure> {
    let Some(server) = prepare(session, server, files, several)? else {
        return Ok(());
    };
    let rust_analyzer = server.rust_analyzer;
    // rust-analyzer drops every `#`, so a raw identifier is asked for without its prefix. The `#` at the end makes it
    // return functions even when a type matches.
    let query = if rust_analyzer {
        format!("{}#", bare(name))
    } else {
        name.to_owned()
    };
    let answer = session.query(|_| server.backend.workspace_symbols(&query, SEARCH_LIMIT))?;
    let found = from_workspace_symbols(
        &answer.result.result,
        answer.result.evidence.position_encoding,
    )
    .map_err(|error| malformed(&error))?;
    search.servers += 1;
    let limited = answer.result.page.is_some_and(|page| !page.complete)
        || (rust_analyzer && found.len() >= RUST_ANALYZER_LIMIT);
    if limited {
        search.cut = Some(Cut {
            reason: "server_limit",
            message: "the server's list was cut".to_owned(),
        });
    } else if !server.all {
        search.cut = Some(Cut {
            reason: PROJECTS_NOT_SEARCHED,
            message: "more projects hold the name than are searched".to_owned(),
        });
    }
    let routes = session.routes()?;
    let mut files: BTreeMap<String, Option<String>> = BTreeMap::new();
    for candidate in found {
        let file = files
            .entry(candidate.uri.clone())
            .or_insert_with(|| inside(session, &candidate.uri));
        let Some(file) = file else {
            search.external += 1;
            continue;
        };
        // The server that answers for the file lists it too, and by the path the file is then read with.
        let own = routes.server_of(file).is_none_or(|own| own == server.name);
        if own || !server.own_files {
            search.candidates.push((file.clone(), candidate));
        }
    }
    search.gap = search.gap.take().or(answer.gap);
    Ok(())
}

/// The file a location names, unless it is outside the workspace, through a symlink included. One that cannot be opened
/// keeps its name, and fails when it is read.
pub fn inside(session: &Session, uri: &str) -> Option<String> {
    let file = session.file_of_uri(uri)?;
    let canonical = session.relative(&Path::new(session.workspace()).join(&file));
    match canonical {
        Ok(file) => Some(file),
        Err(failure) if failure.code == "outside_workspace" => None,
        Err(_) => Some(file),
    }
}

fn bare(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

pub fn parse_selector(text: &str) -> Result<Selector, Failure> {
    Selector::parse(text).map_err(|_| {
        let message = format!("{text:?} is not a symbol: use name, Type/method or /name");
        Failure::new("invalid_selector", Exit::Input, message)
    })
}

/// The definition a command line names, by its locator or by its selector.
pub fn resolve_named(session: &mut Session, target: &SymbolArgs) -> Result<Target, Failure> {
    match &target.locator {
        Some(locator) => resolve_locator(session, locator),
        None => resolve_target(
            session,
            target.symbol.as_deref().unwrap_or_default(),
            target.file.as_deref(),
            target.kind,
        ),
    }
}

pub fn resolve_target(
    session: &mut Session,
    selector: &str,
    file: Option<&str>,
    kind: Option<SymbolKind>,
) -> Result<Target, Failure> {
    let parsed = parse_selector(selector)?;
    let mut names = BTreeSet::new();
    let mut cut = None;
    let mut gap = None;
    if let Some(file) = file {
        names.insert(session.argument(file)?);
    } else {
        let search = search_workspace(session, parsed.name())?;
        names.extend(
            search
                .candidates
                .into_iter()
                .filter(|(_, candidate)| bare(&candidate.name) == bare(parsed.name()))
                .map(|(file, _)| file),
        );
        let too_many = names.len() > MAX_FILES;
        cut = search.cut.or_else(|| {
            too_many.then(|| Cut {
                reason: "file_limit",
                message: format!("only {MAX_FILES} of {} files are read", names.len()),
            })
        });
        gap = search.gap;
    }
    let mut matches = Vec::new();
    for name in names.iter().take(MAX_FILES) {
        let file = session.file(name)?;
        match resolve(&file.symbols, &parsed, kind) {
            Resolution::None => {}
            Resolution::One(symbol) => matches.push((Rc::clone(&file), symbol.clone())),
            Resolution::Ambiguous(symbols) => matches.extend(
                symbols
                    .into_iter()
                    .map(|symbol| (Rc::clone(&file), symbol.clone())),
            ),
        }
    }
    match matches.len() {
        0 => Err(gap.map_or_else(
            || not_found(selector, file.is_some(), cut.as_ref()),
            |gap| gap.refusal(),
        )),
        1 if cut.is_none() => {
            let (file, symbol) = matches.remove(0);
            Ok(target(session, file, symbol))
        }
        _ => Err(ambiguous(selector, &matches, cut.as_ref())),
    }
}

/// Resolves only what the locator was made for: this workspace, these bytes, this range.
pub fn resolve_locator(session: &mut Session, locator: &SourceLocator) -> Result<Target, Failure> {
    if locator.workspace != session.workspace() {
        let message = format!(
            "the locator is for the workspace {}, not {}",
            locator.workspace,
            session.workspace()
        );
        return Err(Failure::new("workspace_mismatch", Exit::Conflict, message));
    }
    let file = session.file(&locator.file)?;
    let symbol = locator
        .verify(&file.symbols, &file.snapshot)
        .map_err(|mismatch| Failure {
            retry: "after_change",
            data: json!({"mismatch": format!("{mismatch:?}")}),
            ..Failure::new(
                "stale_locator",
                Exit::Conflict,
                format!(
                    "{} no longer holds what the locator names; find the symbol again",
                    locator.file
                ),
            )
        })?
        .clone();
    Ok(target(session, file, symbol))
}

fn target(session: &Session, file: Rc<SourceFile>, symbol: Symbol) -> Target {
    let locator = SourceLocator::new(session.workspace(), &file.file, &symbol, &file.snapshot);
    Target {
        file,
        symbol,
        locator,
    }
}

/// The refusal of a symbol that is known by its location only.
pub fn range_unknown(symbol: &Symbol) -> Failure {
    let message = format!(
        "the language server gives only the location of {}, not where its definition ends",
        symbol.qualified()
    );
    Failure::new("definition_range_unknown", Exit::Unavailable, message)
}

fn not_found(selector: &str, in_file: bool, cut: Option<&Cut>) -> Failure {
    let mut failure = Failure::new(
        "symbol_not_found",
        Exit::Resolution,
        format!("no symbol matches {selector:?}"),
    );
    if let Some(cut) = cut {
        let message = &cut.message;
        failure.message.push_str(&format!(
            " in what was searched, which is not all: {message}; narrow it with --file FILE"
        ));
        failure.data = json!({"reason": "incomplete_search"});
    } else if !in_file {
        failure.message.push_str(
            " in the workspace index, which may leave out impl blocks and local symbols; name their file with --file FILE",
        );
    }
    failure
}

/// The file of two matches that no file, type or `/name` tells apart, such as one function for each of two `cfg`s.
fn twins(matches: &[(Rc<SourceFile>, Symbol)]) -> Option<&str> {
    let mut seen = BTreeSet::new();
    matches
        .iter()
        .find(|(file, symbol)| !seen.insert((&file.file, &symbol.path)))
        .map(|(file, _)| file.file.as_str())
}

fn ambiguous(selector: &str, matches: &[(Rc<SourceFile>, Symbol)], cut: Option<&Cut>) -> Failure {
    let candidate = |(file, symbol): &(Rc<SourceFile>, Symbol)| -> Value {
        let lines = file.snapshot.display_lines(&symbol.range);
        json!({
            "path": symbol.qualified(),
            "kind": symbol.kind,
            "file": file.file,
            "startLine": lines.map(|(first, _)| first),
        })
    };
    let candidates: Vec<Value> = matches.iter().take(MAX_CANDIDATES).map(candidate).collect();
    let mut data = json!({
        "candidates": candidates,
        "candidatesTruncated": matches.len() > MAX_CANDIDATES,
    });
    let mut message = format!("{selector:?} matches {} symbols", matches.len());
    if let Some(cut) = cut {
        data["reason"] = json!("incomplete_search");
        message.push_str(&format!(", and there may be more: {}", cut.message));
    }
    message.push_str(
        "; narrow it with --file FILE, Type/method, the full `impl …/method`, or /name for the top level",
    );
    if let Some(file) = twins(matches) {
        message.push_str(&format!(
            "; some in {file} have the same path, and only --locator tells them apart: pass the locator that `scia find {} --file {}` gives for the one you mean",
            quoted(selector),
            quoted(file)
        ));
    }
    Failure {
        data,
        ..Failure::new("ambiguous_symbol", Exit::Resolution, message)
    }
}
