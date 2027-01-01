# ADR 0051: A stand's data is copied before a deploy writes, and goes back only when asked

- Status: accepted
- Date: 2027-01-01

## Context

A rollback (ADR 0027) is about the build and leaves what the stand wrote for itself. That is right for uploads and wrong for a database the newer build has migrated: the older one does not start on it. A backup (ADR 0028) archives the deploy directory, and a database lives in a volume, in another directory, or in a file that cannot be copied while it is written to.

Projects that deploy themselves with turnout had each written the same script: dump the database, then deploy, and keep the two in step by hand.

## Decision

**A path names two commands**: `before`, which copies the data to `$TURNOUT_BACKUP`, and `restore_data`, which puts the copy back. They belong to the path, like the restart, and an app's `turnout.json` can name them under `stand`. turnout knows no database. The two are one pair: a path that names either takes neither from the file, since the one reads what the other wrote.

**The copy is the last thing before the first write**, after the archive of the files: what people write after it is in no copy. It runs detached, as the restart does (ADR 0017): a dump is the longest thing on the way.

**A copy that is owed and not there stops the deploy.** Owed is one the command names, or one somebody means to put back. Missing and empty count alike, since `dump > file` leaves an empty file when `dump` fails to start. Nothing has been written yet, so stopping costs nothing.

**The name is the archive's**, with `.data` for `.tar.gz`. Pairs are found by name, without an index that could disagree with the directory. An archive's name is never given out while a copy of data has its time. Pruning keeps the newest N archives with their data, and the newest N copies.

**The data goes back only when asked**, with `--with-data`. The time between the deploy and the rollback has visitors in it, and only a person knows whether they may be lost. Everything that takes files back without the data says where the copy is and which command puts it back.

**Putting data back copies what goes first**, by the same command, and a rollback with data whose check fails puts that copy back. The record (ADR 0046) names the copy taken and the copy put back, from the first write on.

## Consequences

- `rollback --with-data` takes the copy the next deploy after that build made: the data as the build left it. A deploy that was rolled back in between is passed over, since the stand went on with the older build.
- A rollback with the data of a group skips the stands that name no command and refuses when one that does has no copy.
- Catalog schema 11 and export format 9: an older turnout editing such a path would drop both commands, and the next deploy would migrate the database without a copy.
- `cmd.exe` expands a whole line before it runs any of it, so a variable set in front of a command is not there for the command's own `%NAME%`. turnout fills those in itself, for `STAND_PORT` as well.
- The copies are on the stand's disk. They are for going back after a deploy and no substitute for a backup elsewhere.
