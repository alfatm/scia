//! Who calls a function, or what it calls, over several levels.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::rc::Rc;

use lspctl::Evidence;
use serde_json::{Value, json};

use crate::backend::{Answer, Session, SourceFile};
use crate::navigation::{
    Everywhere, Found, Items, Location, Occurrence, PAGE, Part, Spot, add, lsp_range, malformed,
    place,
};
use crate::output::{Completeness, Exit, Failure};
use crate::pages::{Known, Page};
use crate::projects::{PROJECTS_NOT_SEARCHED, is_rust, named};
use crate::resolve::MAX_FILES;
use crate::symbols::SymbolKind;

/// Each is a round trip, and a server may take long over one.
const MAX_QUESTIONS: usize = 100;
const MAX_LINES: usize = 20;

pub struct Calls {
    pub outgoing: bool,
    pub depth: u8,
    pub page: Page,
}

/// A function as the server names it. The item goes back to the server unchanged in the next question.
struct Called {
    item: Value,
    name: String,
    kind: SymbolKind,
    spot: Spot,
    /// Where it is called, or calls: line and character of start and end, from 0. The calls of a chain, as in
    /// `a.f().f()`, may have one start.
    places: BTreeSet<[(u32, u32); 2]>,
}

/// A function whose calls are still to be asked for.
struct Node {
    item: Value,
    /// Its item holds places in this text.
    file: Rc<SourceFile>,
    path: String,
    depth: u8,
}

impl Calls {
    pub fn of(&self, session: &mut Session, target: &Occurrence) -> Result<Part, Failure> {
        // First, because it lets the server load the projects that may hold a caller.
        let mut uses = self.uses(session, target)?;
        let mut searched = uses.as_mut().and_then(|uses| uses.searched.take());
        if let Some(searched) = &mut searched {
            // The callers are a question of its own, which the server answers from one project.
            searched["whole"] = json!(false);
        }
        let answer = target.ask(session, lspctl::Backend::call_hierarchy)?;
        let roots = functions(session, &answer.result.result, None)?;
        if roots.is_empty() {
            return Err(no_function(&answer));
        }
        let mut symbol = target.path.clone();
        let mut part = Part::new(Value::Null, Completeness::Unknown, &answer);

        let mut seen = BTreeSet::new();
        let mut waiting = VecDeque::new();
        let mut unfollowed = 0;
        // Only read, not listed: what was asked about is no part of the answer.
        let mut asked_about = Items::default();
        asked_about.open(session, &spots(&roots));
        for root in roots {
            seen.insert(root.key());
            let found = asked_about.add(session, &answer.result.evidence, &root.spot);
            let (path, _) = root.described(found.as_ref());
            let path = symbol.get_or_insert(path).clone();
            match root.node(found.as_ref(), path, 0) {
                Some(node) => waiting.push_back(node),
                None => unfollowed += 1,
            }
        }
        part.take_state(&asked_about);

        let most = self.page.most();
        let mut items = Items::default();
        let mut all_opened = true;
        let mut questions = 0;
        while let Some(node) = waiting.pop_front() {
            part.truncated = if items.items.len() == most {
                Some("limit")
            } else if questions == MAX_QUESTIONS {
                Some("question_limit")
            } else if questions > 0 && !session.has_time() {
                Some("time_limit")
            } else {
                None
            };
            if part.truncated.is_some() {
                break;
            }
            let answer = session.patiently(|session| self.ask(session, &node));
            let answer = match answer {
                // What was found before is worth having.
                Err(failure) if failure.code == "timeout" && questions > 0 => {
                    part.truncated = Some("time_limit");
                    break;
                }
                answer => answer?,
            };
            questions += 1;
            part.take_gap(&answer);
            let evidence = &answer.result.evidence;
            let mut found = functions(session, &answer.result.result, Some(self.end()))?;
            if found.len() > most - items.items.len() {
                found.truncate(most - items.items.len());
                part.truncated = Some("limit");
            }
            items.next_answer();
            all_opened &= items.open(session, &spots(&found));
            for called in found {
                let next = list(session, &mut items, evidence, &node, &called);
                let new = seen.insert(called.key());
                if !new || called.spot.external || node.depth + 1 == self.depth {
                    continue;
                }
                match next {
                    Some(next) => waiting.push_back(next),
                    None => unfollowed += 1,
                }
            }
            if part.truncated.is_some() {
                break;
            }
        }
        if items.items.is_empty() && unfollowed > 0 {
            // An empty list would say that there are no calls.
            return Err(out_of_reach());
        }
        part.take_state(&items);
        if !all_opened {
            let message = format!(
                "functions outside the first {MAX_FILES} files have the server's short name for their path"
            );
            session.warn("paths_limited", message);
            part.lacks("paths_limited");
        }
        if unfollowed > 0 {
            let message = format!(
                "the calls of {unfollowed} functions were not looked up, because a macro writes them, or their files changed, could not be read, or are not among the first {MAX_FILES}"
            );
            session.warn("calls_not_followed", message);
            part.lacks("calls_not_followed");
        }
        if let Some(uses) = uses.filter(|_| part.truncated.is_none()) {
            let named = unlisted(session, target, &uses, &items, &mut part);
            if !named && questions > 1 {
                let message = "callers of callers are looked for only in the project of each: ask `scia calls` about one to compare with its uses";
                session.warn("callers_missing", message.to_owned());
                part.lacks("callers_missing");
            }
        }
        let more = part.truncated == Some("limit");
        let count = items.items.len();
        let skipped = self.page.skipped();
        let reached = count > skipped && count >= self.page.least();
        if part.truncated == Some("time_limit") && !reached {
            return Err(too_late());
        }
        let places: Vec<_> = items.items.iter().map(listed_at).collect();
        self.page.check(&places)?;
        // The page before was full, and nobody knew then whether the functions still to be asked about call any.
        let range = if skipped > 0 && skipped == count {
            count..count
        } else {
            self.page.range(count, more)?
        };
        let total = part.truncated.is_none().then_some(count);
        let cut = more || range.end < count;
        let page = Page::told(&range, Known::of(&places), total, cut);
        if cut {
            part.truncated = Some("limit");
        }
        let items: Vec<Value> = items.items.drain(range).collect();
        // The first page has told it.
        if self.page.is_first() && !self.outgoing && is_rust(&target.file.file) {
            // Among the references there are calls that this list leaves out too, and the server knows them.
            let listed = target.ask_everywhere(session, true, |backend, file, at| {
                backend.references(file, at, false, PAGE)
            })?;
            let unresolved = target.unresolved(session, &listed)?;
            unresolved.warn(session, target.name());
        }
        let direction = if self.outgoing {
            "outgoing"
        } else {
            "incoming"
        };
        part.result =
            json!({"symbol": symbol, "direction": direction, "items": items, "page": page});
        let searched =
            searched.filter(|searched| self.page.is_first() && searched["components"].is_object());
        add(&mut part.result, "searched", searched);
        Ok(part)
    }

