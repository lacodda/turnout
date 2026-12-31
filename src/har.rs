//! The exchanges the gateway holds, as a HAR 1.2 file.
//!
//! HAR is what a browser's network panel exports and what a backend
//! developer opens: the request that failed, with its headers and body, and
//! what the stand said back. The gateway sees exactly that traffic, between
//! the app and its stand, with the stand's own cookies on it - so the file is
//! sanitized on the way out, as Chrome sanitizes its own export and a step
//! further (see [`crate::requests`]): what is named like a secret goes out as
//! `[redacted]`, and a body the rule cannot read through is left out with a
//! comment saying why.

use std::io::Read;

use serde_json::{Map, Value, json};

use crate::redact;
use crate::requests::{BODY_CAP, Captured, Exchange, REDACTED, cookie_names, iso8601_millis, redact_pairs};

/// What the file says about itself.
pub const SANITIZED: &str = "Sanitized by turnout: the values of cookies, of Authorization, and of every header, \
    query parameter and JSON or form field named like a secret (password, token, secret, session, ...) are [redacted]. \
    A body it could not read through is left out, with a comment saying why.";

/// The shortest value scrubbed wherever it turns up. A session id or a token
/// is far longer; a cookie that says `dark` or `1` is not worth blanking every
/// `dark` and `1` in the file for.
const SCRUBBED_FROM: usize = 6;

/// The HAR document of `exchanges`, oldest first.
///
/// Two passes: the entries are made, each sanitized by name, and every value
/// that sanitizing took out anywhere - a cookie, a header, a query parameter,
/// a field of a body - is then scrubbed from the whole file. A stand that
/// echoes its session cookie in a body, a token one answer hands out and the
/// next request sends in a field of another name: neither gets through.
pub fn build(exchanges: &[&Exchange]) -> Value {
    let mut found: Vec<String> = exchanges.iter().flat_map(|exchange| exchange.secrets.iter().cloned()).collect();
    let mut entries: Vec<Value> = exchanges.iter().map(|exchange| entry(exchange, &mut found)).collect();
    let mut secrets: Vec<String> = found
        .into_iter()
        .filter(|value| value.chars().count() >= SCRUBBED_FROM && value != REDACTED)
        .collect();
    // The longest first, so a secret that contains another goes whole.
    secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    secrets.dedup();
    for entry in &mut entries {
        scrub(entry, &secrets);
    }
    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "turnout", "version": env!("CARGO_PKG_VERSION") },
            "comment": SANITIZED,
            "pages": [],
            "entries": entries,
        }
    })
}

