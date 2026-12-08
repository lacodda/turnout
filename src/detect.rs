//! What a project's own files say about it: the package manager its lock file
//! names, the roles its `package.json` scripts fill, a build directory that is
//! there to see.
//!
//! What its framework wants - the variable the browser code reads, how the dev
//! server takes its port, where the build lands - is a template's to say
//! ([`crate::templates`]). Up to v1.6 one framework, Vite, was special-cased
//! here; it is a template like the others now.

use std::collections::BTreeMap;
use std::path::Path;

/// The package manager a JavaScript project uses, told by its lock file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manager {
    Pnpm,
    Yarn,
    Bun,
    Npm,
}

impl Manager {
    pub fn label(self) -> &'static str {
        match self {
            Manager::Pnpm => "pnpm",
            Manager::Yarn => "yarn",
            Manager::Bun => "bun",
            Manager::Npm => "npm",
        }
    }

    /// How this manager runs a package script.
    fn run_prefix(self) -> &'static str {
        match self {
            Manager::Pnpm => "pnpm",
            Manager::Yarn => "yarn",
            Manager::Bun => "bun run",
            // npm needs the explicit `run` for anything but its few built-ins.
            Manager::Npm => "npm run",
        }
    }

    /// What goes between a script and the arguments meant for it: npm keeps
    /// arguments after the script for itself unless `--` says otherwise;
    /// pnpm, yarn and bun pass them through.
    pub fn argument_separator(self) -> &'static str {
        match self {
            Manager::Npm => " --",
            Manager::Pnpm | Manager::Yarn | Manager::Bun => "",
        }
    }
}

/// The manager of the project at `path`, when it is a JavaScript project.
pub fn manager(path: &Path) -> Option<Manager> {
    if path.join("pnpm-lock.yaml").exists() {
        Some(Manager::Pnpm)
    } else if path.join("yarn.lock").exists() {
        Some(Manager::Yarn)
    } else if path.join("bun.lock").exists() || path.join("bun.lockb").exists() {
        Some(Manager::Bun)
    } else if path.join("package-lock.json").exists() || path.join("package.json").exists() {
        Some(Manager::Npm)
    } else {
        None
    }
}

/// turnout's roles, and the script names that commonly fill them - in
/// preference order, so a project with both `dev` and `start` maps `dev`.
const ROLES: &[(&str, &[&str])] = &[
    ("dev", &["dev", "serve", "start", "dev:server", "watch"]),
    ("build", &["build", "build:prod", "compile", "dist"]),
    ("test", &["test", "test:unit", "spec"]),
    ("lint", &["lint", "lint:js", "eslint"]),
];

/// The commands the project's own files give: its `package.json` scripts
/// with the manager's prefix when it has scripts, the manager's conventional
/// defaults when it has none, nothing for a project with no manager.
pub fn commands_for(path: &Path) -> BTreeMap<String, String> {
    let Some(manager) = manager(path) else {
        return BTreeMap::new();
    };
    match read_scripts(path) {
        Some(scripts) if !scripts.is_empty() => from_scripts(&scripts, manager),
        _ => default_commands(manager),
    }
}

/// Where the project's build lands, when a build directory is there to see:
/// the first of the usual ones that exists. A template knows better before
/// the first build, and its word is taken first.
pub fn dist_dir(path: &Path) -> Option<String> {
    ["dist", "build", "out", "public"]
        .iter()
        .find(|candidate| path.join(candidate).is_dir())
        .map(|candidate| candidate.to_string())
}

/// The packages `package.json` depends on, in development or not.
pub fn dependencies(path: &Path) -> Vec<String> {
    let Some(json) = package_json(path) else {
        return Vec::new();
    };
    ["dependencies", "devDependencies"]
        .iter()
        .filter_map(|key| json.get(*key).and_then(|deps| deps.as_object()))
        .flat_map(|deps| deps.keys().cloned())
        .collect()
}

