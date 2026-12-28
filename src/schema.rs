//! What scia tells about itself: its commands, their arguments as clap parses them, and the shape of their answers.

use std::collections::{BTreeMap, BTreeSet};

use clap::{ArgAction, CommandFactory};
use serde_json::{Value, json};

use crate::cli::Cli;
use crate::output::{Exit, Failure, Meta};

/// One definition for the result of each command, by the command's name, and one for each envelope.
pub const ANSWERS: &str = include_str!("../assets/schema.json");

const EXIT_CODES: [(u8, &str); 7] = [
    (
        0,
        "the answer is in `result`; `meta` tells what it may lack",
    ),
    (
        Exit::Input as u8,
        "the command line or its input is wrong: correct it",
    ),
    (
        Exit::Resolution as u8,
        "no such symbol, or several: name it better, by a candidate from `error.data`",
    ),
    (
        Exit::Unavailable as u8,
        "the language server cannot answer, or not yet: see `error.retry`, then `scia doctor`",
    ),
    (
        Exit::Conflict as u8,
        "refused: a file changed, or the change or the server is not allowed; read again before trying again",
    ),
    (
        Exit::Recovery as u8,
        "files may have been written: never repeat, run `scia receipt show ID` and `scia recovery status`",
    ),
    (
        Exit::Internal as u8,
        "scia or the language server failed: work without it",
    ),
];

/// `words` name one command; none ask for the list.
pub fn describe(words: &[String]) -> Result<(Value, Meta), Failure> {
    let answers = answers()?;
    let commands = commands();
    let result = if words.is_empty() {
        overview(&answers, &commands)?
    } else {
        let name = words.join(" ");
        let command = commands.get(&name).ok_or_else(|| {
            let known: Vec<&str> = commands.keys().map(String::as_str).collect();
            let message = format!("{name:?} is no command; use one of: {}", known.join(", "));
            Failure::new("invalid_arguments", Exit::Input, message)
        })?;
        one(&answers, &name, command)?
    };
    Ok((result, Meta::without_server()))
}

fn answers() -> Result<Value, Failure> {
    serde_json::from_str(ANSWERS).map_err(|error| {
        let message = format!("the built-in schema cannot be read: {error}");
        Failure::new("internal_error", Exit::Internal, message)
    })
}

/// Every command that gives an answer, by the name its answers carry.
pub fn commands() -> BTreeMap<String, clap::Command> {
    let mut root = Cli::command();
    root.build();
    let mut commands = BTreeMap::new();
    let mut groups = vec![(String::new(), root)];
    while let Some((path, group)) = groups.pop() {
        for command in group.get_subcommands() {
            let name = format!("{path}{}", command.get_name());
            if command.has_subcommands() {
                groups.push((format!("{name} "), command.clone()));
            } else {
                commands.insert(name, command.clone());
            }
        }
    }
    commands
}

fn overview(answers: &Value, commands: &BTreeMap<String, clap::Command>) -> Result<Value, Failure> {
    let listed: Vec<Value> = commands
        .iter()
        .map(|(name, command)| json!({"name": name, "description": about(command)}))
        .collect();
    let exit_codes = EXIT_CODES.map(|(code, meaning)| json!({"code": code, "meaning": meaning}));
    Ok(json!({
        "commands": listed,
        "exitCodes": exit_codes,
        "envelope": {
            "success": definition(answers, "success")?,
            "failure": definition(answers, "failure")?,
        },
    }))
}

fn one(answers: &Value, name: &str, command: &clap::Command) -> Result<Value, Failure> {
    let mut described = json!({
        "command": name,
        "description": about(command),
        "arguments": command
            .get_arguments()
            .filter(|argument| argument.get_id() != "help")
            .map(|argument| described(command, argument))
            .collect::<Vec<_>>(),
        "result": definition(answers, name)?,
    });
    let one_of: Vec<Vec<String>> = command
        .get_groups()
        .filter(|group| group.is_required_set())
        .map(|group| members(command, group))
        .collect();
    if !one_of.is_empty() {
        described["requiresOneOf"] = json!(one_of);
    }
    Ok(described)
}

fn about(command: &clap::Command) -> String {
    command
        .get_about()
        .map(ToString::to_string)
        .unwrap_or_default()
}

fn described(command: &clap::Command, argument: &clap::Arg) -> Value {
    let takes_values = argument.get_action().takes_values();
    let kind = if argument.is_positional() {
        "positional"
    } else if takes_values {
        "option"
    } else {
        "flag"
    };
    let several = argument
        .get_num_args()
        .is_some_and(|count| count.max_values() > 1);
    let repeatable =
        several || matches!(argument.get_action(), ArgAction::Append | ArgAction::Count);
    let mut described = json!({
        "name": name(argument),
        "kind": kind,
        "required": argument.is_required_set(),
        "repeatable": repeatable,
        "description": argument.get_help().map(ToString::to_string).unwrap_or_default(),
    });
    if takes_values {
        let values: Vec<String> = argument
            .get_possible_values()
            .iter()
            .map(|value| value.get_name().to_owned())
            .collect();
        if !values.is_empty() {
            described["values"] = json!(values);
        }
        let default = argument.get_default_values().first();
        if let Some(default) = default {
            described["default"] = json!(default.to_string_lossy());
        }
    }
    let conflicts = conflicts(command, argument);
    if !conflicts.is_empty() {
        described["conflictsWith"] = json!(conflicts);
    }
    described
}

