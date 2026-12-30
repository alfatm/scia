//! What `scia mcp` has spared the agents of this machine, as an estimate that its user can check, and `scia gain`, which
//! tells it.
//!
//! What an agent would have read without scia nobody knows. So this counts what a text search for the name would have
//! given it, and takes off the answers of scia and its own descriptions. Nothing leaves the machine.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::AddAssign;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::Answer;
use crate::output::{Exit, Failure, Meta};
use crate::projects::{main_repository, size_of_text_search};

/// The usual estimate for English and code.
const BYTES_OF_A_TOKEN: i64 = 4;

/// The most matches that a name has in the benchmarks, where the runs saved more than these. Beyond it nothing is measured.
const MOST_OF_A_SEARCH: u64 = 250_000;

/// A client that closes the server waits for the last count.
const SEARCH_TIME: Duration = Duration::from_secs(3);
const LOCK_TRIES: u32 = 50;
const LOCK_PAUSE: Duration = Duration::from_millis(20);

/// How many projects an answer names.
const PROJECTS: usize = 20;

/// Bytes, but for the first and the last.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
// What a later scia has counted must not get lost here.
#[serde(deny_unknown_fields)]
struct Count {
    /// Answered questions about one name.
    questions: u64,
    /// What a text search for their names gives.
    search: u64,
    /// What scia has answered, refusals too.
    answers: u64,
    /// The instructions of the server and the descriptions of its tools.
    descriptions: u64,
    /// Places that look like a use, of which the language server says that they are of another symbol.
    others: u64,
}

impl Count {
    fn saved(&self) -> i64 {
        let signed = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
        signed(self.search)
            .saturating_sub(signed(self.answers))
            .saturating_sub(signed(self.descriptions))
    }
}

impl AddAssign for Count {
    fn add_assign(&mut self, more: Self) {
        for (own, more) in [
            (&mut self.questions, more.questions),
            (&mut self.search, more.search),
            (&mut self.answers, more.answers),
            (&mut self.descriptions, more.descriptions),
            (&mut self.others, more.others),
        ] {
            *own = own.saturating_add(more);
        }
    }
}

/// By the day since 1970 in UTC, then by the project's directory.
type Days = BTreeMap<u64, BTreeMap<String, Count>>;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    days: Days,
}

/// What one question about a name brought.
pub struct Question<'a> {
    pub name: &'a str,
    /// The file or directory that the uses were asked for in.
    pub scope: Option<&'a str>,
    /// Only how many each file has.
    pub count: bool,
    pub answered: bool,
    pub answer: usize,
    pub others: u64,
}

/// What one client of `scia mcp` has been given.
#[derive(Default)]
pub struct Session {
    /// Whether the client loads the description of a tool only when the model has looked it up.
    pub searches_tools: AtomicBool,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// An agent that asks twice about a name of a workspace would not have searched twice.
    names: HashMap<(PathBuf, String), Known>,
    described: BTreeSet<String>,
}

/// What was counted for a name.
#[derive(Default)]
struct Known {
    search: u64,
    others: u64,
    asked: BTreeSet<(Option<String>, bool)>,
}

impl Session {
    /// A description that the client has now read, once in a session.
    pub fn described(&self, root: &Path, what: &str, size: usize) -> Result<(), String> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let is_new = seen.described.insert(what.to_owned());
        drop(seen);
        if !is_new {
            return Ok(());
        }
        let count = Count {
            descriptions: size as u64,
            ..Count::default()
        };
        add(root, count)
    }

    pub fn asked(&self, root: &Path, question: &Question) -> Result<(), String> {
        let mut count = Count {
            answers: question.answer as u64,
            ..Count::default()
        };
        if !question.answered {
            return add(root, count);
        }
        count.questions = 1;
        let asked = (question.scope.map(str::to_owned), question.count);
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let is_new = seen.known(root, question).asked.insert(asked);
        drop(seen);
        let search = if is_new {
            let (name, scope) = (question.name, question.scope);
            size_of_text_search(
                root,
                name,
                scope,
                question.count,
                MOST_OF_A_SEARCH,
                SEARCH_TIME,
            )
        } else {
            Ok(0)
        };
        // Without the search the answer has cost its tokens all the same.
        let found = search.as_ref().copied().unwrap_or_default();
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let known = seen.known(root, question);
        count.search = found.saturating_sub(known.search);
        count.others = question.others.saturating_sub(known.others);
        known.search = known.search.max(found);
        known.others = known.others.max(question.others);
        drop(seen);
        add(root, count)?;
        search.map(|_| ())
    }
}

