//! App templates: what a framework wants of an app, chosen once (ADR 0044).
//!
//! The project's own files say what it runs ([`crate::detect`]); its framework
//! decides the rest - the variable the browser code can read, how the dev
//! server takes its port, where a build lands, which dotenv file is read. A
//! template says that, in the words `turnout.json` uses for the same facts,
//! plus what marks a project as one of its kind.
//!
//! The built-in templates are files in that format, compiled in and parsed by
//! the same parser as the templates a person writes into the data directory's
//! `templates/` - or anywhere, named by path. A template is applied once, when
//! the app is added or `app edit --template` asks: the catalog keeps what it
//! gave, not which template it was, because the user edits from there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::detect;

/// The answer to "which template" that means none: the project's own files
/// and nothing more.
pub const NONE: &str = "none";

/// The directory in the data directory a person's templates live in.
pub const DIR: &str = "templates";

/// A template, as its file says it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Template {
    /// The JSON Schema an editor checks the file against; turnout reads past it.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// One line the picker and `app templates` show: what it is for.
    pub description: String,
    /// What marks a project as one of these. A template with nothing here is
    /// never picked by itself, only by name.
    #[serde(default, skip_serializing_if = "Detect::is_empty")]
    pub detect: Detect,
    /// Command lines by name. They win over the project's own scripts of the
    /// same name; the scripts it has besides stay.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, String>,
    /// The flag the dev server takes its port with - `--port`. A dev command
    /// that came from the project gets `FLAG {port}`; one the template gives
    /// says `{port}` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_flag: Option<String>,
    /// What a build leaves and a deploy uploads, relative to the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dist: Option<String>,
    /// What a build type leaves when it is not `dist`, by type.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dists: BTreeMap<String, String>,
    /// The variable the app's code reads its backend's address from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
    /// The dotenv file the framework reads in development.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
}

/// What marks a project as one a template is for. Any one entry is enough.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Detect {
    /// Packages in `package.json`'s `dependencies` or `devDependencies`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// Files at the project's root; `*.csproj` is any file of that extension.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

impl Detect {
    pub fn is_empty(&self) -> bool {
        self.dependencies.is_empty() && self.files.is_empty()
    }

    /// Whether the project at `dir` - its packages `dependencies`, its root
    /// entries `entries` - is one of these.
    fn matches(&self, dependencies: &[String], entries: &[String]) -> bool {
        self.dependencies.iter().any(|wanted| dependencies.contains(wanted))
            || self.files.iter().any(|pattern| match pattern.strip_prefix('*') {
                Some(suffix) => entries.iter().any(|entry| entry.len() > suffix.len() && entry.ends_with(suffix)),
                None => entries.contains(pattern),
            })
    }

    /// `package.json: next`, `Cargo.toml` - for `app templates`.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.dependencies.is_empty() {
            parts.push(format!("package.json: {}", self.dependencies.join(", ")));
        }
        parts.extend(self.files.iter().cloned());
        parts.join("; ")
    }
}

/// Where a template comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    BuiltIn,
    File(PathBuf),
}

/// A template with its name and where it came from.
#[derive(Clone, Debug)]
pub struct Named {
    pub name: String,
    pub origin: Origin,
    pub template: Template,
}

/// The built-in templates, most specific first: detection takes the first
/// that matches, so SvelteKit - which depends on Vite - is asked before Vite.
const BUILT_IN: &[(&str, &str)] = &[
    ("sveltekit", include_str!("templates/sveltekit.json")),
    ("nuxt", include_str!("templates/nuxt.json")),
    ("next", include_str!("templates/next.json")),
    ("astro", include_str!("templates/astro.json")),
    ("angular", include_str!("templates/angular.json")),
    ("react-scripts", include_str!("templates/react-scripts.json")),
    ("vue-cli", include_str!("templates/vue-cli.json")),
    ("vite", include_str!("templates/vite.json")),
    ("rust", include_str!("templates/rust.json")),
    ("go", include_str!("templates/go.json")),
    ("django", include_str!("templates/django.json")),
    ("dotnet", include_str!("templates/dotnet.json")),
];

