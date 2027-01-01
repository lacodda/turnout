//! An app whose project describes itself in `turnout.json`: added without a
//! question, read from the file on every command, and the catalog keeping
//! only what the file cannot know.

mod common;

use std::path::{Path, PathBuf};

use common::turnout;
use predicates::prelude::*;

/// A set-up data directory and an empty project directory beside it.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    let project = dir.path().join("demo-svc");
    std::fs::create_dir(&project).unwrap();
    (dir, project)
}

const SERVICE: &str = r#"{
  "name": "demo-svc",
  "commands": {
    "build": "sh tools/stand/stage.sh target/stand",
    "dev": "cargo run",
    "test": "cargo test"
  },
  "dist": "target/stand",
  "stand": {
    "port": 8100,
    "restart": "docker compose -f deploy/compose.yml up -d --build",
    "before": "sh deploy/copy-data.sh",
    "restore_data": "sh deploy/restore-data.sh",
    "health": "/api/health",
    "secrets": { "deploy/.env": ["POSTGRES_PASSWORD"] }
  }
}"#;

fn describe(project: &Path, text: &str) {
    std::fs::write(project.join("turnout.json"), text).unwrap();
}

fn show(dir: &Path, name: &str) -> serde_json::Value {
    let out = turnout(dir)
        .args(["app", "show", name, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&out).unwrap()
}

/// The app as the catalog file holds it.
fn stored(dir: &Path, name: &str) -> serde_json::Value {
    let apps: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(dir.join("apps.json")).unwrap()).unwrap();
    apps.into_iter().find(|app| app["name"] == name).expect("the app is in the catalog")
}

#[test]
fn a_clone_is_added_by_reading_its_file_and_asks_nothing() {
    let (dir, project) = workspace();
    describe(&project, SERVICE);
    turnout(dir.path())
        .current_dir(&project)
        .args(["app", "add"])
        .assert()
        .success()
        .stdout(predicate::str::contains("App 'demo-svc' added, as turnout.json describes it"));

    let app = show(dir.path(), "demo-svc");
    assert_eq!(app["described"], true);
    assert_eq!(app["commands"]["build"], "sh tools/stand/stage.sh target/stand");
    assert_eq!(app["dist"], "target/stand");
    assert_eq!(app["gateway_port"], serde_json::Value::Null, "no env_var is no gateway port");
    assert_eq!(app["stand"]["port"], 8100);
    assert!(
        !project.join(".env.development.local").exists(),
        "no dotenv file written into a service's repository"
    );

    // The catalog keeps the machine's part; the file's is read from the file.
    let kept = stored(dir.path(), "demo-svc");
    assert_eq!(kept["described"], true);
    assert!(kept.get("commands").is_none_or(|c| c.as_object().unwrap().is_empty()), "{kept}");
    assert!(kept.get("dist_dir").is_none(), "{kept}");
}

/// What a colleague's commit changes reaches every command at once: the
/// file is read, not copied.
#[test]
fn a_change_to_the_file_is_read_by_the_next_command() {
    let (dir, project) = workspace();
    describe(&project, SERVICE);
    turnout(dir.path()).args(["app", "add", "--path"]).arg(&project).assert().success();
    describe(&project, &SERVICE.replace("cargo run", "cargo run --release"));
    assert_eq!(show(dir.path(), "demo-svc")["commands"]["dev"], "cargo run --release");

    // Run again, the add says so instead of refusing a name it already has.
    turnout(dir.path())
        .current_dir(&project)
        .args(["app", "add"])
        .assert()
        .success()
        .stdout(predicate::str::contains("in the catalog already"));
}

