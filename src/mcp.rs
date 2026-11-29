//! `turnout mcp`: what turnout knows, served to an assistant over MCP.
//!
//! An assistant asked "why does my app not load" used to get a description
//! of `turnout status` pasted into the chat, if anything. Here it reads for
//! itself: where every app points, what the gateway saw of the stands, which
//! jobs run and how the last ones ended, what the journal and the request log
//! say. Read-only by construction - every tool builds the same view the
//! matching command prints with `--json` (ADR 0020), and none of them changes
//! a thing; switching, deploying and the rest stay with the person at the
//! keyboard (ADR 0041).
//!
//! The transport is the one MCP defines for a local server: JSON-RPC 2.0, one
//! message per line, requests on stdin and answers on stdout. Nothing else may
//! reach stdout - a stray line is a protocol error to the client - so the
//! progress module is told to keep it for data, as for `--json`. The protocol
//! is spoken directly rather than through an SDK, as rigger speaks it: the
//! stdio half of MCP is a handful of methods, and turnout's views are read
//! synchronously anyway.

use std::io::{BufRead, Write};

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::requests::Filter;

/// The protocol version this server speaks first.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// The versions whose tool calls look the same to this server; a client that
/// asks for one of them gets it back, as the specification wants.
const PROTOCOL_VERSIONS: [&str; 3] = [PROTOCOL_VERSION, "2025-03-26", "2024-11-05"];

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// What a tool lists unless asked for another number.
const LISTED: usize = 50;
/// How many lines of a job's log `logs` gives unless asked.
const LOG_LINES: usize = 200;

const INSTRUCTIONS: &str = "turnout is the developer's switchyard on this machine: local apps, the backend stands \
    they point at through a local gateway, the servers they deploy to. These tools only read. Start with `status`: \
    every app and its stand, the gateway and what it noticed (a stand down, a session expired), running jobs and \
    tunnels, the latest actions. `requests` shows what the gateway carried between an app and its stand - the \
    first place to look when an app's API calls fail - and `logs` the output of a dev server, a build or a deploy. \
    `doctor` runs the checklist that names what is broken and the command that fixes it. Changes - `turnout use`, \
    `turnout deploy` and the rest - are for the person to run; suggest the command.";

/// Serve on stdin and stdout until the client closes the stream.
pub fn serve() -> Result<()> {
    crate::progress::keep_stdout_for_data();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut line = String::new();
    loop {
        line.clear();
        if stdin.lock().read_line(&mut line)? == 0 {
            return Ok(());
        }
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(err) => {
                // No id to answer against, so nobody to answer.
                eprintln!("turnout mcp: ignoring a line that is not JSON: {err}");
                continue;
            }
        };
        let Some(response) = handle(&request) else {
            continue;
        };
        writeln!(stdout, "{response}")?;
        stdout.flush()?;
    }
}

/// A request the protocol itself turns down: an unknown method, a call with
/// no tool name. A tool that runs and fails answers with its own text instead.
struct Failure {
    code: i64,
    message: String,
}

/// The answer to one message, or `None` for a notification.
fn handle(request: &Value) -> Option<Value> {
    // Notifications carry no id and expect nothing back.
    let id = request.get("id")?.clone();
    let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => call(&params),
        other => Err(Failure {
            code: METHOD_NOT_FOUND,
            message: format!("turnout does not serve `{other}`"),
        }),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(failure) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": failure.code, "message": failure.message },
        }),
    })
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked.filter(|asked| PROTOCOL_VERSIONS.contains(asked)).unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "turnout", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

/// One tool: its name, what it gives, the shape of its arguments. Every one
/// only reads; `open_world` marks the one that asks the stands.
fn tool(name: &str, description: &str, properties: Value, required: &[&str], open_world: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
        "annotations": { "readOnlyHint": true, "idempotentHint": true, "destructiveHint": false, "openWorldHint": open_world },
    })
}

/// The kinds `show` takes, as `turnout KIND list` names them.
const KINDS: [&str; 7] = ["app", "server", "credential", "path", "target", "group", "tunnel"];

