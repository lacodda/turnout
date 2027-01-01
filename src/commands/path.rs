//! Paths: named remote directories, plus what to run after writing to them.
//!
//! Free-standing since v0.9.0 and deliberately not owned by a server. The same
//! web root usually exists on the staging box and the production one, and the
//! post-write command is a property of the directory's role, not the machine.

use anyhow::{Result, bail};
use dialoguer::Input;

use serde::Serialize;

use crate::cli::{Format, PathCommand};
use crate::model::{normalize_remote_path, validate_name, validate_remote_path};
use crate::{output, pick, stand_data, store};

pub fn run(command: PathCommand) -> Result<()> {
    match command {
        PathCommand::Add {
            name,
            dir,
            restart,
            before,
            restore_data,
        } => add(name, dir, Commands { restart, before, restore_data }),
        PathCommand::List { format } => list(format),
        PathCommand::Show { name, format } => show(&resolve(name, "Show path")?, format),
        PathCommand::Edit {
            name,
            dir,
            restart,
            before,
            restore_data,
        } => {
            let name = resolve(name, "Edit path")?;
            edit(&name, dir, Commands { restart, before, restore_data })
        }
        PathCommand::Remove { name, assume_yes } => {
            let name = resolve(name, "Remove path")?;
            remove(&name, assume_yes)
        }
    }
}

fn resolve(name: Option<String>, prompt: &str) -> Result<String> {
    match name {
        Some(name) => Ok(name),
        None => pick::path(&store::load_paths()?, prompt),
    }
}

/// What runs on the server around a write here, as the flags give it: an
/// empty one is no command.
struct Commands {
    restart: Option<String>,
    before: Option<String>,
    restore_data: Option<String>,
}

/// A command as it is kept: trimmed, and `None` when there is nothing in it.
fn kept(command: &str) -> Option<String> {
    Some(command.trim()).filter(|command| !command.is_empty()).map(str::to_string)
}

fn add(name: Option<String>, dir: Option<String>, commands: Commands) -> Result<()> {
    stand_data::check_pair(
        commands.before.as_deref().and_then(kept).as_deref(),
        commands.restore_data.as_deref().and_then(kept).as_deref(),
    )?;
    let mut paths = store::load_paths()?;
    let wizard = name.is_none() || dir.is_none();
    if wizard {
        pick::ensure_interactive("path name and --dir are required")?;
    }

    let name = match name {
        Some(name) => name,
        None => Input::new()
            .with_prompt("Path name")
            .validate_with(|s: &String| validate_name(s).map_err(|e| e.to_string()))
            .interact_text()?,
    };
    validate_name(&name)?;
    if paths.iter().any(|p| p.name == name) {
        bail!("path '{name}' already exists");
    }

    let dir = match dir {
        Some(dir) => dir,
        None => Input::new()
            .with_prompt("Remote directory")
            .validate_with(|s: &String| validate_remote_path(s).map_err(|e| e.to_string()))
            .interact_text()?,
    };
    validate_remote_path(&dir)?;

    let restart = match commands.restart {
        Some(restart) => Some(restart),
        None if wizard => {
            let answer: String = Input::new()
                .with_prompt("Command to run after writing here (empty for none)")
                .allow_empty(true)
                .interact_text()?;
            Some(answer)
        }
        None => None,
    };

    paths.push(crate::model::Path {
        name: name.clone(),
        dir: normalize_remote_path(&dir),
        restart: restart.as_deref().and_then(kept),
        before: commands.before.as_deref().and_then(kept),
        restore_data: commands.restore_data.as_deref().and_then(kept),
    });
    paths.sort_by(|a, b| a.name.cmp(&b.name));
    store::save_paths(&paths)?;
    crate::journal::record("path.add", None, None, Some(&name));
    println!("Path '{name}' added.");
    Ok(())
}

/// A path as `path list` and `path show` report it.
#[derive(Serialize)]
pub struct PathView {
    pub name: String,
    pub dir: String,
    /// What runs on the server after writing here.
    pub restart: Option<String>,
    /// What runs there before a deploy writes, and copies the data.
    pub before: Option<String>,
    /// What puts such a copy back, when it is asked for.
    pub restore_data: Option<String>,
    /// The deploy targets that write here.
    pub used_by: Vec<String>,
}

/// Every path as a view, in catalog order.
pub fn views() -> Result<Vec<PathView>> {
    let targets = store::load_targets()?;
    Ok(store::load_paths()?
        .into_iter()
        .map(|path| PathView {
            used_by: targets.iter().filter(|t| t.path == path.name).map(|t| t.name.clone()).collect(),
            name: path.name,
            dir: path.dir,
            restart: path.restart,
            before: path.before,
            restore_data: path.restore_data,
        })
        .collect())
}

