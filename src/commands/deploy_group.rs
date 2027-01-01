//! `deploy --group GROUP@PROFILE` - `consist` for short: every app of a group
//! to its target of one profile, all of them or none (ADR 0045).
//!
//! A front end and the API it was written against are one release in two
//! parts. Deployed one after another, a failure in the second leaves the
//! stand with a pair that was never tested together. So the group looks at
//! every stand before it writes to any - that it answers, and what it goes
//! back to - and when one target fails, the ones already out are taken back.

use std::collections::BTreeSet;

use anyhow::{Context, Result, anyhow, bail};

use crate::artifact::{Artifact, Plan};
use crate::cli::DeployFlags;
use crate::commands::deploy::{self, Kept, Means, Options, Shipment, StandEnv, label};
use crate::commands::jobs::{self, Placement};
use crate::commands::rollback::KeptBuild;
use crate::history::{self, Outcome, Record};
use crate::manifest::{self, Compared, Diff};
use crate::model::{Group, Target, target_name};
use crate::progress::{self, Step};
use crate::remote::{self, Resolved};
use crate::store;

pub fn run(spec: &str, flags: DeployFlags) -> Result<()> {
    let consist = Consist::of(spec)?;
    let placement = flags.placement()?;
    if placement.detached() {
        return consist.in_background(&flags, placement == Placement::Preferred);
    }
    let artifacts = deploy::prepare(&consist.targets, flags.no_build, true, flags.mode())?;
    if flags.diff {
        return deploy::compare_all(&consist.targets, &artifacts, flags.clear, flags.json);
    }
    // Every stand's variables are read before any server is touched: a value
    // the keyring does not hold stops the group while it is still whole.
    let envs = consist.targets.iter().map(deploy::stand_env).collect::<Result<Vec<_>>>()?;
    let store = history::Store::open()?;
    let means = Means {
        store: &store,
        connect: &deploy::dial,
    };
    consist.go(&artifacts, envs, &flags.options(), &means)?;
    if flags.open {
        // Once all of it is through: a stand opened before that may be on
        // its way back.
        for target in &consist.targets {
            println!("Opening {}", target.address);
            crate::front::open_in_browser(&target.address)?;
        }
    }
    Ok(())
}

/// The names of the targets a group goes to: one per app, of one profile.
///
/// Every app has to have its target. What is missing is said all at once:
/// hearing about one app per run would take a run per app.
fn targets_of(group: &Group, profile: &str, targets: &[Target]) -> Result<Vec<String>> {
    let mut missing = Vec::new();
    let mut found = Vec::new();
    for app in &group.apps {
        let name = target_name(app, profile);
        match targets.iter().find(|target| target.name == name) {
            Some(target) if &target.app == app => found.push(name),
            Some(target) => missing.push(format!("'{name}' ships '{}', not '{app}'", target.app)),
            None => missing.push(format!("'{app}' has no target '{name}' - `turnout target add {name} --app {app}` adds it")),
        }
    }
    if !missing.is_empty() {
        bail!(
            "'{}' cannot go to '{profile}' as one:\n  {}\n{}",
            group.name,
            missing.join("\n  "),
            shared_profiles(group, targets)
        );
    }
    Ok(found)
}

/// The profiles every app of a group has a target for.
pub fn profiles_of(group: &Group, targets: &[Target]) -> Vec<String> {
    let Some((first, rest)) = group.apps.split_first() else {
        return Vec::new();
    };
    let mut shared = remote::profiles(targets, first);
    shared.retain(|profile| rest.iter().all(|app| remote::profiles(targets, app).contains(profile)));
    shared
}

/// Where a group could go instead, in words.
fn shared_profiles(group: &Group, targets: &[Target]) -> String {
    let shared = profiles_of(group, targets);
    if shared.is_empty() {
        return format!("No profile has a target for every app of '{}' yet.", group.name);
    }
    let names: Vec<String> = shared.iter().map(|profile| format!("{}@{profile}", group.name)).collect();
    format!("Every app of '{}' has a target for: {}.", group.name, names.join(", "))
}

/// A group coupled to the targets it goes to.
struct Consist {
    /// `GROUP@PROFILE`, as it was asked for and is recorded.
    name: String,
    group: String,
    targets: Vec<Resolved>,
}

