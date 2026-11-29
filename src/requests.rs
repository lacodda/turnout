//! The gateway's request log: what each app asked its stand, and what came back.
//!
//! Two layers, each kept where its kind of fact belongs (ADR 0040):
//!
//! - **A line per exchange, on disk.** When it arrived, whose it was, the
//!   method and the path, the stand's status or why it did not answer, how
//!   long the answer took and how big it was. One JSON object per line in
//!   `gateway.requests.jsonl` beside the job logs, rotated like the journal.
//!   It never holds a header or a body, and a query parameter named like a
//!   secret is written as `[redacted]` - so the file is as safe to hand over
//!   as the journal is, and it outlives the gateway that wrote it.
//! - **The latest exchanges whole, in memory.** Headers and bodies of the
//!   last [`HELD`] exchanges stay in the gateway, as the jar's cookies do
//!   (ADR 0002), and leave it only as a sanitized HAR through the control
//!   channel: the file a backend developer opens to see the request that
//!   failed.
//!
//! Sanitizing is by name: a header, a query parameter or a JSON or form field
//! whose name carries a secret word - password, token, secret, session, ... -
//! keeps its name and loses its value. Cookies keep their names too. And a
//! value found to be a secret once is one everywhere in the file: a stand that
//! echoes the session cookie in a body, a token from one answer sent back in
//! the next request's body, are scrubbed there too. What the rule cannot read
//! through - a body compressed with something other than gzip, a multipart
//! upload, JSON cut off at the size limit - is left out of the HAR rather than
//! sent unchecked.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, Uri, Version};
use futures_util::Stream;
use serde::{Deserialize, Serialize};

/// The log's file name, under the job logs' directory.
pub const FILE: &str = "gateway.requests.jsonl";

/// Rotated at this size; one previous generation is kept as `FILE.1`. At a
/// couple of hundred bytes a line, the two hold the last twenty thousand
/// requests or so - a working day's worth.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// How many exchanges the gateway keeps whole for a HAR.
pub const HELD: usize = 200;

/// How much of one body is kept. Dev API answers are far smaller; a download
/// is kept by its first part, and the HAR says it was cut.
pub const BODY_CAP: usize = 1024 * 1024;

/// How much of all the kept bodies together the gateway holds on to.
pub const HELD_BYTES: usize = 16 * 1024 * 1024;

/// What a secret's value is replaced with.
pub const REDACTED: &str = "[redacted]";

/// Where the log is: beside the gateway's own log.
pub fn path() -> Result<PathBuf> {
    Ok(crate::registry::logs_dir()?.join(FILE))
}

/// The previous generation of the log at `path`.
fn rotated(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".1");
    path.with_file_name(name)
}

// --- the line ---------------------------------------------------------------------

/// One exchange as the log on disk keeps it. Storage, not the contract: what
/// readers get is a [`RequestView`].
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    /// Milliseconds since the epoch, when the request reached the gateway.
    pub at: u64,
    pub app: String,
    /// The stand it went to; `None` when the gateway could not pick one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub websocket: bool,
    pub method: String,
    /// The path and the query, secrets in the query redacted.
    pub path: String,
    /// What the stand answered; `None` when it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Why the browser did not get the stand's answer whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Milliseconds until the stand's answer began (or the attempt failed).
    pub took: u64,
    /// Milliseconds until its last byte - for a WebSocket, until it closed.
    pub total: u64,
    /// Body bytes to the stand and back.
    #[serde(default)]
    pub sent: u64,
    #[serde(default)]
    pub received: u64,
    /// The browser went away before the answer was through.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub aborted: bool,
}

impl Line {
    /// No answer, an answer of 400 or above, or one that broke off.
    pub fn failed(&self) -> bool {
        self.error.is_some() || self.status.is_none_or(|status| status >= 400)
    }
}

/// Which lines a reader wants.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub app: Option<String>,
    /// Only the ones that [failed](Line::failed).
    pub failed: bool,
}

impl Filter {
    pub fn admits(&self, line: &Line) -> bool {
        self.app.as_ref().is_none_or(|app| *app == line.app) && (!self.failed || line.failed())
    }
}

