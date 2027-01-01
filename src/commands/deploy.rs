use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::artifact::{self, Artifact, Plan};
use crate::cli::DeployFlags;
use crate::commands::jobs::Placement;
use crate::detached::News;
use crate::detached::Remote;
use crate::envset::FileState;
use crate::history::{self, Outcome};
use crate::job;
use crate::model::{HealthCheck, Probe};
use crate::progress::{self, Step, Transfer, human_bytes, human_duration, rate};
use crate::remote::{self, Resolved};
use crate::shell::Dialect;
use crate::ssh::Session;
use crate::stand_data::{self, Refill};
use crate::store;

/// How far a deploy got before it failed.
///
/// A deploy that dies between the upload and the restart leaves the stand in a
/// state that looks fine from outside: the files are new, the service is still
/// running whatever it loaded last. That was a field report from lyrid - the
/// image was rebuilt from new sources that never took effect, and the only way
/// to find out was to log in and look. The error has to say which side of the
/// upload it fell on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// Nothing was written; the remote directory is as it was.
    BeforeUpload,
    /// Writing to the deploy directory had begun and did not finish: part of
    /// this build may sit beside part of the one before.
    Writing,
    /// The files are on the server, and the post-write command did not finish.
    Uploaded,
    /// The files are on the server, and the data that goes with them was not
    /// put back, or only in part.
    Refilling,
    /// The deploy failed its check and the stand was put back as it was; the
    /// error says so itself.
    RolledBack,
}

impl Reached {
    /// What the user has to know about the state they were left in.
    ///
    /// `name` is what `turnout restart` takes, and `left` says that the
    /// restart was last seen running.
    fn note(self, path: &crate::model::Path, name: &str, left: bool) -> Option<String> {
        match self {
            Reached::BeforeUpload | Reached::RolledBack => None,
            Reached::Writing => Some(format!(
                "Writing to {} had begun when it failed: it may hold part of this build beside the last one's files.\n\
                 Deploy again once the cause is fixed.",
                path.dir
            )),
            Reached::Uploaded => Some(match &path.restart {
                Some(_) if left => format!(
                    "The files are already in {}. `turnout restart {name}` waits for the command to end and asks whether the stand works.",
                    path.dir
                ),
                Some(restart) => format!(
                    "The files are already in {} - only `{restart}` did not finish, so the service may still be running what it had.\n\
                     `turnout restart {name}` runs it again once the cause is fixed.",
                    path.dir
                ),
                None => format!("The files are already in {}; the deploy failed after writing them.", path.dir),
            }),
            Reached::Refilling => Some(format!(
                "The files are already in {}, and the service was not restarted: its data is in between, and so is the stand.",
                path.dir
            )),
        }
    }
}

impl DeployFlags {
    /// How the builds show in this terminal: quiet, unless told otherwise.
    pub(crate) fn mode(&self) -> job::Mode {
        job::Mode::resolve(job::Mode::Quiet, self.console.verbose, job::on_terminal())
    }

    /// Where the deploy runs. A comparison is for reading, and stays here.
    pub(crate) fn placement(&self) -> Result<Placement> {
        if self.diff {
            return Ok(Placement::Here);
        }
        let apps = store::load_apps()?;
        let is_command = |name: &str| apps.iter().any(|app| app.commands.contains_key(name));
        Ok(crate::commands::jobs::placement("deploy", self.console, self.mode(), &is_command))
    }

    /// How the stand is treated, as the flags say.
    pub(crate) fn options(&self) -> Options {
        Options {
            backup: self.backup,
            clear: self.clear,
            no_archive: self.no_archive,
            no_before: self.no_before,
            held: None,
        }
    }
}

pub fn run(names: Vec<String>, overrides: remote::Overrides, flags: DeployFlags) -> Result<()> {
    let targets = resolve_all(names, overrides)?;
    let placement = flags.placement()?;
    if placement.detached() {
        return in_background(&targets, &flags_for(&flags), placement == Placement::Preferred);
    }

    let artifacts = prepare(&targets, flags.no_build, true, flags.mode())?;
    if flags.diff {
        return compare_all(&targets, &artifacts, flags.clear, flags.json);
    }

    let options = flags.options();
    for (index, target) in targets.iter().enumerate() {
        let shipment = Shipment {
            env: stand_env(target)?,
            ..Shipment::of(artifact_for(&artifacts, target))
        };
        if let Err(err) = deploy_one(target, &shipment, &options, After { open: flags.open, offer: true }) {
            let rest: Vec<String> = targets[index + 1..].iter().map(label).collect();
            if !rest.is_empty() {
                // A deploy is often staging first, production second: going
                // on after the first failure would ship what just failed.
                progress::warn(&format!("not attempted: {} - a deploy stops at the first target that fails", rest.join(", ")));
            }
            return Err(err);
        }
    }
    if targets.len() > 1 {
        println!("Deployed to {}.", targets.iter().map(label).collect::<Vec<_>>().join(", "));
    }
    Ok(())
}

/// The build a target sends: its app's, of its build type.
pub(crate) fn artifact_for<'a>(artifacts: &'a [Artifact], target: &Resolved) -> &'a Artifact {
    artifacts
        .iter()
        .find(|artifact| artifact.app == target.app.name && artifact.build_type == target.build_type)
        .expect("every app and build type was prepared")
}

/// What a target is called in a report: its name, or `app → server` for a
/// tuple nobody named.
pub fn label(target: &Resolved) -> String {
    target.target.clone().unwrap_or_else(|| format!("{} → {}", target.app.name, target.server.name))
}

/// Every target the command names, in the order it names them.
///
/// The overrides change one route for one run, so they take one target: on
/// several they would quietly send every one of them to the same place.
fn resolve_all(names: Vec<String>, overrides: remote::Overrides) -> Result<Vec<Resolved>> {
    if names.len() <= 1 {
        return Ok(vec![remote::resolve(names.into_iter().next(), overrides)?]);
    }
    if overrides.server.is_some() || overrides.credential.is_some() || overrides.path.is_some() || overrides.build_type.is_some() {
        bail!("--server, --credential, --path and --build-type change one deploy - name a single target with them");
    }
    let mut seen = Vec::new();
    for name in &names {
        if seen.contains(name) {
            bail!("'{name}' is named twice - each target is deployed once");
        }
        seen.push(name.clone());
    }
    let mut targets: Vec<Resolved> = Vec::new();
    for name in names {
        let target = remote::resolve(Some(name.clone()), remote::Overrides::default())?;
        // `web-stage` and `web@stage` are one target under two spellings, and
        // so is an app beside its target on the bound server.
        if let Some(named) = &target.target
            && targets.iter().any(|other| other.target.as_ref() == Some(named))
        {
            bail!("'{name}' is the target '{named}', which is already named - each target is deployed once");
        }
        targets.push(target);
    }
    Ok(targets)
}

/// Build each app once per build type, and walk what it built.
///
/// Every build runs before any server is touched: a second app that does not
/// build should stop the deploy before the first one is half out. `warn_stale`
/// says so when a build that was not made here is older than its sources - a
/// watch deploying what another build wrote has no use for that.
pub(crate) fn prepare(targets: &[Resolved], no_build: bool, warn_stale: bool, console: job::Mode) -> Result<Vec<Artifact>> {
    check_builds(targets)?;
    let mut artifacts: Vec<Artifact> = Vec::new();
    for target in targets {
        let app = &target.app;
        let build_type = target.build_type.as_deref();
        if artifacts
            .iter()
            .any(|artifact| artifact.app == app.name && artifact.build_type.as_deref() == build_type)
        {
            continue;
        }
        let Some(dist) = app.dist_for(build_type) else {
            bail!("{} has no artifact directory - {}", what_builds(app, build_type), set_dist(app, build_type));
        };
        let project = crate::utils::project_dir(Path::new(&app.path))?;
        // Before the build: a build tool that writes outside the ignored
        // directories would otherwise make every deploy look dirty.
        let source = history::source_of(&project);
        let command = crate::model::build_command(build_type);
        let build = app.commands.get(&command).filter(|_| !no_build);
        if let Some(build) = build {
            let variables = build_variables(app, build_type, targets)?;
            let env: Vec<(&str, String)> = variables.iter().map(|(name, value)| (name.as_str(), value.clone())).collect();
            eprintln!("[{}] {build}", app.name);
            // Same quiet console as `turnout build`: a loader with the elapsed
            // time, the output only when it fails. A deploy already renders a
            // checklist below this, and a build tool's own scrollback between the
            // two made the whole command look like two unrelated programs.
            let mut job = job::Job::claim(&app.name, &command, false)?;
            let outcome = job::run(
                job::Program::Shell(build),
                &project,
                &env,
                console,
                &crate::commands::exec::label_for(&command, &app.name),
                &mut job,
                None,
            )?;
            if !outcome.status.success() {
                bail!("build failed with {} - nothing uploaded", outcome.status);
            }
        }
        let local = project.join(dist);
        if !local.is_dir() {
            bail!("artifact directory {} does not exist - did the build produce it?", local.display());
        }
        // Walked up front so the upload bar can show a percentage and an ETA;
        // this only stats the tree, which is cheap next to sending it.
        let plan = artifact::plan_upload(&local)?;
        if plan.files == 0 {
            bail!("artifact directory {} is empty - nothing to upload", local.display());
        }
        if build.is_none() && warn_stale {
            warn_if_stale(app, build_type, &project, &local, &plan);
        }
        let mut artifact = Artifact::new(&app.name, plan);
        artifact.source = source;
        artifact.build_type = build_type.map(str::to_string);
        artifacts.push(artifact);
    }
    Ok(artifacts)
}

/// Refuse a run whose builds cannot all be made - before any of them is.
///
/// A target naming a build type its app does not know would upload the
/// default build's directory under the type's name. Two build types of one
/// app that leave the same directory cannot go in one run: the archive is
/// packed from that directory when it is sent, after every build has run, so
/// the second build would go out to both stands.
fn check_builds(targets: &[Resolved]) -> Result<()> {
    let mut seen: Vec<(&str, Option<&str>, Option<&str>)> = Vec::new();
    for target in targets {
        let app = &target.app;
        let build_type = target.build_type.as_deref();
        if let Some(kind) = build_type {
            app.check_build_type(kind)
                .map_err(|error| anyhow::anyhow!("{} ships the build type '{kind}': {error:#}", label(target)))?;
        }
        if seen.iter().any(|(name, kind, _)| *name == app.name && *kind == build_type) {
            continue;
        }
        let dist = app.dist_for(build_type);
        if let Some((_, other, _)) = seen
            .iter()
            .find(|(name, kind, leaves)| *name == app.name && *kind != build_type && leaves.is_some() && *leaves == dist)
        {
            let name = |kind: Option<&str>| kind.map_or_else(|| "the default build".to_string(), |kind| format!("the {kind} build"));
            bail!(
                "{} and {} of '{}' both leave {} - one run cannot send both, the second build would overwrite the first before it goes out. \
                 Deploy them one run at a time, or give a type a directory of its own - {}",
                name(*other),
                name(build_type),
                app.name,
                dist.unwrap_or_default(),
                app.how_to_set_dist(build_type.or(*other).unwrap_or("TYPE"))
            );
        }
        seen.push((&app.name, build_type, dist));
    }
    Ok(())
}

/// The build being talked about: `app 'web'`, or `the next build of 'web'`.
fn what_builds(app: &crate::model::App, build_type: Option<&str>) -> String {
    match build_type {
        Some(kind) => format!("the {kind} build of '{}'", app.name),
        None => format!("app '{}'", app.name),
    }
}

/// How to give a build its directory.
fn set_dist(app: &crate::model::App, build_type: Option<&str>) -> String {
    match build_type {
        _ if app.described => format!("name it in its {}", crate::described::FILE),
        Some(kind) => format!(
            "set it with `turnout app edit {0} --dist {kind}=DIR`, or `--dist DIR` for every build",
            app.name
        ),
        None => format!("set it with `turnout app edit {0} --dist DIR`", app.name),
    }
}

/// Say so when the build about to go out is older than its sources.
///
/// Only when this deploy did not build: then what goes out is whatever the
/// last build left, and a source saved since is a change the stand will not
/// get. Said, not refused - deploying a known older build is sometimes the
/// point.
fn warn_if_stale(app: &crate::model::App, build_type: Option<&str>, project: &Path, local: &Path, plan: &Plan) {
    let Some(built) = plan.newest else { return };
    let Some(stale) = artifact::stale(project, local, built, &[Path::new(app.env_file_name())]) else {
        return;
    };
    let command = crate::model::build_command(build_type);
    let remedy = if app.commands.contains_key(&command) {
        "deploy without --no-build to build it first".to_string()
    } else {
        format!("build it before deploying - '{}' has no {command} command for turnout to run", app.name)
    };
    progress::warn(&format!(
        "{} is older than its sources: {} changed {} after the last build - {remedy}",
        app.dist_for(build_type).unwrap_or("the build"),
        stale.source,
        crate::progress::human_span(stale.after.as_secs())
    ));
}

/// The variables the build of `app` runs with: what `turnout env` holds for
/// the stand the build goes to.
///
/// `turnout build` gets none - it does not know where its bundle will end up.
/// A deploy does, and a bundle bakes in what it was built with, so the build
/// takes the variables of that stand. An app is built once per run and build
/// type: going to two stands that each hold variables of their own, one
/// bundle would carry one stand's values to the other, and the run is
/// refused instead.
fn build_variables(app: &crate::model::App, build_type: Option<&str>, targets: &[Resolved]) -> Result<Vec<(String, String)>> {
    let mut stands: Vec<&str> = targets
        .iter()
        .filter(|target| target.app.name == app.name && target.build_type.as_deref() == build_type)
        .map(|target| target.server.name.as_str())
        .collect();
    stands.sort_unstable();
    stands.dedup();
    let mut holding = Vec::new();
    for stand in &stands {
        if !crate::envset::names(&app.name, stand)?.is_empty() {
            holding.push(*stand);
        }
    }
    if stands.len() > 1 && !holding.is_empty() {
        bail!(
            "{0} is built once per run, and takes the variables of the stand it goes to (`turnout env`): \
             this run goes to {1}, and {2} holds variables of its own - deploy them one run at a time",
            what_builds(app, build_type),
            stands.join(", "),
            holding.join(", ")
        );
    }
    let Some(stand) = holding.first() else {
        return Ok(Vec::new());
    };
    let variables = crate::envset::values(&app.name, stand)?;
    let plural = if variables.len() == 1 { "" } else { "s" };
    eprintln!("[{}] {} variable{plural} of '{stand}' (turnout env)", app.name, variables.len());
    Ok(variables)
}

