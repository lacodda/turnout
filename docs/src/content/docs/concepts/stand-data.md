---
title: A stand's data
description: Copying a stand's database before a deploy writes anything, and putting the copy back with an earlier build - when you ask for it.
sidebar:
  order: 3.5
---

What a deploy sends can be sent again: turnout keeps the last builds and [`rollback`](/turnout/reference/rollback/) puts any of them back. What people have put into the stand since is another matter. A build that migrates the database on its way up leaves the build before it with a schema it does not know, and a rollback of the files alone does not help.

So a [path](/turnout/reference/path/) can name two commands:

```bash
turnout path edit api-root \
  --before 'sqlite3 data/app.db ".backup $TURNOUT_BACKUP"' \
  --restore-data 'systemctl stop api && cp "$TURNOUT_BACKUP" data/app.db'
```

- **`--before`** runs on the server, in the deploy directory, **before a deploy writes anything**, while the old build still runs. It copies the data to the place named in `$TURNOUT_BACKUP`.
- **`--restore-data`** puts such a copy back from the same variable. It never runs by itself: only `--with-data` asks for it.

A project that describes itself in [`turnout.json`](/turnout/reference/turnout-json/) names them there, as `stand.before` and `stand.restore_data`, and every clone has them. A path that names either of its own uses its own two and not the file's: the one reads what the other wrote.

turnout does not know what the data is. It hands out the name, runs the command, looks whether anything is there, and removes the old copies.

## What a deploy does

```bash
turnout deploy api-prod
```

```
◇ Connected to deploy@prod.example.com:22
◇ Backup 20270101-101500.tar.gz kept for a rollback until the check passes
◇ Copied the data to 20270101-101500.data (18.4 MiB) in /srv/api.backups
◇ Uploaded 6.10 MiB in 3.1s · 1.97 MiB/s
◇ Unpacked 214 files into /srv/api
◇ Restarted: systemctl restart api
◇ Healthy: GET https://prod.example.com/health - 200 in 38 ms
```

The copy is taken as late as it can be, right before the first write. It lies beside the [archives](/turnout/reference/backup/) of the files, in `{dir}.backups/`, under the same time: `20270101-101500.tar.gz` and `20270101-101500.data` are one moment. It is whatever the command made there, a file or a directory. On a Linux or macOS server turnout takes every other account's rights to it away.

**When the command fails, the deploy does not begin.** The same when it ends well and leaves nothing, or an empty file, which is what a dump that failed behind a `>` looks like. What it left half-made is removed, nothing is written to the stand, and the error quotes the command:

```
error: the command before the deploy did not go through, and nothing was written to /srv/api - `--no-before` deploys without it: ...
```

A command that does not mention `TURNOUT_BACKUP` and has no `--restore-data` beside it is there for something else - a maintenance page, a drained queue - and owes no copy. It still has to succeed. `turnout deploy --no-before` leaves the command out once. A first deploy, whose directory is not there yet, has nothing to run it in.

It runs the way the restart does: [apart from the connection](/turnout/reference/deploy/#a-restart-that-outlives-the-connection), with nothing on its standard input, and with `STAND_PORT` when the app's file names a port. What it printed is in the deploy's [record](/turnout/reference/history/#one-deploy), and so is the copy's name.

## Going back

**The data never goes back by itself.** After a rollback the newer build's visitors are in it: an order placed in the ten minutes the new version was up is lost with the copy put back, and no program can say whether that is worth it. So a [failed check](/turnout/reference/deploy/#health-check-and-rollback), a rollback and a restore take back the files, and say where the copy is:

```
error: the health check failed: ... - rolled back to 20270101-101500.tar.gz: the stand works again (200 in 41 ms)
the data stays as the newer build left it; the copy from before that is 20270101-101500.data - `turnout restore api-prod --from 20270101-101500.data --with-data` puts it back
```

When the old build cannot live with that data, say so:

```bash
turnout rollback api-prod --with-data                                  # the build before, and the data as it left it
turnout rollback --group front@prod --with-data                        # every stand of the group that keeps data
turnout restore api-prod --from 20270101-101500.tar.gz --with-data     # a backup's files and its data
turnout restore api-prod --from 20270101-101500.data --with-data       # the data alone
```

The order is files, [variables](/turnout/reference/env/), data, restart, check. `--restore-data` therefore finds the older build's scripts and compose file in place, and **the service of the newer build still running**: a store that must not be written under a running service has to be stopped by the command itself, and the restart after it starts the service again.

**What goes is copied too.** Before the data is put back, `--before` runs once more, so a rollback with the data can be taken back the same way. If its own health check fails, turnout does that itself: the files and the data are what they were. `--no-before` leaves this copy out - when the newer build's data is broken so badly that it cannot be dumped.

## How many are kept

As many as of the archives: the target's [`--keep-backups`](/turnout/reference/target/#backups), 5 when it says nothing. An archive that stays keeps its data, however old; copies without an archive - the usual case, since a deploy that passed its check removes the archive - are counted among themselves, newest first. [`turnout backup`](/turnout/reference/backup/) makes a pair of both, `restore --list` shows which moments have data, and `backup prune` removes them by the same rule.

A copy on the same disk is for going back after a deploy, not for the day the disk dies.

## Recipes

**SQLite.** `.backup` copies a database that is being written to; `cp` does not. Coming back, the write-ahead files of the newer database must not stay beside the older one.

```bash
--before 'sqlite3 data/app.db ".backup $TURNOUT_BACKUP"'
--restore-data 'systemctl stop api && rm -f data/app.db-wal data/app.db-shm && cp "$TURNOUT_BACKUP" data/app.db'
```

**PostgreSQL in a compose file.** `-T` because there is no terminal. In the custom format a dump cut short does not restore silently as half a database.

```bash
--before 'docker compose exec -T db pg_dump -U app -Fc app > "$TURNOUT_BACKUP"'
--restore-data 'docker compose stop api && docker compose exec -T db pg_restore -U app -d app --clean --if-exists --exit-on-error < "$TURNOUT_BACKUP"'
```

**A directory of files.**

```bash
--before 'cp -a uploads "$TURNOUT_BACKUP"'
--restore-data 'rm -rf uploads && cp -a "$TURNOUT_BACKUP" uploads'
```

**A Windows server** whose sshd answers with `cmd.exe` reads `%TURNOUT_BACKUP%`, one that answers with PowerShell `$env:TURNOUT_BACKUP`:

```bash
--before 'copy /y data\app.mdb "%TURNOUT_BACKUP%"'
--before 'Copy-Item data/app.mdb $env:TURNOUT_BACKUP'
```

Anything longer belongs in a script of the project's that travels with the build - `--before 'sh deploy/copy-data.sh'`. Remember which build's script runs: before a deploy it is the one of the build that is there, so the first deploy that brings the script cannot use it yet.

[`turnout doctor --server`](/turnout/reference/doctor/#--server) checks that both commands find their programs on the server.