impl Template {
    /// A template from the text of its file; `source` names it in a refusal.
    pub fn parse(text: &str, source: &str) -> Result<Self> {
        let template: Template = serde_json::from_str(text).map_err(|error| anyhow::anyhow!("{source} is not a template turnout reads: {error}"))?;
        template.check().map_err(|error| anyhow::anyhow!("{source}: {error:#}"))?;
        Ok(template)
    }

    /// Everything a key's type does not already say.
    fn check(&self) -> Result<()> {
        if self.description.trim().is_empty() || self.description.contains(['\n', '\r']) {
            bail!("`description` is one line saying what the template is for");
        }
        for (name, line) in &self.commands {
            if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '=') {
                bail!("`commands`: '{name}' is not a command name - letters, digits and dashes, no spaces");
            }
            crate::described::one_line(&format!("commands.{name}"), line)?;
        }
        if let Some(flag) = &self.port_flag
            && (!flag.starts_with('-') || flag.contains(char::is_whitespace))
        {
            bail!("`port_flag` '{flag}' is not a flag - give the one the dev server takes its port with, such as --port");
        }
        if let Some(dist) = &self.dist {
            crate::described::inside(&format!("`dist` '{dist}'"), dist)?;
        }
        for (kind, dist) in &self.dists {
            crate::model::validate_build_type(kind).map_err(|error| anyhow::anyhow!("`dists`: {error:#}"))?;
            crate::described::inside(&format!("`dists.{kind}` '{dist}'"), dist)?;
        }
        if let Some(var) = &self.env_var {
            crate::commands::app::validate_env_name(var.clone()).map_err(|error| anyhow::anyhow!("`env_var`: {error:#}"))?;
        }
        if let Some(file) = &self.env_file {
            crate::commands::app::validate_env_file(file.clone()).map_err(|error| anyhow::anyhow!("`env_file`: {error:#}"))?;
        }
        for pattern in &self.detect.files {
            let bare = pattern.strip_prefix('*').unwrap_or(pattern);
            if bare.is_empty() || bare.contains(['/', '\\', '*']) {
                bail!("`detect.files`: '{pattern}' is not a file name at the project's root - a name, or *.EXT for any file of that extension");
            }
        }
        if self.detect.dependencies.iter().any(|name| name.trim().is_empty()) {
            bail!("`detect.dependencies` holds an empty package name");
        }
        Ok(())
    }
}

/// The directory a person's templates are read from.
pub fn user_dir() -> Result<PathBuf> {
    Ok(crate::paths::data_dir()?.join(DIR))
}

/// Every template there is: a person's, by name, then the built-in ones
/// their names leave, most specific first. That is the order detection asks
/// them in - a template written for this machine's projects knows them best.
///
/// A file in the templates directory that does not read is refused naming
/// it: a template that silently gave nothing would be worse than none.
pub fn all() -> Result<Vec<Named>> {
    let mut found = Vec::new();
    let dir = user_dir()?;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json") && path.is_file())
            .collect();
        paths.sort();
        for path in paths {
            found.push(read_file(&path)?);
        }
    }
    for (name, text) in BUILT_IN {
        if found.iter().any(|named: &Named| named.name == *name) {
            continue;
        }
        found.push(Named {
            name: name.to_string(),
            origin: Origin::BuiltIn,
            template: Template::parse(text, &format!("the built-in template '{name}'"))?,
        });
    }
    Ok(found)
}

/// A template from a file, named by its stem.
fn read_file(path: &Path) -> Result<Named> {
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| anyhow::anyhow!("{} has no name turnout can read", path.display()))?
        .to_string();
    if name == NONE {
        bail!("{} is named '{NONE}', which means no template - rename it", path.display());
    }
    crate::model::validate_name(&name).map_err(|error| anyhow::anyhow!("{}: the template's name comes from the file name: {error:#}", path.display()))?;
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read the template {}", path.display()))?;
    Ok(Named {
        template: Template::parse(&text, &path.display().to_string())?,
        name,
        origin: Origin::File(path.to_path_buf()),
    })
}

