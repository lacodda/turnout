use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::job::{self, Mode};
use crate::model::App;
use crate::store;

/// How long `dev` waits for a server to announce itself before deciding it
/// never will and handing the console over to it.
///
/// Generous on purpose: a cold Next build on a big project takes its time, and
/// falling back to streaming early would defeat the quiet console for exactly
/// the slow starts it exists for. When the server does answer sooner - and
/// Vite answers in under a second - none of this waiting happens.
const READY_PATIENCE: Duration = Duration::from_secs(90);

/// Shortens the wait above, in milliseconds.
///
/// Ninety seconds is the right answer for a person and an impossible one for a
/// test: without this the fallback to streaming would be argued for and never
/// run. Undocumented in the CLI, for the same reason as [`job::MODE_ENV`].
const PATIENCE_ENV: &str = "TURNOUT_READY_PATIENCE_MS";

pub(crate) fn ready_patience() -> Duration {
    std::env::var(PATIENCE_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(READY_PATIENCE, Duration::from_millis)
}

/// What the caller wants from the console.
#[derive(Clone, Default)]
pub struct Options {
    /// Streaming, the background, or this terminal whatever the preference.
    pub console: crate::cli::Console,
    /// Open the app's front door once the dev server is up.
    pub open: bool,
    /// Variables to take from another store for this run (`--with`).
    pub with: Vec<String>,
}

/// Whether a command finishes rather than serves: a build of any type,
/// `test` and `lint`. These run under a loader until they end, and without
/// the gateway's address or the stand's variables - a variable in the
/// process environment overrides every dotenv file whatever the mode, and a
/// bundle built here must not bake in localhost or the stand this machine
/// happens to point at. A build type is a build like the default one:
/// `build-next` runs exactly as `build` does (v1.6.0).
pub(crate) fn finishes(command_name: &str) -> bool {
    crate::model::is_build(command_name) || matches!(command_name, "test" | "lint")
}

/// The variables a command of `app` runs with, besides the ones turnout sets
/// itself: what `turnout env` holds for the stand the app points at, then
/// what `--with` brings for this run, a later one winning a name.
///
/// What `turnout env` holds is not for a command that [`finishes`], for the
/// reason the gateway's address is not; the build a deploy runs gets the
/// variables of the stand it goes to instead. What `--with` brings is the
/// run's own, typed for it, and reaches every command - a `build-next` that
/// was given a token before it became a build keeps getting it.
fn stand_variables(app: &App, command_name: &str, with: &[String]) -> Result<Vec<(String, String)>> {
    let mut variables = Vec::new();
    if !finishes(command_name)
        && let Some(server) = store::load_state()?.bindings.get(&app.name)
    {
        let stored = crate::envset::values(&app.name, server)?;
        if !stored.is_empty() {
            let plural = if stored.len() == 1 { "" } else { "s" };
            eprintln!("[{}] {} variable{plural} of '{server}' (turnout env)", app.name, stored.len());
        }
        variables.extend(stored);
    }
    let brought = crate::with::fetch_all(with)?;
    if !brought.is_empty() {
        let plural = if brought.len() == 1 { "" } else { "s" };
        eprintln!("[{}] {} variable{plural} from sefy (--with)", app.name, brought.len());
    }
    variables.extend(brought);
    Ok(variables)
}

/// `turnout build`: the app's default build, or with `--type` its
/// `build-TYPE` - the same run `turnout run build-TYPE` makes.
pub fn build(build_type: Option<String>, app_name: Option<String>, options: Options) -> Result<()> {
    let build_type = build_type.filter(|kind| !kind.trim().is_empty());
    if let Some(kind) = &build_type {
        crate::model::validate_build_type(kind)?;
    }
    run(&crate::model::build_command(build_type.as_deref()), app_name, options)
}

/// A command of an app, ready to start: everything that can refuse it has
/// been asked. A group is prepared whole before its first server starts.
pub(crate) struct Launch {
    pub app: String,
    pub dir: std::path::PathBuf,
    /// The command line, placeholders filled in.
    pub line: String,
    pub env: Vec<(String, String)>,
    /// The dev port a `dev` runs on, and whether its command says so.
    port: Option<u16>,
    port_mentioned: bool,
    /// The address to report when the server names none.
    pub own: Option<String>,
}

/// Prepare `command_name` of an app: its port, its directory, its variables -
/// and that nothing is in its way.
pub(crate) fn prepare(apps: &mut [App], app_name: &str, command_name: &str, with: &[String]) -> Result<Launch> {
    let index = apps
        .iter()
        .position(|app| app.name == app_name)
        .ok_or_else(|| anyhow::anyhow!("no app named '{app_name}' - see `turnout app list`"))?;
    // A described app's commands are in its turnout.json.
    apps[index].ensure_readable()?;
    let is_dev = command_name == "dev";
    // `dev` is where the app gets its port: fixed once, saved, and from then
    // on the front door knows where `{name}.localhost` goes.
    if is_dev && apps[index].dev_port.is_none() {
        let Some(port) = crate::front::dev_port_for(apps, &apps[index].name) else {
            bail!(
                "{} for a dev server - pin one with `turnout app edit {} --dev-port PORT`",
                crate::front::why_none_is_free(crate::front::DEV_PORTS, apps),
                apps[index].name
            );
        };
        apps[index].dev_port = Some(port);
        store::save_apps(apps)?;
    }
    let app = &apps[index];
    let Some(command_line) = app.commands.get(command_name) else {
        return Err(missing_command(app, command_name));
    };
    let dir = crate::utils::project_dir(Path::new(&app.path))?;
    let line = crate::envfile::substitute(command_line, app)?;
    // Before a single line is printed: a job that is already running is the
    // whole answer, and the port notes below would only bury it.
    job::ensure_free(&crate::registry::command_key(&app.name, command_name))?;
    let port = app.dev_port.filter(|_| is_dev);
    if let Some(port) = port {
        clear_dev_port(&app.name, port)?;
    }
    // The gateway address rides along as a variable for `dev` and for any
    // custom command - but not for one that [`finishes`]: a build of any
    // type, `test` or `lint`.
    //
    // The app's own variables go first: what turnout sets itself - the
    // gateway's address, the dev port - is this machine's, and wins a name.
    let mut env = stand_variables(app, command_name, with)?;
    if !finishes(command_name)
        && let Some(url) = app.gateway_url()
    {
        env.push((app.gateway_env_name().to_string(), url));
    }
    if let Some(port) = port {
        env.push(("PORT".to_string(), port.to_string()));
    }
    Ok(Launch {
        app: app.name.clone(),
        dir,
        port,
        port_mentioned: port.is_some_and(|port| line.contains(&port.to_string()) || command_line.contains("{port}")),
        own: app.dev_port.map(|port| format!("http://localhost:{port}")),
        line,
        env,
    })
}

impl Launch {
    /// Say what is about to run and where it will answer; `door` is the port
    /// of the gateway's front door, when it is open.
    ///
    /// Status goes to stderr so the command's own stdout stays clean for pipes.
    /// Under a loader it is the one line that says what is being run at all.
    pub fn announce(&self, door: Option<u16>) {
        let app = &self.app;
        eprintln!("[{app}] {}", self.line);
        let Some(port) = self.port else { return };
        match door {
            Some(front) => eprintln!("[{app}] {} -> dev server port {port}", crate::front::address(app, front)),
            None => eprintln!("[{app}] dev server port {port} (PORT, {{port}}) - start the gateway for http://{app}.localhost"),
        }
        if !self.port_mentioned {
            eprintln!("[{app}] note: the dev command does not mention {{port}} - a server that ignores PORT stays on its own port");
        }
    }

    pub fn env(&self) -> Vec<(&str, String)> {
        self.env.iter().map(|(name, value)| (name.as_str(), value.clone())).collect()
    }
}

/// Run a named command of an app in its project directory.
/// Exits with the child's exit code, so turnout is transparent in scripts.
pub fn run(command_name: &str, app_name: Option<String>, options: Options) -> Result<()> {
    let mut apps = store::load_apps()?;
    let app_name = resolve(&apps, app_name)?.name.clone();
    let launch = prepare(&mut apps, &app_name, command_name, &options.with)?;
    // A long-running server gets the ready detector; a command that finishes
    // gets a spinner and its elapsed time. `run` is the open case: a custom
    // command is as likely to be `storybook` as `codegen`, and waiting for a
    // ready signal that never comes costs nothing but the patience above,
    // after which it streams like the old pass-through did.
    let long_running = !finishes(command_name);
    let mode = Mode::resolve(
        if long_running { Mode::UntilReady } else { Mode::Quiet },
        options.console.verbose,
        job::on_terminal(),
    );
    let is_command = |name: &str| apps.iter().any(|app| app.commands.contains_key(name));
    let placement = crate::commands::jobs::placement(command_name, options.console, mode, &is_command);

    let door = crate::registry::gateway()?.and_then(|gateway| gateway.front_port);
    launch.announce(door);
    if options.open && !long_running {
        // Not an error: the flag is harmless here, and refusing `turnout build
        // --open` would only make a habit of typing it a failure.
        eprintln!("[{}] note: --open waits for a server to come up; '{command_name}' is not one", app_name);
    }

    let label = label_for(command_name, &app_name);
    if placement.detached() {
        return crate::commands::jobs::detach(crate::commands::jobs::Detach {
            app: &app_name,
            command: command_name,
            dir: &launch.dir,
            env: &launch.env(),
            label: &label,
            ready: long_running,
            own: launch.own.clone(),
            open: options.open && long_running,
            itself: false,
            program: vec![launch.line.clone()],
            link: None,
            party: None,
            preferred: placement == crate::commands::jobs::Placement::Preferred,
        });
    }
    let front_door = door.map(|front| crate::front::address(&app_name, front));
    let ready = long_running.then(|| job::Ready {
        app: &app_name,
        door: front_door.clone(),
        own: launch.own.clone(),
        patience: ready_patience(),
        // The browser opens the moment the server answers, not a poll later:
        // the detector is the only thing in the process that knows when that
        // is. Every long-running command gets this, not `dev` alone - a
        // custom `storybook` command is as much a server as `dev` is, and
        // that is exactly why `run` carries the flag too.
        on_ready: options.open.then(|| opener(front_door)),
    });
    let mut job = job::Job::claim(&app_name, command_name, false)?;
    let outcome = job::run(job::Program::Shell(&launch.line), &launch.dir, &launch.env(), mode, &label, &mut job, ready)?;

    // 130 is the conventional "interrupted" exit; the raw Windows status for
    // Ctrl+C is a negative NTSTATUS nobody's scripts check for.
    let code = if crate::term::interrupted() {
        130
    } else {
        outcome.status.code().unwrap_or(1)
    };
    std::process::exit(code);
}

/// What to say when the app has no command by that name - for a build, which
/// build types it does have, since `--type` is the likely slip.
fn missing_command(app: &App, command_name: &str) -> anyhow::Error {
    let add = format!("add it with `turnout app edit {0} --command {command_name}=CMD`", app.name);
    if crate::model::is_build(command_name) {
        let types = app
            .build_types()
            .into_iter()
            .filter(|kind| app.commands.contains_key(&crate::model::build_command(Some(kind))))
            .collect::<Vec<_>>();
        let has = match (app.commands.contains_key(crate::model::BUILD), types.is_empty()) {
            (_, true) => String::new(),
            (true, false) => format!(" - it builds by default and as {}", types.join(", ")),
            (false, false) => format!(" - it builds as {} (`turnout build {} --type {}`)", types.join(", "), app.name, types[0]),
        };
        return anyhow::anyhow!("app '{}' has no '{command_name}' command{has}; {add}", app.name);
    }
    anyhow::anyhow!("app '{}' has no '{command_name}' command - {add}", app.name)
}

/// Make sure nothing else sits on the app's dev port before `dev` starts.
///
/// No job of the app runs - `ensure_free` said so - so whatever listens there
/// is not turnout's: a dev server a closed terminal left behind, or one
/// started by hand. Starting over it is the worst of both: the new server
/// moves on to another port, the front door keeps routing to the old one,
/// and the browser shows yesterday's code with no error anywhere. So the
/// holder is named before anything starts, and in a terminal `dev` offers to
/// end it; elsewhere it stops and says how.
fn clear_dev_port(app: &str, port: u16) -> Result<()> {
    let Some(holder) = crate::ports::holder(port) else {
        return Ok(());
    };
    // Its birth, taken with its pid: what is ended after the yes must be
    // what was asked about.
    let found = holder.pid.zip(holder.birth).filter(|_| crate::pick::interactive());
    if let Some((pid, birth)) = found
        && crate::pick::confirm_destructive(
            format!(
                "Dev port {port} of '{app}' is held by {}, which turnout did not start. End it?",
                holder.describe()
            ),
            false,
        )?
    {
        if crate::commands::doctor::end_holder(pid, birth, port)? {
            eprintln!("[{app}] ended {} - dev port {port} is free", holder.describe());
            return Ok(());
        }
        // Gone by itself while the question waited, or something else took
        // the port: whatever holds it now was not asked about.
        let Some(holder) = crate::ports::holder(port) else {
            return Ok(());
        };
        bail!(
            "dev port {port} of '{app}' is held by {} now, which turnout did not start and nobody was asked about - run `turnout dev {app}` again",
            holder.describe()
        );
    }
    bail!(
        "dev port {port} of '{app}' is held by {}, which turnout did not start - a dev server left behind, or one started by hand. \
         Over it, the front door would keep showing that one. End it (`turnout doctor --fix`), or pin another port with `turnout app edit {app} --dev-port PORT`",
        holder.describe()
    )
}

/// What `--open` does once the server answers: open its front door, or say
/// why there is none to open.
pub(crate) fn opener(front_door: Option<String>) -> job::OnReady {
    Box::new(move |_, _| {
        match &front_door {
            Some(url) => {
                if let Err(err) = crate::front::open_in_browser(url) {
                    eprintln!("note: cannot open {url}: {err:#}");
                }
            }
            None => eprintln!("note: --open needs the gateway's front door - start it with `turnout gateway start`"),
        }
        None
    })
}

/// What the loader calls the job: an action in progress, named after the
/// command rather than after the shell line, which is already on screen above.
pub(crate) fn label_for(command_name: &str, app: &str) -> String {
    if let Some(Some(kind)) = crate::model::build_type_of(command_name) {
        return format!("Building {app} ({kind})");
    }
    let verb = match command_name {
        "build" => "Building",
        "test" => "Testing",
        "lint" => "Linting",
        "dev" => "Starting",
        other => return format!("Running {other} for {app}"),
    };
    format!("{verb} {app}")
}

/// Explicit name wins; otherwise the app whose path contains the current
/// directory (deepest match), so `turnout dev` works from inside a project.
/// Outside any known project a terminal gets a picker instead of an error.
pub(crate) fn resolve(apps: &[App], name: Option<String>) -> Result<&App> {
    match name {
        Some(name) => apps
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| anyhow::anyhow!("no app named '{name}' - see `turnout app list`")),
        None => {
            if let Some(app) = app_here(apps)? {
                return Ok(app);
            }
            crate::pick::ensure_interactive("not inside a known app directory - pass the app name or see `turnout app list`")?;
            let picked = crate::pick::app(apps, &store::load_state()?, "App")?;
            apps.iter().find(|a| a.name == picked).ok_or_else(|| anyhow::anyhow!("no app named '{picked}'"))
        }
    }
}

/// The app whose directory holds the current one (deepest match), if any.
pub(crate) fn app_here(apps: &[App]) -> Result<Option<&App>> {
    let cwd = std::env::current_dir()?;
    // Canonicalize both sides: on macOS temp paths reach the app through
    // symlinks (/var -> /private/var), so raw prefix comparison lies.
    let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    Ok(apps
        .iter()
        .filter(|a| {
            let path = Path::new(&a.path);
            let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            cwd.starts_with(&path)
        })
        .max_by_key(|a| a.path.len()))
}

#[cfg(test)]
mod tests {
    use super::label_for;

    /// The loader line reads as an action, and a custom command that has no
    /// verb of its own still gets a sentence rather than a bare name.
    #[test]
    fn the_loader_names_the_job_as_an_action() {
        assert_eq!(label_for("build", "myapp"), "Building myapp");
        assert_eq!(label_for("test", "myapp"), "Testing myapp");
        assert_eq!(label_for("lint", "myapp"), "Linting myapp");
        assert_eq!(label_for("dev", "myapp"), "Starting myapp");
        assert_eq!(label_for("storybook", "myapp"), "Running storybook for myapp");
        assert_eq!(label_for("build-next", "myapp"), "Building myapp (next)");
    }
}
