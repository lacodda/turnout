---
title: "restart"
description: Run a stand's restart command again and check that the stand works, with nothing built and nothing sent.
sidebar:
  order: 9.25
---

```bash
turnout restart [TARGET] [-s SERVER] [-C CREDENTIAL] [-p PATH]
```

Runs the [path's](/turnout/reference/path/) post-write command in the deploy directory, then asks the stand whether it works when the target has a [health check](/turnout/reference/target/#health-check). Nothing is built, compared or uploaded.

| Flag | Short | Description |
| --- | --- | --- |
| `--server` | `-s` | Server to use instead of the target's |
| `--credential` | `-C` | Credential for this run only |
| `--path` | `-p` | Named path to restart in, instead of the target's |

`TARGET` is a target, or an app's name to use its target on the server it is bound to, as with [`deploy`](/turnout/reference/deploy/).

## Finishing a deploy

```
└ Deploy #14 of 'myapp' to 'prod' failed
...
The files are already in /var/www/myapp - only `docker compose up -d --build` did not finish, so the service is still running what it had.
`turnout restart myapp-prod` runs it again once the cause is fixed.
```

A deploy that stops after its upload leaves the new files and the old service: the disk was full, the server was [restarted in the middle of an image build](/turnout/reference/deploy/#a-restart-that-outlives-the-connection), the connection went for good, turnout was stopped. Once the cause is gone, a restart is all that is missing:

```bash
turnout restart myapp-prod
```

```
┌ Restarting myapp-prod: myapp → prod
◇ Connected to deploy@prod.example.com:22
◇ Restarted: docker compose up -d --build (1m 12s)
◇ Healthy: http://prod.example.com/health - 200 OK
● Deploy #14 is through: its files were all there, and the restart was what it lacked
└ myapp-prod is restarted
```

When the restart runs and the check passes, that deploy counts as `deployed` in the [history](/turnout/reference/history/), and a later [`rollback`](/turnout/reference/rollback/) can go back to it. A restart that fails changes nothing about the deploy, and nothing is rolled back: the files are the ones that were there.

A deploy that stopped **while** writing is another matter: the directory may hold part of its build. The restart runs, since you asked for it, but says so first and leaves the deploy as it is - `turnout deploy` or `turnout rollback` puts the files right.

## A restart that is still going

The command of a deploy [runs apart from the connection](/turnout/reference/deploy/#a-restart-that-outlives-the-connection), so it may outlive the turnout that started it. `turnout restart` looks for it first: when the last deploy to this stand left its restart running, it waits for that one and reads on, instead of starting another over it.

While another turnout on this machine is deploying to the same directory, `restart` refuses: that deploy restarts the stand itself.

## What is kept

Each restart is added to the record of the deploy the stand runs - when it was, whether the command ran, what it printed, what the check answered - and `turnout history --show 14` tells them after the deploy's own. The newest ten are kept. The [journal](/turnout/concepts/journal/) gets a line, `restart`.
