//! Against a real Windows server: OpenSSH Server answering with `cmd.exe`, as
//! it does out of the box, and then with Windows PowerShell and PowerShell 7,
//! as it does once its `DefaultShell` says so.
//!
//! The unit tests run every Windows command through a real `cmd.exe`, behind
//! an SSH server written for the tests. What they cannot show is the real
//! sshd around it: its sessions, its SFTP server, its profiles, which account
//! it reads which authorized-keys file for and which ACL it accepts on that
//! file. These tests deploy - one target and a group as one - back up,
//! restore, roll back, write a stand's variables, and install and rotate keys against the real thing, and read the result straight off the disk -
//! the server is this machine.
//!
//! Every test is `#[ignore]`d: it needs the server, and a plain `cargo test`
//! has none. CI stands one up on its Windows runner (`tools/ci/windows-sshd.ps1`)
//! and runs `cargo test --test windows_server -- --ignored` on every push and
//! every tag. Without the server's variables the tests fail rather than skip:
//! a proof that quietly did not run reads exactly like one that passed.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Output;

/// One local account the server lets in with a password.
struct Account {
    user: String,
    password: String,
}

/// The server the CI script stood up, as it described it in the environment.
struct Stand {
    /// `HOST:PORT` of its sshd.
    ssh: String,
    /// A directory the administrators may write to, for deploys to land in.
    dir: PathBuf,
    admin: Account,
    second_admin: Account,
    user: Account,
    /// Whether sshd was given a PowerShell to answer with.
    powershell: bool,
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} is not set - these tests need the Windows server tools/ci/windows-sshd.ps1 stands up, and say so instead of skipping")
    })
}

impl Stand {
    fn from_env() -> Self {
        let account = |prefix: &str| Account {
            user: required(prefix),
            password: required(&format!("{prefix}_PASSWORD")),
        };
        Self {
            ssh: required("TURNOUT_E2E_SSH"),
            dir: PathBuf::from(required("TURNOUT_E2E_DIR")),
            admin: account("TURNOUT_E2E_ADMIN"),
            second_admin: account("TURNOUT_E2E_SECOND_ADMIN"),
            user: account("TURNOUT_E2E_USER"),
            powershell: match required("TURNOUT_E2E_SHELL").as_str() {
                "cmd" => false,
                "powershell" => true,
                other => panic!("TURNOUT_E2E_SHELL is {other}, not cmd or powershell"),
            },
        }
    }

    /// The command for the shell that answers: a restart, a health command
    /// and what `exec` is given are written for it.
    fn says<'a>(&self, cmd: &'a str, powershell: &'a str) -> &'a str {
        if self.powershell { powershell } else { cmd }
    }
}

// The passwords go to a file in the data directory: what is under test is
// the server, not the runner's credential store.
mod common;
use common::turnout;

