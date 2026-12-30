use anyhow::{Result, anyhow, bail};

use crate::health::{self, Health};
use crate::model::{App, Group, Server, State};
use crate::{pick, store};

/// What `-` means in place of a name: back where it was.
const BACK: &str = "-";

/// `use NAME SERVER` where NAME is an app or a group - a group binds every member.
/// Either argument may be omitted on a terminal and is then picked from a list.
///
/// `use NAME -` takes NAME back to the server it used before; a bare `use -`
/// does that for whatever the last `use` switched - the way `cd -` does.
///
/// With `only`, those paths alone are switched; see [`route`].
pub fn run(name: Option<String>, server_name: Option<String>, only: &[String], no_check: bool) -> Result<()> {
    if !only.is_empty() {
        return route(name, server_name, only, no_check);
    }
    let apps = store::load_apps()?;
    let groups = store::load_groups()?;
    let servers = store::load_servers()?;
    let mut state = store::load_state()?;

    if name.as_deref() == Some(BACK) {
        if let Some(server) = server_name {
            bail!("`turnout use -` goes back to where the last switch came from - it takes no server, and got '{server}'");
        }
        let last = state
            .last
            .clone()
            .ok_or_else(|| anyhow!("nothing to go back to - `turnout use` has not switched anything yet"))?;
        return back(&last, &apps, &groups, &servers, &mut state, no_check);
    }

    let name = match name {
        Some(name) => name,
        None => pick::app_or_group(&apps, &groups, &state, "Switch")?,
    };
    if server_name.as_deref() == Some(BACK) {
        return back(&name, &apps, &groups, &servers, &mut state, no_check);
    }
    let members = members(&name, &apps, &groups)?;

    // Picked from a list, every stand on offer is probed first and the answer
    // shown beside it; the pick then needs no second probe.
    let (server_name, seen) = match server_name {
        Some(server) => (server, None),
        None => pick_server(&name, &members, &servers, no_check)?,
    };
    let server = find_server(&servers, &server_name)?;
    check_allowed(&members, server)?;

    for app in &members {
        state.bind(&app.name, &server.name);
    }
    state.last = Some(name.clone());
    store::save_state(&state)?;
    for app in &members {
        crate::journal::record("use", Some(&app.name), Some(&server.name), None);
    }
    match members.as_slice() {
        [app] => println!("'{}' now uses '{}'.", app.name, server.name),
        _ => {
            println!("Group '{name}' now uses '{}':", server.name);
            for app in &members {
                println!("  {} -> {}", app.name, server.name);
            }
        }
    }
    say_routes(&members, &state);
    gateway_note(&members, &state)?;
    if !no_check {
        let health = seen.unwrap_or_else(|| health::probe_one(server));
        println!("{}", health.sentence(server));
    }
    Ok(())
}

/// Take NAME's apps back to the servers they used before their last switch.
fn back(name: &str, apps: &[App], groups: &[Group], servers: &[Server], state: &mut State, no_check: bool) -> Result<()> {
    let members = members(name, apps, groups)?;
    // Every move is checked before any is made: a group goes back whole or
    // not at all.
    let mut moves: Vec<(&App, &Server)> = Vec::new();
    let mut stay: Vec<&str> = Vec::new();
    for app in &members {
        match state.previous.get(&app.name) {
            Some(before) => {
                let server = find_server(servers, before)?;
                check_allowed(&[*app], server)?;
                moves.push((app, server));
            }
            None => stay.push(&app.name),
        }
    }
    if moves.is_empty() {
        bail!("'{name}' has not used another server yet - there is nowhere to go back to");
    }
    let mut lines = Vec::new();
    for (app, server) in &moves {
        let now = state.bindings.get(&app.name).cloned();
        state.bind(&app.name, &server.name);
        lines.push(match now {
            Some(now) => format!("'{}' is back on '{}' (was '{now}').", app.name, server.name),
            None => format!("'{}' is back on '{}'.", app.name, server.name),
        });
    }
    state.last = Some(name.to_string());
    store::save_state(state)?;
    for (app, server) in &moves {
        crate::journal::record("use", Some(&app.name), Some(&server.name), Some("back"));
    }
    for line in lines {
        println!("{line}");
    }
    if !stay.is_empty() {
        println!("Staying where they are, with no server before: {}.", stay.join(", "));
    }
    let moved: Vec<&App> = moves.iter().map(|(app, _)| *app).collect();
    say_routes(&moved, state);
    gateway_note(&moved, state)?;
    if !no_check {
        let mut targets: Vec<&Server> = moves.iter().map(|(_, server)| *server).collect();
        targets.sort_by(|a, b| a.name.cmp(&b.name));
        targets.dedup_by(|a, b| a.name == b.name);
        for (server, health) in targets.iter().zip(health::probe_all(&targets)) {
            println!("{}", health.sentence(server));
        }
    }
    Ok(())
}

