//! `turnout.json`: what a project says about itself, in its own repository.
//!
//! An app has two kinds of facts. Some are the project's: the commands it
//! runs, the directory a build leaves, the variable it reads its backend's
//! address from, the port its dev server is pinned to, how its stand is put
//! to work and asked whether it works. They are the same for everyone who
//! clones the repository. The rest are the machine's: where the clone is,
//! which gateway port this machine handed out, which servers it may use,
//! who logs in where.
//!
//! A project that writes the first kind into `turnout.json` gets them read
//! from there - every time the catalog is read, not copied once when the app
//! is added. A copy would be a second truth that goes stale on the first
//! `git pull` bringing a colleague's change; the file is the one truth, and
//! the catalog keeps only what the file cannot know (ADR 0042). A key the
//! file does not have is refused rather than ignored: a misspelt `helth` is a
//! stand nobody asks.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::{App, HealthCheck, Probe, Server};

/// The file a project describes itself in, at the root of its directory.
pub const FILE: &str = "turnout.json";

/// The variable every command turnout runs on an app's stand is handed the
/// stand's port in - the restart, a health command, `exec`. A compose file
/// publishes `${STAND_PORT:-8080}`, so the number lives in turnout.json alone.
pub const PORT_VARIABLE: &str = "STAND_PORT";

/// What a project says about itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Described {
    /// The JSON Schema an editor checks the file against; turnout reads past it.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The app's name in the catalog, and so its address: `{name}.localhost`.
    pub name: String,
    /// turnout's roles - `dev`, `build`, `test`, `lint` - and any other
    /// command, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, String>,
    /// What a build leaves and a deploy uploads, relative to the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dist: Option<String>,
    /// What a build type leaves when it is not `dist`, by type - the type of
    /// the command `build-next` is `next`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dists: BTreeMap<String, String>,
    /// The variable the app reads its backend's address from. Naming one is
    /// what gives the app a gateway port: a project that names none talks to
    /// its stand directly, and a port would only write a dotenv file into a
    /// repository with no use for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    /// The dotenv file the address is kept in, in the project directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// The port the dev server is pinned to, when the project pins it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_port: Option<u16>,
    /// The stand the project runs on, on whichever server a target puts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stand: Option<Stand>,
}

/// A stand: what puts the app to work and how it is asked whether it works.
/// Which server it is on and where its files land are the machine's.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Stand {
    /// The port the stand answers on, at its server's host; every command on
    /// the stand gets it as [`PORT_VARIABLE`].
    pub port: u16,
    /// What puts an upload to work, run in the directory it landed in.
    pub restart: String,
    /// What runs there before a deploy writes, while the old build still
    /// runs: the copy of the stand's data, to `$TURNOUT_BACKUP`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// What puts that copy back, when it is asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_data: Option<String>,
    /// The path under the stand's address that answers below 400 when it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    /// What builds the stand's image without replacing what runs. turnout
    /// reads it and leaves it to the tools that build on it (`lyrn stand image`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// What fills the stand with made-up data for a demonstration; read the
    /// same way (`lyrn stand seed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// Files of the stand's own, by path in the deploy directory, and the
    /// variables each holds: made on the stand, never uploaded (`lyrn stand up`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, Vec<String>>,
}

impl Stand {
    /// Where the stand answers on `server`: the host of its URL, on the
    /// stand's port.
    pub fn address(&self, server: &Server) -> String {
        let host = crate::model::url_host(&server.url);
        format!("http://{host}:{}", self.port)
    }

    /// The check the file asks for, when it asks for one.
    pub fn health_check(&self) -> Option<HealthCheck> {
        self.health.as_ref().map(|path| HealthCheck {
            probe: Probe::Url(path.clone()),
            wait: None,
        })
    }
}

/// What turnout.json came to when the catalog was read. Never stored: the
/// catalog says only that the app is described ([`App::described`]).
#[derive(Clone, Debug)]
pub enum Description {
    Read(Box<Described>),
    /// Why it could not be read: gone, not JSON, a key turnout does not know,
    /// a name that is not the app's. Said by every command that needs it.
    Unreadable(String),
}