impl Seen {
    fn known(&mut self, root: &Path, question: &Question) -> &mut Known {
        let key = (root.to_owned(), question.name.to_owned());
        self.names.entry(key).or_default()
    }
}

fn add(root: &Path, count: Count) -> Result<(), String> {
    let project = main_repository(root, SEARCH_TIME);
    add_in(&directory()?, &project.to_string_lossy(), count)
}

fn add_in(directory: &Path, project: &str, count: Count) -> Result<(), String> {
    let failed = |error: io::Error| format!("cannot count in {}: {error}", directory.display());
    fs::create_dir_all(directory).map_err(failed)?;
    // Each session has a server of its own, and all write the same file.
    let lock = File::create(directory.join("gain.lock")).map_err(failed)?;
    // Not for ever: the server has to end when its client does.
    let mut held = lock.try_lock().is_err();
    for _ in 0..LOCK_TRIES {
        if !held {
            break;
        }
        std::thread::sleep(LOCK_PAUSE);
        held = lock.try_lock().is_err();
    }
    if held {
        let place = directory.display();
        return Err(format!("cannot count in {place}: another scia holds it"));
    }
    let file = directory.join("gain.json");
    // One that cannot be read is left as it is.
    let mut record = read(&file)?;
    let day = record.days.entry(today()).or_default();
    *day.entry(project.to_owned()).or_default() += count;
    let text = serde_json::to_string(&record).map_err(|error| error.to_string())?;
    // Under the lock nobody else has this name.
    let new = directory.join("gain.json.new");
    let written = File::create(&new).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    });
    written
        .and_then(|()| fs::rename(&new, &file))
        .map_err(failed)
}

fn read(file: &Path) -> Result<Record, String> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Record::default()),
        Err(error) => return Err(format!("cannot read {}: {error}", file.display())),
    };
    serde_json::from_str(&text).map_err(|error| {
        format!(
            "{} is not what scia wrote: {error}; delete it to count from the start",
            file.display()
        )
    })
}

pub fn directory() -> Result<PathBuf, String> {
    let set = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let state = set
        .filter(|path| path.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".local/state")))
        .filter(|path| path.is_absolute())
        .ok_or("the home directory is not known; set HOME")?;
    Ok(state.join("scia"))
}

fn today() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() / (24 * 60 * 60))
}

/// `scia gain`. With `only_line` the answer is one line for the status line of an agent.
pub fn told(days: u16, only_line: bool) -> Answer {
    let record = directory().and_then(|directory| read(&directory.join("gain.json")));
    let record =
        record.map_err(|message| Failure::new("gain_unknown", Exit::Unavailable, message))?;
    let result = summary(&record.days, today(), days, only_line);
    Ok((result, Meta::without_server()))
}

fn summary(record: &Days, today: u64, days: u16, only_line: bool) -> Value {
    let first = (today + 1).saturating_sub(u64::from(days));
    let mut total = Count::default();
    let mut projects: BTreeMap<&str, Count> = BTreeMap::new();
    for (project, count) in record.range(first..).flat_map(|(_, projects)| projects) {
        total += *count;
        *projects.entry(project).or_default() += *count;
    }
    let line = line(&total, days);
    if only_line {
        return json!({"line": line});
    }
    let mut projects: Vec<(&str, Count)> = projects.into_iter().collect();
    projects.sort_by_key(|(_, count)| std::cmp::Reverse(count.saved()));
    let named = projects.iter().take(PROJECTS).map(|(project, count)| {
        json!({
            "project": project,
            "questions": count.questions,
            "savedTokens": count.saved() / BYTES_OF_A_TOKEN,
            "otherSymbols": count.others,
        })
    });
    let tokens = |bytes: u64| bytes / BYTES_OF_A_TOKEN.unsigned_abs();
    json!({
        "line": line,
        "days": days,
        "questions": total.questions,
        "searchTokens": tokens(total.search),
        "answerTokens": tokens(total.answers),
        "descriptionTokens": tokens(total.descriptions),
        "savedTokens": total.saved() / BYTES_OF_A_TOKEN,
        "otherSymbols": total.others,
        "projects": named.collect::<Vec<_>>(),
        "projectsNotShown": projects.len().saturating_sub(PROJECTS),
    })
}