impl Consist {
    /// The targets `GROUP@PROFILE` names, in the order the group has its apps.
    fn of(spec: &str) -> Result<Self> {
        let (name, profile) = match spec.split_once('@') {
            Some((name, profile)) => (name, Some(profile).filter(|profile| !profile.is_empty())),
            None => (spec, None),
        };
        let groups = store::load_groups()?;
        let group = groups.iter().find(|group| group.name == name).ok_or_else(|| {
            if store::load_apps().is_ok_and(|apps| apps.iter().any(|app| app.name == name)) {
                anyhow!("'{name}' is an app, not a group - deploy it with `turnout deploy {spec}`")
            } else {
                anyhow!("no group named '{name}' - see `turnout group list`")
            }
        })?;
        let targets = store::load_targets()?;
        // Not the stand each app is bound to: the bindings are about
        // development, and half a group may point elsewhere today.
        let Some(profile) = profile else {
            bail!(
                "'{name}' needs the profile it goes to: {name}@PROFILE, where APP-PROFILE is each app's target.\n{}",
                shared_profiles(group, &targets)
            );
        };
        let resolved = targets_of(group, profile, &targets)?
            .into_iter()
            .map(|target| remote::resolve(Some(target), remote::Overrides::default()))
            .collect::<Result<Vec<_>>>()?;
        let consist = Self {
            name: format!("{name}@{profile}"),
            group: name.to_string(),
            targets: resolved,
        };
        consist.check_stands()?;
        Ok(consist)
    }

    /// Two targets of one group into one directory: the second would write
    /// over the first, and neither could be taken back without the other.
    fn check_stands(&self) -> Result<()> {
        for (index, target) in self.targets.iter().enumerate() {
            let same = self.targets[..index]
                .iter()
                .find(|other| other.server.name == target.server.name && history::same_dir(&other.path.dir, &target.path.dir));
            if let Some(other) = same {
                bail!(
                    "{} and {} both deploy into {} on '{}' - as one group, neither could be taken back without the other",
                    label(other),
                    label(target),
                    target.path.dir,
                    target.server.name
                );
            }
        }
        Ok(())
    }

    /// The whole group as one background job, under the group's name: no app
    /// has it, so `logs` and `stop` find the job by it.
    fn in_background(&self, flags: &DeployFlags, preferred: bool) -> Result<()> {
        let mut program = vec!["deploy".to_string(), "--group".to_string(), self.name.clone()];
        program.extend(deploy::flags_for(flags).iter().map(|flag| flag.to_string()));
        let first = self.targets.first().ok_or_else(|| anyhow!("group '{}' has no apps", self.group))?;
        let project = crate::utils::project_dir(std::path::Path::new(&first.app.path))?;
        jobs::detach(jobs::Detach {
            app: &self.group,
            command: "deploy",
            dir: &project,
            env: &[],
            label: &format!("Deploying {}", self.name),
            ready: false,
            own: None,
            open: false,
            itself: true,
            program,
            // Several stands, and none of them is the group's.
            link: None,
            preferred,
            party: None,
        })
    }

    /// Look at every stand, deploy to each in turn, and take back what went
    /// out when one fails.
    fn go(&self, artifacts: &[Artifact], envs: Vec<Option<StandEnv>>, options: &Options, means: &Means) -> Result<()> {
        let cars = self.couple(artifacts, envs, options, means)?;
        let mut sent = Vec::new();
        // The number of the run's first deploy, once it has one: what says
        // later which deploys went out together.
        let mut run = None;
        for (index, car) in cars.iter().enumerate() {
            let shipment = Shipment {
                env: car.env.clone(),
                group: Some(self.name.clone()),
                run,
                ..Shipment::of(car.artifact)
            };
            let shipped = deploy::ship(car.target, &shipment, &car.options(options), means);
            run = run.or(shipped.id);
            match shipped.result {
                Ok(()) => sent.push(shipped.id),
                Err(err) => {
                    let failed = Failed {
                        index,
                        run,
                        id: shipped.id,
                        outcome: shipped.outcome,
                        note: shipped.note,
                    };
                    return Err(err.context(self.take_back(&cars, &sent, &failed, options, means)));
                }
            }
        }
        for (car, id) in cars.iter().zip(sent) {
            // The record first: it must not name an archive that is gone.
            if let Some(id) = id
                && car.held().is_some()
                && let Err(err) = amend(means.store, id, |record| record.held = None)
            {
                progress::warn(&format!("the history still names the backup of #{id}: {err:#}"));
            }
            car.release(options, means);
        }
        println!("Deployed {}: {}.", self.name, self.targets.iter().map(label).collect::<Vec<_>>().join(", "));
        Ok(())
    }

