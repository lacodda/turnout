---
title: "turnout.json"
description: The file a project describes itself to turnout in - its commands, its build, the variable it reads its backend's address from, its stand - read by every command, the same for everyone who clones it.
sidebar:
  order: 3.1
---

A project can say what turnout needs to know about it in a `turnout.json` at its root, committed with the rest of the repository. Whoever clones it runs one command and gets the same setup:

```bash
cd ~/dev/demo-svc
turnout app add
# App 'demo-svc' added, as turnout.json describes it: commands build, dev, test, dist target/stand,
# no gateway port, a stand on port 8100.
```

Nothing is asked: `app add` with no name in a directory that holds the file - or `app add --path DIR` - reads it as it is.

```json
{
  "$schema": "https://lacodda.github.io/turnout/turnout.schema.json",
  "name": "demo-svc",
  "commands": {
    "build": "sh tools/stand/stage.sh target/stand",
    "dev": "cargo run",
    "test": "cargo test"
  },
  "dist": "target/stand",
  "stand": {
    "port": 8100,
    "restart": "docker compose -f deploy/compose.yml up -d --build --remove-orphans",
    "health": "/api/health"
  }
}
```

## Read, not copied

The file is read every time turnout reads its catalog - by `dev`, `build`, `deploy`, `status`, the gateway - not once when the app is added. A colleague's commit that changes the build command reaches the next `turnout build` after `git pull`; there is no copy in the catalog to go stale.

What the file says is the project's: the same for everyone, so it lives in the repository. What only this machine knows stays in turnout's catalog:

| In turnout.json - the project's | In the catalog - the machine's |
| --- | --- |
| the name, and so the address `http://NAME.localhost` | where the clone is |
| the commands it names | commands of your own, under a name the file does not use |
| what a build leaves (`dist`, and `dists` per build type) | the gateway port's number |
| the variable it reads the backend's address from, its dotenv file | the servers the app may use |
| a pinned dev port | a dev port turnout assigned, when the file pins none |
| the stand: its port, restart, health path and how its data is copied | which server it is on, who logs in, where files land |

`app edit` and `app add` refuse a flag that says otherwise than the file - `--dist` (and `--dist TYPE=DIR`), `--env-var`, `--env-file`, a `--dev-port` the file pins, a `--command` the file names - with the file as the place to change it: the file would win on the next read anyway. A flag that says the same as the file passes, so a script written before the project had its file keeps working. The rest is the flags' as for any app: `--port` (the number, when the file names `env_var`), `--dev-port` (when the file pins none), `--command` under a name of your own, the allowed servers.

`app show` says the app is described and shows the stand; `--json` has `described`, `stand`, and `unreadable` when the file does not read.

## The keys

| Key | What it says |
| --- | --- |
| `name` | The app's name in the catalog: lowercase letters, digits and dashes. Required |
| `commands` | turnout's roles - `dev`, `build`, `test`, `lint` - and any other command by name, run with [`turnout run`](/turnout/reference/run/). A command named `build-TYPE` is a [build type](/turnout/reference/run/#build-types): `build-next` is the `next` build |
| `dist` | What a build leaves and a deploy uploads, relative to the project |
| `dists` | What a build type leaves when it is not `dist`, by type: `{"next": "dist-next"}`. A type named nowhere here leaves `dist` |
| `env_var` | The variable the app reads its backend's address from. **Naming one is what gives the app a gateway port**; leave it out for an app that talks to its stand directly |
| `env_file` | The dotenv file the address is kept in (default `.env.development.local`); needs `env_var` |
| `dev_port` | The port the dev server is pinned to; leave it out and the first `turnout dev` assigns one |
| `stand.port` | The port the stand answers on, at its server's host. Every command turnout runs on the stand gets it as `STAND_PORT` |
| `stand.restart` | What puts an upload to work, run in the directory it landed in |
| `stand.before` | What copies the stand's data to `$TURNOUT_BACKUP` before a deploy writes, run in the deploy directory while the old build still runs - see [A stand's data](/turnout/concepts/stand-data/) |
| `stand.restore_data` | What puts such a copy back, run only when `--with-data` asks; needs `stand.before` |
| `stand.health` | The path under the stand's address that answers below 400 when it works, asked after every deploy |
| `stand.image` | What builds the stand's image without replacing what runs - read by [`lyrn stand image`](https://lyrn.lacodda.com/reference/stand/) |
| `stand.seed` | What fills the stand with made-up data for a demonstration - `lyrn stand seed` |
| `stand.secrets` | Files of the stand's own and the variables each holds, made on the stand and never uploaded - `lyrn stand up` |

