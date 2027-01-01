//! `turnout doctor --server NAME`: what would stop a deploy, found before it.
//!
//! A deploy that fails tells you where it failed - after the build, after
//! the connection, sometimes after half the files went up. Most of the
//! reasons were there before it started: sshd is not answering, the password
//! was never stored, the deploy directory belongs to root, the disk is full,
//! the restart needs a sudo password nobody is there to type, the web server
//! itself is down. Each of those is a question the server answers in a
//! second, so the doctor asks them all, as the account each target signs in
//! with, and names the step the first problem would stop a deploy at.
//!
//! Nothing on the server changes. The one write is a probe file created and
//! deleted in the deploy directory - the only honest way to know a directory
//! is writable is to write to it, since permissions, ACLs and read-only mounts
//! each have a say. A directory that does not exist yet is not created; its
//! nearest existing parent is asked instead, since that is where a deploy
//! would create it.

use std::collections::BTreeMap;
use std::net::ToSocketAddrs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};

use crate::commands::doctor::CheckView;
use crate::envset::{FileDiff, FileState};
use crate::health::Health;
use crate::model::{App, Auth, Credential, Server};
use crate::shell::Dialect;
use crate::ssh::Session;
use crate::{pick, progress, remote, store};

const SERVER: &str = "server";
const PATHS: &str = "paths";
const WEB: &str = "web";

/// How long the TCP probe of sshd waits.
const REACH_TIMEOUT: Duration = Duration::from_secs(5);

/// Below this much free space a deploy is a gamble even when the last build
/// fits: logs and backups grow beside it.
const LOW_SPACE: u64 = 1024 * 1024 * 1024;

/// The deploy steps, in the order a deploy takes them; what a check guards.
const STEPS: [(&str, &[&str]); 5] = [
    ("start", &["artifacts", "credential", "variables"]),
    ("connect", &["sshd", "sign_in"]),
    ("before", &["before"]),
    ("upload", &["writable", "disk"]),
    ("restart", &["restart"]),
];

/// The server `--server` names, or the one picked when it names none.
pub fn resolve(name: Option<String>) -> Result<Server> {
    let servers = store::load_servers()?;
    let name = match name {
        Some(name) => name,
        None => {
            pick::ensure_interactive("name the server: turnout doctor --server NAME")?;
            pick::server(&servers, "Server to check")?
        }
    };
    servers
        .into_iter()
        .find(|server| server.name == name)
        .ok_or_else(|| anyhow!("no server named '{name}' - see `turnout server list`"))
}

/// The step a deploy would stop at: the earliest one a failed check guards.
pub fn stops_at(checks: &[CheckView]) -> Option<&'static str> {
    let failed: Vec<&str> = checks
        .iter()
        .filter(|check| check.state == crate::commands::doctor::State::Fail)
        .map(|check| check.check)
        .collect();
    STEPS
        .iter()
        .find(|(_, guarded)| guarded.iter().any(|check| failed.contains(check)))
        .map(|(step, _)| *step)
}

/// One way into the server, and the deploy directories reached through it.
struct Login {
    credential: Credential,
    /// Path name -> the path, for the targets that sign in with this credential.
    paths: BTreeMap<String, (crate::model::Path, Option<App>)>,
    /// The env files the targets among them write.
    env_files: Vec<EnvFile>,
}

/// The env file a target writes, and what it would write now.
struct EnvFile {
    target: crate::model::Target,
    file: String,
    text: String,
}

/// Every check of one server.
pub fn checks(server: &Server) -> Result<Vec<CheckView>> {
    let name = Some(server.name.as_str());
    let apps = store::load_apps()?;
    let credentials = store::load_credentials()?;
    let paths = store::load_paths()?;
    let mut checks = Vec::new();

    let logins = logins(server, &apps, &credentials, &paths, &mut checks);
    // The web server is asked while SSH is busy: they do not depend on each other.
    let web = std::thread::scope(|scope| {
        let web = scope.spawn(|| crate::health::probe_one(server));
        let host = server.ssh_host();
        match reach(&host, server.port) {
            Ok(took) => {
                checks.push(CheckView::ok(
                    SERVER,
                    "sshd",
                    name,
                    format!("sshd answers on {host}:{} in {} ms", server.port, took.as_millis()),
                ));
                for login in &logins {
                    checks.extend(through(server, login));
                }
            }
            Err(why) => checks.push(
                CheckView::fail(SERVER, "sshd", name, why).fix("start sshd there, or check the host and port: turnout server edit NAME --host HOST:PORT"),
            ),
        }
        web.join().unwrap_or(Health::Unreachable)
    });
    checks.push(web_check(server, web));
    Ok(checks)
}

/// The credentials to sign in with: each target's on this server, or the
/// server's own when no target goes there. Problems with them are checks.
fn logins(server: &Server, apps: &[App], credentials: &[Credential], paths: &[crate::model::Path], checks: &mut Vec<CheckView>) -> Vec<Login> {
    let mut logins: BTreeMap<String, Login> = BTreeMap::new();
    let find = |name: &str| credentials.iter().find(|c| c.name == name).cloned();
    let sets = store::load_env().unwrap_or_default();
    let mut asked = std::collections::BTreeSet::new();
    for target in store::load_targets().unwrap_or_default().into_iter().filter(|t| t.server == server.name) {
        let Some(credential) = find(&target.credential) else {
            checks.push(
                CheckView::fail(
                    SERVER,
                    "credential",
                    Some(&target.name),
                    format!("signs in as '{}', which is not in the catalog", target.credential),
                )
                .fix(format!("turnout target edit {} --credential NAME", target.name)),
            );
            continue;
        };
        let Some(path) = paths.iter().find(|p| p.name == target.path).cloned() else {
            checks.push(
                CheckView::fail(
                    SERVER,
                    "credential",
                    Some(&target.name),
                    format!("writes to path '{}', which is not in the catalog", target.path),
                )
                .fix(format!("turnout target edit {} --path NAME", target.name)),
            );
            continue;
        };
        let app = apps.iter().find(|a| a.name == target.app).cloned();
        if let Some(app) = &app
            && app.dist_dir.is_none()
        {
            checks.push(
                CheckView::fail(
                    SERVER,
                    "artifacts",
                    Some(&target.name),
                    format!("'{}' names no build directory - a deploy has nothing to send", app.name),
                )
                .fix(format!("turnout app edit {} --dist DIR", app.name)),
            );
        }
        // A value the keyring lost stops a deploy before it connects; one
        // that is all there is only worth a line in the local checklist.
        let set = sets.iter().find(|set| set.app == target.app && set.server == server.name);
        if let Some(set) = set.filter(|set| asked.insert(set.app.clone()))
            && let Some(check) = crate::commands::doctor::variables_check(set)
            && check.state == crate::commands::doctor::State::Fail
        {
            checks.push(check.under(SERVER));
        }
        // Nobody is asked for a vault's password by a check: with the vault
        // locked, what the file would hold is not known, and that is said.
        let env_file = target.env_file.as_deref().and_then(|file| {
            let values = crate::envset::values_with(&target.app, &server.name, crate::with::Asking::Never);
            let elsewhere = set.is_some_and(|set| set.variables.iter().any(|variable| variable.from.is_some()));
            match values {
                Ok(values) => Some(EnvFile {
                    file: crate::model::stand_file(&path.dir, file),
                    text: crate::envset::render(&values),
                    target: target.clone(),
                }),
                Err(_) if elsewhere => {
                    checks.push(
                        CheckView::warn(
                            PATHS,
                            "stand_env",
                            Some(&target.name),
                            format!("{file} is not compared: some of its variables come from sefy, which did not hand them over without asking"),
                        )
                        .fix("sefy agent"),
                    );
                    None
                }
                Err(_) => None,
            }
        });
        let login = logins.entry(credential.name.clone()).or_insert_with(|| Login {
            credential,
            paths: BTreeMap::new(),
            env_files: Vec::new(),
        });
        login.paths.insert(path.name.clone(), (path, app));
        login.env_files.extend(env_file);
    }
    if logins.is_empty() {
        match server.credential.as_deref().map(|name| (name, find(name))) {
            Some((_, Some(credential))) => {
                logins.insert(
                    credential.name.clone(),
                    Login {
                        credential,
                        paths: BTreeMap::new(),
                        env_files: Vec::new(),
                    },
                );
            }
            Some((missing, None)) => checks.push(
                CheckView::fail(
                    SERVER,
                    "credential",
                    Some(&server.name),
                    format!("logs in as '{missing}', which is not in the catalog"),
                )
                .fix(format!("turnout server edit {} --credential NAME", server.name)),
            ),
            None => checks.push(
                CheckView::fail(
                    SERVER,
                    "credential",
                    Some(&server.name),
                    "has no credential and no target - there is nobody to sign in as",
                )
                .fix(format!("turnout server edit {} --credential NAME, or turnout deploy-setup", server.name)),
            ),
        }
    }
    logins.into_values().collect()
}

