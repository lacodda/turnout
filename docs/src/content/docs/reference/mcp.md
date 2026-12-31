---
title: "mcp"
description: Serve what turnout knows to an AI assistant over MCP - read-only - so it can see where your apps point, what the gateway saw and how your jobs ended.
sidebar:
  order: 10.2
---

```bash
turnout mcp
```

Runs a [Model Context Protocol](https://modelcontextprotocol.io) server on standard input and output, for an assistant to start - Claude Code, Claude Desktop, Cursor, any client that speaks MCP. With it the assistant reads for itself what you would otherwise paste into the chat: where every app points, what the gateway noticed about the stands, which requests failed, how the last build ended.

**It only reads.** Every tool builds the same view the matching command prints with `--json` ([JSON output](/turnout/concepts/json-output/)), and none of them changes anything: switching a stand, deploying, stopping a job stay with you at the keyboard - the assistant suggests the command. Nothing a view never holds reaches the assistant either: no secret, no cookie value, no header or body of a request.

## Adding it to an assistant

Claude Code:

```bash
claude mcp add turnout -- turnout mcp
```

A client configured with JSON - Claude Desktop, Cursor and most others:

```json
{
  "mcpServers": {
    "turnout": { "command": "turnout", "args": ["mcp"] }
  }
}
```

The server runs in the directory the client starts it in. That matters for one tool: `logs` without a name reads the jobs of the app whose directory that is, as [`turnout logs`](/turnout/reference/logs/) does in a terminal.

## The tools

| Tool | Arguments | What it gives |
| --- | --- | --- |
| `status` | | Everything [`turnout status --json`](/turnout/reference/status/) prints: apps and the stand each points at, the gateway and its signals (a stand down, a session expired), running jobs and tunnels, the catalogs, the latest actions. The one to read first |
| `ps` | | Every job, as [`turnout ps --json`](/turnout/reference/ps/): running, or how it ended, with its port, address and log file |
| `show` | `kind`, `name` | Entities as `KIND list --json` and `KIND show NAME --json`: `kind` is `app`, `server`, `credential`, `path`, `target`, `group` or `tunnel`; without a `name`, every one of the kind |
| `journal` | `app`, `limit` | The latest entries of the [journal](/turnout/concepts/journal/), newest last (50 unless `limit` says) |
| `requests` | `app`, `failed`, `limit` | The gateway's [request log](/turnout/reference/gateway/#requests), as `gateway requests --json`: method, path, the stand's status or why it did not answer, the time and size |
| `logs` | `name`, `command`, `lines`, `failed` | The last lines a job wrote (200 unless `lines` says): an app's job, `gateway`, or `tunnel` with the tunnel's name as `command`; `failed` reads the last failure's output |
| `history` | `name`, `limit` | The deploys made from this machine, as [`turnout history --json`](/turnout/reference/history/) |
| `doctor` | | The local checklist of [`turnout doctor --json`](/turnout/reference/doctor/), each check with its fix. It asks the stands, so it takes a few seconds; it repairs nothing |
| `report` | | Everything at once, as [`turnout report --json`](/turnout/reference/report/) |

A tool that cannot answer - no app by that name, an argument of the wrong type or by a name the tool does not have - says why in its answer, so the assistant can read it and ask again. A misspelt argument is refused rather than dropped: `requests` with `aap: web` would otherwise answer about every app. Every tool is marked read-only for the client (`readOnlyHint`), and only `doctor` reaches beyond this machine.

## The protocol

The stdio transport: JSON-RPC 2.0, one message per line. Clients of every revision from 2024-11-05 to 2026-07-28 are answered in their own, by [`lacodda-mcp`](https://crates.io/crates/lacodda-mcp), the crate the line's servers share. Each document goes out as text, and an object as `structuredContent` too. Nothing but protocol is written to standard output; anything turnout has to say for itself goes to standard error. The server runs until the client closes its input ([ADR 0041](https://github.com/lacodda/turnout/blob/main/docs/adr/0041-an-assistant-reads-turnout-over-mcp.md)).

No MCP in the conversation - an assistant in a browser, a colleague, an issue? [`turnout report`](/turnout/reference/report/) writes the same facts down as markdown to paste.
