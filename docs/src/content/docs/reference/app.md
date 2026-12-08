---
title: "app"
description: Manage apps - the local projects turnout works with.
sidebar:
  order: 3
---

```bash
turnout app <add|templates|list|show|edit|remove> [...]
```

An **app** is a local project: its path, its commands (`dev`, `build`, ...), its gateway port and the servers it is allowed to use. See [Entities](/turnout/concepts/entities/).

A project that describes itself in a [`turnout.json`](/turnout/reference/turnout-json/) is added with `turnout app add` in its directory and nothing else: its commands, build, variable and stand are read from the file on every command, and the catalog keeps only what is this machine's.

<!-- historical versions -->
You are not asked for a port of either kind. Since v0.18.0 turnout assigns the gateway port when the app is added and the dev port on the first `turnout dev`; both flags are still there for a project that insists on a specific number.
<!-- /historical versions -->

## add

```bash
turnout app add [NAME] [--path DIR] [--template NAME] [--port PORT] [--env-var NAME] [--env-file FILE] [--dev-port PORT]
                [--dist [TYPE=]DIR]... [--command NAME=CMD]... [--server SERVER]...
```

| Flag | Short | Description |
| --- | --- | --- |
| `--path` | `-p` | Project directory; with no name given, the current one when it holds a `turnout.json` |
| `--template` | `-t` | Start from a [template](/turnout/reference/templates/): its name, a template file's path, or `none` (default: the one the project matches) |
| `--port` | `-P` | Pin the app's gateway port; searched from 7100 on when the app is added |
| `--env-var` | `-e` | Variable that carries the gateway URL to the app's commands (default: the template's - `VITE_API_URL` for Vite, `NEXT_PUBLIC_API_URL` for Next.js - else `TURNOUT_GATEWAY_URL`) |
| `--env-file` | | Dotenv file turnout keeps in step with the port, relative to the project (default `.env.development.local`) |
| `--dev-port` | | Port the dev server listens on; searched from 5100 on at the first `dev` when unset, `0` hands it back |
| `--dist` | `-d` | Build artifact directory, relative to the project path (default: the template's, else whichever of `dist`, `build`, `out`, `public` exists); `TYPE=DIR` for a [build type](#build-types)'s own (repeatable) |
| `--command` | `-c` | Set a command as `NAME=CMD` (repeatable); overrides detected and template commands |
| `--server` | `-s` | Allow a server for this app (repeatable) |

With `NAME` or `--path` missing, the [wizard](#the-wizard) walks every field of the app, so nothing here needs a flag - unless the project has a [`turnout.json`](/turnout/reference/turnout-json/): then `turnout app add` in its directory, or `--path` to it, reads the file and asks nothing. Run again, it brings the app in line with the file instead of refusing the name. A flag that says otherwise than the file is refused, with the file as the place to change it.

### Ports turnout hands out

A new app is given a **gateway port** straight away - the first from 7100 on that no app holds and nothing on the machine is listening on. The search starts at 7100 and goes on through 7999: on Windows, Hyper-V, WSL and Docker Desktop reserve whole ranges of ports at boot, and a reserved port cannot be listened on however unused it is. Dev ports are found the same way from 5100 on, through 5999. When a range runs out, the error says why - how many ports apps hold, how many something listens on, and the spans the OS reserved (on Windows `netsh int ipv4 show excludedportrange protocol=tcp` lists them). It is assigned at this point rather than on first use because the number goes into the app's [dotenv file](#how-the-app-learns-the-gateway-address) immediately, which is what lets `pnpm dev` from an IDE reach the stand without turnout in the loop.

A port belongs to exactly one app and one use: `add`, `edit` and the form refuse a port another app already holds - **as either kind**, gateway or dev - and name that app and which of its ports it is. Two apps on one port would leave the gateway unable to bind the second listener, and a dev port on a gateway port puts the listener and the dev server on one number. An app's own two ports differ too; passing both flags at once swaps them cleanly.

```text
error: port 7100 is already used by app 'web' as its gateway port - pick another, or move 'web' first with `turnout app edit web --port PORT`
```

`--port PORT` pins a specific one - nothing is handed out then, so a full `7100-7999` does not stand in its way - and `turnout app edit NAME --port 0` hands it back - an app with no gateway port has no listener of its own and no address to carry, which is what you want for a project that talks to its stand directly.

An app registered by an older turnout that has no gateway port is given one when the data directory is migrated. **A port already written is kept as it stands**, including one from outside the range: the number is already in a dotenv file, and renumbering it would break a working setup silently.

## The wizard

`turnout app add` with nothing to go on, and `turnout app edit NAME` with no flags, open the same form. It asks for **every field an app has except the gateway port**, in order: the project directory, then - when adding - the [template](/turnout/reference/templates/) to start from, with the project's match as the default; the commands, the variable that carries the gateway URL, the dotenv file, the dev server port, the build artifact directory, the directory of each [build type](#build-types) - asked only of an app that has one - and the allowed servers. `edit` starts from the stored app, with its current values as the defaults - pressing enter through the form changes nothing. For an app its `turnout.json` describes, `edit` asks only what the file leaves to the machine: a dev port it does not pin, and the allowed servers. `add` refuses a directory with a `turnout.json` as its answer, and names the command that reads the file.

The gateway port is not among the questions: turnout assigns it, and `--port` changes it for the rare project that needs a particular number. It was the one question with no good answer - any free port does, and which ports are free is turnout's business.

Empty means *not set*: an empty dev port hands the port back so the next `dev` assigns a fresh one. Questions that would name nothing are skipped - an app whose port was handed back with `--port 0` has no address to carry, so the variable and the dotenv file are not asked for.

### Commands

The commands question shows what the app has and works on the list:

```
Commands of 'myshop':
  build     pnpm build
  dev       pnpm dev --port {port}
  storybook pnpm storybook
? Commands >
  Done
  Add a command
  Change a command line
  Rename a command
  Remove a command
```

**Add** offers turnout's own roles first - `dev`, `build`, `test`, `lint`, the ones run by name - and takes any other name for a command reachable through [`turnout run`](/turnout/reference/run/). **Change** edits a command line with the current one already filled in.

Detection proposes; it does not rule. On `add`, and on an `edit` that moves the app to another directory, turnout reads the project and fills in the roles it recognises - without ever overwriting a command set by hand. What it proposes is simply there in the list, to be corrected, renamed or removed.

Flags do the same non-interactively, for scripts: `--command NAME=CMD` sets one and `--command NAME=` removes it.

## How the app learns the gateway address

The port is set once, here. The app is handed the *address* (`http://localhost:PORT`) by two roads, so the project's own `.env` never carries it:

- **A variable on every command turnout runs.** `turnout dev`, and any custom command run through `turnout run`, get `VARIABLE=http://localhost:PORT` in their environment. `build`, `test` and `lint` do not: a variable in the process environment overrides every dotenv file whatever the mode, and a production bundle must not bake in localhost. The variable's name is per app (`--env-var`), because the framework decides what the app can see - Vite exposes only `VITE_*` to the client, Create React App only `REACT_APP_*`, Next.js only `NEXT_PUBLIC_*`. The project's [template](/turnout/reference/templates/) gives the name - `VITE_API_URL`, `NEXT_PUBLIC_API_URL`, `PUBLIC_API_URL` for Astro and SvelteKit - and a project no template matches gets `TURNOUT_GATEWAY_URL`: suggested by the wizard, and taken as it is by `app add` with flags unless `--env-var` says otherwise.
- **A dotenv file turnout keeps in step.** For the times the app is started past turnout - from an IDE, or with `pnpm dev` by hand - `app add`, `app edit` and `gateway start` write the same assignment into `.env.development.local` (or the file named with `--env-file`). Vite and CRA read `.env.*.local` on top of `.env` in development only, so the project's `.env` stays untouched and committable. Only one block of the file is turnout's: a header line and the assignment under it; everything else in the file survives every rewrite, and unsetting the port takes the block out again. The file name is appended to `.gitignore` when the project is a git repository. A file turnout stops keeping loses its block too: when `--env-file` names another file, when `--path` moves the app, and when the app is removed - a stale block in `.env.development.local` would otherwise keep winning over `.env.local`, which Vite ranks below it. A file that held nothing but the block goes with it.

Commands can also name the address inline: `{gateway}` in a command line is replaced with the URL and `{gateway_port}` with the number before the command runs - `vite --api {gateway}` works on every platform without `$VAR` or `%VAR%` syntax. A command that uses a placeholder on an app without a port is refused with the way to set one.

## The app's address

Every app answers at `http://NAME.localhost` through the gateway's [front door](/turnout/reference/gateway/#the-front-door), whatever port its dev server took. The port behind the name is the app's **dev port**: searched from 5100 on at the first `turnout dev` and kept from then on, or pinned with `--dev-port` (a project that insists on 3000, say). `--dev-port 0` hands an assigned port back; the next `dev` picks a fresh one. Like a gateway port, a dev port belongs to one app - and is never another app's gateway port.

`dev` hands the port to the server as the `PORT` variable and as `{port}` in the command line. Vite does not read `PORT`, so a Vite project's detected dev command already ends in `--port {port}` (`pnpm dev --port {port}`, `npm run dev -- --port {port}`); a project registered before that gets the same with `turnout app edit myapp --command "dev=pnpm dev --port {port}"`.

`app list` shows the front-door address of every app; `app show` prints it with the dev server port behind it; `turnout open myapp` opens it.

```bash
turnout app add myshop --path ~/dev/myshop --env-var VITE_API_URL
# Wrote ~/dev/myshop/.env.development.local (VITE_API_URL=http://localhost:7100).
```

With both given, `add` is fully non-interactive (useful for scripts): commands come from the project and the [template](/turnout/reference/templates/) it matches - which `add` names, and `--template` changes - adjustable via `--command`.

### Where the commands come from

When the project has a `package.json`, turnout reads its actual `scripts` instead of assuming names. Each of turnout's roles takes the first script that fills it:

| Role | Script names tried, in order |
| --- | --- |
| `dev` | `dev`, `serve`, `start`, `dev:server`, `watch` |
| `build` | `build`, `build:prod`, `compile`, `dist` |
| `test` | `test`, `test:unit`, `spec` |
| `lint` | `lint`, `lint:js`, `eslint` |

So a Vue CLI project whose dev script is `serve` gets `dev -> pnpm serve`, and `turnout dev` just works. A `build:next` script becomes the `build-next` command - the [build type](#build-types) `next`. Scripts that fill no role are kept under their own name, reachable through [`turnout run`](/turnout/reference/run/):

```bash
turnout run storybook myapp
```

A `package.json` without `scripts` falls back to the conventional command set for the detected manager. A project with no `package.json` gets its commands from its [template](/turnout/reference/templates/) - `cargo run` for a `Cargo.toml`, `go run .` for a `go.mod` - or none, to be given with `--command`.

```bash
turnout app add                        # wizard, from the current directory
turnout app add myapp --path ~/dev/myapp
turnout app add myapp --path ~/dev/myapp --template none   # the scripts as they are, no framework's settings
turnout app add legacy --path ~/dev/legacy --port 7001   # pin a port the stand expects
turnout app add api --path ~/dev/api --command "dev=make run" --server staging
turnout app add api -p ~/dev/api -c "dev=make run" -s staging   # same, short form
```

## templates

```bash
turnout app templates          # every template, a * on the one this directory matches
turnout app templates vite     # one, printed as its file - a start for your own
```

See [Templates](/turnout/reference/templates/). Both take `--json`.

## list / show

```bash
turnout app list          # one line per app: name, path, address, spare port
turnout app show myapp    # full card: commands, dist, build types, allowed servers
```

```
myshop  /home/me/dev/myshop  http://myshop.localhost (spare :7100)
api     /home/me/dev/api     http://api.localhost (spare :7101)
```

The address is the one to use and to share; the **spare** is the app's own gateway port, the way in when the front door cannot open (see [gateway](/turnout/reference/gateway/#the-front-door)). A bound app ends its line with the server it points at.

Both take `--json` and print the same fields as JSON - `list` an array of what `show` prints for one. See [JSON output](/turnout/concepts/json-output/).

`show` warns if the project directory no longer exists on disk. Omit the name on a terminal and turnout offers a [picker](/turnout/concepts/pickers/); `edit` and `remove` do the same.

## Build types

```bash
turnout app edit web --command build-next="pnpm build:next" --dist next=dist-next
turnout app show web
#   Dist:     dist
#   Builds:   next -> dist-next
```

A command named `build-TYPE` is a build of that type, run by [`turnout build --type TYPE`](/turnout/reference/run/#build-types) and shipped by a [target](/turnout/reference/target/#build-type) that names it. `--dist TYPE=DIR` says what the type leaves when it is not the app's `dist`; a type with no directory of its own leaves `dist`, and `--dist next=` takes the directory away. A directory named for a type with no command of its own makes the type known too: one built elsewhere - by CI - and only deployed from here. `show` lists every type with what it leaves, and says which are built elsewhere; `--json` has `dists` and `build_types`.

A value of `--dist` with `=` in it names a type's directory, the way `--command` names a command: a default directory whose name holds `=` cannot be given this way.

## edit

```bash
turnout app edit myapp                              # the wizard, over every field
turnout app edit myapp --port 7200                  # pin another port; the dotenv file follows
turnout app edit myapp --env-var REACT_APP_API_URL  # the name the framework can see
turnout app edit myapp --command "deploy=make ship" # add or override a command
turnout app edit myapp --command deploy=            # remove a command
turnout app edit myapp --add-server prod --rm-server staging
turnout app edit myapp --template next              # lay a template over the app
```

| Flag | Short | Description |
| --- | --- | --- |
| `--path` | `-p` | Project directory |
| `--port` | `-P` | The app's gateway port; `0` leaves the app without one |
| `--env-var` | `-e` | Variable that carries the gateway URL to the app's commands (default `TURNOUT_GATEWAY_URL`) |
| `--env-file` | | Dotenv file turnout keeps in step with the port, relative to the project (default `.env.development.local`) |
| `--dev-port` | | Port the dev server listens on; searched from 5100 on at the first `dev` when unset, `0` hands it back |
| `--dist` | `-d` | Build artifact directory, relative to the project path; `TYPE=DIR` for a [build type](#build-types)'s own, `TYPE=` to remove that (repeatable) |
| `--command` | `-c` | Set a command as `NAME=CMD`, or `NAME=` to remove it (repeatable) |
| `--add-server` | `-a` | Allow a server (repeatable) |
| `--rm-server` | `-r` | Disallow a server (repeatable); emptying the allow-list this way is refused - see `--any-server` |
| `--any-server` | | Lift the allow-list: the app may use any server |
| `--template` | `-t` | Lay a [template](/turnout/reference/templates/) over the app: what it names replaces what the app held; the other flags still have the last word |

### The allow-list

An app with no allow-list may use any server; one with a list may use only the servers on it - `use`, `target add`, `target edit` and a deploy all hold it to that. Because an empty list allows **every** server, a list is never emptied as a side effect: `--rm-server` that would take off the last entry is refused, and so is [`server remove`](/turnout/reference/server/#remove) of an app's only server. Lifting the restriction is said by name:

```bash
turnout app edit web --any-server
```

In the form, leaving every server unpicked lifts it the same way, and the question says so.

## remove

```bash
turnout app remove myapp [--yes]
```

Removes the app from the catalog. In the project on disk, turnout takes out only its own block from the app's [dotenv file](#how-the-app-learns-the-gateway-address) - the freed gateway port goes to the next app added, and the line left behind would point this project at that app's gateway. Everything else in the project is never touched.

The app leaves every group it was in, and a group it was the last member of goes with it; its targets go too, and so do the variables stored for it with [`turnout env`](/turnout/reference/env/) - out of the keyring as well. Neither is left behind as the last switch, so a following `turnout use -` says there is nothing to go back to rather than naming something that is gone.
