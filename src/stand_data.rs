//! A stand's data: copied before a deploy writes, put back only when asked.
//!
//! What a deploy sends can be sent again; what people have put into the stand
//! since cannot. A build that migrates the database leaves the build before it
//! with a schema it does not know, and a rollback of the files alone does not
//! help. So a path can name a command that runs on the server before anything
//! is written, while the old build still runs: `pg_dump`, `sqlite3 .backup`, a
//! script of the project's own. It gets a name to copy to in `$TURNOUT_BACKUP`,
//! beside the archives of the files and under the same time, and when it fails
//! the deploy does not begin (ADR 0051).
//!
//! turnout never knows what the data is. It makes the name, runs the command,
//! looks whether anything is there, and prunes old copies with the archives.

use anyhow::{Context, Result, bail};

use crate::detached::News;
use crate::progress::{self, Step};
use crate::remote::{self, Resolved};
use crate::shell::Dialect;
use crate::ssh::Session;

/// The variable a stand's command reads the copy's place from: where to write
/// it, and where to read it back.
pub const VARIABLE: &str = "TURNOUT_BACKUP";

/// What a copy's name ends in, after the time it shares with its archive.
const ENDING: &str = ".data";

/// Whether a listing entry is one of our copies. As with the archives
/// ([`remote::is_backup_name`]), anything else in the directory is the user's.
pub fn is_copy_name(entry: &str) -> bool {
    entry.strip_suffix(ENDING).is_some_and(remote::is_stamp)
}

/// The copy taken with the archive `archive`.
pub fn copy_with(archive: &str) -> String {
    format!("{}{ENDING}", archive.trim_end_matches(remote::ARCHIVE))
}

/// The archive taken with the copy `copy`.
pub fn archive_of(copy: &str) -> String {
    format!("{}{}", copy.trim_end_matches(ENDING), remote::ARCHIVE)
}

/// What puts a copy back is no use without what takes one.
pub fn check_pair(before: Option<&str>, restore_data: Option<&str>) -> Result<()> {
    if restore_data.is_some() && before.is_none() {
        bail!("a command that puts the data back needs one that copies it first - give --before as well");
    }
    Ok(())
}

/// Whether a path's command has to leave a copy: it names the variable, or
/// the path says how the copy is put back. One that does neither is run for
/// something else, and owes nothing.
fn owes_a_copy(path: &crate::model::Path, command: &str) -> bool {
    path.restore_data.is_some() || command.contains(VARIABLE)
}

/// `command` as it runs on the stand, with the place of the copy `name`.
fn with_place(dialect: Dialect, target: &Resolved, name: &str, command: &str) -> String {
    let command = remote::on_stand(dialect, target.stand_port, command);
    let place = match dialect {
        Dialect::Posix => place(target, name),
        // The separator Windows' own programs take: `copy` reads a word after
        // a slash as a switch.
        Dialect::Windows | Dialect::PowerShell => place(target, name).replace('/', "\\"),
    };
    dialect.with_variable(VARIABLE, &place, &command)
}

fn place(target: &Resolved, name: &str) -> String {
    remote::join_remote(&remote::backups_dir(&target.path.dir), name)
}

/// What running a path's `before` came to.
pub struct Taken {
    /// What the command printed.
    pub output: String,
    /// The copy it left, when it left one.
    pub copy: Option<String>,
}

