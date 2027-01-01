use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use dialoguer::{Input, MultiSelect};
use serde::Serialize;

use crate::cli::{AppCommand, Format};
use crate::commands::app_wizard;
use crate::described::{self, Described};
use crate::model::{App, Server, validate_name};
use crate::templates::{self, Named};
use crate::{output, pick, store};

pub fn run(command: AppCommand) -> Result<()> {
    match command {
        AppCommand::Add {
            name,
            path,
            port,
            env_var,
            env_file,
            dev_port,
            dist,
            commands,
            servers,
            template,
        } => add(
            name,
            path,
            port,
            env_var,
            env_file,
            dev_port,
            DistFlags::parse(dist)?,
            commands,
            servers,
            template,
        ),
        AppCommand::Templates { name, format } => templates(name, format),
        AppCommand::List { format } => list(format),
        AppCommand::Show { name, format } => show(&resolve(name, "Show app")?, format),
        AppCommand::Edit {
            name,
            path,
            port,
            env_var,
            env_file,
            dev_port,
            dist,
            commands,
            add_servers,
            rm_servers,
            any_server,
            template,
        } => {
            let name = resolve(name, "Edit app")?;
            let allow = AllowList {
                add: &add_servers,
                remove: &rm_servers,
                any: any_server,
            };
            edit(
                &name,
                path,
                port,
                env_var,
                env_file,
                dev_port,
                DistFlags::parse(dist)?,
                commands,
                allow,
                template,
            )
        }
        AppCommand::Remove { name, assume_yes } => {
            let name = resolve(name, "Remove app")?;
            remove(&name, assume_yes)
        }
    }
}

/// Take the app name as given, or let the user pick one.
fn resolve(name: Option<String>, prompt: &str) -> Result<String> {
    match name {
        Some(name) => Ok(name),
        None => pick::app(&store::load_apps()?, &store::load_state()?, prompt),
    }
}

/// `--dist`, as given: the default build's directory, and the directories
/// of build types (`--dist next=dist-next`, `--dist next=` to take one away).
#[derive(Default)]
struct DistFlags {
    default: Option<String>,
    types: Vec<(String, String)>,
}

impl DistFlags {
    /// A value with `=` names a build type's directory - the `--command`
    /// spelling; one without names the default build's. Each at most once:
    /// the second of two would silently win.
    fn parse(given: Vec<String>) -> Result<Self> {
        let mut flags = Self::default();
        for value in given {
            match value.split_once('=') {
                Some((kind, dir)) => {
                    crate::model::validate_build_type(kind).map_err(|error| anyhow::anyhow!("--dist {value}: {error:#}"))?;
                    if flags.types.iter().any(|(given, _)| given == kind) {
                        bail!("--dist names the build type '{kind}' twice - give it one directory");
                    }
                    flags.types.push((kind.to_string(), dir.trim().to_string()));
                }
                None if flags.default.is_some() => {
                    bail!("--dist is given twice for the default build - a build type's directory is --dist TYPE=DIR")
                }
                None => flags.default = Some(value),
            }
        }
        Ok(flags)
    }

    fn is_empty(&self) -> bool {
        self.default.is_none() && self.types.is_empty()
    }

