use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::cli::Format;
use crate::commands::rollback::Data;
use crate::progress::Step;
use crate::shell::Dialect;
use crate::ssh::Session;
use crate::stand_data::{self, Refill};
use crate::{output, progress, remote};

pub fn backup(target_name: Option<String>, overrides: remote::Overrides) -> Result<()> {
    let target = remote::resolve(target_name, overrides)?;
    let dir = &target.path.dir;
    let step = Step::start(format!("Connecting to {} ...", target.connection_label()));
    let connect = || remote::connect(&target.server, &target.credential);
    let mut session = connect()?;
    let dialect = remote::dialect(&session, &target.server);
    step.update(format!("Backing up {dir} ..."));
    let name = remote::run_backup(&session, dialect, dir)?;
    step.done(format!("Backup {} created in {}", name.trim(), remote::backups_dir(dir)));
    crate::journal::record("backup", Some(&target.app.name), Some(&target.server.name), Some(name.trim()));
    // A stand that says how its data is copied is not backed up without it.
    if let Some(command) = &target.path.before {
        stand_data::take(&mut session, dialect, &target, command, Some(name.trim()), &connect)
            .with_context(|| format!("the files are in {name}, and the data of the stand is not copied"))?;
    }
    keep_only(&session, dialect, &target);
    Ok(())
}

/// Prune a stand's backups down to what it keeps, after a backup was left
/// there - by `backup`, `deploy --backup`, or a deploy rolled back to one.
///
/// Best-effort: the backup that was just taken is the point of the command,
/// and an old one that would not go is a warning, not a failure of it.
pub fn keep_only(session: &Session, dialect: Dialect, target: &remote::Resolved) {
    let keep = target.keep_backups;
    match remote::prune_backups(session, dialect, &target.path.dir, keep) {
        Ok(pruned) if pruned.removed.is_empty() => {}
        Ok(pruned) => crate::progress::info(&format!(
            "Removed {} - the stand keeps the newest {keep} backup{}{}",
            describe(&pruned.removed),
            if keep == 1 { "" } else { "s" },
            match &target.target {
                Some(name) => format!(" (`turnout target edit {name} --keep-backups N` changes it)"),
                None => String::new(),
            }
        )),
        Err(err) => crate::progress::warn(&format!("could not prune the old backups: {err:#}")),
    }
}

/// `the old backup 20261001-120000.tar.gz`, or `3 old backups`.
fn describe(removed: &[String]) -> String {
    match removed {
        [one] => format!("the old backup {one}"),
        many => format!("{} old backups", many.len()),
    }
}

/// What `backup prune --json` reports.
#[derive(Serialize)]
struct PruneView {
    dir: String,
    keep: u32,
    removed: Vec<String>,
    /// How many archives are left, and how many copies of the data.
    kept: usize,
    kept_data: usize,
}

/// `backup prune`: remove all but the newest backups of a stand.
pub fn prune(target_name: Option<String>, overrides: remote::Overrides, keep: Option<u32>, format: Format) -> Result<()> {
    let target = remote::resolve(target_name, overrides)?;
    let keep = keep.unwrap_or(target.keep_backups);
    let dir = remote::backups_dir(&target.path.dir);
    let step = Step::start(format!("Connecting to {} ...", target.connection_label()));
    let session = remote::connect(&target.server, &target.credential)?;
    let dialect = remote::dialect(&session, &target.server);
    step.update(format!("Pruning {dir} ..."));
    let pruned = remote::prune_backups(&session, dialect, &target.path.dir, keep)?;
    step.clear();
    if !pruned.removed.is_empty() {
        crate::journal::record(
            "backup.prune",
            Some(&target.app.name),
            Some(&target.server.name),
            Some(&format!("{} removed", pruned.removed.len())),
        );
    }
    let view = PruneView {
        dir,
        keep,
        removed: pruned.removed,
        kept: pruned.kept.archives.len(),
        kept_data: pruned.kept.data.len(),
    };
    output::emit(format, &view, |view| {
        let plural = |count: usize| if count == 1 { "" } else { "s" };
        let data = match view.kept_data {
            0 => String::new(),
            1 => " and 1 copy of the data".to_string(),
            many => format!(" and {many} copies of the data"),
        };
        if view.removed.is_empty() {
            return format!(
                "Nothing to prune: {} backup{}{data} in {}, and it keeps {}.",
                view.kept,
                plural(view.kept),
                view.dir,
                view.keep
            );
        }
        let mut lines = vec![format!(
            "Removed {} backup{} from {}, kept the newest {}{data}:",
            view.removed.len(),
            plural(view.removed.len()),
            view.dir,
            view.kept
        )];
        lines.extend(view.removed.iter().map(|name| format!("  {name}")));
        lines.join("\n")
    })
}

