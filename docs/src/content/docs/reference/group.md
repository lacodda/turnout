---
title: "group"
description: App groups - switch a whole contour with one command, start its servers with another, deploy it and take it back as one.
sidebar:
  order: 6.5
---

```bash
turnout group <add|list|show|edit|remove> [...]
```

A **group** is a named set of apps, for the two things done to all of them at once:

```bash
turnout use contour staging        # every app in the group now points at staging
turnout consist contour@staging    # every app in the group deployed, or none
turnout up contour                 # every dev server of the group, in the background
```

`use` accepts a group name anywhere an app name works; each member's server allow-list is validated before anything is bound, so the switch is all-or-nothing. [`consist`](/turnout/reference/consist/) - `deploy --group` - sends each app to its target `APP-staging`, in the order the group has them, and takes back what went out when one fails.

## add

```bash
turnout group add                                # wizard: pick apps from a list
turnout group add contour --app web --app api    # scripted
turnout group add contour -a web -a api          # same, short form
```

| Flag | Short | Description |
| --- | --- | --- |
| `--app` | `-a` | App to include (repeatable) |

Without a name, the name and the apps are asked on a terminal. With a name, the apps come from `--app` only - a group needs at least one.

Group names must not clash with app names.

## list / show

```bash
turnout group list           # groups and their members
turnout group show contour   # members and where each one points now
```

Both take `--json` and print the same fields as JSON - `list` an array of what `show` prints for one. See [JSON output](/turnout/concepts/json-output/).

Omit the name on a terminal and turnout offers a [picker](/turnout/concepts/pickers/); `edit` and `remove` do the same.

## edit / remove

```bash
turnout group edit contour --add-app admin --rm-app api
turnout group remove contour [--yes]     # apps themselves are untouched
```

| Flag | Short | Description |
| --- | --- | --- |
| `--add-app` | `-a` | Add an app (repeatable) |
| `--rm-app` | `-r` | Remove an app (repeatable) |

Removing an app from the catalog removes it from its groups too; a group left empty disappears.
