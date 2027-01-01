use assert_cmd::Command;
use predicates::prelude::*;

mod common;
use common::{clipboard, clipboard_file, toast_file, turnout, turnout_process};

/// The settings schema this build migrates to, read from its source: a test
/// that waits for a finished migration then holds for every later schema.
fn current_schema() -> u32 {
    let source = include_str!("../src/migrate.rs");
    let line = source
        .lines()
        .find_map(|line| line.trim().strip_prefix("pub const CURRENT_VERSION: u32 = "))
        .expect("src/migrate.rs names CURRENT_VERSION");
    line.trim_end_matches(';').parse().unwrap()
}

/// The `schema_version` a data directory's meta.json says.
fn schema_of(dir: &std::path::Path) -> u64 {
    let meta = std::fs::read_to_string(dir.join("meta.json")).unwrap();
    let meta: serde_json::Value = serde_json::from_str(&meta).unwrap();
    meta["schema_version"].as_u64().unwrap_or_else(|| panic!("{meta}"))
}

/// The notifications turnout has sent in this data directory, oldest first.
fn toasts(data_dir: &std::path::Path) -> Vec<serde_json::Value> {
    match std::fs::read_to_string(toast_file(data_dir)) {
        Ok(text) => text.lines().map(|line| serde_json::from_str(line).unwrap()).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => panic!("cannot read the toasts: {err}"),
    }
}

#[test]
fn status_before_setup_reports_uninitialized() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("Not set up yet"));
}

#[test]
fn setup_creates_data_directory_and_meta() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    turnout(&data)
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ready to store"));
    assert!(data.join("meta.json").exists());
}

#[test]
fn setup_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    turnout(dir.path())
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("already set up"));
}

/// The whole way out of a schema-1 directory, end to end.
///
/// Every refusal tells the user to run `setup`, so `setup` has to be the one
/// command that works there - and the walkthrough it points at has to actually
/// get them to a usable catalog.
#[test]
fn setup_clears_the_way_out_of_a_refused_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("meta.json"), r#"{"schema_version": 1}"#).unwrap();
    std::fs::write(dir.path().join("servers.json"), r#"[{"name":"staging","url":"https://staging.example.com"}]"#).unwrap();

    // Any ordinary command refuses - with a non-zero exit, since it did not do
    // what was asked - and names the way forward.
    turnout(dir.path())
        .arg("status")
        .assert()
        .failure()
        .stderr(predicate::str::contains("turnout setup"));

    // `setup` must not answer "already set up" here - that was the dead end.
    turnout(dir.path())
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("older turnout").and(predicate::str::contains("already set up").not()));

    // And now the catalog is usable: the old values are readable beside it.
    assert!(
        dir.path().join("settings-backup-v1").join("servers.json").is_file(),
        "the values being re-entered must survive"
    );
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("servers      staging"));
}

/// Every schema after 1 migrates by itself, and `setup` - which the getting
/// started page tells everyone to run - must migrate it too, not take it for
/// one to start over from. Until v0.27 `setup --yes` on a v0.20 directory
/// moved every catalog aside and left an empty one.
#[test]
fn setup_migrates_an_older_directory_instead_of_retiring_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("meta.json"), r#"{"schema_version": 5}"#).unwrap();
    std::fs::write(
        dir.path().join("servers.json"),
        r#"[{"name":"staging","url":"https://staging.example.com","port":22,"accept_invalid_certs":false}]"#,
    )
    .unwrap();

    turnout(dir.path())
        .args(["setup", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("already set up").and(predicate::str::contains("older turnout").not()));
    let entries: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !entries.iter().any(|name| name.starts_with("settings-backup")),
        "nothing was retired: {entries:?}"
    );
    assert_eq!(schema_of(dir.path()), u64::from(current_schema()));
    turnout(dir.path())
        .args(["server", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("staging"));
}

/// A marker that cannot be read says so - it is not taken for schema 1,
/// which would point at the v0.9 walkthrough and offer to retire the catalog.
#[test]
fn an_unreadable_settings_marker_is_named_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    std::fs::write(dir.path().join("meta.json"), "").unwrap();
    turnout(dir.path())
        .arg("status")
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not say which schema").and(predicate::str::contains("0.8").not()));
    turnout(dir.path()).args(["setup", "--yes"]).assert().failure();
    assert!(!dir.path().join("settings-backup-v1").exists());
}

/// Declining leaves everything exactly as it was - a user who ran `setup` to
/// see what it says must not lose their catalogs to that.
#[test]
fn setup_on_a_refused_directory_changes_nothing_unless_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("meta.json"), r#"{"schema_version": 1}"#).unwrap();
    std::fs::write(dir.path().join("servers.json"), r#"[{"name":"staging"}]"#).unwrap();

    // No terminal to confirm on, and `--yes` withheld: the prompt cannot be
    // answered, so nothing may be touched.
    turnout(dir.path()).args(["setup"]).assert().failure();
    assert_eq!(std::fs::read_to_string(dir.path().join("servers.json")).unwrap(), r#"[{"name":"staging"}]"#);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("meta.json")).unwrap(),
        r#"{"schema_version": 1}"#,
        "the schema marker must not move without confirmation"
    );
}

#[test]
fn status_after_setup_shows_overview() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("Gateway  not running").and(predicate::str::contains("none yet - add one with `turnout app add`")));
}

/// Initialized data dir + a project directory to register as an app.
fn workspace() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    (dir, project)
}

/// Found by the v0.27 field run on Linux: a Vite app added with flags got
/// `TURNOUT_GATEWAY_URL` in its dotenv file - a name Vite never hands to the
/// browser code - and no build directory, so its first deploy refused. Flags
/// get what the form proposes; a flag still has the last word.
#[test]
fn a_vite_app_added_by_flags_gets_what_vite_reads() {
    let (dir, project) = workspace();
    std::fs::create_dir(project.join("public")).unwrap();
    std::fs::write(
        project.join("package.json"),
        r#"{"scripts":{"dev":"vite","build":"vite build"},"devDependencies":{"vite":"^8"}}"#,
    )
    .unwrap();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .assert()
        .success()
        .stdout(predicate::str::contains("VITE_API_URL=http://localhost:"));
    let apps = read_apps(dir.path());
    assert_eq!(apps[0]["gateway_env"], "VITE_API_URL", "{apps:?}");
    assert_eq!(apps[0]["dist_dir"], "dist", "not `public`, Vite's static sources: {apps:?}");

    turnout(dir.path())
        .args(["app", "add", "other", "--path"])
        .arg(&project)
        .args(["--env-var", "API_BASE", "--dist", "out"])
        .assert()
        .success();
    let other = read_apps(dir.path()).into_iter().find(|app| app["name"] == "other").unwrap();
    assert_eq!(other["gateway_env"], "API_BASE");
    assert_eq!(other["dist_dir"], "out");
}

#[test]
fn app_crud_roundtrip() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7100"])
        .assert()
        .success()
        .stdout(predicate::str::contains("'myapp' added"));
    turnout(dir.path())
        .args(["app", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp").and(predicate::str::contains(":7100")));
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("localhost:7100"));
    turnout(dir.path()).args(["app", "remove", "myapp", "--yes"]).assert().success();
    turnout(dir.path())
        .args(["app", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No apps yet"));
}

#[test]
fn app_add_rejects_duplicates_and_bad_names() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));
    turnout(dir.path())
        .args(["app", "add", "My App", "--path"])
        .arg(&project)
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid name"));
}

#[test]
fn app_add_detects_npm_commands() {
    let (dir, project) = workspace();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    turnout(dir.path()).args(["app", "add", "webapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["app", "show", "webapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("npm run dev"));
}

/// Real scripts beat conventions: a Vue-style project calls its dev script
/// `serve`, and scripts that fill no role stay reachable through `run`.
#[test]
fn app_add_maps_package_json_scripts_to_roles() {
    let (dir, project) = workspace();
    std::fs::write(
        project.join("package.json"),
        r#"{"scripts":{"serve":"vue-cli-service serve","build":"vue-cli-service build","storybook":"start-storybook"}}"#,
    )
    .unwrap();
    std::fs::write(project.join("pnpm-lock.yaml"), "").unwrap();
    turnout(dir.path()).args(["app", "add", "webapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["app", "show", "webapp"]).assert().success().stdout(
        predicate::str::contains("dev")
            .and(predicate::str::contains("pnpm serve"))
            .and(predicate::str::contains("pnpm storybook")),
    );
}

#[test]
fn app_edit_updates_commands_and_port() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["app", "edit", "myapp", "--port", "7200", "--command", "deploy=echo deploy"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("localhost:7200").and(predicate::str::contains("echo deploy")));
}

#[cfg(windows)]
#[test]
fn app_add_canonicalizes_the_drive_letter() {
    let (dir, project) = workspace();
    let display = project.display().to_string();
    // A lowercase drive letter would reach dev servers as a lowercase cwd
    // and break them (Vite resolves imports against it).
    let lowercase = format!("{}{}", display[..1].to_lowercase(), &display[1..]);
    turnout(dir.path()).args(["app", "add", "myapp", "--path", &lowercase]).assert().success();
    let canonical = std::fs::canonicalize(&project).unwrap().display().to_string();
    let canonical = canonical.strip_prefix(r"\\?\").unwrap_or(&canonical).to_string();
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains(&canonical));
}

#[test]
fn app_add_refuses_a_port_another_app_holds() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", "7001"])
        .assert()
        .success();
    // Two apps on one port used to be accepted and only surface as the
    // gateway dying on its second bind, after `start` had reported success.
    turnout(dir.path())
        .args(["app", "add", "admin", "--path"])
        .arg(&project)
        .args(["--port", "7001"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("port 7001 is already used by app 'web'"));
    turnout(dir.path())
        .args(["app", "add", "admin", "--path"])
        .arg(&project)
        .args(["--port", "7002"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "edit", "admin", "--port", "7001"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already used by app 'web'"));
    // Keeping its own port is not a clash.
    turnout(dir.path()).args(["app", "edit", "web", "--port", "7001"]).assert().success();
}

/// A pinned port needs nothing handed out. `app add` used to hand out a
/// gateway port before it looked at `--port`, so with the range full it
/// refused `--port 8000` - telling the user to pin one with `--port`.
#[test]
fn a_pinned_gateway_port_needs_no_free_one_in_the_range() {
    let (dir, project) = workspace();
    let full: Vec<serde_json::Value> = (7100..=7999u16)
        .map(|port| serde_json::json!({"name": format!("app-{port}"), "path": project.display().to_string(), "gateway_port": port}))
        .collect();
    std::fs::write(dir.path().join("apps.json"), serde_json::to_string(&full).unwrap()).unwrap();
    turnout(dir.path())
        .args(["app", "add", "spare", "--path"])
        .arg(&project)
        .assert()
        .failure()
        .stderr(predicate::str::contains("no free port in 7100-7999").and(predicate::str::contains("900 held by apps")));
    turnout(dir.path())
        .args(["app", "add", "pinned", "--path"])
        .arg(&project)
        .args(["--port", "8000"])
        .assert()
        .success();
    assert_eq!(gateway_port_of(dir.path(), "pinned"), 8000);

    // A dev port pinned in the gateway range is not handed out as the same
    // app's gateway port.
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--dev-port", "7100"])
        .assert()
        .success();
    assert_ne!(gateway_port_of(dir.path(), "web"), 7100);
}

/// Gateway and dev ports share one list, pinned by hand as when handed out.
/// Each kind used to be checked against its own kind only: a dev port on
/// another app's gateway port was accepted, and the gateway's listener and
/// the dev server fought over it.
#[test]
fn a_pinned_port_is_checked_against_both_kinds() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", "7150", "--dev-port", "5150"])
        .assert()
        .success();
    for (flag, port, kind) in [("--dev-port", "7150", "gateway port"), ("--port", "5150", "dev port")] {
        turnout(dir.path())
            .args(["app", "add", "api", "--path"])
            .arg(&project)
            .args([flag, port])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!("port {port} is already used by app 'web' as its {kind}")));
    }
    turnout(dir.path()).args(["app", "add", "api", "--path"]).arg(&project).assert().success();
    for (flag, port) in [("--dev-port", "7150"), ("--port", "5150")] {
        turnout(dir.path())
            .args(["app", "edit", "api", flag, port])
            .assert()
            .failure()
            .stderr(predicate::str::contains("already used by app 'web'"));
    }
    // An app's own two ports are one list too - and a swap is not a clash.
    turnout(dir.path())
        .args(["app", "edit", "web", "--dev-port", "7150"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("both the gateway port and the dev port of 'web'"));
    turnout(dir.path())
        .args(["app", "edit", "web", "--port", "5150", "--dev-port", "7150"])
        .assert()
        .success();
    assert_eq!(gateway_port_of(dir.path(), "web"), 5150);
}

#[test]
fn gateway_refuses_a_port_two_apps_share() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", "7001"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "admin", "--path"])
        .arg(&project)
        .args(["--port", "7002"])
        .assert()
        .success();
    // The CLI no longer lets this happen; a hand-edited catalog still can.
    let apps = dir.path().join("apps.json");
    let edited = std::fs::read_to_string(&apps).unwrap().replace("7002", "7001");
    std::fs::write(&apps, edited).unwrap();
    for command in [["gateway", "run"], ["gateway", "start"]] {
        turnout(dir.path())
            .args(command)
            .assert()
            .failure()
            .stderr(predicate::str::contains("'admin' and 'web' share gateway port 7001"));
    }
    let state = std::fs::read_to_string(dir.path().join("state.json")).unwrap_or_default();
    assert!(!state.contains("\"gateway\""), "a gateway that never started was recorded: {state}");
}

#[test]
fn gateway_start_refuses_a_port_another_process_holds() {
    let (dir, project) = workspace();
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &port.to_string()])
        .assert()
        .success();
    // The spawn would succeed and the child would fail its bind and exit;
    // `start` used to take the spawn for the start and record a pid that was
    // already gone. Now the taken port is named before anything is spawned.
    turnout(dir.path()).args(["gateway", "start"]).assert().failure().stderr(
        predicate::str::contains(format!("port {port} is already in use by "))
            .and(predicate::str::contains(format!("(pid {})", std::process::id())))
            .and(predicate::str::contains("app edit myapp --port")),
    );
    assert!(!dir.path().join("jobs").join("gateway.json").exists(), "a dead gateway was recorded");
}

#[test]
fn gateway_start_and_stop_roundtrip() {
    let (dir, project) = workspace();
    let (port, reservation) = reserved_port();
    let (front, front_reservation) = reserved_port();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &port.to_string()])
        .assert()
        .success();
    drop(reservation);
    drop(front_reservation);
    let _gateway = StopsGateway(dir.path().to_path_buf());
    turnout(dir.path())
        .env("TURNOUT_FRONT_PORT", front.to_string())
        .args(["gateway", "start"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Gateway started")
                .and(predicate::str::contains(format!("http://localhost:{port}")))
                .and(predicate::str::contains(format!("Front door: http://localhost:{front}")))
                .and(predicate::str::contains(format!("myapp: http://myapp.localhost:{front}"))),
        );
    // The door answers, and `status` names it.
    wait_for_port(front);
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("front door  http://localhost:{front}")));
    let status = status_json(dir.path());
    assert_eq!(status["gateway"]["state"], "running", "{status}");
    assert_eq!(status["gateway"]["front_door"], format!("http://localhost:{front}"));
    assert!(
        !status.to_string().contains("token"),
        "the control channel's token must never leave the record: {status}"
    );
    // `start` returned only once the port answered, so this holds at once.
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    assert!(std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(500)).is_ok());
    // The dotenv file was already written by `app add`; `start` finds it in step.
    let env = std::fs::read_to_string(project.join(".env.development.local")).unwrap();
    assert!(env.contains(&format!("TURNOUT_GATEWAY_URL=http://localhost:{port}")), "{env}");
    // The gateway is the first job of the registry: `ps` lists it with its
    // door, and its output is a log like any job's.
    turnout(dir.path()).arg("ps").assert().success().stdout(
        predicate::str::is_match(r"gateway\s+running \(bg\)")
            .unwrap()
            .and(predicate::str::contains(format!("http://localhost:{front}"))),
    );
    turnout(dir.path())
        .args(["logs", "gateway"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("myapp: listening on http://localhost:{port}")));
    turnout(dir.path())
        .args(["gateway", "stop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Gateway stopped"));
    turnout(dir.path())
        .args(["gateway", "stop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not running"));
}

#[test]
fn gateway_stop_forgets_a_record_whose_process_is_gone() {
    let (dir, _project) = workspace();
    let (port, reservation) = reserved_port();
    drop(reservation);
    // A gateway killed from outside (or one that died) leaves its record
    // behind; `stop` used to fail on the kill and leave it to fail again.
    // The pid is the largest one that still fits a C `int`: no process has
    // it, and it stays a positive number in every tool that reads it. The
    // first version of this test used u32::MAX, which `kill` reads as -1 -
    // "signal everything I own" - and the CI runner shut itself down.
    let record = dir.path().join("jobs").join("gateway.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let entry = format!("{{\"work\":{{\"gateway\":{{\"ports\":{{\"{port}\":\"myapp\"}}}}}},\"pid\":2147483647,\"birth\":1,\"started\":1,\"detached\":true}}");
    std::fs::write(&record, entry).unwrap();
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("no longer running"));
    turnout(dir.path())
        .arg("ps")
        .assert()
        .success()
        .stdout(predicate::str::is_match(r"gateway\s+gone").unwrap());
    turnout(dir.path())
        .args(["gateway", "stop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("was no longer running"));
    assert!(!record.exists(), "the stale record survived");
    turnout(dir.path())
        .args(["gateway", "stop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("not running"));
}

/// The header turnout writes above its line; a stable contract, so a file
/// written by one version is recognised by the next.
const ENV_HEADER: &str = "# Managed by turnout - the line below follows the app's gateway port.";

#[test]
fn app_add_writes_the_gateway_line_and_edit_rewrites_it() {
    let (dir, project) = workspace();
    let env_file = project.join(".env.development.local");
    std::fs::write(
        &env_file,
        "VITE_OTHER=1
",
    )
    .unwrap();
    std::fs::write(
        project.join(".gitignore"),
        "node_modules
",
    )
    .unwrap();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7001", "--env-var", "VITE_API_URL"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Wrote").and(predicate::str::contains("VITE_API_URL=http://localhost:7001")));
    // Foreign lines survive, the block lands after them, git ignores the file.
    assert_eq!(
        std::fs::read_to_string(&env_file).unwrap(),
        format!(
            "VITE_OTHER=1

{ENV_HEADER}
VITE_API_URL=http://localhost:7001
"
        )
    );
    assert_eq!(
        std::fs::read_to_string(project.join(".gitignore")).unwrap(),
        "node_modules
.env.development.local
"
    );

    // A new port rewrites the one line; a new name replaces it rather than
    // leaving the old one behind.
    turnout(dir.path()).args(["app", "edit", "myapp", "--port", "7002"]).assert().success();
    turnout(dir.path()).args(["app", "edit", "myapp", "--env-var", "VITE_API"]).assert().success();
    let text = std::fs::read_to_string(&env_file).unwrap();
    assert_eq!(
        text,
        format!(
            "VITE_OTHER=1

{ENV_HEADER}
VITE_API=http://localhost:7002
"
        )
    );
    assert_eq!(text.matches(ENV_HEADER).count(), 1, "the header was written twice");
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Env:      VITE_API -> .env.development.local"));

    // Unsetting the port takes the block out and leaves the rest.
    turnout(dir.path()).args(["app", "edit", "myapp", "--port", "0"]).assert().success();
}

/// A file turnout stops keeping loses turnout's block, and only that. Only
/// the file the app named was rewritten, so the old one kept a stale address:
/// Vite ranks `.env.development.local` above `.env.local`, and after `app
/// remove` the freed port went to the next app - the old project's file then
/// pointed at another app's gateway.
#[test]
fn a_dotenv_file_turnout_stops_keeping_loses_its_block() {
    let (dir, project) = workspace();
    let moved = dir.path().join("moved");
    std::fs::create_dir(&moved).unwrap();
    let first = project.join(".env.development.local");
    std::fs::write(&first, "VITE_OTHER=1\n").unwrap();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    assert!(std::fs::read_to_string(&first).unwrap().contains(ENV_HEADER));

    // Another file: the old one keeps what was there before turnout came.
    turnout(dir.path())
        .args(["app", "edit", "web", "--env-file", ".env.local"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed the gateway line from").and(predicate::str::contains(".env.development.local")));
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "VITE_OTHER=1\n");
    assert!(std::fs::read_to_string(project.join(".env.local")).unwrap().contains(ENV_HEADER));

    // Another directory: the block moves with the app, and a file that held
    // nothing else goes.
    turnout(dir.path()).args(["app", "edit", "web", "--path"]).arg(&moved).assert().success();
    assert!(!project.join(".env.local").exists(), "turnout's own file is gone with its block");
    assert!(std::fs::read_to_string(moved.join(".env.local")).unwrap().contains(ENV_HEADER));

    // Removed from the catalog: nothing of turnout's is left in the project.
    turnout(dir.path()).args(["app", "remove", "web", "--yes"]).assert().success();
    assert!(!moved.join(".env.local").exists());
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "VITE_OTHER=1\n");
}

#[test]
fn app_add_refuses_a_bad_variable_name_and_a_path_for_the_env_file() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7001", "--env-var", "1bad"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not a variable name"));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7001", "--env-file", "sub/.env"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not a file name in the project directory"));
    // A renamed file is written under that name.
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7001", "--env-file", ".env.local"])
        .assert()
        .success();
    assert!(project.join(".env.local").exists());
    assert!(!project.join(".env.development.local").exists());
}

#[test]
fn run_hands_the_gateway_url_to_dev_but_not_to_build() {
    let (dir, project) = workspace();
    // Brackets make an unset variable visible: cmd prints the name back
    // untouched, sh prints nothing.
    let show = if cfg!(windows) {
        "echo [%TURNOUT_GATEWAY_URL%]"
    } else {
        "echo [$TURNOUT_GATEWAY_URL]"
    };
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7001"])
        .args(["--command", &format!("dev={show}"), "--command", &format!("build={show}")])
        .args(["--command", &format!("custom={show}"), "--command", "where=echo {gateway} {gateway_port}"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["dev", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[http://localhost:7001]"));
    turnout(dir.path())
        .args(["run", "custom", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[http://localhost:7001]"));
    // A production bundle must not bake in localhost: `build` gets nothing.
    turnout(dir.path())
        .args(["build", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("http://localhost").not());
    // Placeholders are filled in the command line itself.
    turnout(dir.path())
        .args(["run", "where", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("http://localhost:7001 7001"));
    // Without a port the placeholder is a configuration error, not braces in a
    // shell. An app only gets there by handing its port back with `--port 0`:
    // since v0.18.0 every app is given one when it is added.
    turnout(dir.path())
        .args(["app", "add", "bare", "--path"])
        .arg(&project)
        .args(["--port", "0"])
        .args(["--command", "where=echo {gateway}"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["run", "where", "bare"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no gateway port"));
}

/// The point of v0.18.0: the user names no port and the app still has an
/// address, in the catalog and in the dotenv file the IDE reads.
#[test]
fn an_app_is_given_a_gateway_port_without_being_asked() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "first", "--path"]).arg(&project).assert().success();
    let first = gateway_port_of(dir.path(), "first");
    assert!((7100..=7999).contains(&first), "the port comes from the gateway range, got {first}");
    // The address is in the app's dotenv file straight away - that is the
    // whole reason the port is assigned now rather than on first use.
    let dotenv = std::fs::read_to_string(project.join(".env.development.local")).unwrap();
    assert!(dotenv.contains(&format!("http://localhost:{first}")), "{dotenv}");

    // A second app gets a different one: two apps on one port is a gateway
    // that dies on its second bind.
    let second_project = project.parent().unwrap().join("second");
    std::fs::create_dir_all(&second_project).unwrap();
    turnout(dir.path())
        .args(["app", "add", "second", "--path"])
        .arg(&second_project)
        .assert()
        .success();
    assert_ne!(first, gateway_port_of(dir.path(), "second"));

    // `--port` still pins one, and 0 hands it back.
    turnout(dir.path()).args(["app", "edit", "first", "--port", "7250"]).assert().success();
    assert_eq!(gateway_port_of(dir.path(), "first"), 7250);
    turnout(dir.path()).args(["app", "edit", "first", "--port", "0"]).assert().success();
    let apps = read_apps(dir.path());
    assert!(apps.iter().find(|a| a["name"] == "first").unwrap()["gateway_port"].is_null());
}

/// An app written before v0.18.0 with no gateway port is given one when the
/// data directory is migrated, and an app that has one keeps that number.
#[test]
fn the_migration_fills_the_apps_that_have_no_gateway_port() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "kept", "--path"])
        .arg(&project)
        .args(["--port", "7001"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "filled", "--path"])
        .arg(&project)
        .args(["--port", "0"])
        .assert()
        .success();
    // Wind the directory back to the schema before this release.
    let meta_path = dir.path().join("meta.json");
    let mut meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    meta["schema_version"] = serde_json::json!(3);
    std::fs::write(&meta_path, serde_json::to_string_pretty(&meta).unwrap()).unwrap();

    turnout(dir.path()).args(["app", "list"]).assert().success();

    // The pinned port survives untouched: the number is already in a dotenv
    // file, and renumbering it would be a silent break.
    assert_eq!(gateway_port_of(dir.path(), "kept"), 7001);
    let filled = gateway_port_of(dir.path(), "filled");
    assert!((7100..=7999).contains(&filled), "got {filled}");
}

fn read_apps(home: &std::path::Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(home.join("apps.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn gateway_port_of(home: &std::path::Path, name: &str) -> u16 {
    let apps = read_apps(home);
    let app = apps.iter().find(|a| a["name"] == name).unwrap_or_else(|| panic!("no app '{name}' in {apps:?}"));
    app["gateway_port"]
        .as_u64()
        .unwrap_or_else(|| panic!("app '{name}' has no gateway port: {app}")) as u16
}

#[test]
fn dev_gets_a_port_once_and_hands_it_over() {
    let (dir, project) = workspace();
    let show = if cfg!(windows) { "echo [%PORT%] [{port}]" } else { "echo [$PORT] [{port}]" };
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("dev={show}"), "--command", &format!("other={show}")])
        .assert()
        .success();
    // Before the first `dev` there is no port, and a command asking for one says so.
    turnout(dir.path())
        .args(["run", "other", "myapp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no dev port yet"));
    let first = turnout(dir.path()).args(["dev", "myapp"]).assert().success();
    let out = String::from_utf8(first.get_output().stdout.clone()).unwrap();
    let port: u16 = out.trim().trim_start_matches('[').split(']').next().unwrap().parse().expect(&out);
    assert!((5100..=5999).contains(&port), "{out}");
    assert_eq!(out.trim(), format!("[{port}] [{port}]"), "PORT and {{port}} disagree");
    // The port is fixed: the next `dev` and every other command see the same one.
    turnout(dir.path())
        .args(["dev", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("[{port}] [{port}]")));
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("Address:  http://myapp.localhost (dev server port {port})")));
    // A second app cannot pin the same port; handing it back with 0 frees it.
    turnout(dir.path())
        .args(["app", "add", "other", "--path"])
        .arg(&project)
        .args(["--dev-port", &port.to_string()])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("port {port} is already used by app 'myapp' as its dev port")));
    turnout(dir.path()).args(["app", "edit", "myapp", "--dev-port", "0"]).assert().success();
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("assigned on the first `turnout dev`"));
}

#[test]
fn open_needs_a_running_gateway() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["open", "myapp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the gateway is not running").and(predicate::str::contains("turnout open myapp")));
}

#[test]
fn the_front_door_routes_by_name_and_says_who_is_not_running() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    let (front, front_reservation) = reserved_port();
    let (silent, silent_reservation) = reserved_port();
    spawn_stand(stand_listener);

    // `web` has a dev server (the stand stands in for it), `gone` has a port
    // nobody listens on, `idle` was never started through turnout.
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string(), "--dev-port", &stand_port.to_string()])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "gone", "--path"])
        .arg(&project)
        .args(["--dev-port", &silent.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "idle", "--path"]).arg(&project).assert().success();
    // Vite binds `localhost`, which Node resolves to `::1` first on many
    // machines - the server then answers on IPv6 only. The door dials by
    // name, so it finds it; a fixed 127.0.0.1 called a running Vite "not
    // running" (found with the vue-demo example, v0.16.1). Skipped where
    // the machine has no IPv6 loopback.
    let six = std::net::TcpListener::bind("[::1]:0").ok();
    if let Some(listener) = six.as_ref() {
        let six_port = listener.local_addr().unwrap().port();
        turnout(dir.path())
            .args(["app", "add", "six", "--path"])
            .arg(&project)
            .args(["--dev-port", &six_port.to_string()])
            .assert()
            .success();
    }
    if let Some(listener) = six {
        spawn_stand(listener);
    }

    drop(gateway_reservation);
    drop(front_reservation);
    drop(silent_reservation);
    let child = turnout_process(dir.path())
        .args(["gateway", "run", "--front-port", &front.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let _guard = ChildGuard(child);
    wait_for_port(front);

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let base = format!("http://127.0.0.1:{front}");
        let get = |path: &str, host: String| client.get(format!("{base}{path}")).header("host", host).send();

        // By name to the dev server, with or without the port in the Host.
        let response = get("/hello", "web.localhost".into()).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "hello from the stand");
        let response = get("/hello", format!("web.localhost:{front}")).await.unwrap();
        assert_eq!(response.status(), 200);

        // A redirect to the dev server's own port comes back by name.
        let response = get("/login", format!("web.localhost:{front}")).await.unwrap();
        assert_eq!(response.status(), 302);
        assert_eq!(response.headers()["location"], format!("http://web.localhost:{front}/after"));

        // An IPv6-only dev server is reached by name too.
        if std::net::TcpListener::bind("[::1]:0").is_ok() {
            let response = get("/hello", "six.localhost".into()).await.unwrap();
            assert_eq!(response.status(), 200, "the door did not reach a server listening on ::1 only");
        }

        // Who is not running is said in words, with the command to run.
        for name in ["gone", "idle"] {
            let response = get("/", format!("{name}.localhost")).await.unwrap();
            assert_eq!(response.status(), 503, "{name}");
            let text = response.text().await.unwrap();
            assert!(text.contains(&format!("turnout dev {name}")), "{text}");
        }
        let response = get("/", "nosuch.localhost".into()).await.unwrap();
        assert_eq!(response.status(), 404);
        assert!(response.text().await.unwrap().contains("no app named 'nosuch'"));
        let response = get("/", "localhost".into()).await.unwrap();
        assert_eq!(response.status(), 404);
        assert!(response.text().await.unwrap().contains("names no app"));

        // HMR travels the same door: a websocket by name reaches the dev server.
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://127.0.0.1:{front}/ws").into_client_request().unwrap();
        request.headers_mut().insert("host", "web.localhost".parse().unwrap());
        let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        use futures_util::{SinkExt, StreamExt};
        socket.send(tokio_tungstenite::tungstenite::Message::Text("ping".into())).await.unwrap();
        match socket.next().await.unwrap().unwrap() {
            tokio_tungstenite::tungstenite::Message::Text(text) => assert_eq!(text.as_str(), "echo: ping"),
            other => panic!("expected the echo through the door, got {other:?}"),
        }
    });
}

