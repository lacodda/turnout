//! `rollback`: put a stand back on the build an earlier deploy sent.
//!
//! The build goes out again from this machine's kept copy, through the same
//! checked deploy as any other - a backup when the target checks, the restart,
//! the check, and a rollback of the rollback if that fails (ADR 0027). What a
//! server-side backup would also put back - uploads, a database's files in the
//! deploy directory - is left as it is: a rollback is about the code. The data
//! goes back with it only when asked to, `--with-data`, from the copy a deploy
//! took before it wrote (ADR 0051).
//!
//! `rollback --group` does it for every stand a group's run went to (ADR
//! 0046) - all it sent, or as far as it got before it was stopped.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};

use crate::artifact::{self, Artifact};
use crate::commands::deploy::{self, After, Means, Options, Shipment, StandEnv, label};
use crate::commands::deploy_group::amend;
use crate::history::{self, Back, Maker, Outcome, Record, Source};
use crate::progress::{self, Step};
use crate::remote::{self, Overrides, Resolved};
use crate::stand_data::{self, Refill};
use crate::store;

/// What a rollback or a restore does about the stand's data.
#[derive(Clone, Copy, Default)]
pub struct Data {
    /// Put it back as well.
    pub with_data: bool,
    /// Do not copy it as it is now first.
    pub no_before: bool,
}

impl Data {
    fn options(self) -> Options {
        Options {
            no_before: self.no_before,
            ..Options::default()
        }
    }
}

/// The copy of the data as `record`'s build left it on the stand of `route`,
/// which has to be there when the data goes back with the files.
fn data_of(records: &[Record], record: &Record, route: &Resolved) -> Result<String> {
    if route.path.restore_data.is_none() {
        bail!("{}", stand_data::no_way_back(&route.path));
    }
    let Some(after) = history::followed_by(records, record) else {
        bail!(
            "nothing was deployed after #{}, so the data on the stand is its own - roll back without --with-data",
            record.id
        );
    };
    after.data_copy.clone().ok_or_else(|| {
        anyhow!(
            "#{} took the build of #{} off the stand, and no copy of the data was made before it - the files alone go back without --with-data",
            after.id,
            record.id
        )
    })
}

pub fn run(target: Option<String>, to: Option<String>, data: Data) -> Result<()> {
    let store = history::Store::open()?;
    let records = store.all()?;
    let (record, route) = match to {
        Some(to) => {
            let id = history::parse_id(&to)?;
            let record = records
                .iter()
                .find(|record| record.id == id)
                .ok_or_else(|| anyhow::anyhow!("no deploy #{id} is recorded on this machine - see `turnout history`"))?;
            let route = route_of(record)?;
            if let Some(name) = target {
                let named = remote::resolve(Some(name.clone()), Overrides::default())?;
                if !record.on(&named.server.name, &named.path.dir) {
                    bail!(
                        "deploy #{id} went to {} on '{}', not to where '{name}' deploys ({} on '{}')",
                        record.dir,
                        record.server,
                        named.path.dir,
                        named.server.name
                    );
                }
            }
            (record, route)
        }
        None => {
            let route = remote::resolve(target, Overrides::default())?;
            (history::previous(&records, &route.server.name, &route.path.dir)?, route)
        }
    };
    if record.outcome != Outcome::Deployed {
        bail!(
            "deploy #{} never went through ({}), so there is no build of it a stand ran - pick one that did from `turnout history`",
            record.id,
            record.outcome.word()
        );
    }
    // Two of them writing into one directory would leave a build of neither.
    if let Some(busy) = records.iter().find(|other| other.on(&record.server, &record.dir) && other.under_way()) {
        bail!(
            "#{} is still being deployed to {} on '{}' - wait for it, or stop it first",
            busy.id,
            busy.dir,
            busy.server
        );
    }
    let copy = data.with_data.then(|| data_of(&records, record, &route)).transpose()?;
    let again = Again::of(&store, &records, record, &route)?;
    println!("Sending the build of {} again", describe(record));
    again.warn();
    // The data as that build left it, when somebody kept it and did not ask
    // for it back.
    let left = history::followed_by(&records, record)
        .and_then(|after| after.data_copy.as_deref())
        .filter(|_| !data.with_data);
    let sent = deploy::deploy_one(&route, &again.shipment(copy, None), &data.options(), After { open: false, offer: false });
    match (sent, left) {
        (Ok(()), Some(left)) => progress::info(&capital(&stand_data::left_as_is(&route, left, "newer"))),
        // The likeliest reason a build that ran before does not run now.
        (Err(err), Some(_)) if route.path.restore_data.is_some() => {
            bail!(
                "{err:#}\nthe data is the newer build's, and #{0} may not read it - `turnout rollback {1} --to {0} --with-data` puts back the data it left as well",
                record.id,
                deploy::label(&route)
            );
        }
        (sent, _) => sent?,
    }
    Ok(())
}

