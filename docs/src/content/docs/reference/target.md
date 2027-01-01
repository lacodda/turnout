---
title: "target"
description: Manage targets - named deploy targets joining an app, a server, a credential and a path.
sidebar:
  order: 6.5
---

```bash
turnout target <add|list|show|edit|rename|remove> [...]
```

A **target** is a named deploy route: which [app](/turnout/reference/app/) goes to which [server](/turnout/reference/server/), logging in as which [credential](/turnout/reference/credential/), landing in which [path](/turnout/reference/path/). It is what [`turnout deploy`](/turnout/reference/deploy/) addresses.

```bash
turnout target add --app myapp --server prod --credential prod-deploy --path wwwroot
turnout deploy myapp-prod        # from any directory
```

<!-- historical versions -->
Before v0.11.0 this relationship lived inside the server as a map from app to path. It had no name, so it could not be listed, renamed or reused, and a deploy had to be re-described every time it differed from the default. See [ADR 0013](https://github.com/lacodda/turnout/blob/main/docs/adr/0013-named-builds.md).
<!-- /historical versions -->

## add

```bash
turnout target add [NAME] [--app APP] [--server SERVER] [--credential NAME] [--path NAME]
                          [--url URL] [--health URL | --health-command CMD] [--health-wait SECS]
                          [--keep-backups N] [--env-file FILE] [--build-type TYPE]
```

| Flag | Short | Description |
| --- | --- | --- |
| `--app` | `-a` | The app whose artifacts travel |
| `--server` | `-s` | The server they land on |
| `--credential` | `-C` | The credential that logs in (defaults to the server's) |
| `--path` | `-p` | The named path they are written to |
| `--url` | `-u` | Where the deployed app answers, when that is not the server's URL - see [Address](#address) |
| `--health` | | After a deploy, `GET` this: a path under the target's address (`/health`) or a full URL - see [Health check](#health-check) |
| `--health-command` | | After a deploy, run this on the server, in the deploy directory, instead |
| `--health-wait` | | How long the check keeps asking, in seconds (default 60) |
| `--keep-backups` | | How many backups of its deploy directory the stand keeps (default 5) - see [Backups](#backups) |
| `--env-file` | | Write the app's variables for this server into this file on every deploy - see [Env file](#env-file) |
| `--build-type` | `-t` | Ship this build type of the app instead of its default build - see [Build type](#build-type) |

Anything missing is asked for on a terminal, with the server's own credential pre-selected. Every part must already exist: a target names entities, it does not create them. An app with an [allow-list](/turnout/reference/app/) is held to it - the server has to be on the list.

**The name defaults to `APP-SERVER`.** Both halves were chosen by you, so the generated name is one you recognize - `myapp-prod`, `web-staging`. Pass a name to use your own. A name already taken gains a numeric suffix rather than overwriting, because two targets for one pair is a real shape - a staging root beside the live one - and losing either silently would be worse than an ugly name.

## Profiles

The end of a target's name is its **profile**: `myapp-stage` is the app `myapp` at the profile `stage`, and `myapp@stage` names it wherever a target is named.

```bash
turnout deploy myapp@stage       # the target myapp-stage
turnout rollback myapp@stage
turnout ssh myapp@stage
turnout deploy --group front@stage     # every app of the group 'front', each to its own
```

There is nothing to set up: a target named `APP-SERVER`, as `add` does by default, has its server's name for a profile. Name targets by role instead - `web-stage` on one machine, `api-stage` on another - and the profile spans servers.

`myapp@stage` means that target and nothing else. An app with no `myapp-stage` is refused with the profiles it has, rather than deployed to the stand it is [bound](/turnout/reference/use/) to; so is a target by that name that ships another app.

## list / show

```bash
turnout target list          # name, app -> server, credential and path
turnout target show myapp-prod   # full card: the build it ships, the directory files land in, what runs there before and after, the address, the health check, the backups kept, the env file
```

Both take `--json` and print the same fields as JSON - `list` an array of what `show` prints for one. See [JSON output](/turnout/concepts/json-output/).

Omit the name on a terminal and turnout offers a [picker](/turnout/concepts/pickers/).

`turnout server show` lists the targets that land on a server, and `turnout path show` the ones that write into a path - the relationship reads from every side.

## edit

```bash
turnout target edit myapp-prod --path staging-root
turnout target edit myapp-prod --credential root
turnout target edit myapp-prod                  # interactive wizard
```

| Flag | Short | Description |
| --- | --- | --- |
| `--server` | `-s` | The server it deploys to |
| `--credential` | `-C` | The credential it logs in with |
| `--path` | `-p` | The path it writes into |
| `--url` | `-u` | Its own address; empty clears it |
| `--health` | | A URL check; empty clears the check |
| `--health-command` | | A command check; empty clears the check |
| `--health-wait` | | How long the check keeps asking; keeps the probe as it is |
| `--keep-backups` | | How many backups the stand keeps |
| `--env-file` | | The file a deploy writes the app's variables into; empty stops writing it |
| `--build-type` | `-t` | The build type it ships; empty ships the default build |

Each health flag changes its own part: a new probe keeps the wait, a wait keeps the probe. A wait with no check to belong to is refused rather than dropped.

`--server` is held to the app's allow-list as `add` is: a target cannot be moved onto a server its app may not use.

The app is not editable: a target that changes which app it deploys is a different route, and renaming one into another silently is how a deploy ends up somewhere nobody chose. Add a new target instead.

## Address

A server's URL is the stand the [gateway](/turnout/reference/gateway/) routes an app's requests to - usually an API. What a deploy puts on that machine is often seen elsewhere: an admin front end on its own host name, a site under a path. `--url` says where:

```bash
turnout target edit admin-prod --url https://admin.example.com
turnout open admin-prod          # opens https://admin.example.com
```

[`open`](/turnout/reference/open/), `deploy --open` and a health check given as a path all use it; a target without one uses its server's URL - or, when its app's [`turnout.json`](/turnout/reference/turnout-json/#the-stand) describes a stand, `http://HOST:PORT`: the host of the server's URL and the stand's port. `show` says which.

## Health check

A deploy that uploads and restarts has not yet shown that the stand works. A target's health check is how it shows it - after the restart, turnout asks until the stand answers or the wait runs out:

```bash
turnout target edit myapp-prod --health /health                       # GET {address}/health
turnout target edit myapp-prod --health-command "curl -fsS localhost:3000/health"
turnout target edit myapp-prod --health-wait 120                     # a slow starter
```

- **A URL** passes when it answers below 400 within the wait. Redirects are not followed, and a 404 fails it - a health address that is not there is a deploy that lost its routes. A self-signed certificate is accepted only when the server is marked `--insecure`.
- **A command** runs on the server, in the deploy directory, the way a path's restart does; exit code 0 passes. Useful when the stand only listens on localhost, or when "it works" means something an HTTP answer cannot say.

A target with no check of its own asks the `stand.health` path its app's [`turnout.json`](/turnout/reference/turnout-json/#the-stand) names, under the address above; the same file gives the restart to a path that has none. Nothing of it is copied into the target - a port changed in the file reaches the next deploy - and a check set here wins.

A deploy that fails its check - or whose restart fails - is **rolled back**: see [Health check and rollback](/turnout/reference/deploy/#health-check-and-rollback).

In Git Bash, a path like `/health` is rewritten into `C:/Program Files/Git/health` before turnout sees it; turnout recognizes that shape and says so. Prefix the command with `MSYS_NO_PATHCONV=1`, double the slash (`--health //health`, stored as `/health`), or use PowerShell.

A run that overrides the server or the path (`deploy myapp-prod --path other`) goes to a different stand, so the target's check is not asked there, and the deploy says so.

## Backups

```bash
turnout target edit myapp-staging --keep-backups 3
```

Every backup turnout leaves on a stand - `backup`, `deploy --backup`, a checked deploy rolled back to its backup - prunes the older ones down to this number afterwards (5 when the target says nothing). It lives on the target and not on the path because the disk is the stand's: the same path deployed to a Pi and to a VPS wants a different count. `0` is refused - it would remove each backup the moment it is taken; [`turnout backup prune TARGET --keep 0`](/turnout/reference/backup/#backup-prune) removes them all once.

`show` prints the number in force, and `--json` carries it as `keep_backups` with the default filled in.

## Env file

```bash
turnout target edit myapp-prod --env-file .env
turnout target edit myapp-prod --env-file /etc/myapp/env     # outside the deploy directory
turnout target edit myapp-prod --env-file ""                 # stop writing it
```

With an env file, every deploy of the target writes the variables [`turnout env`](/turnout/reference/env/) holds for its app on its server into that file on the stand - the same set `turnout dev` hands the app here. The name is relative to the deploy directory, or absolute. See [what the deploy does with it](/turnout/reference/deploy/#the-apps-variables).

No file is written unless a target asks for one. A deploy directory is often a web root, and a `.env` put there unasked would be served to whoever requests it: for a site, name a file outside the directory, or keep the variables out of the stand altogether and let the build bake in what the bundle needs.

`show` prints the file, and `--json` carries it as `env_file` - `null` when none is written.

## Build type

An app can build in more than one way - `build` for the release, `build-next` for what a stand tries out (see [build types](/turnout/reference/run/#build-types)). A target ships one of them:

```bash
turnout target add web-next --app web --server staging --path web-next --build-type next
turnout deploy web-next          # runs `build-next`, uploads what it leaves
```

The deploy runs the type's command and uploads the type's directory - its own when the app names one (`--dist next=dist-next`), the app's `dist` otherwise. A type the app does not know is refused when the target is made: a `build-next` command, or a directory named for `next` (a type built elsewhere and only deployed from here), is what makes it known. `target show` says which build the target ships and where it is taken from; [`turnout doctor`](/turnout/reference/doctor/) reports a target whose type its app no longer knows - a `turnout.json` that dropped it after a `git pull`.

`turnout deploy TARGET --build-type TYPE` ships another type for one run, to the same stand; `--build-type ""` ships the default build.

## rename

```bash
turnout target rename myapp-prod live
```

Only the handle moves; the route stays exactly as it was. Useful when the generated `APP-SERVER` name stops matching how you talk about it.

## remove

```bash
turnout target remove myapp-prod [--yes]
```

The app, server, credential and path it named are untouched - only the connection between them is gone.

The reverse also holds: removing any of the four takes the targets that named it, because a target missing one of its parts cannot deploy. `turnout path remove` and `turnout server remove` list what goes with them before asking.

## Deploying without a target

`turnout deploy` with no target still works: the app comes from the current directory, the server from the [binding](/turnout/reference/use/), and the credential from the server. If no target exists for that pair, turnout asks which path to deploy into, and offers to save the answer as a target once the deploy succeeds - so it is asked once, not every time.

In a script there is nobody to ask, so pass `--path` (and `--credential` if it differs from the server's), or create the target up front.