/// The `turnout.json` in `dir`, if the project has one.
pub fn read(dir: &Path) -> Result<Option<Described>> {
    let path = dir.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => bail!("{} cannot be read: {error}", path.display()),
    };
    let described: Described = serde_json::from_str(&text).map_err(|error| anyhow::anyhow!("{} does not say what turnout reads: {error}", path.display()))?;
    described.check().map_err(|error| anyhow::anyhow!("{}: {error:#}", path.display()))?;
    Ok(Some(described))
}

impl Described {
    /// Everything a key's type does not already say.
    fn check(&self) -> Result<()> {
        crate::model::validate_name(&self.name).map_err(|error| anyhow::anyhow!("`name`: {error:#}"))?;
        for (name, line) in &self.commands {
            if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '=') {
                bail!("`commands`: '{name}' is not a command name - letters, digits and dashes, no spaces");
            }
            one_line(&format!("commands.{name}"), line)?;
        }
        if let Some(dist) = &self.dist {
            inside(&format!("`dist` '{dist}'"), dist)?;
        }
        for (kind, dist) in &self.dists {
            crate::model::validate_build_type(kind).map_err(|error| anyhow::anyhow!("`dists`: {error:#}"))?;
            inside(&format!("`dists.{kind}` '{dist}'"), dist)?;
        }
        if let Some(var) = &self.env_var {
            crate::commands::app::validate_env_name(var.clone()).map_err(|error| anyhow::anyhow!("`env_var`: {error:#}"))?;
        }
        if let Some(file) = &self.env_file {
            crate::commands::app::validate_env_file(file.clone()).map_err(|error| anyhow::anyhow!("`env_file`: {error:#}"))?;
            if self.env_var.is_none() {
                bail!("`env_file` is where the gateway's address is kept, and without `env_var` the app has no gateway - name the variable too");
            }
        }
        if self.dev_port == Some(0) {
            bail!("`dev_port` is 0 - leave it out to have turnout assign one on the first `dev`");
        }
        if let Some(stand) = &self.stand {
            stand.check()?;
        }
        Ok(())
    }
}

impl Stand {
    fn check(&self) -> Result<()> {
        if self.port == 0 {
            bail!("`stand.port` is 0 - name the port the stand answers on");
        }
        one_line("stand.restart", &self.restart)?;
        for (key, line) in [("stand.before", &self.before), ("stand.restore_data", &self.restore_data)] {
            if let Some(line) = line {
                one_line(key, line)?;
            }
        }
        crate::stand_data::check_pair(self.before.as_deref(), self.restore_data.as_deref())
            .map_err(|_| anyhow::anyhow!("`stand.restore_data` puts back the copy `stand.before` takes - name both"))?;
        if let Some(health) = &self.health {
            if !health.starts_with('/') {
                bail!("`stand.health` '{health}' is not a path - give the path under the stand's address, e.g. /health");
            }
            crate::model::validate_health_url(health).map_err(|error| anyhow::anyhow!("`stand.health`: {error:#}"))?;
        }
        for (key, line) in [("stand.image", &self.image), ("stand.seed", &self.seed)] {
            if let Some(line) = line {
                one_line(key, line)?;
            }
        }
        for (file, variables) in &self.secrets {
            inside(&format!("`stand.secrets` file '{file}'"), file)?;
            if variables.is_empty() {
                bail!("`stand.secrets`: '{file}' names no variable to hold");
            }
            for var in variables {
                crate::commands::app::validate_env_name(var.clone()).map_err(|error| anyhow::anyhow!("`stand.secrets` in '{file}': {error:#}"))?;
            }
        }
        Ok(())
    }
}

/// A command line: something to run, on one line.
pub(crate) fn one_line(key: &str, line: &str) -> Result<()> {
    if line.trim().is_empty() {
        bail!("`{key}` is empty - give the command, or leave the key out");
    }
    if line.contains(['\n', '\r']) {
        bail!("`{key}` spans lines - give one command line");
    }
    Ok(())
}