/// Replace every occurrence of a secret in every string of `value`.
fn scrub(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(text) => {
            for secret in secrets {
                if text.contains(secret.as_str()) {
                    *text = text.replace(secret.as_str(), REDACTED);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| scrub(item, secrets)),
        Value::Object(fields) => fields.values_mut().for_each(|field| scrub(field, secrets)),
        _ => {}
    }
}

fn entry(exchange: &Exchange, found: &mut Vec<String>) -> Value {
    let line = &exchange.line;
    let url = if exchange.url.is_empty() { &line.path } else { &exchange.url };
    let mut request = json!({
        "method": line.method,
        "url": url,
        "httpVersion": exchange.request_version,
        "cookies": cookies(&exchange.request_headers, "cookie", false),
        "headers": headers(&exchange.request_headers),
        "queryString": query(url),
        "headersSize": -1,
        "bodySize": exchange.request_body.size,
    });
    if exchange.request_body.size > 0 {
        let body = content(&exchange.request_body, &exchange.request_headers, found);
        let mut post = Map::new();
        post.insert("mimeType".into(), json!(header(&exchange.request_headers, "content-type").unwrap_or_default()));
        // A request body has no encoding in HAR: a binary one is described.
        match (body.text, body.encoding) {
            (Some(text), None) => {
                post.insert("text".into(), json!(text));
            }
            (Some(_), Some(_)) => {
                post.insert("text".into(), json!(""));
                post.insert(
                    "comment".into(),
                    json!(format!("{} bytes of binary data - left out", exchange.request_body.size)),
                );
            }
            (None, _) => {
                post.insert("text".into(), json!(""));
            }
        }
        if let Some(comment) = body.comment {
            post.insert("comment".into(), json!(comment));
        }
        request["postData"] = Value::Object(post);
    }

    let response = match line.status {
        Some(status) => {
            let body = content(&exchange.response_body, &exchange.response_headers, found);
            let mut content = Map::new();
            content.insert("size".into(), json!(body.size));
            content.insert(
                "mimeType".into(),
                json!(header(&exchange.response_headers, "content-type").unwrap_or_else(|| "x-unknown".to_string())),
            );
            if let Some(text) = body.text {
                content.insert("text".into(), json!(text));
            }
            if let Some(encoding) = body.encoding {
                content.insert("encoding".into(), json!(encoding));
            }
            if let Some(comment) = body.comment {
                content.insert("comment".into(), json!(comment));
            }
            json!({
                "status": status,
                "statusText": axum::http::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or_default(),
                "httpVersion": exchange.response_version.unwrap_or("HTTP/1.1"),
                "cookies": cookies(&exchange.response_headers, "set-cookie", true),
                "headers": headers(&exchange.response_headers),
                "content": content,
                "redirectURL": header(&exchange.response_headers, "location").unwrap_or_default(),
                "headersSize": -1,
                "bodySize": exchange.response_body.size,
            })
        }
        // No answer: the shape a browser writes for a request that failed.
        None => json!({
            "status": 0,
            "statusText": "",
            "httpVersion": "",
            "cookies": [],
            "headers": [],
            "content": { "size": 0, "mimeType": "x-unknown" },
            "redirectURL": "",
            "headersSize": -1,
            "bodySize": -1,
        }),
    };

    let mut entry = json!({
        "startedDateTime": iso8601_millis(line.at),
        "time": line.total,
        "request": request,
        "response": response,
        "cache": {},
        "timings": {
            "blocked": -1,
            "dns": -1,
            "connect": -1,
            "ssl": -1,
            "send": 0,
            "wait": line.took,
            "receive": line.total.saturating_sub(line.took),
        },
        "_app": line.app,
        "_server": line.server,
    });
    // The field Chrome writes for a request that did not complete.
    if let Some(error) = &line.error {
        entry["_error"] = json!(error);
    }
    if line.aborted {
        entry["comment"] = json!("the browser went away before the answer was through");
    }
    entry
}

fn headers(list: &[(String, String)]) -> Value {
    Value::Array(list.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect())
}

/// The cookies a `Cookie` or `Set-Cookie` header names; the values are the
/// jar's and stay with it.
fn cookies(list: &[(String, String)], name: &str, set: bool) -> Value {
    Value::Array(
        list.iter()
            .filter(|(header, _)| header == name)
            .flat_map(|(_, value)| cookie_names(value, set))
            .map(|cookie| json!({ "name": cookie, "value": REDACTED }))
            .collect(),
    )
}

fn header(list: &[(String, String)], name: &str) -> Option<String> {
    list.iter().find(|(header, _)| header == name).map(|(_, value)| value.clone())
}

fn query(url: &str) -> Value {
    let Some((_, query)) = url.split_once('?') else {
        return json!([]);
    };
    let query = query.split('#').next().unwrap_or_default();
    Value::Array(
        query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                json!({ "name": name, "value": value })
            })
            .collect(),
    )
}

/// A body as the HAR carries it.
#[derive(Debug, Default, PartialEq)]
struct Content {
    text: Option<String>,
    encoding: Option<&'static str>,
    comment: Option<String>,
    size: u64,
}

impl Content {
    fn left_out(size: u64, why: impl Into<String>) -> Self {
        Self {
            size,
            comment: Some(why.into()),
            ..Self::default()
        }
    }
}

/// How much a compressed body may grow to when it is read for the HAR.
const INFLATED_CAP: usize = 4 * BODY_CAP;

