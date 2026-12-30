//! Quiet check for a newer release, and the hint that follows it.
//!
//! The rules this follows, in the order they matter:
//!
//! 1. **Never delay a command.** The network call happens in a detached
//!    background process (`turnout check-update`, hidden); the foreground only
//!    ever reads a cached file. A hint therefore describes what the *previous*
//!    run found, which is the price of never making the user wait.
//! 2. **Never fail a command.** Every step here is best-effort: no data
//!    directory, no network, garbage in the cache - all of it degrades to
//!    "say nothing", exactly like [`crate::journal`].
//! 3. **Never nag.** At most once a day, only on a terminal, and only when
//!    there is something newer to report.
//!
//! The tag comes from the `/releases/latest` redirect on github.com, not from
//! `api.github.com`: unauthenticated API calls are capped at 60 per hour per
//! IP address, so behind shared NAT the check would fail for everyone at once.
//! That is the same trap the installers hit in v0.4.1. The alpha channel keeps
//! to it: which early build is out is said by `channels.json`, a file on the
//! page of the latest stable release, one address for as long as there is one.

use std::io::IsTerminal;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::paths;

/// Set to `0`/`false`/`no`/`off` to silence the check entirely.
pub const ENV_DISABLE: &str = "TURNOUT_UPDATE_CHECK";
/// Where the redirect is followed from, and what the list of channels is
/// below; overridden by tests.
pub const ENV_URL: &str = "TURNOUT_UPDATE_URL";

pub(crate) const CACHE_FILE: &str = "update-check.json";
const LATEST_URL: &str = "https://github.com/lacodda/turnout/releases/latest";
/// The list of channels, below the page of the latest release.
const CHANNELS: &str = "download/channels.json";
/// Where the channel chosen on this machine is kept.
const CHANNEL_FILE: &str = "updates.json";
/// One check a day: new releases are rarer than commands.
const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// The background process is not worth a long wait; it will try again tomorrow.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Which of turnout's lines this machine is given updates from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Channel {
    /// Finished releases
    #[default]
    Stable,
    /// Early builds of the next major version as well, whichever is newer
    Alpha,
}