    /// Find out, for every stand, that it answers and what it goes back to -
    /// before any of them is written to.
    fn couple<'a>(&'a self, artifacts: &'a [Artifact], envs: Vec<Option<StandEnv>>, options: &Options, means: &Means) -> Result<Vec<Car<'a>>> {
        progress::intro(format!("Looking at the stands of {}", self.name));
        let records = means.store.all()?;
        let mut cars: Vec<Car> = Vec::new();
        for (target, env) in self.targets.iter().zip(envs) {
            let artifact = deploy::artifact_for(artifacts, target);
            match way_back(target, artifact, env.as_ref(), options, &records, means) {
                Ok(way_back) => cars.push(Car {
                    target,
                    artifact,
                    env,
                    way_back,
                }),
                Err(err) => {
                    for car in &cars {
                        car.release(options, means);
                    }
                    progress::outro_error(format!("{} was not deployed", self.name));
                    return Err(err.context(format!("{} is not ready for {}, and nothing was sent to any stand", label(target), self.name)));
                }
            }
        }
        progress::outro(format!("Every stand of {} answers", self.name));
        Ok(cars)
    }

    /// Take back what went out before `failed`, and the failed target too
    /// when its files are on its stand. Says how each stand ended up, and
    /// returns the line the error starts with.
    ///
    /// Newest first, the failed one before all: a front end goes before the
    /// API it was sent after. One stand that cannot be taken back does not
    /// keep the others from it.
    fn take_back(&self, cars: &[Car], sent: &[Option<u64>], failed: &Failed, options: &Options, means: &Means) -> String {
        let culprit = label(cars[failed.index].target);
        let mut fates: Vec<Option<Fate>> = cars.iter().map(|_| None).collect();
        fates[failed.index] = match failed.outcome {
            Outcome::Partial => Some(cars[failed.index].undo(failed.id, None, failed.run, &self.name, &culprit, means)),
            Outcome::RolledBack => Some(Fate::Back("failed, and was rolled back by its own check".to_string())),
            _ => None,
        };
        for (index, id) in sent.iter().enumerate().rev() {
            fates[index] = Some(cars[index].undo(*id, failed.id, failed.run, &self.name, &culprit, means));
        }
        // A backup nothing went back to has done its work.
        for (car, fate) in cars.iter().zip(&fates) {
            if fate.is_none() {
                car.release(options, means);
            }
        }

        let width = cars.iter().map(|car| label(car.target).chars().count()).max().unwrap_or(0);
        eprintln!("{}:", self.name);
        for (index, (car, fate)) in cars.iter().zip(&fates).enumerate() {
            let name = label(car.target);
            let said = match fate {
                Some(Fate::Back(how) | Fate::Stays(how)) => how.clone(),
                Some(Fate::Stuck(err)) => format!("NOT taken back: {err:#}"),
                None if index == failed.index => "failed before anything was written".to_string(),
                None => "not attempted".to_string(),
            };
            eprintln!("  {name:width$}  {said}");
        }
        // Files went back, and data never does by itself: which stands that
        // concerns, and where the copies are.
        let wrote = sent
            .iter()
            .enumerate()
            .map(|(index, id)| (index, *id))
            .chain((failed.outcome == Outcome::Partial).then_some((failed.index, failed.id)));
        let records = means.store.all().unwrap_or_default();
        for (index, id) in wrote {
            let copy = records
                .iter()
                .find(|record| Some(record.id) == id)
                .and_then(|record| record.data_copy.as_deref());
            if let Some(copy) = copy {
                let target = cars[index].target;
                eprintln!("  {}: {}", label(target), crate::stand_data::left_as_is(target, copy, "newer"));
            }
        }
        let named = |wanted: fn(&Fate) -> bool| -> Vec<String> {
            cars.iter()
                .zip(&fates)
                .filter(|(_, fate)| fate.as_ref().is_some_and(wanted))
                .map(|(car, _)| label(car.target))
                .collect()
        };
        let stuck = named(|fate| matches!(fate, Fate::Stuck(_)));
        let stays = named(|fate| matches!(fate, Fate::Stays(_)));
        let mut ending = format!("{} is not deployed: {culprit} failed", self.name);
        if !stuck.is_empty() {
            ending.push_str(&format!(", and {} could not be taken back", stuck.join(", ")));
        } else if !stays.is_empty() {
            ending.push_str(&format!(", and {} had nothing to go back to", stays.join(", ")));
        } else if !sent.is_empty() {
            ending.push_str(", and what had gone out was taken back");
        }
        if !matches!(fates[failed.index], Some(Fate::Back(_)))
            && let Some(note) = &failed.note
        {
            ending.push_str(&format!("\n{note}"));
        }
        ending
    }
}

