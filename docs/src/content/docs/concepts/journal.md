---
title: The action journal
description: What turnout did, one JSON line per action - and what it deliberately never records.
---

Every action that changes state appends a line to `journal.jsonl` in the [data directory](/turnout/getting-started/): switching a binding, adding or removing an app or server, deploying, backing up, restoring, starting or stopping the gateway, sending a job to the background (`job.detach`) and stopping one (`job.stop`).

```json
{"at":"2026-08-08T22:06:55Z","action":"use","app":"web","server":"staging"}
{"at":"2026-08-08T22:07:31Z","action":"deploy","app":"web","server":"staging","detail":"#14 · 142 files"}
```

One object per line, so it is `tail`-able, `grep`-able and `jq`-able without a parser:

```bash
jq -r 'select(.action=="deploy") | "\(.at) \(.app) -> \(.server)"' journal.jsonl
```

The five most recent entries also show up at the end of [`turnout status`](/turnout/reference/status/), the last thirty in [`turnout report`](/turnout/reference/report/), and an assistant reads them through the `journal` tool of [`turnout mcp`](/turnout/reference/mcp/).

## What it never contains

The journal records **that** something happened, never the values involved. There are no secrets, no logins, no command output and no file contents in it - `turnout pass` is not journaled at all. Entries carry a timestamp, an action, the entity names and a short note like a file count or a backup name.

That is a design rule, not a filter: nothing in the writing path ever receives a secret to begin with. It means the file is safe to read, attach to a bug report or hand to an assistant.

A deploy's whole story - its build, its commit, what the restart printed - is in the [deploy history](/turnout/reference/history/) instead, under the number the journal line names. That record keeps command output the way a job's log does, so it stays out of the journal.

## Size

At 1 MiB the file rotates: the current journal becomes `journal.jsonl.1` and a fresh one starts. One previous generation is kept, so the journal cannot grow without bound; the readers above read both, so a rotation a moment ago does not empty what they show.

The gateway keeps a log of its own in the same spirit, one line per request it carries to a stand - see [`gateway requests`](/turnout/reference/gateway/#requests).

Writing is best-effort - if the journal cannot be written, the command you actually ran still succeeds.
