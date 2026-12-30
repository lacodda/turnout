//! Jobs in the background, and the console over all of them: `--detach`,
//! `ps`, `logs` and `stop` - for the apps' commands, the gateway and the
//! tunnels alike.
//!
//! A detached job is run by a *supervisor*: turnout started again, detached
//! from the terminal, as `turnout job-run`. It claims the job's record, runs
//! the command exactly the way a foreground run would - captured, logged,
//! watched for the server coming up - and writes down how it ended. Spawning
//! the command itself detached would be simpler and would know nothing: not
//! whether the server came up, not the exit code, and on Windows not even
//! how to take its whole process tree down again.

use std::io::{BufRead, BufReader, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::job::{self, Mode, Program};
use crate::notify;
use crate::process::{self, Ending};
use crate::progress::{human_duration, human_span};
use crate::registry::{self, Entry, Exit, Status, Work};
use crate::store;

/// How long the supervisor gets to claim its record before the start is
/// called failed. It only has to start and write one small file.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `--detach` keeps watching after the job started, to catch the one
/// that fails at once.
///
/// A typo in a command line, a missing `node_modules`: those die within a
/// fraction of a second, and a `--detach` that answered "running in the
/// background" to them would send the user to `ps` to find out it never ran.
/// Longer than that and the console is no longer "free at once".
const GRACE: Duration = Duration::from_millis(700);

/// How long `stop` waits for a job to go before it stops asking.
const STOP_PATIENCE: Duration = Duration::from_secs(5);

/// Sends commands to the background without `--detach`: `all`, or their names.
pub const PREFER_ENV: &str = "TURNOUT_DETACH";

/// The commands turnout runs under these names whatever the apps call theirs.
pub const BUILT_IN: [&str; 5] = ["dev", "build", "test", "lint", "deploy"];

/// Where a job runs, and why there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Placement {
    /// In this terminal.
    Here,
    /// In the background, because `--detach` said so.
    Asked,
    /// In the background, because [`PREFER_ENV`] covers the command.
    Preferred,
}

impl Placement {
    pub fn detached(self) -> bool {
        self != Placement::Here
    }
}

/// Where a job runs.
///
/// `--detach` decides when given, and `--foreground` and `-v` keep the job
/// here - streaming its output in full means being where it streams to.
/// Otherwise the preference does, but only where the console would have been
/// quiet anyway: on a terminal. A pipe, a CI job and a script reading the output
/// get the job in line as they always did, because a preference for the
/// background must not turn `turnout build && turnout deploy` in a script into
/// a race between the two. `is_command` says whether any app has a command by
/// that name, so a misspelt preference is reported instead of never matching.
pub fn placement(command: &str, flags: crate::cli::Console, console: Mode, is_command: &dyn Fn(&str) -> bool) -> Placement {
    if flags.detach {
        return Placement::Asked;
    }
    if flags.foreground || flags.verbose || console == Mode::Stream {
        return Placement::Here;
    }
    let preference = Preference::parse(&std::env::var(PREFER_ENV).unwrap_or_default());
    for name in preference.unknown(is_command) {
        crate::progress::warn(&format!(
            "{PREFER_ENV} names '{name}', which is not a command turnout runs or any app has - it is ignored"
        ));
    }
    if preference.covers(command) { Placement::Preferred } else { Placement::Here }
}

/// What [`PREFER_ENV`] asks for.
#[derive(Debug, PartialEq, Eq)]
struct Preference {
    all: bool,
    names: Vec<String>,
}

impl Preference {
    /// `all` (or `1`, `true`, `yes`, `on`) for every command; nothing for an
    /// empty value or `0`, `false`, `no`, `off`, `none` - the words
    /// `TURNOUT_UPDATE_CHECK` takes; otherwise command names, separated by
    /// commas or spaces. Names keep their case: npm scripts are case-sensitive.
    fn parse(value: &str) -> Self {
        let words: Vec<&str> = value.split(|c: char| c == ',' || c.is_whitespace()).filter(|word| !word.is_empty()).collect();
        let is = |word: &str, set: &[&str]| set.contains(&word.to_ascii_lowercase().as_str());
        if let [word] = words.as_slice() {
            if is(word, &["all", "1", "true", "yes", "on"]) {
                return Self { all: true, names: Vec::new() };
            }
            if is(word, &["0", "false", "no", "off", "none"]) {
                return Self { all: false, names: Vec::new() };
            }
        }
        Self {
            all: words.iter().any(|word| word.eq_ignore_ascii_case("all")),
            names: words
                .iter()
                .filter(|word| !word.eq_ignore_ascii_case("all"))
                .map(|word| word.to_string())
                .collect(),
        }
    }

    /// `build` covers a build of every type: the preference is about builds
    /// being slow, and `build-next` is as slow as `build`.
    fn covers(&self, command: &str) -> bool {
        self.all
            || self
                .names
                .iter()
                .any(|name| name == command || (name == crate::model::BUILD && crate::model::is_build(command)))
    }