    /// The references to a function whose callers are asked for. `None` for Rust, where the server lists all callers it
    /// knows, and when the server cannot tell them.
    fn uses(
        &self,
        session: &mut Session,
        target: &Occurrence,
    ) -> Result<Option<Everywhere>, Failure> {
        if self.outgoing || is_rust(&target.file.file) {
            return Ok(None);
        }
        let uses = target.ask_everywhere(session, true, |backend, file, at| {
            backend.references(file, at, false, PAGE)
        });
        match uses {
            Err(failure) if failure.code == "capability_unavailable" => Ok(None),
            uses => uses.map(Some),
        }
    }

    fn end(&self) -> &'static str {
        if self.outgoing { "to" } else { "from" }
    }

    fn ask(&self, session: &mut Session, node: &Node) -> Result<Answer, Failure> {
        let file = Path::new(&node.file.file);
        let answer = session.query(|backend| {
            if self.outgoing {
                backend.outgoing_calls(file, &node.item)
            } else {
                backend.incoming_calls(file, &node.item)
            }
        })?;
        // Else the item names whatever stands there now.
        session.require_same_bytes(&node.file, &answer.result.evidence)?;
        Ok(answer)
    }
}

impl Called {
    /// Two functions that one macro writes may have the same place.
    fn key(&self) -> (String, u32, u32, String) {
        let start = self.spot.name.start;
        let file = self.spot.file.clone();
        (file, start.line, start.character, self.name.clone())
    }

    /// The path and the kind: those of the definition when it is known, else the server's.
    fn described(&self, found: Option<&Found>) -> (String, SymbolKind) {
        let definition = found
            .filter(|found| found.file_with(&self.name).is_some())
            .and_then(Found::definition);
        definition.map_or_else(
            || (self.name.clone(), self.kind),
            |(_, symbol)| (symbol.qualified(), symbol.kind),
        )
    }

    /// What is needed to go on from there; `None` when its item does not stand for the function of that name.
    fn node(&self, found: Option<&Found>, path: String, depth: u8) -> Option<Node> {
        let file = found?.file_with(&self.name)?;
        Some(Node {
            item: self.item.clone(),
            file: Rc::clone(file),
            path,
            depth,
        })
    }
}