fn tools() -> Vec<Value> {
    let app = json!({ "type": "string", "description": "Only this app" });
    let limit = |what: &str| json!({ "type": "integer", "description": format!("How many of the latest {what} (default {LISTED})") });
    vec![
        tool(
            "status",
            "Where everything stands, as `turnout status --json`: every app and the stand it points at, the gateway and what it noticed about the stands (a stand down, a session expired), the running jobs and tunnels, the catalogs by name, the latest actions. Read this first.",
            json!({}),
            &[],
            false,
        ),
        tool(
            "ps",
            "Every job turnout keeps a record of, as `turnout ps --json`: dev servers, builds, tests, deploys, watches, the gateway, tunnels - running or how it ended, its port, address and log file.",
            json!({}),
            &[],
            false,
        ),
        tool(
            "show",
            "The entities turnout knows, as `turnout KIND list --json` and `KIND show NAME --json` print them: every one of a kind, or one by name. Credentials say whether a secret is stored, never the secret.",
            json!({
                "kind": { "type": "string", "enum": KINDS, "description": "Which kind of entity" },
                "name": { "type": "string", "description": "One by name; every one of the kind when left out" },
            }),
            &["kind"],
            false,
        ),
        tool(
            "journal",
            "What turnout did, newest last: switches, deploys, backups, catalog changes, jobs sent to the background and stopped. Names and short notes only - never values or output.",
            json!({ "app": app, "limit": limit("entries") }),
            &[],
            false,
        ),
        tool(
            "requests",
            "What the gateway carried between an app and its stand, newest last, as `turnout gateway requests --json`: method, path, the stand's status or why it did not answer, how long it took, bytes each way. Query secrets are [redacted]; no headers or bodies. The first place to look when an app's API calls fail.",
            json!({
                "app": app,
                "failed": { "type": "boolean", "description": "Only the ones that failed: no answer, 400 and above, or an answer that broke off" },
                "limit": limit("requests"),
            }),
            &[],
            false,
        ),
        tool(
            "logs",
            "The last lines a job wrote, as `turnout logs`: a dev server, the latest build or test, a deploy, a watch, the gateway (`name` = gateway), a tunnel (`name` = tunnel, `command` = its name). Without a name, the app of the directory turnout was started in.",
            json!({
                "name": { "type": "string", "description": "App name, `gateway` or `tunnel`" },
                "command": { "type": "string", "description": "Which of the app's commands (its running job, else its latest, when left out)" },
                "lines": { "type": "integer", "description": format!("How many of the last lines (default {LOG_LINES})") },
                "failed": { "type": "boolean", "description": "The output of the last failure, kept even after the job ran again" },
            }),
            &[],
            false,
        ),
        tool(
            "history",
            "The deploys made from this machine, newest last, as `turnout history --json`: where each went, its build and commit, how it ended, what the restart printed and the health check found.",
            json!({
                "name": { "type": "string", "description": "Only the deploys of this target or app" },
                "limit": { "type": "integer", "description": "How many of the newest deploys (default 20)" },
            }),
            &[],
            false,
        ),
        tool(
            "doctor",
            "The local checklist `turnout doctor --json` runs - tools, ports, dotenv files, the gateway, tunnels, stands and sessions - each check with what is wrong and the command that fixes it. It asks the stands, so it can take a few seconds; it repairs nothing.",
            json!({}),
            &[],
            true,
        ),
        tool(
            "report",
            "Everything at once, as `turnout report --json`: apps, the gateway, every job, tunnels, servers, credentials, paths, targets, the latest actions and requests.",
            json!({}),
            &[],
            false,
        ),
    ]
}

fn call(params: &Value) -> Result<Value, Failure> {
    let name = params.get("name").and_then(Value::as_str).ok_or_else(|| Failure {
        code: INVALID_PARAMS,
        message: "a tool call needs a `name`".into(),
    })?;
    let empty = Map::new();
    let args = params.get("arguments").and_then(Value::as_object).unwrap_or(&empty);
    // What goes wrong inside a tool is the assistant's to read, so it is a
    // tool result marked as an error, not a protocol error the client keeps.
    Ok(match run(name, args) {
        Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
        Err(err) => json!({ "content": [{ "type": "text", "text": format!("{err:#}") }], "isError": true }),
    })
}

/// The arguments of one call, read with their types checked.
struct Args<'a>(&'a Map<String, Value>);

impl Args<'_> {
    fn text(&self, name: &str) -> Result<Option<String>> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) if text.trim().is_empty() => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.trim().to_string())),
            Some(other) => bail!("`{name}` is a string, not {other}"),
        }
    }

    fn count(&self, name: &str, default: usize) -> Result<usize> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(default),
            Some(value) => value
                .as_u64()
                .and_then(|count| usize::try_from(count).ok())
                .ok_or_else(|| anyhow!("`{name}` is a whole number, not {value}")),
        }
    }

    fn flag(&self, name: &str) -> Result<bool> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(other) => bail!("`{name}` is true or false, not {other}"),
        }
    }
}

