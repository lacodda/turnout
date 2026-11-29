//! `turnout report`: a snapshot of the switchyard to paste into a chat.
//!
//! The same facts the MCP server serves (ADR 0041), written down once for a
//! conversation that has no MCP: an assistant in a browser, a colleague, an
//! issue. One [`ReportView`] built from the views every other command prints
//! (ADR 0020) - markdown by default, `--json` for the view itself. Names,
//! addresses, paths and the latest actions and requests; never a secret, a
//! cookie or a job's output.

use std::path::PathBuf;

use anyhow::Result;
use serde::Serialize;

use crate::cli::Format;
use crate::commands::app::AppView;
use crate::commands::credential::CredentialView;
use crate::commands::group::GroupView;
use crate::commands::jobs::JobView;
use crate::commands::path::PathView;
use crate::commands::server::ServerView;
use crate::commands::status::GatewayView;
use crate::commands::target::TargetView;
use crate::commands::tunnel::TunnelView;
use crate::journal::EntryView;
use crate::requests::{Filter, RequestView};
use crate::{output, paths, store};

/// How many journal entries and gateway requests a report carries.
const JOURNAL: usize = 30;
const REQUESTS: usize = 30;

#[derive(Serialize)]
pub struct ReportView {
    /// When the report was made, ISO 8601 in UTC.
    pub generated: String,
    pub version: &'static str,
    /// `windows x86_64`, `linux aarch64`, `macos aarch64`.
    pub os: String,
    pub data_dir: PathBuf,
    /// Whether `turnout setup` has run here; everything below is empty when not.
    pub set_up: bool,
    pub apps: Vec<AppView>,
    pub groups: Vec<GroupView>,
    pub gateway: GatewayView,
    /// Every job the registry holds: running, and how the others ended.
    pub jobs: Vec<JobView>,
    pub tunnels: Vec<TunnelView>,
    pub servers: Vec<ServerView>,
    pub credentials: Vec<CredentialView>,
    pub paths: Vec<PathView>,
    pub targets: Vec<TargetView>,
    /// The latest journal entries, newest last.
    pub journal: Vec<EntryView>,
    /// The latest requests the gateway carried, newest last.
    pub requests: Vec<RequestView>,
}

/// Everything a report says, read once.
pub fn view() -> Result<ReportView> {
    let set_up = store::is_initialized()?;
    let mut view = ReportView {
        generated: output::iso8601(crate::registry::now()),
        version: env!("CARGO_PKG_VERSION"),
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        data_dir: paths::data_dir()?,
        set_up,
        apps: Vec::new(),
        groups: Vec::new(),
        gateway: crate::commands::status::gateway()?,
        jobs: Vec::new(),
        tunnels: Vec::new(),
        servers: Vec::new(),
        credentials: Vec::new(),
        paths: Vec::new(),
        targets: Vec::new(),
        journal: Vec::new(),
        requests: Vec::new(),
    };
    if !set_up {
        return Ok(view);
    }
    view.apps = crate::commands::app::views()?;
    view.groups = crate::commands::group::views()?;
    view.jobs = crate::commands::jobs::views()?;
    view.tunnels = crate::commands::tunnel::views()?;
    view.servers = crate::commands::server::views()?;
    view.credentials = crate::commands::credential::views()?;
    view.paths = crate::commands::path::views()?;
    view.targets = crate::commands::target::views()?;
    view.journal = crate::journal::views(None, JOURNAL);
    view.requests = crate::requests::views(&Filter::default(), REQUESTS)?;
    Ok(view)
}

/// `turnout report`.
pub fn run(copy: bool, format: Format) -> Result<()> {
    let view = view()?;
    let text = if format.json { output::json(&view)? } else { markdown(&view) };
    if !copy {
        print!("{text}");
        return Ok(());
    }
    crate::clipboard::set(&text)?;
    let said = format!("The report is on the clipboard - {} lines; paste it into the chat.", text.lines().count());
    // JSON owns stdout (ADR 0030), even when the JSON went elsewhere.
    if format.json {
        eprintln!("{said}");
    } else {
        println!("{said}");
    }
    Ok(())
}