/// `use NAME SERVER --only PATH`: requests for PATH, and what is beneath it,
/// go to SERVER; everything else stays where it is. `-` for the server ends
/// that. One word is the server, for the app of this directory.
///
/// A plain `use` moves the rest and leaves such a path alone: it was set
/// apart on purpose, and is told of every time.
fn route(name: Option<String>, server_name: Option<String>, only: &[String], no_check: bool) -> Result<()> {
    let paths = only.iter().map(|path| route_path(path)).collect::<Result<Vec<_>>>()?;
    let apps = store::load_apps()?;
    let groups = store::load_groups()?;
    let servers = store::load_servers()?;
    let mut state = store::load_state()?;

    let is_server = |word: &str| word == BACK || servers.iter().any(|s| s.name == word);
    let is_switched = |word: &str| apps.iter().any(|a| a.name == word) || groups.iter().any(|g| g.name == word);
    let (name, server_name) = match (name, server_name) {
        (Some(word), None) if is_server(&word) && !is_switched(&word) => match crate::commands::exec::app_here(&apps)? {
            Some(app) => (Some(app.name.clone()), Some(word)),
            None => bail!(
                "this directory is no app's - name the app too: `turnout use APP {word} --only {}`",
                typed(&paths[0])
            ),
        },
        given => given,
    };
    let name = match name {
        Some(name) => name,
        None => pick::app_or_group(&apps, &groups, &state, "Switch")?,
    };
    let members = members(&name, &apps, &groups)?;

    if server_name.as_deref() == Some(BACK) {
        return unroute(&name, &members, &paths, &mut state);
    }
    let (server_name, seen) = match server_name {
        Some(server) => (server, None),
        None => pick_server(&name, &members, &servers, no_check)?,
    };
    let server = find_server(&servers, &server_name)?;
    check_allowed(&members, server)?;
    for app in &members {
        for path in &paths {
            state.route(&app.name, path, &server.name);
        }
    }
    store::save_state(&state)?;
    for app in &members {
        for path in &paths {
            crate::journal::record("use", Some(&app.name), Some(&server.name), Some(path));
        }
    }
    for app in &members {
        let rest = match state.bindings.get(&app.name) {
            Some(rest) => format!("the rest stays on '{rest}'"),
            None => format!("the rest has no server yet - `turnout use {} SERVER`", app.name),
        };
        println!("'{}' now uses '{}' for {}; {rest}.", app.name, server.name, paths.join(", "));
    }
    let flags: String = paths.iter().map(|path| format!(" --only {}", typed(path))).collect();
    println!("To end that: `turnout use {name} -{flags}`.");
    gateway_note(&members, &state)?;
    session_note(&members, &server.name, &state)?;
    if !no_check {
        let health = seen.unwrap_or_else(|| health::probe_one(server));
        println!("{}", health.sentence(server));
    }
    Ok(())
}

/// Send the paths where the rest of the app goes again.
fn unroute(name: &str, members: &[&App], paths: &[String], state: &mut State) -> Result<()> {
    let mut lines = Vec::new();
    let mut ended = Vec::new();
    for app in members {
        for path in paths {
            if let Some(was) = state.unroute(&app.name, path) {
                let now = match state.server_for(&app.name, path) {
                    Some(now) => format!("goes to '{now}' again"),
                    None => "has no server now".to_string(),
                };
                lines.push(format!("{path} of '{}' {now} (was '{was}').", app.name));
                ended.push((app.name.clone(), path.clone()));
            }
        }
    }
    if ended.is_empty() {
        let apart: Vec<&str> = members.iter().flat_map(|app| state.routes_of(&app.name)).map(|(path, _)| path).collect();
        bail!(
            "'{name}' sends {} nowhere else - {}",
            paths.join(", "),
            if apart.is_empty() {
                "every path of it goes to its server".to_string()
            } else {
                format!("the paths set apart are {}", apart.join(", "))
            }
        );
    }
    store::save_state(state)?;
    for (app, path) in &ended {
        crate::journal::record("use", Some(app), state.server_for(app, path), Some(path));
    }
    for line in lines {
        println!("{line}");
    }
    gateway_note(members, state)
}

