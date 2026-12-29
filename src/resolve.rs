//! From a selector or a locator to the one symbol a command is about.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::rc::Rc;

use lspctl::SourcePosition;
use serde_json::{Value, json};

use crate::backend::{Gap, Session, SourceFile, malformed};
use crate::cli::SymbolArgs;
use crate::doctor::quoted;
use crate::mentions::is_word;
use crate::modules::Module;
use crate::output::{Exit, Failure, Warning};
use crate::projects::{
    COMPONENTS, PROJECTS_NOT_SEARCHED, Places, SCRIPTS, Servers, component_name, components_named,
    has_extension, is_imported, is_rust, places_to_look_in, servers_for,
};
use crate::rust_text;
use crate::symbols::{
    Precision, Resolution, Selector, SourceLocator, Symbol, SymbolKind, WorkspaceCandidate,
    from_workspace_symbols, impl_of_trait, impl_target, last_part, resolve,
};
use crate::text::{LspRange, PositionEncoding};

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
    /// The methods of the same name that its type has from traits, when it was taken before them.
    pub left_out: Vec<Namesake>,
}

/// Another symbol of the same name.
#[derive(Clone)]
pub struct Namesake {
    pub path: String,
    pub file: String,
    /// Where its name stands, from 0.
    pub line: u32,
}

impl Namesake {
    fn of((file, symbol): &(Rc<SourceFile>, Symbol)) -> Option<Self> {
        let (line, _) = file.snapshot.scalar_position(symbol.selection.start)?;
        Some(Self {
            path: symbol.qualified(),
            file: file.file.clone(),
            line,
        })
    }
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
    /// Whether rust-analyzer stopped at its limit, so that others may have the name too.
    pub full: bool,
    /// How many servers were asked.
    pub servers: usize,
    /// Files that may define the name and that no server answers for.
    unserved: Vec<String>,
    left_out: LeftOut,
    /// What servers could not load that have no part in the candidates; see `tell_first`.
    pub idle: Vec<Warning>,
}

/// For an answer that is empty after all: then what a server without a part in it could not load matters. One of the same
/// code from a server whose files hold the name stays.
pub fn tell_first(session: &mut Session, warnings: Vec<Warning>) {
    let told = session.take_warnings();
    for warning in warnings.into_iter().chain(told) {
        session.warn(warning.code, warning.message);
    }
}

/// Which files that hold the name were not looked into, because by their text they do not define what is asked for.
#[derive(Default, Clone, Copy)]
struct LeftOut {
    /// Some may have an item of the name in another module.
    items: bool,
    /// Some may have a method of the name for a type of the name.
    members: bool,
}

impl Search {
    /// Which files nobody was asked about, though the text of each looks as if it defines the name.
    pub fn not_served(&self, wanted: impl Fn(&str) -> bool) -> Option<String> {
        // A TypeScript server lists the files of its project whatever is configured.
        let listed = |file: &String| self.candidates.iter().any(|(known, _)| known == file);
        let files = self.unserved.iter();
        let files: Vec<String> = files
            .filter(|file| wanted(file) && !listed(file))
            .cloned()
            .collect();
        (!files.is_empty()).then(|| {
            format!(
                "no language server is configured for {}, which may define it: look there with `rg`",
                crate::projects::named(&files)
            )
        })
    }
}

/// Asks each server that may know a symbol called `name`: with a selector the one it names, else any whose name holds it.
pub fn search_workspace(
    session: &mut Session,
    name: &str,
    selector: Option<&Selector>,
) -> Result<Search, Failure> {
    session.look_for_idle()?;
    let exact = selector.is_some();
    let Servers {
        servers,
        unserved,
        failed: unsearched,
    } = servers_for(session, bare(name), exact)?;
    let several = servers.len() > 1;
    let mut search = Search {
        candidates: Vec::new(),
        external: 0,
        cut: unsearched.map(|message| Cut {
            reason: "text_search_failed",
            message,
        }),
        gap: None,
        full: false,
        servers: 0,
        unserved,
        left_out: LeftOut::default(),
        idle: Vec::new(),
    };
    let mut failed: Option<Failure> = None;
    let mut failures = Vec::new();
    let servers = worth_asking(session, servers, selector);
    let named_in_files = servers.iter().any(|(_, files)| !files.is_empty());
    for (server, files) in servers {
        let asked = Asked {
            name,
            exact,
            selector,
            server: &server,
            own_files: several,
        };
        // Asked all the same: git may leave out what is generated. What a failed build script did not generate is told
        // only where its language uses it, for then a file holds the name.
        let holds_none = named_in_files && files.is_empty();
        let known = search.candidates.len();
        let before = session.take_warnings();
        let searched = asked.search(session, files, &mut search);
        let told = session.take_warnings();
        let has_no_part = holds_none && searched.is_ok() && search.candidates.len() == known;
        let (foreign, told): (Vec<_>, Vec<_>) = told
            .into_iter()
            .partition(|warning| has_no_part && warning.code == "project_partly_loaded");
        search.idle.extend(foreign);
        for warning in before.into_iter().chain(told) {
            session.warn(warning.code, warning.message);
        }
        if let Err(failure) = searched {
            failures.push(format!(
                "{server} may know more, but failed: {}",
                failure.message
            ));
            let message = failures.join("; ");
            session.warn("server_not_searched", message.clone());
            search.cut = Some(Cut {
                reason: "server_not_searched",
                message,
            });
            // That of the default server, which comes first.
            failed.get_or_insert(failure);
        }
    }
    if search.candidates.is_empty() {
        tell_first(session, std::mem::take(&mut search.idle));
    }
    match failed {
        Some(failure) if search.servers == 0 => Err(failure),
        _ => Ok(search),
    }
}

