//! What is told of an answer in the REPL whatever the code keeps, and what is added to it for the code.

use std::collections::BTreeSet;
use std::fmt::Write;

use serde_json::{Value, json};

/// How long a part of a note may be, in characters.
const NOTE: usize = 400;

/// The parts of an `inspect`, and what has the whole of each.
const PARTS: [(&str, &str); 3] = [
    ("source", "read"),
    ("refs", "refs"),
    ("diagnostics", "diagnostics"),
];

fn range_of(page: &Value) -> String {
    let next = page["next"].as_str().unwrap_or_default();
    let next = next.split('/').next().unwrap_or_default();
    let total = page["total"].as_u64().filter(|total| *total > 0);
    let total = total.map_or("more".to_owned(), |total| total.to_string());
    format!("{} to {next} of {total}", page["offset"])
}

/// A text, or nothing.
fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or("none")
}

fn cut(text: &str) -> &str {
    let end = text.char_indices().nth(NOTE);
    end.map_or(text, |(end, _)| &text[..end])
}

/// The names in a list, with commas between them.
fn names(list: &Value) -> String {
    let names = list.as_array().into_iter().flatten();
    let names: Vec<&str> = names.filter_map(Value::as_str).collect();
    names.join(", ")
}

/// What is missing in an answer, or in that about one of several symbols, of which only the whole tells whether scia looked
/// everywhere.
fn lacks(result: &Value, meta: &Value, of_several: bool) -> Vec<String> {
    let mut found = Vec::new();
    let reason = meta["truncationReason"].as_str().unwrap_or_default();
    let page = &result["page"];
    if let Some(next) = page["next"].as_str() {
        let more = if reason.contains("output_budget") {
            "a larger `max_output_bytes`"
        } else {
            "`all=True`"
        };
        found.push(format!(
            "NOT COMPLETE: only {}; pass {more}, or `offset='{}'`",
            range_of(page),
            next
        ));
    }
    for (name, command) in PARTS {
        let part = &result[name];
        let Some(status) = part["status"].as_str() else {
            continue;
        };
        let page = &part["page"];
        if page["next"].is_string() {
            found.push(format!(
                "NOT COMPLETE: of `.{name}` only {}; `s.{command}` of the same symbol has all",
                range_of(page)
            ));
        } else if status != "ok" {
            let why = text_of(&part["reason"]);
            found.push(format!("NOT COMPLETE: its `.{name}` is {status}: {why}"));
        }
    }
    if meta["truncated"] == true && found.is_empty() {
        found.push(format!("NOT COMPLETE: cut by {reason}"));
    }
    let items = result["items"].as_array().map_or(&[][..], Vec::as_slice);
    let short = items
        .iter()
        .filter(|item| item["callLinesTruncated"] == true);
    let short: Vec<&str> = short.filter_map(|item| item["path"].as_str()).collect();
    if !short.is_empty() {
        found.push(format!(
            "NOT COMPLETE: `.callLines` of {} has fewer lines than `.calls` counts",
            cut(&short.join(", "))
        ));
    }
    // Of `changes`.
    let skipped = &result["skipped"];
    if skipped.is_object() {
        found.push(format!(
            "NOT COMPLETE: {} more changed definitions were not looked into, as {}",
            skipped["total"],
            names(&skipped["definitions"])
        ));
    }
    let count = |name: &str| result[name].as_u64().filter(|count| *count > 0);
    if let Some(files) = count("filesLeftOut") {
        found.push(format!(
            "NOT COMPLETE: {files} more changed files were not looked into"
        ));
    }
    let left = count("left").filter(|left| *left > items.len() as u64);
    if let Some(left) = left {
        found.push(format!(
            "NOT COMPLETE: only {} of {left} lines are here",
            items.len()
        ));
    }
    if let Some(outside) = count("outside") {
        found.push(format!(
            "{outside} changed files are not below this workspace, and not looked into"
        ));
    }
    if found.is_empty() && !of_several && meta["completeness"] == "partial" {
        found.push("NOT COMPLETE: scia could not look everywhere".to_owned());
    }
    let freshness = result["freshness"].as_str().unwrap_or("fresh");
    if freshness != "fresh" {
        found.push(format!(
            "the diagnostics are {freshness}: they may be of an earlier text"
        ));
    }
    for searched in [&result["searched"], &result["refs"]["searched"]] {
        let outside = &searched["outside"];
        if outside.is_object() {
            found.push(format!(
                "{} files of projects that do not know the definition hold `{}`, as {}: search their text",
                outside["total"],
                text_of(&searched["name"]),
                names(&outside["files"])
            ));
        }
    }
    found
}

