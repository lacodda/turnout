use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use jiff::tz::TimeZone;

use crate::cli::{Format, GatewayCommand};
use crate::model::Gateway;
use crate::registry::{self, Work};
use crate::requests::{Filter, RequestView};
use crate::{gateway, output, process, store, style};

pub fn run(command: GatewayCommand) -> Result<()> {
    match command {
        GatewayCommand::Start => start(),
        GatewayCommand::Run { front_port, log } => {
            // Same guard as `start`: a raw bind error (os error 10048) is cryptic.
            if let Some(running) = registry::gateway()?
                && probe(&running)
            {
                bail!("the gateway is already running (pid {}) - stop it with `turnout gateway stop`", running.pid);
            }
            gateway::run(front_port, log)
        }
        GatewayCommand::Stop => crate::commands::jobs::stop(Some(registry::GATEWAY.to_string()), None),
        GatewayCommand::Requests {
            app,
            follow,
            lines,
            failed,
            har,
            format,
        } => requests(Filter { app, failed }, follow, lines, har.as_deref(), format),
    }
}

// --- the request log -----------------------------------------------------------------

/// How many requests the listing shows unless told otherwise.
const LISTED: usize = 50;

/// How often `--follow` looks at the log.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);

/// `gateway requests`.
fn requests(filter: Filter, follow: bool, lines: Option<usize>, har: Option<&Path>, format: Format) -> Result<()> {
    if let Some(file) = har {
        return write_har(&filter, lines, file);
    }
    let count = lines.unwrap_or(LISTED);
    if !follow {
        let views = crate::requests::views(&filter, count)?;
        return output::emit(format, &views, |views| listing(views, &filter));
    }
    let (lines, mut follower) = crate::requests::read_and_follow(&filter, count)?;
    // The widest route any app can take, so the lines still to come line up
    // with the ones already printed.
    let apps = store::load_apps().unwrap_or_default();
    let servers = store::load_servers().unwrap_or_default();
    let widest = |names: Vec<usize>| names.into_iter().max().unwrap_or(0);
    let mut printer = Printer {
        route_width: widest(apps.iter().map(|app| app.name.chars().count()).collect())
            + " -> ".len()
            + widest(servers.iter().map(|server| server.name.chars().count()).collect()),
        day: None,
        zone: TimeZone::system(),
    };
    let mut stdout = std::io::stdout().lock();
    for line in &lines {
        for text in printer.lines(&RequestView::from(line)) {
            writeln!(stdout, "{text}")?;
        }
    }
    stdout.flush()?;
    if registry::gateway()?.is_none() {
        eprintln!("note: the gateway is not running - its requests show up here once it is: `turnout gateway start`");
    }
    // Until Ctrl+C: a gateway restarted meanwhile goes on writing the same log.
    loop {
        for line in follower.next()?.iter().filter(|line| filter.admits(line)) {
            for text in printer.lines(&RequestView::from(line)) {
                writeln!(stdout, "{text}")?;
            }
        }
        stdout.flush()?;
        std::thread::sleep(FOLLOW_EVERY);
    }
}

/// The listing, or why there is nothing in it.
fn listing(views: &[RequestView], filter: &Filter) -> String {
    if views.is_empty() {
        let whose = filter.app.as_deref().map(|app| format!(" of '{app}'")).unwrap_or_default();
        return if filter.failed {
            format!("No failed requests{whose} in the gateway's log.")
        } else {
            format!("No requests{whose} in the gateway's log yet - it writes a line for every request it carries to a stand.")
        };
    }
    let mut printer = Printer {
        route_width: views.iter().map(|view| route(view).chars().count()).max().unwrap_or(0),
        day: None,
        zone: TimeZone::system(),
    };
    views.iter().flat_map(|view| printer.lines(view)).collect::<Vec<_>>().join(
        "
",
    )
}

/// `web -> staging`, or the app alone when no stand was picked.
fn route(view: &RequestView) -> String {
    match &view.server {
        Some(server) => format!("{} -> {server}", view.app),
        None => view.app.clone(),
    }
}

