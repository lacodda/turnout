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
//! The protocol is the line's own crate, `lacodda-mcp`: it holds the arguments
//! of a call to the schema the tool was listed with, answers a tool that fails
//! with its reason, and keeps standard output for the protocol whatever a
//! check or a library prints. Here are the tools and what they read.

use anyhow::{Result, bail};
use lacodda_mcp::{Answer, Call, Server, Tool};
use serde::Serialize;
use serde_json::json;

use crate::requests::Filter;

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
    server().serve(&mut ())?;
    Ok(())
}

/// The whole server. It has no state: every call reads the catalogs afresh,
/// as every command does.
fn server() -> Server<()> {
    Server::new("turnout", env!("CARGO_PKG_VERSION"))
        .instructions(INSTRUCTIONS)
        .hint("an assistant starts this, not a person: `claude mcp add turnout -- turnout mcp`; Ctrl+C ends it")
        // The whole chain of causes: the last of them is usually the reason.
        .tools(tools(), |_, call| run(call).map_err(|err| format!("{err:#}")))
}

/// The kinds `show` takes, as `turnout KIND list` names them.
const KINDS: [&str; 7] = ["app", "server", "credential", "path", "target", "group", "tunnel"];

/// Every one only reads; `doctor` alone asks something beyond this machine.
fn tools() -> Vec<Tool> {
    let app = json!({ "type": "string", "description": "Only this app" });
    let limit = |what: &str| json!({ "type": "integer", "minimum": 0, "description": format!("How many of the latest {what} (default {LISTED})") });
    vec![
        Tool::reads(
            "status",
            "Where everything stands, as `turnout status --json`: every app and the stand it points at, the gateway and what it noticed about the stands (a stand down, a session expired), the running jobs and tunnels, the catalogs by name, the latest actions. Read this first.",
        ),
        Tool::reads(
            "ps",
            "Every job turnout keeps a record of, as `turnout ps --json`: dev servers, builds, tests, deploys, watches, the gateway, tunnels - running or how it ended, its port, address and log file.",
        ),
        Tool::reads(
            "show",
            "The entities turnout knows, as `turnout KIND list --json` and `KIND show NAME --json` print them: every one of a kind, or one by name. Credentials say whether a secret is stored, never the secret.",
        )
        .takes(
            json!({
                "kind": { "type": "string", "enum": KINDS, "description": "Which kind of entity" },
                "name": { "type": "string", "description": "One by name; every one of the kind when left out" },
            }),
            &["kind"],
        ),
        Tool::reads(
            "journal",
            "What turnout did, newest last: switches, deploys, backups, catalog changes, jobs sent to the background and stopped. Names and short notes only - never values or output.",
        )
        .takes(
            json!({ "app": app, "limit": limit("entries") }),
            &[],
        ),
        Tool::reads(
            "requests",
            "What the gateway carried between an app and its stand, newest last, as `turnout gateway requests --json`: method, path, the stand's status or why it did not answer, how long it took, bytes each way. Query secrets are [redacted]; no headers or bodies. The first place to look when an app's API calls fail.",
        )
        .takes(
            json!({
                "app": app,
                "failed": { "type": "boolean", "description": "Only the ones that failed: no answer, 400 and above, or an answer that broke off" },
                "limit": limit("requests"),
            }),
            &[],
        ),
        Tool::reads(
            "logs",
            "The last lines a job wrote, as `turnout logs`: a dev server, the latest build or test, a deploy, a watch, the gateway (`name` = gateway), a tunnel (`name` = tunnel, `command` = its name). Without a name, the app of the directory turnout was started in.",
        )
        .takes(
            json!({
                "name": { "type": "string", "description": "App name, `gateway` or `tunnel`" },
                "command": { "type": "string", "description": "Which of the app's commands (its running job, else its latest, when left out)" },
                "lines": { "type": "integer", "minimum": 0, "description": format!("How many of the last lines (default {LOG_LINES})") },
                "failed": { "type": "boolean", "description": "The output of the last failure, kept even after the job ran again" },
            }),
            &[],
        ),
        Tool::reads(
            "history",
            "The deploys made from this machine, newest last, as `turnout history --json`: where each went, its build and commit, how it ended, what the restart printed and the health check found.",
        )
        .takes(
            json!({
                "name": { "type": "string", "description": "Only the deploys of this target or app" },
                "limit": { "type": "integer", "minimum": 0, "description": "How many of the newest deploys (default 20)" },
            }),
            &[],
        ),
        Tool::reads(
            "doctor",
            "The local checklist `turnout doctor --json` runs - tools, ports, dotenv files, the gateway, tunnels, stands and sessions - each check with what is wrong and the command that fixes it. It asks the stands, so it can take a few seconds; it repairs nothing.",
        )
        .reaches_out(),
        Tool::reads(
            "report",
            "Everything at once, as `turnout report --json`: apps, the gateway, every job, tunnels, servers, credentials, paths, targets, the latest actions and requests.",
        ),
    ]
}

