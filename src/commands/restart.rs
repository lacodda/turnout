//! `turnout restart`: run a stand's post-write command again and ask whether
//! the stand works, with nothing built and nothing sent.
//!
//! The case it is for: the files of a deploy are all there and the service
//! still runs what it had - the server was restarted in the middle of an
//! image build, the connection went for good, turnout was stopped. Deploying
//! again would build and compare everything for the one command that is
//! missing. It finishes that deploy in the history too, since the stand now
//! runs its build.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};

use crate::commands::deploy::{self, Means};
use crate::detached::{self, News};
use crate::history::{self, Outcome, Record};
use crate::progress::{self, Step};
use crate::remote::{self, Overrides, Resolved};

pub fn run(target: Option<String>, overrides: Overrides) -> Result<()> {
    let target = remote::resolve(target, overrides)?;
    let store = history::Store::open()?;
    let means = Means {
        store: &store,
        connect: &deploy::dial,
    };
    restart(&target, &means)
}

fn restart(target: &Resolved, means: &Means) -> Result<()> {
    let (app, server, path) = (&target.app, &target.server, &target.path);
    let Some(command) = &path.restart else {
        bail!(
            "path '{0}' names no command to run after writing, so there is nothing to restart - name one with `turnout path edit {0} --restart CMD`",
            path.name
        );
    };
    let records = means.store.all()?;
    if let Some(busy) = records.iter().find(|record| record.under_way() && record.on(&server.name, &path.dir)) {
        bail!(
            "deploy #{} is writing to {} this very moment, and restarts the stand itself - wait for it, or stop it first",
            busy.id,
            path.dir
        );
    }
    let live = history::running(&records, &server.name, &path.dir);

    progress::intro(format!("Restarting {}: {} → {}", deploy::label(target), app.name, server.name));
    if let Some(unchecked) = &target.unchecked {
        progress::warn(unchecked);
    }
    if let Some(cut) = live.filter(|record| !record.arrived() && record.outcome != Outcome::Deployed) {
        progress::warn(&format!(
            "deploy #{} stopped while it was writing, so {} may hold part of its build: a restart does not change that - `turnout deploy` or `turnout rollback` does",
            cut.id, path.dir
        ));
    }
    let result = on_the_stand(target, command, live, means);
    match &result {
        Ok(()) => {
            crate::journal::record("restart", Some(&deploy::label(target)), Some(&server.name), None);
            progress::outro(format!("{} is restarted", deploy::label(target)));
        }
        Err(_) => progress::outro_error(format!("{} is not restarted", deploy::label(target))),
    }
    result
}

fn on_the_stand(target: &Resolved, command: &str, live: Option<&Record>, means: &Means) -> Result<()> {
    let connect = || (means.connect)(target);
    let where_to = target.connection_label();
    let step = Step::start(format!("Connecting to {where_to} ..."));
    let mut session = connect()?;
    let dialect = remote::dialect(&session, &target.server);
    step.done(format!("Connected to {where_to}"));

    // The last deploy may have lost sight of its restart while the restart
    // went on. Two `docker compose up --build` over each other help nobody.
    let left = live.and_then(|record| Some((record.id, record.running.as_deref()?)));
    let followed = match left {
        Some((id, run)) => {
            let step = Step::start(format!("Looking for the restart deploy #{id} left running ..."));
            let output = detached::follow(&mut session, dialect, run, command, connect, |news| {
                if let News::Line(line) = news {
                    step.update(format!("The restart of deploy #{id} is still going: {command} · {line}"));
                }
            });
            match output {
                Ok(None) => {
                    step.clear();
                    None
                }
                Ok(Some(output)) => Some(deploy::finish_restart(step, command, Ok(output))),
                Err(err) => Some(deploy::finish_restart(step, command, Err(err))),
            }
        }
        None => None,
    };
    let note = |what: &dyn Fn(&mut Record)| {
        if let Some(live) = live {
            amend(means.store, live.id, what);
        }
    };
    let result = match followed {
        Some(result) => result,
        None => deploy::run_restart(&mut session, dialect, target, command, &connect, &mut |run| {
            note(&|record| record.running = Some(run.to_string()));
        }),
    };
    let still = result.as_ref().err().and_then(deploy::left_running);
    let restart = history::Restart::new(command, &result);
    let (check, verdict) = match (&result, &target.health) {
        (Ok(_), Some(check)) => {
            let (answer, verdict) = deploy::ask_health(check, target, &session, dialect);
            (Some(answer), verdict.map_err(|failed| anyhow!(failed)))
        }
        (Ok(_), None) => (None, Ok(())),
        (Err(_), _) => (None, result.map(|_| ())),
    };
    let at = crate::output::iso8601(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs());
    let finished = live.filter(|record| record.outcome != Outcome::Deployed && record.arrived() && verdict.is_ok());
    note(&|record| {
        record.restarted(history::Restarted {
            at: at.clone(),
            restart: restart.clone(),
            check: check.clone(),
        });
        record.running = still.clone();
    });
    if let Some(record) = finished {
        progress::info(&format!(
            "Deploy #{} is through: its files were all there, and the restart was what it lacked",
            record.id
        ));
    }
    verdict
}