/// Whether anything answers on the SSH port, and how fast.
fn reach(host: &str, port: u16) -> std::result::Result<Duration, String> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|_| format!("{host} does not resolve - the name is wrong, or the VPN is off"))?
        .collect();
    let started = Instant::now();
    for address in &addresses {
        if std::net::TcpStream::connect_timeout(address, REACH_TIMEOUT).is_ok() {
            return Ok(started.elapsed());
        }
    }
    Err(format!(
        "nothing answers on {host}:{port} within {}s - sshd is down, or a firewall is in the way",
        REACH_TIMEOUT.as_secs()
    ))
}

/// Everything asked as one credential: the sign-in, the shell, tar, and each
/// deploy directory it writes to.
fn through(server: &Server, login: &Login) -> Vec<CheckView> {
    let credential = &login.credential;
    let who = Some(credential.name.as_str());
    let mut checks = Vec::new();
    let session = match Session::connect(server, credential) {
        Ok(session) => session,
        Err(err) => {
            let fix = match credential.auth {
                // The server was never asked about the credential: it was
                // refused for presenting another host key.
                _ if crate::ssh::is_host_key_refusal(&err) => format!("check the key, then: turnout server trust {}", server.name),
                Auth::Password => format!("turnout pass set {} - or set up a key: turnout key setup {}", credential.name, server.name),
                Auth::Key => format!("turnout key setup {} --credential {}", server.name, credential.name),
                Auth::Agent => "add the key to the agent: ssh-add".to_string(),
            };
            checks.push(CheckView::fail(SERVER, "sign_in", who, format!("{}@ cannot sign in: {err:#}", credential.user)).fix(fix));
            return checks;
        }
    };
    // Asked again rather than remembered: an administrator who changed
    // sshd's DefaultShell since is the one thing no other command would find.
    let dialect = remote::ask_dialect(&session, server).unwrap_or_else(|| remote::dialect(&session, server));
    let how = match credential.auth {
        Auth::Password => "password".to_string(),
        Auth::Key => format!("key {}", credential.key.as_deref().unwrap_or_default()),
        Auth::Agent => "the SSH agent".to_string(),
    };
    let shell = match dialect {
        Dialect::Posix => "sh",
        Dialect::Windows => "cmd.exe",
        Dialect::PowerShell => "PowerShell",
    };
    checks.push(CheckView::ok(
        SERVER,
        "sign_in",
        who,
        format!("{}@ signs in with {how} · shell: {shell}", credential.user),
    ));
    match remote::exec(&session, "tar --version") {
        Ok(version) => checks.push(CheckView::ok(
            SERVER,
            "tar",
            who,
            format!("tar · {}", version.lines().next().unwrap_or_default().trim()),
        )),
        Err(_) => checks.push(CheckView::warn(
            SERVER,
            "tar",
            who,
            "no tar answers - a deploy sends the files one by one, which is slower",
        )),
    }
    for (path, app) in login.paths.values() {
        checks.extend(path_checks(&session, dialect, &credential.user, path, app.as_ref()));
    }
    checks.extend(login.env_files.iter().map(|env| env_file_check(env, &session)));
    checks
}

/// The env file on the stand against what turnout would write: what somebody
/// edited there by hand goes with the next deploy, and what was changed here
/// is not there until then.
fn env_file_check(env: &EnvFile, session: &Session) -> CheckView {
    let EnvFile { target, file, text } = env;
    let name = Some(target.name.as_str());
    let diff = session.read_text(file).and_then(|theirs| FileDiff::new(file, text, theirs.as_deref()));
    match diff {
        Ok(diff) => match diff.state {
            FileState::Same => CheckView::ok(PATHS, "stand_env", name, format!("{file} says what `turnout env` has")),
            FileState::Missing => CheckView::info(PATHS, "stand_env", name, format!("{file} is not there yet - a deploy writes it")),
            FileState::Differs => CheckView::warn(
                PATHS,
                "stand_env",
                name,
                format!("{file} is not what `turnout env` has - a deploy would {}", diff.changes()),
            )
            .fix(format!(
                "turnout deploy {} - or, to keep what is there: turnout env set NAME --app {} --server {}",
                target.name, target.app, target.server
            )),
        },
        Err(err) => CheckView::warn(PATHS, "stand_env", name, format!("{err:#}")),
    }
}

/// What the server says about one deploy directory.
#[derive(Debug, Default, PartialEq, Eq)]
struct Probed {
    /// The directory itself, or its nearest existing parent.
    dir: String,
    exists: bool,
    writable: bool,
    owner: Option<String>,
    /// Kibibytes free on its file system.
    free_kib: Option<u64>,
    user: Option<String>,
}

/// Read the `key=value` lines the probe script prints.
fn read_probe(output: &str) -> Probed {
    let mut probed = Probed::default();
    for line in output.lines() {
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        let value = value.trim();
        match key {
            "dir" => probed.dir = value.to_string(),
            "exists" => probed.exists = value == "yes",
            "writable" => probed.writable = value == "yes",
            "owner" if !value.is_empty() => probed.owner = Some(value.to_string()),
            "free" => probed.free_kib = value.parse().ok(),
            "user" if !value.is_empty() => probed.user = Some(value.to_string()),
            _ => {}
        }
    }
    probed
}

