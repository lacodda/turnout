---
title: Daily Development with a Vite App
description: Set up a Vue 3 + Vite project once, then switch between backend stands with one command.
sidebar:
  order: 1
---

This guide walks through the full path for a typical frontend setup: a Vue 3 + Vite app whose API lives on two stands - `https://api.example.com` and `https://api2.example.org`. The goal: switching stands becomes one command, and your project's env files never change again.

## One-time setup

### 1. Describe the stands

```bash
turnout server add main --url https://api.example.com --label "Main API"
turnout server add second --url https://api2.example.org
```

Add `--insecure` for a stand with a self-signed certificate.

### 2. Save access (optional)

```bash
turnout credential add main-login --user myname   # who logs in
turnout pass set main-login                       # hidden secret, into the OS keyring
```

Later `turnout pass copy main-login` puts the password on your clipboard whenever the stand asks for it.

### 3. Register the app

From the project directory:

```bash
cd ~/dev/myshop
turnout app add
```

The [wizard](/turnout/reference/app/#the-wizard) walks every field of the app. It offers the [`vite` template](/turnout/reference/templates/) - the project depends on Vite - and from it and the lock file proposes the commands (`pnpm dev --port {port}`, `pnpm build`, ... - the Vite dev server takes its port from turnout), which you can correct, rename or extend on the spot; then it asks which variable carries the gateway URL to the app (the template proposes `VITE_API_URL`), which dotenv file to keep in step, which dev server port to pin (empty lets the first `dev` assign one), which directory the build lands in, and which servers the app may use.

**You are not asked for a gateway port.** turnout takes the first free one from 7100 on - say **7100** - and writes it into the dotenv file on the spot. The same, scripted:

```bash
turnout app add myshop --path . --server main --server second
# Template 'vite': Vite: the dev server on --port, VITE_ variables, output in dist (found by package.json: vite; --template picks another).
# Wrote ./.env.development.local (VITE_API_URL=http://localhost:7100).
```

### 4. Point the app at the gateway - once and forever

This is the core idea: the project knows only its gateway port, never a stand address - and it does not even write the port down. The port is turnout's, assigned when the app was registered; the app is handed the address two ways: `turnout dev` puts `VITE_API_URL=http://localhost:7100` into the dev server's environment, and `.env.development.local` (written by turnout, ignored by git, read by Vite in development only) covers `pnpm dev` from an IDE. Pin another port with `turnout app edit myshop --port 7200` and both follow.

```ts
// src/api.ts
import axios from "axios";

export const api = axios.create({ baseURL: import.meta.env.VITE_API_URL });
```

If your stand is strict about CORS or the `Origin` header, proxy through Vite instead - requests become same-origin:

```ts
// vite.config.ts
export default defineConfig({
  server: {
    proxy: { "/api": "http://localhost:7100" },
  },
});
```

with `VITE_API_URL=/api`. Either way, only `localhost` appears in the project.

## Every day

```bash
turnout use myshop main     # which stand to work against
# 'myshop' now uses 'main'.
# Stand check: https://api.example.com responded with 200 OK.

turnout gateway start       # once per workday
#   myshop: http://localhost:7100
# Front door: http://localhost
#   myshop: http://myshop.localhost

turnout dev                 # from anywhere inside the project
# [myshop] pnpm dev --port 5100
# [myshop] http://myshop.localhost -> dev server port 5100
```

Open `myshop.localhost` (`turnout open myshop` does it): the UI is local, on the port turnout gave the dev server - the same one tomorrow - and every API call travels through `localhost:7100` to the stand. Log in to the stand - its session cookie never reaches your browser; it lands in the gateway's jar for the `myshop`+`main` pair.

### Switch stands

```bash
turnout use myshop second
```

That's it. No Vite restart, no env edits: the very next request goes to `api2.example.org`, because the gateway re-reads the binding on every request. Need the password for the other stand? `turnout pass copy second` - it is on the clipboard.

And when you come back with `turnout use myshop main`, you are **still logged in**: the `main` cookies were waiting in their own jar.

### See the whole picture

```text
$ turnout status
turnout 1.11.0  C:\Users\me\AppData\Local\lacodda\turnout

Apps
  myshop  -> second  http://myshop.localhost  spare :7100 (VITE_API_URL)

Gateway  running · pid 18324 · up 25m
  front door  http://localhost

Catalog
  servers      main, second
  credentials  main-login
  paths        none yet
  targets      none yet
```

The same in one line for your prompt - `second | gw ok` - is [`status --short`](/turnout/guides/prompt-line/); `turnout use -` takes `myshop` back to `main`.

## What the gateway handles for you

- Stand redirects (`Location: https://api.example.com/...`) come back rewritten to `http://localhost:7100/...` - the browser never escapes to the stand.
- WebSocket connections are proxied the same way (`wss` for https stands), with the same jar cookies.
- A stand that is down answers with a clear `502: stand 'main' is unreachable` instead of a cryptic proxy error - and the gateway [says so](/turnout/concepts/gateway/#when-a-stand-misbehaves) in `status` and on the desktop, as it does when the stand stops taking your session.
- If the gateway itself restarts, the only cost is logging in to the stand again - jars live in the process memory.

## When a second app appears

It gets its own port without being asked (7101, and so on); group the contour and switch everything at once:

```bash
turnout group add front --app myshop --app admin
turnout use front second
```
