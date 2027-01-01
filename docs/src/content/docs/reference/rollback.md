---
title: "rollback"
description: Put a stand back on the build of an earlier deploy - the one before what it runs, or any one you name - or a whole group of them as one.
sidebar:
  order: 9.3
---

```bash
turnout rollback [TARGET]
turnout rollback [TARGET] --to DEPLOY
turnout rollback --group GROUP@PROFILE
turnout rollback ... --with-data [--no-before]
```

Sends the build an earlier deploy sent - the very archive, kept on this machine - to the same stand again, through the same checklist a deploy runs: a backup when the target has a [health check](/turnout/reference/target/#health-check), the upload, the restart, the check, and a rollback of the rollback if that fails.

| Flag | Description |
| --- | --- |
| `--to DEPLOY` | The deploy whose build to send, as [`turnout history`](/turnout/reference/history/) numbers it (`12` or `#12`) |
| `--group GROUP@PROFILE` | Take a [group](#a-whole-group) back as one |
| `--with-data` | Put the stand's data back too - see [With the data](#with-the-data) |
| `--no-before` | Do not run the path's `--before` command: the data as it is now is not copied |

## Back one step

```bash
turnout rollback myapp-prod
```

```
Sending the build of #12 · 1.4.0 · 1a2b3c4 · deployed 3d 04h ago again
┌ Rolling back myapp-prod to #12: myapp → prod
◇ Connected to deploy@prod.example.com:22
◇ Backup 20261016-141000.tar.gz kept for a rollback until the check passes
◇ Packed 214 files → 6.10 MiB
◇ Uploaded 6.10 MiB in 3.1s · 1.97 MiB/s
◇ Unpacked 214 files into /var/www/myapp
◇ Removed 2 files the newer builds added
◇ Restarted: docker compose up -d
◇ Healthy: GET https://prod.example.com/health - 200 in 38 ms
└ Deploy #15 of 'myapp' to 'prod' finished
```

`TARGET` resolves like [`deploy`](/turnout/reference/deploy/)'s: a target, `APP@PROFILE`, an app on its bound server, or the app of the current directory. turnout goes to the deploy **before the one the stand runs now**:

- The stand runs the newest deploy there that left files - a `deployed` one, or an `uploaded, restart failed`, `uploaded, then stopped` or `stopped part-way` one, whose files are what is on the server. Deploys that failed or were rolled back changed nothing and are passed over.
- A rollback stands for the deploy it sent again, so `rollback` twice goes two steps back, not back and forth.
- A rollback earlier in the stand's history is a build the stand ran like any other: after `#1`, `#2`, `#3` (a rollback to `#1`) and `#4`, `rollback` sends `#1`'s build again, through `#3` - not `#2`'s, which the stand had already been taken off.

## To a deploy you name

```bash
turnout rollback --to 12
```

The record says where #12 went, so no target is needed; name one and turnout checks it is the same stand. Only a deploy that went through can be sent again.

## What it puts back, and what it leaves

A rollback is about the **build**: it sends #12's files and removes the files that **later deploys to this stand** added and #12's build does not have - a chunk a newer version introduced, say. Files no deploy sent - uploads, a `.env` written on the server, a database's files - are left exactly as they are.

That is the difference from [`turnout restore`](/turnout/reference/backup/#restore), which puts the whole directory back as a backup caught it - data included - and works only where a backup was taken. A rollback needs no backup on the server at all: the build comes from this machine.

- **Builds are kept for the last 10 deploys to each stand.** Older ones say `no longer kept` in [`history --show`](/turnout/reference/history/#one-deploy), and a rollback to them is refused. A build sent to two stands is kept once.
- **When a later deploy's build is gone**, the files only it added cannot be known; the rollback says which deploys those are, and leaves their files.
- **The route is the catalog's today.** If the path now points at another directory, the rollback is refused rather than sending the build somewhere it never ran.
- **The history is this machine's**, so the build of a deploy made elsewhere is not here to send.

Every rollback is a deploy of its own: it is recorded with its number, shows as `deployed (rollback to #12)` in the history, and fails - and is rolled back - the same way any deploy does.

## With the data

```bash
turnout rollback myapp-prod --with-data
```

On a stand whose path says [how its data is copied](/turnout/concepts/stand-data/), every deploy leaves a copy of the data as the build before it left it. Without the flag a rollback leaves the data alone and names that copy; with it, the copy goes back after the files and before the restart. The copy is the one the **next deploy after that build** took, so the build finds the data it last worked with, and what came after is lost to it - which is why it has to be asked for.

Everything that can say no is asked before the first write: whether the path says how to put a copy back, whether the next deploy took one, whether it is still on the server. The data as it is now is copied first, and put back again if the check fails after all.

With `--group`, every stand of the group that copies its data goes back with it; the others go back as ever.

## A whole group

```bash
turnout rollback --group front@stage
```

A [group](/turnout/reference/consist/) that fails takes itself back. This is for the other two cases: one that went through and turned out wrong, and one that was stopped half-way - Ctrl+C, `turnout stop`, a laptop that went to sleep for good.

```
┌ Looking at the stands of front@stage
◇ api-stage goes from #24 to the build of #22 · 1.4.0 · 9f8e7d6 · deployed 2d 03h ago
◇ web-stage goes from #23 to the build of #21 · 1.4.0 · 1a2b3c4 · deployed 2d 03h ago
└ Every stand of front@stage answers
...
front@stage:
  api-stage  back on the build of #22
  web-stage  back on the build of #21
Rolled back front@stage.
```

Every stand goes back to what it ran **before the group's last run** - the last one out first. What went to one of them on its own since then, a hotfix to the front end, goes back with it, and the output names it.

- **Everything is asked first.** The builds, the variables, and whether every stand answers. If anything is missing, nothing is changed on any of them.
- **A group stopped half-way** goes back as far as it got: the stands it had finished, and the one it was writing to. A stand whose state [no history here knows](/turnout/reference/consist/#what-a-stand-goes-back-to) goes back to the backup the group had taken for it. Stands it never reached are left alone.
- **A stand that cannot go back** does not keep the others from it. The command says which one it was and exits with an error; once the cause is fixed, run it again - it finishes what is left, and leaves the ones that are back as they are.
- **Again goes further back**: after a rollback that got through, the next one takes back the run before.
- **An app's first deploy** has nothing before it, so a run that was one is refused as a whole. Take back the others by name, or deploy the group again.
- **While the group is still being deployed** the rollback is refused: wait for it, or stop it.

A group deployed by a turnout older than 1.9 cannot be taken back this way - what went out together was not recorded. `turnout rollback web@stage` takes its targets back one by one.