`$schema` points an editor at [the schema](https://lacodda.github.io/turnout/turnout.schema.json), which completes the keys and marks a wrong one as you type; turnout reads past it. **A key turnout does not know is refused**, not ignored: a misspelt `helth` would be a stand nobody asks. So are a name that is not a name, a `dist` (or a `dists` entry) that leaves the project, an empty command and a health that is not a path - each with the key and the file named.

A frontend that reads its API's address from `VITE_API_URL`:

```json
{
  "name": "admin",
  "commands": { "dev": "vite --port {port}", "build": "vite build" },
  "dist": "dist",
  "env_var": "VITE_API_URL",
  "env_file": ".env.local"
}
```

gets a gateway port when it is added and `VITE_API_URL=http://localhost:PORT` written into `.env.local`, exactly as with [`--env-var`](/turnout/reference/app/#how-the-app-learns-the-gateway-address).

A project that builds in more than one way names each build as a command, and the directory of a type that does not leave `dist`:

```json
{
  "name": "admin",
  "commands": {
    "build": "vite build",
    "build-next": "vite build --mode next",
    "build-multi": "vite build --mode multi"
  },
  "dist": "dist",
  "dists": { "next": "dist-next" }
}
```

`turnout build --type next` runs the second, a [target](/turnout/reference/target/#build-type) with `--build-type next` ships what it leaves in `dist-next`, and `multi` leaves `dist` like the default build.

## The stand

A [target](/turnout/reference/target/) of an app whose file describes a stand takes from the file what the target and its path leave empty:

- **the restart** - a path with no restart of its own runs `stand.restart`;
- **the copy of its data** - a path with neither `--before` nor `--restore-data` of its own runs the file's two;
- **the address** - `http://HOST:PORT`, the host of the server's URL and the stand's port, for [`open`](/turnout/reference/open/) and the health check;
- **the health check** - `stand.health`, asked after every deploy; a deploy that fails it is rolled back.

So a stand needs nothing typed twice:

```bash
turnout path add demo-svc-stand --dir /srv/demo-svc
turnout target add demo-svc-home --app demo-svc --server home --path demo-svc-stand
turnout deploy demo-svc-home
```

None of it is copied into the target: change the port in the file and the next deploy restarts and asks the stand on the new one. A value set on the target or its path by hand - an address behind a proxy (`--url https://svc.example.com`), a health command, another path's own restart - is the catalog's and stays. `target show` says which values come from turnout.json.

Every command turnout runs on the stand for the app - the restart, a health command, [`exec`](/turnout/reference/exec/) on its target - gets `STAND_PORT` set to the stand's port, so a compose file can publish `${STAND_PORT:-8080}` and the number lives in turnout.json alone. On a Windows server the command writes it as its shell does: `%STAND_PORT%`, or `$env:STAND_PORT` where PowerShell answers.

## When the file does not read

A described app whose file is gone (a branch without it), is no longer JSON, has a key turnout does not know, or names another app keeps what the catalog holds, and every command that needs the file says why it cannot run - `dev`, `build`, `deploy` - instead of running something else. [`turnout doctor`](/turnout/reference/doctor/) reports it, and reports a file that names `env_var` for an app with no gateway port yet (after a `git pull`): `turnout app add` in the project gives it one.

## Adding it to an app you already have

`turnout app add` in the project of an app added by hand, once the file is there, puts the app under the file: what the file names replaces what the catalog held, and commands under names the file does not use stay. Run again at any time, `app add` says the app is already in the catalog as the file describes it.

The catalog file itself keeps only its part: an app it says is `described` has no commands the file names, no `dist` or `dists`, no variable. [Export](/turnout/reference/export/) carries the same - the file travels with the project, not with the settings.
