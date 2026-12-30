//! `up` and `down`: the dev servers of a whole group, started in the
//! background with one command and stopped with another.
//!
//! What `turnout dev APP --detach` does, for every app of the group - and
//! then it waits until each of them answers, because "started" is not what
//! anybody wants to know. The waiting is only looking: Ctrl+C ends it, and
//! the servers go on.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::commands::exec::{self, Launch};
use crate::commands::jobs::{self, Detach, Party};
use crate::commands::use_cmd::members;
use crate::model::Group;
use crate::progress::{Step, human_duration};
use crate::registry::{self, Entry, Status};
use crate::{pick, store};

const DEV: &str = "dev";

/// Between two looks at the servers that are still coming up.
const LOOK_EVERY: Duration = Duration::from_millis(100);

pub fn up(name: Option<String>) -> Result<()> {
    let mut apps = store::load_apps()?;
    let groups = store::load_groups()?;
    let name = match name {
        Some(name) => name,
        None if groups.is_empty() => {
            bail!("no groups yet - `turnout group add NAME --app APP` makes one, and `turnout up APP` starts one app")
        }
        None => one_of(&groups.iter().collect::<Vec<_>>(), "Start")?,
    };

    let mut serving = Vec::new();
    let mut without = Vec::new();
    for app in members(&name, &apps, &groups)? {
        app.ensure_readable()?;
        let list = if app.commands.contains_key(DEV) { &mut serving } else { &mut without };
        list.push(app.name.clone());
    }
    if serving.is_empty() {
        bail!("nothing of '{name}' has a dev command - `turnout app edit APP --command dev=CMD` adds one");
    }

    // Every one of them is ready to start before the first one does: half a
    // group up is a front end with nothing behind it.
    let mut launches: Vec<Launch> = Vec::new();
    for app in &serving {
        if !registry::load(&registry::command_key(app, DEV))?.is_some_and(|entry| entry.is_running()) {
            let launch = exec::prepare(&mut apps, app, DEV, &[]).with_context(|| format!("nothing of '{name}' was started"))?;
            launches.push(launch);
        }
    }

    let clock = Instant::now();
    let gateway = registry::gateway()?;
    let door = gateway.as_ref().and_then(|gateway| gateway.front_port);
    let party = Party {
        name: name.clone(),
        apps: serving.clone(),
        run: format!("{}-{}", std::process::id(), crate::process::own_birth()),
    };
    let mut fates: Vec<(String, Fate)> = Vec::new();
    for launch in &launches {
        launch.announce(door);
        let started = jobs::spawn(&Detach {
            app: &launch.app,
            command: DEV,
            dir: &launch.dir,
            env: &launch.env(),
            label: &exec::label_for(DEV, &launch.app),
            ready: true,
            own: launch.own.clone(),
            open: false,
            itself: false,
            program: vec![launch.line.clone()],
            link: None,
            preferred: false,
            party: Some(&party),
        });
        match started {
            Ok(_) => crate::journal::record("job.detach", Some(&launch.app), None, Some(DEV)),
            // The others are not worth less for it: they start, and the end
            // says which one did not.
            Err(err) => fates.push((launch.app.clone(), Fate::Failed(format!("{err:#}"), None))),
        }
    }

    let step = Step::start(format!("Starting {name} ..."));
    let patience = exec::ready_patience();
    while fates.len() < serving.len() {
        let late = clock.elapsed() >= patience;
        for app in &serving {
            if fates.iter().any(|(settled, _)| settled == app) {
                continue;
            }
            let entry = registry::load(&registry::command_key(app, DEV))?;
            let mine = launches.iter().any(|launch| &launch.app == app);
            if let Some(fate) = fate_of(entry, mine.then(|| clock.elapsed()), late) {
                fates.push((app.clone(), fate));
            }
        }
        let waiting: Vec<&str> = serving
            .iter()
            .filter(|app| !fates.iter().any(|(settled, _)| settled == *app))
            .map(String::as_str)
            .collect();
        if !waiting.is_empty() {
            step.update(format!("Starting {name} · waiting for {}", waiting.join(", ")));
            std::thread::sleep(LOOK_EVERY);
        }
    }
    step.clear();

    let failed: Vec<&str> = fates
        .iter()
        .filter(|(_, fate)| matches!(fate, Fate::Failed(..)))
        .map(|(app, _)| app.as_str())
        .collect();
    for (app, fate) in &fates {
        if let Fate::Failed(how, entry) = fate {
            eprintln!("{app} {DEV}: {how}");
            if let Some(entry) = entry {
                jobs::replay(entry)?;
            }
        }
    }
    let width = serving.iter().chain(&without).map(|app| app.chars().count()).max().unwrap_or(0);
    println!("{name}:");
    for app in &serving {
        let (_, fate) = fates.iter().find(|(settled, _)| settled == app).expect("every one has settled");
        println!("  {app:width$}  {}", fate.said(app, &apps, gateway.as_ref())?);
    }
    for app in &without {
        println!("  {app:width$}  has no dev command - left out");
    }
    if door.is_none() {
        println!("The gateway is not running, so the apps reach no stand through it - `turnout gateway start`.");
    }
    if !failed.is_empty() {
        let rest = if failed.len() < serving.len() {
            format!(" - the rest is up, and `turnout down {name}` stops it")
        } else {
            String::new()
        };
        bail!("{} of '{name}' did not come up{rest}", failed.join(", "));
    }
    Ok(())
}