/// Everything a command printed, both streams, for messages and matching.
fn printed(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// Run turnout and insist it succeeded; returns what it printed.
fn ok(data: &Path, args: &[&str]) -> String {
    let output = turnout(data).args(args).output().unwrap();
    let text = printed(&output);
    assert!(output.status.success(), "turnout {} failed ({}):\n{text}", args.join(" "), output.status);
    text
}

/// [`ok`], with stdout alone: `exec` announces its command on stderr, and
/// what is looked for may be in it.
fn printed_by(data: &Path, args: &[&str]) -> String {
    let output = turnout(data).args(args).output().unwrap();
    assert!(output.status.success(), "turnout {} failed:\n{}", args.join(" "), printed(&output));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Run turnout and insist it failed; returns what it printed.
fn fails(data: &Path, args: &[&str]) -> String {
    let output = turnout(data).args(args).output().unwrap();
    let text = printed(&output);
    assert!(!output.status.success(), "turnout {} was expected to fail:\n{text}", args.join(" "));
    text
}

fn json(data: &Path, args: &[&str]) -> serde_json::Value {
    let output = turnout(data).args(args).output().unwrap();
    assert!(output.status.success(), "turnout {} failed:\n{}", args.join(" "), printed(&output));
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{err}: {}", printed(&output)))
}

/// A data directory that knows the server as `win`, and nothing else yet.
fn catalog(stand: &Stand) -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    ok(data.path(), &["setup", "--yes"]);
    ok(data.path(), &["server", "add", "win", "--url", "http://127.0.0.1", "--host", &stand.ssh]);
    data
}

/// A credential `credential` that signs in as `account` with its password.
fn add_login(data: &Path, credential: &str, account: &Account) {
    ok(data, &["credential", "add", credential, "--user", &account.user, "--auth", "password"]);
    let output = turnout(data)
        .args(["pass", "set", credential])
        .write_stdin(format!("{}\n", account.password))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", printed(&output));
}

/// Write a build: every file with its exact bytes, nothing else in `dist`.
fn build(dist: &Path, files: &[(&str, &str)]) {
    if dist.exists() {
        std::fs::remove_dir_all(dist).unwrap();
    }
    for (name, body) in files {
        let path = dist.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
}

/// The files of `files` are on the server byte for byte.
fn assert_landed(site: &Path, files: &[(&str, &str)]) {
    for (name, body) in files {
        let path = site.join(name);
        let landed = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{} did not land: {err}", path.display()));
        assert_eq!(&landed, body, "{} arrived different", path.display());
    }
}

fn assert_absent(site: &Path, name: &str) {
    assert!(!site.join(name).exists(), "{name} should not be in {}", site.display());
}

/// The backup archives beside the deploy directory, oldest first.
fn backups(site: &Path) -> Vec<String> {
    let dir = PathBuf::from(format!("{}.backups", site.display()));
    let mut names: Vec<String> = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tar.gz"))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

/// A web server that answers 200 to anything, for the doctor's last check.
fn answering() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    address
}

const FIRST_BUILD: &[(&str, &str)] = &[
    ("index.html", "<h1>first</h1>\n"),
    ("health.txt", "ok\n"),
    ("404.html", "<h1>not here</h1>\n"),
    ("robots.txt", "User-agent: *\n"),
    ("my notes.txt", "a name with a space\n"),
    ("assets/app.js", "console.log('first');\n"),
    ("assets/app.css", "body { margin: 0 }\n"),
    ("assets/img/logo.svg", "<svg/>\n"),
    ("deep/a/b/c.txt", "nested\n"),
];

const SECOND_BUILD: &[(&str, &str)] = &[
    ("index.html", "<h1>second</h1>\n"),
    ("health.txt", "ok\n"),
    ("404.html", "<h1>not here</h1>\n"),
    ("robots.txt", "User-agent: *\n"),
    ("my notes.txt", "a name with a space\n"),
    ("assets/app.js", "console.log('first');\n"),
    ("assets/app.css", "body { margin: 0 }\n"),
    ("assets/img/logo.svg", "<svg/>\n"),
    ("deep/a/b/c.txt", "nested\n"),
    ("assets/new.js", "console.log('new');\n"),
];

/// A build that fails its check: its `health.txt` does not say `ok`. A file
/// it lacked would not do - unpacked over the stand, the old one would stay.
const BROKEN_BUILD: &[(&str, &str)] = &[
    ("index.html", "<h1>broken</h1>\n"),
    ("health.txt", "down\n"),
    ("404.html", "<h1>not here</h1>\n"),
    ("robots.txt", "User-agent: *\n"),
    ("my notes.txt", "a name with a space\n"),
    ("assets/app.js", "console.log('broken');\n"),
    ("assets/app.css", "body { margin: 0 }\n"),
    ("assets/img/logo.svg", "<svg/>\n"),
    ("deep/a/b/c.txt", "nested\n"),
    ("assets/broken.js", "throw 1;\n"),
];

/// The whole life of a stand on a Windows server, in the order a user lives
/// it: check the server, deploy as one archive, compare, deploy file by file
/// with a backup, back up, break and restore, prune, deploy a build that
/// fails its check and is rolled back, go back to the first deploy, and
/// deploy into a cleared directory.
#[test]
#[ignore = "needs the Windows server tools/ci/windows-sshd.ps1 stands up"]
fn a_windows_server_lives_through_every_kind_of_deploy() {
    let stand = Stand::from_env();
    let data = catalog(&stand);
    let data = data.path();
    // A space in the path, as `C:\Program Files` and `C:\inetpub\my app` have.
    let site = stand.dir.join("every deploy").join("my site");
    let _ = std::fs::remove_dir_all(&site);
    let _ = std::fs::remove_dir_all(format!("{}.backups", site.display()));
    let project = data.join("project");
    let dist = project.join("dist");
    build(&dist, FIRST_BUILD);

    add_login(data, "admin", &stand.admin);
    ok(data, &["server", "edit", "win", "--credential", "admin", "--url", &answering()]);
    // The restart writes a file where it ran: in the deploy directory, which
    // `cd /d` reaches from the profile on C: whatever drive it is on.
    ok(
        data,
        &[
            "path",
            "add",
            "site",
            "--dir",
            &site.display().to_string(),
            "--restart",
            stand.says("echo restarted>restarted.txt", "Set-Content restarted.txt restarted"),
        ],
    );
    ok(data, &["app", "add", "web", "--path", &project.display().to_string(), "--dist", "dist"]);
    ok(
        data,
        &[
            "target",
            "add",
            "web-win",
            "--app",
            "web",
            "--server",
            "win",
            "--credential",
            "admin",
            "--path",
            "site",
        ],
    );

    // The shell sshd was given answers, and passes its exit code through.
    let said = printed_by(data, &["exec", "win", "--", "echo", "%COMSPEC%", "$PSHOME"]).to_ascii_lowercase();
    assert!(said.contains("cmd.exe") != stand.powershell, "{said}");
    assert!(said.contains("powershell") == stand.powershell, "{said}");
    let output = turnout(data).args(["exec", "win", "--", "exit", "3"]).output().unwrap();
    assert_eq!(output.status.code(), Some(3), "{}", printed(&output));

    // Before the first deploy, the doctor finds nothing in the way.
    let output = turnout(data).args(["doctor", "--server", "win", "--json"]).output().unwrap();
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{err}: {}", printed(&output)));
    for check in view["checks"].as_array().unwrap() {
        assert_eq!(check["state"], "ok", "{view:#}");
    }
    assert_eq!(output.status.code(), Some(0), "{view:#}");
    assert!(view["deploy_stops_at"].is_null(), "{view:#}");

    // 1. The first deploy travels as one archive.
    let said = ok(data, &["deploy", "web-win", "--no-build"]);
    assert!(said.contains(&format!("Unpacked {} files into", FIRST_BUILD.len())), "{said}");
    assert_landed(&site, FIRST_BUILD);
    assert!(site.join("restarted.txt").exists(), "the restart did not run in the deploy directory:\n{said}");
    let server = json(data, &["server", "show", "win", "--json"]);
    assert_eq!(server["shell"], stand.says("windows", "powershell"), "{server:#}");
    let said = printed_by(data, &["exec", "web-win", "--", stand.says("cd", "(Get-Location).Path")]);
    assert!(said.contains(&site.display().to_string()), "exec on a target runs in its directory:\n{said}");
    // Now that there is a directory to run it in, the restart is asked about.
    let view: serde_json::Value = {
        let output = turnout(data).args(["doctor", "--server", "win", "--json"]).output().unwrap();
        serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{err}: {}", printed(&output)))
    };
    let restart = view["checks"].as_array().unwrap().iter().find(|check| check["check"] == "restart");
    assert_eq!(restart.map(|check| check["state"].clone()), Some("ok".into()), "{view:#}");

    // The comparison asks the server's files, hashed by .NET there.
    build(&dist, SECOND_BUILD);
    let compared = json(data, &["deploy", "web-win", "--no-build", "--diff", "--json"]);
    let compared = &compared[0];
    assert_eq!(compared["compared"], "content", "{compared:#}");
    assert_eq!(compared["added"], serde_json::json!(["assets/new.js"]), "{compared:#}");
    assert_eq!(compared["updated"], serde_json::json!(["index.html"]), "{compared:#}");
    assert_eq!(compared["unchanged"], FIRST_BUILD.len() - 1, "{compared:#}");
    assert_landed(&site, FIRST_BUILD);
    assert_absent(&site, "assets/new.js");

    // 2. File by file, with a backup of what was there.
    std::fs::remove_file(site.join("restarted.txt")).unwrap();
    let said = ok(data, &["deploy", "web-win", "--no-build", "--no-archive", "--backup"]);
    assert!(!said.contains("Unpacked"), "--no-archive must not pack:\n{said}");
    assert_landed(&site, SECOND_BUILD);
    assert!(site.join("restarted.txt").exists(), "{said}");
    assert_eq!(backups(&site).len(), 1, "{said}");

    // A backup on request, listed newest first - taken at once, in the same
    // second as the deploy's own when the machine is quick, and kept apart.
    ok(data, &["backup", "web-win"]);
    let taken = backups(&site);
    assert_eq!(taken.len(), 2, "{taken:?}");
    let listed = json(data, &["restore", "web-win", "--list", "--json"]);
    let newest_first: Vec<String> = taken.iter().rev().cloned().collect();
    assert_eq!(listed["backups"], serde_json::json!(newest_first), "{listed:#}");

    // Break the stand by hand; the newest backup puts it back exactly,
    // including taking away what was not in it.
    std::fs::remove_file(site.join("index.html")).unwrap();
    std::fs::remove_dir_all(site.join("deep")).unwrap();
    std::fs::write(site.join("stray.txt"), "left by hand\n").unwrap();
    ok(data, &["restore", "web-win"]);
    assert_landed(&site, SECOND_BUILD);
    assert_absent(&site, "stray.txt");

    // Pruning is checked by listing again: `del` on Windows says yes to anything.
    let pruned = json(data, &["backup", "prune", "web-win", "--keep", "1", "--json"]);
    assert_eq!(backups(&site), vec![taken[1].clone()], "{pruned:#}");

    // 3. A build that fails its check is rolled back to what ran before.
    ok(
        data,
        &[
            "target",
            "edit",
            "web-win",
            "--health-command",
            // Not `/x`: findstr matches a whole line only up to a CRLF, and
            // these files end their lines in LF.
            "findstr ok health.txt",
            "--health-wait",
            "4",
        ],
    );
    build(&dist, BROKEN_BUILD);
    let said = fails(data, &["deploy", "web-win", "--no-build"]);
    assert!(said.contains("rolled back to"), "{said}");
    assert!(said.contains("the stand works again"), "{said}");
    assert_landed(&site, SECOND_BUILD);
    assert_absent(&site, "assets/broken.js");

    let history = json(data, &["history", "web-win", "--json"]);
    let outcomes: Vec<(u64, &str)> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|deploy| (deploy["id"].as_u64().unwrap(), deploy["outcome"].as_str().unwrap()))
        .collect();
    assert_eq!(outcomes, vec![(1, "deployed"), (2, "deployed"), (3, "rolled_back")], "{history:#}");

    // 4. Back to the first deploy's build: its files return, and the file the
    //    second deploy brought is taken away - with `del`, on a path written
    //    with forward slashes.
    let said = ok(data, &["rollback", "web-win", "--to", "1"]);
    assert_landed(&site, FIRST_BUILD);
    assert_absent(&site, "assets/new.js");
    assert!(said.contains("Removed 1 file the newer builds added"), "{said}");

    // 5. A cleared directory keeps nothing the build does not have.
    std::fs::write(site.join("stray.txt"), "left by hand\n").unwrap();
    build(&dist, SECOND_BUILD);
    ok(data, &["deploy", "web-win", "--no-build", "--clear"]);
    assert_landed(&site, SECOND_BUILD);
    assert_absent(&site, "stray.txt");

    // 6. The env file is told apart from the build's files, and what somebody
    //    changed in it by hand is named before a deploy writes over it.
    ok(data, &["target", "edit", "web-win", "--env-file", ".env"]);
    ok(data, &["env", "set", "FIRST=1", "SECOND=2", "--app", "web", "--server", "win"]);
    let compare = || json(data, &["deploy", "web-win", "--no-build", "--diff", "--json"])[0].clone();
    assert_eq!(compare()["env_file"]["state"], "missing");
    ok(data, &["deploy", "web-win", "--no-build"]);
    let compared = compare();
    assert_eq!(compared["env_file"]["state"], "same", "{compared:#}");
    assert!(!compared["extra"].to_string().contains(".env"), "{compared:#}");
    std::fs::write(site.join(".env"), "FIRST=1\r\nSECOND=by hand\r\nTHIRD=3\r\n").unwrap();
    let compared = compare();
    assert_eq!(compared["env_file"]["updated"], serde_json::json!(["SECOND"]), "{compared:#}");
    assert_eq!(compared["env_file"]["removed"], serde_json::json!(["THIRD"]), "{compared:#}");
    let output = turnout(data).args(["doctor", "--server", "win", "--json"]).output().unwrap();
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{err}: {}", printed(&output)));
    let found = view["checks"].as_array().unwrap().iter().find(|check| check["check"] == "stand_env");
    assert_eq!(found.map(|check| check["state"].clone()), Some("warn".into()), "{view:#}");
}

/// Wait for something another process is to do; how long says what for.
fn wait_until(what: &str, seconds: u64, done: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !done() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(seconds),
            "{what} did not happen in {seconds} s"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A restart is not the connection's: it runs to its end when the connection
/// goes half-way, whichever side it goes on, and for an ordinary account as
/// for an administrator.
///
/// OpenSSH ends everything a session started when the session goes, and up to
/// v1.9 the restart was the session's: a laptop closed in the middle of it
/// left the stand on new files and an old process.
#[test]
#[ignore = "needs the Windows server tools/ci/windows-sshd.ps1 stands up"]
fn a_restart_outlives_the_connection_that_started_it() {
    let stand = Stand::from_env();
    // The network goes between turnout and sshd, on cue.
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let tear = runtime.block_on(lacodda_tear::Tear::start(stand.ssh.parse().unwrap())).unwrap();
    let data = catalog(&stand);
    let data = data.path();
    ok(data, &["server", "edit", "win", "--host", &tear.addr().to_string()]);
    let project = data.join("project");
    let dist = project.join("dist");
    build(&dist, FIRST_BUILD);
    ok(data, &["app", "add", "web", "--path", &project.display().to_string(), "--dist", "dist"]);

    for (credential, account) in [("admin", &stand.admin), ("user", &stand.user)] {
        add_login(data, credential, account);
        let home = printed_by(
            data,
            &[
                "exec",
                "win",
                "--credential",
                credential,
                "--",
                stand.says("echo %USERPROFILE%", "$env:USERPROFILE"),
            ],
        );
        let home = PathBuf::from(home.lines().last().unwrap().trim());
        let site = home.join("outlives");
        let runs = home.join(".turnout").join("runs");
        // Ten seconds, a word before them and a word after.
        let restart = stand.says(
            "echo begun>begun.txt& echo step one& ping -n 11 127.0.0.1 >nul & echo ended>ended.txt& echo step two",
            "Set-Content begun.txt begun; 'step one'; Start-Sleep 10; Set-Content ended.txt ended; 'step two'",
        );
        ok(data, &["path", "add", credential, "--dir", &site.display().to_string(), "--restart", restart]);
        let target = format!("web-{credential}");
        ok(
            data,
            &[
                "target",
                "add",
                &target,
                "--app",
                "web",
                "--server",
                "win",
                "--credential",
                credential,
                "--path",
                credential,
            ],
        );
        let (begun, ended) = (site.join("begun.txt"), site.join("ended.txt"));
        let deploy = || {
            let _ = std::fs::remove_file(&begun);
            let _ = std::fs::remove_file(&ended);
            let child = common::turnout_process(data)
                .args(["deploy", &target, "--no-build"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            wait_until("the restart's start", 60, || begun.exists());
            child
        };

        // The name of the restart's run is in the deploy's record for as long
        // as nobody has seen it end: the other tests restart things as the
        // same account, so the directory alone does not say whose is whose.
        let record = || -> serde_json::Value {
            let newest = std::fs::read_dir(data.join("deploys"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|kind| kind == "json"))
                .max()
                .unwrap();
            serde_json::from_str(&std::fs::read_to_string(newest).unwrap()).unwrap()
        };
        let running = || -> String {
            wait_until("the run's name in the record", 30, || record()["running"].is_string());
            record()["running"].as_str().unwrap().to_string()
        };
        let left = |run: &str| -> Vec<String> {
            std::fs::read_dir(&runs)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with(run))
                .collect()
        };

        // The network goes for a moment: turnout dials again, reads on, and
        // the deploy ends as if nothing had been.
        let child = deploy();
        let run = running();
        assert!(!left(&run).is_empty() && !ended.exists(), "the restart was over before the connection was cut");
        tear.cut(lacodda_tear::Cut::Now);
        let output = child.wait_with_output().unwrap();
        let said = printed(&output);
        assert!(output.status.success(), "{credential}: {said}");
        assert!(ended.exists(), "{credential}: turnout did not wait for the restart: {said}");
        assert!(left(&run).is_empty(), "{credential}: a finished run leaves nothing behind: {:?}", left(&run));
        assert!(record()["running"].is_null(), "{:#}", record());

        // This side goes for good, as with a closed laptop: the restart runs
        // on, and `turnout restart` waits for that one.
        let mut child = deploy();
        let run = running();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!ended.exists(), "the restart was over before turnout was killed");
        let said = ok(data, &["restart", &target]);
        assert!(ended.exists() && said.contains("step two"), "{credential}: {said}");
        assert!(left(&run).is_empty(), "{credential}: another one was started over it: {:?}", left(&run));
        assert_eq!(record()["outcome"], "deployed", "{credential}: {:#}", record());
    }
}

/// A group goes to a Windows server as one: the front end that went out is
/// taken back when the API after it fails its check - through the history
/// where this machine knows what the stand ran, and from a backup where it
/// does not.
#[test]
#[ignore = "needs the Windows server tools/ci/windows-sshd.ps1 stands up"]
fn a_group_is_deployed_whole_or_not_at_all() {
    let stand = Stand::from_env();
    let data = catalog(&stand);
    let data = data.path();
    add_login(data, "admin", &stand.admin);
    let root = stand.dir.join("a group");
    let _ = std::fs::remove_dir_all(&root);
    let site = |app: &str| root.join(app);
    let dist = |app: &str| data.join(app).join("dist");
    for app in ["web", "api"] {
        build(&dist(app), FIRST_BUILD);
        ok(data, &["path", "add", app, "--dir", &site(app).display().to_string()]);
        ok(data, &["app", "add", app, "--path", &data.join(app).display().to_string(), "--dist", "dist"]);
        let target = format!("{app}-win");
        ok(
            data,
            &[
                "target",
                "add",
                &target,
                "--app",
                app,
                "--server",
                "win",
                "--credential",
                "admin",
                "--path",
                app,
            ],
        );
    }
    ok(
        data,
        &["target", "edit", "api-win", "--health-command", "findstr ok health.txt", "--health-wait", "4"],
    );
    ok(data, &["group", "add", "front", "--app", "web", "--app", "api"]);

    let said = ok(data, &["deploy", "--group", "front@win", "--no-build"]);
    assert!(said.contains("Deployed front@win: web-win, api-win."), "{said}");
    assert_landed(&site("web"), FIRST_BUILD);

    // This machine's own deploy: the build of #1 goes out again.
    std::fs::write(site("web").join("upload.txt"), "the app's own\n").unwrap();
    build(&dist("web"), SECOND_BUILD);
    build(&dist("api"), BROKEN_BUILD);
    let said = fails(data, &["consist", "front@win", "--no-build"]);
    assert!(said.contains("web-win  back on the build of #1"), "{said}");
    for app in ["web", "api"] {
        assert_landed(&site(app), FIRST_BUILD);
    }
    assert_absent(&site("web"), "assets/new.js");
    assert!(site("web").join("upload.txt").exists(), "{said}");
    assert!(backups(&site("web")).is_empty(), "no backup was needed: {:?}", backups(&site("web")));

    // Edited on the server since: it is that which comes back.
    std::fs::write(site("web").join("index.html"), "by hand\n").unwrap();
    let said = fails(data, &["consist", "front@win", "--no-build"]);
    assert!(said.contains("back from the backup"), "{said}");
    assert_landed(&site("web"), &[("index.html", "by hand\n"), ("assets/app.js", "console.log('first');\n")]);
    assert_absent(&site("web"), "assets/new.js");

    let history = json(data, &["history", "front@win", "--json"]);
    let ends: Vec<(u64, &str, &serde_json::Value)> = history
        .as_array()
        .unwrap()
        .iter()
        .map(|deploy| (deploy["id"].as_u64().unwrap(), deploy["outcome"].as_str().unwrap(), &deploy["undone_by"]))
        .collect();
    let never = serde_json::Value::Null;
    assert_eq!(
        ends,
        vec![
            (1, "deployed", &never),
            (2, "deployed", &never),
            (3, "deployed", &never),
            (4, "rolled_back", &never),
            (5, "deployed", &never),
            (6, "rolled_back", &serde_json::json!(7)),
            (7, "rolled_back", &never),
        ],
        "{history:#}"
    );

    // Both go through this time, and the pair turns out wrong all the same:
    // one command takes back the two of them.
    build(&dist("api"), SECOND_BUILD);
    ok(data, &["consist", "front@win", "--no-build"]);
    for app in ["web", "api"] {
        assert_landed(&site(app), SECOND_BUILD);
    }
    let said = ok(data, &["rollback", "--group", "front@win"]);
    for app in ["web", "api"] {
        assert_landed(&site(app), FIRST_BUILD);
        assert_absent(&site(app), "assets/new.js");
    }
    assert!(site("web").join("upload.txt").exists(), "what is not a build's stays: {said}");
}

/// The private key turnout generated for `credential`, which `key setup`
/// leaves in the home of whoever ran it; removed when the test is done.
struct GeneratedKey(PathBuf);

impl GeneratedKey {
    fn of(credential: &str) -> Self {
        let home = directories::UserDirs::new().unwrap().home_dir().to_path_buf();
        Self(home.join(".ssh").join(format!("id_ed25519_{credential}")))
    }

    fn public(&self) -> String {
        std::fs::read_to_string(format!("{}.pub", self.0.display())).unwrap().trim().to_string()
    }
}

impl Drop for GeneratedKey {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}.pub", self.0.display()));
    }
}

