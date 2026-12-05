//! Build types: an app's `build-TYPE` commands run as builds, leave a
//! directory of their own when they name one, and a target ships the type it
//! names.

mod common;

use std::path::{Path, PathBuf};

use common::turnout;
use predicates::prelude::*;

/// A set-up data directory and an empty project directory beside it.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    turnout(dir.path()).args(["setup", "--yes"]).assert().success();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    (dir, project)
}

/// A command line that prints the gateway's variable in brackets: cmd prints
/// an unset name back untouched, sh prints nothing - neither prints an
/// address.
fn show_gateway() -> &'static str {
    if cfg!(windows) {
        "echo [%TURNOUT_GATEWAY_URL%]"
    } else {
        "echo [$TURNOUT_GATEWAY_URL]"
    }
}

/// A build type is a build: `turnout build --type next` and `turnout run
/// build-next` run it without the gateway's address, which a bundle would
/// bake in - the address `run` hands any other command.
#[test]
fn a_build_type_runs_as_a_build() {
    let (dir, project) = workspace();
    let show = show_gateway();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--port", "7001"])
        .args(["--command", &format!("build-next={show}"), "--command", &format!("custom={show}")])
        .assert()
        .success();
    turnout(dir.path())
        .args(["run", "custom", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("[http://localhost:7001]"));
    for args in [&["build", "myapp", "--type", "next"][..], &["run", "build-next", "myapp"][..]] {
        turnout(dir.path())
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("[").and(predicate::str::contains("http://localhost").not()));
    }
    turnout(dir.path())
        .args(["build", "myapp", "--type", "multi"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no 'build-multi' command").and(predicate::str::contains("it builds as next")));
    turnout(dir.path())
        .args(["build", "myapp"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no 'build' command").and(predicate::str::contains("turnout build myapp --type next")));
}

/// `--dist TYPE=DIR` gives a type its own directory, `TYPE=` takes it away,
/// and `app show` lists the types with what each runs and leaves.
#[test]
fn a_build_type_has_a_directory_of_its_own() {
    let (dir, project) = workspace();
    turnout(dir.path())
        .args(["app", "add", "myapp", "--path"])
        .arg(&project)
        .args(["--dist", "dist", "--dist", "next=dist-next", "--dist", "ci=out-ci"])
        .args(["--command", "build=echo default", "--command", "build-next=echo next"])
        .assert()
        .success();
    let app = app_json(dir.path());
    assert_eq!(app["dist"], "dist");
    assert_eq!(app["dists"], serde_json::json!({"ci": "out-ci", "next": "dist-next"}));
    assert_eq!(app["build_types"], serde_json::json!(["ci", "next"]));
    turnout(dir.path())
        .args(["app", "show", "myapp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Builds:   ci -> out-ci, built elsewhere, next -> dist-next"));
    turnout(dir.path()).args(["app", "edit", "myapp", "--dist", "ci="]).assert().success();
    assert_eq!(app_json(dir.path())["build_types"], serde_json::json!(["next"]));
    turnout(dir.path())
        .args(["app", "edit", "myapp", "--dist", "a", "--dist", "b"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--dist is given twice"));
}

fn app_json(dir: &Path) -> serde_json::Value {
    let output = turnout(dir).args(["app", "show", "myapp", "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn target_json(dir: &Path, name: &str) -> serde_json::Value {
    let output = turnout(dir).args(["target", "show", name, "--json"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

/// An app with a default build and a `next` one, each leaving its own
/// directory, and a server nothing answers on: a deploy builds, then stops
/// at the sign-in - no password is stored.
fn two_builds(dir: &Path, project: &Path) {
    for (build, marker) in [("dist", "default"), ("dist-next", "next")] {
        std::fs::create_dir_all(project.join(build)).unwrap();
        std::fs::write(project.join(build).join("index.html"), marker).unwrap();
    }
    turnout(dir)
        .args(["server", "add", "staging", "--url", "https://staging.example.com", "--host", "127.0.0.1:1"])
        .assert()
        .success();
    turnout(dir).args(["credential", "add", "deploy", "--user", "deploy"]).assert().success();
    turnout(dir).args(["path", "add", "wwwroot", "--dir", "/var/www/myapp"]).assert().success();
    turnout(dir)
        .args(["app", "add", "myapp", "--path"])
        .arg(project)
        .args(["--dist", "dist", "--dist", "next=dist-next"])
        .args(["--command", "build=echo built > built-default.txt"])
        .args(["--command", "build-next=echo built > built-next.txt"])
        .assert()
        .success();
}

/// A target names the build type it ships: the deploy runs that type's
/// command, not the default build's, and the target says what it uploads.
/// A type the app does not know is refused when the target is made.
#[test]
fn a_target_ships_the_build_type_it_names() {
    let (dir, project) = workspace();
    two_builds(dir.path(), &project);
    let target = |name: &str, extra: &[&str]| {
        turnout(dir.path())
            .args([
                "target",
                "add",
                name,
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
    };
    target("myapp-multi", &["--build-type", "multi"])
        .failure()
        .stderr(predicate::str::contains("no build of type 'multi'").and(predicate::str::contains("--command build-multi=CMD")));
    target("myapp-next", &["--build-type", "next"])
        .success()
        .stdout(predicate::str::contains("shipping the next build"));
    let shown = target_json(dir.path(), "myapp-next");
    assert_eq!(shown["build_type"], "next");
    assert_eq!(shown["dist"], "dist-next");

    turnout(dir.path())
        .args(["deploy", "myapp-next"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no password stored"));
    assert!(project.join("built-next.txt").exists(), "the target's type was built");
    assert!(!project.join("built-default.txt").exists(), "and the default build was not");

    // `--build-type` changes the build of one run; empty is the default.
    turnout(dir.path())
        .args(["deploy", "myapp-next", "--build-type", ""])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no password stored"));
    assert!(project.join("built-default.txt").exists(), "the run built the default");

    turnout(dir.path())
        .args(["target", "edit", "myapp-next", "--build-type", ""])
        .assert()
        .success();
    assert_eq!(target_json(dir.path(), "myapp-next")["build_type"], serde_json::Value::Null);
}

/// One run cannot send two builds of one app that leave one directory: the
/// second would overwrite the first before it goes out. Nothing is built.
#[test]
fn two_types_into_one_directory_are_one_run_too_many() {
    let (dir, project) = workspace();
    two_builds(dir.path(), &project);
    turnout(dir.path()).args(["app", "edit", "myapp", "--dist", "next="]).assert().success();
    for (name, kind) in [("myapp-prod", ""), ("myapp-next", "next")] {
        turnout(dir.path())
            .args([
                "target",
                "add",
                name,
                "--app",
                "myapp",
                "--server",
                "staging",
                "--credential",
                "deploy",
                "--path",
                "wwwroot",
            ])
            .args(["--build-type", kind])
            .assert()
            .success();
    }
    turnout(dir.path())
        .args(["deploy", "myapp-prod", "myapp-next"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("the default build and the next build of 'myapp' both leave dist"));
    assert!(!project.join("built-default.txt").exists() && !project.join("built-next.txt").exists());
}

/// A project's turnout.json names its build types as commands, and their
/// directories beside `dist`.
#[test]
fn a_project_s_file_names_its_build_types() {
    let (dir, project) = workspace();
    std::fs::write(
        project.join("turnout.json"),
        r#"{"name": "myapp", "commands": {"build": "vite build", "build-next": "vite build --mode next"},
            "dist": "dist", "dists": {"next": "dist-next"}}"#,
    )
    .unwrap();
    turnout(dir.path())
        .args(["app", "add", "--path"])
        .arg(&project)
        .assert()
        .success()
        .stdout(predicate::str::contains("the next build in dist-next"));
    let app = app_json(dir.path());
    assert_eq!(app["dists"], serde_json::json!({"next": "dist-next"}));
    assert_eq!(app["build_types"], serde_json::json!(["next"]));
    turnout(dir.path())
        .args(["app", "edit", "myapp", "--dist", "next=out"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--dist next=out is the project's to say"));
    let stored: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(dir.path().join("apps.json")).unwrap()).unwrap();
    assert!(
        stored[0].get("dists").is_none(),
        "the catalog keeps none of the file's directories: {}",
        stored[0]
    );
}