#[test]
fn a_flag_that_says_otherwise_than_the_file_is_refused_and_the_machine_s_part_is_not() {
    let (dir, project) = workspace();
    describe(&project, SERVICE);
    turnout(dir.path()).args(["app", "add", "--path"]).arg(&project).assert().success();

    for (args, says) in [
        (vec!["--command", "build=make"], "names the 'build' command"),
        (vec!["--dist", "out"], "--dist out is the project's to say"),
        (vec!["--env-var", "API_URL"], "--env-var API_URL is the project's to say"),
        (vec!["--port", "7150"], "no `env_var`"),
    ] {
        turnout(dir.path())
            .args(["app", "edit", "demo-svc"])
            .args(&args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(says).and(predicate::str::contains("turnout.json")));
    }

    // A command of the machine's own stays beside the file's, in the catalog.
    turnout(dir.path())
        .args(["app", "edit", "demo-svc", "--command", "logs=docker compose logs -f"])
        .assert()
        .success();
    assert_eq!(show(dir.path(), "demo-svc")["commands"]["logs"], "docker compose logs -f");
    assert_eq!(stored(dir.path(), "demo-svc")["commands"]["logs"], "docker compose logs -f");

    // The name is the file's.
    turnout(dir.path())
        .args(["app", "add", "other", "--path"])
        .arg(&project)
        .assert()
        .failure()
        .stderr(predicate::str::contains("names the app 'demo-svc', not 'other'"));
}

#[test]
fn a_frontend_naming_its_variable_gets_a_gateway_port_and_its_dotenv_line() {
    let (dir, project) = workspace();
    describe(
        &project,
        r#"{"name": "admin", "commands": {"dev": "vite"}, "env_var": "VITE_API_URL", "env_file": ".env.local", "dev_port": 5173}"#,
    );
    turnout(dir.path()).args(["app", "add", "--path"]).arg(&project).assert().success();
    let app = show(dir.path(), "admin");
    let port = app["gateway_port"].as_u64().expect("a gateway port");
    assert_eq!(app["dev_port"], 5173);
    let dotenv = std::fs::read_to_string(project.join(".env.local")).unwrap();
    assert!(dotenv.contains(&format!("VITE_API_URL=http://localhost:{port}")), "{dotenv}");
    turnout(dir.path())
        .args(["app", "edit", "admin", "--dev-port", "5200"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("pins the dev port"));
}

/// What a script written before turnout read the file passes - lyrn's
/// `stand up` adds a service with what it read from the same file: a flag
/// that says the same is no second truth.
#[test]
fn flags_that_say_what_the_file_says_pass() {
    let (dir, project) = workspace();
    describe(&project, SERVICE);
    turnout(dir.path())
        .args(["app", "add", "demo-svc", "--port", "0", "--dist", "target/stand"])
        .args(["--command", "build=sh tools/stand/stage.sh target/stand", "--command", "dev=cargo run"])
        .args(["--command", "test=cargo test", "--path"])
        .arg(&project)
        .assert()
        .success()
        .stdout(predicate::str::contains("as turnout.json describes it"));
    turnout(dir.path())
        .args(["app", "edit", "demo-svc", "--dist", "target/stand", "--command", "dev=cargo run"])
        .assert()
        .success();
    assert_eq!(stored(dir.path(), "demo-svc").get("dist_dir"), None, "nothing copied into the catalog");
}

/// An app added by hand before the project wrote its file is brought under
/// the file by adding it again.
#[test]
fn an_app_added_by_hand_is_taken_over_by_the_file_its_project_gains() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args([
            "app",
            "add",
            "demo-svc",
            "--port",
            "0",
            "--command",
            "build=old build",
            "--command",
            "logs=tail",
            "--path",
        ])
        .arg(&project)
        .assert()
        .success();
    describe(&project, SERVICE);
    turnout(dir.path())
        .args(["app", "add", "--path"])
        .arg(&project)
        .assert()
        .success()
        .stdout(predicate::str::contains("described by its turnout.json now"));
    let app = show(dir.path(), "demo-svc");
    assert_eq!(app["commands"]["build"], "sh tools/stand/stage.sh target/stand");
    assert_eq!(app["commands"]["logs"], "tail", "a command the file does not name stays");
}

