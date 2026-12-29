//! A language server that says what a test tells it to, for the cases a real server cannot be brought into: another
//! order, missing ranges, an error, silence.
//!
//! `fake_server SCRIPT LOG`. The script is
//! `{"capabilities": {…}, "answers": {"METHOD": ANSWER, "METHOD URI": ANSWER}}`, where the key with the document's URI,
//! or with the name of the item that a call hierarchy goes on from, goes first and ANSWER is `{"result": …}`, `{"error": …}`, `{"silent": "until_cancelled"}` as the protocol wants it of
//! a slow server, or `{"silent": "forever"}`. With `"write": {"file": …, "text": …}` the file is written before the
//! answer is sent, and with `"status": …` the server first tells its own state, as rust-analyzer does; that of
//! `initialized` right after its start. With `"after": "METHOD URI"` it waits for that request, and with
//! `"logged": TEXT` the server does nothing until the log, which several may share, holds the text. A method without an
//! answer gets null. Each request is appended to the log as one line, `{"method": …, "params": …}`.

use std::error::Error;
use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [script, log] = &arguments[..] else {
        return Err("usage: fake_server SCRIPT LOG".into());
    };
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut cancellable = Vec::new();
    let mut held: Vec<(Value, Value)> = Vec::new();
    while let Some(message) = receive(&mut input)? {
        let method = message["method"].as_str().unwrap_or_default();
        if method == "exit" {
            break;
        }
        let params = &message["params"];
        if method == "$/cancelRequest" && cancellable.contains(&params["id"]) {
            let error = json!({"code": -32800, "message": "cancelled"});
            send(
                &mut output,
                &json!({"jsonrpc": "2.0", "id": params["id"], "error": error}),
            )?;
        }
        // Notifications need no answer.
        let Some(id) = message.get("id") else {
            if method == "initialized" {
                let script: Value = serde_json::from_slice(&std::fs::read(script)?)?;
                tell_status(&mut output, &script["answers"][method])?;
            }
            continue;
        };
        let mut lines = OpenOptions::new().append(true).create(true).open(log)?;
        writeln!(lines, "{}", json!({"method": method, "params": params}))?;
        // Read again for each request, so that a test can change the answers of a running server.
        let script: Value = serde_json::from_slice(&std::fs::read(script)?)?;
        let answer = answer(&script, method, params);
        if let Some(text) = answer["logged"].as_str() {
            while !std::fs::read_to_string(log)?.contains(text) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if let Some(file) = answer["write"]["file"].as_str() {
            let text = answer["write"]["text"].as_str().unwrap_or_default();
            std::fs::write(file, text)?;
        }
        tell_status(&mut output, &answer)?;
        if answer["silent"] == "until_cancelled" {
            cancellable.push(id.clone());
        }
        if !answer["silent"].is_null() {
            continue;
        }
        let mut reply = json!({"jsonrpc": "2.0", "id": id});
        if answer["error"].is_null() {
            reply["result"] = answer["result"].clone();
        } else {
            reply["error"] = answer["error"].clone();
        }
        if !answer["after"].is_null() {
            held.push((answer["after"].clone(), reply));
            continue;
        }
        send(&mut output, &reply)?;
        let uri = params["textDocument"]["uri"].as_str().unwrap_or_default();
        let request = format!("{method} {uri}");
        for (_, reply) in held.extract_if(.., |(after, _)| *after == request) {
            send(&mut output, &reply)?;
        }
    }
    Ok(())
}

fn tell_status(output: &mut impl Write, answer: &Value) -> std::io::Result<()> {
    let status = &answer["status"];
    if status.is_null() {
        return Ok(());
    }
    let method = "experimental/serverStatus";
    send(
        output,
        &json!({"jsonrpc": "2.0", "method": method, "params": status}),
    )
}

fn send(output: &mut impl Write, message: &Value) -> std::io::Result<()> {
    let message = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{message}", message.len())?;
    output.flush()
}

fn answer(script: &Value, method: &str, params: &Value) -> Value {
    if method == "initialize" {
        let result =
            json!({"capabilities": script["capabilities"], "serverInfo": {"name": "fake"}});
        return json!({"result": result});
    }
    let answers = &script["answers"];
    let uri = params["textDocument"]["uri"].as_str();
    let subject = uri.or_else(|| params["item"]["name"].as_str());
    let own = answers.get(format!("{method} {}", subject.unwrap_or_default()));
    own.unwrap_or(&answers[method]).clone()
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
