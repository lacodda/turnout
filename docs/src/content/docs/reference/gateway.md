---
title: "gateway"
description: Run the local dev gateway that routes apps to their bound servers.
sidebar:
  order: 7
---

```bash
turnout gateway <start|run|stop>
turnout gateway requests [APP] [-f] [-n N] [--failed] [--json | --har FILE]
```

The gateway has two kinds of doors. Per app, it listens on `localhost` - one port per app, [assigned by turnout](/turnout/reference/app/#ports-turnout-hands-out) when the app is registered - and forwards every request to the server the app is currently [bound to](/turnout/reference/use/); how it treats cookies and redirects is described in [The Dev Gateway](/turnout/concepts/gateway/). On top of that, one [front door](#the-front-door) answers by name: `http://myapp.localhost` reaches the dev server turnout started for `myapp`.

The name is the address to use. The per-app port is the **spare**: the way in when the front door cannot open, and the URL the app's own variable carries.

## start / stop

```bash
turnout gateway start   # background process; ports and addresses are printed
turnout gateway stop    # stop it
```

```text
Gateway started (pid 24180).
  web: http://localhost:7100
  api: http://localhost:7101
Front door: http://localhost
  web: http://web.localhost
  api: http://api.localhost
```

`start` launches the gateway detached and returns once its first port answers. The gateway is the first [job](/turnout/concepts/background-jobs/): it records itself once its ports are bound - so `status` never reports a gateway that died on the way up - and shows in [`turnout ps`](/turnout/reference/ps/) like any other. Its output goes to a log, `turnout logs gateway`; when it cannot start, the end of that log is printed with the error. Two things are refused before anything is spawned, each naming the port and the app: a port already taken by another process, and a port two apps share (`app add` and `app edit` no longer let that happen, a hand-edited catalog still can). Bindings changed with `turnout use` are picked up automatically - the gateway re-reads them on every request.

`stop` ends the recorded process - the same as [`turnout stop gateway`](/turnout/reference/stop/). If that process is already gone - killed from outside, died on its own, or the machine rebooted - the stale record is cleared and the command succeeds; a pid the system has since given to another program is recognised as not the gateway and left alone.

## run

```bash
turnout gateway run     # foreground, Ctrl+C to stop
```

The same server in the foreground - handy for watching it work. `start` spawns exactly this. A foreground gateway is recorded too, so `dev`, `open` and `ps` know its door; its output stays in the terminal.

## requests

```bash
turnout gateway requests              # the latest 50, every app
turnout gateway requests web -f       # web's requests as they come, until Ctrl+C
turnout gateway requests --failed     # no answer, 400 and above, or an answer that broke off
turnout gateway requests web --failed --har bug.har
```

Every request the gateway carries to a stand leaves a line in its request log: when it came, the app and the stand it went to, the method and the path, what the stand answered - or why it did not - how long the answer took and how big it was. A WebSocket is one line, written when it closes, with what it carried each way.

```text
2026-11-28 (UTC-05:00)
  10:00:03  web -> staging  200  GET     /api/users?page=2  34 ms · 1.20 KiB
  10:00:04  web -> staging  500  POST    /api/orders  120 ms · 87 B
  10:00:09  web -> staging  101  WS      /ws/notifications  4m 12s · 18.04 KiB
  10:00:11  web -> gone     ---  GET     /api/profile  2 ms  stand 'gone' is unreachable: error sending request: client error (Connect): tcp connect error
```

The hours are the ones on this machine's clock, to be read beside the browser that made the requests; the line above them says the day and the offset. `--json`, the HAR and [`turnout report`](/turnout/reference/report/) keep to UTC, for whoever reads them elsewhere.

| Flag | Short | Description |
| --- | --- | --- |
| `APP` | | Only this app's requests; every app's when left out |
| `--follow` | `-f` | Print what is there, then every request as it comes, until Ctrl+C - a gateway restarted meanwhile goes on writing the same log |
| `--lines <N>` | `-n` | Only the latest `N` (50 when not given; with `--har`, every one the gateway holds) |
| `--failed` | | Only the ones that failed: no answer, a status of 400 or above, or an answer that broke off halfway |
| `--json` | | The requests as a JSON array - see [JSON output](/turnout/concepts/json-output/) |
| `--har <FILE>` | | Write them as a HAR file instead, with headers and bodies - `-` writes it to standard output |

**The log keeps no secret.** It is one JSON object per line in `gateway.requests.jsonl` beside the job logs, and it holds no header and no body; a query parameter named like a secret - `token`, `access_token`, `api_key`, `password`, `session` and the like - is written as `token=[redacted]`. The file is as safe to hand over as the [journal](/turnout/concepts/journal/), and it outlives the gateway: `requests`, [`turnout report`](/turnout/reference/report/) and the [MCP server](/turnout/reference/mcp/) read it with the gateway stopped. At 2 MiB it rotates to `gateway.requests.jsonl.1`, one generation kept - the last twenty thousand requests or so.

### A HAR for a bug report

`--har` writes what a backend developer opens in a browser's network panel: the request that failed, its headers and body, and what the stand said back - taken where the traffic really is, between the app and its stand, with the stand's own cookies on it. The running gateway keeps the latest 200 exchanges whole in its memory (bodies up to 1 MiB each, 16 MiB together) and nowhere else, so a HAR needs a running gateway and holds only what it carried since it started. The filters are the listing's: what you listed is what you export.

```bash
turnout gateway requests web --failed -n 1 --har order-500.har
```

The file is **sanitized** on its way out of the gateway, as Chrome sanitizes its own export and a step further:

- cookies keep their names and lose their values, in `Cookie` and in `Set-Cookie` (whose attributes stay);
- `Authorization`, and every header, query parameter and JSON or form field whose name has a secret word in it, keeps its name and gets `[redacted]` for a value;
- a value taken out once is taken out everywhere in the file - a stand that echoes its session cookie in a body, a token one answer hands out and the next request sends under another name;
- a multipart upload is shown part by part: each is checked by the name its form field has, and a binary file is written as its size;
- JSON cut off at the 1 MiB limit is shown as far as it goes, checked just the same;
- a body the rule cannot read through is left out, with a comment saying why: one compressed with something other than gzip, deflate, Brotli or Zstandard, or one that says it is JSON or a form and does not read as either.

Read the file before you send it all the same: a secret under an innocent name in a plain-text body is still a secret.

## The front door

Dev servers take their port in the order they start - Vite hands out 5173, then 5174 - so "which app is on which port" is a fresh question every morning. The front door answers it by name: the gateway listens on one well-known port and routes by host, `myapp.localhost` to the dev server turnout started for `myapp`. Every name under `.localhost` resolves to loopback (RFC 6761), so nothing is added to a hosts file.

- **Port.** 80 when the machine hands it out - Windows and macOS do; Linux asks for privileges - and 7000 otherwise, in which case addresses carry the port: `http://myapp.localhost:7000`. `TURNOUT_FRONT_PORT` pins the door to a port; `0` keeps it shut. A door that cannot open is a warning at start, not a failed gateway: the per-app stand proxies are the daily flow.
- **Where the dev server is.** The port behind a name is the app's dev port: searched from 5100 on at the first `turnout dev`, or pinned with `turnout app edit myapp --dev-port PORT`. `dev` hands it to the server as `PORT` and as `{port}` in the command line - see [`turnout dev`](/turnout/reference/run/).
- **Who is not running.** A name whose dev server is not answering gets a page saying so, with the command to run - not a reset connection. A name that is no app gets a 404 naming `turnout app list`.
- **Redirects and WebSocket.** A dev server redirecting to its own `localhost:PORT` is redirected back to the name; WebSocket upgrades (Vite's HMR) travel through the door too. No cookie jar on this door: the browser talks to the app by name and keeps the app's own cookies itself.
- **Browsers.** Chrome, Edge and Firefox resolve `*.localhost` themselves. Safari asks the system resolver, which on macOS does not - add `127.0.0.1 myapp.localhost` to `/etc/hosts` there.

`turnout open myapp` opens the address; `status`, `app list` and `app show` print it.

## Behavior notes

- **Cookie jar.** Stand cookies never reach the browser; they live in the gateway, in a separate jar per app+server pair. Switching stands swaps jars, so sessions survive switching. The jar is in-memory: restarting the gateway means logging in to the stand again.
- **Redirects.** Absolute `Location` headers pointing at the stand are rewritten to `localhost`, so the browser never escapes.
- **TLS.** Connections to the stand honor the server's TLS policy (`--insecure` accepts self-signed certificates). The gateway itself serves plain HTTP on localhost.
- **Proxies.** A stand elsewhere is reached through the proxy `HTTP_PROXY` or `HTTPS_PROXY` names, unless `NO_PROXY` exempts it. This machine is always dialled directly: a dev server, or a stand on `localhost`.
- **WebSocket.** Upgrade requests are proxied too: the gateway opens a matching connection to the stand (jar cookies attached, `wss` for https servers, TLS per policy) and pumps frames both ways.
- **Errors.** If the stand is down you get a plain-text `502` from the gateway saying which stand is unreachable - not a cryptic proxy failure. A stand that takes no connection within 10 seconds is unreachable; one that takes the request and does not begin to answer within 5 minutes gets a `504` (see [when a stand misbehaves](/turnout/concepts/gateway/#when-a-stand-misbehaves)).