    fn unknown<'a>(&'a self, is_command: &'a dyn Fn(&str) -> bool) -> impl Iterator<Item = &'a str> {
        self.names
            .iter()
            .map(String::as_str)
            .filter(move |name| !BUILT_IN.contains(name) && !is_command(name))
    }
}

/// A job to hand to a supervisor.
pub struct Detach<'a> {
    pub app: &'a str,
    pub command: &'a str,
    pub dir: &'a Path,
    pub env: &'a [(&'a str, String)],
    pub label: &'a str,
    /// Watch for the server to come up.
    pub ready: bool,
    /// The address to report when the server names none.
    pub own: Option<String>,
    /// Open the front door once it is up.
    pub open: bool,
    /// `program` is turnout's own arguments rather than a command line.
    pub itself: bool,
    pub program: Vec<String>,
    /// Where the job's result can be seen once it succeeded: the stand a
    /// deploy went to. The notification leads there.
    pub link: Option<String>,
    /// Sent to the background by the preference rather than by `--detach`,
    /// which the message has to say - nobody typed the flag.
    pub preferred: bool,
    /// The apps it comes up together with: the last of them to answer says
    /// so for all, instead of each for itself.
    pub party: Option<&'a Party>,
}

/// Several servers started by one `turnout up`.
#[derive(Clone, Debug)]
pub struct Party {
    /// The group, or the app, `up` was given.
    pub name: String,
    pub apps: Vec<String>,
    /// Which `up` it was: a server that comes up is news once per run.
    pub run: String,
}

