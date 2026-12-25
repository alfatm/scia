//! A language server that says what a test tells it to, for the cases a real server cannot be brought into: another
//! order, missing ranges, an error, silence.
//!
//! `fake_server SCRIPT LOG`. The script is
//! `{"capabilities": {…}, "answers": {"METHOD": ANSWER, "METHOD URI": ANSWER}}`, where the key with the document's URI
//! goes first and ANSWER is `{"result": …}`, `{"error": …}` or `{"silent": true}`. With `"write": {"file": …, "text": …}`
//! the file is written before the answer is sent. A method without an answer gets null. Each request is appended to the
//! log as one line, `{"method": …, "params": …}`.

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [script, log] = &arguments[..] else {
        return Err("usage: fake_server SCRIPT LOG".into());
    };
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    while let Some(message) = receive(&mut input)? {
        let method = message["method"].as_str().unwrap_or_default();
        if method == "exit" {
            break;
        }
        // Notifications need no answer.
        let Some(id) = message.get("id") else {
            continue;
        };
        let params = &message["params"];
        let mut log = OpenOptions::new().append(true).create(true).open(log)?;
        writeln!(log, "{}", json!({"method": method, "params": params}))?;
        // Read again for each request, so that a test can change the answers of a running server.
        let script: Value = serde_json::from_slice(&std::fs::read(script)?)?;
        let answer = answer(&script, method, params);
        if let Some(file) = answer["write"]["file"].as_str() {
            let text = answer["write"]["text"].as_str().unwrap_or_default();
            std::fs::write(file, text)?;
        }
        if answer["silent"] == true {
            continue;
        }
        let mut reply = json!({"jsonrpc": "2.0", "id": id});
        if answer["error"].is_null() {
            reply["result"] = answer["result"].clone();
        } else {
            reply["error"] = answer["error"].clone();
        }
        let reply = reply.to_string();
        write!(output, "Content-Length: {}\r\n\r\n{reply}", reply.len())?;
        output.flush()?;
    }
    Ok(())
}

fn answer(script: &Value, method: &str, params: &Value) -> Value {
    if method == "initialize" {
        let result =
            json!({"capabilities": script["capabilities"], "serverInfo": {"name": "fake"}});
        return json!({"result": result});
    }
    let answers = &script["answers"];
    let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
    let of_file = answers.get(format!("{method} {uri}"));
    of_file.unwrap_or(&answers[method]).clone()
}

/// The next message; `None` at the end of the input.
fn receive(input: &mut impl BufRead) -> Result<Option<Value>, Box<dyn Error>> {
    let mut length = None;
    for line in input.by_ref().lines() {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length: ") {
            length = Some(value.parse()?);
        }
    }
    let Some(length) = length else {
        return Ok(None);
    };
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}
