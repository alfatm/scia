//! Long lists and sources in pages: which part an answer has, what it leaves out, and how to ask for the rest.
//!
//! Nothing is kept between two pages: each asks the server again. So a page can name how long the list was when the first
//! one was given, and is refused when that is no longer so, because a use that moved up would be on neither page.

use std::ops::Range;
use std::str::FromStr;

use serde_json::{Value, json};

use crate::output::{Exit, Failure};

/// How much of a list a model still reads as a whole.
pub const PAGE: usize = 100;

/// A rest up to this long comes along: one more step costs an agent more than these lines.
const TAIL: usize = 50;

/// How many items come before the page. `100/315` tells too that there were 315 in all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Offset {
    skipped: usize,
    total: Option<usize>,
}

impl FromStr for Offset {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (skipped, total) = match text.split_once('/') {
            Some((skipped, total)) => (skipped.parse(), Some(total.parse())),
            None => (text.parse(), None),
        };
        let offset = skipped.ok().zip(total.transpose().ok());
        offset
            .map(|(skipped, total)| Self { skipped, total })
            .ok_or_else(|| "use the offset that the answer before gave, such as 100/315".to_owned())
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

    pub fn is_first(self) -> bool {
        self.offset.skipped == 0
    }

    pub fn skipped(self) -> usize {
        self.offset.skipped
    }

    /// Where the longest page that can be given ends.
    pub fn furthest(self) -> usize {
        let tail = if self.limit >= PAGE { TAIL } else { 0 };
        self.offset.skipped + self.limit + tail
    }

    /// The items of the page, of `count` that are known. `more` says that there are others behind them.
    pub fn range(self, count: usize, more: bool) -> Result<Range<usize>, Failure> {
        let Offset { skipped, total } = self.offset;
        if let Some(total) = total.filter(|total| more || *total != count) {
            let now = if more { "more than " } else { "" };
            let message = format!(
                "there were {total} when the first page was given, and there are {now}{count} now, so a page from here could miss some: begin again without the offset"
            );
            return Err(Failure::new("list_changed", Exit::Conflict, message));
        }
        if skipped > 0 && skipped >= count {
            let message = format!("there are only {count}: the page before was the last");
            return Err(Failure::new("offset_past_end", Exit::Input, message));
        }
        let whole = !more && count <= self.furthest();
        let end = if whole { count } else { skipped + self.limit };
        Ok(skipped..end.min(count))
    }

    /// What the answer says of the page; nothing when it has the whole list.
    pub fn told(range: &Range<usize>, total: Option<usize>, more: bool) -> Option<Value> {
        let cut = more || total.is_some_and(|total| range.end < total);
        let mut page = json!({"offset": range.start, "total": total});
        if cut {
            page["next"] = json!(next(range.end, total));
        }
        (cut || range.start > 0).then_some(page)
    }
}

fn next(end: usize, total: Option<usize>) -> String {
    total.map_or_else(|| end.to_string(), |total| format!("{end}/{total}"))
}

/// What to say of a page that the output limit has cut to its first `kept` items. `whole` is what it said before, and
/// `count` how many it had.
pub fn shortened(whole: &Value, kept: usize, count: usize) -> Value {
    let mut page = whole.clone();
    if page.is_null() {
        page = json!({"offset": 0, "total": count});
    }
    let number = |value: &Value| {
        value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
    };
    let offset = number(&page["offset"]).unwrap_or_default();
    page["next"] = json!(next(offset + kept, number(&page["total"])));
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
            let mut offset = "0".to_owned();
            let mut end = 0;
            for (at, size) in sizes.iter().enumerate() {
                let range = page(&offset, PAGE).range(count, false).unwrap();
                assert_eq!(range, end..end + size, "{count}");
                end = range.end;
                let told = Page::told(&range, Some(count), false).unwrap_or_default();
                let last = at + 1 == sizes.len();
                assert_eq!(told["next"].is_null(), last, "{count}");
                assert_eq!(told.is_null(), sizes.len() == 1, "{count}");
                offset = told["next"].as_str().unwrap_or_default().to_owned();
            }
            assert_eq!(end, count);
        }
        // Who asks for few gets no more.
        assert_eq!(page("0", 2).range(3, false).unwrap(), 0..2);
    }

    #[test]
    fn a_list_of_unknown_length_goes_on_from_a_plain_number() {
        let range = page("100", PAGE).range(250, true).unwrap();
        assert_eq!(range, 100..200);
        let told = Page::told(&range, None, true).unwrap();
        assert_eq!(told, json!({"offset": 100, "total": null, "next": "200"}));
    }

    #[test]
    fn a_page_of_a_list_that_changed_is_refused() {
        let refused = |offset: &str, more: bool| {
            let refused = page(offset, PAGE).range(300, more).unwrap_err();
            (refused.code, refused.exit)
        };
        assert_eq!(refused("100/301", false), ("list_changed", Exit::Conflict));
        assert_eq!(refused("100/300", true), ("list_changed", Exit::Conflict));
        assert_eq!(refused("300/300", false), ("offset_past_end", Exit::Input));
        for text in ["", "a", "-1", "1/", "/2", "1/2/3"] {
            assert!(text.parse::<Offset>().is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_page_cut_by_the_output_limit_goes_on_where_it_was_cut() {
        let cut = |whole: Value| shortened(&whole, 7, 60);
        assert_eq!(cut(Value::Null)["next"], "7/60");
        let second = json!({"offset": 100, "total": 315, "next": "200/315"});
        assert_eq!(cut(second)["next"], "107/315");
        let unknown = json!({"offset": 100, "total": null});
        assert_eq!(cut(unknown)["next"], "107");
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
