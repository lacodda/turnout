use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// A local product the user works on.
#[derive(Serialize, Deserialize, Clone)]
pub struct App {
    pub name: String,
    /// Absolute path to the project directory.
    pub path: String,
    /// Named commands runnable via turnout, e.g. dev/build/test/lint.
    #[serde(default)]
    pub commands: BTreeMap<String, String>,
    /// Directory that counts as the build artifact, relative to `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dist_dir: Option<String>,
    /// What a build type leaves when it is not `dist_dir`, by type:
    /// `next` -> `dist-next` (schema 10, v1.6.0). A type is a command named
    /// `build-TYPE` ([`build_command`]); one this names no directory for
    /// leaves `dist_dir`, as the default build does.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dists: BTreeMap<String, String>,
    /// Local port the app talks to; the gateway listens here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_port: Option<u16>,
    /// Environment variable that carries the gateway URL to the app's
    /// commands; `None` means `DEFAULT_GATEWAY_ENV`. Per app because the
    /// framework decides what it can see: Vite only `VITE_*`, CRA `REACT_APP_*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_env: Option<String>,
    /// Dotenv file, relative to `path`, that turnout keeps in step with the
    /// gateway port; `None` means `DEFAULT_ENV_FILE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// Port the app's dev server listens on; the front door routes
    /// `{name}.localhost` here. Fixed on the first `dev`, or pinned by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev_port: Option<u16>,
    /// Names of servers this app is allowed to use.
    #[serde(default)]
    pub servers: Vec<String>,
    /// The project describes itself in its own `turnout.json`, which is read
    /// every time the catalog is (schema 9, v1.5.0): the fields above that it
    /// names are not kept here, only what the file cannot know - see
    /// [`crate::described`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub described: bool,
    /// What that file came to when the catalog was read; never stored.
    #[serde(skip)]
    pub description: Option<crate::described::Description>,
}

/// The variable an app gets when it names none.
pub const DEFAULT_GATEWAY_ENV: &str = "TURNOUT_GATEWAY_URL";
/// The dotenv file an app gets when it names none: read by Vite and CRA in
/// development only, on top of the project's own `.env`.
pub const DEFAULT_ENV_FILE: &str = ".env.development.local";

impl App {
    /// The address the app reaches the gateway on, when it has a port.
    pub fn gateway_url(&self) -> Option<String> {
        self.gateway_port.map(|port| format!("http://localhost:{port}"))
    }

    pub fn gateway_env_name(&self) -> &str {
        self.gateway_env.as_deref().unwrap_or(DEFAULT_GATEWAY_ENV)
    }

    pub fn env_file_name(&self) -> &str {
        self.env_file.as_deref().unwrap_or(DEFAULT_ENV_FILE)
    }

    /// Whether the app may use `server`: an empty allow-list restricts nothing.
    pub fn allows(&self, server: &str) -> bool {
        self.servers.is_empty() || self.servers.iter().any(|allowed| allowed == server)
    }

    /// Fail when the app may not use `server`.
    ///
    /// The one check every way of pointing an app at a server makes - `use`,
    /// `target add`, `target edit` and a deploy. `target edit --server` used
    /// to check only that the server existed, so a target could be moved onto
    /// a server its app was not allowed on, and the deploy refused it later.
    pub fn check_allowed(&self, server: &str) -> Result<()> {
        if !self.allows(server) {
            bail!("server '{server}' is not allowed for '{}' (allowed: {})", self.name, self.servers.join(", "));
        }
        Ok(())
    }

    /// The build types the app knows, sorted: those it has a `build-TYPE`
    /// command for, and those it names a directory for - a type built
    /// elsewhere and only deployed from here.
    pub fn build_types(&self) -> Vec<String> {
        let mut types: Vec<String> = self
            .commands
            .keys()
            .filter_map(|name| build_type_of(name).flatten())
            .map(str::to_string)
            .chain(self.dists.keys().cloned())
            .collect();
        types.sort();
        types.dedup();
        types
    }

    /// What a build of `build_type` leaves: its own directory, else the
    /// app's; `None` is the default build.
    pub fn dist_for(&self, build_type: Option<&str>) -> Option<&str> {
        build_type.and_then(|kind| self.dists.get(kind)).or(self.dist_dir.as_ref()).map(String::as_str)
    }

    /// Fail when the app knows no build of `build_type`: a target or a
    /// deploy naming one would otherwise upload the default build's
    /// directory under the type's name.
    pub fn check_build_type(&self, build_type: &str) -> Result<()> {
        validate_build_type(build_type)?;
        if self.build_types().iter().any(|known| known == build_type) {
            return Ok(());
        }
        let known = self.build_types();
        let has = if known.is_empty() {
            "has no build types".to_string()
        } else {
            format!("has the build types {}", known.join(", "))
        };
        let command = build_command(Some(build_type));
        // A described app's commands are its file's: a flag would be refused.
        let add = if self.described {
            format!("name a `{command}` command in its {}", crate::described::FILE)
        } else {
            format!("add one with `turnout app edit {} --command {command}=CMD`", self.name)
        };
        bail!("app '{}' has no build of type '{build_type}' ({has}) - {add}", self.name)
    }

    /// How to give a build type a directory of its own: a flag, or for a
    /// described app its turnout.json, where a flag would be refused.
    pub fn how_to_set_dist(&self, build_type: &str) -> String {
        if self.described {
            format!("`dists` in its {}", crate::described::FILE)
        } else {
            format!("`turnout app edit {} --dist {build_type}=DIR`", self.name)
        }
    }
}

/// The command every build runs under: the default build's name, and the
/// stem of a build type's (`build-next`).
pub const BUILD: &str = "build";

/// The command a build runs: `build` for the default build, `build-TYPE`
/// for a type.
pub fn build_command(build_type: Option<&str>) -> String {
    match build_type {
        Some(kind) => format!("{BUILD}-{kind}"),
        None => BUILD.to_string(),
    }
}

/// Which build a command is: `Some(None)` for the default build,
/// `Some(Some(TYPE))` for `build-TYPE`, `None` for a command that is not a
/// build.
pub fn build_type_of(command: &str) -> Option<Option<&str>> {
    if command == BUILD {
        return Some(None);
    }
    command
        .strip_prefix(BUILD)
        .and_then(|rest| rest.strip_prefix('-'))
        .filter(|kind| !kind.is_empty())
        .map(Some)
}

/// Whether a command is a build - `build` or `build-TYPE` - and runs as one:
/// without the gateway's address or the stand's variables, under a loader
/// until it ends.
pub fn is_build(command: &str) -> bool {
    build_type_of(command).is_some()
}

/// A build type is the rest of a command's name after `build-`, so it is
/// held to a command name's rules.
pub fn validate_build_type(build_type: &str) -> Result<()> {
    if build_type.is_empty() || build_type.contains(|c: char| c.is_whitespace() || c == '=') {
        bail!("'{build_type}' is not a build type - the part of a command's name after `build-`: no spaces, no '='");
    }
    Ok(())
}