/// Start a job's supervisor and return its pid once it has its record.
pub(crate) fn spawn(spec: &Detach<'_>) -> Result<u32> {
    let key = registry::command_key(spec.app, spec.command);
    job::ensure_free(&key)?;
    let exe = std::env::current_exe().context("cannot locate the turnout binary")?;
    let mut command = Command::new(exe);
    command
        .args(["job-run", "--app", spec.app, "--command", spec.command, "--dir"])
        .arg(spec.dir)
        .args(["--label", spec.label]);
    if spec.ready {
        command.arg("--ready");
    }
    if let Some(own) = &spec.own {
        command.args(["--own", own]);
    }
    if spec.open {
        command.arg("--open");
    }
    if spec.itself {
        command.arg("--self");
    }
    if let Some(link) = &spec.link {
        command.args(["--link", link]);
    }
    if let Some(party) = &spec.party {
        command.args(["--party", &party.name, "--party-run", &party.run]);
        for app in &party.apps {
            command.args(["--party-app", app]);
        }
    }
    command.arg("--").args(&spec.program);
    // Set on the supervisor, inherited by the job: the same variables a
    // foreground run hands over.
    for (name, value) in spec.env {
        command.env(name, value);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    process::detach(&mut command);
    crate::utils::stop_inheriting_stdio();
    let mut child = command.spawn().context("cannot start the background job")?;

    // Not the spawn: the record. Until the supervisor has claimed it, nothing
    // is running that `ps` or `stop` could find.
    let started = Instant::now();
    loop {
        if registry::load(&key)?.is_some_and(|entry| entry.pid == child.id()) {
            return Ok(child.id());
        }
        if let Some(status) = child.try_wait().context("cannot check on the background job")? {
            bail!("the background job exited before it started ({status}) - run it without --detach to see why");
        }
        if started.elapsed() > CLAIM_TIMEOUT {
            let _ = process::end(child.id(), None, Ending::Kill);
            bail!("the background job did not start within {}s", CLAIM_TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Start a job in the background and return once it is running.
pub fn detach(spec: Detach<'_>) -> Result<()> {
    let pid = spawn(&spec)?;
    let key = registry::command_key(spec.app, spec.command);
    let title = format!("{} {}", spec.app, spec.command);
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        let Some(entry) = registry::load(&key)?.filter(|entry| entry.pid == pid) else {
            break;
        };
        let Some(ended) = &entry.ended else { continue };
        let exit = ended.exit();
        if exit == Exit::Code(0) {
            println!("{title} finished at once - see its output with `turnout logs {title}`");
            return Ok(());
        }
        // The output is what a failure is for; the whole point of watching.
        replay(&entry)?;
        eprintln!("error: {title} failed at once ({})", exit.describe());
        std::process::exit(exit.code().filter(|code| *code != 0).unwrap_or(1));
    }

    crate::journal::record("job.detach", Some(spec.app), None, Some(spec.command));
    if spec.preferred {
        println!(
            "{title} runs in the background (pid {pid}) - {PREFER_ENV} covers '{}'; --foreground keeps it here",
            spec.command
        );
    } else {
        println!("{title} runs in the background (pid {pid})");
    }
    println!("  output: turnout logs {title} -f");
    println!("  stop:   turnout stop {title}");
    Ok(())
}

/// Print the end of a failed job's output, and where the rest is.
///
/// Read from the copy kept aside: it is the one that will still say this
/// after the next run.
pub(crate) fn replay(entry: &Entry) -> Result<()> {
    let Some(log) = &entry.log else { return Ok(()) };
    let kept = registry::failed_log(log);
    let log = if kept.is_file() { &kept } else { log };
    let mut stderr = std::io::stderr().lock();
    for line in tail(log, job::TAIL_LINES)? {
        let _ = writeln!(stderr, "{line}");
    }
    let _ = writeln!(stderr, "full output: {}", log.display());
    Ok(())
}

/// What the supervisor is told to run.
pub struct Supervised {
    pub app: String,
    pub command: String,
    pub dir: PathBuf,
    pub label: String,
    pub ready: bool,
    pub own: Option<String>,
    pub open: bool,
    pub itself: bool,
    pub program: Vec<String>,
    pub link: Option<String>,
    pub party: Option<Party>,
}

/// The supervisor: `turnout job-run`, what [`detach`] spawns.
///
/// Says how the job went the one way a background job can: a notification
/// when a server comes up, and one when the job ends by itself - it finished,
/// it failed, it could not start at all. A job ended by `stop` says nothing:
/// the supervisor goes down with it, and the person who stopped it knows.
///
/// Its own troubles go into the job's log, since it has no stderr anybody
/// reads. Exits with the job's exit code - nobody reads that either, but a
/// supervisor that always said 0 would be one more place a failure goes quiet.
pub fn supervise(spec: Supervised) -> Result<()> {
    let mut job = job::Job::claim(&spec.app, &spec.command, true)?;
    let log = job.log_path().map(Path::to_path_buf);
    // The door as it is now: a gateway started later is picked up by `ps`,
    // which works the address out again when it shows it.
    let front_door = registry::gateway()?
        .and_then(|gateway| gateway.front_port)
        .map(|front| crate::front::address(&spec.app, front));
    let was_ready = Arc::new(AtomicBool::new(false));
    let ready = spec.ready.then(|| {
        let open = spec.open.then(|| crate::commands::exec::opener(front_door.clone()));
        let (app, command, dir, log) = (spec.app.clone(), spec.command.clone(), spec.dir.clone(), log.clone());
        let was_ready = Arc::clone(&was_ready);
        let party = spec.party.clone();
        let on_ready: job::OnReady = Box::new(move |address, elapsed| {
            was_ready.store(true, Ordering::SeqCst);
            if let Some(open) = open {
                open(address.clone(), elapsed);
            }
            let places = notify::Places {
                log: log.as_deref(),
                dir: &dir,
            };
            let toast = match &party {
                None => notify::ready(&app, &command, address.as_deref(), elapsed, &places),
                // The servers of one `up` are one piece of news: the last to
                // come up tells it.
                Some(party) => match party.all_up() {
                    Ok(Some(addresses)) => notify::up(&party.name, &addresses, elapsed),
                    Ok(None) => return None,
                    Err(err) => return Some(format!("cannot see whether all of {} is up: {err:#}", party.name)),
                },
            };
            notify::show(&toast).err().map(|err| format!("cannot show the notification: {err:#}"))
        });
        job::Ready {
            app: &spec.app,
            door: front_door.clone(),
            own: spec.own.clone(),
            patience: crate::commands::exec::ready_patience(),
            on_ready: Some(on_ready),
        }
    });
    let line = spec.program.join(" ");
    let program = if spec.itself {
        Program::Turnout(&spec.program)
    } else {
        Program::Shell(&line)
    };
    let result = job::run(program, &spec.dir, &[], Mode::Log, &spec.label, &mut job, ready);
    let (toast, code) = match result {
        Ok(outcome) => {
            let places = notify::Places {
                log: outcome.kept.as_deref().or(log.as_deref()),
                dir: &spec.dir,
            };
            let toast = if !outcome.failed() {
                ended_well(&spec, outcome.elapsed, was_ready.load(Ordering::SeqCst), &places)
            } else {
                let how = format!("{} after {}", describe_code(outcome.status.code()), human_duration(outcome.elapsed));
                notify::failed(&spec.app, &spec.command, &how, notify::reason(&outcome.tail).as_deref(), &places)
            };
            (toast, outcome.status.code().unwrap_or(1))
        }
        // The job never ran: the reason is turnout's own, and `run` has put
        // it where the job's output would have been.
        Err(err) => {
            let places = notify::Places {
                log: job.kept().or(log.as_deref()),
                dir: &spec.dir,
            };
            (notify::failed(&spec.app, &spec.command, "did not start", Some(&format!("{err:#}")), &places), 1)
        }
    };
    // After the end, by nature: this notification is about the end - unless
    // `stop` brought it, which the person who typed `stop` knows already.
    if registry::being_stopped(&registry::command_key(&spec.app, &spec.command)) {
        job.note("stopped by `turnout stop` - no notification");
    } else if let Err(err) = notify::show(&toast) {
        job.note(&format!("cannot show the notification: {err:#}"));
    }
    notify::settle();
    std::process::exit(code);
}

impl Party {
    /// The address of every app of the party, once all of them are up - to
    /// one of them, however many ask.
    ///
    /// Each writes down that it is up before it asks, so the last one to do
    /// so sees them all; two at the same moment both do, and the first to
    /// claim the run gets the answer.
    fn all_up(&self) -> Result<Option<Vec<(String, Option<String>)>>> {
        let apps = store::load_apps()?;
        let gateway = registry::gateway()?;
        let mut addresses = Vec::new();
        for app in &self.apps {
            match registry::load(&registry::command_key(app, "dev"))? {
                Some(entry) if entry.is_running() && entry.ready.is_some() => {
                    addresses.push((app.clone(), reach(&entry, &apps, gateway.as_ref()).1));
                }
                _ => return Ok(None),
            }
        }
        Ok(registry::first_to_tell(&self.name, &self.run)?.then_some(addresses))
    }
}

/// The notification for a job that ended with exit code 0.
///
/// A server that had come up and then ended by itself has *stopped* - the
/// news is that it no longer answers; anything else has *finished*.
fn ended_well(spec: &Supervised, elapsed: Duration, was_ready: bool, places: &notify::Places<'_>) -> notify::Toast {
    if was_ready {
        notify::stopped(&spec.app, &spec.command, &human_span(elapsed.as_secs()), places)
    } else {
        notify::finished(&spec.app, &spec.command, elapsed, spec.link.as_deref(), places)
    }
}

/// A job as `ps` and `status` report it.
#[derive(Serialize)]
pub struct JobView {
    /// What `ps` calls it: `myapp dev`, `gateway`, `tunnel db`.
    pub job: String,
    /// The app and the command; `null` for the gateway and a tunnel.
    pub app: Option<String>,
    pub command: Option<String>,
    /// `ready` (a server that came up, a tunnel that carries), `running`,
    /// `done`, `failed` or `gone`.
    pub state: &'static str,
    /// What keeps a running job from its work right now - a tunnel whose
    /// connection is down; `null` while all is well.
    pub trouble: Option<String>,
    /// The exit code of a job that ended by itself; `null` while it runs, and
    /// for one that was killed, vanished or never ran.
    pub exit_code: Option<i32>,
    /// The program could not be started at all - a missing directory, no
    /// shell to run it with. Such a job is `failed` with no exit code.
    pub never_ran: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub address: Option<String>,
    /// Started in the background: nobody's terminal is waiting on it.
    pub background: bool,
    pub started: String,
    pub ended: Option<String>,
    pub log: Option<PathBuf>,
}

impl JobView {
    pub fn is_running(&self) -> bool {
        matches!(self.state, "ready" | "running")
    }
}

/// Every job in the registry, running first - that is the question `ps`
/// answers - then by name.
pub fn views() -> Result<Vec<JobView>> {
    let mut entries = registry::list()?;
    entries.sort_by_key(|entry| (!entry.is_running(), entry.title()));
    let apps = store::load_apps()?;
    let gateway = registry::gateway()?;
    Ok(entries
        .iter()
        .map(|entry| {
            let status = entry.status();
            let running = status == Status::Running;
            let (port, address) = if running { reach(entry, &apps, gateway.as_ref()) } else { (None, None) };
            let (app, command) = match &entry.work {
                Work::Command { app, command } => (Some(app.clone()), Some(command.clone())),
                Work::Gateway { .. } | Work::Tunnel(_) => (None, None),
            };
            JobView {
                job: entry.title(),
                app,
                command,
                state: state_word(entry, status),
                trouble: entry.trouble.as_ref().filter(|_| running).map(|trouble| trouble.reason.clone()),
                exit_code: match status {
                    Status::Exited(exit) => exit.code(),
                    _ => None,
                },
                never_ran: status == Status::Exited(Exit::NeverRan),
                pid: running.then_some(entry.pid),
                port,
                address,
                background: entry.detached,
                started: crate::output::iso8601(entry.started),
                ended: entry.ended.as_ref().map(|ended| crate::output::iso8601(ended.at)),
                log: entry.log.clone(),
            }
        })
        .collect())
}

/// `turnout ps`.
pub fn ps(watch: bool, format: crate::cli::Format) -> Result<()> {
    if !watch {
        return crate::output::emit(format, &views()?, |jobs| table(jobs));
    }
    if !std::io::stdout().is_terminal() {
        bail!("--watch redraws a table on a terminal - without one, run `turnout ps` whenever you want a look");
    }
    let term = console::Term::stdout();
    loop {
        let frame = table(&views()?);
        let _ = term.clear_screen();
        println!("{frame}");
        println!("\nevery second - Ctrl+C to quit");
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// The `ps` table, as text.
fn table(jobs: &[JobView]) -> String {
    if jobs.is_empty() {
        return "No jobs. Start one in the background with `turnout dev --detach`.".to_string();
    }
    let now = registry::now();
    let mut rows = vec![["JOB", "STATE", "PID", "PORT", "ADDRESS", "TIME"].map(str::to_string)];
    // What keeps a running job from its work, under its row: a tunnel's lost
    // connection, a watch's failed deploy.
    let mut notes: Vec<Option<String>> = vec![None];
    for job in jobs {
        let since = |at: &str| crate::output::parse_iso8601(at).map(|at| human_span(now.saturating_sub(at)));
        let time = if job.is_running() {
            since(&job.started).unwrap_or_else(|| "-".to_string())
        } else {
            job.ended
                .as_deref()
                .and_then(since)
                .map_or_else(|| "-".to_string(), |span| format!("{span} ago"))
        };
        let mut state = match job.state {
            "failed" if job.never_ran => format!("failed ({})", Exit::NeverRan.describe()),
            "failed" => format!("failed ({})", describe_code(job.exit_code)),
            // A tunnel with trouble carries nothing; a watch whose deploy
            // failed still watches.
            _ if job.trouble.is_some() && job.app.is_none() => "down".to_string(),
            word => word.to_string(),
        };
        if job.background && job.is_running() {
            state.push_str(" (bg)");
        }
        rows.push([
            job.job.clone(),
            state,
            job.pid.map_or_else(|| "-".to_string(), |pid| pid.to_string()),
            job.port.map_or_else(|| "-".to_string(), |port| port.to_string()),
            job.address.clone().unwrap_or_else(|| "-".to_string()),
            time,
        ]);
        notes.push(job.trouble.as_ref().map(|trouble| format!("  ! {trouble}")));
    }
    let widths: Vec<usize> = (0..6)
        .map(|column| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0))
        .collect();
    let mut lines: Vec<String> = Vec::new();
    for (row, note) in rows.iter().zip(notes) {
        let mut line = String::new();
        for (column, cell) in row.iter().enumerate() {
            if column + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<width$}  ", width = widths[column]));
            }
        }
        lines.push(line.trim_end().to_string());
        lines.extend(note);
    }
    lines.join("\n")
}

/// What the STATE column says.
fn state_word(entry: &Entry, status: Status) -> &'static str {
    match status {
        Status::Running if entry.ready.is_some() && entry.trouble.is_none() => "ready",
        Status::Running => "running",
        Status::Exited(Exit::Code(0)) => "done",
        Status::Exited(_) => "failed",
        Status::Gone => "gone",
    }
}

/// How a job that ran ended: its exit code, or the signal that took it.
fn describe_code(code: Option<i32>) -> String {
    code.map_or(Exit::Killed, Exit::Code).describe()
}

/// Where a running job can be reached: its port and the address to use.
///
/// Worked out when shown rather than stored: the door opens and closes with
/// the gateway, and a dev server started before the gateway is still reachable
/// through the door once it opens.
pub(crate) fn reach(entry: &Entry, apps: &[crate::model::App], gateway: Option<&crate::model::Gateway>) -> (Option<u16>, Option<String>) {
    match &entry.work {
        Work::Gateway { ports, front_port, .. } => (front_port.or_else(|| ports.keys().next().copied()), front_port.map(crate::front::door)),
        Work::Tunnel(route) => (Some(route.local_port), Some(route.local())),
        Work::Command { app, command } => {
            let seen = entry.ready.as_ref().and_then(|ready| ready.url.clone());
            if command == "dev"
                && let Some(port) = apps.iter().find(|a| &a.name == app).and_then(|a| a.dev_port)
            {
                let door = gateway.and_then(|gateway| gateway.front_port).map(|front| crate::front::address(app, front));
                return (Some(port), door.or(seen).or_else(|| Some(format!("http://localhost:{port}"))));
            }
            (seen.as_deref().and_then(crate::utils::url_port), seen)
        }
    }
}

/// The records a name (and a command) points at.
///
/// `gateway` alone is the gateway, even when an app has that name too - its
/// jobs are reached by naming the command as well: `turnout logs gateway dev`.
/// `tunnel NAME` is the tunnel of that name when there is a record of one,
/// and `tunnel` alone every tunnel - an app called `tunnel` keeps its jobs
/// under the commands no tunnel is named after. No name is the app of the
/// current directory.
fn select(name: Option<String>, command: Option<String>) -> Result<(String, Vec<Entry>)> {
    if name.as_deref() == Some(registry::GATEWAY) && command.is_none() {
        let entries = registry::load(registry::GATEWAY)?.into_iter().collect();
        return Ok((registry::GATEWAY.to_string(), entries));
    }
    if name.as_deref() == Some(registry::TUNNEL) {
        match &command {
            None => return Ok((TUNNELS.to_string(), tunnels()?)),
            Some(tunnel) => {
                if let Some(entry) = registry::load(&registry::tunnel_key(tunnel))? {
                    return Ok((entry.title(), vec![entry]));
                }
            }
        }
    }
    let app = match name {
        Some(name) => name,
        None => {
            let apps = store::load_apps()?;
            match crate::commands::exec::app_here(&apps)? {
                Some(app) => app.name.clone(),
                None => bail!("not inside a known app directory - name the job, see `turnout ps`"),
            }
        }
    };
    let entries: Vec<Entry> = match &command {
        Some(command) => registry::load(&registry::command_key(&app, command))?.into_iter().collect(),
        None => registry::list()?.into_iter().filter(|entry| entry.app() == Some(app.as_str())).collect(),
    };
    Ok((command.map_or_else(|| app.clone(), |command| format!("{app} {command}")), entries))
}

/// `turnout logs`.
///
/// `failed` reads the copy the last failure left aside instead of the latest
/// run's log - the output a notification about a failure pointed at, still
/// there after the job ran again.
pub fn logs(name: Option<String>, command: Option<String>, follow: bool, lines: Option<usize>, failed: bool) -> Result<()> {
    let (what, entries) = select(name, command)?;
    if failed {
        return failed_log(&what, &entries, lines);
    }
    // The running job, when there is one - that is whose output is wanted -
    // otherwise the one that ran last.
    let Some(entry) = entries.into_iter().max_by_key(|entry| (entry.is_running(), entry.started)) else {
        bail!("{what} has not run yet - see `turnout ps`");
    };
    let Some(log) = entry.log.clone() else {
        bail!("{} writes to the terminal it runs in and keeps no log", entry.title());
    };
    let mut stdout = std::io::stdout().lock();
    let mut position = match lines {
        Some(count) => {
            for line in tail(&log, count)? {
                writeln!(stdout, "{line}")?;
            }
            std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
        }
        None => copy_from(&log, 0, &mut stdout)?,
    };
    if !follow {
        return Ok(());
    }
    // Until the job ends: a follow that outlived its job would be a second
    // Ctrl+C for nothing. The last read after it ends catches what it wrote
    // on the way out.
    loop {
        let current = registry::load(&entry.key())?;
        let alive = current.as_ref().is_some_and(|now| now.pid == entry.pid && now.is_running());
        // A new run of the same job truncates the file: start over with it.
        if std::fs::metadata(&log).is_ok_and(|meta| meta.len() < position) {
            position = 0;
        }
        position = copy_from(&log, position, &mut stdout)?;
        stdout.flush()?;
        if !alive {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The last `count` lines of the log `turnout logs NAME COMMAND -n COUNT`
/// prints - or, with `failed`, of the last failure's.
pub fn log_lines(name: Option<String>, command: Option<String>, count: usize, failed: bool) -> Result<Vec<String>> {
    let (what, entries) = select(name, command)?;
    let log = if failed {
        latest_failure(&what, &entries)?
    } else {
        let Some(entry) = entries.into_iter().max_by_key(|entry| (entry.is_running(), entry.started)) else {
            bail!("{what} has not run yet - see `turnout ps`");
        };
        entry
            .log
            .clone()
            .with_context(|| format!("{} writes to the terminal it runs in and keeps no log", entry.title()))?
    };
    tail(&log, count)
}

/// Of the jobs a name selects, the log of the one whose failure is the
/// latest - that is the one somebody who just saw a failure means.
fn latest_failure(what: &str, entries: &[Entry]) -> Result<std::path::PathBuf> {
    let latest = entries
        .iter()
        .filter_map(|entry| entry.log.as_deref().map(registry::failed_log))
        .filter_map(|kept| std::fs::metadata(&kept).and_then(|meta| meta.modified()).ok().map(|at| (at, kept)))
        .max_by_key(|(at, _)| *at);
    match latest {
        Some((_, kept)) => Ok(kept),
        None => bail!("{what} has no failure on record - a failed run keeps its log in failed/ beside the others"),
    }
}

/// `turnout logs --failed`: the output of the last failure.
fn failed_log(what: &str, entries: &[Entry], lines: Option<usize>) -> Result<()> {
    let kept = latest_failure(what, entries)?;
    let mut stdout = std::io::stdout().lock();
    match lines {
        Some(count) => {
            for line in tail(&kept, count)? {
                writeln!(stdout, "{line}")?;
            }
        }
        None => {
            copy_from(&kept, 0, &mut stdout)?;
        }
    }
    Ok(())
}

/// Copy a file from `position` to the end; returns the new position.
///
/// Only whole lines: a line the job is halfway through writing waits for the
/// next round rather than being printed in two pieces.
fn copy_from(path: &Path, position: u64, out: &mut impl Write) -> Result<u64> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(position),
        Err(err) => return Err(err).with_context(|| format!("cannot read {}", path.display())),
    };
    file.seek(SeekFrom::Start(position))?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)?;
    let whole = buffer.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    out.write_all(&buffer[..whole])?;
    Ok(position + whole as u64)
}

/// The last `count` lines of a file; none when there is no file.
pub(crate) fn tail(path: &Path, count: usize) -> Result<Vec<String>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut lines = std::collections::VecDeque::with_capacity(count);
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        if lines.len() == count {
            lines.pop_front();
        }
        if count > 0 {
            lines.push_back(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string());
        }
    }
    Ok(lines.into())
}