/// A clause as a sentence of its own.
fn capital(clause: &str) -> String {
    let mut letters = clause.chars();
    let first = letters.next().map(|letter| letter.to_uppercase().to_string()).unwrap_or_default();
    format!("{first}{}.", letters.as_str())
}

/// `rollback --group GROUP@PROFILE`: every stand the group's last run went to
/// back on what it ran before that run.
pub fn run_group(name: &str, data: Data) -> Result<()> {
    let store = history::Store::open()?;
    let means = Means {
        store: &store,
        connect: &deploy::dial,
    };
    take_back(name, data, &route_of, &means)
}

/// A stand to take back, with what goes to it found and read.
struct Leg<'a> {
    /// The deploy that is taken back.
    deploy: &'a Record,
    route: Resolved,
    way: Way<'a>,
    /// The copy of its data that goes back with the files.
    data: Option<String>,
}

enum Way<'a> {
    /// The build of an earlier deploy, sent again.
    Build(Box<Again<'a>>),
    /// The backup the group took before it wrote.
    Backup(&'a str),
}

/// As deploying a group does, everything that can say no is asked before the
/// first stand is written to: the history, the builds, the variables, and
/// each stand whether it answers.
fn take_back(name: &str, data: Data, route_of: &dyn Fn(&Record) -> Result<Resolved>, means: &Means) -> Result<()> {
    if !name.contains('@') {
        bail!("'{name}' needs the profile it went to: {name}@PROFILE - `turnout history` lists what went out");
    }
    let records = means.store.all()?;
    let stands = history::run_to_take_back(&records, name).ok_or_else(|| nothing_of(name, &records))?;
    let run = stands.iter().find_map(|stand| stand.deploy.run);

    let busy = |record: &&Record| record.run == run && record.group.as_deref() == Some(name) && record.maker.is_some_and(Maker::elsewhere);
    let written = |record: &&Record| record.under_way() && stands.iter().any(|stand| record.on(&stand.deploy.server, &stand.deploy.dir));
    if let Some(record) = records.iter().find(|record| busy(record) || written(record)) {
        bail!("#{} is still at one of the stands of {name} - wait for it, or stop it first", record.id);
    }

    let first: Vec<String> = stands
        .iter()
        .filter(|stand| stand.back == Back::Nothing)
        .map(|stand| format!("{} (#{})", stand.deploy.label(), stand.deploy.id))
        .collect();
    if !first.is_empty() {
        bail!(
            "{name} cannot go back as one: nothing went through before {} - deploy it again, or take the others back one by one with `turnout rollback TARGET`",
            first.join(", ")
        );
    }

    let mut legs = Vec::new();
    for stand in &stands {
        let deploy = stand.deploy;
        let way = match stand.back {
            Back::Done | Back::Nothing => continue,
            Back::Backup(backup) => (route_of(deploy)?, Way::Backup(backup)),
            Back::Build(record) => {
                let route = route_of(deploy)?;
                let again = Again::of(means.store, &records, record, &route).with_context(|| format!("{} cannot go back", deploy.label()))?;
                (route, Way::Build(Box::new(again)))
            }
        };
        let (route, way) = way;
        // A stand that keeps no data goes back by its files, as ever; one that
        // does must not go back by half.
        let keeps = route.path.before.is_some() || route.path.restore_data.is_some();
        let copy = match &way {
            _ if !data.with_data || !keeps => None,
            Way::Build(again) => Some(data_of(&records, again.record, &route)),
            Way::Backup(_) => Some(
                deploy
                    .data_copy
                    .clone()
                    .ok_or_else(|| anyhow!("#{} took no copy of the data before it wrote", deploy.id)),
            ),
        };
        legs.push(Leg {
            deploy,
            data: copy.transpose().with_context(|| format!("{} cannot go back with its data", deploy.label()))?,
            route,
            way,
        });
    }
    if data.with_data && legs.iter().all(|leg| leg.data.is_none()) {
        bail!("no stand of {name} copies its data before a deploy, so there is none to put back - roll back without --with-data");
    }

    progress::intro(format!("Looking at the stands of {name}"));
    for leg in &legs {
        if let Err(err) = leg.look(means) {
            progress::outro_error(format!("{name} was not taken back"));
            return Err(err.context(format!("{} is not ready, and nothing was changed on any stand", label(&leg.route))));
        }
    }
    progress::outro(format!("Every stand of {name} answers"));
    for stand in stands.iter().filter(|stand| stand.back != Back::Done && !stand.since.is_empty()) {
        progress::warn(&format!(
            "{} went to {} on its own after {name}, and goes back with it",
            numbers(&stand.since),
            stand.deploy.label()
        ));
    }

    // One stand that cannot go back does not keep the others from it, as when
    // a group takes itself back.
    let ends: Vec<Result<String>> = legs.iter().map(|leg| leg.go(name, run, data, means)).collect();
    let width = legs.iter().map(|leg| label(&leg.route).chars().count()).max().unwrap_or(0);
    eprintln!("{name}:");
    let mut stuck = Vec::new();
    let mut cause = None;
    for (leg, end) in legs.iter().zip(ends) {
        let stand = label(&leg.route);
        match end {
            Ok(how) => eprintln!("  {stand:width$}  {how}"),
            Err(err) => {
                eprintln!("  {stand:width$}  NOT taken back: {err:#}");
                stuck.push(stand);
                cause.get_or_insert(err);
            }
        }
    }
    match cause {
        None => {
            println!("Rolled back {name}.");
            Ok(())
        }
        Some(err) => Err(err.context(format!(
            "{name} is only partly back: {} could not be taken back - once the cause is fixed, the same command finishes it",
            stuck.join(", ")
        ))),
    }
}

/// Why there is no run of `name` to take back.
fn nothing_of(name: &str, records: &[Record]) -> anyhow::Error {
    let mut of = records
        .iter()
        .filter(|record| record.group.as_deref() == Some(name) && record.rollback_of.is_none())
        .peekable();
    if of.peek().is_none() {
        return anyhow!("no deploy of {name} as a group is recorded on this machine - see `turnout history`");
    }
    // v1.8 wrote the group down, and not which deploys were one run of it.
    if of.all(|record| record.run.is_none()) {
        return anyhow!(
            "{name} went out with a turnout older than 1.9, which did not record what went out together - take its targets back one by one with `turnout rollback TARGET`"
        );
    }
    anyhow!("no stand runs what {name} sent: every run of it has been taken back - see `turnout history {name}`")
}

impl Leg<'_> {
    /// That the stand answers, and has the backup it is to go back to.
    fn look(&self, means: &Means) -> Result<()> {
        let (route, name) = (&self.route, label(&self.route));
        let step = Step::start(format!("Looking at {name} ..."));
        let session = (means.connect)(route)?;
        let dialect = remote::dialect(&session, &route.server);
        remote::check_quotable(dialect, &[&route.path.dir])?;
        let there = remote::list_backups(&session, dialect, &route.path.dir)?;
        if let Some(copy) = self.data.as_ref().filter(|copy| !there.data.contains(copy)) {
            bail!("the copy of its data {copy} is no longer in {}", remote::backups_dir(&route.path.dir));
        }
        match &self.way {
            Way::Build(again) => step.done(format!("{name} goes from #{} to the build of {}", self.deploy.id, describe(again.record))),
            Way::Backup(backup) => {
                if !there.archives.iter().any(|kept| kept == backup) {
                    bail!(
                        "the backup {backup} it was to go back to is no longer in {}",
                        remote::backups_dir(&route.path.dir)
                    );
                }
                step.done(format!("{name} goes from #{} to the backup {backup}, taken before it", self.deploy.id));
            }
        }
        if let Way::Build(again) = &self.way {
            again.warn();
        }
        Ok(())
    }

    /// Take the stand back; says on what it is now.
    fn go(&self, group: &str, run: Option<u64>, data: Data, means: &Means) -> Result<String> {
        match &self.way {
            Way::Build(again) => {
                let shipped = deploy::ship(&self.route, &again.shipment(self.data.clone(), Some((group, run))), &data.options(), means);
                match (shipped.result, shipped.note) {
                    (Ok(()), _) => Ok(format!("back on the build of #{}", again.record.id)),
                    (Err(err), Some(note)) => Err(anyhow::anyhow!("{err:#}\n{note}")),
                    (Err(err), None) => Err(err),
                }
            }
            Way::Backup(backup) => {
                let refill = self.data.as_deref().map(|copy| Refill {
                    copy,
                    no_before: data.no_before,
                });
                let back = deploy::put_back(&self.route, backup, refill, &format!("{group} is taken back"), means);
                // The old files are in place even when the restart after them
                // failed, and the record is about the files.
                if back.files
                    && let Err(err) = amend(means.store, self.deploy.id, |record| {
                        record.outcome = Outcome::RolledBack;
                        record.put_back = Some(backup.to_string());
                        record.held = None;
                    })
                {
                    progress::warn(&format!("the history still says the stand runs #{}: {err:#}", self.deploy.id));
                }
                let answer = back.result.with_context(|| match back.files {
                    true => "its files are back, and the restart after them failed".to_string(),
                    false => format!("the backup {backup} is in {}", remote::backups_dir(&self.route.path.dir)),
                })?;
                crate::journal::record("deploy.undo", Some(&label(&self.route)), Some(&self.route.server.name), Some(backup));
                Ok(match &self.route.health {
                    Some(_) => format!("back from the backup {backup}: {answer}"),
                    None => format!("back from the backup {backup}"),
                })
            }
        }
    }
}

