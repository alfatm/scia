//! The one answer of a command: its JSON envelope, its compact form, and the output budget.

use std::fmt::Write;

use clap::ValueEnum;
use serde::Serialize;
use serde_json::{Value, json};

use crate::edit::UNCHECKED;
use crate::gain::rounded;
use crate::pages::shortened;
use crate::projects::{COMPONENTS, SCRIPTS, has_extension};
use crate::unresolved::{FOREIGN, UNRESOLVED, shown_of_each};

pub const SCHEMA_VERSION: u32 = 1;

/// The largest `data` of a backend failure that is passed on: some of them carry the server's whole answer.
const MAX_BACKEND_DATA: usize = 4096;

/// How many of the files that the next pages have are named in the compact form.
const MAX_FILES_LEFT: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    Json,
    Compact,
}

impl Format {
    pub fn default_bytes(self) -> usize {
        match self {
            Self::Json => 1024 * 1024,
            Self::Compact => 16 * 1024,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Success {
    pub command: &'static str,
    pub workspace: Option<String>,
    pub result: Value,
    pub meta: Meta,
}

#[derive(Debug, Clone)]
pub struct Meta {
    pub server: Option<String>,
    pub completeness: Completeness,
    /// Why something was left out.
    pub truncated: Option<String>,
    pub warnings: Vec<Warning>,
    /// Asked for with `--timings`.
    pub timings: Option<Value>,
}

impl Meta {
    /// Of an answer that needed no language server.
    pub fn without_server() -> Self {
        Self {
            server: None,
            completeness: Completeness::Complete,
            truncated: None,
            warnings: Vec::new(),
            timings: None,
        }
    }

    /// Several reasons are joined with a comma.
    pub fn truncate(&mut self, reason: &str) {
        self.completeness = Completeness::Partial;
        self.truncated = Some(match self.truncated.take() {
            Some(earlier) => format!("{earlier},{reason}"),
            None => reason.to_owned(),
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Completeness {
    Complete,
    Partial,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub code: &'static str,
    pub exit: Exit,
    pub message: String,
    /// `never`, `safe` or `after_change`.
    pub retry: &'static str,
    pub data: Value,
    /// `{category, code, stage, delivery, retry, message, data}` as the backend gave them.
    pub backend: Option<Value>,
}

impl Failure {
    /// Not worth a retry, and without data.
    pub fn new(code: &'static str, exit: Exit, message: impl Into<String>) -> Self {
        Self {
            code,
            exit,
            message: message.into(),
            retry: "never",
            data: Value::Null,
            backend: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Input = 2,
    Resolution = 3,
    Unavailable = 4,
    Conflict = 5,
    Recovery = 6,
    Internal = 8,
}

impl From<lspctl::Failure> for Failure {
    fn from(failure: lspctl::Failure) -> Self {
        let (code, exit) = classify(&failure.category, &failure.code);
        let retry = match failure.retry.as_str() {
            "safe" => "safe",
            "after_change" => "after_change",
            _ => "never",
        };
        let mut message = failure.message.clone();
        if failure.code == "owner_build_incompatible" {
            let stop = command_that_stops(&failure.data);
            message.push_str(&format!(" Run `{stop}` and ask again."));
        }
        Self {
            code,
            exit,
            retry,
            data: Value::Null,
            backend: Some(json!({
                "category": failure.category,
                "code": failure.code,
                "stage": failure.stage,
                "delivery": failure.delivery,
                "retry": failure.retry,
                "message": failure.message,
                "data": bounded(failure.data),
            })),
            message,
        }
    }
}

/// For the server that the backend's failure is about, from whatever directory.
pub fn command_that_stops(data: &Value) -> String {
    let generation = data["ownerGeneration"].as_str().unwrap_or("OWNER");
    format!("scia backend session stop {generation}")
}

/// Drops what only repeats the request or the record, then the ends of the lists, then everything.
fn bounded(mut data: Value) -> Value {
    let size = data.to_string().len();
    if size <= MAX_BACKEND_DATA {
        return data;
    }
    let echoes = [
        "proposal",
        "preconditions",
        "manifest",
        "intended",
        "observed",
    ];
    if let Some(data) = data.as_object_mut() {
        data.retain(|name, _| !echoes.contains(&name.as_str()));
    }
    for entries in [usize::MAX, 20, 5, 1] {
        for (_, field) in data.as_object_mut().into_iter().flatten() {
            if let Value::Array(list) = field {
                list.truncate(entries);
            }
        }
        if data.is_object() {
            data["omittedBytes"] = json!(size.saturating_sub(data.to_string().len()));
        }
        if data.to_string().len() <= MAX_BACKEND_DATA {
            return data;
        }
    }
    json!({"omittedBytes": size})
}

fn classify(category: &str, code: &str) -> (&'static str, Exit) {
    match (category, code) {
        // Every position comes from a text that was read, so it is missing only from one that changed since.
        (_, "invalid_source_position") => ("source_changed", Exit::Conflict),
        ("input", _) => ("invalid_input", Exit::Input),
        (_, "capability_unavailable") => ("capability_unavailable", Exit::Unavailable),
        (_, "request_timeout" | "queue_deadline_exceeded") => ("timeout", Exit::Unavailable),
        ("unavailable", _) | (_, "server_start_failed" | "initialization_failed") => {
            ("backend_unavailable", Exit::Unavailable)
        }
        (
            _,
            "project_trust_required"
            | "project_trust_changed"
            | "project_trust_denied"
            | "trust_digest_mismatch",
        ) => ("trust_required", Exit::Conflict),
        (
            _,
            "document_changed_while_reading" | "document_changed_during_query" | "content_modified",
        ) => ("source_changed", Exit::Conflict),
        ("blocked", _) => ("backend_blocked", Exit::Conflict),
        ("mutation", _) => ("mutation_refused", Exit::Conflict),
        ("recovery", _) => ("recovery_required", Exit::Recovery),
        _ => ("backend_error", Exit::Internal),
    }
}

/// What the process prints and exits with.
#[derive(Debug)]
pub struct Report {
    pub text: String,
    pub exit: u8,
    pub on_stderr: bool,
    /// The receipt or the preview the answer is about, to be named when the answer itself cannot be written.
    pub record: Option<String>,
}

impl Report {
    pub fn success(success: Success, format: Format, max_bytes: usize) -> Self {
        let command = success.command;
        let workspace = success.workspace.clone();
        let ids = ["receiptId", "previewId"].map(|name| success.result[name].as_str());
        let record = ids.into_iter().flatten().next().map(str::to_owned);
        match fit(success, format, max_bytes) {
            Ok(text) => Self {
                text,
                exit: 0,
                on_stderr: false,
                record,
            },
            Err(failure) => Self::failure(
                Some(command),
                workspace.as_deref(),
                &failure,
                format,
                max_bytes,
            ),
        }
    }

    /// The list of candidates or uses is cut first, then what the backend adds, then the message.
    pub fn failure(
        command: Option<&str>,
        workspace: Option<&str>,
        failure: &Failure,
        format: Format,
        max_bytes: usize,
    ) -> Self {
        let render = |failure: &Failure| match format {
            Format::Json => failure_json(command, workspace, failure),
            Format::Compact => failure_compact(failure),
        };
        let mut cut = failure.clone();
        let mut text = render(&cut);
        for (list, truncated) in FAILURE_LISTS {
            let items = failure.data[list].as_array();
            let Some(items) = items.filter(|_| text.len() > max_bytes) else {
                continue;
            };
            cut.data[truncated] = json!(true);
            let mut with = |count: usize| {
                cut.data[list] = json!(items[..count]);
                render(&cut)
            };
            let count = largest(items.len(), |count| with(count).len() <= max_bytes);
            text = with(count);
        }
        if text.len() > max_bytes {
            text = shrink_messages(cut, max_bytes, render);
        }
        Self {
            text,
            exit: failure.exit as u8,
            on_stderr: false,
            record: None,
        }
    }
}

/// The lists in the data of a refusal, each with the field that says it was cut.
const FAILURE_LISTS: [(&str, &str); 4] = [
    ("candidates", "candidatesTruncated"),
    ("uses", "usesTruncated"),
    ("mentions", "mentionsTruncated"),
    ("files", "filesTruncated"),
];

/// A server words its errors itself, at any length. The message of a pending recovery stays whole even over the limit:
/// it tells how to settle a write that may have happened.
fn shrink_messages(
    mut cut: Failure,
    max_bytes: usize,
    render: impl Fn(&Failure) -> String,
) -> String {
    if let Some(mut backend) = cut.backend.take() {
        let size = backend["data"].to_string().len();
        let omitted = json!({"omittedBytes": size});
        if omitted.to_string().len() < size {
            backend["data"] = omitted;
        }
        let whole = backend["message"].as_str().unwrap_or_default().to_owned();
        let mut with = |count: usize| {
            backend["message"] = json!(without_middle(&whole, count));
            cut.backend = Some(backend.clone());
            render(&cut)
        };
        let count = largest(whole.chars().count(), |count| {
            with(count).len() <= max_bytes
        });
        let text = with(count);
        if text.len() <= max_bytes {
            return text;
        }
    }
    if cut.exit == Exit::Recovery {
        return render(&cut);
    }
    let whole = cut.message.clone();
    let mut with = |count: usize| {
        cut.message = without_middle(&whole, count);
        render(&cut)
    };
    let count = largest(whole.chars().count(), |count| {
        with(count).len() <= max_bytes
    });
    with(count)
}

/// `count` characters of the text. The end is kept as well as the start, because that is where the advice stands.
pub fn without_middle(text: &str, count: usize) -> String {
    let length = text.chars().count();
    if count >= length {
        return text.to_owned();
    }
    let end = count / 2;
    let kept = text.chars().take(count - end);
    kept.chain(['…'])
        .chain(text.chars().skip(length - end))
        .collect()
}

fn fit(mut success: Success, format: Format, max_bytes: usize) -> Result<String, Failure> {
    let render = |success: &Success| match format {
        Format::Json => success_json(success),
        Format::Compact => success_compact(success),
    };
    let whole = render(&success);
    if whole.len() <= max_bytes {
        return Ok(whole);
    }
    // Of the lines that may be no uses, what is more than an answer has unasked is given up before any use.
    let among = success.result["symbols"].as_array().map_or(1, Vec::len);
    let least = shown_of_each(among);
    let more = most_lines(&success).saturating_sub(least);
    if more > 0 {
        let with = |more: usize| {
            let fewer = with_lines(&success, least + more);
            render(fewer.as_ref().unwrap_or(&success))
        };
        let more = largest(more, |more| with(more).len() <= max_bytes);
        let text = with(more);
        if text.len() <= max_bytes {
            return Ok(text);
        }
        success = with_lines(&success, least).unwrap_or(success);
    }
    let quieter =
        without_extras(&success).or_else(|| with_lines(&success, most_lines(&success) / 2));
    // A source is worth more than what is said beside the uses, and is cut after it.
    let parts = [
        ("refs", "items"),
        ("refs", "files"),
        ("diagnostics", "items"),
        ("source", "source"),
    ];
    let parts = &parts[..if quieter.is_some() { 3 } else { 4 }];
    let shorter = quieter.or_else(|| with_fewer_candidates(&success));
    success.meta.truncate("max_output_bytes");
    let kept = if success.result.get("target").is_some() {
        shrink_parts(&mut success, parts, max_bytes, render)
    } else if success.command == "apply" {
        let parts = ["gone", "unchecked", "new"].map(|field| ("diagnostics", field));
        shrink_parts(&mut success, &parts, max_bytes, render)
            .or_else(|| shrink_files(&mut success, max_bytes, render))
    } else if let Some(Value::Array(groups)) = success.result.get("workspaces").cloned() {
        // Each count in turn: a workspace that gets its last item back loses its marks, which may be longer.
        let total: usize = group_sizes(&groups).iter().sum();
        let mut counts = (1..=total).rev().map(|count| {
            success.result["workspaces"] = json!(share(&groups, count, "max_output_bytes"));
            render(&success)
        });
        counts.find(|text| text.len() <= max_bytes)
    } else if let Some(Value::Array(groups)) = success.result.get("symbols").cloned() {
        shrink_groups(&mut success, groups, parts, max_bytes, render)
    } else if let Some(Value::Array(items)) = success.result.get("items").cloned() {
        let whole = (json!(items), success.result["page"].clone());
        shrink(items.len(), max_bytes, |count| {
            keep_first(&mut success.result, "items", &whole, count);
            render(&success)
        })
    } else if let Some(Value::String(source)) = success.result.get("source").cloned() {
        success.result["sourceTruncated"] = json!(true);
        let ends = line_ends(&source).len();
        let whole = (json!(source), success.result["page"].clone());
        shrink(ends, max_bytes, |count| {
            keep_first(&mut success.result, "source", &whole, count);
            render(&success)
        })
    } else if let Some(Value::String(diff)) = success.result.get("diff").cloned() {
        // The envelope of `preview show` is a little longer than that of the command that made the preview.
        let enough = success_json(&success).len() + 1024;
        let id = success.result["previewId"].as_str().unwrap_or_default();
        let message = format!(
            "the diff is cut; see all of it with `scia preview show {id} --max-output-bytes {enough}`"
        );
        success.meta.warnings.push(Warning {
            code: "diff_truncated",
            message,
        });
        success.result["diffTruncated"] = json!(true);
        let ends = [vec![0], line_ends(&diff)].concat();
        let kept = shrink(ends.len(), max_bytes, |count| {
            success.result["diff"] = json!(diff[..ends[count - 1]]);
            render(&success)
        });
        kept.or_else(|| {
            success.result["diff"] = json!("");
            shrink_files(&mut success, max_bytes, render)
        })
    } else {
        shrink_files(&mut success, max_bytes, render)
    };
    if let Some(shorter) = shorter.filter(|_| kept.is_none()) {
        return fit(shorter, format, max_bytes);
    }
    kept.ok_or_else(|| {
        Failure::new(
            "output_too_large",
            Exit::Input,
            format!("the answer does not fit {max_bytes} bytes; raise --max-output-bytes"),
        )
    })
}

/// The most lines that one of the warnings shows, of those that the server does not know.
fn most_lines(success: &Success) -> usize {
    let own = success.meta.warnings.iter();
    let own = own.filter(|warning| warning.code == UNRESOLVED);
    let own = own.map(|warning| &*warning.message);
    let groups = success.result["symbols"].as_array().into_iter().flatten();
    let theirs = groups.filter_map(|group| group["meta"]["warnings"].as_array());
    let theirs = theirs
        .flatten()
        .filter(|warning| warning["code"] == UNRESOLVED);
    let theirs = theirs.filter_map(|warning| warning["message"].as_str());
    let counts = own.chain(theirs).map(|message| places_in(message).0.len());
    counts.max().unwrap_or_default()
}

/// The places in the warning of them, and what it says after them.
fn places_in(message: &str) -> (Vec<&str>, Vec<&str>) {
    let lines = message.lines().skip(1);
    lines.partition(|line| !line.starts_with("and "))
}

/// How many a line such as `and 12 more: …` stands for.
fn left_out(line: &str) -> Option<usize> {
    let (count, _) = line.strip_prefix("and ")?.split_once(" more")?;
    count.parse().ok()
}

/// How many of them stand in files that git leaves out.
fn foreign_in(line: &str) -> usize {
    let before = line.split_once(&format!(" of them {FOREIGN}"));
    let count = before.and_then(|(before, _)| before.rsplit([' ', ',']).next()?.parse().ok());
    count.unwrap_or_default()
}

/// The answer with at most `shown` of the lines in each of these warnings; `None` when none has more.
fn with_lines(success: &Success, shown: usize) -> Option<Success> {
    let cut = |message: &str| {
        const REST: &str = "`refs --in PATH` lists those of one file or directory";
        let (places, after) = places_in(message);
        let mut left = places.len().saturating_sub(shown);
        let first = message.lines().next().filter(|_| left > 0)?;
        // Those outside of the path that was asked for are not among them.
        let mut others = Vec::new();
        let mut foreign = 0;
        for line in after {
            match left_out(line) {
                Some(count) => {
                    left += count;
                    foreign += foreign_in(line);
                }
                None => others.push(line),
            }
        }
        let rest = if foreign > 0 {
            format!(
                "and {left} more, {foreign} of them {FOREIGN}, which do not all fit here: {REST}"
            )
        } else {
            format!("and {left} more that do not fit here: {REST}")
        };
        let none = format!("{first} they do not fit here, {REST}");
        let lines = if shown == 0 {
            vec![&*none]
        } else {
            [&[first], &places[..shown], &[&*rest]].concat()
        };
        Some([lines, others].concat().join("\n"))
    };
    let mut fewer = success.clone();
    let mut any = false;
    let own = fewer.meta.warnings.iter_mut();
    for warning in own.filter(|warning| warning.code == UNRESOLVED) {
        let shorter = cut(&warning.message);
        any |= shorter.is_some();
        warning.message = shorter.unwrap_or(std::mem::take(&mut warning.message));
    }
    let groups = fewer
        .result
        .get_mut("symbols")
        .and_then(Value::as_array_mut);
    let theirs = groups
        .into_iter()
        .flatten()
        .filter_map(|group| group.get_mut("meta")?.get_mut("warnings")?.as_array_mut())
        .flatten();
    for warning in theirs.filter(|warning| warning["code"] == UNRESOLVED) {
        let shorter = warning["message"].as_str().and_then(cut);
        any |= shorter.is_some();
        if let Some(shorter) = shorter {
            warning["message"] = json!(shorter);
        }
    }
    any.then_some(fewer)
}

/// The answer with half of the candidates of each symbol that has failed; `None` when there are none.
fn with_fewer_candidates(success: &Success) -> Option<Success> {
    let mut fewer = success.clone();
    let groups = fewer.result.get_mut("symbols")?.as_array_mut()?;
    let mut any = false;
    for group in groups {
        let count = group["error"]["candidates"].as_array().map_or(0, Vec::len);
        if count > 0 {
            let error = &mut group["error"];
            error["candidates"] = first(&error["candidates"], count / 2);
            error["candidatesTruncated"] = json!(true);
            any = true;
        }
    }
    any.then_some(fewer)
}

/// The answer without what it says of places that are no uses, and of the files the rest is in; `None` when it says
/// nothing of them.
fn without_extras(success: &Success) -> Option<Success> {
    let mut shorter = success.clone();
    let result = &mut shorter.result;
    let lists: Vec<&mut Value> = if result["symbols"].is_array() {
        let groups = result["symbols"].as_array_mut().into_iter().flatten();
        groups.filter_map(|group| group.get_mut("refs")).collect()
    } else if result["target"].is_object() {
        vec![&mut result["refs"]]
    } else {
        vec![result]
    };
    let mut said = false;
    for list in lists.into_iter().filter_map(Value::as_object_mut) {
        let elsewhere = list.remove("elsewhere");
        let page = list.get_mut("page").and_then(Value::as_object_mut);
        let left = page.and_then(|page| page.remove("left"));
        said |= elsewhere.is_some() || left.is_some();
    }
    said.then_some(shorter)
}

/// `count` items of the workspaces of one answer, taken from each in turn, so that one with many does not push out the rest.
pub fn share(groups: &[Value], count: usize, reason: &str) -> Vec<Value> {
    let sizes = group_sizes(groups);
    let kept = even_parts(&sizes, count);
    let mut groups = groups.to_vec();
    for ((group, kept), size) in groups.iter_mut().zip(kept).zip(sizes) {
        if kept < size {
            group["items"] = first(&group["items"], kept);
            mark_group_cut(group, reason);
        }
    }
    groups
}

/// The answer about several symbols: the uses of all are cut first, then the diagnostics, then the sources.
fn shrink_groups(
    success: &mut Success,
    mut groups: Vec<Value>,
    parts: &[(&str, &str)],
    max_bytes: usize,
    render: impl Fn(&Success) -> String,
) -> Option<String> {
    for &(part, field) in parts {
        let total = groups.iter().map(|group| size(&group[part][field])).sum();
        let mut with = |count: usize| {
            let shared = share_part(&groups, (part, field), count);
            success.result["symbols"] = json!(shared);
            render(success)
        };
        // Even with no use shown: how many each has, and what failed, is worth an answer.
        let count = largest(total, |count| with(count).len() <= max_bytes);
        let text = with(count);
        if text.len() <= max_bytes {
            return Some(text);
        }
        groups = share_part(&groups, (part, field), 0);
    }
    None
}

/// How many entries a list or lines a source has. One line has no place to be cut, but can be left out.
fn size(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.len(),
        Value::String(source) if !source.is_empty() => line_ends(source).len() + 1,
        _ => 0,
    }
}

/// The same as `share` for one part of what is said of several symbols, whose lists have pages.
fn share_part(groups: &[Value], (part, field): (&str, &str), count: usize) -> Vec<Value> {
    let size = |group: &Value| size(&group[part][field]);
    let sizes: Vec<usize> = groups.iter().map(size).collect();
    // The shortest source first, or a very long line of one would leave no room for the others.
    let weight = |at: &usize| groups[*at][part][field].as_str().map_or(0, str::len);
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_by_key(weight);
    let ordered: Vec<usize> = order.iter().map(|at| sizes[*at]).collect();
    let mut kept = vec![0; groups.len()];
    for (at, count) in order.into_iter().zip(even_parts(&ordered, count)) {
        kept[at] = count;
    }
    let mut groups = groups.to_vec();
    for ((group, kept), size) in groups.iter_mut().zip(kept).zip(sizes) {
        if kept < size {
            let list = &mut group[part];
            let whole = (list[field].clone(), list["page"].clone());
            keep_first(list, field, &whole, kept);
            if list["status"].is_string() {
                mark_cut(list);
            } else if field == "files" {
                list["filesTruncated"] = json!(true);
            }
            mark_group_cut(group, "max_output_bytes");
        }
    }
    groups
}

/// How many entries each list keeps when all keep `count`: one of each in turn.
fn even_parts(sizes: &[usize], count: usize) -> Vec<usize> {
    let mut kept = vec![0; sizes.len()];
    let mut left = count;
    for round in 0..sizes.iter().copied().max().unwrap_or_default() {
        for (kept, size) in kept.iter_mut().zip(sizes) {
            if round < *size && left > 0 {
                *kept += 1;
                left -= 1;
            }
        }
    }
    kept
}

/// How many items each workspace has; one that failed has none.
fn group_sizes(groups: &[Value]) -> Vec<usize> {
    let size = |group: &Value| group["items"].as_array().map_or(0, Vec::len);
    groups.iter().map(size).collect()
}

fn mark_group_cut(group: &mut Value, reason: &str) {
    group["status"] = json!("partial");
    let meta = &mut group["meta"];
    meta["completeness"] = json!(Completeness::Partial);
    meta["truncated"] = json!(true);
    let earlier = meta["truncationReason"].as_str().unwrap_or_default();
    let mut reasons: Vec<&str> = earlier
        .split(',')
        .filter(|known| !known.is_empty())
        .collect();
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
    let reasons = reasons.join(",");
    meta["truncationReason"] = json!(reasons);
}

/// Where a source can be cut: after each of its lines but the last.
fn line_ends(source: &str) -> Vec<usize> {
    source
        .match_indices('\n')
        .map(|(at, _)| at + 1)
        .filter(|end| *end < source.len())
        .collect()
}

/// Cuts the parts of an answer one after another, each only when the ones before it are empty and that was not enough.
fn shrink_parts(
    success: &mut Success,
    parts: &[(&str, &str)],
    max_bytes: usize,
    render: impl Fn(&Success) -> String,
) -> Option<String> {
    for &(part, field) in parts {
        let whole = success.result[part][field].clone();
        let Some(entries) = entries(&whole) else {
            continue;
        };
        let whole = (whole, success.result[part]["page"].clone());
        mark_cut(&mut success.result[part]);
        let mut with = |count: usize| {
            keep_first(&mut success.result[part], field, &whole, count);
            render(success)
        };
        let count = largest(entries, |count| with(count).len() <= max_bytes);
        let text = with(count);
        if text.len() <= max_bytes {
            return Some(text);
        }
    }
    None
}

/// How many entries of a list or lines of a source can stay; `None` when there is nothing to cut.
fn entries(value: &Value) -> Option<usize> {
    match value {
        Value::Array(items) => (!items.is_empty()).then_some(items.len()),
        Value::String(source) => Some(line_ends(source).len()),
        _ => None,
    }
}

/// Cuts a list or a source to its first `count` entries. `whole` is what it was, and its `page` when it has pages.
fn keep_first(part: &mut Value, field: &str, (whole, page): &(Value, Value), count: usize) {
    part[field] = first(whole, count);
    let Some(part) = part.as_object_mut().filter(|_| page.is_object()) else {
        return;
    };
    // An attempt with another count may have come before.
    part.remove("page");
    // With nothing shown the next page is the first, for which nobody needs an offset, and there is no room to spare.
    if count > 0 {
        let mut page = shortened(page, count);
        if page["left"].is_array() {
            let dropped = whole.as_array().map_or(&[][..], |items| &items[count..]);
            page["left"] = files_left(dropped, &page["left"]);
        }
        part.insert("page".to_owned(), page);
    }
}

/// How many uses of each file are not shown: those just dropped, and those that no longer fitted the page.
fn files_left(dropped: &[Value], known: &Value) -> Value {
    let mut files: Vec<Value> = Vec::new();
    let one = json!(1);
    let dropped = dropped.iter().map(|item| (item, &one));
    let known = known.as_array().into_iter().flatten();
    for (item, count) in dropped.chain(known.map(|file| (file, &file["count"]))) {
        let count = count.as_u64().unwrap_or_default();
        match files.last_mut().filter(|last| last["file"] == item["file"]) {
            Some(last) => last["count"] = json!(last["count"].as_u64().unwrap_or_default() + count),
            None => {
                let mut file = json!({"file": item["file"], "count": count});
                if item["external"] == true {
                    file["external"] = json!(true);
                }
                files.push(file);
            }
        }
    }
    json!(files)
}

pub fn first(value: &Value, count: usize) -> Value {
    match value {
        Value::Array(items) => json!(items[..count]),
        Value::String(source) => {
            let ends = line_ends(source);
            let end = count.checked_sub(1).map_or(0, |last| ends[last]);
            json!(source[..end])
        }
        _ => Value::Null,
    }
}

/// A part that is worse than partial stays so.
fn mark_cut(part: &mut Value) {
    if part["status"] == "ok" {
        part["status"] = json!("partial");
    }
    let earlier = part["reason"].as_str();
    part["reason"] = json!(match earlier {
        // `apply` has several lists in one part.
        Some(earlier) if earlier.ends_with("output_budget") => earlier.to_owned(),
        Some(earlier) => format!("{earlier},output_budget"),
        None => "output_budget".to_owned(),
    });
}

/// Without its files the answer is given even over the limit: it names a preview, or a write that has happened, and a
/// refusal would hide that.
fn shrink_files(
    success: &mut Success,
    max_bytes: usize,
    render: impl Fn(&Success) -> String,
) -> Option<String> {
    let files = success.result.get("files")?.as_array()?.clone();
    success.result["filesTruncated"] = json!(true);
    let mut with = |count: usize| {
        success.result["files"] = json!(files[..count]);
        render(success)
    };
    let count = largest(files.len(), |count| with(count).len() <= max_bytes);
    Some(with(count))
}

/// The text with the most entries that fits, and at least one.
fn shrink(
    entries: usize,
    max_bytes: usize,
    mut render: impl FnMut(usize) -> String,
) -> Option<String> {
    let count = largest(entries, |count| {
        count == 0 || render(count).len() <= max_bytes
    });
    (count > 0).then(|| render(count))
}

/// The largest count up to `entries` that fits, or 0. A binary search: one more entry never makes the text shorter.
fn largest(entries: usize, mut fits: impl FnMut(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, entries);
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let fitting = fits(middle);
        if fitting {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    low
}

fn success_json(success: &Success) -> String {
    let envelope = json!({
        "schemaVersion": SCHEMA_VERSION,
        "ok": true,
        "command": success.command,
        "workspace": success.workspace,
        "result": success.result,
        "meta": meta_json(&success.meta),
    });
    format!("{envelope}\n")
}

pub fn meta_json(meta: &Meta) -> Value {
    let mut shown = json!({
        "server": meta.server,
        "completeness": meta.completeness,
        "truncated": meta.truncated.is_some(),
        "warnings": meta.warnings,
    });
    if let Some(reason) = &meta.truncated {
        shown["truncationReason"] = json!(reason);
    }
    if let Some(timings) = &meta.timings {
        shown["timings"] = timings.clone();
    }
    shown
}

fn failure_json(command: Option<&str>, workspace: Option<&str>, failure: &Failure) -> String {
    let mut envelope = json!({
        "schemaVersion": SCHEMA_VERSION,
        "ok": false,
        "command": command,
        "error": {"code": failure.code, "message": failure.message, "retry": failure.retry},
    });
    if let Some(workspace) = workspace {
        envelope["workspace"] = json!(workspace);
    }
    if !failure.data.is_null() {
        envelope["error"]["data"] = failure.data.clone();
    }
    if let Some(backend) = &failure.backend {
        envelope["error"]["backend"] = backend.clone();
    }
    format!("{envelope}\n")
}

/// The files of a preview or of what was written, and the diff at the end.
fn changes(text: &mut String, result: &Value, files: &[Value], short: bool) {
    let mut rest = result.clone();
    if let Some(rest) = rest.as_object_mut() {
        rest.retain(|name, _| !["files", "diff", "diagnostics"].contains(&name.as_str()));
    }
    fields(text, "", &rest);
    for file in files {
        let detail = file.get("edits").or(file.get("digest"));
        let name = file["file"].as_str().unwrap_or_default();
        fields(text, name, detail.unwrap_or(&Value::Null));
    }
    let diff = result["diff"].as_str().unwrap_or_default();
    if short {
        // In a rename the lines around the change tell nothing, and they are most of the text.
        line(
            text,
            "only the changed lines; `scia preview show` has those around them",
        );
        text.push_str(&changed_lines(diff));
    } else {
        text.push_str(diff);
    }
    if result["diagnostics"].is_object() {
        changed_diagnostics(text, &result["diagnostics"]);
    }
    // Agents read a long preview through `tail`, and then its ID was lost.
    let id = result["previewId"].as_str().filter(|_| !diff.is_empty());
    if let Some(id) = id {
        let next = if id.ends_with(UNCHECKED) {
            format!(
                "look at each line that the rename listed under still_mentioned, then write it with: scia apply {id} --mentions-checked"
            )
        } else {
            // Only the project's own checker would tell else, and that is a step more. In Rust it has to be asked anyway.
            let checked = |file: &Value| {
                let name = file["file"].as_str().unwrap_or_default();
                has_extension(name, &SCRIPTS) || has_extension(name, &COMPONENTS)
            };
            let option = if !short && files.iter().any(checked) {
                " --diagnostics"
            } else {
                ""
            };
            format!("write it with: scia apply {id}{option}")
        };
        line(text, &next);
    }
}

/// A unified diff without its context: a head for each run of changed lines, as `diff -U0` gives it.
fn changed_lines(diff: &str) -> String {
    let mut short = String::new();
    let (mut old, mut new) = (Side::default(), Side::default());
    let mut in_run = false;
    for text in diff.split_inclusive('\n') {
        // The mark of a last line without a line end belongs to the line before it.
        if text.starts_with('\\') {
            short.push_str(if in_run { text } else { "" });
            continue;
        }
        // Within a hunk every line is one of the source, also one that looks like a header.
        let in_hunk = old.left > 0 || new.left > 0;
        if !in_hunk && let Some(sides) = hunk(text) {
            (old, new) = sides;
            in_run = false;
            continue;
        }
        let changed = in_hunk && text.starts_with(['-', '+']);
        if changed && !in_run {
            // Writing to a String cannot fail.
            let _ = writeln!(short, "@@ -{} +{} @@", old.line, new.line);
        }
        in_run = changed;
        let context = in_hunk && !changed;
        if context || (changed && text.starts_with('-')) {
            old.pass();
        }
        if context || (changed && text.starts_with('+')) {
            new.pass();
        }
        if !context {
            short.push_str(text);
        }
    }
    short
}

/// The next line of one side of a hunk, and how many of its lines are still to come.
#[derive(Default)]
struct Side {
    line: usize,
    left: usize,
}

impl Side {
    /// Reads `12,7`, or `12` for a single line.
    fn parse(text: &str) -> Option<Self> {
        let (line, left) = text.split_once(',').unwrap_or((text, "1"));
        Some(Self {
            line: line.parse().ok()?,
            left: left.parse().ok()?,
        })
    }

    fn pass(&mut self) {
        self.line += 1;
        self.left = self.left.saturating_sub(1);
    }
}

/// Both sides of `@@ -12,7 +12,7 @@`.
fn hunk(line: &str) -> Option<(Side, Side)> {
    let (sides, _) = line.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = sides.split_once(" +")?;
    Side::parse(old).zip(Side::parse(new))
}

fn changed_diagnostics(text: &mut String, delta: &Value) {
    let list = |name: &str| delta[name].as_array().map_or(&[][..], Vec::as_slice);
    let status = delta["status"].as_str().unwrap_or_default();
    let reason = delta["reason"].as_str();
    let reason = reason.map_or(String::new(), |reason| format!(" ({reason})"));
    line(text, &format!("diagnostics: {status}{reason}"));
    for (name, mark) in [("new", ""), ("gone", ""), ("unchecked", "! ")] {
        for item in list(name) {
            let reason = item["reason"].as_str();
            let reason = reason.map_or(String::new(), |reason| format!("  {reason}"));
            line(
                text,
                &format!("{mark}{name}  {}{reason}", location_line(item)),
            );
        }
    }
    let users = list("users").len();
    if status == "ok" && list("new").is_empty() {
        let users = match users {
            0 => String::new(),
            1 => " and in the one that may use what changed".to_owned(),
            users => format!(" and in the {users} that may use what changed"),
        };
        line(
            text,
            &format!("no new diagnostics in the changed files{users}"),
        );
    }
    let more = delta["moreUsers"].as_u64().unwrap_or_default();
    if more > 0 {
        let message = format!("! {more} more files may use what changed and were not checked");
        line(text, &message);
    }
}

fn success_compact(success: &Success) -> String {
    let result = &success.result;
    let mut text = String::new();
    // Before all else: who does not see that there is more takes the page for the whole.
    let reason = success.meta.truncated.as_deref();
    page_lines(
        &mut text,
        success.command,
        result,
        reason,
        "make the same call with",
    );
    // Agents read a long answer through `head`, and a warning at its end cost them another step.
    meta_lines(&mut text, &meta_json(&success.meta));
    match success.command {
        "refs" | "inspect" if result["symbols"].is_array() => {
            let groups = result["symbols"].as_array();
            let groups = groups.map_or(&[][..], Vec::as_slice);
            each_symbol(&mut text, success.command, groups);
        }
        "refs" if result["files"].is_array() => counts(&mut text, result),
        "refs" => references(&mut text, result),
        "calls" => calls(&mut text, result),
        "changes" => forgotten(&mut text, result),
        "definition" | "declaration" | "type-definition" | "implementations" => {
            let items = result["items"].as_array().map_or(&[][..], Vec::as_slice);
            if items.is_empty() {
                line(&mut text, "! the server knows of none");
            }
            for item in items {
                line(&mut text, &location_line(item));
            }
        }
        "hover" => hover(&mut text, result),
        "diagnostics" => diagnostics(&mut text, result),
        "inspect" => inspected(&mut text, result),
        "actions" => actions(&mut text, result),
        "doctor" => examined(&mut text, result),
        "schema" => described(&mut text, result),
        "setup" => set_up(&mut text, result),
        "gain" => gained(&mut text, result),
        "skill install" => installed(&mut text, result),
        "find" if result["workspaces"].is_array() => {
            let groups = result["workspaces"].as_array();
            workspaces(&mut text, groups.map_or(&[][..], Vec::as_slice));
        }
        _ if result["files"].is_array() => {
            let files = result["files"].as_array().map_or(&[][..], Vec::as_slice);
            let short = success.command == "rename";
            changes(&mut text, result, files, short);
        }
        _ => symbols(&mut text, result),
    }
    text
}

/// Which part of a list or a source this is, and how to get the next.
fn page_lines(text: &mut String, command: &str, result: &Value, reason: Option<&str>, again: &str) {
    // What it lists, and how to find what the server or a limit has kept out of the list.
    let (what, others) = match command {
        "refs" => ("uses", "search the text for the others"),
        "calls" => ("functions", "ask about one of these for more"),
        "read" => ("lines", ""),
        "find" => ("symbols", "a longer name or a text search finds others"),
        _ => ("symbols", ""),
    };
    if result["workspaces"].is_array() && reason.is_some() {
        line(
            text,
            "! NOT COMPLETE: only the best matches of each workspace; ask one alone for more",
        );
    }
    if let Some(reason) = reason.filter(|_| command == "refs" && result["files"].is_array()) {
        let told = format!("! NOT COMPLETE: some uses are in no count ({reason}); {others}");
        line(text, &told);
    }
    // Of what `find` gives, the first page is mostly enough.
    let ranked = command == "find";
    let cut = if ranked {
        "the best matches first"
    } else {
        "NOT COMPLETE"
    };
    if let Some((range, next)) = page_of(result, what) {
        let told = match (next, reason) {
            (Some(next), _) => {
                format!("! {cut}: {range}; for the next ones {again} offset {next}")
            }
            (None, Some(reason)) => {
                format!("! NOT COMPLETE: {range}, and no more can be listed ({reason}); {others}")
            }
            (None, None) if result["page"]["offset"] == 0 => String::new(),
            (None, None) => format!("{range}: the last page"),
        };
        if !told.is_empty() {
            line(text, &told);
        }
    }
    for (part, field, what, command) in [
        ("refs", "items", "uses", "refs"),
        ("refs", "files", "files", "refs"),
        ("source", "source", "lines", "read"),
        ("diagnostics", "items", "diagnostics", "diagnostics"),
    ] {
        let part = &result[part];
        if part[field].is_null() {
            continue;
        }
        let call = format!("call `{command}` with the same symbol");
        let next = page_of(part, what).and_then(|(range, next)| Some((range, next?)));
        let reason = part["reason"].as_str().unwrap_or_default();
        if let Some((range, next)) = next {
            let told =
                format!("! NOT COMPLETE: {range}; for the next ones {call} and offset {next}");
            line(text, &told);
        } else if reason.ends_with("output_budget") {
            let told = format!("! NOT COMPLETE: {what} were left out; for all of them {call}");
            line(text, &told);
        } else if reason.ends_with("server_limit") {
            let told = format!(
                "! NOT COMPLETE: the server lists no more {what}; search the text for the others"
            );
            line(text, &told);
        }
    }
}

/// Such as `uses 1-100 of 315`, and the offset of the next page.
fn page_of<'a>(list: &'a Value, what: &str) -> Option<(String, Option<&'a str>)> {
    let page = &list["page"];
    let offset = page["offset"].as_u64()?;
    let source = list["source"].as_str().unwrap_or_default();
    let lines = source.split_inclusive('\n').count();
    let shown = list["items"].as_array().map_or(lines, Vec::len);
    let total = page["total"].as_u64();
    let total = total.map_or(String::new(), |total| format!(" of {total}"));
    let (first, last) = (offset + 1, offset + shown as u64);
    let range = match shown {
        0 => format!("no {what}"),
        _ => format!("{what} {first}-{last}{total}"),
    };
    Some((range, page["next"].as_str()))
}

fn meta_lines(text: &mut String, meta: &Value) {
    for warning in meta["warnings"].as_array().into_iter().flatten() {
        let field = |name: &str| warning[name].as_str().unwrap_or_default();
        // One about places has a line for each.
        let mut lines = field("message").lines();
        let first = lines.next().unwrap_or_default();
        line(text, &format!("! warning {}: {first}", field("code")));
        for more in lines {
            line(text, &format!("!   {more}"));
        }
    }
    if meta["completeness"] == "partial" {
        line(text, "! partial");
    }
    if let Some(reason) = meta["truncationReason"].as_str() {
        line(text, &format!("! truncated: {reason}"));
    }
    if let Some(timings) = meta.get("timings") {
        line(text, &format!("timings  {timings}"));
    }
}

/// How what is said of one of several symbols begins.
const ONE_SYMBOL: &str = "symbol ";

fn each_symbol(text: &mut String, command: &str, groups: &[Value]) {
    for group in groups {
        let field = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        line(text, &format!("{ONE_SYMBOL}{}", field(&group["symbol"])));
        if group["status"] == "failed" {
            let error = &group["error"];
            let told = format!(
                "error {}: {}",
                field(&error["code"]),
                field(&error["message"])
            );
            line(text, &told);
            for candidate in error["candidates"].as_array().into_iter().flatten() {
                line(text, &format!("  {}", symbol_line(candidate, &Value::Null)));
            }
            if error["candidatesTruncated"] == true {
                line(text, "  and more");
            }
            continue;
        }
        let (refs, meta) = (&group["refs"], &group["meta"]);
        if command == "inspect" {
            page_lines(text, command, group, None, "");
            meta_lines(text, meta);
            inspected(text, group);
            continue;
        }
        let reason = meta["truncationReason"].as_str();
        let alone = "call `refs` with this symbol alone and";
        page_lines(text, "refs", refs, reason, alone);
        let nothing = refs["items"].as_array().is_some_and(Vec::is_empty);
        if nothing && reason.is_some() {
            let told = "! NOT COMPLETE: its uses are left out: call `refs` with this symbol alone";
            line(text, told);
        }
        meta_lines(text, meta);
        if refs["files"].is_array() {
            counts(text, refs);
        } else {
            references(text, refs);
        }
    }
}

/// The text of an answer about the symbols `names`, for each its own; any other is one.
pub fn of_each_symbol<'a>(answer: &'a str, names: &[String]) -> Vec<&'a str> {
    // Only the next one: a line of a source may look like the head of a symbol.
    let mut names = names
        .iter()
        .map(|name| format!("{ONE_SYMBOL}{name}"))
        .peekable();
    let mut starts: Vec<usize> = Vec::new();
    let mut at = 0;
    for line in answer.split_inclusive('\n') {
        let head = names.next_if(|head| head == line.trim_end_matches('\n'));
        if head.is_some() {
            starts.push(at);
        }
        at += line.len();
    }
    // What stands before the first belongs to it.
    let ends = starts.iter().skip(1).copied().chain([answer.len()]);
    let begins = [0].into_iter().chain(starts.iter().skip(1).copied());
    begins
        .zip(ends)
        .map(|(from, to)| &answer[from..to])
        .collect()
}

/// Whether the text of one of several symbols tells why there is no answer.
pub fn tells_failure(of_symbol: &str) -> bool {
    let mut lines = of_symbol
        .lines()
        .skip_while(|line| !line.starts_with(ONE_SYMBOL));
    lines.nth(1).is_some_and(|line| line.starts_with("error "))
}

/// Each workspace under its own root, because the files in the lines are relative to it.
fn workspaces(text: &mut String, groups: &[Value]) {
    for group in groups {
        let field = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        line(text, &format!("workspace {}", field(&group["workspace"])));
        if group["status"] == "failed" {
            let error = &group["error"];
            let told = format!("! {}: {}", field(&error["code"]), field(&error["message"]));
            line(text, &told);
            continue;
        }
        meta_lines(text, &group["meta"]);
        let cut = group["meta"]["truncated"] == true;
        if cut && group["items"].as_array().is_none_or(Vec::is_empty) {
            line(text, "! no symbols shown");
        } else {
            symbols(text, group);
        }
    }
}

fn symbols(text: &mut String, result: &Value) {
    if let Some(items) = result["items"].as_array() {
        if items.is_empty() {
            line(text, "! no symbols");
        }
        for item in items {
            let mut shown = symbol_line(item, &result["file"]);
            if let Some(count) = item["folded"].as_u64() {
                shown.push_str(&format!("  {count} symbols inside, listed with --tests"));
            }
            line(text, &shown);
        }
    } else if let Some(source) = result["source"].as_str() {
        line(text, &symbol_line(result, &Value::Null));
        block(text, source);
    } else {
        fields(text, "", result);
    }
}

fn examined(text: &mut String, result: &Value) {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let ready = result["ready"] == true;
    line(text, if ready { "ready" } else { "not ready" });
    let sessions = list(&result["sessions"]);
    for server in list(&result["servers"]) {
        let name = server["name"].as_str().unwrap_or_default();
        let mut shown = format!("server {name}");
        if server["default"] == true {
            shown.push_str("  default");
        }
        for known in [&server["executable"], &server["refusal"]] {
            if let Some(known) = known.as_str() {
                shown.push_str("  ");
                shown.push_str(known);
            }
        }
        for session in sessions
            .iter()
            .filter(|session| session["server"] == server["name"])
        {
            let state = session["state"].as_str().unwrap_or_default();
            let indexing = session["indexing"] == true;
            shown.push_str(&format!(
                "  {state}{}",
                if indexing { ", indexing" } else { "" }
            ));
        }
        line(text, &shown);
    }
    problems(text, result);
    let capabilities = result["capabilities"].as_object();
    let unsupported: Vec<&str> = capabilities
        .into_iter()
        .flatten()
        .filter(|(_, supported)| **supported == false)
        .map(|(command, _)| command.as_str())
        .collect();
    if !unsupported.is_empty() {
        let unsupported = unsupported.join(", ");
        line(
            text,
            &format!("! the server does not support: {unsupported}"),
        );
    }
}

fn described(text: &mut String, result: &Value) {
    let field = |item: &Value, name: &str| item[name].as_str().unwrap_or_default().to_owned();
    for command in result["commands"].as_array().into_iter().flatten() {
        let described = format!(
            "{}  {}",
            field(command, "name"),
            field(command, "description")
        );
        line(text, &described);
    }
    for exit in result["exitCodes"].as_array().into_iter().flatten() {
        let meaning = format!("exit {}  {}", exit["code"], field(exit, "meaning"));
        line(text, &meaning);
    }
    if result["command"].is_string() {
        let head = format!(
            "{}  {}",
            field(result, "command"),
            field(result, "description")
        );
        line(text, &head);
    }
    for argument in result["arguments"].as_array().into_iter().flatten() {
        let required = argument["required"] == true;
        let mut shown = format!(
            "  {}  {}{}",
            field(argument, "name"),
            field(argument, "kind"),
            if required { ", required" } else { "" }
        );
        for name in ["values", "default"] {
            if !argument[name].is_null() {
                shown.push_str(&format!("  {name} {}", argument[name]));
            }
        }
        line(
            text,
            &format!("{shown}  {}", field(argument, "description")),
        );
    }
    for one_of in result["requiresOneOf"].as_array().into_iter().flatten() {
        line(text, &format!("  requires one of {one_of}"));
    }
    for name in ["result", "envelope"] {
        if !result[name].is_null() {
            line(text, &format!("{name}  {}", result[name]));
        }
    }
}

fn problems(text: &mut String, result: &Value) {
    for problem in result["problems"].as_array().into_iter().flatten() {
        let field = |name: &str| problem[name].as_str().unwrap_or_default();
        let head = format!("! {}: {}", field("code"), field("message"));
        // The text of a configuration file is to be copied as it is.
        if field("fix").contains('\n') {
            line(text, &format!("{head}; fix:"));
            block(text, field("fix"));
        } else {
            line(text, &format!("{head}; fix: {}", field("fix")));
        }
    }
}

/// What `scia setup --remove` did with each thing.
pub fn taken_back(items: &[Value]) -> String {
    let mut text = String::new();
    for item in items {
        let word = |name: &str| item[name].as_str().unwrap_or_default();
        line(&mut text, &format!("{}  {}", word("action"), word("what")));
        if !word("said").is_empty() {
            line(&mut text, &format!("  {}", word("said")));
        }
    }
    text
}

fn set_up(text: &mut String, result: &Value) {
    if let Some(items) = result["items"].as_array() {
        text.push_str(&taken_back(items));
        let next = result["next"].as_str().unwrap_or_default();
        return line(text, &format!("next: {next}"));
    }
    let word = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let list = |name: &str| result[name].as_array().cloned().unwrap_or_default();
    let config = &result["config"];
    let shown = format!("{}  {}", word(&config["path"]), word(&config["action"]));
    line(text, &shown);
    if let Some(old) = config["old"].as_str() {
        line(
            text,
            &format!("  what it held before is in {old}: copy from there what you had added"),
        );
    }
    for server in list("servers") {
        let executable = word(&server["executable"]);
        let shown = format!("  server {}  {executable}", word(&server["name"]));
        line(text, shown.trim_end());
    }
    problems(text, result);
    for client in list("clients") {
        let (name, action) = (word(&client["client"]), word(&client["action"]));
        let command = word(&client["command"]);
        line(text, &format!("{name}  {action}  {command}"));
        if action == "failed" {
            block(text, &word(&client["said"]));
        }
        let hint = &client["hint"];
        if hint.is_object() {
            let (action, directory) = (word(&hint["action"]), word(&hint["directory"]));
            let said = word(&hint["said"]);
            line(
                text,
                &format!("  hint after a text search  {action}  {directory}{said}"),
            );
            let off = match name.as_str() {
                "claude" => "`claude plugin disable scia-hint@skills-dir`",
                _ => "`\"plugins\": [\"-scia-hint\"]` in opencode.json",
            };
            if action != "failed" {
                line(text, &format!("    off with {off}"));
            }
        }
    }
    line(text, &format!("next: {}", word(&result["next"])));
}

fn gained(text: &mut String, result: &Value) {
    line(text, result["line"].as_str().unwrap_or_default());
    let Some(projects) = result["projects"].as_array() else {
        return;
    };
    let tokens = |of: &Value, name: &str| rounded(of[name].as_i64().unwrap_or_default());
    let shown = format!(
        "{} questions about a name. A text search for these names gives ~{} tokens, scia gave ~{} and ~{} of its own descriptions.",
        result["questions"],
        tokens(result, "searchTokens"),
        tokens(result, "answerTokens"),
        tokens(result, "descriptionTokens"),
    );
    line(text, &shown);
    for project in projects {
        let path = project["project"].as_str().unwrap_or_default();
        let (saved, questions) = (tokens(project, "savedTokens"), &project["questions"]);
        line(
            text,
            &format!("  ~{saved} tokens  {questions} questions  {path}"),
        );
    }
    let more = result["projectsNotShown"].as_u64().unwrap_or_default();
    if more > 0 {
        line(text, &format!("  and {more} more projects"));
    }
    line(
        text,
        "An estimate, 4 bytes a token: what an agent would have read without scia nobody knows. Counted are `refs`, `inspect` and `calls` through MCP.",
    );
}

fn installed(text: &mut String, result: &Value) {
    line(text, result["directory"].as_str().unwrap_or_default());
    for file in result["files"].as_array().into_iter().flatten() {
        let field = |name: &str| file[name].as_str().unwrap_or_default();
        line(text, &format!("  {}  {}", field("file"), field("action")));
    }
    let next = result["next"].as_str().unwrap_or_default();
    line(text, &format!("next: {next}"));
    block(text, result["instructions"].as_str().unwrap_or_default());
}

/// Text of several lines as it is, closed by a line end.
fn block(text: &mut String, content: &str) {
    text.push_str(content);
    if !content.is_empty() && !content.ends_with('\n') {
        text.push('\n');
    }
}

fn hover(text: &mut String, result: &Value) {
    if let Some(path) = result["path"].as_str() {
        line(text, path);
    }
    match result["text"].as_str() {
        Some(content) => block(text, content),
        None => line(text, "! no hover"),
    }
}

/// What a server lists is what it knows of, so the count names its scope.
fn references(text: &mut String, result: &Value) {
    let items = result["items"].as_array().map_or(&[][..], Vec::as_slice);
    let page = &result["page"];
    let known = page["total"].as_u64().unwrap_or(items.len() as u64);
    elsewhere(text, &result["elsewhere"]);
    searched(text, &result["searched"]);
    line(text, &count_line(result, known));
    let left = page["left"].as_array().map_or(&[][..], Vec::as_slice);
    if !left.is_empty() {
        files_not_shown(text, left);
    }
    for item in items {
        line(text, &format!("  {}", location_line(item)));
    }
}

/// `listed` is how many there are at least, when the server did not list all.
fn count_line(result: &Value, listed: u64) -> String {
    let count = |total: &Value, listed: u64| match total.as_u64() {
        Some(total) => total.to_string(),
        None => format!("at least {listed}"),
    };
    let here = count(&result["total"], listed);
    // What a server lists is what it knows of. That says nothing where it has read all.
    let searched = &result["searched"];
    let scope = if searched["whole"] == true && searched["outside"].is_null() {
        ""
    } else {
        " (LSP scope)"
    };
    match result["in"]["path"].as_str() {
        Some(path) => {
            let all = result["in"]["of"].as_u64();
            let all = all.map_or(String::new(), |all| format!(" of {all}"));
            format!("{here}{all} references{scope}, those in {path}")
        }
        None => format!("{here} references{scope}"),
    }
}

/// Where the uses are that the next pages have: often one of these files is all that is wanted.
fn files_not_shown(text: &mut String, files: &[Value]) {
    let count = |file: &Value| file["count"].as_u64().unwrap_or_default();
    let (named, more) = files.split_at(files.len().min(MAX_FILES_LEFT));
    let mut told: Vec<String> = named
        .iter()
        .map(|file| {
            format!(
                "{} {}",
                file["file"].as_str().unwrap_or_default(),
                count(file)
            )
        })
        .collect();
    if !more.is_empty() {
        let uses: u64 = more.iter().map(count).sum();
        told.push(format!("{uses} in {} more files", more.len()));
    }
    let told = told.join(", ");
    line(
        text,
        &format!("not shown: {told}; `--in PATH` gives those of one file or directory"),
    );
}

/// What the other places are that hold the name. It stands before the list, whose end may be cut off, and before the
/// count: between the two it is read as said of the list.
fn elsewhere(text: &mut String, elsewhere: &Value) {
    let total = elsewhere["total"].as_u64().unwrap_or_default();
    if total == 0 {
        return;
    }
    let checked = format!(
        "checked: {total} other places in Rust files look like a use, and the server says that each is another symbol: they are not in the list below"
    );
    line(text, &checked);
    let namesakes = elsewhere["namesakes"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    for namesake in namesakes {
        let field = |name: &str| namesake[name].as_str().unwrap_or_default();
        let place = format!("{}:{}", field("file"), namesake["line"]);
        let (path, code) = (field("path"), field("text"));
        line(text, &format!("  no use: {place} calls `{path}`  {code}"));
    }
    if elsewhere["namesakesTruncated"] == true {
        line(text, "  no use: more lines like these");
    }
    if !namesakes.is_empty() {
        let reason = "  Rust takes the trait's method there although the type has its own: on a reference, one with `&self` comes before one with `self`";
        line(text, reason);
    }
}

/// What `elsewhere` has told, from the text of an answer.
pub fn other_symbols(answer: &str) -> u64 {
    let told = answer.lines().find_map(|line| {
        let (total, _) = line
            .trim_start()
            .strip_prefix("checked: ")?
            .split_once(" other places in ")?;
        total.parse().ok()
    });
    told.unwrap_or_default()
}

/// What was looked into already. What no language server can know is said after that, since it is rare.
fn searched(text: &mut String, searched: &Value) {
    let field = |name: &str| searched[name].as_str().unwrap_or_default();
    let (server, name) = (field("server"), field("name"));
    let mut told = Vec::new();
    let whole = searched["whole"] == true;
    if whole {
        told.push(format!(
            "{server} has read every script and component of this workspace in which git finds `{name}`, with tests and markup."
        ));
    }
    if let Some((_, files)) = some_of(&searched["outside"]) {
        told.push(format!(
            "But the projects of these do not know the definition, so look there with `rg -w {name}`: {files}."
        ));
    }
    if let Some((total, files)) = some_of(&searched["components"]) {
        told.push(if whole {
            format!("It is no use of this symbol in the other components that hold it, {total} in all: {files}.")
        } else {
            format!(
                "{server} has read the other components that hold `{name}` too, {files}, and knows no use of this symbol there."
            )
        });
    }
    if told.is_empty() {
        return;
    }
    let told = told.join(" ");
    line(
        text,
        &format!(
            "checked: {told} No list of uses has those through `any` or a failed import (in scripts `refs` warns of these), of a built copy, of an export under another name, by the name in a string or as an event, or of another type of the same shape"
        ),
    );
}

/// How many files there are, and the first of them.
fn some_of(some: &Value) -> Option<(u64, String)> {
    let total = some["total"].as_u64()?;
    let files = some["files"].as_array().into_iter().flatten();
    let files: Vec<&str> = files.filter_map(Value::as_str).collect();
    let mut named = files.join(", ");
    let more = total - files.len() as u64;
    if more > 0 {
        named.push_str(&format!(" and {more} more"));
    }
    Some((total, named))
}

/// How many uses each file has.
fn counts(text: &mut String, result: &Value) {
    let files = result["files"].as_array().map_or(&[][..], Vec::as_slice);
    let listed: u64 = files.iter().filter_map(|file| file["count"].as_u64()).sum();
    elsewhere(text, &result["elsewhere"]);
    searched(text, &result["searched"]);
    line(text, &count_line(result, listed));
    for file in files {
        line(
            text,
            &format!("  {}  {}", location_line(file), file["count"]),
        );
    }
}

/// How many direct calls there are, in how many functions. Who reads only the list counts its lines, and one line may
/// hold several calls.
fn calls_told(result: &Value, items: &[Value], with: &str) -> String {
    let direct: Vec<u64> = items
        .iter()
        .filter(|item| item["depth"] == 1)
        .map(|item| item["calls"].as_u64().unwrap_or_default())
        .collect();
    let page = &result["page"];
    let here = if page["next"].is_string() || page["offset"].as_u64() > Some(0) {
        "on this page "
    } else if page["total"].is_null() {
        "at least "
    } else {
        ""
    };
    let told = if direct.is_empty() {
        "none".to_owned()
    } else {
        let functions = counted(direct.len() as u64, "function");
        format!(
            "{} {with} {functions}",
            counted(direct.iter().sum(), "call")
        )
    };
    let deeper = if direct.len() < items.len() {
        " directly; the rows with `depth` go through the function after `via`"
    } else {
        ""
    };
    format!("{here}{told}{deeper}")
}

fn calls(text: &mut String, result: &Value) {
    let symbol = result["symbol"].as_str().unwrap_or_default();
    let items = result["items"].as_array().map_or(&[][..], Vec::as_slice);
    let head = match (result["direction"] == "outgoing", items.is_empty()) {
        (false, false) => format!("callers of {symbol}: {}", calls_told(result, items, "in")),
        (true, false) => format!("{symbol} calls: {}", calls_told(result, items, "of")),
        (false, true) => {
            format!(
                "! the server knows of no function that calls {symbol}; `scia refs` has the other uses"
            )
        }
        (true, true) => format!("! the server knows of nothing that {symbol} calls"),
    };
    searched(text, &result["searched"]);
    line(text, &head);
    for item in items {
        let count = item["calls"].as_u64().unwrap_or_default();
        let mut shown = format!("  {}  {} at", location_line(item), counted(count, "call"));
        let lines = item["callLines"].as_array().into_iter().flatten();
        for (at, number) in lines.enumerate() {
            let comma = if at > 0 { "," } else { "" };
            shown.push_str(&format!("{comma} {number}"));
        }
        if item["callLinesTruncated"] == true {
            shown.push_str(", …");
        }
        if let Some(via) = item["via"].as_str() {
            shown.push_str(&format!("  depth {}, via {via}", item["depth"]));
        }
        line(text, &shown);
    }
}

/// What was changed and is used as before, each definition with the lines, then those with nothing left.
fn forgotten(text: &mut String, result: &Value) {
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let field = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let (definitions, items) = (list(&result["definitions"]), list(&result["items"]));
    let left = result["left"].as_u64().unwrap_or_default();
    if (items.len() as u64) < left {
        let told = format!(
            "! NOT COMPLETE: only {} of {left} lines are here",
            items.len()
        );
        line(text, &told);
    }
    let skipped = &result["skipped"];
    if let Some(total) = skipped["total"].as_u64() {
        let names: Vec<String> = list(&skipped["definitions"]).iter().map(field).collect();
        let more = if total > names.len() as u64 {
            ", …"
        } else {
            ""
        };
        let told = format!(
            "! NOT COMPLETE: {total} more definitions were changed and not looked into; ask for the uses of each: {}{more}",
            names.join(", ")
        );
        line(text, &told);
    }
    if let Some(files) = result["filesLeftOut"].as_u64() {
        let told = format!("! NOT COMPLETE: {files} more files were changed and not looked into");
        line(text, &told);
    }
    let base = field(&result["base"]);
    let since = base.get(..12).unwrap_or(&base);
    let count = |name: &str| result[name].as_u64().unwrap_or_default();
    let (files, others, inside) = (count("files"), count("otherFiles"), count("changedInside"));
    let outside = count("outside");
    if outside > 0 {
        let told = format!(
            "! {} of the repository not below this workspace, and not looked into",
            counted(outside, "changed file")
        );
        line(text, &told);
    }
    if files + others + count("filesLeftOut") + outside == 0 {
        let told = format!(
            "nothing is changed since {since}; for the changes of a whole branch name the one that it left, such as `main`"
        );
        line(text, &told);
        return;
    }
    let mut told = format!("since {since}, {} read", counted(files, "changed file"));
    if others > 0 {
        told.push_str(&format!(" and {others} of other languages not read"));
    }
    told.push_str(&match definitions.len() as u64 {
        0 => ": no definition removed or with another signature or type".to_owned(),
        some => {
            let some = counted(some, "definition");
            format!(": {some} removed, moved or with another signature or type")
        }
    });
    if left > 0 {
        let lines = counted(left, "line");
        told.push_str(&format!(
            "; {lines} that may use them not changed: look at each"
        ));
    } else if !definitions.is_empty() {
        told.push_str("; no use is left that the server knows");
    }
    if inside > 0 {
        told.push_str(&format!("; {inside} changed only inside, not looked into"));
    }
    line(text, &told);
    for (index, definition) in definitions.iter().enumerate() {
        let lines = definition["left"].as_u64().unwrap_or_default();
        if lines == 0 {
            continue;
        }
        let uses = definition["uses"].as_u64();
        let uses = uses.map_or(String::new(), |uses| {
            format!("; it has {}", counted(uses, "use"))
        });
        let from = definition["from"].as_str();
        let from = from.map_or(String::new(), |from| format!(" from {from}"));
        let told = format!(
            "{} {}{from}  {}  lines left: {lines}{uses}",
            field(&definition["path"]),
            field(&definition["change"]),
            field(&definition["file"]),
        );
        line(text, &told);
        line(text, &format!("  was  {}", field(&definition["was"])));
        let now = &definition["now"];
        if !now.is_null() && *now != definition["was"] {
            line(text, &format!("  now  {}", field(&definition["now"])));
        }
        for item in items.iter().filter(|item| item["definition"] == index) {
            let mark = match item["doubt"].as_str() {
                Some("unloaded") => "  ? the server has not loaded this file",
                Some(_) => "  ? the server does not know what it is",
                None => "",
            };
            line(text, &format!("  {}{mark}", location_line(item)));
        }
    }
    for (partial, told) in [
        (true, "nothing found, but not every place was looked into"),
        (false, "nothing left"),
    ] {
        let of_these = |one: &&Value| one["left"] == 0 && (one["partial"] == true) == partial;
        let paths = definitions.iter().filter(of_these);
        let paths: Vec<String> = paths.map(|one| field(&one["path"])).collect();
        if !paths.is_empty() {
            line(text, &format!("{told}: {}", paths.join(", ")));
        }
    }
}

/// Such as `1 line` and `2 lines`.
fn counted(count: u64, what: &str) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} {what}{more}")
}

fn actions(text: &mut String, result: &Value) {
    let items = result["items"].as_array().map_or(&[][..], Vec::as_slice);
    if items.is_empty() {
        line(text, "! the server offers nothing there");
    }
    for item in items {
        let field = |name: &str| item[name].as_str();
        let kind = field("kind").unwrap_or("-");
        let mut shown = format!("{kind}  {}", field("title").unwrap_or_default());
        if item["preferred"] == true {
            shown.push_str("  (preferred)");
        }
        if let Some(reason) = field("unavailable") {
            shown.push_str(&format!("  ! {reason}"));
        }
        line(text, &shown);
    }
}

fn diagnostics(text: &mut String, result: &Value) {
    let items = result["items"].as_array().map_or(&[][..], Vec::as_slice);
    for item in items {
        line(text, &location_line(item));
    }
    // In `inspect` the budget may have cut every item.
    let cut = result["status"]
        .as_str()
        .is_some_and(|status| status != "ok");
    let freshness = match (result["freshness"].as_str(), items.is_empty()) {
        (Some("fresh"), true) if !cut => "no diagnostics",
        (Some("fresh"), _) => return,
        (Some("stale"), false) => "! diagnostics stale",
        _ => "! diagnostics unknown",
    };
    line(text, freshness);
}

fn inspected(text: &mut String, result: &Value) {
    let target = &result["target"];
    line(text, &symbol_line(target, &Value::Null));
    if let Some(detail) = target["detail"].as_str() {
        line(text, detail);
    }
    for name in ["source", "refs", "diagnostics"] {
        let part = &result[name];
        let Some(status) = part["status"].as_str() else {
            continue;
        };
        let reason = part["reason"].as_str();
        let reason = reason.map_or(String::new(), |reason| format!(" ({reason})"));
        line(text, &format!("{name}: {status}{reason}"));
        if let Some(source) = part["source"].as_str().filter(|_| name == "source") {
            block(text, source);
        } else if part["files"].is_array() {
            counts(text, part);
        } else if part["items"].is_array() && name == "refs" {
            references(text, part);
        } else if part["items"].is_array() {
            diagnostics(text, part);
        }
    }
}

/// `file:line:column`, then what is known of the place.
fn location_line(item: &Value) -> String {
    let field = |name: &str| item[name].as_str();
    let mut text = field("file").unwrap_or_default().to_owned();
    for number in [&item["line"], &item["column"]] {
        if let Some(number) = number.as_u64() {
            // Writing to a String cannot fail.
            let _ = write!(text, ":{number}");
        }
    }
    let marks = [("external", "(external)"), ("stale", "! stale")];
    let marks = marks.iter().filter(|(name, _)| item[*name] == true);
    let names = ["path", "kind", "symbol", "text", "severity"];
    let code = match &item["code"] {
        Value::Null => None,
        Value::String(code) => Some(code.clone()),
        code => Some(code.to_string()),
    };
    let known = names
        .iter()
        .filter_map(|name| field(name).map(str::to_owned))
        .chain(code)
        .chain(field("message").map(str::to_owned))
        .chain(marks.map(|(_, mark)| (*mark).to_owned()));
    for word in known {
        text.push_str("  ");
        text.push_str(&word);
    }
    if item["type"].is_object() {
        text.push_str("  type in ");
        text.push_str(&location_line(&item["type"]));
    }
    text
}

fn failure_compact(failure: &Failure) -> String {
    let mut text = String::new();
    let head = format!("error {}: {}", failure.code, failure.message);
    line(&mut text, &head);
    for candidate in failure.data["candidates"].as_array().into_iter().flatten() {
        line(&mut text, &symbol_line(candidate, &Value::Null));
    }
    for file in failure.data["files"].as_array().into_iter().flatten() {
        line(&mut text, file.as_str().unwrap_or_default());
    }
    if let Some(items) = failure.data["items"].as_array() {
        text.push_str(&taken_back(items));
    }
    for list in ["uses", "mentions"] {
        for item in failure.data[list].as_array().into_iter().flatten() {
            line(&mut text, &location_line(item));
        }
    }
    for (list, truncated) in FAILURE_LISTS {
        if failure.data[truncated] == true {
            line(&mut text, &format!("! truncated: {list}"));
        }
    }
    text
}

/// One line per scalar, named by its path.
fn fields(text: &mut String, prefix: &str, value: &Value) {
    match value {
        Value::Object(object) => {
            for (name, value) in object {
                let dot = if prefix.is_empty() { "" } else { "." };
                fields(text, &format!("{prefix}{dot}{name}"), value);
            }
        }
        Value::String(value) => line(text, &format!("{prefix}  {value}")),
        _ => line(text, &format!("{prefix}  {value}")),
    }
}

/// `file` is for the items of an answer about one file, which do not repeat it.
fn symbol_line(item: &Value, file: &Value) -> String {
    let field = |name: &str| item[name].as_str().unwrap_or_default();
    let file = item["file"].as_str().or(file.as_str()).unwrap_or_default();
    let mut text = format!("{}  {}  {file}", field("path"), field("kind"));
    let ends = [(':', &item["startLine"]), ('-', &item["endLine"])];
    for (separator, number) in ends {
        if let Some(number) = number.as_u64() {
            // Writing to a String cannot fail.
            let _ = write!(text, "{separator}{number}");
        }
    }
    text
}

/// A symbol's name may hold line ends (a Rust `where` clause), and one item stays one line.
fn line(text: &mut String, content: &str) {
    let mut lines = content.lines().map(str::trim_end);
    text.push_str(lines.next().unwrap_or_default());
    for more in lines {
        text.push(' ');
        text.push_str(more.trim_start());
    }
    text.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success(result: Value) -> Success {
        Success {
            command: "find",
            workspace: Some("/w".to_owned()),
            result,
            meta: Meta {
                server: None,
                completeness: Completeness::Complete,
                truncated: None,
                warnings: vec![],
                timings: None,
            },
        }
    }

    fn items(count: usize) -> Value {
        let item = |line: usize| json!({"path": format!("f{line}"), "kind": "function", "file": "a.rs", "startLine": line, "endLine": line});
        json!({"items": (1..=count).map(item).collect::<Vec<_>>()})
    }

    /// No larger limit would bring the lines of downloaded sources back, so they are told apart, however often it is cut.
    #[test]
    fn a_shorter_warning_still_counts_the_lines_that_git_leaves_out() {
        let message = "15 lines hold `f` here; look at each:\na.rs:1  f()\na.rs:2  f()\na.rs:3  f()\nand 12 more, 2 of them in doc comments, 10 of them in files that git leaves out: `refs --all` lists them\nand 4 outside of the path, 3 of them in files that git leaves out: advice";
        let mut whole = success(json!({}));
        whole.meta.warnings.push(Warning {
            code: UNRESOLVED,
            message: message.to_owned(),
        });
        let mut shorter = whole;
        for shown in [2, 1] {
            shorter = with_lines(&shorter, shown).unwrap();
            let told: Vec<&str> = shorter.meta.warnings[0].message.lines().collect();
            let left = 15 - shown;
            let rest = format!(
                "and {left} more, 10 of them in files that git leaves out, which do not all fit here: "
            );
            assert_eq!(told.len(), shown + 3, "{told:?}");
            assert!(told[shown + 1].starts_with(&rest), "{told:?}");
            assert!(told[shown + 2].starts_with("and 4 outside"), "{told:?}");
        }
    }

    #[test]
    fn the_refusal_of_a_server_of_another_build_holds_the_command_that_stops_it() {
        let refused = Failure::from(lspctl::Failure {
            category: "unavailable".to_owned(),
            code: "owner_build_incompatible".to_owned(),
            message: "Another build.".to_owned(),
            stage: "discover_owner".to_owned(),
            delivery: "not_sent".to_owned(),
            retry: "after_change".to_owned(),
            data: json!({"server": "rust", "ownerGeneration": "gen_1"}),
            exit_code: 4,
            partial_result: None,
            server_error: None,
        });
        assert_eq!(refused.code, "backend_unavailable");
        assert_eq!(
            refused.message,
            "Another build. Run `scia backend session stop gen_1` and ask again."
        );
    }

    #[test]
    fn backend_failures_keep_their_class() {
        let table = [
            ("input", "invalid_arguments", "invalid_input", 2),
            ("input", "invalid_source_position", "source_changed", 5),
            (
                "blocked",
                "capability_unavailable",
                "capability_unavailable",
                4,
            ),
            ("unavailable", "owner_unavailable", "backend_unavailable", 4),
            ("unavailable", "queue_deadline_exceeded", "timeout", 4),
            ("query", "request_timeout", "timeout", 4),
            ("query", "server_start_failed", "backend_unavailable", 4),
            ("query", "initialization_failed", "backend_unavailable", 4),
            ("blocked", "project_trust_required", "trust_required", 5),
            ("blocked", "server_selection_failed", "backend_blocked", 5),
            (
                "query",
                "document_changed_while_reading",
                "source_changed",
                5,
            ),
            (
                "query",
                "document_changed_during_query",
                "source_changed",
                5,
            ),
            ("query", "content_modified", "source_changed", 5),
            ("mutation", "preview_stale", "mutation_refused", 5),
            ("recovery", "recovery_conflict", "recovery_required", 6),
            ("query", "server_error", "backend_error", 8),
            ("query", "server_exited", "backend_error", 8),
            ("internal", "internal_error", "backend_error", 8),
        ];
        for (category, backend_code, code, exit) in table {
            let failure = Failure::from(lspctl::Failure {
                exit_code: 1,
                category: category.to_owned(),
                code: backend_code.to_owned(),
                message: "m".to_owned(),
                stage: "s".to_owned(),
                delivery: "uncertain".to_owned(),
                retry: "unsafe".to_owned(),
                data: json!({"big": "x".repeat(MAX_BACKEND_DATA)}),
                server_error: None,
                partial_result: None,
            });
            assert_eq!((failure.code, failure.exit as u8), (code, exit));
            assert_eq!(failure.retry, "never");
            let backend = failure.backend.unwrap();
            assert_eq!(backend["code"], backend_code);
            assert_eq!(backend["retry"], "unsafe");
            assert!(backend["data"]["omittedBytes"].is_u64());
        }
    }

    #[test]
    fn a_list_is_cut_to_the_most_entries_that_fit() {
        let mut list = items(100);
        list["page"] = json!({"offset": 0, "total": 100, "list": "100-a"});
        let full = success_json(&success(list.clone()));
        let whole = Report::success(success(list.clone()), Format::Json, full.len());
        assert_eq!(whole.text, full);

        let max = full.len() - 1;
        let cut = Report::success(success(list.clone()), Format::Json, max);
        assert!(cut.text.len() <= max);
        let envelope: Value = serde_json::from_str(&cut.text).unwrap();
        let kept = envelope["result"]["items"].as_array().unwrap().len();
        assert_eq!(envelope["meta"]["truncated"], true);
        assert_eq!(envelope["meta"]["truncationReason"], "max_output_bytes");
        assert_eq!(envelope["meta"]["completeness"], "partial");
        assert_eq!(envelope["result"]["page"]["next"], format!("{kept}/100-a"));

        let mut one_more = success(list);
        one_more.result["items"] = json!(one_more.result["items"].as_array().unwrap()[..=kept]);
        one_more.result["page"]["next"] = json!(format!("{}/100-a", kept + 1));
        one_more.meta.truncate("max_output_bytes");
        assert!(success_json(&one_more).len() > max);
    }

    fn groups(sizes: &[usize]) -> Value {
        let group = |(at, size): (usize, &usize)| {
            let meta = json!({"server": "rust", "completeness": "unknown", "truncated": false, "warnings": []});
            json!({"workspace": format!("/{at}"), "status": "ok", "items": items(*size)["items"], "meta": meta})
        };
        let mut groups: Vec<Value> = sizes.iter().enumerate().map(group).collect();
        let error = json!({"code": "timeout", "message": "m", "retry": "safe"});
        groups.push(json!({"workspace": "/failed", "status": "failed", "error": error}));
        json!({"workspaces": groups})
    }

    #[test]
    fn workspaces_share_a_limit_in_turn() {
        let whole = groups(&[5, 1, 0, 5]);
        let whole = whole["workspaces"].as_array().unwrap();
        assert_eq!(&share(whole, 11, "limit"), whole);
        let cut = share(whole, 6, "limit");
        assert_eq!(group_sizes(&cut), [3, 1, 0, 2, 0]);
        let statuses: Vec<_> = cut.iter().map(|group| &group["status"]).collect();
        assert_eq!(statuses, ["partial", "ok", "ok", "partial", "failed"]);
        assert_eq!(cut[4], whole[4]);
        assert_eq!(cut[0]["meta"]["truncated"], true);
        assert_eq!(cut[0]["meta"]["completeness"], "partial");
        // A second cut adds its reason, and the same one only once.
        let again = share(&share(&cut, 4, "limit"), 2, "max_output_bytes");
        let reason = |group: usize| &again[group]["meta"]["truncationReason"];
        assert_eq!(reason(0), "limit,max_output_bytes");
    }

    #[test]
    fn several_workspaces_fit_one_budget() {
        for format in [Format::Json, Format::Compact] {
            let cut = Report::success(success(groups(&[100, 2])), format, 1500);
            assert_eq!(cut.exit, 0);
            assert!((1200..=1500).contains(&cut.text.len()), "{}", cut.text);
            // The workspace with few items keeps them, and the failure stays told.
            assert_eq!(cut.text.matches("timeout").count(), 1);
            if format == Format::Json {
                let envelope: Value = serde_json::from_str(&cut.text).unwrap();
                let groups = envelope["result"]["workspaces"].as_array().unwrap();
                assert_eq!(group_sizes(groups)[1], 2);
                assert_eq!(envelope["meta"]["truncationReason"], "max_output_bytes");
            }
        }
    }

    #[test]
    fn an_answer_that_fits_is_found_although_more_items_may_be_shorter() {
        let mut whole = success(groups(&[41, 1, 1, 1, 1, 1, 1, 1]));
        whole.meta.truncate("max_output_bytes");
        let whole_groups = whole.result["workspaces"].as_array().unwrap().clone();
        let mut length = |count: usize| {
            whole.result["workspaces"] = json!(share(&whole_groups, count, "max_output_bytes"));
            success_compact(&whole).len()
        };
        let max = length(8);
        assert!(length(7) > max);
        let groups = success(groups(&[41, 1, 1, 1, 1, 1, 1, 1]));
        let cut = Report::success(groups, Format::Compact, max);
        assert_eq!((cut.exit, cut.text.len()), (0, max));
    }

    #[test]
    fn compact_never_shows_a_workspace_that_was_cut_as_empty() {
        let mut whole = success(groups(&[1, 2]));
        let cut = share(whole.result["workspaces"].as_array().unwrap(), 1, "limit");
        whole.result["workspaces"] = json!(cut);
        let shown = success_compact(&whole);
        assert!(
            shown.contains("workspace /1\n! partial\n! truncated: limit\n! no symbols shown\n")
        );
    }

    #[test]
    fn compact_puts_the_files_of_each_workspace_under_its_root() {
        let shown = success_compact(&success(groups(&[1, 0])));
        assert_eq!(
            shown,
            "workspace /0\nf1  function  a.rs:1-1\n\
             workspace /1\n! no symbols\n\
             workspace /failed\n! timeout: m\n"
        );
    }

    #[test]
    fn a_source_is_cut_at_a_line_end() {
        let source = "\"строка\"\r\n".repeat(100);
        for format in [Format::Json, Format::Compact] {
            let cut = Report::success(success(json!({"source": source})), format, 1024);
            assert!(cut.text.len() <= 1024 && cut.exit == 0);
        }
        let cut = Report::success(success(json!({"source": source})), Format::Json, 1024);
        let envelope: Value = serde_json::from_str(&cut.text).unwrap();
        let kept = envelope["result"]["source"].as_str().unwrap();
        assert!(!kept.is_empty() && source.starts_with(kept) && kept.ends_with("\r\n"));
        assert_eq!(envelope["result"]["sourceTruncated"], true);
    }

    #[test]
    fn what_cannot_be_cut_is_refused() {
        for result in [
            json!({"source": "x".repeat(2000)}),
            json!({"items": [{"path": "x".repeat(2000)}]}),
            json!({"other": "x".repeat(2000)}),
        ] {
            let refused = Report::success(success(result), Format::Json, 1024);
            assert_eq!(refused.exit, Exit::Input as u8);
            let envelope: Value = serde_json::from_str(&refused.text).unwrap();
            assert_eq!(envelope["error"]["code"], "output_too_large");
        }
    }

    #[test]
    fn a_diff_is_cut_at_a_line_end_and_says_how_to_see_all_of_it() {
        let diff = "+ строка\n".repeat(200);
        let files = json!([{"file": "a.rs", "edits": 1}]);
        let preview = json!({"previewId": "prv_1", "files": files, "diff": diff});
        let cut = Report::success(success(preview.clone()), Format::Json, 1024);
        assert!(cut.text.len() <= 1024 && cut.exit == 0);
        let envelope: Value = serde_json::from_str(&cut.text).unwrap();
        let kept = envelope["result"]["diff"].as_str().unwrap();
        assert!(!kept.is_empty() && diff.starts_with(kept) && kept.ends_with('\n'));
        assert_eq!(envelope["result"]["diffTruncated"], true);
        assert_eq!(envelope["result"]["files"], files);
        let warning = &envelope["meta"]["warnings"][0];
        assert_eq!(warning["code"], "diff_truncated");
        let message = warning["message"].as_str().unwrap();
        let (_, command) = message
            .split_once("scia preview show prv_1 --max-output-bytes ")
            .unwrap();
        let enough = command.trim_end_matches('`').parse().unwrap();
        let whole = Report::success(success(preview), Format::Json, enough);
        assert!(!whole.text.contains("diffTruncated"));
    }

    /// A refusal here would hide that the files have been written, or lose the id of a preview.
    #[test]
    fn an_answer_with_files_is_never_refused_for_its_size() {
        let file = json!({"file": "x".repeat(100), "edits": 1});
        for id in ["prv_1".to_owned(), "x".repeat(2000)] {
            let result = json!({"receiptId": id, "files": vec![file.clone(); 100]});
            for with_diff in [false, true] {
                let mut result = result.clone();
                if with_diff {
                    result["diff"] = json!("x".repeat(2000));
                }
                let report = Report::success(success(result), Format::Json, 1024);
                assert_eq!(report.exit, 0);
                let envelope: Value = serde_json::from_str(&report.text).unwrap();
                assert_eq!(envelope["result"]["receiptId"], id);
                assert_eq!(envelope["result"]["filesTruncated"], true);
                assert_eq!(envelope["meta"]["truncated"], true);
                assert!(report.text.len() <= 1024 || id.len() == 2000);
            }
        }
    }

    #[test]
    fn a_large_backend_failure_keeps_the_start_of_its_lists() {
        let data = json!({
            "proposal": "x".repeat(MAX_BACKEND_DATA),
            "unexpected": vec!["/w/a.rs"; 1000],
        });
        let kept = bounded(data);
        assert!(kept["proposal"].is_null());
        assert_eq!(kept["unexpected"], json!(vec!["/w/a.rs"; 20]));
        assert!(kept["omittedBytes"].is_u64());
        assert!(kept.to_string().len() <= MAX_BACKEND_DATA);
        assert_eq!(bounded(json!({"proposal": 1})), json!({"proposal": 1}));
    }

    #[test]
    fn the_lists_of_a_failure_are_cut_too() {
        let mut failure = Failure::new("ambiguous_symbol", Exit::Resolution, "m");
        for (list, truncated) in FAILURE_LISTS {
            let mut entries = items(100)["items"].clone();
            if list == "files" {
                entries = json!(vec!["src/a.rs"; 200]);
            }
            failure.data = json!({list: entries, truncated: false});
            for format in [Format::Json, Format::Compact] {
                let report = Report::failure(Some("read"), None, &failure, format, 1024);
                assert!(report.text.len() <= 1024 && report.text.len() > 900);
            }
            let report = Report::failure(Some("read"), None, &failure, Format::Json, 1024);
            let envelope: Value = serde_json::from_str(&report.text).unwrap();
            assert_eq!(envelope["error"]["data"][truncated], true);
        }
    }

    #[test]
    fn a_long_refusal_keeps_its_codes_and_its_advice() {
        let long = format!("start {} advice", "\"🚀".repeat(2000));
        let refused = |category: &str, data: Value| {
            let failure = Failure::from(lspctl::Failure {
                exit_code: 1,
                category: category.to_owned(),
                code: "c".to_owned(),
                message: long.clone(),
                stage: "s".to_owned(),
                delivery: "sent".to_owned(),
                retry: "safe".to_owned(),
                data,
                server_error: None,
                partial_result: None,
            });
            let report = Report::failure(Some("read"), Some("/w"), &failure, Format::Json, 1024);
            let mut envelope: Value = serde_json::from_str(&report.text).unwrap();
            (report.text.len(), envelope["error"].take())
        };
        for (data, kept) in [
            (json!({"a": 1}), json!({"a": 1})),
            (json!("x".repeat(3000)), json!({"omittedBytes": 3002})),
        ] {
            let (length, error) = refused("query", data);
            assert!((900..=1024).contains(&length), "{length}");
            let message = error["message"].as_str().unwrap();
            assert!(message.starts_with("start ") && message.ends_with(" advice"));
            assert_eq!(error["backend"]["code"], "c");
            assert_eq!(error["backend"]["data"], kept);
        }
        // It tells how to settle a write that may have happened.
        let (_, error) = refused("recovery", json!({}));
        assert_eq!(error["message"], long);
    }

    #[test]
    fn a_compact_preview_has_its_exact_diff_and_the_way_to_write_it() {
        let preview = json!({
            "previewId": "prv_1",
            "files": [{"file": "a.rs", "edits": 2}],
            "diff": "@@\n-  a \n+\tb\n",
        });
        assert_eq!(
            success_compact(&success(preview)),
            "previewId  prv_1\na.rs  2\n@@\n-  a \n+\tb\nwrite it with: scia apply prv_1\n"
        );
        let script = json!({
            "previewId": "prv_1",
            "files": [{"file": "a.ts", "edits": 1}],
            "diff": "@@\n-a\n+b\n",
        });
        let text = success_compact(&success(script));
        assert!(text.ends_with("scia apply prv_1 --diagnostics\n"), "{text}");
    }

    #[test]
    fn a_compact_rename_shows_the_changed_lines_with_their_numbers() {
        let mut success = success(json!({
            "previewId": "prv_1",
            "files": [{"file": "a.sql", "edits": 3}],
            // The third line of the source begins with two dashes itself.
            "diff": "--- a.sql\n+++ a.sql\n@@ -3,6 +3,6 @@\n one\n--- old\n+-- new\n same\n-old 2\n-old 3\n+new 2\n+new 3\n end\n@@ -20 +20 @@\n-old\n+new\n",
        }));
        success.command = "rename";
        assert_eq!(
            success_compact(&success),
            "previewId  prv_1\na.sql  3\n\
             only the changed lines; `scia preview show` has those around them\n\
             --- a.sql\n+++ a.sql\n\
             @@ -4 +4 @@\n--- old\n+-- new\n\
             @@ -6 +6 @@\n-old 2\n-old 3\n+new 2\n+new 3\n\
             @@ -20 +20 @@\n-old\n+new\nwrite it with: scia apply prv_1\n"
        );
    }

    #[test]
    fn the_mark_of_a_missing_line_end_stays_with_its_line() {
        let mark = "\\ No newline at end of file\n";
        let above = format!("@@ -1,2 +1,2 @@\n-old\n+new\n end\n{mark}");
        assert_eq!(changed_lines(&above), "@@ -1 +1 @@\n-old\n+new\n");
        let last = format!("@@ -1,2 +1,2 @@\n one\n-old\n{mark}+new\n{mark}");
        let expected = format!("@@ -2 +2 @@\n-old\n{mark}+new\n{mark}");
        assert_eq!(changed_lines(&last), expected);
    }

    #[test]
    fn compact_counts_have_a_line_for_each_file() {
        let mut success = success(json!({"total": 3, "files": [
            {"file": "a.rs", "count": 2},
            {"file": "/std/lib.rs", "count": 1, "external": true},
        ]}));
        success.command = "refs";
        assert_eq!(
            success_compact(&success),
            "3 references (LSP scope)\n  a.rs  2\n  /std/lib.rs  (external)  1\n"
        );
    }

    #[test]
    fn compact_is_one_line_per_item_and_marks_what_is_missing() {
        let mut success = success(json!({"items": [
            {"path": "impl<T> Run for Foo<T>\nwhere\n    T: Copy/run", "kind": "method", "file": "a.rs", "startLine": 4, "endLine": 7},
            {"path": "g", "kind": "function", "file": "b.rs", "startLine": 2},
        ]}));
        success.meta.warnings.push(Warning {
            code: "server_indexing",
            message: "m".to_owned(),
        });
        success.meta.truncate("limit");
        assert_eq!(
            success_compact(&success),
            "! warning server_indexing: m\n\
             ! partial\n\
             ! truncated: limit\n\
             impl<T> Run for Foo<T> where T: Copy/run  method  a.rs:4-7\n\
             g  function  b.rs:2\n"
        );
    }

    fn inspected(refs: usize, diagnostics: usize, lines: usize) -> Success {
        let item = |line: usize| json!({"file": "a.rs", "line": line, "column": 1});
        let list = |count: usize| (1..=count).map(item).collect::<Vec<_>>();
        let mut success = success(json!({
            "target": {"path": "f", "kind": "function", "file": "a.rs", "startLine": 1, "endLine": 2},
            "refs": {"status": "ok", "total": refs, "items": list(refs), "page": {"offset": 0, "total": refs, "list": "7-a", "left": []}},
            "diagnostics": {"status": "stale", "reason": "source_changed", "freshness": "stale", "items": list(diagnostics)},
            "source": {"status": "ok", "source": "let a = 1;\n".repeat(lines), "page": {"offset": 0, "total": lines, "list": "8-b"}},
        }));
        success.command = "inspect";
        success
    }

    #[test]
    fn a_source_does_not_look_like_the_answer_about_another_symbol() {
        let answer = "! warning\nsymbol a\nconst A = \"\nsymbol table\nerror none\n\"\nsymbol b\nerror timeout: late\n";
        let names = ["a", "b"].map(str::to_owned);
        let [of_a, of_b] = of_each_symbol(answer, &names)[..] else {
            panic!("{answer}");
        };
        assert_eq!(of_b, "symbol b\nerror timeout: late\n");
        assert_eq!([of_a, of_b].map(tells_failure), [false, true]);
        assert_eq!([of_a, of_b].concat(), answer);
    }

    #[test]
    fn inspect_gives_up_references_then_diagnostics_then_source() {
        let cut = |success: Success| {
            let report = Report::success(success, Format::Json, 1024);
            assert!(report.text.len() <= 1024, "{}", report.text);
            let mut envelope: Value = serde_json::from_str(&report.text).unwrap();
            assert_eq!(envelope["ok"], true, "{envelope}");
            assert_eq!(envelope["meta"]["truncated"], true);
            let result = envelope["result"].take();
            let count = |part: &str| result[part]["items"].as_array().unwrap().len();
            let lines = result["source"]["source"].as_str().unwrap().lines().count();
            (count("refs"), count("diagnostics"), lines, result.clone())
        };
        let (refs, diagnostics, lines, result) = cut(inspected(100, 3, 3));
        assert!((1..100).contains(&refs));
        assert_eq!((diagnostics, lines), (3, 3));
        assert_eq!(result["refs"]["status"], "partial");
        assert_eq!(result["refs"]["reason"], "output_budget");
        assert_eq!(result["refs"]["total"], 100);
        let page = &result["refs"]["page"];
        assert_eq!(page["next"], format!("{refs}/7-a"));
        let left = json!([{"file": "a.rs", "count": 100 - refs}]);
        assert_eq!(page["left"], left);
        assert_eq!(result["source"]["status"], "ok");

        let (refs, diagnostics, lines, result) = cut(inspected(3, 100, 3));
        assert!((1..100).contains(&diagnostics));
        assert_eq!((refs, lines), (0, 3));
        // Being cut does not make a stale part any better.
        assert_eq!(result["diagnostics"]["status"], "stale");
        assert_eq!(
            result["diagnostics"]["reason"],
            "source_changed,output_budget"
        );

        let (refs, diagnostics, lines, result) = cut(inspected(3, 3, 100));
        assert!((1..100).contains(&lines));
        assert_eq!((refs, diagnostics), (0, 0));
        assert_eq!(result["source"]["reason"], "output_budget");
        assert_eq!(result["source"]["page"]["next"], format!("{lines}/8-b"));
    }

    #[test]
    fn compact_begins_with_what_is_not_shown() {
        let first = |report: &Report| report.text.lines().next().unwrap().to_owned();
        let cut = |success: Success| Report::success(success, Format::Compact, 1024);
        let some = cut(inspected(100, 3, 3));
        let shown = some.text.matches("\n  a.rs:").count();
        assert!((1..100).contains(&shown));
        assert_eq!(
            first(&some),
            format!(
                "! NOT COMPLETE: uses 1-{shown} of 100; for the next ones call `refs` with the same symbol and offset {shown}/7-a"
            )
        );
        assert!(
            some.text
                .contains(&format!("\nnot shown: a.rs {}; ", 100 - shown))
        );
        assert_eq!(
            first(&cut(inspected(3, 3, 100))),
            "! NOT COMPLETE: uses were left out; for all of them call `refs` with the same symbol"
        );

        let mut found = success(items(30));
        found.result["page"] = json!({"offset": 0, "total": null, "next": "30/99-c"});
        assert!(success_compact(&found).starts_with(
            "! the best matches first: symbols 1-30; for the next ones make the same call with offset 30/99-c\n"
        ));
        // Behind a limit there is more, although there is no next page.
        found.result["page"] = json!({"offset": 100, "total": null});
        assert!(success_compact(&found).starts_with("symbols 101-130: the last page\n"));
        for offset in [0, 100] {
            found.result["page"]["offset"] = json!(offset);
            found.meta.truncated = Some("server_limit".to_owned());
            let shown = success_compact(&found);
            assert!(shown.starts_with("! NOT COMPLETE: symbols "), "{shown}");
            assert!(!shown.contains("the last page"), "{shown}");
        }
        let many: Vec<Value> = (0..23)
            .map(|at| json!({"file": format!("{at}.rs"), "count": 2}))
            .collect();
        found.command = "refs";
        found.result["page"]["left"] = json!(many);
        assert!(success_compact(&found).contains(", 19.rs 2, 6 in 3 more files; "));
    }

    #[test]
    fn the_files_of_the_rest_give_way_to_the_uses() {
        let left: Vec<Value> = (0..60)
            .map(|at| json!({"file": format!("src/some/long/path/{at}.rs"), "count": 2}))
            .collect();
        let mut found = success(json!({
            "total": 130,
            "items": (1..=10).map(|line| json!({"file": "a.rs", "line": line})).collect::<Vec<_>>(),
            "page": {"offset": 0, "total": 130, "list": "130-a", "next": "10/130-a", "left": left},
        }));
        found.command = "refs";
        for format in [Format::Json, Format::Compact] {
            let report = Report::success(found.clone(), format, 1024);
            assert_eq!(report.exit, 0, "{}", report.text);
            assert!(report.text.contains("10/130-a"), "{}", report.text);
        }
    }

    #[test]
    fn a_part_without_entries_is_not_marked_as_cut() {
        let report = Report::success(inspected(0, 100, 3), Format::Json, 1024);
        let envelope: Value = serde_json::from_str(&report.text).unwrap();
        assert_eq!(envelope["result"]["refs"]["status"], "ok");
    }

    #[test]
    fn compact_never_shows_missing_diagnostics_as_none() {
        let shown = |command: &'static str, result: Value| {
            let mut success = success(result);
            success.command = command;
            success_compact(&success)
        };
        let answer = |freshness: &str, items: Value| {
            shown(
                "diagnostics",
                json!({"freshness": freshness, "items": items}),
            )
        };
        let item = json!([{"file": "a.rs", "line": 2, "column": 3, "severity": "error", "code": "E0308", "message": "expected\nu32"}]);
        assert_eq!(answer("fresh", json!([])), "no diagnostics\n");
        assert_eq!(answer("unknown", json!([])), "! diagnostics unknown\n");
        assert_eq!(answer("stale", json!([])), "! diagnostics unknown\n");
        assert_eq!(
            answer("fresh", item.clone()),
            "a.rs:2:3  error  E0308  expected u32\n"
        );
        assert!(answer("stale", item).ends_with("! diagnostics stale\n"));

        let cut = json!({
            "target": {"path": "f", "kind": "function", "file": "a.rs"},
            "diagnostics": {"status": "partial", "reason": "output_budget", "freshness": "fresh", "items": []},
        });
        assert_eq!(
            shown("inspect", cut),
            "! NOT COMPLETE: diagnostics were left out; for all of them call `diagnostics` with the same symbol\n\
             f  function  a.rs\ndiagnostics: partial (output_budget)\n"
        );
    }

    #[test]
    fn compact_references_tell_what_the_other_places_are() {
        let namesake =
            json!({"file": "b.rs", "line": 5, "path": "impl T for A/f", "text": "self.f()"});
        let mut success = success(json!({
            "total": 1,
            "files": [{"file": "a.rs", "count": 1}],
            "elsewhere": {"total": 7, "unknown": 0, "namesakes": [namesake]},
        }));
        success.command = "refs";
        let whole = success_compact(&success);
        let lines: Vec<&str> = whole.lines().collect();
        assert!(lines[0].starts_with("checked: 7 other places"), "{whole}");
        assert_eq!(other_symbols(&whole), 7);
        assert_eq!(
            lines[1],
            "  no use: b.rs:5 calls `impl T for A/f`  self.f()"
        );
        assert!(lines[2].contains("`&self` comes before one with `self`"));
        assert_eq!(lines[3..], ["1 references (LSP scope)", "  a.rs  1"]);
        success.result["elsewhere"] = json!({"total": 0, "unknown": 2, "namesakes": []});
        let whole = success_compact(&success);
        assert!(!whole.contains("checked"));
        assert_eq!(other_symbols(&whole), 0);
    }

    #[test]
    fn compact_calls_tell_how_many_there_are() {
        let call = |path: &str, depth: u8, calls: u8, lines: Value| {
            let mut call = json!({"path": path, "kind": "function", "file": "a.rs", "line": 1, "column": 4, "depth": depth, "calls": calls, "callLines": lines});
            if depth > 1 {
                call["via"] = json!("f");
            }
            call
        };
        let shown = |direction: &str, items: Value, page: Value| {
            let result =
                json!({"symbol": "x", "direction": direction, "items": items, "page": page});
            success_compact(&Success {
                command: "calls",
                ..success(result)
            })
        };
        let whole = json!({"offset": 0, "total": 2});
        // Two of the three calls of `f` share a line.
        let direct = [call("f", 1, 3, json!([7, 9])), call("g", 1, 1, json!([5]))];
        let rows =
            "  a.rs:1:4  f  function  3 calls at 7, 9\n  a.rs:1:4  g  function  1 call at 5\n";
        assert_eq!(
            shown("incoming", json!(direct), whole.clone()),
            format!("callers of x: 4 calls in 2 functions\n{rows}")
        );
        assert_eq!(
            shown("outgoing", json!(direct), whole.clone()),
            format!("x calls: 4 calls of 2 functions\n{rows}")
        );
        let parts = [
            (
                json!({"offset": 0, "total": null, "next": "2/a"}),
                "on this page",
            ),
            (json!({"offset": 9, "total": 11}), "on this page"),
            (json!({"offset": 0, "total": null}), "at least"),
        ];
        for (page, here) in parts {
            let part = shown("incoming", json!(direct), page);
            let head = format!("callers of x: {here} 4 calls in 2 functions\n");
            assert!(part.contains(&head), "{part}");
        }

        let further = call("h", 2, 1, json!([3]));
        let row = "  a.rs:1:4  h  function  1 call at 3  depth 2, via f\n";
        let both = shown("incoming", json!([direct[1], further]), whole);
        let head = "callers of x: 1 call in 1 function directly; the rows with `depth` go through the function after `via`\n";
        assert!(both.starts_with(head), "{both}");
        assert!(both.ends_with(row), "{both}");
        let last = shown(
            "incoming",
            json!([further]),
            json!({"offset": 1, "total": 2}),
        );
        let head = "callers of x: on this page none directly; the rows with `depth` go through the function after `via`\n";
        assert!(last.contains(head), "{last}");
    }

    #[test]
    fn compact_answers_tell_what_was_read() {
        let files = ["A.svelte", "B.svelte", "C.svelte"];
        let searched = |whole: bool| json!({"name": "view", "server": "ts", "whole": whole, "components": {"total": 4, "files": files}});
        let calls = json!({"symbol": "view", "direction": "incoming", "items": [], "searched": searched(false)});
        let results = [
            (
                "refs",
                json!({"total": 0, "items": [], "searched": searched(false)}),
            ),
            (
                "refs",
                json!({"total": 0, "files": [], "searched": searched(false)}),
            ),
            ("calls", calls),
        ];
        let read = "ts has read the other components that hold `view` too, A.svelte, B.svelte, C.svelte and 1 more, and";
        let shown = |command: &'static str, result: Value| {
            let mut success = success(result);
            success.command = command;
            success_compact(&success)
        };
        for (command, result) in results {
            let whole = shown(command, result);
            let told = whole.lines().next().unwrap();
            assert!(told.starts_with(&format!("checked: {read}")), "{whole}");
            assert!(told.contains("through `any`"), "{whole}");
        }

        let result = json!({"total": 0, "items": [], "searched": searched(true)});
        let whole = shown("refs", result);
        let (told, head) = whole.split_once('\n').unwrap();
        assert_eq!(head, "0 references\n");
        let start = "checked: ts has read every script and component of this workspace in which git finds `view`";
        assert!(told.starts_with(start), "{whole}");
        let components = "It is no use of this symbol in the other components that hold it, 4 in all: A.svelte, B.svelte, C.svelte and 1 more.";
        assert!(told.contains(components), "{whole}");
        assert!(told.contains("through `any`"), "{whole}");

        let mut some = searched(true);
        some["outside"] = json!({"total": 1, "files": ["run.ts"]});
        let some = shown("refs", json!({"total": 0, "items": [], "searched": some}));
        assert!(some.ends_with("\n0 references (LSP scope)\n"), "{some}");
        assert!(
            some.contains("look there with `rg -w view`: run.ts."),
            "{some}"
        );
    }

    #[test]
    fn compact_changes_say_what_was_not_looked_into() {
        let one = |path: &str, left: u32, partial: bool| {
            let mut one = json!({"path": path, "change": "changed", "file": "a.rs", "was": "w", "now": "n", "uses": 3, "left": left});
            if partial {
                one["partial"] = json!(true);
            }
            one
        };
        let result = |definitions: Value, items: Value, left: u32| json!({"base": "0123456789abcdef", "files": 1, "otherFiles": 0, "outside": 0, "definitions": definitions, "changedInside": 0, "left": left, "items": items});
        let told = |result: Value| {
            success_compact(&Success {
                command: "changes",
                ..success(result)
            })
        };
        assert_eq!(
            told(result(json!([]), json!([]), 0)),
            "since 0123456789ab, 1 changed file read: no definition removed or with another signature or type\n"
        );
        let mut inside = result(json!([]), json!([]), 0);
        inside["otherFiles"] = json!(2);
        inside["changedInside"] = json!(3);
        assert_eq!(
            told(inside),
            "since 0123456789ab, 1 changed file read and 2 of other languages not read: no definition removed or with another signature or type; 3 changed only inside, not looked into\n"
        );
        let mut nothing = result(json!([]), json!([]), 0);
        nothing["files"] = json!(0);
        assert_eq!(
            told(nothing),
            "nothing is changed since 0123456789ab; for the changes of a whole branch name the one that it left, such as `main`\n"
        );
        let definitions = json!([one("a", 2, false), one("b", 0, true), one("c", 0, false)]);
        let items = json!([{"definition": 0, "file": "b.rs", "line": 4, "text": "a()", "doubt": "unloaded"}]);
        let mut cut = result(definitions, items, 2);
        cut["filesLeftOut"] = json!(5);
        cut["outside"] = json!(1);
        cut["skipped"] = json!({"total": 2, "definitions": ["d"]});
        assert_eq!(
            told(cut),
            "! NOT COMPLETE: only 1 of 2 lines are here\n\
             ! NOT COMPLETE: 2 more definitions were changed and not looked into; ask for the uses of each: d, …\n\
             ! NOT COMPLETE: 5 more files were changed and not looked into\n\
             ! 1 changed file of the repository not below this workspace, and not looked into\n\
             since 0123456789ab, 1 changed file read: 3 definitions removed, moved or with another signature or type; 2 lines that may use them not changed: look at each\n\
             a changed  a.rs  lines left: 2; it has 3 uses\n  was  w\n  now  n\n  b.rs:4  a()  ? the server has not loaded this file\n\
             nothing found, but not every place was looked into: b\n\
             nothing left: c\n"
        );
    }

    #[test]
    fn compact_references_have_a_count_and_a_line_each() {
        let mut success = success(json!({"total": null, "items": [
            {"file": "a.rs", "line": 4, "column": 13, "symbol": "register", "text": "service.create(name)"},
            {"file": "b.rs", "line": 5, "stale": true},
            {"file": "/std/lib.rs", "line": 6, "external": true},
        ]}));
        success.command = "refs";
        assert_eq!(
            success_compact(&success),
            "at least 3 references (LSP scope)\n  \
             a.rs:4:13  register  service.create(name)\n  \
             b.rs:5  ! stale\n  \
             /std/lib.rs:6  (external)\n"
        );
        success.result["total"] = json!(7);
        success.result["in"] = json!({"path": "src", "of": 9});
        let head = "7 of 9 references (LSP scope), those in src\n";
        assert!(success_compact(&success).starts_with(head));
    }
}