/// tsserver looks for callers only in the project of the function, and does not say so. The references come from all
/// projects, so a file that only they name may hold a caller. Whether there is one.
fn unlisted(
    session: &mut Session,
    target: &Occurrence,
    uses: &Everywhere,
    items: &Items,
    part: &mut Part,
) -> bool {
    if uses.unsearched.is_some() || !uses.whole_page() {
        part.lacks(PROJECTS_NOT_SEARCHED);
    }
    let mut files = uses.files();
    files.remove(&target.file.file);
    files.retain(|file| items.items.iter().all(|item| item["file"] != **file));
    if files.is_empty() {
        return false;
    }
    let named = named(&files.into_iter().collect::<Vec<_>>());
    let message = format!(
        "the server lists no caller in {named}, which use the function too: it may look only in the project of the function; `scia refs` lists the uses in all"
    );
    session.warn("callers_missing", message);
    part.lacks("callers_missing");
    true
}

fn spots(found: &[Called]) -> Vec<Spot> {
    found.iter().map(|called| called.spot.clone()).collect()
}

/// Reads the functions of an answer in the order of their places, each once. `end` is the field that holds them.
fn functions(session: &Session, result: &Value, end: Option<&str>) -> Result<Vec<Called>, Failure> {
    // Asks the disk, so once for each file.
    let mut places = BTreeMap::new();
    let mut found: BTreeMap<_, Called> = BTreeMap::new();
    for entry in result.as_array().into_iter().flatten() {
        let item = end.map_or(entry, |end| &entry[end]);
        let mut called = called(item, |uri| {
            let place = places
                .entry(uri.to_owned())
                .or_insert_with(|| place(session, uri));
            place.clone()
        })?;
        for range in entry["fromRanges"].as_array().into_iter().flatten() {
            let range = lsp_range(range)?;
            let at = [range.start, range.end].map(|at| (at.line, at.character));
            called.places.insert(at);
        }
        found
            .entry(called.key())
            .and_modify(|known| known.places.extend(&called.places))
            .or_insert(called);
    }
    Ok(found.into_values().collect())
}

fn called(item: &Value, place: impl FnOnce(&str) -> (String, bool)) -> Result<Called, Failure> {
    let field = |name: &str| item[name].as_str().map(str::to_owned);
    let unreadable = || malformed("a function in a call hierarchy");
    let kind = item["kind"].as_u64().and_then(SymbolKind::from_lsp);
    let location = Location {
        uri: field("uri").ok_or_else(unreadable)?,
        name: lsp_range(&item["selectionRange"])?,
        end: lsp_range(&item["range"])?.end,
    };
    Ok(Called {
        name: field("name").ok_or_else(unreadable)?,
        kind: kind.ok_or_else(unreadable)?,
        spot: Spot::new(place(&location.uri), &location),
        item: item.clone(),
        places: BTreeSet::new(),
    })
}

/// Adds the item, and gives what is needed to go on from there.
fn list(
    session: &mut Session,
    items: &mut Items,
    evidence: &Evidence,
    node: &Node,
    called: &Called,
) -> Option<Node> {
    let found = items.add(session, evidence, &called.spot);
    let another = found.as_ref().is_some_and(|found| {
        found.definition().is_some() && found.file_with(&called.name).is_none()
    });
    if another {
        // The file changed before it was opened, and another function has taken the place.
        items.mark_stale();
    }
    let (path, kind) = called.described(found.as_ref());
    let mut lines: Vec<u64> = called
        .places
        .iter()
        .map(|at| u64::from(at[0].0) + 1)
        .collect();
    lines.dedup();
    if lines.len() > MAX_LINES {
        lines.truncate(MAX_LINES);
        items.set("callLinesTruncated", json!(true));
    }
    items.set("path", json!(path));
    items.set("kind", json!(kind));
    items.set("depth", json!(node.depth + 1));
    if node.depth > 0 {
        items.set("via", json!(node.path));
    }
    items.set("calls", json!(called.places.len()));
    items.set("callLines", json!(lines));
    called.node(found.as_ref(), path, node.depth + 1)
}

/// What tells an item of the answer from the others.
fn listed_at(item: &Value) -> [String; 4] {
    ["file", "line", "path", "via"].map(|field| item[field].to_string())
}

/// An end of the list there would be taken for the end of the calls.
fn too_late() -> Failure {
    let message = "the time was over before the calls of this page were reached: ask again with a longer --timeout, such as 2m";
    let mut failure = Failure::new("timeout", Exit::Unavailable, message);
    failure.retry = "safe";
    failure
}

fn no_function(answer: &Answer) -> Failure {
    answer.gap.as_ref().map_or_else(
        || {
            let message = "the language server knows no function there; `scia refs` lists the uses of any symbol";
            Failure::new("not_a_function", Exit::Resolution, message)
        },
        |gap| gap.refusal(),
    )
}

fn out_of_reach() -> Failure {
    let message = "the calls of a function outside the workspace, or one that a macro names, cannot be looked up; `scia refs` lists the uses";
    Failure::new("function_out_of_reach", Exit::Resolution, message)
}
