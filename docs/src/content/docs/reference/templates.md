---
title: "Templates"
description: What a framework wants of an app - its variable, its port flag, its build directory - chosen once at app add.
sidebar:
  order: 3.2
---

```bash
turnout app templates [NAME] [--json]
turnout app add NAME --path DIR [--template NAME|PATH|none]
turnout app edit NAME --template NAME|PATH
```

A project's own files say what it runs: its `package.json` scripts, the package manager its lock file names. Its **framework** decides the rest - which variable the browser code can read, how the dev server takes its port, where a build lands, which dotenv file is read in development. A **template** says that, once, when the app is added: `turnout app add` in a Next.js project gives the app `NEXT_PUBLIC_API_URL`, `--port {port}` on its dev command and `out` as its build directory, and none of it is typed.

A template is a starting point. The catalog keeps what it gave, not which template it was: edit the app from there with `app edit` or the form, and nothing is reapplied behind your back. A project that describes itself in a [`turnout.json`](/turnout/reference/turnout-json/) takes no template - the file is its truth.

## The built-in templates

| Template | Found by | Dev port | Variable | Build |
| --- | --- | --- | --- | --- |
| `sveltekit` | `@sveltejs/kit` | `--port` | `PUBLIC_API_URL` | `build` |
| `nuxt` | `nuxt` | reads `PORT` | `NUXT_PUBLIC_API_URL`, in `.env` | `.output` |
| `next` | `next` | `--port` | `NEXT_PUBLIC_API_URL` | `out` |
| `astro` | `astro` | `--port` | `PUBLIC_API_URL` | `dist` |
| `angular` | `@angular/core` | `--port` | - | `dist` |
| `react-scripts` | `react-scripts` | reads `PORT` | `REACT_APP_API_URL` | `build` |
| `vue-cli` | `@vue/cli-service` | `--port` | `VUE_APP_API_URL` | `dist` |
| `vite` | `vite` | `--port` | `VITE_API_URL` | `dist` |
| `rust` | `Cargo.toml` | - | - | - |
| `go` | `go.mod` | - | - | `bin` |
| `django` | `manage.py` | `runserver {port}` | - | - |
| `dotnet` | `*.csproj`, `*.fsproj` | `--urls` | - | `publish` |

The JavaScript ones are found by a package in `dependencies` or `devDependencies`, the others by a file at the project's root. The most specific comes first: a SvelteKit project depends on Vite too, and is SvelteKit. `rust`, `go`, `django` and `dotnet` bring commands of their own (`cargo run`, `go test ./...`, `python manage.py runserver {port}`, `dotnet watch run`); the JavaScript ones keep the project's scripts and add what the framework wants on top. A variable marked `-` stays turnout's default, `TURNOUT_GATEWAY_URL` - the framework hands nothing to browser code by a name of its own.

`turnout app templates` lists them, with a `*` on the one the current directory matches:

```text
  sveltekit      SvelteKit: Vite's dev server on --port, PUBLIC_ variables, the adapter's output in build
  nuxt           Nuxt: PORT from turnout, NUXT_PUBLIC_ runtime config read from .env, output in .output
* next           Next.js: next dev on --port, NEXT_PUBLIC_ variables, a static export in out
  ...

* this directory: `turnout app add` here starts from 'next'.
Your own go in ~/.local/share/lacodda/turnout/templates as NAME.json - `turnout app templates NAME` prints one to start from.
```

## What a template does to an app

- **Commands.** The project's scripts come first, with the manager's prefix, as [`app add`](/turnout/reference/app/#where-the-commands-come-from) reads them. The template's commands win by name; the scripts it does not name stay.
- **The dev port.** A template's `port_flag` goes onto a `dev` command that came from the project and does not say `{port}` already: `pnpm dev --port {port}`, or `npm run dev -- --port {port}` - npm keeps arguments after a script for itself unless `--` says otherwise. `turnout dev` fills `{port}` with the app's dev port, and sets `PORT` to it as well - which is all Nuxt and Create React App need.
- **The variable and the dotenv file** - only for an app with a gateway port: without one there is no address to carry.
- **The build directory**, the template's when it names one, else the first of `dist`, `build`, `out`, `public` that is there.

Every flag beside it still has the last word: `turnout app add web --path . --template vite --dist public` takes Vite's variable and port flag, and `public`.

Without `--template`, `app add` with flags takes the template the project matches and says which, and why:

```text
Template 'next': Next.js: next dev on --port, NEXT_PUBLIC_ variables, a static export in out (found by package.json: next; --template picks another).
```

The [form](/turnout/reference/app/#the-wizard) asks for the template after the project directory, with the project's match as the default and `none` last. `--template none` takes the project's scripts as they are and turnout's defaults for the rest - what `app add` did before templates.

<!-- historical versions -->
`turnout app edit NAME --template NAME` lays a template over an app that is already there - one added before v1.7.0, or one whose project moved to another framework. What the template names replaces what the app held; its other commands and settings stay; the dotenv file follows. With `--path`, the template reads the directory the app moves to.
<!-- /historical versions -->

## A template of your own

A template is a JSON file in the same words `turnout.json` uses, plus what marks a project as one of its kind:

```json
{
  "$schema": "https://lacodda.github.io/turnout/turnout-template.schema.json",
  "description": "Our Next.js services: the gateway in API_ORIGIN, the build in .next",
  "detect": { "dependencies": ["next"] },
  "commands": { "dev": "pnpm turbo dev --filter web -- --port {port}" },
  "env_var": "API_ORIGIN",
  "dist": ".next"
}
```

| Key | What it says |
| --- | --- |
| `description` | One line for the picker and `app templates`. Required |
| `detect.dependencies` | Packages in `package.json` that mark a project as one of these |
| `detect.files` | Files at the project's root; `*.csproj` is any file of that extension |
| `commands` | Command lines by name; `{port}` is the dev port, `{gateway}` the gateway's address |
| `port_flag` | The flag the dev server takes its port with, put onto the project's own `dev` script |
| `dist` | What a build leaves and a deploy uploads |
| `dists` | What a [build type](/turnout/reference/app/#build-types) leaves when it is not `dist`, by type |
| `env_var` | The variable the app's code reads its backend's address from |
| `env_file` | The dotenv file the framework reads in development |

A template with no `detect` is chosen only by name. Put it in the `templates` directory of the [data directory](/turnout/reference/setup/#data-directory) as `NAME.json`, and it is listed, offered and matched **before the built-in ones** - a template written for this machine's projects knows them best; one named like a built-in replaces it. Or keep it in a repository and name it by path: `--template ./tools/turnout-template.json`.

`turnout app templates vite` prints a built-in as its file would be, the way to start one's own:

```bash
turnout app templates vite > ~/.local/share/lacodda/turnout/templates/ourvite.json
```

The [schema](https://lacodda.github.io/turnout/turnout-template.schema.json) gives an editor the keys as you type. **A key turnout does not know is refused**, not ignored, and so is a value it cannot use - a variable that is not a name, a `dist` that leaves the project, a flag that does not start with `-` - each with the file named. A broken file in the templates directory stops `app add` rather than being skipped: a template that silently gave nothing would be worse than none.

`--json` on `app templates` prints every template with its `name`, `origin` (`built-in` or the file), `description`, `found_by` and the `template` itself, plus `here` - the one the current directory matches - and `dir`.
