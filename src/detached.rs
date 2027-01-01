//! A command on the server that outlives the connection that started it.
//!
//! A path's post-write command is often the longest part of a deploy:
//! `docker compose up -d --build` rebuilds an image for minutes. Run as a
//! plain SSH exec, it belongs to the session, and when the session goes - a
//! laptop lid, a Wi-Fi hop, Ctrl+C - the command goes with it. The field
//! report from lyrid: the upload landed, the rebuild was killed half-way, and
//! the stand kept serving the old image off new sources. `nohup` did not save
//! it: compose's children share the session, and the hangup reached them
//! anyway. `setsid` gives the command a session of its own, which the SSH one
//! ending does not touch.
//!
//! So the command starts detached, writes its output and then its exit code
//! to files under `~/.turnout/runs`, and turnout reads them back until the
//! code appears. The connection is only a window onto the run: when it drops,
//! turnout dials again and reads on; when it cannot, the run carries on
//! without it and the error says where its output is.
//!
//! What is here speaks to a POSIX server; the same three commands for a
//! Windows one are in [`windows`]. A Windows server that will not let a
//! process leave the session runs the command in it, as every one did up to
//! v1.9: there the connection still carries the command.

mod windows;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};

use crate::shell::Dialect;
use crate::ssh::{Exited, Session};

/// Where runs keep their output and exit code, under the remote home: the one
/// directory an account can always write to. The deploy directory may be
/// served to the web, and its parent is usually root's.
const RUNS: &str = ".turnout/runs";

/// How long turnout keeps dialling a server that dropped mid-run. A test
/// cannot wait a minute to watch it give up.
///
/// Long enough for a small server to start again: a Raspberry Pi that reset in
/// the middle of an image build takes a minute or two.
const REDIAL_FOR: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(180) };
const REDIAL_EVERY: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(3) };

/// What runs a remote command: a live session, or in tests one that can be
/// made to drop.
pub trait Remote {
    fn exec_bytes(&self, command: &str) -> Result<Vec<u8>>;
}

impl Remote for Session {
    fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
        Session::exec_bytes(self, command)
    }
}

/// A run started on the server, named so that its files can be found again
/// from any connection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Run {
    id: String,
}

impl Run {
    /// A name no other run takes: the time, and a number drawn for it. Up to
    /// v1.10 the number was this process's, which the system gives to another
    /// one day: a turnout killed mid-restart left files a later one with its
    /// number would have read as its own.
    fn new() -> Self {
        let stamp = crate::remote::backup_name();
        let stamp = stamp.trim_end_matches(crate::remote::ARCHIVE);
        Self {
            id: format!("{stamp}-{:08x}", rand::random::<u32>()),
        }
    }

    /// How long ago it was started, by the clock of the machine that started
    /// it; `None` for a name that says no time.
    fn age(&self) -> Option<Duration> {
        let stamp = self.id.get(..15).filter(|stamp| crate::remote::is_stamp(stamp))?;
        let (date, time) = stamp.split_once('-')?;
        let at = format!("{}-{}-{}T{}:{}:{}Z", &date[..4], &date[4..6], &date[6..], &time[..2], &time[2..4], &time[4..]);
        let started = UNIX_EPOCH + Duration::from_secs(crate::output::parse_iso8601(&at)?);
        SystemTime::now().duration_since(started).ok()
    }

    /// The run's files without their extension, as the shell spells it.
    fn base(&self) -> String {
        format!("\"$HOME/{RUNS}/{}\"", self.id)
    }

    /// The log, as a person types it.
    fn log(&self, dialect: Dialect) -> String {
        match dialect {
            Dialect::Posix => format!("~/{RUNS}/{}.log", self.id),
            Dialect::Windows | Dialect::PowerShell => windows::log(self, dialect),
        }
    }

    fn poll(&self, dialect: Dialect, offset: u64) -> String {
        match dialect {
            Dialect::Posix => poll_command(self, offset),
            Dialect::Windows | Dialect::PowerShell => windows::poll_command(self, offset),
        }
    }

    fn forget(&self, dialect: Dialect) -> String {
        match dialect {
            Dialect::Posix => forget_command(self),
            Dialect::Windows | Dialect::PowerShell => windows::forget_command(self),
        }
    }
}

/// The command that starts `command` in `dir`, detached from this session.
///
/// The outer script is plain `sh`, whatever the login shell is. The command
/// itself runs in the login shell (`$SHELL`), as it did when sshd ran it
/// directly - a `source` or a `[[` in it must keep working. Its exit code is
/// written to a side file and renamed into place, so a reader never sees half
/// a number. Without `setsid` (macOS has none) `nohup` is the honest fallback:
/// it keeps the command from the hangup, if not from its session.
///
/// The log and the file that keeps the run's process id are created here, in
/// the foreground, before anything starts: up to v0.26 the log was opened by
/// the background job itself, so a run that could not create it never
/// started - and `launched` was printed all the same, and turnout waited for
/// an exit code that could not come. The process id is what lets a poll tell
/// a run still going from one that is gone (see [`poll_command`]); the run's
/// id opens the script, so that the process can be told apart from another
/// that took its number later, in the first words `ps` shows of it.
fn launch_command(run: &Run, dir: &str, command: &str) -> String {
    let posix = Dialect::Posix;
    let inner = format!(
        ": {id}; \"${{SHELL:-sh}}\" -c {}; c=$?; echo $c > \"$1.part\" && mv \"$1.part\" \"$1.code\"",
        posix.quote(command),
        id = run.id,
    );
    let script = format!(
        "mkdir -p \"$HOME/{RUNS}\" || exit 1; f={base}; cd {dir} || exit 1; \
         : > \"$f.log\" || exit 1; : > \"$f.pid\" || exit 1; \
         if command -v setsid >/dev/null 2>&1; then d=setsid; else d=nohup; fi; \
         $d sh -c {inner} turnout-run \"$f\" >> \"$f.log\" 2>&1 < /dev/null & \
         echo $! > \"$f.pid\" || exit 1; echo launched",
        base = run.base(),
        dir = posix.quote(dir),
        inner = posix.quote(&inner),
    );
    format!("sh -c {}", posix.quote(&script))
}