/// One exchange as `gateway requests`, MCP and `report` show it: every key
/// always there (ADR 0020).
#[derive(Serialize, Clone, Debug)]
pub struct RequestView {
    /// ISO 8601 in UTC, to the millisecond.
    pub at: String,
    pub app: String,
    pub server: Option<String>,
    /// `http` or `websocket`.
    pub kind: &'static str,
    pub method: String,
    pub path: String,
    pub status: Option<u16>,
    pub error: Option<String>,
    /// No answer, 400 and above, or an answer that broke off.
    pub failed: bool,
    pub took_ms: u64,
    pub total_ms: u64,
    pub sent: u64,
    pub received: u64,
    pub aborted: bool,
}

impl From<&Line> for RequestView {
    fn from(line: &Line) -> Self {
        Self {
            at: iso8601_millis(line.at),
            app: line.app.clone(),
            server: line.server.clone(),
            kind: if line.websocket { "websocket" } else { "http" },
            method: line.method.clone(),
            path: line.path.clone(),
            status: line.status,
            error: line.error.clone(),
            failed: line.failed(),
            took_ms: line.took,
            total_ms: line.total,
            sent: line.sent,
            received: line.received,
            aborted: line.aborted,
        }
    }
}

/// How long an exchange took, as a person reads it: `34 ms`, `1.2s`, `1m 03s`.
pub fn span(millis: u64) -> String {
    if millis < 1000 {
        format!("{millis} ms")
    } else {
        crate::progress::human_duration(std::time::Duration::from_millis(millis))
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn iso8601_millis(millis: u64) -> String {
    let seconds = crate::output::iso8601(millis / 1000);
    format!("{}.{:03}Z", seconds.trim_end_matches('Z'), millis % 1000)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

// --- reading ----------------------------------------------------------------------

/// The latest `count` lines the filter admits, oldest first - from the
/// previous generation too, so a rotation a moment ago does not empty the
/// answer.
pub fn read(filter: &Filter, count: usize) -> Result<Vec<Line>> {
    read_at(&path()?, filter, count)
}

pub(crate) fn read_at(path: &Path, filter: &Filter, count: usize) -> Result<Vec<Line>> {
    Ok(read_and_follow_at(path, filter, count)?.0)
}

/// [`read`], and a follower that goes on from right after what was read -
/// so a line written in between is printed once, not twice or never.
pub fn read_and_follow(filter: &Filter, count: usize) -> Result<(Vec<Line>, Follower)> {
    read_and_follow_at(&path()?, filter, count)
}

fn read_and_follow_at(path: &Path, filter: &Filter, count: usize) -> Result<(Vec<Line>, Follower)> {
    let mut lines = read_from(&rotated(path), 0)?.0;
    let (current, position) = read_from(path, 0)?;
    lines.extend(current);
    lines.retain(|line| filter.admits(line));
    if lines.len() > count {
        lines.drain(..lines.len() - count);
    }
    Ok((lines, Follower::new(path.to_path_buf(), position)))
}

/// The views of [`read`].
pub fn views(filter: &Filter, count: usize) -> Result<Vec<RequestView>> {
    Ok(read(filter, count)?.iter().map(RequestView::from).collect())
}

/// The whole lines of the file from `position` on, and the position after
/// them. A line the writer is halfway through waits for the next read; one
/// that does not parse is skipped, as the journal skips one.
pub fn read_from(path: &Path, position: u64) -> Result<(Vec<Line>, u64)> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), position)),
        Err(err) => return Err(anyhow::Error::new(err).context(format!("cannot read {}", path.display()))),
    };
    file.seek(SeekFrom::Start(position))?;
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)?;
    let whole = buffer.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
    let lines = buffer[..whole]
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect();
    Ok((lines, position + whole as u64))
}

/// Follows the log: what was written since the last look.
///
/// A rotation is told by the previous generation: it changes only when the
/// writer moves the current file there, so a new size or time on it means
/// the rest of the file this follower stood in is under that name now. The
/// size of the current file alone cannot tell - a new file can be as long as
/// the old one was by the next look.
pub struct Follower {
    path: PathBuf,
    position: u64,
    previous: Option<(u64, SystemTime)>,
}

/// What tells one previous generation from the next.
fn fingerprint(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

impl Follower {
    fn new(path: PathBuf, position: u64) -> Self {
        let previous = fingerprint(&rotated(&path));
        Self { path, position, previous }
    }

    /// A follower that starts at the end of what is there now.
    #[cfg(test)]
    fn at_end(path: PathBuf) -> Self {
        let position = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        Self::new(path, position)
    }

    /// The lines written since the last look.
    pub fn next(&mut self) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        let previous = fingerprint(&rotated(&self.path));
        if previous != self.previous {
            lines.extend(read_from(&rotated(&self.path), self.position)?.0);
            self.position = 0;
            self.previous = previous;
        }
        // Emptied or replaced by hand: start over with what is there.
        if std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0) < self.position {
            self.position = 0;
        }
        let (more, position) = read_from(&self.path, self.position)?;
        lines.extend(more);
        self.position = position;
        Ok(lines)
    }
}

