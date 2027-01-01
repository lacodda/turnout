//! Variables taken from another store: `--with` for one run, and a variable
//! of an app that `turnout env set --from` left there for good.
//!
//! `turnout env` keeps what an app needs on a stand. Some secrets are not the
//! app's to keep - a personal token, a key shared across projects - and live
//! in a password manager already. `--with sefy:NAME` takes them from there
//! for the one run, and nothing is copied into turnout's keyring. A variable
//! set `--from sefy:NAME` is that reference and nothing else: its value is
//! taken from there every time a command needs it ([`fetch_named`]).
//!
//! The only source is [sefy](https://github.com/lacodda/sefy), read through
//! its own command line (`sefy get`, `sefy run`): sefy unlocks its vault
//! the way it always does - its agent, or a question on the terminal - and
//! knows nothing of turnout. The `sefy:` in front names the source, so that
//! another one would be another word and not another flag.

use std::process::{Command, Stdio};

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::envset;

/// Names the sefy program when it is not on the PATH.
pub const SEFY_ENV: &str = "TURNOUT_SEFY";

/// The sefy program to run.
fn program() -> String {
    std::env::var(SEFY_ENV)
        .ok()
        .filter(|path| !path.trim().is_empty())
        .unwrap_or_else(|| "sefy".to_string())
}

/// Whether there is a sefy to ask, without asking it for anything.
pub fn is_there() -> bool {
    Command::new(program())
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

/// Why sefy could not be started, for `what` that needs it.
fn not_started(err: std::io::Error, what: &str) -> anyhow::Error {
    let program = program();
    match err.kind() {
        std::io::ErrorKind::NotFound => anyhow::anyhow!(
            "{what} needs sefy, and there is no `{program}` to run - install it (https://github.com/lacodda/sefy), or name the program in {SEFY_ENV}"
        ),
        _ => anyhow::Error::new(err).context(format!("cannot run `{program}`")),
    }
}

/// Where a value lives in sefy: `sefy:NAME`, or `sefy:NAME#FIELD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// The record, as sefy finds it: an id, a title, or text to search for.
    reference: String,
    /// A field other than the record's own secret.
    field: Option<String>,
}

impl Source {
    /// `None` for anything that is not a place in sefy.
    pub fn parse(text: &str) -> Option<Self> {
        let record = text.strip_prefix("sefy:")?;
        let (reference, field) = match record.rsplit_once('#') {
            Some((reference, field)) if !field.is_empty() => (reference, Some(field)),
            _ => (record, None),
        };
        (!reference.trim().is_empty()).then(|| Self {
            reference: reference.to_string(),
            field: field.map(str::to_string),
        })
    }

    /// The place as `sefy run --env NAME=...` takes it.
    fn place(&self) -> String {
        match &self.field {
            Some(field) => format!("{}#{field}", self.reference),
            None => self.reference.clone(),
        }
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sefy:{}", self.place())
    }
}

/// Whether sefy may ask for its master password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asking {
    /// In this terminal, when its vault is locked.
    Here,
    /// Not at all: a check nobody is expected to answer.
    Never,
}

/// Values already taken by this process, by their place: a deploy needs its
/// variables for the build and for the file on the stand, and a person types
/// the master password once.
static TAKEN: std::sync::Mutex<BTreeMap<String, String>> = std::sync::Mutex::new(BTreeMap::new());