/// A machine: where it lives and how to reach it.
///
/// Split from the access used to log in (`Credential`) and the directories
/// worked in (`Path`) in v0.9.0. What stayed is everything that is a property of
/// the machine itself - including the base URL, because "which stand is this"
/// and "which host is this" are the same answer here, and the gateway routes by
/// that URL.
#[derive(Serialize, Deserialize, Clone)]
pub struct Server {
    pub name: String,
    /// Human-friendly label shown next to the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Base URL the gateway routes to, e.g. `https://staging.example.com`.
    pub url: String,
    /// SSH host, when it differs from the URL's - a stand often answers HTTP on
    /// one name and SSH on another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    /// Accept self-signed or otherwise invalid TLS certificates for this server only.
    #[serde(default)]
    pub accept_invalid_certs: bool,
    /// Which shell answers SSH here, learned by probing on first use.
    ///
    /// Cached because it cannot change without someone reconfiguring sshd, and
    /// paying a round trip for it on every command would be a tax on the common
    /// case. `None` means "not asked yet".
    #[serde(flatten, with = "learned_shell")]
    pub shell: Option<crate::shell::Dialect>,
    /// Credential used to log in here unless a command names another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// How [`Server::shell`] is kept: `"shell": "posix"` or `"windows"`, and
/// `"powershell": true` for the third answer.
///
/// A release before 1.10 - a gateway still running from before an update reads
/// the catalog as it changes - knows two words for `shell` and refuses the
/// whole file over another. A key it does not know it passes over, and asks
/// the server itself.
mod learned_shell {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::shell::Dialect;

    #[derive(Serialize, Deserialize)]
    struct Kept {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<Dialect>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        powershell: bool,
    }

    pub fn serialize<S: Serializer>(shell: &Option<Dialect>, serializer: S) -> Result<S::Ok, S::Error> {
        let powershell = *shell == Some(Dialect::PowerShell);
        Kept {
            shell: shell.filter(|_| !powershell),
            powershell,
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Dialect>, D::Error> {
        let kept = Kept::deserialize(deserializer)?;
        Ok(if kept.powershell { Some(Dialect::PowerShell) } else { kept.shell })
    }
}

impl Server {
    /// The host SSH connects to: the explicit one, or the URL's own host.
    pub fn ssh_host(&self) -> String {
        self.host.clone().unwrap_or_else(|| url_host(&self.url).to_string())
    }

    /// Point SSH at `host` - the URL's own host when `None` - and `port`.
    ///
    /// The shell is the answer of the machine at the old address: pointed
    /// somewhere else, the server may answer in another language, and the old
    /// answer would phrase every command for the wrong one. So a new address
    /// forgets it, and the next command asks again (ADR 0029). Every change
    /// of address goes through here: up to v0.26 `server edit` forgot the
    /// shell and the `deploy-setup` wizard, which sets the same two fields,
    /// did not.
    pub fn set_address(&mut self, host: Option<String>, port: u16) {
        let before = (self.ssh_host(), self.port);
        self.host = host;
        self.port = port;
        self.forget_shell_unless_at(before);
    }

    /// Change the base URL - a change of address too, when SSH follows the
    /// URL's host.
    pub fn set_url(&mut self, url: String) {
        let before = (self.ssh_host(), self.port);
        self.url = url;
        self.forget_shell_unless_at(before);
    }

    fn forget_shell_unless_at(&mut self, before: (String, u16)) {
        if (self.ssh_host(), self.port) != before {
            self.shell = None;
        }
    }
}

/// A way to log in: who, and with what. The secret itself lives in the OS
/// keyring under the credential's name.
///
/// Free-standing since v0.9.0: one credential serves every server that accepts
/// it, instead of being re-entered per server.
#[derive(Serialize, Deserialize, Clone)]
pub struct Credential {
    pub name: String,
    /// The remote user this logs in as.
    pub user: String,
    #[serde(default)]
    pub auth: Auth,
    /// Private key file on this machine, when `auth` is `key`.
    ///
    /// A path, not a secret: it names a file the OS already protects, and
    /// keeping it in the catalog means `credential show` can display it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// How a credential proves itself.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    /// A password stored in the OS keyring.
    #[default]
    Password,
    /// A private key file on this machine.
    Key,
    /// A key held by a running SSH agent, which signs on its behalf.
    ///
    /// No key file and no stored secret: the passphrase was given to the agent
    /// once, and turnout never sees the key at all.
    Agent,
}

impl Auth {
    pub fn as_str(self) -> &'static str {
        match self {
            Auth::Password => "password",
            Auth::Key => "key",
            Auth::Agent => "agent",
        }
    }
}

impl std::fmt::Display for Auth {
    /// `pad`, not `write_str`: a column of auth kinds is laid out with `{:8}`,
    /// and `write_str` ignores the width it is given.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.pad(self.as_str())
    }
}

impl std::str::FromStr for Auth {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        match text {
            "password" => Ok(Auth::Password),
            "key" => Ok(Auth::Key),
            "agent" => Ok(Auth::Agent),
            other => bail!("unknown auth kind '{other}': expected 'password', 'key' or 'agent'"),
        }
    }
}

/// A directory to work in on a server, plus what to run after writing to it.
///
/// Free-standing since v0.9.0 and deliberately not tied to a server: the same
/// web root exists on the staging box and the production one, and duplicating
/// it per server was the thing the split set out to stop.
#[derive(Serialize, Deserialize, Clone)]
pub struct Path {
    pub name: String,
    /// Absolute directory on the server, POSIX or Windows.
    pub dir: String,
    /// Command run on the server after upload, e.g. a service restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<String>,
    /// Command run there before a deploy writes anything, while the old build
    /// still runs: what copies the stand's data to `$TURNOUT_BACKUP` (v1.11.0,
    /// see [`crate::stand_data`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Command that puts such a copy back, run only when asked to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_data: Option<String>,
}

impl Path {
    /// Take from the app's turnout.json what the catalog leaves empty: a path
    /// with no restart of its own runs the file's. What copies the data and
    /// what puts it back are one pair - a path that names either names both,
    /// since the file's command would not read the path's copy.
    pub fn fill_from(&mut self, stand: &crate::described::Stand) {
        if self.restart.is_none() {
            self.restart = Some(stand.restart.clone());
        }
        if self.before.is_none() && self.restore_data.is_none() {
            (self.before, self.restore_data) = (stand.before.clone(), stand.restore_data.clone());
        }
    }
}