/// The target that failed its group.
struct Failed {
    index: usize,
    /// The run it failed.
    run: Option<u64>,
    id: Option<u64>,
    outcome: Outcome,
    /// What it left on its stand - true only for as long as the stand is not
    /// taken back.
    note: Option<String>,
}

/// How a stand ended up after its group failed.
enum Fate {
    /// On what it ran before.
    Back(String),
    /// On the new files: there was nothing before them.
    Stays(String),
    /// It should have gone back and did not.
    Stuck(anyhow::Error),
}

/// What a stand goes back to when its group fails.
enum WayBack {
    /// It runs the build of this deploy, checked file by file: that build is
    /// sent again, and what the stand wrote for itself stays (ADR 0027).
    Build { id: u64, build: Box<KeptBuild> },
    /// What it runs is not known from the history - another machine deployed
    /// it, its build is no longer kept, somebody edited it by hand: a backup
    /// of the whole directory, by this name.
    Backup(String),
    /// Nothing: the directory is not there yet.
    Nothing,
}

/// One target of the group, ready to go out and to come back.
struct Car<'a> {
    target: &'a Resolved,
    artifact: &'a Artifact,
    env: Option<StandEnv>,
    way_back: WayBack,
}

impl Car<'_> {
    /// The backup taken for the group, when that is the stand's way back.
    fn held(&self) -> Option<&str> {
        match &self.way_back {
            WayBack::Backup(name) => Some(name),
            _ => None,
        }
    }

    /// How its deploy treats the stand: as asked, with the backup that was
    /// taken for the group instead of another one.
    fn options(&self, asked: &Options) -> Options {
        let held = self.held().map(str::to_string);
        Options {
            backup: asked.backup && held.is_none(),
            clear: asked.clear,
            no_archive: asked.no_archive,
            no_before: asked.no_before,
            held,
        }
    }

    /// Let go of the backup taken for the group: it goes, unless `--backup`
    /// asked for one anyway. Best-effort - an archive left behind is the
    /// stand's to prune, not a reason to fail a deploy that is through.
    fn release(&self, options: &Options, means: &Means) {
        let WayBack::Backup(name) = &self.way_back else { return };
        let target = self.target;
        let attempt = || -> Result<()> {
            let session = (means.connect)(target)?;
            let dialect = remote::dialect(&session, &target.server);
            if options.backup {
                crate::commands::backup::keep_only(&session, dialect, target);
                return Ok(());
            }
            remote::remove_backup(&session, dialect, &target.path.dir, name)
        };
        if let Err(err) = attempt() {
            progress::warn(&format!("could not tidy up the backup {name} of {}: {err:#}", label(target)));
        }
    }

    /// Take the stand back to what it ran before deploy `id`. `by` is the
    /// deploy that failed, when it was another one than this, and `run` the
    /// run both went out in.
    fn undo(&self, id: Option<u64>, by: Option<u64>, run: Option<u64>, group: &str, culprit: &str, means: &Means) -> Fate {
        let target = self.target;
        match &self.way_back {
            WayBack::Nothing => Fate::Stays("keeps the new files - it was its first deploy, there is nothing to go back to".to_string()),
            WayBack::Build { id: before, build } => {
                let remove = self
                    .artifact
                    .plan
                    .entries
                    .iter()
                    .map(|entry| entry.relative.clone())
                    .filter(|file| !build.files.contains(file))
                    .collect();
                let shipment = Shipment {
                    artifact: &build.artifact,
                    env: self.env.clone(),
                    remove,
                    rollback_of: Some(*before),
                    data: None,
                    group: Some(group.to_string()),
                    run,
                };
                match deploy::ship(target, &shipment, &Options::default(), means).result {
                    Ok(()) => Fate::Back(format!("back on the build of #{before}")),
                    Err(err) => Fate::Stuck(err),
                }
            }
            WayBack::Backup(name) => {
                let back = deploy::put_back(target, name, None, &format!("{culprit} failed, and {group} goes as one"), means);
                // The record said the stand runs this deploy, and a later
                // rollback would believe it.
                if back.files
                    && let Some(id) = id
                    && let Err(err) = amend(means.store, id, |record| {
                        record.outcome = Outcome::RolledBack;
                        record.undone_by = by;
                    })
                {
                    progress::warn(&format!("the history still says the stand runs #{id}: {err:#}"));
                }
                match back.result {
                    Ok(answer) => {
                        crate::journal::record("deploy.undo", Some(&label(target)), Some(&target.server.name), Some(name));
                        // Without a check there is no answer to repeat.
                        Fate::Back(match &target.health {
                            Some(_) => format!("back from the backup {name}: {answer}"),
                            None => format!("back from the backup {name}"),
                        })
                    }
                    Err(err) if back.files => Fate::Stuck(err.context("its files are back, and the restart after them failed")),
                    Err(err) => Fate::Stuck(err.context(format!("the backup {name} is in {}", remote::backups_dir(&target.path.dir)))),
                }
            }
        }
    }
}