/// A path as a hint has it typed: without the slash in front, which Git Bash
/// would turn into a path of Windows.
fn typed(path: &str) -> &str {
    path.trim_start_matches('/')
}

/// A path as `--only` takes it: `/api/payments`, with or without the slash
/// in front, the one behind, or a `/*`.
fn route_path(given: &str) -> Result<String> {
    // Git Bash turns an argument that starts with a slash into a path of
    // Windows before any program sees it.
    if given.contains(':') || given.contains('\\') {
        bail!("'{given}' is not a path on the stand - in Git Bash write it without the slash in front: `--only api/payments`");
    }
    let bare = given.strip_suffix("/*").unwrap_or(given).trim_matches('/');
    if bare.is_empty() {
        bail!("'{given}' is every path of the app - `turnout use APP SERVER` switches those");
    }
    if let Some(odd) = bare.chars().find(|c| matches!(c, '?' | '#' | '*') || c.is_whitespace()) {
        bail!("'{given}' has '{odd}' in it, and a path is matched as it is written, with all that is beneath it");
    }
    Ok(format!("/{bare}"))
}

/// The paths that do not go where the rest does, after a switch of the rest.
fn say_routes(members: &[&App], state: &State) {
    for app in members {
        for (path, server) in state.routes_of(&app.name) {
            println!(
                "  {path} of '{0}' stays on '{server}' - `turnout use {0} - --only {1}` ends that.",
                app.name,
                typed(path)
            );
        }
    }
}

/// An app logged in on its own stand is not on the one a path of it goes to
/// now: the session is the stand's. Said when it is so, and only then - an
/// app that sends a token instead of a cookie has nothing to do.
fn session_note(members: &[&App], server: &str, state: &State) -> Result<()> {
    let Some(control) = crate::registry::gateway()?.and_then(|gateway| gateway.control) else {
        return Ok(());
    };
    let Ok(jars) = crate::control::jars(&control) else { return Ok(()) };
    let logged_in = |app: &str, server: &str| jars.iter().any(|jar| jar.app == app && jar.server == server && !jar.cookies.is_empty());
    for app in members {
        if let Some(own) = state.bindings.get(&app.name)
            && logged_in(&app.name, own)
            && !logged_in(&app.name, server)
        {
            println!(
                "'{0}' has a session on '{own}' and none on '{server}': log in there once (`turnout use {0} {server}`, then `turnout use {0} -`), \
                 or hand one over with `turnout cookie set {0} --server {server}`.",
                app.name
            );
        }
    }
    Ok(())
}

/// The apps NAME stands for: the app itself, or every member of the group.
pub(crate) fn members<'a>(name: &str, apps: &'a [App], groups: &[Group]) -> Result<Vec<&'a App>> {
    if let Some(app) = apps.iter().find(|a| a.name == name) {
        return Ok(vec![app]);
    }
    let Some(group) = groups.iter().find(|g| g.name == name) else {
        bail!("no app or group named '{name}' - see `turnout app list` and `turnout group list`");
    };
    group
        .apps
        .iter()
        .map(|member| {
            apps.iter()
                .find(|a| &a.name == member)
                .ok_or_else(|| anyhow!("group member '{member}' is gone from the catalog"))
        })
        .collect()
}

fn find_server<'a>(servers: &'a [Server], name: &str) -> Result<&'a Server> {
    servers
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| anyhow!("no server named '{name}' - see `turnout server list`"))
}

/// Every member has to be allowed on the server; see [`App::check_allowed`].
fn check_allowed(members: &[&App], server: &Server) -> Result<()> {
    members.iter().try_for_each(|app| app.check_allowed(&server.name))
}