/// How long the server has been up, in whole seconds, as the value of `u`:
/// empty where neither Linux's file nor the BSDs' (macOS's) word is there.
const UPTIME: &str = "u=$(cut -d. -f1 /proc/uptime 2>/dev/null); \
     [ -n \"$u\" ] || { b=$(sysctl -n kern.boottime 2>/dev/null | sed 's/^[^0-9]*\\([0-9]*\\).*/\\1/'); [ -z \"$b\" ] || u=$(($(date +%s) - b)); }";

/// The command that reports on a run: `exit=N`, `running` or `gone` on the
/// first line, then the log from byte `offset` on.
///
/// `gone` and `absent` come with how long the server has been up: less than
/// the run is old means it was started again in between, and took the run with
/// it ([`State::Rebooted`]). No clock of the server's is asked, which
/// on a board without a battery is wrong right after the start.
///
/// The code is read before the log: a run that ends between the two reads is
/// reported as running, and its last output comes with the next poll - the
/// other order could report it ended and lose what it wrote last.
///
/// `gone` is a run with no exit code whose process is not there any more:
/// killed (the OOM killer, a reboot) or unable to write its code. Up to v0.26
/// such a run read as `running` for ever, and the deploy waited for ever. A
/// run that is merely slow still has its process, and is waited for as long
/// as it takes - an image build may take many minutes. The process is the one
/// whose number the launch kept, and whose command line carries this run's id:
/// a number taken over by another process after this one ended does not count.
/// Where `ps` cannot say, `kill -0` alone answers. The code is looked for once
/// more after the process: a run that ends between the two looks has one.
///
/// `absent` is a run with no log at all: the launch creates the log before it
/// starts anything, so the command never started - what a launch the network
/// cut short can leave.
fn poll_command(run: &Run, offset: u64) -> String {
    let script = format!(
        "f={base}; p=$(cat \"$f.pid\" 2>/dev/null); {UPTIME}; \
         if [ -f \"$f.code\" ]; then echo \"exit=$(cat \"$f.code\")\"; \
         elif [ -n \"$p\" ] && kill -0 \"$p\" 2>/dev/null && {{ a=$(ps -p \"$p\" -o args= 2>/dev/null) || a={id}; case \"$a\" in *{id}*) true;; *) false;; esac; }}; then echo running; \
         elif [ -f \"$f.code\" ]; then echo \"exit=$(cat \"$f.code\")\"; \
         elif [ ! -f \"$f.log\" ]; then echo \"absent $u\"; \
         else echo \"gone $u\"; fi; \
         tail -c +{from} \"$f.log\" 2>/dev/null; exit 0",
        base = run.base(),
        id = run.id,
        from = offset + 1,
    );
    format!("sh -c {}", Dialect::Posix.quote(&script))
}

/// The command that removes a finished run's files, and those of runs nobody
/// came back for: a turnout killed mid-restart, or one that kept the log of a
/// run that was gone. A log nothing was written to for a day is of no run
/// still going.
fn forget_command(run: &Run) -> String {
    let script = format!(
        "f={}; rm -f \"$f.log\" \"$f.code\" \"$f.pid\"; \
         find \"$HOME/{RUNS}\" -name '*.log' -mtime +0 2>/dev/null | while IFS= read -r l; do f=${{l%.log}}; rm -f \"$l\" \"$f.code\" \"$f.pid\" \"$f.part\"; done",
        run.base()
    );
    format!("sh -c {}", Dialect::Posix.quote(&script))
}

/// Where a run stands, as a poll found it.
#[derive(Debug, PartialEq, Eq)]
enum State {
    Running,
    Exited(i32),
    /// No exit code, and no process to write one.
    Gone,
    /// Not even a log: the command never started.
    Absent,
    /// The server was started again after the run was, this long ago.
    Rebooted(Duration),
}

/// What a poll said.
#[derive(Debug, PartialEq, Eq)]
struct Polled {
    state: State,
    /// Log bytes past the offset asked for.
    output: Vec<u8>,
}

/// `age` is how long ago the run was started, which is what a server that was
/// started again has not been up for.
fn read_poll(reply: &[u8], age: Option<Duration>) -> Result<Polled> {
    let split = reply.iter().position(|byte| *byte == b'\n').unwrap_or(reply.len());
    let head = String::from_utf8_lossy(&reply[..split]);
    let output = reply.get(split + 1..).unwrap_or_default().to_vec();
    let (word, up) = head.trim().split_once(' ').unwrap_or((head.trim(), ""));
    let up = up.trim().parse().ok().map(Duration::from_secs);
    // Both are whole seconds, so a second says nothing.
    let rebooted = up.filter(|up| age.is_some_and(|age| *up + Duration::from_secs(1) < age));
    let state = match (word, rebooted) {
        ("running", _) => State::Running,
        ("gone" | "absent", Some(up)) => State::Rebooted(up),
        ("gone", None) => State::Gone,
        ("absent", None) => State::Absent,
        _ => match head.trim().strip_prefix("exit=").and_then(|code| code.trim().parse().ok()) {
            Some(code) => State::Exited(code),
            None => bail!("the server answered '{}' about a run it should know", head.trim()),
        },
    };
    Ok(Polled { state, output })
}

