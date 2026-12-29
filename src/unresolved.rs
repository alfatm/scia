//! The lines that may use a symbol and that the server knows nothing of: code behind an inactive `cfg`, in macro bodies,
//! in `quote!`, in the examples of the documentation, and in files of no crate.
//!
//! The text tells where the name may be used, and the server what it is there. Where it does not know, it has left a use
//! out of its list, or it would have to say so: the caller has to look.

use std::collections::BTreeSet;

use lspctl::SourcePosition;
use serde_json::{Value, json};

use crate::backend::Session;
use crate::navigation::{Spot, spots};
use crate::output::Failure;
use crate::pages::is_in;
use crate::projects::left_out_by_git;
use crate::resolve::Namesake;
use crate::rust_text::{Candidate, Used, candidates};
use crate::untyped::Untyped;

/// How many lines a warning shows.
const SHOWN: usize = 20;
/// What the warning says of the lines in downloaded sources and the like.
pub const FOREIGN: &str = "in files that git leaves out";
/// The code of the warning about them.
pub const UNRESOLVED: &str = "unresolved_uses";
const SHOWN_NAMESAKES: usize = 5;

/// How many lines the warning about each of `among` symbols shows at least.
pub fn shown_of_each(among: usize) -> usize {
    (SHOWN / among.max(1)).max(3)
}

/// Which of the lines a warning shows; the others it counts.
#[derive(Debug, Clone, Copy)]
pub struct Shown {
    pub lines: usize,
    /// Those of files that git leaves out are only counted, unless a path was asked for or all lines fit. Of a common name there are hundreds
    /// in downloaded sources, which hide an answer about several symbols, or one in numbers.
    foreign_counted: bool,
}

impl Shown {
    pub const USUAL: Self = Self {
        lines: SHOWN,
        foreign_counted: false,
    };

    /// For one of `among` symbols, when what is asked for are numbers or the uses themselves.
    pub fn of(among: usize, numbers: bool) -> Self {
        Self {
            lines: shown_of_each(among),
            foreign_counted: among > 1 || numbers,
        }
    }
}

#[derive(Default)]
pub struct Unresolved {
    /// First those of the project itself.
    pub lines: Vec<Line>,
    /// The files among theirs that git leaves out, such as downloaded sources.
    foreign: BTreeSet<String>,
    /// How many more there are outside of the path that was asked for, and how many of them git leaves out.
    outside: usize,
    foreign_outside: usize,
    /// Only the lines below a path were asked for.
    within: bool,
    /// Why there may be more.
    pub cut: Option<String>,
    /// How many places of plain code were left out.
    plain: usize,
    /// How many places in scripts were left out, where a value without a type may be used.
    untyped: usize,
    /// How many places the server knows as those of another symbol.
    others: usize,
    /// Those of them that are a namesake the caller has left out, with its path.
    namesakes: Vec<(Line, String)>,
    /// Whether the server's list is whole.
    whole: bool,
    /// When nothing is called so any longer: the places that the server takes for something else, and for what.
    pub others_there: Vec<(Candidate, Spot)>,
}

#[derive(Clone)]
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
    pub left_out: &'a [Namesake],
    /// It is no longer there.
    pub gone: bool,
}

impl Unresolved {
    pub fn untyped(found: Untyped) -> Self {
        Self {
            lines: found.lines,
            untyped: found.unasked,
            ..Self::default()
        }
    }