/// Rotate the key of `credential` on `win` and prove the outcome on the
/// server: the new key signs in, the old one does not, and the file sshd
/// reads - `type`d by the account itself - holds the new key once and the old
/// one nowhere. Returns the file, for what else a test wants to see in it.
fn rotate_and_prove(stand: &Stand, data: &Path, credential: &str, account: &Account, first: &GeneratedKey, file: &str) -> String {
    // The rotation goes to every server the credential signs in to.
    ok(data, &["server", "edit", "win", "--credential", credential]);
    let old_public = first.public();
    let rotated = GeneratedKey(first.0.with_file_name(format!("id_ed25519_{credential}_2")));
    // Nobody to ask: a rotation wants a yes.
    let said = fails(data, &["key", "rotate", credential]);
    assert!(said.contains("--yes"), "{said}");
    let said = ok(data, &["key", "rotate", credential, "--yes"]);
    for line in ["The new key is authorized as", "The new key signs in as", "The old key no longer signs in as"] {
        assert!(said.contains(line), "{line}:\n{said}");
    }
    let shown = json(data, &["credential", "show", credential, "--json"]);
    assert_eq!(PathBuf::from(shown["key"].as_str().unwrap()), rotated.0, "{shown}");
    ok(data, &["key", "check", "win", "--credential", credential]);

    // The old key is a key like any other now: one the server does not know.
    let old = format!("{credential}-old");
    ok(
        data,
        &["credential", "add", &old, "--user", &account.user, "--key", &first.0.display().to_string()],
    );
    let refused = fails(data, &["key", "check", "win", "--credential", &old]);
    assert!(refused.contains("cannot sign in"), "{refused}");

    let held = ok(data, &["exec", "win", "--credential", credential, "--", &format!("type {file}")]);
    let body = |public: &str| public.split_whitespace().nth(1).unwrap().to_string();
    assert_eq!(held.matches(&body(&rotated.public())).count(), 1, "the new key, once:\n{held}");
    assert_eq!(held.matches(&body(&old_public)).count(), 0, "the old key, nowhere:\n{held}");
    let (cmd, powershell) = (
        format!("if exist {file}.turnout-new echo left-behind"),
        format!("if (Test-Path {file}.turnout-new) {{ 'left-behind' }}"),
    );
    let beside = printed_by(data, &["exec", "win", "--credential", credential, "--", stand.says(&cmd, &powershell)]);
    assert!(!beside.contains("left-behind"), "the file written beside it is gone");
    held
}