fn list(format: Format) -> Result<()> {
    output::emit(format, &views()?, |paths| {
        if paths.is_empty() {
            return "No paths yet - run `turnout path add`.".to_string();
        }
        let width = paths.iter().map(|p| p.name.len()).max().unwrap_or(0);
        let lines: Vec<String> = paths
            .iter()
            .map(|path| match &path.restart {
                Some(restart) => format!("{:width$}  {}  (then: {restart})", path.name, path.dir),
                None => format!("{:width$}  {}", path.name, path.dir),
            })
            .collect();
        lines.join("\n")
    })
}

fn show(name: &str, format: Format) -> Result<()> {
    let path = views()?.into_iter().find(|p| p.name == name).ok_or_else(|| unknown(name))?;
    output::emit(format, &path, |path| {
        let mut lines = vec![path.name.clone(), format!("  Directory: {}", path.dir)];
        if let Some(before) = &path.before {
            lines.push(format!("  Before:    {before}"));
        }
        lines.push(match &path.restart {
            Some(restart) => format!("  After:     {restart}"),
            None => "  After:     nothing".to_string(),
        });
        if let Some(restore) = &path.restore_data {
            lines.push(format!("  Data back: {restore}"));
        }
        if !path.used_by.is_empty() {
            lines.push(format!("  Used by:   {}", path.used_by.join(", ")));
        }
        lines.join("\n")
    })
}

fn used_by(name: &str) -> Result<Vec<String>> {
    Ok(store::load_targets()?.into_iter().filter(|t| t.path == name).map(|t| t.name).collect())
}

fn edit(name: &str, dir: Option<String>, commands: Commands) -> Result<()> {
    let mut paths = store::load_paths()?;
    let index = paths.iter().position(|p| p.name == name).ok_or_else(|| unknown(name))?;

    if dir.is_none() && commands.restart.is_none() && commands.before.is_none() && commands.restore_data.is_none() {
        pick::ensure_interactive("nothing to change: pass flags to edit non-interactively")?;
        let path = &mut paths[index];
        let dir: String = Input::new()
            .with_prompt("Remote directory")
            .default(path.dir.clone())
            .validate_with(|s: &String| validate_remote_path(s).map_err(|e| e.to_string()))
            .interact_text()?;
        path.dir = normalize_remote_path(&dir);
        let restart: String = Input::new()
            .with_prompt("Command to run after writing here (empty for none)")
            .default(path.restart.clone().unwrap_or_default())
            .allow_empty(true)
            .interact_text()?;
        path.restart = kept(&restart);
        let before: String = Input::new()
            .with_prompt(format!(
                "Command to run before a deploy writes, which copies the data to ${} (empty for none)",
                stand_data::VARIABLE
            ))
            .default(path.before.clone().unwrap_or_default())
            .allow_empty(true)
            .interact_text()?;
        path.before = kept(&before);
        path.restore_data = match path.before {
            Some(_) => {
                let restore: String = Input::new()
                    .with_prompt("Command that puts such a copy back (empty for none)")
                    .default(path.restore_data.clone().unwrap_or_default())
                    .allow_empty(true)
                    .interact_text()?;
                kept(&restore)
            }
            None => None,
        };
    } else {
        let path = &mut paths[index];
        if let Some(dir) = dir {
            validate_remote_path(&dir)?;
            path.dir = normalize_remote_path(&dir);
        }
        for (given, field) in [
            (commands.restart, &mut path.restart),
            (commands.before, &mut path.before),
            (commands.restore_data, &mut path.restore_data),
        ] {
            if let Some(given) = given {
                *field = kept(&given);
            }
        }
        stand_data::check_pair(path.before.as_deref(), path.restore_data.as_deref())?;
    }
    store::save_paths(&paths)?;
    crate::journal::record("path.edit", None, None, Some(name));
    println!("Path '{name}' updated.");
    Ok(())
}

fn remove(name: &str, assume_yes: bool) -> Result<()> {
    let mut paths = store::load_paths()?;
    if !paths.iter().any(|p| p.name == name) {
        return Err(unknown(name));
    }
    let used_by = used_by(name)?;
    if !used_by.is_empty() {
        println!("Used by targets: {}. They will be removed with it.", used_by.join(", "));
    }
    let confirmed = pick::confirm_destructive(format!("Remove path '{name}' from the catalog?"), assume_yes)?;
    if !confirmed {
        println!("Cancelled.");
        return Ok(());
    }
    paths.retain(|p| p.name != name);
    store::save_paths(&paths)?;

    // The targets that used it are removed with it: a target naming a path that
    // no longer exists cannot deploy, and leaving it behind would only surface
    // as a dangling-name error at the worst moment.
    let mut targets = store::load_targets()?;
    let before = targets.len();
    targets.retain(|t| t.path != name);
    if targets.len() != before {
        store::save_targets(&targets)?;
    }
    crate::journal::record("path.remove", None, None, Some(name));
    // The directory on the server is the user's, and turnout has no business
    // deleting it just because it stopped tracking the name.
    println!("Path '{name}' removed from the catalog (the directory on the server is untouched).");
    Ok(())
}

fn unknown(name: &str) -> anyhow::Error {
    anyhow::anyhow!("no path named '{name}' - see `turnout path list`")
}