    /// Of all places but the one that is asked about and the listed ones.
    pub fn of(
        session: &mut Session,
        used: &Used,
        itself: (&str, SourcePosition),
        listed: &Listed,
    ) -> Result<Self, Failure> {
        let mut unresolved = Self::default();
        let mut places = match candidates(session, used) {
            Ok(places) => places,
            Err(reason) => {
                unresolved.cut = Some(format!("the sources were not searched: {reason}"));
                return Ok(unresolved);
            }
        };
        unresolved.whole = listed.whole;
        let is_listed: BTreeSet<_> = listed.spots.iter().map(at_spot).collect();
        places.retain(|place| place.at() != itself && !is_listed.contains(&place.place()));

        let is_defined = |file: &str, line: u32| {
            let mut defined = listed.defined.iter();
            defined.any(|(defined, at)| (defined.as_str(), *at) == (file, line))
        };

        // What the server leaves out: where it does not know the name, and where it does and has not listed it, as in a
        // file that belongs to two crates.
        let mut ask = |wanted: &[usize]| -> Result<(Vec<usize>, usize), Failure> {
            let at: Vec<_> = wanted.iter().map(|index| places[*index].at()).collect();
            let answers = session.definitions(&at);
            let left = answers.iter().filter(|answer| answer.is_none()).count();
            let mut out = Vec::new();
            let answers = answers.into_iter().zip(wanted);
            for (answer, index) in answers.filter_map(|(answer, index)| Some((answer?, index))) {
                let found = spots(session, &answer)?;
                let place = &places[*index];
                let on_line = is_listed.range((&*place.file, place.line, 0)..).next();
                let on_line = on_line
                    .is_some_and(|(file, line, _)| (*file, *line) == (&place.file, place.line));
                let shown = on_line || place.defines || is_defined(&place.file, place.line);
                let same = found
                    .iter()
                    .any(|spot| is_defined(&spot.file, spot.name.start.line));
                let unlisted = same && listed.whole && !shown;
                if found.is_empty() || unlisted {
                    out.push(*index);
                } else if !same {
                    unresolved.others += 1;
                    let there = found.first().filter(|_| listed.gone);
                    let there = there.map(|spot| (place.clone(), spot.clone()));
                    unresolved.others_there.extend(there);
                    let namesake = listed.left_out.iter().find(|namesake| {
                        let at = (&namesake.file, namesake.line);
                        found
                            .iter()
                            .any(|spot| (&spot.file, spot.name.start.line) == at)
                    });
                    let namesake = namesake.filter(|_| !place.defines);
                    let namesake =
                        namesake.map(|namesake| (Line::of(place), namesake.path.clone()));
                    unresolved.namesakes.extend(namesake);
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
        let (mut out, mut left) = ask(&doubtful)?;

        let not_loaded = out.iter().filter(|index| first.contains(index));
        let not_loaded: BTreeSet<&str> = not_loaded
            .map(|index| places[*index].file.as_str())
            .collect();
        let (doubtful, rest): (Vec<usize>, Vec<usize>) = rest
            .into_iter()
            .partition(|index| not_loaded.contains(&*places[*index].file));
        let (more, unasked) = ask(&doubtful)?;
        out.extend(more);
        left += unasked;
        if left > 0 {
            unresolved.cut = Some(format!(
                "{left} more places that hold the name were not looked into; `rg -w {}` finds them",
                used.name
            ));
        }
        let (more, left) = ask(&rest)?;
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
        if !unresolved.lines.is_empty() {
            let files = unresolved.lines.iter().map(|line| line.file.as_str());
            let files = files.collect();
            unresolved.foreign = left_out_by_git(session.root(), &files, session.time_left());
        }
        let foreign = &unresolved.foreign;
        unresolved
            .lines
            .sort_by_key(|line| foreign.contains(&line.file));
        Ok(unresolved)
    }

    /// What the server says of the places that are in no list of uses, when it was asked about each of them. An agent that
    /// is not told so searches the text again, and takes a line for a forgotten use. It is no proof: a file of two crates
    /// is asked about in one of them, and a name may mean something else on another platform.
    pub fn elsewhere(&self) -> Option<Value> {
        if !self.whole || self.cut.is_some() || self.plain > 0 {
            return None;
        }
        let namesake = |(line, path): &(Line, String)| json!({"file": line.file, "line": line.number, "path": path, "text": line.text});
        let shown: Vec<Value> = self
            .namesakes
            .iter()
            .take(SHOWN_NAMESAKES)
            .map(namesake)
            .collect();
        let mut elsewhere = json!({"total": self.others, "unknown": self.lines.len() + self.outside, "namesakes": shown});
        if self.namesakes.len() > SHOWN_NAMESAKES {
            elsewhere["namesakesTruncated"] = json!(true);
        }
        Some(elsewhere)
    }

    /// Whether some of the places were not looked into.
    pub fn is_cut(&self) -> bool {
        self.cut.is_some() || self.plain > 0 || self.untyped > 0
    }

    pub fn warn(&self, session: &mut Session, name: &str) {
        self.warn_with(session, name, Shown::USUAL);
    }

    /// Leaves the other lines to their count.
    pub fn keep_within(&mut self, path: &str) {
        let (inside, outside): (Vec<Line>, Vec<Line>) = std::mem::take(&mut self.lines)
            .into_iter()
            .partition(|line| is_in(path, &line.file));
        let foreign = outside
            .iter()
            .filter(|line| self.foreign.contains(&line.file));
        self.foreign_outside = foreign.count();
        self.outside = outside.len();
        self.lines = inside;
        self.within = true;
    }

    /// With the first of the lines; those in the examples of the documentation come after the code, and those of
    /// files that git leaves out last.
    pub fn warn_with(&self, session: &mut Session, name: &str, shown: Shown) {
        if self.lines.len() + self.outside > 0 {
            let message = self.message(name, shown);
            session.warn(UNRESOLVED, message);
        }
        self.warn_of_unasked(session);
    }

    fn message(&self, name: &str, shown: Shown) -> String {
        const REASON: &str = "and are in no list of uses, because the server does not know what it is there or has left them out";
        // Without the path those of files that git leaves out would only be counted again.
        let outside = if shown.foreign_counted && self.foreign_outside > 0 {
            format!(
                ", {} of them {FOREIGN}: `refs --all` for this symbol alone, without `--in` and `--count`, shows them",
                self.foreign_outside
            )
        } else {
            ": `refs` without `--in` shows them".to_owned()
        };
        if self.lines.is_empty() {
            return format!(
                "{} lines outside of the path hold `{name}` {REASON}{outside}",
                self.outside
            );
        }
        let (foreign, own): (Vec<&Line>, Vec<&Line>) = self
            .lines
            .iter()
            .partition(|line| self.foreign.contains(&line.file));
        let (code, examples): (Vec<&Line>, Vec<&Line>) = own
            .into_iter()
            .partition(|line| !line.text.starts_with("//"));
        let count = self.lines.len();
        // To count a few is longer than to list them.
        let foreign_shown =
            self.within || !shown.foreign_counted || count <= shown.lines.min(SHOWN);
        let advice = if foreign_shown {
            "`refs --all` lists them all"
        } else {
            "`refs --all` for this symbol alone, without `--count`, lists them all"
        };
        let advice = format!("{advice}, `refs --in PATH` those of one file or directory");
        let with_foreign: &[&Line] = if foreign_shown { &foreign } else { &[] };
        let listed = code.iter().chain(&examples).chain(with_foreign);
        let listed: Vec<&&Line> = listed.take(shown.lines).collect();
        let more = count - listed.len();
        let mut message = if listed.is_empty() {
            format!("{count} lines hold `{name}` {REASON}, all of them {FOREIGN}: {advice}")
        } else {
            let last = match foreign.len() {
                foreign if foreign > 0 && foreign_shown => {
                    format!(", {foreign} of them, the last, {FOREIGN}")
                }
                _ => String::new(),
            };
            format!("{count} lines hold `{name}` {REASON}{last}; look at each:")
        };
        for line in &listed {
            message.push_str(&format!("\n{}:{}  {}", line.file, line.number, line.text));
        }
        if more > 0 && !listed.is_empty() {
            let of_foreign = more.min(foreign.len());
            let of_examples = (more - of_foreign).min(examples.len());
            let kinds = [(of_examples, "in doc comments"), (of_foreign, FOREIGN)];
            let kinds = kinds.into_iter().filter(|(count, _)| *count > 0);
            let kinds: String = kinds
                .map(|(count, place)| format!(", {count} of them {place}"))
                .collect();
            message.push_str(&format!("\nand {more} more{kinds}: {advice}"));
        }
        if self.outside > 0 {
            message.push_str(&format!(
                "\nand {} outside of the path{outside}",
                self.outside
            ));
        }
        message
    }

    /// Tells of the places that the server was not asked about.
    pub fn warn_of_unasked(&self, session: &mut Session) {
        if let Some(cut) = &self.cut {
            session.warn("uses_not_searched", cut.clone());
        } else if self.plain > 0 {
            let message = format!(
                "the server was not asked about {} other places that hold the name; one of them may be a use that is not listed where the code does not compile or its file belongs to two crates",
                self.plain
            );
            session.warn("uses_not_searched", message);
        } else if self.untyped > 0 {
            let message = format!(
                "{} other places in scripts were not looked into, where the name may be used through a value without a type; `rg -w` finds them",
                self.untyped
            );
            session.warn("uses_not_searched", message);
        }
    }
}

impl Line {
    pub fn at(&self) -> (String, u32) {
        (self.file.clone(), self.number)
    }

    pub fn of(place: &Candidate) -> Self {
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