pub fn down(name: Option<String>) -> Result<()> {
    let apps = store::load_apps()?;
    let groups = store::load_groups()?;
    let name = match name {
        Some(name) => name,
        None => {
            // One group is usually up, and that is the one meant.
            let mut up = Vec::new();
            for group in &groups {
                if !servers_of(&group.apps)?.is_empty() {
                    up.push(group);
                }
            }
            if up.is_empty() {
                println!("No group is up.");
                return Ok(());
            }
            one_of(&up, "Stop")?
        }
    };
    let of: Vec<String> = members(&name, &apps, &groups)?.iter().map(|app| app.name.clone()).collect();
    jobs::stop_entries(&name, servers_of(&of)?)
}

/// The running dev servers of these apps.
fn servers_of(apps: &[String]) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for app in apps {
        entries.extend(registry::load(&registry::command_key(app, DEV))?.filter(Entry::is_running));
    }
    Ok(entries)
}

/// The group meant when none was named: the only one there is, or the one
/// picked.
fn one_of(groups: &[&Group], prompt: &str) -> Result<String> {
    if let [group] = groups {
        return Ok(group.name.clone());
    }
    if !pick::interactive() {
        let names: Vec<&str> = groups.iter().map(|group| group.name.as_str()).collect();
        bail!("name the group: {}", names.join(", "));
    }
    pick::group(&groups.iter().map(|group| (*group).clone()).collect::<Vec<_>>(), prompt)
}

/// How a server of the group turned out.
enum Fate {
    /// It answers; after how long, when this run started it.
    Up(Box<Entry>, Option<Duration>),
    /// It runs and has not said it is up. Some servers never do.
    Silent,
    /// It is not running: how it ended, and its record for the output.
    Failed(String, Option<Box<Entry>>),
}

/// Where a server is by its record; `None` while it is still coming up.
/// `took` is how long it has been, when this run started it.
fn fate_of(entry: Option<Entry>, took: Option<Duration>, late: bool) -> Option<Fate> {
    let Some(entry) = entry else {
        return Some(Fate::Failed("was stopped while it was starting".to_string(), None));
    };
    match entry.status() {
        Status::Running if entry.ready.is_some() => Some(Fate::Up(Box::new(entry), took)),
        Status::Running => late.then_some(Fate::Silent),
        Status::Exited(exit) => Some(Fate::Failed(format!("ended ({})", exit.describe()), Some(Box::new(entry)))),
        Status::Gone => Some(Fate::Failed("is gone, and nothing says why".to_string(), Some(Box::new(entry)))),
    }
}

impl Fate {
    fn said(&self, app: &str, apps: &[crate::model::App], gateway: Option<&crate::model::Gateway>) -> Result<String> {
        Ok(match self {
            Fate::Up(entry, took) => {
                let address = jobs::reach(entry, apps, gateway).1.unwrap_or_else(|| "up".to_string());
                match took {
                    Some(took) => format!("{address}  in {}", human_duration(*took)),
                    None => format!("{address}  was up already"),
                }
            }
            Fate::Silent => format!("runs, and has not said it is up - see `turnout logs {app} {DEV}`"),
            Fate::Failed(how, _) => how.clone(),
        })
    }
}
