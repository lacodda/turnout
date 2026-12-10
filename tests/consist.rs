//! `APP@PROFILE` and `deploy --group GROUP@PROFILE`, as far as they go
//! without a server: which targets a name leads to, and every refusal that
//! has to come before anything is built or sent.
//!
//! What a group does to its stands - all of it out, or all of it back - is
//! proven where there is a server: in `commands::deploy_group` against the
//! in-process one, and in `windows_server.rs` against a real sshd.

use std::path::Path;

use predicates::prelude::*;

mod common;
use common::turnout;

/// A group of two apps: `web` goes to `stage` and `prod`, `api` to `prod`.
/// The server's port is closed, so a deploy that gets as far as connecting
/// says so.
fn yard() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let ok = |args: &[&str]| {
        turnout(data).args(args).assert().success();
    };
    ok(&["setup", "--yes"]);
    ok(&["server", "add", "box", "--url", "https://stand.example.com", "--host", "127.0.0.1:1"]);
    ok(&["credential", "add", "deployer", "--user", "deploy"]);
    turnout(data).args(["pass", "set", "deployer"]).write_stdin("sesame\n").assert().success();
    for app in ["web", "api"] {
        let project = data.join("projects").join(app);
        std::fs::create_dir_all(project.join("dist")).unwrap();
        std::fs::write(project.join("dist").join("index.html"), app).unwrap();
        ok(&["app", "add", app, "--path", &project.display().to_string(), "--dist", "dist"]);
    }
    for name in ["web-stage", "web-prod", "api-prod"] {
        add_target(data, name, name.split('-').next().unwrap());
    }
    ok(&["group", "add", "front", "--app", "web", "--app", "api"]);
    dir
}

fn add_target(data: &Path, name: &str, app: &str) {
    turnout(data).args(["path", "add", name, "--dir", &format!("//srv/{name}")]).assert().success();
    turnout(data)
        .args([
            "target",
            "add",
            name,
            "--app",
            app,
            "--server",
            "box",
            "--credential",
            "deployer",
            "--path",
            name,
        ])
        .assert()
        .success();
}

/// Run turnout, insist it failed, and return what it said about it.
fn refusal(data: &Path, args: &[&str]) -> String {
    let output = turnout(data).args(args).output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "turnout {} was expected to fail:\n{said}", args.join(" "));
    said
}

/// `web@stage` is the target `web-stage`, wherever a target is named.
#[test]
fn a_profile_names_the_app_s_target() {
    let dir = yard();
    let data = dir.path();
    for args in [
        vec!["deploy", "web@stage", "--no-build"],
        vec!["backup", "web@stage"],
        vec!["restore", "web@stage"],
    ] {
        let output = turnout(data).args(&args).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        // As far as a closed port lets it: the route was found.
        assert!(said.contains("cannot reach 127.0.0.1:1"), "{args:?}: {said}");
    }
    // Recorded under the target's own name, and found by either.
    for name in ["web-stage", "web@stage"] {
        turnout(data)
            .args(["history", name])
            .assert()
            .success()
            .stdout(predicate::str::contains("web-stage").and(predicate::str::contains("failed")));
    }
}

/// A profile the app has no target for is refused with the ones it has -
/// never sent to the stand the app happens to be bound to.
#[test]
fn an_unknown_profile_is_never_a_guess() {
    let dir = yard();
    let data = dir.path();
    turnout(data).args(["use", "api", "box", "--no-check"]).assert().success();
    let said = refusal(data, &["deploy", "api@stage", "--no-build"]);
    assert!(said.contains("no target 'api-stage'") && said.contains("'api' has api@prod"), "{said}");

    let said = refusal(data, &["deploy", "nosuch@stage"]);
    assert!(said.contains("no app named 'nosuch'"), "{said}");
    let said = refusal(data, &["deploy", "front@prod"]);
    assert!(said.contains("is a group") && said.contains("turnout deploy --group front@prod"), "{said}");
    let said = refusal(data, &["deploy", "web@"]);
    assert!(said.contains("not APP@PROFILE"), "{said}");

    // A target by that name that ships something else is not the app's.
    add_target(data, "api-edge", "web");
    let said = refusal(data, &["deploy", "api@edge"]);
    assert!(said.contains("'api-edge'") && said.contains("ships 'web', not 'api'"), "{said}");

    // One target under two spellings is still named twice.
    let said = refusal(data, &["deploy", "web-stage", "web@stage"]);
    assert!(said.contains("is the target 'web-stage', which is already named"), "{said}");
}

/// A group goes only where every one of its apps does, and `consist` is the
/// same command.
#[test]
fn a_group_is_refused_before_anything_is_built() {
    let dir = yard();
    let data = dir.path();
    for command in [vec!["deploy", "--group"], vec!["consist"]] {
        let with = |spec: &'static str| command.iter().copied().chain([spec]).collect::<Vec<_>>();
        let said = refusal(data, &with("front@stage"));
        assert!(said.contains("'api' has no target 'api-stage'"), "{said}");
        assert!(said.contains("has a target for: front@prod"), "where it could go instead: {said}");
        let said = refusal(data, &with("front"));
        assert!(said.contains("needs the profile") && said.contains("front@prod"), "{said}");
        let said = refusal(data, &with("web@prod"));
        assert!(said.contains("is an app, not a group"), "{said}");
        let said = refusal(data, &with("nosuch@prod"));
        assert!(said.contains("no group named 'nosuch'"), "{said}");
    }
    turnout(data)
        .args(["history"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No deploys recorded yet"));

    // Flags that change one route have no one route to change.
    for flag in [
        ["--server", "box"],
        ["--path", "web-prod"],
        ["--credential", "deployer"],
        ["--build-type", "next"],
    ] {
        let mut args = vec!["deploy", "--group", "front@prod"];
        args.extend(flag);
        let said = refusal(data, &args);
        assert!(said.contains("cannot be used with"), "{flag:?}: {said}");
    }
    let said = refusal(data, &["deploy", "web-prod", "--group", "front@prod"]);
    assert!(said.contains("cannot be used with"), "{said}");
}

/// Every stand is asked before any is written to: a server that does not
/// answer leaves no deploy begun, and nothing in the history.
#[test]
fn a_group_whose_stand_does_not_answer_sends_nothing() {
    let dir = yard();
    let data = dir.path();
    let said = refusal(data, &["consist", "front@prod", "--no-build"]);
    assert!(
        said.contains("web-prod is not ready for front@prod, and nothing was sent to any stand"),
        "{said}"
    );
    turnout(data)
        .args(["history"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No deploys recorded yet"));
}

/// Two targets in one directory cannot be taken back one without the other.
#[test]
fn a_group_in_one_directory_is_refused() {
    let dir = yard();
    let data = dir.path();
    for app in ["web", "api"] {
        let name = format!("{app}-same");
        turnout(data)
            .args([
                "target",
                "add",
                &name,
                "--app",
                app,
                "--server",
                "box",
                "--credential",
                "deployer",
                "--path",
                "web-prod",
            ])
            .assert()
            .success();
    }
    let said = refusal(data, &["consist", "front@same"]);
    assert!(said.contains("web-same and api-same both deploy into"), "{said}");
}