/// The app's variables as the file a stand reads them from.
#[derive(Clone)]
pub struct StandEnv {
    /// Where the file is on the server.
    pub file: String,
    /// What it holds: a line saying whose it is, and the variables.
    pub text: String,
    /// How many variables that is.
    pub count: usize,
}

/// The env file this deploy writes, when the target names one: the variables
/// `turnout env` holds for the app on the server it lands on - the same ones
/// `dev` and `run` hand over here.
///
/// Read before the server is touched, so a value the keyring does not hold
/// stops the deploy while the stand is as it was. A set with nothing in it
/// still writes the file: the stand reads what the set says, and a variable
/// removed here must not live on there.
pub fn stand_env(target: &Resolved) -> Result<Option<StandEnv>> {
    let Some(file) = &target.env_file else {
        return Ok(None);
    };
    let pairs = crate::envset::values(&target.app.name, &target.server.name)?;
    Ok(Some(StandEnv {
        file: file.clone(),
        text: format!(
            "# Written by turnout on every deploy of '{}' to '{}' - change a value with `turnout env set`, not here.\n{}",
            target.app.name,
            target.server.name,
            crate::envset::render(&pairs)
        ),
        count: pairs.len(),
    }))
}

/// What a deploy sends.
pub struct Shipment<'a> {
    pub artifact: &'a Artifact,
    /// The app's variables for this stand, when its target names the file
    /// they are written to.
    pub env: Option<StandEnv>,
    /// Files newer builds left on the stand that this one does not have: a
    /// rollback removes them once its own files are up.
    pub remove: Vec<String>,
    /// The deploy whose build this one sends again.
    pub rollback_of: Option<u64>,
    /// The copy of the stand's data to put back once the files are there, by
    /// its name beside the backups.
    pub data: Option<String>,
    /// The group this goes out with, as `GROUP@PROFILE`.
    pub group: Option<String>,
    /// The run of that group: the number of its first deploy, `None` for the
    /// first one itself. On a rollback, the run it takes back.
    pub run: Option<u64>,
}

impl<'a> Shipment<'a> {
    /// A build going out for the first time.
    pub fn of(artifact: &'a Artifact) -> Self {
        Self {
            artifact,
            env: None,
            remove: Vec::new(),
            rollback_of: None,
            data: None,
            group: None,
            run: None,
        }
    }
}

/// What follows a deploy that went through.
pub struct After {
    /// Open the stand in the browser.
    pub open: bool,
    /// Offer to save a route nobody named as a target.
    pub offer: bool,
}

/// What the server's part of a deploy did, as far as it got: what the error
/// explains and the record keeps.
struct Report<'a> {
    reached: Reached,
    /// It sends the build of an earlier deploy.
    goes_back: bool,
    prior: Prior,
    /// The copy the data was put back from.
    data_from: Option<String>,
    restart: Option<history::Restart>,
    check: Option<history::Check>,
    /// The name of the restart's run on the server, when it was last seen
    /// going on and the server could not be reached again.
    running: Option<String>,
    /// Told of each step that changes what the history has to say, as it is
    /// taken: nobody knows yet whether there will be a next one.
    mark: Option<Box<Follower<'a>>>,
}

/// Who is told of a deploy's steps.
type Follower<'a> = dyn Fn(Mark) + 'a;

/// A step of a deploy its record follows.
enum Mark<'m> {
    /// Writing to the stand is about to begin.
    Writing(&'m Prior),
    /// Every file of the build is there.
    Uploaded,
    /// The restart runs on the server, under this name.
    Running(&'m str),
}

/// What there is to say of a deploy before it writes: the path's command, and
/// the copy of the data it left.
#[derive(Default)]
struct Prior {
    before: Option<history::Restart>,
    data: Option<String>,
}

impl Default for Report<'_> {
    fn default() -> Self {
        Self {
            goes_back: false,
            reached: Reached::BeforeUpload,
            prior: Prior::default(),
            data_from: None,
            restart: None,
            check: None,
            running: None,
            mark: None,
        }
    }
}

impl Report<'_> {
    /// The next thing the deploy does changes what the stand serves.
    fn writing(&mut self) {
        if self.reached == Reached::BeforeUpload {
            self.tell(Mark::Writing(&self.prior));
        }
        self.reached = Reached::Writing;
    }

    /// Every file is there - which a deploy of what the stand has already
    /// gets to without a write, and its restart is to be followed too.
    fn uploaded(&mut self) {
        if self.reached == Reached::BeforeUpload {
            self.tell(Mark::Writing(&self.prior));
        }
        self.reached = Reached::Uploaded;
        self.tell(Mark::Uploaded);
    }

    fn tell(&self, mark: Mark) {
        if let Some(keep) = &self.mark {
            keep(mark);
        }
    }
}

/// What a deploy works with beside its target: where its record goes, and how
/// its server is reached - this machine's history and a real connection,
/// except in a test.
pub struct Means<'a> {
    pub store: &'a history::Store,
    pub connect: &'a dyn Fn(&Resolved) -> Result<Session>,
}

/// How a target's server is reached outside a test.
pub fn dial(target: &Resolved) -> Result<Session> {
    remote::connect(&target.server, &target.credential)
}

/// How one target's deploy ended.
pub struct Shipped {
    /// The number it was recorded under; `None` when it could not be.
    pub id: Option<u64>,
    pub outcome: Outcome,
    pub result: Result<()>,
    /// What a failure left on the stand, when it left anything - for whoever
    /// is not about to change that.
    pub note: Option<String>,
}

/// Deploy one target, and do what follows a success.
pub fn deploy_one(target: &Resolved, shipment: &Shipment, options: &Options, after: After) -> Result<()> {
    let store = history::Store::open()?;
    let means = Means { store: &store, connect: &dial };
    let shipped = ship(target, shipment, options, &means);
    if let Err(err) = shipped.result {
        return Err(match shipped.note {
            // What went wrong first, and what it left on the stand under it.
            Some(note) => anyhow::anyhow!("{err:#}\n{note}"),
            None => err,
        });
    }
    // Only once it worked: offering to remember a target that just failed
    // would be saving a route nobody has driven.
    if after.offer && target.target.is_none() {
        offer_target(target)?;
    }
    if after.open {
        println!("Opening {}", target.address);
        crate::front::open_in_browser(&target.address)?;
    }
    Ok(())
}

/// Send one target its build: the frame, the work, and its record.
pub fn ship(target: &Resolved, shipment: &Shipment, options: &Options, means: &Means) -> Shipped {
    let (app, server) = (&target.app, &target.server);
    // The frame opens after the build on purpose: the build tool's raw output
    // streams above it, and the checklist below covers only our own phases.
    let heading = match (shipment.rollback_of, &target.target) {
        (Some(id), _) => format!("Rolling back {} to #{id}: {} → {}", label(target), app.name, server.name),
        (None, Some(name)) => format!("Deploying {name}: {} → {}", app.name, server.name),
        (None, None) => format!("Deploying {} → {}", app.name, server.name),
    };
    progress::intro(heading);
    if let Some(unchecked) = &target.unchecked {
        progress::warn(unchecked);
    }
    let connect = || (means.connect)(target);
    let at = crate::output::iso8601(SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs()).unwrap_or(0));
    let clock = Instant::now();
    let entry = Entry {
        store: means.store,
        target,
        shipment,
        held: options.held.clone(),
        at,
    };
    let begun = std::cell::RefCell::new(None);
    let mut report = Report {
        // In the history from here on, not only once it is over: Ctrl+C has
        // no "after", and a stand left half-way has to be known for one.
        mark: Some(Box::new(|mark| {
            let mut begun = begun.borrow_mut();
            match mark {
                Mark::Writing(prior) => *begun = entry.begin(prior).ok(),
                Mark::Uploaded => entry.note(&mut begun, |record| record.uploaded = true),
                Mark::Running(run) => entry.note(&mut begun, |record| record.running = Some(run.to_string())),
            }
        })),
        goes_back: shipment.rollback_of.is_some(),
        ..Report::default()
    };
    let result = deploy_over_ssh(target, shipment, options, &mut report, &connect);
    let outcome = match (&result, report.reached) {
        (Ok(_), _) => Outcome::Deployed,
        (Err(_), Reached::RolledBack) => Outcome::RolledBack,
        (Err(_), Reached::Writing | Reached::Uploaded | Reached::Refilling) => Outcome::Partial,
        (Err(_), Reached::BeforeUpload) => Outcome::Failed,
    };
    let id = entry.finish(begun.take(), &report, outcome, clock.elapsed(), result.as_ref().err());
    let number = id.map(|id| format!(" #{id}")).unwrap_or_default();
    let result = match result {
        Ok(files) => {
            let what = target.target.clone().unwrap_or_else(|| app.name.clone());
            let detail = match number.trim_start() {
                "" => format!("{files} files"),
                number => format!("{number} · {files} files"),
            };
            crate::journal::record("deploy", Some(&what), Some(&server.name), Some(&detail));
            progress::outro(format!("Deploy{number} of '{}' to '{}' finished", app.name, server.name));
            Ok(())
        }
        Err(err) => {
            // Closes the frame so the error prints on a clean line below it.
            progress::outro_error(format!("Deploy{number} of '{}' to '{}' failed", app.name, server.name));
            Err(err)
        }
    };
    let note = result
        .is_err()
        .then(|| {
            report
                .reached
                .note(&target.path, target.target.as_deref().unwrap_or(&app.name), report.running.is_some())
        })
        .flatten();
    Shipped { id, outcome, result, note }
}

/// Put a target's stand back on a backup taken before it was deployed to:
/// the files, the restart and the check, as a deploy that failed its check
/// does - only later, because what failed was another target of its group.
///
/// `data` is the copy of the stand's data to put back with them, when that
/// was asked for.
pub fn put_back(target: &Resolved, backup: &str, data: Option<Refill>, why: &str, means: &Means) -> PutBack {
    progress::intro(format!("Putting {} back: {why}", label(target)));
    let mut reached = Reached::Uploaded;
    let result = put_back_over_ssh(target, backup, data, means, &mut reached);
    let files = reached == Reached::RolledBack;
    match &result {
        Ok(_) => progress::outro(format!("{} is back on what it ran before", label(target))),
        Err(_) if files => progress::outro_error(format!("The files of {} are back, its restart failed", label(target))),
        Err(_) => progress::outro_error(format!("{} could not be put back", label(target))),
    }
    PutBack { files, result }
}

/// How putting a stand back on its backup ended.
pub struct PutBack {
    /// Whether the old files are in place - they can be with the restart
    /// failed after them.
    pub files: bool,
    /// How the stand answers now, or what failed.
    pub result: Result<String>,
}

fn put_back_over_ssh(target: &Resolved, backup: &str, data: Option<Refill>, means: &Means, reached: &mut Reached) -> Result<String> {
    let connect = || (means.connect)(target);
    let where_to = target.connection_label();
    let step = Step::start(format!("Connecting to {where_to} ..."));
    let mut session = connect()?;
    let dialect = remote::dialect(&session, &target.server);
    step.done(format!("Connected to {where_to}"));
    if let Some(refill) = &data {
        refill.make_ready(&mut session, dialect, target, &connect)?;
    }
    let after = roll_back(&mut session, dialect, target, backup, data.map(|refill| refill.copy), &connect, reached)?;
    // It stays, as the one a failed check rolled back to does - and counts
    // against what the stand keeps.
    crate::commands::backup::keep_only(&session, dialect, target);
    Ok(after)
}

/// A deploy's place in the history: begun when writing to the stand begins,
/// finished when it is known how that went.
///
/// Best-effort throughout: the deploy happens either way, and a record that
/// could not be written must not turn a deploy that went out into an error.
struct Entry<'a> {
    store: &'a history::Store,
    target: &'a Resolved,
    shipment: &'a Shipment<'a>,
    /// The backup taken for its group, which the stand goes back to if the
    /// group is stopped before it is through.
    held: Option<String>,
    at: String,
}

impl Entry<'_> {
    /// Write the record a deploy that is stopped here leaves behind, with its
    /// build: that is what tells a later rollback which files arrived.
    fn begin(&self, prior: &Prior) -> Result<history::Record> {
        let mut record = self.record(Outcome::Begun)?;
        (record.before, record.data_copy) = (prior.before.clone(), prior.data.clone());
        self.store.add(&mut record)?;
        Ok(record)
    }

    /// Add what has happened since to the record begun for it. Best-effort,
    /// like the record itself: a deploy does not fail over its own history.
    fn note(&self, begun: &mut Option<history::Record>, what: impl FnOnce(&mut history::Record)) {
        if let Some(record) = begun {
            what(record);
            let _ = self.store.amend(record);
        }
    }

    /// Say how it ended - over the record begun for it, or in one of its own
    /// when nothing was written. Returns its number.
    fn finish(&self, begun: Option<history::Record>, report: &Report, outcome: Outcome, took: Duration, error: Option<&anyhow::Error>) -> Option<u64> {
        let attempt = || -> Result<u64> {
            let mut record = self.record(outcome)?;
            record.millis = took.as_millis() as u64;
            record.error = error.map(|err| history::brief(&format!("{err:#}")));
            (record.before, record.data_copy) = (report.prior.before.clone(), report.prior.data.clone());
            record.data_from = report.data_from.clone();
            record.uploaded = outcome.wrote() && matches!(report.reached, Reached::Uploaded | Reached::Refilling);
            record.running = report.running.clone().filter(|_| outcome.wrote());
            record.restart = report.restart.clone();
            record.check = report.check.clone();
            match &begun {
                Some(begun) => {
                    (record.id, record.run) = (begun.id, begun.run);
                    self.store.amend(&record)?;
                }
                None => {
                    self.store.add(&mut record)?;
                }
            }
            // Housekeeping, so it may fail quietly: an extra build on disk until
            // the next deploy tidies up is no reason to warn about this one.
            if let Ok(records) = self.store.all() {
                let _ = self.store.prune_builds(&records);
            }
            Ok(record.id)
        };
        match attempt() {
            Ok(id) => Some(id),
            Err(err) => {
                progress::warn(&format!("this deploy was not recorded in the history: {err:#}"));
                None
            }
        }
    }

    /// The record as far as it is known before the end. The build is kept
    /// when it left files on the stand - what a later rollback sends again.
    fn record(&self, outcome: Outcome) -> Result<history::Record> {
        let (target, shipment) = (self.target, self.shipment);
        let artifact = shipment.artifact;
        let build = if outcome.wrote() {
            let digest = artifact.digest()?.to_string();
            self.store.keep_build(&digest, artifact.archive()?)?;
            Some(digest)
        } else {
            None
        };
        Ok(history::Record {
            id: 0,
            at: self.at.clone(),
            app: target.app.name.clone(),
            target: target.target.clone(),
            server: target.server.name.clone(),
            credential: target.credential.name.clone(),
            path: target.path.name.clone(),
            dir: target.path.dir.clone(),
            files: artifact.plan.files,
            bytes: artifact.plan.bytes,
            millis: 0,
            outcome,
            error: None,
            version: artifact.source.version.clone(),
            commit: artifact.source.commit.clone(),
            build_type: artifact.build_type.clone(),
            before: None,
            data_copy: None,
            data_from: None,
            uploaded: false,
            restart: None,
            check: None,
            running: None,
            restarts: Vec::new(),
            build,
            rollback_of: shipment.rollback_of,
            group: shipment.group.clone(),
            undone_by: None,
            run: shipment.run,
            held: self.held.clone(),
            put_back: None,
            maker: Some(history::Maker::this()),
        })
    }
}

