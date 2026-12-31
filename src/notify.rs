//! Desktop notifications: how a job nobody is watching says how it went.
//!
//! A job in a terminal speaks there. A job in the background has no terminal,
//! and until v0.21 its result waited in `ps` for somebody to think of looking.
//! Now it says so once, on the desktop - the server is up, the build finished,
//! the deploy went out, or it failed and here is its output.
//!
//! A toast is only worth its interruption if it leads somewhere, so every one
//! carries a place to open: the page the server answers on, the stand a deploy
//! went to, the log a failure left. How far a click can go differs by
//! platform, and the docs keep an honest table of it. How a toast is shown is
//! the line's own crate, `lacodda-toast`; what it says and where it leads is
//! here, and so is the one thing a click asks of this process: on Linux it
//! comes back to whoever showed the toast, so a supervisor stays around for a
//! while after its job ended, to answer it ([`settle`]).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
pub use lacodda_toast::{Button, Toast};
use lacodda_toast::{Press, Sender, Shown, Stay};

use crate::progress::human_duration;

/// Sends toasts to a file instead of the desktop: one JSON object per line.
///
/// For tests. A test run must not pop real toasts on the developer's desktop,
/// and a CI runner has no desktop to pop them on - yet which toast a job sends
/// and where it leads is exactly the behaviour under test. Undocumented in the
/// CLI, like `TURNOUT_CONSOLE`.
pub const SINK_ENV: &str = "TURNOUT_TOASTS";

/// Who the toasts come from, as the system files them. The person's settings
/// for turnout's notifications are kept under it, so it does not change.
const SENDER_ID: &str = "lacodda.turnout";

/// How long a supervisor stays after its job, to answer a click.
///
/// Long enough for somebody who stepped away for a coffee, bounded so a
/// notification nobody touches does not keep a process around for a day.
const LINGER: Duration = Duration::from_secs(15 * 60);

/// The toasts of this process a click may still come back from.
static WAITING: Mutex<Vec<Shown>> = Mutex::new(Vec::new());

/// Show a toast - on the desktop, or in the file [`SINK_ENV`] names.
pub fn show(toast: &Toast) -> Result<()> {
    let sink = std::env::var_os(SINK_ENV).filter(|path| !path.is_empty()).map(PathBuf::from);
    let mut sender = Sender::new(SENDER_ID, "turnout");
    sender = match sink {
        Some(path) => sender.record_to(Some(path)),
        None => match icon() {
            Some(path) => sender.icon(path),
            None => sender,
        },
    };
    let clicked = toast.clone();
    let shown = sender.show(toast, move |press| {
        if let Some(address) = leads_to(&clicked, press) {
            let _ = crate::front::open_in_browser(address);
        }
    })?;
    let unsigned = shown.unsigned.clone();
    if shown.waiting() {
        WAITING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(shown);
    }
    match unsigned {
        Some(reason) => bail!("the notification went out without turnout's name and icon: {reason}"),
        None => Ok(()),
    }
}

/// The address a press opens.
fn leads_to(toast: &Toast, press: Press) -> Option<&str> {
    match press {
        Press::Body => toast.open.as_deref(),
        Press::Button(index) => toast.buttons.get(index)?.open.as_deref(),
    }
}

/// Stay until the toasts this process showed no longer need it, within bounds.
///
/// Only Linux has anything to wait for: there the click comes back to this
/// process over D-Bus, and a process that has exited cannot open anything.
pub fn settle() {
    let deadline = Instant::now() + LINGER;
    loop {
        let waiting = WAITING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().any(Shown::waiting);
        if !waiting || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

// --- what a job says -----------------------------------------------------------

/// Where a job's toast can lead: its log, its project folder.
pub struct Places<'a> {
    /// The log to open - for a failure, the copy kept aside.
    pub log: Option<&'a Path>,
    pub dir: &'a Path,
}

impl Places<'_> {
    fn log_url(&self) -> Option<String> {
        self.log.map(file_url)
    }

    fn log_button(&self) -> Option<Button> {
        self.log_url().map(|url| button("Show log", url))
    }

    fn folder_button(&self) -> Button {
        button("Show folder", file_url(self.dir))
    }
}