/// A path relative to the project, staying inside it.
pub(crate) fn inside(what: &str, path: &str) -> Result<()> {
    let absolute = path.starts_with(['/', '\\']) || path.chars().nth(1) == Some(':');
    if path.trim().is_empty() || absolute || path.split(['/', '\\']).any(|part| part == "..") {
        bail!("{what} is not a path inside the project - give one relative to it");
    }
    Ok(())
}

/// Put what turnout.json says onto an app read from the catalog.
///
/// The file decides what it names, and some of what it leaves out: no
/// `env_var` is no gateway, no `dist` is nothing to upload. A command the
/// file does not name is the machine's own (`app edit --command`) and stays
/// beside the file's; one the file names is the file's. The dev port is the
/// file's when it pins one, and otherwise the one this machine assigned.
pub fn apply(app: &mut App) {
    if !app.described {
        return;
    }
    let dir = Path::new(&app.path);
    let described = match read(dir) {
        Ok(Some(described)) if described.name == app.name => described,
        Ok(Some(described)) => {
            app.description = Some(Description::Unreadable(format!(
                "{} names the app '{}', and the catalog knows it as '{}' - put the name back in the file, \
                 or `turnout app remove {}` and run `turnout app add` in the project",
                dir.join(FILE).display(),
                described.name,
                app.name,
                app.name
            )));
            return;
        }
        Ok(None) => {
            app.description = Some(Description::Unreadable(format!(
                "'{}' is described by {FILE}, and {} has none - check out a branch that has it, \
                 or `turnout app remove {}` and add it again to describe it by hand",
                app.name, app.path, app.name
            )));
            return;
        }
        Err(error) => {
            app.description = Some(Description::Unreadable(format!("{error:#}")));
            return;
        }
    };
    for (name, line) in &described.commands {
        app.commands.insert(name.clone(), line.clone());
    }
    app.dist_dir = described.dist.clone();
    app.dists = described.dists.clone();
    app.gateway_env = described.env_var.clone();
    app.env_file = described.env_file.clone();
    if described.env_var.is_none() {
        app.gateway_port = None;
    }
    if described.dev_port.is_some() {
        app.dev_port = described.dev_port;
    }
    app.description = Some(Description::Read(Box::new(described)));
}

/// The part of an app the catalog keeps: what the file does not say.
pub fn catalog_part(app: &App) -> App {
    let mut kept = app.clone();
    kept.description = None;
    if !app.described {
        return kept;
    }
    kept.dist_dir = None;
    kept.dists.clear();
    kept.gateway_env = None;
    kept.env_file = None;
    if let Some(Description::Read(described)) = &app.description {
        kept.commands.retain(|name, _| !described.commands.contains_key(name));
        if described.dev_port.is_some() {
            kept.dev_port = None;
        }
    }
    kept
}

/// The flags of `app add` and `app edit`, as the file sees them.
#[derive(Default)]
pub struct Flags<'a> {
    pub port: Option<u16>,
    pub env_var: Option<&'a str>,
    pub env_file: Option<&'a str>,
    pub dev_port: Option<u16>,
    pub dist: Option<&'a str>,
    /// `--dist TYPE=DIR`, as given: a build type's directory, or `TYPE=` to
    /// take it away.
    pub dists: &'a [(String, String)],
    pub commands: &'a [String],
}

