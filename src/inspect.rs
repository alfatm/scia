//! One symbol with everything asked about it: resolved once, each part with its own status.

use serde_json::{Value, json};

use crate::backend::Session;
use crate::commands::{definition_text, symbol_item};
use crate::navigation::{Occurrence, Part, Refs, Scope, diagnostics, refs};
use crate::output::{Completeness, Failure, Meta};
use crate::pages::{Known, Page};
use crate::resolve::Target;

/// The diagnostics command's own default.
const MAX_DIAGNOSTICS: usize = 50;

pub fn inspect(
    session: &mut Session,
    target: Target,
    with_source: bool,
    uses: Option<Refs>,
    with_diagnostics: bool,
) -> (Value, Meta) {
    let mut result = json!({"target": described(&target)});
    let mut whole = Whole::default();
    if with_source {
        let source = definition_text(&target).map(|text| {
            let lines: Vec<&str> = text.split_inclusive('\n').collect();
            let count = lines.len();
            let page = Page::told(&(0..count), Known::of(&lines), Some(count), false);
            json!({"source": text, "page": page, "status": "ok"})
        });
        result["source"] = source.unwrap_or_else(|failure| whole.failed(&failure));
    }
    if let Some(options) = uses {
        let part = Occurrence::of(&target).and_then(|place| refs(session, &place, &options));
        result["refs"] = whole.part(part);
    }
    if with_diagnostics {
        let part = diagnostics(session, &Scope::Symbol(target), MAX_DIAGNOSTICS);
        result["diagnostics"] = whole.part(part);
    }
    let mut meta = session.meta(whole.completeness);
    if let Some(reason) = whole.truncated {
        meta.truncate(reason);
    }
    (result, meta)
}

fn described(target: &Target) -> Value {
    let mut item = symbol_item(&target.file, &target.symbol);
    item["file"] = json!(target.file.file);
    if let Some(detail) = &target.symbol.detail {
        item["detail"] = json!(detail);
    }
    if let Some(locator) = &target.locator {
        item["locator"] = json!(locator);
    }
    item
}

/// What the parts add up to: the answer is as good as its worst part.
struct Whole {
    completeness: Completeness,
    truncated: Option<&'static str>,
}

impl Default for Whole {
    fn default() -> Self {
        Self {
            completeness: Completeness::Complete,
            truncated: None,
        }
    }
}

impl Whole {
    fn part(&mut self, part: Result<Part, Failure>) -> Value {
        let part = match part {
            Ok(part) => part,
            Err(failure) => return self.failed(&failure),
        };
        self.completeness = match (self.completeness, part.completeness()) {
            (Completeness::Partial, _) | (_, Completeness::Partial) => Completeness::Partial,
            (Completeness::Unknown, _) | (_, Completeness::Unknown) => Completeness::Unknown,
            _ => Completeness::Complete,
        };
        self.truncated = self.truncated.or(part.truncated);
        let (status, reason) = part.status();
        let mut value = part.result;
        value["status"] = json!(status);
        if let Some(reason) = reason {
            value["reason"] = json!(reason);
        }
        value
    }

    fn failed(&mut self, failure: &Failure) -> Value {
        self.completeness = Completeness::Partial;
        json!({"status": status_of(failure), "reason": failure.code})
    }
}

fn status_of(failure: &Failure) -> &'static str {
    match failure.code {
        "source_changed" => "stale",
        "capability_unavailable" => "unsupported",
        _ => "unavailable",
    }
}