/// What `--template` names: `none`, a template's name, or the path of a
/// template file - one a team keeps in a repository rather than in every
/// machine's data directory. `None` is no template.
pub fn named(given: &str) -> Result<Option<Named>> {
    let given = given.trim();
    if given == NONE {
        return Ok(None);
    }
    if given.contains(['/', '\\']) || given.ends_with(".json") {
        return read_file(Path::new(given)).map(Some);
    }
    let templates = all()?;
    match templates.iter().position(|named| named.name == given) {
        Some(at) => Ok(Some(templates.into_iter().nth(at).expect("found at this position"))),
        None => {
            let names: Vec<&str> = templates.iter().map(|named| named.name.as_str()).collect();
            bail!(
                "no template named '{given}' - there are {}, and '{NONE}' for none (`turnout app templates` shows them)",
                names.join(", ")
            )
        }
    }
}

/// The first template the project at `dir` matches, in the order of [`all`].
pub fn detect(dir: &Path, templates: &[Named]) -> Option<usize> {
    let dependencies = detect::dependencies(dir);
    let entries: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    templates.iter().position(|named| named.template.detect.matches(&dependencies, &entries))
}

/// What an app gets from its project and a template: the facts the template
/// leaves out are `None` or empty, and the app keeps what it had for them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Proposal {
    pub commands: BTreeMap<String, String>,
    pub dist: Option<String>,
    pub dists: BTreeMap<String, String>,
    pub env_var: Option<String>,
    pub env_file: Option<String>,
}

/// The project's own commands with `template` laid over them.
///
/// Its scripts come first, with the manager's prefix; the template's commands
/// win by name; its `port_flag` goes onto a dev command that came from the
/// project and does not already say `{port}`, behind npm's `--`. The build
/// directory is the template's, else one that is there to see.
pub fn propose(dir: &Path, template: Option<&Template>) -> Proposal {
    let mut commands = detect::commands_for(dir);
    let Some(template) = template else {
        return Proposal {
            commands,
            dist: detect::dist_dir(dir),
            ..Proposal::default()
        };
    };
    if let (Some(flag), Some(manager)) = (&template.port_flag, detect::manager(dir))
        && !template.commands.contains_key("dev")
        && let Some(dev) = commands.get_mut("dev")
        && !dev.contains("{port}")
    {
        dev.push_str(&format!("{} {flag} {{port}}", manager.argument_separator()));
    }
    commands.extend(template.commands.clone());
    Proposal {
        commands,
        dist: template.dist.clone().or_else(|| detect::dist_dir(dir)),
        dists: template.dists.clone(),
        env_var: template.env_var.clone(),
        env_file: template.env_file.clone(),
    }
}

/// `template` written out as its file would be, for `app templates NAME` -
/// the way to start one's own from a built-in. The schema line leads, so an
/// editor checks the copy.
pub fn to_file(template: &Template) -> Result<String> {
    let mut template = template.clone();
    template.schema.get_or_insert_with(|| SCHEMA.to_string());
    Ok(serde_json::to_string_pretty(&template)? + "\n")
}

/// Where the template schema is published.
pub const SCHEMA: &str = "https://lacodda.github.io/turnout/turnout-template.schema.json";

#[cfg(test)]
mod tests {
    use super::*;

