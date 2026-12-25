//! The lines that may use a symbol and that the server knows nothing of: code behind an inactive `cfg`, in macro bodies,
//! in `quote!`, in the examples of the documentation, and in files of no crate.
//!
//! The text tells where the name may be used, and the server what it is there. Where it does not know, it has left a use
//! out of its list, or it would have to say so: the caller has to look.

use std::collections::BTreeSet;
use std::time::Duration;

use lspctl::SourcePosition;

use crate::backend::Session;
use crate::navigation::{Spot, spots};
use crate::output::Failure;
use crate::rust_text::{Candidate, Used, candidates};

/// How many places the server is asked about where it may know nothing. Each is a question of its own.
const MAX_ASKED: usize = 2000;
/// How long it is asked about the other places: it says nothing there only where the code does not compile.
pub const PLAIN: Duration = Duration::from_secs(5);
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

/// What the caller of `Unresolved::of` has found out.
pub struct Listed<'a> {
    pub spots: &'a [Spot],
    /// Whether that is all the server knows.
    pub whole: bool,
    /// Where it is defined: the file and the line.
    pub defined: Vec<(String, u32)>,
}

impl Unresolved {
    /// Of all places but the one that is asked about and the listed ones. The server is asked about plain code for that
    /// long.
    pub fn of(
        session: &mut Session,
        used: &Used,
        itself: (&str, SourcePosition),
        listed: &Listed,
        plain: Duration,
    ) -> Result<Self, Failure> {
        let mut unresolved = Self::default();
        let mut places = match candidates(session, used) {
            Ok(places) => places,
            Err(reason) => {
                unresolved.cut = Some(format!("the sources were not searched: {reason}"));
                return Ok(unresolved);
            }
        };
        let is_listed: BTreeSet<_> = listed.spots.iter().map(at_spot).collect();
        places.retain(|place| {
            let defines = listed
                .defined
                .iter()
                .any(|(file, line)| (file, *line) == (&place.file, place.line));
            place.at() != itself && !defines && !is_listed.contains(&place.place())
        });

        // What the server leaves out: where it does not know the name, and where it does and has not listed it, as in a
        // file that belongs to two crates.
        let mut ask = |wanted: &[usize], time| -> Result<(Vec<usize>, usize), Failure> {
            let at: Vec<_> = wanted.iter().map(|index| places[*index].at()).collect();
            let answers = session.definitions(&at, time);
            let left = wanted.len() - answers.len();
            let mut out = Vec::new();
            for (index, answer) in wanted.iter().zip(answers) {
                let found = spots(session, &answer)?;
                let same = found.iter().any(|spot| {
                    let place = (&spot.file, spot.name.start.line);
                    listed
                        .defined
                        .iter()
                        .any(|(file, line)| (file, *line) == place)
                });
                let place = &places[*index];
                let on_line = is_listed.range((&*place.file, place.line, 0)..);
                let on_line = on_line
                    .take(1)
                    .any(|(file, line, _)| (*file, *line) == (&place.file, place.line));
                let unlisted = same && listed.whole && !place.defines && !on_line;
                if found.is_empty() || unlisted {
                    out.push(*index);
                }
            }
            Ok((out, left))
        };
        // The first of a file tells whether the server has loaded it, and a listed one shows that it has.
        let mut seen: BTreeSet<&str> = listed.spots.iter().map(|spot| spot.file.as_str()).collect();
        let mut first = BTreeSet::new();
        for (index, place) in places.iter().enumerate() {
            let new = seen.insert(&place.file);
            first.extend(new.then_some(index));
        }
        let (doubtful, rest): (Vec<usize>, Vec<usize>) =
            (0..places.len()).partition(|index| first.contains(index) || places[*index].doubtful);
        let some = &doubtful[..doubtful.len().min(MAX_ASKED)];
        let (mut out, mut left) = ask(some, Duration::MAX)?;
        left += doubtful.len() - some.len();

        let not_loaded = out.iter().filter(|index| first.contains(index));
        let not_loaded: BTreeSet<&str> = not_loaded
            .map(|index| places[*index].file.as_str())
            .collect();
        let (doubtful, rest): (Vec<usize>, Vec<usize>) = rest
            .into_iter()
            .partition(|index| not_loaded.contains(&*places[*index].file));
        let some = &doubtful[..doubtful.len().min(MAX_ASKED)];
        let (more, unasked) = ask(some, Duration::MAX)?;
        out.extend(more);
        left += unasked + doubtful.len() - some.len();
        if left > 0 {
            unresolved.cut = Some(format!(
                "{left} more places that hold the name were not looked into; `rg -w {}` finds them",
                used.name
            ));
        }
        let (more, left) = ask(&rest, plain)?;
        out.extend(more);
        unresolved.plain = left;
        out.sort_unstable();
        let lines = out.into_iter().map(|index| Line::of(&places[index]));
        unresolved.lines = lines.collect();
        // A line may hold the name twice.
        let same = |next: &mut Line, line: &mut Line| {
            (&next.file, next.number) == (&line.file, line.number)
        };
        unresolved.lines.dedup_by(same);
        Ok(unresolved)
    }

    pub fn warn(&self, session: &mut Session, name: &str) {
        if !self.lines.is_empty() {
            let mut message = format!(
                "{} lines hold `{name}` and are in no list of uses, because the server does not know what it is there or has left them out; look at each:",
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
                "the server was not asked about {} other places that hold the name; one of them may be a use that is not listed where the code does not compile or its file belongs to two crates",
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
            text: place.text.clone(),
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

    fn place(&self) -> (&str, u32, u32) {
        (&self.file, self.line, self.column)
    }
}

/// Behind a wide character the columns differ, and the server is asked once more than it had to be.
fn at_spot(spot: &Spot) -> (&str, u32, u32) {
    let start = spot.name.start;
    (&spot.file, start.line, start.character)
}
