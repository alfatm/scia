//! The lines that may use a symbol and that the server knows nothing of: code behind an inactive `cfg`, in macro bodies,
//! in `quote!`, in the examples of the documentation, and in files of no crate.
//!
//! The text tells where the name may be used, and the server what it is there. Where it does not know, it has left a use
//! out of its list, or it would have to say so: the caller has to look.

use std::collections::BTreeSet;
use std::time::Duration;

use lspctl::SourcePosition;

use crate::backend::Session;
use crate::navigation::{MAX_LINE_CHARACTERS, Spot};
use crate::rust_text::{Candidate, Used, candidates};

/// How many places the server is asked about where it may know nothing. Each is a question of its own.
const MAX_ASKED: usize = 2000;
/// How long it is asked about the other places: it says nothing there only where the code does not compile.
const PLAIN: Duration = Duration::from_secs(5);
/// How many lines a warning shows.
const SHOWN: usize = 20;

#[derive(Default)]
pub struct Unresolved {
    pub lines: Vec<Line>,
    /// Why there may be more.
    pub cut: Option<String>,
    /// How many places of plain code were left out.
    plain: usize,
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
        // The first of a file tells whether the server has loaded it, and a listed one shows that it has.
        let mut seen: BTreeSet<&str> = known.iter().map(|spot| spot.file.as_str()).collect();
        let (doubtful, plain): (Vec<usize>, Vec<usize>) = (0..places.len()).partition(|index| {
            let first = seen.insert(&places[*index].file);
            first || places[*index].doubtful
        });
        let mut ask = |wanted: &[usize], time| {
            let at: Vec<_> = wanted.iter().map(|index| places[*index].at()).collect();
            let answers = session.know(&at, time);
            let left = wanted.len() - answers.len();
            let unknown = wanted.iter().zip(answers).filter(|(_, known)| !known);
            (unknown.map(|(index, _)| *index).collect(), left)
        };
        let some = &doubtful[..doubtful.len().min(MAX_ASKED)];
        let (mut unknown, left): (BTreeSet<usize>, _) = ask(some, Duration::MAX);
        let left = left + doubtful.len() - some.len();
        if left > 0 {
            unresolved.cut = Some(format!(
                "{left} more places that hold the name were not looked into; `rg -w {}` finds them",
                used.name
            ));
        }
        let (more, left) = ask(&plain, PLAIN);
        unknown.extend(more);
        unresolved.plain = left;
        let lines = unknown.into_iter().map(|index| Line::of(&places[index]));
        unresolved.lines = lines.collect();
        // A line may hold the name twice.
        let same = |next: &mut Line, line: &mut Line| {
            (&next.file, next.number) == (&line.file, line.number)
        };
        unresolved.lines.dedup_by(same);
        unresolved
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
        } else if self.plain > 0 {
            let message = format!(
                "the server was not asked about {} other places that hold the name; one of them may be a use only where the code does not compile",
                self.plain
            );
            session.warn("uses_not_searched", message);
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
