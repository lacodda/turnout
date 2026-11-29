# ADR 0040: The gateway logs a line per request, and holds the rest in memory

- Status: accepted
- Date: 2026-11-28

## Context

The gateway sees every request an app makes of its stand, and until now kept none of it: a signal when a stand went down or a session lapsed (ADR 0021), and nothing about the request that found out. "Which call failed, with what, and what did the stand say" was a question for the browser's network panel - which shows the request to `localhost`, without the stand's cookies the gateway adds, and is gone with the tab.

Two needs pull in different directions. A record of what happened has to outlive the gateway and be safe to hand over - to `status`-like readers, to `report`, to an assistant. A bug report to a backend team wants the opposite: the whole exchange, headers and bodies, which carry sessions, tokens and passwords - the secrets the jar keeps off the disk on purpose (ADR 0002).

## Decision

**Two layers, each kept where its kind of fact belongs.**

- **A line per exchange, on disk.** When the request arrived, the app, the stand, the method and the path, the stand's status or why it did not answer, the time to the answer and to its last byte, the body bytes each way, whether it was a WebSocket and whether the browser went away. One JSON object per line in `gateway.requests.jsonl` beside the job logs, appended by one writer thread so a request never waits on the disk, rotated at 2 MiB with one generation kept. It never holds a header or a body, and the value of a query parameter named like a secret is written as `[redacted]`; a request error names its causes, never the URL, which reqwest would print in full. The log is storage; readers get a view with every key (ADR 0020).
- **The latest exchanges whole, in memory.** The last 200, bodies up to 1 MiB each and 16 MiB together. They leave the gateway only through the token-guarded control channel (ADR 0021), and only as a **sanitized HAR**.

**Sanitizing goes by name, then by value.** Cookies keep their names and lose their values; `Authorization`, and every header, query parameter and JSON or form field whose name has a secret word in it (password, token, secret, session, csrf, auth, api key, ...), keeps its name and gets `[redacted]`. Every value taken out that way is collected, and the second pass scrubs it from every string of the file: a stand that echoes its session cookie in a body, a token one answer hands out and the next request sends under another name. What the rule cannot read through is left out with a comment: a body compressed with anything but gzip or deflate, a multipart upload, JSON cut at the size limit.

**The command is `turnout gateway requests`**, with the filters of the listing (`APP`, `--failed`, `-n`) shared by `--json` and `--har`, so what was listed is what is exported. Not `gateway logs`: `turnout logs gateway` already prints the gateway's own output, and two commands whose words swap places should not print different things.

## Consequences

- The request log reads with the gateway stopped and survives its restarts; the HAR holds only what the running gateway carried since it started.
- A secret under an innocent name in a plain-text body still gets through - the HAR's comment and the docs say to read the file before sending it.
- Holding 200 exchanges costs the gateway up to 16 MiB more memory; the line costs a channel send per request.
- The front door's traffic - an app's own dev server - is not logged: it is not a stand's.
