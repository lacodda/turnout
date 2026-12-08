//! App templates: `app add` starts an app from the one its project matches,
//! or from the one `--template` names; `app edit --template` lays one over an
//! app; `app templates` lists them and prints one (ADR 0044).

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

fn read_apps(home: &Path) -> Vec<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(home.join("apps.json")).unwrap()).unwrap()
}

/// A Next.js project on pnpm.
fn next_project(project: &Path) {
    std::fs::write(
        project.join("package.json"),
        r#"{"scripts":{"dev":"next dev","build":"next build","lint":"next lint"},"dependencies":{"next":"16","react":"19"}}"#,
    )
    .unwrap();
    std::fs::write(project.join("pnpm-lock.yaml"), "").unwrap();
}

fn add(home: &Path, project: &Path, extra: &[&str]) -> assert_cmd::assert::Assert {
    turnout(home).args(["app", "add", "web", "--path"]).arg(project).args(extra).assert()
}

/// `app add` with flags in a Next.js project: the dev server takes its port
/// as `--port`, the browser code reads `NEXT_PUBLIC_API_URL`, the build is a
/// static export in `out` - none of it typed. Up to v1.6 only Vite was known,
/// and a Next.js app got TURNOUT_GATEWAY_URL, which its browser code never sees.
#[test]
fn a_project_starts_from_the_template_it_matches() {
    let (home, project) = workspace();
    next_project(&project);
    add(home.path(), &project, &[])
        .success()
        .stdout(predicate::str::contains("Template 'next': Next.js").and(predicate::str::contains("found by package.json: next")));
    let app = &read_apps(home.path())[0];
    assert_eq!(app["commands"]["dev"], "pnpm dev --port {port}", "{app}");
    assert_eq!(app["commands"]["build"], "pnpm build", "{app}");
    assert_eq!(app["commands"]["lint"], "pnpm lint", "{app}");
    assert_eq!(app["gateway_env"], "NEXT_PUBLIC_API_URL", "{app}");
    assert_eq!(app["dist_dir"], "out", "{app}");
    let dotenv = std::fs::read_to_string(project.join(".env.development.local")).unwrap();
    assert!(dotenv.contains("NEXT_PUBLIC_API_URL=http://localhost:"), "{dotenv}");
}