// --- writing ----------------------------------------------------------------------

/// The one writer of the log: appends lines in the order they come and
/// rotates the file when it grows past [`MAX_BYTES`].
struct Writer {
    path: PathBuf,
    file: Option<std::fs::File>,
    size: u64,
}

impl Writer {
    fn write(&mut self, line: &Line) -> std::io::Result<()> {
        if self.file.is_none() {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
            self.size = file.metadata()?.len();
            self.file = Some(file);
        }
        if self.size >= MAX_BYTES {
            self.file = None;
            std::fs::rename(&self.path, rotated(&self.path))?;
            self.file = Some(std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?);
            self.size = 0;
        }
        let mut text = serde_json::to_string(line)?;
        text.push('\n');
        if let Some(file) = self.file.as_mut() {
            file.write_all(text.as_bytes())?;
            self.size += text.len() as u64;
        }
        Ok(())
    }
}

/// Start the writer thread; `None` when there is nowhere to write.
///
/// A thread of its own, not a task: the appends are blocking file I/O, and a
/// request only hands its line over and goes on. A log that cannot be
/// written says so once, on the gateway's own log, and costs nothing else.
fn start_writer() -> Option<std::sync::mpsc::Sender<Line>> {
    let path = path().ok()?;
    let (sender, receiver) = std::sync::mpsc::channel::<Line>();
    std::thread::Builder::new()
        .name("request log".into())
        .spawn(move || {
            let mut writer = Writer { path, file: None, size: 0 };
            let mut said = false;
            for line in receiver {
                if let Err(err) = writer.write(&line)
                    && !std::mem::replace(&mut said, true)
                {
                    eprintln!("turnout: cannot write the request log {}: {err}", writer.path.display());
                }
            }
        })
        .ok()?;
    Some(sender)
}

// --- the exchanges held whole -----------------------------------------------------

/// A body as far as it was kept.
#[derive(Clone, Debug, Default)]
pub struct Captured {
    /// The first [`BODY_CAP`] bytes.
    pub kept: Vec<u8>,
    /// How big it really was.
    pub size: u64,
}

impl Captured {
    fn take(&mut self, chunk: &[u8]) {
        let room = BODY_CAP.saturating_sub(self.kept.len());
        self.kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
        self.size += chunk.len() as u64;
    }

    /// Only the first part of it was kept.
    pub fn cut(&self) -> bool {
        (self.kept.len() as u64) < self.size
    }
}

/// One exchange whole: the line, and the headers and bodies the HAR is
/// made of. Headers are sanitized as they are taken - the jar's cookies are
/// never copied in here - and bodies when a HAR is made of them.
#[derive(Clone, Debug, Default)]
pub struct Exchange {
    pub line: Line,
    /// The address at the stand, secrets in the query redacted.
    pub url: String,
    pub request_version: &'static str,
    pub request_headers: Vec<(String, String)>,
    pub request_body: Captured,
    pub response_version: Option<&'static str>,
    pub response_headers: Vec<(String, String)>,
    pub response_body: Captured,
    /// The values sanitizing took out - cookies, secret headers and query
    /// parameters - so the HAR can scrub them wherever else they turn up.
    /// In memory only, like the jar they mostly come from.
    pub secrets: Vec<String>,
}

impl Exchange {
    fn weight(&self) -> usize {
        self.request_body.kept.len() + self.response_body.kept.len()
    }
}

#[derive(Default)]
struct Held {
    exchanges: VecDeque<Exchange>,
    bytes: usize,
}

impl Held {
    fn push(&mut self, exchange: Exchange) {
        self.bytes += exchange.weight();
        self.exchanges.push_back(exchange);
        while self.exchanges.len() > HELD || self.bytes > HELD_BYTES {
            let Some(oldest) = self.exchanges.pop_front() else { break };
            self.bytes -= oldest.weight();
        }
    }
}

/// The gateway's handle on its request log: where lines go, and the
/// exchanges it holds whole.
#[derive(Clone)]
pub struct Log {
    lines: Option<std::sync::mpsc::Sender<Line>>,
    held: Arc<Mutex<Held>>,
}