/// An earlier deploy's build with all it takes to send it to its stand again.
struct Again<'a> {
    record: &'a Record,
    kept: KeptBuild,
    env: Option<StandEnv>,
    /// Files later deploys added that this build does not have.
    remove: Vec<String>,
    /// Later deploys whose builds are gone, and with them the names of the
    /// files only they added.
    unknown: Vec<u64>,
}

impl<'a> Again<'a> {
    fn of(store: &history::Store, records: &[Record], record: &'a Record, route: &Resolved) -> Result<Self> {
        let Some(kept) = KeptBuild::of(store, record)? else {
            bail!(
                "the build #{} sent is no longer kept - turnout keeps the builds of the last {} deploys to each stand",
                record.id,
                history::KEEP_BUILDS
            );
        };
        let (remove, unknown) = history::added_since(store, records, record, &kept.files)?;
        Ok(Self {
            record,
            kept,
            // The stand's variables as they are now: a rollback puts back a
            // build, not the secrets of the day it was made.
            env: deploy::stand_env(route)?,
            remove,
            unknown,
        })
    }

    fn warn(&self) {
        if !self.unknown.is_empty() {
            progress::warn(&format!(
                "the builds of {} are no longer kept, so the files only they added stay on the stand",
                numbers(&self.unknown)
            ));
        }
    }