/// The probe of one directory, as one command in the server's dialect.
///
/// POSIX runs it under `sh` explicitly: the login shell may be fish or
/// something else that does not read `while ... do ... done`. Windows runs it
/// in PowerShell, handed over encoded - `cmd.exe` has no quoting that would
/// carry a script through intact, and base64 has nothing to quote.
fn probe_command(dialect: Dialect, dir: &str) -> String {
    match dialect {
        Dialect::Posix => {
            let target = dialect.quote(dir);
            let script = format!(
                "d={target}; while [ ! -d \"$d\" ]; do p=$(dirname \"$d\"); [ \"$p\" = \"$d\" ] && break; d=$p; done; \
                 echo \"dir=$d\"; if [ -d {target} ]; then echo exists=yes; else echo exists=no; fi; \
                 f=\"$d/.turnout-doctor-$$\"; if ( : > \"$f\" ) 2>/dev/null; then rm -f \"$f\"; echo writable=yes; else echo writable=no; fi; \
                 echo \"owner=$(ls -ld \"$d\" | awk '{{print $3}}')\"; \
                 echo \"free=$(df -Pk \"$d\" | awk 'NR==2 {{print $4}}')\"; \
                 echo \"user=$(id -un)\""
            );
            format!("sh -c {}", dialect.quote(&script))
        }
        Dialect::Windows | Dialect::PowerShell => {
            let target = crate::shell::powershell_literal(dir);
            let script = format!(
                "$target = {target}\n\
                 $d = $target\n\
                 while ($d -and -not (Test-Path -LiteralPath $d -PathType Container)) {{ $d = Split-Path -Parent $d }}\n\
                 'dir=' + $d\n\
                 if (Test-Path -LiteralPath $target -PathType Container) {{ 'exists=yes' }} else {{ 'exists=no' }}\n\
                 $f = Join-Path $d ('.turnout-doctor-' + $PID)\n\
                 try {{ [IO.File]::WriteAllText($f, ''); Remove-Item -LiteralPath $f -Force; 'writable=yes' }} catch {{ 'writable=no' }}\n\
                 try {{ 'owner=' + (Get-Acl -LiteralPath $d).Owner }} catch {{ }}\n\
                 try {{ 'free=' + [math]::Floor((New-Object IO.DriveInfo ([IO.Path]::GetPathRoot($d))).AvailableFreeSpace / 1024) }} catch {{ }}\n\
                 'user=' + [Environment]::UserName\n"
            );
            crate::shell::powershell(&script)
        }
    }
}

fn path_checks(session: &Session, dialect: Dialect, user: &str, path: &crate::model::Path, app: Option<&App>) -> Vec<CheckView> {
    let subject = Some(path.name.as_str());
    let mut checks = Vec::new();
    if let Err(reason) = dialect.reject_unquotable(&path.dir) {
        checks.push(CheckView::fail(PATHS, "writable", subject, reason).fix(format!("turnout path edit {} --dir DIR", path.name)));
        return checks;
    }
    let probed = match remote::exec(session, &probe_command(dialect, &path.dir)) {
        Ok(output) => read_probe(&output),
        Err(err) => {
            checks.push(CheckView::warn(
                PATHS,
                "writable",
                subject,
                format!("{} could not be asked about: {err:#}", path.dir),
            ));
            return checks;
        }
    };
    let user = probed.user.clone().unwrap_or_else(|| user.to_string());
    let owner = probed.owner.as_deref().map(|owner| format!(", owned by {owner}")).unwrap_or_default();
    checks.push(match (probed.exists, probed.writable) {
        (true, true) => CheckView::ok(PATHS, "writable", subject, format!("{} is writable for {user}", path.dir)),
        (false, true) => CheckView::ok(
            PATHS,
            "writable",
            subject,
            format!("{} is not there yet - a deploy creates it under {}, writable for {user}", path.dir, probed.dir),
        ),
        (true, false) => {
            CheckView::fail(PATHS, "writable", subject, format!("{} is not writable for {user}{owner}", path.dir)).fix(grant(dialect, &path.dir, &user))
        }
        (false, false) => CheckView::fail(
            PATHS,
            "writable",
            subject,
            format!(
                "{} is not there, and {} is not writable for {user}{owner} - a deploy cannot create it",
                path.dir, probed.dir
            ),
        )
        .fix(create(dialect, &path.dir, &user)),
    });
    checks.push(disk_check(path, &probed, app));
    for (check, command) in [("before", &path.before), ("restart", &path.restart), ("restore-data", &path.restore_data)] {
        if let Some(command) = command {
            let command = PathCommand { path, check, command };
            checks.push(command_check(session, dialect, &command, &user, probed.exists));
        }
    }
    checks
}

/// A command a path runs on its server, and the word for it: the check's name
/// and the flag of `turnout path edit` that changes it.
struct PathCommand<'a> {
    path: &'a crate::model::Path,
    check: &'static str,
    command: &'a str,
}

impl PathCommand<'_> {
    /// `restart `systemctl restart site``
    fn named(&self) -> String {
        format!("{} `{}`", self.check, self.command)
    }

    fn view(&self, make: fn(&'static str, &'static str, Option<&str>, String) -> CheckView, said: &str) -> CheckView {
        make(PATHS, self.check, Some(&self.path.name), format!("{} {said}", self.named()))
    }

    /// The command that changes it.
    fn edit(&self) -> String {
        format!("turnout path edit {} --{} CMD", self.path.name, self.check)
    }
}

/// The command that gives `user` the right to write into `dir`.
fn grant(dialect: Dialect, dir: &str, user: &str) -> String {
    match dialect {
        Dialect::Posix => format!("sudo chown -R {user} {}", dialect.quote(dir)),
        // Quoted for PowerShell's sake, which would run what is in brackets.
        Dialect::Windows | Dialect::PowerShell => format!("icacls \"{dir}\" /grant \"{user}:(OI)(CI)M\""),
    }
}

/// The command that creates `dir` for `user`.
fn create(dialect: Dialect, dir: &str, user: &str) -> String {
    match dialect {
        Dialect::Posix => format!("sudo mkdir -p {0} && sudo chown {user} {0}", dialect.quote(dir)),
        Dialect::Windows => format!("mkdir \"{dir}\" && {}", grant(dialect, dir, user)),
        Dialect::PowerShell => format!("mkdir \"{dir}\"; {}", grant(dialect, dir, user)),
    }
}

/// Free space where the deploy lands, against what it brings: the archive
/// and the files unpacked from it sit there side by side for a moment.
fn disk_check(path: &crate::model::Path, probed: &Probed, app: Option<&App>) -> CheckView {
    let subject = Some(path.name.as_str());
    let Some(free_kib) = probed.free_kib else {
        return CheckView::warn(PATHS, "disk", subject, format!("the free space at {} could not be read", probed.dir));
    };
    let free = free_kib.saturating_mul(1024);
    let built = app.and_then(|app| Some((app, app.dist_dir.as_deref()?))).and_then(|(app, dist)| {
        let dir = Path::new(&app.path).join(dist);
        dir.is_dir().then(|| size_of_dir(&dir))
    });
    let need = built.map(|size| size.saturating_mul(2));
    let last = built
        .map(|size| format!(" (the last build is {})", progress::human_bytes(size)))
        .unwrap_or_default();
    match need {
        Some(need) if free < need => CheckView::fail(
            PATHS,
            "disk",
            subject,
            format!(
                "{} free at {} - a deploy needs about {}{last}",
                progress::human_bytes(free),
                probed.dir,
                progress::human_bytes(need)
            ),
        )
        .fix("free space on the server: old backups sit beside the deploy directory, in .backups"),
        _ if free < LOW_SPACE => CheckView::warn(
            PATHS,
            "disk",
            subject,
            format!("only {} free at {}{last}", progress::human_bytes(free), probed.dir),
        )
        .fix("free space on the server: old backups sit beside the deploy directory, in .backups"),
        _ => CheckView::ok(PATHS, "disk", subject, format!("{} free{last}", progress::human_bytes(free))),
    }
}

/// The bytes of every file under `dir`.
fn size_of_dir(dir: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(_) => total += entry.metadata().map(|meta| meta.len()).unwrap_or(0),
                Err(_) => {}
            }
        }
    }
    total
}