/// Run what the path asks for before a deploy writes, and say what it left.
///
/// `archive` is the backup of the files taken for the same deploy, whose time
/// the copy shares. A command that failed, or that owes a copy and left none,
/// is an error, and what it left half-made goes: a copy that may be whole or
/// may not is worse than none the day it is needed.
pub fn take(
    session: &mut Session,
    dialect: Dialect,
    target: &Resolved,
    command: &str,
    archive: Option<&str>,
    connect: &dyn Fn() -> Result<Session>,
) -> Result<Taken> {
    let backups = remote::backups_dir(&target.path.dir);
    remote::check_quotable(dialect, &[&target.path.dir, &backups])?;
    let archive = match archive {
        Some(archive) => archive.to_string(),
        None => {
            let taken = remote::list_backups(session, dialect, &target.path.dir)?.taken();
            remote::free_backup_name(&remote::backup_name(), &taken)
        }
    };
    let name = copy_with(&archive);
    let step = Step::start(format!("Before writing: {command}"));
    remote::exec(session, &dialect.mkdir_p(&backups)).with_context(|| format!("cannot create {backups}, where the copy of the data goes"))?;
    let ran = remote::on_its_own(session, dialect, &target.path, &with_place(dialect, target, &name, command), connect, |news| {
        if let News::Line(line) = news {
            step.update(format!("Before writing: {command} · {line}"));
        }
    });
    let ran = ran.and_then(|output| Ok((output, look(session, target, &name)?)));
    let (output, left) = match ran {
        Ok((output, left)) if !matches!(left, Left::Nothing) || !owes_a_copy(&target.path, command) => (output, left),
        ended => {
            step.clear();
            let _ = remove(session, dialect, target, &name);
            return Err(match ended {
                Err(err) => err,
                Ok((output, _)) => anyhow::anyhow!("`{command}` left no copy of the data in ${VARIABLE}{}", said(&output)),
            });
        }
    };
    let size = match left {
        Left::Nothing => {
            step.done(format!("Ran before writing: {command}"));
            return Ok(Taken { output, copy: None });
        }
        Left::File(bytes) => format!(" ({})", progress::human_bytes(bytes)),
        Left::Directory => String::new(),
    };
    // A database in one file, readable by every account of the server, would
    // be a way around the database's own password.
    if let Some(private) = dialect.owner_only(&place(target, &name))
        && let Err(err) = remote::exec(session, &private)
    {
        progress::warn(&format!("the copy {name} stays readable as `{command}` left it: {err:#}"));
    }
    step.done(format!("Copied the data to {name}{size} in {backups}"));
    Ok(Taken { output, copy: Some(name) })
}

/// ` - it said: ...`, when a command said anything.
fn said(output: &str) -> String {
    match output.trim() {
        "" => String::new(),
        output => format!(" - it said: {output}"),
    }
}

/// What is at a copy's place.
enum Left {
    /// Nothing, or an empty file: what a dump that failed inside a redirect
    /// leaves behind.
    Nothing,
    File(u64),
    Directory,
}

fn look(session: &Session, target: &Resolved, name: &str) -> Result<Left> {
    let place = place(target, name);
    Ok(match session.size_of(&place).with_context(|| format!("cannot look at the copy {place}"))? {
        None | Some(crate::ssh::Size::File(0)) => Left::Nothing,
        Some(crate::ssh::Size::File(bytes)) => Left::File(bytes),
        Some(crate::ssh::Size::Directory) => Left::Directory,
    })
}

/// Put the copy `name` back with the path's command.
pub fn put_back(session: &mut Session, dialect: Dialect, target: &Resolved, name: &str, connect: &dyn Fn() -> Result<Session>) -> Result<()> {
    let Some(command) = &target.path.restore_data else {
        bail!("{}", no_way_back(&target.path));
    };
    let step = Step::start(format!("Putting the data back from {name}: {command}"));
    let ran = remote::on_its_own(session, dialect, &target.path, &with_place(dialect, target, name, command), connect, |news| {
        if let News::Line(line) = news {
            step.update(format!("Putting the data back from {name}: {command} · {line}"));
        }
    });
    match ran {
        Ok(output) => {
            step.done(format!("Put the data back from {name}"));
            if !output.trim().is_empty() {
                progress::info(output.trim_end());
            }
            Ok(())
        }
        Err(err) => {
            step.clear();
            Err(err.context(format!("the data was not put back from {name}, or only in part")))
        }
    }
}

/// A copy to put back where no deploy does it: after a restore, or with a
/// stand that goes back to the backup its group took.
pub struct Refill<'a> {
    pub copy: &'a str,
    /// Write over the data as it is now without a copy of it.
    pub no_before: bool,
}

impl Refill<'_> {
    /// Make sure of the copy, and copy what is about to be written over, while
    /// nothing has changed yet. Says what the new copy is called.
    pub fn make_ready(&self, session: &mut Session, dialect: Dialect, target: &Resolved, connect: &dyn Fn() -> Result<Session>) -> Result<Option<String>> {
        if !remote::list_backups(session, dialect, &target.path.dir)?
            .data
            .iter()
            .any(|copy| copy == self.copy)
        {
            bail!("the copy of the data {} is not in {}", self.copy, remote::backups_dir(&target.path.dir));
        }
        let Some(command) = target.path.before.as_ref().filter(|_| !self.no_before) else {
            return Ok(None);
        };
        take(session, dialect, target, command, None, connect)
            .map(|taken| taken.copy)
            .context("the data as it is now could not be copied, and nothing was changed - `--no-before` goes on without that copy")
    }
}