/// What a selection of every tunnel is called.
pub const TUNNELS: &str = "tunnels";

/// Every tunnel the registry holds a record of, in name order.
pub fn tunnels() -> Result<Vec<Entry>> {
    Ok(registry::list()?.into_iter().filter(|entry| entry.tunnel().is_some()).collect())
}

/// `turnout stop`, and `turnout gateway stop`.
pub fn stop(name: Option<String>, command: Option<String>) -> Result<()> {
    let (what, entries) = select(name, command)?;
    stop_entries(&what, entries)
}

/// Stop the running ones of `entries` and clear the records whose process is
/// gone; `what` names them all, for the line that says nothing ran.
/// `turnout stop` and `turnout tunnel stop` both end here.
pub fn stop_entries(what: &str, entries: Vec<Entry>) -> Result<()> {
    let is_gateway = what == registry::GATEWAY;
    let mut acted = false;
    for entry in entries {
        match entry.status() {
            Status::Running => {
                registry::mark_stopping(&entry.key(), entry.pid, entry.birth)?;
                end_job(&entry)?;
                registry::remove_if(&entry.key(), entry.pid, entry.birth)?;
                match &entry.work {
                    Work::Gateway { .. } => {
                        crate::journal::record("gateway.stop", None, None, None);
                        println!("Gateway stopped (pid {}).", entry.pid);
                    }
                    Work::Tunnel(route) => {
                        crate::journal::record("tunnel.stop", None, Some(&route.server), Some(&route.name));
                        println!("Closed {} - {} (pid {}).", entry.title(), route.describe(), entry.pid);
                    }
                    Work::Command { command, .. } => {
                        crate::journal::record("job.stop", entry.app(), None, Some(command));
                        println!("Stopped {} (pid {}).", entry.title(), entry.pid);
                    }
                }
                acted = true;
            }
            // Killed from outside, crashed, or the machine rebooted: the record
            // is all that is left, and it is stale rather than an error.
            Status::Gone => {
                registry::remove_if(&entry.key(), entry.pid, entry.birth)?;
                if is_gateway {
                    println!("The gateway (pid {}) was no longer running - cleared the stale record.", entry.pid);
                } else {
                    println!("{} (pid {}) was no longer running - cleared its record.", entry.title(), entry.pid);
                }
                acted = true;
            }
            // Ended by itself: its record is what `ps` shows about the last
            // run, and it goes when the next run takes the slot.
            Status::Exited(_) => {}
        }
    }
    if !acted {
        if is_gateway {
            println!("The gateway is not running.");
        } else if what == TUNNELS {
            println!("No tunnel is open.");
        } else {
            println!("Nothing of {what} is running.");
        }
    }
    Ok(())
}