// --- the markdown -----------------------------------------------------------------

/// The report as markdown: a heading per part, a table per list.
pub fn markdown(view: &ReportView) -> String {
    let mut out = vec![
        "# turnout report".to_string(),
        String::new(),
        format!("turnout {} · {} · {}", view.version, view.os, when(&view.generated)),
    ];
    if !view.set_up {
        out.push(String::new());
        out.push(format!(
            "turnout is not set up on this machine yet (data directory `{}`).",
            view.data_dir.display()
        ));
        return finish(out);
    }

    section(&mut out, "Apps");
    // The name behind the door while it is open; the app's own gateway URL
    // otherwise - the address that answers, as `status` shows it.
    let door_open = view.gateway.front_door.is_some();
    out.extend(table(
        &["App", "Stand", "Address", "Gateway port", "Dev port"],
        view.apps.iter().map(|app| {
            vec![
                app.name.clone(),
                app.server.clone().unwrap_or_else(|| "unbound".into()),
                if door_open {
                    app.address.clone()
                } else {
                    app.gateway_url.clone().unwrap_or_default()
                },
                number(app.gateway_port),
                number(app.dev_port),
            ]
        }),
    ));
    if !view.groups.is_empty() {
        out.push(String::new());
        for group in &view.groups {
            let members: Vec<String> = group.apps.iter().map(|member| member.app.clone()).collect();
            out.push(format!("Group `{}`: {}", group.name, members.join(", ")));
        }
    }

    section(&mut out, "Gateway");
    out.push(gateway_line(&view.gateway));
    for signal in &view.gateway.signals {
        out.push(format!("- {} (since {})", signal.message, when(&signal.since)));
    }

    section(&mut out, "Jobs");
    out.extend(table(
        &["Job", "State", "Started", "Ended", "Address"],
        view.jobs.iter().map(|job| {
            let mut state = job.state.to_string();
            if let Some(code) = job.exit_code.filter(|_| job.state == "failed") {
                state.push_str(&format!(" (exit {code})"));
            }
            if let Some(trouble) = &job.trouble {
                state.push_str(&format!(" - {trouble}"));
            }
            vec![
                job.job.clone(),
                state,
                when(&job.started),
                job.ended.as_deref().map(when).unwrap_or_default(),
                job.address.clone().unwrap_or_default(),
            ]
        }),
    ));

    if !view.tunnels.is_empty() {
        section(&mut out, "Tunnels");
        out.extend(table(
            &["Tunnel", "State", "Route", "Trouble"],
            view.tunnels.iter().map(|tunnel| {
                vec![
                    tunnel.name.clone(),
                    tunnel.state.to_string(),
                    tunnel.describe(),
                    tunnel.trouble.clone().unwrap_or_default(),
                ]
            }),
        ));
    }

    section(&mut out, "Servers");
    out.extend(table(
        &["Server", "URL", "SSH", "Credential", "Certificates"],
        view.servers.iter().map(|server| {
            vec![
                server.name.clone(),
                server.url.clone(),
                format!("{}:{}", server.ssh_host, server.ssh_port),
                server.credential.clone().unwrap_or_default(),
                if server.accept_invalid_certs { "any accepted" } else { "checked" }.to_string(),
            ]
        }),
    ));

    section(&mut out, "Credentials");
    out.extend(table(
        &["Credential", "User", "Auth", "Secret stored"],
        view.credentials.iter().map(|credential| {
            vec![
                credential.name.clone(),
                credential.user.clone(),
                credential.auth.as_str().to_string(),
                if credential.secret_stored { "yes" } else { "no" }.to_string(),
            ]
        }),
    ));

    section(&mut out, "Targets");
    out.extend(table(
        &["Target", "App", "Server", "Credential", "Directory", "Health check"],
        view.targets.iter().map(|target| {
            vec![
                target.name.clone(),
                target.app.clone(),
                target.server.clone(),
                target.credential.clone(),
                target.dir.clone().unwrap_or_else(|| format!("({} is gone)", target.path)),
                target
                    .health
                    .as_ref()
                    .and_then(|health| health.url.clone().or_else(|| health.command.clone()))
                    .unwrap_or_default(),
            ]
        }),
    ));

    section(&mut out, "Latest actions");
    out.extend(table(
        &["When", "Action", "App", "Server", "Detail"],
        view.journal.iter().rev().map(|entry| {
            vec![
                when(&entry.at),
                entry.action.clone(),
                entry.app.clone().unwrap_or_default(),
                entry.server.clone().unwrap_or_default(),
                entry.detail.clone().unwrap_or_default(),
            ]
        }),
    ));

    section(&mut out, "Latest gateway requests");
    out.extend(table(
        &["When", "App", "Stand", "Request", "Status", "Time", "Size", "Note"],
        view.requests.iter().rev().map(|request| {
            let method = if request.kind == "websocket" { "WS" } else { request.method.as_str() };
            let mut note = request.error.clone().unwrap_or_default();
            if request.aborted {
                note = "the browser went away".to_string();
            }
            vec![
                when(&request.at),
                request.app.clone(),
                request.server.clone().unwrap_or_default(),
                format!("{method} {}", request.path),
                request.status.map_or_else(|| "no answer".to_string(), |status| status.to_string()),
                crate::requests::span(request.total_ms),
                crate::progress::human_bytes(request.received),
                note,
            ]
        }),
    ));
    finish(out)
}

