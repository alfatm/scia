//! The lines that may use a symbol and that the server knows nothing of: code behind an inactive `cfg`, in macro bodies,
//! in `quote!`, in the examples of the documentation, and in files of no crate.
//!
//! The text tells where the name may be used, and the server what it is there. Where it does not know, it has left a use
//! out of its list, or it would have to say so: the caller has to look.

use std::collections::BTreeSet;

use lspctl::SourcePosition;

use crate::backend::Session;
use crate::navigation::{MAX_LINE_CHARACTERS, Spot};
use crate::rust_text::{Candidate, Used, candidates};

/// How many places the server is asked about. Each is a question of its own.
const MAX_ASKED: usize = 2000;
/// How many lines a warning shows.
const SHOWN: usize = 20;

#[derive(Default)]
pub struct Unresolved {
    pub lines: Vec<Line>,
    /// Why there may be more.
    pub cut: Option<String>,
}

pub struct Line {
    pub file: String,
    /// From 1.
    pub number: u32,
    pub text: String,
}

impl Unresolved {
    /// Of all places but the one that is asked about and the known ones.
    pub fn of(
        session: &mut Session,
        used: &Used,
        itself: (&str, SourcePosition),
        known: &[Spot],
    ) -> Self {
        let mut unresolved = Self::default();
        let mut places = match candidates(session, used) {
            Ok(places) => places,
            Err(reason) => {
                unresolved.cut = Some(format!("the sources were not searched: {reason}"));
                return unresolved;
            }
        };
        places.retain(|place| place.at() != itself && !known.iter().any(|spot| place.is(spot)));
        // Where the server lists a use or knows one place, it has loaded the file, and knows the rest of its plain code.
        let mut loaded: BTreeSet<&str> = known.iter().map(|spot| spot.file.as_str()).collect();
        let mut first = Vec::new();
        for place in places.iter().filter(|place| !place.unsure) {
            let new = loaded.insert(&place.file);
            if new {
                first.push(place);
            }
        }
        let first = unresolved.ask(session, &first, used.name);
        let not_loaded: BTreeSet<&str> = first.iter().map(|place| place.file.as_str()).collect();
        let doubtful = |place: &&Candidate| place.unsure || not_loaded.contains(&*place.file);
        let doubtful: Vec<&Candidate> = places.iter().filter(doubtful).collect();
        let unknown = unresolved.ask(session, &doubtful, used.name);
        unresolved.lines = unknown.into_iter().map(Line::of).collect();
        // A line may hold the name twice.
        let same = |next: &mut Line, line: &mut Line| {
            (&next.file, next.number) == (&line.file, line.number)
        };
        unresolved.lines.dedup_by(same);
        unresolved
    }

    /// Those of the places of which the server does not know what stands there.
    fn ask<'a>(
        &mut self,
        session: &mut Session,
        places: &[&'a Candidate],
        name: &str,
    ) -> Vec<&'a Candidate> {
        let wanted = places.iter().take(MAX_ASKED).map(|place| place.at());
        let known = session.know(&wanted.collect::<Vec<_>>());
        let rest = places.len() - known.len();
        if rest > 0 {
            self.cut = Some(format!(
                "{rest} more places that hold the name were not looked into; `rg -w {name}` finds them"
            ));
        }
        let unknown = places.iter().zip(known).filter(|(_, known)| !known);
        unknown.map(|(place, _)| *place).collect()
    }

    pub fn warn(&self, session: &mut Session, name: &str) {
        if !self.lines.is_empty() {
            let mut message = format!(
                "the server does not know what `{name}` is on {} lines, so they are in no list of uses; look at each:",
                self.lines.len()
            );
            for line in self.lines.iter().take(SHOWN) {
                message.push_str(&format!("\n{}:{}  {}", line.file, line.number, line.text));
            }
            let more = self.lines.len().saturating_sub(SHOWN);
            if more > 0 {
                message.push_str(&format!("\nand {more} more: `rg -w {name}`"));
            }
            session.warn("unresolved_uses", message);
        }
        if let Some(cut) = &self.cut {
            session.warn("uses_not_searched", cut.clone());
        }
    }
}

impl Line {
    fn of(place: &Candidate) -> Self {
        Self {
            file: place.file.clone(),
            number: place.line + 1,
            text: place.text.chars().take(MAX_LINE_CHARACTERS).collect(),
        }
    }
}

impl Candidate {
    fn at(&self) -> (&str, SourcePosition) {
        let at = SourcePosition {
            line: self.line,
            column: self.column,
        };
        (&self.file, at)
    }

    fn is(&self, spot: &Spot) -> bool {
        let start = spot.name.start;
        // Behind a wide character the columns differ, and the server is asked once more than it had to be.
        (self.line, self.column) == (start.line, start.character) && self.file == spot.file
    }
}