/// Hand the deploy to a background supervisor, as `turnout deploy` again.
///
/// Everything a picker would ask is settled here, in the terminal, and passed
/// on by name: the background has nobody to ask. A named target travels as
/// its name; anything else as the app plus every field spelled out, so the
/// supervisor's deploy resolves to exactly this tuple and not to whatever the
/// binding says by the time it runs.
///
/// The stand's address travels too: a deploy that went out says so with a
/// notification that opens the stand.
fn in_background(targets: &[Resolved], flags: &[&str], preferred: bool) -> Result<()> {
    let first = &targets[0];
    let app = &first.app;
    // A background job belongs to one app - it is what `ps`, `logs` and
    // `stop` find it by.
    if let Some(other) = targets.iter().find(|target| target.app.name != app.name) {
        bail!(
            "'{}' and '{}' deploy different apps, and a background deploy belongs to one - detach them one at a time",
            label(first),
            label(other)
        );
    }
    let mut args = vec!["deploy".to_string()];
    for target in targets {
        args.extend(route_words(target, "deploy")?);
    }
    args.extend(flags.iter().map(|flag| flag.to_string()));
    let project = crate::utils::project_dir(Path::new(&app.path))?;
    crate::commands::jobs::detach(crate::commands::jobs::Detach {
        app: &app.name,
        command: "deploy",
        dir: &project,
        env: &[],
        label: &format!("Deploying {}", app.name),
        ready: false,
        own: None,
        open: false,
        itself: true,
        program: args,
        link: Some(first.address.clone()),
        preferred,
        party: None,
    })
}

/// How a background run of `command` names this route, so that it resolves
/// to exactly this tuple and not to whatever the binding says by the time it
/// runs: a named target as its name, anything else as the app with every
/// field spelled out.
pub(crate) fn route_words(target: &Resolved, command: &str) -> Result<Vec<String>> {
    let app = &target.app;
    if let Some(name) = &target.target {
        let mut words = vec![name.clone()];
        // A build type other than the target's own came from `--build-type`,
        // and travels with it; empty asks for the default build.
        let own = store::load_targets()?.into_iter().find(|t| &t.name == name).and_then(|t| t.build_type);
        if own != target.build_type {
            words.extend(["--build-type".to_string(), target.build_type.clone().unwrap_or_default()]);
        }
        return Ok(words);
    }
    // `deploy NAME` reads NAME as a target first, so an app that shares
    // its name with some target cannot be passed by name at all.
    if store::load_targets()?.iter().any(|t| t.name == app.name) {
        bail!(
            "a target is also named '{0}', so the background {command} cannot name the app - name a target instead, or stay in the foreground",
            app.name
        );
    }
    let mut words = vec![
        app.name.clone(),
        "--server".into(),
        target.server.name.clone(),
        "--credential".into(),
        target.credential.name.clone(),
        "--path".into(),
        target.path.name.clone(),
    ];
    if let Some(kind) = &target.build_type {
        words.extend(["--build-type".to_string(), kind.clone()]);
    }
    Ok(words)
}

/// The deploy switches, spelled the way the CLI reads them.
pub(crate) fn flags_for(flags: &DeployFlags) -> Vec<&'static str> {
    [
        (flags.no_build, "--no-build"),
        (flags.backup, "--backup"),
        (flags.clear, "--clear"),
        (flags.no_archive, "--no-archive"),
        (flags.no_before, "--no-before"),
    ]
    .into_iter()
    .filter_map(|(on, flag)| on.then_some(flag))
    .collect()
}

/// Offer to save an unnamed tuple as a target, so the next deploy is one word.
///
/// Best-effort: the deploy already succeeded, and failing to write the catalog
/// must not turn a finished deploy into an error. It says so and moves on.
fn offer_target(target: &Resolved) -> Result<()> {
    let route = crate::commands::target::Route {
        app: &target.app.name,
        server: &target.server.name,
        credential: &target.credential.name,
        path: &target.path.name,
        build_type: target.build_type.as_deref(),
    };
    match crate::commands::target::offer_to_save(&route) {
        Ok(Some(name)) => {
            println!("Saved as target '{name}' - next time: `turnout deploy {name}`.");
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(err) => {
            progress::warn(&format!("could not save the target: {err:#}"));
            Ok(())
        }
    }
}

/// How a deploy treats the stand.
#[derive(Default)]
pub struct Options {
    pub backup: bool,
    pub clear: bool,
    pub no_archive: bool,
    /// Write without running the path's command first.
    pub no_before: bool,
    /// A backup of the stand somebody took for this deploy already, and
    /// looks after: the deploy rolls back to it when its check fails, takes
    /// none of its own, and leaves it where it is.
    pub held: Option<String>,
}

/// Why a backup is taken, which decides what becomes of it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kept {
    /// Asked for with `--backup`: it stays.
    Asked,
    /// Taken only so a failed check has something to roll back to: removed
    /// once the check passes, or every checked deploy would leave an archive
    /// behind until the disk is full.
    ForRollback,
    /// Taken before the deploy for the whole group it goes out with
    /// ([`Options::held`]): whoever took it says when it goes.
    Held,
}

/// Every phase that talks to the server, in checklist order.
///
/// `report` is written as the deploy passes each point of no return, so the
/// caller can describe the state a failure left behind, and keeps what the
/// restart and the check said. `connect` opens the session, and opens it
/// again if it drops while the restart runs.
fn deploy_over_ssh(target: &Resolved, shipment: &Shipment, options: &Options, report: &mut Report, connect: &dyn Fn() -> Result<Session>) -> Result<u64> {
    let (server, path) = (&target.server, &target.path);
    let where_to = target.connection_label();
    let step = Step::start(format!("Connecting to {where_to} ..."));
    let mut session = connect()?;
    // Asked once, before any command is built: everything below is phrased in
    // the dialect this answers with. Under the same step - it is a round trip
    // on a first contact, and a silent one would look like a hang.
    step.update("Detecting the server shell ...");
    let dialect = remote::dialect(&session, server);
    step.done(format!("Connected to {where_to}"));
    remote::check_quotable(dialect, &[&path.dir])?;
    if let Some(copy) = &shipment.data
        && !remote::list_backups(&session, dialect, &path.dir)?.data.contains(copy)
    {
        bail!(
            "the copy of the data {copy} is no longer in {} - without --with-data the files alone go back",
            remote::backups_dir(&path.dir)
        );
    }

    let kept = if options.held.is_some() {
        Some(Kept::Held)
    } else if options.backup {
        Some(Kept::Asked)
    } else {
        target.health.as_ref().map(|_| Kept::ForRollback)
    };
    let backup = match kept {
        Some(Kept::Held) => options.held.clone(),
        Some(kept) => back_up(&session, dialect, &path.dir, kept)?,
        None => None,
    };
    if kept == Some(Kept::Asked) && backup.is_some() {
        crate::commands::backup::keep_only(&session, dialect, target);
    }

    // Last of all that comes before the first write: what people put into the
    // stand after the copy is in no copy.
    if let Some(command) = &path.before
        && let Err(err) = copy_data(&mut session, dialect, target, command, options, backup.as_deref(), connect, report)
    {
        refresh(&mut session, connect);
        if kept == Some(Kept::ForRollback)
            && let Some(name) = &backup
        {
            let _ = remote::remove_backup(&session, dialect, &path.dir, name);
        }
        return Err(err);
    }

    let files = match write_build(&session, dialect, shipment, path, options, report) {
        Ok(files) => files,
        Err(err) => {
            // A write the network tore leaves a session that can do nothing
            // more - not take away what it left, not roll back - while the
            // stand is often there again at once. Up to v1.2 everything
            // below ran on the dead one and failed: the half archive stayed
            // in the served directory, the backup for a rollback stayed, and
            // a checked deploy was not rolled back.
            refresh(&mut session, connect);
            // What arrived of the archive is no use to anyone, and a web
            // server would hand it out. Best-effort: there may be none.
            let _ = remote::exec(&session, &dialect.remove_file(&remote::join_remote(&path.dir, UPLOAD_ARCHIVE)));
            if report.reached == Reached::BeforeUpload {
                // The stand is as it was. A backup taken only to roll back to
                // guards nothing now, and left here it would be one more archive
                // for every deploy that fails this early.
                if kept == Some(Kept::ForRollback)
                    && let Some(name) = &backup
                {
                    let _ = remote::remove_backup(&session, dialect, &path.dir, name);
                }
                if let Some(copy) = report.prior.data.take() {
                    let _ = stand_data::remove(&session, dialect, target, &copy);
                }
                return Err(err);
            }
            // Writing had begun: the stand holds part of this build, and that
            // is a failed deploy of the same kind as a restart that did not
            // finish - rolled back when there is a check and a backup, recorded
            // as partial when there is not.
            return match (&target.health, backup) {
                (Some(_), Some(name)) => fail_and_roll_back(format!("{err:#}"), &mut session, dialect, target, &name, connect, report),
                _ => Err(err),
            };
        }
    };
    report.uploaded();

    let refilled = match &shipment.data {
        Some(copy) => {
            report.reached = Reached::Refilling;
            stand_data::put_back(&mut session, dialect, target, copy, connect).map(|()| {
                report.reached = Reached::Uploaded;
                report.data_from = Some(copy.clone());
            })
        }
        None => Ok(()),
    };
    let restarted = match &path.restart {
        // Started on half of its data, a service does more harm than one that
        // is still running what it had.
        _ if refilled.is_err() => refilled,
        Some(restart) => {
            let result = run_restart(&mut session, dialect, target, restart, connect, &mut |run| report.tell(Mark::Running(run)));
            report.restart = Some(history::Restart::new(restart, &result));
            report.running = result.as_ref().err().and_then(left_running);
            result.map(|_| ())
        }
        None => Ok(()),
    };
    let Some(check) = &target.health else {
        restarted?;
        prune_data(&session, dialect, target, report);
        return Ok(files);
    };
    // A check is the owner's word for "this works"; a restart that failed is
    // as much a failed deploy as a check that does not pass.
    let verdict = match restarted {
        Ok(()) => {
            let (answer, verdict) = ask_health(check, target, &session, dialect);
            report.check = Some(answer);
            verdict
        }
        Err(err) => Err(format!("{err:#}")),
    };
    match (verdict, backup) {
        (Ok(()), Some(name)) if kept == Some(Kept::ForRollback) => {
            // Best-effort: the deploy is through, and a leftover archive is
            // the next deploy's to tidy, not a reason to fail this one.
            if let Err(err) = remote::remove_backup(&session, dialect, &path.dir, &name) {
                progress::warn(&format!("could not remove the rollback backup {name}: {err:#}"));
            }
            prune_data(&session, dialect, target, report);
            Ok(files)
        }
        (Ok(()), _) => {
            prune_data(&session, dialect, target, report);
            Ok(files)
        }
        (Err(why), None) => bail!("{why} - and this was the first deploy to {}, so there is nothing to roll back to", path.dir),
        (Err(why), Some(name)) => fail_and_roll_back(why, &mut session, dialect, target, &name, connect, report),
    }
}

/// Run the path's command before the deploy writes, and keep what it said and
/// left for the record.
#[allow(clippy::too_many_arguments)]
fn copy_data(
    session: &mut Session,
    dialect: Dialect,
    target: &Resolved,
    command: &str,
    options: &Options,
    archive: Option<&str>,
    connect: &dyn Fn() -> Result<Session>,
    report: &mut Report,
) -> Result<()> {
    let dir = &target.path.dir;
    if options.no_before {
        progress::warn(&format!("--no-before: `{command}` does not run, and the data is not copied"));
        return Ok(());
    }
    if !remote::dir_exists(session, dialect, dir) {
        progress::info(&format!("{dir} is not there yet: a first deploy has nothing for `{command}` to run before"));
        return Ok(());
    }
    let taken = stand_data::take(session, dialect, target, command, archive, connect);
    let said = taken.as_ref().map(|taken| taken.output.clone()).map_err(|err| anyhow::anyhow!("{err:#}"));
    report.prior.before = Some(history::Restart::new(command, &said));
    match taken {
        Ok(taken) => {
            report.prior.data = taken.copy;
            Ok(())
        }
        Err(err) => Err(err.context(format!(
            "the command before the deploy did not go through, and nothing was written to {dir} - `--no-before` deploys without it"
        ))),
    }
}

/// Let the copy this deploy took push out the oldest, as a backup does.
fn prune_data(session: &Session, dialect: Dialect, target: &Resolved, report: &Report) {
    if report.prior.data.is_some() {
        crate::commands::backup::keep_only(session, dialect, target);
    }
}

/// The archive a deploy sends lands here for a moment, inside the deploy
/// directory - a dotfile, so a web server serving it does not hand it out.
const UPLOAD_ARCHIVE: &str = ".turnout-upload.tar.gz";

/// Put a new session in the place of one the network tore, when a new one
/// opens; otherwise leave it, and let what comes next say why it fails.
///
/// Asked of the session itself as well as of its state: a reset can reach
/// the transport a moment after the error it caused reached the caller.
fn refresh(session: &mut Session, connect: &dyn Fn() -> Result<Session>) {
    if (session.is_closed() || session.exec("echo ok").is_err())
        && let Ok(fresh) = connect()
    {
        *session = fresh;
    }
}