/// Leaves out the files that cannot hold the symbol, and the servers that have no other: to read one takes the Svelte
/// server a second. When none can, all are kept, because the text may not show it.
fn worth_asking(
    session: &Session,
    servers: Vec<(String, Vec<String>)>,
    selector: Option<&Selector>,
) -> Vec<(String, Vec<String>)> {
    let Some(selector) = selector.filter(|selector| selector.has_container()) else {
        return servers;
    };
    let holding = servers.iter().map(|(server, files)| {
        let files = files
            .iter()
            .filter(|file| may_hold(session, file, selector));
        (server.clone(), files.cloned().collect())
    });
    let mut holding: Vec<(String, Vec<String>)> = holding.collect();
    holding.retain(|(_, files)| !files.is_empty());
    if holding.is_empty() {
        return servers;
    }
    holding
}

/// Whether what the symbol stands in, such as its class, is named in the file. Said only of scripts and components.
fn may_hold(session: &Session, file: &str, selector: &Selector) -> bool {
    if !has_extension(file, &SCRIPTS) && !has_extension(file, &COMPONENTS) {
        return true;
    }
    let Ok(text) = std::fs::read(session.root().join(file)) else {
        return true;
    };
    let text = String::from_utf8_lossy(&text);
    // Others are not as they stand in the text: `impl Trait for Type`, `describe("it") callback`.
    let is_plain = |name: &&str| name.chars().all(|part| is_word(part) || part == '$');
    let mut containers = selector.containers().filter(is_plain);
    containers.all(|container| text.contains(container))
}

/// What the selector may mean in the file: itself, and in a Rust file what is left of it behind the path of its module.
pub fn readings(session: &Session, selector: &Selector, file: &str) -> Vec<Selector> {
    let qualified = selector.has_container();
    let module = qualified.then(|| Module::of(session.root(), file));
    let within = module.flatten().map(|module| selector.within(&module));
    let within = within.into_iter().flatten();
    [selector.clone()].into_iter().chain(within).collect()
}

/// Whether the symbol is what the selector names when the modules before it are left out: the path may lead to it all the
/// same, by a `pub use` or because an impl may stand in any file.
fn is_namesake(selector: &Selector, file: &SourceFile, symbol: &Symbol) -> bool {
    let named = is_rust(&file.file) && selector.has_container() && !selector.is_anchored();
    if !named || bare(last_part(symbol.name())) != bare(selector.name()) {
        return false;
    }
    // `pub use Kind::*` gives a module the variants.
    symbol.kind == SymbolKind::EnumMember
        || stands_in_module(file, symbol)
        || is_member(selector, symbol)
}

/// Whether the symbol is the `Type/name` of a selector `module::Type::name`.
fn is_member(selector: &Selector, symbol: &Symbol) -> bool {
    let member = selector.in_any_module();
    member.is_some_and(|member| member.matches(symbol))
}

/// Whether the symbol is an item of a module, and not a member of a type or what a function keeps for itself.
fn stands_in_module(file: &SourceFile, symbol: &Symbol) -> bool {
    let around = symbol
        .path
        .split_last()
        .map_or(&[][..], |(_, around)| around);
    // `extern "C"` is a block, and what it declares stands in the module.
    let in_block = |name: &String| name.starts_with("extern ");
    let depth = around.iter().rposition(|name| !in_block(name));
    let around = &around[..depth.map_or(0, |last| last + 1)];
    let mut symbols = file.symbols.iter();
    around.is_empty()
        || symbols.any(|other| other.kind == SymbolKind::Module && other.path == around)
}

/// A search by name in one server.
struct Asked<'a> {
    name: &'a str,
    exact: bool,
    selector: Option<&'a Selector>,
    server: &'a str,
    /// Whether only its own files count: several servers may know the symbols of one file.
    own_files: bool,
}