    /// What goes over the wire: with the copy of the data that goes back with
    /// it, and `group` with the run it takes back.
    fn shipment(&self, data: Option<String>, group: Option<(&str, Option<u64>)>) -> Shipment<'_> {
        Shipment {
            artifact: &self.kept.artifact,
            env: self.env.clone(),
            remove: self.remove.clone(),
            rollback_of: Some(self.record.id),
            data,
            group: group.map(|(name, _)| name.to_string()),
            run: group.and_then(|(_, run)| run),
        }
    }
}

/// `#12, #14`
fn numbers(ids: &[u64]) -> String {
    ids.iter().map(|id| format!("#{id}")).collect::<Vec<_>>().join(", ")
}

/// The build an earlier deploy sent, ready to go out again.
pub struct KeptBuild {
    pub artifact: Artifact,
    /// Its files, by their path relative to the deploy directory.
    pub files: BTreeSet<String>,
    /// Where they are unpacked: the artifact's plan points into it.
    _unpacked: Scratch,
}

impl KeptBuild {
    /// The build `record` sent; `None` when it is no longer kept.
    pub fn of(store: &history::Store, record: &Record) -> Result<Option<Self>> {
        let Some(kept) = record.build.as_deref().and_then(|digest| store.build(digest)) else {
            return Ok(None);
        };
        let archive = std::fs::read(&kept)?;
        // The build's files, as a deploy walks them: the upload is the same
        // code path whether it goes as this archive or file by file.
        let unpacked = Scratch::new(record.id)?;
        artifact::unpack(&archive, &unpacked.0)?;
        let plan = artifact::plan_upload(&unpacked.0)?;
        let files = artifact::files_in(&archive)?;
        let source = Source {
            version: record.version.clone(),
            commit: record.commit.clone(),
        };
        let mut artifact = Artifact::packed(&record.app, plan, archive, source);
        // The build type it was: a rollback sends that build again, and its
        // record says what went out, not what the target ships today.
        artifact.build_type = record.build_type.clone();
        Ok(Some(Self {
            artifact,
            files,
            _unpacked: unpacked,
        }))
    }
}