/// What of `body` can go into the file, by the headers it came with; the
/// values sanitizing took out go to `found`.
fn content(body: &Captured, headers: &[(String, String)], found: &mut Vec<String>) -> Content {
    if body.size == 0 {
        return Content::default();
    }
    let mime = header(headers, "content-type").unwrap_or_default().to_ascii_lowercase();
    let (mut bytes, mut whole) = (body.kept.clone(), !body.cut());
    let codings = header(headers, "content-encoding").unwrap_or_default().to_ascii_lowercase();
    // Listed in the order they were applied: the last one comes off first.
    for coding in codings
        .split(',')
        .map(str::trim)
        .rev()
        .filter(|coding| !coding.is_empty() && *coding != "identity")
    {
        let Some((read, to_the_end)) = decode(coding, &bytes) else {
            return Content::left_out(body.size, format!("compressed with {coding}, which turnout does not read - left out"));
        };
        (bytes, whole) = (read, whole && to_the_end);
    }
    let size = bytes.len() as u64;
    let cut = (!whole).then(|| format!("cut at {} - the gateway keeps the first part of a body", crate::progress::human_bytes(size)));
    let text = |text: String| Content {
        text: Some(text),
        encoding: None,
        comment: cut.clone(),
        size,
    };

    if mime.starts_with("multipart/") {
        // The boundary keeps its case, which `mime` has lost.
        let content_type = header(headers, "content-type").unwrap_or_default();
        return match redact::multipart(&bytes, &content_type, found) {
            Some(parts) => text(parts),
            None => Content::left_out(
                size,
                "a multipart body without the boundary its header names - left out, as its parts cannot be checked for secrets",
            ),
        };
    }
    let (json, form) = (mime.contains("json"), mime.contains("x-www-form-urlencoded"));
    // A body cut in the middle of a character is still text.
    let read = if whole {
        std::str::from_utf8(&bytes).ok()
    } else {
        redact::text_so_far(&bytes)
    };
    let Some(read) = read else {
        if json || form {
            return Content::left_out(size, "not UTF-8 - left out, as its fields cannot be checked for secrets");
        }
        return Content {
            text: Some(base64(&bytes)),
            encoding: Some("base64"),
            comment: cut,
            size,
        };
    };
    if form {
        return text(redact_pairs(read, found));
    }
    if json || read.trim_start().starts_with(['{', '[']) {
        return match redact::json_text(read, found) {
            Some(checked) => text(checked),
            None if json => Content::left_out(size, "not JSON, though it says so - left out, as its fields cannot be checked for secrets"),
            None => text(read.to_string()),
        };
    }
    text(read.to_string())
}

/// `bytes` with one content coding taken off, and whether they were read to
/// the end; `None` for a coding turnout does not read.
fn decode(coding: &str, bytes: &[u8]) -> Option<(Vec<u8>, bool)> {
    Some(match coding {
        "gzip" | "x-gzip" => inflate(flate2::read::MultiGzDecoder::new(bytes)),
        "deflate" => {
            // Meant to be zlib-wrapped; some servers send raw deflate.
            let (read, whole) = inflate(flate2::read::ZlibDecoder::new(bytes));
            if read.is_empty() {
                inflate(flate2::read::DeflateDecoder::new(bytes))
            } else {
                (read, whole)
            }
        }
        "br" => inflate(brotli_decompressor::Decompressor::new(bytes, 8192)),
        "zstd" => {
            // One frame, as a rule, but the format allows several in a row.
            let mut rest = bytes;
            let mut out = Vec::new();
            while !rest.is_empty() {
                let Ok(frame) = ruzstd::decoding::StreamingDecoder::new(&mut rest) else {
                    return Some((out, false));
                };
                let (read, whole) = inflate(frame);
                out.extend(read);
                if !whole || out.len() >= INFLATED_CAP {
                    out.truncate(INFLATED_CAP);
                    return Some((out, whole && rest.is_empty()));
                }
            }
            (out, true)
        }
        _ => return None,
    })
}

