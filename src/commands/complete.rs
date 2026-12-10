//! Feeds live entity names to the shell completion scripts.
//!
//! Hidden from `--help`: users never type this, their shell does. It stays
//! silent on any error, because a completion helper that prints diagnostics
//! would splatter them over the command line the user is typing.

use anyhow::Result;

use crate::cli::CompleteKind;
use crate::store;

pub fn run(what: CompleteKind) -> Result<()> {
    let names = match what {
        CompleteKind::Apps => apps(),
        CompleteKind::Servers => servers(),
        CompleteKind::Credentials => credentials(),
        CompleteKind::Paths => remote_paths(),
        CompleteKind::Targets => targets(),
        CompleteKind::Groups => groups(),
        CompleteKind::Consists => consists(),
        CompleteKind::Profiles => profiles(),
        CompleteKind::Bindable => {
            let mut names = apps();
            names.extend(groups());
            names.sort();
            names
        }
        CompleteKind::Openable => {
            let mut names = targets();
            names.extend(apps());
            names.sort();
            names.dedup();
            names
        }
        CompleteKind::Commands => commands(),
        CompleteKind::Builds => builds(),
        CompleteKind::Tunnels => tunnels(),
        CompleteKind::Templates => templates(),
    };
    for name in names {
        println!("{name}");
    }
    Ok(())
}

/// Every template's name, and the word for none.
fn templates() -> Vec<String> {
    let mut names: Vec<String> = crate::templates::all()
        .map(|all| all.into_iter().map(|named| named.name).collect())
        .unwrap_or_default();
    names.push(crate::templates::NONE.to_string());
    names
}

fn apps() -> Vec<String> {
    store::load_apps().map(|apps| apps.into_iter().map(|a| a.name).collect()).unwrap_or_default()
}

fn servers() -> Vec<String> {
    store::load_servers()
        .map(|servers| servers.into_iter().map(|s| s.name).collect())
        .unwrap_or_default()
}

fn credentials() -> Vec<String> {
    store::load_credentials()
        .map(|credentials| credentials.into_iter().map(|c| c.name).collect())
        .unwrap_or_default()
}

/// Named remote directories - not to be confused with local filesystem paths,
/// which the shell completes on its own.
fn remote_paths() -> Vec<String> {
    store::load_paths().map(|paths| paths.into_iter().map(|p| p.name).collect()).unwrap_or_default()
}

fn targets() -> Vec<String> {
    store::load_targets()
        .map(|targets| targets.into_iter().map(|t| t.name).collect())
        .unwrap_or_default()
}

fn groups() -> Vec<String> {
    store::load_groups()
        .map(|groups| groups.into_iter().map(|g| g.name).collect())
        .unwrap_or_default()
}

/// Every `GROUP@PROFILE` a deploy would take: each group with the profiles
/// all of its apps have a target for.
fn consists() -> Vec<String> {
    let targets = store::load_targets().unwrap_or_default();
    store::load_groups()
        .unwrap_or_default()
        .iter()
        .flat_map(|group| {
            crate::commands::deploy_group::profiles_of(group, &targets)
                .into_iter()
                .map(|profile| format!("{}@{profile}", group.name))
        })
        .collect()
}

/// Every `APP@PROFILE` that names a target.
fn profiles() -> Vec<String> {
    let targets = store::load_targets().unwrap_or_default();
    store::load_apps()
        .unwrap_or_default()
        .iter()
        .flat_map(|app| {
            crate::remote::profiles(&targets, &app.name)
                .into_iter()
                .map(|profile| format!("{}@{profile}", app.name))
        })
        .collect()
}

/// The tunnels the registry holds a record of, open or not.
fn tunnels() -> Vec<String> {
    crate::registry::list()
        .map(|entries| entries.iter().filter_map(|entry| entry.tunnel().map(|route| route.name.clone())).collect())
        .unwrap_or_default()
}

/// Every build type any app knows, deduplicated.
fn builds() -> Vec<String> {
    let mut names: Vec<String> = store::load_apps()
        .map(|apps| apps.iter().flat_map(|a| a.build_types()).collect())
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}

/// Every command name defined by any app, deduplicated.
fn commands() -> Vec<String> {
    let mut names: Vec<String> = store::load_apps()
        .map(|apps| apps.into_iter().flat_map(|a| a.commands.into_keys()).collect())
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names
}