/// Take the values of `wanted` from sefy, each by its variable's name, in the
/// order given.
///
/// All of them in one go: `sefy run` opens the vault once, settles every
/// reference before it starts anything, and hands the values to one process -
/// this same program, which prints them into our pipe ([`hand_over`]). A
/// `sefy get` for each would ask for the master password as many times.
pub fn fetch_named(wanted: &[(String, Source)], asking: Asking) -> Result<Vec<(String, String)>> {
    let taken = || TAKEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let missing: Vec<&(String, Source)> = {
        let taken = taken();
        wanted.iter().filter(|(_, source)| !taken.contains_key(&source.to_string())).collect()
    };
    if !missing.is_empty() {
        let asked = || missing.iter().map(|(name, source)| format!("{name} ({source})")).collect::<Vec<_>>().join(", ");
        let mut command = Command::new(program());
        command.arg("run");
        for (name, source) in &missing {
            command.arg("--env").arg(format!("{name}={}", source.place()));
        }
        let ourselves = std::env::current_exe().context("cannot tell which program this is")?;
        command.arg("--").arg(ourselves).arg(HAND_OVER);
        command.args(missing.iter().map(|(name, _)| name));
        command.stdout(Stdio::piped());
        match asking {
            Asking::Here => command.stdin(Stdio::inherit()).stderr(Stdio::inherit()),
            // With no stream of a terminal sefy refuses instead of asking.
            Asking::Never => command.stdin(Stdio::null()).stderr(Stdio::piped()),
        };
        let output = command.output().map_err(|err| not_started(err, &asked()))?;
        if !output.status.success() {
            let why = String::from_utf8_lossy(&output.stderr);
            let why = match why.trim() {
                "" => output.status.to_string(),
                why => why.to_string(),
            };
            bail!("sefy did not hand over {}: {why}", asked());
        }
        // What does not read is not quoted: it would be the secrets.
        let mut values: BTreeMap<String, String> =
            serde_json::from_slice(&output.stdout).map_err(|_| anyhow::anyhow!("sefy ran, and what came back is not the values of {}", asked()))?;
        for (name, source) in &missing {
            let value = values
                .remove(name)
                .ok_or_else(|| anyhow::anyhow!("sefy handed over no value for {name} ({source})"))?;
            taken().insert(source.to_string(), value);
        }
    }
    let taken = taken();
    Ok(wanted.iter().map(|(name, source)| (name.clone(), taken[&source.to_string()].clone())).collect())
}

/// The internal command `sefy run` starts for [`fetch_named`].
pub const HAND_OVER: &str = "hand-over";