    fn apply(self, app: &mut App) {
        if self.default.is_some() {
            app.dist_dir = self.default;
        }
        for (kind, dir) in self.types {
            if dir.is_empty() {
                app.dists.remove(&kind);
            } else {
                app.dists.insert(kind, dir);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn add(
    name: Option<String>,
    path: Option<PathBuf>,
    port: Option<u16>,
    env_var: Option<String>,
    env_file: Option<String>,
    dev_port: Option<u16>,
    dist: DistFlags,
    overrides: Vec<String>,
    servers: Vec<String>,
    template: Option<String>,
) -> Result<()> {
    if let Some((dir, described)) = described_project(name.as_deref(), path.as_deref())? {
        if template.is_some() {
            bail!(
                "{} describes the app, and a project that describes itself takes no template - change the file instead",
                dir.join(described::FILE).display()
            );
        }
        let flags = described::Flags {
            port,
            env_var: env_var.as_deref(),
            env_file: env_file.as_deref(),
            dev_port,
            dist: dist.default.as_deref(),
            dists: &dist.types,
            commands: &overrides,
        };
        return add_described(&dir, described, &flags, &servers);
    }
    let mut apps = store::load_apps()?;
    let known = store::load_servers()?;
    let wizard = name.is_none() || path.is_none();
    if wizard {
        pick::ensure_interactive("app name and --path are required")?;
    }

    let name = match name {
        Some(name) => name,
        None => Input::new()
            .with_prompt("App name")
            .validate_with(|s: &String| validate_name(s).map_err(|e| e.to_string()))
            .interact_text()?,
    };
    validate_name(&name)?;
    if apps.iter().any(|a| a.name == name) {
        bail!("app '{name}' already exists");
    }
    if store::load_groups()?.iter().any(|g| g.name == name) {
        bail!("a group named '{name}' already exists - app names must not clash with group names");
    }

    // The wizard walks every field; the flags decide the rest on their own.
    let mut app = App {
        name: name.clone(),
        path: String::new(),
        commands: BTreeMap::new(),
        dist_dir: None,
        dists: Default::default(),
        gateway_port: None,
        gateway_env: None,
        env_file: None,
        dev_port: None,
        servers: Vec::new(),
        described: false,
        description: None,
    };

    // The gateway port is settled before anything asks for it: the form's
    // questions about the variable and the dotenv file are only worth asking
    // when there is an address to carry, and `report_env_file` below writes
    // that address the moment the app is saved. `--port` is looked at first -
    // a pinned port needs nothing handed out, and handing one out first made
    // `app add x --port 8000` fail whenever the gateway range was full, with an error
    // telling the user to pin one with `--port`. `--port 0` is an app that
    // wants no listener at all. A pinned dev port is not handed out as the
    // gateway port either.
    let pinned_dev_port = dev_port.filter(|port| *port != 0);
    app.gateway_port = match port {
        Some(port) => {
            if port != 0 {
                crate::front::ensure_port_is_free(&apps, port, &name)?;
            }
            (port != 0).then_some(port)
        }
        None => {
            let mut holders = apps.clone();
            holders.push(App {
                dev_port: pinned_dev_port,
                ..app.clone()
            });
            assign_gateway_port(&holders, &name)?
        }
    };

    if wizard {
        let around = app_wizard::Surroundings {
            others: apps.clone(),
            known: known.clone(),
            adding: true,
            template: template.clone(),
        };
        app_wizard::walk(&mut app, &around)?;
        // Flags passed alongside the wizard still have the last word.
        apply_flags(
            &mut app,
            &apps,
            &known,
            path,
            port,
            env_var,
            env_file,
            dev_port,
            dist,
            &overrides,
            AllowList {
                add: &servers,
                ..AllowList::default()
            },
        )?;
    } else {
        let path = path.expect("without a path the run is a wizard");
        let dir = crate::utils::project_dir(&path)?;
        app.path = dir.display().to_string();
        let project = dir.as_path();
        // What the form would propose, taken as it is: the template the
        // project matches, or the one named. The flags below still have the
        // last word.
        let (named, detected) = match template.as_deref() {
            Some(given) => (templates::named(given)?, false),
            None => {
                let mut all = templates::all()?;
                match templates::detect(project, &all) {
                    Some(at) => (Some(all.swap_remove(at)), true),
                    None => (None, false),
                }
            }
        };
        apply_template(&mut app, templates::propose(project, named.as_ref().map(|named| &named.template)));
        if let Some(named) = &named {
            let found = if detected {
                format!(" (found by {}; --template picks another)", named.template.detect.describe())
            } else {
                String::new()
            };
            println!("Template '{}': {}{found}.", named.name, named.template.description);
        }
        apply_flags(
            &mut app,
            &apps,
            &known,
            None,
            port,
            env_var,
            env_file,
            dev_port,
            dist,
            &overrides,
            AllowList {
                add: &servers,
                ..AllowList::default()
            },
        )?;
    }

    apps.push(app.clone());
    apps.sort_by(|a, b| a.name.cmp(&b.name));
    store::save_apps(&apps)?;
    crate::journal::record("app.add", Some(&name), None, None);
    println!("App '{name}' added.");
    report_env_file(&app);
    Ok(())
}

/// The project being added and what its turnout.json says, when it has one.
///
/// The directory is `--path`, or the current one when no name is given - the
/// whole of `turnout app add` in a clone. A name that is not the file's,
/// with no `--path`, is another app being added from here: the form takes it,
/// and its first question refuses this directory if it is the one answered.
fn described_project(name: Option<&str>, path: Option<&Path>) -> Result<Option<(PathBuf, Described)>> {
    let dir = match path {
        Some(path) => crate::utils::project_dir(path)?,
        None => crate::utils::project_dir(&std::env::current_dir()?)?,
    };
    let read = described::read(&dir);
    if path.is_none() && name.is_some() {
        // Whether the name is the file's is only known once it reads.
        return Ok(read.ok().flatten().filter(|d| Some(d.name.as_str()) == name).map(|d| (dir, d)));
    }
    let Some(described) = read? else { return Ok(None) };
    if let Some(name) = name.filter(|name| *name != described.name) {
        bail!(
            "{} names the app '{}', not '{name}' - leave the name out, or change it in the file",
            dir.join(described::FILE).display(),
            described.name
        );
    }
    Ok(Some((dir, described)))
}

/// `app add` for a project that describes itself: nothing asked, the file
/// read as it is. Run again - after a `git pull`, or over an app added by
/// hand before the file existed - it brings the entry in line with the file
/// instead of refusing a name that is already there.
fn add_described(dir: &Path, described: Described, flags: &described::Flags, servers: &[String]) -> Result<()> {
    described::refuse_flags(&described, flags)?;
    let mut apps = store::load_apps()?;
    let known = store::load_servers()?;
    let name = described.name.clone();
    let path = dir.display().to_string();
    let index = match apps.iter().position(|a| a.name == name) {
        Some(index) if same_dir(&apps[index].path, dir) => Some(index),
        Some(index) => bail!(
            "turnout already has an app called '{name}', at {} - `turnout app edit {name} --path {path}` moves it here, \
             or `turnout app remove {name}` frees the name",
            apps[index].path
        ),
        None => None,
    };
    if index.is_none() {
        if let Some(other) = apps.iter().find(|a| a.described && same_dir(&a.path, dir)) {
            bail!(
                "the project at {path} is in the catalog as '{}' already - put that name back in {}, \
                 or `turnout app remove {}` first",
                other.name,
                described::FILE,
                other.name
            );
        }
        if store::load_groups()?.iter().any(|g| g.name == name) {
            bail!("a group named '{name}' already exists - app names must not clash with group names");
        }
    }
    let others: Vec<App> = apps.iter().filter(|a| a.name != name).cloned().collect();
    let mut app = match index {
        Some(index) => apps[index].clone(),
        None => App {
            name: name.clone(),
            path: path.clone(),
            commands: BTreeMap::new(),
            dist_dir: None,
            dists: Default::default(),
            gateway_port: None,
            gateway_env: None,
            env_file: None,
            dev_port: None,
            servers: Vec::new(),
            described: false,
            description: None,
        },
    };
    let adopted = index.is_some() && !app.described;
    // The machine's part: the gateway port's number, a dev port the file
    // leaves to it, commands of its own, the servers it may use.
    let file_dev_port = described.dev_port;
    let dev_port = file_dev_port
        .or(flags.dev_port.filter(|p| *p != 0))
        .or(app.dev_port.filter(|_| flags.dev_port != Some(0)));
    if let Some(port) = dev_port {
        crate::front::ensure_port_is_free(&others, port, &name)?;
    }
    let mut assigned = None;
    let gateway_port = match (&described.env_var, flags.port) {
        (None, _) => None,
        (Some(_), Some(port)) => {
            crate::front::ensure_port_is_free(&others, port, &name)?;
            Some(port)
        }
        (Some(_), None) if app.gateway_port.is_some() => app.gateway_port,
        (Some(_), None) => {
            let mut holders = others.clone();
            holders.push(App { dev_port, ..app.clone() });
            assigned = assign_gateway_port(&holders, &name)?;
            assigned
        }
    };
    crate::front::ensure_own_ports_differ(&name, gateway_port, dev_port)?;
    app.gateway_port = gateway_port;
    app.dev_port = if file_dev_port.is_some() { None } else { dev_port };
    apply_overrides(&mut app.commands, flags.commands)?;
    AllowList {
        add: servers,
        ..AllowList::default()
    }
    .apply(&mut app, &known)?;
    app.described = true;
    app.description = None;
    described::apply(&mut app);
    app.ensure_readable()?;

    match index {
        Some(index) => apps[index] = app.clone(),
        None => {
            apps.push(app.clone());
            apps.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }
    store::save_apps(&apps)?;
    let summary = described_summary(&described);
    match index {
        None => {
            crate::journal::record("app.add", Some(&name), None, None);
            println!("App '{name}' added, as {} describes it: {summary}.", described::FILE);
        }
        Some(_) if adopted => {
            crate::journal::record("app.edit", Some(&name), None, None);
            println!(
                "App '{name}' is described by its {} now: {summary}. What the file names replaces what the catalog held.",
                described::FILE
            );
        }
        Some(_) => println!("App '{name}' is in the catalog already, as {} describes it: {summary}.", described::FILE),
    }
    if let Some(port) = assigned {
        println!("Gave it gateway port {port}: the file names {}.", app.gateway_env_name());
    }
    report_env_file(&app);
    Ok(())
}

/// What a project's file decides, in a line.
fn described_summary(described: &Described) -> String {
    let mut parts = Vec::new();
    parts.push(match described.commands.len() {
        0 => "no commands".to_string(),
        _ => format!("commands {}", described.commands.keys().cloned().collect::<Vec<_>>().join(", ")),
    });
    if let Some(dist) = &described.dist {
        parts.push(format!("dist {dist}"));
    }
    for (kind, dist) in &described.dists {
        parts.push(format!("the {kind} build in {dist}"));
    }
    parts.push(match &described.env_var {
        Some(var) => format!("the gateway's address in {var}"),
        None => "no gateway port".to_string(),
    });
    if let Some(port) = described.dev_port {
        parts.push(format!("dev port {port}"));
    }
    if let Some(stand) = &described.stand {
        parts.push(format!("a stand on port {}", stand.port));
    }
    parts.join(", ")
}

/// Whether two paths are one directory, as the catalog writes them.
fn same_dir(a: impl AsRef<Path>, b: impl AsRef<Path>) -> bool {
    let resolve = |p: &Path| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (a, b) = (resolve(a.as_ref()), resolve(b.as_ref()));
    if cfg!(windows) {
        a.as_os_str().to_string_lossy().to_lowercase() == b.as_os_str().to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

/// An app as `app list`, `app show` and `status` report it.
#[derive(Serialize)]
pub struct AppView {
    pub name: String,
    pub path: String,
    /// Whether the project directory is still there.
    pub path_exists: bool,
    /// The server the app is bound to for development.
    pub server: Option<String>,
    /// The paths that go to another server than the rest, and to which.
    pub routes: BTreeMap<String, String>,
    /// How many variables it has for each server (`turnout env`).
    pub variables: BTreeMap<String, usize>,
    /// The app's name behind the front door: the address to open and share.
    pub address: String,
    /// The port the dev server listens on, once the first `dev` fixed it.
    pub dev_port: Option<u16>,
    /// The app's own gateway port, and the URL on it - the spare way in.
    pub gateway_port: Option<u16>,
    pub gateway_url: Option<String>,
    /// The variable that carries the gateway URL to the app's commands, and
    /// the dotenv file turnout keeps it in.
    pub env_var: String,
    pub env_file: String,
    pub dist: Option<String>,
    /// What each build type leaves when it is not `dist`, by type.
    pub dists: BTreeMap<String, String>,
    /// The build types the app knows: a `build-TYPE` command, or a
    /// directory named for the type.
    pub build_types: Vec<String>,
    pub commands: BTreeMap<String, String>,
    /// The servers the app may use; empty means any.
    pub servers: Vec<String>,
    /// The project describes itself in its turnout.json, and what it names
    /// above is read from there.
    pub described: bool,
    /// Why that file could not be read, when it could not.
    pub unreadable: Option<String>,
    /// The stand the file describes: what a target of the app runs and asks.
    pub stand: Option<described::Stand>,
}

impl AppView {
    /// `door` is the front door's port, when the gateway has one open.
    pub fn new(app: &App, state: &crate::model::State, variables: &[crate::envset::EnvSet], door: Option<u16>) -> Self {
        Self {
            name: app.name.clone(),
            path: app.path.clone(),
            path_exists: Path::new(&app.path).is_dir(),
            server: state.bindings.get(&app.name).cloned(),
            routes: state.routes.get(&app.name).cloned().unwrap_or_default(),
            variables: variables
                .iter()
                .filter(|set| set.app == app.name)
                .map(|set| (set.server.clone(), set.variables.len()))
                .collect(),
            address: crate::front::address(&app.name, door.unwrap_or(crate::front::PORT)),
            dev_port: app.dev_port,
            gateway_port: app.gateway_port,
            gateway_url: app.gateway_url(),
            env_var: app.gateway_env_name().to_string(),
            env_file: app.env_file_name().to_string(),
            dist: app.dist_dir.clone(),
            dists: app.dists.clone(),
            build_types: app.build_types(),
            commands: app.commands.clone(),
            servers: app.servers.clone(),
            described: app.described,
            unreadable: app.unreadable().map(str::to_string),
            stand: app.stand().cloned(),
        }
    }
}

/// Every app as a view, in catalog order.
pub fn views() -> Result<Vec<AppView>> {
    let state = store::load_state()?;
    let variables = store::load_env()?;
    let door = front_door()?;
    Ok(store::load_apps()?.iter().map(|app| AppView::new(app, &state, &variables, door)).collect())
}

/// The port the running gateway's front door opened on, if it did.
fn front_door() -> Result<Option<u16>> {
    Ok(crate::registry::gateway()?.and_then(|gateway| gateway.front_port))
}

fn list(format: Format) -> Result<()> {
    output::emit(format, &views()?, |apps| {
        if apps.is_empty() {
            return "No apps yet - run `turnout app add`.".to_string();
        }
        let width = apps.iter().map(|a| a.name.len()).max().unwrap_or(0);
        let path_width = apps.iter().map(|a| a.path.len()).max().unwrap_or(0);
        let lines: Vec<String> = apps
            .iter()
            .map(|app| {
                // The name, then the spare port behind it. The port used to be
                // stuck straight onto the path with no separator -
                // `/home/me/web:7100` reads as part of the directory.
                let spare = app.gateway_port.map(|p| format!(" (spare :{p})")).unwrap_or_default();
                let mut server = app.server.as_deref().map(|server| format!("  -> {server}")).unwrap_or_default();
                for (path, other) in &app.routes {
                    server.push_str(&format!(", {path} -> {other}"));
                }
                format!("{:width$}  {:path_width$}  {}{spare}{server}", app.name, app.path, app.address)
            })
            .collect();
        lines.join("\n")
    })
}

fn show(name: &str, format: Format) -> Result<()> {
    let apps = store::load_apps()?;
    let app = AppView::new(find(&apps, name)?, &store::load_state()?, &store::load_env()?, front_door()?);
    output::emit(format, &app, |app| {
        let mut lines = vec![app.name.clone(), format!("  Path:     {}", app.path)];
        if !app.path_exists {
            lines.push("            (warning: directory no longer exists)".to_string());
        }
        if app.described {
            lines.push(match &app.unreadable {
                Some(why) => format!("  File:     {} does not read - {why}", described::FILE),
                None => format!(
                    "  File:     {} describes the app - its commands, dist, variable and stand are read from there",
                    described::FILE
                ),
            });
        }
        lines.push(match &app.server {
            Some(server) => format!("  Server:   {server}"),
            None => format!("  Server:   none - bind one with `turnout use {} SERVER`", app.name),
        });
        for (path, server) in &app.routes {
            lines.push(format!("            {path} -> {server}"));
        }
        // The front door first, the port second: the name is the address to use
        // and to share, the port is the way in when the door is shut.
        lines.push(match app.dev_port {
            Some(port) => format!("  Address:  {} (dev server port {port})", app.address),
            None => format!("  Address:  {} (dev server port assigned on the first `turnout dev`)", app.address),
        });
        lines.push(match &app.gateway_url {
            Some(url) => format!("  Spare:    {url} (the app's own gateway port)"),
            None => "  Spare:    none - this app has no gateway port".to_string(),
        });
        lines.push(format!("  Env:      {} -> {}", app.env_var, app.env_file));
        if !app.variables.is_empty() {
            let kept: Vec<String> = app.variables.iter().map(|(server, count)| format!("{count} for {server}")).collect();
            lines.push(format!("  Vars:     {} - `turnout env list --app {}`", kept.join(", "), app.name));
        }
        if let Some(dist) = &app.dist {
            lines.push(format!("  Dist:     {dist}"));
        }
        if !app.build_types.is_empty() {
            // Each type with what it runs and what it leaves: a type with no
            // command of its own is built elsewhere and only deployed.
            let types: Vec<String> = app
                .build_types
                .iter()
                .map(|kind| {
                    let leaves = app.dists.get(kind).or(app.dist.as_ref()).map_or("no directory yet", String::as_str);
                    let runs = if app.commands.contains_key(&crate::model::build_command(Some(kind))) {
                        ""
                    } else {
                        ", built elsewhere"
                    };
                    format!("{kind} -> {leaves}{runs}")
                })
                .collect();
            lines.push(format!("  Builds:   {}", types.join(", ")));
        }
        if app.commands.is_empty() {
            lines.push("  Commands: none".to_string());
        } else {
            lines.push("  Commands:".to_string());
            lines.push(commands_text(&app.commands).trim_end().to_string());
        }
        if let Some(stand) = &app.stand {
            let health = stand.health.as_deref().map(|path| format!(", asked {path}")).unwrap_or_default();
            lines.push(format!(
                "  Stand:    port {}{health}, put to work with `{}` - a target puts it on a server",
                stand.port, stand.restart
            ));
            if let Some(before) = &stand.before {
                lines.push(format!("            its data is copied with `{before}` before a deploy writes"));
            }
        }
        // An empty allow-list forbids nothing: `use` takes any server.
        lines.push(if app.servers.is_empty() {
            "  Servers:  any - no allow-list".to_string()
        } else {
            format!("  Servers:  {}", app.servers.join(", "))
        });
        lines.join("\n")
    })
}

#[allow(clippy::too_many_arguments)]
fn edit(
    name: &str,
    path: Option<PathBuf>,
    port: Option<u16>,
    env_var: Option<String>,
    env_file: Option<String>,
    dev_port: Option<u16>,
    dist: DistFlags,
    overrides: Vec<String>,
    allow: AllowList,
    template: Option<String>,
) -> Result<()> {
    let mut apps = store::load_apps()?;
    let known = store::load_servers()?;
    let index = apps.iter().position(|a| a.name == name).ok_or_else(|| unknown_app(name))?;
    let no_flags = template.is_none()
        && path.is_none()
        && port.is_none()
        && env_var.is_none()
        && env_file.is_none()
        && dev_port.is_none()
        && dist.is_empty()
        && overrides.is_empty()
        && allow.is_empty();

    // Ports are checked against every app but this one, which is free to keep
    // the port it already holds.
    let others: Vec<App> = apps.iter().filter(|a| a.name != name).cloned().collect();
    let mut app = apps[index].clone();

    // What a described app's file says is edited in the file; the flags have
    // the machine's part. A move takes the app to another clone of the same
    // project, which has to describe it the same way.
    let file = if app.described {
        let described = match &path {
            Some(path) => {
                let dir = crate::utils::project_dir(path)?;
                match described::read(&dir)? {
                    Some(described) if described.name == name => described,
                    Some(described) => bail!(
                        "{} names the app '{}', not '{name}' - an app described by its file moves to another clone of the same project",
                        dir.join(described::FILE).display(),
                        described.name
                    ),
                    None => bail!(
                        "'{name}' is described by {}, and {} has none - `turnout app remove {name}` and add it again to describe it by hand",
                        described::FILE,
                        dir.display()
                    ),
                }
            }
            None => {
                app.ensure_readable()?;
                app.described_by().expect("a described app that reads").clone()
            }
        };
        let flags = described::Flags {
            port,
            env_var: env_var.as_deref(),
            env_file: env_file.as_deref(),
            dev_port,
            dist: dist.default.as_deref(),
            dists: &dist.types,
            commands: &overrides,
        };
        described::refuse_flags(&described, &flags)?;
        if template.is_some() {
            bail!(
                "'{name}' is described by its {}, and a project that describes itself takes no template - change the file instead",
                described::FILE
            );
        }
        Some(described)
    } else {
        None
    };

    // A template goes on first, from the directory the app is moving to when
    // it moves; every other flag still has the last word over it.
    if let Some(given) = &template {
        let Some(named) = templates::named(given)? else {
            bail!("--template {} has nothing to apply - an app's commands change with --command", templates::NONE);
        };
        let dir = match &path {
            Some(path) => crate::utils::project_dir(path)?,
            None => PathBuf::from(&app.path),
        };
        apply_template(&mut app, templates::propose(&dir, Some(&named.template)));
        println!("Template '{}' applied: {}.", named.name, named.template.description);
    }

    if no_flags {
        pick::ensure_interactive("nothing to change: pass flags to edit non-interactively")?;
        let around = app_wizard::Surroundings {
            others,
            known,
            adding: false,
            template: None,
        };
        match &file {
            Some(described) => app_wizard::walk_described(&mut app, described, &around)?,
            None => app_wizard::walk(&mut app, &around)?,
        }
    } else {
        apply_flags(&mut app, &others, &known, path, port, env_var, env_file, dev_port, dist, &overrides, allow)?;
    }
    if app.described {
        // Read again from where the app is now.
        app.description = None;
        described::apply(&mut app);
        app.ensure_readable()?;
    }
    let before = std::mem::replace(&mut apps[index], app);
    store::save_apps(&apps)?;
    crate::journal::record("app.edit", Some(name), None, None);
    println!("App '{name}' updated.");
    // A file turnout stops keeping loses its block before the new one is
    // written: in the same file under another spelling, the write puts it back.
    if crate::envfile::path_of(&before) != crate::envfile::path_of(&apps[index]) {
        report_forgotten_env_file(&before);
    }
    report_env_file(&apps[index]);
    Ok(())
}

fn remove(name: &str, assume_yes: bool) -> Result<()> {
    let mut apps = store::load_apps()?;
    let removed = find(&apps, name)?.clone();
    let confirmed = pick::confirm_destructive(format!("Remove app '{name}' from the catalog?"), assume_yes)?;
    if !confirmed {
        println!("Cancelled.");
        return Ok(());
    }
    apps.retain(|a| a.name != name);
    store::save_apps(&apps)?;

    let mut groups = store::load_groups()?;
    let mut touched = Vec::new();
    for group in groups.iter_mut() {
        if group.apps.iter().any(|a| a == name) {
            group.apps.retain(|a| a != name);
            touched.push(group.name.clone());
        }
    }
    // A group emptied by this removal disappears with it - and from the state
    // too, as `group remove` takes it: left as the last switch, it made the
    // next `use -` fail with "no app or group named" a name nobody removed.
    let emptied: Vec<String> = groups.iter().filter(|g| g.apps.is_empty()).map(|g| g.name.clone()).collect();
    if !touched.is_empty() {
        groups.retain(|g| !g.apps.is_empty());
        store::save_groups(&groups)?;
        println!("Removed '{name}' from groups: {}.", touched.join(", "));
    }
    if !emptied.is_empty() {
        println!("Removed the groups it emptied: {}.", emptied.join(", "));
    }
    // A target names exactly one app; without it there is nothing left to
    // deploy, so it goes too.
    let mut targets = store::load_targets()?;
    let dropped: Vec<String> = targets.iter().filter(|t| t.app == name).map(|t| t.name.clone()).collect();
    if !dropped.is_empty() {
        targets.retain(|t| t.app != name);
        store::save_targets(&targets)?;
        println!("Removed targets: {}.", dropped.join(", "));
    }
    // Nothing points from it any more, and `use -` has nothing to go back to.
    let mut state = store::load_state()?;
    state.forget_app(name);
    for group in &emptied {
        state.forget_name(group);
    }
    store::save_state(&state)?;
    // Its variables are its own: nothing else reads them.
    let forgotten = crate::envset::forget(|set| set.app == name)?;
    if forgotten > 0 {
        println!("Removed its {forgotten} stored variable(s) from the keyring.");
    }
    crate::journal::record("app.remove", Some(name), None, None);
    // The freed gateway port goes to the next app added, and the block left
    // behind would point this project at that app's gateway.
    report_forgotten_env_file(&removed);
    println!("App '{name}' removed. The rest of the project on disk is untouched.");
    Ok(())
}

/// Put the flags onto an app, whichever command they came from.
///
/// `add` and `edit` take the same set, so they apply it the same way: a flag
/// that is absent leaves the field as it stands. `others` is every app whose
/// ports must not be taken - for `edit` that is the catalog minus this app.
#[allow(clippy::too_many_arguments)]
fn apply_flags(
    app: &mut App,
    others: &[App],
    known: &[Server],
    path: Option<PathBuf>,
    port: Option<u16>,
    env_var: Option<String>,
    env_file: Option<String>,
    dev_port: Option<u16>,
    dist: DistFlags,
    overrides: &[String],
    allow: AllowList,
) -> Result<()> {
    if let Some(path) = path {
        app.path = crate::utils::project_dir(&path)?.display().to_string();
    }
    // Both ports are settled before either is checked against the app's own
    // other one, so `--port 5100 --dev-port 7100` swaps the two cleanly.
    // 0 hands a port back: a gateway port for an app that should talk to a
    // stand directly, with no listener of its own; a dev port for the next
    // `dev` to assign afresh.
    let gateway_port = port.map_or(app.gateway_port, |port| (port != 0).then_some(port));
    let pinned_dev_port = dev_port.map_or(app.dev_port, |port| (port != 0).then_some(port));
    for pinned in [port, dev_port].into_iter().flatten().filter(|port| *port != 0) {
        crate::front::ensure_port_is_free(others, pinned, &app.name)?;
    }
    crate::front::ensure_own_ports_differ(&app.name, gateway_port, pinned_dev_port)?;
    app.gateway_port = gateway_port;
    app.dev_port = pinned_dev_port;
    if let Some(env_var) = env_var {
        app.gateway_env = Some(validate_env_name(env_var)?);
    }
    if let Some(env_file) = env_file {
        app.env_file = Some(validate_env_file(env_file)?);
    }
    dist.apply(app);
    apply_overrides(&mut app.commands, overrides)?;
    allow.apply(app, known)
}

/// What a command asks of an app's allow-list.
#[derive(Default)]
struct AllowList<'a> {
    add: &'a [String],
    remove: &'a [String],
    /// Lift the list: the app may use any server.
    any: bool,
}

impl AllowList<'_> {
    fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty() && !self.any
    }

    /// An empty allow-list allows every server, so removing the last entry
    /// widens "only prod" into "anything". That used to happen as a side
    /// effect of `--rm-server`; it is refused, and asked for by name with
    /// `--any-server` - the same rule `server remove` keeps.
    fn apply(self, app: &mut App, known: &[Server]) -> Result<()> {
        if self.any {
            app.servers.clear();
            return Ok(());
        }
        validate_servers(self.add, known)?;
        for server in self.add {
            if !app.servers.contains(server) {
                app.servers.push(server.clone());
            }
        }
        let restricted = !app.servers.is_empty();
        app.servers.retain(|s| !self.remove.contains(s));
        if restricted && app.servers.is_empty() {
            bail!(
                "removing {} would empty the allow-list of '{1}', and an empty allow-list allows any server - \
                 to let '{1}' use any server, say so with `turnout app edit {1} --any-server`",
                self.remove.join(", "),
                app.name
            );
        }
        Ok(())
    }
}

fn find<'a>(apps: &'a [App], name: &str) -> Result<&'a App> {
    apps.iter().find(|a| a.name == name).ok_or_else(|| unknown_app(name))
}

fn unknown_app(name: &str) -> anyhow::Error {
    anyhow::anyhow!("no app named '{name}' - see `turnout app list`")
}

pub(super) fn print_commands(commands: &BTreeMap<String, String>) {
    print!("{}", commands_text(commands));
}

fn commands_text(commands: &BTreeMap<String, String>) -> String {
    // Script names come from package.json and can be longer than the roles.
    let width = commands.keys().map(|n| n.len()).max().unwrap_or(0).max(8);
    commands.iter().map(|(name, cmd)| format!("    {name:width$} {cmd}\n")).collect()
}

/// Apply NAME=CMD pairs; an empty CMD removes the command.
fn apply_overrides(commands: &mut BTreeMap<String, String>, overrides: &[String]) -> Result<()> {
    for spec in overrides {
        let (name, cmd) = spec
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("invalid command '{spec}': expected NAME=CMD"))?;
        if name.is_empty() {
            bail!("invalid command '{spec}': expected NAME=CMD");
        }
        if cmd.is_empty() {
            commands.remove(name);
        } else {
            commands.insert(name.to_string(), cmd.to_string());
        }
    }
    Ok(())
}

fn validate_servers(names: &[String], known: &[Server]) -> Result<()> {
    for name in names {
        if !known.iter().any(|s| &s.name == name) {
            bail!("no server named '{name}' - see `turnout server list`");
        }
    }
    Ok(())
}

pub(super) fn pick_servers(known: &[Server], current: &[String]) -> Result<Vec<String>> {
    let items: Vec<&str> = known.iter().map(|s| s.name.as_str()).collect();
    let defaults: Vec<bool> = known.iter().map(|s| current.contains(&s.name)).collect();
    let picked = MultiSelect::new()
        // Said in the prompt, because an empty list is not "none": it lifts
        // the restriction altogether.
        .with_prompt("Allowed servers (space to toggle, enter to accept; none picked allows any server)")
        .items(&items)
        .defaults(&defaults)
        .interact()?;
    Ok(picked.into_iter().map(|i| known[i].name.clone()).collect())
}

/// Bring the app's dotenv file in step and say what happened. A file that
/// cannot be written is reported, not fatal: the catalog is already saved.
fn report_env_file(app: &App) {
    use crate::envfile::Outcome;
    match crate::envfile::write(app) {
        Ok(Outcome::Written(assignment)) => println!("Wrote {} ({assignment}).", crate::envfile::path_of(app).display()),
        Ok(Outcome::Removed) => println!("Removed the gateway line from {}.", crate::envfile::path_of(app).display()),
        Ok(Outcome::Unchanged | Outcome::Nothing) => {}
        Err(error) => eprintln!("warning: {error:#}"),
    }
}

/// Take turnout's block out of a dotenv file it no longer keeps, and say so.
/// Not fatal, like [`report_env_file`]: the catalog is already saved.
fn report_forgotten_env_file(app: &App) {
    match crate::envfile::forget(app) {
        Ok(crate::envfile::Outcome::Removed) => println!(
            "Removed the gateway line from {} - turnout no longer keeps that file.",
            crate::envfile::path_of(app).display()
        ),
        Ok(_) => {}
        Err(error) => eprintln!("warning: {error:#}"),
    }
}

/// A variable name a shell and a dotenv parser both accept.
pub(crate) fn validate_env_name(name: String) -> Result<String> {
    let name = name.trim().to_string();
    let valid = !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        bail!("'{name}' is not a variable name: letters, digits and underscores, not starting with a digit");
    }
    Ok(name)
}