/// Clear the deploy directory when asked, send the build - the files the
/// stand does not have yet, when it can say which - and take away the files
/// the newer builds added: every write a deploy makes to the stand. Returns
/// how many files the build has, all of which the stand now holds.
///
/// `report` moves to [`Reached::Writing`] *before* the first of them, not
/// after the last. Up to v0.26 it moved once the upload had returned, so an
/// upload that died half-way - `tar` on a full disk, SFTP dropped after half
/// the files - was recorded as having written nothing: no rollback ran
/// although a backup had just been taken for one, and the history passed the
/// deploy over while its files were on the stand.
fn write_build(session: &Session, dialect: Dialect, shipment: &Shipment, path: &crate::model::Path, options: &Options, report: &mut Report) -> Result<u64> {
    let artifact = shipment.artifact;
    let mut kept_mode = None;
    // The env file is not the build's, and is written again below: taken away
    // by `--clear` and made anew, it would lose the mode its owner gave it.
    let env = shipment.env.as_ref().and_then(|env| beneath(&path.dir, &env.file));
    let load = match compare_with_stand(session, dialect, &path.dir, &artifact.plan, options.clear, env.as_deref()) {
        Some(diff) => {
            if options.clear {
                let extra: Vec<&str> = diff.extra.iter().map(String::as_str).collect();
                remove_extra(session, dialect, &path.dir, &artifact.plan, &extra, report)?;
            }
            let send: std::collections::BTreeSet<&str> = diff.added.iter().chain(&diff.updated).map(String::as_str).collect();
            Load::Part(artifact.plan.only(&send))
        }
        None => {
            if options.clear {
                // The env file goes with the rest when the whole directory is
                // emptied - no comparison to take it out by name. Its mode is
                // read first and given back once it is written again: its
                // owner may have opened it to the service's own account.
                kept_mode = shipment
                    .env
                    .as_ref()
                    .filter(|env| dialect == Dialect::Posix && beneath(&path.dir, &env.file).is_some())
                    .and_then(|env| session.mode(&env.file).ok().flatten());
                let step = Step::start(format!("Clearing {} ...", path.dir));
                // Emptying the directory is itself a change to the stand: failing in
                // it or after it leaves the stand serving less than it did.
                report.writing();
                let left = remote::clear_dir(session, dialect, &path.dir)?;
                step.done(format!("Cleared {}", path.dir));
                // What would not go stays beside the build, as a restore leaves it:
                // stopping here would leave the stand serving half a directory.
                if !left.is_empty() {
                    progress::warn(&remote::not_removed_note(&path.dir, &left, "the build's"));
                }
            }
            Load::Whole(artifact)
        }
    };

    // Nothing to send is a stand that has the build already. Otherwise, when
    // the archive route does not apply - the caller opted out, too few files
    // to be worth packing, no tar on the server - the files go one by one.
    if load.plan().files > 0 && archive_upload(session, dialect, &path.dir, &load, options.no_archive, report)?.is_none() {
        upload(session, &path.dir, load.plan(), report)?;
    }
    let files = artifact.plan.files;

    if !shipment.remove.is_empty() {
        let count = shipment.remove.len();
        let plural = if count == 1 { "" } else { "s" };
        let step = Step::start(format!("Removing {count} file{plural} the newer builds added ..."));
        let paths: Vec<String> = shipment.remove.iter().map(|file| remote::join_remote(&path.dir, file)).collect();
        remote::remove_paths(session, dialect, &paths)?;
        step.done(format!("Removed {count} file{plural} the newer builds added"));
    }
    if let Some(env) = &shipment.env {
        report.writing();
        write_env(session, dialect, env, kept_mode)?;
    }
    Ok(files)
}

/// What goes over the wire: the whole build, or the part of it the stand
/// does not have yet.
enum Load<'a> {
    Whole(&'a Artifact),
    Part(Plan),
}

impl Load<'_> {
    fn plan(&self) -> &Plan {
        match self {
            Load::Whole(artifact) => &artifact.plan,
            Load::Part(plan) => plan,
        }
    }

    /// The archive of what goes: the build's own, packed once for every
    /// target and kept for a rollback, or one of just the part.
    fn archive(&self) -> Result<std::borrow::Cow<'_, [u8]>> {
        match self {
            Load::Whole(artifact) => artifact.archive().map(std::borrow::Cow::Borrowed),
            Load::Part(plan) => artifact::pack(plan).map(std::borrow::Cow::Owned),
        }
    }
}

/// What the stand has of the build, when it can say: the files to send are
/// the new and the changed ones, and nothing else (ADR 0037).
///
/// `None` sends the whole build, as every deploy did up to v1.2: on a first
/// deploy, which has nothing to compare with; when the server cannot list
/// the directory; and when it has nothing to hash with - a same-size edit
/// would then read as unchanged, and a deploy must never leave a changed
/// file behind because it looked the same from outside.
fn compare_with_stand(session: &Session, dialect: Dialect, dir: &str, plan: &Plan, clear: bool, env: Option<&str>) -> Option<crate::manifest::Diff> {
    let step = Step::start(format!("Comparing {} files with {dir} ...", plan.files));
    let diff = match crate::manifest::diff(session, dialect, dir, plan, clear, env) {
        Ok(diff) => diff,
        Err(err) => {
            step.clear();
            progress::warn(&format!("could not compare the build with {dir} ({err:#}) - sending all of it"));
            return None;
        }
    };
    if diff.first {
        step.clear();
        return None;
    }
    if diff.compared == crate::manifest::Compared::Size {
        step.clear();
        progress::warn("the server has no sha256sum or shasum to tell changed files from unchanged ones - sending the whole build");
        return None;
    }
    let send = diff.added.len() + diff.updated.len();
    step.done(match send {
        0 => format!("The stand has every one of the {} files already", plan.files),
        _ => format!(
            "{send} of {} files to send: {} changed, {} new",
            plan.files,
            diff.updated.len(),
            diff.added.len()
        ),
    });
    Some(diff)
}

/// `file` relative to `dir`, written with `/` the way a listing writes it -
/// when it is under `dir` at all.
pub(crate) fn beneath(dir: &str, file: &str) -> Option<String> {
    let dir = dir.replace('\\', "/");
    let file = file.replace('\\', "/");
    file.strip_prefix(&format!("{}/", dir.trim_end_matches('/'))).map(str::to_string)
}

/// `--clear` with a comparison: remove each file on the stand the build does
/// not have, by its name, and the directories that leaves empty - before the
/// build goes, so a file of the build can take the place of a directory.
///
/// The same end as emptying the directory and sending everything, without
/// sending everything: the stand holds the build and nothing else.
fn remove_extra(session: &Session, dialect: Dialect, dir: &str, plan: &Plan, extra: &[&str], report: &mut Report) -> Result<()> {
    if extra.is_empty() {
        return Ok(());
    }
    let count = extra.len();
    let plural = if count == 1 { "" } else { "s" };
    let step = Step::start(format!("Removing {count} file{plural} the build does not have ..."));
    report.writing();
    let paths: Vec<String> = extra.iter().map(|file| remote_path(dir, file)).collect();
    // What would not go stays beside the build, as when the directory is
    // emptied: stopping here would leave the stand serving half of it.
    let left = remote::remove_listing_the_rest(session, dialect, &paths)?;
    // Every directory a removed file sat in, deepest first, unless the
    // build has it: those stay whatever is in them.
    let mut emptied = std::collections::BTreeSet::new();
    for file in extra {
        let mut relative = *file;
        while let Some((parent, _)) = relative.rsplit_once('/') {
            if !plan.dirs.iter().any(|dir| dir == parent) {
                emptied.insert(parent);
            }
            relative = parent;
        }
    }
    let mut emptied: Vec<&str> = emptied.into_iter().collect();
    emptied.sort_by_key(|dir| std::cmp::Reverse(dir.matches('/').count()));
    let dirs: Vec<String> = emptied.iter().map(|relative| remote_path(dir, relative)).collect();
    remote::remove_empty_dirs(session, dialect, &dirs)?;
    let removed = count - left.len();
    let plural = if removed == 1 { "" } else { "s" };
    step.done(format!("Removed {removed} file{plural} the build does not have"));
    if !left.is_empty() {
        progress::warn(&remote::not_removed_note(dir, &left, "the build's"));
    }
    Ok(())
}

/// Write the stand's env file: after the build is in place - `--clear` would
/// take it with the rest - and before the restart that reads it.
///
/// A file that is new is made private before a value is in it: only the
/// account that deploys reads it. One that is already there keeps the
/// permissions it has - whoever opened it to the service's own account did
/// so on purpose, and SFTP writes into the file rather than replacing it.
/// One `--clear` took away with the whole directory gets back the mode it
/// had (`kept_mode`). On Windows the file inherits its directory's ACL, as
/// every file of the deploy does.
fn write_env(session: &Session, dialect: Dialect, env: &StandEnv, kept_mode: Option<u32>) -> Result<()> {
    let step = Step::start(format!("Writing {} ...", env.file));
    remote::check_quotable(dialect, &[&env.file])?;
    if let Some(at) = env.file.rfind(['/', '\\']).filter(|at| *at > 0) {
        session
            .mkdir_all(&env.file[..at])
            .with_context(|| format!("cannot create the directory of {}", env.file))?;
    }
    if let Some(command) = dialect.born_private(&env.file) {
        remote::exec(session, &command).with_context(|| format!("cannot create {} on the server", env.file))?;
    }
    session
        .upload_bytes(env.text.as_bytes(), &env.file, |_| {})
        .with_context(|| format!("cannot write {}", env.file))?;
    if let Some(mode) = kept_mode {
        session.set_mode(&env.file, mode)?;
    }
    let plural = if env.count == 1 { "" } else { "s" };
    step.done(format!("Wrote {} variable{plural} to {}", env.count, env.file));
    Ok(())
}

/// Fail a deploy for `why` after putting the stand back on `backup`, saying
/// how it answers there.
fn fail_and_roll_back(
    why: String,
    session: &mut Session,
    dialect: Dialect,
    target: &Resolved,
    backup: &str,
    connect: &dyn Fn() -> Result<Session>,
    report: &mut Report,
) -> Result<u64> {
    progress::warn(&why);
    // A deploy that put the data back from a copy takes that back as well: to
    // the copy it made of the data just before. One that only sent a build
    // leaves the data alone, whatever that build did to it on its way up, and
    // says where the copy is.
    let replaced = report.reached == Reached::Refilling || report.data_from.is_some();
    let (refill, left) = match &report.prior.data {
        Some(own) if replaced => (Some(own.as_str()), None),
        Some(own) if report.reached == Reached::Uploaded => (
            None,
            Some(stand_data::left_as_is(target, own, if report.goes_back { "older" } else { "newer" })),
        ),
        None if replaced => (
            None,
            Some("the data stays as this rollback put it back: --no-before left no copy of what was there".to_string()),
        ),
        _ => (None, None),
    };
    let after = roll_back(session, dialect, target, backup, refill, connect, &mut report.reached).with_context(|| {
        format!(
            "{why}, and rolling back to {backup} failed too - the stand is in between; the backup is in {}",
            remote::backups_dir(&target.path.dir)
        )
    })?;
    // The archive the stand went back to stays, as any kept backup does - and
    // counts against what the stand keeps.
    crate::commands::backup::keep_only(session, dialect, target);
    let left = left.map(|left| format!("\n{left}")).unwrap_or_default();
    bail!("{why} - rolled back to {backup}: {after}{left}")
}

/// Take the backup a deploy needs, or say why there is none.
pub(crate) fn back_up(session: &Session, dialect: Dialect, dir: &str, kept: Kept) -> Result<Option<String>> {
    if !remote::dir_exists(session, dialect, dir) {
        // A first deploy: nothing there to keep, and tar would fail on a
        // directory that does not exist.
        if kept == Kept::Asked {
            progress::warn(&format!("nothing to back up yet - {dir} is not there; the deploy creates it"));
        }
        return Ok(None);
    }
    let step = Step::start(format!("Backing up {dir} ..."));
    let name = remote::run_backup(session, dialect, dir)?;
    let name = name.trim().to_string();
    match kept {
        Kept::Asked => step.done(format!("Backup {name} created in {}", remote::backups_dir(dir))),
        Kept::ForRollback => step.done(format!("Backup {name} kept for a rollback until the check passes")),
        Kept::Held => step.done(format!("Backup {name} of {dir} kept until the whole group is through")),
    }
    Ok(Some(name))
}

/// Ask the stand whether it works until it does or the check's wait runs out:
/// its answer for the record, and the sentence that says a failed check.
pub fn ask_health(check: &HealthCheck, target: &Resolved, session: &Session, dialect: Dialect) -> (history::Check, Result<(), String>) {
    let asked = check.describe(&target.address);
    let step = Step::start(format!("Checking {asked} ..."));
    match wait_healthy(check, target, session, dialect, |answer| step.update(format!("Checking {asked} - {answer}"))) {
        Ok(answer) => {
            step.done(format!("Healthy: {asked} - {answer}"));
            (history::Check { ok: true, answer }, Ok(()))
        }
        Err(last) => {
            step.clear();
            let failed = format!("the health check failed: {asked} {last} after {}s of asking", check.wait().as_secs());
            (history::Check { ok: false, answer: last }, Err(failed))
        }
    }
}

/// The run `err` says was left going on the server.
pub fn left_running(err: &anyhow::Error) -> Option<String> {
    err.downcast_ref::<crate::detached::LeftRunning>().map(|left| left.run.clone())
}

/// Run the path's post-write command, with its newest line beside the
/// spinner; returns what it printed. `started` hears the name of its run on
/// the server.
pub fn run_restart(
    session: &mut Session,
    dialect: Dialect,
    target: &Resolved,
    restart: &str,
    connect: &dyn Fn() -> Result<Session>,
    started: &mut dyn FnMut(&str),
) -> Result<String> {
    let step = Step::start(format!("Running: {restart}"));
    let output = remote::restart(session, dialect, &target.path, restart, target.stand_port, connect, |news| match news {
        News::Started(run) => started(run),
        News::Line(line) => step.update(format!("Running: {restart} · {line}")),
    });
    finish_restart(step, restart, output)
}

/// Close the step of a restart, and print what the command said.
pub fn finish_restart(step: Step, restart: &str, output: Result<String>) -> Result<String> {
    let output = match output {
        Ok(output) => output,
        Err(err) => {
            step.clear();
            return Err(err);
        }
    };
    step.done(format!("Restarted: {restart}"));
    if !output.trim().is_empty() {
        progress::info(output.trim_end());
    }
    Ok(output)
}