/// A named deploy target: which app goes to which server, as whom, and where.
///
/// The four coordinates were free-standing entities since v0.9.0, but the
/// relationship between them lived inside the server as a map from app to path.
/// A relationship hidden inside one of its participants cannot be named, listed
/// or reused - which is exactly what ADR 0010 pulled `user@host` out of the
/// server for. Since v0.11.0 it is an entity of its own (ADR 0013), and the one
/// way a deploy is addressed.
#[derive(Serialize, Deserialize, Clone)]
pub struct Target {
    pub name: String,
    /// The app whose artifacts travel.
    pub app: String,
    /// The server they land on.
    pub server: String,
    /// The credential that logs in.
    pub credential: String,
    /// The named path they are written to.
    pub path: String,
    /// Where the deployed app answers, when that is not the server's own URL.
    ///
    /// A server's URL is the stand the gateway routes an app's requests to -
    /// usually an API. What a deploy puts on it is often seen elsewhere: an
    /// admin front end on its own host name, a site under a path. `open` and a
    /// relative health check need that address, not the API's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// How a deploy proves it worked. A deploy that cannot prove it is rolled
    /// back to what the stand ran before (schema 6, v0.24.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthCheck>,
    /// How many backups the stand keeps; `None` is
    /// [`crate::remote::DEFAULT_KEEP_BACKUPS`] (schema 7, v0.25.0). Per
    /// target, because a backup is the whole deploy directory and the disk it
    /// fills is the stand's: a Pi and a VPS sharing a path want different
    /// numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_backups: Option<u32>,
    /// The file on the stand a deploy writes the app's variables for this
    /// server into ([`crate::envset`]): relative to the deploy directory, or
    /// absolute. `None` writes nothing (schema 8, v1.2.0). Asked for per
    /// target, never assumed: a deploy directory is often a web root, and a
    /// `.env` put there unasked would be served to whoever requests it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// The build type the target ships - what `build-TYPE` builds and the
    /// type's directory holds; `None` is the default build (schema 10,
    /// v1.6.0). Per target, because the type decides where a build goes: the
    /// `next` build to the stand that tries it, the default to the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_type: Option<String>,
}

impl Target {
    /// Where the deployed app answers: the target's own address, else where
    /// the stand its app's turnout.json describes answers on this server,
    /// else the server's.
    pub fn address(&self, server: &Server, stand: Option<&crate::described::Stand>) -> String {
        self.url
            .clone()
            .or_else(|| stand.map(|stand| stand.address(server)))
            .unwrap_or_else(|| server.url.clone())
    }

    /// How a deploy proves it worked: the target's own check, else the one
    /// its app's turnout.json asks of the stand.
    pub fn health_check(&self, stand: Option<&crate::described::Stand>) -> Option<HealthCheck> {
        self.health.clone().or_else(|| stand.and_then(crate::described::Stand::health_check))
    }
}

/// What a deploy asks after the restart to know the stand works.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HealthCheck {
    #[serde(flatten)]
    pub probe: Probe,
    /// Seconds to keep asking before the deploy counts as failed; `None` is
    /// [`DEFAULT_HEALTH_WAIT`]. Per target, because a service decides how long
    /// it takes to start: a static site answers at once, a JVM after a minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<u64>,
}

/// How long a health check keeps asking when the target names no wait.
pub const DEFAULT_HEALTH_WAIT: u64 = 60;

impl HealthCheck {
    pub fn wait(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.wait.unwrap_or(DEFAULT_HEALTH_WAIT))
    }

    /// The check in a few words: `GET https://.../health`, `run curl -f ...`.
    pub fn describe(&self, address: &str) -> String {
        match &self.probe {
            Probe::Url(url) => format!("GET {}", health_url(url, address)),
            Probe::Command(command) => format!("`{command}`"),
        }
    }
}

/// One way to ask a stand whether it works. Exactly one per check: a check
/// that both fetched and ran something would leave "which one failed" open.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Probe {
    /// An address that answers below 400 when the stand works: absolute, or a
    /// path under the target's address (`/health`).
    Url(String),
    /// A command run on the server, in the deploy directory; exit code 0 means
    /// the stand works.
    Command(String),
}

/// The address a URL probe asks: an absolute one as it is, a path joined to
/// the target's address.
pub fn health_url(url: &str, address: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        format!("{}/{}", address.trim_end_matches('/'), url.trim_start_matches('/'))
    }
}

/// A health URL is an address or a path under one; anything else would be
/// joined into nonsense.
///
/// A path is exactly what Git Bash rewrites before turnout sees it - `/health`
/// arrives as `C:/Program Files/Git/health` - so that shape is named for what
/// it is, as a remote directory's is.
pub fn validate_health_url(url: &str) -> Result<()> {
    if let Some(original) = looks_rewritten_by_git_bash(url) {
        bail!(
            "'{url}' looks like Git Bash rewrote '/{original}' into a local path before turnout saw it.\n\
             Prefix the command with MSYS_NO_PATHCONV=1, double the leading slash (//{original}), or use PowerShell."
        );
    }
    if url.starts_with('/') || url.starts_with("http://") || url.starts_with("https://") {
        Ok(())
    } else {
        bail!("invalid health URL '{url}': give a path under the target's address (/health) or a full http(s):// URL")
    }
}

/// A stand's env file is named as a file: under the deploy directory, or by
/// an absolute path.
///
/// A relative name may not climb out with `..` - "relative to the deploy
/// directory" has to mean inside it - and an absolute one is checked for the
/// rewrite Git Bash makes of `/etc/myapp/env` before turnout sees it.
pub fn validate_stand_file(file: &str) -> Result<()> {
    if file.trim().is_empty() || file.contains(['\n', '\r']) {
        bail!("an env file needs a name, e.g. .env");
    }
    if let Some(original) = looks_rewritten_by_git_bash(file) {
        bail!(
            "'{file}' looks like Git Bash rewrote '/{original}' into a local path before turnout saw it.\n\
             Prefix the command with MSYS_NO_PATHCONV=1, double the leading slash (//{original}), or use PowerShell."
        );
    }
    if file.ends_with(['/', '\\']) {
        bail!("'{file}' names a directory - name the file the variables are written to, e.g. {file}.env");
    }
    if !is_absolute_remote(file) && file.split(['/', '\\']).any(|part| part == "..") {
        bail!("'{file}' leaves the deploy directory - name a file inside it, or give an absolute path");
    }
    Ok(())
}

/// Where a target's env file is on the server: an absolute name as it is, a
/// relative one under the deploy directory.
pub fn stand_file(deploy_dir: &str, file: &str) -> String {
    if is_absolute_remote(file) {
        file.to_string()
    } else {
        crate::remote::join_remote(deploy_dir, file)
    }
}

/// The name a target gets when nobody typed one: `{app}-{server}`.
///
/// Both halves were named by the user, so this joins rather than invents - the
/// distinction ADR 0013 leans on to let the schema-3 migration name things at
/// all. Used by the migration and by the "save this as a target?" prompt, so the
/// two agree by construction.
pub fn target_name(app: &str, server: &str) -> String {
    format!("{app}-{server}")
}

/// A generated name that no existing target claims, suffixed if it has to be.
///
/// A collision means two different four-tuples produced the same pair, which
/// happens when one is a leftover; overwriting either silently would lose a
/// deploy target, and an ugly name is the cheaper outcome.
pub fn unique_target_name(app: &str, server: &str, taken: &[Target]) -> String {
    let base = target_name(app, server);
    if !taken.iter().any(|b| b.name == base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|name| !taken.iter().any(|b| &b.name == name))
        .expect("an unused suffix exists")
}

fn default_ssh_port() -> u16 {
    22
}

/// The host part of a base URL, without scheme, port, path or credentials.
///
/// Hand-written rather than pulled from a URL crate: the input is already
/// validated by [`validate_url`], and this is the one field ever needed from it.
pub(crate) fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    // Strip anything that follows the authority, then userinfo, then the port.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = authority.rsplit_once('@').map(|(_, host)| host).unwrap_or(authority);
    // An IPv6 literal keeps its brackets: `[::1]:8080` splits at the last colon.
    match host.rsplit_once(':') {
        Some((before, after)) if !after.is_empty() && after.chars().all(|c| c.is_ascii_digit()) => before,
        _ => host,
    }
}