/// What the list lacks, which no filter of the code may hide.
pub fn notes(label: &str, result: &Value, meta: &Value) -> Vec<String> {
    let several = several(result);
    let lacks = lacks(result, meta, several.is_some());
    let mut notes: Vec<String> = lacks
        .into_iter()
        .map(|text| format!("{label} {text}"))
        .collect();
    for warning in meta["warnings"].as_array().into_iter().flatten() {
        let message = warning["message"].as_str().unwrap_or_default();
        let (first, rest) = message.split_once('\n').unwrap_or((message, ""));
        let (mut first, mut rest) = (first.to_owned(), rest.to_owned());
        let mut place = "`.warnings`";
        if warning["code"] == "unresolved_uses" {
            place = if of_foreign(&first).is_some() {
                "`.unresolved`, and those that git leaves out in `.foreign`"
            } else {
                "`.unresolved`"
            };
            (first, rest) = (without_options(&first), without_options(&rest));
        }
        let first = cut(first.trim_end_matches([':', ';']));
        let mut note = format!("{label} {}: {first}", text_of(&warning["code"]));
        if !rest.is_empty() {
            let _ = write!(note, "; the lines are in its {place}");
        }
        // Of many only the first are there.
        let last = rest.lines().next_back().unwrap_or_default();
        if last.starts_with("and ") {
            let _ = write!(note, ", {last}");
        }
        notes.push(note);
    }
    for one in several.into_iter().flatten() {
        let symbol = text_of(&one["symbol"]);
        let error = &one["error"];
        if error.is_object() {
            let message = error["message"].as_str().unwrap_or_default();
            let code = text_of(&error["code"]);
            notes.push(format!("{label} {symbol} FAILED: {code}: {}", cut(message)));
        } else {
            notes.extend(self::notes(&format!("{label} {symbol}"), one, &one["meta"]));
        }
    }
    notes
}

/// With a call of the REPL for the options of the command line at its end.
fn without_options(text: &str) -> String {
    match text.rsplit_once(": `refs") {
        Some((said, _)) => {
            format!("{said}: `s.refs` of this symbol alone, without `in_`, has them all")
        }
        None => text.to_owned(),
    }
}

/// The answers of a question about several symbols.
fn several(result: &Value) -> Option<&Vec<Value>> {
    let symbols = result["symbols"].as_array()?;
    let each = symbols.iter().all(|one| one["status"].is_string());
    (each && !symbols.is_empty()).then_some(symbols)
}

/// With what the server does not know as lists, and the warnings.
pub fn with_places(result: &mut Value, meta: &Value) {
    let warnings: Vec<&Value> = meta["warnings"].as_array().into_iter().flatten().collect();
    let texts = warnings
        .iter()
        .filter(|warning| warning["code"] == "unresolved_uses")
        .filter_map(|warning| warning["message"].as_str());
    let (own, foreign) = unresolved(&texts.collect::<Vec<_>>().join("\n"));
    let mut lists = [("unresolved", own), ("foreign", foreign)];
    let messages: Vec<&Value> = warnings.iter().map(|warning| &warning["message"]).collect();
    result["warnings"] = json!(messages);
    if several(result).is_some() {
        // Those of a name that several of them have are told once, for all. Each gets its own, and the whole has every one.
        let of_all = lists.clone();
        let symbols = result["symbols"].as_array_mut().into_iter().flatten();
        for one in symbols.filter(|one| !one["error"].is_object()) {
            let meta = one["meta"].take();
            with_places(one, &meta);
            one["meta"] = meta;
            let symbol = one["symbol"].as_str().unwrap_or_default();
            let name = symbol.rsplit('/').next().unwrap_or_default().to_owned();
            for ((key, all), (_, shared)) in lists.iter_mut().zip(&of_all) {
                let own = one[*key].as_array().cloned().unwrap_or_default();
                let new = own.iter().filter(|place| !all.contains(place));
                let new: Vec<Value> = new.cloned().collect();
                all.extend(new);
                let shared = shared.iter().filter(|place| {
                    let text = place["text"].as_str().unwrap_or_default();
                    crate::mentions::words(text, &name).next().is_some()
                });
                let shared: Vec<Value> = shared.cloned().collect();
                one[*key] = json!([own, shared].concat());
            }
        }
    }
    for (key, all) in lists {
        result[key] = json!(all);
    }
}