/// What became of a launch.
#[derive(Debug, PartialEq, Eq)]
enum Launched {
    /// It runs apart from the connection.
    Apart,
    /// This server does not start a process apart from the session, and why.
    Attached(String),
}

/// Start `command` apart from the connection, and make sure it did.
///
/// A launch that ended with a code of its own is one the server refused; one
/// that ended any other way went with the connection, and the server is asked
/// what became of it - over a new one, left in `remote`.
fn launch<R: Remote>(
    remote: &mut R,
    dialect: Dialect,
    run: &Run,
    dir: &str,
    command: &str,
    reconnect: &mut impl FnMut() -> Result<R>,
    progress: &mut impl FnMut(&str),
) -> Result<Launched> {
    let line = match dialect {
        Dialect::Posix => launch_command(run, dir, command),
        Dialect::Windows | Dialect::PowerShell => match windows::launch_command(run, dialect, dir, command) {
            Some(line) => line,
            None => return Ok(Launched::Attached("it is too long to be handed over".into())),
        },
    };
    let lost = match remote.exec_bytes(&line) {
        Ok(reply) => {
            let reply = String::from_utf8_lossy(&reply);
            let reply = reply.trim();
            return match (reply.contains("launched"), reply.strip_prefix("attached ")) {
                (true, _) => Ok(Launched::Apart),
                (false, Some(why)) => Ok(Launched::Attached(why.to_string())),
                (false, None) => bail!("`{command}` did not start on the server: {}", reply.strip_prefix("refused ").unwrap_or(reply)),
            };
        }
        // No PowerShell there, or one that is not let run a script.
        Err(err) if dialect != Dialect::Posix && err.is::<Exited>() => return Ok(Launched::Attached(format!("{err:#}"))),
        Err(err) => match err.downcast_ref::<Exited>() {
            Some(exited) => bail!("`{command}` did not start on the server: {}", exited.said()),
            None => err,
        },
    };
    // The connection went while the launch ran: the command may well have
    // started - the launch's own answer is what got lost. The server says
    // which, and a run that started is followed like any other; starting it a
    // second time would run a restart twice.
    progress("the connection dropped as the command started - dialling again");
    *remote = redial(reconnect).map_err(|_| {
        anyhow::anyhow!(
            "the connection dropped while `{command}` was being started ({lost:#}), and it could not be opened again.\n\
             Whether it started is not known; if it did, it keeps running, and its output is in {}",
            run.log(dialect)
        )
    })?;
    match read_poll(&remote.exec_bytes(&run.poll(dialect, 0))?, run.age())?.state {
        State::Absent => bail!("`{command}` did not start on the server: the connection dropped before it did ({lost:#})"),
        _ => Ok(Launched::Apart),
    }
}

/// The last line with anything on it, cut to fit beside a spinner.
fn last_line(output: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(output);
    let line = text
        .lines()
        .rev()
        .map(|line| crate::job::strip_ansi(line).trim().to_string())
        .find(|line| !line.is_empty())?;
    const WIDTH: usize = 60;
    Some(if line.chars().count() > WIDTH {
        format!("{}…", line.chars().take(WIDTH - 1).collect::<String>())
    } else {
        line
    })
}

/// A run this turnout can no longer watch, still going on the server: the
/// error of a connection that could not be opened again. Its name is what
/// [`follow`] finds it by.
#[derive(Debug)]
pub struct LeftRunning {
    pub run: String,
    said: String,
}

impl std::fmt::Display for LeftRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.said)
    }
}

impl std::error::Error for LeftRunning {}

/// What is heard of a run while it goes on.
pub enum News<'a> {
    /// It runs apart from the connection, under this name.
    Started(&'a str),
    /// The newest line of its output, or a word about the connection.
    Line(&'a str),
}

/// Run `command` in `dir` on the server and wait for it, returning its output.
///
/// A non-zero exit is an error carrying the output - the same contract as a
/// plain exec, so callers do not care which way the command ran. `reconnect`
/// opens a fresh connection when the one in `remote` drops mid-run; the
/// replacement is left in `remote` for whatever the caller asks next.
pub fn run<R: Remote>(
    remote: &mut R,
    dialect: Dialect,
    dir: &str,
    command: &str,
    mut reconnect: impl FnMut() -> Result<R>,
    mut news: impl FnMut(News),
) -> Result<String> {
    let run = Run::new();
    let mut line = |line: &str| news(News::Line(line));
    if let Launched::Attached(why) = launch(remote, dialect, &run, dir, command, &mut reconnect, &mut line)? {
        line(&format!("running in this connection, which has to hold until it ends: {why}"));
        let stdout = remote.exec_bytes(&dialect.run_in(dir, command))?;
        return Ok(String::from_utf8_lossy(&stdout).into_owned());
    }
    news(News::Started(&run.id));
    watch(remote, dialect, &run, command, &mut reconnect, &mut news)
}

/// Wait for a run an earlier turnout started and left, when it is still going;
/// `None` when it is not, whatever became of it.
pub fn follow<R: Remote>(
    remote: &mut R,
    dialect: Dialect,
    id: &str,
    command: &str,
    mut reconnect: impl FnMut() -> Result<R>,
    mut news: impl FnMut(News),
) -> Result<Option<String>> {
    // The name comes from a file of this machine's: nothing but what
    // `Run::new` makes goes into a command.
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Ok(None);
    }
    let run = Run { id: id.to_string() };
    match read_poll(&remote.exec_bytes(&run.poll(dialect, 0))?, run.age())?.state {
        State::Running => watch(remote, dialect, &run, command, &mut reconnect, &mut news).map(Some),
        _ => Ok(None),
    }
}