/// Pick a server for `name`, with each stand's health beside it.
///
/// A single app narrows the list to what it is allowed to use; a group has no
/// allow-list of its own, so it offers every server and the per-member check
/// still applies after the pick.
fn pick_server(name: &str, members: &[&App], servers: &[Server], no_check: bool) -> Result<(String, Option<Health>)> {
    let offered: Vec<&Server> = match members {
        [app] if !app.servers.is_empty() => servers.iter().filter(|s| app.servers.contains(&s.name)).collect(),
        _ => servers.iter().collect(),
    };
    if offered.is_empty() {
        bail!(match members {
            [app] if !servers.is_empty() => format!("no servers allowed for '{0}' - add one with `turnout app edit {0} --add-server NAME`", app.name),
            _ => "no servers in the catalog yet - run `turnout server add` first".to_string(),
        });
    }
    pick::ensure_interactive("server name is required")?;
    let healths: Option<Vec<Health>> = (!no_check).then(|| {
        let step = crate::progress::Step::start(match offered.len() {
            1 => "Checking the stand ...".to_string(),
            n => format!("Checking {n} stands ..."),
        });
        let healths = health::probe_all(&offered);
        step.clear();
        healths
    });
    let labels: Vec<Option<String>> = match &healths {
        Some(healths) => healths.iter().map(|health| Some(health.label())).collect(),
        None => vec![None; offered.len()],
    };
    let index = pick::server_index(&offered, &labels, &format!("Point '{name}' at"))?;
    Ok((offered[index].name.clone(), healths.map(|mut healths| healths.swap_remove(index))))
}

/// What happens next on the gateway's side.
fn gateway_note(members: &[&App], state: &State) -> Result<()> {
    match crate::registry::gateway()? {
        // An older one reads the binding and nothing else: the path would go
        // to the wrong stand, and nothing would say so.
        Some(gateway) if gateway.version.is_none() && members.iter().any(|app| state.routes.contains_key(&app.name)) => {
            println!(
                "The running gateway was started by an older turnout, which sends every path to the app's own server; restart it: \
                 `turnout gateway stop`, then `turnout gateway start` (the stands' sessions start over)."
            );
        }
        Some(gateway) if crate::commands::gateway::probe(&gateway) => {
            // The binding is read per request (ADR 0008), the ports are not:
            // the gateway listens where the apps were when it started. An app
            // given its port since then is not routed at all, and this line
            // used to say it was picked up all the same.
            let unheard: Vec<String> = members
                .iter()
                .filter_map(|app| {
                    let port = app.gateway_port?;
                    (gateway.ports.get(&port) != Some(&app.name)).then(|| format!("'{}' on port {port}", app.name))
                })
                .collect();
            let portless: Vec<&str> = members.iter().filter(|app| app.gateway_port.is_none()).map(|app| app.name.as_str()).collect();
            if unheard.is_empty() && portless.is_empty() {
                println!("The running gateway picks this up automatically.");
            }
            if !unheard.is_empty() {
                println!(
                    "The running gateway does not listen for {} - it was started before; restart it to route the traffic: \
                     `turnout gateway stop`, then `turnout gateway start` (the stands' sessions start over).",
                    unheard.join(", ")
                );
            }
            if !portless.is_empty() {
                println!(
                    "No gateway port to route through for {}: `turnout app edit NAME --port PORT`.",
                    portless.join(", ")
                );
            }
        }
        _ => {
            if members.iter().any(|app| app.gateway_port.is_some()) {
                println!("Start the gateway with `turnout gateway start` to route the traffic.");
            } else {
                // Every app registered since v0.18.0 has a port; reaching here
                // means they were all cleared by hand with `--port 0`.
                println!("These apps have no gateway port to route through: `turnout app edit NAME --port PORT`.");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_taken_the_way_people_write_it() {
        for given in ["/api/payments", "api/payments", "/api/payments/", "//api/payments", "/api/payments/*"] {
            assert_eq!(route_path(given).unwrap(), "/api/payments", "{given}");
        }
        // What Git Bash makes of `/api/payments`.
        let error = route_path("C:/Program Files/Git/api/payments").unwrap_err().to_string();
        assert!(error.contains("--only api/payments"), "{error}");
        for given in ["/", "", "/*"] {
            assert!(route_path(given).unwrap_err().to_string().contains("every path"), "{given}");
        }
        for given in ["/api/*/payments", "/api?x=1", "/a b"] {
            assert!(route_path(given).is_err(), "{given}");
        }
    }
}
