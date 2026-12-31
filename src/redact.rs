//! Taking secrets out of a body by the names of its fields.
//!
//! The rule is [`secret_name`]'s for every shape: JSON whole or cut short, and
//! the parts of a multipart form. What a rule cannot follow it does not let
//! through - the caller leaves the body out and says so.

use serde_json::{Value, json};

use crate::requests::{REDACTED, percent_decode, secret_name};

/// A JSON text with the values of the fields named like secrets replaced;
/// what they held goes to `found`. `None` when it is not JSON.
///
/// A whole document is parsed and written again. One that was cut short -
/// the gateway keeps the first megabyte of a body - and one that is a value
/// per line are read by [`Scan`], which follows the text as far as it goes.
pub fn json_text(text: &str, found: &mut Vec<String>) -> Option<String> {
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) => {
            json_value(&mut value, found);
            Some(value.to_string())
        }
        Err(_) => Scan::over(text, found),
    }
}

/// [`json_text`] at any depth of a parsed value.
fn json_value(value: &mut Value, found: &mut Vec<String>) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields.iter_mut() {
                if secret_name(name) {
                    leaves(field, found);
                    *field = json!(REDACTED);
                } else {
                    json_value(field, found);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| json_value(item, found)),
        _ => {}
    }
}

/// Every string and number under `value`, as text.
fn leaves(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) => found.push(text.clone()),
        Value::Number(number) => found.push(number.to_string()),
        Value::Array(items) => items.iter().for_each(|item| leaves(item, found)),
        Value::Object(fields) => fields.values().for_each(|field| leaves(field, found)),
        _ => {}
    }
}

/// Whether the text went on after what was read, or ended there - which for
/// a body cut short may be anywhere.
#[derive(Clone, Copy, PartialEq)]
enum Read {
    Whole,
    Cut,
}

/// Reads JSON that may stop at any point, copying it out as it goes, with the
/// values of secret fields left behind.
///
/// Strict about everything else: at the first thing that is not JSON it gives
/// up, because from there on a field's name can no longer be trusted to be
/// one. `None` out of its methods is that.
struct Scan<'t, 'f> {
    text: &'t str,
    at: usize,
    out: String,
    /// The value being read belongs to a secret field: nothing of it is
    /// copied, and its strings and numbers go to `found`.
    hidden: bool,
    found: &'f mut Vec<String>,
}

/// As deep as `serde_json` goes itself: a body is not worth a stack overflow.
const DEPTH: usize = 128;

impl<'t, 'f> Scan<'t, 'f> {
    /// One value, several one after another, or the beginning of either.
    fn over(text: &'t str, found: &'f mut Vec<String>) -> Option<String> {
        let mut scan = Scan {
            text,
            at: 0,
            out: String::with_capacity(text.len()),
            hidden: false,
            found,
        };
        scan.blanks();
        while scan.next().is_some() {
            if scan.value(0)? == Read::Cut {
                break;
            }
            scan.blanks();
        }
        (!scan.out.trim().is_empty()).then_some(scan.out)
    }