/// Read a run's output until its exit code appears.
fn watch<R: Remote>(
    remote: &mut R,
    dialect: Dialect,
    run: &Run,
    command: &str,
    reconnect: &mut impl FnMut() -> Result<R>,
    news: &mut impl FnMut(News),
) -> Result<String> {
    let mut output = Vec::new();
    let mut pause = Duration::from_millis(100);
    // What a run that left no code printed: in the error, since its log is
    // tidied away one day.
    let printed = |output: &[u8]| {
        let text = String::from_utf8_lossy(output);
        match text.trim() {
            "" => format!("it printed nothing; its log is {}", run.log(dialect)),
            text => format!("what it printed is in {}:\n{text}", run.log(dialect)),
        }
    };
    loop {
        let reply = match remote.exec_bytes(&run.poll(dialect, output.len() as u64)) {
            Ok(reply) => reply,
            Err(lost) => {
                news(News::Line("the connection dropped - dialling again; the command runs on"));
                *remote = redial(reconnect).map_err(|_| {
                    anyhow::Error::new(LeftRunning {
                        run: run.id.clone(),
                        said: format!(
                            "the connection dropped while `{command}` ran ({lost:#}), and it could not be opened again.\n\
                             The command keeps running on the server; its output is in {}",
                            run.log(dialect)
                        ),
                    })
                })?;
                continue;
            }
        };
        let polled = read_poll(&reply, run.age())?;
        output.extend_from_slice(&polled.output);
        if !polled.output.is_empty()
            && let Some(line) = last_line(&output)
        {
            news(News::Line(&line));
        }
        match polled.state {
            State::Exited(code) => {
                // Best-effort: the result is in hand, and three stray files in
                // a dot directory are not worth failing a deploy over.
                let _ = remote.exec_bytes(&run.forget(dialect));
                let text = String::from_utf8_lossy(&output).into_owned();
                if code != 0 {
                    bail!("`{command}` exited with {code}: {}", text.trim());
                }
                return Ok(text);
            }
            State::Rebooted(up) => bail!(
                "the server was restarted while `{command}` ran, and the command went with it: the system came up {} ago, at {} - {}",
                crate::progress::human_duration(up),
                crate::output::iso8601(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().saturating_sub(up).as_secs()),
                printed(&output)
            ),
            // Its files stay: the log is all there is to say what happened.
            State::Gone | State::Absent => bail!(
                "`{command}` ended on the server without an exit code - it was killed, or could not write its code; {}",
                printed(&output)
            ),
            State::Running => {}
        }
        std::thread::sleep(pause);
        // A Windows server waits for news itself, inside the poll.
        if dialect == Dialect::Posix {
            pause = (pause * 2).min(Duration::from_secs(1));
        }
    }
}