/// Refuse a flag that says otherwise than the file: it would be a second
/// truth, and the file wins on the next read anyway. A flag that says the
/// same is no second truth and passes - a script written before the project
/// had its file keeps working. What the file leaves to the machine - the
/// gateway port's number, a dev port it does not pin, a command it does not
/// name, the allowed servers - stays the flags' to set.
pub fn refuse_flags(described: &Described, flags: &Flags) -> Result<()> {
    let edit = format!("write it in {FILE}, where everyone who clones the project reads it");
    for (flag, given, file) in [
        ("--env-var", flags.env_var, described.env_var.as_deref()),
        ("--env-file", flags.env_file, described.env_file.as_deref()),
        ("--dist", flags.dist, described.dist.as_deref()),
    ] {
        if let Some(given) = given.filter(|given| Some(given.trim()) != file) {
            let says = file.map_or_else(|| "says none".to_string(), |file| format!("says '{file}'"));
            bail!("{flag} {given} is the project's to say, and the {FILE} of '{}' {says} - {edit}", described.name);
        }
    }
    for (kind, given) in flags.dists {
        // An empty value takes the directory away: the same as a file that
        // names none, which cannot name an empty one.
        let file = described.dists.get(kind);
        if file.map_or("", String::as_str) != given.trim() {
            let says = file.map_or_else(|| "names none".to_string(), |file| format!("says '{file}'"));
            bail!(
                "--dist {kind}={given} is the project's to say, and the {FILE} of '{}' {says} for the build type '{kind}' - {edit}",
                described.name
            );
        }
    }
    if let (Some(given), Some(pinned)) = (flags.dev_port, described.dev_port)
        && given != pinned
    {
        bail!("{FILE} pins the dev port of '{}' to {pinned} - {edit}", described.name);
    }
    match (flags.port, &described.env_var) {
        (Some(0), Some(var)) => bail!(
            "{FILE} names {var} for '{}', so the app carries the gateway's address and needs a port - \
             take `env_var` out of the file for an app that talks to its stand directly",
            described.name
        ),
        (Some(port), None) if port != 0 => bail!(
            "{FILE} names no `env_var` for '{}', so the app has no gateway port - name the variable it reads in the file",
            described.name
        ),
        _ => {}
    }
    for spec in flags.commands {
        let (name, line) = spec.split_once('=').unwrap_or((spec.as_str(), ""));
        if let Some(file) = described.commands.get(name)
            && file != line
        {
            bail!("{FILE} names the '{name}' command of '{}' as `{file}` - {edit}", described.name);
        }
    }
    Ok(())
}

impl App {
    /// What the app's turnout.json says, when it is described by one that reads.
    pub fn described_by(&self) -> Option<&Described> {
        match &self.description {
            Some(Description::Read(described)) => Some(described),
            _ => None,
        }
    }

    /// The stand the app's turnout.json describes.
    pub fn stand(&self) -> Option<&Stand> {
        self.described_by().and_then(|described| described.stand.as_ref())
    }

    /// Why the app's turnout.json could not be read, when it could not.
    pub fn unreadable(&self) -> Option<&str> {
        match &self.description {
            Some(Description::Unreadable(why)) => Some(why),
            _ => None,
        }
    }