    fn next(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn copy(&mut self, from: usize) {
        if !self.hidden {
            self.out.push_str(&self.text[from..self.at]);
        }
    }

    fn blanks(&mut self) {
        let from = self.at;
        while matches!(self.next(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.at += 1;
        }
        self.copy(from);
    }

    /// Step over `byte`, or say that something else is there.
    fn take(&mut self, byte: u8) -> Option<()> {
        (self.next()? == byte).then(|| {
            self.at += 1;
            self.copy(self.at - 1);
        })
    }

    fn value(&mut self, depth: usize) -> Option<Read> {
        if depth > DEPTH {
            return None;
        }
        match self.next() {
            None => Some(Read::Cut),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => {
                let from = self.at;
                let (text, read) = self.string();
                if self.hidden {
                    self.found.push(text);
                }
                self.copy(from);
                Some(read)
            }
            Some(_) => self.word(),
        }
    }

    /// A number, `true`, `false` or `null`.
    fn word(&mut self) -> Option<Read> {
        let from = self.at;
        while matches!(self.next(), Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'+' | b'-' | b'.')) {
            self.at += 1;
        }
        let word = &self.text[from..self.at];
        let ended = self.next().is_none();
        let whole = matches!(word, "true" | "false" | "null") || serde_json::from_str::<serde_json::Number>(word).is_ok();
        let begun = ended && !word.is_empty() && (["true", "false", "null"].iter().any(|name| name.starts_with(word)) || number_begun(word));
        if !whole && !begun {
            return None;
        }
        if self.hidden && !matches!(word, "true" | "false" | "null") {
            self.found.push(word.to_string());
        }
        self.copy(from);
        Some(if ended && !whole { Read::Cut } else { Read::Whole })
    }

    /// Step over a string; what it says, and whether its closing quote is
    /// there. Copies nothing: a name is looked at before it is let through.
    fn string(&mut self) -> (String, Read) {
        let from = self.at;
        self.at += 1;
        while let Some(byte) = self.next() {
            match byte {
                b'"' => {
                    self.at += 1;
                    let raw = &self.text[from..self.at];
                    return (serde_json::from_str(raw).unwrap_or_else(|_| raw[1..raw.len() - 1].to_string()), Read::Whole);
                }
                // The escaped character may be the one the text was cut in
                // front of.
                b'\\' => self.at = self.text.len().min(self.at + 2),
                _ => self.at += 1,
            }
        }
        // A backslash in front of a wider character lands inside it.
        while !self.text.is_char_boundary(self.at) {
            self.at += 1;
        }
        (self.text[from + 1..self.at].to_string(), Read::Cut)
    }

    fn array(&mut self, depth: usize) -> Option<Read> {
        self.take(b'[')?;
        self.blanks();
        if self.next() == Some(b']') {
            self.take(b']')?;
            return Some(Read::Whole);
        }
        loop {
            self.blanks();
            if self.value(depth + 1)? == Read::Cut {
                return Some(Read::Cut);
            }
            self.blanks();
            match self.next() {
                None => return Some(Read::Cut),
                Some(b',') => self.take(b',')?,
                Some(_) => {
                    self.take(b']')?;
                    return Some(Read::Whole);
                }
            }
        }
    }

    fn object(&mut self, depth: usize) -> Option<Read> {
        self.take(b'{')?;
        self.blanks();
        if self.next() == Some(b'}') {
            self.take(b'}')?;
            return Some(Read::Whole);
        }
        loop {
            self.blanks();
            match self.next() {
                None => return Some(Read::Cut),
                Some(b'"') => {}
                Some(_) => return None,
            }
            let from = self.at;
            let (name, read) = self.string();
            self.copy(from);
            self.blanks();
            if read == Read::Cut || self.next().is_none() {
                return Some(Read::Cut);
            }
            self.take(b':')?;
            self.blanks();
            let secret = !self.hidden && secret_name(&name) && self.next().is_some();
            if secret {
                self.out.push_str(&json!(REDACTED).to_string());
                self.hidden = true;
            }
            let read = self.value(depth + 1)?;
            if secret {
                self.hidden = false;
            }
            if read == Read::Cut {
                return Some(Read::Cut);
            }
            self.blanks();
            match self.next() {
                None => return Some(Read::Cut),
                Some(b',') => self.take(b',')?,
                Some(_) => {
                    self.take(b'}')?;
                    return Some(Read::Whole);
                }
            }
        }
    }
}

/// Whether `word` may be how a number begins: `-`, `1.`, `2e+`.
fn number_begun(word: &str) -> bool {
    serde_json::from_str::<serde_json::Number>(&format!("{word}0")).is_ok()
}

/// The `boundary` a multipart content type names.
fn boundary(content_type: &str) -> Option<String> {
    parameter(content_type, "boundary").filter(|boundary| !boundary.is_empty())
}

/// The value of a header's parameter: `name` of `form-data; name="a b"`.
///
/// A quoted value is read as browsers write it: a quote inside is `%22`, and
/// older clients put a backslash before it. RFC 5987's `name*=UTF-8''...` is
/// the same name spelt in percents.
fn parameter(header: &str, wanted: &str) -> Option<String> {
    let mut rest = header.split_once(';')?.1;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ';']);
        let (name, after) = rest.split_once('=')?;
        let name = name.trim();
        let (value, left) = match after.strip_prefix('"') {
            Some(quoted) => {
                let (mut value, mut escaped, mut end) = (String::new(), false, None);
                for (at, c) in quoted.char_indices() {
                    match c {
                        '"' if !escaped => {
                            end = Some(at + 1);
                            break;
                        }
                        '\\' if !escaped => escaped = true,
                        c => {
                            escaped = false;
                            value.push(c);
                        }
                    }
                }
                (value, &quoted[end?..])
            }
            None => {
                let end = after.find(';').unwrap_or(after.len());
                (after[..end].trim().to_string(), &after[end..])
            }
        };
        if name.eq_ignore_ascii_case(wanted) {
            return Some(value);
        }
        if name.strip_suffix('*').is_some_and(|name| name.eq_ignore_ascii_case(wanted)) {
            return value.rsplit_once('\'').map(|(_, name)| percent_decode(name));
        }
        rest = left;
    }
}