impl Log {
    /// The log of a running gateway: lines to the file, exchanges held.
    pub fn start() -> Self {
        Self {
            lines: start_writer(),
            held: Arc::default(),
        }
    }

    /// A log that holds exchanges and writes nothing.
    #[cfg(test)]
    pub fn quiet() -> Self {
        Self {
            lines: None,
            held: Arc::default(),
        }
    }

    /// The held exchanges, as whatever went wrong while they were held left
    /// them - the same reasoning as the jars'.
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A request arrived for `app`.
    pub fn begin(&self, app: &str, method: &Method, uri: &Uri, version: Version) -> Trace {
        let mut secrets = Vec::new();
        let path = redact_query(uri.path_and_query().map_or("/", |p| p.as_str()), &mut secrets);
        Trace {
            log: self.clone(),
            started: Instant::now(),
            exchange: Exchange {
                line: Line {
                    at: now_millis(),
                    app: app.to_string(),
                    method: method.as_str().to_string(),
                    path,
                    ..Line::default()
                },
                request_version: version_name(version),
                secrets,
                ..Exchange::default()
            },
        }
    }

    fn keep(&self, exchange: Exchange) {
        if let Some(lines) = &self.lines {
            let _ = lines.send(exchange.line.clone());
        }
        self.held().push(exchange);
    }

    /// The held exchanges the filter admits - the latest `last` of them, or
    /// all - as a HAR.
    pub fn har(&self, filter: &Filter, last: Option<usize>) -> serde_json::Value {
        let held = self.held();
        let mut chosen: Vec<&Exchange> = held.exchanges.iter().filter(|exchange| filter.admits(&exchange.line)).collect();
        if let Some(last) = last
            && chosen.len() > last
        {
            chosen.drain(..chosen.len() - last);
        }
        crate::har::build(&chosen)
    }
}

/// `HTTP/1.1` and the like, as HAR names a version.
pub fn version_name(version: Version) -> &'static str {
    match version {
        Version::HTTP_09 => "HTTP/0.9",
        Version::HTTP_10 => "HTTP/1.0",
        Version::HTTP_2 => "HTTP/2",
        Version::HTTP_3 => "HTTP/3",
        _ => "HTTP/1.1",
    }
}

/// One exchange on its way through the gateway, filled in as it goes and
/// kept when it ends - by [`finish`](Trace::finish), [`failed`](Trace::failed)
/// or [`aborted`](Trace::aborted).
pub struct Trace {
    log: Log,
    started: Instant,
    exchange: Exchange,
}

impl Trace {
    fn elapsed(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// The stand it goes to, and the address there.
    pub fn bound(&mut self, server: &str, url: &str) {
        self.exchange.line.server = Some(server.to_string());
        self.exchange.url = redact_query(url, &mut self.exchange.secrets);
    }

    pub fn websocket(&mut self) {
        self.exchange.line.websocket = true;
    }

    /// What goes to the stand: the headers as sent, the body.
    pub fn sending(&mut self, headers: &HeaderMap, body: &[u8]) {
        self.exchange.request_headers = sanitized_headers(headers, &mut self.exchange.secrets);
        self.exchange.request_body.take(body);
        self.exchange.line.sent = body.len() as u64;
    }

    /// The stand's answer began.
    pub fn answered(&mut self, status: u16, version: Version, headers: &HeaderMap) {
        self.exchange.line.status = Some(status);
        self.exchange.line.took = self.elapsed();
        self.exchange.response_version = Some(version_name(version));
        self.exchange.response_headers = sanitized_headers(headers, &mut self.exchange.secrets);
    }

    /// A part of the answer's body went by.
    pub fn received(&mut self, chunk: &[u8]) {
        self.exchange.response_body.take(chunk);
        self.exchange.line.received += chunk.len() as u64;
    }

    /// What a WebSocket carried each way.
    pub fn counted(&mut self, sent: u64, received: u64) {
        self.exchange.line.sent = sent;
        self.exchange.line.received = received;
    }

    /// The exchange is through.
    pub fn finish(mut self) {
        let elapsed = self.elapsed();
        let line = &mut self.exchange.line;
        if line.status.is_none() {
            line.took = elapsed;
        }
        line.total = elapsed;
        self.log.keep(self.exchange);
    }

    /// The exchange ended in `error`: no answer, or one that broke off.
    pub fn failed(mut self, error: &str) {
        self.exchange.line.error = Some(error.to_string());
        self.finish();
    }

    /// The browser went away before the answer was through.
    pub fn aborted(mut self) {
        self.exchange.line.aborted = true;
        self.finish();
    }
}

/// An answer's body on its way to the browser, every part of it counted and
/// the exchange kept once it is through - or once the browser stops reading.
pub struct Recorded<S> {
    inner: S,
    trace: Option<Trace>,
    /// The answer has no body by protocol (HEAD, 204, 304): a server that
    /// drops it unread has not been abandoned by the browser.
    bodiless: bool,
}

impl<S> Recorded<S> {
    pub fn new(inner: S, trace: Option<Trace>, bodiless: bool) -> Self {
        Self { inner, trace, bodiless }
    }
}

impl<S> Stream for Recorded<S>
where
    S: Stream<Item = reqwest::Result<Bytes>> + Unpin,
{
    type Item = reqwest::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        let polled = Pin::new(&mut this.inner).poll_next(cx);
        match &polled {
            Poll::Ready(Some(Ok(chunk))) => {
                if let Some(trace) = this.trace.as_mut() {
                    trace.received(chunk);
                }
            }
            Poll::Ready(Some(Err(err))) => {
                if let Some(trace) = this.trace.take() {
                    trace.failed(&format!("the stand broke off its answer: {}", reason(err)));
                }
            }
            Poll::Ready(None) => {
                if let Some(trace) = this.trace.take() {
                    trace.finish();
                }
            }
            Poll::Pending => {}
        }
        polled
    }
}