/// As it is typed: `--limit`, or the placeholder of a positional argument.
fn name(argument: &clap::Arg) -> String {
    if let Some(long) = argument.get_long() {
        return format!("--{long}");
    }
    let names = argument.get_value_names().unwrap_or_default();
    let names: Vec<&str> = names.iter().map(|name| name.as_str()).collect();
    names.join(" ")
}

/// Clap keeps a conflict only on the side that declares it, and that of an exclusive group on neither.
fn conflicts(command: &clap::Command, argument: &clap::Arg) -> BTreeSet<String> {
    let declares = |one: &clap::Arg, other: &clap::Arg| {
        command
            .get_arg_conflicts_with(one)
            .iter()
            .any(|conflict| conflict.get_id() == other.get_id())
    };
    let own = name(argument);
    let declared = command
        .get_arguments()
        .filter(|other| declares(argument, other) || declares(other, argument))
        .map(name);
    let exclusive = command
        .get_groups()
        .filter(|group| !(*group).clone().is_multiple())
        .map(|group| members(command, group))
        .filter(|members| members.contains(&own))
        .flatten();
    declared
        .chain(exclusive)
        .filter(|name| *name != own)
        .collect()
}

fn members(command: &clap::Command, group: &clap::ArgGroup) -> Vec<String> {
    let ids: Vec<&clap::Id> = group.get_args().collect();
    command
        .get_arguments()
        .filter(|argument| ids.contains(&argument.get_id()))
        .map(name)
        .collect()
}

/// One definition as a schema of its own, with the definitions it refers to.
fn definition(answers: &Value, name: &str) -> Result<Value, Failure> {
    let find = |name: &str| {
        let found = answers["$defs"].get(name).cloned();
        found.ok_or_else(|| {
            let message = format!("the built-in schema does not define {name:?}");
            Failure::new("internal_error", Exit::Internal, message)
        })
    };
    let mut schema = find(name)?;
    let mut needed = BTreeMap::new();
    let mut pending = references(&schema);
    while let Some(name) = pending.pop() {
        if needed.contains_key(&name) {
            continue;
        }
        let found = find(&name)?;
        pending.extend(references(&found));
        needed.insert(name, found);
    }
    schema["$schema"] = answers["$schema"].clone();
    if !needed.is_empty() {
        schema["$defs"] = json!(needed);
    }
    Ok(schema)
}

fn references(schema: &Value) -> Vec<String> {
    match schema {
        Value::Object(fields) => {
            let own = fields.get("$ref").and_then(Value::as_str);
            let own = own.and_then(|reference| reference.strip_prefix("#/$defs/"));
            own.map(str::to_owned)
                .into_iter()
                .chain(fields.values().flat_map(references))
                .collect()
        }
        Value::Array(items) => items.iter().flat_map(references).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_defines_its_result_and_explains_its_arguments() {
        let answers = answers().unwrap();
        for (name, command) in commands() {
            let described = one(&answers, &name, &command).unwrap();
            assert_ne!(described["description"], "", "{name}");
            for argument in described["arguments"].as_array().unwrap() {
                assert_ne!(argument["name"], "", "{name}");
                assert_ne!(argument["description"], "", "{name} {argument}");
            }
        }
    }

    #[test]
    fn every_exit_code_is_explained() {
        let codes: Vec<u8> = EXIT_CODES.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes, [0, 2, 3, 4, 5, 6, 8]);
    }

    #[test]
    fn arguments_are_told_as_clap_takes_them() {
        let answers = answers().unwrap();
        let commands = commands();
        let described = |name: &str| one(&answers, name, &commands[name]).unwrap();
        let argument = |command: &Value, name: &str| {
            let arguments = command["arguments"].as_array().unwrap();
            let found = arguments.iter().find(|argument| argument["name"] == name);
            found.unwrap_or_else(|| panic!("no {name}")).clone()
        };

        let find = described("find");
        let pattern = argument(&find, "PATTERN");
        assert_eq!(
            (&pattern["kind"], &pattern["required"]),
            (&json!("positional"), &json!(true))
        );
        let limit = argument(&find, "--limit");
        assert_eq!(
            (&limit["kind"], &limit["default"]),
            (&json!("option"), &json!("20"))
        );
        assert_eq!(
            argument(&find, "--format")["values"],
            json!(["json", "compact"])
        );

        let read = described("read");
        assert_eq!(read["requiresOneOf"], json!([["SYMBOL", "--locator"]]));
        // Only the locator declares these conflicts.
        assert_eq!(
            argument(&read, "SYMBOL")["conflictsWith"],
            json!(["--locator"])
        );
        let insert = described("insert");
        let before = argument(&insert, "--before");
        assert_eq!(before["kind"], "flag");
        assert_eq!(before["conflictsWith"], json!(["--after"]));
        assert_eq!(
            argument(&described("rename"), "SYMBOL NEW_NAME")["repeatable"],
            true
        );
    }

    #[test]
    fn a_definition_brings_what_it_refers_to() {
        let answers = answers().unwrap();
        let find = definition(&answers, "find").unwrap();
        let defined = find["$defs"].as_object().unwrap();
        for name in references(&find) {
            assert!(defined.contains_key(&name), "{name}");
        }
        assert!(defined.contains_key("sourceLocator"));
        assert!(!defined.contains_key("diagnosticItem"));
    }
}