/// A multipart body as text, each part checked by the name its
/// `Content-Disposition` gives it; what secret parts held goes to `found`.
///
/// The text is the body as it was, headers and boundaries included, with a
/// note in the place of what is not shown: the value of a secret field, a
/// binary file, a part nothing can be said about. A body cut short ends in
/// the part it was cut in. `None` when no boundary is named, or none of it is
/// found in the body.
pub fn multipart(body: &[u8], content_type: &str, found: &mut Vec<String>) -> Option<String> {
    let delimiter = format!("--{}", boundary(content_type)?);
    let mut parts = split(body, delimiter.as_bytes());
    // What comes before the first boundary is for a reader without MIME.
    parts.next()?;
    let mut out = String::new();
    let mut any = false;
    for part in parts {
        any = true;
        out.push_str(&delimiter);
        if part.starts_with(b"--") {
            out.push_str("--\r\n");
            return Some(out);
        }
        out.push_str("\r\n");
        let part = part.strip_prefix(b"\r\n").or_else(|| part.strip_prefix(b"\n")).unwrap_or(part);
        let Some((headers, content)) = head_and_content(part) else {
            // Cut within the part's own headers.
            out.push_str("[cut here]");
            return Some(out);
        };
        out.push_str(&headers);
        out.push_str("\r\n\r\n");
        out.push_str(&part_text(&headers, content, found));
        out.push_str("\r\n");
    }
    any.then_some(out)
}

/// `body` between the delimiters.
fn split<'b>(body: &'b [u8], delimiter: &'b [u8]) -> impl Iterator<Item = &'b [u8]> {
    let mut rest = Some(body);
    std::iter::from_fn(move || {
        let body = rest?;
        match find(body, delimiter) {
            Some(at) => {
                rest = Some(&body[at + delimiter.len()..]);
                Some(&body[..at])
            }
            None => rest.take(),
        }
    })
}

fn find(body: &[u8], wanted: &[u8]) -> Option<usize> {
    body.windows(wanted.len()).position(|window| window == wanted)
}

/// A part's headers and what follows the blank line, without the line break
/// that belongs to the next boundary.
fn head_and_content(part: &[u8]) -> Option<(String, &[u8])> {
    let (at, blank) = [&b"\r\n\r\n"[..], b"\n\n"]
        .iter()
        .filter_map(|blank| find(part, blank).map(|at| (at, blank.len())))
        .min()?;
    let content = &part[at + blank..];
    let content = content.strip_suffix(b"\r\n").or_else(|| content.strip_suffix(b"\n")).unwrap_or(content);
    Some((String::from_utf8_lossy(&part[..at]).into_owned(), content))
}