fn finish(out: Vec<String>) -> String {
    let mut text = out.join("\n");
    text.push('\n');
    text
}

fn section(out: &mut Vec<String>, title: &str) {
    out.push(String::new());
    out.push(format!("## {title}"));
    out.push(String::new());
}

/// `2026-09-21 14:13:20 UTC` from an ISO 8601 time; anything else as it is.
fn when(at: &str) -> String {
    match (at.get(..10), at.get(11..19)) {
        (Some(day), Some(time)) if at.len() >= 20 => format!("{day} {time} UTC"),
        _ => at.to_string(),
    }
}

fn number(value: Option<u16>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn gateway_line(gateway: &GatewayView) -> String {
    let pid = gateway.pid.map(|pid| format!(" · pid {pid}")).unwrap_or_default();
    let since = gateway.started.as_deref().map(|at| format!(" · since {}", when(at))).unwrap_or_default();
    match gateway.state {
        "running" => {
            let door = gateway
                .front_door
                .as_deref()
                .map_or_else(|| " · front door closed".to_string(), |door| format!(" · front door {door}"));
            format!("running{pid}{since}{door}")
        }
        "not_answering" => format!("not answering on its ports{pid}{since}"),
        "gone" => format!("recorded, but its process is no more{pid}{since}"),
        _ => "not running".to_string(),
    }
}

/// A markdown table, or `None.` for no rows.
fn table(headers: &[&str], rows: impl Iterator<Item = Vec<String>>) -> Vec<String> {
    let rows: Vec<Vec<String>> = rows.collect();
    if rows.is_empty() {
        return vec!["None.".to_string()];
    }
    let mut lines = vec![
        format!("| {} |", headers.join(" | ")),
        format!("|{}|", headers.iter().map(|_| " --- ").collect::<Vec<_>>().join("|")),
    ];
    for row in rows {
        let cells: Vec<String> = row.iter().map(|cell| cell_text(cell)).collect();
        lines.push(format!("| {} |", cells.join(" | ")));
    }
    lines
}

/// A cell's text with what would break the table taken care of.
fn cell_text(text: &str) -> String {
    text.replace('|', "\\|").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_keeps_its_cells_in_their_columns() {
        let lines = table(&["A", "B"], vec![vec!["x|y".to_string(), "two\nlines".to_string()]].into_iter());
        assert_eq!(lines, ["| A | B |", "| --- | --- |", "| x\\|y | two lines |"]);
        assert_eq!(table(&["A"], std::iter::empty()), ["None."]);
    }

    #[test]
    fn times_read_as_utc() {
        assert_eq!(when("2026-09-21T14:13:20Z"), "2026-09-21 14:13:20 UTC");
        assert_eq!(when("2026-09-21T14:13:20.123Z"), "2026-09-21 14:13:20 UTC");
        assert_eq!(when("soon"), "soon");
    }
}