/// The route a recorded deploy took, as the catalogs name it today.
///
/// Through its target when the target still leads to the same stand; else
/// through the app, server, credential and path it named. Either way the
/// stand has to be the one the deploy went to: a path whose directory moved
/// since would send the old build somewhere it never ran.
fn route_of(record: &Record) -> Result<Resolved> {
    let by_target = match &record.target {
        Some(name) if store::load_targets()?.iter().any(|target| &target.name == name) => {
            Some(remote::resolve(Some(name.clone()), Overrides::default())?).filter(|route| record.on(&route.server.name, &route.path.dir))
        }
        _ => None,
    };
    let route = match by_target {
        Some(route) => route,
        None => remote::resolve(
            Some(record.app.clone()),
            Overrides {
                server: Some(record.server.clone()),
                credential: Some(record.credential.clone()),
                path: Some(record.path.clone()),
                ..Overrides::default()
            },
        )?,
    };
    if route.app.name != record.app || !record.on(&route.server.name, &route.path.dir) {
        bail!(
            "deploy #{} went to {} on '{}', and its path '{}' leads to {} on '{}' now - the build would land somewhere it never ran",
            record.id,
            record.dir,
            record.server,
            record.path,
            route.path.dir,
            route.server.name
        );
    }
    Ok(route)
}

/// Which build is going back: `#12 · 1.4.0 · 1a2b3c4 · deployed 3d 04h ago`.
fn describe(record: &Record) -> String {
    let mut parts = vec![format!("#{}", record.id)];
    parts.extend(record.version.clone());
    parts.extend(record.commit.as_ref().map(history::Commit::short));
    if let Some(at) = crate::output::parse_iso8601(&record.at) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_secs())
            .unwrap_or(at);
        parts.push(format!("deployed {} ago", progress::human_span(now.saturating_sub(at))));
    }
    parts.join(" · ")
}

