---
title: Settings migrations
description: How turnout upgrades its own data directory when the format changes - and what it refuses to do.
---

turnout stores its catalogs as JSON in the [data directory](/turnout/getting-started/), and `meta.json` records which shape they are in:

```json
{ "schema_version": 2 }
```

When a release changes that shape, the first command you run afterwards upgrades the directory in place and says so:

```text
Migrating settings from schema 2 to 3.
  A copy of the old files is in ~/.local/share/lacodda/turnout/settings-backup-v2
  <what the step changed>
```

Then the command you actually typed carries on. There is no separate migrate command to remember: a tool that refuses to start until you type a magic word is just a worse error message.

## Schema 11: a stand's data, and values that stay in sefy

**v1.11.0** lets a [path](/turnout/reference/path/) name the command that copies its stand's data before a deploy, and the one that puts the copy back - see [A stand's data](/turnout/concepts/stand-data/). Both are optional and nothing is rewritten.

A turnout older than v1.11 editing such a path would drop both, and the next deploy would migrate the stand's database with no copy of it. After the bump it refuses the directory instead.

The same release lets a [variable](/turnout/reference/env/#a-value-that-stays-in-sefy) be a place in sefy instead of a value in the keyring: `env.json` has the place under `from`. An older turnout would look for the value in the keyring.

## Schema 10: a target ships a build type

**v1.6.0** lets an app be built in more than one way and a [target](/turnout/reference/target/#build-type) say which build it ships. Nothing is rewritten. An older turnout would deploy the default build to a target meant for another, so it refuses the directory.

## Schema 9: an app described by its project

**v1.5.0** reads what a project says of itself from its [`turnout.json`](/turnout/reference/turnout-json/), and the catalog keeps only what that file cannot know. Nothing is rewritten: an app moves under its file when you run `turnout app add` in the project. An older turnout would read such an app as one with no commands, so it refuses the directory.

## Schema 8: variables, and the file a deploy writes them into

**v1.2.0** lets an app have variables on a stand ([`turnout env`](/turnout/reference/env/)) and a [target](/turnout/reference/target/#env-file) name the file a deploy writes them into. The names of the variables are a new file, `env.json`; their values are in the OS keyring. Nothing that was there is rewritten and no copy is set aside.

What changes is who may read the directory. A turnout older than v1.2 editing a target would drop the file's name, and the next deploy would leave the stand without the variables it starts with. After the bump it refuses the directory instead.

## Schema 7: targets keep a number of backups

**v0.25.0** lets a [target](/turnout/reference/target/#backups) say how many backups its stand keeps, and every backup turnout leaves prunes the older ones down to that number. The field is optional, so nothing is rewritten.

What changes, again, is who may read the directory: a turnout older than v0.25 editing such a target would drop the number, and the next prune would cut the stand back to the default of 5 against your word. After the bump it refuses the directory instead.

The same release starts `deploys/` in the data directory - one record per deploy and the builds a [rollback](/turnout/reference/rollback/) sends again. It is new rather than changed, so it needs no step of its own.

## Schema 6: targets can be checked

**v0.24.0** lets a [target](/turnout/reference/target/) carry a health check and an address of its own. Both are optional, so nothing in the directory is rewritten and no copy is set aside - the step says what changed and moves the version on.

What changes is who may read the directory. A turnout older than v0.24 would read a target with a health check, drop the check without a word, and deploy unchecked - no check, no rollback. After the bump it refuses the directory instead, the way it refuses anything a newer turnout wrote.

## Schema 5: the gateway is a job

**v0.20.0** gave every job turnout runs a record in the [job registry](/turnout/concepts/background-jobs/#the-registry), and the gateway became the first of them. Its record moves out of `state.json` into `jobs/gateway.json`.

A gateway that is running through the upgrade keeps running and is known by the new version - but only if it still is one: its process alive **and** its first port answering. A record left behind by a gateway that died long ago may name a pid the system has handed to another program since, and carrying that over would hand the program to the next `gateway stop`. Such a record is dropped with a note, and the next `gateway start` begins clean.

## Schema 4: every app has a gateway port

**v0.18.0** made the gateway port turnout's to hand out rather than yours to type, so an app without one is no longer a state you can reach by pressing enter. Migrating to schema 4 gives every app that has none a free port from 7100 on.

**An app that already has a port keeps exactly that number**, including one from outside the range. It is already written into the app's dotenv file, and probably into a copy someone made from it; renumbering would break a working setup while claiming to upgrade it. The migration only fills the gaps, and names the apps it filled.

## Schema 3: targets

**v0.11.0** pulled the app-to-path map out of the server and into its own entity, the [target](/turnout/reference/target/). A schema-2 directory has that map spread across every server as `server.deploy[app] = path`; migrating to schema 3 walks each one and creates a target named `{app}-{server}` for every entry, carrying over the server's own credential.

A `deploy` entry on a server that has no credential set converts to nothing - there is no login to give the target - and the migration says so by name, so the route can be re-created once a credential exists.

Unlike schema 1 to 2, this step runs automatically rather than refusing: schema 1 to 2 needed a `user@host` split into pieces you would have to name yourself, and turnout has no way to guess names you will recognize. A target's name, by contrast, is joined entirely from names you already chose - the app's and the server's - so `{app}-{server}` is a name you would likely have picked anyway, not an invention.

[`turnout export`](/turnout/reference/export/) and [`turnout import`](/turnout/reference/import/) moved to format 3 alongside it. Importing a format-2 file converts its routes into targets the same way, at import time.

## When a change cannot be migrated

Sometimes the new shape needs information the old one does not contain, and inventing it would be worse than stopping. That is what happened in **v0.9.0**: a server used to carry one `user@host` and an inline directory per app, and those became [credentials](/turnout/reference/credential/) and [paths](/turnout/reference/path/) - named entities. turnout has no way to pick names you will still recognize six months from now.

So a schema-1 directory is refused rather than converted. The refusal names what changed, sets a readable copy of the old catalogs aside in `settings-backup-v1`, and lists the commands to re-enter them with. Your original files are untouched, so installing v0.8 again puts you exactly back. The walkthrough is in [Upgrading](/turnout/guides/upgrading/#from-08-or-older).

## Your old files are kept

Before anything is rewritten, every JSON file turnout owns is copied to `settings-backup-v<N>` inside the data directory - next to the data, not in a temp folder, so it is where you would look for it. Journals, caches and the secrets of the file keyring are left alone; they are not what a migration touches, and a copy of the secrets would be every password in plain text a second time.

Nothing deletes that folder. If a migration ever gets something wrong, copying the files back and installing the previous release puts you exactly where you were. A second migration of the same directory writes `settings-backup-v1-2` rather than overwriting the first safety net.

A migration that **fails** part-way - a catalog edited by hand into something it cannot read - leaves the schema marker where it was, so the next command tries again. It does not make another copy each time: the folder the first attempt made holds the files from before anything was touched, and every retry starts from that one. The error names it:

```text
error: migration 3 -> 4 failed - the files as they were before are in ~/.local/share/lacodda/turnout/settings-backup-v2, and the next command tries again from them
```

Until the migration finishes, the folder carries a `MIGRATION-UNFINISHED.txt` that says so; once the new schema is recorded the note goes, and a later migration gets a folder of its own.

## Data from a newer turnout is refused

If the directory was written by a **newer** release than the one you are running, turnout stops:

```text
error: this data directory was written by a newer turnout (schema 3, this build reads 2).
Update turnout with `turnout self-update`, or point TURNOUT_DATA_DIR at a different directory.
```

This is the case worth being strict about. The files would very likely still parse - and mean something different. Reading half of a shape you do not understand is how settings get silently corrupted, so an old binary refuses rather than guesses. It happens naturally when two machines share a synced folder, or after rolling a release back.

Nothing is rewritten on the way out, including the version marker: the directory is exactly as it was when the newer turnout last touched it.

## Version by version

Migrations are single-version hops applied in order, so a directory several releases behind is upgraded one step at a time and each step only has to know the shape immediately before it. A version with no path to the present is an error rather than a silent no-op, with the honest way out - back up the directory and run [`turnout setup`](/turnout/reference/setup/) fresh.

Moving settings deliberately between machines is a different job, and [`turnout export`](/turnout/reference/export/) does it.