fn package_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path.join("package.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// Script names declared in `package.json`, in file order.
fn read_scripts(path: &Path) -> Option<Vec<String>> {
    let json = package_json(path)?;
    let scripts = json.get("scripts")?.as_object()?;
    Some(scripts.keys().cloned().collect())
}

/// Map declared scripts onto turnout's roles. A script that fills no role is
/// still offered under its own name, so `turnout run storybook` works - and a
/// `build:TYPE` script as the build type it is, `build-TYPE`: npm spells a
/// family of scripts with a colon, turnout's build types with a dash.
fn from_scripts(scripts: &[String], manager: Manager) -> BTreeMap<String, String> {
    let prefix = manager.run_prefix();
    let mut commands = BTreeMap::new();
    let mut claimed: Vec<&str> = Vec::new();

    for (role, candidates) in ROLES {
        if let Some(script) = candidates.iter().find(|c| scripts.iter().any(|s| s == *c)) {
            commands.insert(role.to_string(), format!("{prefix} {script}"));
            claimed.push(script);
        }
    }
    for script in scripts {
        if claimed.contains(&script.as_str()) {
            continue;
        }
        let name = match script.strip_prefix("build:") {
            Some(kind) if crate::model::validate_build_type(kind).is_ok() && !scripts.iter().any(|s| *s == format!("build-{kind}")) => {
                crate::model::build_command(Some(kind))
            }
            _ => script.clone(),
        };
        commands.entry(name).or_insert_with(|| format!("{prefix} {script}"));
    }
    commands
}

/// The manager's conventional commands, for a project with no scripts yet.
fn default_commands(manager: Manager) -> BTreeMap<String, String> {
    let prefix = manager.run_prefix();
    ["dev", "build", "test", "lint"]
        .iter()
        .map(|role| (role.to_string(), format!("{prefix} {role}")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_file_names_the_manager() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(manager(dir.path()), None, "no package.json, no manager");
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        assert_eq!(manager(dir.path()), Some(Manager::Npm));
        std::fs::write(dir.path().join("bun.lock"), "").unwrap();
        assert_eq!(manager(dir.path()), Some(Manager::Bun));
        std::fs::write(dir.path().join("yarn.lock"), "").unwrap();
        assert_eq!(manager(dir.path()), Some(Manager::Yarn));
        std::fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(manager(dir.path()), Some(Manager::Pnpm));
    }

    #[test]
    fn a_build_directory_is_one_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(dist_dir(dir.path()), None);
        std::fs::create_dir(dir.path().join("public")).unwrap();
        assert_eq!(dist_dir(dir.path()).as_deref(), Some("public"));
        std::fs::create_dir(dir.path().join("build")).unwrap();
        assert_eq!(dist_dir(dir.path()).as_deref(), Some("build"));
        assert_eq!(dist_dir(Path::new("does-not-exist")), None);
    }

    #[test]
    fn dependencies_are_read_from_both_lists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"dependencies":{"next":"16"},"devDependencies":{"vite":"8"},"peerDependencies":{"react":"19"}}"#,
        )
        .unwrap();
        assert_eq!(dependencies(dir.path()), ["next", "vite"]);
        assert!(dependencies(Path::new("does-not-exist")).is_empty());
    }

    #[test]
    fn scripts_fill_turnout_roles() {
        let scripts: Vec<String> = ["serve", "build", "test"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&scripts, Manager::Pnpm);
        // `serve` is this project's dev script.
        assert_eq!(commands.get("dev").unwrap(), "pnpm serve");
        assert_eq!(commands.get("build").unwrap(), "pnpm build");
        assert!(!commands.contains_key("lint"));
        assert_eq!(from_scripts(&scripts, Manager::Bun)["dev"], "bun run serve");
    }

    #[test]
    fn dev_wins_over_start_and_extras_are_kept() {
        let scripts: Vec<String> = ["start", "dev", "storybook"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&scripts, Manager::Npm);
        assert_eq!(commands.get("dev").unwrap(), "npm run dev");
        // Unclaimed scripts stay reachable through `turnout run`.
        assert_eq!(commands.get("storybook").unwrap(), "npm run storybook");
        assert_eq!(commands.get("start").unwrap(), "npm run start");
    }

    /// The owner's build-server products spell their builds `build:next`
    /// or `build-next`; either way they arrive as build types.
    #[test]
    fn build_scripts_arrive_as_build_types() {
        let scripts: Vec<String> = ["build", "build:next", "build-multi", "build:"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&scripts, Manager::Pnpm);
        assert_eq!(commands["build"], "pnpm build");
        assert_eq!(commands["build-next"], "pnpm build:next", "a colon becomes the dash of a build type");
        assert_eq!(commands["build-multi"], "pnpm build-multi");
        assert_eq!(commands["build:"], "pnpm build:", "no type after the colon is a script like any other");

        let both: Vec<String> = ["build:next", "build-next"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&both, Manager::Npm);
        assert_eq!(commands["build-next"], "npm run build-next", "a script of the type's own name keeps it");
        assert_eq!(commands["build:next"], "npm run build:next");
    }

    #[test]
    fn a_project_without_scripts_gets_the_managers_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(commands_for(dir.path())["build"], "pnpm build");
        assert!(commands_for(Path::new("does-not-exist")).is_empty(), "no manager, no commands of its own");
    }
}