fn run(name: &str, args: &Map<String, Value>) -> Result<String> {
    let args = Args(args);
    match name {
        "status" => to_json(&crate::commands::status::view()?),
        "ps" => to_json(&crate::commands::jobs::views()?),
        "show" => show(&args),
        "journal" => to_json(&crate::journal::views(args.text("app")?.as_deref(), args.count("limit", LISTED)?)),
        "requests" => {
            let filter = Filter {
                app: args.text("app")?,
                failed: args.flag("failed")?,
            };
            to_json(&crate::requests::views(&filter, args.count("limit", LISTED)?)?)
        }
        "logs" => {
            let lines = crate::commands::jobs::log_lines(args.text("name")?, args.text("command")?, args.count("lines", LOG_LINES)?, args.flag("failed")?)?;
            Ok(if lines.is_empty() {
                "(the log is empty)".to_string()
            } else {
                lines.join("\n")
            })
        }
        "history" => to_json(&crate::commands::history::views(args.text("name")?.as_deref(), args.count("limit", 20)?)?),
        "doctor" => to_json(&crate::commands::doctor::local_view()?),
        "report" => to_json(&crate::commands::report::view()?),
        other => bail!("turnout has no tool `{other}` - `tools/list` names them"),
    }
}

/// `show`: every entity of a kind, or the one named.
fn show(args: &Args<'_>) -> Result<String> {
    let Some(kind) = args.text("kind")? else {
        bail!("`show` needs a `kind`: one of {}", KINDS.join(", "));
    };
    let name = args.text("name")?;
    let name = name.as_deref();
    match kind.as_str() {
        "app" => pick(crate::commands::app::views()?, name, &kind, |view| &view.name),
        "server" => pick(crate::commands::server::views()?, name, &kind, |view| &view.name),
        "credential" => pick(crate::commands::credential::views()?, name, &kind, |view| &view.name),
        "path" => pick(crate::commands::path::views()?, name, &kind, |view| &view.name),
        "target" => pick(crate::commands::target::views()?, name, &kind, |view| &view.name),
        "group" => pick(crate::commands::group::views()?, name, &kind, |view| &view.name),
        "tunnel" => pick(crate::commands::tunnel::views()?, name, &kind, |view| &view.name),
        other => bail!("there is no kind `{other}`: one of {}", KINDS.join(", ")),
    }
}

/// All the views, or the one whose name is `name`.
fn pick<T: Serialize>(views: Vec<T>, name: Option<&str>, kind: &str, key: impl Fn(&T) -> &String) -> Result<String> {
    let Some(name) = name else {
        return to_json(&views);
    };
    let known: Vec<String> = views.iter().map(|view| key(view).clone()).collect();
    match views.into_iter().find(|view| key(view) == name) {
        Some(view) => to_json(&view),
        None if known.is_empty() => bail!("there is no {kind} named '{name}' - there are none yet"),
        None => bail!("there is no {kind} named '{name}' - there are: {}", known.join(", ")),
    }
}

fn to_json<T: Serialize>(view: &T) -> Result<String> {
    Ok(serde_json::to_string_pretty(view)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(method: &str, params: Value) -> Value {
        handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })).expect("a request is answered")
    }

    #[test]
    fn initialize_names_the_server_and_a_version_it_speaks() {
        let answer = ask("initialize", json!({ "protocolVersion": "2025-03-26" }));
        assert_eq!(answer["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(answer["result"]["serverInfo"]["name"], "turnout");
        assert_eq!(answer["result"]["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(answer["result"]["capabilities"]["tools"].is_object());
        let future = ask("initialize", json!({ "protocolVersion": "2099-01-01" }));
        assert_eq!(future["result"]["protocolVersion"], PROTOCOL_VERSION);
    }

    #[test]
    fn a_notification_gets_no_answer_and_an_unknown_method_an_error() {
        assert!(handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let answer = ask("resources/list", json!({}));
        assert_eq!(answer["error"]["code"], METHOD_NOT_FOUND);
        assert_eq!(ask("ping", json!({}))["result"], json!({}));
    }

    /// Every tool only reads, says so, and is on its reference page.
    #[test]
    fn every_tool_reads_only_and_is_documented() {
        let page = include_str!("../docs/src/content/docs/reference/mcp.md");
        let tools = tools();
        assert!(tools.len() >= 9);
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true, "{name}");
            assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(page.contains(&format!("`{name}`")), "the tool `{name}` is not on docs/reference/mcp.md");
        }
    }

    #[test]
    fn a_tool_that_fails_says_why_in_its_answer() {
        let answer = ask("tools/call", json!({ "name": "nosuch", "arguments": {} }));
        assert_eq!(answer["result"]["isError"], true);
        assert!(answer["result"]["content"][0]["text"].as_str().unwrap().contains("no tool `nosuch`"));
        let answer = ask("tools/call", json!({ "name": "show", "arguments": {} }));
        assert!(answer["result"]["content"][0]["text"].as_str().unwrap().contains("needs a `kind`"));
        let answer = ask("tools/call", json!({ "name": "requests", "arguments": { "limit": "ten" } }));
        assert!(answer["result"]["content"][0]["text"].as_str().unwrap().contains("whole number"));
        let answer = ask("tools/call", json!({ "arguments": {} }));
        assert_eq!(answer["error"]["code"], INVALID_PARAMS);
    }
}