/// How many lines the warning about uses that the server does not know has, and how many of them, the last, stand in files
/// that git leaves out.
fn of_foreign(first: &str) -> Option<(usize, usize)> {
    let (count, rest) = first.split_once(" lines hold ")?;
    let (before, _) = rest.split_once(" of them, the last, in files that git leaves out;")?;
    let foreign = before.rsplit(' ').next()?;
    Some((count.parse().ok()?, foreign.parse().ok()?))
}

/// The lines of the warning: those of the project's own files, which stand first, and those of files that git leaves out.
fn unresolved(text: &str) -> (Vec<Value>, Vec<Value>) {
    let place = |line: &str| {
        // A name of a file may hold a colon, and only the place has two blanks behind it.
        let ends = line.match_indices("  ").map(|(end, _)| end);
        let mut places = ends.filter_map(|end| {
            let (file, number) = line[..end].rsplit_once(':')?;
            let number: u64 = number.parse().ok()?;
            Some(json!({"file": file.trim_start(), "line": number, "text": &line[end + 2..]}))
        });
        places.next()
    };
    let mut places: Vec<Value> = text.lines().skip(1).filter_map(place).collect();
    let counted = of_foreign(text.lines().next().unwrap_or_default());
    let own = counted.map_or(places.len(), |(all, foreign)| all.saturating_sub(foreign));
    let foreign = places.split_off(own.min(places.len()));
    (places, foreign)
}

