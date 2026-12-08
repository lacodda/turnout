# ADR 0044: A template is a starting point, written in turnout.json's words and copied once

- Status: accepted
- Date: 2026-12-08

## Context

`app add` already looked at a project: the package manager from the lock file, the roles from `package.json` scripts, a build directory that exists. What it could not see was the framework, and the framework decides most of what is left. Next.js hands the browser `NEXT_PUBLIC_*` variables, Vite `VITE_*`, Astro and SvelteKit `PUBLIC_*`; Vite and Angular take their port as `--port`, Create React App reads `PORT`; Nuxt reads `.env` and not `.env.development.local`. One framework, Vite, was special-cased in code (`uses_vite`, `with_vite_port`, `gateway_env`); every other one was typed by hand, and wrong until the first `dev` showed it. A team with its own stack had no way to say "our services look like this" once.

## Decision

**A template is a named set of the project's own facts**, written with the keys `turnout.json` uses for them - `commands`, `dist`, `dists`, `env_var`, `env_file` - plus three of its own: `description` (the line the picker shows), `detect` (package names in `package.json`, or files at the root, that mark a project as one of these) and `port_flag` (the flag the framework's dev server takes its port with). No `name` and no `stand`: the name is the app's, a stand is the machine's target. A key turnout does not know is refused, as in `turnout.json`, and a JSON Schema is published beside the docs with a test holding it to the parser's keys.

**The built-in templates are files in that format**, compiled in and parsed by the same parser as a user's - sveltekit, nuxt, next, astro, angular, react-scripts, vue-cli, vite, rust, go, django, dotnet. The Vite special case is gone into `vite.json`. A template a person writes lives in the data directory's `templates/NAME.json`, or anywhere, named by path; one with a built-in's name takes its place.

**A template is applied once and copied, unlike `turnout.json`.** ADR 0042 reads the project's file on every command because the file is the project's truth, versioned with it. A template is a starting point the user then edits; reading it again would overwrite those edits with whatever the template says next year. So `app add` and `app edit --template` write what it gives into the catalog, and the catalog does not remember which template it came from - that would be a second truth about commands the user has since changed.

**The project's own scripts come first.** A template does not replace `package.json`: the roles still come from its scripts with the manager's prefix, the template's `commands` win by name, and `port_flag` is appended to a dev command that came from the project (`--` in front for npm). A project with no scripts gets the manager's defaults as before.

**Detection picks a template; the user can say otherwise.** The first template whose `detect` matches - a user's before the built-ins, the built-ins most specific first (SvelteKit before Vite) - is applied by `app add` with flags and is the form's default; `--template NAME` chooses another, `--template none` none. A project that describes itself in `turnout.json` takes no template: the file is its truth.

## Consequences

- `turnout app add web --path .` in a Next.js project gives `--port {port}` on the dev command, `NEXT_PUBLIC_API_URL` and `out` without a flag; in a Cargo project the same commands it gave before, now from `rust.json`.
- `turnout app templates` lists what there is and which one the current directory matches; `turnout app templates NAME` prints one, the way to start a template of one's own.
- No catalog schema change and no export format change: templates are not stored, and a user's template files are theirs to keep, as `turnout.json` is.
- A template that is broken is refused naming its file, when templates are read; it does not turn into a template that silently gives nothing.