/// A named set of apps: `turnout use GROUP SERVER` switches the whole contour.
#[derive(Serialize, Deserialize, Clone)]
pub struct Group {
    pub name: String,
    pub apps: Vec<String>,
}

/// Current working mode, kept apart from the catalogs (`state.json`).
#[derive(Serialize, Deserialize, Default, Debug, PartialEq, Eq)]
pub struct State {
    /// Which server each app currently uses for development.
    #[serde(default)]
    pub bindings: BTreeMap<String, String>,
    /// The server each app used before its binding last changed - where
    /// `use -` takes it back to.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub previous: BTreeMap<String, String>,
    /// The paths of an app that go to another server than the rest of it:
    /// by app, each path with its server. What `use --only` sets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, BTreeMap<String, String>>,
    /// The app or group the last `use` switched: what a bare `use -` undoes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
}

impl State {
    /// Point `app` at `server`, remembering where it pointed before.
    ///
    /// Re-binding to the server it already uses changes nothing, so a repeated
    /// `use` does not make `use -` a no-op.
    pub fn bind(&mut self, app: &str, server: &str) {
        match self.bindings.insert(app.to_string(), server.to_string()) {
            Some(before) if before != server => {
                self.previous.insert(app.to_string(), before);
            }
            _ => {}
        }
    }

    /// The server a request of `app` for `path` goes to: the closest path
    /// set apart for another one, or the server the app is bound to.
    pub fn server_for(&self, app: &str, path: &str) -> Option<&str> {
        let apart = self.routes_of(app).filter(|(prefix, _)| is_at_or_beneath(path, prefix));
        apart
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, server)| server)
            .or_else(|| self.bindings.get(app).map(String::as_str))
    }

    /// The paths of `app` that go elsewhere, each with its server.
    pub fn routes_of(&self, app: &str) -> impl Iterator<Item = (&str, &str)> {
        self.routes
            .get(app)
            .into_iter()
            .flatten()
            .map(|(path, server)| (path.as_str(), server.as_str()))
    }

    /// Every app with a server it uses, for all of it or for some path: each
    /// pair once.
    pub fn in_use(&self) -> std::collections::BTreeSet<(&str, &str)> {
        let bound = self.bindings.iter().map(|(app, server)| (app.as_str(), server.as_str()));
        let apart = self
            .routes
            .keys()
            .flat_map(|app| self.routes_of(app).map(move |(_, server)| (app.as_str(), server)));
        bound.chain(apart).collect()
    }

    /// Send `path` of `app` to `server`, whatever the app is bound to.
    pub fn route(&mut self, app: &str, path: &str, server: &str) {
        self.routes.entry(app.to_string()).or_default().insert(path.to_string(), server.to_string());
    }

    /// `path` of `app` goes where the rest goes again. Returns the server it
    /// went to, when it was set apart.
    pub fn unroute(&mut self, app: &str, path: &str) -> Option<String> {
        let routes = self.routes.get_mut(app)?;
        let server = routes.remove(path);
        if routes.is_empty() {
            self.routes.remove(app);
        }
        server
    }

    /// An app left the catalog: it points nowhere and is nobody's last switch.
    pub fn forget_app(&mut self, app: &str) {
        self.routes.remove(app);
        self.bindings.remove(app);
        self.previous.remove(app);
        self.forget_name(app);
    }

    /// A server left the catalog: whatever pointed at it - now or before -
    /// points nowhere, and a path that went to it goes where the rest of its
    /// app does. Returns the apps that lost their binding.
    pub fn forget_server(&mut self, server: &str) -> Vec<String> {
        for routes in self.routes.values_mut() {
            routes.retain(|_, s| s != server);
        }
        self.routes.retain(|_, routes| !routes.is_empty());
        let unbound: Vec<String> = self.bindings.iter().filter(|(_, s)| *s == server).map(|(app, _)| app.clone()).collect();
        self.bindings.retain(|_, s| s != server);
        self.previous.retain(|_, s| s != server);
        unbound
    }

    /// A name that may have been the last switch is gone.
    pub fn forget_name(&mut self, name: &str) {
        if self.last.as_deref() == Some(name) {
            self.last = None;
        }
    }
}

/// Whether a request for `path` is for `prefix` or something beneath it:
/// `/api/payments/12` is beneath `/api/payments`, `/api/payments-old` is not.
fn is_at_or_beneath(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The running gateway, read from its record in the job registry
/// ([`crate::registry::gateway`]). Until v0.20 this lived in `state.json`.
#[derive(Clone)]
pub struct Gateway {
    pub pid: u32,
    /// Seconds since the epoch.
    pub started: u64,
    /// Listening port per app at the moment the gateway started.
    pub ports: BTreeMap<u16, String>,
    /// Where the front door opened, when it did.
    pub front_port: Option<u16>,
    /// Where it takes requests about itself; `None` for a gateway started by
    /// a turnout before v0.22.
    pub control: Option<crate::registry::Control>,
    /// The turnout it is; `None` for one before v1.9, which knows of no
    /// paths that go elsewhere.
    pub version: Option<String>,
    /// What it has noticed about the stands and is still seeing.
    pub signals: Vec<crate::signal::Signal>,
}

/// Entity names are stable identifiers: lowercase letters, digits and inner dashes.
pub fn validate_name(name: &str) -> Result<()> {
    let ok =
        !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !name.starts_with('-') && !name.ends_with('-');
    if !ok {
        bail!("invalid name '{name}': use lowercase letters, digits and dashes");
    }
    Ok(())
}

/// Parse `host[:port]` - what a server is addressed by since the v0.9.0 split.
///
/// The user half that `user@host` used to carry now belongs to a credential, so
/// a spec that still has one is a leftover from the old shape and says so
/// rather than silently dropping the name.
pub fn parse_host(spec: &str) -> Result<(String, u16)> {
    let spec = spec.trim();
    if let Some((user, rest)) = spec.split_once('@') {
        bail!(
            "'{spec}' names a user: since v0.9.0 the login lives in a credential, not the server.\n\
             Use the host alone (`{rest}`) and `turnout credential add --user {user}` for who logs in."
        );
    }
    let (host, port) = match spec.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| anyhow::anyhow!("invalid SSH port in '{spec}'"))?),
        None => (spec, default_ssh_port()),
    };
    if host.is_empty() {
        bail!("invalid host '{spec}': expected host[:port]");
    }
    Ok((host.to_string(), port))
}

/// Minimal sanity check for a server base URL.
pub fn validate_url(url: &str) -> Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("invalid URL '{url}': must start with http:// or https://");
    }
    Ok(())
}

/// Normalize a remote directory for storage: `//var/www/app` becomes
/// `/var/www/app`.
///
/// The doubled leading slash is what a Git Bash user types to stop the shell
/// from rewriting the argument, so it arrives here as part of a working path
/// rather than a mistake. POSIX treats `//foo` as implementation-defined, and
/// it would show up in every line that echoes the path back.
pub fn normalize_remote_path(path: &str) -> String {
    let path = path.trim();
    match path.strip_prefix("//") {
        Some(rest) if !rest.starts_with('/') => format!("/{rest}"),
        _ => path.to_string(),
    }
}

