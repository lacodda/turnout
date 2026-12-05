# ADR 0043: A build type is a `build-TYPE` command, and a target ships one

- Status: accepted
- Date: 2026-12-04

## Context

Some projects build in more than one way: `build` for the release, `build-next` for the version a stand tries out, `build-multi` for a variant. Before this, turnout knew one build per app: `turnout build` ran the `build` command, a deploy ran it and uploaded `dist`. The other builds could be run as plain commands - `turnout run build-next` - and a plain command is a server-like one: it got the gateway's address and the stand's variables in its environment, a bundle baked them in, and no deploy could ship it.

The deploy history already records the version and the commit of every build (v0.25), and the owner decided on 11.09 that the history is where a build's version lives - no registry of builds beside it.

## Decision

**A build type is a command named `build-TYPE`.** `build` is the default build; `build-next` is the build of type `next`. No separate map of builds: one place for every command, `turnout.json`'s `commands` (lyrn's format) already carries such keys, and `turnout run build-next` keeps working.

**Every build runs as a build**, whatever its type: no gateway address, none of the variables `turnout env` holds, a loader until it ends. `turnout build --type next` and `turnout run build-next` are the same run. A command already named `build-*` (`build-storybook`) is now a build too - which is what it is. What `--with` brings is the run's own and still reaches it.

**Each type leaves a directory: its own when it names one, the app's otherwise.** `dists` in the catalog and in `turnout.json` (`{"next": "dist-next"}`), `--dist TYPE=DIR` on `app add` and `app edit`. Without it a deploy of `next` would upload whatever the default build left in `dist`, without a word. A type is known by its command or by its directory - a type built elsewhere, by CI, is still deployed from here.

**A target ships one type** (`build_type`, `target add/edit --build-type`); `None` is the default build. `deploy --build-type` and `watch --build-type` change it for one run. That is not a change of route: the run lands where the target does, is checked as it is, and is recorded under the target's name.

**One run builds each app once per type.** Two types of one app that leave the same directory cannot go in one run and are refused before anything is built: the archive is packed from the directory when it is sent, after every build has run, so the second build would go out to both stands. A build takes the variables of the stand it goes to, per type.

**The history records the type** beside the version and the commit. `turnout history` shows a BUILD column when a deploy in view shipped a type; a rollback records the type of the build it sends again.

## Consequences

- Catalog schema 10 and export format 8: an older turnout refuses rather than deploy the default build to a target meant for another.
- `TURNOUT_DETACH=build` covers every build type.
- `turnout app add` turns a `build:next` script in `package.json` into the `build-next` command.
- `doctor` reports a target whose type its app no longer knows - a `turnout.json` that dropped it after a `git pull`.