/// Put the stand back on `backup` and ask it again; says how it answers.
///
/// The second ask is what tells the two failures apart: a stand that works
/// on the old files was broken by this deploy, and one that does not was
/// broken before it.
///
/// `reached` moves to rolled back as soon as the old files are in place: a
/// restart that then fails again leaves the stand on the old files, not on
/// this deploy's, and the record must not say otherwise.
fn roll_back(
    session: &mut Session,
    dialect: Dialect,
    target: &Resolved,
    backup: &str,
    data: Option<&str>,
    connect: &dyn Fn() -> Result<Session>,
    reached: &mut Reached,
) -> Result<String> {
    let path = &target.path;
    let step = Step::start(format!("Rolling back to {backup} ..."));
    let left = remote::restore_backup(session, dialect, &path.dir, backup)?;
    *reached = Reached::RolledBack;
    step.done(format!("Rolled back {} to {backup}", path.dir));
    if !left.is_empty() {
        progress::warn(&remote::not_removed_note(&path.dir, &left, "the backup's"));
    }
    if let Some(copy) = data {
        stand_data::put_back(session, dialect, target, copy, connect)?;
    }
    if let Some(restart) = &path.restart {
        run_restart(session, dialect, target, restart, connect, &mut |_| {})?;
    }
    let Some(check) = &target.health else {
        return Ok("restored".to_string());
    };
    let step = Step::start(format!("Checking {} again ...", check.describe(&target.address)));
    Ok(match wait_healthy(check, target, session, dialect, |_| {}) {
        Ok(answer) => {
            step.done(format!("Healthy again: {} - {answer}", check.describe(&target.address)));
            format!("the stand works again ({answer})")
        }
        Err(last) => {
            step.clear();
            format!("and it still fails the check ({last}) - the cause is not only in this deploy")
        }
    })
}

/// Between two asks of a health check.
const HEALTH_EVERY: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(2) };

/// Ask the stand until it says it works or the check's wait runs out. Ok
/// carries the answer that passed, Err the last one that did not. At least
/// one ask, whatever the wait.
fn wait_healthy(check: &HealthCheck, target: &Resolved, remote: &impl Remote, dialect: Dialect, mut heard: impl FnMut(&str)) -> Result<String, String> {
    let started = Instant::now();
    loop {
        let answer = match &check.probe {
            Probe::Url(url) => crate::health::ask(&crate::model::health_url(url, &target.address), target.server.accept_invalid_certs),
            Probe::Command(command) => match remote.exec_bytes(&dialect.run_in(&target.path.dir, &remote::on_stand(dialect, target.stand_port, command))) {
                Ok(_) => Ok("exit 0".to_string()),
                Err(err) => Err(last_words(&format!("{err:#}"))),
            },
        };
        match answer {
            Ok(answer) => return Ok(answer),
            Err(last) if started.elapsed() + HEALTH_EVERY > check.wait() => return Err(last),
            Err(last) => {
                heard(&last);
                std::thread::sleep(HEALTH_EVERY);
            }
        }
    }
}

/// The part of a failed command's error worth repeating: from its exit code
/// on, without the command line it already quoted.
fn last_words(error: &str) -> String {
    match error.split_once("exited with ") {
        // A command that failed in silence leaves `1:` with nothing after it.
        Some((_, rest)) => format!("exited with {}", rest.trim().trim_end_matches(':')),
        None => error.to_string(),
    }
}

/// One target's comparison, as `--diff --json` prints it.
#[derive(Serialize)]
struct Compared {
    target: String,
    server: String,
    dir: String,
    #[serde(flatten)]
    diff: crate::manifest::Diff,
    /// The env file the deploy writes there; `null` for a target without one.
    env_file: Option<crate::envset::FileDiff>,
}

/// What the deploy changes in the target's env file, asked of the stand.
fn env_file_diff(session: &Session, env: Option<&StandEnv>) -> Result<Option<crate::envset::FileDiff>> {
    env.map(|env| crate::envset::FileDiff::new(&env.file, &env.text, session.read_text(&env.file)?.as_deref()))
        .transpose()
}

/// The line `--diff` says of the env file.
fn env_file_line(diff: &crate::envset::FileDiff, count: usize) -> String {
    let variables = format!("{count} variable{}", if count == 1 { "" } else { "s" });
    match diff.state {
        FileState::Same => format!("env file {}: has the {variables} of `turnout env`", diff.file),
        FileState::Missing => format!("env file {}: not there yet, written with {variables}", diff.file),
        FileState::Differs => format!("env file {}: {}", diff.file, diff.changes()),
    }
}

/// `--diff`: compare the build with every target, write nothing.
pub(crate) fn compare_all(targets: &[Resolved], artifacts: &[Artifact], clear: bool, json: bool) -> Result<()> {
    let mut all = Vec::new();
    for target in targets {
        let artifact = artifact_for(artifacts, target);
        let path = &target.path;
        let env = stand_env(target)?;
        let apart = env.as_ref().and_then(|env| beneath(&path.dir, &env.file));
        if json {
            let session = remote::connect(&target.server, &target.credential)?;
            let dialect = remote::dialect(&session, &target.server);
            remote::check_quotable(dialect, &[&path.dir])?;
            all.push(Compared {
                target: label(target),
                server: target.server.name.clone(),
                dir: path.dir.clone(),
                diff: crate::manifest::diff(&session, dialect, &path.dir, &artifact.plan, clear, apart.as_deref())?,
                env_file: env_file_diff(&session, env.as_ref())?,
            });
            continue;
        }
        progress::intro(format!("Comparing {}: {} → {}", label(target), target.app.name, target.server.name));
        let where_to = target.connection_label();
        let step = Step::start(format!("Connecting to {where_to} ..."));
        let session = remote::connect(&target.server, &target.credential)?;
        let dialect = remote::dialect(&session, &target.server);
        step.done(format!("Connected to {where_to}"));
        remote::check_quotable(dialect, &[&path.dir])?;
        let step = Step::start(format!("Comparing {} files with {} ...", artifact.plan.files, path.dir));
        let diff = crate::manifest::diff(&session, dialect, &path.dir, &artifact.plan, clear, apart.as_deref())?;
        let env_diff = env_file_diff(&session, env.as_ref())?;
        step.done(format!("Compared {} files with {}", artifact.plan.files, path.dir));
        for line in diff.lines() {
            progress::info(&line);
        }
        if let (Some(diff), Some(env)) = (&env_diff, &env) {
            progress::info(&env_file_line(diff, env.count));
        }
        progress::outro(if diff.changes() || env_diff.is_some_and(|diff| diff.state != FileState::Same) {
            "Nothing was written - deploy without --diff to make these changes"
        } else {
            "Nothing was written - the stand already has this build"
        });
    }
    if json {
        println!("{}", crate::output::json(&all)?);
    }
    Ok(())
}

/// Pack the tree, send one file, unpack it on the server.
///
/// Returns `None` when this route does not apply and the caller should fall
/// back to sending files one at a time. A dist directory is usually thousands
/// of small files, and SFTP pays a round trip per file; one archive turns that
/// into a single stream plus one `tar` invocation.
///
/// The archive lands in a temporary file and is deleted afterwards, including
/// when the upload or the unpacking fails - a stray multi-megabyte tarball
/// next to the site is its own kind of bug. Up to v0.26 an upload that failed
/// part-way left it there.
fn archive_upload(session: &Session, dialect: Dialect, remote_root: &str, load: &Load, no_archive: bool, report: &mut Report) -> Result<Option<u64>> {
    let plan = load.plan();
    if !artifact::should_archive(plan.files, no_archive) {
        return Ok(None);
    }

    // The tar probe, the packing and the remote mkdir are one visible phase:
    // each is a wait with no output of its own, and three blinking lines would
    // say less than one.
    let step = Step::start(format!("Packing {} files ...", plan.files));
    if !remote_has_tar(session) {
        step.clear();
        // Not an error: the deploy still works, just the slower way.
        progress::warn(&format!("{} - uploading file by file", no_tar_note(dialect)));
        return Ok(None);
    }
    let archive = load.archive()?;
    let archive = archive.as_ref();

    let remote_root = remote_root.trim_end_matches(['/', '\\']);
    // Inside the deploy directory, which is the one place we know is writable:
    // uploading works there by definition. Beside it would mean writing to the
    // parent - typically /var/www, owned by root - and that is exactly the
    // permission wall backups run into (see `remote::permission_hint`).
    //
    // A dotfile, so a web server serving this directory does not hand it out,
    // and it is removed as soon as it is unpacked.
    let remote_archive = remote::join_remote(remote_root, UPLOAD_ARCHIVE);

    // The archive goes inside the deploy directory, so it has to exist first -
    // on a first deploy it does not.
    remote::exec(session, &dialect.mkdir_p(remote_root))?;
    step.done(format!("Packed {} files → {}", plan.files, human_bytes(archive.len() as u64)));

    let sent = archive.len() as u64;
    let transfer = Transfer::start(1, sent);
    // Chunked so the bar earns its keep: crediting every byte after the fact
    // would leave it at zero for exactly as long as the upload takes.
    if let Err(err) = session.upload_bytes(archive, &remote_archive, |chunk| transfer.advance(chunk)) {
        // Best-effort, as below: what arrived of the archive is no use to
        // anyone, and would outlive the error message.
        let _ = remote::exec(session, &dialect.remove_file(&remote_archive));
        return Err(err).with_context(|| format!("cannot upload the archive to {remote_archive}"));
    }
    let elapsed = transfer.elapsed();
    transfer.done(format!(
        "Uploaded {} in {} · {}",
        human_bytes(sent),
        human_duration(elapsed),
        rate(sent, elapsed)
    ));

    let step = Step::start("Unpacking on the server ...".to_string());
    // The first write to what the stand serves: `tar` that stops half-way
    // leaves part of this build next to part of the last one.
    report.writing();
    let unpack = remote::exec(
        session,
        &dialect.and_then(&dialect.untar(&remote_archive, remote_root), &dialect.remove_file(&remote_archive)),
    );
    if let Err(err) = unpack {
        // Best-effort: the unpacking already failed, and a leftover archive
        // would outlive the error message.
        let _ = remote::exec(session, &dialect.remove_file(&remote_archive));
        step.clear();
        return Err(err).context("cannot unpack the archive on the server");
    }
    step.done(format!("Unpacked {} files into {}", plan.files, remote_root));
    Ok(Some(plan.files))
}

/// Whether the server can unpack what we would send.
///
/// Probed rather than assumed: `tar` is missing often enough on minimal
/// containers, and finding out mid-deploy would leave an archive behind and
/// nothing unpacked.
///
/// The probe is the same in every dialect, and has no dialect parameter on
/// purpose. The previous one was `command -v tar >/dev/null 2>&1`, which
/// `cmd.exe` cannot run at all - so a Windows server always answered "no tar"
/// no matter what it had installed; it had bsdtar in System32 the whole time.
/// The fix was to stop asking in shell syntax: `tar --version` is a plain
/// program invocation that both bsdtar and GNU tar answer, and running a
/// program is the one thing every shell does the same way.
fn remote_has_tar(session: &Session) -> bool {
    remote::exec(session, "tar --version").is_ok()
}

/// What to say when the archive route is off, without claiming more than we know.
///
/// The old text was `no usable tar on the server` for every failure, which
/// merged two different things: a fact about the server, and a defect on our
/// side. A field report cost a round of debugging and a feature request because
/// of it - the server had tar, and the message said it did not.
fn no_tar_note(dialect: Dialect) -> String {
    match dialect {
        Dialect::Posix => "the server has no usable tar".to_string(),
        // On Windows the probe is young enough that a failure is at least as
        // likely to be ours as the server's; say both.
        Dialect::Windows | Dialect::PowerShell => {
            "tar did not answer on this Windows server (it ships with one since Windows 10 1803 - if it is there, this is a turnout bug)".to_string()
        }
    }
}

/// A build's file - its path relative and written with `/` - under the deploy
/// directory, in the separator the deploy directory is written with.
///
/// Up to v0.26 only a trailing `/` was trimmed and every join used `/`, so a
/// Windows deploy directory written `C:\site\` became `C:\site\/assets`.
pub(crate) fn remote_path(root: &str, relative: &str) -> String {
    let root = root.trim_end_matches(['/', '\\']);
    if root.contains('\\') && !root.contains('/') {
        format!("{root}\\{}", relative.replace('/', "\\"))
    } else {
        format!("{root}/{relative}")
    }
}