/// End a running job and wait for it to go.
fn end_job(entry: &Entry) -> Result<()> {
    // A job in somebody's terminal is interrupted the way Ctrl+C there would,
    // so the turnout in that terminal gets to put it back; a detached one
    // has no terminal to put back and is terminated.
    let how = if entry.detached { Ending::Terminate } else { Ending::Interrupt };
    if cfg!(unix) && entry.group.is_none() && matches!(entry.work, Work::Command { .. }) {
        // turnout did not lead its process group, so the group is somebody
        // else's - a script's, a pipeline's - and signalling turnout alone
        // would leave the job's own process running without it.
        bail!(
            "{} runs in a terminal turnout does not own (pid {}) - stop it there with Ctrl+C",
            entry.title(),
            entry.pid
        );
    }
    signal(entry, how)?;
    let started = Instant::now();
    while lingers(entry) {
        if started.elapsed() > STOP_PATIENCE {
            // It was asked; it did not listen.
            signal(entry, Ending::Kill)?;
            // SIGKILL cannot be refused, only take a moment; the port a
            // server held is free once it is through.
            let killed = Instant::now();
            while lingers(entry) && killed.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(20));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Whether anything of the job is left to stop.
///
/// The recorded process is not the whole job. A detached job's is the
/// supervisor, which has no handler for SIGTERM and dies the moment it
/// arrives - while the dev server it runs may drain slowly or ignore the
/// signal and go on holding its port. `stop` used to escalate to SIGKILL only
/// while the supervisor lived, said "Stopped" at once, and left that server
/// running. The group the job leads holds the server too (Unix; Windows kills
/// the tree outright). A foreground turnout waits on its child and so lives
/// as long as it does: its own pid says enough, and its group may hold a
/// corpse its shell has not reaped yet.
fn lingers(entry: &Entry) -> bool {
    process::is_alive(entry.pid, entry.birth) || (entry.detached && entry.group.is_some_and(process::group_alive))
}

/// Signal a job, judging the outcome by the job rather than by the tool.
///
/// `taskkill /T` reports a failure whenever some process in the tree is gone
/// before it gets there - and in a job's tree that is the normal case: the
/// supervisor dies first, its job object takes the children with it, and
/// taskkill then fails to find them. Whether the stop worked is whether
/// anything of the job is left, so that is what is asked before an error is
/// believed.
fn signal(entry: &Entry, how: Ending) -> Result<()> {
    let Err(err) = process::end(entry.pid, entry.group, how) else {
        return Ok(());
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if !lingers(entry) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_span_reads_at_a_glance() {
        assert_eq!(human_span(0), "0s");
        assert_eq!(human_span(59), "59s");
        assert_eq!(human_span(60), "1m");
        assert_eq!(human_span(3599), "59m");
        assert_eq!(human_span(3600), "1h 00m");
        assert_eq!(human_span(3600 * 5 + 60 * 7), "5h 07m");
        assert_eq!(human_span(86400 * 2 + 3600 * 3), "2d 03h");
    }

    /// The preference reads the words `TURNOUT_UPDATE_CHECK` reads for all or
    /// nothing, and command names otherwise - with their case, because npm
    /// scripts have one.
    #[test]
    fn the_preference_reads_all_nothing_or_names() {
        let names = |value: &str| Preference::parse(value);
        for all in ["all", "ALL", "1", "true", "yes", "on", " all "] {
            assert!(names(all).all, "{all}");
            assert!(names(all).covers("dev") && names(all).covers("storybook"), "{all}");
        }
        for none in ["", "  ", "0", "false", "no", "off", "none"] {
            assert!(!names(none).covers("dev") && !names(none).covers("build"), "{none:?}");
        }
        let some = names("build, deploy storybook");
        assert!(some.covers("build") && some.covers("deploy") && some.covers("storybook"));
        assert!(some.covers("build-next"), "build covers every build type");
        assert!(!names("build-next").covers("build"), "a type covers itself alone");
        assert!(!some.covers("dev"));
        assert!(!names("Build").covers("build"), "names keep their case");
        // `all` among names is still all.
        assert!(names("dev,all").covers("lint"));
    }

    /// A name no app has is reported, so a typo does not silently match
    /// nothing; the built-in commands are always known.
    #[test]
    fn a_misspelt_preference_is_reported() {
        let preference = Preference::parse("biuld,deploy,storybook,dev");
        let has = |name: &str| name == "storybook";
        assert_eq!(preference.unknown(&has).collect::<Vec<_>>(), ["biuld"]);
    }

    /// `--detach` and `--foreground` decide; the preference only fills in on
    /// a quiet console, never in front of a pipe or `-v`.
    ///
    /// Reads the environment, so the preference itself is not set here: the
    /// integration suite exercises it in a child process.
    #[test]
    fn the_flags_decide_before_the_preference() {
        use crate::cli::Console;
        let any = |_: &str| false;
        let detach = Console {
            detach: true,
            ..Console::default()
        };
        let foreground = Console {
            foreground: true,
            ..Console::default()
        };
        let verbose = Console {
            verbose: true,
            ..Console::default()
        };
        assert_eq!(placement("build", detach, Mode::Stream, &any), Placement::Asked);
        assert_eq!(placement("build", foreground, Mode::Quiet, &any), Placement::Here);
        // Forced quiet (`TURNOUT_CONSOLE`) still yields to `-v`.
        assert_eq!(placement("build", verbose, Mode::Quiet, &any), Placement::Here);
        assert_eq!(placement("build", Console::default(), Mode::Stream, &any), Placement::Here);
    }

    /// The tail keeps the end of the file, no more lines than asked, and
    /// drops the carriage return a Windows tool leaves on every line.
    #[test]
    fn the_tail_is_the_end_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.log");
        std::fs::write(&path, "one\r\ntwo\nthree\nfour\n").unwrap();
        assert_eq!(tail(&path, 2).unwrap(), ["three", "four"]);
        assert_eq!(tail(&path, 10).unwrap(), ["one", "two", "three", "four"]);
        assert!(tail(&path, 0).unwrap().is_empty());
        assert!(tail(&dir.path().join("missing.log"), 3).unwrap().is_empty());
    }

    /// Following copies whole lines only, and picks up where it left off.
    #[test]
    fn following_copies_whole_lines_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.log");
        std::fs::write(&path, "first\nhalf").unwrap();
        let mut out = Vec::new();
        let position = copy_from(&path, 0, &mut out).unwrap();
        assert_eq!(out, b"first\n");
        std::fs::write(&path, "first\nhalf done\n").unwrap();
        let position = copy_from(&path, position, &mut out).unwrap();
        assert_eq!(out, b"first\nhalf done\n");
        assert_eq!(position, 16);
    }
}
