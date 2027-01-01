---
title: "report"
description: A snapshot of the switchyard to paste into a chat - apps and their stands, the gateway, jobs, the entities, the latest actions and requests - as markdown or JSON.
sidebar:
  order: 10.1
---

```bash
turnout report [--copy] [--json]
```

Writes down what an assistant or a colleague needs to know to help: where every app points, whether the gateway runs and what it noticed about the stands, which jobs run and how the last ones ended, the servers, credentials and targets, and the latest actions and gateway requests. Markdown, so it reads the same in a chat window as in an issue.

| Flag | Short | Description |
| --- | --- | --- |
| `--copy` | `-c` | Put the report on the clipboard instead of printing it |
| `--json` | | The report as JSON - the same fields, see [JSON output](/turnout/concepts/json-output/) |

```bash
turnout report --copy          # then paste it into the chat
turnout report > report.md
turnout report --json | jq '.requests[] | select(.failed)'
```

```text
# turnout report

turnout 1.11.0 · windows x86_64 · 2026-11-28 10:15:02 UTC

## Apps

| App | Stand | Address | Gateway port | Dev port |
| --- | --- | --- | --- | --- |
| web | staging | http://web.localhost | 7100 | 5100 |

## Gateway

running · pid 24180 · since 2026-11-28 08:02:11 UTC · front door http://localhost
- 'staging' answers 502 - the stand is down, not the app (since 2026-11-28 10:11:40 UTC)
...
```

## What is in it

| Part | From |
| --- | --- |
| Apps and groups | [`app list`](/turnout/reference/app/), [`group list`](/turnout/reference/group/) |
| Gateway | [`status`](/turnout/reference/status/): its state, front door and the signals it has up |
| Jobs | [`ps`](/turnout/reference/ps/): every job with a record, running or ended |
| Tunnels | [`tunnel list`](/turnout/reference/tunnel/) |
| Servers, credentials, targets | [`server list`](/turnout/reference/server/), [`credential list`](/turnout/reference/credential/), [`target list`](/turnout/reference/target/); `--json` has the [paths](/turnout/reference/path/) too |
| Latest actions | the last 30 entries of the [journal](/turnout/concepts/journal/) |
| Latest gateway requests | the last 30 lines of the gateway's [request log](/turnout/reference/gateway/#requests) |

**What is never in it:** a secret, a cookie value, a header or a body of a request, a job's output. It does carry names, the stands' addresses, the SSH users of the credentials and local paths - the data directory and the apps' project directories. Read it before you paste it somewhere public.

An assistant that speaks MCP can read the same views itself, and fresh each time: [`turnout mcp`](/turnout/reference/mcp/).