/// SFTP upload of a planned tree; remote directories are created as needed.
fn upload(session: &Session, remote_root: &str, plan: &Plan, report: &mut Report) -> Result<u64> {
    let remote_root = remote_root.trim_end_matches(['/', '\\']);
    // The deploy directory with its parents: a first deploy may be the first
    // thing ever written under them. Up to v0.26 only the directory itself
    // was made, and a missing parent failed the deploy.
    session.mkdir_all(remote_root)?;
    // From here on every step writes into what the stand serves, and a
    // connection that drops after half the files leaves half of them.
    report.writing();
    // Parents before children (the plan is sorted that way), so no directory is
    // created before the one it sits in.
    for dir in &plan.dirs {
        session.mkdir(&remote_path(remote_root, dir))?;
    }

    let transfer = Transfer::start(plan.files, plan.bytes);
    let mut files = 0;
    let mut bytes = 0;
    for entry in &plan.entries {
        let remote = remote_path(remote_root, &entry.relative);
        let copied = session
            .upload(&entry.path, &remote, |chunk| transfer.advance(chunk))
            .with_context(|| format!("cannot upload {}", entry.path.display()))?;
        bytes += copied;
        files += 1;
    }
    let elapsed = transfer.elapsed();
    let plural = if files == 1 { "" } else { "s" };
    transfer.done(format!(
        "Uploaded {files} file{plural} ({}) to {} in {} · {}",
        human_bytes(bytes),
        remote_root,
        human_duration(elapsed),
        rate(bytes, elapsed)
    ));
    Ok(files)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn a_path(restart: Option<&str>) -> crate::model::Path {
        crate::model::Path {
            name: "wwwroot".into(),
            dir: "/var/www/site".into(),
            restart: restart.map(str::to_string),
            before: None,
            restore_data: None,
        }
    }

    /// The field report from lyrid: the upload landed, the rebuild did not, and
    /// the stand kept serving the old image off new sources. From outside that
    /// reads as "the deploy worked but the version is old", and the only way to
    /// find out was to log in. The failure has to name the state it left.
    #[test]
    fn a_failure_after_the_upload_says_the_files_are_already_there() {
        let note = Reached::Uploaded
            .note(&a_path(Some("docker compose up -d")), "site-prod", false)
            .expect("a note");
        assert!(note.contains("/var/www/site"), "it must name where the files landed: {note}");
        assert!(note.contains("docker compose up -d"), "and which command did not finish: {note}");
        assert!(
            note.contains("may still be running what it had"),
            "the point is that the service did not pick them up: {note}"
        );
        assert!(note.contains("`turnout restart site-prod`"), "and what finishes the job: {note}");
        let left = Reached::Uploaded
            .note(&a_path(Some("docker compose up -d")), "site-prod", true)
            .expect("a note");
        assert!(left.contains("waits for the command") && !left.contains("did not finish"), "{left}");
    }

    /// Without a post-write command there is nothing half-done to explain, but
    /// the files are still on the server and saying so is still the difference
    /// between "nothing happened" and "something did".
    #[test]
    fn a_failure_after_the_upload_reports_even_without_a_restart() {
        let note = Reached::Uploaded.note(&a_path(None), "site-prod", false).expect("a note");
        assert!(note.contains("/var/www/site"), "{note}");
        assert!(!note.contains("did not finish"), "there was no command to not finish: {note}");
    }

    /// A deploy that never wrote anything must not claim it did - that would
    /// send the user looking for changes on a server that has none. Nor must
    /// one that was rolled back: its own error says what it left.
    #[test]
    fn a_failure_before_the_upload_claims_nothing() {
        assert!(
            Reached::BeforeUpload
                .note(&a_path(Some("systemctl restart site")), "site-prod", false)
                .is_none()
        );
        assert!(Reached::BeforeUpload.note(&a_path(None), "site-prod", false).is_none());
        assert!(Reached::RolledBack.note(&a_path(Some("systemctl restart site")), "site-prod", false).is_none());
    }

    #[test]
    fn a_failed_command_is_quoted_from_its_code_on() {
        assert_eq!(
            last_words("remote command 'cd /x && curl -f localhost' exited with 22: curl: (22) 503"),
            "exited with 22: curl: (22) 503"
        );
        assert_eq!(last_words("remote command 'cd /x && test ! -f broken.txt' exited with 1: "), "exited with 1");
        assert_eq!(last_words("connection reset"), "connection reset");
    }

    /// A stand that answers 503 twice and then 200 - a service coming up.
    fn a_stand_that_wakes_up(failures: usize) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer);
                let seen = counter.fetch_add(1, Ordering::SeqCst);
                let status = if seen < failures { "503 Service Unavailable" } else { "200 OK" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        (port, asked)
    }

    pub(crate) fn a_target(dir: &str, restart: Option<&str>, health: Option<HealthCheck>, address: &str) -> Resolved {
        Resolved {
            app: crate::model::App {
                name: "web".into(),
                path: ".".into(),
                commands: Default::default(),
                dist_dir: Some("dist".into()),
                dists: Default::default(),
                gateway_port: None,
                gateway_env: None,
                env_file: None,
                dev_port: None,
                servers: Vec::new(),
                described: false,
                description: None,
            },
            server: crate::model::Server {
                name: "stand".into(),
                label: None,
                url: address.into(),
                host: Some("127.0.0.1".into()),
                port: 22,
                accept_invalid_certs: false,
                shell: None,
                credential: None,
            },
            credential: crate::model::Credential {
                name: "deploy".into(),
                user: "deploy".into(),
                auth: crate::model::Auth::Password,
                key: None,
            },
            path: crate::model::Path {
                name: "site".into(),
                dir: dir.into(),
                restart: restart.map(str::to_string),
                before: None,
                restore_data: None,
            },
            target: Some("web-stand".into()),
            address: address.into(),
            health,
            unchecked: None,
            keep_backups: remote::DEFAULT_KEEP_BACKUPS,
            stand_port: None,
            env_file: None,
            build_type: None,
        }
    }

    /// One run cannot send two builds of an app that land in one directory:
    /// the second would overwrite the first before it goes out. A type of
    /// its own directory goes, and so does one type to two stands.
    #[test]
    fn two_builds_of_one_app_into_one_directory_are_refused() {
        let typed = |kind: Option<&str>, target: &str| {
            let mut resolved = a_target("/srv/site", None, None, "http://127.0.0.1:1");
            resolved.app.commands.insert("build".into(), "vite build".into());
            resolved.app.commands.insert("build-next".into(), "vite build --mode next".into());
            resolved.target = Some(target.into());
            resolved.build_type = kind.map(str::to_string);
            resolved
        };
        let error = check_builds(&[typed(None, "web-prod"), typed(Some("next"), "web-next")])
            .unwrap_err()
            .to_string();
        assert!(error.contains("the default build and the next build of 'web' both leave dist"), "{error}");
        assert!(
            check_builds(&[typed(Some("next"), "web-a"), typed(Some("next"), "web-b")]).is_ok(),
            "one build, two stands"
        );

        let mut own = typed(Some("next"), "web-next");
        own.app.dists.insert("next".into(), "dist-next".into());
        let mut default = typed(None, "web-prod");
        default.app.dists.insert("next".into(), "dist-next".into());
        assert!(
            check_builds(&[default, own]).is_ok(),
            "a type with a directory of its own goes beside the default"
        );

        let unknown = check_builds(&[typed(Some("multi"), "web-multi")]).unwrap_err().to_string();
        assert!(unknown.contains("web-multi ships the build type 'multi'"), "{unknown}");
    }

    /// A service that takes a moment to come up passes; one that never does
    /// fails with the last thing it said, once the wait is spent.
    #[test]
    fn the_check_waits_for_a_stand_coming_up() {
        let (port, asked) = a_stand_that_wakes_up(2);
        let address = format!("http://127.0.0.1:{port}");
        let check = HealthCheck {
            probe: Probe::Url("/health".into()),
            wait: Some(5),
        };
        let target = a_target("/srv", None, Some(check.clone()), &address);
        let stand = crate::ssh::tests::Stand::spawn();
        let session = stand.session();
        let mut heard = Vec::new();
        let answer = wait_healthy(&check, &target, &session, Dialect::Posix, |line| heard.push(line.to_string())).unwrap();
        assert!(answer.starts_with("200 in "), "{answer}");
        assert_eq!(heard, vec!["answered 503", "answered 503"]);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 3);

        let (port, _) = a_stand_that_wakes_up(usize::MAX);
        let never = HealthCheck {
            probe: Probe::Url(format!("http://127.0.0.1:{port}/health")),
            wait: Some(0),
        };
        let started = Instant::now();
        assert_eq!(wait_healthy(&never, &target, &session, Dialect::Posix, |_| {}).unwrap_err(), "answered 503");
        assert!(started.elapsed() < Duration::from_secs(2), "a zero wait asks once");
    }

    pub(crate) fn a_build(files: &[(&str, &str)]) -> (tempfile::TempDir, Artifact) {
        a_build_of(files, "x")
    }

    /// A build whose every chunk differs from [`a_build`]'s: against a stand
    /// that has one, it is enough changed files to go as an archive.
    pub(crate) fn a_rebuild(files: &[(&str, &str)]) -> (tempfile::TempDir, Artifact) {
        a_build_of(files, "y")
    }

    fn a_build_of(files: &[(&str, &str)], chunk: &str) -> (tempfile::TempDir, Artifact) {
        let root = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        // Enough files to take the archive route, as a real dist does.
        for index in 0..artifact::ARCHIVE_THRESHOLD {
            std::fs::write(root.path().join(format!("chunk-{index}.js")), chunk).unwrap();
        }
        let plan = artifact::plan_upload(root.path()).unwrap();
        let artifact = Artifact::new("web", plan);
        (root, artifact)
    }

    pub(crate) fn backups(dir: &Path) -> Vec<String> {
        let backups = std::path::PathBuf::from(remote::backups_dir(&dir.display().to_string()));
        match std::fs::read_dir(backups) {
            Ok(entries) => entries.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// A deploy is in the history from the moment it writes: the restart,
    /// which runs in the middle of it, finds the record with the build beside
    /// it - so does the next turnout, when this one never gets to the end.
    /// The same when there is nothing to write: what may be cut short then is
    /// the restart.
    #[test]
    fn a_deploy_is_recorded_before_it_is_over() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let (server, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let site = server.path().join("site");
        let records = kept.path().join("*.json");
        let restart = match cfg!(windows) {
            true => format!("copy {} .", records.display()),
            false => format!("cp {} .", records.display()),
        };
        let target = a_target(&site.display().to_string(), Some(&restart), None, "http://127.0.0.1:1");
        let store = history::Store::at(kept.path().to_path_buf());
        let means = Means {
            store: &store,
            connect: &|_| Ok(stand.session()),
        };
        let (_root, build) = a_build(&[("index.html", "v1")]);
        let shipped = ship(&target, &Shipment::of(&build), &Options::default(), &means);
        shipped.result.expect("a healthy deploy");

        let then: history::Record = serde_json::from_slice(&std::fs::read(site.join("000001.json")).unwrap()).unwrap();
        assert_eq!((then.id, then.outcome, then.uploaded), (1, Outcome::Begun, true));
        assert!(store.build(then.build.as_deref().unwrap()).is_some(), "with what it sends");
        let records = store.all().unwrap();
        assert_eq!(records.len(), 1, "one deploy, one record");
        assert_eq!((records[0].id, records[0].outcome), (1, Outcome::Deployed));
        assert!(records[0].restart.is_some() && !records[0].under_way());

        let again = ship(&target, &Shipment::of(&build), &Options::default(), &means);
        again.result.expect("a healthy deploy");
        let then: history::Record = serde_json::from_slice(&std::fs::read(site.join("000002.json")).unwrap()).unwrap();
        assert_eq!((then.id, then.outcome, then.uploaded), (2, Outcome::Begun, true));
        assert_eq!(store.all().unwrap().len(), 2);
    }

    /// The whole of a checked deploy, through a real SSH session into this
    /// machine's own shell: a first deploy that passes, a second whose check
    /// fails and is rolled back to the first, a third that passes and leaves
    /// no archive behind.
    #[test]
    fn a_deploy_that_fails_its_check_is_rolled_back() {
        for stand in crate::ssh::tests::Stand::every_shell() {
            let connect = || Ok(stand.session());
            let server = tempfile::tempdir().unwrap();
            let site = server.path().join("site");
            let dir = site.display().to_string();
            let (restart, probe) = if cfg!(windows) {
                // A blank before `>`: PowerShell reads `restarted>` as a word.
                ("echo restarted > restarted.txt", "findstr ok health.txt")
            } else {
                ("echo restarted > restarted.txt", "grep -q ok health.txt")
            };
            let check = HealthCheck {
                probe: Probe::Command(probe.into()),
                wait: Some(1),
            };
            let target = a_target(&dir, Some(restart), Some(check), "http://127.0.0.1:1");
            let options = Options::default();

            let (_v1, first) = a_build(&[("health.txt", "ok"), ("index.html", "v1")]);
            let mut report = Report::default();
            deploy_over_ssh(&target, &Shipment::of(&first), &options, &mut report, &connect).expect("a healthy first deploy");
            assert!(site.join("restarted.txt").is_file(), "the restart ran in the deploy directory");
            let restart_kept = report.restart.as_ref().expect("the record keeps the restart");
            assert!(restart_kept.ok && restart_kept.command == restart, "{restart_kept:?}");
            assert_eq!(
                report.check,
                Some(history::Check {
                    ok: true,
                    answer: "exit 0".into()
                })
            );
            assert!(backups(&site).is_empty(), "a first deploy has nothing to back up: {:?}", backups(&site));

            let (_v2, broken) = a_build(&[("health.txt", "down"), ("index.html", "v2"), ("only-in-v2.js", "x")]);
            let mut report = Report::default();
            let err = format!(
                "{:#}",
                deploy_over_ssh(&target, &Shipment::of(&broken), &options, &mut report, &connect).unwrap_err()
            );
            assert!(err.contains("the health check failed"), "{err}");
            assert!(err.contains("rolled back to"), "{err}");
            assert!(err.contains("the stand works again"), "the old build passes the check: {err}");
            assert!(report.reached == Reached::RolledBack);
            assert!(
                report.check.as_ref().is_some_and(|check| !check.ok),
                "the failed answer is kept: {:?}",
                report.check
            );
            assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1", "the first build is back");
            assert!(!site.join("only-in-v2.js").exists(), "nothing of the failed deploy stays");
            assert_eq!(backups(&site).len(), 1, "the archive the stand was rolled back to is kept");

            let (_v3, fixed) = a_build(&[("health.txt", "ok"), ("index.html", "v3")]);
            let mut report = Report::default();
            deploy_over_ssh(&target, &Shipment::of(&fixed), &options, &mut report, &connect).expect("a healthy deploy");
            assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v3");
            assert_eq!(backups(&site).len(), 1, "a rollback backup goes once the check passes: {:?}", backups(&site));
        }
    }

    /// An app whose turnout.json describes a stand has its port handed to
    /// every command run there: the restart, detached from the connection,
    /// and a health command - the compose file publishes `${STAND_PORT}`.
    #[test]
    fn a_stand_s_commands_are_handed_its_port() {
        for stand in crate::ssh::tests::Stand::every_shell() {
            let connect = || Ok(stand.session());
            let server = tempfile::tempdir().unwrap();
            let site = server.path().join("site");
            let (restart, probe) = if stand.is_powershell() {
                ("Set-Content port.txt $env:STAND_PORT", "if ($env:STAND_PORT -ne 8100) { throw 'no port' }")
            } else if cfg!(windows) {
                ("set STAND_PORT> port.txt", "set STAND_PORT | findstr /x STAND_PORT=8100")
            } else {
                ("echo \"$STAND_PORT\" > port.txt", "test \"$STAND_PORT\" = 8100")
            };
            let check = HealthCheck {
                probe: Probe::Command(probe.into()),
                wait: Some(1),
            };
            let mut target = a_target(&site.display().to_string(), Some(restart), Some(check), "http://127.0.0.1:1");
            target.stand_port = Some(8100);
            let options = Options {
                backup: false,
                clear: false,
                no_archive: false,
                ..Options::default()
            };
            let (_build, build) = a_build(&[("index.html", "v1")]);
            let mut report = Report::default();
            deploy_over_ssh(&target, &Shipment::of(&build), &options, &mut report, &connect).expect("the check sees the port");
            let written = std::fs::read_to_string(site.join("port.txt")).unwrap();
            assert!(written.contains("8100"), "the restart sees the port: {written:?}");
            assert_eq!(
                report.restart.as_ref().map(|r| r.command.as_str()),
                Some(restart),
                "the record keeps the command as written"
            );
        }
    }

    /// A first deploy that fails its check has nothing to go back to, and
    /// says so instead of pretending.
    #[test]
    fn a_first_deploy_that_fails_its_check_says_there_is_nothing_to_go_back_to() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let dir = server.path().join("site").display().to_string();
        let probe = if cfg!(windows) { "findstr ok health.txt" } else { "grep -q ok health.txt" };
        let check = HealthCheck {
            probe: Probe::Command(probe.into()),
            wait: Some(0),
        };
        let target = a_target(&dir, None, Some(check), "http://127.0.0.1:1");
        let (_build, broken) = a_build(&[("health.txt", "down")]);
        let options = Options {
            backup: true,
            clear: false,
            no_archive: false,
            ..Options::default()
        };
        let mut report = Report::default();
        let err = format!(
            "{:#}",
            deploy_over_ssh(&target, &Shipment::of(&broken), &options, &mut report, &connect).unwrap_err()
        );
        assert!(err.contains("nothing to roll back to"), "{err}");
        assert!(report.reached == Reached::Uploaded, "the files are there, and the note must say so");
    }

    /// An upload that dies half-way has written to the stand. Up to v0.26 it
    /// was recorded as having written nothing: no rollback, the backup taken
    /// for one left behind, the deploy passed over by the history. A directory
    /// where the build has a file stops both routes once writing has begun -
    /// `tar` writes the rest and fails at it, SFTP fails when it gets there.
    #[test]
    fn a_deploy_that_fails_while_writing_counts_as_written() {
        for no_archive in [false, true] {
            let stand = crate::ssh::tests::Stand::spawn_shell();
            let connect = || Ok(stand.session());
            let server = tempfile::tempdir().unwrap();
            let site = server.path().join("site");
            let dir = site.display().to_string();
            let probe = if cfg!(windows) { "findstr ok health.txt" } else { "grep -q ok health.txt" };
            let check = HealthCheck {
                probe: Probe::Command(probe.into()),
                wait: Some(0),
            };
            let checked = a_target(&dir, None, Some(check), "http://127.0.0.1:1");
            let options = Options {
                no_archive,
                ..Options::default()
            };
            let (_v1, first) = a_build(&[("health.txt", "ok"), ("index.html", "v1")]);
            deploy_over_ssh(&checked, &Shipment::of(&first), &options, &mut Report::default(), &connect).expect("a healthy first deploy");

            std::fs::create_dir_all(site.join("zz-blocked").join("inside")).unwrap();
            let (_v2, second) = a_rebuild(&[("health.txt", "ok"), ("index.html", "v2"), ("zz-blocked", "a file")]);
            let mut report = Report::default();
            let err = format!(
                "{:#}",
                deploy_over_ssh(&checked, &Shipment::of(&second), &options, &mut report, &connect).unwrap_err()
            );
            assert!(report.reached == Reached::RolledBack, "no_archive={no_archive}: {err}");
            assert!(err.contains("rolled back to") && err.contains("the stand works again"), "{err}");
            assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1", "the first build is back");
            assert!(site.join("zz-blocked").join("inside").is_dir(), "as the backup caught it");
            assert_eq!(backups(&site).len(), 1, "the backup the stand went back to is kept");

            // Without a check there is nothing to roll back by: the deploy is
            // partial, and the note says the directory holds part of it.
            let unchecked = a_target(&dir, None, None, "http://127.0.0.1:1");
            let mut report = Report::default();
            deploy_over_ssh(&unchecked, &Shipment::of(&second), &options, &mut report, &connect).unwrap_err();
            assert!(report.reached == Reached::Writing, "no_archive={no_archive}");
            assert!(
                report
                    .reached
                    .note(&unchecked.path, "site-prod", false)
                    .is_some_and(|note| note.contains("part of this build"))
            );
        }
    }

    /// Bytes gzip cannot shorten: an archive of them is as long on the wire
    /// as the files, so a cut lands where the test meant it to.
    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (state >> 33) as u8
            })
            .collect()
    }

    /// [`a_rebuild`] and a megabyte of noise beside it, in sixteen files.
    fn a_heavy_build(files: &[(&str, &str)]) -> (tempfile::TempDir, Artifact) {
        let (root, _) = a_rebuild(files);
        for index in 0..16 {
            std::fs::write(root.path().join(format!("blob-{index}.bin")), noise(64 * 1024, index)).unwrap();
        }
        let plan = artifact::plan_upload(root.path()).unwrap();
        (root, Artifact::new("web", plan))
    }

    fn a_check() -> HealthCheck {
        let probe = if cfg!(windows) { "findstr ok health.txt" } else { "grep -q ok health.txt" };
        HealthCheck {
            probe: Probe::Command(probe.into()),
            wait: Some(0),
        }
    }

    /// An archive torn on its way up by a real reset: the stand is as it
    /// was, and nothing of the deploy stays behind - not what arrived of the
    /// archive, in a directory a web server serves, and not the backup taken
    /// to roll back to. Up to v1.2 both were tidied over the torn session,
    /// which could not, and both stayed.
    #[test]
    fn an_archive_torn_on_its_way_up_leaves_nothing_behind() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let torn = crate::ssh::tests::Torn::before(&stand);
        let connect = || torn.connect();
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let target = a_target(&site.display().to_string(), None, Some(a_check()), "http://127.0.0.1:1");
        let (_v1, first) = a_build(&[("health.txt", "ok"), ("index.html", "v1")]);
        deploy_over_ssh(&target, &Shipment::of(&first), &Options::default(), &mut Report::default(), &connect).unwrap();

        let (_v2, heavy) = a_heavy_build(&[("health.txt", "ok"), ("index.html", "v2")]);
        // Past the sign-in and the comparison, partway into the archive.
        torn.tear.cut(lacodda_tear::Cut::Up(400_000));
        let mut report = Report::default();
        let err = format!(
            "{:#}",
            deploy_over_ssh(&target, &Shipment::of(&heavy), &Options::default(), &mut report, &connect).unwrap_err()
        );
        assert_eq!(torn.tear.torn(), 1, "the upload was not torn: {err}");
        assert!(err.contains("cannot upload the archive"), "{err}");
        assert!(report.reached == Reached::BeforeUpload, "{err}");
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1");
        assert!(!site.join(UPLOAD_ARCHIVE).exists(), "what arrived of the archive is gone");
        assert!(backups(&site).is_empty(), "the backup for a rollback is gone: {:?}", backups(&site));
    }

    /// Files torn partway up, file by file, into a checked stand: what came
    /// of the build is on the stand, and the rollback puts the stand back
    /// through a connection of its own.
    #[test]
    fn files_torn_partway_are_rolled_back_through_a_new_connection() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let torn = crate::ssh::tests::Torn::before(&stand);
        let connect = || torn.connect();
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let target = a_target(&site.display().to_string(), None, Some(a_check()), "http://127.0.0.1:1");
        let options = Options {
            no_archive: true,
            ..Options::default()
        };
        let (_v1, first) = a_build(&[("health.txt", "ok"), ("index.html", "v1")]);
        deploy_over_ssh(&target, &Shipment::of(&first), &options, &mut Report::default(), &connect).unwrap();

        let (_v2, heavy) = a_heavy_build(&[("health.txt", "ok"), ("index.html", "v2")]);
        torn.tear.cut(lacodda_tear::Cut::Up(400_000));
        let mut report = Report::default();
        let err = format!(
            "{:#}",
            deploy_over_ssh(&target, &Shipment::of(&heavy), &options, &mut report, &connect).unwrap_err()
        );
        assert_eq!(torn.tear.torn(), 1, "the upload was not torn: {err}");
        assert!(report.reached == Reached::RolledBack, "{err}");
        assert!(err.contains("rolled back to") && err.contains("the stand works again"), "{err}");
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1");
        assert!(!site.join("blob-0.bin").exists(), "nothing of the torn deploy stays");
    }

    /// The restart's connection torn while it runs: the command runs on, on
    /// the server, and the deploy follows it to its end over a new one.
    #[cfg(unix)]
    #[test]
    fn a_restart_outlives_its_connection_torn() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let torn = crate::ssh::tests::Torn::before(&stand);
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let restart = "touch started && sleep 1 && echo restarted > restarted.txt && echo done";
        let target = a_target(&site.display().to_string(), Some(restart), None, "http://127.0.0.1:1");
        std::thread::scope(|scope| {
            let deploying = scope.spawn(|| {
                // Made in the thread that sends it: a build packs itself
                // once, and is not to be shared between threads.
                let (_build, build) = a_build(&[("index.html", "v1")]);
                let connect = || torn.connect();
                let mut report = Report::default();
                deploy_over_ssh(&target, &Shipment::of(&build), &Options::default(), &mut report, &connect).map(|_| report.restart)
            });
            let waited = Instant::now();
            while !site.join("started").exists() {
                assert!(waited.elapsed() < Duration::from_secs(20), "the restart never started");
                std::thread::sleep(Duration::from_millis(20));
            }
            torn.tear.cut(lacodda_tear::Cut::Now);
            let restart = deploying.join().unwrap().expect("the restart is followed over a new connection");
            let restart = restart.expect("the restart is kept");
            assert!(restart.ok && restart.output.contains("done"), "{restart:?}");
        });
        assert!(torn.tear.torn() >= 1, "the connection was not torn");
        assert!(site.join("restarted.txt").is_file());
    }

    /// When a file was last written, to tell a file a deploy left alone from
    /// one it wrote again with the same bytes.
    fn written(path: &Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    fn age(path: &Path) {
        let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(long_ago).unwrap();
    }

    /// The second deploy sends only what the stand does not have - the file
    /// that changed and the one that is new - by either route, and leaves
    /// every other file as it was: not written again, not even with the
    /// same bytes.
    #[test]
    fn a_deploy_sends_only_what_changed() {
        for no_archive in [false, true] {
            let stand = crate::ssh::tests::Stand::spawn_shell();
            let connect = || Ok(stand.session());
            let server = tempfile::tempdir().unwrap();
            let site = server.path().join("site");
            let target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
            let options = Options {
                no_archive,
                ..Options::default()
            };
            let (_v1, first) = a_build(&[("index.html", "v1"), ("assets/app.js", "one")]);
            deploy_over_ssh(&target, &Shipment::of(&first), &options, &mut Report::default(), &connect).unwrap();
            age(&site.join("chunk-0.js"));
            let before = written(&site.join("chunk-0.js"));

            let (_v2, second) = a_build(&[("index.html", "v2"), ("assets/app.js", "one"), ("assets/new.js", "fresh")]);
            let files = deploy_over_ssh(&target, &Shipment::of(&second), &options, &mut Report::default(), &connect).unwrap();
            assert_eq!(files, second.plan.files, "the stand holds the whole build");
            assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v2");
            assert_eq!(std::fs::read_to_string(site.join("assets").join("new.js")).unwrap(), "fresh");
            assert_eq!(
                written(&site.join("chunk-0.js")),
                before,
                "no_archive={no_archive}: an unchanged file is not sent again"
            );

            // Nothing changed: nothing is sent, and the deploy still goes through.
            deploy_over_ssh(&target, &Shipment::of(&second), &options, &mut Report::default(), &connect).unwrap();
            assert_eq!(written(&site.join("chunk-0.js")), before);

            // Enough changed files to pack: the archive holds them and no more.
            age(&site.join("index.html"));
            let kept = written(&site.join("index.html"));
            let (_v3, third) = a_rebuild(&[("index.html", "v2"), ("assets/app.js", "one"), ("assets/new.js", "fresh")]);
            deploy_over_ssh(&target, &Shipment::of(&third), &options, &mut Report::default(), &connect).unwrap();
            assert_eq!(std::fs::read_to_string(site.join("chunk-0.js")).unwrap(), "y");
            assert_eq!(
                written(&site.join("index.html")),
                kept,
                "no_archive={no_archive}: the archive held only what changed"
            );
            assert!(!site.join(".turnout-upload.tar.gz").exists());
        }
    }

    /// `--clear` after a comparison takes away, by name, every file the build
    /// does not have and the folders that leaves empty - and nothing the
    /// build has: an unchanged file stays unwritten, and the env file the
    /// deploy writes again keeps the mode its owner gave it. A file of the
    /// build may take the place of a folder the stand had.
    #[test]
    fn a_clear_removes_what_the_build_does_not_have_by_name() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let dir = site.display().to_string();
        let target = a_target(&dir, None, None, "http://127.0.0.1:1");
        let (_v1, first) = a_build(&[("index.html", "v1"), ("assets/app.js", "one")]);
        deploy_over_ssh(&target, &Shipment::of(&first), &Options::default(), &mut Report::default(), &connect).unwrap();
        for (path, content) in [
            ("stray.txt", "left over"),
            ("old/deep/gone.js", "an old chunk"),
            ("uploads/avatar.png", "the app's own"),
            ("docs/page.html", "a folder the build makes a file"),
            ("assets/stale.js", "beside a file that stays"),
        ] {
            let path = site.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        std::fs::write(site.join(".env"), "A=0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(site.join(".env"), std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        age(&site.join("chunk-0.js"));
        let before = written(&site.join("chunk-0.js"));

        let (_v2, second) = a_build(&[("index.html", "v2"), ("assets/app.js", "one"), ("docs", "now a file")]);
        let shipment = Shipment {
            env: Some(StandEnv {
                file: crate::model::stand_file(&dir, ".env"),
                text: "A=1\n".into(),
                count: 1,
            }),
            ..Shipment::of(&second)
        };
        let clear = Options {
            clear: true,
            ..Options::default()
        };
        deploy_over_ssh(&target, &shipment, &clear, &mut Report::default(), &connect).unwrap();
        for gone in ["stray.txt", "old", "uploads", "assets/stale.js"] {
            assert!(!site.join(gone).exists(), "{gone} is not the build's and goes");
        }
        assert_eq!(std::fs::read_to_string(site.join("docs")).unwrap(), "now a file");
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v2");
        assert_eq!(std::fs::read_to_string(site.join("assets").join("app.js")).unwrap(), "one");
        assert_eq!(written(&site.join("chunk-0.js")), before, "what the build has is not written again");
        assert_eq!(std::fs::read_to_string(site.join(".env")).unwrap(), "A=1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(site.join(".env")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o640, "the env file is written over, not taken away and made anew");
        }
    }

    /// A file `--clear` cannot take away - held open, in a folder the
    /// account may not write - stays beside the build, and the deploy goes
    /// on: stopping there would leave the stand serving half a directory.
    /// Found by the v1.3.0 live run, where the first cut of this failed the
    /// deploy instead.
    #[test]
    fn a_file_clear_cannot_remove_stays_and_the_deploy_goes_on() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
        let (_v1, first) = a_build(&[("index.html", "v1")]);
        deploy_over_ssh(&target, &Shipment::of(&first), &Options::default(), &mut Report::default(), &connect).unwrap();
        std::fs::create_dir_all(site.join("locked")).unwrap();
        std::fs::write(site.join("locked").join("held.txt"), "not yours").unwrap();
        std::fs::write(site.join("stray.txt"), "left over").unwrap();
        #[cfg(windows)]
        let _held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(site.join("locked").join("held.txt"))
                .unwrap()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(site.join("locked"), std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        let (_v2, second) = a_build(&[("index.html", "v2")]);
        let clear = Options {
            clear: true,
            ..Options::default()
        };
        let result = deploy_over_ssh(&target, &Shipment::of(&second), &clear, &mut Report::default(), &connect);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(site.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        result.expect("a file that will not go does not stop the deploy");
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v2");
        assert!(site.join("locked").join("held.txt").exists(), "it stays where it was");
        assert!(!site.join("stray.txt").exists(), "the rest goes");
    }

    /// `--clear` on a first deploy: the directory is not there yet, and an
    /// absent directory is already clear. Up to v0.26 `find` failed on it on
    /// every POSIX server, and with it the deploy.
    #[test]
    fn a_first_deploy_may_clear_a_directory_that_is_not_there() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("new-site");
        let target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
        let (_build, build) = a_build(&[("index.html", "v1")]);
        let options = Options {
            clear: true,
            ..Options::default()
        };
        deploy_over_ssh(&target, &Shipment::of(&build), &options, &mut Report::default(), &connect).expect("clearing nothing is not a failure");
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1");
    }

    /// A target that names an env file has it written from the stand's
    /// variables: after the build is in place and before the restart reads
    /// it, private when it is new, as its owner left it when it is not - and
    /// a cleared directory gets it back.
    #[test]
    fn a_deploy_writes_the_stand_its_variables() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let dir = site.display().to_string();
        // The restart proves the order: it copies what the file holds then.
        let restart = if cfg!(windows) {
            "copy /y .env seen-by-restart >nul"
        } else {
            "cp .env seen-by-restart"
        };
        let target = a_target(&dir, Some(restart), None, "http://127.0.0.1:1");
        let (_build, build) = a_build(&[("index.html", "v1")]);
        let ship = |file: &str, text: &str, options: &Options| {
            let shipment = Shipment {
                env: Some(StandEnv {
                    file: crate::model::stand_file(&dir, file),
                    text: text.to_string(),
                    count: 1,
                }),
                ..Shipment::of(&build)
            };
            deploy_over_ssh(&target, &shipment, options, &mut Report::default(), &connect)
        };

        ship(".env", "# first\nA=1\n", &Options::default()).expect("a first deploy");
        assert_eq!(std::fs::read_to_string(site.join(".env")).unwrap(), "# first\nA=1\n");
        assert_eq!(
            std::fs::read_to_string(site.join("seen-by-restart")).unwrap(),
            "# first\nA=1\n",
            "the restart read the file"
        );
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&site.join(".env")), 0o600, "a new file is its owner's alone");
            // Opened to the service's group by whoever runs the stand: kept.
            std::fs::set_permissions(site.join(".env"), std::fs::Permissions::from_mode(0o640)).unwrap();
            ship(".env", "A=2\n", &Options::default()).expect("a second deploy");
            assert_eq!(mode(&site.join(".env")), 0o640, "a file that was there keeps its permissions");
        }
        // A shorter text leaves nothing of the longer one behind.
        ship(".env", "A=2\n", &Options::default()).expect("a deploy with a shorter file");
        assert_eq!(std::fs::read_to_string(site.join(".env")).unwrap(), "A=2\n");

        // `--clear` takes the file with the rest, and the deploy puts it back.
        let clear = Options {
            clear: true,
            ..Options::default()
        };
        ship(".env", "A=3\n", &clear).expect("a deploy into a cleared directory");
        assert_eq!(std::fs::read_to_string(site.join(".env")).unwrap(), "A=3\n");
        assert_eq!(std::fs::read_to_string(site.join("seen-by-restart")).unwrap(), "A=3\n");

        // A file in a directory of its own, which nothing has made yet. The
        // restart still copies `.env`, which the deploy before left there.
        let nested = if cfg!(windows) { "config\\app.env" } else { "config/app.env" };
        ship(nested, "B=1\n", &Options::default()).expect("a deploy with a nested env file");
        assert_eq!(std::fs::read_to_string(site.join("config").join("app.env")).unwrap(), "B=1\n");
    }

    /// An archive upload that fails part-way - a disk filling up - takes what
    /// arrived of the archive with it. Up to v0.26 it stayed in the deploy
    /// directory, where a web server could hand it out.
    #[test]
    fn a_failed_archive_upload_leaves_no_archive() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
        let (_build, build) = a_build(&[("index.html", "v1")]);
        stand.refuse_writes_past(16);
        let mut report = Report::default();
        let err = format!(
            "{:#}",
            deploy_over_ssh(&target, &Shipment::of(&build), &Options::default(), &mut report, &connect).unwrap_err()
        );
        assert!(err.contains("cannot upload the archive"), "{err}");
        assert!(report.reached == Reached::BeforeUpload, "nothing of the build reached the site");
        assert!(!site.join(".turnout-upload.tar.gz").exists(), "the partial archive is gone");
    }

    /// A file of the build lands under the deploy directory in that
    /// directory's own separator, whichever one it ends in.
    #[test]
    fn a_remote_path_follows_the_separator_of_the_deploy_directory() {
        assert_eq!(remote_path("C:\\site\\", "assets/app.js"), "C:\\site\\assets\\app.js");
        assert_eq!(remote_path("C:\\site", "index.html"), "C:\\site\\index.html");
        assert_eq!(remote_path("/srv/site/", "assets/app.js"), "/srv/site/assets/app.js");
        assert_eq!(remote_path("C:/site", "assets/app.js"), "C:/site/assets/app.js");
    }

    /// File by file into a directory whose parents are not there yet: they
    /// are made, as the archive route's `mkdir -p` makes them.
    #[test]
    fn a_file_by_file_deploy_makes_the_missing_parents() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("never").join("made").join("site");
        let target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
        let (_build, build) = a_build(&[("index.html", "v1"), ("assets/app.js", "one")]);
        let options = Options {
            no_archive: true,
            ..Options::default()
        };
        deploy_over_ssh(&target, &Shipment::of(&build), &options, &mut Report::default(), &connect).expect("the parents are made");
        assert_eq!(std::fs::read_to_string(site.join("assets").join("app.js")).unwrap(), "one");
    }

    /// A deploy that fails before its first write left the stand as it was,
    /// and the backup taken to roll back to goes with it.
    #[test]
    fn a_deploy_that_fails_before_writing_leaves_no_backup() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let probe = if cfg!(windows) { "findstr ok health.txt" } else { "grep -q ok health.txt" };
        let check = HealthCheck {
            probe: Probe::Command(probe.into()),
            wait: Some(0),
        };
        let target = a_target(&site.display().to_string(), None, Some(check), "http://127.0.0.1:1");
        let (_v1, first) = a_build(&[("health.txt", "ok"), ("index.html", "v1")]);
        deploy_over_ssh(&target, &Shipment::of(&first), &Options::default(), &mut Report::default(), &connect).unwrap();

        // The archive cannot land: its name is taken by a directory.
        std::fs::create_dir_all(site.join(".turnout-upload.tar.gz").join("inside")).unwrap();
        let (_v2, second) = a_rebuild(&[("health.txt", "ok"), ("index.html", "v2")]);
        let mut report = Report::default();
        deploy_over_ssh(&target, &Shipment::of(&second), &Options::default(), &mut report, &connect).unwrap_err();
        assert!(report.reached == Reached::BeforeUpload);
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1");
        assert!(backups(&site).is_empty(), "the rollback backup went: {:?}", backups(&site));
    }

    /// A restart that fails is kept with what it said - the record of a
    /// deploy whose files went out and whose service did not take them.
    #[test]
    fn a_failed_restart_is_kept_with_its_output() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let dir = server.path().join("site").display().to_string();
        let restart = if cfg!(windows) {
            "echo no space left & exit /b 3"
        } else {
            "echo no space left; exit 3"
        };
        let target = a_target(&dir, Some(restart), None, "http://127.0.0.1:1");
        let (_build, build) = a_build(&[("index.html", "v1")]);
        let mut report = Report::default();
        deploy_over_ssh(&target, &Shipment::of(&build), &Options::default(), &mut report, &connect).unwrap_err();
        assert!(report.reached == Reached::Uploaded);
        let kept = report.restart.expect("the restart is kept");
        assert!(!kept.ok, "{kept:?}");
        assert!(kept.output.contains("no space left") && kept.output.contains('3'), "{kept:?}");
    }

    /// A rollback whose own restart fails too still put the old files back:
    /// the record says rolled back, not "the files are this deploy's".
    #[test]
    fn a_rollback_whose_restart_fails_leaves_the_old_files() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join("index.html"), "old").unwrap();
        let (restart, probe) = if cfg!(windows) {
            ("exit /b 3", "findstr ok index.html")
        } else {
            ("exit 3", "grep -q ok index.html")
        };
        let check = HealthCheck {
            probe: Probe::Command(probe.into()),
            wait: Some(0),
        };
        let target = a_target(&site.display().to_string(), Some(restart), Some(check), "http://127.0.0.1:1");
        let (_build, build) = a_build(&[("index.html", "new")]);
        let mut report = Report::default();
        let err = format!(
            "{:#}",
            deploy_over_ssh(&target, &Shipment::of(&build), &Options::default(), &mut report, &connect).unwrap_err()
        );
        assert!(err.contains("rolling back to") && err.contains("failed too"), "{err}");
        assert!(report.reached == Reached::RolledBack, "the old files are back, whatever the restart did");
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "old");
    }

    /// A rollback sends the old build again and takes away what the newer
    /// one added - and only that: a file the app wrote on the server is not
    /// the build's, and stays.
    #[test]
    fn a_rollback_puts_back_the_build_and_takes_away_the_newer_files() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        let dir = site.display().to_string();
        let target = a_target(&dir, None, None, "http://127.0.0.1:1");
        let ship = |artifact: &Artifact| deploy_over_ssh(&target, &Shipment::of(artifact), &Options::default(), &mut Report::default(), &connect);

        let (_v1, first) = a_build(&[("index.html", "v1"), ("assets/app.js", "one")]);
        ship(&first).unwrap();
        std::fs::create_dir_all(site.join("uploads")).unwrap();
        std::fs::write(site.join("uploads").join("avatar.png"), "the app's own").unwrap();
        let (_v2, second) = a_build(&[("index.html", "v2"), ("assets/app.js", "two"), ("assets/only-in-v2.js", "x")]);
        ship(&second).unwrap();

        // The two records and builds, as the deploys keep them.
        let kept = tempfile::tempdir().unwrap();
        let store = history::Store::at(kept.path().to_path_buf());
        for artifact in [&first, &second] {
            let digest = artifact.digest().unwrap().to_string();
            store.keep_build(&digest, artifact.archive().unwrap()).unwrap();
            let mut record = history::tests::a_record(0, &dir, Outcome::Deployed, Some(&digest));
            store.add(&mut record).unwrap();
        }
        let records = store.all().unwrap();
        let archive = std::fs::read(store.build(records[0].build.as_deref().unwrap()).unwrap()).unwrap();
        let own = artifact::files_in(&archive).unwrap();
        let (remove, unknown) = history::added_since(&store, &records, &records[0], &own).unwrap();
        assert_eq!(remove, vec!["assets/only-in-v2.js"]);
        assert!(unknown.is_empty());

        let unpacked = tempfile::tempdir().unwrap();
        artifact::unpack(&archive, unpacked.path()).unwrap();
        let again = Artifact::packed("web", artifact::plan_upload(unpacked.path()).unwrap(), archive, history::Source::default());
        assert_eq!(again.digest().unwrap(), first.digest().unwrap(), "the very bytes #1 sent go out again");
        let shipment = Shipment {
            env: None,
            artifact: &again,
            remove,
            rollback_of: Some(1),
            data: None,
            group: None,
            run: None,
        };
        deploy_over_ssh(&target, &shipment, &Options::default(), &mut Report::default(), &connect).unwrap();
        assert_eq!(std::fs::read_to_string(site.join("index.html")).unwrap(), "v1");
        assert_eq!(std::fs::read_to_string(site.join("assets").join("app.js")).unwrap(), "one");
        assert!(!site.join("assets").join("only-in-v2.js").exists(), "what only the newer build had is gone");
        assert!(site.join("uploads").join("avatar.png").is_file(), "what the app wrote stays");
    }

    /// A deploy that leaves a backup prunes the stand's backups down to what
    /// it keeps - the newest, and never a file that is not one of ours.
    #[test]
    fn a_kept_backup_prunes_the_older_ones() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let connect = || Ok(stand.session());
        let server = tempfile::tempdir().unwrap();
        let site = server.path().join("site");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join("index.html"), "v0").unwrap();
        let backups_dir = std::path::PathBuf::from(remote::backups_dir(&site.display().to_string()));
        std::fs::create_dir_all(&backups_dir).unwrap();
        for old in ["20200101-000000.tar.gz", "20200102-000000.tar.gz", "20200103-000000.tar.gz", "notes.txt"] {
            std::fs::write(backups_dir.join(old), "old").unwrap();
        }
        let mut target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
        target.keep_backups = 2;
        let (_build, build) = a_build(&[("index.html", "v1")]);
        let options = Options {
            backup: true,
            ..Options::default()
        };
        deploy_over_ssh(&target, &Shipment::of(&build), &options, &mut Report::default(), &connect).unwrap();
        let mut left = backups(&site);
        left.sort();
        assert_eq!(left.len(), 3, "{left:?}");
        assert_eq!(left[0], "20200103-000000.tar.gz", "the newest old one stays: {left:?}");
        assert!(left[1].starts_with("20") && left[1] > left[0], "the new backup stays: {left:?}");
        assert_eq!(left[2], "notes.txt", "a file that is not ours is never pruned: {left:?}");
    }
}