/// What `restore --list` reports: the archives in a target's backup directory
/// and the copies of its data, each newest first. The two of one moment have
/// one name up to the ending.
#[derive(Serialize)]
struct Listing {
    dir: String,
    backups: Vec<String>,
    data: Vec<String>,
}

impl Listing {
    /// One line per moment, newest first: an archive, and whether its data is
    /// with it, or a copy of the data alone.
    fn lines(&self) -> Vec<String> {
        let mut moments: Vec<(&String, &str)> = self
            .backups
            .iter()
            .map(|archive| {
                (
                    archive,
                    if self.data.contains(&stand_data::copy_with(archive)) {
                        "  with its data"
                    } else {
                        ""
                    },
                )
            })
            .chain(
                self.data
                    .iter()
                    .filter(|copy| !self.backups.contains(&stand_data::archive_of(copy)))
                    .map(|copy| (copy, "  the data alone")),
            )
            .collect();
        // The times are compared, not the names: the endings differ.
        moments.sort_by_key(|(name, _)| std::cmp::Reverse(name.split('.').next().unwrap_or_default().to_string()));
        let width = moments.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
        moments
            .iter()
            .map(|(name, what)| format!("{name:width$}{what}").trim_end().to_string())
            .collect()
    }
}

/// What a `restore` puts back.
struct Chosen {
    /// The archive of the files; `None` when a copy of the data was named.
    archive: Option<String>,
    /// The copy of the data, when it was asked for.
    data: Option<String>,
}

impl Chosen {
    /// What `from` and `--with-data` come to among the backups there are,
    /// decided before anything is written.
    fn among(there: &remote::Backups, from: Option<String>, with_data: bool, dir: &str, app: &str) -> Result<Self> {
        if let Some(copy) = from.as_ref().filter(|name| stand_data::is_copy_name(name)) {
            if !with_data {
                bail!("{copy} is a copy of the data, which goes back only when asked: add --with-data");
            }
            return Ok(Self {
                archive: None,
                data: Some(copy.clone()),
            });
        }
        let archive = match from {
            Some(name) => name,
            // Ordered by name, not by the listing: the names are fixed-width
            // timestamps, and the two shells list in orders of their own.
            None => match there.archives.first() {
                Some(newest) => newest.clone(),
                None => match there.data.first() {
                    Some(copy) => {
                        bail!("no backup of the files in {dir} - its newest copy of the data is {copy}: --from {copy} --with-data puts that back alone")
                    }
                    None => bail!("no backups in {dir} - create one with `turnout backup {app}`"),
                },
            },
        };
        let data = match with_data {
            false => None,
            true => Some(there.data_with(&archive).map(str::to_string).ok_or_else(|| {
                let with: Vec<&str> = there
                    .archives
                    .iter()
                    .filter(|name| there.data_with(name).is_some())
                    .map(String::as_str)
                    .collect();
                match with.is_empty() {
                    true => anyhow::anyhow!("no copy of the data was taken with {archive}, nor with any other backup in {dir}"),
                    false => anyhow::anyhow!("no copy of the data was taken with {archive} - these have one: {}", with.join(", ")),
                }
            })?),
        };
        Ok(Self { archive: Some(archive), data })
    }
}