    /// Fail when the app is described by a file that does not read: its
    /// commands, its build and its stand are in there.
    pub fn ensure_readable(&self) -> Result<()> {
        match self.unreadable() {
            Some(why) => bail!("{why}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join(FILE), text).unwrap();
    }

    fn app(dir: &Path) -> App {
        App {
            name: "demo-svc".into(),
            path: dir.display().to_string(),
            commands: [("logs", "docker compose logs"), ("build", "stale build")]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into(),
            dist_dir: Some("old".into()),
            dists: Default::default(),
            gateway_port: Some(7104),
            gateway_env: Some("OLD".into()),
            env_file: None,
            dev_port: Some(5103),
            servers: vec!["home".into()],
            described: true,
            description: None,
        }
    }

    const SERVICE: &str = r#"{
        "name": "demo-svc",
        "commands": {"build": "sh tools/stand/stage.sh target/stand", "dev": "cargo run"},
        "dist": "target/stand",
        "stand": {
            "port": 8100,
            "restart": "docker compose -f deploy/compose.yml up -d --build",
            "health": "/api/health",
            "image": "docker build --tag demo-svc-server:candidate .",
            "seed": "DEMO=true docker compose up -d",
            "secrets": {"deploy/.env": ["POSTGRES_PASSWORD"]}
        }
    }"#;

    #[test]
    fn the_file_lyrn_s_service_form_writes_reads() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), SERVICE);
        let described = read(dir.path()).unwrap().unwrap();
        let stand = described.stand.as_ref().unwrap();
        assert_eq!(stand.port, 8100);
        assert_eq!(stand.secrets["deploy/.env"], ["POSTGRES_PASSWORD"]);
        assert_eq!(read(&dir.path().join("missing")).unwrap(), None);
    }

    /// A misspelt key is a stand that does something other than it says.
    #[test]
    fn a_key_the_file_does_not_have_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), r#"{"name": "x", "stand": {"port": 8100, "restart": "up", "helth": "/"}}"#);
        let error = format!("{:#}", read(dir.path()).unwrap_err());
        assert!(error.contains("helth"), "{error}");
        write(dir.path(), r#"{"name": "x", "dist_dir": "dist"}"#);
        let error = format!("{:#}", read(dir.path()).unwrap_err());
        assert!(error.contains("dist_dir"), "{error}");
        write(dir.path(), r#"{"$schema": "https://example.com/turnout.schema.json", "name": "x"}"#);
        assert!(read(dir.path()).unwrap().is_some(), "the schema an editor reads is no unknown key");
    }

    #[test]
    fn what_a_key_s_type_does_not_say_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        for (text, says) in [
            (r#"{"name": "Bad Name"}"#, "`name`"),
            (r#"{"name": "x", "commands": {"dev": " "}}"#, "commands.dev"),
            (r#"{"name": "x", "commands": {"my dev": "x"}}"#, "not a command name"),
            (r#"{"name": "x", "dist": "../out"}"#, "`dist`"),
            (r#"{"name": "x", "dist": "/abs"}"#, "`dist`"),
            (r#"{"name": "x", "dists": {"next": "../out"}}"#, "`dists.next`"),
            (r#"{"name": "x", "dists": {"my next": "out"}}"#, "not a build type"),
            (r#"{"name": "x", "env_var": "1X"}"#, "`env_var`"),
            (r#"{"name": "x", "env_file": ".env.local"}"#, "without `env_var`"),
            (r#"{"name": "x", "env_var": "X", "env_file": "a/.env"}"#, "`env_file`"),
            (r#"{"name": "x", "dev_port": 0}"#, "`dev_port`"),
            (r#"{"name": "x", "stand": {"port": 0, "restart": "up"}}"#, "`stand.port`"),
            (r#"{"name": "x", "stand": {"port": 1, "restart": ""}}"#, "stand.restart"),
            (r#"{"name": "x", "stand": {"port": 1, "restart": "up", "health": "health"}}"#, "`stand.health`"),
            (r#"{"name": "x", "stand": {"port": 1, "restart": "up", "before": " "}}"#, "stand.before"),
            (
                r#"{"name": "x", "stand": {"port": 1, "restart": "up", "restore_data": "load"}}"#,
                "`stand.before`",
            ),
            (
                r#"{"name": "x", "stand": {"port": 1, "restart": "up", "secrets": {"../.env": ["A"]}}}"#,
                "`stand.secrets`",
            ),
            (
                r#"{"name": "x", "stand": {"port": 1, "restart": "up", "secrets": {".env": []}}}"#,
                "names no variable",
            ),
        ] {
            write(dir.path(), text);
            let error = format!("{:#}", read(dir.path()).unwrap_err());
            assert!(error.contains(says), "{text}: {error}");
            assert!(error.contains(FILE), "the error names the file: {error}");
        }
    }

    #[test]
    fn the_file_decides_what_it_names_and_the_catalog_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), SERVICE);
        let mut app = app(dir.path());
        apply(&mut app);
        assert_eq!(
            app.commands["build"], "sh tools/stand/stage.sh target/stand",
            "the file's command wins its name"
        );
        assert_eq!(app.commands["logs"], "docker compose logs", "a command of the machine's own stays");
        assert_eq!(app.dist_dir.as_deref(), Some("target/stand"));
        assert_eq!(app.gateway_env, None);
        assert_eq!(app.gateway_port, None, "no env_var is no gateway");
        assert_eq!(app.dev_port, Some(5103), "a dev port the file does not pin is the machine's");
        assert_eq!(app.stand().unwrap().port, 8100);

        let kept = catalog_part(&app);
        assert_eq!(
            kept.commands.keys().collect::<Vec<_>>(),
            ["logs"],
            "the catalog keeps only what the file does not say"
        );
        assert_eq!((kept.dist_dir, kept.gateway_env, kept.env_file), (None, None, None));
        assert_eq!(kept.dev_port, Some(5103));
        assert!(kept.described);
    }

    /// A build type's directory is the project's, as `dist` is: read from
    /// the file, never kept in the catalog, and a flag saying otherwise is
    /// refused.
    #[test]
    fn a_build_type_s_directory_is_the_file_s() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            r#"{"name": "demo-svc", "commands": {"build-next": "vite build --mode next"}, "dist": "dist", "dists": {"next": "dist-next"}}"#,
        );
        let mut app = app(dir.path());
        app.dists.insert("old".into(), "stale".into());
        apply(&mut app);
        assert_eq!(app.dist_for(Some("next")), Some("dist-next"));
        assert_eq!(app.dist_for(Some("multi")), Some("dist"), "a type naming no directory leaves dist");
        assert_eq!(app.dist_for(None), Some("dist"));
        assert_eq!(app.build_types(), ["next"], "the catalog's own directory is gone with the rest of its dist");
        assert!(catalog_part(&app).dists.is_empty(), "and none is copied into the catalog");

        let described = app.described_by().unwrap();
        let refused = |dists: &[(String, String)]| refuse_flags(described, &Flags { dists, ..Flags::default() });
        assert!(refused(&[("next".into(), "out".into())]).unwrap_err().to_string().contains("--dist next=out"));
        assert!(
            refused(&[("next".into(), "".into())]).is_err(),
            "taking the file's directory away is saying otherwise"
        );
        assert!(refused(&[("next".into(), "dist-next".into())]).is_ok(), "saying the same passes");
        assert!(
            refused(&[("multi".into(), "".into())]).is_ok(),
            "no directory is what the file says of multi too"
        );
        assert!(refused(&[("multi".into(), "out".into())]).unwrap_err().to_string().contains("names none"));
    }

    #[test]
    fn a_frontend_naming_its_variable_keeps_its_gateway_port() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            r#"{"name": "demo-svc", "env_var": "VITE_API_URL", "env_file": ".env.local", "dev_port": 5173}"#,
        );
        let mut app = app(dir.path());
        apply(&mut app);
        assert_eq!(app.gateway_port, Some(7104));
        assert_eq!(app.gateway_env_name(), "VITE_API_URL");
        assert_eq!(app.env_file_name(), ".env.local");
        assert_eq!(app.dev_port, Some(5173), "the file's pin wins");
        assert_eq!(catalog_part(&app).dev_port, None, "and is not copied into the catalog");
        assert_eq!(catalog_part(&app).gateway_port, Some(7104), "the number is the machine's");
    }

    #[test]
    fn a_file_that_does_not_read_is_said_and_takes_nothing_away() {
        let dir = tempfile::tempdir().unwrap();
        let mut gone = app(dir.path());
        apply(&mut gone);
        assert!(gone.unreadable().unwrap().contains("has none"), "{:?}", gone.unreadable());
        assert_eq!(gone.gateway_port, Some(7104), "a checkout without the file drops nothing of the machine's");
        assert!(gone.ensure_readable().is_err());

        write(dir.path(), r#"{"name": "other"}"#);
        let mut renamed = app(dir.path());
        apply(&mut renamed);
        assert!(renamed.unreadable().unwrap().contains("'other'"), "{:?}", renamed.unreadable());

        write(dir.path(), "{");
        let mut broken = app(dir.path());
        apply(&mut broken);
        assert!(broken.unreadable().unwrap().contains("does not say what turnout reads"));
        assert_eq!(
            catalog_part(&broken).commands.len(),
            2,
            "what the catalog held is kept while the file cannot say"
        );
    }

    #[test]
    fn a_flag_that_would_say_otherwise_than_the_file_is_refused() {
        let described: Described = serde_json::from_str(r#"{"name": "web", "commands": {"dev": "vite"}, "env_var": "VITE_API", "dev_port": 5173}"#).unwrap();
        let refused = |flags: Flags| refuse_flags(&described, &flags).unwrap_err().to_string();
        assert!(
            refused(Flags {
                dist: Some("dist"),
                ..Flags::default()
            })
            .contains("--dist")
        );
        assert!(
            refused(Flags {
                env_var: Some("X"),
                ..Flags::default()
            })
            .contains("--env-var")
        );
        assert!(
            refused(Flags {
                dev_port: Some(5000),
                ..Flags::default()
            })
            .contains("pins the dev port")
        );
        assert!(
            refused(Flags {
                port: Some(0),
                ..Flags::default()
            })
            .contains("needs a port")
        );
        let commands = ["dev=npm run dev".to_string()];
        assert!(
            refused(Flags {
                commands: &commands,
                ..Flags::default()
            })
            .contains("'dev'")
        );
        let own = ["logs=docker compose logs".to_string()];
        assert!(
            refuse_flags(
                &described,
                &Flags {
                    port: Some(7150),
                    commands: &own,
                    ..Flags::default()
                }
            )
            .is_ok()
        );
        // What says the same as the file is no second truth: a script written
        // before the project had its file keeps working.
        let same = ["dev=vite".to_string()];
        let agreeing = Flags {
            env_var: Some("VITE_API"),
            dev_port: Some(5173),
            commands: &same,
            ..Flags::default()
        };
        assert!(refuse_flags(&described, &agreeing).is_ok());
        let removed = ["dev=".to_string()];
        assert!(
            refused(Flags {
                commands: &removed,
                ..Flags::default()
            })
            .contains("'dev'"),
            "taking the file's command away is saying otherwise"
        );

        let service: Described = serde_json::from_str(r#"{"name": "svc"}"#).unwrap();
        assert!(
            refuse_flags(
                &service,
                &Flags {
                    port: Some(7150),
                    ..Flags::default()
                }
            )
            .unwrap_err()
            .to_string()
            .contains("no `env_var`")
        );
        assert!(
            refuse_flags(
                &service,
                &Flags {
                    dev_port: Some(5000),
                    ..Flags::default()
                }
            )
            .is_ok()
        );
        assert!(
            refuse_flags(
                &service,
                &Flags {
                    port: Some(0),
                    ..Flags::default()
                }
            )
            .is_ok(),
            "no gateway port is what the file says too"
        );
    }

    /// The schema an editor checks the file against names every key turnout
    /// reads and no other, at both levels, and refuses the rest as turnout
    /// does. Read from the published file, so a key added to the struct
    /// alone fails here.
    #[test]
    fn the_published_schema_names_the_keys_turnout_reads() {
        let schema: serde_json::Value = serde_json::from_str(include_str!("../docs/public/turnout.schema.json")).unwrap();
        let every: Described = serde_json::from_str(
            r#"{"$schema": "s", "name": "x", "commands": {"dev": "x"}, "dist": "d", "dists": {"next": "n"}, "env_var": "V", "env_file": "f",
                "dev_port": 1, "stand": {"port": 1, "restart": "r", "before": "b", "restore_data": "l", "health": "/", "image": "i", "seed": "s",
                "secrets": {".env": ["A"]}}}"#,
        )
        .unwrap();
        let written = serde_json::to_value(&every).unwrap();
        let keys = |value: &serde_json::Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&schema["properties"]), keys(&written));
        assert_eq!(keys(&schema["properties"]["stand"]["properties"]), keys(&written["stand"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["stand"]["additionalProperties"], false);
        assert_eq!(schema["$id"], "https://lacodda.github.io/turnout/turnout.schema.json");
    }

    #[test]
    fn a_stand_answers_at_its_server_s_host_on_its_port() {
        let stand: Stand = serde_json::from_str(r#"{"port": 8100, "restart": "up", "health": "/api/health"}"#).unwrap();
        let server: Server = serde_json::from_str(r#"{"name": "home", "url": "https://home.example.com:8443/api", "port": 22}"#).unwrap();
        assert_eq!(stand.address(&server), "http://home.example.com:8100");
        let check = stand.health_check().unwrap();
        assert_eq!(check.describe(&stand.address(&server)), "GET http://home.example.com:8100/api/health");
    }
}