/// Write down what became of deploy `id` after its own record was made.
pub(crate) fn amend(store: &history::Store, id: u64, change: impl FnOnce(&mut Record)) -> Result<()> {
    let mut record = store
        .all()?
        .into_iter()
        .find(|record| record.id == id)
        .ok_or_else(|| anyhow!("its record is gone"))?;
    change(&mut record);
    store.amend(&record)
}

/// What `target` goes back to if the group fails, taking the backup when
/// that is what it is.
///
/// The history knows only this machine's deploys, so what it says the stand
/// runs is checked against the stand before it is trusted: a colleague's
/// deploy since would otherwise be "rolled back" to a build older than it.
fn way_back(target: &Resolved, artifact: &Artifact, env: Option<&StandEnv>, options: &Options, records: &[Record], means: &Means) -> Result<WayBack> {
    let (path, name) = (&target.path, label(target));
    let step = Step::start(format!("Looking at {name} ..."));
    let session = (means.connect)(target)?;
    let dialect = remote::dialect(&session, &target.server);
    remote::check_quotable(dialect, &[&path.dir])?;
    let recorded = history::running(records, &target.server.name, &path.dir)
        .filter(|record| record.outcome == Outcome::Deployed && record.app == target.app.name)
        // A kept build that does not read is no way back; the backup is.
        .and_then(|record| Some((record.id, KeptBuild::of(means.store, record).ok().flatten()?)));
    let nothing = Plan::default();
    let plan = recorded.as_ref().map_or(&nothing, |(_, build)| &build.artifact.plan);
    let found = manifest::diff(&session, dialect, &path.dir, plan, false, None);
    if let Ok(found) = &found {
        if found.first {
            step.done(format!("{name}: {} is not there yet - its first deploy has nothing to go back to", path.dir));
            return Ok(WayBack::Nothing);
        }
        let env = env.and_then(|env| deploy::beneath(&path.dir, &env.file));
        if let Some((id, build)) = recorded
            && comes_back_whole(found, artifact, env.as_deref(), options.clear)
        {
            step.done(format!("{name} runs the build of #{id}, and goes back to it if the group fails"));
            return Ok(WayBack::Build { id, build: Box::new(build) });
        }
    }
    step.clear();
    let kept = if options.backup { Kept::Asked } else { Kept::Held };
    match deploy::back_up(&session, dialect, &path.dir, kept)? {
        Some(backup) => Ok(WayBack::Backup(backup)),
        // Only the listing says for certain that there is no directory; a
        // stand that would not say is not one to write to unguarded.
        None => Err(found.err().unwrap_or_else(|| anyhow!("{} was there a moment ago", path.dir))).with_context(|| format!("cannot see what {name} runs")),
    }
}