/// Read a decoder to its end, or to [`INFLATED_CAP`]; whether it got to the
/// end. A body that was cut ends in an error halfway: what came before it is
/// still worth having.
fn inflate(mut reader: impl Read) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return (out, true),
            Ok(read) => {
                out.extend_from_slice(&buffer[..read]);
                if out.len() >= INFLATED_CAP {
                    out.truncate(INFLATED_CAP);
                    return (out, false);
                }
            }
            Err(_) => return (out, false),
        }
    }
}

/// Standard base64 with padding, for a binary body in the file.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(triple[0]) << 16) | (u32::from(triple[1]) << 8) | u32::from(triple[2]);
        for at in 0..4 {
            if at <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * at)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Line;

    #[test]
    fn base64_is_the_standard_one() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    fn body(bytes: &[u8]) -> Captured {
        Captured {
            kept: bytes.to_vec(),
            size: bytes.len() as u64,
        }
    }

    fn typed(mime: &str) -> Vec<(String, String)> {
        vec![("content-type".to_string(), mime.to_string())]
    }

    #[test]
    fn json_and_form_bodies_lose_the_values_of_their_secrets() {
        let mut found = Vec::new();
        let json = content(
            &body(br#"{"user":"me","password":"hunter2","nested":{"access_token":"abc","items":[{"apiKey":"k"}]}}"#),
            &typed("application/json"),
            &mut found,
        );
        assert_eq!(found, ["abc", "k", "hunter2"]);
        let text = json.text.unwrap();
        for secret in ["hunter2", "abc", "\"k\""] {
            assert!(!text.contains(secret), "{secret} survived: {text}");
        }
        assert!(text.contains(r#""user":"me""#), "{text}");
        let form = content(&body(b"login=me&password=hunter2"), &typed("application/x-www-form-urlencoded"), &mut found);
        assert_eq!(form.text.unwrap(), "login=me&password=[redacted]");
    }

    #[test]
    fn what_cannot_be_checked_is_left_out() {
        let found = &mut Vec::new();
        let coded = |coding: &str| {
            let mut headers = typed("application/json");
            headers.push(("content-encoding".into(), coding.into()));
            headers
        };
        for (sent, headers, why) in [
            (&b"--x\r\n\r\nhunter2\r\n--x--"[..], typed("multipart/form-data"), "multipart"),
            (b"{password: hunter2}", typed("application/json"), "not JSON"),
            // `пароль=...` as a page in windows-1251 sends it.
            (b"password=\xef\xe0\xf0", typed("application/x-www-form-urlencoded"), "not UTF-8"),
            (b"{\"password\":\"\xef\xe0\xf0\"}", typed("application/json"), "not UTF-8"),
            (b"whatever", coded("snappy"), "compressed with snappy"),
        ] {
            let left = content(&body(sent), &headers, found);
            assert_eq!((left.text, left.encoding), (None, None), "{why}");
            let comment = left.comment.unwrap();
            assert!(comment.contains(why), "{comment}");
        }
    }

    /// The gateway keeps the first megabyte of a body: what is there of its
    /// JSON is shown, checked field by field, wherever the cut fell - inside a
    /// character too, which used to send the whole text out as binary,
    /// unchecked.
    #[test]
    fn json_cut_short_is_shown_without_its_secrets() {
        let whole = "{\"password\":\"hunter2\",\"name\":\"é".as_bytes();
        for kept in [whole, &whole[..whole.len() - 1], &whole[..20]] {
            let cut = Captured {
                kept: kept.to_vec(),
                size: 5_000_000,
            };
            for mime in ["application/json", "text/plain"] {
                let read = content(&cut, &typed(mime), &mut Vec::new());
                let text = read.text.expect("the first part of it is shown");
                assert_eq!(read.encoding, None);
                assert!(text.starts_with("{\"password\":\"[redacted]\"") && !text.contains("hunt"), "{text}");
                assert!(read.comment.unwrap().starts_with("cut at"));
            }
        }
    }

    #[test]
    fn a_gzipped_body_is_read_and_then_checked() {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(br#"{"token":"abc","ok":true}"#).unwrap();
        let mut headers = typed("application/json");
        headers.push(("content-encoding".into(), "gzip".into()));
        let read = content(&body(&encoder.finish().unwrap()), &headers, &mut Vec::new());
        assert_eq!(read.text.as_deref(), Some(r#"{"ok":true,"token":"[redacted]"}"#));
        assert_eq!(read.comment, None);
    }

    fn unhex(hex: &str) -> Vec<u8> {
        (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap()).collect()
    }

    /// `{"token":"abc-def-ghi","items":[{"id":0,"name":"user number 0",...` for
    /// twelve users, compressed by the C libraries Node is built with.
    const BROTLI: &str = "\
         1b4c02202c0b78c315f26b9ee1ba75358d62b184c7af45f6ccfaeae0907c1c6cf5894b32b1b30a4b4b1d96ae2a436b9196b1b420b273ff\
         a678a0ff1487564869b031b61c3f8c669d2dff408bf50b2d9e7c82c6b480386f844d044da19d176019b11be730c16992cb14b7691e33bc\
         66f9cc9d45ae448442d507\
         ";
    const ZSTD: &str = "\
         28b52ffd604d018d04004286161b70d739c60577aa2ead0dadbc23e5f4ff22b8ae9b99b12951554f095340b56918665914254910e4380c\
         4335a7c707d73f30f82ca70bf5eeb4e8d47b14bd7e5bce59ac216609b08eda21739a110684e010f138cb6bf782015a0a1700d33b83f4d6\
         10bdcb412f85815ac077a066e013501ff818a8057c076a063e01f5818f815ac077a066e013501ff8cc89838a02\
         ";

    /// What browsers ask a stand for today, and a modern proxy answers with.
    #[test]
    fn brotli_and_zstd_are_read_and_then_checked() {
        let coded = |coding: &str| {
            let mut headers = typed("application/json");
            headers.push(("content-encoding".into(), coding.into()));
            headers
        };
        let two_frames = [unhex(ZSTD), unhex(ZSTD)].concat();
        for (coding, sent, times) in [("br", unhex(BROTLI), 1), ("zstd", unhex(ZSTD), 1), ("zstd", two_frames, 2)] {
            let read = content(&body(&sent), &coded(coding), &mut Vec::new());
            let text = read.text.unwrap_or_else(|| panic!("{coding}: {:?}", read.comment));
            assert_eq!(read.comment, None, "{coding}");
            assert_eq!(text.matches("\"name\":\"user number 11\"").count(), times, "{coding}: {text}");
            assert_eq!(text.matches("\"token\":\"[redacted]\"").count(), times, "{coding}: {text}");

            // Cut on the way: whatever comes out of it is checked, and says so.
            for end in (1..sent.len()).step_by(7) {
                let cut = Captured {
                    kept: sent[..end].to_vec(),
                    size: 5_000_000,
                };
                let read = content(&cut, &coded(coding), &mut Vec::new());
                assert!(read.comment.is_some(), "{coding} cut at {end} passes for whole");
                assert!(!read.text.unwrap_or_default().contains("def"), "{coding} cut at {end}");
            }
        }
        // Applied one over the other: the last one named comes off first.
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&unhex(BROTLI)).unwrap();
        let read = content(&body(&encoder.finish().unwrap()), &coded("br, gzip"), &mut Vec::new());
        assert!(read.text.unwrap().contains("user number 11"));
    }

    #[test]
    fn a_form_with_files_is_shown_part_by_part() {
        let read = content(
            &body(b"--Xy\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nhunter2\r\n--Xy\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nHello\r\n--Xy--\r\n"),
            &typed("multipart/form-data; boundary=Xy"),
            &mut Vec::new(),
        );
        let text = read.text.unwrap();
        assert!(text.contains("Hello") && text.contains("[redacted]") && !text.contains("hunter2"), "{text}");
    }

    #[test]
    fn a_binary_body_travels_as_base64_and_a_cut_one_says_so() {
        let binary = content(&body(&[0xff, 0xfe, 0x00]), &typed("application/octet-stream"), &mut Vec::new());
        assert_eq!(binary.text.as_deref(), Some("//4A"));
        assert_eq!(binary.encoding, Some("base64"));
        let cut = Captured {
            kept: b"plain text".to_vec(),
            size: 5000,
        };
        let cut = content(&cut, &typed("text/plain"), &mut Vec::new());
        assert_eq!(cut.text.as_deref(), Some("plain text"));
        assert!(cut.comment.unwrap().starts_with("cut at"));
    }

    /// A value sanitizing took out once is taken out wherever it turns up:
    /// the session cookie a stand echoes in a body, the token one answer
    /// hands out and the next request sends under another name.
    #[test]
    fn a_secret_found_once_is_scrubbed_everywhere() {
        let echo = Exchange {
            line: Line {
                status: Some(200),
                ..Line::default()
            },
            response_headers: typed("text/plain"),
            response_body: body(b"you sent sid=abc123"),
            secrets: vec!["abc123".into(), "1".into()],
            ..Exchange::default()
        };
        let login = Exchange {
            line: Line {
                status: Some(200),
                ..Line::default()
            },
            response_headers: typed("application/json"),
            response_body: body(br#"{"access_token":"t0k3n-34"}"#),
            ..Exchange::default()
        };
        let next = Exchange {
            line: Line {
                status: Some(200),
                ..Line::default()
            },
            request_headers: typed("application/json"),
            request_body: body(br#"{"key":"t0k3n-34","page":1}"#),
            ..Exchange::default()
        };
        let har = build(&[&echo, &login, &next]);
        let text = har.to_string();
        assert!(!text.contains("abc123") && !text.contains("t0k3n"), "{text}");
        assert_eq!(har["log"]["entries"][0]["response"]["content"]["text"], "you sent sid=[redacted]");
        // `1` was found too, and is too short to blank everywhere: `page` keeps it.
        assert_eq!(har["log"]["entries"][2]["request"]["postData"]["text"], r#"{"key":"[redacted]","page":1}"#);
    }

    #[test]
    fn an_entry_names_cookies_but_never_their_values() {
        let exchange = Exchange {
            line: Line {
                at: 1_790_000_000_123,
                app: "web".into(),
                server: Some("staging".into()),
                method: "POST".into(),
                path: "/api/login?next=/".into(),
                status: Some(200),
                took: 30,
                total: 42,
                sent: 20,
                received: 2,
                ..Line::default()
            },
            url: "https://staging.example.com/api/login?next=/".into(),
            request_version: "HTTP/1.1",
            request_headers: vec![("cookie".into(), "sid=[redacted]".into()), ("content-type".into(), "application/json".into())],
            request_body: body(br#"{"user":"me","password":"x"}"#),
            response_version: Some("HTTP/1.1"),
            response_headers: vec![("set-cookie".into(), "sid=[redacted]; Path=/".into())],
            response_body: body(b"ok"),
            secrets: Vec::new(),
        };
        let har = build(&[&exchange]);
        let entry = &har["log"]["entries"][0];
        assert_eq!(entry["startedDateTime"], "2026-09-21T14:13:20.123Z");
        assert_eq!(entry["request"]["cookies"][0], json!({ "name": "sid", "value": "[redacted]" }));
        assert_eq!(entry["response"]["cookies"][0]["name"], "sid");
        assert_eq!(entry["request"]["queryString"][0], json!({ "name": "next", "value": "/" }));
        assert_eq!(entry["request"]["postData"]["text"], r#"{"password":"[redacted]","user":"me"}"#);
        assert_eq!(entry["response"]["content"]["text"], "ok");
        assert_eq!(entry["response"]["statusText"], "OK");
        assert_eq!(entry["timings"]["receive"], 12);
        assert_eq!(entry["_server"], "staging");
    }
}