/// A dotenv file name inside the project: no directories, no absolute paths.
pub(crate) fn validate_env_file(file: String) -> Result<String> {
    let file = file.trim().to_string();
    if file.is_empty() || file.contains(['/', '\\']) {
        bail!("'{file}' is not a file name in the project directory - pass a bare name such as .env.development.local");
    }
    Ok(file)
}

/// Lay what a template proposes over `app`: what it names replaces what the
/// app held, what it leaves out stays. The variable and the dotenv file only
/// for an app with a gateway port - without one there is no address to carry.
pub(crate) fn apply_template(app: &mut App, proposal: templates::Proposal) {
    app.commands.extend(proposal.commands);
    if proposal.dist.is_some() {
        app.dist_dir = proposal.dist;
    }
    app.dists.extend(proposal.dists);
    if app.gateway_port.is_some() {
        if let Some(var) = proposal.env_var {
            app.gateway_env = Some(var);
        }
        if let Some(file) = proposal.env_file {
            // The default stays implicit, so the catalog keeps following it.
            app.env_file = (file != crate::model::DEFAULT_ENV_FILE).then_some(file);
        }
    }
}

/// A template as `app templates` reports it.
#[derive(Serialize)]
struct TemplateView {
    name: String,
    /// `built-in`, or the file it was read from.
    origin: String,
    description: String,
    /// What marks a project as one of these, in a line; empty when the
    /// template is chosen only by name.
    found_by: String,
    template: templates::Template,
}