/// What the toasts call a job: `myapp` for its dev server, `myapp build` for
/// the rest - the same words `ps` uses, minus the `dev` nobody says.
fn subject(app: &str, command: &str) -> String {
    if command == "dev" { app.to_string() } else { format!("{app} {command}") }
}

/// A server came up.
pub fn ready(app: &str, command: &str, address: Option<&str>, elapsed: Duration, places: &Places<'_>) -> Toast {
    let started = format!("started in {}", human_duration(elapsed));
    let mut buttons = Vec::new();
    let (body, open) = match address {
        Some(url) => {
            buttons.push(button("Open in browser", url));
            (format!("{url} - {started}"), Some(url.to_string()))
        }
        None => (started, places.log_url()),
    };
    buttons.extend(places.log_button());
    Toast {
        title: format!("{} is ready", subject(app, command)),
        body,
        note: None,
        open,
        buttons,
        stay: Stay::Short,
        ..Toast::default()
    }
}

/// An app, and where it answers when that is known.
pub type Addressed = (String, Option<String>);

/// All `turnout up NAME` started answers: the apps, each with its address.
/// A click opens the first; the others have a button, as many as fit.
pub fn up(name: &str, apps: &[Addressed], elapsed: Duration) -> Toast {
    let names: Vec<&str> = apps.iter().map(|(app, _)| app.as_str()).collect();
    let body = match apps {
        [(_, Some(address))] => format!("{address} - in {}", human_duration(elapsed)),
        _ => format!("{} - in {}", names.join(", "), human_duration(elapsed)),
    };
    Toast {
        title: format!("{name} is up"),
        body,
        note: None,
        open: apps.iter().find_map(|(_, address)| address.clone()),
        buttons: apps
            .iter()
            .filter_map(|(app, address)| Some(button(&format!("Open {app}"), address.clone()?)))
            .take(UP_BUTTONS)
            .collect(),
        stay: Stay::Short,
        ..Toast::default()
    }
}

/// How many apps of a group get a button: Windows draws five at most, and
/// past three their names are cut.
const UP_BUTTONS: usize = 3;

/// A job ended well. `link` is where its result can be seen, when it has one:
/// the stand a deploy went to.
pub fn finished(app: &str, command: &str, elapsed: Duration, link: Option<&str>, places: &Places<'_>) -> Toast {
    let took = format!("in {}", human_duration(elapsed));
    let title = if command == "deploy" {
        format!("{app} deployed")
    } else {
        format!("{} finished", subject(app, command))
    };
    match link {
        Some(url) => Toast {
            title,
            body: format!("{url} - {took}"),
            note: None,
            open: Some(url.to_string()),
            buttons: [Some(button("Open in browser", url)), places.log_button()].into_iter().flatten().collect(),
            stay: Stay::Short,
            ..Toast::default()
        },
        None => Toast {
            title,
            body: took,
            note: None,
            open: places.log_url(),
            buttons: places.log_button().into_iter().chain([places.folder_button()]).collect(),
            stay: Stay::Short,
            ..Toast::default()
        },
    }
}

/// A server that had come up ended by itself, cleanly. The news is that it no
/// longer answers; `span` is how long it did.
pub fn stopped(app: &str, command: &str, span: &str, places: &Places<'_>) -> Toast {
    Toast {
        title: format!("{} stopped", subject(app, command)),
        body: format!("after {span}"),
        note: None,
        open: places.log_url(),
        buttons: places.log_button().into_iter().collect(),
        stay: Stay::Short,
        ..Toast::default()
    }
}

/// A job failed - to start, or by its own exit code.
///
/// The body is the line most likely to say why; the note says how it ended and
/// names the command that shows the rest, because on macOS the toast cannot be
/// clicked and the command is the way to the log.
pub fn failed(app: &str, command: &str, how: &str, reason: Option<&str>, places: &Places<'_>) -> Toast {
    let logs = format!("turnout logs {app} {command} --failed");
    Toast {
        title: format!("{} failed", subject(app, command)),
        body: reason.map_or_else(|| how.to_string(), str::to_string),
        note: Some(format!("{how} - {logs}")),
        open: places.log_url(),
        buttons: places.log_button().into_iter().chain([places.folder_button()]).collect(),
        stay: Stay::Long,
        ..Toast::default()
    }
}