/// A name or a word as somebody typed it; blank is as good as absent.
fn text(call: &Call<'_>, name: &str) -> Option<String> {
    call.text(name).map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

fn run(call: &Call<'_>) -> Result<Answer> {
    let latest = |default: usize| call.count("limit").unwrap_or(default);
    match call.name() {
        "status" => document(&crate::commands::status::view()?),
        "ps" => document(&crate::commands::jobs::views()?),
        "show" => show(call),
        "journal" => document(&crate::journal::views(text(call, "app").as_deref(), latest(LISTED))),
        "requests" => {
            let filter = Filter {
                app: text(call, "app"),
                failed: call.flag("failed"),
            };
            document(&crate::requests::views(&filter, latest(LISTED))?)
        }
        "logs" => {
            let count = call.count("lines").unwrap_or(LOG_LINES);
            let lines = crate::commands::jobs::log_lines(text(call, "name"), text(call, "command"), count, call.flag("failed"))?;
            Ok(if lines.is_empty() {
                "(the log is empty)".into()
            } else {
                lines.join("\n").into()
            })
        }
        "history" => document(&crate::commands::history::views(text(call, "name").as_deref(), latest(20))?),
        "doctor" => document(&crate::commands::doctor::local_view()?),
        "report" => document(&crate::commands::report::view()?),
        other => bail!("turnout has no tool `{other}`"),
    }
}

/// `show`: every entity of a kind, or the one named.
fn show(call: &Call<'_>) -> Result<Answer> {
    let kind = call.text("kind").unwrap_or_default();
    let name = text(call, "name");
    let name = name.as_deref();
    match kind {
        "app" => pick(crate::commands::app::views()?, name, kind, |view| &view.name),
        "server" => pick(crate::commands::server::views()?, name, kind, |view| &view.name),
        "credential" => pick(crate::commands::credential::views()?, name, kind, |view| &view.name),
        "path" => pick(crate::commands::path::views()?, name, kind, |view| &view.name),
        "target" => pick(crate::commands::target::views()?, name, kind, |view| &view.name),
        "group" => pick(crate::commands::group::views()?, name, kind, |view| &view.name),
        "tunnel" => pick(crate::commands::tunnel::views()?, name, kind, |view| &view.name),
        other => bail!("there is no kind `{other}`: one of {}", KINDS.join(", ")),
    }
}

/// All the views, or the one whose name is `name`.
fn pick<T: Serialize>(views: Vec<T>, name: Option<&str>, kind: &str, key: impl Fn(&T) -> &String) -> Result<Answer> {
    let Some(name) = name else {
        return document(&views);
    };
    let known: Vec<String> = views.iter().map(|view| key(view).clone()).collect();
    match views.into_iter().find(|view| key(view) == name) {
        Some(view) => document(&view),
        None if known.is_empty() => bail!("there is no {kind} named '{name}' - there are none yet"),
        None => bail!("there is no {kind} named '{name}' - there are: {}", known.join(", ")),
    }
}

/// The document the matching command prints with `--json`.
fn document<T: Serialize>(view: &T) -> Result<Answer> {
    Ok(Answer::document(view)?)
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn call(name: &str, arguments: Value) -> Value {
        let server = server();
        let mut session = server.session();
        let ask = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } } });
        assert_eq!(session.answer(&mut (), &ask).unwrap()["result"]["serverInfo"]["name"], "turnout");
        let ask = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": name, "arguments": arguments } });
        session.answer(&mut (), &ask).unwrap()["result"].clone()
    }

    /// Every tool only reads, says so, and is on its reference page.
    #[test]
    fn every_tool_reads_only_and_is_documented() {
        let page = include_str!("../docs/src/content/docs/reference/mcp.md");
        assert_eq!(server().faults(), Vec::<String>::new());
        let server = server();
        let listed = server
            .session()
            .answer(&mut (), &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert!(tools.len() >= 9);
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true, "{name}");
            assert_eq!(tool["annotations"]["openWorldHint"], name == "doctor", "{name}");
            assert!(page.contains(&format!("| `{name}` |")), "the tool `{name}` is not on docs/reference/mcp.md");
            for argument in tool["inputSchema"]["properties"].as_object().unwrap().keys() {
                assert!(
                    page.contains(&format!("`{argument}`")),
                    "`{argument}` of `{name}` is not on docs/reference/mcp.md"
                );
            }
        }
    }

    #[test]
    fn a_call_that_cannot_be_answered_says_why() {
        for (name, arguments, why) in [
            ("nosuch", json!({}), "nosuch"),
            ("show", json!({}), "kind"),
            ("show", json!({ "kind": "cupboard" }), "credential"),
            ("requests", json!({ "limit": "ten" }), "limit"),
            // Dropped in silence, it would answer about every app.
            ("requests", json!({ "aap": "web" }), "aap"),
        ] {
            let result = call(name, arguments);
            assert_eq!(result["isError"], true, "{name}: {result}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(why), "{name}: {text}");
        }
    }
}