/// What a part's content goes out as.
fn part_text(headers: &str, content: &[u8], found: &mut Vec<String>) -> String {
    let header = |wanted: &str| {
        headers.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case(wanted).then(|| value.trim().to_string())
        })
    };
    let Some(name) = header("content-disposition").and_then(|disposition| parameter(&disposition, "name").or_else(|| parameter(&disposition, "name*"))) else {
        return "[left out: the part has no name to check]".to_string();
    };
    if secret_name(&name) {
        if let Ok(value) = std::str::from_utf8(content) {
            found.push(value.to_string());
        }
        return REDACTED.to_string();
    }
    let size = crate::progress::human_bytes(content.len() as u64);
    let Some(text) = text_so_far(content) else {
        return format!("[{size} of binary data]");
    };
    let mime = header("content-type").unwrap_or_default().to_ascii_lowercase();
    if mime.contains("json") || text.trim_start().starts_with(['{', '[']) {
        match json_text(text, found) {
            Some(json) => json,
            None if mime.contains("json") => format!("[{size} left out: not JSON, so its fields cannot be checked]"),
            None => text.to_string(),
        }
    } else {
        text.to_string()
    }
}

/// `bytes` as text; a character the end was cut through is dropped. `None`
/// for what is not text.
pub fn text_so_far(bytes: &[u8]) -> Option<&str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) if error.error_len().is_none() => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok(),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = r#"{"user":"mé","page":-12.5e+3,"ok":true,"none":null,"password":"hun\"ter2 é","nested":{"access_token":["abcdef",123456,{"deep":"ghijkl"}],"items":[{"apiKey":"mnopqr"},{},[]]},"last":"end"}"#;
    const SECRETS: [&str; 5] = ["ter2", "abcdef", "123456", "ghijkl", "mnopqr"];

    /// Wherever a body is cut, what is left of it goes out, and no secret
    /// with it - nor the beginning of one.
    #[test]
    fn json_cut_anywhere_keeps_its_secrets() {
        for (end, _) in DOCUMENT.char_indices().skip(1) {
            let cut = &DOCUMENT[..end];
            let text = json_text(cut, &mut Vec::new()).unwrap_or_else(|| panic!("the beginning of JSON was not followed: {cut}"));
            for secret in SECRETS.iter().chain(&["hun", "abc", "123", "ghi", "mno"]) {
                assert!(!text.contains(secret), "{secret} survived in {text}\nof {cut}");
            }
            assert!(cut.len() < 13 || text.starts_with(r#"{"user":"mé""#), "{text}");
        }
        let all = &mut Vec::new();
        Scan::over(DOCUMENT, all).unwrap();
        assert_eq!(all, &["hun\"ter2 é", "abcdef", "123456", "ghijkl", "mnopqr"]);
    }

    /// The scanner and the parser agree on a document that is whole.
    #[test]
    fn a_whole_document_reads_the_same_either_way() {
        let spaced = format!("  {}  ", DOCUMENT.replace(',', " ,\n\t").replace(':', " : "));
        for document in [DOCUMENT, &spaced, "[]", "{}", "[1, \"a\", [true]]"] {
            let scanned = Scan::over(document, &mut Vec::new()).unwrap();
            let mut parsed: Value = serde_json::from_str(document).unwrap();
            json_value(&mut parsed, &mut Vec::new());
            assert_eq!(serde_json::from_str::<Value>(&scanned).unwrap(), parsed, "{document}");
        }
    }

    #[test]
    fn a_value_per_line_is_read_and_what_is_not_json_is_not() {
        let lines = "{\"token\":\"abc\",\"n\":1}\n{\"token\":\"def\",\"n\":2}\n";
        assert_eq!(
            json_text(lines, &mut Vec::new()).unwrap(),
            "{\"token\":\"[redacted]\",\"n\":1}\n{\"token\":\"[redacted]\",\"n\":2}\n"
        );
        // Past the first thing that is not JSON a name cannot be trusted.
        for other in [
            "{password: hunter2}",
            "{'password':'hunter2'}",
            "{\"a\":1,,\"password\":\"x\"}",
            "[1 2]",
            "{\"a\" 1}",
            "[info] started",
            "",
            "  ",
        ] {
            assert_eq!(json_text(other, &mut Vec::new()), None, "{other}");
        }
        assert_eq!(json_text(&"[".repeat(100_000), &mut Vec::new()), None, "as deep as anyone likes");
    }

    const FORM: &[u8] = b"--Xy\r\nContent-Disposition: form-data; name=\"login\"\r\n\r\nme\r\n\
        --Xy\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\nhunter2\r\n\
        --Xy\r\nContent-Disposition: form-data; filename=\"token.txt\"; name=\"note\"\r\nContent-Type: text/plain\r\n\r\nline one\r\nline two\r\n\
        --Xy\r\ncontent-disposition: form-data; name=\"meta\"; filename=\"blob\"\r\ncontent-type: application/json\r\n\r\n{\"apiKey\":\"abcdef\",\"n\":1}\r\n\
        --Xy\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n\x89PNG\xff\x00\r\n\
        --Xy--\r\n";

    #[test]
    fn a_form_loses_its_secret_parts_and_keeps_the_rest() {
        let found = &mut Vec::new();
        let text = multipart(FORM, "multipart/form-data; boundary=Xy", found).unwrap();
        assert_eq!(found, &["hunter2", "abcdef"]);
        assert_eq!(
            text,
            "--Xy\r\nContent-Disposition: form-data; name=\"login\"\r\n\r\nme\r\n\
             --Xy\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n[redacted]\r\n\
             --Xy\r\nContent-Disposition: form-data; filename=\"token.txt\"; name=\"note\"\r\nContent-Type: text/plain\r\n\r\nline one\r\nline two\r\n\
             --Xy\r\ncontent-disposition: form-data; name=\"meta\"; filename=\"blob\"\r\ncontent-type: application/json\r\n\r\n{\"apiKey\":\"[redacted]\",\"n\":1}\r\n\
             --Xy\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n[6 B of binary data]\r\n\
             --Xy--\r\n"
        );
    }

    /// A form cut anywhere keeps its secrets too, half a part name included.
    #[test]
    fn a_form_cut_anywhere_keeps_its_secrets() {
        for end in 0..FORM.len() {
            let Some(text) = multipart(&FORM[..end], "multipart/form-data; boundary=\"Xy\"", &mut Vec::new()) else {
                assert!(end < 5, "a form of {end} bytes was not read");
                continue;
            };
            for secret in ["hun", "abc"] {
                assert!(!text.contains(secret), "{secret} survived in {text}");
            }
        }
    }

    #[test]
    fn a_part_is_known_by_its_name_however_it_is_spelt() {
        for disposition in [
            "form-data; name=\"api_key\"",
            "form-data; name=api_key",
            "form-data;name=\"api_key\";filename=\"a;b\"",
            "form-data; filename=\"a\\\"; name=\\\"note\"; name=\"api_key\"",
            "form-data; NAME = \"api_key\"",
            "form-data; name*=UTF-8''api%5Fkey",
        ] {
            let body = format!("--b\r\nContent-Disposition: {disposition}\r\n\r\nabcdef\r\n--b--");
            let text = multipart(body.as_bytes(), "multipart/form-data; charset=utf-8; boundary=b", &mut Vec::new()).unwrap();
            assert!(!text.contains("abcdef"), "{disposition}: {text}");
        }
        let nameless = multipart(
            b"--b\r\nContent-Type: text/plain\r\n\r\nabcdef\r\n--b--",
            "multipart/mixed; boundary=b",
            &mut Vec::new(),
        )
        .unwrap();
        assert!(nameless.contains("no name to check") && !nameless.contains("abcdef"), "{nameless}");
        assert_eq!(multipart(FORM, "multipart/form-data", &mut Vec::new()), None);
        assert_eq!(multipart(FORM, "multipart/form-data; boundary=other", &mut Vec::new()), None);
    }
}
