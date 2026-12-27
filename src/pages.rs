//! Long lists and sources in pages: which part an answer has, what it leaves out, and how to ask for the rest.
//!
//! Nothing is kept between two pages: each asks the server again. So an offset names the list that the page before was
//! of, and is refused when the list is another one now, because an item that moved up would be on neither page.

use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::str::FromStr;

use serde_json::{Value, json};

use crate::output::{Exit, Failure};

/// How much of a list a model still reads as a whole.
pub const PAGE: usize = 100;

/// A rest up to this long comes along: one more step costs an agent more than these lines.
const TAIL: usize = 50;

/// The items of a list that an answer knew of, by their number and a digest: `315-3fa9c1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    count: usize,
    digest: u32,
}

impl Known {
    pub fn of<K: Hash>(items: &[K]) -> Self {
        let mut hasher = DefaultHasher::new();
        items.hash(&mut hasher);
        Self {
            count: items.len(),
            // Six digits: a model has to copy them.
            digest: (hasher.finish() & 0xff_ffff) as u32,
        }
    }
}

impl fmt::Display for Known {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}-{:06x}", self.count, self.digest)
    }
}

impl FromStr for Known {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let (count, digest) = text.split_once('-').ok_or(())?;
        Ok(Self {
            count: count.parse().map_err(|_| ())?,
            digest: u32::from_str_radix(digest, 16).map_err(|_| ())?,
        })
    }
}

/// How many items come before the page, and of which list: `100/315-3fa9c1`. A plain number is not checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Offset {
    skipped: usize,
    known: Option<Known>,
}

impl FromStr for Offset {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (skipped, known) = match text.split_once('/') {
            Some((skipped, known)) => (skipped.parse(), Some(known.parse::<Known>())),
            None => (text.parse(), None),
        };
        let offset = skipped.ok().zip(known.transpose().ok());
        offset
            .map(|(skipped, known)| Self { skipped, known })
            .ok_or_else(|| {
                "use the whole offset that the answer before gave, such as 100/315-3fa9c1"
                    .to_owned()
            })
    }
}

/// The part of a list that is asked for.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub offset: Offset,
    pub limit: usize,
}

impl Page {
    pub fn first(limit: usize) -> Self {
        Self {
            offset: Offset::default(),
            limit,
        }
    }

    /// `all` takes everything from the offset on.
    pub fn asked(offset: Option<Offset>, limit: u16, all: bool) -> Self {
        Self {
            offset: offset.unwrap_or_default(),
            limit: if all { usize::MAX } else { usize::from(limit) },
        }
    }

    pub fn is_first(self) -> bool {
        self.offset.skipped == 0
    }

    pub fn skipped(self) -> usize {
        self.offset.skipped
    }

    /// Without so many items there is no page, or no telling whether the list is still the same.
    pub fn least(self) -> usize {
        let known = self.offset.known.map_or(0, |known| known.count);
        known.max(self.offset.skipped)
    }

    /// As many as the longest page needs.
    pub fn most(self) -> usize {
        self.furthest().max(self.least())
    }

    /// Where the longest page that can be given ends.
    fn furthest(self) -> usize {
        let tail = if self.limit >= PAGE { TAIL } else { 0 };
        self.offset
            .skipped
            .saturating_add(self.limit)
            .saturating_add(tail)
    }

    /// Refuses a page of a list that does not begin any more with the items the page before knew of. New ones behind them
    /// are on this page or a later one.
    pub fn check<K: Hash>(self, items: &[K]) -> Result<(), Failure> {
        let Some(known) = self.offset.known else {
            return Ok(());
        };
        let now = items.get(..known.count).map(Known::of);
        if now == Some(known) {
            return Ok(());
        }
        let message = "the list is not the one that the page before was of, so a page from here could miss some: begin again without the offset";
        Err(Failure::new("list_changed", Exit::Conflict, message))
    }

    /// The items of the page, of `count` that are known. `more` says that there are others behind them.
    pub fn range(self, count: usize, more: bool) -> Result<Range<usize>, Failure> {
        let skipped = self.offset.skipped;
        if skipped > 0 && skipped >= count {
            let message = format!("there are only {count}: the page before was the last");
            return Err(Failure::new("offset_past_end", Exit::Input, message));
        }
        let whole = !more && count <= self.furthest();
        let end = if whole {
            count
        } else {
            skipped.saturating_add(self.limit)
        };
        Ok(skipped..end.min(count))
    }

