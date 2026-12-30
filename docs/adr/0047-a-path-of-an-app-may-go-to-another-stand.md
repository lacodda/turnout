# ADR 0047: A path of an app may go to another stand, until it is told otherwise

- Status: accepted
- Date: 2026-12-30

## Context

An app is bound to one stand (ADR 0008). Work on one service often needs another: the new version of payments runs on one stand, the data everything else needs is on the other. The way out was to bind the whole app to the stand with the one service and live with the rest being wrong, or to edit the app's own proxy configuration - the file turnout exists to keep out of a diff.

## Decision

**`turnout use APP SERVER --only PATH`** sends PATH, and what is beneath it, to SERVER; everything else goes where the app is bound. The gateway reads it per request from the state, beside the binding, so it needs no restart. Paths are compared by whole segments, and the longest that fits wins.

**It lasts until it is ended**, by `-` in place of the server or by the server leaving the catalog. A plain `use` moves the rest and leaves the path alone. That is easy to forget, so every place that says where an app points says this too: `use`, `status`, the prompt line, `app show`, `server show`.

**The session is the stand's.** Jars stay one per app and stand; a cookie of one stand is never sent to another. `use` says when the app is logged in on its own stand and not on the path's.

**It is state, not catalog.** Which service is being worked on is this week's business of one person: it is neither exported nor described in turnout.json.

## Alternatives

- **A plain `use` ends every exception.** Safer for the forgetful, and useless in practice: switching the rest between stands while one path stays put is the point of it.
- **A rule list per app** with patterns, methods and headers. That is a proxy configuration, and the front end's dev server has one already.
- **A second app for the service.** It works for a front end that talks to two addresses, not for one that talks to one.

## Consequences

- A gateway started by a turnout before v1.9 does not know of paths and would send them to the app's own stand without a word. The gateway's record says which turnout it is, and `use --only` asks for a restart when it is an older one.
- What depends on the app's stand as a whole - its variables, the default target of a deploy - goes by the binding alone.