/// Writes request lines one after another: a date line when the day
/// changes, the route padded to the widest seen so far.
///
/// The hour is the one on this machine's clock: the listing is read next to
/// the browser that made the requests. `--json` and the HAR stay in UTC.
struct Printer {
    route_width: usize,
    /// The date line last written, the zone's offset with it: on the night the
    /// clocks go back one hour comes twice, and a new line tells them apart.
    day: Option<String>,
    zone: TimeZone,
}

impl Printer {
    /// A view's moment as `2026-11-28 (UTC-03:00)` and `10:00:03`.
    fn day_and_time(&self, at: &str) -> (String, String) {
        match at.parse::<jiff::Timestamp>() {
            Ok(at) => {
                let here = at.to_zoned_datetime(self.zone.clone());
                (here.strftime("%Y-%m-%d (UTC%:z)").to_string(), here.strftime("%H:%M:%S").to_string())
            }
            Err(_) => (String::new(), at.to_string()),
        }
    }

    fn lines(&mut self, view: &RequestView) -> Vec<String> {
        let mut out = Vec::new();
        let (day, time) = self.day_and_time(&view.at);
        if self.day.as_ref() != Some(&day) {
            out.push(style::dim(&day));
            self.day = Some(day);
        }
        let route = route(view);
        self.route_width = self.route_width.max(route.chars().count());
        let status = match view.status {
            Some(status @ 200..=299) | Some(status @ 101) => style::good(&status.to_string()),
            Some(status @ 300..=399) => status.to_string(),
            Some(status @ 400..=499) => style::warn(&status.to_string()),
            Some(status) => style::bad(&status.to_string()),
            None => style::bad("---"),
        };
        let method = if view.kind == "websocket" { "WS" } else { view.method.as_str() };
        let mut facts = vec![crate::requests::span(view.total_ms)];
        if view.status.is_some() {
            facts.push(crate::progress::human_bytes(view.received));
        }
        let mut line = format!(
            "  {time}  {}  {status}  {method:<7} {}  {}",
            style::pad(&style::name(&route), &route, self.route_width),
            view.path,
            style::dim(&facts.join(" · "))
        );
        if let Some(error) = &view.error {
            line.push_str(&format!("  {}", style::bad(error)));
        }
        if view.aborted {
            line.push_str(&format!("  {}", style::dim("(the browser went away)")));
        }
        out.push(line);
        out
    }
}

/// `gateway requests --har FILE`: the exchanges the running gateway holds,
/// sanitized, as a HAR file - or on standard output for `-`.
fn write_har(filter: &Filter, last: Option<usize>, file: &Path) -> Result<()> {
    let gateway = registry::gateway()?.filter(probe).context(
        "the gateway is not running - it keeps the headers and bodies a HAR is made of in memory: start it with `turnout gateway start` and make the requests again",
    )?;
    let control = gateway
        .control
        .as_ref()
        .context("this gateway was started by an older turnout and hands out no requests - restart it: `turnout gateway stop`, then `turnout gateway start`")?;
    let query = crate::control::HarQuery {
        app: filter.app.clone(),
        failed: filter.failed,
        last,
    };
    let har = crate::control::har(control, &query)?;
    let count = har["log"]["entries"].as_array().map_or(0, Vec::len);
    let text = format!(
        "{}
",
        serde_json::to_string_pretty(&har)?
    );
    if file == Path::new("-") {
        print!("{text}");
        return Ok(());
    }
    std::fs::write(file, text).with_context(|| format!("cannot write {}", file.display()))?;
    let plural = if count == 1 { "" } else { "s" };
    println!("Wrote {count} request{plural} to {}.", file.display());
    if count == 0 {
        println!(
            "  The gateway holds none that match - it keeps the latest {} whole, from the moment it started.",
            crate::requests::HELD
        );
    } else {
        println!("  Cookies, Authorization and whatever is named like a secret are [redacted]; the file's comment says what else is left out.");
    }
    Ok(())
}

