# ADR 0045: A profile is the end of a target's name, and a group goes to one as a whole

- Status: accepted
- Date: 2026-12-10

## Context

A front end and its API are deployed together and tested together. `turnout deploy web-stage api-stage` sends both, and stops at the first failure (ADR 0025) - which leaves a stand with the new front end on the old API. Undoing that by hand means knowing which targets went out and what each ran before.

turnout has groups (a set of apps `use` switches together), targets (one app's route to one stand) and, since v0.25, a history that keeps every build it sent. What was missing is a name for "the stage of every app", and a deploy that treats several targets as one.

## Decision

**`APP@PROFILE` is the target named `APP-PROFILE`.** No profile entity, no field on the target: targets are already named `APP-SERVER` by default, so most catalogs have profiles without knowing it. One function resolves it (`remote::by_profile`), so it works wherever a target is named. A name with `@` is never guessed at: an app with no such target is an error listing the profiles it has, not a fall back to the stand it is bound to, and a target by that name that ships another app is refused.

**`deploy --group GROUP@PROFILE` deploys every app of the group to its target, or none.** `consist` is the same command. The profile is required: bindings are about development.

**Every stand is looked at before any is written to.** Each has to answer, and each gets its way back decided while it is still untouched:

- *the build the history says it runs*, when the stand's files match that build by content - sent again as a recorded rollback, which leaves the app's own data alone (ADR 0027);
- *a backup of the whole directory* otherwise: another machine deployed, the build is no longer kept, files were edited by hand, the server cannot hash, or the new deploy would take away files no build has;
- *nothing* on a first deploy, whose files stay - and the output says so.

The history alone is not enough to go by. It knows this machine's deploys, so a colleague's newer build would be "rolled back" to one older than it.

**On a failure, the failed target goes back first when its files are on the stand, then the others, newest first.** One that cannot be taken back does not stop the rest, and the fate of every stand is printed.

**The history tells the truth afterwards.** A stand sent its old build gets a record of that, as any rollback does. One put back from a backup runs no deploy's build that can be named, so the record of the deploy taken back is amended: outcome `rolled_back`, and `undone_by` the deploy that failed. Without it `turnout rollback` would count from a build the stand does not run. Records carry the `group` they went out with.

## Alternatives

- **A profiles catalog** (`stage: {web: web-stage, api: api-stage}`): a second place to say what the targets' names say, kept in step by hand. If names stop being enough, a field on the target can be added behind the same `APP@PROFILE`.
- **Always a backup.** Simple, and wrong for a stand with data: restoring an archive takes back whatever the app wrote in between, and archiving gigabytes of uploads for every group deploy is slow. The build is enough wherever it can be proven to be what runs.
- **Deploying to all stands at once**, and swapping directories at the end. Faster, but a restart command and a health check belong to a directory in place, and the targets are ordinary directories of ordinary servers.

## Consequences

- "As one" is taking back, not a transaction: between the first deploy and the last, the stands do differ, and Ctrl+C or a dead laptop in that time leaves them so. The history names what went out.
- A stand with no health check is judged by its upload and its restart alone.
- A group deploy connects to every stand once more than separate deploys would.
- An older turnout reads the new records and ignores the new fields.