/// A target that names an env file has it written from the app's variables
/// for the server: after the build, before the restart, again into a cleared
/// directory, and into a directory of its own that nothing has made.
#[test]
#[ignore = "needs the Windows server tools/ci/windows-sshd.ps1 stands up"]
fn a_deploy_writes_the_stand_its_variables() {
    let stand = Stand::from_env();
    let data = catalog(&stand);
    let data = data.path();
    let root = stand.dir.join("env file");
    let _ = std::fs::remove_dir_all(&root);
    let site = root.join("my site");
    let project = data.join("project");
    build(&project.join("dist"), FIRST_BUILD);

    add_login(data, "admin", &stand.admin);
    ok(data, &["server", "edit", "win", "--credential", "admin"]);
    // The restart copies the file as it finds it: proof it was there first.
    ok(
        data,
        &[
            "path",
            "add",
            "site",
            "--dir",
            &site.display().to_string(),
            "--restart",
            stand.says("copy /y .env seen-by-restart.txt >nul", "Copy-Item .env seen-by-restart.txt -Force"),
        ],
    );
    ok(data, &["app", "add", "web", "--path", &project.display().to_string(), "--dist", "dist"]);
    ok(
        data,
        &[
            "target",
            "add",
            "web-win",
            "--app",
            "web",
            "--server",
            "win",
            "--credential",
            "admin",
            "--path",
            "site",
            "--env-file",
            ".env",
        ],
    );
    ok(
        data,
        &[
            "env",
            "set",
            "DATABASE_URL=postgres://app:pa$$w0rd@db/app",
            "GREETING=two words & 100% <more>",
            "--app",
            "web",
            "--server",
            "win",
        ],
    );

    let said = ok(data, &["deploy", "web-win", "--no-build"]);
    assert!(said.contains("Wrote 2 variables to"), "{said}");
    assert_landed(&site, FIRST_BUILD);
    let written = std::fs::read_to_string(site.join(".env")).unwrap();
    assert!(written.starts_with("# Written by turnout on every deploy of 'web' to 'win'"), "{written}");
    assert!(
        written.ends_with("DATABASE_URL='postgres://app:pa$$w0rd@db/app'\nGREETING='two words & 100% <more>'\n"),
        "{written}"
    );
    assert_eq!(
        std::fs::read_to_string(site.join("seen-by-restart.txt")).unwrap(),
        written,
        "the restart read the file"
    );

    // The file says what the set says, into a cleared directory too.
    ok(data, &["env", "remove", "GREETING", "--app", "web", "--server", "win", "--yes"]);
    let said = ok(data, &["deploy", "web-win", "--no-build", "--clear"]);
    assert!(said.contains("Wrote 1 variable to"), "{said}");
    let written = std::fs::read_to_string(site.join(".env")).unwrap();
    assert!(written.contains("DATABASE_URL=") && !written.contains("GREETING"), "{written}");

    // A file of its own, outside the deploy directory, in a directory with a
    // space in its name that nothing has made yet.
    let outside = root.join("etc dir").join("web.env");
    ok(data, &["target", "edit", "web-win", "--env-file", &outside.display().to_string()]);
    // The restart still copies `.env`, which the deploy before left there.
    let said = ok(data, &["deploy", "web-win", "--no-build"]);
    assert!(said.contains(&format!("Wrote 1 variable to {}", outside.display())), "{said}");
    assert!(
        std::fs::read_to_string(&outside)
            .unwrap()
            .contains("DATABASE_URL='postgres://app:pa$$w0rd@db/app'")
    );
}

