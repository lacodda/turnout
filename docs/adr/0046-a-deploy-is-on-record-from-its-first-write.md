# ADR 0046: A deploy is on record from its first write, and a group goes back as it went

- Status: accepted
- Date: 2026-12-30

## Context

ADR 0045 deploys a group as one and takes it back when one of its targets fails. Two cases were left to the reader.

A group that went through and turned out wrong had to be taken back target by target. Rolling both back is easy to get wrong: `turnout rollback web@stage` goes to the deploy before the one the stand runs, so a front end deployed once more on its own since goes back to the group's build, and the API to the one before it.

A group stopped half-way - Ctrl+C, a closed laptop - was worse. The history was written when a deploy ended, and a killed process has no end: the stand it was writing to held half a build, and the history said it still ran the one before. A plain `rollback` then went one deploy too far.

## Decision

**The record is written when writing to the stand begins**, with the build it sends, and written over with the outcome when the deploy ends. What a turnout that never got to the end leaves behind says `interrupted`, or `under_way` while the process that made it is alive - the record names the process by its pid and birth, as the job registry does. An interrupted deploy counts as one that wrote: the stand is somewhere between two builds, and a rollback goes to the newest one that went through.

**The deploys of one run of a group carry the run**, the number of its first deploy. `turnout rollback --group GROUP@PROFILE` takes back the newest run some stand is still on:

- every stand goes to what went through there *before that run* - deploys sent to it alone since then go too, and are named;
- a stand of a run that was stopped goes to the backup the group had taken for it, when there is one and nothing newer has been deployed there: what the stand ran is in no history here;
- a stand already taken back is left alone, so a rollback that got stuck is finished by the same command, and one that is through goes a run further back the next time.

**All or nothing, as far as that can be known.** The history, the builds, the variables and every stand's answer are asked before the first stand is written to. A run that was some app's first deploy is refused: there is nothing to put there, and the other half alone would be a pair nobody tested. Once stands are being written to, one that cannot go back does not keep the others from it.

## Alternatives

- **A file beside the history for a group under way**, with each stand's way back, removed at the end. It would have served the group alone, and left a single interrupted deploy as wrong as it was.
- **Finding a run from the order of the records**, without a field. It works until a run is cut short after its first deploy: the next one down the list is then the run before.
- **Taking the group back on Ctrl+C.** Whoever presses it wants the terminal back, and a killed process cannot. The way back has to work from what is on disk in any case.

## Consequences

- The build is packed before the first write, not after the last one, when it goes file by file. It is the same work.
- Deploys of a group made before v1.9.0 carry no run; `rollback --group` says so, and names the way that is left.
- A backup taken for a group that was stopped stays on its server until the stand's backups are pruned.
