mod agent;
mod alias;
mod artifact;
mod cli;
mod clipboard;
mod commands;
mod control;
mod described;
mod detached;
mod detect;
mod envfile;
mod envset;
mod front;
mod gateway;
mod greeting;
mod har;
mod health;
mod history;
mod jar;
mod job;
mod journal;
mod keysetup;
mod known_hosts;
mod manifest;
mod mcp;
mod migrate;
mod model;
mod notify;
mod output;
mod paths;
mod pick;
mod portable;
mod ports;
mod process;
mod progress;
mod redact;
mod registry;
mod remote;
mod requests;
mod secrets;
mod shell;
mod signal;
mod ssh;
mod stand_data;
mod store;
mod style;
mod templates;
mod term;
mod tunnel;
mod update;
mod utils;
mod web;
mod with;

/// The Linux archives are linked with musl, whose allocator is slow for a
/// program of many threads.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::Parser;

fn main() {
    let cli = cli::Cli::parse();
    // A command asked for JSON owns stdout: a progress line in front of the
    // JSON breaks whatever it is piped to.
    if progress::asks_for_json(std::env::args_os()) {
        progress::keep_stdout_for_data();
    }
    // Before anything touches the terminal: capture its state and take over
    // Ctrl+C, so an interrupt never leaves the console half-broken.
    term::init();
    // Clear the binary a previous self-update left behind; it is only
    // deletable once it is no longer the running image.
    commands::self_update::sweep_backup();
    // The background refresh must not spawn another one: it *is* the check.
    // `self-update` is excluded too - it has just said its piece about
    // versions, and the cached notice would contradict what it did. And a
    // prompt runs `status --short` before every line it draws: that is no
    // place for news, nor for a lookup.
    let announces = !matches!(
        cli.command,
        cli::Command::CheckUpdate
            | cli::Command::Complete { .. }
            | cli::Command::SelfUpdate { .. }
            | cli::Command::JobRun { .. }
            | cli::Command::HandOver { .. }
            | cli::Command::Tunnel {
                command: Some(cli::TunnelCommand::Run { .. }),
                ..
            }
            | cli::Command::Watch { log: Some(_), .. }
            | cli::Command::Status { short: true, .. }
            | cli::Command::Mcp
    );
    let result = match cli.command {
        cli::Command::Setup { assume_yes } => commands::setup::run(assume_yes),
        cli::Command::Doctor {
            server,
            fix,
            assume_yes,
            format,
        } => commands::doctor::run(format, fix, assume_yes, server),
        cli::Command::Status { format, short } => commands::status::run(format, short),
        cli::Command::App { command } => commands::app::run(command),
        cli::Command::Server { command } => commands::server::run(command),
        cli::Command::Credential { command } => commands::credential::run(command),
        cli::Command::Path { command } => commands::path::run(command),
        cli::Command::Target { command } => commands::target::run(command),
        cli::Command::Pass { command } => commands::pass::run(command),
        cli::Command::Env { command } => commands::env::run(command),
        cli::Command::Key { command } => match command {
            cli::KeyCommand::Setup { server, credential, key } => commands::key::setup(server, credential, key),
            cli::KeyCommand::Check { server, credential } => commands::key::check(server, credential),
            cli::KeyCommand::Rotate { credential, assume_yes } => commands::key_rotate::run(credential, assume_yes),
        },
        cli::Command::Use { app, server, only, no_check } => commands::use_cmd::run(app, server, &only, no_check),
        cli::Command::Group { command } => commands::group::run(command),
        cli::Command::Gateway { command } => commands::gateway::run(command),
        cli::Command::Cookie { command } => commands::cookie::run(command),
        cli::Command::Dev { app, console, open, with } => commands::exec::run("dev", app, commands::exec::Options { console, open, with }),
        cli::Command::Open { name } => commands::open::run(name),
        cli::Command::Build { app, r#type, console } => commands::exec::build(r#type, app, commands::exec::Options { console, ..Default::default() }),
        cli::Command::Test { app, console } => commands::exec::run("test", app, commands::exec::Options { console, ..Default::default() }),
        cli::Command::Lint { app, console } => commands::exec::run("lint", app, commands::exec::Options { console, ..Default::default() }),
        cli::Command::Run {
            command,
            app,
            console,
            open,
            with,
        } => commands::exec::run(&command, app, commands::exec::Options { console, open, with }),
        cli::Command::Ps { watch, format } => commands::jobs::ps(watch, format),
        cli::Command::Logs {
            name,
            command,
            follow,
            lines,
            failed,
        } => commands::jobs::logs(name, command, follow, lines, failed),
        cli::Command::Up { name } => commands::up::up(name),
        cli::Command::Down { name } => commands::up::down(name),
        cli::Command::Stop { name, command } => commands::jobs::stop(name, command),
        cli::Command::HandOver { names } => with::hand_over(&names),
        cli::Command::JobRun {
            app,
            command,
            dir,
            label,
            ready,
            own,
            open,
            itself,
            link,
            party,
            party_run,
            party_app,
            program,
        } => commands::jobs::supervise(commands::jobs::Supervised {
            party: party.zip(party_run).map(|(name, run)| commands::jobs::Party { name, apps: party_app, run }),
            app,
            command,
            dir,
            label,
            ready,
            own,
            open,
            itself,
            program,
            link,
        }),
        cli::Command::Ssh { name, credential } => commands::ssh::run(name, credential),
        cli::Command::Tunnel {
            command,
            route,
            ports,
            credential,
        } => commands::tunnel::run(command, route, ports, credential),
        cli::Command::Exec {
            name,
            credential,
            dir,
            command,
        } => commands::remote_exec::run(name, credential, dir, command),
        cli::Command::DeploySetup { app, server } => commands::deploy_setup::run(app, server),
        cli::Command::Deploy {
            targets,
            group,
            server,
            credential,
            path,
            build_type,
            flags,
        } => match group {
            Some(group) => commands::deploy_group::run(&group, flags),
            None => commands::deploy::run(
                targets,
                remote::Overrides {
                    server,
                    credential,
                    path,
                    build_type,
                },
                flags,
            ),
        },
        cli::Command::Consist { group, flags } => commands::deploy_group::run(&group, flags),
        cli::Command::Watch {
            target,
            server,
            credential,
            path,
            build,
            build_type,
            foreground,
            log,
        } => commands::watch::run(commands::watch::Spec {
            target,
            overrides: remote::Overrides {
                server,
                credential,
                path,
                build_type,
            },
            build,
            foreground,
            log,
        }),
        cli::Command::Copy { from, to, credential, diff } => commands::copy::run(from, to, credential, diff),
        cli::Command::Backup {
            command:
                Some(cli::BackupCommand::Prune {
                    target,
                    server,
                    credential,
                    path,
                    keep,
                    format,
                }),
            ..
        } => commands::backup::prune(
            target,
            remote::Overrides {
                server,
                credential,
                path,
                ..Default::default()
            },
            keep,
            format,
        ),
        cli::Command::Backup {
            command: None,
            target,
            server,
            credential,
            path,
        } => commands::backup::backup(
            target,
            remote::Overrides {
                server,
                credential,
                path,
                ..Default::default()
            },
        ),
        cli::Command::Restart {
            target,
            server,
            credential,
            path,
        } => commands::restart::run(
            target,
            remote::Overrides {
                server,
                credential,
                path,
                ..Default::default()
            },
        ),
        cli::Command::History {
            name,
            limit,
            show,
            diff,
            format,
        } => commands::history::run(name, limit, show, diff, format),
        cli::Command::Rollback {
            group: Some(group),
            with_data,
            no_before,
            ..
        } => commands::rollback::run_group(&group, commands::rollback::Data { with_data, no_before }),
        cli::Command::Rollback {
            target,
            to,
            group: None,
            with_data,
            no_before,
        } => commands::rollback::run(target, to, commands::rollback::Data { with_data, no_before }),
        cli::Command::Restore {
            target,
            server,
            credential,
            path,
            from,
            with_data,
            no_before,
            list,
            json,
        } => commands::backup::restore(
            target,
            remote::Overrides {
                server,
                credential,
                path,
                ..Default::default()
            },
            from,
            commands::rollback::Data { with_data, no_before },
            list.then_some(cli::Format { json }),
        ),
        cli::Command::Completions { shell } => commands::completions::run(shell),
        cli::Command::Complete { what } => commands::complete::run(what),
        cli::Command::Export { output, with_secrets } => commands::transfer::export(output, with_secrets),
        cli::Command::Import { file, force } => commands::transfer::import(file, force),
        cli::Command::Report { copy, format } => commands::report::run(copy, format),
        cli::Command::Mcp => mcp::serve(),
        cli::Command::SelfUpdate { channel, assume_yes, force } => commands::self_update::run(channel, assume_yes, force),
        cli::Command::CheckUpdate => update::check_now(),
    };
    // Whatever the command did to the terminal - a spinner mid-error, a
    // picker abandoned with Esc - the prompt the user gets back must work.
    term::restore();
    if let Err(err) = result {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
    // Last, and only after a command succeeded: news about turnout itself must
    // not push the actual output out of view, nor decorate a failure.
    if announces {
        update::hint_and_refresh();
    }
}
