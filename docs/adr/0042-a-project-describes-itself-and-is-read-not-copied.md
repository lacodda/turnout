# ADR 0042: A project describes itself in turnout.json, and the file is read, not copied

- Status: accepted
- Date: 2026-12-02

## Context

An app in the catalog mixes two kinds of facts. Some are the project's: its commands, what a build leaves, the variable it reads its backend's address from, the port its dev server is pinned to, how its stand is put to work and asked whether it works. They are the same for everyone who clones the repository. The rest are the machine's: where the clone is, which gateway port this machine handed out, which servers it may use, who logs in where. A colleague setting up the same project typed the first kind again, by flags or through the form, and drifted from it.

lyrn's service form already writes the project's part into a `turnout.json` and translated it into `app add`, `path add` and `target add` calls itself, keeping its own copy of what turnout reads (lyrn asked for this in 2.21).

## Decision

**A project describes itself in `turnout.json` at its root**, with keys named as `app show --json`, `path` and `target` name them: `name`, `commands`, `dist`, `env_var`, `env_file`, `dev_port`, `stand { port, restart, health, image, seed, secrets }`. A key turnout does not know is refused, not ignored. A JSON Schema is published beside the docs, and a test holds it to the keys the parser reads.

**The file is read every time the catalog is read**, not copied when the app is added. The catalog marks the app `described` and keeps only what the file cannot know - the path, the gateway port's number, the allowed servers, a dev port the file does not pin, and commands under names the file does not use. `store::load_apps` puts the file's part on each described app; `store::save_apps` takes it back out. A copy made at `app add` would be a second truth, stale after the first `git pull` that brings a colleague's change.

**Naming `env_var` is what gives a described app a gateway port.** A project that names no variable talks to its stand directly; a port would only write a dotenv file into a repository with no use for it. There is no separate switch, so "no gateway, but this variable" cannot be written.

**A flag is refused only when it says otherwise than the file**, and names the file as the place to change it. One that says the same passes: it is no second truth, and the scripts written before turnout read the file - lyrn's among them - keep working.

**A target of an app with a stand takes from the file what its entry leaves empty**: a path with no restart runs `stand.restart`; a target with no address answers at `http://HOST:PORT` (the host of the server's URL, the stand's port); a target with no check asks `stand.health`. Derived on every resolve, never written into the path or the target. A value set by hand - an address behind a proxy, a health command, another path's own restart - stays and wins. Every command turnout runs on the stand for the app gets `STAND_PORT`, exported in the server's shell.

**`stand.image`, `stand.seed` and `stand.secrets` are read and checked, and left to `lyrn stand`.** turnout runs none of them.

**The name is the file's.** A file renamed under a catalog entry reads as unreadable, with the way out; the catalog's name is the app's identity (targets, groups, bindings and variables name it) and is not renamed behind the user's back.

## Consequences

- `turnout app add` in a clone asks nothing; run again, it brings the entry in line with the file instead of refusing the name. An app added by hand is put under the file the same way.
- A file that does not read - gone on another branch, broken JSON, an unknown key - leaves the catalog's part as it is, and every command that needs the file says why it cannot run; `doctor` reports it.
- Schema 9 and export format 7: an older turnout refuses a catalog or an export with a described app rather than reading it as an app with no commands.
- lyrn can drop its translation: `app add` reads the file, and a path with a directory and a target with no address or check are enough for a stand.
- Export carries the catalog's part. The file travels with the project.