impl TemplateView {
    fn new(named: &Named) -> Self {
        Self {
            name: named.name.clone(),
            origin: match &named.origin {
                templates::Origin::BuiltIn => "built-in".to_string(),
                templates::Origin::File(path) => path.display().to_string(),
            },
            description: named.template.description.clone(),
            found_by: named.template.detect.describe(),
            template: named.template.clone(),
        }
    }
}

/// `app templates` as a whole: every template, the one the current directory
/// matches, and where a person's own go.
#[derive(Serialize)]
struct TemplatesView {
    templates: Vec<TemplateView>,
    /// The template the current directory matches, when it matches one.
    here: Option<String>,
    /// The directory a person's templates are read from.
    dir: String,
}

/// `app templates`: the list, or one template written out as its file.
fn templates(name: Option<String>, format: Format) -> Result<()> {
    if let Some(name) = name {
        let Some(named) = templates::named(&name)? else {
            bail!(
                "'{}' is no template but the answer for none - `turnout app templates` lists them",
                templates::NONE
            );
        };
        if format.json {
            println!("{}", output::json(&TemplateView::new(&named))?);
        } else {
            print!("{}", templates::to_file(&named.template)?);
        }
        return Ok(());
    }
    let all = templates::all()?;
    let here = std::env::current_dir()
        .ok()
        .and_then(|dir| templates::detect(&dir, &all))
        .map(|at| all[at].name.clone());
    let view = TemplatesView {
        templates: all.iter().map(TemplateView::new).collect(),
        here,
        dir: templates::user_dir()?.display().to_string(),
    };
    output::emit(format, &view, |view| {
        let width = view.templates.iter().map(|t| t.name.len()).max().unwrap_or(0);
        let mut lines: Vec<String> = view
            .templates
            .iter()
            .map(|t| {
                let mark = if view.here.as_deref() == Some(t.name.as_str()) { "*" } else { " " };
                let origin = if t.origin == "built-in" { String::new() } else { format!("  [{}]", t.origin) };
                format!("{mark} {:width$}  {}{origin}", t.name, t.description)
            })
            .collect();
        lines.push(String::new());
        lines.push(match &view.here {
            Some(name) => format!("* this directory: `turnout app add` here starts from '{name}'."),
            None => "This directory matches no template.".to_string(),
        });
        lines.push(format!(
            "Your own go in {} as NAME.json - `turnout app templates NAME` prints one to start from.",
            view.dir
        ));
        lines.join("\n")
    })
}

/// The gateway port a newly registered app gets, handed out by turnout.
///
/// Since v0.18.0 the user is not asked: a gateway port is an implementation
/// detail of the front door, and any free number does the job. Exhausting
/// the range is a real error rather than a silent app with no address, and
/// it says why - apps, listeners, or ports the OS reserved - while `--port`
/// names a specific one for whoever needs it.
fn assign_gateway_port(apps: &[App], name: &str) -> Result<Option<u16>> {
    crate::front::free_gateway_port(apps).map(Some).ok_or_else(|| {
        anyhow::anyhow!(
            "{} for a gateway port - pin one with `turnout app add {name} --port PORT`",
            crate::front::why_none_is_free(crate::front::GATEWAY_PORTS, apps)
        )
    })
}