/// `restore`; `list` is `Some` with how to print the list when only listing.
pub fn restore(target_name: Option<String>, overrides: remote::Overrides, from: Option<String>, data: Data, list: Option<Format>) -> Result<()> {
    let target = remote::resolve(target_name, overrides)?;
    let deploy_dir = &target.path.dir;
    let backups_raw = remote::backups_dir(deploy_dir);
    if data.with_data && target.path.restore_data.is_none() {
        bail!("{}", stand_data::no_way_back(&target.path));
    }
    let step = Step::start(format!("Connecting to {} ...", target.connection_label()));
    let connect = || remote::connect(&target.server, &target.credential);
    let mut session = connect()?;
    let dialect = remote::dialect(&session, &target.server);
    remote::check_quotable(dialect, &[deploy_dir, &backups_raw])?;
    let there = remote::list_backups(&session, dialect, deploy_dir)?;
    step.clear();

    if let Some(format) = list {
        let listing = Listing {
            dir: backups_raw,
            backups: there.archives,
            data: there.data,
        };
        let app = target.app.name.clone();
        return output::emit(format, &listing, |listing| {
            if listing.backups.is_empty() && listing.data.is_empty() {
                return format!("No backups yet in {} - create one with `turnout backup {app}`.", listing.dir);
            }
            listing.lines().join("\n")
        });
    }

    let chosen = Chosen::among(&there, from, data.with_data, &backups_raw, &target.app.name)?;
    let refill = chosen.data.as_deref().map(|copy| Refill {
        copy,
        no_before: data.no_before,
    });
    let fresh = match &refill {
        Some(refill) => refill.make_ready(&mut session, dialect, &target, &connect)?,
        None => None,
    };
    if let Some(name) = &chosen.archive {
        let step = Step::start(format!("Restoring {name} into {deploy_dir} ..."));
        let left = remote::restore_backup(&session, dialect, deploy_dir, name)?;
        step.done(format!("Restored {name} into {deploy_dir}"));
        if !left.is_empty() {
            progress::warn(&remote::not_removed_note(deploy_dir, &left, "the backup's"));
        }
    }
    let what = [&chosen.archive, &chosen.data].into_iter().flatten().cloned().collect::<Vec<_>>().join(", ");
    crate::journal::record("restore", Some(&target.app.name), Some(&target.server.name), Some(&what));
    if let Some(refill) = &refill {
        let replaced = || match &fresh {
            Some(fresh) => format!("the data as it was before this restore is in {fresh}"),
            None => "no copy was taken of the data as it was before this restore".to_string(),
        };
        stand_data::put_back(&mut session, dialect, &target, refill.copy, &connect).with_context(replaced)?;
        progress::info(&replaced());
    }
    if let Some(restart) = &target.path.restart {
        // The same post-write command a deploy runs, run the same way: in the
        // deploy directory, and detached from this connection. Until v0.24 a
        // restore ran it in the home directory, which a deploy stopped doing
        // in v0.11.
        let step = Step::start(format!("Running: {restart}"));
        let output = remote::restart(&mut session, dialect, &target.path, restart, target.stand_port, &connect, |line| {
            step.update(format!("Running: {restart} · {line}"))
        })?;
        step.done(format!("Restarted: {restart}"));
        if !output.trim().is_empty() {
            println!("{}", output.trim_end());
        }
    }
    if fresh.is_some() {
        keep_only(&session, dialect, &target);
    }
    if chosen.data.is_none()
        && let Some(copy) = chosen.archive.as_deref().and_then(|archive| there.data_with(archive))
    {
        progress::info(&format!(
            "The data stays as it is. Its copy of that time is {copy}, and --with-data puts it back with the files."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{Backups, is_backup_name};

    /// The newest backup in a directory listing; anything that is not one of
    /// our archives is the user's and is never a candidate.
    fn newest(listing: &str) -> Option<String> {
        Backups::in_listing(listing).archives.into_iter().next()
    }

    const MIXED: &str = "20270101-120000.tar.gz\n20270101-120000.data\n20270102-120000.tar.gz\n20270103-120000.data\nnotes.data\n";

    /// One line per moment: what has its data with it, and what is data alone.
    #[test]
    fn the_list_says_which_backups_have_the_data() {
        let there = Backups::in_listing(MIXED);
        let listing = Listing {
            dir: "/srv/site.backups".into(),
            backups: there.archives,
            data: there.data,
        };
        assert_eq!(
            listing.lines(),
            [
                "20270103-120000.data    the data alone",
                "20270102-120000.tar.gz",
                "20270101-120000.tar.gz  with its data"
            ]
        );
    }

    /// The data goes back only when asked, and only from a copy of the same
    /// moment as the files - or alone, when the copy itself is named.
    #[test]
    fn the_data_goes_back_only_from_its_own_moment() {
        let there = Backups::in_listing(MIXED);
        let among = |from: Option<&str>, with_data: bool| {
            Chosen::among(&there, from.map(str::to_string), with_data, "/srv/site.backups", "site").map(|chosen| (chosen.archive, chosen.data))
        };
        let (newest, older, copy) = ("20270102-120000.tar.gz", "20270101-120000.tar.gz", "20270101-120000.data");
        assert_eq!(among(None, false).unwrap(), (Some(newest.into()), None));
        assert_eq!(among(Some(older), true).unwrap(), (Some(older.into()), Some(copy.into())));
        assert_eq!(among(Some(copy), true).unwrap(), (None, Some(copy.into())));
        let refused = |from, with_data| among(from, with_data).unwrap_err().to_string();
        assert!(
            refused(None, true).contains(older),
            "the ones that have a copy are named: {}",
            refused(None, true)
        );
        assert!(refused(Some(copy), false).contains("--with-data"));

        let bare = Backups::in_listing("20270103-120000.data\n");
        let refused = Chosen::among(&bare, None, false, "/srv/site.backups", "site")
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(refused.contains("--from 20270103-120000.data --with-data"), "{refused}");
    }

    /// The newest backup is picked from the listing, not from its order: `ls -1`
    /// sorts, `dir /b` does not, and restore must land on the same archive
    /// either way.
    #[test]
    fn the_newest_backup_wins_regardless_of_listing_order() {
        let shuffled = "20260810-120000.tar.gz\n20260812-181500.tar.gz\n20260811-090000.tar.gz\n";
        assert_eq!(newest(shuffled).as_deref(), Some("20260812-181500.tar.gz"));

        // Windows line endings, since the listing may come from cmd.exe.
        let crlf = "20260810-120000.tar.gz\r\n20260812-181500.tar.gz\r\n";
        assert_eq!(newest(crlf).as_deref(), Some("20260812-181500.tar.gz"));
    }

    /// Same day, different times: the sort has to reach into the time field.
    #[test]
    fn backups_from_the_same_day_compare_by_time() {
        let listing = "20260812-090000.tar.gz\n20260812-181500.tar.gz\n20260812-093000.tar.gz";
        assert_eq!(newest(listing).as_deref(), Some("20260812-181500.tar.gz"));
    }

    /// The backups directory belongs to the user. A file they left in it must
    /// never be handed to `tar` as if turnout had written it.
    #[test]
    fn only_our_own_archives_are_candidates() {
        assert!(is_backup_name("20260812-181500.tar.gz"));
        assert!(!is_backup_name("notes.txt"));
        assert!(!is_backup_name("site-final.tar.gz"), "not a timestamp");
        assert!(!is_backup_name("20260812-181500.zip"));
        assert!(!is_backup_name("2026081-181500.tar.gz"), "wrong width");

        let mixed = "readme.txt\n20260812-181500.tar.gz\nold-backup.tar.gz\n";
        assert_eq!(newest(mixed).as_deref(), Some("20260812-181500.tar.gz"));
    }

    /// An empty or backup-less listing is a normal state - it means nobody has
    /// taken one yet, and the caller turns that into an explanation.
    #[test]
    fn nothing_to_restore_is_not_a_backup() {
        assert_eq!(newest(""), None);
        assert_eq!(newest("   \n\n"), None);
        assert_eq!(newest("readme.txt\n"), None);
    }
}