impl<S> Drop for Recorded<S> {
    fn drop(&mut self) {
        if let Some(trace) = self.trace.take() {
            if self.bodiless { trace.finish() } else { trace.aborted() }
        }
    }
}

/// What went wrong with a request to a stand, cause by cause, without the
/// address: reqwest names the whole URL, query and all, and the query may
/// hold a secret the log would otherwise keep.
pub fn reason(err: &reqwest::Error) -> String {
    use std::error::Error;
    let mut words = vec![err.to_string().split(" for url (").next().unwrap_or_default().to_string()];
    let mut source = err.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !words.iter().any(|word| word.contains(&text)) {
            words.push(text);
        }
        source = cause.source();
    }
    words.join(": ")
}

// --- what counts as a secret ------------------------------------------------------

/// Words that make a name a secret's, wherever they stand in it: `api_key`,
/// `X-Auth-Token`, `sessionId`, `client_secret`.
const SECRET_WORDS: [&str; 22] = [
    "password",
    "passwd",
    "pwd",
    "pass",
    "passphrase",
    "secret",
    "token",
    "auth",
    "authorization",
    "cookie",
    "session",
    "sessionid",
    "sid",
    "csrf",
    "xsrf",
    "otp",
    "apikey",
    "credential",
    "credentials",
    "signature",
    "jwt",
    "bearer",
];

/// Parts that make a name a secret's even run together, without a separator
/// to find them by: `accesstoken`, `refreshtoken`, `userpassword`.
const SECRET_PARTS: [&str; 10] = [
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "csrf",
    "xsrf",
    "sessionid",
    "credential",
    "signature",
];

/// Two words that make a secret together and not apart: `api key`,
/// `private key`, `access key`.
const SECRET_PAIRS: [(&str, &str); 3] = [("api", "key"), ("private", "key"), ("access", "key")];

/// Whether `name` - of a header, a query parameter or a field - names a secret.
pub fn secret_name(name: &str) -> bool {
    let words = words(name);
    if words.iter().any(|word| SECRET_WORDS.contains(&word.as_str())) {
        return true;
    }
    if words.windows(2).any(|pair| SECRET_PAIRS.contains(&(pair[0].as_str(), pair[1].as_str()))) {
        return true;
    }
    let joined: String = name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    SECRET_PARTS.iter().any(|part| joined.contains(part))
}