/// Write `what` into the record as it is now: this command read it before it
/// dialled.
fn amend(store: &history::Store, id: u64, what: &dyn Fn(&mut Record)) {
    let attempt = || -> Result<()> {
        let mut record = store
            .all()?
            .into_iter()
            .find(|record| record.id == id)
            .ok_or_else(|| anyhow!("#{id} is no longer in it"))?;
        what(&mut record);
        store.amend(&record)
    };
    if let Err(err) = attempt() {
        progress::warn(&format!("the history does not have this restart: {err:#}"));
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::commands::deploy::tests::{a_build, a_target};
    use crate::commands::deploy::{Options, Shipment, ship};
    use crate::history::Store;
    use crate::model::{HealthCheck, Probe};
    use crate::ssh::tests::Stand;

    fn here<'a>(posix: &'a str, windows: &'a str) -> &'a str {
        if cfg!(windows) { windows } else { posix }
    }

    fn records(kept: &Path) -> Vec<Record> {
        Store::at(kept.to_path_buf()).all().unwrap()
    }

    /// A deploy whose files arrived and whose restart failed is finished by a
    /// restart that works, and by nothing less: one that fails again, or a
    /// stand that does not answer, leaves it as it was. Every try is kept.
    #[test]
    fn a_restart_finishes_the_deploy_that_lacked_it() {
        let stand = Stand::spawn_shell();
        let (server, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let site = server.path().join("site");
        // Fails until somebody has made room.
        let command = here("test -f ../room && echo up > up.txt", "if exist ..\\room (echo up> up.txt) else (exit /b 3)");
        let mut target = a_target(&site.display().to_string(), Some(command), None, "http://127.0.0.1:1");
        let store = Store::at(kept.path().to_path_buf());
        let means = Means {
            store: &store,
            connect: &|_| Ok(stand.session()),
        };
        let (_dist, build) = a_build(&[("index.html", "v1")]);
        let shipped = ship(&target, &Shipment::of(&build), &Options::default(), &means);
        assert!(
            shipped.note.is_some_and(|note| note.contains("turnout restart web-stand")),
            "the way out is named"
        );
        assert_eq!(records(kept.path())[0].outcome, Outcome::Partial);

        restart(&target, &means).unwrap_err();
        std::fs::write(server.path().join("room"), "").unwrap();
        target.health = Some(HealthCheck {
            probe: Probe::Command(here("grep -q nothing up.txt", "findstr nothing up.txt").into()),
            wait: Some(0),
        });
        let error = restart(&target, &means).unwrap_err().to_string();
        assert!(error.contains("the health check failed"), "{error}");
        let record = records(kept.path()).remove(0);
        assert_eq!((record.outcome, record.restarts.len()), (Outcome::Partial, 2));
        assert!(record.error.is_some());

        target.health = Some(HealthCheck {
            probe: Probe::Command(here("grep -q up up.txt", "findstr up up.txt").into()),
            wait: Some(0),
        });
        restart(&target, &means).unwrap();
        let record = records(kept.path()).remove(0);
        assert_eq!((record.outcome, record.error.clone()), (Outcome::Deployed, None));
        assert!(!record.restart.as_ref().unwrap().ok, "how the deploy itself went is not rewritten");
        let tries: Vec<(bool, Option<bool>)> = record
            .restarts
            .iter()
            .map(|again| (again.restart.ok, again.check.as_ref().map(|check| check.ok)))
            .collect();
        assert_eq!(tries, [(false, None), (true, Some(false)), (true, Some(true))]);
    }

    /// A deploy that lost sight of its restart left it running: the next
    /// restart waits for that one, and does not start another over it. Once it
    /// is over, a restart is a restart again.
    #[test]
    fn a_restart_left_running_is_waited_for() {
        let stand = Stand::spawn_shell();
        let (server, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let site = server.path().join("site");
        let command = here(
            "echo one >> runs.txt; while [ ! -f go ]; do sleep 1; done; echo done",
            "echo one>> runs.txt& (for /l %i in (1,1,90) do @if not exist go ping -n 2 127.0.0.1 >nul)& echo done",
        );
        let mut target = a_target(&site.display().to_string(), None, None, "http://127.0.0.1:1");
        let store = Store::at(kept.path().to_path_buf());
        let means = Means {
            store: &store,
            connect: &|_| Ok(stand.session()),
        };
        let (_dist, build) = a_build(&[("index.html", "v1")]);
        ship(&target, &Shipment::of(&build), &Options::default(), &means).result.unwrap();
        target.path.restart = Some(command.into());

        // What a deploy killed in the middle of its restart leaves: the run
        // going on, and its name in the record.
        let mut session = stand.session();
        let dialect = remote::dialect(&session, &target.server);
        let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            remote::restart(&mut session, dialect, &target.path, command, None, &|| Ok(stand.session()), |news| {
                if let News::Started(run) = news {
                    amend(&store, 1, &|record| {
                        (record.outcome, record.running) = (Outcome::Partial, Some(run.to_string()));
                    });
                    std::panic::resume_unwind(Box::new("killed"));
                }
            })
        }));
        assert!(killed.is_err() && records(kept.path())[0].running.is_some(), "the run was never left");

        let runs = || std::fs::read_to_string(site.join("runs.txt")).unwrap_or_default().lines().count();
        // It may end once it has been asked after, and not before.
        let asked = stand.commands() + 3;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let waited = std::time::Instant::now();
                while stand.commands() < asked && waited.elapsed().as_secs() < 60 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                std::fs::write(site.join("go"), "").unwrap();
            });
            restart(&target, &means).unwrap();
        });
        assert_eq!(runs(), 1, "a second one was started over it");
        let record = records(kept.path()).remove(0);
        assert_eq!((record.outcome, record.running.clone()), (Outcome::Deployed, None));
        assert!(record.restarts[0].restart.output.contains("done"), "{:?}", record.restarts);

        target.path.restart = Some("echo two>> runs.txt".into());
        restart(&target, &means).unwrap();
        assert_eq!(runs(), 2);
    }

    /// A deploy on its way restarts the stand itself, and a path without a
    /// command has nothing to run.
    #[test]
    fn what_cannot_be_restarted_says_why() {
        let kept = tempfile::tempdir().unwrap();
        let store = Store::at(kept.path().to_path_buf());
        let means = Means {
            store: &store,
            connect: &|_| panic!("nothing is dialled"),
        };
        let error = restart(&a_target("/srv/site", None, None, "http://127.0.0.1:1"), &means)
            .unwrap_err()
            .to_string();
        assert!(error.contains("turnout path edit"), "{error}");
    }
}