    /// What the answer says of the page. `total` is `None` when nobody knows how many there are; `cut` says that there is
    /// a next one.
    pub fn told(range: &Range<usize>, known: Known, total: Option<usize>, cut: bool) -> Value {
        let mut page = json!({"offset": range.start, "total": total, "list": known.to_string()});
        if cut {
            page["next"] = json!(next(range.end, &known));
        }
        page
    }
}

fn next(end: usize, list: &impl fmt::Display) -> String {
    format!("{end}/{list}")
}

/// What to say of a page that the output limit has cut to its first `kept` items. `whole` is what it said before.
pub fn shortened(whole: &Value, kept: usize) -> Value {
    let mut page = whole.clone();
    let offset = page["offset"].as_u64().unwrap_or_default();
    let offset = usize::try_from(offset).unwrap_or_default();
    let list = page["list"].as_str().unwrap_or_default();
    page["next"] = json!(next(offset + kept, &list));
    page
}

/// Whether a file is the one the path names, or in the directory it names. The empty path is the whole workspace.
pub fn is_in(path: &str, file: &str) -> bool {
    let rest = file.strip_prefix(path);
    path.is_empty() || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(offset: &str, limit: usize) -> Page {
        let offset = offset.parse().unwrap();
        Page { offset, limit }
    }

    #[test]
    fn the_pages_of_a_list_have_each_item_once_and_no_short_rest() {
        for (count, sizes) in [
            (0, &[0][..]),
            (150, &[150]),
            (151, &[100, 51]),
            (315, &[100, 100, 115]),
        ] {
            let items: Vec<usize> = (0..count).collect();
            let mut offset = "0".to_owned();
            let mut end = 0;
            for (at, size) in sizes.iter().enumerate() {
                let page = page(&offset, PAGE);
                page.check(&items).unwrap();
                let range = page.range(count, false).unwrap();
                assert_eq!(range, end..end + size, "{count}");
                end = range.end;
                let told = Page::told(&range, Known::of(&items), Some(count), end < count);
                let last = at + 1 == sizes.len();
                assert_eq!(told["next"].is_null(), last, "{count}");
                offset = told["next"].as_str().unwrap_or_default().to_owned();
            }
            assert_eq!(end, count);
        }
        // All of it, and all from there on.
        for skipped in ["0", "100"] {
            let page = page(skipped, usize::MAX);
            assert_eq!(page.range(1000, false).unwrap(), page.skipped()..1000);
            assert_eq!(page.range(1000, true).unwrap(), page.skipped()..1000);
        }
        // Who asks for few gets no more.
        assert_eq!(page("0", 2).range(3, false).unwrap(), 0..2);
    }

    #[test]
    fn a_page_of_another_list_is_refused() {
        // Of these the first page knew 150.
        let mut items: Vec<usize> = (0..250).collect();
        let first = Page::told(&(0..100), Known::of(&items[..150]), None, true);
        let second = page(first["next"].as_str().unwrap(), PAGE);
        assert_eq!((second.least(), second.most()), (150, 250));
        let refused = |items: &[usize]| second.check(items).err().map(|failure| failure.code);
        assert_eq!(refused(&items), None);
        assert_eq!(second.range(250, true).unwrap(), 100..200);
        assert_eq!(refused(&items[..149]), Some("list_changed"));
        // One gone and one new leave as many as before.
        items.remove(10);
        items.push(250);
        assert_eq!(refused(&items), Some("list_changed"));

        let past = page("300", PAGE).range(300, false).unwrap_err();
        assert_eq!((past.code, past.exit), ("offset_past_end", Exit::Input));
        for text in ["", "a", "-1", "1/", "/2-a", "1/2", "1/2-", "1/2-a/3"] {
            assert!(text.parse::<Offset>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_page_cut_by_the_output_limit_goes_on_where_it_was_cut() {
        let second =
            json!({"offset": 100, "total": 315, "list": "315-3fa9c1", "next": "200/315-3fa9c1"});
        assert_eq!(shortened(&second, 7)["next"], "107/315-3fa9c1");
    }

    #[test]
    fn a_path_holds_its_own_files_and_no_namesakes() {
        for (path, file, held) in [
            ("src/a.rs", "src/a.rs", true),
            ("src", "src/a.rs", true),
            ("src", "src2/a.rs", false),
            ("", "a.rs", true),
        ] {
            assert_eq!(is_in(path, file), held, "{path} {file}");
        }
    }
}