/// A name cut into lower-case words: at anything but a letter or a digit,
/// and where a lower-case letter meets an upper-case one.
fn words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            previous_lower = false;
            continue;
        }
        if c.is_uppercase() && previous_lower && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        previous_lower = c.is_lowercase() || c.is_ascii_digit();
        word.extend(c.to_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// A path or an address with the values of secret query parameters
/// replaced: `/cb?token=abc&page=2` -> `/cb?token=[redacted]&page=2`. The
/// values taken out go to `found`.
pub fn redact_query(target: &str, found: &mut Vec<String>) -> String {
    let Some((head, query)) = target.split_once('?') else {
        return target.to_string();
    };
    let (query, fragment) = match query.split_once('#') {
        Some((query, fragment)) => (query, Some(fragment)),
        None => (query, None),
    };
    let mut out = format!("{head}?{}", redact_pairs(query, found));
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// `a=1&token=2` with the values of secret names replaced, and taken to `found`.
pub fn redact_pairs(pairs: &str, found: &mut Vec<String>) -> String {
    pairs
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) if secret_name(&percent_decode(name)) => {
                found.push(value.to_string());
                found.push(percent_decode(value));
                format!("{name}={REDACTED}")
            }
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// `%5F` and `+` back to what they stand for, for matching a name; anything
/// that does not decode is left as it is.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'+' {
            out.push(b' ');
        } else if byte == b'%'
            && let Some(decoded) = bytes.get(at + 1..at + 3).and_then(hex_pair)
        {
            out.push(decoded);
            at += 2;
        } else {
            out.push(byte);
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Everything but the unreserved characters of RFC 3986 as `%XX`, for a
/// value in a query.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Two hex digits as the byte they spell.
fn hex_pair(pair: &[u8]) -> Option<u8> {
    let high = char::from(pair[0]).to_digit(16)?;
    let low = char::from(pair[1]).to_digit(16)?;
    u8::try_from(high * 16 + low).ok()
}

/// Headers as the HAR shows them: every name, and the values of secrets
/// replaced - and taken to `found`. Cookies keep their names, a `Set-Cookie`
/// its attributes too.
pub fn sanitized_headers(headers: &HeaderMap, found: &mut Vec<String>) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = name.as_str();
            let value = String::from_utf8_lossy(value.as_bytes());
            let value = match name {
                "cookie" => redact_cookie(&value, found),
                "set-cookie" => redact_set_cookie(&value, found),
                "location" | "referer" | "content-location" => redact_query(&value, found),
                _ if secret_name(name) => {
                    // `Bearer eyJ...`: the credential alone may turn up elsewhere.
                    if let Some((_, credential)) = value.split_once(' ') {
                        found.push(credential.trim().to_string());
                    }
                    found.push(value.into_owned());
                    REDACTED.to_string()
                }
                _ => value.into_owned(),
            };
            (name.to_string(), value)
        })
        .collect()
}

/// `a=1; b=2` -> `a=[redacted]; b=[redacted]`.
pub fn redact_cookie(value: &str, found: &mut Vec<String>) -> String {
    value
        .split(';')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) => {
                found.push(value.trim().to_string());
                format!("{}={REDACTED}", name.trim())
            }
            None => format!("{pair}={REDACTED}"),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// `sid=abc; Path=/; HttpOnly` -> `sid=[redacted]; Path=/; HttpOnly`.
pub fn redact_set_cookie(value: &str, found: &mut Vec<String>) -> String {
    let (pair, attributes) = value.split_once(';').unwrap_or((value, ""));
    let (name, secret) = pair.split_once('=').unwrap_or((pair, ""));
    found.push(secret.trim().to_string());
    let name = name.trim();
    if attributes.is_empty() {
        format!("{name}={REDACTED}")
    } else {
        format!("{name}={REDACTED};{attributes}")
    }
}