/// The files an answer names.
pub fn files_in(value: &Value, found: &mut BTreeSet<String>) {
    match value {
        Value::Object(fields) => {
            let file = fields.get("file").and_then(Value::as_str);
            found.extend(file.map(str::to_owned));
            fields.values().for_each(|field| files_in(field, found));
        }
        Value::Array(items) => items.iter().for_each(|item| files_in(item, found)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_of_one_symbol_is_not_given_to_another() {
        let one = |symbol: &str, lines: &str| {
            let message = format!("lines\n{lines}");
            json!({"symbol": symbol, "status": "ok", "meta": {"warnings": [
                {"code": "unresolved_uses", "message": message},
            ]}})
        };
        let mut result = json!({"symbols": [
            one("A/run", "x.rs:1  run()\nx.rs:2  run()"), one("B/run", "x.rs:2  run()\nz.rs:3  run()"),
        ]});
        with_places(&mut result, &json!({}));
        let places = |of: &Value| {
            let places = of["unresolved"].as_array().unwrap().iter();
            let places = places.map(|place| format!("{}:{}", place["file"], place["line"]));
            places.collect::<Vec<_>>().join(" ").replace('"', "")
        };
        assert_eq!(places(&result["symbols"][0]), "x.rs:1 x.rs:2");
        assert_eq!(places(&result["symbols"][1]), "x.rs:2 z.rs:3");
        assert_eq!(places(&result), "x.rs:1 x.rs:2 z.rs:3");
    }

    #[test]
    fn what_is_missing_is_told() {
        let told = |result: Value, meta: Value| notes("s.x()", &result, &meta).join("\n");
        assert_eq!(
            told(json!({"items": []}), json!({"completeness": "complete"})),
            ""
        );
        for (result, meta, expected) in [
            (
                json!({"page": {"offset": 0, "next": "100/ab", "total": 147}}),
                json!({}),
                "only 0 to 100 of 147; pass `all=True`, or `offset='100/ab'`",
            ),
            (
                json!({"page": {"offset": 0, "next": "9/ab", "total": null}}),
                json!({"truncationReason": "output_budget"}),
                "only 0 to 9 of more; pass a larger `max_output_bytes`",
            ),
            (
                json!({"refs": {"status": "ok", "page": {"offset": 0, "next": "1/a", "total": 2}}}),
                json!({}),
                "of `.refs` only 0 to 1 of 2; `s.refs` of the same symbol has all",
            ),
            (
                json!({"diagnostics": {"status": "partial", "reason": "timeout"}}),
                json!({}),
                "its `.diagnostics` is partial: timeout",
            ),
            (
                json!({}),
                json!({"truncated": true, "truncationReason": "server_limit"}),
                "cut by server_limit",
            ),
            (
                json!({"items": [{"path": "A/b", "callLinesTruncated": true}]}),
                json!({}),
                "`.callLines` of A/b has fewer",
            ),
            (
                json!({"skipped": {"total": 3, "definitions": ["a", "b"]}}),
                json!({}),
                "3 more changed definitions were not looked into, as a, b",
            ),
            (
                json!({"filesLeftOut": 2}),
                json!({}),
                "2 more changed files",
            ),
            (
                json!({"items": [1], "left": 2}),
                json!({}),
                "only 1 of 2 lines",
            ),
            (
                json!({"outside": 2}),
                json!({}),
                "2 changed files are not below",
            ),
            (
                json!({}),
                json!({"completeness": "partial"}),
                "could not look everywhere",
            ),
            (
                json!({"freshness": "unknown"}),
                json!({}),
                "diagnostics are unknown",
            ),
            (
                json!({"refs": {"status": "ok", "searched": {"name": "run", "outside": {"total": 2, "files": ["a.vue"]}}}}),
                json!({}),
                "2 files of projects that do not know the definition hold `run`, as a.vue",
            ),
            (
                json!({"symbols": [{"symbol": "a", "status": "failed", "error": {"code": "symbol_not_found", "message": "no a"}}]}),
                json!({"completeness": "partial"}),
                "s.x() a FAILED: symbol_not_found: no a",
            ),
        ] {
            let told = told(result, meta);
            assert!(told.contains(expected), "{expected}: {told}");
            assert_eq!(told.lines().count(), 1, "{told}");
        }
    }

    #[test]
    fn what_the_server_does_not_know_is_a_list_of_each_symbol() {
        let message = "3 lines hold `run`; 1 of them, the last, in files that git leaves out; look: `refs run --all`\n  \
                       a.rs:3  run(\"b:4  c\")\n  a.rs:9  walk()\n  target/c.rs:4  run()";
        let meta = json!({"warnings": [{"code": "unresolved_uses", "message": message}]});
        let mut result = json!({"items": []});
        let told = notes("s.x()", &result, &meta);
        assert_eq!(
            told,
            [
                "s.x() unresolved_uses: 3 lines hold `run`; 1 of them, the last, in files that git leaves out; look: \
              `s.refs` of this symbol alone, without `in_`, has them all; the lines are in its `.unresolved`, and those \
              that git leaves out in `.foreign`"
            ]
        );
        with_places(&mut result, &meta);
        let run = json!({"file": "a.rs", "line": 3, "text": "run(\"b:4  c\")"});
        let walk = json!({"file": "a.rs", "line": 9, "text": "walk()"});
        assert_eq!(result["unresolved"], json!([run, walk]));
        assert_eq!(result["foreign"][0]["file"], "target/c.rs");
        assert_eq!(result["warnings"], json!([message]));

        let mut both = json!({"symbols": [
            {"symbol": "A/run", "status": "ok", "meta": {"warnings": []}},
            {"symbol": "walk", "status": "ok"},
            {"symbol": "no", "status": "failed", "error": {}},
        ]});
        with_places(&mut both, &meta);
        assert_eq!(both["symbols"][0]["unresolved"], json!([run]));
        assert_eq!(both["symbols"][1]["unresolved"], json!([walk]));
        assert_eq!(both["unresolved"], json!([run, walk]));
        assert!(both["symbols"][2].get("unresolved").is_none());
    }
}