/// A credential name no earlier run left a key file behind for.
fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", std::process::id())
}

fn credential_auth(data: &Path, credential: &str) -> String {
    json(data, &["credential", "show", credential, "--json"])["auth"].as_str().unwrap().to_string()
}

/// OpenSSH on Windows reads one shared file for every administrator. Two of
/// them set up keys in turn: the second must be able to add to the file the
/// first one created, and sshd must still accept it for both.
#[test]
#[ignore = "needs the Windows server tools/ci/windows-sshd.ps1 stands up"]
fn administrators_share_one_key_file_and_each_signs_in_with_their_own_key() {
    let stand = Stand::from_env();
    let data = catalog(&stand);
    let data = data.path();
    let first = fresh("first");
    add_login(data, &first, &stand.admin);
    let second = "second";
    add_login(data, second, &stand.second_admin);

    // The first administrator's key is generated by turnout.
    let generated = GeneratedKey::of(&first);
    let said = ok(data, &["key", "setup", "win", "--credential", &first]);
    assert!(said.contains("administrators_authorized_keys"), "{said}");
    assert!(said.contains("The key signs in"), "{said}");
    assert_eq!(credential_auth(data, &first), "key");

    // The second brings a key ssh-keygen made, and appends to the same file.
    let keys = tempfile::tempdir().unwrap();
    let own_key = keys.path().join("id_ed25519");
    let status = std::process::Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "second-admin", "-f"])
        .arg(&own_key)
        .status()
        .unwrap();
    assert!(status.success());
    let said = ok(data, &["key", "setup", "win", "--credential", second, "--key", &own_key.display().to_string()]);
    assert!(said.contains("The key signs in"), "{said}");
    assert_eq!(credential_auth(data, second), "key");

    // Both still sign in - the second install must not have locked out the first.
    ok(data, &["key", "check", "win", "--credential", &first]);
    ok(data, &["key", "check", "win", "--credential", second]);
    let said = ok(data, &["exec", "win", "--credential", &first, "--", "whoami"]);
    assert!(said.to_lowercase().contains(&stand.admin.user.to_lowercase()), "{said}");
    let said = ok(data, &["exec", "win", "--credential", second, "--", "whoami"]);
    assert!(said.to_lowercase().contains(&stand.second_admin.user.to_lowercase()), "{said}");

    // Setting up again changes nothing: the key is recognized, not appended twice.
    let said = ok(data, &["key", "setup", "win", "--credential", &first]);
    assert!(said.contains("already authorized"), "{said}");

    // The file is the administrators' own: any administrator reads it, as
    // this test does, and each key is in it once.
    let shared = std::fs::read_to_string(r"C:\ProgramData\ssh\administrators_authorized_keys").unwrap();
    let own_public = std::fs::read_to_string(format!("{}.pub", own_key.display())).unwrap();
    for public in [generated.public(), own_public.trim().to_string()] {
        let body = public.split_whitespace().nth(1).unwrap();
        assert_eq!(shared.matches(body).count(), 1, "{public} in:\n{shared}");
    }

    // The first administrator's key is rotated. The file is everybody's: the
    // second administrator's key stays in it, and sshd still reads it for
    // both - replaced whole, it has kept the ACL it is only read under.
    let held = rotate_and_prove(
        &stand,
        data,
        &first,
        &stand.admin,
        &generated,
        r"C:\ProgramData\ssh\administrators_authorized_keys",
    );
    let body = own_public.split_whitespace().nth(1).unwrap();
    assert_eq!(held.matches(body).count(), 1, "the other administrator's key stays:\n{held}");
    ok(data, &["key", "check", "win", "--credential", second]);
}