/// Whether sending the recorded build again would leave the stand as it is
/// now: it holds every file of that build, unchanged, and nothing beside
/// them that the new build - or `--clear` - would take away for good.
/// `found` compares the stand with the recorded build; the env file is
/// written anew by every deploy, whatever it holds.
fn comes_back_whole(found: &Diff, artifact: &Artifact, env: Option<&str>, clear: bool) -> bool {
    let sends: BTreeSet<&str> = artifact.plan.entries.iter().map(|entry| entry.relative.as_str()).collect();
    let own = |file: &&String| Some(file.as_str()) != env;
    found.compared == Compared::Content
        && found.added.iter().filter(own).count() == 0
        && found.updated.iter().filter(own).count() == 0
        && !found.extra.iter().filter(own).any(|file| clear || sends.contains(file.as_str()))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::commands::deploy::tests::{a_build, a_rebuild, a_target, backups};
    use crate::model::{HealthCheck, Probe};
    use crate::ssh::tests::Stand;

    fn a_route(name: &str, app: &str) -> Target {
        serde_json::from_value(serde_json::json!({
            "name": name, "app": app, "server": "stand", "credential": "deploy", "path": "site"
        }))
        .unwrap()
    }

    /// Every app to its own target of the profile - and all that is missing
    /// said in one go, with the profiles the whole group could go to.
    #[test]
    fn a_group_goes_to_one_target_per_app() {
        let front = Group {
            name: "front".into(),
            apps: vec!["web".into(), "api".into(), "docs".into()],
        };
        let targets = [
            a_route("web-prod", "web"),
            a_route("api-prod", "api"),
            a_route("docs-prod", "docs"),
            a_route("web-stage", "web"),
            a_route("api-stage", "docs"),
            a_route("web-old-box", "web"),
        ];
        assert_eq!(targets_of(&front, "prod", &targets).unwrap(), ["web-prod", "api-prod", "docs-prod"]);
        assert_eq!(profiles_of(&front, &targets), ["prod"]);
        assert_eq!(remote::profiles(&targets, "web"), ["prod", "stage", "old-box"]);

        let error = targets_of(&front, "stage", &targets).unwrap_err().to_string();
        assert!(error.contains("'api-stage' ships 'docs', not 'api'"), "{error}");
        assert!(error.contains("'docs' has no target 'docs-stage'"), "{error}");
        assert!(!error.contains("'web'"), "web has its target: {error}");
        assert!(error.contains("has a target for: front@prod"), "{error}");
    }

    /// Two stands on one server - a front end and its API - this machine's
    /// history of them, and the group that goes to both.
    pub(crate) struct Yard {
        pub stand: Stand,
        server: tempfile::TempDir,
        kept: tempfile::TempDir,
        consist: Consist,
    }

    impl Yard {
        pub fn new() -> Self {
            let server = tempfile::tempdir().unwrap();
            let target = |app: &str| {
                let mut target = a_target(&server.path().join(app).display().to_string(), None, None, "http://127.0.0.1:1");
                target.app.name = app.into();
                target.target = Some(format!("{app}-stage"));
                target
            };
            let targets = vec![target("web"), target("api")];
            Self {
                stand: Stand::spawn_shell(),
                kept: tempfile::tempdir().unwrap(),
                consist: Consist {
                    name: "front@stage".into(),
                    group: "front".into(),
                    targets,
                },
                server,
            }
        }

        /// Where the recorded deploy went, as the catalogs would say it.
        pub fn route(&self, record: &Record) -> Resolved {
            self.consist
                .targets
                .iter()
                .find(|target| target.app.name == record.app)
                .expect("one of the two")
                .clone()
        }

        /// The post-write command of the API's path.
        pub fn restart_the_api(&mut self, command: Option<&str>) {
            self.consist.targets[1].path.restart = command.map(str::to_string);
        }

        /// What copies the API's data before a deploy, and what puts it back.
        pub fn the_api_keeps_data(&mut self, before: &str, restore: &str) {
            let path = &mut self.consist.targets[1].path;
            (path.before, path.restore_data) = (Some(before.into()), Some(restore.into()));
        }

        pub fn site(&self, app: &str) -> PathBuf {
            self.server.path().join(app)
        }

        pub fn read(&self, app: &str, file: &str) -> String {
            std::fs::read_to_string(self.site(app).join(file)).unwrap_or_else(|err| format!("<{err}>"))
        }

        pub fn store(&self) -> history::Store {
            history::Store::at(self.kept.path().to_path_buf())
        }

        pub fn records(&self) -> Vec<Record> {
            self.store().all().unwrap()
        }

        /// Deploy the group: these builds, in the order web, api.
        pub fn go(&self, web: Artifact, api: Artifact, options: &Options) -> Result<()> {
            self.go_through(web, api, options, &|_| Ok(self.stand.session()))
        }

        pub fn go_through(
            &self,
            web: Artifact,
            mut api: Artifact,
            options: &Options,
            connect: &dyn Fn(&Resolved) -> Result<crate::ssh::Session>,
        ) -> Result<()> {
            api.app = "api".into();
            let store = self.store();
            let means = Means { store: &store, connect };
            self.consist.go(&[web, api], vec![None, None], options, &means)
        }

        /// The API has to say `ok` in health.txt from now on.
        fn check_the_api(&mut self) {
            let probe = if cfg!(windows) { "findstr ok health.txt" } else { "grep -q ok health.txt" };
            self.consist.targets[1].health = Some(HealthCheck {
                probe: Probe::Command(probe.into()),
                wait: Some(0),
            });
        }
    }

    /// A record's number, app and outcome, then what it was a rollback of and
    /// what it was undone by.
    pub(crate) type Ending<'a> = (u64, &'a str, Outcome, Option<u64>, Option<u64>);

    pub(crate) fn outcomes(records: &[Record]) -> Vec<Ending<'_>> {
        records
            .iter()
            .map(|record| (record.id, record.app.as_str(), record.outcome, record.rollback_of, record.undone_by))
            .collect()
    }

    fn no_backups(dir: &Path) {
        assert!(backups(dir).is_empty(), "no archive stays in {}: {:?}", dir.display(), backups(dir));
    }

    /// The API fails its check, and the front end that had gone out already
    /// goes back to the build the history says it ran - its own uploads
    /// untouched, and no backup taken for it.
    #[test]
    fn one_failure_takes_the_whole_group_back() {
        let mut yard = Yard::new();
        yard.check_the_api();
        let (_w1, web) = a_build(&[("index.html", "v1")]);
        let (_a1, api) = a_build(&[("health.txt", "ok"), ("main.js", "v1")]);
        yard.go(web, api, &Options::default()).expect("a healthy group");
        assert_eq!(yard.records().iter().filter(|record| record.group.as_deref() == Some("front@stage")).count(), 2);
        std::fs::create_dir_all(yard.site("web").join("uploads")).unwrap();
        std::fs::write(yard.site("web").join("uploads").join("cat.png"), "the app's own").unwrap();

        let (_w2, web) = a_rebuild(&[("index.html", "v2"), ("only-in-v2.js", "x")]);
        let (_a2, api) = a_rebuild(&[("health.txt", "down"), ("main.js", "v2")]);
        let error = format!("{:#}", yard.go(web, api, &Options::default()).unwrap_err());
        assert!(
            error.starts_with("front@stage is not deployed: api-stage failed, and what had gone out was taken back"),
            "{error}"
        );
        assert!(error.contains("the health check failed"), "the cause follows: {error}");

        assert_eq!(yard.read("web", "index.html"), "v1");
        assert_eq!(yard.read("web", "chunk-0.js"), "x", "every file of the old build, not only the page");
        assert!(!yard.site("web").join("only-in-v2.js").exists(), "what only the new build had is gone");
        assert_eq!(yard.read("web", "uploads/cat.png"), "the app's own");
        assert_eq!(yard.read("api", "main.js"), "v1", "its own check rolled it back");
        no_backups(&yard.site("web"));
        assert_eq!(
            outcomes(&yard.records()),
            [
                (1, "web", Outcome::Deployed, None, None),
                (2, "api", Outcome::Deployed, None, None),
                (3, "web", Outcome::Deployed, None, None),
                (4, "api", Outcome::RolledBack, None, None),
                (5, "web", Outcome::Deployed, Some(1), None),
            ]
        );
    }

    /// The stand does not run what the history says - a colleague deployed
    /// since: it goes back to what it did run, from a backup, and the record
    /// of the deploy that was taken back says so.
    #[test]
    fn a_stand_the_history_does_not_know_goes_back_to_its_backup() {
        let mut yard = Yard::new();
        yard.check_the_api();
        let (_w1, web) = a_build(&[("index.html", "v1")]);
        let (_a1, api) = a_build(&[("health.txt", "ok")]);
        yard.go(web, api, &Options::default()).unwrap();
        std::fs::write(yard.site("web").join("index.html"), "a colleague's").unwrap();

        let (_w2, web) = a_rebuild(&[("index.html", "v2")]);
        let (_a2, api) = a_rebuild(&[("health.txt", "down")]);
        yard.go(web, api, &Options::default()).unwrap_err();
        assert_eq!(yard.read("web", "index.html"), "a colleague's", "not v1, which this machine sent before them");
        assert_eq!(backups(&yard.site("web")).len(), 1, "the archive it went back to stays");
        let records = yard.records();
        assert_eq!(
            outcomes(&records)[2..],
            [(3, "web", Outcome::RolledBack, None, Some(4)), (4, "api", Outcome::RolledBack, None, None)]
        );
        assert_eq!(
            history::running(&records, "stand", &yard.site("web").display().to_string()).map(|record| record.id),
            Some(1),
            "#3 is not what the stand runs"
        );

        // The next one through leaves no archive of its own.
        let (_w3, web) = a_build(&[("index.html", "v3")]);
        let (_a3, api) = a_build(&[("health.txt", "ok"), ("new.js", "v3")]);
        yard.go(web, api, &Options::default()).unwrap();
        assert_eq!(yard.read("web", "index.html"), "v3");
        assert_eq!(
            backups(&yard.site("web")).len(),
            1,
            "the one taken for the group went: {:?}",
            backups(&yard.site("web"))
        );
    }

    /// A target with no check whose restart fails leaves its files on the
    /// stand; alone it stays so, in a group it is taken back with the rest -
    /// and the error does not tell the reader to go and restart it.
    #[test]
    fn a_target_that_failed_half_way_is_taken_back_too() {
        let mut yard = Yard::new();
        let (_w1, web) = a_build(&[("index.html", "v1")]);
        let (_a1, api) = a_build(&[("main.js", "v1")]);
        yard.go(web, api, &Options::default()).unwrap();

        // Refuses the new build and takes the old one.
        let restart = if cfg!(windows) { "findstr v1 main.js" } else { "grep -q v1 main.js" };
        yard.restart_the_api(Some(restart));
        let (_w2, web) = a_rebuild(&[("index.html", "v2")]);
        let (_a2, api) = a_rebuild(&[("main.js", "v2")]);
        let error = format!("{:#}", yard.go(web, api, &Options::default()).unwrap_err());
        assert!(!error.contains("The files are already in"), "they are not any more: {error}");
        assert_eq!((yard.read("web", "index.html"), yard.read("api", "main.js")), ("v1".into(), "v1".into()));
        assert_eq!(
            outcomes(&yard.records())[2..],
            [
                (3, "web", Outcome::Deployed, None, None),
                (4, "api", Outcome::Partial, None, None),
                (5, "api", Outcome::Deployed, Some(2), None),
                (6, "web", Outcome::Deployed, Some(1), None),
            ]
        );
    }

    /// `--clear` takes away files no build has, which sending a build again
    /// would not bring back: the stand is backed up instead.
    #[test]
    fn a_cleared_stand_gets_back_what_no_build_had() {
        let mut yard = Yard::new();
        yard.check_the_api();
        let (_w1, web) = a_build(&[("index.html", "v1")]);
        let (_a1, api) = a_build(&[("health.txt", "ok")]);
        yard.go(web, api, &Options::default()).unwrap();
        std::fs::write(yard.site("web").join("notes.txt"), "by hand").unwrap();

        let clear = Options {
            clear: true,
            ..Options::default()
        };
        let (_w2, web) = a_rebuild(&[("index.html", "v2")]);
        let (_a2, api) = a_rebuild(&[("health.txt", "down")]);
        yard.go(web, api, &clear).unwrap_err();
        assert_eq!((yard.read("web", "index.html"), yard.read("web", "notes.txt")), ("v1".into(), "by hand".into()));
    }

    /// A first deploy has nothing to go back to: its files stay, and the
    /// error says which stand that is rather than claiming it was undone.
    #[test]
    fn a_first_deploy_stays_and_is_named() {
        let mut yard = Yard::new();
        yard.check_the_api();
        let (_w, web) = a_build(&[("index.html", "v1")]);
        let (_a, api) = a_build(&[("health.txt", "down")]);
        let error = format!("{:#}", yard.go(web, api, &Options::default()).unwrap_err());
        assert!(
            error.starts_with("front@stage is not deployed: api-stage failed, and web-stage, api-stage had nothing to go back to"),
            "{error}"
        );
        assert!(error.contains("The files are already in"), "they are, and stay: {error}");
        assert_eq!(yard.read("web", "index.html"), "v1");
    }

    /// One stand that does not answer stops the group before any of the
    /// others is written to - and the backup taken for one of them goes.
    #[test]
    fn a_stand_that_does_not_answer_stops_the_group_whole() {
        let yard = Yard::new();
        std::fs::create_dir_all(yard.site("web")).unwrap();
        std::fs::write(yard.site("web").join("index.html"), "old").unwrap();
        let (_w, web) = a_build(&[("index.html", "v1")]);
        let (_a, api) = a_build(&[("main.js", "v1")]);
        let connect = |target: &Resolved| match target.app.name.as_str() {
            "api" => bail!("connection refused"),
            _ => Ok(yard.stand.session()),
        };
        let error = format!("{:#}", yard.go_through(web, api, &Options::default(), &connect).unwrap_err());
        assert!(
            error.contains("api-stage is not ready for front@stage, and nothing was sent to any stand"),
            "{error}"
        );
        assert_eq!(yard.read("web", "index.html"), "old");
        assert!(yard.records().is_empty(), "no deploy was begun");
        no_backups(&yard.site("web"));
    }
}