/// A directory on the server: an absolute path, POSIX or Windows.
///
/// Two different things look identical here, and telling them apart is the
/// whole job:
///
/// - A Windows *server* has directories like `C:\inetpub\site`, and refusing
///   them would mean turnout cannot deploy to Windows at all.
/// - Git Bash rewrites POSIX-looking arguments before the process sees them, so
///   a user typing `/var/www/app` can arrive here as
///   `C:/Program Files/Git/var/www/app` - a path nobody meant.
///
/// The tell is the Git Bash installation prefix, not the drive letter: the
/// rewrite always splices the MSYS root in front of the path the user typed.
/// A plain `C:\inetpub\site` carries no such prefix and is taken at face value.
///
/// The root of a filesystem is refused - `/`, a drive (`C:\`, `C:/`) or a
/// share (`\\server\share`), however it is spelled - because a deploy owns
/// its directory: `deploy --clear` and every restore empty it first, and on
/// `/` that was `find '/' -mindepth 1 -maxdepth 1 -exec rm -rf {} +`. A
/// directory one level down (`/home`, `/srv`, `C:\site`) is accepted: `/app`
/// and `C:\site` are where real deploys live, and only a list of names could
/// tell them from `/home` - one that would never be complete, and would make
/// a refusal of `/opt` read as a judgement of the user's server layout.
pub fn validate_remote_path(path: &str) -> Result<()> {
    if path.trim().is_empty() {
        bail!("remote path is empty: pass an absolute path on the server, e.g. /var/www/myapp");
    }
    refuse_rewritten(path)?;
    if !is_absolute_remote(path) {
        bail!("remote path '{path}' must be absolute, e.g. /var/www/myapp or C:\\inetpub\\myapp");
    }
    refuse_filesystem_root(&normalize_remote_path(path))
}

/// Fail when a directory on a server is what Git Bash made of it, and say how
/// to have it arrive as typed. For every place a path is typed: one kept in a
/// catalog, and one for a single command.
pub fn refuse_rewritten(path: &str) -> Result<()> {
    if let Some(original) = looks_rewritten_by_git_bash(path) {
        bail!(
            "'{path}' looks like Git Bash rewrote '/{original}' into a local path before turnout saw it.\n\
             Prefix the command with MSYS_NO_PATHCONV=1, double the leading slash (//{original}), or use PowerShell.\n\
             If you really meant this directory on a Windows server, pass it with backslashes."
        );
    }
    Ok(())
}

/// The first path Git Bash rewrote in the words of a command for a server:
/// what it became, and what was typed. `ls /etc` arrives as `ls
/// C:/Program Files/Git/etc`, and `--file=/etc/app` with the root in its
/// middle.
pub fn rewritten_in_command(words: &[String]) -> Option<(&str, String)> {
    words.iter().find_map(|word| {
        let drive = (0..word.len()).find(|at| word.is_char_boundary(*at) && looks_rewritten_by_git_bash(&word[*at..]).is_some())?;
        let original = looks_rewritten_by_git_bash(&word[drive..])?;
        Some((&word[drive..], format!("/{original}")))
    })
}

/// Fail when `dir` is the root of a filesystem; see [`validate_remote_path`].
///
/// Separate so a catalog written before the check - or edited by hand - is
/// stopped where a deploy, a backup or a restore reads it, not only where a
/// path is typed.
pub fn refuse_filesystem_root(dir: &str) -> Result<()> {
    if is_filesystem_root(dir) {
        bail!(
            "'{dir}' is the root of the server's filesystem, not a deploy directory: a deploy with --clear, and every restore, \
             empties its directory first. Name the directory the app lives in, e.g. /var/www/myapp or C:\\inetpub\\myapp"
        );
    }
    Ok(())
}

/// Whether `dir` names a filesystem root once `.` and `..` are read the way
/// the server reads them: `/`, `//`, `/.`, `/var/..`; `C:\`, `C:/`, `C:\.`; a
/// share `\\server\share` with nothing below it.
fn is_filesystem_root(dir: &str) -> bool {
    let dir = dir.trim();
    let (rest, fixed) = if let Some(share) = dir.strip_prefix("\\\\") {
        // The server and the share name are the root of a UNC path.
        (share, 2)
    } else if has_drive_letter(dir) || (dir.len() == 2 && dir.ends_with(':') && dir.starts_with(|c: char| c.is_ascii_alphabetic())) {
        (&dir[2..], 0)
    } else if dir.starts_with('/') {
        (dir, 0)
    } else {
        return false;
    };
    let mut depth: Vec<&str> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                // A share's own two names are not left by `..`.
                if depth.len() > fixed {
                    depth.pop();
                }
            }
            part => depth.push(part),
        }
    }
    depth.len() <= fixed
}

/// Absolute for either kind of server: a leading `/`, a drive (`C:\` or `C:/`)
/// or a UNC share.
fn is_absolute_remote(path: &str) -> bool {
    path.starts_with('/') || has_drive_letter(path) || path.starts_with("\\\\")
}

/// The POSIX path a Git Bash rewrite started from, if this looks like one.
///
/// The rewrite splices the MSYS installation root in front, so the giveaway is
/// a drive-letter path that begins with a known Git-for-Windows root, followed
/// by what the user actually typed. It writes slashes and never backslashes:
/// a path with those was meant.
fn looks_rewritten_by_git_bash(path: &str) -> Option<&str> {
    if !has_drive_letter(path) {
        return None;
    }
    // Only the prefixes MSYS actually uses; a server directory that merely
    // contains the word "git" is not a rewrite.
    const MSYS_ROOTS: [&str; 4] = ["/Program Files/Git/", "/Program Files (x86)/Git/", "/git/", "/msys64/"];
    MSYS_ROOTS.iter().find_map(|root| path.find(root).map(|at| &path[at + root.len()..]))
}