impl Channel {
    pub fn word(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Alpha => "alpha",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Chosen {
    channel: Channel,
}

/// The channel this machine follows: the one chosen here, and where nobody
/// chose, the one this very build came from.
pub fn followed() -> Channel {
    let chosen = paths::data_dir().ok().and_then(|dir| std::fs::read_to_string(dir.join(CHANNEL_FILE)).ok());
    channel_of(chosen.as_deref(), current_version())
}

fn channel_of(chosen: Option<&str>, current: &str) -> Channel {
    let by_build = if is_early(current) { Channel::Alpha } else { Channel::Stable };
    chosen
        .and_then(|text| serde_json::from_str::<Chosen>(text).ok())
        .map_or(by_build, |chosen| chosen.channel)
}

/// Follow `channel` from now on. Works before `turnout setup` too: the file
/// says nothing about the catalogs, and makes nobody think they are there.
pub fn follow(channel: Channel) -> Result<()> {
    let dir = paths::data_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = dir.join(CHANNEL_FILE);
    std::fs::write(&path, serde_json::to_string_pretty(&Chosen { channel })?).with_context(|| format!("cannot write {}", path.display()))
}

/// What the last check found. `checked_at` is written even when the lookup
/// failed, so a machine that is offline retries tomorrow rather than on every
/// single command.
#[derive(Serialize, Deserialize, Default)]
pub struct Cache {
    /// Unix seconds of the last attempt, successful or not.
    pub checked_at: u64,
    /// Latest version seen upstream, without the `v` prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// The channel it is the latest of.
    #[serde(default)]
    pub channel: Channel,
}

impl Cache {
    /// The cache as far as it answers for `channel`: what was found on the
    /// other one is not news here, and it is time to look again.
    fn answering(self, channel: Channel) -> Self {
        if self.channel == channel { self } else { Self { channel, ..Self::default() } }
    }
}

/// Print the hint, then refresh the cache in the background if it is stale.
///
/// Called once, after a command has done its work and printed its own output:
/// the notice belongs at the bottom, and a command that failed should not be
/// crowned with unrelated news.
pub fn hint_and_refresh() {
    if !enabled() {
        return;
    }
    let cache = load().unwrap_or_default().answering(followed());
    // Only on a terminal: piped output is usually being parsed by something.
    if let Some(hint) = hint_for(&cache, current_version(), std::io::stderr().is_terminal()) {
        eprint!("{hint}");
    }
    if is_stale(&cache) {
        spawn_background_check();
    }
}

/// The notice to print, or `None` to stay quiet.
///
/// Split out from the printing so every reason for silence is testable
/// without a terminal: no cached version, nothing newer, or output that is
/// being piped somewhere.
fn hint_for(cache: &Cache, current: &str, is_terminal: bool) -> Option<String> {
    if !is_terminal {
        return None;
    }
    let latest = cache.latest.as_deref()?;
    wanted(cache.channel, latest, current).then(|| format!("\nturnout {latest} is available (you have {current}).\n  Update with `turnout self-update`\n"))
}

/// Look up the latest version `channel` gives, waiting for the answer.
///
/// The background check deliberately never blocks and swallows failures;
/// `self-update` is the opposite case - the user asked for it and is owed the
/// reason when it does not work.
pub fn fetch_latest_version(channel: Channel) -> Result<String> {
    let url = std::env::var(ENV_URL).unwrap_or_else(|_| LATEST_URL.to_string());
    match channel {
        Channel::Stable => {
            let location = redirect_target(&url)?;
            let tag = location.rsplit('/').next().unwrap_or_default();
            parse_tag(tag).with_context(|| format!("{location} does not look like a release tag"))
        }
        Channel::Alpha => {
            let url = format!("{url}/{CHANNELS}");
            let list = channel_list(&url)?;
            newest_alpha(&list).with_context(|| format!("{url} names no version"))
        }
    }
}

/// Whether to go over to `candidate`, the newest `channel` gives: it is newer,
/// or this is an early build on a machine that went back to the stable
/// channel, whose newest has the lower number.
pub fn wanted(channel: Channel, candidate: &str, current: &str) -> bool {
    is_newer(candidate, current) || (channel == Channel::Stable && is_early(current) && parse(candidate).is_some())
}

/// Perform the lookup and write the cache. This is the body of the hidden
/// `check-update` command the background process runs.
pub fn check_now() -> Result<()> {
    let channel = followed();
    let latest = fetch_latest_version(channel).ok();
    // The timestamp is recorded either way - see [`Cache::checked_at`].
    let cache = Cache {
        checked_at: now_secs(),
        latest: latest.or_else(|| load().ok().and_then(|cache| cache.answering(channel).latest)),
        channel,
    };
    save(&cache)
}

/// Whether the check is switched on. Off when explicitly disabled, and off in
/// CI, where nobody reads the hint and every run is a fresh machine.
fn enabled() -> bool {
    if std::env::var_os("CI").is_some() {
        return false;
    }
    match std::env::var(ENV_DISABLE) {
        Ok(value) => !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        Err(_) => true,
    }
}

fn is_stale(cache: &Cache) -> bool {
    now_secs().saturating_sub(cache.checked_at) >= INTERVAL.as_secs()
}

/// Re-run ourselves detached so the current command can exit immediately.
///
/// Failure is silent and harmless: the cache simply stays stale and the next
/// command tries again.
fn spawn_background_check() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut command = std::process::Command::new(exe);
    command
        .arg("check-update")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        // Without this the child flashes a console window on every check.
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    crate::utils::stop_inheriting_stdio();
    let _ = command.spawn();
}

/// The version the alpha channel offers, out of the list of channels. Before
/// the first early build, and once the version it led to is out, that is the
/// stable one.
fn newest_alpha(list: &str) -> Option<String> {
    let list: serde_json::Value = serde_json::from_str(list).ok()?;
    let version = |channel: &str| list["channels"][channel]["version"].as_str().and_then(parse);
    version("alpha").max(version("stable")).map(|version| version.to_string())
}

/// The list of channels: GitHub answers with where the file is, and that with
/// the file.
fn channel_list(url: &str) -> Result<String> {
    crate::utils::run_blocking(async {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(concat!("turnout/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let response = client.get(url).send().await.context("cannot reach github.com")?;
        if !response.status().is_success() {
            bail!("{url} returned {}", response.status());
        }
        response.text().await.context("the answer was interrupted")
    })
}

/// Ask for `/releases/latest` without following the redirect and read the tag
/// out of the `Location` header.
fn redirect_target(url: &str) -> Result<String> {
    crate::utils::run_blocking(async {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .user_agent(concat!("turnout/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let response = client.get(url).send().await.context("cannot reach github.com")?;
        let Some(location) = response.headers().get(reqwest::header::LOCATION) else {
            bail!("no Location header on {url}");
        };
        Ok(location.to_str().context("Location is not valid text")?.to_string())
    })
}

/// `v0.4.1` -> `0.4.1`; anything that is not a version tag is rejected so a
/// redirect to a login page never becomes a "new version".
fn parse_tag(tag: &str) -> Option<String> {
    parse(tag.strip_prefix('v')?).map(|version| version.to_string())
}

fn parse(version: &str) -> Option<Version> {
    Version::parse(version).ok()
}

fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Whether `candidate` comes after `current`: `2.0.0` after `2.0.0-alpha.10`,
/// that after `2.0.0-alpha.9`, and all of them after every `1.x`.
fn is_newer(candidate: &str, current: &str) -> bool {
    parse(candidate).zip(parse(current)).is_some_and(|(candidate, current)| candidate > current)
}

/// Whether `version` is an early build: `2.0.0-alpha.3`.
fn is_early(version: &str) -> bool {
    parse(version).is_some_and(|version| !version.pre.is_empty())
}

fn cache_path() -> Result<std::path::PathBuf> {
    Ok(paths::data_dir()?.join(CACHE_FILE))
}

fn load() -> Result<Cache> {
    let text = std::fs::read_to_string(cache_path()?)?;
    Ok(serde_json::from_str(&text)?)
}

fn save(cache: &Cache) -> Result<()> {
    let dir = paths::data_dir()?;
    // No data directory means turnout is not set up yet; nothing to cache.
    if !dir.is_dir() {
        return Ok(());
    }
    let path = dir.join(CACHE_FILE);
    let tmp = dir.join(format!("{CACHE_FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_string_pretty(cache)?).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_become_versions() {
        assert_eq!(parse_tag("v0.4.1").as_deref(), Some("0.4.1"));
        assert_eq!(parse_tag("v1.0.0-rc.1").as_deref(), Some("1.0.0-rc.1"));
    }

    /// A redirect that does not end in a version tag must not be mistaken for
    /// a release - that is how a login or error page becomes a fake update.
    #[test]
    fn non_tags_are_rejected() {
        assert_eq!(parse_tag("login"), None);
        assert_eq!(parse_tag("v0.4"), None);
        assert_eq!(parse_tag("0.4.1"), None);
        assert_eq!(parse_tag("vNEXT.0.0"), None);
        assert_eq!(parse_tag(""), None);
    }

    #[test]
    fn newer_versions_win() {
        assert!(is_newer("0.5.0", "0.4.1"));
        assert!(is_newer("0.4.2", "0.4.1"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.4.1", "0.4.1"));
        assert!(!is_newer("0.4.0", "0.4.1"));
    }

    /// Numbers are compared as numbers; a string comparison would rank 0.10.0
    /// below 0.9.0 and go quiet exactly when an update matters.
    #[test]
    fn versions_compare_numerically() {
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("0.4.10", "0.4.9"));
    }

    /// Early builds stand between two majors, in their own order - by number,
    /// so the tenth is after the ninth.
    #[test]
    fn early_builds_stand_between_two_majors() {
        let order = ["1.99.0", "2.0.0-alpha.1", "2.0.0-alpha.9", "2.0.0-alpha.10", "2.0.0", "2.0.1"];
        for pair in order.windows(2) {
            assert!(is_newer(pair[1], pair[0]), "{pair:?}");
            assert!(!is_newer(pair[0], pair[1]), "{pair:?}");
        }
    }

    /// The list furca puts on the page of the latest stable release. The alpha
    /// channel gives the newest of both lines, whichever of them it is.
    #[test]
    fn the_alpha_channel_gives_the_newest_of_both_lines() {
        let list = |stable: Option<&str>, alpha: Option<&str>| {
            let entry = |version: &str| serde_json::json!({ "version": version, "tag": format!("v{version}") });
            let mut channels = serde_json::Map::new();
            channels.extend(stable.map(|version| ("stable".to_string(), entry(version))));
            channels.extend(alpha.map(|version| ("alpha".to_string(), entry(version))));
            serde_json::json!({ "format": 1, "project": "turnout", "channels": channels }).to_string()
        };
        assert_eq!(newest_alpha(&list(Some("1.9.0"), Some("2.0.0-alpha.3"))).as_deref(), Some("2.0.0-alpha.3"));
        assert_eq!(newest_alpha(&list(Some("2.0.0"), Some("2.0.0-alpha.9"))).as_deref(), Some("2.0.0"));
        assert_eq!(newest_alpha(&list(Some("1.9.0"), None)).as_deref(), Some("1.9.0"));
        assert_eq!(newest_alpha(&list(None, None)), None);
        assert_eq!(newest_alpha("<html>Not Found</html>"), None);
    }

    /// Only whoever asked for early builds hears of one, and an early build
    /// goes on with them unless it was told otherwise.
    #[test]
    fn a_machine_follows_what_was_chosen_on_it() {
        assert_eq!(channel_of(None, "1.9.0"), Channel::Stable);
        assert_eq!(channel_of(None, "2.0.0-alpha.1"), Channel::Alpha);
        assert_eq!(channel_of(Some(r#"{"channel":"alpha"}"#), "1.9.0"), Channel::Alpha);
        assert_eq!(channel_of(Some(r#"{"channel":"stable"}"#), "2.0.0-alpha.1"), Channel::Stable);
        assert_eq!(channel_of(Some("not json"), "1.9.0"), Channel::Stable);
    }

    /// Going back to the stable channel means going back to its newest, which
    /// has the lower number; on the stable line a lower number is never news.
    #[test]
    fn leaving_the_alpha_leads_back_to_the_stable_release() {
        assert!(wanted(Channel::Stable, "1.9.0", "2.0.0-alpha.3"));
        assert!(!wanted(Channel::Alpha, "1.9.0", "2.0.0-alpha.3"));
        assert!(!wanted(Channel::Stable, "1.8.0", "1.9.0"));
        assert!(!wanted(Channel::Stable, "garbage", "2.0.0-alpha.3"));
    }

    /// What the daily check found on one channel is not said on the other.
    #[test]
    fn the_cache_answers_only_for_its_channel() {
        let found = Cache {
            channel: Channel::Alpha,
            ..cache_with("2.0.0-alpha.1")
        };
        assert!(hint_for(&found, "1.9.0", true).is_some());
        let found = found.answering(Channel::Stable);
        assert!(hint_for(&found, "1.9.0", true).is_none());
        assert!(is_stale(&found), "the other channel was never asked");
        // A cache from before there were channels is the stable one's.
        let old: Cache = serde_json::from_str(r#"{"checked_at":5,"latest":"1.9.1"}"#).unwrap();
        assert_eq!(old.answering(Channel::Stable).latest.as_deref(), Some("1.9.1"));
    }

    /// Garbage on either side means "say nothing" rather than a wrong hint.
    #[test]
    fn unparsable_versions_never_announce() {
        assert!(!is_newer("next", "0.4.1"));
        assert!(!is_newer("0.5.0", "unknown"));
        assert!(!is_newer("0.5.0.1", "0.4.1"));
    }

    fn cache_with(latest: &str) -> Cache {
        Cache {
            checked_at: now_secs(),
            latest: Some(latest.to_string()),
            channel: Channel::Stable,
        }
    }

    #[test]
    fn a_newer_release_is_announced() {
        let hint = hint_for(&cache_with("0.5.0"), "0.4.1", true).expect("hint");
        assert!(hint.contains("0.5.0 is available"), "{hint}");
        assert!(hint.contains("you have 0.4.1"), "{hint}");
    }

    /// Piped output is usually being read by a script or another tool, and a
    /// version notice in the middle of it is noise at best.
    #[test]
    fn piped_output_stays_clean() {
        assert!(hint_for(&cache_with("0.5.0"), "0.4.1", false).is_none());
    }

    #[test]
    fn nothing_to_report_stays_quiet() {
        assert!(hint_for(&cache_with("0.4.1"), "0.4.1", true).is_none());
        assert!(hint_for(&cache_with("0.4.0"), "0.4.1", true).is_none());
        // Never checked yet: no version cached, nothing to say.
        assert!(hint_for(&Cache::default(), "0.4.1", true).is_none());
    }

    #[test]
    fn staleness_follows_the_interval() {
        let fresh = Cache {
            checked_at: now_secs(),
            ..Cache::default()
        };
        assert!(!is_stale(&fresh));
        let old = Cache {
            checked_at: now_secs() - INTERVAL.as_secs() - 1,
            ..Cache::default()
        };
        assert!(is_stale(&old));
        // A cache that was never written must trigger the first check.
        assert!(is_stale(&Cache::default()));
    }
}