/// The names of the cookies in a `Cookie` header, or the one a `Set-Cookie`
/// sets.
pub fn cookie_names(value: &str, set: bool) -> Vec<String> {
    let pairs: Vec<&str> = if set {
        value.split(';').take(1).collect()
    } else {
        value.split(';').collect()
    };
    pairs
        .into_iter()
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| pair.split_once('=').map_or(pair, |(name, _)| name).trim().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_a_secret_by_its_words() {
        for name in [
            "password",
            "Password",
            "user_password",
            "newPassword",
            "passwd",
            "pwd",
            "client_secret",
            "access_token",
            "accessToken",
            "accesstoken",
            "refresh-token",
            "X-Auth-Token",
            "x-csrf-token",
            "X-XSRF-TOKEN",
            "x-api-key",
            "apiKey",
            "api_key",
            "private_key",
            "sessionId",
            "JSESSIONID",
            "sid",
            "otp",
            "authorization",
            "jwt",
        ] {
            assert!(secret_name(name), "{name} was not taken for a secret");
        }
        for name in [
            "author",
            "page",
            "user",
            "email",
            "key",
            "status",
            "passive",
            "description",
            "id",
            "sidebar",
            "code",
        ] {
            assert!(!secret_name(name), "{name} was taken for a secret");
        }
    }

    #[test]
    fn a_query_loses_the_values_of_its_secrets_only() {
        let redact = |target: &str| redact_query(target, &mut Vec::new());
        assert_eq!(redact("/api/users?page=2&size=10"), "/api/users?page=2&size=10");
        assert_eq!(redact("/cb?token=abc&page=2"), "/cb?token=[redacted]&page=2");
        assert_eq!(redact("/cb?access%5Ftoken=abc"), "/cb?access%5Ftoken=[redacted]");
        assert_eq!(
            redact("https://stand.example.com/sse?api_key=1#top"),
            "https://stand.example.com/sse?api_key=[redacted]#top"
        );
        assert_eq!(redact("/flag?debug"), "/flag?debug");
        assert_eq!(redact("/plain"), "/plain");
        let mut found = Vec::new();
        redact_query("/cb?token=a%2Fb", &mut found);
        assert_eq!(found, ["a%2Fb", "a/b"], "the value is found as sent and as meant");
    }

    #[test]
    fn percent_decoding_leaves_what_does_not_decode() {
        assert_eq!(percent_decode("access%5Ftoken"), "access_token");
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%4"), "%4");
        assert_eq!(percent_encode("my app/ü"), "my%20app%2F%C3%BC");
        assert_eq!(percent_decode(&percent_encode("my app/ü")), "my app/ü");
    }

    #[test]
    fn cookies_keep_their_names_and_lose_their_values() {
        let mut found = Vec::new();
        assert_eq!(redact_cookie("sid=abc123; theme=dark", &mut found), "sid=[redacted]; theme=[redacted]");
        assert_eq!(
            redact_set_cookie("sid=def456; Path=/; HttpOnly", &mut found),
            "sid=[redacted]; Path=/; HttpOnly"
        );
        assert_eq!(redact_set_cookie("sid=abc123", &mut found), "sid=[redacted]");
        assert_eq!(found, ["abc123", "dark", "def456", "abc123"]);
        assert_eq!(cookie_names("sid=abc123; theme=dark", false), ["sid", "theme"]);
        assert_eq!(cookie_names("sid=abc123; Path=/", true), ["sid"]);
    }

    #[test]
    fn headers_are_taken_with_their_secrets_replaced() {
        let mut headers = HeaderMap::new();
        headers.insert("cookie", "sid=abc123".parse().unwrap());
        headers.insert("authorization", "Bearer eyJ.secret".parse().unwrap());
        headers.insert("x-csrf-token", "c5rf".parse().unwrap());
        headers.insert("referer", "http://localhost:7100/cb?token=abc".parse().unwrap());
        headers.insert("accept", "application/json".parse().unwrap());
        let mut found = Vec::new();
        let taken = sanitized_headers(&headers, &mut found);
        let text = format!("{taken:?}");
        for secret in ["abc123", "eyJ.secret", "c5rf", "token=abc"] {
            assert!(!text.contains(secret), "{secret} survived: {text}");
        }
        for secret in ["abc123", "eyJ.secret", "c5rf", "abc"] {
            assert!(found.iter().any(|value| value == secret), "{secret} was not found: {found:?}");
        }
        assert!(taken.contains(&("accept".into(), "application/json".into())));
        assert!(taken.contains(&("cookie".into(), "sid=[redacted]".into())));
    }

    fn line(app: &str, status: Option<u16>) -> Line {
        Line {
            at: 1_790_000_000_123,
            app: app.into(),
            server: Some("staging".into()),
            method: "GET".into(),
            path: "/api".into(),
            status,
            took: 12,
            total: 15,
            received: 3,
            ..Line::default()
        }
    }

    #[test]
    fn a_failure_is_no_answer_an_error_status_or_a_break() {
        assert!(!line("web", Some(200)).failed());
        assert!(!line("web", Some(302)).failed());
        assert!(line("web", Some(404)).failed());
        assert!(line("web", Some(502)).failed());
        assert!(line("web", None).failed());
        let mut broken = line("web", Some(200));
        broken.error = Some("the stand broke off its answer".into());
        assert!(broken.failed());
        let filter = Filter {
            app: Some("web".into()),
            failed: true,
        };
        assert!(filter.admits(&line("web", Some(500))));
        assert!(!filter.admits(&line("web", Some(200))));
        assert!(!filter.admits(&line("api", Some(500))));
    }

    /// The line on disk is small - nothing that says nothing is written -
    /// and the view has every key.
    #[test]
    fn a_line_is_written_short_and_read_back_whole() {
        let text = serde_json::to_string(&line("web", Some(200))).unwrap();
        assert!(!text.contains("websocket") && !text.contains("aborted") && !text.contains("error"), "{text}");
        let back: Line = serde_json::from_str(&text).unwrap();
        assert_eq!(back, line("web", Some(200)));
        let view = serde_json::to_value(RequestView::from(&back)).unwrap();
        assert_eq!(view["at"], "2026-09-21T14:13:20.123Z");
        assert_eq!(view["kind"], "http");
        assert_eq!(view["error"], serde_json::Value::Null);
        assert_eq!(view["failed"], false);
    }

    #[test]
    fn the_log_rotates_and_is_read_across_both_generations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let mut writer = Writer {
            path: path.clone(),
            file: None,
            size: 0,
        };
        writer.write(&line("old", Some(200))).unwrap();
        // As if the file had grown to its limit.
        writer.size = MAX_BYTES;
        let mut follower = Follower::at_end(path.clone());
        writer.write(&line("new", Some(500))).unwrap();
        assert!(rotated(&path).is_file(), "no previous generation");
        let all = read_at(&path, &Filter::default(), 10).unwrap();
        assert_eq!(all.iter().map(|l| l.app.as_str()).collect::<Vec<_>>(), ["old", "new"]);
        let last = read_at(&path, &Filter::default(), 1).unwrap();
        assert_eq!(last[0].app, "new");
        // The follower stood at the end of the old file and sees the new line.
        assert_eq!(follower.next().unwrap().iter().map(|l| l.app.as_str()).collect::<Vec<_>>(), ["new"]);
        assert!(follower.next().unwrap().is_empty());
    }

    /// A line half written is read once it is whole.
    #[test]
    fn a_half_written_line_waits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let whole = serde_json::to_string(&line("web", Some(200))).unwrap();
        std::fs::write(&path, format!("{whole}\n{}", &whole[..10])).unwrap();
        let (lines, position) = read_from(&path, 0).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(position, whole.len() as u64 + 1);
    }

    #[test]
    fn the_gateway_holds_only_so_many_exchanges_and_bytes() {
        let mut held = Held::default();
        for at in 0..(HELD as u64 + 5) {
            held.push(Exchange {
                line: Line { at, ..Line::default() },
                ..Exchange::default()
            });
        }
        assert_eq!(held.exchanges.len(), HELD);
        assert_eq!(held.exchanges.front().unwrap().line.at, 5);
        let big = |at| Exchange {
            line: Line { at, ..Line::default() },
            response_body: Captured {
                kept: vec![0; BODY_CAP],
                size: BODY_CAP as u64,
            },
            ..Exchange::default()
        };
        for at in 0..20 {
            held.push(big(1000 + at));
        }
        assert!(held.bytes <= HELD_BYTES, "{} bytes held", held.bytes);
        assert_eq!(held.exchanges.back().unwrap().line.at, 1019);
    }

    #[test]
    fn a_body_is_kept_up_to_its_cap_and_says_it_was_cut() {
        let mut body = Captured::default();
        body.take(&vec![1; BODY_CAP - 10]);
        body.take(&[2; 30]);
        assert_eq!(body.kept.len(), BODY_CAP);
        assert_eq!(body.size, BODY_CAP as u64 + 20);
        assert!(body.cut());
    }

    /// A trace that ends one way or another is kept, with its times.
    #[test]
    fn a_trace_is_kept_however_it_ends() {
        let log = Log::quiet();
        let mut trace = log.begin("web", &Method::GET, &"/x?token=1".parse().unwrap(), Version::HTTP_11);
        trace.bound("staging", "https://stand.example.com/x?token=1");
        trace.answered(200, Version::HTTP_11, &HeaderMap::new());
        trace.received(b"hello");
        trace.finish();
        log.begin("web", &Method::POST, &"/y".parse().unwrap(), Version::HTTP_11)
            .failed("stand 'staging' is unreachable");
        let held = log.held();
        let lines: Vec<&Line> = held.exchanges.iter().map(|e| &e.line).collect();
        assert_eq!(lines[0].path, "/x?token=[redacted]");
        assert_eq!(held.exchanges[0].url, "https://stand.example.com/x?token=[redacted]");
        assert_eq!(lines[0].received, 5);
        assert_eq!(lines[1].status, None);
        assert!(lines[1].failed());
    }
}
