use std::collections::BTreeMap;
use std::path::Path;

/// Project flavor guessed from lock/manifest files; drives default commands.
#[derive(Clone, Copy, PartialEq)]
pub enum ProjectKind {
    Pnpm,
    Yarn,
    Npm,
    Cargo,
    Unknown,
}

impl ProjectKind {
    pub fn label(self) -> &'static str {
        match self {
            ProjectKind::Pnpm => "pnpm",
            ProjectKind::Yarn => "yarn",
            ProjectKind::Npm => "npm",
            ProjectKind::Cargo => "cargo",
            ProjectKind::Unknown => "unknown",
        }
    }

    /// How this manager invokes a package script.
    fn run_prefix(self) -> Option<&'static str> {
        match self {
            ProjectKind::Pnpm => Some("pnpm"),
            ProjectKind::Yarn => Some("yarn"),
            // npm needs the explicit `run` for anything but its few built-ins.
            ProjectKind::Npm => Some("npm run"),
            ProjectKind::Cargo | ProjectKind::Unknown => None,
        }
    }
}

pub fn detect(path: &Path) -> ProjectKind {
    if path.join("pnpm-lock.yaml").exists() {
        ProjectKind::Pnpm
    } else if path.join("yarn.lock").exists() {
        ProjectKind::Yarn
    } else if path.join("package-lock.json").exists() || path.join("package.json").exists() {
        ProjectKind::Npm
    } else if path.join("Cargo.toml").exists() {
        ProjectKind::Cargo
    } else {
        ProjectKind::Unknown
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

/// Commands for a project: real `package.json` scripts when they are there,
/// otherwise the manager's conventional defaults.
pub fn commands_for(path: &Path, kind: ProjectKind) -> BTreeMap<String, String> {
    let mut commands = match read_scripts(path) {
        Some(scripts) if !scripts.is_empty() => from_scripts(&scripts, kind),
        _ => default_commands(kind),
    };
    if uses_vite(path) {
        with_vite_port(&mut commands, kind);
    }
    commands
}

/// Vite does not read `PORT`; it takes `--port`. A Vite project's dev command
/// gets turnout's `{port}` placeholder appended so the server lands where the
/// front door expects it. npm needs `--` before arguments meant for the
/// script; pnpm and yarn pass them through.
fn with_vite_port(commands: &mut BTreeMap<String, String>, kind: ProjectKind) {
    let Some(dev) = commands.get_mut("dev") else { return };
    if dev.contains("{port}") {
        return;
    }
    let separator = if kind == ProjectKind::Npm { " -- --port {port}" } else { " --port {port}" };
    dev.push_str(separator);
}

fn uses_vite(path: &Path) -> bool {
    std::fs::read_to_string(path.join("package.json")).is_ok_and(|text| text.contains("\"vite\""))
}

/// The variable the project's code can actually read the gateway's address
/// from, when it is not turnout's default: Vite hands only `VITE_*` variables
/// to the code it builds for the browser.
///
/// Asked by `app add` with flags and by the form alike. Only the form knew it
/// until v0.27, so a Vite app added by flags got `TURNOUT_GATEWAY_URL` in its
/// dotenv file - a name its browser code never sees - and talked to nothing.
pub fn gateway_env(path: &Path) -> Option<&'static str> {
    uses_vite(path).then_some("VITE_API_URL")
}

/// Where the project's build lands, when that can be told from the project.
///
/// Vite builds to `dist` whether or not it has run yet - and its `public` is
/// the source of its static files, which the form used to offer as the build
/// directory of a Vite project that had not been built. Otherwise the first
/// of the usual build directories that exists.
pub fn dist_dir(path: &Path) -> Option<String> {
    if uses_vite(path) {
        return Some("dist".to_string());
    }
    ["dist", "build", "out", "public"]
        .iter()
        .find(|candidate| path.join(candidate).is_dir())
        .map(|candidate| candidate.to_string())
}

/// Script names declared in `package.json`, in file order.
fn read_scripts(path: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(path.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let scripts = json.get("scripts")?.as_object()?;
    Some(scripts.keys().cloned().collect())
}

/// Map declared scripts onto turnout's roles. A script that fills no role is
/// still offered under its own name, so `turnout run storybook` works - and a
/// `build:TYPE` script as the build type it is, `build-TYPE`: npm spells a
/// family of scripts with a colon, turnout's build types with a dash.
fn from_scripts(scripts: &[String], kind: ProjectKind) -> BTreeMap<String, String> {
    let Some(prefix) = kind.run_prefix() else {
        return default_commands(kind);
    };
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
        if !commands.contains_key(&name) {
            commands.insert(name, format!("{prefix} {script}"));
        }
    }
    commands
}

/// Default command set for a detected project kind; the user can override any of them.
fn default_commands(kind: ProjectKind) -> BTreeMap<String, String> {
    let pairs: &[(&str, &str)] = match kind {
        ProjectKind::Pnpm => &[("dev", "pnpm dev"), ("build", "pnpm build"), ("test", "pnpm test"), ("lint", "pnpm lint")],
        ProjectKind::Yarn => &[("dev", "yarn dev"), ("build", "yarn build"), ("test", "yarn test"), ("lint", "yarn lint")],
        ProjectKind::Npm => &[
            ("dev", "npm run dev"),
            ("build", "npm run build"),
            ("test", "npm test"),
            ("lint", "npm run lint"),
        ],
        ProjectKind::Cargo => &[
            ("dev", "cargo run"),
            ("build", "cargo build --release"),
            ("test", "cargo test"),
            ("lint", "cargo clippy --all-targets -- -D warnings"),
        ],
        ProjectKind::Unknown => &[],
    };
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vite takes `--port`, not `PORT`: its dev command gets turnout's
    /// placeholder, with npm's `--` where npm needs it.
    #[test]
    fn a_vite_dev_script_takes_its_port_from_turnout() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vite","build":"vite build"},"devDependencies":{"vite":"^7"}}"#,
        )
        .unwrap();
        assert_eq!(commands_for(dir.path(), ProjectKind::Pnpm)["dev"], "pnpm dev --port {port}");
        assert_eq!(commands_for(dir.path(), ProjectKind::Npm)["dev"], "npm run dev -- --port {port}");
        assert_eq!(commands_for(dir.path(), ProjectKind::Pnpm)["build"], "pnpm build");
        // A project without Vite keeps its command as it is.
        std::fs::write(dir.path().join("package.json"), r#"{"scripts":{"dev":"next dev"}}"#).unwrap();
        assert_eq!(commands_for(dir.path(), ProjectKind::Pnpm)["dev"], "pnpm dev");
    }

    /// A Vite project gets the variable its browser code can read and Vite's
    /// own build directory - even before its first build, and even with a
    /// `public` folder of static sources beside it.
    #[test]
    fn a_vite_project_is_given_what_vite_reads_and_writes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("public")).unwrap();
        std::fs::write(dir.path().join("package.json"), r#"{"devDependencies":{"vite":"^8"}}"#).unwrap();
        assert_eq!(gateway_env(dir.path()), Some("VITE_API_URL"));
        assert_eq!(dist_dir(dir.path()).as_deref(), Some("dist"));

        // Anything else keeps turnout's default variable, and a build
        // directory only when one is there to see.
        std::fs::write(dir.path().join("package.json"), r#"{"scripts":{"build":"react-scripts build"}}"#).unwrap();
        assert_eq!(gateway_env(dir.path()), None);
        assert_eq!(dist_dir(dir.path()).as_deref(), Some("public"));
        std::fs::create_dir(dir.path().join("build")).unwrap();
        assert_eq!(dist_dir(dir.path()).as_deref(), Some("build"));
        assert_eq!(dist_dir(Path::new("does-not-exist")), None);
    }

    #[test]
    fn scripts_fill_turnout_roles() {
        let scripts: Vec<String> = ["serve", "build", "test"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&scripts, ProjectKind::Pnpm);
        // `serve` is this project's dev script.
        assert_eq!(commands.get("dev").unwrap(), "pnpm serve");
        assert_eq!(commands.get("build").unwrap(), "pnpm build");
        assert!(!commands.contains_key("lint"));
    }

    #[test]
    fn dev_wins_over_start_and_extras_are_kept() {
        let scripts: Vec<String> = ["start", "dev", "storybook"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&scripts, ProjectKind::Npm);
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
        let commands = from_scripts(&scripts, ProjectKind::Pnpm);
        assert_eq!(commands["build"], "pnpm build");
        assert_eq!(commands["build-next"], "pnpm build:next", "a colon becomes the dash of a build type");
        assert_eq!(commands["build-multi"], "pnpm build-multi");
        assert_eq!(commands["build:"], "pnpm build:", "no type after the colon is a script like any other");

        let both: Vec<String> = ["build:next", "build-next"].iter().map(|s| s.to_string()).collect();
        let commands = from_scripts(&both, ProjectKind::Npm);
        assert_eq!(commands["build-next"], "npm run build-next", "a script of the type's own name keeps it");
        assert_eq!(commands["build:next"], "npm run build:next");
    }

    #[test]
    fn projects_without_scripts_keep_the_defaults() {
        let commands = commands_for(Path::new("does-not-exist"), ProjectKind::Cargo);
        assert_eq!(commands.get("build").unwrap(), "cargo build --release");
    }
}