#[test]
fn a_file_that_does_not_read_is_refused_and_said_by_the_commands_that_need_it() {
    let (dir, project) = workspace();
    describe(&project, r#"{"name": "demo-svc", "stand": {"port": 8100, "restart": "up", "helth": "/"}}"#);
    turnout(dir.path())
        .current_dir(&project)
        .args(["app", "add"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown field `helth`"));

    describe(&project, SERVICE);
    turnout(dir.path()).args(["app", "add", "--path"]).arg(&project).assert().success();
    std::fs::write(project.join("turnout.json"), "{ not json").unwrap();
    turnout(dir.path())
        .args(["build", "demo-svc"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not say what turnout reads"));
    let out = turnout(dir.path()).args(["doctor", "--json"]).output().unwrap();
    let doctor: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let check = doctor["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["check"] == "described")
        .expect("a check of the file");
    assert_eq!(check["state"], "fail", "{check}");
    assert!(show(dir.path(), "demo-svc")["unreadable"].as_str().unwrap().contains("turnout.json"));
}

/// A target of an app with a stand takes what its catalog entry leaves
/// empty from the file: the stand's port at the server's host, its check,
/// its restart.
#[test]
fn a_target_of_a_described_stand_answers_where_the_file_says() {
    let (dir, project) = workspace();
    describe(&project, SERVICE);
    turnout(dir.path()).args(["app", "add", "--path"]).arg(&project).assert().success();
    turnout(dir.path()).args(["credential", "add", "deploy", "--user", "deploy"]).assert().success();
    turnout(dir.path())
        .args(["server", "add", "home", "--url", "https://home.example.com", "--credential", "deploy"])
        .assert()
        .success();
    turnout(dir.path())
        .args(["path", "add", "demo-svc-stand", "--dir", "/srv/demo-svc"])
        .assert()
        .success();
    turnout(dir.path())
        .args([
            "target",
            "add",
            "demo-svc-home",
            "--app",
            "demo-svc",
            "--server",
            "home",
            "--path",
            "demo-svc-stand",
        ])
        .assert()
        .success();

    let out = turnout(dir.path())
        .args(["target", "show", "demo-svc-home", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let target: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(target["address"], "http://home.example.com:8100");
    assert_eq!(target["url"], serde_json::Value::Null, "nothing copied into the target");
    assert_eq!(target["health"]["url"], "/api/health");
    assert_eq!(target["stand"]["restart"], "docker compose -f deploy/compose.yml up -d --build");
    assert_eq!(target["before"], "sh deploy/copy-data.sh");
    assert_eq!(target["restore_data"], "sh deploy/restore-data.sh");
    turnout(dir.path())
        .args(["target", "show", "demo-svc-home"])
        .assert()
        .success()
        .stdout(predicate::str::contains("STAND_PORT=8100").and(predicate::str::contains("from turnout.json")));

    // An address chosen by hand - a proxy's host name - is the target's.
    turnout(dir.path())
        .args(["target", "edit", "demo-svc-home", "--url", "https://svc.example.com"])
        .assert()
        .success();
    let out = turnout(dir.path())
        .args(["target", "show", "demo-svc-home", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let target: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(target["address"], "https://svc.example.com");
}

/// The export carries the catalog's part: the file goes with the project.
#[test]
fn an_export_carries_what_the_catalog_keeps() {
    let (dir, project) = workspace();
    describe(&project, SERVICE);
    turnout(dir.path()).args(["app", "add", "--path"]).arg(&project).assert().success();
    let file = dir.path().join("export.json");
    turnout(dir.path()).args(["export", "--output"]).arg(&file).assert().success();
    let export: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let app = &export["apps"][0];
    assert_eq!(app["described"], true);
    assert!(app.get("dist_dir").is_none(), "{app}");
    assert!(app.get("commands").is_none_or(|c| c.as_object().unwrap().is_empty()), "{app}");
}