/// `cmd.exe` commands that are no program on disk, and so are never found by `where`.
const CMD_BUILTINS: [&str; 22] = [
    "call", "cd", "chdir", "cls", "copy", "del", "dir", "echo", "erase", "exit", "for", "if", "md", "mkdir", "move", "popd", "pushd", "rd", "ren", "rmdir",
    "set", "start",
];

/// Whether a command of the path can run as turnout runs it: unattended, as
/// this account, in the deploy directory.
fn command_check(session: &Session, dialect: Dialect, line: &PathCommand, user: &str, dir_exists: bool) -> CheckView {
    if dialect == Dialect::PowerShell {
        return powershell_command_check(session, line, user, dir_exists);
    }
    let (sudo, programs) = programs_of(dialect, line.command);
    if sudo && dialect == Dialect::Posix {
        let requests = sudo_requests(line.command);
        // A probe that could not run at all answers nothing, which reads as
        // "could not tell" - a warning, not a verdict.
        let reply = remote::exec(session, &sudo_probe(&requests)).unwrap_or_default();
        let rule = format!("allow it without a password for {user}: a NOPASSWD rule in sudoers");
        match sudo_verdict(&read_sudo_probe(&reply), &requests) {
            Sudo::Free => {}
            Sudo::Password => {
                let said = format!("- sudo asks {user} for a password, and a deploy has nobody to type it");
                return line.view(CheckView::fail, &said).fix(rule);
            }
            Sudo::Refused(command) => {
                return line.view(CheckView::fail, &format!("- sudo does not let {user} run `{command}`")).fix(rule);
            }
            Sudo::Unproven(command) => {
                let said = format!(
                    "- sudo lets {user} run `{command}`, and no rule `sudo -l` shows says it runs without a password; if it asks for one, the deploy fails"
                );
                return line.view(CheckView::warn, &said).fix(rule);
            }
        }
    }
    if programs.is_empty() {
        return line.view(CheckView::ok, "- shell built-ins only");
    }
    if !dir_exists {
        return asked_later(line);
    }
    let missing: Vec<&str> = programs
        .iter()
        .filter(|program| {
            let lookup = match dialect {
                Dialect::Posix => format!("sh -c {}", dialect.quote(&format!("command -v {}", dialect.quote(program)))),
                Dialect::Windows | Dialect::PowerShell => format!("where {}", dialect.quote(program)),
            };
            remote::exec(session, &dialect.run_in(&line.path.dir, &lookup)).is_err()
        })
        .map(String::as_str)
        .collect();
    if missing.is_empty() {
        let there = if programs.len() == 1 { "is there" } else { "are there" };
        return line.view(CheckView::ok, &format!("- {} {there}", programs.join(", ")));
    }
    not_found(line, &missing, user)
}

/// [`command_check`] on a server that answers with PowerShell, by PowerShell
/// itself: it reads the command as it will at the deploy, and says of each
/// name in it whether it knows it - a program, a cmdlet, or a function of the
/// account's profile. A command written for `cmd.exe` is mostly caught by the
/// reading alone: Windows PowerShell has no `&&`.
fn powershell_command_check(session: &Session, line: &PathCommand, user: &str, dir_exists: bool) -> CheckView {
    let script = format!(
        "try {{ [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false }} catch {{ }}\n\
         $errors = $null\n\
         $read = [Management.Automation.Language.Parser]::ParseInput({}, [ref]$null, [ref]$errors)\n\
         foreach ($e in $errors) {{ 'error=' + $e.Message }}\n\
         $names = $read.FindAll({{ $args[0] -is [Management.Automation.Language.CommandAst] }}, $true) | ForEach-Object {{ $_.GetCommandName() }} | Where-Object {{ $_ }} | Select-Object -Unique\n\
         foreach ($n in $names) {{ if (Get-Command -Name ([Management.Automation.WildcardPattern]::Escape($n)) -ErrorAction SilentlyContinue) {{ 'there=' + $n }} else {{ 'missing=' + $n }} }}\n\
         exit 0",
        crate::shell::powershell_literal(line.command)
    );
    let dir = if dir_exists { line.path.dir.as_str() } else { "." };
    let reply = match remote::exec(session, &Dialect::PowerShell.run_in(dir, &script)) {
        Ok(reply) => reply,
        Err(err) => return line.view(CheckView::warn, &format!("could not be asked about: {err:#}")),
    };
    let said = |key: &str| -> Vec<&str> { reply.lines().filter_map(|line| line.trim().strip_prefix(key)).collect() };
    if let Some(error) = said("error=").first() {
        return line
            .view(CheckView::fail, &format!("- PowerShell does not read it: {error}"))
            .fix(format!("write it for PowerShell, which answers SSH there: {}", line.edit()));
    }
    let (there, missing) = (said("there="), said("missing="));
    match (missing.is_empty(), dir_exists) {
        (true, _) => {}
        (false, true) => return not_found(line, &missing, user),
        (false, false) => return asked_later(line),
    }
    let found = match there.len() {
        0 => "runs no program".to_string(),
        1 => format!("{} is there", there[0]),
        _ => format!("{} are there", there.join(", ")),
    };
    line.view(CheckView::ok, &format!("- {found}"))
}

/// A command that names something no directory has yet to be looked for in.
fn asked_later(line: &PathCommand) -> CheckView {
    let said = format!("runs in {}, which a deploy creates first - asked after the first deploy", line.path.dir);
    line.view(CheckView::info, &said)
}

/// A command that names what is not on the server.
fn not_found(line: &PathCommand, missing: &[&str], user: &str) -> CheckView {
    let are = if missing.len() == 1 { "is" } else { "are" };
    line.view(CheckView::fail, &format!("- {} {are} not found for {user}", missing.join(", ")))
        .fix(format!("install it there, or {}", line.edit()))
}

/// Shell built-ins: no program on disk, nothing to look for.
const POSIX_BUILTINS: [&str; 14] = [
    "cd", "echo", "export", "set", "unset", "true", "false", "exit", "test", "[", ":", ".", "source", "eval",
];

/// The programs a command runs, and whether any goes through sudo.
///
/// A restart is often a chain - `cd /srv/app && docker compose up -d` - and
/// its first word is a built-in that is always there. Each command of the
/// chain is looked at, split where the shell would split it (`&&`, `||`, `;`,
/// `|`, outside quotes), and the built-ins are left out.
fn programs_of(dialect: Dialect, command: &str) -> (bool, Vec<String>) {
    let mut sudo = false;
    let mut programs: Vec<String> = Vec::new();
    for part in commands_of(command) {
        let Some((uses_sudo, program)) = restart_program(&part) else { continue };
        sudo |= uses_sudo;
        let builtin = match dialect {
            Dialect::Posix => POSIX_BUILTINS.contains(&program.as_str()),
            Dialect::Windows | Dialect::PowerShell => CMD_BUILTINS.contains(&program.to_ascii_lowercase().as_str()),
        };
        if !builtin && !programs.contains(&program) {
            programs.push(program);
        }
    }
    (sudo, programs)
}

/// The commands of a chain, split on `&&`, `||`, `;`, `|` and `&` outside
/// quotes.
fn commands_of(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => {
                quote = None;
                current.push(c);
            }
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                current.push(c);
            }
            (None, ';' | '|' | '&') => {
                if chars.peek() == Some(&c) {
                    chars.next();
                }
                parts.push(std::mem::take(&mut current));
            }
            (None, c) => current.push(c),
        }
    }
    parts.push(current);
    parts.into_iter().map(|part| part.trim().to_string()).filter(|part| !part.is_empty()).collect()
}