/// An account outside the administrators keeps its key in its own profile.
#[test]
#[ignore = "needs the Windows server tools/ci/windows-sshd.ps1 stands up"]
fn an_ordinary_account_keeps_its_key_in_its_own_profile() {
    let stand = Stand::from_env();
    let data = catalog(&stand);
    let data = data.path();
    let credential = fresh("ordinary");
    add_login(data, &credential, &stand.user);

    let generated = GeneratedKey::of(&credential);
    let said = ok(data, &["key", "setup", "win", "--credential", &credential]);
    assert!(!said.contains("administrators_authorized_keys"), "{said}");
    assert!(said.contains(r"\.ssh\authorized_keys"), "{said}");
    assert!(said.contains("The key signs in"), "{said}");
    assert_eq!(credential_auth(data, &credential), "key");

    // Signed in by key, the account reads its own file back.
    let own_file = stand.says(r"%USERPROFILE%\.ssh\authorized_keys", r"$env:USERPROFILE\.ssh\authorized_keys");
    let said = ok(data, &["exec", "win", "--credential", &credential, "--", &format!("type {own_file}")]);
    let body = generated.public().split_whitespace().nth(1).unwrap().to_string();
    assert_eq!(said.matches(&body).count(), 1, "{said}");

    // A server the key is not on - its file gone, as on a second server. The
    // credential already signs in by key, and the server refuses that key:
    // the setup signs in with the password still stored and puts it there.
    // Up to v1.6 it stopped at the refused key.
    ok(data, &["exec", "win", "--credential", &credential, "--", &format!("del {own_file}")]);
    let said = fails(data, &["key", "check", "win", "--credential", &credential]);
    assert!(said.contains("rejected the credential"), "{said}");
    let said = ok(data, &["key", "setup", "win", "--credential", &credential]);
    assert!(said.contains("signing in with the stored password"), "{said}");
    assert!(said.contains("The key signs in"), "{said}");
    ok(data, &["key", "check", "win", "--credential", &credential]);

    // And replaces it there.
    rotate_and_prove(&stand, data, &credential, &stand.user, &generated, own_file);
}