/// `--template` says otherwise than detection: another template, or none -
/// the project's scripts as they are and turnout's defaults. A flag still has
/// the last word over the template.
#[test]
fn a_named_template_or_none_wins_over_detection_and_a_flag_over_both() {
    let (home, project) = workspace();
    next_project(&project);
    add(home.path(), &project, &["--template", "none"])
        .success()
        .stdout(predicate::str::contains("Template").not());
    let app = &read_apps(home.path())[0];
    assert_eq!(app["commands"]["dev"], "pnpm dev", "{app}");
    assert!(app["gateway_env"].is_null(), "{app}");
    assert!(app["dist_dir"].is_null(), "{app}");

    turnout(home.path()).args(["app", "remove", "web", "--yes"]).assert().success();
    add(home.path(), &project, &["--template", "vite", "--dist", "public"])
        .success()
        .stdout(predicate::str::contains("Template 'vite'").and(predicate::str::contains("found by").not()));
    let app = &read_apps(home.path())[0];
    assert_eq!(app["gateway_env"], "VITE_API_URL", "{app}");
    assert_eq!(app["dist_dir"], "public", "the flag has the last word: {app}");

    turnout(home.path())
        .args(["app", "add", "other", "--path"])
        .arg(&project)
        .args(["--template", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no template named 'nope'").and(predicate::str::contains("sveltekit, nuxt, next")));
}

/// Nuxt reads `.env` in development, not `.env.development.local`: the
/// template says so, and the address lands where Nuxt reads it.
#[test]
fn a_templates_dotenv_file_is_the_one_written() {
    let (home, project) = workspace();
    std::fs::write(project.join("package.json"), r#"{"scripts":{"dev":"nuxt dev"},"devDependencies":{"nuxt":"4"}}"#).unwrap();
    add(home.path(), &project, &[]).success();
    let app = &read_apps(home.path())[0];
    assert_eq!(app["env_file"], ".env", "{app}");
    assert_eq!(app["commands"]["dev"], "npm run dev", "Nuxt reads PORT: no flag - {app}");
    let dotenv = std::fs::read_to_string(project.join(".env")).unwrap();
    assert!(dotenv.contains("NUXT_PUBLIC_API_URL=http://localhost:"), "{dotenv}");
}

/// A template of one's own, in the data directory: matched before the
/// built-ins, listed with where it is, printed as written. A broken one is
/// refused naming its file rather than read as a template that gives nothing.
#[test]
fn a_template_of_ones_own_is_found_first_and_a_broken_one_is_refused() {
    let (home, project) = workspace();
    next_project(&project);
    let templates = home.path().join("templates");
    std::fs::create_dir(&templates).unwrap();
    std::fs::write(
        templates.join("ourco.json"),
        r#"{
          "description": "Our Next.js services: the gateway in API_ORIGIN, the build in .next",
          "detect": { "dependencies": ["next"] },
          "commands": { "dev": "pnpm turbo dev --filter web -- --port {port}" },
          "env_var": "API_ORIGIN",
          "dist": ".next"
        }"#,
    )
    .unwrap();

    turnout(home.path()).args(["app", "templates"]).current_dir(&project).assert().success().stdout(
        predicate::str::contains("* ourco")
            .and(predicate::str::contains("ourco.json"))
            .and(predicate::str::contains("  next "))
            .and(predicate::str::contains("starts from 'ourco'")),
    );
    let listed: serde_json::Value = serde_json::from_slice(
        &turnout(home.path())
            .args(["app", "templates", "--json"])
            .current_dir(&project)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(listed["here"], "ourco", "{listed}");
    assert_eq!(listed["templates"][0]["name"], "ourco", "a person's templates come first: {listed}");
    assert!(
        listed["templates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "next" && t["origin"] == "built-in")
    );

    add(home.path(), &project, &[]).success().stdout(predicate::str::contains("Template 'ourco'"));
    let app = &read_apps(home.path())[0];
    assert_eq!(app["commands"]["dev"], "pnpm turbo dev --filter web -- --port {port}", "{app}");
    assert_eq!(app["commands"]["build"], "pnpm build", "the project's other scripts stay: {app}");
    assert_eq!(app["gateway_env"], "API_ORIGIN", "{app}");
    assert_eq!(app["dist_dir"], ".next", "{app}");

    std::fs::write(templates.join("broken.json"), r#"{"description": "x", "port": 3000}"#).unwrap();
    turnout(home.path())
        .args(["app", "add", "other", "--path"])
        .arg(&project)
        .assert()
        .failure()
        .stderr(predicate::str::contains("broken.json").and(predicate::str::contains("unknown field `port`")));
}

/// A template file named by path - one a team keeps in a repository - and a
/// built-in printed as its file, the way to start one's own.
#[test]
fn a_template_is_named_by_path_and_a_built_in_prints_as_a_file() {
    let (home, project) = workspace();
    let printed = turnout(home.path()).args(["app", "templates", "vite"]).output().unwrap();
    assert!(printed.status.success());
    let text = String::from_utf8(printed.stdout).unwrap();
    let vite: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(vite["$schema"], "https://lacodda.github.io/turnout/turnout-template.schema.json");
    assert_eq!(vite["env_var"], "VITE_API_URL");

    let shared = home.path().join("team-template.json");
    std::fs::write(&shared, text.replace("VITE_API_URL", "VITE_BACKEND")).unwrap();
    std::fs::write(project.join("package.json"), r#"{"scripts":{"dev":"vite"}}"#).unwrap();
    add(home.path(), &project, &["--template", &shared.display().to_string()])
        .success()
        .stdout(predicate::str::contains("Template 'team-template'"));
    let app = &read_apps(home.path())[0];
    assert_eq!(app["gateway_env"], "VITE_BACKEND", "{app}");
    assert_eq!(app["commands"]["dev"], "npm run dev -- --port {port}", "{app}");

    // The shell completes what `--template` takes.
    turnout(home.path())
        .args(["complete", "templates"])
        .assert()
        .success()
        .stdout(predicate::str::contains("next\n").and(predicate::str::contains("none\n")));
}

/// `app edit --template` lays a template over an app added before it: what
/// the template names replaces what the app held, the rest stays, the
/// dotenv file follows - and a flag beside it has the last word.
#[test]
fn a_template_is_laid_over_an_app() {
    let (home, project) = workspace();
    std::fs::write(project.join("package.json"), r#"{"scripts":{"dev":"astro dev","storybook":"storybook dev"}}"#).unwrap();
    add(home.path(), &project, &["--template", "none", "--command", "deploy-docs=./docs.sh"]).success();

    turnout(home.path())
        .args(["app", "edit", "web", "--template", "astro"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Template 'astro' applied"));
    let app = &read_apps(home.path())[0];
    assert_eq!(app["commands"]["dev"], "npm run dev -- --port {port}", "{app}");
    assert_eq!(app["commands"]["deploy-docs"], "./docs.sh", "a command of the app's own stays: {app}");
    assert_eq!(app["gateway_env"], "PUBLIC_API_URL", "{app}");
    assert_eq!(app["dist_dir"], "dist", "{app}");
    let dotenv = std::fs::read_to_string(project.join(".env.development.local")).unwrap();
    assert!(dotenv.contains("PUBLIC_API_URL=http://localhost:"), "{dotenv}");

    turnout(home.path())
        .args(["app", "edit", "web", "--template", "vite", "--env-var", "API_URL"])
        .assert()
        .success();
    assert_eq!(read_apps(home.path())[0]["gateway_env"], "API_URL", "the flag has the last word");

    turnout(home.path())
        .args(["app", "edit", "web", "--template", "none"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nothing to apply"));
}

/// A project that describes itself in turnout.json takes no template: the
/// file is its truth (ADR 0042).
#[test]
fn a_described_project_takes_no_template() {
    let (home, project) = workspace();
    std::fs::write(project.join("turnout.json"), r#"{"name": "web", "commands": {"dev": "vite"}}"#).unwrap();
    turnout(home.path())
        .args(["app", "add", "--path"])
        .arg(&project)
        .args(["--template", "vite"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("takes no template"));
    turnout(home.path()).args(["app", "add", "--path"]).arg(&project).assert().success();
    turnout(home.path())
        .args(["app", "edit", "web", "--template", "vite"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("takes no template"));
}