impl Asked<'_> {
    fn search(
        &self,
        session: &mut Session,
        files: Vec<String>,
        search: &mut Search,
    ) -> Result<(), Failure> {
        let backend = session.backend_of(self.server)?;
        if session.is_rust_analyzer(self.server)? {
            // rust-analyzer drops every `#`, so a raw identifier is asked for without its prefix. The `#` at the end
            // makes it return functions even when a type matches.
            let query = format!("{}#", bare(self.name));
            let mut found = self.ask(session, &backend, &query, search)?;
            search.servers += 1;
            let full = found.len() >= RUST_ANALYZER_LIMIT;
            search.full |= full;
            if full {
                match self.defined(session) {
                    Some((defined, left_out)) => {
                        found.extend(defined);
                        search.left_out = left_out;
                    }
                    None => search.cut = Some(server_limit()),
                }
            }
            return self.take(session, found, search);
        }
        if session.routes()?.is_only_rust(self.server) {
            let found = self.ask(session, &backend, self.name, search)?;
            search.servers += 1;
            return self.take(session, found, search);
        }
        let Places {
            files,
            defining,
            mut all,
        } = places_to_look_in(session, self.server, files, bare(self.name), self.exact)?;
        let mut found: Vec<WorkspaceCandidate> = Vec::new();
        let mut answered = false;
        let mut failed = None;
        if defining {
            session.read_ahead(files.iter().map(String::as_str));
        }
        for (index, file) in files.iter().enumerate() {
            let time = defining && session.has_read(file) || session.has_time();
            if index > 0 && !time {
                all = false;
                break;
            }
            let answer = if defining {
                session.file(file).map(|file| self.symbols_of(&file))
            } else {
                all &= session.show(&backend, file);
                self.ask(session, &backend, self.name, search)
            };
            match answer {
                Ok(answer) => {
                    answered = true;
                    let new = answer.into_iter().filter(|new| !found.contains(new));
                    let new: Vec<_> = new.collect();
                    found.extend(new);
                }
                Err(failure) => {
                    all = false;
                    failed = failed.or(Some(failure));
                }
            }
        }
        if files.is_empty() && !self.own_files {
            found = self.ask(session, &backend, self.name, search)?;
            answered = true;
        }
        if let Some(failure) = failed.filter(|_| !answered) {
            return Err(failure);
        }
        search.servers += usize::from(answered);
        if !all {
            search.cut = Some(Cut {
                reason: PROJECTS_NOT_SEARCHED,
                message: "more files may define the name than could be read".to_owned(),
            });
        }
        self.take(session, found, search)
    }

    /// All that the selector names, by the symbols of every file whose text may define it; `None` when these are too
    /// many or cannot be read, so that there may be more.
    fn defined(&self, session: &mut Session) -> Option<(Vec<WorkspaceCandidate>, LeftOut)> {
        let selector = self.selector?;
        let mut found = Vec::new();
        let (files, members) = files_defining(session, selector)?;
        for file in files {
            let file = session.file(&file).ok()?;
            let readings = readings(session, selector, &file.file);
            let named = file.symbols.iter().any(|symbol| {
                let mut readings = readings.iter();
                readings.any(|one| one.matches(symbol)) || is_namesake(selector, &file, symbol)
            });
            if named {
                found.extend(self.symbols_of(&file));
            }
        }
        let left_out = LeftOut {
            items: true,
            members,
        };
        Some((found, left_out))
    }

    /// The definitions in the file that the search is for.
    fn symbols_of(&self, file: &SourceFile) -> Vec<WorkspaceCandidate> {
        let name = bare(self.name).to_lowercase();
        let encoding = PositionEncoding::Utf8;
        let wanted = file.symbols.iter().filter(|symbol| {
            let fits = if self.exact {
                bare(last_part(symbol.name())) == bare(self.name)
            } else {
                symbol.name().to_lowercase().contains(&name)
            };
            fits && !names_a_value(file, symbol)
        });
        wanted
            .map(|symbol| {
                let end = |byte| file.snapshot.position(byte, encoding);
                let (start, end) = (end(symbol.selection.start), end(symbol.selection.end));
                WorkspaceCandidate {
                    name: symbol.name().to_owned(),
                    container: symbol.path.iter().rev().nth(1).cloned(),
                    kind: symbol.kind,
                    uri: file.uri.clone(),
                    range: start.zip(end).map(|(start, end)| LspRange { start, end }),
                    encoding,
                }
            })
            .collect()
    }

    fn ask(
        &self,
        session: &mut Session,
        backend: &lspctl::Backend,
        query: &str,
        search: &mut Search,
    ) -> Result<Vec<WorkspaceCandidate>, Failure> {
        let answer = session.query(|_| backend.workspace_symbols(query, SEARCH_LIMIT))?;
        let encoding = answer.result.evidence.position_encoding;
        if answer.result.page.is_some_and(|page| !page.complete) {
            search.cut = Some(server_limit());
        }
        search.gap = search.gap.take().or(answer.gap);
        from_workspace_symbols(&answer.result.result, encoding).map_err(|error| malformed(&error))
    }

    fn take(
        &self,
        session: &mut Session,
        found: Vec<WorkspaceCandidate>,
        search: &mut Search,
    ) -> Result<(), Failure> {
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
            let own = routes.server_of(file).is_none_or(|own| own == self.server);
            if own || !self.own_files {
                search.candidates.push((file.clone(), candidate));
            }
        }
        Ok(())
    }
}