/// Why `--with-data` can do nothing for a path.
pub fn no_way_back(path: &crate::model::Path) -> String {
    format!(
        "path '{0}' does not say how its data is put back - name the command with `turnout path edit {0} --restore-data CMD`, or `stand.restore_data` in the app's {1}; it reads the copy from ${VARIABLE}",
        path.name,
        crate::described::FILE
    )
}

/// Take a copy away again.
pub fn remove(session: &Session, dialect: Dialect, target: &Resolved, name: &str) -> Result<()> {
    remote::exec(session, &dialect.remove_trees(&[&place(target, name)])).map(|_| ())
}

/// What a person has to know when the files of a stand went back and its data
/// did not: where the copy is, and the command that puts it back. `tried` is
/// the build that had it since - "newer" for a deploy, and "older" for a
/// rollback that did not work out.
pub fn left_as_is(target: &Resolved, copy: &str, tried: &str) -> String {
    let named = target.target.as_deref().unwrap_or(&target.app.name);
    let how = match target.path.restore_data {
        Some(_) => format!("`turnout restore {named} --from {copy} --with-data` puts it back"),
        None => format!("it is in {}", remote::backups_dir(&target.path.dir)),
    };
    format!("the data stays as the {tried} build left it; the copy from before that is {copy} - {how}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::deploy::tests::{a_build, a_rebuild, a_target, backups};
    use crate::commands::deploy::{Means, Options, Shipment, ship};
    use crate::history::{Outcome, Record, Store};
    use crate::model::{HealthCheck, Probe};
    use crate::ssh::tests::Stand;

    /// A stand whose database is one file beside its deploy directory, and
    /// whose restart migrates it: writes into it what the build is.
    struct Kept {
        stand: Stand,
        server: tempfile::TempDir,
        history: tempfile::TempDir,
        target: Resolved,
    }

    impl Kept {
        fn on(stand: Stand, checked: bool) -> Self {
            let (before, restore, migrate, probe) = if stand.is_powershell() {
                (
                    "Copy-Item ../data.db $env:TURNOUT_BACKUP; 'copied'",
                    "Copy-Item $env:TURNOUT_BACKUP ../data.db",
                    "Copy-Item index.html ../data.db",
                    "if (-not (Select-String -Quiet ok health.txt)) { throw 'not well' }",
                )
            } else if cfg!(windows) {
                (
                    "copy /y ..\\data.db \"%TURNOUT_BACKUP%\" > nul && echo copied",
                    "copy /y \"%TURNOUT_BACKUP%\" ..\\data.db > nul",
                    "copy /y index.html ..\\data.db > nul",
                    "findstr ok health.txt",
                )
            } else {
                (
                    "cp ../data.db \"$TURNOUT_BACKUP\" && echo copied",
                    "cp \"$TURNOUT_BACKUP\" ../data.db",
                    "cp index.html ../data.db",
                    "grep -q ok health.txt",
                )
            };
            let server = tempfile::tempdir().unwrap();
            let check = HealthCheck {
                probe: Probe::Command(probe.into()),
                wait: Some(0),
            };
            let dir = server.path().join("site").display().to_string();
            let mut target = a_target(&dir, Some(migrate), checked.then_some(check), "http://127.0.0.1:1");
            (target.path.before, target.path.restore_data) = (Some(before.into()), Some(restore.into()));
            Self {
                stand,
                server,
                history: tempfile::tempdir().unwrap(),
                target,
            }
        }

        /// Deploy a build that says `version`; `health` is what its check reads.
        fn go(&self, version: &str, health: &str, shape: impl FnOnce(&mut Shipment, &mut Options)) -> Result<()> {
            // Another build of the same size: enough changed files for an archive.
            let make = if version.len().is_multiple_of(2) { a_build } else { a_rebuild };
            let (_dist, build) = make(&[("index.html", version), ("health.txt", health)]);
            let (mut shipment, mut options) = (Shipment::of(&build), Options::default());
            shape(&mut shipment, &mut options);
            let store = Store::at(self.history.path().to_path_buf());
            let means = Means {
                store: &store,
                connect: &|_| Ok(self.stand.session()),
            };
            ship(&self.target, &shipment, &options, &means).result
        }

        fn records(&self) -> Vec<Record> {
            Store::at(self.history.path().to_path_buf()).all().unwrap()
        }

        fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.server.path().join(file)).unwrap_or_else(|err| format!("<{err}>"))
        }

        fn write_data(&self, text: &str) {
            std::fs::write(self.server.path().join("data.db"), text).unwrap();
        }

        /// What is beside the deploy directory, in order of name.
        fn beside(&self) -> Vec<String> {
            let mut names = backups(&self.server.path().join("site"));
            names.sort();
            names
        }

        /// The data in the copy `name`.
        fn copied(&self, name: &str) -> String {
            self.read(&format!("site.backups/{name}"))
        }
    }

    fn plain(_: &mut Shipment, _: &mut Options) {}

    /// The data is copied as the old build left it, before the new one is
    /// there to change it; a rollback with the data puts that copy back, and
    /// makes one of what it replaces. In every shell a server answers with.
    #[test]
    fn a_deploy_copies_the_data_first_and_a_rollback_puts_it_back() {
        for stand in Stand::every_shell() {
            let site = Kept::on(stand, false);
            site.write_data("empty");
            site.go("v1", "ok", plain).expect("a first deploy has no directory to run a command in");
            assert_eq!(site.records()[0].data_copy, None);
            assert!(site.beside().is_empty(), "{:?}", site.beside());

            site.write_data("what people wrote under v1");
            site.go("v2-", "ok", plain).unwrap();
            assert_eq!(site.read("data.db"), "v2-", "the new build migrated it");
            let record = &site.records()[1];
            let copy = record.data_copy.clone().expect("the record names the copy");
            assert_eq!(site.copied(&copy), "what people wrote under v1");
            assert!(
                record.before.as_ref().is_some_and(|before| before.ok && before.output.contains("copied")),
                "{record:?}"
            );
            assert_eq!(site.beside(), [copy.as_str()], "no archive was asked for, and none is there");

            site.write_data("what people wrote under v2");
            site.go("v1", "ok", |shipment, _| shipment.data = Some(copy.clone())).unwrap();
            let record = site.records()[2].clone();
            assert_eq!(record.data_from.as_deref(), Some(copy.as_str()));
            let fresh = record.data_copy.expect("what was replaced is copied too");
            assert_eq!(site.copied(&fresh), "what people wrote under v2");
            // Put back after the files and before the restart, which migrates
            // what it finds: the build that wrote that data is the one there.
            assert_eq!(site.read("data.db"), "v1");
            assert_eq!(site.read("site/index.html"), "v1");
        }
    }

    /// A command that fails, or that owes a copy and leaves none, stops the
    /// deploy while there is nothing to put back: no file written, no half of
    /// a copy left, and no backup of a deploy that did not happen.
    #[test]
    fn a_deploy_does_not_begin_without_the_copy_it_owes() {
        let (fails, leaves_none, leaves_an_empty_one) = if cfg!(windows) {
            (
                "echo half> \"%TURNOUT_BACKUP%\" & echo no space left & exit /b 3",
                "echo nothing to copy",
                "type nul > \"%TURNOUT_BACKUP%\"",
            )
        } else {
            (
                "echo half > \"$TURNOUT_BACKUP\"; echo no space left; exit 3",
                "echo nothing to copy",
                ": > \"$TURNOUT_BACKUP\"",
            )
        };
        let mut site = Kept::on(Stand::spawn_shell(), true);
        site.write_data("one");
        site.go("v1", "ok", plain).unwrap();
        for (command, says) in [
            (fails, "no space left"),
            (leaves_none, "nothing to copy"),
            (leaves_an_empty_one, "left no copy"),
        ] {
            site.target.path.before = Some(command.into());
            let err = format!("{:#}", site.go("v2-", "ok", plain).unwrap_err());
            assert!(
                err.contains(says) && err.contains("nothing was written") && err.contains("--no-before"),
                "{err}"
            );
            assert_eq!(site.read("site/index.html"), "v1");
            assert!(site.beside().is_empty(), "{:?}", site.beside());
            let record = site.records().pop().unwrap();
            assert_eq!((record.outcome, record.data_copy), (Outcome::Failed, None));
            assert!(record.before.is_some_and(|before| !before.ok && before.output.contains(says)));
        }
        site.go("v2-", "ok", |_, options| options.no_before = true).unwrap();
        assert_eq!(site.read("site/index.html"), "v2-", "asked to, it deploys without the copy");
        assert_eq!(site.records().pop().unwrap().before, None);

        // A command that never heard of the copy owes none.
        (site.target.path.before, site.target.path.restore_data) = (Some(leaves_none.into()), None);
        site.go("v3", "ok", plain).unwrap();
        let record = site.records().pop().unwrap();
        assert!(record.before.is_some_and(|before| before.ok) && record.data_copy.is_none());
    }

    /// A deploy that fails its check takes the files back and not the data:
    /// what people wrote meanwhile may be in it. The error says where the
    /// copy is. A rollback that had put the data back takes that back too.
    #[test]
    fn a_failed_check_leaves_the_data_and_says_so() {
        let site = Kept::on(Stand::spawn_shell(), true);
        site.write_data("empty");
        site.go("v1", "ok", plain).unwrap();
        site.write_data("one");
        let err = format!("{:#}", site.go("v2-", "down", plain).unwrap_err());
        let record = site.records().pop().unwrap();
        let copy = record.data_copy.clone().expect("the copy stays when the files were written");
        assert_eq!(record.outcome, Outcome::RolledBack);
        assert!(err.contains("the data stays as the newer build left it") && err.contains(&copy), "{err}");
        assert!(err.contains(&format!("turnout restore web-stand --from {copy} --with-data")), "{err}");
        assert_eq!((site.read("site/index.html").as_str(), site.copied(&copy).as_str()), ("v1", "one"));
        assert!(
            site.beside().contains(&archive_of(&copy)),
            "the archive and the copy are one pair: {:?}",
            site.beside()
        );

        // A rollback that fails the same way had the older build on the data.
        let err = format!("{:#}", site.go("v0", "down", |shipment, _| shipment.rollback_of = Some(1)).unwrap_err());
        assert!(err.contains("the data stays as the older build left it"), "{err}");

        site.write_data("two");
        site.go("v3", "down", |shipment, _| shipment.data = Some(copy.clone())).unwrap_err();
        let record = site.records().pop().unwrap();
        let own = record.data_copy.clone().unwrap();
        assert_eq!((record.data_from.as_deref(), site.copied(&own).as_str()), (Some(copy.as_str()), "two"));
        // The restart after the way back migrates what it found: `two`, by v1.
        assert_eq!((site.read("site/index.html").as_str(), site.read("data.db").as_str()), ("v1", "v1"));
    }

    /// The copy a rollback needs may be pruned by now: it is looked for
    /// before anything is written.
    #[test]
    fn a_rollback_to_a_copy_that_is_gone_writes_nothing() {
        let site = Kept::on(Stand::spawn_shell(), false);
        site.write_data("one");
        site.go("v1", "ok", plain).unwrap();
        let gone = "20200101-120000.data";
        let err = format!("{:#}", site.go("v2-", "ok", |shipment, _| shipment.data = Some(gone.into())).unwrap_err());
        assert!(err.contains(gone) && err.contains("no longer"), "{err}");
        assert_eq!(site.read("site/index.html"), "v1");
        assert_eq!(site.records().pop().unwrap().outcome, Outcome::Failed);
    }

    /// The pair of one moment is found by name alone, and nothing of the
    /// user's in that directory passes for a copy.
    #[test]
    fn a_copy_shares_its_archive_s_time() {
        assert_eq!(copy_with("20270101-120000.tar.gz"), "20270101-120000.data");
        assert_eq!(copy_with("20270101-120000_02.tar.gz"), "20270101-120000_02.data");
        assert_eq!(archive_of("20270101-120000_02.data"), "20270101-120000_02.tar.gz");
        assert!(is_copy_name("20270101-120000.data") && is_copy_name("20270101-120000_02.data"));
        for others in ["site.data", "20270101-120000.tar.gz", "20270101-120000.data.part", "20270101.data", ".data"] {
            assert!(!is_copy_name(others), "{others}");
        }
    }

    #[test]
    fn putting_back_needs_a_copy() {
        assert!(check_pair(None, None).is_ok() && check_pair(Some("dump"), None).is_ok() && check_pair(Some("dump"), Some("load")).is_ok());
        assert!(check_pair(None, Some("load")).unwrap_err().to_string().contains("--before"));
    }
}
