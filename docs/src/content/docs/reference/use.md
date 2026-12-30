---
title: "use"
description: Bind an app to a server for development - the daily switch command.
sidebar:
  order: 6
---

```bash
turnout use [APP] [SERVER] [--no-check]
turnout use [APP] -
turnout use -
turnout use [APP] SERVER --only PATH
turnout use [APP] - --only PATH
```

| Flag | Short | Description |
| --- | --- | --- |
| `--only PATH` | | Switch this path of the app and what is beneath it, and nothing else; repeat for more. See [One path, another stand](#one-path-another-stand) |
| `--no-check` | `-n` | Skip the stand health check |

The daily command: point an app at a stand. The binding is written to turnout's state; a running [gateway](/turnout/reference/gateway/) picks it up on the very next request - no restarts, no env edits.

```bash
turnout use myapp staging     # work against staging
turnout use myapp prod-eu     # switch - sessions for staging stay alive in the jar
```

If the app has an allow-list of servers, only those are accepted; an empty list means the app may use any server from the catalog.

`use` also takes a [group](/turnout/reference/group/) name - every member of the group is bound in one go:

```bash
turnout use contour staging   # the whole contour switches together
```

## One path, another stand

Payments are being worked on against `prod-eu`, the rest of the app against `staging` - because only one of them has the data, or the new version of that one service:

```bash
turnout use myapp prod-eu --only /api/payments
```

```text
'myapp' now uses 'prod-eu' for /api/payments; the rest stays on 'staging'.
To end that: `turnout use myapp - --only api/payments`.
The running gateway picks this up automatically.
```

- **A path is itself and what is beneath it**: `/api/payments` and `/api/payments/12`, not `/api/payments-old`. It is the path the app asks the gateway for. Where two paths fit, the longer one wins.
- **A plain `use` moves the rest.** `turnout use myapp qa` sends everything but `/api/payments` to `qa`, and says that the path stays on `prod-eu`. It ends when you end it: `-` in place of the server, or the server's removal from the catalog.
- **You see it wherever you see the binding**: [`status`](/turnout/reference/status/) lists the path under the app, the [prompt line](/turnout/guides/prompt-line/) names both stands, `app show`, `server show` and the [request log](/turnout/reference/gateway/#requests) say which is which.
- **In the app's directory the server alone will do**: `turnout use prod-eu --only /api/payments`.
- **A group** takes `--only` too, for every member.

A session belongs to a stand, so the one on `staging` does not count on `prod-eu`, and `use` says when that is the case: log in there once - `turnout use myapp prod-eu`, then `turnout use myapp -`; the [jar](/turnout/concepts/gateway/#cookie-jar-per-appserver) keeps the session - or hand one over with [`turnout cookie set`](/turnout/reference/cookie/). An app that sends a token of its own sends the same one to both.

In Git Bash write the path without the slash in front, `--only api/payments`: Git Bash turns an argument that starts with one into a Windows path before turnout sees it. The commands turnout suggests are written that way, since it works in every shell.

What only the app's own stand decides stays with it: [variables](/turnout/reference/env/) for `dev` and `run`, and the stand a [deploy](/turnout/reference/deploy/) goes to.

## Picking, with the stands' health

Leave either argument out on a terminal and turnout asks. Picking the app first narrows the server list to the ones that app is allowed to use - see [Pickers](/turnout/concepts/pickers/).

Before the server list opens, every stand on it is asked once, all at the same time, and the answer is shown beside its name - so a stand that is off is not the one you pick by accident:

```text
? Point 'myapp' at ›
❯ staging  https://staging.example.com  up, 84 ms
  prod-eu  https://eu.example.com       down, 502
  qa       https://qa.example.com       unreachable
```

The stand you pick is not asked again.

## The health check

After a switch, `use` says whether the stand is there - one `GET` of its `/health`, the path most backends answer on:

```text
$ turnout use myapp staging
'myapp' now uses 'staging'.
The running gateway picks this up automatically.
'staging' is up: https://staging.example.com/health answered 200 in 84 ms.
```

- **up** - any answer below 500. A stand without a `/health` endpoint answers 404, and that still says it is there.
- **down** - 502, 503 or 504: the stand's web server is there, the application behind it is not.
- **unreachable** - no answer within 3 seconds: the machine is off, out of reach, or the name does not resolve.

The check never refuses the switch - you may be switching to a stand that is about to come back. `--no-check` (`-n`) skips it, in the picker too.

## The running gateway

A running gateway reads the binding on every request, so a switch needs nothing more - for an app it listens for. It listens on the ports the apps had when it started; an app registered or given another port since then is not routed until it starts again, and `use` says so:

```text
$ turnout use api staging
'api' now uses 'staging'.
The running gateway does not listen for 'api' on port 7101 - it was started before; restart it to route the traffic: `turnout gateway stop`, then `turnout gateway start` (the stands' sessions start over).
```

## Going back

`-` in place of the server takes the app back to the server it used before its last switch; `-` alone does that for whatever the last `use` switched. Like `cd -`, it toggles:

```bash
turnout use myapp prod-eu     # try the other stand
turnout use -                 # back to staging
turnout use -                 # and to prod-eu again
turnout use contour -         # a group goes back member by member
```

A member that had no server before stays where it is, and says so. Removing a server unbinds every app pointed at it - now or before - so `-` never leads to a stand that is gone.

The current bindings are always visible in [`turnout status`](/turnout/reference/status/), and the stand an app points at is in your prompt with [`status --short`](/turnout/guides/prompt-line/).