/// The words of one command as the shell splits it - on blanks outside
/// quotes, a backslash keeping the next character - each as it is written,
/// quotes and all, so that put back together it means to the shell what it
/// meant before.
///
/// Up to v0.27 the words were split on every blank: `sudo -u "web ops" pm2`
/// lost its user to a quote mark, and two blanks inside quotes became one.
fn shell_words(command: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (at, c) in command.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, c) {
            (Some('\''), '\'') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                start.get_or_insert(at);
                escaped = true;
            }
            (Some('"'), '"') => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => {
                start.get_or_insert(at);
                quote = Some(c);
            }
            (None, c) if c.is_whitespace() => {
                if let Some(from) = start.take() {
                    words.push(&command[from..at]);
                }
            }
            (None, _) => {
                start.get_or_insert(at);
            }
        }
    }
    if let Some(from) = start {
        words.push(&command[from..]);
    }
    words
}

/// A word without the quotes the shell would take off it.
fn unquoted(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut quote: Option<char> = None;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (Some('\''), c) => out.push(c),
            (_, '\\') => out.extend(chars.next()),
            (_, c) => out.push(c),
        }
    }
    out
}

/// The program a restart command starts, and whether it goes through sudo:
/// `sudo -u web pm2 restart api` -> (true, `pm2`). Environment assignments in
/// front of it are the command's, and sudo's own options - with the
/// argument of those that take one - are sudo's.
fn restart_program(command: &str) -> Option<(bool, String)> {
    /// sudo options that take the next word as their argument.
    const TAKES: [&str; 8] = ["-u", "-g", "-C", "-h", "-p", "-r", "-t", "-U"];
    let mut words = shell_words(command).into_iter();
    let mut sudo = false;
    let mut word = words.next()?;
    loop {
        if word == "sudo" && !sudo {
            sudo = true;
            word = words.next()?;
            while word.starts_with('-') {
                let takes = TAKES.contains(&word);
                word = words.next()?;
                if takes {
                    word = words.next()?;
                }
            }
            continue;
        }
        if word.contains('=') && !word.starts_with('-') {
            word = words.next()?;
            continue;
        }
        break;
    }
    Some((sudo, unquoted(word)))
}

/// One command of a restart that goes through sudo: as whom, and what.
#[derive(Debug, PartialEq, Eq)]
struct SudoRequest {
    /// `-u USER`, else root.
    user: String,
    /// sudo's `-u`/`-g` options and the command with its arguments, as the
    /// restart spells them.
    words: Vec<String>,
}

/// The sudo commands of a restart chain.
///
/// Only the options that choose whom to run as are kept: they decide which
/// rules apply. Others - `-E`, `-H`, `-i` - change how the command runs, and
/// some cannot be put beside `-l` at all.
fn sudo_requests(restart: &str) -> Vec<SudoRequest> {
    let mut requests = Vec::new();
    for part in commands_of(restart) {
        let mut words = shell_words(&part).into_iter().skip_while(|word| word.contains('=') && !word.starts_with('-'));
        if words.next() != Some("sudo") {
            continue;
        }
        let (mut user, mut kept) = ("root".to_string(), Vec::new());
        let mut words = words.peekable();
        while let Some(word) = words.next_if(|word| word.starts_with('-')) {
            const TAKES: [&str; 8] = ["-u", "-g", "-C", "-h", "-p", "-r", "-t", "-U"];
            if !TAKES.contains(&word) {
                continue;
            }
            let Some(value) = words.next() else { break };
            if word == "-u" {
                user = unquoted(value);
            }
            if word == "-u" || word == "-g" {
                kept.extend([word.to_string(), value.to_string()]);
            }
        }
        kept.extend(words.map(str::to_string));
        requests.push(SudoRequest { user, words: kept });
    }
    requests
}

/// The command that asks sudo about a restart's commands without running
/// them.
///
/// `sudo -n true` passing means nothing asks for a password. When it does
/// not, that is not yet a verdict: a rule like
/// `deploy ALL=NOPASSWD: /usr/bin/systemctl restart api` lets exactly that
/// command run unattended and nothing else. Up to v0.26 the doctor failed
/// such a server - "sudo asks for a password" - while its deploys restarted
/// without one. So each command is put to `sudo -n -l COMMAND`, which names
/// it in full when it is allowed, and the rules come with `sudo -n -l`, whose
/// NOPASSWD tags say which run without a password.
fn sudo_probe(requests: &[SudoRequest]) -> String {
    let mut script = String::from("if sudo -n true >/dev/null 2>&1; then echo free; exit 0; fi; ");
    for request in requests {
        let words = request.words.join(" ");
        script.push_str(&format!(
            "if o=$(sudo -n -l {words} 2>&1); then echo \"allowed $o\"; else echo \"refused $(printf %s \"$o\" | tr '\\n' ' ')\"; fi; "
        ));
    }
    script.push_str("echo rules; sudo -n -l 2>/dev/null; exit 0");
    format!("sh -c {}", Dialect::Posix.quote(&script))
}

/// What the sudo probe said.
#[derive(Debug, Default, PartialEq, Eq)]
struct SudoProbe {
    /// `sudo -n true` passed: no password for anything.
    free: bool,
    /// Per command, in order: the full command sudo named, or its refusal.
    answers: Vec<Result<String, String>>,
    /// The rules `sudo -l` listed.
    rules: Vec<SudoRule>,
}

/// One command of a `sudo -l` rule.
#[derive(Debug, PartialEq, Eq)]
struct SudoRule {
    /// Whom it runs as: the users before `:` in `(...)`, root when absent.
    users: Vec<String>,
    nopasswd: bool,
    command: String,
}

fn read_sudo_probe(reply: &str) -> SudoProbe {
    let mut probe = SudoProbe::default();
    let mut lines = reply.lines().map(|line| line.trim_end_matches('\r'));
    for line in lines.by_ref() {
        match line.trim() {
            "free" => probe.free = true,
            "rules" => break,
            line => {
                if let Some(command) = line.strip_prefix("allowed ") {
                    probe.answers.push(Ok(command.trim().to_string()));
                } else if let Some(why) = line.strip_prefix("refused") {
                    probe.answers.push(Err(why.trim().to_string()));
                }
            }
        }
    }
    // The rules follow a line that says whose they are; lines before it are
    // sudo's matching Defaults. sudo indents a rule by four and wraps a long
    // one onto lines indented by eight, which belong to the rule above.
    let mut listing = false;
    let mut rule: Option<String> = None;
    for line in lines {
        let continued = line.starts_with("        ") || line.starts_with('\t');
        match &mut rule {
            Some(rule) if listing && continued => {
                rule.push(' ');
                rule.push_str(line.trim());
                continue;
            }
            _ => {}
        }
        probe.rules.extend(rule.take().map(|rule| read_sudo_rule(&rule)).unwrap_or_default());
        if line.contains("may run the following commands") {
            listing = true;
        } else if listing && line.starts_with(' ') && !line.trim().is_empty() {
            rule = Some(line.trim().to_string());
        } else if !line.trim().is_empty() {
            listing = false;
        }
    }
    probe.rules.extend(rule.map(|rule| read_sudo_rule(&rule)).unwrap_or_default());
    probe
}