/// A scratch directory for an unpacked build, gone when it goes out of scope.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(id: u64) -> Result<Self> {
        // Counted as well as numbered: a group keeps several builds unpacked
        // at once, and two of one number must not share a directory.
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let made = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("turnout-rollback-{}-{id}-{made}", std::process::id()));
        // Left over by a run that was killed: its files would join this build.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::commands::deploy::tests::{a_build, a_rebuild, backups};
    use crate::commands::deploy_group::tests::{Yard, outcomes};

    fn take_back(yard: &Yard) -> Result<()> {
        take_back_through(yard, &|_| Ok(yard.stand.session()))
    }

    fn take_back_through(yard: &Yard, connect: &dyn Fn(&Resolved) -> Result<crate::ssh::Session>) -> Result<()> {
        let store = yard.store();
        let means = Means { store: &store, connect };
        super::take_back("front@stage", Data::default(), &|record| Ok(yard.route(record)), &means)
    }

    /// Both parts of the first release, then both of the second.
    fn two_runs(yard: &Yard) {
        for version in ["v1", "v2"] {
            let make = if version == "v1" { a_build } else { a_rebuild };
            let (_w, web) = make(&[("index.html", version), (&format!("only-in-{version}.js"), "x")]);
            let (_a, api) = make(&[("main.js", version)]);
            yard.go(web, api, &Options::default()).expect("a healthy group");
        }
    }

    /// A group that went through and turned out wrong goes back whole: each
    /// stand on the build it ran before that run, what the app wrote for
    /// itself untouched - and it is not taken back a second time.
    #[test]
    fn a_group_that_went_through_goes_back_as_one() {
        let yard = Yard::new();
        two_runs(&yard);
        std::fs::write(yard.site("web").join("upload.png"), "the app's own").unwrap();
        take_back(&yard).unwrap();

        assert_eq!((yard.read("web", "index.html"), yard.read("api", "main.js")), ("v1".into(), "v1".into()));
        assert!(!yard.site("web").join("only-in-v2.js").exists(), "what only the newer build had is gone");
        assert_eq!(yard.read("web", "upload.png"), "the app's own");
        let records = yard.records();
        assert_eq!(
            outcomes(&records)[4..],
            [(5, "api", Outcome::Deployed, Some(2), None), (6, "web", Outcome::Deployed, Some(1), None)],
            "the last one out goes first"
        );
        assert!(records[2..].iter().all(|record| record.run == Some(3)), "both ways are one run");

        // Before the first run there is nothing, and nothing is touched.
        let error = take_back(&yard).unwrap_err().to_string();
        assert!(error.contains("nothing went through before api-stage (#2), web-stage (#1)"), "{error}");
        assert_eq!(yard.records().len(), 6);
    }

    /// Asked to, a group goes back with the data of every stand that keeps
    /// some: here the API's, beside a front end that has none. Without the
    /// word the data stays, and a group with none of it refuses the word.
    #[test]
    fn a_group_goes_back_with_its_data() {
        let mut yard = Yard::new();
        let with_data = Data {
            with_data: true,
            no_before: false,
        };
        let back = |yard: &Yard, data: Data| {
            let store = yard.store();
            let means = Means {
                store: &store,
                connect: &|_| Ok(yard.stand.session()),
            };
            super::take_back("front@stage", data, &|record| Ok(yard.route(record)), &means)
        };
        two_runs(&yard);
        let error = format!("{:#}", back(&yard, with_data).unwrap_err());
        assert!(error.contains("there is none to put back"), "{error}");
        assert_eq!(yard.records().len(), 4, "and nothing went out");

        let (copy, load) = if cfg!(windows) {
            (
                "copy /y ..\\data.db \"%TURNOUT_BACKUP%\" > nul",
                "copy /y \"%TURNOUT_BACKUP%\" ..\\data.db > nul",
            )
        } else {
            ("cp ../data.db \"$TURNOUT_BACKUP\"", "cp \"$TURNOUT_BACKUP\" ../data.db")
        };
        yard.the_api_keeps_data(copy, load);
        let error = format!("{:#}", back(&yard, with_data).unwrap_err());
        assert!(
            error.contains("api-stage cannot go back with its data") && error.contains("no copy of the data was made"),
            "{error}"
        );

        let data = yard.site("api").with_file_name("data.db");
        std::fs::write(&data, "under v2").unwrap();
        let (_w, web) = a_build(&[("index.html", "v3")]);
        let (_a, api) = a_build(&[("main.js", "v3")]);
        yard.go(web, api, &Options::default()).unwrap();
        std::fs::write(&data, "under v3").unwrap();
        back(&yard, with_data).unwrap();
        assert_eq!((yard.read("web", "index.html"), yard.read("api", "main.js")), ("v2".into(), "v2".into()));
        assert_eq!(std::fs::read_to_string(&data).unwrap(), "under v2");
        let records = yard.records();
        let api = records.iter().rev().find(|record| record.app == "api").unwrap();
        assert_eq!(
            api.data_from,
            records
                .iter()
                .rev()
                .find(|record| record.run == Some(5) && record.app == "api" && record.rollback_of.is_none())
                .unwrap()
                .data_copy
        );
        assert!(api.data_copy.is_some(), "what was replaced is copied");
    }

    /// Stopped between the two: the front end, which ran something no history
    /// here knows, goes back to the backup the group had taken - and the API,
    /// which nothing had reached, is left alone.
    #[test]
    fn a_group_stopped_between_two_stands_goes_back_as_far_as_it_got() {
        let yard = Yard::new();
        two_runs(&yard);
        std::fs::write(yard.site("web").join("index.html"), "a colleague's").unwrap();

        // The API is asked twice: once when the stands are looked at, and
        // once when its turn comes. That is where the run is killed.
        let asked = Cell::new(0);
        let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_w, web) = a_build(&[("index.html", "v3")]);
            let (_a, api) = a_build(&[("main.js", "v3")]);
            yard.go_through(web, api, &Options::default(), &|target| {
                if target.app.name == "api" {
                    asked.set(asked.get() + 1);
                    assert!(asked.get() < 2, "Ctrl+C");
                }
                Ok(yard.stand.session())
            })
        }));
        assert!(killed.is_err());
        assert_eq!((yard.read("web", "index.html"), yard.read("api", "main.js")), ("v3".into(), "v2".into()));

        take_back(&yard).unwrap();
        assert_eq!(
            (yard.read("web", "index.html"), yard.read("api", "main.js")),
            ("a colleague's".into(), "v2".into())
        );
        let records = yard.records();
        assert_eq!(records.len(), 5, "a backup is no deploy: no record of its own");
        assert_eq!(records[4].outcome, Outcome::RolledBack);
        let backup = records[4].put_back.as_ref().expect("the archive it went back to");
        assert!(backups(&yard.site("web")).contains(backup), "and it stays");
        assert!(records[4].held.is_none());
    }

    /// Stopped while the API was being written: the history has it as begun,
    /// with its build, so it goes back too, and its new files go.
    #[test]
    fn the_stand_a_group_was_stopped_at_goes_back_too() {
        let yard = Yard::new();
        two_runs(&yard);
        // What a turnout killed at this point leaves: the record as it was
        // written before the first byte.
        let mut cut = yard.records().remove(3);
        (cut.outcome, cut.millis) = (Outcome::Begun, 0);
        yard.store().amend(&cut).unwrap();
        std::fs::remove_file(yard.site("api").join("chunk-0.js")).unwrap();

        take_back(&yard).unwrap();
        assert_eq!((yard.read("web", "index.html"), yard.read("api", "main.js")), ("v1".into(), "v1".into()));
        assert_eq!(yard.read("api", "chunk-0.js"), "x", "whole again");
    }

    /// One stand that cannot go back does not keep the other from it; once
    /// the cause is gone the same command finishes the run it began, and does
    /// not go on to the one before.
    #[test]
    fn a_rollback_that_stuck_is_finished_by_the_next_one() {
        let mut yard = Yard::new();
        two_runs(&yard);
        let refuses_v1 = if cfg!(windows) { "findstr v2 main.js" } else { "grep -q v2 main.js" };
        yard.restart_the_api(Some(refuses_v1));
        let error = format!("{:#}", take_back(&yard).unwrap_err());
        assert!(
            error.starts_with("front@stage is only partly back: api-stage could not be taken back"),
            "{error}"
        );
        assert_eq!(yard.read("web", "index.html"), "v1", "the other one is");

        yard.restart_the_api(None);
        take_back(&yard).unwrap();
        assert_eq!(yard.read("api", "main.js"), "v1");
        assert_eq!(
            outcomes(&yard.records())[4..],
            [
                (5, "api", Outcome::Partial, Some(2), None),
                (6, "web", Outcome::Deployed, Some(1), None),
                (7, "api", Outcome::Deployed, Some(2), None),
            ],
            "the front end was back already"
        );
    }

    /// A stand that does not answer stops the rollback before any other is
    /// written to.
    #[test]
    fn a_stand_that_does_not_answer_keeps_the_group_as_it_is() {
        let yard = Yard::new();
        two_runs(&yard);
        let error = format!(
            "{:#}",
            take_back_through(&yard, &|route| match route.app.name.as_str() {
                "web" => bail!("connection refused"),
                _ => Ok(yard.stand.session()),
            })
            .unwrap_err()
        );
        assert!(error.contains("web-stage is not ready, and nothing was changed on any stand"), "{error}");
        assert_eq!((yard.read("web", "index.html"), yard.read("api", "main.js")), ("v2".into(), "v2".into()));
        assert_eq!(yard.records().len(), 4);
    }

    /// What there is nothing to do for says why.
    #[test]
    fn a_group_with_nothing_to_take_back_says_which_nothing_it_is() {
        let yard = Yard::new();
        let error = take_back(&yard).unwrap_err().to_string();
        assert!(error.contains("no deploy of front@stage as a group is recorded"), "{error}");
        two_runs(&yard);
        for mut record in yard.records() {
            record.run = None;
            yard.store().amend(&record).unwrap();
        }
        let error = take_back(&yard).unwrap_err().to_string();
        assert!(error.contains("older than 1.9") && error.contains("rollback TARGET"), "{error}");
    }
}