/// Whether the symbol of a script only names a value, as `{ name: 1 }` and `export { name }` do. Such are listed too, and
/// would make many a name ambiguous.
fn names_a_value(file: &SourceFile, symbol: &Symbol) -> bool {
    let text = file.snapshot.text();
    if symbol.kind != SymbolKind::Property {
        return symbol.selection == symbol.range && is_imported(&text[..symbol.range.start]);
    }
    let Some((_, parent)) = symbol.path.split_last() else {
        return false;
    };
    let member = file.symbols.iter().any(|symbol| {
        symbol.path == parent && matches!(symbol.kind, SymbolKind::Class | SymbolKind::Interface)
    });
    let value = &text[symbol.range.clone()];
    !member && !value.contains("=>") && !value.contains("function")
}

fn server_limit() -> Cut {
    Cut {
        reason: "server_limit",
        message: "the server's list was cut".to_owned(),
    }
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

/// Without the mark of a raw identifier.
pub fn bare(name: &str) -> &str {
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
    named(session, target, false)
}

/// For a command that changes nothing: of a type's own method and its trait methods of the same name it takes the own
/// one, as a call does in Rust, and warns of the others.
pub fn resolve_to_read(session: &mut Session, target: &SymbolArgs) -> Result<Target, Failure> {
    named(session, target, true)
}

fn named(session: &mut Session, target: &SymbolArgs, own_first: bool) -> Result<Target, Failure> {
    let Some(locator) = &target.locator else {
        let symbol = target.symbol.as_deref().unwrap_or_default();
        return resolve_by(
            session,
            symbol,
            target.file.as_deref(),
            target.kind,
            own_first,
        );
    };
    resolve_locator(session, locator)
}

/// The place of a symbol that a macro writes, such as a flag of `bitflags!`: the server lists it by name, but not among
/// what its file defines. `None` unless it is the only one of the name.
pub fn place_in_index(
    session: &mut Session,
    target: &SymbolArgs,
) -> Option<(Rc<SourceFile>, SourcePosition)> {
    let named = target.file.is_none() && target.kind.is_none();
    let selector = target.symbol.as_deref().filter(|_| named)?;
    let selector = parse_selector(selector).ok()?;
    let search = search_workspace(session, selector.name(), Some(&selector)).ok()?;
    let complete = search.cut.is_none() && search.gap.is_none();
    let (file, found) = indexed_as(&search.candidates, &selector).filter(|_| complete)?;
    place_of(session, &file, &found)
}

pub fn resolve_target(
    session: &mut Session,
    selector: &str,
    file: Option<&str>,
    kind: Option<SymbolKind>,
) -> Result<Target, Failure> {
    resolve_by(session, selector, file, kind, false)
}

fn resolve_by(
    session: &mut Session,
    selector: &str,
    file: Option<&str>,
    kind: Option<SymbolKind>,
    own_first: bool,
) -> Result<Target, Failure> {
    let parsed = parse_selector(selector)?;
    let mut names = BTreeSet::new();
    let mut cut = None;
    let mut gap = None;
    let mut not_served = None;
    let mut indexed = None;
    let mut left_out = LeftOut::default();
    let mut candidates = None;
    let mut elsewhere = None;
    let mut full = false;
    if let Some(file) = file {
        names.insert(session.argument(file)?);
    } else {
        let search = search_workspace(session, parsed.name(), Some(&parsed))?;
        full = search.full;
        not_served = search.not_served(|file| may_hold(session, file, &parsed));
        indexed = indexed_as(&search.candidates, &parsed);
        (names, left_out) = files_naming(session, &search.candidates, &parsed);
        candidates = Some(search.candidates);
        left_out.items |= search.left_out.items;
        left_out.members |= search.left_out.members;
        let too_many = names.len() > MAX_FILES;
        cut = search
            .cut
            .or_else(|| too_many.then(|| file_limit(names.len())));
        gap = search.gap;
    }
    let Matches {
        all: mut matches,
        by_module,
        namesakes,
        unlisted,
        brought_by,
    } = matches_in(session, &names, candidates.as_deref(), &parsed, kind)?;
    if by_module && file.is_none() && cut.is_none() {
        let items = matches
            .iter()
            .all(|(file, symbol)| stands_in_module(file, symbol));
        let more = if items {
            left_out.items
        } else {
            left_out.members
        };
        let more = more || !unlisted.is_empty();
        let only = own_first && matches.len() == 1 && is_the_only_one(&matches[0].1);
        let only = only && brought_by.is_none();
        if only && (more || !namesakes.is_empty()) {
            let (file, symbol) = matches.remove(0);
            warn_of_namesakes(session, (&file, &symbol), &namesakes, (more, &unlisted));
            let of_traits = namesakes.iter().filter(|(_, symbol)| {
                let block = symbol.path.iter().rev().nth(1);
                block.is_some_and(|block| impl_of_trait(block) == Some(true))
            });
            let left_out = of_traits.filter_map(Namesake::of).collect();
            return Ok(Target {
                left_out,
                ..target(session, file, symbol)
            });
        }
        matches.extend(namesakes);
        cut = more.then(|| Cut {
            reason: "namesakes_not_read",
            message: brought_by.map_or_else(
                || "other files may define the name, and a `pub use` may lead to them".to_owned(),
                |file| format!("{file} has the name too, by a `pub use` or a macro"),
            ),
        });
    } else if matches.is_empty() && !namesakes.is_empty() {
        elsewhere = Some(format!(
            "; scia takes the module of the file with the definition and follows no `pub use`: without the modules {} is in {}",
            quoted(&without_modules(&namesakes[0])),
            in_files(namesakes.iter().map(|(file, _)| file.file.as_str()))
        ));
    }
    let own = own_method(&matches).filter(|_| own_first && parsed.has_container() && cut.is_none());
    if let Some(own) = own {
        let (file, symbol) = matches.swap_remove(own);
        let others: Vec<String> = matches
            .iter()
            .map(|(file, symbol)| format!("{} in {}", quoted(&symbol.qualified()), file.file))
            .collect();
        let message = format!(
            "this is about {} in {}, no method of a trait; not about {}",
            quoted(&symbol.qualified()),
            file.file,
            others.join(", ")
        );
        session.warn("trait_methods_left_out", message);
        let left_out = matches.iter().filter_map(Namesake::of).collect();
        return Ok(Target {
            left_out,
            ..target(session, file, symbol)
        });
    }
    if own_first && kind.is_none_or(|kind| kind == SymbolKind::File) {
        let file = names.first().filter(|_| file.is_some());
        let files = components(session, &parsed, file.map(String::as_str));
        let (files, failed) = match files {
            Ok(files) => (files, None),
            Err(failure) => (BTreeSet::new(), Some(failure)),
        };
        let too_many = files.len() > MAX_FILES;
        cut = cut
            .or_else(|| too_many.then(|| file_limit(files.len())))
            .or_else(|| {
                failed.map(|failure| Cut {
                    reason: failure.code,
                    message: failure.message,
                })
            });
        session.read_ahead(files.iter().take(MAX_FILES).map(String::as_str));
        for file in files.into_iter().take(MAX_FILES) {
            matches.push(component(session, &file, parsed.name())?);
        }
    }
    match matches.len() {
        0 => {
            if let Some(gap) = gap {
                return Err(gap.refusal());
            }
            let mut failure = not_found(selector, file.is_some(), cut.as_ref());
            if file.is_some() && elsewhere.is_none() {
                elsewhere = defined_elsewhere(session, &parsed, kind);
            }
            failure.message.push_str(&elsewhere.unwrap_or_default());
            // The files were read instead, and they do not show what a macro writes.
            if full && cut.is_none() {
                failure.message.push_str(
                    "; the server's list was cut, so a name that a macro writes may be missing: look for it with `rg -w`",
                );
            }
            if let Some(not_served) = not_served {
                failure.message.push_str(&format!("; {not_served}"));
            }
            let indexed = indexed.filter(|_| kind.is_none());
            let place = indexed.and_then(|(file, found)| place_of(session, &file, &found));
            if let Some((file, at)) = place {
                let (file, line, column) = (quoted(&file.file), at.line + 1, at.column + 1);
                failure.message = format!(
                    "{selector:?} is written in a macro, and only its place is known: {file}, line {line}, column {column}; `refs` and `definition` take it"
                );
            }
            Err(failure)
        }
        1 if cut.is_none() => {
            let (file, symbol) = matches.remove(0);
            Ok(target(session, file, symbol))
        }
        _ => Err(ambiguous(selector, &matches, cut.as_ref(), gap.as_ref())),
    }
}

fn file_limit(files: usize) -> Cut {
    Cut {
        reason: "file_limit",
        message: format!("only {MAX_FILES} of {files} files are read"),
    }
}

/// The files of the Svelte components of the name, or `file` when it is one.
fn components(
    session: &mut Session,
    selector: &Selector,
    file: Option<&str>,
) -> Result<BTreeSet<String>, Failure> {
    let name = selector.name();
    match file {
        _ if selector.is_path() => Ok(BTreeSet::new()),
        None => components_named(session, name),
        Some(file) => {
            let own = Some(file).filter(|file| component_name(file) == Some(name));
            Ok(own.into_iter().map(str::to_owned).collect())
        }
    }
}

/// No server lists a component among the symbols: its file is its definition, and the name stands only where it is used.
fn component(session: &mut Session, file: &str, name: &str) -> Result<Defined, Failure> {
    let file = session.file(file)?;
    let symbol = Symbol {
        path: vec![name.to_owned()],
        kind: SymbolKind::File,
        detail: None,
        range: 0..file.snapshot.text().len(),
        // A question about the first character is one about the component.
        selection: 0..0,
        precision: Precision::Definition,
    };
    Ok((file, symbol))
}

/// Tells what else the path may lead to, when the symbol that stands in its module is taken.
fn warn_of_namesakes(
    session: &mut Session,
    (file, symbol): (&SourceFile, &Symbol),
    namesakes: &[Defined],
    (more, unlisted): (bool, &[String]),
) {
    let others = namesakes.iter().map(|(file, _)| file.file.as_str());
    let others = in_files(others.chain(unlisted.iter().map(String::as_str)));
    let others = [
        (!others.is_empty()).then(|| format!("of that name in {others}")),
        (more && unlisted.is_empty()).then(|| "in files that were not read".to_owned()),
    ];
    let others: Vec<String> = others.into_iter().flatten().collect();
    let message = format!(
        "this is about {} in {}, which is the module in the path; not about others {}. If a `pub use` leads to one of these, ask for it without the modules and with its --file",
        quoted(&symbol.qualified()),
        file.file,
        others.join(" and ")
    );
    session.warn("namesakes_left_out", message);
}

/// As a selector names it in any module.
fn without_modules((file, symbol): &Defined) -> String {
    let name = last_part(symbol.name());
    let block = symbol.path.iter().rev().nth(1);
    let block = block.filter(|_| !stands_in_module(file, symbol));
    let owner = block.map(|block| impl_target(block).unwrap_or(block));
    owner.map_or_else(|| name.to_owned(), |owner| format!("{owner}/{name}"))
}

/// The one candidate that has the very name and stands in the type of the selector. Of what else a longer path names the
/// server tells nothing.
fn indexed_as(
    candidates: &[(String, WorkspaceCandidate)],
    selector: &Selector,
) -> Option<(String, WorkspaceCandidate)> {
    let mut containers = selector.containers();
    let container = containers.next();
    if selector.is_anchored() || containers.next().is_some() {
        return None;
    }
    let mut fitting = candidates.iter().filter(|(_, candidate)| {
        bare(last_part(&candidate.name)) == bare(selector.name())
            && container.is_none_or(|name| candidate.container.as_deref() == Some(name))
    });
    let only = fitting.next().cloned();
    only.filter(|_| fitting.next().is_none())
}

/// Where the name of a candidate stands that its file does not list. `None` where the macro makes up the name: the server
/// gives the call of the macro then, and would answer for that.
fn place_of(
    session: &mut Session,
    file: &str,
    found: &WorkspaceCandidate,
) -> Option<(Rc<SourceFile>, SourcePosition)> {
    let source = session.file_if_readable(file)?;
    let range = source.snapshot.byte_range(found.range?, found.encoding)?;
    let (line, column) = source.snapshot.scalar_position(range.start)?;
    let text = source.snapshot.text();
    let rest = text[range.start..].trim_start_matches("r#");
    let name = bare(last_part(&found.name));
    let named = rest.strip_prefix(name);
    let named = named.is_some_and(|rest| !rest.starts_with(is_word));
    let mut symbols = source.symbols.iter();
    let listed = symbols.any(|symbol| symbol.selection.start == range.start);
    if listed || !named {
        return None;
    }
    Some((source, SourcePosition { line, column }))
}

/// The files whose text may define what the selector names, also `Type/method` in another module than that of
/// `module::Type::method`; and whether those of the other modules are too many.
fn files_defining(session: &Session, selector: &Selector) -> Option<(BTreeSet<String>, bool)> {
    let files = rust_text::files_defining(session, selector)?;
    let mut files: BTreeSet<String> = files.into_iter().collect();
    let member = selector.in_any_module();
    let others = member.map(|member| rust_text::files_defining(session, &member));
    let too_many = matches!(others, Some(None));
    files.extend(others.flatten().unwrap_or_default());
    Some((files, too_many))
}

/// The files of the candidates that have the very name, but those that cannot hold the symbol.
fn files_naming(
    session: &Session,
    candidates: &[(String, WorkspaceCandidate)],
    selector: &Selector,
) -> (BTreeSet<String>, LeftOut) {
    let named = candidates
        .iter()
        .filter(|(_, candidate)| bare(last_part(&candidate.name)) == bare(selector.name()));
    let files: BTreeSet<String> = named.clone().map(|(file, _)| file.clone()).collect();
    let files = files.into_iter();
    let mut files: BTreeSet<String> = files
        .filter(|file| may_hold(session, file, selector))
        .collect();
    let mut left_out = LeftOut::default();
    if files.len() <= MAX_FILES || !selector.has_container() {
        return (files, left_out);
    }
    // Many types have a `new`, and few files name the one that is asked for.
    let all = files.len();
    let mut keep = |defining: &BTreeSet<String>| {
        files.retain(|file| !file.ends_with(".rs") || defining.contains(file));
        files.len()
    };
    let defining = files_defining(session, selector);
    let kept = defining.map_or(all, |(defining, _)| keep(&defining));
    if kept > MAX_FILES {
        let defining = rust_text::files_defining(session, selector);
        if let Some(defining) = defining {
            keep(&defining.into_iter().collect());
        }
    }
    left_out.items = files.len() < all;
    let owner = selector.containers().next();
    left_out.members = named.into_iter().any(|(file, candidate)| {
        let container = candidate.container.as_deref();
        let container = container.and_then(|name| name.split('<').next());
        container == owner && !files.contains(file)
    });
    (files, left_out)
}

type Defined = (Rc<SourceFile>, Symbol);

/// What a selector names in some files.
#[derive(Default)]
struct Matches {
    all: Vec<Defined>,
    /// Whether only the place of the file makes it a module of the path.
    by_module: bool,
    /// What else has the name, when the modules before it are left out.
    namesakes: Vec<Defined>,
    /// Files that the server lists the name for, and that do not define it: a macro writes it, or a `pub use` brings it.
    unlisted: Vec<String>,
    /// The first of these that is a module of the path.
    brought_by: Option<String>,
}

/// `candidates` are what the server has for the name; without them `names` is the one file that the caller has named.
fn matches_in(
    session: &mut Session,
    names: &BTreeSet<String>,
    candidates: Option<&[(String, WorkspaceCandidate)]>,
    selector: &Selector,
    kind: Option<SymbolKind>,
) -> Result<Matches, Failure> {
    let mut matches = Matches::default();
    let mut direct = false;
    session.read_ahead(names.iter().take(MAX_FILES).map(String::as_str));
    for name in names.iter().take(MAX_FILES) {
        let file = session.file(name)?;
        let readings = readings(session, selector, name);
        let mut found = match resolve(&file.symbols, &readings, kind) {
            Resolution::None => Vec::new(),
            Resolution::One(symbol) => vec![symbol],
            Resolution::Ambiguous(symbols) => symbols,
        };
        let as_written = found.iter().any(|symbol| selector.matches(symbol));
        if as_written && candidates.is_none() {
            found.retain(|symbol| selector.matches(symbol));
        }
        direct |= as_written;
        let wanted = file.symbols.iter().filter(|symbol| {
            let of_kind = kind.is_none_or(|kind| symbol.kind == kind);
            of_kind && !found.contains(symbol) && is_namesake(selector, &file, symbol)
        });
        let own = |symbol: &Symbol| (Rc::clone(&file), symbol.clone());
        matches.namesakes.extend(wanted.map(own));
        matches.all.extend(found.into_iter().map(own));
        let mut candidates = candidates.into_iter().flatten();
        let unlisted =
            candidates.any(|(of, found)| of == name && !is_listed(&file, found, selector));
        if unlisted {
            matches.unlisted.push(name.clone());
            let in_path = readings.len() > 1;
            matches.brought_by = matches.brought_by.or(in_path.then(|| name.clone()));
        }
    }
    matches.by_module = !direct && !matches.all.is_empty();
    if let Some((file, symbol)) = matches.all.first() {
        // `module::name` is no method, and `module::Type::name` no function.
        let in_module = stands_in_module(file, symbol);
        matches.namesakes.retain(|(file, symbol)| {
            let variant = symbol.kind == SymbolKind::EnumMember;
            if in_module {
                variant || stands_in_module(file, symbol)
            } else {
                is_member(selector, symbol)
            }
        });
    }
    Ok(matches)
}

/// Whether the file defines what the server has found there under the name of the selector: not when a macro writes it, or
/// a `pub use` brings it.
fn is_listed(file: &SourceFile, found: &WorkspaceCandidate, selector: &Selector) -> bool {
    let name = bare(selector.name());
    if bare(last_part(&found.name)) != name {
        return true;
    }
    let place = found.range;
    let place = place.and_then(|range| file.snapshot.byte_range(range, found.encoding));
    let mut named = file.symbols.iter();
    named.any(|symbol| {
        let here = place.as_ref();
        let here = here.is_none_or(|place| symbol.range.contains(&place.start));
        here && bare(last_part(symbol.name())) == name
    })
}

/// Whether the module can have no other of the name: a type may have the method from several traits, and with other
/// arguments one more of its own.
fn is_the_only_one(symbol: &Symbol) -> bool {
    let block = symbol.path.iter().rev().nth(1);
    match block.and_then(|block| Some((block, impl_of_trait(block)?))) {
        Some((block, of_trait)) => !of_trait && !block.contains('<'),
        None => true,
    }
}

/// The names of the files, with how many more there are when they are many.
fn in_files<'a>(files: impl Iterator<Item = &'a str>) -> String {
    const SHOWN_FILES: usize = 5;
    let files: BTreeSet<&str> = files.collect();
    let shown: Vec<&str> = files.iter().take(SHOWN_FILES).copied().collect();
    let more = files.len() - shown.len();
    let more = match more {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("{}{more}", shown.join(", "))
}

/// For a refusal: which other files define what is not in the named one. An agent names the file it looks for uses in.
fn defined_elsewhere(
    session: &mut Session,
    selector: &Selector,
    kind: Option<SymbolKind>,
) -> Option<String> {
    let search = search_workspace(session, selector.name(), Some(selector)).ok()?;
    let not_served = search.not_served(|file| may_hold(session, file, selector));
    let (names, _) = files_naming(session, &search.candidates, selector);
    let matches = matches_in(session, &names, Some(&[]), selector, kind).ok()?;
    let files: BTreeSet<&str> = matches
        .all
        .iter()
        .map(|(file, _)| file.file.as_str())
        .collect();
    let files: Vec<String> = files.into_iter().map(quoted).collect();
    if files.is_empty() {
        return not_served.map(|not_served| format!("; {not_served}"));
    }
    Some(format!(
        "; --file is the file of the definition, not of the uses: it is defined in {}",
        files.join(", ")
    ))
}

/// The one of several matches that stands in an impl block of the type itself, when all others are in impls of traits.
fn own_method(matches: &[(Rc<SourceFile>, Symbol)]) -> Option<usize> {
    let mut own = None;
    for (index, (_, symbol)) in matches.iter().enumerate() {
        let block = symbol.path.iter().rev().nth(1)?;
        match impl_of_trait(block) {
            Some(true) => {}
            Some(false) if own.is_none() => own = Some(index),
            _ => return None,
        }
    }
    own.filter(|_| matches.len() > 1)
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
    // One is found again among the symbols of its file.
    let listed = file.symbols.contains(&symbol);
    let locator = || SourceLocator::new(session.workspace(), &file.file, &symbol, &file.snapshot);
    let locator = listed.then(locator).flatten();
    Target {
        file,
        symbol,
        locator,
        left_out: Vec::new(),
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

/// The file of two matches that no file, kind, type or `/name` tells apart, such as one function for each of two `cfg`s.
fn twins(matches: &[(Rc<SourceFile>, Symbol)]) -> Option<&str> {
    let mut seen = HashSet::new();
    matches
        .iter()
        .find(|(file, symbol)| !seen.insert((&file.file, symbol.kind, &symbol.path)))
        .map(|(file, _)| file.file.as_str())
}

/// Who names a symbol without its type seldom means what stands in a function or in a value, so that comes last.
fn ambiguous(
    selector: &str,
    matches: &[(Rc<SourceFile>, Symbol)],
    cut: Option<&Cut>,
    gap: Option<&Gap>,
) -> Failure {
    let (inner, outer): (Vec<_>, Vec<_>) = matches
        .iter()
        .partition(|(file, symbol)| symbol.is_inside_code(&file.symbols));
    let candidate = |(file, symbol): &(Rc<SourceFile>, Symbol)| -> Value {
        let lines = file.snapshot.display_lines(&symbol.range);
        json!({
            "path": symbol.qualified(),
            "kind": symbol.kind,
            "file": file.file,
            "startLine": lines.map(|(first, _)| first),
        })
    };
    let candidates: Vec<Value> = outer
        .iter()
        .chain(&inner)
        .copied()
        .take(MAX_CANDIDATES)
        .map(candidate)
        .collect();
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
        "; narrow it with --file FILE, --kind KIND, Type/method, the full `impl …/method`, or /name for the top level",
    );
    if let ([(file, symbol)], None, None) = (&outer[..], cut, gap) {
        message.push_str(&format!(
            "; only {} in {} is not inside of a function or a value",
            quoted(&symbol.qualified()),
            file.file
        ));
    }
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