/// Print the named variables of this process as JSON, into the pipe of the
/// turnout that asked sefy for them.
pub fn hand_over(names: &[String]) -> Result<()> {
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() {
        bail!("`turnout {HAND_OVER}` is what turnout runs under sefy to take a value - there is nothing in it for a terminal");
    }
    let values = names
        .iter()
        .map(|name| Ok((name, std::env::var(name).with_context(|| format!("no usable value in {name}"))?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    println!("{}", serde_json::to_string(&values)?);
    Ok(())
}

/// One `--with` as typed.
#[derive(Debug, PartialEq, Eq)]
pub struct With {
    /// The variable the value goes to; `None` reads the record as
    /// `NAME=value` lines, each its own variable.
    variable: Option<String>,
    source: Source,
}

impl With {
    /// `sefy:NAME`, `sefy:NAME#FIELD`, `VAR=sefy:NAME`, `VAR=sefy:NAME#FIELD`.
    pub fn parse(spec: &str) -> Result<Self> {
        let shape = || anyhow::anyhow!("--with takes `sefy:NAME` or `VAR=sefy:NAME[#FIELD]`, not '{spec}'");
        // The variable is what stands before a `=` that comes before the
        // source's own colon: a record's title may hold either character.
        let (variable, source) = match spec.split_once('=') {
            Some((variable, source)) if !variable.contains(':') => (Some(variable), source),
            _ => (None, spec),
        };
        if let Some(variable) = variable {
            envset::validate_name(variable)?;
        }
        Ok(Self {
            variable: variable.map(str::to_string),
            source: Source::parse(source).ok_or_else(shape)?,
        })
    }

    /// Ask sefy for the record and turn it into variables.
    pub fn fetch(&self) -> Result<Vec<(String, String)>> {
        let secret = self.get()?;
        match &self.variable {
            Some(variable) => Ok(vec![(variable.clone(), secret)]),
            None => self.lines(&secret),
        }
    }

    /// A record read whole: `NAME=value` lines.
    fn lines(&self, secret: &str) -> Result<Vec<(String, String)>> {
        let advice = || {
            format!(
                "{0} is not a record of NAME=value lines - name the variable its value goes to: `--with VAR={0}`",
                self.source
            )
        };
        // Why it does not parse is not said: the reason would quote a piece
        // of the secret.
        match envset::parse(secret) {
            Ok(pairs) if !pairs.is_empty() => Ok(pairs),
            _ => bail!("{}", advice()),
        }
    }

    /// The record's secret, as `sefy get --stdout` prints it.
    ///
    /// The terminal stays sefy's: when its vault is locked it asks for the
    /// master password there, and says there what it could not find.
    fn get(&self) -> Result<String> {
        let mut command = Command::new(program());
        command.args(["get", &self.source.reference, "--stdout"]);
        if let Some(field) = &self.source.field {
            command.args(["--field", field]);
        }
        let output = command
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit())
            .stdout(Stdio::piped())
            .output()
            .map_err(|err| not_started(err, &format!("--with {}", self.source)))?;
        if !output.status.success() {
            bail!("sefy did not hand over {} ({})", self.source, output.status);
        }
        let secret = String::from_utf8(output.stdout).map_err(|_| anyhow::anyhow!("{} is not text", self.source))?;
        // The line break is the print's, not the secret's.
        let secret = secret.strip_suffix('\n').unwrap_or(&secret);
        Ok(secret.strip_suffix('\r').unwrap_or(secret).to_string())
    }
}

/// Every `--with` of a command, in the order typed: a later one wins a name.
pub fn fetch_all(specs: &[String]) -> Result<Vec<(String, String)>> {
    // All read before any is asked for: a typo in the third must not cost
    // two unlocks of the vault first.
    let sources = specs.iter().map(|spec| With::parse(spec)).collect::<Result<Vec<_>>>()?;
    let mut pairs = Vec::new();
    for source in sources {
        pairs.extend(source.fetch()?);
    }
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(variable: Option<&str>, reference: &str, field: Option<&str>) -> With {
        With {
            variable: variable.map(str::to_string),
            source: Source {
                reference: reference.to_string(),
                field: field.map(str::to_string),
            },
        }
    }

    /// A place is written back as it was read, which is how the catalog and
    /// an export keep it.
    #[test]
    fn a_source_reads_back_as_it_was_typed() {
        for text in ["sefy:db", "sefy:db#login", "sefy:My App = dev#api key", "sefy:issue #", "sefy:C# notes#token"] {
            assert_eq!(Source::parse(text).unwrap().to_string(), text);
        }
        for bad in ["db#login", "sefy:", "sefy: ", "sefy:#login", "op:db", ""] {
            assert_eq!(Source::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_four_shapes_are_read() {
        assert_eq!(With::parse("sefy:myapp-dev").unwrap(), with(None, "myapp-dev", None));
        assert_eq!(With::parse("sefy:myapp#notes").unwrap(), with(None, "myapp", Some("notes")));
        assert_eq!(With::parse("GITHUB_TOKEN=sefy:github").unwrap(), with(Some("GITHUB_TOKEN"), "github", None));
        assert_eq!(With::parse("DB_USER=sefy:db#login").unwrap(), with(Some("DB_USER"), "db", Some("login")));
        // A title is free text: spaces, an equals sign, a hash with nothing
        // after it.
        assert_eq!(With::parse("sefy:My App = dev").unwrap(), with(None, "My App = dev", None));
        assert_eq!(With::parse("TOKEN=sefy:issue #").unwrap(), with(Some("TOKEN"), "issue #", None));
    }

    #[test]
    fn anything_else_is_refused_with_the_shape() {
        for bad in ["github", "vault:github", "sefy:", "TOKEN=github", "TOKEN=sefy:", "=sefy:x"] {
            assert!(With::parse(bad).is_err(), "{bad}");
        }
        let err = With::parse("op:github").unwrap_err().to_string();
        assert!(err.contains("sefy:NAME"), "{err}");
        let err = With::parse("MY-VAR=sefy:github").unwrap_err().to_string();
        assert!(err.contains("MY-VAR"), "{err}");
    }

    /// A record without a variable is its lines; one that is a bare secret
    /// says how to give it a name.
    #[test]
    fn a_record_read_whole_is_its_lines() {
        let source = With::parse("sefy:myapp-dev").unwrap();
        assert_eq!(
            source.lines("# the dev stand\nDATABASE_URL=postgres://dev\nAPI_KEY='k $1'\n").unwrap(),
            [
                ("DATABASE_URL".to_string(), "postgres://dev".to_string()),
                ("API_KEY".to_string(), "k $1".to_string())
            ]
        );
        for bare in ["hunter2 with spaces", "", "# only a comment", "hunter-2=x"] {
            let err = format!("{:#}", source.lines(bare).unwrap_err());
            assert!(err.contains("--with VAR=sefy:myapp-dev"), "{bare:?}: {err}");
            assert!(!err.contains("hunter"), "the refusal quotes the secret: {err}");
        }
    }
}