/// The commands of one `sudo -l` line: `(root) NOPASSWD: /a, PASSWD: /b`.
/// A tag holds for the commands after it until another replaces it.
fn read_sudo_rule(line: &str) -> Vec<SudoRule> {
    let (users, rest) = match line.strip_prefix('(').and_then(|rest| rest.split_once(')')) {
        Some((runas, rest)) => {
            let users = runas.split(':').next().unwrap_or_default();
            (users.split(',').map(|user| user.trim().to_string()).collect(), rest)
        }
        None => (vec!["root".to_string()], line),
    };
    let mut nopasswd = false;
    let mut rules = Vec::new();
    for spec in rest.split(',') {
        let mut spec = spec.trim();
        // Tags are upper-case words ending in a colon, in front of a command.
        while let Some((tag, after)) = spec
            .split_once(':')
            .filter(|(tag, _)| !tag.is_empty() && tag.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
        {
            match tag {
                "NOPASSWD" => nopasswd = true,
                "PASSWD" => nopasswd = false,
                _ => {}
            }
            spec = after.trim_start();
        }
        if !spec.is_empty() {
            rules.push(SudoRule {
                users: users.clone(),
                nopasswd,
                command: spec.to_string(),
            });
        }
    }
    rules
}

/// Whether a rule's command covers `command`, as sudoers matches them: `ALL`
/// covers everything, a path alone covers it with any arguments, `""` after
/// a path means none, and `*` and `?` are wildcards. A negated command
/// covers nothing here.
fn sudo_rule_covers(rule: &str, command: &str) -> bool {
    if rule == "ALL" {
        return true;
    }
    if rule.starts_with('!') {
        return false;
    }
    match rule.split_once(char::is_whitespace) {
        None => command.split_whitespace().next().is_some_and(|program| glob(rule, program)),
        Some((path, "\"\"")) => glob(path, command.trim()),
        Some(_) => glob(rule, command.trim()),
    }
}

/// `*` and `?` wildcards, everything else literal.
fn glob(pattern: &str, text: &str) -> bool {
    let (pattern, text): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut p, mut t, mut star, mut mark) = (0, 0, None, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(at) = star {
            p = at + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// What sudo will do with a restart's commands.
#[derive(Debug, PartialEq, Eq)]
enum Sudo {
    /// Every command runs without a password.
    Free,
    /// Nothing runs without one: even listing the rules asks for it.
    Password,
    /// This command is not allowed at all.
    Refused(String),
    /// This command is allowed, and no rule shown says without a password:
    /// sudo may ask, or a rule `sudo -l` spells in a way not read here
    /// (an alias, a regular expression) may let it through.
    Unproven(String),
}

fn sudo_verdict(probe: &SudoProbe, requests: &[SudoRequest]) -> Sudo {
    if probe.free {
        return Sudo::Free;
    }
    let mut verdict = Sudo::Free;
    for (index, request) in requests.iter().enumerate() {
        let spelled = request.words.join(" ");
        match probe.answers.get(index) {
            Some(Err(why)) if why.contains("password is required") => return Sudo::Password,
            Some(Err(_)) => return Sudo::Refused(spelled),
            Some(Ok(command)) => {
                // The last rule that matches is the one sudo applies.
                let applies = probe
                    .rules
                    .iter()
                    .rev()
                    .find(|rule| rule.users.iter().any(|user| user == "ALL" || *user == request.user) && sudo_rule_covers(&rule.command, command));
                if !applies.is_some_and(|rule| rule.nopasswd) && verdict == Sudo::Free {
                    verdict = Sudo::Unproven(spelled);
                }
            }
            None if verdict == Sudo::Free => verdict = Sudo::Unproven(spelled),
            None => {}
        }
    }
    verdict
}

fn web_check(server: &Server, health: Health) -> CheckView {
    let name = Some(server.name.as_str());
    let url = crate::health::health_url(&server.url);
    match health {
        Health::Up { status, millis } => CheckView::ok(WEB, "web", name, format!("the web server answers · {url} {status} in {millis} ms")),
        Health::Down { status } => CheckView::fail(
            WEB,
            "web",
            name,
            format!("the web server answers {status} at {url} - the application behind it is down"),
        ),
        Health::Unreachable => CheckView::fail(
            WEB,
            "web",
            name,
            format!("the web server does not answer at {url} - it is off, or out of reach"),
        ),
        Health::Untrusted => CheckView::warn(
            WEB,
            "web",
            name,
            format!("the web server at {url} answers with a certificate this machine does not trust"),
        )
        .fix(format!("turnout server edit {} --insecure", server.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::doctor::State;

    /// What is in the stand's env file and what a deploy would write there
    /// are two things until the deploy; the doctor names the difference, and
    /// no value.
    #[test]
    fn the_env_file_on_the_stand_is_held_against_ours() {
        let stand = crate::ssh::tests::Stand::spawn();
        let session = stand.session();
        let target: crate::model::Target =
            serde_json::from_value(serde_json::json!({ "name": "web-stand", "app": "web", "server": "stand", "credential": "deploy", "path": "web" })).unwrap();
        let env = EnvFile {
            target,
            file: "/.env".into(),
            text: "TOKEN=hush\n".into(),
        };
        let there = stand.root.path().join(".env");
        assert_eq!(env_file_check(&env, &session).state, State::Info, "nothing is wrong before the first deploy");
        std::fs::write(&there, "TOKEN=hush\n").unwrap();
        assert_eq!(env_file_check(&env, &session).state, State::Ok);
        std::fs::write(&there, "TOKEN=old-hush\nMINE=1\n").unwrap();
        let check = env_file_check(&env, &session);
        assert_eq!(check.state, State::Warn);
        assert!(check.message.ends_with("a deploy would update TOKEN · remove MINE"), "{}", check.message);
        assert!(!check.message.contains("hush"), "{}", check.message);
    }

    /// Quoted words stay whole, as written, and come apart again exactly
    /// where the shell would take them apart.
    #[test]
    fn restart_words_are_split_where_the_shell_splits_them() {
        assert_eq!(
            shell_words(r#"sudo -u "web ops"  pm2 restart 'my  app' a\ b"#),
            ["sudo", "-u", r#""web ops""#, "pm2", "restart", "'my  app'", r"a\ b"]
        );
        assert_eq!(unquoted(r#""web ops""#), "web ops");
        assert_eq!(unquoted(r"a\ b"), "a b");
        assert_eq!(unquoted(r#"'it"s'"#), r#"it"s"#);
        let requests = sudo_requests(r#"sudo -u "web ops" pm2 restart 'my  app'"#);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].user, "web ops");
        assert_eq!(requests[0].words, ["-u", r#""web ops""#, "pm2", "restart", "'my  app'"]);
        assert_eq!(
            restart_program(r#"FOO="a b" sudo -u "web ops" pm2 restart api"#),
            Some((true, "pm2".to_string()))
        );
    }

    #[test]
    fn the_probe_reads_back_what_the_script_prints() {
        let probed = read_probe("dir=/var/www\nexists=no\nwritable=no\nowner=root\nfree=1048576\nuser=deploy\n");
        assert_eq!(
            probed,
            Probed {
                dir: "/var/www".into(),
                exists: false,
                writable: false,
                owner: Some("root".into()),
                free_kib: Some(1_048_576),
                user: Some("deploy".into()),
            }
        );
        // PowerShell's CRLF and a missing owner line read the same way.
        let windows = read_probe("dir=C:\\inetpub\\api\r\nexists=yes\r\nwritable=yes\r\nfree=35651584\r\nuser=deploy\r\n");
        assert!(windows.exists && windows.writable);
        assert_eq!(windows.owner, None);
        assert_eq!(windows.free_kib, Some(35_651_584));
    }

    /// The POSIX probe goes through `sh`, whatever the login shell, and the
    /// directory reaches it as one quoted word.
    #[test]
    fn the_posix_probe_runs_under_sh_with_the_directory_quoted() {
        let command = probe_command(Dialect::Posix, "/srv/my app");
        assert!(command.starts_with("sh -c '"), "{command}");
        assert!(command.contains("/srv/my app"), "{command}");
        let windows = probe_command(Dialect::Windows, "C:\\it's");
        assert!(windows.starts_with("powershell -NoProfile -NonInteractive -EncodedCommand "), "{windows}");
        assert!(!windows.contains('\''), "the script travels encoded: {windows}");
    }

    #[test]
    fn every_program_of_a_chained_restart_is_looked_for() {
        assert_eq!(
            programs_of(Dialect::Posix, "cd /srv/app && docker compose pull && docker compose up -d"),
            (false, vec!["docker".to_string()])
        );
        assert_eq!(
            programs_of(Dialect::Posix, "pm2 reload api || sudo systemctl restart api; echo done | tee log"),
            (true, vec!["pm2".to_string(), "systemctl".to_string(), "tee".to_string()])
        );
        // A separator inside quotes is part of an argument.
        assert_eq!(
            programs_of(Dialect::Posix, "sh -c 'a && b' && node x.js"),
            (false, vec!["sh".to_string(), "node".to_string()])
        );
        assert_eq!(
            programs_of(Dialect::Windows, "cd /d C:\\site & iisreset"),
            (false, vec!["iisreset".to_string()])
        );
        assert_eq!(programs_of(Dialect::Posix, "cd /srv && echo ok"), (false, Vec::new()));
    }

    #[test]
    fn the_restart_program_is_found_past_sudo_and_assignments() {
        assert_eq!(restart_program("pm2 restart api"), Some((false, "pm2".into())));
        assert_eq!(restart_program("sudo systemctl restart api"), Some((true, "systemctl".into())));
        assert_eq!(restart_program("sudo -u web -n pm2 reload all"), Some((true, "pm2".into())));
        assert_eq!(restart_program("NODE_ENV=production ./restart.sh"), Some((false, "./restart.sh".into())));
        assert_eq!(restart_program("iisreset"), Some((false, "iisreset".into())));
        assert_eq!(restart_program("sudo"), None);
        assert_eq!(restart_program(""), None);
    }

    /// The sudo commands of a chain, with the options that pick whom they run
    /// as and without the ones `-l` cannot sit beside.
    #[test]
    fn the_sudo_commands_of_a_restart_are_picked_out() {
        assert_eq!(
            sudo_requests("cd /srv && sudo systemctl restart api && FOO=1 sudo -E -u web pm2 reload all; echo done"),
            [
                SudoRequest {
                    user: "root".into(),
                    words: vec!["systemctl".into(), "restart".into(), "api".into()],
                },
                SudoRequest {
                    user: "web".into(),
                    words: vec!["-u".into(), "web".into(), "pm2".into(), "reload".into(), "all".into()],
                },
            ]
        );
        assert!(sudo_requests("docker compose up -d").is_empty());
        let probe = sudo_probe(&sudo_requests("sudo systemctl restart api"));
        assert!(probe.contains("sudo -n -l systemctl restart api"), "{probe}");
    }

    /// What a server with `deploy ALL=NOPASSWD: /usr/bin/systemctl restart api`
    /// and a password for everything else answers.
    const PER_COMMAND: &str = "allowed /usr/bin/systemctl restart api\n\
        rules\n\
        Matching Defaults entries for deploy on stand:\n    env_reset, mail_badpass\n\n\
        User deploy may run the following commands on stand:\n\
        \x20   (ALL : ALL) ALL\n\
        \x20   (root) NOPASSWD: /usr/bin/systemctl restart api, /usr/bin/systemctl\n\
        \x20       status api\n";

    /// The reply is read into the answers and the rules, a wrapped rule
    /// joined back into one.
    #[test]
    fn the_sudo_probe_reply_is_read() {
        let probe = read_sudo_probe(PER_COMMAND);
        assert!(!probe.free);
        assert_eq!(probe.answers, [Ok("/usr/bin/systemctl restart api".to_string())]);
        let commands: Vec<(&str, bool)> = probe.rules.iter().map(|rule| (rule.command.as_str(), rule.nopasswd)).collect();
        assert_eq!(
            commands,
            [
                ("ALL", false),
                ("/usr/bin/systemctl restart api", true),
                ("/usr/bin/systemctl status api", true)
            ]
        );
        assert_eq!(probe.rules[1].users, ["root"]);
        assert!(read_sudo_probe("free\n").free);
        assert_eq!(
            read_sudo_probe("refused sudo: a password is required \nrules\n").answers,
            [Err("sudo: a password is required".to_string())]
        );
    }

    /// The case the doctor got wrong: a NOPASSWD rule for exactly the restart
    /// command, a password for the rest. Up to v0.26 that was a FAIL - "sudo
    /// asks for a password" - while the deploy restarted without one.
    #[test]
    fn a_nopasswd_rule_for_the_restart_alone_is_enough() {
        let requests = sudo_requests("sudo systemctl restart api");
        assert_eq!(sudo_verdict(&read_sudo_probe(PER_COMMAND), &requests), Sudo::Free);

        // Allowed, but only under the rule that asks for the password.
        let other = sudo_requests("sudo systemctl restart web");
        let reply = PER_COMMAND.replace("allowed /usr/bin/systemctl restart api", "allowed /usr/bin/systemctl restart web");
        assert_eq!(sudo_verdict(&read_sudo_probe(&reply), &other), Sudo::Unproven("systemctl restart web".into()));
        // As another user than the rule's.
        let as_web = sudo_requests("sudo -u web systemctl restart api");
        assert_eq!(
            sudo_verdict(&read_sudo_probe(PER_COMMAND), &as_web),
            Sudo::Unproven("-u web systemctl restart api".into())
        );
        assert_eq!(sudo_verdict(&read_sudo_probe("free\n"), &other), Sudo::Free);
        assert_eq!(
            sudo_verdict(&read_sudo_probe("refused sudo: a password is required\nrules\n"), &requests),
            Sudo::Password
        );
        assert_eq!(
            sudo_verdict(&read_sudo_probe("refused \nrules\n"), &requests),
            Sudo::Refused("systemctl restart api".into())
        );
        assert_eq!(
            sudo_verdict(&read_sudo_probe(""), &requests),
            Sudo::Unproven("systemctl restart api".into()),
            "a probe that said nothing proves nothing"
        );
    }

    #[test]
    fn a_rule_covers_a_command_as_sudoers_matches_it() {
        assert!(sudo_rule_covers("ALL", "/usr/bin/anything at all"));
        assert!(sudo_rule_covers("/usr/bin/systemctl", "/usr/bin/systemctl restart api"));
        assert!(sudo_rule_covers("/usr/bin/systemctl restart *", "/usr/bin/systemctl restart api"));
        assert!(!sudo_rule_covers("/usr/bin/systemctl restart api", "/usr/bin/systemctl restart web"));
        assert!(sudo_rule_covers("/usr/bin/systemctl \"\"", "/usr/bin/systemctl"));
        assert!(!sudo_rule_covers("/usr/bin/systemctl \"\"", "/usr/bin/systemctl restart api"));
        assert!(!sudo_rule_covers("!/usr/bin/su", "/usr/bin/su"));
        assert!(sudo_rule_covers("/usr/bin/*ctl", "/usr/bin/systemctl stop"));
    }

    fn failed(check: &'static str) -> CheckView {
        CheckView::fail(PATHS, check, None, "x")
    }

    /// The step named is the earliest the failures guard, whatever order they
    /// were found in.
    #[test]
    fn a_deploy_stops_at_the_earliest_step_a_failure_guards() {
        assert_eq!(stops_at(&[failed("restart"), failed("writable")]), Some("upload"));
        assert_eq!(stops_at(&[failed("disk"), failed("sign_in")]), Some("connect"));
        assert_eq!(stops_at(&[failed("restart")]), Some("restart"));
        assert_eq!(stops_at(&[failed("artifacts"), failed("sshd")]), Some("start"));
        assert_eq!(stops_at(&[failed("web")]), None, "a down web server stops no deploy step");
        let warned = CheckView::warn(PATHS, "disk", None, "x");
        assert_eq!(warned.state, State::Warn);
        assert_eq!(stops_at(&[warned]), None);
    }

    /// The probe scripts run for real: through an SSH session into this
    /// machine's own shell - sh here on Linux and macOS, cmd and PowerShell
    /// on Windows - the way sshd runs them on a server.
    #[test]
    fn the_probe_scripts_answer_through_a_real_shell() {
        for stand in crate::ssh::tests::Stand::every_shell() {
            let session = stand.session();
            let dialect = stand.dialect(&session);
            let root = tempfile::tempdir().unwrap();
            let existing = root.path().join("site");
            std::fs::create_dir(&existing).unwrap();
            let dir = existing.display().to_string();

            let probed = read_probe(&remote::exec(&session, &probe_command(dialect, &dir)).unwrap());
            assert!(probed.exists && probed.writable, "{probed:?}");
            assert!(probed.free_kib.is_some_and(|free| free > 0), "{probed:?}");
            assert!(probed.user.is_some(), "{probed:?}");
            assert_eq!(std::fs::read_dir(&existing).unwrap().count(), 0, "the probe file stayed behind");

            // A directory a deploy would create: its nearest parent answers.
            let missing = existing.join("not").join("yet").display().to_string();
            let probed = read_probe(&remote::exec(&session, &probe_command(dialect, &missing)).unwrap());
            assert!(!probed.exists && probed.writable, "{probed:?}");
            assert_eq!(std::path::Path::new(&probed.dir), existing.as_path(), "{probed:?}");

            let path = crate::model::Path {
                name: "site".into(),
                dir: dir.clone(),
                restart: Some(if cfg!(windows) { "cmd /C exit 0".into() } else { "sh -c true".into() }),
                before: None,
                restore_data: None,
            };
            let checks = path_checks(&session, dialect, "deploy", &path, None);
            let state = |check: &str| checks.iter().find(|c| c.check == check).map(|c| c.state);
            assert_eq!(state("writable"), Some(State::Ok), "{checks:?}");
            assert!(matches!(state("disk"), Some(State::Ok | State::Warn)), "{checks:?}");
            assert_eq!(state("restart"), Some(State::Ok), "{checks:?}");

            let gone = crate::model::Path {
                restart: Some("no-such-program-anywhere --restart".into()),
                ..path
            };
            let checks = path_checks(&session, dialect, "deploy", &gone, None);
            let restart = checks.iter().find(|c| c.check == "restart").unwrap();
            assert_eq!(restart.state, State::Fail, "{checks:?}");
            assert!(restart.message.contains("no-such-program-anywhere is not found"), "{}", restart.message);
        }
    }

    /// PowerShell says of a restart what it will make of it: a cmdlet and a
    /// script in the deploy directory are there, a name it does not know is
    /// not, and a line it cannot read is named before a deploy sends it.
    #[cfg(windows)]
    #[test]
    fn powershell_reads_its_own_restart() {
        let stand = crate::ssh::tests::Stand::every_shell().pop().unwrap();
        let session = stand.session();
        assert_eq!(stand.dialect(&session), Dialect::PowerShell);
        let site = stand.home().join("site");
        std::fs::create_dir(&site).unwrap();
        std::fs::write(site.join("up.ps1"), "").unwrap();
        let path = crate::model::Path {
            name: "site".into(),
            dir: site.display().to_string(),
            restart: None,
            before: None,
            restore_data: None,
        };
        let check = |restart: &str, dir_exists: bool| {
            let line = PathCommand {
                path: &path,
                check: "restart",
                command: restart,
            };
            command_check(&session, Dialect::PowerShell, &line, "deploy", dir_exists)
        };

        let well = check("if (Test-Path up.ps1) { .\\up.ps1 | Out-Null }; whoami", true);
        assert_eq!(well.state, State::Ok, "{well:?}");
        assert!(well.message.ends_with("Test-Path, .\\up.ps1, Out-Null, whoami are there"), "{}", well.message);
        assert_eq!(check("$x = 1", true).message, "restart `$x = 1` - runs no program");
        let missing = check("no-such-program-anywhere 'a | b'", true);
        assert_eq!(missing.state, State::Fail);
        assert!(missing.message.contains("no-such-program-anywhere is not found"), "{}", missing.message);
        let unread = check("net stop web && net start web", true);
        assert_eq!(unread.state, State::Fail);
        assert!(
            unread.message.contains("PowerShell does not read it") && unread.message.contains("&&"),
            "{}",
            unread.message
        );

        // Before the first deploy there is no directory to look in: what does
        // not depend on it is said, and the rest waits.
        assert_eq!(check("Get-Service", false).state, State::Ok);
        assert_eq!(check(".\\up.ps1", false).state, State::Info);
        assert_eq!(check("a && b", false).state, State::Fail);
    }

    /// A directory the account cannot write to fails, with the command that
    /// grants it. Unix only: there a mode takes the right away, and a root
    /// user - who writes anywhere - skips the test rather than passing it.
    #[cfg(unix)]
    #[test]
    fn a_directory_the_account_cannot_write_to_fails_with_the_grant() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let session = stand.session();
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let path = crate::model::Path {
            name: "site".into(),
            dir: locked.display().to_string(),
            restart: None,
            before: None,
            restore_data: None,
        };
        let checks = path_checks(&session, Dialect::Posix, "deploy", &path, None);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writable = checks.iter().find(|c| c.check == "writable").unwrap();
        assert_eq!(writable.state, State::Fail, "{checks:?}");
        assert!(writable.fix.as_deref().is_some_and(|fix| fix.starts_with("sudo chown -R")), "{writable:?}");
        assert_eq!(stops_at(&checks), Some("upload"));
    }

    #[test]
    fn the_fixes_speak_the_server_s_dialect() {
        assert_eq!(grant(Dialect::Posix, "/var/www/app", "deploy"), "sudo chown -R deploy '/var/www/app'");
        assert_eq!(
            grant(Dialect::Windows, "C:\\inetpub\\api", "deploy"),
            "icacls \"C:\\inetpub\\api\" /grant \"deploy:(OI)(CI)M\""
        );
        // Windows PowerShell has no `&&`.
        assert!(!create(Dialect::PowerShell, "C:\\inetpub\\api", "deploy").contains("&&"));
        assert!(create(Dialect::Posix, "/srv/x", "deploy").starts_with("sudo mkdir -p '/srv/x'"));
    }
}