/// `C:\dir` or `C:/dir` - a path anchored at a drive.
fn has_drive_letter(path: &str) -> bool {
    let mut chars = path.chars();
    matches!((chars.next(), chars.next(), chars.next()), (Some(c), Some(':'), Some('/' | '\\')) if c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(validate_name("myapp").is_ok());
        assert!(validate_name("my-app-2").is_ok());
        assert!(validate_name("").is_err());
        assert!(validate_name("My App").is_err());
        assert!(validate_name("-x").is_err());
    }

    /// The third shell is kept under a key of its own: a release that knows
    /// two reads the file, passes that key over and asks the server again.
    #[test]
    fn a_powershell_server_is_kept_so_that_older_releases_can_read_it() {
        let read = |json: &str| serde_json::from_str::<Server>(json).unwrap();
        let mut server = read(r#"{"name": "stand", "url": "https://stand.example.com"}"#);
        assert_eq!(server.shell, None);
        for (shell, kept, powershell) in [
            (None, serde_json::Value::Null, false),
            (Some(crate::shell::Dialect::Posix), "posix".into(), false),
            (Some(crate::shell::Dialect::Windows), "windows".into(), false),
            (Some(crate::shell::Dialect::PowerShell), serde_json::Value::Null, true),
        ] {
            server.shell = shell;
            let json = serde_json::to_value(&server).unwrap();
            assert_eq!(json["shell"], kept, "{json}");
            assert_eq!(json.get("powershell").is_some(), powershell, "{json}");
            assert_eq!(read(&json.to_string()).shell, shell, "{json}");
        }
    }

    /// A new address forgets the shell learned at the old one; the same one,
    /// however it is spelled, keeps it.
    #[test]
    fn a_new_address_forgets_the_shell() {
        let learned = || Server {
            name: "stand".into(),
            label: None,
            url: "https://stand.example.com".into(),
            host: None,
            port: 22,
            accept_invalid_certs: false,
            shell: Some(crate::shell::Dialect::Windows),
            credential: None,
        };
        let mut moved = learned();
        moved.set_address(Some("other.example.com".into()), 22);
        assert_eq!(moved.shell, None);
        let mut port = learned();
        port.set_address(None, 2222);
        assert_eq!(port.shell, None);
        let mut same = learned();
        same.set_address(Some("stand.example.com".into()), 22);
        assert_eq!(
            same.shell,
            Some(crate::shell::Dialect::Windows),
            "the URL's host spelled out is the same machine"
        );

        let mut url = learned();
        url.set_url("https://elsewhere.example.com".into());
        assert_eq!(url.shell, None, "SSH follows the URL's host");
        let mut pinned = learned();
        pinned.set_address(Some("ssh.example.com".into()), 22);
        pinned.shell = Some(crate::shell::Dialect::Windows);
        pinned.set_url("https://elsewhere.example.com".into());
        assert_eq!(
            pinned.shell,
            Some(crate::shell::Dialect::Windows),
            "an explicit host does not move with the URL"
        );
    }

    #[test]
    fn host_specs() {
        assert_eq!(parse_host("staging.example.com").unwrap(), ("staging.example.com".to_string(), 22));
        assert_eq!(parse_host("10.0.0.1:2222").unwrap(), ("10.0.0.1".to_string(), 2222));
        assert!(parse_host("").is_err());
        assert!(parse_host("host:notaport").is_err());
    }

    /// The one shape a user upgrading from v0.8 will type out of habit. Dropping
    /// the user half silently would connect as the wrong account.
    #[test]
    fn a_user_at_host_spec_explains_where_the_user_went() {
        let err = parse_host("deploy@staging.example.com").unwrap_err().to_string();
        assert!(err.contains("credential"), "{err}");
        assert!(err.contains("--user deploy"), "the error must carry the name forward: {err}");
        assert!(err.contains("staging.example.com"), "and the host to use instead: {err}");
    }

    /// The SSH host falls back to the URL's, which is right for the common case
    /// where a stand answers HTTP and SSH on the same name.
    #[test]
    fn the_ssh_host_falls_back_to_the_url() {
        assert_eq!(url_host("https://staging.example.com"), "staging.example.com");
        assert_eq!(url_host("http://staging.example.com:8081/app"), "staging.example.com");
        assert_eq!(url_host("https://user@host.example.com/x"), "host.example.com");
        assert_eq!(url_host("http://[::1]:8080"), "[::1]");
        // A bare host with no scheme is still just a host.
        assert_eq!(url_host("example.com"), "example.com");
    }

    /// A build type is the rest of a `build-` command's name; `build` alone
    /// is the default build, and a name that merely starts with the word is
    /// no build at all.
    #[test]
    fn a_build_type_is_the_rest_of_a_build_command_s_name() {
        assert_eq!(build_type_of("build"), Some(None));
        assert_eq!(build_type_of("build-next"), Some(Some("next")));
        assert_eq!(build_type_of("build-next-gen"), Some(Some("next-gen")));
        assert_eq!(build_type_of("build-"), None);
        assert_eq!(build_type_of("builder"), None);
        assert_eq!(build_type_of("build:next"), None, "the npm spelling is detected into the dash, not read as one");
        assert!(is_build("build-storybook") && !is_build("storybook"));
        assert_eq!(build_command(Some("next")), "build-next");
        assert_eq!(build_command(None), "build");
        assert!(validate_build_type("next").is_ok());
        assert!(validate_build_type("").is_err() && validate_build_type("a b").is_err() && validate_build_type("a=b").is_err());
    }

    /// A type is known by its command or by a directory named for it; it
    /// leaves its own directory, else the app's.
    #[test]
    fn an_app_knows_its_build_types_and_where_each_lands() {
        let mut app: App = serde_json::from_str(
            r#"{"name": "web", "path": "/w", "commands": {"build": "vite build", "build-next": "vite build --mode next", "dev": "vite"},
                "dist_dir": "dist", "dists": {"next": "dist-next", "ci": "out-ci"}}"#,
        )
        .unwrap();
        assert_eq!(app.build_types(), ["ci", "next"], "a type built elsewhere is known by its directory");
        assert_eq!(app.dist_for(None), Some("dist"));
        assert_eq!(app.dist_for(Some("next")), Some("dist-next"));
        assert_eq!(app.dist_for(Some("multi")), Some("dist"), "a type naming no directory leaves dist");
        assert!(app.check_build_type("next").is_ok() && app.check_build_type("ci").is_ok());
        let error = app.check_build_type("multi").unwrap_err().to_string();
        assert!(error.contains("ci, next") && error.contains("--command build-multi=CMD"), "{error}");
        app.commands.clear();
        app.dists.clear();
        assert!(app.check_build_type("next").unwrap_err().to_string().contains("has no build types"));
    }

    fn a_target(name: &str) -> Target {
        Target {
            name: name.into(),
            app: "web".into(),
            server: "prod".into(),
            credential: "deploy".into(),
            path: "wwwroot".into(),
            url: None,
            health: None,
            keep_backups: None,
            env_file: None,
            build_type: None,
        }
    }

    /// An env file is a file under the deploy directory or an absolute one.
    #[test]
    fn an_env_file_is_named_inside_the_deploy_directory_or_absolutely() {
        for good in [".env", "config/.env.production", "/etc/myapp/env", "C:\\sites\\app\\.env", "shared\\.env"] {
            assert!(validate_stand_file(good).is_ok(), "{good}");
        }
        for bad in ["", "  ", "../.env", "config/../../.env", "config/", "a\nb"] {
            assert!(validate_stand_file(bad).is_err(), "{bad:?}");
        }
        assert!(
            validate_stand_file("C:/Program Files/Git/etc/myapp/env")
                .unwrap_err()
                .to_string()
                .contains("Git Bash")
        );
        assert_eq!(stand_file("/var/www/app", ".env"), "/var/www/app/.env");
        assert_eq!(stand_file("/var/www/app", "/etc/myapp/env"), "/etc/myapp/env");
        assert_eq!(stand_file("C:\\sites\\app", ".env"), "C:\\sites\\app\\.env");
    }

    /// A check is written as the one probe it is, so a file can never hold a
    /// check that both fetches and runs; and a target without one reads and
    /// writes exactly as before schema 6.
    #[test]
    fn a_health_check_is_stored_as_its_one_probe() {
        let mut target = a_target("web-prod");
        assert!(!serde_json::to_string(&target).unwrap().contains("health"), "nothing to write");
        target.health = Some(HealthCheck {
            probe: Probe::Url("/health".into()),
            wait: None,
        });
        let json = serde_json::to_value(&target).unwrap();
        assert_eq!(json["health"], serde_json::json!({"url": "/health"}));
        let back: Target = serde_json::from_value(json).unwrap();
        assert_eq!(back.health, target.health);

        let command: HealthCheck = serde_json::from_str(r#"{"command":"curl -f localhost:3000","wait":120}"#).unwrap();
        assert_eq!(command.probe, Probe::Command("curl -f localhost:3000".into()));
        assert_eq!(command.wait(), std::time::Duration::from_secs(120));
        assert!(
            serde_json::from_str::<HealthCheck>(r#"{"wait":5}"#).is_err(),
            "a check with no probe is not a check"
        );
    }

    /// A path is asked under the target's address, a full URL as it is.
    #[test]
    fn a_health_path_joins_the_address() {
        assert_eq!(health_url("/health", "https://admin.example.com/"), "https://admin.example.com/health");
        assert_eq!(health_url("/api/health", "https://example.com/app"), "https://example.com/app/api/health");
        assert_eq!(health_url("http://10.0.0.5:3000/up", "https://example.com"), "http://10.0.0.5:3000/up");
        assert!(validate_health_url("/health").is_ok());
        assert!(validate_health_url("https://x.example.com/up").is_ok());
        assert!(validate_health_url("health").is_err(), "a bare word joins into nonsense");

        let mut target = a_target("web-prod");
        let server = Server {
            name: "prod".into(),
            label: None,
            url: "https://api.example.com".into(),
            host: None,
            port: 22,
            accept_invalid_certs: false,
            shell: None,
            credential: None,
        };
        assert_eq!(target.address(&server, None), "https://api.example.com", "the server's, when it names none");
        let stand: crate::described::Stand = serde_json::from_str(r#"{"port": 8100, "restart": "up", "health": "/up"}"#).unwrap();
        assert_eq!(
            target.address(&server, Some(&stand)),
            "http://api.example.com:8100",
            "the stand's, when its app describes one"
        );
        assert_eq!(target.health_check(Some(&stand)).unwrap().probe, Probe::Url("/up".into()));
        target.url = Some("https://admin.example.com".into());
        assert_eq!(
            target.address(&server, Some(&stand)),
            "https://admin.example.com",
            "an address chosen by hand stays"
        );
        target.health = Some(HealthCheck {
            probe: Probe::Command("true".into()),
            wait: None,
        });
        assert_eq!(
            target.health_check(Some(&stand)).unwrap().probe,
            Probe::Command("true".into()),
            "and so does a check"
        );
    }

    /// The generated name joins two names the user already chose - that is what
    /// separates it from inventing one, and what lets the schema-3 migration
    /// name targets at all (ADR 0013).
    #[test]
    fn a_generated_target_name_joins_the_parts() {
        assert_eq!(target_name("web", "prod"), "web-prod");
        assert_eq!(unique_target_name("web", "prod", &[]), "web-prod");
    }

    /// Two four-tuples can collide on the pair. Overwriting either would drop a
    /// deploy target on the floor, so the second one gets an ugly name instead.
    #[test]
    fn a_colliding_target_name_gains_a_suffix() {
        let taken = vec![a_target("web-prod")];
        assert_eq!(unique_target_name("web", "prod", &taken), "web-prod-2");
        let taken = vec![a_target("web-prod"), a_target("web-prod-2")];
        assert_eq!(unique_target_name("web", "prod", &taken), "web-prod-3");
        // A different pair is untouched by either of them.
        assert_eq!(unique_target_name("api", "prod", &taken), "api-prod");
    }

    /// Generated names have to survive `validate_name`, or the migration would
    /// write a catalog that `build add` refuses to touch afterwards.
    #[test]
    fn generated_names_are_valid_names() {
        assert!(validate_name(&target_name("my-app", "staging")).is_ok());
        assert!(validate_name(&unique_target_name("web", "prod", &[a_target("web-prod")])).is_ok());
    }

    /// `use -` goes back one switch, and a repeated `use` of the same server
    /// is not a switch.
    #[test]
    fn binding_remembers_the_server_before() {
        let mut state = State::default();
        state.bind("web", "dev");
        assert!(state.previous.is_empty(), "the first binding has nothing before it");
        state.bind("web", "prod");
        assert_eq!(state.previous.get("web").map(String::as_str), Some("dev"));
        state.bind("web", "prod");
        assert_eq!(
            state.previous.get("web").map(String::as_str),
            Some("dev"),
            "the same server again is not a switch"
        );
    }

    /// Removing a server unbinds what pointed at it, now or before; removing
    /// an app takes it out of every part of the state.
    #[test]
    fn removed_entities_leave_the_state() {
        let mut state = State::default();
        state.bind("web", "dev");
        state.bind("web", "prod");
        state.bind("api", "prod");
        state.bind("admin", "dev");
        state.last = Some("web".into());
        assert_eq!(state.forget_server("prod"), vec!["api".to_string(), "web".to_string()]);
        assert_eq!(state.bindings.get("admin").map(String::as_str), Some("dev"));
        assert!(!state.bindings.contains_key("web"));
        assert_eq!(
            state.previous.get("web").map(String::as_str),
            Some("dev"),
            "a previous server that exists stays"
        );
        state.forget_server("dev");
        assert!(state.previous.is_empty());
        state.bind("web", "stage");
        state.route("web", "/api", "qa");
        state.forget_app("web");
        assert_eq!(state, State::default());
    }

    /// A path set apart goes to its own server with all that is beneath it,
    /// and the closest one wins; the rest goes where the app does.
    #[test]
    fn a_path_set_apart_goes_its_own_way() {
        let mut state = State::default();
        state.route("web", "/api/payments", "prod");
        assert_eq!(state.server_for("web", "/api/payments"), Some("prod"));
        assert_eq!(state.server_for("web", "/api/users"), None, "the rest is not bound yet");
        state.bind("web", "staging");
        state.route("web", "/api/payments/refunds", "qa");
        for (path, server) in [
            ("/api/payments/12", "prod"),
            ("/api/payments/refunds/7", "qa"),
            ("/api/payments-old", "staging"),
            ("/api", "staging"),
            ("/", "staging"),
        ] {
            assert_eq!(state.server_for("web", path), Some(server), "{path}");
            assert_eq!(state.server_for("api", path), None, "another app has nothing to do with it");
        }
        assert_eq!(
            state.in_use().into_iter().collect::<Vec<_>>(),
            [("web", "prod"), ("web", "qa"), ("web", "staging")]
        );
        assert!(state.forget_server("prod").is_empty(), "the app is not unbound with it");
        assert_eq!(state.server_for("web", "/api/payments/12"), Some("staging"));
        assert_eq!(state.unroute("web", "/api/payments/refunds").as_deref(), Some("qa"));
        assert_eq!(state.unroute("web", "/api/payments/refunds"), None);
        assert!(state.routes.is_empty(), "nothing is left of an app with no path set apart");
    }

    /// The fields `use -` added are optional on disk, so a state file written
    /// before them reads as it was.
    #[test]
    fn an_older_state_file_still_reads() {
        let state: State = serde_json::from_str(r#"{"bindings":{"web":"prod"}}"#).unwrap();
        assert_eq!(state.bindings.get("web").map(String::as_str), Some("prod"));
        assert!(state.previous.is_empty() && state.last.is_none());
        assert_eq!(serde_json::to_string(&state).unwrap(), r#"{"bindings":{"web":"prod"}}"#);
    }

    /// A column of auth kinds lines up: Display pads, `write_str` would not.
    #[test]
    fn auth_kinds_fill_their_column() {
        assert_eq!(format!("{:8}|", Auth::Key), "key     |");
    }

    #[test]
    fn auth_kinds_round_trip() {
        assert_eq!("password".parse::<Auth>().unwrap(), Auth::Password);
        assert_eq!("key".parse::<Auth>().unwrap(), Auth::Key);
        assert_eq!("agent".parse::<Auth>().unwrap(), Auth::Agent);
        assert_eq!(Auth::Key.to_string(), "key");
        assert_eq!(Auth::Agent.to_string(), "agent");
        // The round trip is what the catalog on disk relies on: `as_str` is
        // what gets written, `from_str` is what reads it back.
        for auth in [Auth::Password, Auth::Key, Auth::Agent] {
            assert_eq!(auth.as_str().parse::<Auth>().unwrap(), auth);
        }
        assert!("smartcard".parse::<Auth>().is_err());
    }

    #[test]
    fn remote_paths_must_be_absolute() {
        assert!(validate_remote_path("/var/www/myapp").is_ok());
        assert!(validate_remote_path("/srv/app with spaces").is_ok());
        assert!(validate_remote_path("").is_err());
        assert!(validate_remote_path("   ").is_err());
        assert!(validate_remote_path("var/www/myapp").is_err(), "relative paths are not a server directory");
        assert!(validate_remote_path("inetpub\\myapp").is_err(), "relative is relative on Windows too");
    }

    /// A Windows server's directories are drive-letter paths. Refusing them
    /// outright - as every release before v0.7.0 did - meant turnout could not
    /// be told where to deploy on Windows at all.
    #[test]
    fn windows_server_directories_are_accepted() {
        assert!(validate_remote_path("C:\\inetpub\\wwwroot\\myapp").is_ok());
        assert!(validate_remote_path("D:/sites/myapp").is_ok());
        assert!(validate_remote_path("C:\\sites\\my app").is_ok(), "spaces are ordinary in Windows paths");
        assert!(
            validate_remote_path("\\\\fileserver\\share\\myapp").is_ok(),
            "a UNC share is a real destination"
        );
    }

    /// A deploy owns its directory: `--clear` and every restore empty it. On
    /// a filesystem root that was `find '/' -mindepth 1 -exec rm -rf {} +`,
    /// so a root is refused however it is spelled.
    #[test]
    fn a_filesystem_root_is_not_a_deploy_directory() {
        for root in [
            "/",
            "//",
            "///",
            "/.",
            "/var/..",
            "/var/www/../..",
            "C:\\",
            "C:/",
            "c:\\.",
            "D:\\sites\\..",
            "\\\\fileserver\\share",
            "\\\\fileserver\\share\\",
            "\\\\fileserver\\share\\site\\..",
        ] {
            let refused = validate_remote_path(root).expect_err(root).to_string();
            assert!(refused.contains("root of the server's filesystem"), "{root}: {refused}");
        }
        // One level down is a directory a deploy can own: `/app` in a
        // container, `C:\site` on a Windows box.
        for directory in ["/app", "/srv", "/var/www/..", "C:\\site", "D:/sites", "\\\\fileserver\\share\\site"] {
            assert!(validate_remote_path(directory).is_ok(), "{directory}");
        }
        assert!(refuse_filesystem_root("/var/www/myapp").is_ok());
        assert!(refuse_filesystem_root("/").is_err(), "a catalog holding one is stopped where it is read");
    }

    /// The doubled slash is the escape hatch the error message suggests, so a
    /// path typed that way must end up stored the same as any other.
    #[test]
    fn remote_paths_drop_the_escaping_slash() {
        assert_eq!(normalize_remote_path("//var/www/myapp"), "/var/www/myapp");
        assert_eq!(normalize_remote_path("/var/www/myapp"), "/var/www/myapp");
        assert_eq!(normalize_remote_path("  /srv/app  "), "/srv/app");
        // Three or more leading slashes are not the Git Bash idiom; left alone.
        assert_eq!(normalize_remote_path("///odd"), "///odd");
        // A UNC share opens with backslashes, and both of them are load-bearing.
        assert_eq!(normalize_remote_path("\\\\fileserver\\share"), "\\\\fileserver\\share");
    }

    /// The exact shape Git Bash produces from `/var/www/myapp`. The tell is the
    /// MSYS root spliced in front, which is what separates this from a genuine
    /// Windows server path.
    #[test]
    fn a_git_bash_rewrite_is_caught_and_explained() {
        let mangled = validate_remote_path("C:/Program Files/Git/var/www/myapp").unwrap_err().to_string();
        assert!(mangled.contains("MSYS_NO_PATHCONV"), "the error must say how to get past it: {mangled}");
        assert!(mangled.contains("rewrote '/var/www/myapp'"), "it must name the path the user meant: {mangled}");
        assert!(mangled.contains("(//var/www/myapp)"), "and how to type it: {mangled}");
        // What the message says to do when the directory is the one meant.
        assert!(validate_remote_path("C:\\Program Files\\Git\\var\\www\\myapp").is_ok());
        assert!(validate_remote_path("C:/msys64/var/www/myapp").is_err());
    }

    /// A command's words are rewritten one by one: a path of its own, and one
    /// behind an option's `=`. A word Git Bash left alone is left alone here.
    #[test]
    fn a_rewrite_in_a_command_is_found() {
        let found = |words: &[&str]| {
            let words: Vec<String> = words.iter().map(|word| word.to_string()).collect();
            rewritten_in_command(&words).map(|(became, typed)| (became.to_string(), typed))
        };
        assert_eq!(
            found(&["cat", "C:/Program Files/Git/etc/hosts"]),
            Some(("C:/Program Files/Git/etc/hosts".into(), "/etc/hosts".into()))
        );
        assert_eq!(
            found(&["app", "--config=C:/Program Files/Git/etc/app.toml"]),
            Some(("C:/Program Files/Git/etc/app.toml".into(), "/etc/app.toml".into()))
        );
        assert_eq!(found(&["ls", "C:/Program Files/Git/"]).map(|(_, typed)| typed), Some("/".into()));
        for fine in [
            &["cat /etc/hosts"][..],
            &["ls", "//etc"],
            &["echo", "C:\\Program Files\\Git\\bin", "\u{43f}\u{443}\u{442}\u{44c}"],
        ] {
            assert_eq!(found(fine), None, "{fine:?}");
        }
    }

    /// The rewrite check keys on the MSYS root, so a Windows directory that
    /// merely mentions git is a normal destination.
    #[test]
    fn a_windows_path_that_mentions_git_is_not_a_rewrite() {
        assert!(validate_remote_path("C:\\sites\\gitlab-runner").is_ok());
        assert!(validate_remote_path("D:\\git-repos\\myapp").is_ok());
    }
}