    fn built_in(name: &str) -> Template {
        let (_, text) = BUILT_IN.iter().find(|(n, _)| *n == name).unwrap();
        Template::parse(text, name).unwrap()
    }

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        dir
    }

    fn builtins() -> Vec<Named> {
        BUILT_IN
            .iter()
            .map(|(name, text)| Named {
                name: name.to_string(),
                origin: Origin::BuiltIn,
                template: Template::parse(text, name).unwrap(),
            })
            .collect()
    }

    fn detected(dir: &Path) -> Option<String> {
        let templates = builtins();
        detect(dir, &templates).map(|at| templates[at].name.clone())
    }

    /// Every built-in template reads with the parser a person's does, names
    /// the published schema, and is named as its file is.
    #[test]
    fn every_built_in_template_reads_and_names_the_schema() {
        assert!(BUILT_IN.len() >= 12);
        for (name, text) in BUILT_IN {
            let template = Template::parse(text, name).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            assert_eq!(template.schema.as_deref(), Some(SCHEMA), "{name}");
            assert!(!template.detect.is_empty(), "a built-in template is found by itself: {name}");
            crate::model::validate_name(name).unwrap();
        }
    }

    /// The most specific template wins: SvelteKit depends on Vite and is
    /// not a plain Vite app.
    #[test]
    fn detection_takes_the_most_specific_template() {
        let svelte = project(&[("package.json", r#"{"devDependencies":{"@sveltejs/kit":"2","vite":"7"}}"#)]);
        assert_eq!(detected(svelte.path()).as_deref(), Some("sveltekit"));
        let vite = project(&[("package.json", r#"{"devDependencies":{"vite":"7"}}"#)]);
        assert_eq!(detected(vite.path()).as_deref(), Some("vite"));
        let next = project(&[("package.json", r#"{"dependencies":{"next":"16","react":"19"}}"#)]);
        assert_eq!(detected(next.path()).as_deref(), Some("next"));
        let rust = project(&[("Cargo.toml", "[package]")]);
        assert_eq!(detected(rust.path()).as_deref(), Some("rust"));
        let dotnet = project(&[("Shop.Api.csproj", "<Project/>")]);
        assert_eq!(detected(dotnet.path()).as_deref(), Some("dotnet"));
        let plain = project(&[("package.json", r#"{"dependencies":{"express":"5"}}"#)]);
        assert_eq!(detected(plain.path()), None, "a project of no known framework takes no template");
        // `*.csproj` is an extension, not a file named `.csproj` alone.
        let bare = project(&[(".csproj", "")]);
        assert_eq!(detected(bare.path()), None);
    }

    /// A port flag goes onto the project's own dev command, behind npm's
    /// `--`, and not onto one that says `{port}` already.
    #[test]
    fn the_port_flag_goes_onto_the_projects_dev_command() {
        let scripts = r#"{"scripts":{"dev":"vite","build":"vite build"},"devDependencies":{"vite":"8"}}"#;
        let pnpm = project(&[("package.json", scripts), ("pnpm-lock.yaml", "")]);
        let npm = project(&[("package.json", scripts)]);
        let vite = built_in("vite");
        assert_eq!(propose(pnpm.path(), Some(&vite)).commands["dev"], "pnpm dev --port {port}");
        assert_eq!(propose(npm.path(), Some(&vite)).commands["dev"], "npm run dev -- --port {port}");
        assert_eq!(propose(pnpm.path(), Some(&vite)).commands["build"], "pnpm build");
        assert_eq!(propose(pnpm.path(), None).commands["dev"], "pnpm dev", "no template, the script as it is");

        // CRA reads PORT: no flag.
        let cra = project(&[("package.json", r#"{"scripts":{"start":"react-scripts start"}}"#)]);
        assert_eq!(propose(cra.path(), Some(&built_in("react-scripts"))).commands["dev"], "npm run start");
    }

    /// The template's facts arrive; what it leaves out falls back to what the
    /// project shows. Vite builds to `dist` even with a `public` folder of
    /// static sources there and nothing built yet.
    #[test]
    fn a_template_gives_its_variable_and_build_directory() {
        let dir = project(&[("package.json", r#"{"devDependencies":{"vite":"8"}}"#)]);
        std::fs::create_dir(dir.path().join("public")).unwrap();
        let proposal = propose(dir.path(), Some(&built_in("vite")));
        assert_eq!(proposal.env_var.as_deref(), Some("VITE_API_URL"));
        assert_eq!(proposal.dist.as_deref(), Some("dist"));
        assert_eq!(propose(dir.path(), None).dist.as_deref(), Some("public"), "no template, what is there");

        let nuxt = propose(dir.path(), Some(&built_in("nuxt")));
        assert_eq!(nuxt.env_file.as_deref(), Some(".env"), "Nuxt reads .env in development");
        let rust = project(&[("Cargo.toml", "[package]")]);
        let proposal = propose(rust.path(), Some(&built_in("rust")));
        assert_eq!(proposal.commands["build"], "cargo build --release");
        assert_eq!(proposal.dist, None);
    }

    /// The template's commands win by name; the project's other scripts stay.
    #[test]
    fn a_templates_command_wins_by_name() {
        let dir = project(&[("package.json", r#"{"scripts":{"dev":"vite","storybook":"storybook dev"}}"#)]);
        let template = Template {
            description: "ours".into(),
            commands: BTreeMap::from([("dev".to_string(), "pnpm turbo dev --filter web -- --port {port}".to_string())]),
            port_flag: Some("--port".into()),
            ..Template::default()
        };
        let proposal = propose(dir.path(), Some(&template));
        assert_eq!(
            proposal.commands["dev"], "pnpm turbo dev --filter web -- --port {port}",
            "not given a second flag"
        );
        assert_eq!(proposal.commands["storybook"], "npm run storybook");
    }

    /// A key turnout does not know is refused, as in turnout.json, and so is
    /// a value it cannot use - each naming the file.
    #[test]
    fn a_template_that_says_what_turnout_cannot_use_is_refused() {
        let error = Template::parse(r#"{"description": "x", "port": 3000}"#, "mine.json").unwrap_err().to_string();
        assert!(error.contains("mine.json") && error.contains("unknown field `port`"), "{error}");
        for (text, says) in [
            (r#"{"description": ""}"#, "`description`"),
            (r#"{"description": "x", "port_flag": "port"}"#, "`port_flag`"),
            (r#"{"description": "x", "env_var": "NOT A NAME"}"#, "`env_var`"),
            (r#"{"description": "x", "dist": "../up"}"#, "`dist`"),
            (r#"{"description": "x", "detect": {"files": ["src/*.rs"]}}"#, "`detect.files`"),
            (r#"{"description": "x", "commands": {"two words": "x"}}"#, "`commands`"),
        ] {
            let error = format!("{:#}", Template::parse(text, "mine.json").unwrap_err());
            assert!(error.contains(says), "{text}: {error}");
        }
    }

    /// A built-in written out reads back as itself: `app templates NAME` is
    /// a starting point that works.
    #[test]
    fn a_template_written_out_reads_back() {
        let next = built_in("next");
        let text = to_file(&next).unwrap();
        assert_eq!(Template::parse(&text, "copy").unwrap(), next);
    }

    /// The published schema names every key a template has, at both levels,
    /// and refuses others, as the parser does.
    #[test]
    fn the_published_schema_names_the_keys_turnout_reads() {
        let schema: serde_json::Value = serde_json::from_str(include_str!("../docs/public/turnout-template.schema.json")).unwrap();
        let every: Template = serde_json::from_str(
            r#"{"$schema": "s", "description": "d", "detect": {"dependencies": ["x"], "files": ["f"]}, "commands": {"dev": "x"},
                "port_flag": "--port", "dist": "d", "dists": {"next": "n"}, "env_var": "V", "env_file": "f"}"#,
        )
        .unwrap();
        let written = serde_json::to_value(&every).unwrap();
        let keys = |value: &serde_json::Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&schema["properties"]), keys(&written));
        assert_eq!(keys(&schema["properties"]["detect"]["properties"]), keys(&written["detect"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["detect"]["additionalProperties"], false);
        assert_eq!(schema["$id"], SCHEMA);
    }
}
