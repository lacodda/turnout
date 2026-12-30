---
title: "up"
description: Start the dev servers of a whole group in the background with one command, and wait until every one of them answers.
sidebar:
  order: 8.01
  label: up / down
---

```bash
turnout up [GROUP | APP]
turnout down [GROUP | APP]
```

A front end is no use without the API behind it, and starting both is two terminals or two commands. `up` starts the `dev` server of every app of a [group](/turnout/reference/group/) as a [background job](/turnout/concepts/background-jobs/) - what `turnout dev APP --detach` does for one - and returns once each of them answers.

```bash
turnout group add front --app web --app api
turnout up front
```

```
[web] pnpm dev --port 5100
[web] http://web.localhost -> dev server port 5100
[api] pnpm start --port 5101
[api] http://api.localhost -> dev server port 5101
front:
  web  http://web.localhost  in 1.2s
  api  http://api.localhost  in 3.4s
```

- **Without a name** it is the only group there is; with several, a list to pick from.
- **An app's name** works too: one server, with the same waiting.
- **What is up already stays as it is** and is listed as such, so `up` after one server died starts that one.
- **An app with no `dev` command** - a library the group has for [`use`](/turnout/reference/use/) or [`consist`](/turnout/reference/consist/) - is left out, and named.

## All of them, or a reason

Before the first server starts, every app is looked at: its directory, its [`turnout.json`](/turnout/reference/turnout-json/), its variables, its port. If something is in the way of one, nothing is started, and the error says what.

A server that dies while it comes up is reported with the end of its output, and `up` exits with an error. The others stay up:

```
api dev: ended (exit 1)
Error: connect ECONNREFUSED 127.0.0.1:5432
full output: ~/.local/share/lacodda/turnout/logs/failed/api.dev.log
front:
  web  http://web.localhost  in 1.3s
  api  ended (exit 1)
error: api of 'front' did not come up - the rest is up, and `turnout down front` stops it
```

So a script can wait for the whole contour: `turnout up front && pnpm test:e2e`.

A server that runs and never says it is up is not a failure - some never do. After a minute and a half `up` stops waiting for it and says so.

The waiting is only looking. Ctrl+C ends it, and the servers go on; [`turnout ps`](/turnout/reference/ps/) shows where they are.

## One notification

When the last server of the group answers, one [notification](/turnout/concepts/notifications/) says `front is up`, with a button per app - not one for each. A server that dies says so itself, as any background job does.

## `down`

```bash
turnout down front
```

Stops the `dev` server of every app of the group, however it was started - the counterpart of `up`, and nothing else: a `storybook`, a build or a deploy of those apps goes on. [`turnout stop APP`](/turnout/reference/stop/) stops everything an app runs.

Without a name it is the group that is up; with several up, a list to pick from.

The [gateway](/turnout/reference/gateway/) is not a part of any group, so neither command touches it: `up` says when it is not running.