/// A proxy that passes nothing on and keeps count of who asked it to.
fn counting_proxy() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let count = asked.clone();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = stream.read(&mut [0u8; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    (address, asked)
}

/// With `HTTP_PROXY` set, what goes to this machine - the dev server behind
/// the front door, a stand behind the gateway, the check of that stand - goes
/// straight there. The proxy used to be handed all of it, cookies included.
#[test]
fn a_proxy_is_not_asked_to_pass_anything_to_this_machine() {
    let (dir, project) = workspace();
    let (proxy, asked) = counting_proxy();
    let asked = || asked.load(std::sync::atomic::Ordering::SeqCst);
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    let (front, front_reservation) = reserved_port();
    spawn_stand(stand_listener);
    let through_the_proxy = |command: &mut assert_cmd::Command| {
        for name in ["NO_PROXY", "no_proxy", "http_proxy", "ALL_PROXY", "all_proxy"] {
            command.env_remove(name);
        }
        command.env("HTTP_PROXY", &proxy);
    };

    for (name, url) in [
        ("here", format!("http://127.0.0.1:{stand_port}")),
        ("away", "http://staging.example.com".into()),
    ] {
        turnout(dir.path()).args(["server", "add", name, "--url", &url]).assert().success();
    }
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string(), "--dev-port", &stand_port.to_string()])
        .assert()
        .success();
    let mut checked = turnout(dir.path());
    through_the_proxy(&mut checked);
    checked.args(["use", "web", "here"]).assert().success();
    assert_eq!(asked(), 0, "the stand's check went to the proxy");

    drop(gateway_reservation);
    drop(front_reservation);
    let mut gateway = turnout_process(dir.path());
    for name in ["NO_PROXY", "no_proxy", "http_proxy", "ALL_PROXY", "all_proxy"] {
        gateway.env_remove(name);
    }
    let child = gateway
        .env("HTTP_PROXY", &proxy)
        .args(["gateway", "run", "--front-port", &front.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let _guard = ChildGuard(child);
    wait_for_port(front);
    wait_for_port(gateway_port);

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let hello = |port: u16, host: &str| {
        let request = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://127.0.0.1:{port}/hello"));
        let request = request.header("host", host);
        runtime.block_on(async move { request.send().await.unwrap().status().as_u16() })
    };
    assert_eq!(hello(front, "web.localhost"), 200);
    assert_eq!(hello(gateway_port, "localhost"), 200);
    assert_eq!(asked(), 0, "the gateway or the front door went through the proxy");

    // A stand elsewhere is reached the way the environment says, by the very
    // same gateway: the address decides, not the name it was first met under.
    turnout(dir.path())
        .args(["server", "edit", "here", "--url", "http://staging.example.com"])
        .assert()
        .success();
    assert_eq!(hello(gateway_port, "localhost"), 502);
    assert_eq!(asked(), 1);
    let mut checked = turnout(dir.path());
    through_the_proxy(&mut checked);
    let _ = checked.args(["use", "web", "away"]).output().unwrap();
    assert_eq!(asked(), 2, "a stand elsewhere is asked through the proxy");
}

/// A stand-in for the OpenSSH client: prints the arguments it was given
/// and exits, so a test can see what `turnout ssh` composed without opening
/// a session. Reached through TURNOUT_SSH.
#[cfg(windows)]
fn fake_ssh(dir: &std::path::Path) -> std::path::PathBuf {
    let script = dir.join("fake-ssh.cmd");
    std::fs::write(&script, "@echo %*\r\n").unwrap();
    script
}

/// The script is run once here before it is handed over, retried on
/// ETXTBSY - the cure `a_leftover_binary_from_self_update_is_swept` applies:
/// a test spawning in parallel can inherit the descriptor the script was
/// written through, between its fork and its exec, and executing the script
/// in that window answers "Text file busy". turnout cannot retry its own
/// spawn of the client, so the window is waited out here: once one exec
/// succeeds, the descriptor is closed everywhere and stays closed.
#[cfg(not(windows))]
fn fake_ssh(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("fake-ssh");
    std::fs::write(&script, "#!/bin/sh\necho \"$@\"\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut tries = 0;
    loop {
        match std::process::Command::new(&script).output() {
            Ok(_) => break,
            Err(err) if err.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(err) => panic!("cannot run the fake ssh client: {err}"),
        }
    }
    script
}

#[test]
fn ssh_composes_the_session_from_the_catalogs() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_path(dir.path());
    add_credential(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--credential", "deploy"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    // The shell is known from an earlier deploy: written the way the probe
    // records it, so the session can land in the deploy directory.
    let servers = dir.path().join("servers.json");
    let edited = std::fs::read_to_string(&servers)
        .unwrap()
        .replacen("\"name\": \"staging\",", "\"name\": \"staging\",\n    \"shell\": \"posix\",", 1);
    assert_ne!(edited, std::fs::read_to_string(&servers).unwrap(), "the server entry was not found");
    std::fs::write(&servers, edited).unwrap();
    let client = fake_ssh(dir.path());

    // A target: user, host, port from the catalogs, and the deploy directory.
    turnout(dir.path())
        .env("TURNOUT_SSH", &client)
        .args(["ssh", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("-p 22 deploy@staging.example.com -t").and(predicate::str::contains("cd '/var/www/myapp' && exec $SHELL -l")));
    // A plain server: its own credential, home directory.
    turnout(dir.path())
        .env("TURNOUT_SSH", &client)
        .args(["ssh", "staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("-p 22 deploy@staging.example.com").and(predicate::str::contains("-t").not()));
    // A key credential travels as -i.
    turnout(dir.path())
        .args(["credential", "add", "keyed", "--user", "ops", "--auth", "key", "--key", "/keys/id_ed25519"])
        .assert()
        .success();
    turnout(dir.path())
        .env("TURNOUT_SSH", &client)
        .args(["ssh", "staging", "--credential", "keyed"])
        .assert()
        .success()
        .stdout(predicate::str::contains("-p 22 -i /keys/id_ed25519 ops@staging.example.com"));
    // A missing client is named, with the way to point at another.
    turnout(dir.path())
        .env("TURNOUT_SSH", dir.path().join("no-such-client"))
        .args(["ssh", "staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot run").and(predicate::str::contains("TURNOUT_SSH")));
}

/// `ssh` copies only what the prompt will ask for. After `key setup` a key
/// credential keeps the old login password as the way back in, and up to
/// v0.26 every login put it on the clipboard as a "passphrase" the key never
/// asked for.
#[test]
fn ssh_copies_only_what_the_prompt_asks_for() {
    let (dir, _project) = workspace();
    add_staging(dir.path());
    let client = fake_ssh(dir.path());
    // The key file is not on this machine, so nothing says it is locked:
    // the stored secret is not what the prompt will ask for.
    turnout(dir.path())
        .args(["credential", "add", "keyed", "--user", "ops", "--auth", "key", "--key", "/keys/id_ed25519"])
        .assert()
        .success();
    turnout_secrets(dir.path())
        .args(["pass", "set", "keyed"])
        .write_stdin("the old login password\n")
        .assert()
        .success();
    turnout(dir.path())
        .env("TURNOUT_SSH", &client)
        .args(["ssh", "staging", "--credential", "keyed"])
        .assert()
        .success()
        .stderr(predicate::str::contains("copied to the clipboard").not());
    assert_eq!(clipboard(dir.path()), None, "the password a key credential keeps stays off the clipboard");

    // A password credential's prompt asks for the password.
    save_access(dir.path());
    turnout(dir.path())
        .env("TURNOUT_SSH", &client)
        .args(["ssh", "staging", "--credential", "deploy"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Password for 'deploy' copied to the clipboard"));
    assert_eq!(clipboard(dir.path()).as_deref(), Some("s3cret"));
}

#[test]
fn exec_resolves_the_host_before_dialing_and_needs_a_credential() {
    let (dir, project) = workspace();
    // A server on a port nobody answers: resolution shows in the label, the
    // dial fails after it.
    let (dead, reservation) = reserved_port();
    drop(reservation);
    turnout(dir.path())
        .args([
            "server",
            "add",
            "box",
            "--url",
            &format!("http://127.0.0.1:{dead}"),
            "--host",
            &format!("127.0.0.1:{dead}"),
        ])
        .assert()
        .success();
    // The password is stored: the dial itself is what has to fail, not the
    // keyring lookup before it.
    save_access(dir.path());
    add_path(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();

    // A server without a credential cannot be reached as anyone.
    turnout(dir.path())
        .args(["exec", "box", "--", "uptime"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("server 'box' has no credential").and(predicate::str::contains("--credential")));
    turnout_secrets(dir.path())
        .args(["exec", "box", "--credential", "deploy", "--", "uptime", "-p"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("[deploy@127.0.0.1:{dead}] uptime -p")).and(predicate::str::contains("cannot reach")));
    // A target runs in its directory, and says so before dialing.
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "box",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    turnout_secrets(dir.path())
        .args(["exec", "myapp-box", "--", "ls"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("[deploy@127.0.0.1:{dead}] /var/www/myapp$ ls")));
    // What Git Bash makes of `--dir /srv/app` is refused before the dial, as
    // `path add` refuses it; the doubled slash is the way through.
    turnout_secrets(dir.path())
        .args(["exec", "myapp-box", "--dir", "C:/Program Files/Git/srv/app", "--", "ls"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Git Bash rewrote '/srv/app'").and(predicate::str::contains("cannot reach").not()));
    turnout_secrets(dir.path())
        .args(["exec", "myapp-box", "--dir", "//srv/app", "--", "ls"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("[deploy@127.0.0.1:{dead}] /srv/app$ ls")));
    turnout_secrets(dir.path())
        .args(["copy", ".", "myapp-box:C:/Program Files/Git/srv/app"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Git Bash rewrote '/srv/app'"));
    // The command is required.
    turnout(dir.path()).args(["exec", "box"]).assert().failure();
}

#[test]
fn gateway_run_on_a_busy_port_suggests_stopping() {
    let (dir, project) = workspace();
    // Hold the listener that chose the port rather than rebinding its number:
    // releasing it first leaves a window where another process takes the port
    // and the rebind fails (it did, on a macOS runner).
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &port.to_string()])
        .assert()
        .success();
    turnout(dir.path())
        .args(["gateway", "run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("turnout gateway stop"));
}

#[test]
fn server_crud_roundtrip() {
    let (dir, _) = workspace();
    turnout(dir.path())
        .args([
            "server",
            "add",
            "staging",
            "--url",
            "https://staging.example.com",
            "--label",
            "Staging",
            "--host",
            "ssh.staging.example.com:2200",
            "--insecure",
        ])
        .assert()
        .success();
    turnout(dir.path()).args(["server", "show", "staging"]).assert().success().stdout(
        predicate::str::contains("https://staging.example.com")
            .and(predicate::str::contains("ssh.staging.example.com:2200"))
            .and(predicate::str::contains("accept invalid certificates")),
    );
    turnout(dir.path()).args(["server", "edit", "staging", "--secure"]).assert().success();
    turnout(dir.path())
        .args(["server", "show", "staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("verify certificates"));
}

/// The shell a server answers with is shown, and forgotten when the server
/// is pointed elsewhere: another machine may speak another language, and the
/// old answer would phrase every command for the wrong one.
#[test]
fn a_server_shows_its_shell_and_forgets_it_when_readdressed() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    let shell = |dir: &std::path::Path| {
        let output = turnout(dir).args(["server", "show", "staging", "--json"]).output().unwrap();
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["shell"].clone()
    };
    assert_eq!(shell(dir.path()), serde_json::Value::Null);
    turnout(dir.path())
        .args(["server", "show", "staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Shell:      not asked yet"));

    // What the first connection would have learned.
    let learn = |dir: &std::path::Path| {
        let file = dir.join("servers.json");
        let mut servers: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        servers[0]["shell"] = "windows".into();
        std::fs::write(&file, serde_json::to_string_pretty(&servers).unwrap()).unwrap();
    };
    learn(dir.path());
    assert_eq!(shell(dir.path()), "windows");
    turnout(dir.path())
        .args(["server", "show", "staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Shell:      cmd.exe"));

    // A label is not an address: the answer stands.
    turnout(dir.path()).args(["server", "edit", "staging", "--label", "Stage"]).assert().success();
    assert_eq!(shell(dir.path()), "windows");
    // A new address forgets it.
    turnout(dir.path())
        .args(["server", "edit", "staging", "--url", "https://other.example.com"])
        .assert()
        .success();
    assert_eq!(shell(dir.path()), serde_json::Value::Null);
    // And `--host`, even unchanged, is how it is asked again on the same machine.
    learn(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--host", "other.example.com"])
        .assert()
        .success();
    assert_eq!(shell(dir.path()), serde_json::Value::Null);
}

#[test]
fn server_add_requires_valid_url() {
    let (dir, _) = workspace();
    turnout(dir.path())
        .args(["server", "add", "bad", "--url", "staging.example.com"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must start with http"));
}

#[test]
fn app_cannot_allow_unknown_server() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--server", "nosuch"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no server named 'nosuch'"));
}

#[test]
fn removing_server_updates_apps() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path())
        .args(["server", "add", "prod", "--url", "https://prod.example.com"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--server", "staging", "--server", "prod"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["server", "remove", "staging", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed 'staging' from apps: myapp"));
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Servers:  prod"));
}

/// An empty allow-list allows every server, so taking an app's last allowed
/// server off it widened "only prod" into "anything": after `server remove
/// prod`, `use web staging` went through for an app only ever allowed prod.
/// Both ways of emptying the list refuse, and the widening is asked for.
#[test]
fn emptying_an_allow_list_is_asked_for_not_a_side_effect() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path())
        .args(["server", "add", "prod", "--url", "https://prod.example.com"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--server", "prod"])
        .assert()
        .success();

    turnout(dir.path())
        .args(["server", "remove", "prod", "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("'prod' is the only server 'web' may use").and(predicate::str::contains("--force")));
    turnout(dir.path())
        .args(["app", "edit", "web", "--rm-server", "prod"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("would empty the allow-list of 'web'").and(predicate::str::contains("--any-server")));
    turnout(dir.path())
        .args(["use", "web", "staging", "--no-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));

    // Asked for by name, it happens, and says so.
    turnout(dir.path())
        .args(["server", "remove", "prod", "--yes", "--force"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "'web' had no other server on the allow-list and may now use any server",
        ));
    turnout(dir.path())
        .args(["app", "show", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Servers:  any - no allow-list"));
    turnout(dir.path()).args(["app", "edit", "web", "--add-server", "staging"]).assert().success();
    turnout(dir.path()).args(["app", "edit", "web", "--any-server"]).assert().success();
    turnout(dir.path())
        .args(["app", "show", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Servers:  any - no allow-list"));
}

/// Pass commands run with the insecure file backend: the OS keyring is
/// per-process-safe but not shareable across the separate CLI invocations
/// a test makes, and CI runners have no unlocked keyring at all.
/// Every `turnout` keeps its secrets in a file now; kept as a name for the
/// tests whose subject is the secret.
fn turnout_secrets(data_dir: &std::path::Path) -> Command {
    turnout(data_dir)
}

fn add_staging(dir: &std::path::Path) {
    turnout(dir)
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
}

/// A credential named `deploy`, which most access tests then hang a secret on.
fn add_credential(dir: &std::path::Path) {
    turnout(dir).args(["credential", "add", "deploy", "--user", "deploy"]).assert().success();
}

/// A path named `wwwroot`, the deploy destination in the tests below.
fn add_path(dir: &std::path::Path) {
    turnout(dir).args(["path", "add", "wwwroot", "--dir", "/var/www/myapp"]).assert().success();
}

fn save_access(dir: &std::path::Path) {
    add_credential(dir);
    turnout_secrets(dir)
        .args(["pass", "set", "deploy"])
        .write_stdin("s3cret\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("saved"));
}

#[test]
fn pass_set_copy_roundtrip() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    save_access(dir.path());
    turnout_secrets(dir.path())
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("s3cret"));
    turnout_secrets(dir.path())
        .args(["pass", "copy", "deploy", "--user", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("deploy"));
    turnout_secrets(dir.path())
        .args(["credential", "show", "deploy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("stored in the OS keyring").and(predicate::str::contains("s3cret").not()));
    turnout_secrets(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("credentials  deploy"));
}

#[test]
fn pass_set_requires_a_known_credential() {
    let (dir, _) = workspace();
    add_credential(dir.path());
    turnout_secrets(dir.path())
        .args(["pass", "set", "nosuch"])
        .write_stdin("value\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains("no credential named 'nosuch'"));
}

/// Removing a secret is a rotation, not a deletion of the account: the
/// credential has to survive so the next `pass set` has something to attach to.
#[test]
fn pass_remove_deletes_the_secret_but_keeps_the_credential() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    save_access(dir.path());
    turnout_secrets(dir.path()).args(["pass", "remove", "deploy", "--yes"]).assert().success();
    turnout_secrets(dir.path())
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no secret stored"));
    turnout_secrets(dir.path())
        .args(["credential", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("deploy"));
}

/// Credentials outlive the servers that used them: the same login usually
/// reaches several stands, and losing it with one of them would be surprising.
#[test]
fn server_remove_keeps_the_credential() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    save_access(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--credential", "deploy"])
        .assert()
        .success();
    turnout_secrets(dir.path()).args(["server", "remove", "staging", "--yes"]).assert().success();
    turnout_secrets(dir.path())
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("s3cret"));
}

/// The mirror case: removing the credential clears it from the servers that
/// pointed at it, so no server is left naming something that is gone.
#[test]
fn credential_remove_clears_it_from_servers() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    save_access(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--credential", "deploy"])
        .assert()
        .success();
    turnout_secrets(dir.path())
        .args(["credential", "remove", "deploy", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Cleared it from servers: staging"));
    turnout(dir.path())
        .args(["server", "show", "staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Credential: none"));
    turnout_secrets(dir.path())
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no credential named"));
}

/// Every platform: the clipboard is a file under test, so Linux runners -
/// which have no clipboard to write to - check this as well.
#[test]
fn pass_copy_never_prints_the_secret() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    save_access(dir.path());
    turnout_secrets(dir.path())
        .args(["pass", "copy", "deploy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("copied to the clipboard").and(predicate::str::contains("s3cret").not()));
    assert_eq!(clipboard(dir.path()).as_deref(), Some("s3cret"), "the secret is on the clipboard");
}

#[test]
fn use_binds_app_and_shows_in_status() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["use", "myapp", "staging", "--no-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("'myapp' now uses 'staging'"));
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp -> staging"));
}

#[test]
fn use_respects_the_allow_list() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path())
        .args(["server", "add", "other", "--url", "https://other.example.com"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--server", "staging"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["use", "myapp", "other", "--no-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));
}

/// A target is held to its app's allow-list whether it is added or moved.
/// `target edit --server` used to check only that the server existed, so a
/// target landed on a server its app may not use and only the deploy refused.
#[test]
fn a_target_stays_within_its_apps_allow_list() {
    let (dir, project) = workspace();
    a_full_target(dir.path(), &project, &[]);
    turnout(dir.path())
        .args(["server", "add", "other", "--url", "https://other.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "edit", "myapp", "--add-server", "staging"]).assert().success();
    for args in [
        vec!["target", "edit", "myapp-staging", "--server", "other"],
        vec![
            "target",
            "add",
            "elsewhere",
            "--app",
            "myapp",
            "--server",
            "other",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ],
    ] {
        turnout(dir.path())
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("server 'other' is not allowed for 'myapp' (allowed: staging)"));
    }
    assert_eq!(target_json(dir.path())["server"], "staging", "a refused edit changes nothing");
}

/// A port reserved by an actual bound listener, handed to the caller.
///
/// Not bind-close-return: between a close and the next bind the OS is free to
/// give the port to anyone else - exactly that took the CI down on macOS
/// during the v0.7.0 release. The stand consumes its listener directly; the
/// gateway child cannot inherit one, so its reservation is dropped at the
/// last moment before the spawn.
fn reserved_port() -> (u16, std::net::TcpListener) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    (listener.local_addr().unwrap().port(), listener)
}

fn wait_for_port(port: u16) {
    wait_for_addr(std::net::SocketAddr::from(([127, 0, 0, 1], port)));
}

/// The same wait for a listener on any loopback: a stand bound to `[::1]`
/// never answers on `127.0.0.1`.
fn wait_for_addr(address: std::net::SocketAddr) {
    let port = address.port();
    for _ in 0..100 {
        if std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(100)).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("port {port} never came up");
}

/// Stops a gateway started with `gateway start` even when an assertion
/// panics: a detached gateway outlives the test, and while it runs it holds
/// the pipe the harness reads, so `cargo test` would never finish.
struct StopsGateway(std::path::PathBuf);
impl Drop for StopsGateway {
    fn drop(&mut self) {
        let _ = turnout(&self.0).args(["gateway", "stop"]).output();
    }
}

/// `status --json`, parsed.
fn status_json(data_dir: &std::path::Path) -> serde_json::Value {
    let output = turnout(data_dir).args(["status", "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&output.stdout)))
}

/// Kills the gateway child even when an assertion panics.
struct ChildGuard(std::process::Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

/// A tiny "stand": sets a session cookie, echoes cookies back, redirects to itself.
/// Serves on the listener that reserved its port, so the port cannot be lost.
fn spawn_stand(listener: std::net::TcpListener) -> u16 {
    let address = listener.local_addr().unwrap();
    let port = address.port();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            use axum::http::HeaderMap;
            use axum::routing::get;
            let base = format!("http://127.0.0.1:{port}");
            let revoked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let app = axum::Router::new()
                .route(
                    "/hello",
                    get(|| async { ([("set-cookie", "sid=abc123; Path=/; HttpOnly")], "hello from the stand") }),
                )
                .route(
                    "/echo-cookie",
                    get(|headers: HeaderMap| async move { headers.get("cookie").and_then(|v| v.to_str().ok()).unwrap_or("none").to_string() }),
                )
                .route("/health", get(|| async { "ok" }))
                // A stand whose session lapsed: it refuses whatever cookie it gets.
                .route("/expire", get(|| async { (axum::http::StatusCode::UNAUTHORIZED, "log in again") }))
                // A session the stand ends on its own side: `/me` knows the
                // session cookie until `/revoke` is called.
                .route(
                    "/me",
                    get({
                        let revoked = revoked.clone();
                        move |headers: HeaderMap| {
                            let revoked = revoked.clone();
                            async move {
                                let cookie = headers.get("cookie").and_then(|v| v.to_str().ok()).unwrap_or_default();
                                if cookie.contains("sid=abc123") && !revoked.load(std::sync::atomic::Ordering::SeqCst) {
                                    (axum::http::StatusCode::OK, "me")
                                } else {
                                    (axum::http::StatusCode::UNAUTHORIZED, "who are you?")
                                }
                            }
                        }
                    }),
                )
                .route(
                    "/revoke",
                    get({
                        let revoked = revoked.clone();
                        move || {
                            let revoked = revoked.clone();
                            async move {
                                revoked.store(true, std::sync::atomic::Ordering::SeqCst);
                                "revoked"
                            }
                        }
                    }),
                )
                // A logout: the stand deletes its session cookie.
                .route("/bye", get(|| async { ([("set-cookie", "sid=deleted; Path=/; Max-Age=0")], "bye") }))
                // A stand whose application is down behind its proxy.
                .route("/down", get(|| async { (axum::http::StatusCode::BAD_GATEWAY, "bad gateway") }))
                // A sign-in that answers with a token in its body.
                .route(
                    "/sign-in",
                    axum::routing::post(|body: String| async move {
                        (
                            [("content-type", "application/json"), ("set-cookie", "sid=abc123; Path=/; HttpOnly")],
                            format!("{{\"ok\":true,\"token\":\"t0k3n-{}\"}}", body.len()),
                        )
                    }),
                )
                .route("/sick/health", get(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "unavailable") }))
                .route(
                    "/login",
                    get(move || async move { (axum::http::StatusCode::FOUND, [("location", format!("{base}/after"))]) }),
                )
                .route(
                    "/ws",
                    get(|ws: axum::extract::ws::WebSocketUpgrade| async move {
                        ws.on_upgrade(|mut socket| async move {
                            while let Some(Ok(message)) = socket.recv().await {
                                if let axum::extract::ws::Message::Text(text) = message {
                                    // "bye" closes with a code and reason, the
                                    // way a stand signals a policy rejection.
                                    if text.as_str() == "bye" {
                                        let frame = axum::extract::ws::CloseFrame {
                                            code: 1008,
                                            reason: "policy".into(),
                                        };
                                        let _ = socket.send(axum::extract::ws::Message::Close(Some(frame))).await;
                                        break;
                                    }
                                    let reply = axum::extract::ws::Message::Text(format!("echo: {text}").into());
                                    if socket.send(reply).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        })
                    }),
                );
            listener.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    wait_for_addr(address);
    port
}

#[test]
fn gateway_proxies_with_cookie_jar_and_location_rewrite() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    spawn_stand(stand_listener);

    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();

    // Held through the whole setup above; released only now, so the window in
    // which the OS could hand the port to someone else is the child's startup
    // alone, not three process spawns.
    drop(gateway_reservation);
    let child = turnout_process(dir.path())
        // This test is about the stand proxy; the front door stays shut so
        // parallel tests never compete for one port.
        .env("TURNOUT_FRONT_PORT", "0")
        .args(["gateway", "run"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let _guard = ChildGuard(child);
    wait_for_port(gateway_port);

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        let base = format!("http://127.0.0.1:{gateway_port}");

        // Pass-through works and the stand's cookie never reaches the browser.
        let response = client.get(format!("{base}/hello")).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(response.headers().get("set-cookie").is_none(), "set-cookie must be stripped");
        assert_eq!(response.text().await.unwrap(), "hello from the stand");

        // The jar sends the captured cookie back to the stand.
        let response = client.get(format!("{base}/echo-cookie")).send().await.unwrap();
        assert_eq!(response.text().await.unwrap(), "sid=abc123");

        // Absolute redirects to the stand come back rewritten to localhost.
        let response = client.get(format!("{base}/login")).send().await.unwrap();
        assert_eq!(response.status(), 302);
        let location = response.headers().get("location").unwrap().to_str().unwrap();
        assert_eq!(location, &format!("http://localhost:{gateway_port}/after"));

        // WebSocket frames travel through the gateway both ways.
        use futures_util::{SinkExt, StreamExt};
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{gateway_port}/ws")).await.unwrap();
        socket.send(tokio_tungstenite::tungstenite::Message::text("ping")).await.unwrap();
        let reply = socket.next().await.unwrap().unwrap();
        assert_eq!(reply.to_text().unwrap(), "echo: ping");

        // A close crosses the gateway with its code and reason intact
        // (v0.10.1 fix: close frames used to be dropped on the floor).
        socket.send(tokio_tungstenite::tungstenite::Message::text("bye")).await.unwrap();
        match socket.next().await.unwrap().unwrap() {
            tokio_tungstenite::tungstenite::Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), 1008, "the close code must survive the proxy");
                assert_eq!(frame.reason.as_str(), "policy", "the close reason must survive the proxy");
            }
            other => panic!("expected a close frame through the gateway, got {other:?}"),
        }
    });
}

#[test]
fn run_executes_app_commands_with_exit_codes() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "hello=echo hi from turnout", "--command", "fail=exit 3"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["run", "hello", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hi from turnout"));
    turnout(dir.path()).args(["run", "fail", "myapp"]).assert().code(3);
    turnout(dir.path())
        .args(["run", "nosuch", "myapp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no 'nosuch' command"));
}

/// Every job writes its output to a log file, whatever the console does with
/// it. This is the half of the background mode (v0.20) that has to work
/// before a job can be detached, so it is pinned from the outside: one file
/// per app and command, holding both streams, truncated by the next run.
#[test]
fn every_job_leaves_its_output_in_a_log_file() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args([
            "--command",
            "hello=echo out-line",
            "--command",
            "both=echo out-line && echo err-line 1>&2",
            "--command",
            "second=echo replaced",
        ])
        .assert()
        .success();

    let log = dir.path().join("logs").join("myapp.hello.log");
    turnout(dir.path()).args(["run", "hello", "myapp"]).assert().success();
    assert!(log.is_file(), "no log at {}", log.display());
    assert!(std::fs::read_to_string(&log).unwrap().contains("out-line"));

    // Both streams land in the one file: a failure reads back the way it
    // looked on screen, not stdout only.
    turnout(dir.path()).args(["run", "both", "myapp"]).assert().success();
    let both = std::fs::read_to_string(dir.path().join("logs").join("myapp.both.log")).unwrap();
    assert!(both.contains("out-line") && both.contains("err-line"), "{both}");

    // The next run of the same command replaces the file rather than growing it.
    turnout(dir.path()).args(["run", "hello", "myapp"]).assert().success();
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text.matches("out-line").count(), 1, "the log grew instead of being replaced: {text}");
}

/// A command whose name is not a file name still gets a log.
///
/// `test:e2e` is an ordinary npm script; a colon is an alternate data stream
/// on Windows, so the name has to be made safe before it reaches the disk -
/// escaped rather than squashed, so `test-e2e` does not share its file.
#[test]
fn a_command_named_like_an_npm_script_still_gets_a_log() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "test:e2e=echo e2e ran"])
        .assert()
        .success();
    turnout(dir.path()).args(["run", "test:e2e", "myapp"]).assert().success();
    let log = dir.path().join("logs").join("myapp.test%3Ae2e.log");
    assert!(log.is_file(), "no log at {}", log.display());
    assert!(std::fs::read_to_string(&log).unwrap().contains("e2e ran"));
}

/// `--verbose` is accepted by every command that can hide output, and changes
/// nothing about what a pipe sees - off a terminal the output streams either
/// way, and the exit code still belongs to the child.
#[test]
fn verbose_streams_the_output_and_keeps_the_exit_code() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args([
            "--command",
            "build=echo building",
            "--command",
            "test=echo testing",
            "--command",
            "lint=echo linting",
            "--command",
            "dev=echo serving",
            "--command",
            "fail=exit 3",
        ])
        .assert()
        .success();
    for command in [["build"], ["test"], ["lint"]] {
        turnout(dir.path())
            .args(command)
            .args(["myapp", "--verbose"])
            .assert()
            .success()
            .stdout(predicate::str::contains(command[0].trim_end_matches('d')));
    }
    turnout(dir.path())
        .args(["dev", "myapp", "--verbose"])
        .assert()
        .success()
        .stdout(predicate::str::contains("serving"));
    turnout(dir.path()).args(["run", "fail", "myapp", "-v"]).assert().code(3);
}

/// The quiet console, exercised rather than reasoned about.
///
/// A test harness has no terminal, so the modes that hide output would never
/// run under `cargo test`; `TURNOUT_CONSOLE` puts the child in one anyway.
/// What is pinned here is the promise: a command that succeeds shows its
/// loader line and not its output, and a command that fails shows the output
/// immediately, without being run again.
#[test]
fn a_quiet_command_hides_its_output_until_it_fails() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args([
            "--command",
            "build=echo compiling module one && echo compiling module two",
            "--command",
            "broken=echo compiling module one && echo boom: undefined symbol 1>&2 && exit 2",
        ])
        .assert()
        .success();

    // The success case: the loader says what happened, the build's own
    // chatter does not reach the terminal at all.
    turnout(dir.path())
        .env("TURNOUT_CONSOLE", "quiet")
        .args(["build", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("compiling module one").not())
        .stdout(predicate::str::contains("Building myapp"));

    // The failure case: the point of hiding output is that a failure gets to
    // show it, here and now, with the log named for the rest.
    turnout(dir.path())
        .env("TURNOUT_CONSOLE", "quiet")
        .args(["run", "broken", "myapp"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("boom: undefined symbol"))
        .stderr(predicate::str::contains("compiling module one"))
        .stderr(predicate::str::contains("full output:"));

    // Hidden or not, the output is on disk either way.
    let log = dir.path().join("logs").join("myapp.build.log");
    assert!(std::fs::read_to_string(&log).unwrap().contains("compiling module two"));
}

/// Ctrl+C on a quiet build is somebody's choice, not a failure of the build
/// (ADR 0019): no "failed" line, no output replayed, no failure kept. It used
/// to say "Building myapp failed after 3.2s" over forty lines of tail.
#[test]
fn an_interrupted_build_is_not_reported_as_failed() {
    let (dir, project) = workspace();
    let build = format!("echo building-start && echo some compiler chatter && {} && echo never-done", pause_for(20));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("build={build}")])
        .assert()
        .success();
    let mut command = turnout_process(dir.path());
    command
        .env("TURNOUT_CONSOLE", "quiet")
        .args(["build", "myapp"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // A terminal sends Ctrl+C to the process group of the command it runs;
    // the build gets a group of its own here, to send it to.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0000_0200); // CREATE_NEW_PROCESS_GROUP
    let mut build = ChildGuard(command.spawn().unwrap());
    let log = dir.path().join("logs").join("myapp.build.log");
    eventually(15, "the build to start", || {
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.contains("some compiler chatter") { Ok(()) } else { Err(text) }
    });

    // Pressed again when the first one is shrugged off, as a person would:
    // Windows' `ping` takes Ctrl+Break for "show the statistics".
    let started = std::time::Instant::now();
    let mut pressed = 0;
    while build.0.try_wait().unwrap().is_none() {
        if pressed < 2 && started.elapsed() >= std::time::Duration::from_secs(2 * pressed) {
            if !press_ctrl_c(build.0.id()) {
                eprintln!("skipped: this process has no console to send Ctrl+C through");
                return;
            }
            pressed += 1;
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "the build went on after Ctrl+C");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let status = build.0.wait().unwrap();
    let mut said = String::new();
    std::io::Read::read_to_string(build.0.stdout.as_mut().unwrap(), &mut said).unwrap();
    std::io::Read::read_to_string(build.0.stderr.as_mut().unwrap(), &mut said).unwrap();
    assert_eq!(status.code(), Some(130), "{said}");
    assert!(said.contains("Building myapp interrupted after"), "{said}");
    assert!(!said.contains("failed"), "{said}");
    // The line itself, not the command line `[myapp] echo ...` that names it.
    let replayed = said.lines().any(|line| line.trim() == "some compiler chatter");
    assert!(!replayed, "the output was replayed: {said}");
    assert!(!said.contains("full output"), "{said}");
    let kept = dir.path().join("logs").join("failed").join("myapp.build.log");
    assert!(!kept.exists(), "an interrupt was kept as a failure");
}

/// Ctrl+C the way a terminal sends it: to the process group of the command.
#[cfg(unix)]
fn press_ctrl_c(group: u32) -> bool {
    // SAFETY: a plain kill(2) of the group the test made for the command.
    unsafe { libc::kill(-(group as i32), libc::SIGINT) == 0 }
}

/// Ctrl+Break to the process group of the command: a group of its own has
/// Ctrl+C itself switched off, and turnout takes the two alike. `false` when
/// this process has no console to send it through.
#[cfg(windows)]
fn press_ctrl_c(group: u32) -> bool {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    // Group 0 is every process on the console, this test among them.
    assert_ne!(group, 0);
    // SAFETY: no pointers; the group is the command's own.
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, group) != 0 }
}

/// A `dev` server goes quiet once it says it is up, and stays quiet for its
/// own chatter - but never swallows a problem.
#[test]
fn a_dev_server_goes_quiet_once_it_is_ready() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args([
            "--command",
            // A stand-in for a dev server: it announces itself, chatters, then
            // reports a problem and keeps running.
            "dev=echo VITE v5.4.0 ready in 431 ms && echo hmr update /src/App.vue && echo Error: failed to resolve import",
        ])
        .assert()
        .success();
    turnout(dir.path())
        .env("TURNOUT_CONSOLE", "ready")
        .args(["dev", "myapp"])
        .assert()
        .success()
        // The ready line replaces the server's own banner ...
        .stdout(predicate::str::contains("myapp ready in"))
        // ... the chatter after it is gone ...
        .stdout(predicate::str::contains("hmr update").not())
        // ... and the problem is not.
        .stdout(predicate::str::contains("Error: failed to resolve import"));

    // Everything, chatter included, is still in the log.
    let log = std::fs::read_to_string(dir.path().join("logs").join("myapp.dev.log")).unwrap();
    assert!(log.contains("hmr update /src/App.vue"), "{log}");
}

/// A shell snippet that pauses for about a second, in the shell turnout runs
/// app commands through - `cmd` on Windows, `sh` everywhere else.
fn pause_a_second() -> &'static str {
    if cfg!(windows) {
        // No `sleep` in cmd; pinging loopback twice is the usual stand-in.
        "ping -n 2 127.0.0.1 >nul"
    } else {
        "sleep 1"
    }
}

/// A server that never says it is up must not leave the console behind a
/// spinner for as long as it runs: after the wait, turnout hands the terminal
/// over and everything it held back appears.
///
/// The wait counts from the start, and how long a shell takes to start is not
/// the test's to decide - on a cold Windows runner it outlasted the wait, the
/// first line arrived after the hand-over and was streamed to stdout rather
/// than replayed to stderr. So that line is written to stderr: held back and
/// replayed, or streamed, it lands there either way. The second line comes a
/// second later, long after any wait has run out, and is streamed.
#[test]
fn a_server_that_never_announces_itself_gets_the_console_back() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args([
            "--command",
            // Nothing here looks like a server coming up - no address, no
            // "ready", no "compiled". Under the quiet mode it would be hidden.
            &format!("dev=echo booting the thing 1>&2 && {} && echo still going", pause_a_second()),
        ])
        .assert()
        .success();
    turnout(dir.path())
        .env("TURNOUT_CONSOLE", "ready")
        .env("TURNOUT_READY_PATIENCE_MS", "300")
        .args(["dev", "myapp"])
        .assert()
        .success()
        // Held back at first and replayed when the wait ran out - or, after
        // a slow start, streamed: not swallowed either way ...
        .stderr(predicate::str::contains("booting the thing"))
        // ... and streamed from then on.
        .stdout(predicate::str::contains("still going"));
}

/// `--open` belongs to the commands that can wait for a server - `dev` and
/// `run`. A command that finishes never has a door to open, so the flag is
/// not offered there at all rather than accepted and ignored.
#[test]
fn open_is_offered_only_where_a_server_can_come_up() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "build=echo building", "--command", "dev=echo ready in 10 ms"])
        .assert()
        .success();
    for command in [["build"], ["test"], ["lint"]] {
        turnout(dir.path()).args(command).args(["myapp", "--open"]).assert().failure();
    }
    // `dev` takes it; with no gateway running there is no door, and that is a
    // note where the browser would have been, not a failed command.
    turnout(dir.path())
        .env("TURNOUT_CONSOLE", "ready")
        .args(["dev", "myapp", "--open"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp ready in"))
        .stderr(predicate::str::contains("--open needs the gateway's front door"));
    // `run build` reaches the same command the long way round; the flag is
    // valid there, and says why it has nothing to wait for.
    turnout(dir.path())
        .args(["run", "build", "myapp", "--open"])
        .assert()
        .success()
        .stderr(predicate::str::contains("--open waits for a server"));

    // `-v --open` is a pair a person types: show me everything *and* open the
    // page. Verbosity is about the console, not about whether the browser
    // opens, so the detector still runs and still has its say.
    turnout(dir.path())
        .args(["dev", "myapp", "--verbose", "--open"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ready in 10 ms"))
        .stderr(predicate::str::contains("--open needs the gateway's front door"));
}

#[test]
fn run_resolves_app_from_current_directory() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "hello=echo resolved by cwd"])
        .assert()
        .success();
    let nested = project.join("src");
    std::fs::create_dir(&nested).unwrap();
    turnout(dir.path())
        .current_dir(&nested)
        .args(["run", "hello"])
        .assert()
        .success()
        .stdout(predicate::str::contains("resolved by cwd"));
    turnout(dir.path())
        .current_dir(dir.path())
        .args(["run", "hello"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not inside a known app directory"));
}

#[test]
fn a_target_names_the_whole_deploy() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_path(dir.path());
    add_credential(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["path", "edit", "wwwroot", "--restart", "systemctl restart myapp"])
        .assert()
        .success();
    // The name is generated from the two the user already chose.
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp-staging"));
    turnout(dir.path()).args(["target", "show", "myapp-staging"]).assert().success().stdout(
        predicate::str::contains("myapp")
            .and(predicate::str::contains("staging"))
            .and(predicate::str::contains("/var/www/myapp")),
    );
    // The server reads the relationship back the other way round now.
    turnout(dir.path())
        .args(["server", "show", "staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp-staging"));
    turnout(dir.path())
        .args(["path", "show", "wwwroot"])
        .assert()
        .success()
        .stdout(predicate::str::contains("systemctl restart myapp").and(predicate::str::contains("myapp-staging")));

    // Every part has to exist before a target can name it.
    turnout(dir.path())
        .args([
            "target",
            "add",
            "other",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "ghost",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no path named 'ghost'"));
    turnout(dir.path())
        .args([
            "target",
            "add",
            "other",
            "--app",
            "ghost",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no app named 'ghost'"));

    // A rename keeps the route and moves only the handle.
    turnout(dir.path()).args(["target", "rename", "myapp-staging", "live"]).assert().success();
    turnout(dir.path())
        .args(["target", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("live").and(predicate::str::contains("myapp-staging").not()));
}

/// A target with all its parts, named `myapp-staging`.
fn a_full_target(dir: &std::path::Path, project: &std::path::Path, extra: &[&str]) {
    add_staging(dir);
    add_path(dir);
    add_credential(dir);
    turnout(dir).args(["app", "add", "myapp", "--path"]).arg(project).assert().success();
    turnout(dir)
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .args(extra)
        .assert()
        .success();
}

fn target_json(dir: &std::path::Path) -> serde_json::Value {
    let output = turnout(dir).args(["target", "show", "myapp-staging", "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The address and the health check are the target's own: set with it,
/// changed a part at a time, cleared with an empty value, and shown where the
/// rest of the route is.
#[test]
fn a_target_carries_its_address_and_health_check() {
    let (dir, project) = workspace();
    a_full_target(dir.path(), &project, &["--health", "/health", "--health-wait", "90"]);
    let target = target_json(dir.path());
    assert_eq!(target["health"], serde_json::json!({"url": "/health", "command": null, "wait": 90}));
    assert_eq!(target["url"], serde_json::Value::Null);
    assert_eq!(target["address"], "https://staging.example.com", "the server's, when the target names none");
    turnout(dir.path())
        .args(["target", "show", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("GET https://staging.example.com/health").and(predicate::str::contains("rolled back")));

    turnout(dir.path())
        .args([
            "target",
            "edit",
            "myapp-staging",
            "--url",
            "https://admin.example.com/",
            "--health-command",
            "curl -fsS localhost:3000/health",
        ])
        .assert()
        .success();
    let target = target_json(dir.path());
    assert_eq!(target["url"], "https://admin.example.com");
    assert_eq!(
        target["health"],
        serde_json::json!({"url": null, "command": "curl -fsS localhost:3000/health", "wait": 90}),
        "a new probe keeps the wait"
    );

    // A wait with no check to belong to, an address that is not one, a check
    // that is both: each is refused, and nothing is half-written.
    turnout(dir.path())
        .args(["target", "edit", "myapp-staging", "--health", "", "--health-wait", "5"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--health-wait belongs to a check"));
    turnout(dir.path())
        .args(["target", "edit", "myapp-staging", "--url", "admin.example.com"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid URL"));
    turnout(dir.path())
        .args(["target", "edit", "myapp-staging", "--health", "/up", "--health-command", "true"])
        .assert()
        .failure();
    assert_eq!(target_json(dir.path())["url"], "https://admin.example.com");

    turnout(dir.path())
        .args(["target", "edit", "myapp-staging", "--health", "", "--url", ""])
        .assert()
        .success();
    let target = target_json(dir.path());
    assert_eq!(target["health"], serde_json::Value::Null);
    assert_eq!(target["url"], serde_json::Value::Null);
}

/// `open` with a target's name opens the stand it deploys to - its own
/// address, else its server's.
#[test]
fn open_a_target_opens_its_stand() {
    let (dir, project) = workspace();
    a_full_target(dir.path(), &project, &[]);
    let opened = dir.path().join("opened.txt");
    turnout(dir.path())
        .env("TURNOUT_OPENED", &opened)
        .args(["open", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Opening https://staging.example.com"));
    turnout(dir.path())
        .args(["target", "edit", "myapp-staging", "--url", "https://admin.example.com"])
        .assert()
        .success();
    turnout(dir.path())
        .env("TURNOUT_OPENED", &opened)
        .args(["open", "myapp-staging"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(&opened).unwrap().lines().collect::<Vec<_>>(),
        vec!["https://staging.example.com", "https://admin.example.com"]
    );
}

/// Several targets go out in one command; an override changes one route, so
/// it takes one target, and a target named twice is a typo.
#[test]
fn deploy_takes_several_targets() {
    let (dir, project) = workspace();
    a_full_target(dir.path(), &project, &[]);
    turnout(dir.path())
        .args(["deploy", "myapp-staging", "other", "--path", "wwwroot"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("name a single target"));
    turnout(dir.path())
        .args(["deploy", "myapp-staging", "myapp-staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("named twice"));
    turnout(dir.path())
        .args(["deploy", "myapp-staging", "--json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--diff"));
    turnout(dir.path())
        .args(["deploy", "myapp-staging", "--diff", "--detach"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// A deploy that sends what is already built says so when a source changed
/// after that build - and names the file. It still goes on: shipping a known
/// older build is sometimes the point.
#[test]
fn a_build_older_than_its_sources_is_named() {
    let (dir, project) = workspace();
    a_full_target(dir.path(), &project, &[]);
    turnout(dir.path())
        .args(["server", "edit", "staging", "--host", "127.0.0.1:1"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "edit", "myapp", "--dist", "dist"]).assert().success();
    let dist = project.join("dist");
    std::fs::create_dir_all(&dist).unwrap();
    std::fs::write(dist.join("index.html"), "built").unwrap();
    let built = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(dist.join("index.html"))
        .unwrap()
        .set_modified(built)
        .unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src").join("main.ts"), "edited").unwrap();

    turnout(dir.path()).args(["deploy", "myapp-staging", "--no-build"]).assert().failure().stderr(
        predicate::str::contains("no password stored")
            .and(predicate::str::contains("dist is older than its sources: src/main.ts changed"))
            .and(predicate::str::contains("'myapp' has no build command")),
    );
}

/// Removing a path unlinks the servers that deployed into it, and says so -
/// but never touches the directory on the server itself.
#[test]
fn path_remove_takes_the_targets_that_used_it() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_path(dir.path());
    add_credential(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    turnout(dir.path())
        .args(["path", "remove", "wwwroot", "--yes"])
        .assert()
        .success()
        // Named before the deletion, so the user knows what went with it - and
        // the directory on the server is still explicitly untouched.
        .stdout(predicate::str::contains("myapp-staging").and(predicate::str::contains("the directory on the server is untouched")));
    // A target pointing at a path that no longer exists could not deploy, so it
    // does not survive as a dangling name.
    turnout(dir.path())
        .args(["target", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No targets yet"));
}

/// A deploy owns its directory: `--clear` and every restore empty it first.
/// `/` was accepted, and `deploy --clear` then ran `find '/' -mindepth 1
/// -maxdepth 1 -exec rm -rf {} +` on the stand. A root is refused by every
/// way a directory gets in - and stopped where it is read, for a catalog
/// that already holds one.
#[test]
fn a_filesystem_root_is_never_a_deploy_directory() {
    let (dir, project) = workspace();
    for root in ["/", "C:\\", "\\\\fileserver\\share"] {
        turnout(dir.path())
            .args(["path", "add", "everything", "--dir", root])
            .assert()
            .failure()
            .stderr(predicate::str::contains("root of the server's filesystem"));
    }
    a_full_target(dir.path(), &project, &[]);
    turnout(dir.path())
        .args(["path", "edit", "wwwroot", "--dir", "/var/.."])
        .assert()
        .failure()
        .stderr(predicate::str::contains("root of the server's filesystem"));

    // An export carrying one is refused at the door, with the target that
    // would have deployed there.
    let file = dir.path().join("export.json");
    turnout(dir.path()).args(["export", "--output"]).arg(&file).assert().success();
    let text = std::fs::read_to_string(&file).unwrap().replace("\"/var/www/myapp\"", "\"/\"");
    std::fs::write(&file, text).unwrap();
    let (other, _) = workspace();
    turnout(other.path()).arg("import").arg(&file).assert().success().stdout(
        predicate::str::contains("path 'wwwroot': '/' is the root of the server's filesystem")
            .and(predicate::str::contains("target 'myapp-staging': it names path 'wwwroot'")),
    );

    // A catalog that already holds one - written before the check, or by
    // hand - is stopped before anything connects.
    let paths = dir.path().join("paths.json");
    let text = std::fs::read_to_string(&paths).unwrap().replace("\"/var/www/myapp\"", "\"/\"");
    std::fs::write(&paths, text).unwrap();
    for args in [
        vec!["deploy", "myapp-staging", "--no-build", "--clear"],
        vec!["restore", "myapp-staging"],
        vec!["backup", "myapp-staging"],
    ] {
        turnout(dir.path())
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("path 'wwwroot': '/' is the root").and(predicate::str::contains("turnout path edit wwwroot")));
    }
}

/// A key file is enough to mean key authentication, and `credential show` must
/// never turn into a way to read the secret back out.
#[test]
fn credential_manages_the_key_file() {
    let (dir, _) = workspace();
    turnout(dir.path())
        .args(["credential", "add", "deploy", "--user", "deploy", "--key", "/home/me/.ssh/id_ed25519"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["credential", "show", "deploy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Auth:     key").and(predicate::str::contains("/home/me/.ssh/id_ed25519")));
    turnout(dir.path())
        .args(["credential", "edit", "deploy", "--auth", "password", "--key", ""])
        .assert()
        .success();
    turnout(dir.path())
        .args(["credential", "show", "deploy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Auth:     password").and(predicate::str::contains("id_ed25519").not()));
    // Key auth without a key would fail at connect time; refuse it at edit time.
    turnout(dir.path())
        .args(["credential", "edit", "deploy", "--auth", "key"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("needs a key file"));
}

/// The habit a v0.8 user brings along. Silently dropping the `deploy@` half
/// would connect as whoever is running turnout.
#[test]
fn a_user_at_host_is_refused_with_the_way_over() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--host", "deploy@staging.example.com"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("credential").and(predicate::str::contains("--user deploy")));
}

#[test]
fn backup_and_restore_validate_preconditions() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["backup", "myapp", "--server", "staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no credential"));
    add_credential(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--credential", "deploy"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["restore", "myapp", "--server", "staging", "--list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no target for 'myapp' on 'staging'"));
}

#[test]
fn deploy_validates_its_preconditions() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["deploy", "myapp", "--no-build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("name a target").and(predicate::str::contains("--server")));
    turnout(dir.path())
        .args(["deploy", "myapp", "--server", "staging", "--no-build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no credential"));
    add_credential(dir.path());
    turnout(dir.path())
        .args(["server", "edit", "staging", "--credential", "deploy"])
        .assert()
        .success();
    // No target for the pair yet, and no terminal to pick a path on: the way
    // out has to be sayable without a prompt.
    turnout(dir.path())
        .args(["deploy", "myapp", "--server", "staging", "--no-build"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("no target for 'myapp' on 'staging'")
                .and(predicate::str::contains("turnout target add"))
                .and(predicate::str::contains("--path")),
        );
    add_path(dir.path());
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    turnout(dir.path())
        .args(["deploy", "myapp", "--server", "staging", "--no-build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no artifact directory"));
    // And by the target's own name, from anywhere - the point of naming it.
    turnout(dir.path())
        .args(["deploy", "myapp-staging", "--no-build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no artifact directory"));
}

/// A target whose server or path was removed behind its back has to say which
/// target broke, not just which name is missing.
#[test]
fn a_target_naming_a_missing_entity_says_which_target() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_credential(dir.path());
    add_path(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "live",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    // Every command that removes an entity takes the targets that named it, so
    // a dangling target cannot be produced through the CLI at all. It can still
    // arrive by hand - an edited catalog, a half-merged import - which is
    // exactly when naming the broken target is worth the most.
    let catalog = dir.path().join("targets.json");
    let edited = std::fs::read_to_string(&catalog).unwrap().replace("\"wwwroot\"", "\"gone\"");
    std::fs::write(&catalog, edited).unwrap();
    turnout(dir.path()).args(["deploy", "live", "--no-build"]).assert().failure().stderr(
        predicate::str::contains("target 'live'")
            .and(predicate::str::contains("gone"))
            .and(predicate::str::contains("turnout path list")),
    );
}

/// The overrides exist so a one-off deploy does not require editing the server
/// first; they must resolve without anything being linked to it at all.
#[test]
fn deploy_accepts_a_credential_and_path_for_one_run() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_credential(dir.path());
    add_path(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "deploy",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
            "--no-build",
        ])
        .assert()
        .failure()
        // Past both resolution steps: the only thing left missing is the app's
        // own artifact directory.
        .stderr(predicate::str::contains("no artifact directory"));
}

/// A member named twice is one member.
#[test]
fn a_group_keeps_each_member_once() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["group", "add", "contour", "--app", "web", "--app", "web"])
        .assert()
        .success();
    let groups: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("groups.json")).unwrap()).unwrap();
    assert_eq!(groups[0]["apps"], serde_json::json!(["web"]), "{groups}");
}

#[test]
fn group_use_binds_all_members() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    let second = dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["app", "add", "api", "--path"]).arg(&second).assert().success();
    turnout(dir.path())
        .args(["group", "add", "contour", "--app", "web", "--app", "api"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["use", "contour", "staging", "--no-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Group 'contour' now uses 'staging'"));
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("web -> staging").and(predicate::str::contains("api -> staging")));
    turnout(dir.path())
        .args(["group", "show", "contour"])
        .assert()
        .success()
        .stdout(predicate::str::contains("web -> staging"));
}

/// A group goes back by the name it went out as; what cannot be found is
/// said, and a target's rollback pointed at a group names the command for it.
#[test]
fn a_group_is_taken_back_by_the_name_it_went_out_as() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["group", "add", "front", "--app", "web"]).assert().success();
    let refused = |args: &[&str], why: &str| {
        turnout(dir.path())
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(why.to_string()));
    };
    refused(&["rollback", "--group", "front"], "front@PROFILE");
    refused(&["rollback", "--group", "front@stage"], "no deploy of front@stage as a group is recorded");
    refused(&["rollback", "front@stage"], "turnout rollback --group front@stage");
    refused(&["rollback", "web", "--group", "front@stage"], "cannot be used with");
}

#[test]
fn group_names_cannot_clash_with_apps() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["group", "add", "web", "--app", "web"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not clash"));
}

#[test]
fn removing_an_app_updates_groups() {
    let (dir, project) = workspace();
    let second = dir.path().join("second");
    std::fs::create_dir(&second).unwrap();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["app", "add", "api", "--path"]).arg(&second).assert().success();
    turnout(dir.path())
        .args(["group", "add", "contour", "--app", "web", "--app", "api"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "remove", "web", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed 'web' from groups: contour"));
    turnout(dir.path())
        .args(["group", "show", "contour"])
        .assert()
        .success()
        .stdout(predicate::str::contains("web").not());
}

/// A group emptied by an app's removal goes, and the state forgets it as
/// `group remove` makes it: left as the last switch, it made the next `use -`
/// fail with "no app or group named 'solo'".
#[test]
fn a_group_emptied_by_an_app_removal_is_no_last_switch() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["group", "add", "solo", "--app", "web"]).assert().success();
    turnout(dir.path()).args(["use", "solo", "staging", "--no-check"]).assert().success();
    turnout(dir.path())
        .args(["app", "remove", "web", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed the groups it emptied: solo"));
    let state = std::fs::read_to_string(dir.path().join("state.json")).unwrap();
    assert!(!state.contains("solo"), "{state}");
    turnout(dir.path())
        .args(["use", "-"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nothing to go back to"));
}

/// The completion helper feeds live names to the shell; `use` accepts apps and
/// groups together, so `targets` must carry both.
#[test]
fn complete_lists_live_entity_names() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["group", "add", "contour", "--app", "web"]).assert().success();

    turnout(dir.path())
        .args(["credential", "add", "deployer", "--user", "deploy"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["path", "add", "webroot", "--dir", "/var/www/site"])
        .assert()
        .success();

    turnout(dir.path()).args(["complete", "apps"]).assert().success().stdout("web\n");
    turnout(dir.path()).args(["complete", "servers"]).assert().success().stdout("staging\n");
    // `use` accepts apps and groups together - its own kind since v0.11.0, when
    // "targets" became the name of the deploy-target catalog.
    turnout(dir.path())
        .args(["complete", "bindable"])
        .assert()
        .success()
        .stdout(predicate::str::contains("web").and(predicate::str::contains("contour")));
    turnout(dir.path())
        .args([
            "target",
            "add",
            "web-staging",
            "--app",
            "web",
            "--server",
            "staging",
            "--credential",
            "deployer",
            "--path",
            "webroot",
        ])
        .assert()
        .success();
    turnout(dir.path()).args(["complete", "targets"]).assert().success().stdout("web-staging\n");
    // What a target is called by its app and profile, and what a group can
    // be deployed as.
    turnout(dir.path()).args(["complete", "profiles"]).assert().success().stdout("web@staging\n");
    turnout(dir.path())
        .args(["complete", "consists"])
        .assert()
        .success()
        .stdout("contour@staging\n");
    // The two catalogs born in the v0.9 split complete too - their absence
    // went unnoticed until v0.10.1.
    turnout(dir.path()).args(["complete", "credentials"]).assert().success().stdout("deployer\n");
    turnout(dir.path()).args(["complete", "paths"]).assert().success().stdout("webroot\n");
}

/// bash gets the dynamic wrapper appended; other shells stay untouched.
#[test]
fn bash_completions_carry_the_dynamic_wrapper() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["completions", "bash"]).assert().success().stdout(
        predicate::str::contains("_turnout_dynamic").and(predicate::str::contains("-F _turnout_dynamic -o nosort -o bashdefault -o default turnout tn")),
    );
    turnout(dir.path())
        .args(["completions", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("_turnout_dynamic").not());
}

#[test]
fn completions_cover_the_command_surface() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path())
        .args(["completions", "powershell"])
        .assert()
        .success()
        .stdout(predicate::str::contains("turnout").and(predicate::str::contains("deploy")));
}

/// Pickers only stand in on a terminal; piped runs must keep failing loudly
/// rather than blocking on a prompt nobody can answer.
#[test]
fn missing_names_still_fail_without_a_terminal() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();

    for args in [
        vec!["app", "show"],
        vec!["server", "show"],
        vec!["use"],
        vec!["use", "myapp"],
        vec!["pass", "copy"],
    ] {
        turnout(dir.path())
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("no terminal to prompt on").or(predicate::str::contains("no credentials yet")));
    }
}

/// One credential or one path is no answer to a missing name in a script.
/// Both pickers used to hand back the only entry without a terminal, so
/// `turnout credential remove -y "$NAME"` with `$NAME` empty removed the only
/// credential, its secret and every target that used it.
#[test]
fn the_only_credential_or_path_is_not_taken_without_a_terminal() {
    let (dir, project) = workspace();
    a_full_target(dir.path(), &project, &[]);
    for args in [
        vec!["credential", "remove", "--yes"],
        vec!["path", "remove", "--yes"],
        vec!["pass", "remove", "--yes"],
        vec!["credential", "show"],
    ] {
        turnout(dir.path())
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("name is required: no terminal to prompt on"));
    }
    turnout(dir.path())
        .args(["target", "show", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("deploy").and(predicate::str::contains("wwwroot")));
}

/// Confirmations are prompts too: unattended they must name `--yes` rather than
/// failing with dialoguer's bare "not a terminal", and must remove nothing.
#[test]
fn destructive_commands_explain_how_to_skip_the_prompt() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["group", "add", "contour", "--app", "myapp"]).assert().success();

    for args in [
        vec!["app", "remove", "myapp"],
        vec!["server", "remove", "staging"],
        vec!["group", "remove", "contour"],
    ] {
        turnout(dir.path())
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("--yes").and(predicate::str::contains("no terminal to prompt on")));
    }

    // Nothing was confirmed, so nothing may have been removed.
    turnout(dir.path())
        .args(["app", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp"));
    turnout(dir.path())
        .args(["server", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("staging"));
    turnout(dir.path())
        .args(["group", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("contour"));
}

/// A scripted `pass set` reads the secret from stdin; an empty pipe is a
/// forgotten value, not an intentionally empty secret.
#[test]
fn pass_set_says_when_no_secret_arrived_on_stdin() {
    let (dir, _project) = workspace();
    add_credential(dir.path());

    turnout(dir.path())
        .args(["pass", "set", "deploy"])
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicate::str::contains("no secret on stdin"));
}

/// The deploy wizard is interactive by nature; scripts must be told what to
/// use instead rather than hanging on a prompt.
#[test]
fn deploy_setup_refuses_to_run_unattended() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["deploy-setup", "web"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is a wizard").and(predicate::str::contains("turnout server edit")));
}

/// Every state change lands in the journal, and `status` shows the tail.
/// Secrets never do - `pass` is not journaled at all.
#[test]
fn actions_are_journaled_without_secrets() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["use", "web", "staging", "--no-check"]).assert().success();
    // The remote user is deliberately not the credential's name: the journal
    // records the entity that was created, and must not carry the login itself.
    turnout(dir.path())
        .args(["credential", "add", "staging-access", "--user", "deploy-account"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["pass", "set", "staging-access"])
        .env("TURNOUT_KEYRING", "insecure-file")
        .write_stdin("hunter2-topsecret")
        .assert()
        .success();

    // Edits and group actions went unjournaled until v0.10.1; keep them pinned.
    turnout(dir.path()).args(["server", "edit", "staging", "--label", "Staging"]).assert().success();
    turnout(dir.path()).args(["group", "add", "contour", "--app", "web"]).assert().success();

    let journal = std::fs::read_to_string(dir.path().join("journal.jsonl")).unwrap();
    assert!(journal.contains(r#""action":"use""#), "{journal}");
    assert!(journal.contains(r#""action":"app.add""#), "{journal}");
    assert!(journal.contains(r#""action":"server.edit""#), "{journal}");
    assert!(journal.contains(r#""action":"group.add""#), "{journal}");
    assert!(!journal.contains("hunter2"), "the secret leaked: {journal}");
    assert!(!journal.contains("deploy-account"), "the login leaked: {journal}");

    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("Recent\n").and(predicate::str::contains("web -> staging")));
}

#[test]
fn status_counts_catalogs() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("  myapp ").and(predicate::str::contains("servers      staging")));
}

/// The update check is off under `CI`, which is exactly where these tests run,
/// so they switch it back on explicitly - otherwise they would pass by
/// checking nothing.
fn with_update_check(data_dir: &std::path::Path) -> Command {
    let mut cmd = turnout(data_dir);
    cmd.env("TURNOUT_UPDATE_CHECK", "1").env_remove("CI");
    cmd
}

/// The hidden helper the background process runs. Pointing it at an
/// unreachable host proves the failure path: the attempt is recorded so the
/// next command does not retry immediately, and no version is invented.
///
/// `setup` runs with the check disabled on purpose. Enabled, it would spawn a
/// background lookup against the real GitHub, and that answer - not the failure
/// under test - is what would land in the cache.
#[test]
fn a_failed_update_lookup_is_recorded_without_a_version() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    with_update_check(dir.path())
        .env("TURNOUT_UPDATE_URL", "http://update-check.invalid/releases/latest")
        .arg("check-update")
        .assert()
        .success();

    let cache = std::fs::read_to_string(dir.path().join("update-check.json")).unwrap();
    assert!(cache.contains("checked_at"), "{cache}");
    assert!(!cache.contains("latest"), "an unreachable host must not yield a version: {cache}");
}

/// GitHub's release pages as an update asks for them: the page of the latest
/// release leads to `v<stable>`, and below it lies the list of channels.
fn spawn_releases(stable: &str, alpha: &str) -> String {
    use std::io::{BufRead, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/releases", listener.local_addr().unwrap());
    let page = format!("{base}/tag/v{stable}");
    let list = serde_json::json!({
        "format": 1,
        "project": "turnout",
        "channels": { "stable": { "version": stable }, "alpha": { "version": alpha } },
    })
    .to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
            let asked = lines.next().and_then(Result::ok).unwrap_or_default();
            // To the end of the request: a socket closed with bytes unread is
            // reset, and takes the answer with it.
            while lines.next().and_then(Result::ok).is_some_and(|line| !line.is_empty()) {}
            let answer = match asked.split(' ').nth(1) {
                Some("/releases/latest") => format!("HTTP/1.1 302 Found\r\nLocation: {page}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                Some("/releases/latest/download/channels.json") => {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list}", list.len())
                }
                _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
            };
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    format!("{base}/latest")
}

/// The alpha channel is chosen once and followed from then on - by the update
/// and by the daily check - and nobody who did not choose it hears of an
/// early build.
#[test]
fn early_builds_are_offered_only_on_the_alpha_channel() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    let current = env!("CARGO_PKG_VERSION");
    let releases = spawn_releases(current, "99.0.0-alpha.2");
    let update = |args: &[&str]| {
        let output = turnout(dir.path())
            .env("TURNOUT_UPDATE_URL", &releases)
            .args(["self-update", "--force"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let checked = || {
        with_update_check(dir.path())
            .env("TURNOUT_UPDATE_URL", &releases)
            .arg("check-update")
            .assert()
            .success();
        std::fs::read_to_string(dir.path().join("update-check.json")).unwrap()
    };

    let said = update(&[]);
    assert!(said.contains(&format!("turnout {current} is already the latest release.")), "{said}");
    assert!(!checked().contains("99.0.0"), "an early build reached the stable channel");

    // Without a terminal and without --yes nothing is replaced: it is offered.
    let said = update(&["--channel", "alpha"]);
    assert!(said.contains("follows the alpha channel"), "{said}");
    assert!(said.contains(&format!("turnout 99.0.0-alpha.2 is available (you have {current}).")), "{said}");
    let said = update(&[]);
    assert!(said.contains("99.0.0-alpha.2 is available"), "the channel was not kept: {said}");
    assert!(checked().contains("99.0.0-alpha.2"));

    let said = update(&["--channel", "stable"]);
    assert!(said.contains(&format!("turnout {current} is already the latest release.")), "{said}");
    assert!(!checked().contains("99.0.0"), "what the other channel found stayed in the cache");
}

/// A newer version in the cache must never reach piped output: scripts read
/// stdout, and a version notice in the middle of it is noise.
#[test]
fn the_update_notice_stays_out_of_piped_output() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    let cache = format!(r#"{{"checked_at":{},"latest":"99.0.0"}}"#, u64::MAX / 2);
    std::fs::write(dir.path().join("update-check.json"), cache).unwrap();

    with_update_check(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("99.0.0").not())
        .stderr(predicate::str::contains("99.0.0").not());
}

/// Turning the check off means nothing is looked up at all - no cache file
/// appears, so no background process went out to the network.
#[test]
fn the_update_check_can_be_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    turnout(dir.path())
        .env("TURNOUT_UPDATE_CHECK", "off")
        .env_remove("CI")
        .arg("status")
        .assert()
        .success();
    // The spawn is fire-and-forget; give a stray one time to land.
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(
        !dir.path().join("update-check.json").exists(),
        "a disabled check must not reach the network or write a cache"
    );
}

/// A command must not fail because the update check did.
#[test]
fn a_broken_update_check_never_fails_the_command() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    with_update_check(dir.path())
        .env("TURNOUT_UPDATE_URL", "http://update-check.invalid/releases/latest")
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("Gateway  not running"));
}

/// A binary left over from a previous `self-update` is swept by any later
/// command - not only by `self-update` itself, which nobody runs twice in a
/// row. Until it is swept it costs a full binary worth of disk.
#[test]
fn a_leftover_binary_from_self_update_is_swept() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join(if cfg!(windows) { "turnout.exe" } else { "turnout" });
    std::fs::copy(assert_cmd::cargo::cargo_bin("turnout"), &exe).unwrap();

    let mut leftover = exe.clone().into_os_string();
    leftover.push(".old");
    let leftover = std::path::PathBuf::from(leftover);
    std::fs::write(&leftover, b"the previous binary").unwrap();

    // A plain command, unrelated to updating. Not `--version`: clap answers
    // that one itself and exits before any of our code runs.
    //
    // Retried on ETXTBSY: on Unix a concurrently spawning test can inherit
    // the copy's write descriptor between fork and exec (descriptors only
    // close when exec flips CLOEXEC), and executing our fresh binary in that
    // window answers "Text file busy". The window is microseconds; retrying
    // is the standard cure, failing the suite over it is a flake.
    let output = {
        let mut tries = 0;
        loop {
            let attempt = std::process::Command::new(&exe)
                .env("TURNOUT_DATA_DIR", dir.path())
                .env("TURNOUT_UPDATE_CHECK", "0")
                .arg("status")
                .output();
            match attempt {
                Ok(output) => break output,
                Err(err) if err.raw_os_error() == Some(26) && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(err) => panic!("cannot run the copied binary: {err}"),
            }
        }
    };
    assert!(output.status.success(), "status must succeed: {}", String::from_utf8_lossy(&output.stderr));

    assert!(!leftover.exists(), "the leftover binary should have been removed");
    assert!(exe.exists(), "the running binary must survive the sweep");
}

/// A round trip through a file is the whole point of export/import: what comes
/// out on the other machine has to be what went in.
#[test]
fn a_setup_survives_export_and_import() {
    let (source, project) = workspace();
    turnout(source.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(source.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", "7100"])
        .assert()
        .success();

    let file = source.path().join("export.json");
    turnout(source.path()).args(["export", "--output"]).arg(&file).assert().success();

    let target = tempfile::tempdir().unwrap();
    turnout(target.path()).args(["setup", "--yes"]).assert().success();
    turnout(target.path()).arg("import").arg(&file).assert().success();
    turnout(target.path())
        .args(["app", "show", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("localhost:7100"));
    turnout(target.path())
        .args(["server", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("staging"));
}

/// Without `--with-secrets` the file must be safe to hand around: it carries
/// the access record but not the value behind it.
#[test]
fn a_plain_export_carries_no_secret_values() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    add_credential(dir.path());
    turnout(dir.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .args(["pass", "set", "deploy"])
        .write_stdin("hunter2")
        .assert()
        .success();

    let file = dir.path().join("export.json");
    turnout(dir.path()).args(["export", "--output"]).arg(&file).assert().success();

    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("hunter2"), "the secret leaked into a plain export: {text}");
    assert!(text.contains("\"user\": \"deploy\""), "the credential itself should still travel: {text}");
}

/// Secrets travel only under a passphrase, and arrive usable on the far side.
#[test]
fn secrets_travel_encrypted_and_arrive_usable() {
    let (source, project) = workspace();
    turnout(source.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(source.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    add_credential(source.path());
    turnout(source.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .args(["pass", "set", "deploy"])
        .write_stdin("hunter2")
        .assert()
        .success();

    let file = source.path().join("export.json");
    turnout(source.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .args(["export", "--with-secrets", "--output"])
        .arg(&file)
        .write_stdin("lab passphrase")
        .assert()
        .success();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("hunter2"), "the secret must be encrypted: {text}");

    let target = tempfile::tempdir().unwrap();
    turnout(target.path()).args(["setup", "--yes"]).assert().success();
    turnout(target.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .arg("import")
        .arg(&file)
        .write_stdin("lab passphrase")
        .assert()
        .success();
    turnout(target.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("hunter2"));
}

/// A wrong passphrase must leave the machine untouched. Writing the catalogs
/// first and failing on the secrets would hand back half a setup - and the
/// retry would then hit "already exists" on everything.
#[test]
fn a_wrong_passphrase_imports_nothing_at_all() {
    let (source, project) = workspace();
    turnout(source.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(source.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    add_credential(source.path());
    turnout(source.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .args(["pass", "set", "deploy"])
        .write_stdin("hunter2")
        .assert()
        .success();
    let file = source.path().join("export.json");
    turnout(source.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .args(["export", "--with-secrets", "--output"])
        .arg(&file)
        .write_stdin("right passphrase")
        .assert()
        .success();

    let target = tempfile::tempdir().unwrap();
    turnout(target.path()).args(["setup", "--yes"]).assert().success();
    turnout(target.path())
        .env("TURNOUT_KEYRING", "insecure-file")
        .arg("import")
        .arg(&file)
        .write_stdin("wrong passphrase")
        .assert()
        .failure()
        .stderr(predicate::str::contains("wrong passphrase"));

    turnout(target.path())
        .args(["app", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No apps yet"));
}

/// The local setup wins unless `--force` says otherwise.
#[test]
fn import_keeps_local_entries_unless_forced() {
    let (source, project) = workspace();
    turnout(source.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", "7100"])
        .assert()
        .success();
    let file = source.path().join("export.json");
    turnout(source.path()).args(["export", "--output"]).arg(&file).assert().success();

    let (target, other) = workspace();
    turnout(target.path())
        .args(["app", "add", "web", "--path"])
        .arg(&other)
        .args(["--port", "9999"])
        .assert()
        .success();

    turnout(target.path())
        .arg("import")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("Skipped").and(predicate::str::contains("--force")));
    turnout(target.path())
        .args(["app", "show", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("localhost:9999"));

    turnout(target.path()).arg("import").arg(&file).arg("--force").assert().success();
    turnout(target.path())
        .args(["app", "show", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("localhost:7100"));
}

/// The import holds what arrives to what `add` holds it to. It used to let an
/// app `web` in beside a group `web` here, after which `use web prod` bound
/// the app alone without a word - and a name `add` refuses walked in too.
#[test]
fn an_import_refuses_what_add_would_refuse() {
    let (source, project) = workspace();
    for name in ["web", "api"] {
        turnout(source.path()).args(["app", "add", name, "--path"]).arg(&project).assert().success();
    }
    let file = source.path().join("export.json");
    turnout(source.path()).args(["export", "--output"]).arg(&file).assert().success();
    // A name no `app add` takes, as a hand-edited file carries it.
    let text = std::fs::read_to_string(&file).unwrap().replace("\"name\": \"api\"", "\"name\": \"Not Valid\"");
    std::fs::write(&file, text).unwrap();

    let (target, other) = workspace();
    turnout(target.path()).args(["app", "add", "docs", "--path"]).arg(&other).assert().success();
    turnout(target.path()).args(["group", "add", "web", "--app", "docs"]).assert().success();
    turnout(target.path()).args(["import", "--force"]).arg(&file).assert().success().stdout(
        predicate::str::contains("Refused 2 item(s)")
            .and(predicate::str::contains("app 'web': a group named 'web' exists here"))
            .and(predicate::str::contains("app 'Not Valid': invalid name")),
    );
    let apps = read_apps(target.path());
    let names: Vec<&str> = apps.iter().map(|app| app["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["docs"], "nothing refused may land in the catalog");
}

/// A secret follows its credential. The import used to write every secret in
/// the file, so a kept local `deploy` entry ended up with the other machine's
/// password and no copy of its own anywhere.
#[test]
fn an_import_keeps_the_secret_of_a_credential_it_keeps() {
    let (source, _) = workspace();
    add_staging(source.path());
    add_credential(source.path());
    turnout(source.path())
        .args(["pass", "set", "deploy"])
        .write_stdin("from-the-file")
        .assert()
        .success();
    let file = source.path().join("export.json");
    turnout(source.path())
        .args(["export", "--with-secrets", "--output"])
        .arg(&file)
        .write_stdin("lab passphrase")
        .assert()
        .success();

    let (target, _) = workspace();
    add_credential(target.path());
    turnout(target.path())
        .args(["pass", "set", "deploy"])
        .write_stdin("kept-here")
        .assert()
        .success();
    turnout(target.path())
        .arg("import")
        .arg(&file)
        .write_stdin("lab passphrase")
        .assert()
        .success()
        .stdout(predicate::str::contains("Kept this machine's secret of 'deploy'").and(predicate::str::contains("Restored").not()));
    turnout(target.path())
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("kept-here"));

    // With --force the file's credential wins, and its secret comes with it.
    turnout(target.path())
        .args(["import", "--force"])
        .arg(&file)
        .write_stdin("lab passphrase")
        .assert()
        .success()
        .stdout(predicate::str::contains("Restored 1 secret(s)"));
    turnout(target.path())
        .args(["pass", "copy", "deploy", "--show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("from-the-file"));
}

/// Another machine hands out the same numbers: an app arriving on a gateway
/// port an app here already holds would leave two listeners on one port - the
/// v0.13.1 defect, reached by the one door that skips `app add`. The app here
/// keeps its port, the arriving one moves, and the import says so.
#[test]
fn an_imported_app_moves_off_a_port_an_app_here_holds() {
    let (source, project) = workspace();
    turnout(source.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", "7150"])
        .assert()
        .success();
    let file = source.path().join("export.json");
    turnout(source.path()).args(["export", "--output"]).arg(&file).assert().success();

    let (target, other) = workspace();
    turnout(target.path())
        .args(["app", "add", "docs", "--path"])
        .arg(&other)
        .args(["--port", "7150"])
        .assert()
        .success();
    turnout(target.path())
        .arg("import")
        .arg(&file)
        .assert()
        .success()
        .stdout(predicate::str::contains("'web' moved to gateway port").and(predicate::str::contains("7150 is 'docs''s")));

    assert_ne!(gateway_port_of(target.path(), "web"), 7150);
    assert_eq!(gateway_port_of(target.path(), "docs"), 7150, "the app already here keeps its port");
}

/// Data written by a newer turnout must stop the command with an explanation,
/// not with a parse error from somewhere deep in a catalog. The files may well
/// still parse and mean something different, which is the dangerous case.
#[test]
fn a_newer_data_directory_is_refused_with_a_way_out() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    std::fs::write(dir.path().join("meta.json"), r#"{"schema_version": 99}"#).unwrap();

    turnout(dir.path())
        .args(["app", "list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("newer turnout").and(predicate::str::contains("self-update")));

    // Nothing may be rewritten on the way out.
    let meta = std::fs::read_to_string(dir.path().join("meta.json")).unwrap();
    assert!(meta.contains("99"), "the marker must be left alone: {meta}");
}

/// The version marker is read on every command, so a current directory has to
/// stay silent and untouched - a migration notice on every run would be noise.
#[test]
fn a_current_data_directory_migrates_nothing() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();

    turnout(dir.path())
        .args(["app", "list"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Migrating").not());

    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("settings-backup"))
        .collect();
    assert!(backups.is_empty(), "no backup folder should appear for a no-op");
}

/// A migration that fails after rewriting something leaves the schema where
/// it was, so every command - a prompt's `status --short`, Tab completion -
/// runs it again. Each run used to copy the whole directory into a new
/// backup folder first; the one copy of the files as they were is reused.
#[test]
fn a_failing_migration_does_not_multiply_backups() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("meta.json"), r#"{"schema_version": 2}"#).unwrap();
    std::fs::write(
        dir.path().join("servers.json"),
        r#"[{"name":"staging","url":"https://staging.example.com","credential":"deploy","deploy":{"web":"wwwroot"}}]"#,
    )
    .unwrap();
    std::fs::write(dir.path().join("apps.json"), "[{").unwrap();

    for args in [vec!["status", "--short"], vec!["complete", "apps"], vec!["app", "list"]] {
        let _ = turnout(dir.path()).args(&args).output().unwrap();
    }
    turnout(dir.path())
        .args(["app", "list"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("migration 3 -> 4 failed").and(predicate::str::contains("settings-backup-v2")));
    let backups = || -> Vec<String> {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("settings-backup"))
            .collect()
    };
    assert_eq!(backups(), vec!["settings-backup-v2"]);

    // Repaired by hand, the next command finishes the migration.
    std::fs::write(dir.path().join("apps.json"), "[]").unwrap();
    turnout(dir.path()).args(["server", "list"]).assert().success();
    assert_eq!(schema_of(dir.path()), u64::from(current_schema()));
    assert_eq!(backups(), vec!["settings-backup-v2"]);
    assert!(
        !dir.path().join("settings-backup-v2").join("MIGRATION-UNFINISHED.txt").exists(),
        "a finished migration's copy is not reused by the next one"
    );
}

/// A live run against a real stand found this: with no password stored,
/// `key setup` generated a key pair, wrote it to `~/.ssh`, and only *then*
/// failed on the missing password. The user was left with a key they never
/// asked for - and the next attempt refused to start because that key was in
/// the way.
///
/// Nothing may be created until there is a way to sign in. The test names the
/// key file the command would use and asserts it is not there afterwards.
#[test]
fn key_setup_writes_no_key_when_it_cannot_sign_in() {
    let (dir, _project) = workspace();
    add_staging(dir.path());
    // A password credential with nothing in the (isolated, file-backed)
    // keyring: the exact shape the live run hit.
    turnout(dir.path())
        .args(["credential", "add", "keyless", "--user", "deploy", "--auth", "password"])
        .assert()
        .success();

    let home = directories::UserDirs::new().expect("a home directory");
    let would_write = home.home_dir().join(".ssh").join("id_ed25519_keyless");
    assert!(!would_write.exists(), "the test's own key path must start clean: {}", would_write.display());

    turnout_secrets(dir.path())
        .args(["key", "setup", "staging", "--credential", "keyless"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no password stored"))
        .stderr(predicate::str::contains("turnout pass set keyless"));

    assert!(
        !would_write.exists(),
        "a key was written before the sign-in was known to be possible: {}",
        would_write.display()
    );
    assert!(
        !would_write.with_extension("pub").exists(),
        "the public half was left behind: {}",
        would_write.display()
    );

    // A password stored is not a password that works: a wrong one, a server
    // that is down, an account sshd does not let in. Here the server does not
    // answer at all, and the key must still not be written - up to v0.26 it
    // was, before the first connection was tried.
    let (dead, reservation) = reserved_port();
    drop(reservation);
    turnout(dir.path())
        .args([
            "server",
            "add",
            "down",
            "--url",
            &format!("http://127.0.0.1:{dead}"),
            "--host",
            &format!("127.0.0.1:{dead}"),
        ])
        .assert()
        .success();
    let credential = format!("turnout-test-unreachable-{}", std::process::id());
    turnout(dir.path())
        .args(["credential", "add", &credential, "--user", "deploy", "--auth", "password"])
        .assert()
        .success();
    turnout_secrets(dir.path())
        .args(["pass", "set", &credential])
        .write_stdin("stored but useless\n")
        .assert()
        .success();
    let would_write = home.home_dir().join(".ssh").join(format!("id_ed25519_{credential}"));
    assert!(!would_write.exists(), "the test's own key path must start clean: {}", would_write.display());

    let attempt = turnout_secrets(dir.path())
        .args(["key", "setup", "down", "--credential", &credential])
        .assert()
        .failure();
    // The key path is in the real home: a run that wrote it anyway must not
    // leave it there, so it is taken away before the verdict.
    let written = would_write.exists();
    let mut public = would_write.clone().into_os_string();
    public.push(".pub");
    let public_written = std::path::Path::new(&public).exists();
    let _ = std::fs::remove_file(&would_write);
    let _ = std::fs::remove_file(&public);
    attempt.stderr(predicate::str::contains("cannot sign in"));
    assert!(
        !written && !public_written,
        "a key was written before the server let anyone in: {}",
        would_write.display()
    );
}

// --- background jobs (v0.20.0) ----------------------------------------------

/// A shell snippet that pauses for about `seconds`, in the shell turnout runs
/// app commands through.
fn pause_for(seconds: u32) -> String {
    if cfg!(windows) {
        format!("ping -n {} 127.0.0.1 >nul", seconds + 1)
    } else {
        format!("sleep {seconds}")
    }
}

/// Poll until `check` holds, or fail after `seconds` with what was last seen.
fn eventually(seconds: u64, what: &str, mut check: impl FnMut() -> Result<(), String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    loop {
        match check() {
            Ok(()) => return,
            Err(seen) if std::time::Instant::now() > deadline => panic!("{what} did not happen within {seconds}s; last seen:\n{seen}"),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
}

/// Stops a job started in the background even when an assertion panics:
/// otherwise it outlives the test, keeps whatever port it listens on, and
/// holds its project directory open - which Windows then cannot delete.
struct StopsJob {
    dir: std::path::PathBuf,
    app: &'static str,
    command: &'static str,
}

impl StopsJob {
    fn new(dir: &std::path::Path, app: &'static str, command: &'static str) -> Self {
        Self {
            dir: dir.to_path_buf(),
            app,
            command,
        }
    }
}

impl Drop for StopsJob {
    fn drop(&mut self) {
        let _ = turnout(&self.dir).args(["stop", self.app, self.command]).output();
    }
}

fn stdout_of(dir: &std::path::Path, args: &[&str]) -> String {
    let output = turnout(dir).args(args).output().unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The point of v0.20.0: `--detach` returns at once, the job runs on without
/// the turnout that started it, the console over it works - and `stop` takes
/// the whole tree down, not only the process it recorded.
#[test]
fn a_detached_job_outlives_turnout_and_stops_with_its_tree() {
    let (dir, project) = workspace();
    // Writes the marker only if it is still alive after the pause: a stop that
    // killed the shell and left its children would let it through. The job has
    // to outlive the six commands below that expect it running; 4 seconds did
    // not, once the suite grew loaded enough that each turnout took most of one,
    // and the second `run -d` found the job over and started again.
    const PAUSE: u64 = 15;
    let serve = format!("echo started-line && {} && echo late> marker.txt", pause_for(PAUSE as u32));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("serve={serve}")])
        .assert()
        .success();

    let _stops = StopsJob::new(dir.path(), "myapp", "serve");
    turnout(dir.path())
        .args(["run", "serve", "myapp", "--detach"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp serve runs in the background").and(predicate::str::contains("turnout stop myapp serve")));
    // The job has started by the time `run -d` returns, so its pause ends
    // no later than this plus the pause.
    let launched = std::time::Instant::now();
    let ps = stdout_of(dir.path(), &["ps"]);
    assert!(predicate::str::is_match(r"myapp serve\s+running \(bg\)").unwrap().eval(&ps), "{ps}");
    eventually(10, "the job's first line in its log", || {
        let out = stdout_of(dir.path(), &["logs", "myapp", "serve"]);
        if out.contains("started-line") { Ok(()) } else { Err(out) }
    });

    // One copy of a job at a time: the second would truncate the first one's log.
    turnout(dir.path())
        .args(["run", "serve", "myapp", "-d"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("myapp serve is already running"));
    turnout(dir.path())
        .args(["run", "serve", "myapp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("myapp serve is already running"));

    turnout(dir.path())
        .args(["stop", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Stopped myapp serve"));
    assert!(!stdout_of(dir.path(), &["ps"]).contains("myapp serve"));
    turnout(dir.path())
        .args(["stop", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Nothing of myapp is running"));
    // Past the pause: nothing of the tree survived to write the marker.
    let past_the_pause = launched + std::time::Duration::from_secs(PAUSE + 2);
    std::thread::sleep(past_the_pause.saturating_duration_since(std::time::Instant::now()));
    assert!(!project.join("marker.txt").exists(), "a child of the stopped job lived on");
}

/// A job that dies at once is not reported as running in the background: the
/// output and the exit code come back to the terminal that asked.
#[test]
fn a_detached_job_that_fails_at_once_says_so() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "boom=echo about to fail && exit 3", "--command", "quick=echo quick-out"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["run", "boom", "myapp", "--detach"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("about to fail").and(predicate::str::contains("myapp boom failed at once (exit 3)")));
    turnout(dir.path())
        .args(["run", "quick", "myapp", "--detach"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp quick finished at once"));
    let ps = stdout_of(dir.path(), &["ps"]);
    assert!(predicate::str::is_match(r"myapp boom\s+failed \(exit 3\)").unwrap().eval(&ps), "{ps}");
    assert!(predicate::str::is_match(r"myapp quick\s+done").unwrap().eval(&ps), "{ps}");
    turnout(dir.path())
        .args(["logs", "myapp", "quick"])
        .assert()
        .success()
        .stdout(predicate::str::contains("quick-out"));
}

/// `logs -f` prints as the job writes and returns when the job ends - a
/// follow that outlived its job would be one more Ctrl+C for nothing.
#[test]
fn following_a_log_ends_with_the_job() {
    let (dir, project) = workspace();
    let tick = format!("echo first-tick && {} && echo last-tick", pause_for(2));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("tick={tick}")])
        .assert()
        .success();
    let _stops = StopsJob::new(dir.path(), "myapp", "tick");
    turnout(dir.path()).args(["run", "tick", "myapp", "-d"]).assert().success();
    turnout(dir.path())
        .args(["logs", "myapp", "tick", "--follow"])
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .success()
        .stdout(predicate::str::contains("first-tick").and(predicate::str::contains("last-tick")));
    // `-n` keeps the end.
    let last = stdout_of(dir.path(), &["logs", "myapp", "tick", "-n", "1"]);
    assert!(last.contains("last-tick") && !last.contains("first-tick"), "{last}");
}

/// A job started in another terminal is a job too: `ps` lists it, and `stop`
/// ends it the way Ctrl+C in that terminal would.
#[test]
fn a_foreground_job_is_listed_and_can_be_stopped_from_elsewhere() {
    let (dir, project) = workspace();
    let long = format!("echo fg-start && {} && echo never> marker.txt", pause_for(10));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("long={long}")])
        .assert()
        .success();
    let mut foreground = turnout_process(dir.path());
    foreground
        .args(["run", "long", "myapp"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // A shell with job control gives every command a process group of its own;
    // the test harness does not, so the test does what the shell would.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut foreground, 0);
    // Dropped in reverse: the stop first, which takes the job's tree down,
    // then the kill, for a turnout that did not go.
    let mut child = ChildGuard(foreground.spawn().unwrap());
    let _stops = StopsJob::new(dir.path(), "myapp", "long");
    eventually(10, "the foreground job in ps", || {
        let ps = stdout_of(dir.path(), &["ps"]);
        // Running, and not marked as a background job.
        if predicate::str::is_match(r"myapp long\s+running\s+\d").unwrap().eval(&ps) {
            Ok(())
        } else {
            Err(ps)
        }
    });
    turnout(dir.path())
        .args(["stop", "myapp", "long"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Stopped myapp long"));
    let status = child.0.wait().unwrap();
    assert!(!status.success(), "the stopped turnout exited cleanly: {status}");
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(!stdout_of(dir.path(), &["ps"]).contains("myapp long"));
}

/// A server that ignores SIGTERM is stopped all the same. The supervisor
/// dies on the signal at once, and `stop` used to take that for the job:
/// "Stopped", with the server still running and holding its port.
#[cfg(unix)]
#[test]
fn stop_takes_down_a_background_job_that_ignores_sigterm() {
    let (dir, project) = workspace();
    // Ignores TERM, as a server that drains slowly or not at all does; the
    // `sleep` it runs inherits that. The pid says whom to look for after.
    let stubborn = "trap '' TERM; echo $$ > job.pid; echo stubborn-start; sleep 30";
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("serve={stubborn}")])
        .assert()
        .success();
    let _stops = StopsJob::new(dir.path(), "myapp", "serve");
    turnout(dir.path()).args(["run", "serve", "myapp", "--detach"]).assert().success();
    let pid_file = project.join("job.pid");
    eventually(10, "the job's pid", || {
        std::fs::read_to_string(&pid_file).map(|_| ()).map_err(|err| err.to_string())
    });
    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();

    turnout(dir.path())
        .args(["stop", "myapp", "serve"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Stopped myapp serve"));
    let alive = || std::process::Command::new("kill").args(["-0", &pid]).status().unwrap().success();
    eventually(3, "the job to be gone", || if alive() { Err(format!("pid {pid} is alive")) } else { Ok(()) });
}

/// Logs go where `TURNOUT_LOG_DIR` says, and `logs` finds them there.
#[test]
fn logs_go_where_the_log_directory_says() {
    let (dir, project) = workspace();
    let elsewhere = dir.path().join("elsewhere");
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "hello=echo moved-out"])
        .assert()
        .success();
    turnout(dir.path())
        .env("TURNOUT_LOG_DIR", &elsewhere)
        .args(["run", "hello", "myapp"])
        .assert()
        .success();
    assert!(elsewhere.join("myapp.hello.log").is_file());
    assert!(!dir.path().join("logs").join("myapp.hello.log").exists());
    // The record knows where the log went, so `logs` needs no setting to find it.
    turnout(dir.path())
        .args(["logs", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("moved-out"));
}

// --- notifications and kept failures (v0.21.0) ------------------------------

/// Wait until `count` notifications have been sent, and return them.
fn toasts_eventually(dir: &std::path::Path, count: usize) -> Vec<serde_json::Value> {
    eventually(15, &format!("{count} notification(s)"), || {
        let sent = toasts(dir);
        if sent.len() >= count { Ok(()) } else { Err(format!("{sent:#?}")) }
    });
    toasts(dir)
}

/// The point of v0.21.0: a background job says how it went, once, and a
/// failure's output outlives the next run - the toast pointed at it, and the
/// retry must not erase what it pointed at.
#[test]
fn a_background_failure_is_one_notification_and_its_log_is_kept() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args([
            "--command",
            "boom=echo compiling && echo error: expected a semicolon && echo npm error code 3 && exit 3",
        ])
        .assert()
        .success();
    turnout(dir.path()).args(["run", "boom", "myapp", "--detach"]).assert().code(3);

    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent.len(), 1, "{sent:#?}");
    let toast = &sent[0];
    assert_eq!(toast["title"], "myapp boom failed");
    // The compiler's line, not the package manager's closing words.
    assert_eq!(toast["body"], "error: expected a semicolon");
    let note = toast["note"].as_str().unwrap();
    assert!(note.starts_with("exit 3 after") && note.ends_with("turnout logs myapp boom --failed"), "{note}");
    assert_eq!(toast["stay"], "long");
    let kept = dir.path().join("logs").join("failed").join("myapp.boom.log");
    let open = toast["open"].as_str().unwrap();
    assert!(open.starts_with("file://") && open.ends_with("/logs/failed/myapp.boom.log"), "{open}");
    assert!(std::fs::read_to_string(&kept).unwrap().contains("compiling"));

    // The next run succeeds: its own log is fresh, the failure is still there.
    turnout(dir.path())
        .args(["app", "edit", "myapp", "--command", "boom=echo fixed-now"])
        .assert()
        .success();
    turnout(dir.path()).args(["run", "boom", "myapp", "-d"]).assert().success();
    let sent = toasts_eventually(dir.path(), 2);
    assert_eq!(sent[1]["title"], "myapp boom finished", "{sent:#?}");
    assert_eq!(sent[1]["stay"], "short");
    let latest = stdout_of(dir.path(), &["logs", "myapp", "boom"]);
    assert!(latest.contains("fixed-now") && !latest.contains("compiling"), "{latest}");
    let failure = stdout_of(dir.path(), &["logs", "myapp", "boom", "--failed"]);
    assert!(failure.contains("error: expected a semicolon"), "{failure}");
}

/// A server's notification leads to the server; a stopped job says nothing
/// more - whoever stopped it knows.
#[test]
fn a_background_server_says_where_it_answers_and_stop_is_silent() {
    let (dir, project) = workspace();
    let serve = format!("echo Server listening on http://localhost:5555 && {}", pause_for(20));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("serve={serve}")])
        .assert()
        .success();
    let _stops = StopsJob::new(dir.path(), "myapp", "serve");
    turnout(dir.path()).args(["run", "serve", "myapp", "--detach"]).assert().success();
    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent[0]["title"], "myapp serve is ready", "{sent:#?}");
    assert_eq!(sent[0]["open"], "http://localhost:5555");
    assert_eq!(sent[0]["buttons"][0]["label"], "Open in browser");

    turnout(dir.path()).args(["stop", "myapp", "serve"]).assert().success();
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(toasts(dir.path()).len(), 1, "a stopped job sent more: {:#?}", toasts(dir.path()));
}

/// A group of two servers that say where they answer, and a package with
/// nothing to serve; `api` is what the API's dev command does instead.
fn a_group_of_servers(dir: &std::path::Path, project: &std::path::Path, api: &str) {
    let serve = |port: u16| format!("echo Server listening on http://localhost:{port} && {}", pause_for(40));
    for (app, command) in [
        ("web", format!("dev={}", serve(5561))),
        ("api", format!("dev={}", if api.is_empty() { serve(5562) } else { api.to_string() })),
        ("docs", "build=echo built".to_string()),
    ] {
        let home = project.join(app);
        std::fs::create_dir_all(&home).unwrap();
        turnout(dir)
            .args(["app", "add", app, "--path"])
            .arg(&home)
            .args(["--command", &command])
            .assert()
            .success();
    }
    turnout(dir)
        .args(["group", "add", "front", "--app", "web", "--app", "api", "--app", "docs"])
        .assert()
        .success();
}

/// One command brings up every server of the group and waits until each
/// answers; the group is one piece of news, not one per app. A second `up`
/// starts nothing twice, and `down` stops them all.
#[test]
fn a_group_comes_up_and_goes_down_with_one_command() {
    let (dir, project) = workspace();
    a_group_of_servers(dir.path(), &project, "");
    let _web = StopsJob::new(dir.path(), "web", "dev");
    let _api = StopsJob::new(dir.path(), "api", "dev");
    // The only group there is, so it needs no name.
    let out = stdout_of(dir.path(), &["up"]);
    assert!(out.contains("front:"), "{out}");
    assert_eq!(out.matches("  in ").count(), 2, "both answered: {out}");
    assert!(predicate::str::is_match(r"docs\s+has no dev command - left out").unwrap().eval(&out), "{out}");
    let ps = stdout_of(dir.path(), &["ps"]);
    assert_eq!(ps.matches("ready (bg)").count(), 2, "{ps}");

    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent[0]["title"], "front is up", "{sent:#?}");
    assert_eq!(sent[0]["buttons"].as_array().unwrap().len(), 2, "{sent:#?}");

    let again = stdout_of(dir.path(), &["up", "front"]);
    assert_eq!(again.matches("was up already").count(), 2, "{again}");

    turnout(dir.path())
        .arg("down")
        .assert()
        .success()
        .stdout(predicate::str::contains("Stopped web dev").and(predicate::str::contains("Stopped api dev")));
    assert_eq!(stdout_of(dir.path(), &["down"]).trim(), "No group is up.");
    assert_eq!(toasts(dir.path()).len(), 1, "one for the group, whatever came after: {:#?}", toasts(dir.path()));
}

/// A server of the group that dies says so with its output, and the exit
/// code says the group is not up; the other one stays, and is told of.
#[test]
fn a_group_with_a_server_that_dies_is_not_up() {
    let (dir, project) = workspace();
    a_group_of_servers(dir.path(), &project, "echo error: no database && exit 3");
    let _web = StopsJob::new(dir.path(), "web", "dev");
    let _api = StopsJob::new(dir.path(), "api", "dev");
    turnout(dir.path()).args(["up", "front"]).assert().failure().stderr(
        predicate::str::contains("error: no database")
            .and(predicate::str::contains("api of 'front' did not come up"))
            .and(predicate::str::contains("turnout down front")),
    );
    let ps = stdout_of(dir.path(), &["ps"]);
    assert!(predicate::str::is_match(r"web dev\s+ready \(bg\)").unwrap().eval(&ps), "{ps}");
    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert_eq!(sent[0]["title"], "api failed", "the news is the one that is missing: {sent:#?}");
}

/// What can be known to be in the way is found before the first server
/// starts: half a group is a front end with nothing behind it.
#[test]
fn a_group_with_something_in_the_way_does_not_start_at_all() {
    let (dir, project) = workspace();
    a_group_of_servers(dir.path(), &project, "");
    std::fs::remove_dir_all(project.join("api")).unwrap();
    turnout(dir.path())
        .args(["up", "front"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nothing of 'front' was started"));
    assert!(stdout_of(dir.path(), &["ps"]).contains("No jobs"));
    turnout(dir.path())
        .args(["up", "docs"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has a dev command"));
}

/// The doctor looks at the port a server says it is on, not at the front
/// door's: with the door open every address turnout shows ends in the door's
/// port, and a healthy server was called one that had moved there.
#[test]
fn a_server_behind_the_front_door_has_not_moved() {
    let (dir, project) = workspace();
    let (door, door_reservation) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    let (dev_port, dev_reservation) = reserved_port();
    let (elsewhere, _elsewhere) = reserved_port();
    // Vite's way: up first, and where a line later.
    let serve = |port: u16| format!("echo ready in 431 ms && echo Local: http://localhost:{port}/ && {}", pause_for(30));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string(), "--dev-port", &dev_port.to_string()])
        .args(["--command", &format!("dev={}", serve(dev_port))])
        .assert()
        .success();
    drop((door_reservation, gateway_reservation, dev_reservation));
    let gateway = turnout_process(dir.path())
        .env("TURNOUT_FRONT_PORT", door.to_string())
        .args(["gateway", "run"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let _gateway = ChildGuard(gateway);
    wait_until("the gateway's record", || status_json(dir.path())["gateway"]["state"] == "running");

    let _stops = StopsJob::new(dir.path(), "myapp", "dev");
    let check_with = |says: u16| {
        turnout(dir.path())
            .args(["app", "edit", "myapp", "--command", &format!("dev={}", serve(says))])
            .assert()
            .success();
        turnout(dir.path())
            .arg("up")
            .arg("myapp")
            .assert()
            .success()
            .stdout(predicate::str::contains(format!("http://myapp.localhost:{door}")));
        let record = dir.path().join("jobs").join("myapp.dev.json");
        wait_until("the server's own port", || {
            let entry: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap_or_default();
            entry["ready"]["port"] == says
        });
        // Nothing listens behind these echoes; the test holds the port.
        let _held = std::net::TcpListener::bind(("127.0.0.1", dev_port)).unwrap();
        let (view, _) = doctor_json(dir.path(), &[]);
        let check = a_check(&view, "dev_port", Some("myapp")).clone();
        turnout(dir.path()).arg("down").arg("myapp").assert().success();
        check
    };
    let check = check_with(dev_port);
    assert_eq!(check["state"], "ok", "{check:#}");
    let check = check_with(elsewhere);
    assert_eq!(check["state"], "fail", "{check:#}");
    assert!(check["message"].as_str().unwrap().contains(&format!("moved to {elsewhere}")), "{check:#}");
}

/// The supervisor reads the mark `stop` leaves before it signals: on Windows
/// the tree goes in no particular order, and a child that died before its
/// supervisor let the supervisor report an end nobody asked to hear about.
/// The mark is set by hand here and the job left to end by itself, so the
/// order cannot decide the outcome.
#[test]
fn a_job_marked_as_being_stopped_ends_without_a_notification() {
    let (dir, project) = workspace();
    let serve = format!("echo Server listening on http://localhost:5556 && {}", pause_for(4));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("serve={serve}")])
        .assert()
        .success();
    let _stops = StopsJob::new(dir.path(), "myapp", "serve");
    turnout(dir.path()).args(["run", "serve", "myapp", "--detach"]).assert().success();
    toasts_eventually(dir.path(), 1);

    let record = dir.path().join("jobs").join("myapp.serve.json");
    let mut entry: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    entry["stopping"] = serde_json::Value::Bool(true);
    std::fs::write(&record, serde_json::to_string(&entry).unwrap()).unwrap();

    eventually(15, "the job to end by itself", || {
        let ps = stdout_of(dir.path(), &["ps"]);
        if ps.contains("done") { Ok(()) } else { Err(ps) }
    });
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert_eq!(toasts(dir.path()).len(), 1, "a job being stopped sent more: {:#?}", toasts(dir.path()));
}

/// A job in a terminal speaks there: no notification, whatever its outcome -
/// but its failure is kept all the same.
#[test]
fn a_foreground_job_sends_no_notification() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", "boom=echo in-the-terminal && exit 4", "--command", "fine=echo ok"])
        .assert()
        .success();
    turnout(dir.path()).args(["run", "boom", "myapp"]).assert().code(4);
    turnout(dir.path()).args(["run", "fine", "myapp"]).assert().success();
    assert!(toasts(dir.path()).is_empty(), "{:#?}", toasts(dir.path()));
    turnout(dir.path())
        .args(["logs", "myapp", "boom", "--failed"])
        .assert()
        .success()
        .stdout(predicate::str::contains("in-the-terminal"));
    turnout(dir.path())
        .args(["logs", "myapp", "fine", "--failed"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("myapp fine has no failure on record"));
}

/// When the supervisor itself cannot run the job, nobody is reading its
/// stderr: the reason goes into the job's log, and the notification says it.
#[test]
fn a_job_that_cannot_start_leaves_the_reason_in_its_log() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    let gone = project.join("no-such-dir");
    turnout(dir.path())
        .args(["job-run", "--app", "myapp", "--command", "ghost", "--label", "Running ghost", "--dir"])
        .arg(&gone)
        .args(["--", "echo", "never"])
        .assert()
        .code(1);
    let log = std::fs::read_to_string(dir.path().join("logs").join("myapp.ghost.log")).unwrap();
    assert!(log.contains("turnout: cannot run 'echo never'"), "{log}");
    let kept = std::fs::read_to_string(dir.path().join("logs").join("failed").join("myapp.ghost.log")).unwrap();
    assert!(kept.contains("cannot run"), "{kept}");
    let sent = toasts(dir.path());
    assert_eq!(sent.len(), 1, "{sent:#?}");
    assert_eq!(sent[0]["title"], "myapp ghost failed");
    assert!(sent[0]["body"].as_str().unwrap().contains("cannot run 'echo never'"), "{sent:#?}");
    assert!(sent[0]["note"].as_str().unwrap().starts_with("did not start"), "{sent:#?}");

    // `ps` says what the notification said - not "killed", which is what a
    // record with no exit code read as until v0.27.
    turnout(dir.path())
        .arg("ps")
        .assert()
        .success()
        .stdout(predicate::str::contains("failed (did not start)"));
    let listed: serde_json::Value = serde_json::from_slice(&turnout(dir.path()).args(["ps", "--json"]).output().unwrap().stdout).unwrap();
    let ghost = listed.as_array().unwrap().iter().find(|job| job["job"] == "myapp ghost").unwrap();
    assert_eq!(ghost["state"], "failed", "{ghost:#}");
    assert_eq!(ghost["never_ran"], true, "{ghost:#}");
    assert_eq!(ghost["exit_code"], serde_json::Value::Null, "{ghost:#}");
}

/// `TURNOUT_DETACH` sends the commands it names to the background - on a
/// quiet console only: `--foreground`, `-v` and a pipe keep the job here.
#[test]
fn the_background_preference_covers_what_it_names_and_yields_to_the_flags() {
    let (dir, project) = workspace();
    let slow = format!("echo slow-start && {}", pause_for(2));
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--command", &format!("slow={slow}"), "--command", "quick=echo quick-here"])
        .assert()
        .success();
    let _stops = StopsJob::new(dir.path(), "myapp", "slow");
    let preferring = |value: &str| {
        let mut cmd = turnout(dir.path());
        cmd.env("TURNOUT_DETACH", value).env("TURNOUT_CONSOLE", "quiet");
        cmd
    };

    preferring("slow")
        .args(["run", "slow", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp slow runs in the background").and(predicate::str::contains("TURNOUT_DETACH covers 'slow'")));
    turnout(dir.path())
        .args(["logs", "myapp", "slow", "--follow"])
        .timeout(std::time::Duration::from_secs(30))
        .assert()
        .success();

    // Not named: here, as ever.
    preferring("slow")
        .args(["run", "quick", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("runs in the background").not());
    // Named, and kept here on request. The slow command, because a quick one
    // sent to the background anyway would come back "finished at once" and
    // prove nothing by the missing line.
    for keep in [&["--foreground"][..], &["-v"][..]] {
        preferring("all").args(["run", "slow", "myapp"]).args(keep).assert().success().stdout(
            predicate::str::contains("in the background")
                .not()
                .and(predicate::str::contains("at once").not()),
        );
    }
    // A pipe gets the job in line even when everything prefers the background.
    turnout(dir.path())
        .env("TURNOUT_DETACH", "all")
        .args(["run", "quick", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("quick-here"));
    // A name nothing has is reported rather than silently matching nothing.
    preferring("slwo")
        .args(["run", "quick", "myapp"])
        .assert()
        .success()
        .stderr(predicate::str::contains("TURNOUT_DETACH names 'slwo'"));
    // `--foreground` and `--detach` contradict each other.
    turnout(dir.path())
        .args(["run", "quick", "myapp", "--detach", "--foreground"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// `ps --watch` redraws a terminal; without one it says so instead of
/// printing the same table into a pipe forever.
#[test]
fn watching_needs_a_terminal() {
    let (dir, _project) = workspace();
    turnout(dir.path())
        .args(["ps", "--watch"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--watch redraws a table on a terminal"));
    turnout(dir.path()).arg("ps").assert().success().stdout(predicate::str::contains("No jobs"));
}

/// Schema 4 kept the gateway in `state.json`. A gateway running through the
/// upgrade is carried over into the registry - only when it still is one: a
/// pid alone may by now belong to some other program.
#[test]
fn the_migration_carries_a_live_gateway_into_the_registry() {
    let (dir, _project) = workspace();
    let wind_back = |state: serde_json::Value| {
        std::fs::write(dir.path().join("meta.json"), r#"{"schema_version":4}"#).unwrap();
        std::fs::write(dir.path().join("state.json"), state.to_string()).unwrap();
    };
    // The test process stands in for a live gateway: its pid is alive and it
    // holds the port. It is never signalled - nothing here stops it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pid = std::process::id();
    wind_back(serde_json::json!({"bindings": {}, "gateway": {"pid": pid, "ports": {port.to_string(): "myapp"}}}));
    turnout(dir.path()).arg("status").assert().success();
    let record = dir.path().join("jobs").join("gateway.json");
    let entry: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    assert_eq!(entry["pid"], serde_json::json!(pid));
    assert_eq!(entry["work"]["gateway"]["ports"][port.to_string()], serde_json::json!("myapp"));
    let state = std::fs::read_to_string(dir.path().join("state.json")).unwrap();
    assert!(!state.contains("gateway"), "the old record stayed behind: {state}");
    std::fs::remove_file(&record).unwrap();

    // Alive but not answering on its port: not a gateway, whatever the pid is.
    drop(listener);
    wind_back(serde_json::json!({"bindings": {}, "gateway": {"pid": pid, "ports": {port.to_string(): "myapp"}}}));
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stderr(predicate::str::contains("no longer running"))
        .stdout(predicate::str::contains("Gateway  not running"));
    assert!(!record.exists(), "a dead gateway was carried over");
}

// --- v0.22: status, --json, use -, health, gateway signals, cookies ------------------

/// `--json` prints the same view the text is made from: every reading
/// command, every key present, and an empty catalog is `[]` rather than a
/// sentence a script would have to recognise.
#[test]
fn reading_commands_print_json() {
    let (dir, project) = workspace();
    for command in [
        &["app", "list"][..],
        &["server", "list"],
        &["credential", "list"],
        &["path", "list"],
        &["target", "list"],
        &["group", "list"],
        &["pass", "list"],
        &["ps"],
        &["cookie", "list"],
    ] {
        let output = turnout(dir.path()).args(command).arg("--json").output().unwrap();
        assert!(output.status.success(), "{command:?}: {}", String::from_utf8_lossy(&output.stderr));
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| panic!("{command:?}: {err}"));
        assert_eq!(value, serde_json::json!([]), "{command:?}");
    }

    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["use", "myapp", "staging", "--no-check"]).assert().success();
    turnout(dir.path()).args(["group", "add", "contour", "--app", "myapp"]).assert().success();

    let output = turnout(dir.path()).args(["app", "show", "myapp", "--json"]).output().unwrap();
    let app: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(app["name"], "myapp");
    assert_eq!(app["server"], "staging");
    assert_eq!(app["address"], "http://myapp.localhost");
    assert_eq!(app["dist"], serde_json::Value::Null, "an absent value is null, never a missing key");
    assert!(app["gateway_port"].is_u64(), "{app}");

    let output = turnout(dir.path()).args(["server", "show", "staging", "--json"]).output().unwrap();
    let server: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(server["url"], "https://staging.example.com");
    assert_eq!(server["ssh_host"], "staging.example.com");
    assert_eq!(server["ssh_host_from_url"], true);
    assert_eq!(server["bound"], serde_json::json!(["myapp"]));

    let output = turnout(dir.path()).args(["group", "show", "contour", "--json"]).output().unwrap();
    let group: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(group["apps"], serde_json::json!([{"app": "myapp", "server": "staging"}]));

    let status = status_json(dir.path());
    assert_eq!(status["set_up"], true);
    assert_eq!(status["apps"][0]["server"], "staging");
    assert_eq!(status["groups"][0]["name"], "contour");
    assert_eq!(status["gateway"]["state"], "stopped");
    assert_eq!(status["catalog"]["servers"], serde_json::json!(["staging"]));
    let recent = status["recent"].as_array().unwrap();
    assert!(!recent.is_empty());
    for key in ["at", "action", "app", "server", "detail"] {
        assert!(recent[0].get(key).is_some(), "'{key}' missing from {}", recent[0]);
    }

    // The flag is only where it means something.
    turnout(dir.path()).args(["deploy", "--json"]).assert().failure();
    turnout(dir.path()).args(["ps", "--watch", "--json"]).assert().failure();
}

/// A credential's JSON says whether a secret is stored and never what it is.
#[test]
fn credential_json_never_carries_the_secret() {
    let dir = tempfile::tempdir().unwrap();
    turnout_secrets(dir.path()).args(["setup", "--yes"]).assert().success();
    add_credential(dir.path());
    turnout_secrets(dir.path())
        .args(["pass", "set", "deploy"])
        .write_stdin("s3cret-value\n")
        .assert()
        .success();
    for command in [&["credential", "show", "deploy", "--json"][..], &["pass", "list", "--json"]] {
        let output = turnout_secrets(dir.path()).args(command).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains(r#""secret_stored": true"#), "{command:?}: {text}");
        assert!(!text.contains("s3cret-value"), "{command:?} leaked the secret: {text}");
    }
}

/// The prompt line: nothing before setup, then where things point.
#[test]
fn status_short_is_a_prompt_line() {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["status", "--short"]).assert().success().stdout("");
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    turnout(dir.path()).args(["status", "--short"]).assert().success().stdout("");

    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["status", "--short"])
        .current_dir(&project)
        .assert()
        .success()
        .stdout("myapp unbound\n");
    turnout(dir.path()).args(["use", "myapp", "staging", "--no-check"]).assert().success();
    turnout(dir.path()).args(["status", "--short"]).assert().success().stdout("staging | gw off\n");
    turnout(dir.path()).args(["status", "--short", "--json"]).assert().failure();
}

/// `use -` is `cd -` for stands: back and forth, for the last switch or for a
/// named app, and a whole group at once.
#[test]
fn use_dash_goes_back_to_the_server_before() {
    let (dir, project) = workspace();
    for name in ["dev", "prod"] {
        turnout(dir.path())
            .args(["server", "add", name, "--url", &format!("https://{name}.example.com")])
            .assert()
            .success();
    }
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    turnout(dir.path()).args(["app", "add", "web", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["app", "add", "api", "--path"]).arg(&other).assert().success();

    turnout(dir.path())
        .args(["use", "-", "-n"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nothing to go back to"));
    turnout(dir.path()).args(["use", "web", "dev", "-n"]).assert().success();
    turnout(dir.path())
        .args(["use", "web", "-", "-n"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has not used another server yet"));
    turnout(dir.path()).args(["use", "web", "prod", "-n"]).assert().success();
    turnout(dir.path())
        .args(["use", "-", "-n"])
        .assert()
        .success()
        .stdout(predicate::str::contains("'web' is back on 'dev' (was 'prod')."));
    // Again: forward, the way `cd -` toggles.
    turnout(dir.path())
        .args(["use", "-", "-n"])
        .assert()
        .success()
        .stdout(predicate::str::contains("'web' is back on 'prod' (was 'dev')."));
    turnout(dir.path())
        .args(["use", "-", "prod"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("takes no server"));

    // A group goes back member by member; one with no server before stays.
    turnout(dir.path())
        .args(["group", "add", "contour", "--app", "web", "--app", "api"])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "contour", "dev", "-n"]).assert().success();
    turnout(dir.path()).args(["use", "contour", "-", "-n"]).assert().success().stdout(
        predicate::str::contains("'web' is back on 'prod' (was 'dev').").and(predicate::str::contains("Staying where they are, with no server before: api.")),
    );

    // A server that is removed takes its bindings with it, before and now.
    turnout(dir.path())
        .args(["server", "remove", "prod", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Unbound: web"));
    let state = std::fs::read_to_string(dir.path().join("state.json")).unwrap();
    assert!(!state.contains("prod"), "{state}");
}

/// `use` probes the stand's `/health` once, and says what it found - up,
/// down behind its proxy, or not there at all - without refusing the switch.
#[test]
fn use_reports_the_health_of_the_stand() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    spawn_stand(stand_listener);
    let (dead_port, dead) = reserved_port();
    drop(dead);
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    // On this stand `/sick/health` answers 503: its proxy is up, its
    // application is not.
    turnout(dir.path())
        .args(["server", "add", "sick", "--url", &format!("http://127.0.0.1:{stand_port}/sick")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["server", "add", "gone", "--url", &format!("http://127.0.0.1:{dead_port}")])
        .assert()
        .success();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["use", "myapp", "stand"])
        .assert()
        .success()
        .stdout(predicate::str::contains("'stand' is up").and(predicate::str::contains("/health answered 200")));
    turnout(dir.path()).args(["use", "myapp", "sick"]).assert().success().stdout(
        predicate::str::contains("'myapp' now uses 'sick'").and(predicate::str::contains("'sick' is down - ").and(predicate::str::contains("answered 503"))),
    );
    turnout(dir.path())
        .args(["use", "myapp", "gone"])
        .assert()
        .success()
        .stdout(predicate::str::contains("'myapp' now uses 'gone'").and(predicate::str::contains("'gone' did not answer")));
    turnout(dir.path())
        .args(["use", "myapp", "stand", "--no-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("is up").not());
}

/// A `gateway run` child for the signal and cookie tests: the stand proxy on
/// `gateway_port`, no front door, toasts into the data directory.
fn run_gateway(dir: &std::path::Path, gateway_reservation: std::net::TcpListener) -> ChildGuard {
    let gateway_port = gateway_reservation.local_addr().unwrap().port();
    drop(gateway_reservation);
    let child = turnout_process(dir)
        .env("TURNOUT_FRONT_PORT", "0")
        .args(["gateway", "run"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let guard = ChildGuard(child);
    wait_for_port(gateway_port);
    // The record - with the control channel in it - is written once every
    // listener is up, a moment after the first port answers.
    wait_until("the gateway's record", || status_json(dir)["gateway"]["state"] == "running");
    guard
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("{what} never happened");
}

/// Ctrl+C in the terminal of `gateway run` stops the gateway its own way:
/// it says so and takes its record along. On Unix the interrupt handler
/// turnout keeps for its spinners used to exit before the gateway heard the
/// signal, and `status` went on to report a gateway that was "no longer
/// running".
#[cfg(unix)]
#[test]
fn ctrl_c_stops_a_gateway_in_the_foreground_and_takes_its_record() {
    let (dir, project) = workspace();
    let (gateway_port, reservation) = reserved_port();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    drop(reservation);
    let child = turnout_process(dir.path())
        .env("TURNOUT_FRONT_PORT", "0")
        .args(["gateway", "run"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut gateway = ChildGuard(child);
    wait_for_port(gateway_port);
    wait_until("the gateway's record", || status_json(dir.path())["gateway"]["state"] == "running");

    // What the terminal sends on Ctrl+C.
    let pid = gateway.0.id().to_string();
    assert!(std::process::Command::new("kill").args(["-INT", &pid]).status().unwrap().success());
    wait_until("the gateway to exit", || gateway.0.try_wait().unwrap().is_some());

    let mut said = String::new();
    std::io::Read::read_to_string(gateway.0.stdout.as_mut().unwrap(), &mut said).unwrap();
    assert!(said.contains("Gateway stopped."), "the gateway's shutdown did not run: {said}");
    assert!(!dir.path().join("jobs").join("gateway.json").exists(), "the record stayed behind");
    assert_eq!(status_json(dir.path())["gateway"]["state"], "stopped");
}

/// `use` says the running gateway picks a switch up only where it listens
/// for the app. Its ports are fixed when it starts, and an app given its
/// port since then is not routed until a restart - which `use` kept quiet
/// about, saying "picks this up automatically" whenever any gateway answered.
#[test]
fn use_says_when_the_gateway_does_not_listen_for_the_app() {
    let (dir, project) = workspace();
    let (web_port, web_reservation) = reserved_port();
    let (api_port, api_reservation) = reserved_port();
    drop(api_reservation);
    let api_project = project.join("api");
    std::fs::create_dir(&api_project).unwrap();
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", "http://127.0.0.1:9"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "web", "--path"])
        .arg(&project)
        .args(["--port", &web_port.to_string()])
        .assert()
        .success();
    let _gateway = run_gateway(dir.path(), web_reservation);
    // Registered after the gateway started: nothing listens on its port.
    turnout(dir.path())
        .args(["app", "add", "api", "--path"])
        .arg(&api_project)
        .args(["--port", &api_port.to_string()])
        .assert()
        .success();

    turnout(dir.path())
        .args(["use", "api", "stand", "--no-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("does not listen for 'api' on port {api_port}")))
        .stdout(predicate::str::contains("`turnout gateway stop`, then `turnout gateway start`"))
        .stdout(predicate::str::contains("picks this up").not());
    turnout(dir.path())
        .args(["use", "web", "stand", "--no-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("The running gateway picks this up automatically."));
}

/// A stand that says its name and the path it was asked for, whatever the
/// path is; WebSockets are answered at any `/ws`.
fn spawn_named_stand(listener: std::net::TcpListener, name: &'static str) {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async move {
            use axum::extract::ws::{WebSocketUpgrade, rejection::WebSocketUpgradeRejection};
            use axum::response::IntoResponse;
            let answer = move |upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>, uri: axum::http::Uri| async move {
                let said = format!("{name} {uri}");
                match upgrade {
                    Ok(upgrade) => upgrade
                        .on_upgrade(|mut socket| async move {
                            let _ = socket.send(axum::extract::ws::Message::text(said)).await;
                        })
                        .into_response(),
                    Err(_) => ([("set-cookie", "sid=1; Path=/")], said).into_response(),
                }
            };
            let app = axum::Router::new().fallback(answer);
            listener.set_nonblocking(true).unwrap();
            axum::serve(tokio::net::TcpListener::from_std(listener).unwrap(), app).await.unwrap();
        });
    });
}

/// One path of an app is worked on against one stand, the rest against
/// another: the running gateway sorts them, `use` moves the rest without
/// touching the path, and what is forgotten here is what hurts, so every
/// place that says where an app points says it.
#[test]
fn a_path_of_an_app_can_go_to_another_stand() {
    let (dir, project) = workspace();
    let (gateway_port, gateway_reservation) = reserved_port();
    for name in ["staging", "prod", "qa"] {
        let (port, listener) = reserved_port();
        spawn_named_stand(listener, name);
        turnout(dir.path())
            .args(["server", "add", name, "--url", &format!("http://127.0.0.1:{port}")])
            .assert()
            .success();
    }
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "staging", "--no-check"]).assert().success();
    let _gateway = run_gateway(dir.path(), gateway_reservation);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let get = |path: &str| {
        let url = format!("http://127.0.0.1:{gateway_port}{path}");
        runtime.block_on(async move { reqwest::get(url).await.unwrap().text().await.unwrap() })
    };
    assert_eq!(get("/api/payments/12"), "staging /api/payments/12");

    // From the app's directory the server alone will do; the slash in front
    // is one Git Bash would rewrite.
    turnout(dir.path())
        .current_dir(&project)
        .args(["use", "prod", "--only", "api/payments", "--no-check"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("'myapp' now uses 'prod' for /api/payments; the rest stays on 'staging'.")
                .and(predicate::str::contains("`turnout use myapp - --only api/payments`"))
                .and(predicate::str::contains("has a session on 'staging' and none on 'prod'"))
                .and(predicate::str::contains("The running gateway picks this up automatically.")),
        );
    assert_eq!(get("/api/payments/12?full=1"), "prod /api/payments/12?full=1");
    assert_eq!(get("/api/payments-old"), "staging /api/payments-old");
    assert_eq!(get("/api/users"), "staging /api/users");
    runtime.block_on(async {
        use futures_util::StreamExt;
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{gateway_port}/api/payments/ws"))
            .await
            .unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap().to_text().unwrap(), "prod /api/payments/ws");
    });

    turnout(dir.path())
        .args(["use", "myapp", "qa", "--no-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("/api/payments of 'myapp' stays on 'prod'"));
    assert_eq!(get("/api/users"), "qa /api/users");
    assert_eq!(get("/api/payments"), "prod /api/payments");
    assert_eq!(status_json(dir.path())["apps"][0]["routes"]["/api/payments"], "prod");
    assert!(stdout_of(dir.path(), &["app", "show", "myapp"]).contains("/api/payments -> prod"));
    assert!(stdout_of(dir.path(), &["server", "show", "prod"]).contains("Only for:   /api/payments of myapp"));

    turnout(dir.path())
        .args(["use", "myapp", "-", "--only", "/api/payments"])
        .assert()
        .success()
        .stdout(predicate::str::contains("/api/payments of 'myapp' goes to 'qa' again (was 'prod')."));
    assert_eq!(get("/api/payments"), "qa /api/payments");
    turnout(dir.path())
        .args(["use", "myapp", "-", "--only", "/api/payments"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("every path of it goes to its server"));

    // A server that goes takes the path with it.
    turnout(dir.path())
        .args(["use", "myapp", "prod", "--only", "/api/payments", "--only", "/pay", "-n"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["server", "remove", "prod", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Now going where the rest of their app goes: /api/payments of myapp, /pay of myapp.",
        ));
    assert_eq!(get("/pay"), "qa /pay");
}

/// The signals the gateway has up, as `status --json` reports them.
fn signals(dir: &std::path::Path) -> Vec<serde_json::Value> {
    status_json(dir)["gateway"]["signals"].as_array().cloned().unwrap_or_default()
}

/// What the gateway sees about a stand reaches `status`, the prompt line and
/// the desktop - once per episode, however many requests run into it.
#[test]
fn the_gateway_says_when_a_stand_is_down_or_a_session_expired() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    spawn_stand(stand_listener);
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();
    let _gateway = run_gateway(dir.path(), gateway_reservation);

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let get = |path: &str| {
        let url = format!("http://127.0.0.1:{gateway_port}{path}");
        runtime.block_on(async move { reqwest::get(url).await.unwrap().status().as_u16() })
    };

    // A 401 before any session is the app's business, not a lapsed session.
    assert_eq!(get("/expire"), 401);
    assert_eq!(get("/hello"), 200, "logs in: the stand sets a cookie");
    for _ in 0..3 {
        assert_eq!(get("/expire"), 401);
    }
    wait_until("the session signal", || signals(dir.path()).len() == 1);
    let lapsed = &signals(dir.path())[0];
    assert_eq!(lapsed["kind"], "session_expired");
    assert_eq!(lapsed["app"], "myapp");
    assert_eq!(lapsed["status"], 401);
    turnout(dir.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains("the 'stand' session of 'myapp' expired"));
    turnout(dir.path())
        .args(["status", "--short"])
        .assert()
        .success()
        .stdout("stand login | gw ok\n");

    for _ in 0..3 {
        assert_eq!(get("/down"), 502);
    }
    wait_until("the stand signal", || signals(dir.path()).len() == 2);
    turnout(dir.path()).args(["status", "--short"]).assert().success().stdout("stand 502 | gw ok\n");
    // The stand answers again: that signal goes, the session one stays.
    assert_eq!(get("/echo-cookie"), 200);
    wait_until("the stand to be back", || signals(dir.path()).len() == 1);

    wait_until("two toasts", || toasts(dir.path()).len() >= 2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let toasts = toasts(dir.path());
    assert_eq!(toasts.len(), 2, "one per episode, not one per request: {toasts:?}");
    assert_eq!(toasts[0]["title"], "myapp: the stand session expired");
    assert_eq!(toasts[0]["note"], "turnout cookie set myapp");
    assert_eq!(toasts[1]["title"], "stand answers 502");
    assert_eq!(toasts[1]["open"], format!("http://127.0.0.1:{stand_port}"));
}

/// A lapsed session's toast sends "Log in" through the door that opened. When
/// the door was asked for and could not open - its port is somebody else's -
/// the link is the app's own gateway port, not the busy one it pointed at.
#[test]
fn the_login_link_follows_the_door_that_opened() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    // Held for the whole test: the door pinned here cannot open.
    let (busy_port, _busy) = reserved_port();
    spawn_stand(stand_listener);
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();
    drop(gateway_reservation);
    let child = turnout_process(dir.path())
        .env("TURNOUT_FRONT_PORT", busy_port.to_string())
        .args(["gateway", "run"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let _gateway = ChildGuard(child);
    wait_for_port(gateway_port);
    wait_until("the gateway's record", || status_json(dir.path())["gateway"]["state"] == "running");
    assert_eq!(status_json(dir.path())["gateway"]["front_door"], serde_json::Value::Null);

    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let get = |path: &str| {
        let url = format!("http://127.0.0.1:{gateway_port}{path}");
        runtime.block_on(async move { reqwest::get(url).await.unwrap().status().as_u16() })
    };
    assert_eq!(get("/hello"), 200, "logs in: the stand sets a cookie");
    assert_eq!(get("/expire"), 401);
    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent[0]["title"], "myapp: the stand session expired", "{sent:#?}");
    assert_eq!(sent[0]["open"], format!("http://localhost:{gateway_port}"), "{sent:#?}");
}

/// A session copied from a browser goes into the jar of the running
/// gateway: the next request carries it, the lapsed-session signal goes, and
/// nothing ever prints the value back.
#[test]
fn cookie_set_hands_a_browser_session_to_the_gateway() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    spawn_stand(stand_listener);
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();

    turnout(dir.path())
        .args(["cookie", "set", "myapp", "--stdin"])
        .write_stdin("Cookie: sid=from-the-browser")
        .assert()
        .failure()
        .stderr(predicate::str::contains("the gateway is not running"));

    let _gateway = run_gateway(dir.path(), gateway_reservation);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let get = |path: &str| {
        let url = format!("http://127.0.0.1:{gateway_port}{path}");
        runtime.block_on(async move { reqwest::get(url).await.unwrap().text().await.unwrap() })
    };
    get("/hello");
    get("/expire");
    wait_until("the session signal", || signals(dir.path()).len() == 1);

    let copied = "curl 'https://stand.example.com/api/me' -H 'accept: */*' -b 'sid=from-the-browser; lang=en'";
    turnout(dir.path())
        .args(["cookie", "set", "myapp", "--stdin"])
        .write_stdin(copied)
        .assert()
        .success()
        .stdout(predicate::str::contains("now sends 2 cookies to 'stand' for 'myapp': sid, lang").and(predicate::str::contains("from-the-browser").not()));
    // The jar keeps no order of its own, so the header is compared as a set.
    let mut sent: Vec<String> = get("/echo-cookie").split("; ").map(str::to_string).collect();
    sent.sort();
    assert_eq!(sent, ["lang=en", "sid=from-the-browser"]);
    wait_until("the session signal to go", || signals(dir.path()).is_empty());

    let output = turnout(dir.path()).args(["cookie", "list", "--json"]).output().unwrap();
    let jars: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(jars.as_array().map(Vec::len), Some(1), "{jars}");
    assert_eq!(jars[0]["app"], "myapp");
    assert_eq!(jars[0]["server"], "stand");
    assert_eq!(jars[0]["cookies"], serde_json::json!(["lang", "sid"]));
    assert_eq!(jars[0]["expires"], serde_json::Value::Null, "cookies from a browser last for the session");
    assert_eq!(jars[0]["last_answer"]["status"], 200, "{jars}");
    assert!(jars[0]["proven"].is_string(), "the GET that carried them proved them: {jars}");
    let journal = std::fs::read_to_string(dir.path().join("journal.jsonl")).unwrap();
    assert!(journal.contains(r#""action":"cookie.set""#), "{journal}");
    assert!(!journal.contains("from-the-browser"), "the session leaked into the journal: {journal}");

    turnout(dir.path())
        .args(["cookie", "set", "myapp", "--stdin"])
        .write_stdin("sid=x; Path=/; HttpOnly")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Set-Cookie"));

    turnout(dir.path()).args(["cookie", "clear", "myapp"]).assert().success();
    assert_eq!(get("/echo-cookie"), "none");
    turnout(dir.path())
        .args(["cookie", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("holds no cookies"));

    // Without --stdin the clipboard is read, and standard input is left
    // alone: an IDE task keeps it open with nothing on it, and `cookie set`
    // used to wait for the end of it forever.
    std::fs::write(clipboard_file(dir.path()), "Cookie: sid=from-the-clipboard").unwrap();
    let mut waiting = turnout_process(dir.path())
        .args(["cookie", "set", "myapp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let _open_input = waiting.stdin.take();
    let mut waiting = ChildGuard(waiting);
    wait_until("cookie set to return with standard input open", || waiting.0.try_wait().unwrap().is_some());
    assert!(waiting.0.wait().unwrap().success());
    assert_eq!(get("/echo-cookie"), "sid=from-the-clipboard");
}

/// The control channel answers turnout and nobody else: a request without
/// the token from the gateway's record - what any web page could send to a
/// localhost port - is refused.
#[test]
fn the_control_channel_refuses_requests_without_the_token() {
    let (dir, project) = workspace();
    let (gateway_port, gateway_reservation) = reserved_port();
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", "http://127.0.0.1:9"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    let _gateway = run_gateway(dir.path(), gateway_reservation);
    let record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("jobs").join("gateway.json")).unwrap()).unwrap();
    let control = &record["work"]["gateway"]["control"];
    let port = control["port"].as_u64().unwrap();
    let token = control["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 64);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{port}/jars");
        assert_eq!(client.get(&url).send().await.unwrap().status(), 403);
        assert_eq!(client.get(&url).bearer_auth("0".repeat(64)).send().await.unwrap().status(), 403);
        let jar = format!("http://127.0.0.1:{port}/jar/myapp/stand");
        let put = client
            .put(&jar)
            .header("content-type", "application/json")
            .body(r#"{"cookies":[["sid","planted"]]}"#);
        assert_eq!(put.send().await.unwrap().status(), 403, "a page must not plant a session");
        let check = format!("http://127.0.0.1:{port}/jar/myapp/stand/check");
        assert_eq!(client.post(&check).send().await.unwrap().status(), 403, "nor make the gateway send requests");
        assert_eq!(client.get(&url).bearer_auth(&token).send().await.unwrap().status(), 200);
    });
}

// --- v0.23: the doctor, and the jar that honours Set-Cookie ------------------------------

/// `doctor` with `args`, its JSON parsed, and its exit code.
fn doctor_json(data_dir: &std::path::Path, args: &[&str]) -> (serde_json::Value, Option<i32>) {
    // The plain-file store: a doctor in CI must not wait on a keyring daemon.
    let output = turnout(data_dir)
        .env("TURNOUT_KEYRING", "insecure-file")
        .arg("doctor")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let view = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "{err}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (view, output.status.code())
}

/// The first check of a kind, about a subject.
fn a_check<'a>(view: &'a serde_json::Value, check: &str, subject: Option<&str>) -> &'a serde_json::Value {
    view["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == check && subject.is_none_or(|subject| c["subject"] == subject))
        .unwrap_or_else(|| panic!("no '{check}' check about {subject:?} in {view:#}"))
}

#[test]
fn the_doctor_before_setup_names_the_way_in() {
    let dir = tempfile::tempdir().unwrap();
    let (view, code) = doctor_json(dir.path(), &[]);
    assert_eq!(code, Some(1), "a failed check is a failed exit");
    let setup = a_check(&view, "setup", None);
    assert_eq!(setup["state"], "fail");
    assert_eq!(setup["fix"], "turnout setup");
    assert_eq!(view["problems"], 1);
}

/// The two usual "why does it not work": a process sitting on the dev port,
/// and a dotenv file that names the old gateway port. The doctor names both;
/// `--fix` rewrites the file, and leaves the process to a yes nobody off a
/// terminal can give; `dev` refuses to start over it.
#[test]
fn the_doctor_finds_a_stray_on_the_dev_port_and_a_drifted_dotenv_file() {
    let (dir, project) = workspace();
    // The test process plays the dev server a closed terminal left behind.
    let (dev_port, _stray) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    drop(gateway_reservation);
    let echo = "dev=echo up";
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string(), "--dev-port", &dev_port.to_string(), "--command", echo])
        .assert()
        .success();
    let env_file = project.join(".env.development.local");
    let written = std::fs::read_to_string(&env_file).unwrap();
    std::fs::write(&env_file, written.replace(&gateway_port.to_string(), "7001")).unwrap();

    let (view, code) = doctor_json(dir.path(), &[]);
    assert_eq!(code, Some(1), "{view:#}");
    let stray = a_check(&view, "dev_port", Some("myapp"));
    assert_eq!(stray["state"], "warn", "{stray}");
    assert_eq!(stray["fixable"], true);
    let pid = std::process::id().to_string();
    assert!(stray["message"].as_str().unwrap().contains(&format!("pid {pid}")), "{stray}");
    let drift = a_check(&view, "env_file", Some("myapp"));
    assert_eq!(drift["state"], "fail", "{drift}");
    assert!(drift["message"].as_str().unwrap().contains("http://localhost:7001"), "{drift}");
    assert_eq!(drift["fix"], "turnout doctor --fix");

    // Nothing that would start here can start over the stray.
    turnout(dir.path())
        .args(["dev", "myapp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("dev port {dev_port} of 'myapp' is held by")).and(predicate::str::contains(format!("pid {pid}"))));

    // `--fix` off a terminal: the file is ours to rewrite, the process is not
    // ours to end without a yes.
    let output = turnout(dir.path()).args(["doctor", "--fix", "--json"]).output().unwrap();
    let fixed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ending a process needs a yes"), "{stderr}");
    assert_eq!(
        fixed["fixed"],
        serde_json::json!([format!(
            "myapp: wrote TURNOUT_GATEWAY_URL=http://localhost:{gateway_port} to .env.development.local"
        )])
    );
    assert_eq!(a_check(&fixed, "env_file", Some("myapp"))["state"], "ok", "{fixed:#}");
    assert_eq!(a_check(&fixed, "dev_port", Some("myapp"))["state"], "warn", "the stray is still there");
    assert!(std::fs::read_to_string(&env_file).unwrap().contains(&format!("localhost:{gateway_port}")));
}

/// A stand that ends a session with a deleting `Set-Cookie` is obeyed: the
/// cookie leaves the jar and stops going to the stand (ADR 0002).
#[test]
fn a_cookie_the_stand_deletes_leaves_the_jar() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    spawn_stand(stand_listener);
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();
    let _gateway = run_gateway(dir.path(), gateway_reservation);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let get = |path: &str| {
        let url = format!("http://127.0.0.1:{gateway_port}{path}");
        runtime.block_on(async move { reqwest::get(url).await.unwrap().text().await.unwrap() })
    };
    get("/hello");
    assert_eq!(get("/echo-cookie"), "sid=abc123");
    get("/bye");
    assert_eq!(get("/echo-cookie"), "none", "the deleted cookie went back to the stand");
}

/// The doctor asks the stand whether the session is still alive by sending
/// the request that last proved it again - and a session the stand ended on
/// its side reads as expired, with the way to log in again.
#[test]
fn the_doctor_checks_a_session_by_asking_the_stand_again() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    spawn_stand(stand_listener);
    turnout(dir.path())
        .args(["server", "add", "stand", "--url", &format!("http://127.0.0.1:{stand_port}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();
    let _gateway = run_gateway(dir.path(), gateway_reservation);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let get = |path: &str| {
        let url = format!("http://127.0.0.1:{gateway_port}{path}");
        runtime.block_on(async move { reqwest::get(url).await.unwrap().status().as_u16() })
    };

    let (view, _) = doctor_json(dir.path(), &[]);
    let session = a_check(&view, "session", Some("myapp"));
    assert_eq!(session["state"], "info", "nobody logged in yet: {session}");
    assert!(session["message"].as_str().unwrap().contains("no session on stand"), "{session}");

    assert_eq!(get("/hello"), 200, "logs in");
    assert_eq!(get("/me"), 200, "a request the session proves");
    let (view, _) = doctor_json(dir.path(), &[]);
    let session = a_check(&view, "session", Some("myapp"));
    assert_eq!(session["state"], "ok", "{session}");
    assert!(session["message"].as_str().unwrap().contains("GET /me answers 200"), "{session}");
    assert_eq!(a_check(&view, "stand", Some("stand"))["state"], "ok");
    assert_eq!(a_check(&view, "gateway", None)["state"], "ok");

    // The stand ends the session on its side; nothing local has noticed yet.
    runtime.block_on(async { reqwest::get(format!("http://127.0.0.1:{stand_port}/revoke")).await.unwrap() });
    let (view, code) = doctor_json(dir.path(), &[]);
    assert_eq!(code, Some(1));
    let session = a_check(&view, "session", Some("myapp"));
    assert_eq!(session["state"], "fail", "{session}");
    assert!(session["message"].as_str().unwrap().contains("GET /me now answers 401"), "{session}");
    assert!(session["fix"].as_str().unwrap().contains("turnout cookie set myapp"), "{session}");
    // What the check saw went where every answer goes.
    wait_until("the session signal", || signals(dir.path()).iter().any(|s| s["kind"] == "session_expired"));
}

/// The names of an app's variables are in a file, their values in the
/// keyring: a data directory copied to another machine has the first without
/// the second, and `dev` stops there. The doctor says so before, `app show`
/// and `status` say how many there are.
#[test]
fn the_doctor_finds_a_variable_whose_value_is_gone() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["use", "myapp", "staging", "--no-check"]).assert().success();
    turnout(dir.path())
        .args(["env", "set", "API_KEY=one", "TOKEN=two", "--app", "myapp", "--server", "staging"])
        .assert()
        .success();
    let (view, _) = doctor_json(dir.path(), &[]);
    let check = a_check(&view, "variables", Some("myapp"));
    assert_eq!(
        (&check["state"], &check["message"]),
        (&"ok".into(), &"2 variables for staging, in the keyring".into())
    );
    assert_eq!(status_json(dir.path())["apps"][0]["variables"]["staging"], 2);
    assert!(stdout_of(dir.path(), &["status"]).contains("2 variables"));
    assert!(stdout_of(dir.path(), &["app", "show", "myapp"]).contains("Vars:     2 for staging"));

    let store = dir.path().join("insecure-secrets.json");
    let mut secrets: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
    secrets.retain(|account, _| !account.contains("TOKEN"));
    std::fs::write(&store, serde_json::to_string(&secrets).unwrap()).unwrap();
    let (view, code) = doctor_json(dir.path(), &[]);
    assert_eq!(code, Some(1));
    let check = a_check(&view, "variables", Some("myapp"));
    assert_eq!(check["state"], "fail", "{check:#}");
    assert!(
        check["message"].as_str().unwrap().contains("1 of its 2 variables for staging: TOKEN"),
        "{check:#}"
    );
    assert_eq!(check["fix"], "turnout env set TOKEN --app myapp --server staging");
}

/// `doctor --server` says where a deploy would stop: here, at the
/// connection, since nothing answers on the SSH port.
#[test]
fn the_server_doctor_names_the_step_a_deploy_would_stop_at() {
    let (dir, _project) = workspace();
    let (ssh_port, ssh_reservation) = reserved_port();
    drop(ssh_reservation);
    turnout(dir.path())
        .args(["credential", "add", "deploy", "--user", "deploy", "--auth", "agent"])
        .assert()
        .success();
    turnout(dir.path())
        .args([
            "server",
            "add",
            "box",
            "--url",
            "http://127.0.0.1:9",
            "--host",
            &format!("127.0.0.1:{ssh_port}"),
            "--credential",
            "deploy",
        ])
        .assert()
        .success();
    let (view, code) = doctor_json(dir.path(), &["--server", "box"]);
    assert_eq!(code, Some(1));
    assert_eq!(view["server"], "box");
    assert_eq!(a_check(&view, "sshd", Some("box"))["state"], "fail", "{view:#}");
    assert_eq!(a_check(&view, "web", Some("box"))["state"], "fail");
    assert_eq!(view["deploy_stops_at"], "connect");
    turnout(dir.path())
        .args(["doctor", "--server", "box"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("┌  Server box").and(predicate::str::contains("a deploy would stop at the connect step")));
    turnout(dir.path())
        .args(["doctor", "--server", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no server named 'nope'"));
    turnout(dir.path())
        .args(["doctor", "--server", "box", "--fix"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// Run git in `dir` the way a test needs it: no global identity, no signing.
fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A deploy record as a deploy writes it, in `deploys/` of the data directory.
fn write_deploy(data: &std::path::Path, record: serde_json::Value) {
    let deploys = data.join("deploys");
    std::fs::create_dir_all(&deploys).unwrap();
    let id = record["id"].as_u64().unwrap();
    std::fs::write(deploys.join(format!("{id:06}.json")), serde_json::to_vec_pretty(&record).unwrap()).unwrap();
}

fn a_deploy(id: u64, outcome: &str, commit: Option<&str>) -> serde_json::Value {
    let mut record = serde_json::json!({
        "id": id,
        "at": "2026-10-16T12:00:00Z",
        "app": "myapp",
        "target": "myapp-staging",
        "server": "staging",
        "credential": "deploy",
        "path": "wwwroot",
        "dir": "/var/www/myapp",
        "files": 124,
        "bytes": 2_400_000,
        "millis": 12_400,
        "outcome": outcome,
        "version": "1.4.0",
    });
    if let Some(sha) = commit {
        record["commit"] = serde_json::json!({ "sha": sha, "dirty": false });
    }
    record
}

/// The history reads the records back: a table, one deploy in full, JSON,
/// and the commits between two deploys asked of the app's own repository.
#[test]
fn history_lists_shows_and_compares_deploys() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .arg("history")
        .assert()
        .success()
        .stdout(predicate::str::contains("No deploys recorded yet"));

    git_in(&project, &["init", "-q"]);
    std::fs::write(project.join("index.html"), "v1").unwrap();
    git_in(&project, &["add", "."]);
    git_in(&project, &["commit", "-q", "--no-verify", "-m", "first page"]);
    let first = git_in(&project, &["rev-parse", "HEAD"]);
    std::fs::write(project.join("index.html"), "v2").unwrap();
    git_in(&project, &["commit", "-q", "--no-verify", "-am", "a better page"]);
    let second = git_in(&project, &["rev-parse", "HEAD"]);
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();

    write_deploy(dir.path(), a_deploy(1, "deployed", Some(&first)));
    let mut partial = a_deploy(2, "partial", Some(&second));
    partial["restart"] = serde_json::json!({
        "command": "docker compose up -d --build",
        "ok": false,
        "output": "`docker compose up -d --build` exited with 1: no space left on device",
    });
    partial["error"] = serde_json::json!("`docker compose up -d --build` exited with 1: no space left on device");
    write_deploy(dir.path(), partial);
    let mut other = a_deploy(3, "deployed", None);
    other["app"] = serde_json::json!("api");
    other["target"] = serde_json::json!("api-staging");
    write_deploy(dir.path(), other);

    let table = String::from_utf8(turnout(dir.path()).arg("history").assert().success().get_output().stdout.clone()).unwrap();
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(lines.len(), 4, "{table}");
    assert!(
        lines[1].contains("myapp-staging") && lines[1].contains(&first[..7]) && lines[1].ends_with("deployed"),
        "{table}"
    );
    assert!(lines[2].ends_with("uploaded, restart failed"), "files out, service on the old: {table}");
    assert!(lines[3].contains("api-staging"), "{table}");

    turnout(dir.path()).args(["history", "myapp", "-n", "1"]).assert().success().stdout(
        predicate::str::contains("restart failed")
            .and(predicate::str::contains("first page").not())
            .and(predicate::str::contains("api").not()),
    );
    turnout(dir.path())
        .args(["history", "--show", "#2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Restart:   docker compose up -d --build (failed)").and(predicate::str::contains("no space left on device")));
    let json: serde_json::Value = serde_json::from_slice(&turnout(dir.path()).args(["history", "--json"]).assert().success().get_output().stdout).unwrap();
    assert_eq!(json[1]["outcome"], "partial");
    assert_eq!(json[1]["restart"]["ok"], false);
    assert_eq!(json[0]["build_kept"], false);
    assert!(json[2]["commit"].is_null() && json[2]["rollback_of"].is_null(), "every key, always: {json:#}");
    assert_eq!(json[1]["uploaded"], true, "a restart was tried, so the files were there: {json:#}");
    assert_eq!(json[1]["restarts"], serde_json::json!([]));

    turnout(dir.path())
        .args(["history", "--diff", "1", "2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 commit").and(predicate::str::contains("a better page")));
    turnout(dir.path())
        .args(["history", "--diff", "2", "1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("#1 does not have 1 commit #2 had").and(predicate::str::contains("a better page")));
    turnout(dir.path())
        .args(["history", "--diff", "1", "3"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("commits compare within one app"));
    turnout(dir.path())
        .args(["history", "--show", "9"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no deploy #9"));
}

/// A stopped deploy whose files had all arrived reads as that and not as a
/// stand in pieces, and the restarts since are told beside the deploy's own.
#[test]
fn history_tells_the_restarts_of_a_deploy() {
    let (dir, _project) = workspace();
    let mut stopped = a_deploy(1, "begun", None);
    stopped["uploaded"] = serde_json::json!(true);
    write_deploy(dir.path(), stopped);
    let mut finished = a_deploy(2, "deployed", None);
    finished["restart"] = serde_json::json!({"command": "make up", "ok": false, "output": "no space left"});
    finished["restarts"] = serde_json::json!([
        {"at": "2026-10-16T09:20:00Z", "restart": {"command": "make up", "ok": false, "output": "still no space left"}},
        {"at": "2026-10-16T09:30:00Z", "restart": {"command": "make up", "ok": true, "output": ""}, "check": {"ok": true, "answer": "200"}},
    ]);
    write_deploy(dir.path(), finished);
    turnout(dir.path())
        .arg("history")
        .assert()
        .success()
        .stdout(predicate::str::contains("uploaded, then stopped"));
    turnout(dir.path()).args(["history", "--show", "2"]).assert().success().stdout(
        predicate::str::contains("Again:     make up (failed) at 2026-10-16T09:20:00Z\n    still no space left")
            .and(predicate::str::contains("Again:     make up (ran) at 2026-10-16T09:30:00Z, check passed - 200")),
    );
}

/// A restart is refused before a server is dialled when the path names no
/// command, or when a deploy to the same place is on its way.
#[test]
fn restart_says_why_it_cannot() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_path(dir.path());
    add_credential(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    turnout(dir.path()).args(["path", "edit", "wwwroot", "--restart", ""]).assert().success();
    turnout(dir.path())
        .args(["restart", "myapp-staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("turnout path edit wwwroot --restart CMD"));
}

/// Every reason a rollback cannot send a build is said before a server is
/// dialled: nothing earlier, a build no longer kept, a deploy that never went
/// through, a number that is not there.
#[test]
fn rollback_says_why_it_cannot_send_a_build() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_path(dir.path());
    add_credential(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    turnout(dir.path())
        .args(["rollback", "myapp-staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nothing to roll back"));

    let mut first = a_deploy(1, "deployed", None);
    first["build"] = serde_json::json!("0".repeat(64));
    write_deploy(dir.path(), first);
    turnout(dir.path())
        .args(["rollback", "myapp-staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the build of #1").and(predicate::str::contains("no earlier deploy")));

    write_deploy(dir.path(), a_deploy(2, "deployed", None));
    write_deploy(dir.path(), a_deploy(3, "rolled_back", None));
    turnout(dir.path())
        .args(["rollback", "myapp-staging"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the build #1 sent is no longer kept"));
    turnout(dir.path())
        .args(["rollback", "--to", "3"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("#3 never went through"));
    turnout(dir.path())
        .args(["rollback", "--to", "7"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no deploy #7"));

    // A path that moved since would send the build somewhere it never ran.
    turnout(dir.path())
        .args(["path", "edit", "wwwroot", "--dir", "/srv/elsewhere"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["rollback", "--to", "1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("somewhere it never ran"));
}

/// What copies a stand's data and what puts the copy back are one pair: kept
/// with the path, shown where the path and the target are, taken away with an
/// empty value - and `--with-data` says what is missing before it dials.
#[test]
fn a_path_says_how_its_data_is_copied_and_put_back() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_credential(dir.path());
    let path = |args: &[&str]| turnout(dir.path()).arg("path").args(args).assert();
    path(&["add", "wwwroot", "--dir", "/var/www/myapp", "--restore-data", "sh load.sh"])
        .failure()
        .stderr(predicate::str::contains("--before"));
    path(&["add", "wwwroot", "--dir", "/var/www/myapp", "--restart", "sh up.sh"]).success();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    write_deploy(dir.path(), a_deploy(1, "deployed", None));
    write_deploy(dir.path(), a_deploy(2, "deployed", None));
    let refused = |args: &[&str], why: &str| {
        turnout(dir.path())
            .args(args)
            .arg("--with-data")
            .assert()
            .failure()
            .stderr(predicate::str::contains(why));
    };
    let named = "turnout path edit wwwroot --restore-data CMD";
    refused(&["restore", "myapp-staging"], named);
    refused(&["rollback", "--to", "1"], named);

    path(&["edit", "wwwroot", "--before", "sh copy.sh", "--restore-data", "sh load.sh"]).success();
    path(&["show", "wwwroot"]).success().stdout(
        predicate::str::contains("Before:    sh copy.sh")
            .and(predicate::str::contains("After:     sh up.sh"))
            .and(predicate::str::contains("Data back: sh load.sh")),
    );
    refused(&["rollback", "--to", "1"], "no copy of the data was made before it");
    refused(&["rollback", "--to", "2"], "nothing was deployed after #2");
    let shown = turnout(dir.path()).args(["target", "show", "myapp-staging", "--json"]).assert().success();
    let target: serde_json::Value = serde_json::from_slice(&shown.get_output().stdout).unwrap();
    assert_eq!(
        (&target["before"], &target["restore_data"], &target["restart"]),
        (&"sh copy.sh".into(), &"sh load.sh".into(), &"sh up.sh".into()),
        "{target:#}"
    );
    turnout(dir.path())
        .args(["target", "show", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Restart:    sh up.sh - run after a deploy writes"));
    path(&["edit", "wwwroot", "--before", ""])
        .failure()
        .stderr(predicate::str::contains("needs one that copies it first"));
    path(&["edit", "wwwroot", "--before", "", "--restore-data", ""]).success();
    let shown = path(&["show", "wwwroot", "--json"]).success();
    let shown: serde_json::Value = serde_json::from_slice(&shown.get_output().stdout).unwrap();
    assert!(shown["before"].is_null() && shown["restore_data"].is_null(), "every key, always: {shown:#}");
}

/// How many backups a stand keeps is the target's to say; zero is refused,
/// since removing them all is a command and not a setting.
#[test]
fn a_target_says_how_many_backups_it_keeps() {
    let (dir, project) = workspace();
    add_staging(dir.path());
    add_path(dir.path());
    add_credential(dir.path());
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
            "--keep-backups",
            "0",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("backup prune"));
    turnout(dir.path())
        .args([
            "target",
            "add",
            "--app",
            "myapp",
            "--server",
            "staging",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
    turnout(dir.path())
        .args(["target", "show", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Backups:    keeps the newest 5 (the default)"));
    turnout(dir.path())
        .args(["target", "edit", "myapp-staging", "--keep-backups", "3"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["target", "show", "myapp-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Backups:    keeps the newest 3").and(predicate::str::contains("default").not()));
    let json: serde_json::Value = serde_json::from_slice(
        &turnout(dir.path())
            .args(["target", "show", "myapp-staging", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(json["keep_backups"], 3);
    // `backup prune` is a subcommand, and a bare `backup NAME` still backs up.
    turnout(dir.path())
        .args(["backup", "prune", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--keep"));
}

/// A shell line that prints the named variables in brackets: an unset one
/// shows as its own name in cmd and as nothing in sh.
fn show_variables(names: &[&str]) -> String {
    let shown: Vec<String> = names
        .iter()
        .map(|name| if cfg!(windows) { format!("[%{name}%]") } else { format!("[${name}]") })
        .collect();
    format!("echo {}", shown.join(" "))
}

/// An app `web` with commands that print `names`, and the servers `staging`
/// and `prod`; `web` points at `staging`.
fn app_on_two_stands(dir: &std::path::Path, project: &std::path::Path, names: &[&str]) {
    add_staging(dir);
    turnout(dir)
        .args(["server", "add", "prod", "--url", "https://prod.example.com"])
        .assert()
        .success();
    let show = show_variables(names);
    turnout(dir)
        .args(["app", "add", "web", "--path"])
        .arg(project)
        .args(["--port", "7001"])
        .args(["--command", &format!("dev={show}"), "--command", &format!("build={show}")])
        .args(["--command", &format!("migrate={show}")])
        .assert()
        .success();
    turnout(dir).args(["use", "web", "staging", "--no-check"]).assert().success();
}

/// What the file backend holds, as the keyring would: account -> value.
fn stored_secrets(dir: &std::path::Path) -> serde_json::Value {
    match std::fs::read_to_string(dir.join("insecure-secrets.json")) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => serde_json::json!({}),
    }
}

/// `turnout env`: variables are kept per app and stand, listed by name only,
/// and their values never reach a catalog.
#[test]
fn env_keeps_the_variables_of_an_app_per_stand() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["A"]);
    // On the command line, and - for a secret - on standard input.
    turnout(dir.path())
        .args([
            "env",
            "set",
            "DATABASE_URL=postgres://u:p@db/app",
            "GREETING=two words",
            "EMPTY=",
            "--app",
            "web",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Stored DATABASE_URL, GREETING, EMPTY for 'web' on 'staging'"));
    turnout(dir.path())
        .args(["env", "set", "API_KEY", "--app", "web"])
        .write_stdin("s3cret-key\n")
        .assert()
        .success();
    // Another stand has a set of its own.
    turnout(dir.path())
        .args(["env", "set", "DATABASE_URL=postgres://prod", "--app", "web", "--server", "prod"])
        .assert()
        .success();
    // A second value for a name replaces the first, and says so.
    turnout(dir.path())
        .args(["env", "set", "GREETING=hello", "--app", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Replaced GREETING"));

    // The list names them and where the app points - and no value.
    turnout(dir.path()).args(["env", "list", "--app", "web"]).assert().success().stdout(
        predicate::str::contains("web on staging (4 variables) - where it points now")
            .and(predicate::str::contains("web on prod (1 variable)"))
            .and(predicate::str::contains("  API_KEY"))
            .and(predicate::str::contains("s3cret").not())
            .and(predicate::str::contains("postgres").not()),
    );
    let output = turnout(dir.path()).args(["env", "list", "--json"]).output().unwrap();
    let sets: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        sets,
        serde_json::json!([
            {"app": "web", "server": "prod", "current": false, "variables": ["DATABASE_URL"], "from": {}},
            {"app": "web", "server": "staging", "current": true, "variables": ["API_KEY", "DATABASE_URL", "EMPTY", "GREETING"], "from": {}},
        ])
    );
    // The values are in the keyring, the names in the catalog - and only there.
    let catalog = std::fs::read_to_string(dir.path().join("env.json")).unwrap();
    assert!(!catalog.contains("s3cret") && !catalog.contains("postgres"), "{catalog}");
    assert_eq!(stored_secrets(dir.path())["env/web/staging/API_KEY"], "s3cret-key");

    // One set with its values, as the lines of a dotenv file.
    turnout(dir.path())
        .args(["env", "list", "--show", "--app", "web"])
        .assert()
        .success()
        .stdout("API_KEY=s3cret-key\nDATABASE_URL=postgres://u:p@db/app\nEMPTY=\nGREETING=hello\n");

    turnout(dir.path())
        .args(["env", "remove", "EMPTY", "GREETING", "--app", "web", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed EMPTY, GREETING"));
    turnout(dir.path())
        .args(["env", "remove", "--all", "--app", "web", "--server", "prod", "--yes"])
        .assert()
        .success();
    let left = stored_secrets(dir.path());
    assert!(
        left.get("env/web/staging/GREETING").is_none() && left.get("env/web/prod/DATABASE_URL").is_none(),
        "{left}"
    );
    assert_eq!(left["env/web/staging/DATABASE_URL"], "postgres://u:p@db/app");
    turnout(dir.path())
        .args(["env", "list", "--app", "web", "--server", "prod"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No variables stored for 'web'"));
}

/// What `env` refuses, each with the way out.
#[test]
fn env_says_what_it_cannot_store() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["A"]);
    let refused = |args: &[&str], needle: &str| {
        turnout(dir.path()).args(args).assert().failure().stderr(predicate::str::contains(needle));
    };
    refused(&["env", "set", "MY-VAR=1", "--app", "web"], "invalid variable name 'MY-VAR'");
    refused(&["env", "set", "1ST=1", "--app", "web"], "not starting with a digit");
    // The gateway's address is this machine's: stored, a deploy would carry
    // localhost to the stand.
    refused(
        &["env", "set", "TURNOUT_GATEWAY_URL=http://x", "--app", "web"],
        "turnout hands 'web' the gateway's address",
    );
    refused(&["env", "set", "A=1", "--app", "web", "--server", "nowhere"], "no server named 'nowhere'");
    refused(&["env", "set", "A=1", "--app", "nobody"], "no app named 'nobody'");
    // Standard input carries one value.
    refused(&["env", "set", "A", "B", "--app", "web"], "one value");
    refused(&["env", "remove", "NOPE", "--app", "web", "--yes"], "has no variable NOPE on 'staging'");
    refused(&["env", "list", "--show", "--app", "web"], "no variables stored for 'web' on 'staging'");
    // Nobody to ask: removing wants a yes.
    turnout(dir.path()).args(["env", "set", "A=1", "--app", "web"]).assert().success();
    refused(&["env", "remove", "A", "--app", "web"], "--yes");
    // An app that points nowhere has no stand to mean.
    turnout(dir.path())
        .args(["app", "add", "loose", "--path"])
        .arg(&project)
        .args(["--port", "7002"])
        .assert()
        .success();
    refused(&["env", "set", "A=1", "--app", "loose"], "points at no stand");
    // An allow-list is held to here as everywhere.
    turnout(dir.path()).args(["app", "edit", "web", "--add-server", "staging"]).assert().success();
    refused(&["env", "set", "A=1", "--app", "web", "--server", "prod"], "not allowed for 'web'");
}

/// `env import`: an existing `.env` moves into the keyring in one command,
/// read the way its readers read it.
#[test]
fn env_import_takes_a_dotenv_file_whole() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["A"]);
    std::fs::write(
        project.join(".env"),
        "# the staging stand\nDATABASE_URL=postgres://u:p@db/app\nexport API_KEY=\"k \\\"q\\\" $1\"\nGREETING='two words' \n\nTURNOUT_GATEWAY_URL=http://localhost:9\n",
    )
    .unwrap();
    // The default is the app's own `.env`, from any directory.
    turnout(dir.path()).args(["env", "import", "--app", "web"]).assert().success().stdout(
        predicate::str::contains("Stored DATABASE_URL, API_KEY, GREETING for 'web' on 'staging'")
            .and(predicate::str::contains("Left out TURNOUT_GATEWAY_URL"))
            .and(predicate::str::contains("still holds them in plain text")),
    );
    turnout(dir.path())
        .args(["env", "list", "--show", "--app", "web"])
        .assert()
        .success()
        .stdout("API_KEY='k \"q\" $1'\nDATABASE_URL=postgres://u:p@db/app\nGREETING='two words'\n");
    // A named file, for another stand; what is there already is replaced.
    let other = dir.path().join("prod.env");
    std::fs::write(&other, "DATABASE_URL=postgres://prod\n").unwrap();
    turnout(dir.path())
        .args(["env", "import"])
        .arg(&other)
        .args(["--app", "web", "--server", "prod"])
        .assert()
        .success();
    std::fs::write(&other, "DATABASE_URL=postgres://prod-2\n").unwrap();
    turnout(dir.path())
        .args(["env", "import"])
        .arg(&other)
        .args(["--app", "web", "--server", "prod"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Replaced DATABASE_URL"));
    assert_eq!(stored_secrets(dir.path())["env/web/prod/DATABASE_URL"], "postgres://prod-2");

    // A file that is not one is named by its line, and not quoted back: the
    // line may be half of a secret.
    std::fs::write(&other, "A=1\nhunter2 is the password\n").unwrap();
    turnout(dir.path())
        .args(["env", "import"])
        .arg(&other)
        .args(["--app", "web"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("line 2 is not NAME=value").and(predicate::str::contains("hunter2").not()));
    assert!(
        stored_secrets(dir.path()).get("env/web/staging/A").is_none(),
        "nothing of a refused file is stored"
    );
    turnout(dir.path())
        .args(["env", "import", "missing.env", "--app", "web"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot read"));
}

/// The variables of the stand an app points at ride along with `dev` and
/// `run` - and not with `build`, which does not know where its bundle goes.
#[test]
fn dev_and_run_get_the_variables_of_the_stand_the_app_points_at() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["DATABASE_URL", "GREETING", "TURNOUT_GATEWAY_URL"]);
    turnout(dir.path())
        .args(["env", "set", "DATABASE_URL=postgres://staging", "GREETING=two words", "--app", "web"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["env", "set", "DATABASE_URL=postgres://prod", "--app", "web", "--server", "prod"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["dev", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[postgres://staging] [two words] [http://localhost:7001]"))
        .stderr(predicate::str::contains("2 variables of 'staging' (turnout env)"));
    turnout(dir.path())
        .args(["run", "migrate", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[postgres://staging] [two words]"));
    // The switch is the whole change: the same command, the other stand's set.
    turnout(dir.path()).args(["use", "web", "prod", "--no-check"]).assert().success();
    turnout(dir.path())
        .args(["dev", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[postgres://prod]").and(predicate::str::contains("two words").not()));
    // A bundle must not bake in the stand this machine happens to point at.
    turnout(dir.path())
        .args(["build", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("postgres").not());
    // A name whose value the keyring lost stops the run, and says which.
    let secrets = dir.path().join("insecure-secrets.json");
    let mut held = stored_secrets(dir.path());
    held.as_object_mut().unwrap().remove("env/web/prod/DATABASE_URL");
    std::fs::write(&secrets, held.to_string()).unwrap();
    turnout(dir.path())
        .args(["dev", "web"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not hold DATABASE_URL").and(predicate::str::contains("turnout env set DATABASE_URL --app web --server prod")));
}

/// A stand-in for sefy: `get NAME --stdout [--field F]` prints a record, and
/// fails for one it does not have.
#[cfg(windows)]
fn fake_sefy(dir: &std::path::Path) -> std::path::PathBuf {
    let script = dir.join("fake-sefy.cmd");
    std::fs::write(
        &script,
        "@echo off\r\n\
         if \"%1\"==\"run\" goto run\r\n\
         if not \"%1\"==\"get\" exit /b 2\r\n\
         if \"%2\"==\"github\" if \"%4\"==\"--field\" (echo field-%5& exit /b 0)\r\n\
         if \"%2\"==\"github\" (echo tok-123& exit /b 0)\r\n\
         if \"%2\"==\"myapp-dev\" (echo DATABASE_URL=postgres://from-sefy& echo GREETING='from sefy'& exit /b 0)\r\n\
         echo nothing matches 1>&2\r\n\
         exit /b 1\r\n\
         :run\r\n\
         echo asked>>\"%~dp0asked.txt\"\r\n\
         :next\r\n\
         shift\r\n\
         if \"%~1\"==\"--env\" goto next\r\n\
         if \"%~1\"==\"--\" goto hand\r\n\
         set found=\r\n\
         for /f \"tokens=1* delims==\" %%a in (\"%~1\") do (\r\n\
         if \"%%b\"==\"db#password\" set \"%%a=p&ss=word\"& set found=1\r\n\
         if \"%%b\"==\"ci\" set \"%%a=tok-123\"& set found=1\r\n\
         if not defined found echo cannot set %%a: nothing matches \"%%b\" 1>&2\r\n\
         )\r\n\
         if not defined found exit /b 1\r\n\
         goto next\r\n\
         :hand\r\n\
         \"%~2\" %3 %4 %5 %6\r\n",
    )
    .unwrap();
    script
}

#[cfg(not(windows))]
fn fake_sefy(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("fake-sefy");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         if [ \"$1\" = run ]; then shift; echo asked >> \"$(dirname \"$0\")/asked.txt\"\n\
         while [ \"$1\" != -- ]; do\n\
         case \"$2\" in\n\
         *=db#password) export \"${2%%=*}=p&ss=word\" ;;\n\
         *=ci) export \"${2%%=*}=tok-123\" ;;\n\
         *) echo \"cannot set ${2%%=*}: nothing matches \\\"${2#*=}\\\"\" >&2; exit 1 ;;\n\
         esac; shift 2; done; shift; exec \"$@\"; fi\n\
         [ \"$1\" = get ] || exit 2\n\
         case \"$2\" in\n\
         github) if [ \"$4\" = --field ]; then echo \"field-$5\"; else echo tok-123; fi ;;\n\
         myapp-dev) printf \"DATABASE_URL=postgres://from-sefy\\nGREETING='from sefy'\\n\" ;;\n\
         *) echo 'nothing matches' >&2; exit 1 ;;\n\
         esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Waited out as `fake_ssh` waits: a test spawning in parallel can hold
    // the descriptor the script was written through ("Text file busy").
    let mut tries = 0;
    loop {
        match std::process::Command::new(&script).output() {
            Ok(_) => break,
            Err(err) if err.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(err) => panic!("cannot run the fake sefy: {err}"),
        }
    }
    script
}

/// `--with sefy:NAME` brings a record's variables for the one run: over the
/// stored ones, and into no store of turnout's.
#[test]
fn with_takes_variables_from_sefy_for_one_run() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["DATABASE_URL", "GREETING", "TOKEN", "USER_NAME"]);
    let sefy = fake_sefy(dir.path());
    turnout(dir.path())
        .args(["env", "set", "DATABASE_URL=postgres://stored", "--app", "web"])
        .assert()
        .success();
    let secrets_before = stored_secrets(dir.path());
    // A record of lines, one value under a name, one field under another.
    turnout(dir.path())
        .env("TURNOUT_SEFY", &sefy)
        .args([
            "dev",
            "web",
            "--with",
            "sefy:myapp-dev",
            "--with",
            "TOKEN=sefy:github",
            "-w",
            "USER_NAME=sefy:github#login",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("[postgres://from-sefy] [from sefy] [tok-123] [field-login]"))
        .stderr(predicate::str::contains("4 variables from sefy (--with)"));
    turnout(dir.path())
        .env("TURNOUT_SEFY", &sefy)
        .args(["run", "migrate", "web", "--with", "TOKEN=sefy:github"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[postgres://stored]").and(predicate::str::contains("[tok-123]")));
    assert_eq!(stored_secrets(dir.path()), secrets_before, "nothing sefy handed over is kept");

    // A bare secret needs a name - and the refusal does not repeat it.
    turnout(dir.path())
        .env("TURNOUT_SEFY", &sefy)
        .args(["dev", "web", "--with", "sefy:github"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--with VAR=sefy:github").and(predicate::str::contains("tok-123").not()));
    // sefy's own refusal is sefy's to word; turnout says which record.
    turnout(dir.path())
        .env("TURNOUT_SEFY", &sefy)
        .args(["dev", "web", "--with", "sefy:unknown"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nothing matches").and(predicate::str::contains("sefy did not hand over sefy:unknown")));
    // A typo is caught before anything is asked of the vault.
    turnout(dir.path())
        .env("TURNOUT_SEFY", dir.path().join("not-run"))
        .args(["dev", "web", "--with", "TOKEN=sefy:github", "--with", "vault:github"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--with takes `sefy:NAME`"));
    turnout(dir.path())
        .env("TURNOUT_SEFY", dir.path().join("not-installed"))
        .args(["dev", "web", "--with", "TOKEN=sefy:github"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("needs sefy").and(predicate::str::contains("TURNOUT_SEFY")));
}

/// A variable set `--from` sefy is a place and no value: nothing of it is in
/// the keyring or the catalog, and whoever needs it gets what the vault has
/// at that moment - asked once, however many there are.
#[test]
fn a_variable_can_live_in_sefy() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["TOKEN", "GREETING"]);
    let sefy = fake_sefy(dir.path());
    let asked = || std::fs::read_to_string(dir.path().join("asked.txt")).unwrap_or_default().lines().count();
    let env = |args: &[&str]| {
        let mut command = turnout(dir.path());
        command.env("TURNOUT_SEFY", &sefy).arg("env").args(args).args(["--app", "web"]);
        command.assert()
    };
    env(&["set", "GREETING=hello", "TOKEN=typed"]).success();
    env(&["set", "DB_PASSWORD", "--from", "sefy:db#password"])
        .success()
        .stdout(predicate::str::contains("DB_PASSWORD for 'web' on 'staging' comes from sefy:db#password"));
    env(&["set", "TOKEN", "--from", "sefy:ci"])
        .success()
        .stdout(predicate::str::contains("now comes from sefy:ci"));
    let secrets = stored_secrets(dir.path());
    assert_eq!(
        secrets.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["env/web/staging/GREETING"],
        "the typed token went"
    );
    let catalog = std::fs::read_to_string(dir.path().join("env.json")).unwrap();
    assert!(
        catalog.contains("sefy:db#password") && !catalog.contains("p&ss") && !catalog.contains("tok-123"),
        "{catalog}"
    );

    let before = asked();
    turnout(dir.path())
        .env("TURNOUT_SEFY", &sefy)
        .args(["dev", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[tok-123] [hello]"))
        .stderr(predicate::str::contains("3 variables of 'staging'"));
    assert_eq!(asked(), before + 1, "one question for the two of them");
    env(&["list", "--show"])
        .success()
        .stdout("DB_PASSWORD='p&ss=word'\nGREETING=hello\nTOKEN=tok-123\n");

    // By name and place, never by value - and asking nobody.
    let before = asked();
    env(&["list"]).success().stdout(
        predicate::str::contains("  DB_PASSWORD  from sefy:db#password\n  GREETING\n  TOKEN  from sefy:ci\n")
            .and(predicate::str::contains("The other values live")),
    );
    let json: serde_json::Value = serde_json::from_slice(&env(&["list", "--json"]).success().get_output().stdout).unwrap();
    assert_eq!(json[0]["variables"], serde_json::json!(["DB_PASSWORD", "GREETING", "TOKEN"]));
    assert_eq!(json[0]["from"], serde_json::json!({"DB_PASSWORD": "sefy:db#password", "TOKEN": "sefy:ci"}));
    assert_eq!(asked(), before);

    // A value typed in its place is stored here again.
    env(&["set", "TOKEN=mine"]).success();
    assert_eq!(stored_secrets(dir.path())["env/web/staging/TOKEN"], "mine");
    assert!(!std::fs::read_to_string(dir.path().join("env.json")).unwrap().contains("sefy:ci"));
}

/// What cannot be taken is found when it is set, and what has gone from the
/// vault since stops the command that needs it, by name.
#[test]
fn a_variable_sefy_does_not_hand_over_stops_the_command() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["TOKEN"]);
    let sefy = fake_sefy(dir.path());
    let refused = |args: &[&str], sefy: &std::path::Path, why: &str| {
        turnout(dir.path())
            .env("TURNOUT_SEFY", sefy)
            .args(args)
            .assert()
            .failure()
            .stdout(predicate::str::contains("dev server").not())
            .stderr(predicate::str::contains(why.to_string()));
    };
    let set = |name: &'static str, from: &'static str| ["env", "set", name, "--app", "web", "--from", from];
    refused(&set("TOKEN", "sefy:typo"), &sefy, "sefy did not hand over TOKEN (sefy:typo)");
    refused(&set("TOKEN", "vault:ci"), &sefy, "--from takes `sefy:RECORD`");
    refused(&set("TOKEN=x", "sefy:ci"), &sefy, "a value and a place");
    refused(&["env", "set", "A", "B", "--app", "web", "--from", "sefy:ci"], &sefy, "one at a time");
    assert!(!dir.path().join("env.json").exists(), "nothing of it is kept");

    turnout(dir.path()).env("TURNOUT_SEFY", &sefy).args(set("TOKEN", "sefy:ci")).assert().success();
    let catalog = dir.path().join("env.json");
    let text = std::fs::read_to_string(&catalog).unwrap();
    std::fs::write(&catalog, text.replace("sefy:ci", "sefy:gone")).unwrap();
    refused(&["dev", "web"], &sefy, "sefy did not hand over TOKEN (sefy:gone)");
    refused(&["dev", "web"], &dir.path().join("not-installed"), "TOKEN (sefy:gone) needs sefy");
    // The doctor asks for no value, and sees that there is nothing to ask.
    let doctor = |sefy: &std::path::Path| {
        let output = turnout(dir.path()).env("TURNOUT_SEFY", sefy).args(["doctor", "--json"]).output().unwrap();
        let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let check = view["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|check| check["check"] == "variables")
            .unwrap()
            .clone();
        (check["state"].as_str().unwrap().to_string(), check["message"].as_str().unwrap().to_string())
    };
    assert_eq!(doctor(&sefy), ("ok".into(), "1 variable for staging, from sefy".into()));
    let (state, message) = doctor(&dir.path().join("not-installed"));
    assert!(state == "fail" && message.contains("no sefy on this machine"), "{state}: {message}");
}

/// The place travels with an export as the names do, whole without a secret:
/// another machine with the same vault has the variable as soon as it
/// imports. The value is in no export, sealed or not.
#[test]
fn a_variable_in_sefy_travels_as_its_place() {
    let (source, project) = workspace();
    app_on_two_stands(source.path(), &project, &["TOKEN"]);
    let sefy = fake_sefy(source.path());
    turnout(source.path())
        .env("TURNOUT_SEFY", &sefy)
        .args(["env", "set", "TOKEN", "--app", "web", "--from", "sefy:ci"])
        .assert()
        .success();
    let plain = source.path().join("plain.json");
    turnout(source.path())
        .args(["export", "--output"])
        .arg(&plain)
        .assert()
        .success()
        .stdout(predicate::str::contains("1 variable(s) live in sefy").and(predicate::str::contains("only the names").not()));
    let text = std::fs::read_to_string(&plain).unwrap();
    assert!(text.contains("sefy:ci") && !text.contains("tok-123"), "{text}");
    let bare = tempfile::tempdir().unwrap();
    turnout(bare.path()).args(["setup", "--yes"]).assert().success();
    turnout(bare.path())
        .arg("import")
        .arg(&plain)
        .assert()
        .success()
        .stdout(predicate::str::contains("1 variable(s) whose values stay in sefy").and(predicate::str::contains("without their values").not()));
    turnout(bare.path())
        .env("TURNOUT_SEFY", &sefy)
        .args(["env", "list", "--show", "--app", "web", "--server", "staging"])
        .assert()
        .success()
        .stdout("TOKEN=tok-123\n");
}

/// Variables are secrets: an export names them, and carries their values
/// only sealed; an import never puts a value over one this machine has.
#[test]
fn variables_travel_with_an_export_only_sealed() {
    let (source, project) = workspace();
    app_on_two_stands(source.path(), &project, &["A"]);
    turnout(source.path())
        .args(["env", "set", "DATABASE_URL=postgres://u:hunter2@db/app", "GREETING=two words", "--app", "web"])
        .assert()
        .success();

    // Plain: the names, so the other machine knows what to store.
    let plain = source.path().join("plain.json");
    turnout(source.path())
        .args(["export", "--output"])
        .arg(&plain)
        .assert()
        .success()
        .stdout(predicate::str::contains("of 2 variable(s) only the names"));
    let text = std::fs::read_to_string(&plain).unwrap();
    assert!(
        text.contains("DATABASE_URL") && !text.contains("hunter2") && !text.contains("two words"),
        "{text}"
    );
    let bare = tempfile::tempdir().unwrap();
    turnout(bare.path()).args(["setup", "--yes"]).assert().success();
    turnout(bare.path())
        .arg("import")
        .arg(&plain)
        .assert()
        .success()
        .stdout(predicate::str::contains("names 2 variable(s) of the apps without their values"));
    turnout(bare.path())
        .args(["env", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No variables stored"));

    // Sealed: the values arrive, in pieces a keyring holds.
    let long = "x".repeat(2500);
    turnout(source.path())
        .args(["env", "set", &format!("LONG={long}"), "--app", "web"])
        .assert()
        .success();
    let sealed = source.path().join("sealed.json");
    turnout(source.path())
        .args(["export", "--with-secrets", "--output"])
        .arg(&sealed)
        .write_stdin("lab passphrase")
        .assert()
        .success()
        .stdout(predicate::str::contains("the values of 3 variable(s) are included"));
    let text = std::fs::read_to_string(&sealed).unwrap();
    assert!(!text.contains("hunter2") && !text.contains(&long), "the values must be encrypted: {text}");

    let target = tempfile::tempdir().unwrap();
    turnout(target.path()).args(["setup", "--yes"]).assert().success();
    turnout(target.path())
        .arg("import")
        .arg(&sealed)
        .write_stdin("lab passphrase")
        .assert()
        .success()
        .stdout(predicate::str::contains("Restored 3 variable(s) of the apps"));
    turnout(target.path())
        .args(["env", "list", "--show", "--app", "web", "--server", "staging"])
        .assert()
        .success()
        .stdout(format!("DATABASE_URL=postgres://u:hunter2@db/app\nGREETING='two words'\nLONG={long}\n"));

    // A value this machine has is kept unless the import is forced.
    turnout(target.path())
        .args(["env", "set", "GREETING=mine", "--app", "web", "--server", "staging"])
        .assert()
        .success();
    turnout(target.path())
        .arg("import")
        .arg(&sealed)
        .write_stdin("lab passphrase")
        .assert()
        .success()
        .stdout(predicate::str::contains("Kept this machine's value of").and(predicate::str::contains("GREETING of 'web' on 'staging'")));
    assert_eq!(stored_secrets(target.path())["env/web/staging/GREETING"], "mine");
    turnout(target.path())
        .args(["import", "--force"])
        .arg(&sealed)
        .write_stdin("lab passphrase")
        .assert()
        .success();
    assert_eq!(stored_secrets(target.path())["env/web/staging/GREETING"], "two words");
}

/// An app's variables are its own, and a stand's describe that stand: both
/// go when it goes, out of the keyring too.
#[test]
fn removing_an_app_or_a_server_takes_its_variables() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["A"]);
    for server in ["staging", "prod"] {
        turnout(dir.path())
            .args(["env", "set", "A=1", "B=2", "--app", "web", "--server", server])
            .assert()
            .success();
    }
    turnout(dir.path())
        .args(["server", "remove", "prod", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed the 2 variable(s) apps had stored for it"));
    let left = stored_secrets(dir.path());
    assert!(left.get("env/web/prod/A").is_none() && left.get("env/web/staging/A").is_some(), "{left}");
    turnout(dir.path())
        .args(["app", "remove", "web", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed its 2 stored variable(s)"));
    assert_eq!(stored_secrets(dir.path()), serde_json::json!({}));
    assert_eq!(std::fs::read_to_string(dir.path().join("env.json")).unwrap().trim(), "[]");
}

/// A target says which file on the stand a deploy writes the variables into;
/// none is written unless it says.
#[test]
fn a_target_names_the_env_file_a_deploy_writes() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["A"]);
    add_credential(dir.path());
    add_path(dir.path());
    let add = |name: &str, server: &str| {
        let mut command = turnout(dir.path());
        command.args([
            "target",
            "add",
            name,
            "--app",
            "web",
            "--server",
            server,
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ]);
        command
    };
    add("web-staging", "staging").assert().success();
    turnout(dir.path())
        .args(["target", "show", "web-staging"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Env file:   none written - turnout target edit web-staging --env-file .env",
        ));
    add("web-prod", "prod").args(["--env-file", "config/.env.production"]).assert().success();
    turnout(dir.path())
        .args(["target", "show", "web-prod"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Env file:   config/.env.production - written on every deploy from `turnout env` for web on prod",
        ));
    let output = turnout(dir.path()).args(["target", "show", "web-prod", "--json"]).output().unwrap();
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(view["env_file"], "config/.env.production");
    let output = turnout(dir.path()).args(["target", "show", "web-staging", "--json"]).output().unwrap();
    let view: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(view["env_file"].is_null(), "{view}");

    turnout(dir.path())
        .args(["target", "edit", "web-staging", "--env-file", ".env"])
        .assert()
        .success();
    turnout(dir.path()).args(["target", "edit", "web-prod", "--env-file", ""]).assert().success();
    let targets = std::fs::read_to_string(dir.path().join("targets.json")).unwrap();
    assert!(
        targets.contains("\"env_file\": \".env\"") && !targets.contains("config/.env.production"),
        "{targets}"
    );
    for bad in ["../.env", "config/"] {
        turnout(dir.path())
            .args(["target", "edit", "web-staging", "--env-file", bad])
            .assert()
            .failure();
    }
}

/// An app is built once per run, with the variables of the stand it goes to:
/// two stands with variables of their own cannot share one bundle.
#[test]
fn one_build_does_not_carry_one_stands_variables_to_another() {
    let (dir, project) = workspace();
    app_on_two_stands(dir.path(), &project, &["API_URL"]);
    std::fs::create_dir(project.join("dist")).unwrap();
    std::fs::write(project.join("dist").join("index.html"), "built").unwrap();
    turnout(dir.path()).args(["app", "edit", "web", "--dist", "dist"]).assert().success();
    save_access(dir.path());
    add_path(dir.path());
    for server in ["staging", "prod"] {
        turnout(dir.path())
            .args(["target", "add", &format!("web-{server}"), "--app", "web", "--server", server])
            .args(["--credential", "deploy", "--path", "wwwroot"])
            .assert()
            .success();
    }
    turnout(dir.path())
        .args(["env", "set", "API_URL=https://api.staging.example.com", "--app", "web", "--server", "staging"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["deploy", "web-staging", "web-prod"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("api.staging").not())
        .stderr(
            predicate::str::contains("'web' is built once per run")
                .and(predicate::str::contains("this run goes to prod, staging"))
                .and(predicate::str::contains("staging holds variables of its own")),
        );
}

/// `key rotate` replaces a key, so there has to be one - and somewhere it
/// signs in.
#[test]
fn key_rotate_refuses_what_it_cannot_rotate() {
    let (dir, _) = workspace();
    add_staging(dir.path());
    save_access(dir.path());
    turnout(dir.path())
        .args(["key", "rotate", "deploy", "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has no key to rotate").and(predicate::str::contains("turnout key setup SERVER --credential deploy")));
    turnout(dir.path())
        .args(["credential", "add", "agent", "--user", "deploy", "--auth", "agent"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["key", "rotate", "agent", "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the SSH agent holds"));
    let missing = dir.path().join("id_gone");
    turnout(dir.path())
        .args(["credential", "add", "keyed", "--user", "deploy", "--key"])
        .arg(&missing)
        .assert()
        .success();
    turnout(dir.path())
        .args(["key", "rotate", "keyed", "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not exist"));
    turnout(dir.path())
        .args(["key", "rotate", "nobody", "--yes"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no credential named 'nobody'"));
}

/// A stand to deploy to that nothing answers on: its SSH port is closed, so
/// every deploy fails at the connection - which is all a watch needs to
/// show, without a server to sign in to.
fn a_target_nothing_answers(dir: &std::path::Path, project: &std::path::Path, build: Option<&str>) {
    let (ssh_port, reservation) = reserved_port();
    drop(reservation);
    turnout(dir)
        .args(["server", "add", "stand", "--url", "http://127.0.0.1:1"])
        .args(["--host", &format!("127.0.0.1:{ssh_port}")])
        .assert()
        .success();
    add_credential(dir);
    add_path(dir);
    turnout_secrets(dir).args(["pass", "set", "deploy"]).write_stdin("s3cret\n").assert().success();
    let mut add = turnout(dir);
    add.args(["app", "add", "myapp", "--path"]).arg(project).args(["--dist", "dist"]);
    if let Some(build) = build {
        add.args(["--command", &format!("build={build}")]);
    }
    add.assert().success();
    turnout(dir)
        .args([
            "target",
            "add",
            "web",
            "--app",
            "myapp",
            "--server",
            "stand",
            "--credential",
            "deploy",
            "--path",
            "wwwroot",
        ])
        .assert()
        .success();
}

/// `turnout watch` is a job of the app in the background: a change to the
/// build is a deploy, a deploy that fails is a notification and a line in
/// `ps` - and the watch goes on - and `stop` ends it.
#[test]
fn a_watch_deploys_each_change_and_says_how_it_went() {
    let (dir, project) = workspace();
    std::fs::create_dir_all(project.join("dist")).unwrap();
    std::fs::write(project.join("dist").join("index.html"), "v1").unwrap();
    a_target_nothing_answers(dir.path(), &project, None);

    turnout(dir.path())
        .args(["watch", "web"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp watch runs in the background"))
        .stdout(predicate::str::contains("a change to dist deploys it to web"))
        .stdout(predicate::str::contains("turnout stop myapp watch"));
    let _stops = StopsJob::new(dir.path(), "myapp", "watch");
    turnout(dir.path())
        .args(["watch", "web"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("myapp watch is already running"));
    let jobs: serde_json::Value = serde_json::from_str(&stdout_of(dir.path(), &["ps", "--json"])).unwrap();
    let watch = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["job"] == "myapp watch")
        .expect("the watch is a job");
    assert_eq!(watch["state"], "running", "{watch}");
    assert_eq!(watch["background"], true, "{watch}");
    assert!(toasts(dir.path()).is_empty(), "nothing changed, nothing deployed");

    std::fs::write(project.join("dist").join("index.html"), "v2 - the next build").unwrap();
    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent[0]["title"], "myapp was not deployed to stand", "{sent:#?}");
    assert!(sent[0]["note"].as_str().unwrap().contains("turnout logs myapp watch"), "{sent:#?}");
    assert_eq!(sent[0]["stay"], "long");
    eventually(10, "the failure in ps", || {
        let ps = stdout_of(dir.path(), &["ps"]);
        if ps.contains("! the last deploy failed:") { Ok(()) } else { Err(ps) }
    });
    let logs = stdout_of(dir.path(), &["logs", "myapp", "watch"]);
    assert!(logs.contains("deploying to web"), "{logs}");

    // The watch goes on: the next change is another deploy.
    std::fs::write(project.join("dist").join("app.js"), "console.log(3)").unwrap();
    toasts_eventually(dir.path(), 2);

    turnout(dir.path())
        .args(["stop", "myapp", "watch"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Stopped myapp watch"));
    assert!(!stdout_of(dir.path(), &["ps"]).contains("myapp watch"), "the record goes with it");
}

/// With `--build` the watch builds on every changed source, and a build
/// that fails is not deployed: it is a notification with the reason.
#[test]
fn a_watch_with_build_deploys_only_a_green_build() {
    let (dir, project) = workspace();
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src").join("main.ts"), "v1").unwrap();
    a_target_nothing_answers(dir.path(), &project, Some("echo the build broke && exit 3"));
    turnout(dir.path())
        .args(["watch", "web", "--build"])
        .assert()
        .success()
        .stdout(predicate::str::contains("a change to the sources builds it"));
    let _stops = StopsJob::new(dir.path(), "myapp", "watch");

    std::fs::write(project.join("src").join("main.ts"), "v2 - edited").unwrap();
    let sent = toasts_eventually(dir.path(), 1);
    assert_eq!(sent[0]["title"], "myapp was not deployed to stand", "{sent:#?}");
    assert!(sent[0]["body"].as_str().unwrap().contains("build failed"), "{sent:#?}");
}

/// What a watch cannot do is refused before anything starts.
#[test]
fn a_watch_needs_a_build_to_watch() {
    let (dir, project) = workspace();
    a_target_nothing_answers(dir.path(), &project, None);
    turnout(dir.path())
        .args(["watch", "web", "--build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no build command for --build to run"));
}

/// `gateway requests --json`, parsed.
fn requests_json(data_dir: &std::path::Path, args: &[&str]) -> Vec<serde_json::Value> {
    let output = turnout(data_dir).args(["gateway", "requests", "--json"]).args(args).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout).unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&output.stdout)))
}

/// The values that must never reach the request log or a HAR: the stand's
/// session cookie, a token in a query, a password in a body, a token in an
/// answer.
const SECRETS: [&str; 4] = ["abc123", "q5ecret", "hunter2", "t0k3n"];

/// Every request the gateway carries leaves a line - the stand's answer, a
/// stand that is not there, a WebSocket - and the latest ones go out whole
/// as a HAR. Neither keeps a secret: the log has no cookie, header or body,
/// and the HAR names cookies and secret fields and leaves out their values.
#[test]
fn the_gateway_logs_its_requests_and_hands_out_a_har_without_secrets() {
    let (dir, project) = workspace();
    let (stand_port, stand_listener) = reserved_port();
    let (gateway_port, gateway_reservation) = reserved_port();
    let (gone_port, gone_reservation) = reserved_port();
    drop(gone_reservation);
    spawn_stand(stand_listener);
    for (name, port) in [("stand", stand_port), ("gone", gone_port)] {
        turnout(dir.path())
            .args(["server", "add", name, "--url", &format!("http://127.0.0.1:{port}")])
            .assert()
            .success();
    }
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", &gateway_port.to_string()])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "stand", "--no-check"]).assert().success();
    turnout(dir.path())
        .args(["gateway", "requests"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No requests in the gateway's log yet"));
    let _gateway = run_gateway(dir.path(), gateway_reservation);

    let base = format!("http://127.0.0.1:{gateway_port}");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let client = reqwest::Client::new();
        assert_eq!(client.get(format!("{base}/hello")).send().await.unwrap().status(), 200);
        let echoed = client.get(format!("{base}/echo-cookie?access_token=q5ecret&page=2")).send().await.unwrap();
        assert_eq!(echoed.text().await.unwrap(), "sid=abc123", "the jar did not send the cookie");
        let signed = client
            .post(format!("{base}/sign-in"))
            .header("content-type", "application/json")
            .body(r#"{"user":"me","password":"hunter2"}"#)
            .send()
            .await
            .unwrap();
        assert!(signed.text().await.unwrap().contains("t0k3n"));
        assert_eq!(client.get(format!("{base}/down")).send().await.unwrap().status(), 502);
    });
    wait_until("four lines in the request log", || requests_json(dir.path(), &[]).len() == 4);
    runtime.block_on(async {
        use futures_util::{SinkExt, StreamExt};
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{gateway_port}/ws")).await.unwrap();
        socket.send(tokio_tungstenite::tungstenite::Message::text("ping")).await.unwrap();
        assert_eq!(socket.next().await.unwrap().unwrap().to_text().unwrap(), "echo: ping");
        socket.close(None).await.unwrap();
    });
    wait_until("the WebSocket's line", || requests_json(dir.path(), &[]).len() == 5);
    // The binding is read per request, and so is the stand in the log.
    turnout(dir.path()).args(["use", "myapp", "gone", "--no-check"]).assert().success();
    let status = runtime.block_on(async { reqwest::get(format!("{base}/nowhere")).await.unwrap().status() });
    assert_eq!(status, 502);
    wait_until("the unanswered request's line", || requests_json(dir.path(), &[]).len() == 6);

    let lines = requests_json(dir.path(), &[]);
    let paths: Vec<&str> = lines.iter().map(|line| line["path"].as_str().unwrap()).collect();
    assert_eq!(
        paths,
        ["/hello", "/echo-cookie?access_token=[redacted]&page=2", "/sign-in", "/down", "/ws", "/nowhere"]
    );
    assert_eq!(lines[0]["status"], 200);
    assert_eq!(lines[0]["server"], "stand");
    assert_eq!(lines[0]["received"], "hello from the stand".len());
    assert_eq!(lines[2]["method"], "POST");
    assert_eq!(lines[2]["sent"], r#"{"user":"me","password":"hunter2"}"#.len());
    assert_eq!(lines[3]["status"], 502);
    assert_eq!(lines[3]["failed"], true);
    assert_eq!(lines[4]["kind"], "websocket");
    assert_eq!(lines[4]["status"], 101);
    assert_eq!(lines[4]["sent"], 4);
    assert_eq!(lines[4]["received"], "echo: ping".len());
    assert_eq!(lines[5]["server"], "gone");
    assert_eq!(lines[5]["status"], serde_json::Value::Null);
    assert!(lines[5]["error"].as_str().unwrap().contains("stand 'gone' is unreachable"), "{}", lines[5]);
    for line in &lines {
        for key in [
            "at", "app", "server", "kind", "method", "path", "status", "error", "failed", "took_ms", "total_ms", "sent", "received", "aborted",
        ] {
            assert!(line.get(key).is_some(), "{key} is missing from {line}");
        }
    }

    let failed = requests_json(dir.path(), &["--failed"]);
    assert_eq!(
        failed.iter().map(|line| line["path"].as_str().unwrap()).collect::<Vec<_>>(),
        ["/down", "/nowhere"]
    );
    assert_eq!(requests_json(dir.path(), &["-n", "1"])[0]["path"], "/nowhere");
    assert!(requests_json(dir.path(), &["otherapp"]).is_empty());
    turnout(dir.path())
        .args(["gateway", "requests", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("myapp -> stand"))
        .stdout(predicate::str::contains("/sign-in"))
        .stdout(predicate::str::contains("stand 'gone' is unreachable"));

    let log = std::fs::read_to_string(dir.path().join("logs").join("gateway.requests.jsonl")).unwrap();
    for secret in SECRETS {
        assert!(!log.contains(secret), "{secret} reached the request log: {log}");
    }

    let har_path = dir.path().join("bug.har");
    turnout(dir.path())
        .args(["gateway", "requests", "--har"])
        .arg(&har_path)
        .assert()
        .success()
        .stdout(predicate::str::contains("Wrote 6 requests to"));
    let text = std::fs::read_to_string(&har_path).unwrap();
    for secret in SECRETS {
        assert!(!text.contains(secret), "{secret} reached the HAR");
    }
    let har: serde_json::Value = serde_json::from_str(&text).unwrap();
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 6);
    assert_eq!(har["log"]["version"], "1.2");
    assert_eq!(entries[0]["response"]["cookies"][0]["name"], "sid");
    assert_eq!(entries[0]["response"]["content"]["text"], "hello from the stand");
    assert_eq!(entries[1]["request"]["cookies"][0]["name"], "sid", "the cookie the jar sent is not named");
    assert_eq!(
        entries[1]["request"]["url"],
        format!("http://127.0.0.1:{stand_port}/echo-cookie?access_token=[redacted]&page=2")
    );
    let sent = entries[2]["request"]["postData"]["text"].as_str().unwrap();
    assert!(sent.contains(r#""user":"me""#) && sent.contains(r#""password":"[redacted]""#), "{sent}");
    let answered = entries[2]["response"]["content"]["text"].as_str().unwrap();
    assert!(answered.contains(r#""ok":true"#) && answered.contains(r#""token":"[redacted]""#), "{answered}");
    assert_eq!(entries[5]["response"]["status"], 0);
    assert!(entries[5]["_error"].as_str().unwrap().contains("unreachable"));

    // The same filters as the listing; `-` is standard output.
    let output = turnout(dir.path())
        .args(["gateway", "requests", "--failed", "-n", "1", "--har", "-"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let har: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["request"]["method"], "GET");
    assert_eq!(entries[0]["_server"], "gone");
}

/// A HAR is made of what the running gateway holds in memory; without one
/// there is nothing to make it of, and the refusal says how to get one.
#[test]
fn a_har_needs_a_running_gateway() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["gateway", "requests", "--har", "bug.har"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the gateway is not running"));
    turnout(dir.path())
        .args(["gateway", "requests", "--har", "bug.har", "--json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// `turnout mcp` speaks JSON-RPC on its standard streams: it names itself,
/// lists tools that only read, and answers a call with the view the matching
/// command prints - and nothing but protocol reaches stdout.
#[test]
fn mcp_serves_the_views_to_an_assistant() {
    use std::io::Write;
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "staging", "--no-check"]).assert().success();

    let mut child = turnout_process(dir.path())
        .arg("mcp")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let call = |id: u64, name: &str, arguments: serde_json::Value| serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } });
    let requests = [
        serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } },
        }),
        serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        call(3, "status", serde_json::json!({})),
        call(4, "show", serde_json::json!({ "kind": "app", "name": "myapp" })),
        call(5, "journal", serde_json::json!({ "limit": 2 })),
        call(6, "show", serde_json::json!({ "kind": "server", "name": "nosuch" })),
        call(7, "requests", serde_json::json!({})),
    ];
    let mut stdin = child.stdin.take().unwrap();
    for request in &requests {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let answers: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("not JSON-RPC on stdout ({err}): {line}")))
        .collect();
    assert_eq!(
        answers.iter().map(|answer| answer["id"].as_u64().unwrap()).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7],
        "the notification got an answer, or a request got none"
    );
    assert_eq!(answers[0]["result"]["serverInfo"]["name"], "turnout");
    let tools: Vec<&str> = answers[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for tool in ["status", "ps", "show", "journal", "requests", "logs", "history", "doctor", "report"] {
        assert!(tools.contains(&tool), "no `{tool}` among {tools:?}");
    }
    let text = |answer: &serde_json::Value| answer["result"]["content"][0]["text"].as_str().unwrap().to_string();
    let status: serde_json::Value = serde_json::from_str(&text(&answers[2])).unwrap();
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status["apps"][0]["server"], "staging");
    let app: serde_json::Value = serde_json::from_str(&text(&answers[3])).unwrap();
    assert_eq!(app["name"], "myapp");
    let journal: Vec<serde_json::Value> = serde_json::from_str(&text(&answers[4])).unwrap();
    assert_eq!(journal.len(), 2);
    assert_eq!(journal[1]["action"], "use");
    assert_eq!(answers[5]["result"]["isError"], true);
    assert!(text(&answers[5]).contains("there are: staging"), "{}", text(&answers[5]));
    assert_eq!(text(&answers[6]), "[]");
}

/// `turnout report` writes the switchyard down for a chat: markdown by
/// default, the view with `--json`, onto the clipboard with `--copy`.
#[test]
fn report_writes_a_snapshot_for_a_chat() {
    let (dir, project) = workspace();
    turnout(dir.path()).args(["app", "add", "myapp", "--path"]).arg(&project).assert().success();
    turnout(dir.path())
        .args(["server", "add", "staging", "--url", "https://staging.example.com"])
        .assert()
        .success();
    turnout(dir.path()).args(["use", "myapp", "staging", "--no-check"]).assert().success();
    turnout(dir.path())
        .arg("report")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("# turnout report\n"))
        .stdout(predicate::str::contains("## Apps"))
        .stdout(predicate::str::contains("| myapp | staging |"))
        .stdout(predicate::str::contains("| staging | https://staging.example.com |"))
        .stdout(predicate::str::contains("## Latest actions"))
        .stdout(predicate::str::contains("| use | myapp | staging |"))
        .stdout(predicate::str::contains("## Latest gateway requests\n\nNone."));
    let output = turnout(dir.path()).args(["report", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for key in [
        "generated",
        "version",
        "os",
        "apps",
        "gateway",
        "jobs",
        "servers",
        "credentials",
        "paths",
        "targets",
        "journal",
        "requests",
    ] {
        assert!(report.get(key).is_some(), "no `{key}` in the report");
    }
    assert_eq!(report["apps"][0]["name"], "myapp");
    turnout(dir.path())
        .args(["report", "--copy"])
        .assert()
        .success()
        .stdout(predicate::str::contains("on the clipboard"));
    assert!(clipboard(dir.path()).unwrap().starts_with("# turnout report"));
}