/// A deploy a watch made did not go through - the build failed, the stand
/// refused, the check did not pass. The watch goes on, and deploys the next
/// change; `log` is the watch's own.
pub fn watch_failed(app: &str, server: &str, reason: &str, log: Option<&Path>) -> Toast {
    Toast {
        title: format!("{app} was not deployed to {server}"),
        body: cut(reason, REASON_CHARS),
        note: Some(format!("the watch goes on - turnout logs {app} watch")),
        open: log.map(file_url),
        buttons: log.map(|log| button("Show log", file_url(log))).into_iter().collect(),
        stay: Stay::Long,
        ..Toast::default()
    }
}

/// The stand refused the session the gateway holds for an app. `login` is
/// where the app answers, so the click lands on its login page.
pub fn session_expired(app: &str, server: &str, login: &str) -> Toast {
    Toast {
        title: format!("{app}: the {server} session expired"),
        body: "The stand refused the gateway's cookies. Log in again, or hand the gateway a cookie from the browser.".to_string(),
        note: Some(format!("turnout cookie set {app}")),
        open: Some(login.to_string()),
        buttons: vec![button("Log in", login)],
        stay: Stay::Long,
        ..Toast::default()
    }
}

/// A stand behind the gateway answers 502, 503 or 504 - or nothing. `url` is
/// the stand itself.
pub fn stand_down(server: &str, status: Option<u16>, app: &str, url: &str) -> Toast {
    Toast {
        title: match status {
            Some(status) => format!("{server} answers {status}"),
            None => format!("{server} does not answer"),
        },
        body: format!("{app}'s requests fail at the stand, not in the app."),
        note: Some("turnout status".to_string()),
        open: Some(url.to_string()),
        buttons: vec![button("Open the stand", url)],
        stay: Stay::Long,
        ..Toast::default()
    }
}

/// A tunnel lost its SSH connection and cannot get it back yet. Its clients
/// see their connections refused; the tunnel keeps trying by itself.
pub fn tunnel_down(route: &crate::tunnel::Route, reason: &str, log: Option<&Path>) -> Toast {
    Toast {
        title: format!("Tunnel {} is down", route.name),
        body: format!("{} - {}", route.describe(), cut(reason, REASON_CHARS)),
        note: Some("turnout keeps trying - turnout tunnel list".to_string()),
        open: log.map(file_url),
        buttons: log.map(|log| button("Show log", file_url(log))).into_iter().collect(),
        stay: Stay::Long,
        ..Toast::default()
    }
}

/// How long a toast line may run before it is cut.
const REASON_CHARS: usize = 160;

