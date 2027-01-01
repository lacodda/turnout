---
title: "consist"
description: Deploy a whole group to a profile as one - every app of it, or none.
sidebar:
  order: 9.05
---

```bash
turnout consist GROUP@PROFILE [-n] [-b] [-c] [-A] [--diff [--json]] [-o] [-v | -d | --foreground]
turnout deploy --group GROUP@PROFILE [...]     # the same command
```

A front end and the API it was written against are one release in two parts. Deployed one after another, a failure in the second leaves the stand with a pair nobody tested together. `consist` - a railway's word for a set of coupled cars - deploys every app of a [group](/turnout/reference/group/) and treats the result as one: when any of them does not go through, the ones already out are taken back.

```bash
turnout group add front --app web --app api
turnout consist front@stage        # web-stage and api-stage, or neither
```

## Where it goes

`front@stage` sends every app of `front` to the [target](/turnout/reference/target/#profiles) named `APP-stage`: `web` to `web-stage`, `api` to `api-stage`, in the order the group has its apps. What each deploy does is the target's own - its server, login, path, build type and health check - so the parts of one group may live on different machines.

- **Every app needs its target.** When some are missing, all of them are named at once, with the command that adds each and the profiles the whole group could go to. Nothing is built.
- **The profile is required.** `consist front` is refused, with the profiles to choose from: the stand each app is [bound](/turnout/reference/use/) to is about development, and half a group may point elsewhere today.
- **Two targets in one directory** of one server are refused - neither could be taken back without the other.

## Options

| Flag | Meaning |
| --- | --- |
| `-n, --no-build` | Skip the builds and upload what is already built |
| `-b, --backup` | Archive each remote directory before touching it, and keep the archives |
| `-c, --clear` | Leave each directory holding its build and nothing else |
| `-A, --no-archive` | Upload file by file instead of one archive per app |
| `--no-before` | Do not run the paths' `--before` commands this time: no stand's [data is copied](/turnout/concepts/stand-data/) |
| `--diff` | Show what each deploy would change, and write nothing |
| `--json` | With `--diff`: print the comparisons as JSON, one object per target |
| `-o, --open` | Open every stand in the browser - once the whole group is through |
| `-v, --verbose` | Stream the builds' output in full |
| `-d, --detach` | Deploy in the background and give the terminal back at once |
| `--foreground` | Stay in this terminal even when `TURNOUT_DETACH` covers `deploy` |

They mean what they mean on [`deploy`](/turnout/reference/deploy/#options). `--server`, `--credential`, `--path` and `--build-type` change one route, so `deploy --group` refuses them.

## What happens

1. **Build.** Every app is built, and every stand's [variables](/turnout/reference/deploy/#the-apps-variables) are read, before any server is touched.
2. **Look.** Every stand is asked whether it answers, and what it would go back to - see [below](#what-a-stand-goes-back-to). If one is not ready, the group stops here, and nothing was sent to any of them.
3. **Deploy.** The targets go out one after another, each the way [`deploy`](/turnout/reference/deploy/#what-happens) does it: upload, restart, health check.
4. **Take back**, if one fails: the one that failed, then the ones before it, newest first. One stand that cannot be taken back does not keep the others from it.

```
┌ Looking at the stands of front@stage
◇ web-stage runs the build of #21, and goes back to it if the group fails
◇ api-stage runs the build of #22, and goes back to it if the group fails
└ Every stand of front@stage answers
...
└ Deploy #24 of 'api' to 'staging' failed
...
front@stage:
  web-stage  back on the build of #21
  api-stage  failed, and was rolled back by its own check
error: front@stage is not deployed: api-stage failed, and what had gone out was taken back: the health check failed: ...
```

The last lines say how every stand ended up, whatever happened. The command exits with an error unless the whole group went through.

A group is only as sure as its targets: a target with no [health check](/turnout/reference/target/#health-check) counts as through when its upload and its restart are.

## What a stand goes back to

Decided before anything is written, per stand:

| The stand | Goes back to |
| --- | --- |
| Runs exactly the build the [history](/turnout/reference/history/) says it runs, compared file by file | That build, sent again as a [rollback](/turnout/reference/rollback/) does - files no deploy sent, uploads and data, stay as they are |
| Runs something else: a colleague deployed since, a file was edited by hand, the build is no longer kept, or the server cannot hash its files | A backup of the whole directory, taken for the group before the first deploy |
| Would lose files no build has - to `--clear`, or to a file of the new build by the same name | The same backup |
| Has no directory yet | Nothing: a first deploy leaves its files, and the output says so |

The history alone is not trusted, because it knows only this machine's deploys: going by it, a colleague's newer build would be "rolled back" to one older than it.

The backup puts back everything the directory held, so what the app wrote between the backup and the failure - an upload that arrived in those minutes - goes with it. Once the group is through the backups are removed, unless `--backup` asked to keep them; a backup a stand went back to stays.

## In the history

Each target is a deploy of its own, recorded under its own number with the group it went out with. [`turnout history front@stage`](/turnout/reference/history/) lists them:

```
#   WHEN    TARGET     VERSION  COMMIT   FILES  SIZE      TOOK    RESULT
23  2m ago  web-stage  1.5.0    5c6d7e8  214    6.10 MiB  8.4s    deployed
24  2m ago  api-stage  1.5.0    9f8e7d6  38     2.20 MiB  1m 04s  check failed, rolled back
25  1m ago  web-stage  1.4.0    1a2b3c4  214    6.08 MiB  7.9s    deployed (rollback to #21)
```

A group that went through and turned out wrong goes back the way it went, as one: [`turnout rollback --group front@stage`](/turnout/reference/rollback/#a-whole-group).

A stand taken back from a backup has no rollback of its own in the list; its deploy reads `rolled back with #24` - the deploy that failed.

## In the background

`--detach` runs the whole group as one [background job](/turnout/concepts/background-jobs/), under the group's name:

```bash
turnout consist front@stage --detach
turnout logs front deploy -f
turnout ps
```

:::caution[Stopping half-way]
Ctrl+C, or `turnout stop front deploy`, ends the run where it stands: nothing is taken back, and the stands before that point keep the new builds. `turnout history front@stage` says which went out and where it was stopped, and [`turnout rollback --group front@stage`](/turnout/reference/rollback/#a-whole-group) takes them back.
:::