fn line(total: &Count, days: u16) -> String {
    let period = if days == 1 {
        "today".to_owned()
    } else {
        format!("in {days} days")
    };
    let saved = total.saved() / BYTES_OF_A_TOKEN;
    let told = match saved {
        _ if total.questions == 0 => format!("scia: no questions {period}"),
        1.. => format!("scia: ~{} tokens saved {period}", rounded(saved)),
        _ => format!("scia: no tokens saved {period}"),
    };
    match total.others {
        0 => told,
        others => format!("{told}, {others} places of other symbols told apart"),
    }
}

/// An estimate has no use for more digits.
pub fn rounded(tokens: i64) -> String {
    let size = tokens.unsigned_abs();
    let sign = if tokens < 0 { "-" } else { "" };
    match size {
        0..1_000 => format!("{sign}{size}"),
        1_000..999_500 => format!("{sign}{}k", (size + 500) / 1_000),
        _ => {
            let tenths = (size + 50_000) / 100_000;
            format!("{sign}{}.{}M", tenths / 10, tenths % 10)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(questions: u64, search: u64, answers: u64, others: u64) -> Count {
        Count {
            questions,
            search,
            answers,
            descriptions: 400,
            others,
        }
    }

    #[test]
    fn a_summary_adds_up_the_days_asked_for_and_puts_the_best_project_first() {
        let day = |project: &str, count| BTreeMap::from([(project.to_owned(), count)]);
        let record = Days::from([
            (70, day("/old", count(9, 9_000_000, 0, 9))),
            (71, day("/a", count(1, 8_400, 4_000, 5))),
            (99, day("/b", count(2, 80_400, 4_000, 7))),
            (100, day("/a", count(3, 4_400, 4_000, 0))),
        ]);
        let told = summary(&record, 100, 30, false);
        assert_eq!(told["questions"], 6);
        assert_eq!(told["savedTokens"], (4_000 + 76_000) / 4);
        assert_eq!(told["descriptionTokens"], 300);
        assert_eq!(told["otherSymbols"], 12);
        let projects = told["projects"].as_array().unwrap();
        let names: Vec<&Value> = projects.iter().map(|one| &one["project"]).collect();
        assert_eq!(names, ["/b", "/a"]);
        let line = "scia: ~20k tokens saved in 30 days, 12 places of other symbols told apart";
        assert_eq!(told["line"], line);
        assert_eq!(summary(&record, 100, 30, true), json!({"line": line}));
        assert_eq!(
            summary(&record, 100, 1, true)["line"],
            "scia: no tokens saved today"
        );
        assert_eq!(
            summary(&record, 200, 30, true)["line"],
            "scia: no questions in 30 days"
        );
    }

    #[test]
    fn sessions_that_write_at_the_same_time_lose_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let own = directory.path().join("scia");
        std::thread::scope(|scope| {
            for project in ["/a", "/b", "/a", "/b"] {
                let own = &own;
                scope.spawn(move || {
                    for _ in 0..25 {
                        add_in(own, project, count(1, 10, 2, 3)).unwrap();
                    }
                });
            }
        });
        let record = read(&own.join("gain.json")).unwrap();
        let told = summary(&record.days, today(), 2, false);
        assert_eq!(
            (&told["questions"], &told["otherSymbols"]),
            (&json!(100), &json!(300))
        );
        assert_eq!(told["projects"][1]["questions"], 50);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_left_as_it_is() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("gain.json");
        for text in ["{", "", r#"{"days":{},"months":{}}"#] {
            fs::write(&file, text).unwrap();
            let refused = add_in(directory.path(), "/a", count(1, 1, 1, 1)).unwrap_err();
            assert!(refused.contains("delete it"), "{refused}");
            assert_eq!(fs::read_to_string(&file).unwrap(), text);
        }
    }

    #[test]
    fn nobody_waits_for_ever_for_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let lock = File::create(directory.path().join("gain.lock")).unwrap();
        lock.lock().unwrap();
        let refused = add_in(directory.path(), "/a", count(1, 1, 1, 1)).unwrap_err();
        assert!(refused.contains("another scia"), "{refused}");
    }

    #[test]
    fn tokens_are_rounded_as_an_estimate_is() {
        let given = [0, 999, 1_499, 999_499, 999_500, 1_649_999, -2_600];
        let shown = given.map(rounded);
        assert_eq!(shown, ["0", "999", "1k", "999k", "1.0M", "1.6M", "-3k"]);
    }
}