/// The line of a failed job's output most likely to say why it failed.
///
/// The last line that mentions an error, else the last line with anything on
/// it - leaving out what the package manager adds around a failed script.
/// Compilers and test runners put their verdict last, and a toast has room for
/// one line; the log keeps the rest.
pub fn reason(tail: &[String]) -> Option<String> {
    let lines: Vec<String> = tail
        .iter()
        .map(|line| crate::job::strip_ansi(line).trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    let own: Vec<&String> = lines.iter().filter(|line| !is_wrapper(line)).collect();
    let line = own
        .iter()
        .rev()
        .find(|line| line.to_ascii_lowercase().contains("error"))
        .or_else(|| own.last())
        .copied()
        .or_else(|| lines.last())?;
    Some(cut(line, REASON_CHARS))
}

/// Whether a line is the package manager speaking about the script it ran:
/// the exit code, the script's name, where its own log went. True, and never
/// the reason - but npm since v10 starts every such line with `npm error`,
/// which would otherwise outbid the compiler's own error above it.
fn is_wrapper(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "npm err",
        "npm warn",
        "elifecycle",
        "error command failed",
        "info visit",
        "yarn run v",
        "done in",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn cut(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(chars.saturating_sub(3)).collect();
    format!("{}...", kept.trim_end())
}

/// A local path as a `file:` URL that an opener takes back to the same path.
///
/// Percent-encoded byte by byte outside the characters a path segment keeps
/// as they are: a log's name carries the `%` of an escaped command
/// (`myapp.test%3Ae2e.log`), and a home directory can hold spaces and
/// non-ASCII letters. Unencoded, the first would be decoded into a different
/// name and the others would make no URL at all.
pub fn file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    // The verbatim prefix canonicalization leaves on Windows paths names the
    // same file, and no opener understands it inside a URL.
    let raw = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|share| format!(r"\\{share}"))
        .unwrap_or_else(|| raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string());
    let text = raw.replace('\\', "/");
    let mut url = String::from("file:");
    if text.starts_with("//") {
        // A UNC share: the server is the URL's host.
    } else if text.starts_with('/') {
        url.push_str("//");
    } else {
        url.push_str("///");
    }
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The icon a toast shows turnout under, written out of the binary.
///
/// A notification takes an image by path, so the tile compiled into turnout is
/// put in the data directory the first time a toast needs it - and again
/// whenever the embedded one changed, which is what a self-update does. Any
/// failure costs the icon and nothing else. macOS shows none.
fn icon() -> Option<PathBuf> {
    const ICON: &[u8] = include_bytes!("../assets/toast-icon.png");
    if cfg!(target_os = "macos") {
        return None;
    }
    let path = crate::paths::data_dir().ok()?.join("toast-icon.png");
    lacodda_toast::put_icon(&path, ICON).ok()?;
    Some(path)
}

/// A button, and the address it opens.
fn button(label: &str, open: impl Into<String>) -> Button {
    Button::new(label).open(open)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(log: Option<&Path>) -> Places<'_> {
        Places {
            log,
            dir: Path::new("/work/myapp"),
        }
    }

    /// A path survives the trip into a URL and back: the `%` of an escaped
    /// command, a space and a non-ASCII home directory all come out encoded,
    /// and a Windows drive keeps its colon.
    #[test]
    fn a_path_becomes_a_url_an_opener_reads_back() {
        assert_eq!(
            file_url(Path::new("/home/me/.local/share/lacodda/turnout/logs/myapp.test%3Ae2e.log")),
            "file:///home/me/.local/share/lacodda/turnout/logs/myapp.test%253Ae2e.log"
        );
        assert_eq!(
            file_url(Path::new(r"C:\Users\Анна Ли\x.log")),
            "file:///C:/Users/%D0%90%D0%BD%D0%BD%D0%B0%20%D0%9B%D0%B8/x.log"
        );
        assert_eq!(file_url(Path::new(r"\\?\C:\work\myapp")), "file:///C:/work/myapp");
        assert_eq!(file_url(Path::new(r"\\?\UNC\server\share\app")), "file://server/share/app");
        assert_eq!(file_url(Path::new("/tmp/a#b?c")), "file:///tmp/a%23b%3Fc");
    }

    /// A server's toast leads to the server; without an address, to its log.
    #[test]
    fn a_ready_toast_leads_to_the_server() {
        let log = PathBuf::from("/logs/myapp.dev.log");
        let toast = ready("myapp", "dev", Some("http://myapp.localhost"), Duration::from_millis(800), &places(Some(&log)));
        assert_eq!(toast.title, "myapp is ready");
        assert_eq!(toast.body, "http://myapp.localhost - started in 0.8s");
        assert_eq!(toast.open.as_deref(), Some("http://myapp.localhost"));
        assert_eq!(toast.buttons[0], button("Open in browser", "http://myapp.localhost"));
        assert_eq!(toast.buttons[1], button("Show log", "file:///logs/myapp.dev.log"));
        assert_eq!(toast.stay, Stay::Short);

        let quiet = ready("myapp", "storybook", None, Duration::from_secs(3), &places(Some(&log)));
        assert_eq!(quiet.title, "myapp storybook is ready");
        assert_eq!(quiet.open.as_deref(), Some("file:///logs/myapp.dev.log"));
    }

    /// A deploy leads to the stand it went to; anything else to what it said.
    #[test]
    fn a_finished_toast_leads_to_the_result() {
        let log = PathBuf::from("/logs/myapp.deploy.log");
        let deployed = finished(
            "myapp",
            "deploy",
            Duration::from_secs(34),
            Some("https://staging.example.com"),
            &places(Some(&log)),
        );
        assert_eq!(deployed.title, "myapp deployed");
        assert_eq!(deployed.body, "https://staging.example.com - in 34s");
        assert_eq!(deployed.open.as_deref(), Some("https://staging.example.com"));

        let built = finished("myapp", "build", Duration::from_secs(72), None, &places(Some(&log)));
        assert_eq!(built.title, "myapp build finished");
        assert_eq!(built.body, "in 1m 12s");
        assert_eq!(built.open.as_deref(), Some("file:///logs/myapp.deploy.log"));
        assert_eq!(built.buttons.last().unwrap(), &button("Show folder", "file:///work/myapp"));
    }

    /// A failure says why in one line, how it ended, and the command that
    /// shows the rest - and opens the log that was kept aside.
    #[test]
    fn a_failure_toast_says_why_and_where() {
        let kept = PathBuf::from("/logs/failed/myapp.build.log");
        let toast = failed("myapp", "build", "exit 2 after 34s", Some("error TS2322: nope"), &places(Some(&kept)));
        assert_eq!(toast.title, "myapp build failed");
        assert_eq!(toast.body, "error TS2322: nope");
        assert_eq!(toast.note.as_deref(), Some("exit 2 after 34s - turnout logs myapp build --failed"));
        assert_eq!(toast.open.as_deref(), Some("file:///logs/failed/myapp.build.log"));
        assert_eq!(toast.stay, Stay::Long);
        // Nothing to quote: the ending is the message.
        assert_eq!(failed("myapp", "dev", "exit 1 after 2s", None, &places(None)).body, "exit 1 after 2s");
    }

    /// The reason is the last line that names an error, not merely the last
    /// line - and not the package manager's closing words about the script,
    /// which every failure through npm, yarn or pnpm ends with.
    #[test]
    fn the_reason_is_the_last_line_that_names_an_error() {
        let tail = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect::<Vec<_>>();
        let compiler = "src/main.ts(3,7): \x1b[31merror\x1b[0m TS2322: Type 'string' is not assignable";
        let expected = Some("src/main.ts(3,7): error TS2322: Type 'string' is not assignable".to_string());
        // npm 10 and later.
        assert_eq!(
            reason(&tail(&[
                compiler,
                "npm error Lifecycle script `build` failed with error:",
                "npm error code 2",
                "npm error A complete log of this run can be found in: x"
            ])),
            expected
        );
        // npm before 10, yarn, pnpm.
        assert_eq!(reason(&tail(&[compiler, "npm ERR! code ELIFECYCLE", "npm ERR! errno 2"])), expected);
        assert_eq!(
            reason(&tail(&[
                "yarn run v1.22.22",
                "$ tsc",
                compiler,
                "error Command failed with exit code 2.",
                "info Visit https://yarnpkg.com/en/docs/cli/run"
            ])),
            expected
        );
        assert_eq!(reason(&tail(&[compiler, " ELIFECYCLE  Command failed with exit code 2."])), expected);
        // Nothing but the wrapper: better its words than none.
        assert_eq!(reason(&tail(&["npm error code 2"])), Some("npm error code 2".to_string()));
        assert_eq!(
            reason(&tail(&["error: expected `;`", "", "  1 problem", "Done in 2s"])),
            Some("error: expected `;`".to_string())
        );
        assert_eq!(reason(&tail(&["compiling", "exit"])), Some("exit".to_string()));
        assert_eq!(reason(&tail(&["", "  "])), None);
        let long = "x".repeat(400);
        assert_eq!(reason(&tail(&[&long])).unwrap().chars().count(), REASON_CHARS);
    }

    /// Where a click comes back to this process, it opens what the toast and
    /// its buttons say, and a button that is not there opens nothing.
    #[test]
    fn a_press_leads_where_the_toast_says() {
        let log = PathBuf::from("/logs/myapp.dev.log");
        let toast = ready("myapp", "dev", Some("http://myapp.localhost"), Duration::from_secs(1), &places(Some(&log)));
        assert_eq!(leads_to(&toast, Press::Body), Some("http://myapp.localhost"));
        assert_eq!(leads_to(&toast, Press::Button(1)), Some("file:///logs/myapp.dev.log"));
        assert_eq!(leads_to(&toast, Press::Button(2)), None);
    }
}