/// Dial until a connection opens or [`REDIAL_FOR`] runs out.
fn redial<R>(reconnect: &mut impl FnMut() -> Result<R>) -> Result<R> {
    let started = Instant::now();
    loop {
        match reconnect() {
            Ok(remote) => return Ok(remote),
            Err(err) if started.elapsed() >= REDIAL_FOR => return Err(err),
            Err(_) => std::thread::sleep(REDIAL_EVERY),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// The line of the news, when it is one.
    fn said(news: News) -> Option<String> {
        match news {
            News::Started(_) => None,
            News::Line(line) => Some(line.to_string()),
        }
    }

    /// The command reaches the server detached from the session, in the
    /// deploy directory, with its code written where the poll reads it.
    #[test]
    fn the_command_starts_in_a_session_of_its_own() {
        let run = Run { id: "r1".into() };
        let launch = launch_command(&run, "/srv/my app", "docker compose up -d --build");
        assert!(launch.starts_with("sh -c '"), "the outer script is sh, whatever the login shell: {launch}");
        assert!(launch.contains("setsid"), "{launch}");
        assert!(launch.contains("/srv/my app"), "{launch}");
        assert!(launch.contains("docker compose up -d --build"), "{launch}");
        assert!(launch.contains("< /dev/null &"), "nothing may hold the channel open: {launch}");
        assert!(
            poll_command(&run, 41).contains("tail -c +42"),
            "the log is read on from the byte after the offset"
        );
    }

    #[test]
    fn a_poll_reads_the_state_then_the_log() {
        assert_eq!(
            read_poll(b"running\nstep 1\nstep 2\n", None).unwrap(),
            Polled {
                state: State::Running,
                output: b"step 1\nstep 2\n".to_vec()
            }
        );
        assert_eq!(
            read_poll(b"exit=3\n", None).unwrap(),
            Polled {
                state: State::Exited(3),
                output: Vec::new()
            }
        );
        assert_eq!(
            read_poll(b"gone\nhalf a line", None).unwrap(),
            Polled {
                state: State::Gone,
                output: b"half a line".to_vec()
            }
        );
        assert_eq!(read_poll(b"absent\n", None).unwrap().state, State::Absent);
        assert!(
            read_poll(b"who knows\n", None).is_err(),
            "a reply nobody wrote must not read as running forever"
        );
    }

    /// A server as one connection sees it: the launch is cut off before its
    /// answer arrives, and the polls say what they are scripted to.
    struct Cut {
        launch_cut: bool,
        polls: std::cell::RefCell<std::collections::VecDeque<&'static [u8]>>,
        asked: std::rc::Rc<Cell<u32>>,
    }

    impl Remote for Cut {
        fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
            if command.contains("echo launched") {
                if self.launch_cut {
                    bail!("connection reset by peer");
                }
                return Ok(b"launched\n".to_vec());
            }
            if command.contains("tail -c") {
                self.asked.set(self.asked.get() + 1);
                return Ok(self.polls.borrow_mut().pop_front().unwrap_or(b"exit=0\n").to_vec());
            }
            Ok(Vec::new())
        }
    }

    fn after_the_cut(polls: &[&'static [u8]], asked: &std::rc::Rc<Cell<u32>>) -> Cut {
        Cut {
            launch_cut: false,
            polls: std::cell::RefCell::new(polls.iter().copied().collect()),
            asked: asked.clone(),
        }
    }

    /// The launch's answer lost to a dropped connection: the run had started,
    /// and is followed over a new connection to its end - not reported as a
    /// failure while the restart goes on, and not started a second time.
    #[test]
    fn a_launch_cut_off_is_asked_after_and_followed() {
        let asked = std::rc::Rc::new(Cell::new(0));
        let mut remote = Cut {
            launch_cut: true,
            polls: Default::default(),
            asked: asked.clone(),
        };
        let mut dialled = 0;
        let output = run(
            &mut remote,
            Dialect::Posix,
            "/srv/app",
            "systemctl restart app",
            || {
                dialled += 1;
                Ok(after_the_cut(&[b"running\n", b"running\nrestarting\n", b"exit=0\ndone\n"], &asked))
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(dialled, 1);
        assert_eq!(output, "restarting\ndone\n");
        assert!(!remote.launch_cut, "the new connection is left for what comes next");

        // The server has no trace of the run: it never started.
        let asked = std::rc::Rc::new(Cell::new(0));
        let mut remote = Cut {
            launch_cut: true,
            polls: Default::default(),
            asked: asked.clone(),
        };
        let err = run(
            &mut remote,
            Dialect::Posix,
            "/srv/app",
            "systemctl restart app",
            || Ok(after_the_cut(&[b"absent\n"], &asked)),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("did not start on the server") && err.contains("connection dropped before it did"),
            "{err}"
        );
        assert_eq!(asked.get(), 1, "one look, and no wait for a run that is not there");
    }

    /// A server that answers like a run whose process went without a code:
    /// started, a line of output, then gone.
    struct Vanishing {
        polls: Cell<u32>,
    }

    impl Remote for Vanishing {
        fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
            if command.contains("echo launched") {
                return Ok(b"launched\n".to_vec());
            }
            if command.contains("tail -c") {
                self.polls.set(self.polls.get() + 1);
                return Ok(match self.polls.get() {
                    1 => b"running\nbuilding\n".to_vec(),
                    _ => b"gone\n".to_vec(),
                });
            }
            bail!("nothing else is asked of a run that is gone: {command}")
        }
    }

    /// A run whose process went without an exit code ends the wait, with the
    /// log to look in. Up to v0.26 it read as running, and the deploy waited
    /// for a code that could never come.
    #[test]
    fn a_run_gone_without_a_code_ends_the_wait() {
        let mut remote = Vanishing { polls: Cell::new(0) };
        let mut heard = Vec::new();
        let err = run(
            &mut remote,
            Dialect::Posix,
            "/srv/app",
            "docker compose up -d --build",
            || -> Result<Vanishing> { bail!("the connection never drops here") },
            |news| heard.extend(said(news)),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("without an exit code"), "{err}");
        assert!(err.contains("~/.turnout/runs/"), "the log is named: {err}");
        assert_eq!(heard, ["building"]);
    }

    /// The poll asks after the run's process, by the number the launch kept
    /// and by the run's id in its command line, before it says `gone`; and
    /// the launch writes both files in the foreground.
    #[test]
    fn the_poll_asks_after_the_process_and_the_launch_keeps_its_number() {
        let run = Run { id: "r7".into() };
        let poll = poll_command(&run, 0);
        assert!(poll.contains("kill -0"), "{poll}");
        assert!(poll.contains("*r7*"), "{poll}");
        assert!(poll.contains("echo \"gone $u\""), "{poll}");
        let launch = launch_command(&run, "/srv/app", "make");
        assert!(launch.contains(": > \"$f.log\" || exit 1"), "the log exists before the run starts: {launch}");
        assert!(launch.contains("echo $! > \"$f.pid\" || exit 1"), "{launch}");
        assert!(launch.contains(": r7;"), "the run's id opens its command line: {launch}");
    }

    #[test]
    fn the_spinner_shows_the_newest_line() {
        assert_eq!(last_line(b"one\ntwo\n\n").as_deref(), Some("two"));
        assert_eq!(last_line(b"\x1b[32mbuilt\x1b[0m\n").as_deref(), Some("built"));
        assert_eq!(last_line(b"").as_deref(), None);
        assert_eq!(last_line(&[b'x'; 200]).map(|line| line.chars().count()), Some(60));
    }

    /// The dialect of the shell a [`Stand`] runs commands in: this machine's.
    const HERE: Dialect = if cfg!(windows) { Dialect::Windows } else { Dialect::Posix };

    /// The command for the shell of this machine.
    fn here<'a>(posix: &'a str, windows: &'a str) -> &'a str {
        if cfg!(windows) { windows } else { posix }
    }

    /// A session whose first `drops` commands after the launch fail, as they
    /// do when the network goes.
    struct Flaky {
        session: Session,
        launched: Cell<bool>,
        drops: Cell<u32>,
    }

    impl Flaky {
        fn new(session: Session, drops: u32) -> Self {
            Self {
                session,
                launched: Cell::new(false),
                drops: Cell::new(drops),
            }
        }
    }

    impl Remote for Flaky {
        fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
            if self.launched.replace(true) && self.drops.get() > 0 {
                self.drops.set(self.drops.get() - 1);
                bail!("connection reset by peer");
            }
            self.session.exec_bytes(command)
        }
    }

    /// The point of the module: the command finishes on the server whatever
    /// happens to the connection that started it, and its output and code
    /// come back through the next one.
    #[test]
    fn a_run_survives_the_connection_that_started_it() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let dir = tempfile::tempdir().unwrap();
        let mut remote = Flaky::new(stand.session(), 2);
        let redials = Cell::new(0);
        let mut lines = Vec::new();
        let output = run(
            &mut remote,
            HERE,
            &dir.path().display().to_string(),
            here("sleep 1; pwd; echo done > marker", "ping -n 2 127.0.0.1 >nul & cd & echo done>marker"),
            || {
                redials.set(redials.get() + 1);
                Ok(Flaky::new(stand.session(), 0))
            },
            |news| lines.extend(said(news)),
        )
        .unwrap();
        assert_eq!(redials.get(), 1, "one drop, one new connection: {lines:?}");
        assert!(output.contains(&dir.path().display().to_string()), "it ran in the deploy directory: {output}");
        assert!(dir.path().join("marker").is_file(), "and it ran to the end");
        let runs = stand.home().join(RUNS);
        assert_eq!(std::fs::read_dir(&runs).unwrap().count(), 0, "a finished run leaves nothing behind");
    }

    /// A failing command fails the run with its own words and code, the way a
    /// plain exec did.
    #[test]
    fn a_failing_command_reports_its_code_and_output() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let dir = tempfile::tempdir().unwrap();
        let mut session = stand.session();
        let err = run(
            &mut session,
            HERE,
            &dir.path().display().to_string(),
            here("echo the image did not build; exit 3", "echo the image did not build& exit 3"),
            || Ok(stand.session()),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("exited with 3"), "{err}");
        assert!(err.contains("the image did not build"), "{err}");
    }

    /// A run whose process is killed before it can write its code - here the
    /// command kills the shell that would have written it - ends the wait.
    /// Up to v0.26 this deploy waited for ever.
    #[test]
    fn a_killed_run_ends_the_wait_in_a_real_shell() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let dir = tempfile::tempdir().unwrap();
        let mut session = stand.session();
        let err = run(
            &mut session,
            HERE,
            &dir.path().display().to_string(),
            // The launch keeps the number a moment after the start: the kill
            // that reads it comes a second later.
            here(
                "echo about to go; kill -9 $PPID",
                r#"echo about to go& ping -n 2 127.0.0.1 >nul & for /f "usebackq" %i in ("%TURNOUT_RUN%.pid") do @taskkill /f /pid %i"#,
            ),
            || Ok(stand.session()),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("without an exit code"), "{err}");
        let runs = stand.home().join(RUNS);
        let log = std::fs::read_dir(&runs)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "log"))
            .expect("the log stays");
        assert!(String::from_utf8_lossy(&std::fs::read(log).unwrap()).contains("about to go"));
    }

    /// A run that cannot create its log does not start, and the launch says
    /// so. Up to v0.26 the background job opened the log, failed, and never
    /// ran - while the launch printed `launched` and the deploy waited for
    /// ever for its exit code.
    #[cfg(unix)]
    #[test]
    fn a_run_that_cannot_keep_its_log_does_not_launch() {
        if unsafe { libc::geteuid() } == 0 {
            // root writes through any permission.
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let runs = stand.home().join(RUNS);
        std::fs::create_dir_all(&runs).unwrap();
        std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(0o555)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut session = stand.session();
        let outcome = run(
            &mut session,
            Dialect::Posix,
            &dir.path().display().to_string(),
            "echo ran > marker",
            || Ok(stand.session()),
            |_| {},
        );
        std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(!dir.path().join("marker").exists(), "nothing ran");
    }

    /// With no way back to the server, the error says the command is still
    /// running and where its output goes - not that it failed.
    #[test]
    fn a_connection_that_cannot_be_reopened_says_where_the_output_is() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let dir = tempfile::tempdir().unwrap();
        let mut remote = Flaky::new(stand.session(), 1);
        let err = run(
            &mut remote,
            HERE,
            &dir.path().display().to_string(),
            here("sleep 2; echo late > marker", "ping -n 3 127.0.0.1 >nul & echo late>marker"),
            || -> Result<Flaky> { bail!("no route to host") },
            |_| {},
        );
        let err = format!("{:#}", err.unwrap_err());
        assert!(err.contains("keeps running on the server"), "{err}");
        assert!(err.contains(here("~/.turnout/runs/", r"%USERPROFILE%\.turnout\runs\")), "{err}");
        // And so it does.
        let marker = dir.path().join("marker");
        let started = Instant::now();
        while !marker.exists() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(marker.exists(), "the command did not run on without its connection");
    }

    /// On Windows the command goes through one more `cmd.exe` than it did in
    /// the session, and has to say the same in the end - with everything in it
    /// that `cmd.exe` reads as its own.
    #[cfg(windows)]
    #[test]
    fn what_a_command_says_apart_is_what_it_says_in_the_session() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        let dir = tempfile::tempdir().unwrap();
        let site = dir.path().join("my site & co (1)");
        std::fs::create_dir(&site).unwrap();
        let site = site.display().to_string();
        let mut session = stand.session();
        for command in [
            r#"echo "a & b" ^& (c) ^| d ^> e %OS% !x! 100^% "%%""#,
            r#"(echo one) & if exist nothing (echo two) else echo "three " & cd"#,
            r#"set "X=1 2" & call echo [%X%] & for %i in (a b) do @echo %i"#,
        ] {
            let attached = session.exec_bytes(&Dialect::Windows.run_in(&site, command)).unwrap();
            let apart = run(&mut session, Dialect::Windows, &site, command, || Ok(stand.session()), |_| {}).unwrap();
            assert_eq!(apart, String::from_utf8_lossy(&attached), "{command}");
        }
        // A letter the server's code page does not have is still itself.
        run(
            &mut session,
            Dialect::Windows,
            &site,
            "mkdir \"caf\u{e9} \u{43f}\"",
            || Ok(stand.session()),
            |_| {},
        )
        .unwrap();
        assert!(std::path::Path::new(&site).join("caf\u{e9} \u{43f}").is_dir());
    }

    /// On a server that was given PowerShell the command is PowerShell's: it
    /// runs in the deploy directory apart from the connection, outlives it,
    /// and ends with its own code.
    #[cfg(windows)]
    #[test]
    fn a_powershell_command_runs_apart_in_powershell() {
        let stand = crate::ssh::tests::Stand::every_shell().pop().unwrap();
        let session = stand.session();
        let dialect = stand.dialect(&session);
        assert_eq!(dialect, Dialect::PowerShell);
        let site = stand.home().join("it's the site & co");
        std::fs::create_dir(&site).unwrap();
        // PowerShell prints a directory by its long name.
        let dir = dunce::canonicalize(&site).unwrap().display().to_string();

        let mut remote = Flaky::new(session, 1);
        let command = "Start-Sleep 1; (Get-Location).Path; \"100% `\"of`\" it\" # to the end";
        let output = run(&mut remote, dialect, &dir, command, || Ok(Flaky::new(stand.session(), 0)), |_| {}).unwrap();
        assert_eq!(output, format!("{dir}\r\n100% \"of\" it\r\n"));
        assert_eq!(
            std::fs::read_dir(stand.home().join(RUNS)).unwrap().count(),
            0,
            "a finished run leaves nothing behind"
        );

        let mut session = stand.session();
        let mut failing = |command: &str| {
            run(&mut session, dialect, &dir, command, || Ok(stand.session()), |_| {})
                .unwrap_err()
                .to_string()
        };
        let err = failing("'the image did not build'; cmd /c exit 3");
        assert!(err.contains("exited with 3") && err.contains("the image did not build"), "{err}");
        let err = failing("Restart-Service no-such-service -ErrorAction Stop");
        assert!(err.contains("exited with 1") && err.contains("no-such-service"), "{err}");
    }

    /// A server that does not let the command leave the session - or has no
    /// PowerShell to ask - runs it in the session, as every Windows one did up
    /// to v1.9, and the person hears that the connection has to hold.
    #[test]
    fn a_server_that_keeps_its_processes_runs_the_command_in_the_session() {
        struct Keeping(bool, std::cell::RefCell<Vec<String>>);
        impl Remote for Keeping {
            fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
                self.1.borrow_mut().push(command.to_string());
                match (command.starts_with("powershell"), self.0) {
                    (true, true) => Ok(b"attached Access is denied\n".to_vec()),
                    (true, false) => Err(Exited::new(command, 1, "'powershell' is not recognized").into()),
                    (false, _) => Ok(b"restarted\r\n".to_vec()),
                }
            }
        }
        for asked in [true, false] {
            let mut remote = Keeping(asked, Default::default());
            let mut heard = Vec::new();
            let output = run(
                &mut remote,
                Dialect::Windows,
                "C:\\site",
                "iisreset",
                || bail!("the connection holds"),
                |news| heard.extend(said(news)),
            )
            .unwrap();
            assert_eq!(output, "restarted\r\n");
            let sent = remote.1.borrow();
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert_eq!(sent[1], "cd /d \"C:\\site\" && iisreset");
            let why = if asked { "Access is denied" } else { "'powershell' is not recognized" };
            assert!(heard.len() == 1 && heard[0].contains("has to hold") && heard[0].contains(why), "{heard:?}");
        }
        // One too long to be handed over never asks.
        let mut remote = Keeping(true, Default::default());
        run(
            &mut remote,
            Dialect::Windows,
            "C:\\site",
            &"x".repeat(3000),
            || bail!("the connection holds"),
            |_| {},
        )
        .unwrap();
        assert_eq!(remote.1.borrow().len(), 1);
    }

    /// The server's refusal is its answer: nothing is dialled again over it.
    #[test]
    fn a_refused_launch_is_not_a_dropped_connection() {
        struct Refusing;
        impl Remote for Refusing {
            fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
                Err(Exited::new(command, 1, "sh: 1: cd: can't cd to /srv/gone").into())
            }
        }
        let err = run(
            &mut Refusing,
            Dialect::Posix,
            "/srv/gone",
            "make",
            || bail!("nothing to dial again for"),
            |_| {},
        )
        .unwrap_err()
        .to_string();
        assert_eq!(err, "`make` did not start on the server: sh: 1: cd: can't cd to /srv/gone");
    }

    /// A server that cannot keep the log starts nothing, and says why.
    #[test]
    fn a_home_that_cannot_keep_a_log_starts_nothing() {
        let stand = crate::ssh::tests::Stand::spawn_shell();
        std::fs::write(stand.home().join(".turnout"), "in the way").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut session = stand.session();
        let err = run(
            &mut session,
            HERE,
            &dir.path().display().to_string(),
            "echo ran>marker",
            || Ok(stand.session()),
            |news| panic!("{:?}", said(news)),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("did not start on the server"), "{err}");
        assert!(!dir.path().join("marker").exists(), "nothing ran");
    }

    /// A run that is gone from a server that has not been up as long as the
    /// run is old went with the restart of the system, and the error says so,
    /// with when - not that somebody killed it. One that is gone from a server
    /// up for longer was killed.
    #[test]
    fn a_server_restarted_under_a_run_is_named() {
        let minutes = |minutes: u64| Some(Duration::from_secs(minutes * 60));
        let state = |reply: &[u8], age| read_poll(reply, age).unwrap().state;
        assert_eq!(state(b"gone 60\n", minutes(5)), State::Rebooted(Duration::from_secs(60)));
        assert_eq!(state(b"absent 60\n", minutes(5)), State::Rebooted(Duration::from_secs(60)));
        assert_eq!(state(b"gone 90000\n", minutes(5)), State::Gone);
        assert_eq!(state(b"gone 299\n", minutes(5)), State::Gone, "a second is what the rounding takes");
        assert_eq!(state(b"gone \n", minutes(5)), State::Gone, "a server that cannot say");
        assert_eq!(state(b"gone 60\n", None), State::Gone);

        struct Restarted;
        impl Remote for Restarted {
            fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
                Ok(if command.contains("echo launched") {
                    b"launched\n".to_vec()
                } else {
                    b"gone 0\nStep 3/9 : RUN make\n".to_vec()
                })
            }
        }
        let run = Run {
            id: "20260101-000000-0a1b2c3d".into(),
        };
        let err = watch(&mut Restarted, Dialect::Posix, &run, "make", &mut || bail!("not asked"), &mut |_| {})
            .unwrap_err()
            .to_string();
        assert!(err.contains("the server was restarted while `make` ran"), "{err}");
        assert!(err.contains("Step 3/9 : RUN make"), "what it got to is part of the answer: {err}");
    }

    /// Every shell says how long its server has been up, and the same as the
    /// system says itself.
    #[test]
    fn a_run_that_is_gone_comes_with_how_long_the_server_has_been_up() {
        for stand in crate::ssh::tests::Stand::every_shell() {
            let session = stand.session();
            let dialect = stand.dialect(&session);
            let run = Run::new();
            let reply = session.exec_bytes(&run.poll(dialect, 0)).unwrap();
            let text = String::from_utf8_lossy(&reply).into_owned();
            let up: u64 = text
                .lines()
                .next()
                .and_then(|head| head.strip_prefix("absent "))
                .and_then(|up| up.trim().parse().ok())
                .unwrap_or_else(|| panic!("no uptime from {dialect:?}: {text:?}"));
            assert!(up > 0 && up < 10 * 365 * 86_400, "{up}");
            assert_eq!(read_poll(&reply, run.age()).unwrap().state, State::Absent);
        }
    }

    /// A finished run takes its own files away, and those of runs nobody came
    /// back for - not those of a run that is still writing its log, whoever
    /// started it.
    #[test]
    fn a_finished_run_tidies_what_others_left() {
        for stand in crate::ssh::tests::Stand::every_shell() {
            let session = stand.session();
            let dialect = stand.dialect(&session);
            let dir = stand.home().join(".turnout").join("runs");
            std::fs::create_dir_all(&dir).unwrap();
            let write = |id: &str, days: u64| {
                for kind in ["log", "pid", "code"] {
                    let path = dir.join(format!("{id}.{kind}"));
                    std::fs::write(&path, "x").unwrap();
                    let at = SystemTime::now() - Duration::from_secs(days * 86_400);
                    std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
                }
            };
            let own = Run::new();
            write(&own.id, 0);
            write("20260101-000000-999-0", 4);
            write("20260104-000000-0a1b2c3d", 0);
            session.exec_bytes(&own.forget(dialect)).unwrap();
            let mut left: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            left.sort();
            assert_eq!(
                left,
                ["log", "pid", "code"]
                    .map(|kind| format!("20260104-000000-0a1b2c3d.{kind}"))
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>(),
                "{dialect:?}"
            );
        }
    }

    /// A name says when its run began, and no two are the same.
    #[test]
    fn a_run_is_named_by_its_time_and_a_number_drawn() {
        let (one, other) = (Run::new(), Run::new());
        assert_ne!(one.id, other.id);
        assert!(one.age().is_some_and(|age| age < Duration::from_secs(60)), "{}", one.id);
        let run = |id: &str| Run { id: id.into() };
        assert!(run("20260101-000000-0a1b2c3d").age().is_some_and(|age| age > Duration::from_secs(86_400)));
        assert_eq!(run("whatever").age(), None);
    }

    /// The name of a run to follow comes from a file: one that is not a name
    /// is never put in a command.
    #[test]
    fn a_name_that_is_not_one_is_not_asked_after() {
        struct Never;
        impl Remote for Never {
            fn exec_bytes(&self, command: &str) -> Result<Vec<u8>> {
                panic!("asked {command}")
            }
        }
        let followed = follow(&mut Never, Dialect::Posix, "x\"; rm -rf ~; \"", "make", || bail!("no"), |_| {});
        assert_eq!(followed.unwrap(), None);
    }
}