/// How long a freshly spawned gateway gets to record itself and answer on its
/// first port. A local bind takes milliseconds; the margin is for a cold start
/// on a busy machine, not for a gateway that is actually stuck.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// How much of the gateway's log a failed start replays.
const TAIL_LINES: usize = 20;

/// `gateway start`: `gateway run` as a background job.
///
/// The gateway writes its own record once its ports are bound (see
/// [`gateway::run`]), so a record is a gateway that got as far as listening -
/// never one that died on its first bind.
fn start() -> Result<()> {
    let apps = store::load_apps()?;
    let ports = gateway::listening_ports(&apps)?;
    if let Some(running) = registry::gateway()? {
        bail!("the gateway is already running (pid {})", running.pid);
    }

    // Ports answering now belong to something else: the registry says no
    // gateway of ours is alive. Refusing here names the port and the app; the
    // child would only fail its bind and exit with nothing to show for it.
    for (port, app) in &ports {
        if port_answers(*port) {
            let holder = crate::ports::holder(*port).map_or_else(|| "another process".to_string(), |holder| holder.describe());
            bail!("port {port} is already in use by {holder} - free it, or give '{app}' another port with `turnout app edit {app} --port PORT`");
        }
    }

    // The door's port is decided here and handed to the child, so the same
    // pick is not made twice with two different answers.
    let front_port = crate::front::pick_port(crate::front::pinned_port().as_deref());
    let log = registry::log_path(registry::GATEWAY)?;
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let output = std::fs::File::create(&log).with_context(|| format!("cannot write {}", log.display()))?;
    let exe = std::env::current_exe().context("cannot locate the turnout binary")?;
    let mut command = Command::new(exe);
    command.args(["gateway", "run"]);
    if let Some(port) = front_port {
        command.args(["--front-port", &port.to_string()]);
    }
    command.arg("--log").arg(&log);
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone().context("cannot share the gateway log")?)
        .stderr(output);
    process::detach(&mut command);
    crate::utils::stop_inheriting_stdio();
    let mut child = command.spawn().context("cannot start the gateway process")?;

    let started = Instant::now();
    let gateway = loop {
        if let Some(status) = child.try_wait().context("cannot check on the gateway process")? {
            replay(&log);
            bail!("the gateway exited right after starting ({status}) - its output is above, and in `turnout logs gateway`");
        }
        if let Some(gateway) = registry::gateway()?.filter(|gateway| gateway.pid == child.id())
            && probe(&gateway)
        {
            break gateway;
        }
        if started.elapsed() > START_TIMEOUT {
            let _ = process::end(child.id(), None, process::Ending::Kill);
            // Only the record this child wrote, if it got that far: a gateway
            // another `start` brought up in the meantime keeps its own.
            if let Ok(Some(entry)) = registry::load(registry::GATEWAY)
                && entry.pid == child.id()
            {
                let _ = registry::remove_if(registry::GATEWAY, entry.pid, entry.birth);
            }
            replay(&log);
            bail!(
                "the gateway did not answer on port {} within {}s - run `turnout gateway run` in the foreground to see why",
                ports.keys().next().copied().unwrap_or_default(),
                START_TIMEOUT.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    crate::journal::record("gateway.start", None, None, Some(&format!("{} apps", gateway.ports.len())));
    println!("Gateway started (pid {}).", gateway.pid);
    for (port, app) in &gateway.ports {
        println!("  {app}: http://localhost:{port}");
    }
    match gateway.front_port {
        Some(front) => {
            println!("Front door: {}", crate::front::door(front));
            for app in &apps {
                println!("  {}: {}", app.name, crate::front::address(&app.name, front));
            }
        }
        None => println!(
            "Front door: closed - ports {} and {} are taken; set {} to open it elsewhere",
            crate::front::PORT,
            crate::front::FALLBACK_PORT,
            crate::front::ENV_PORT
        ),
    }
    // The dotenv files are the road for apps started past turnout; a port
    // changed since the last `app edit` is caught up here.
    for app in apps.iter().filter(|app| app.gateway_port.is_some()) {
        match crate::envfile::write(app) {
            Ok(crate::envfile::Outcome::Written(assignment)) => println!("  {}: wrote {} ({assignment})", app.name, app.env_file_name()),
            Ok(_) => {}
            Err(error) => eprintln!("warning: {}: {error:#}", app.name),
        }
    }
    Ok(())
}

/// Put what the gateway said on the way down in front of the error about it.
fn replay(log: &std::path::Path) {
    for line in crate::commands::jobs::tail(log, TAIL_LINES).unwrap_or_default() {
        eprintln!("{line}");
    }
}

/// The record `gateway run` writes about itself once it listens.
pub fn record(
    ports: std::collections::BTreeMap<u16, String>,
    front_port: Option<u16>,
    control: Option<registry::Control>,
    log: Option<std::path::PathBuf>,
) -> Result<()> {
    let detached = log.is_some();
    let work = Work::Gateway {
        ports,
        front_port,
        control,
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    registry::save(&registry::Entry::own(work, detached, log))
}

/// The gateway as its record and its ports say it is - what `status` and
/// the doctor both report.
pub enum GatewayState {
    Running(Gateway),
    /// Its process is alive and does not answer on its ports.
    NotAnswering(Gateway),
    /// Recorded, but its process is no more.
    Gone(registry::Entry),
    Stopped,
}

pub fn state() -> Result<GatewayState> {
    let entry = registry::load(registry::GATEWAY)?;
    let alive = entry.clone().filter(registry::Entry::is_running).and_then(registry::as_gateway);
    Ok(match (entry, alive) {
        (_, Some(gateway)) if probe(&gateway) => GatewayState::Running(gateway),
        (_, Some(gateway)) => GatewayState::NotAnswering(gateway),
        (Some(entry), None) if entry.ended.is_none() => GatewayState::Gone(entry),
        _ => GatewayState::Stopped,
    })
}

/// Quick liveness check: can we open one of the recorded ports?
pub fn probe(gateway: &Gateway) -> bool {
    gateway.ports.keys().next().is_some_and(|port| port_answers(*port))
}

fn port_answers(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(moment: &str) -> RequestView {
        RequestView {
            at: moment.to_string(),
            app: "web".to_string(),
            server: Some("staging".to_string()),
            kind: "http",
            method: "GET".to_string(),
            path: "/".to_string(),
            status: Some(200),
            error: None,
            failed: false,
            took_ms: 1,
            total_ms: 1,
            sent: 0,
            received: 0,
            aborted: false,
        }
    }

    fn printed(zone: &str, moments: &[&str]) -> Vec<String> {
        let mut printer = Printer {
            route_width: 0,
            day: None,
            zone: TimeZone::get(zone).unwrap(),
        };
        moments
            .iter()
            .flat_map(|moment| printer.lines(&at(moment)))
            .map(|line| crate::job::strip_ansi(&line))
            .map(|line| match line.strip_prefix("  ") {
                Some(request) => request[..8].to_string(),
                None => line,
            })
            .collect()
    }

    /// The hour is the one on the clock here, and so is the day it falls on.
    #[test]
    fn a_request_is_listed_by_the_clock_here() {
        assert_eq!(
            printed("Asia/Tokyo", &["2026-11-28T14:59:59.250Z", "2026-11-28T15:00:00.000Z"]),
            ["2026-11-28 (UTC+09:00)", "23:59:59", "2026-11-29 (UTC+09:00)", "00:00:00"]
        );
        assert_eq!(printed("UTC", &["2026-11-28T10:00:03.000Z"]), ["2026-11-28 (UTC+00:00)", "10:00:03"]);
    }

    /// On the night the clocks go back one hour comes twice.
    #[test]
    fn an_hour_that_comes_twice_is_told_apart() {
        assert_eq!(
            printed("Europe/Berlin", &["2026-10-25T00:30:00.000Z", "2026-10-25T01:30:00.000Z"]),
            ["2026-10-25 (UTC+02:00)", "02:30:00", "2026-10-25 (UTC+01:00)", "02:30:00"]
        );
    }
}
