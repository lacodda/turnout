# ADR 0052: A variable of an app can stay in sefy, and turnout keeps only its place

- Status: accepted
- Date: 2027-01-01

## Context

`turnout env` keeps an app's variables in the OS keyring, one set per stand (ADR 0035), and a deploy writes them into the file the stand reads. A secret of a stand that people already keep in a password manager then has two homes: it is rotated in one and forgotten in the other, and a new machine has neither. `--with sefy:NAME` takes a value from sefy for one run, and somebody has to type it every time; a deploy does not take it at all.

## Decision

**`env set NAME --from sefy:RECORD[#FIELD]` stores the place and no value.** The place is in the catalog and in every export, as the names are. The value is asked for when a command needs it, and held by that one process only. There is no cache on disk: a cache would be the second home again.

**All the places of a set are asked for at once**, by `sefy run --env NAME=... -- turnout hand-over NAME...`. The vault is opened once, every reference is settled before anything starts, and the values pass from sefy to a child of its own and through a pipe to the turnout that asked: no command line, no file. `sefy get` for each would ask for the master password as many times as there are variables. turnout still knows nothing of the vault or its format.

**Whoever is at the terminal is asked; a check asks nobody.** `dev`, `run`, a deploy and `env list --show` leave the terminal to sefy. `doctor` runs it with no terminal, so a locked vault is a line in the report and not a question.

**What cannot be taken stops the command before anything is written**, as a value the keyring lost does. `env set --from` takes the value once, so a place that leads nowhere is refused on the spot.

## Consequences

- A deploy in the background needs `sefy agent`: there is nobody to type a password.
- A machine without the vault imports the place and cannot deploy with it, and the doctor says so.
- The word before the colon names the store, as in `--with`. Another one would be another word.
- Catalog schema 11 and export format 9, both new in the same release: an older turnout would look for the value in the keyring.
