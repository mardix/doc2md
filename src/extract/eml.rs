//! Email messages (`.eml`, RFC 5322 + MIME): the subject as the title, the sender, recipients
//! and date, the body (HTML converted, else plain text), and a list of attachments.
//! Attachments are listed, not converted; nothing is fetched.

use super::{ExtractError, Extracted, XResult};
use std::path::Path;

const MAX_DEPTH: usize = 16;
const MAX_PARTS: usize = 1000;

struct Part<'a> {
    headers: Vec<(String, String)>,
    body: &'a [u8],
}

impl Part<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// Media type (lowercase) and its parameters.
    fn content_type(&self) -> (String, Vec<(String, String)>) {
        let (t, p) = params(self.header("content-type").unwrap_or("text/plain"));
        (if t.is_empty() { "text/plain".into() } else { t }, p)
    }
    fn file_name(&self) -> Option<String> {
        let (_, disp) = params(self.header("content-disposition").unwrap_or(""));
        let (_, ty) = self.content_type();
        param(&disp, "filename").or_else(|| param(&ty, "name")).map(|n| decode_words(&n)).filter(|n| !n.trim().is_empty())
    }
    fn is_attachment(&self) -> bool {
        let (disp, _) = params(self.header("content-disposition").unwrap_or(""));
        disp == "attachment" || (disp != "inline" && self.file_name().is_some())
    }
    fn decoded(&self) -> Vec<u8> {
        match self.header("content-transfer-encoding").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("base64") => {
                use base64::Engine;
                // Lenient: padding is optional and stray characters end the data.
                let clean: Vec<u8> = self.body.iter().copied().filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')).collect();
                let usable = clean.len() - usize::from(clean.len() % 4 == 1);
                base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean[..usable]).unwrap_or_default()
            }
            Some("quoted-printable") => quoted_printable(self.body, false),
            _ => self.body.to_vec(),
        }
    }
    fn text(&self) -> String {
        let (_, p) = self.content_type();
        charset_decode(&self.decoded(), param(&p, "charset").as_deref())
    }
}

/// Split a message or part into unfolded headers and the body.
fn split(raw: &[u8]) -> Part<'_> {
    let (head_end, body_start) = match (find(raw, b"\r\n\r\n"), find(raw, b"\n\n")) {
        (Some(a), Some(b)) if b < a => (b, b + 2),
        (Some(a), _) => (a, a + 4),
        (None, Some(b)) => (b, b + 2),
        (None, None) => (raw.len(), raw.len()),
    };
    let head = String::from_utf8_lossy(&raw[..head_end]);
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some((_, v)) = headers.last_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Part { headers, body: &raw[body_start.min(raw.len())..] }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `type/subtype; key=value; key="quoted value"` -> (`type/subtype`, params). RFC 2231
/// `key*=charset''percent-encoded` values are decoded too.
fn params(v: &str) -> (String, Vec<(String, String)>) {
    let mut parts = Vec::new();
    let (mut cur, mut quoted) = (String::new(), false);
    for c in v.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    let main = parts.first().map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let mut out = Vec::new();
    for p in parts.iter().skip(1) {
        let Some((k, val)) = p.split_once('=') else { continue };
        let k = k.trim().to_ascii_lowercase();
        let val = val.trim().to_string();
        match k.strip_suffix('*') {
            Some(base) => {
                let (cs, rest) = match val.splitn(3, '\'').collect::<Vec<_>>().as_slice() {
                    [cs, _, rest] => (Some(cs.to_string()), rest.to_string()),
                    _ => (None, val.clone()),
                };
                let bytes: Vec<u8> = percent_encoding::percent_decode_str(&rest).collect();
                out.push((base.to_string(), charset_decode(&bytes, cs.as_deref())));
            }
            None => out.push((k, val)),
        }
    }
    (main, out)
}

fn param(p: &[(String, String)], key: &str) -> Option<String> {
    p.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

fn charset_decode(bytes: &[u8], charset: Option<&str>) -> String {
    let enc = charset.and_then(|c| encoding_rs::Encoding::for_label(c.trim().as_bytes()));
    match enc {
        Some(e) => e.decode_without_bom_handling(bytes).0.into_owned(),
        None => super::decode_text(bytes, "windows-1252").0,
    }
}

fn quoted_printable(b: &[u8], header: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'=' if b.get(i + 1) == Some(&b'\r') && b.get(i + 2) == Some(&b'\n') => i += 3,
            b'=' if b.get(i + 1) == Some(&b'\n') => i += 2,
            b'=' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                }
                _ => {
                    out.push(b'=');
                    i += 1;
                }
            },
            b'_' if header => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// RFC 2047 encoded words in headers: `=?utf-8?B?...?=` and `=?iso-8859-1?Q?...?=`.
/// Whitespace between two encoded words is dropped.
fn decode_words(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    let mut last_encoded = false;
    while let Some(start) = rest.find("=?") {
        let word = &rest[start + 2..];
        let decoded = (|| {
            let (cs, r) = word.split_once('?')?;
            let (enc, r) = r.split_once('?')?;
            let end = r.find("?=")?;
            let text = &r[..end];
            let bytes = match enc.to_ascii_lowercase().as_str() {
                "b" => {
                    use base64::Engine;
                    base64::engine::general_purpose::STANDARD_NO_PAD.decode(text.trim_end_matches('=')).ok()?
                }
                "q" => quoted_printable(text.as_bytes(), true),
                _ => return None,
            };
            Some((charset_decode(&bytes, Some(cs.split('*').next().unwrap_or(cs))), cs.len() + enc.len() + end + 4))
        })();
        match decoded {
            Some((text, used)) => {
                let between = &rest[..start];
                if !(last_encoded && between.trim().is_empty()) {
                    out.push_str(between);
                }
                out.push_str(&text);
                rest = &word[used..];
                last_encoded = true;
            }
            None => {
                out.push_str(&rest[..start + 2]);
                rest = &rest[start + 2..];
                last_encoded = false;
            }
        }
    }
    out.push_str(rest);
    out
}

#[derive(Default)]
struct Walk {
    attachments: Vec<(String, String, usize)>,
    parts: usize,
}

/// The readable body of a part, in Markdown; attachments are recorded in `w`.
fn body(part: &Part, depth: usize, w: &mut Walk) -> Option<String> {
    w.parts += 1;
    if depth > MAX_DEPTH || w.parts > MAX_PARTS {
        return None;
    }
    let (ty, p) = part.content_type();
    if part.is_attachment() || ty == "message/rfc822" {
        let name = part.file_name().or_else(|| {
            (ty == "message/rfc822").then(|| split(part.body).header("subject").map(decode_words)).flatten().map(|s| format!("{s}.eml"))
        });
        let size = part.decoded().len();
        w.attachments.push((name.unwrap_or_else(|| "unnamed".into()), ty, size));
        return None;
    }
    if let Some(sub) = ty.strip_prefix("multipart/") {
        let boundary = param(&p, "boundary")?;
        let children: Vec<Part> = multipart(part.body, &boundary).into_iter().map(split).collect();
        if sub == "alternative" {
            // The richest version: HTML, else plain text, else whatever is readable.
            let pick = |want: &str| children.iter().find(|c| c.content_type().0 == want);
            let chosen = pick("text/html").or_else(|| pick("text/plain")).or(children.last())?;
            return body(chosen, depth + 1, w);
        }
        let bodies: Vec<String> = children.iter().filter_map(|c| body(c, depth + 1, w)).filter(|b| !b.trim().is_empty()).collect();
        return (!bodies.is_empty()).then(|| bodies.join("\n\n"));
    }
    match ty.as_str() {
        "text/html" => Some(super::html::convert_opts(&part.text(), super::html::ImgMode::Off, false).content),
        "text/plain" | "text/markdown" => Some(part.text()),
        // Inline images and other inline parts (signature logos, calendar data) are skipped.
        _ => None,
    }
}

/// Body parts between `--boundary` lines, up to `--boundary--`.
fn multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delim = format!("--{boundary}");
    let mut parts = Vec::new();
    let mut start: Option<usize> = None;
    let mut pos = 0;
    while pos < body.len() {
        let end = body[pos..].iter().position(|&b| b == b'\n').map_or(body.len(), |i| pos + i + 1);
        let line = String::from_utf8_lossy(&body[pos..end]);
        let line = line.trim_end();
        if line == delim || line == format!("{delim}--") {
            if let Some(s) = start {
                // The line break before the delimiter belongs to it.
                let mut e = pos;
                if e > s && body[e - 1] == b'\n' {
                    e -= 1;
                }
                if e > s && body[e - 1] == b'\r' {
                    e -= 1;
                }
                parts.push(&body[s..e]);
            }
            if line.ends_with("--") && line != delim {
                break;
            }
            start = Some(end);
        }
        pos = end;
    }
    parts
}

fn human_size(n: usize) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{n} bytes"),
    }
}

pub fn extract(path: &Path) -> XResult<Extracted> {
    let raw = std::fs::read(path).map_err(|e| ExtractError::Corrupt(e.to_string()))?;
    let msg = split(&raw);
    let mut ex = Extracted::default();
    let subject = msg.header("subject").map(decode_words).filter(|s| !s.trim().is_empty());
    let mut out = String::new();
    if let Some(s) = &subject {
        out.push_str(&format!("# {}\n\n", s.trim()));
    }
    let mut lines = Vec::new();
    for (label, h) in [("From", "from"), ("To", "to"), ("Cc", "cc"), ("Date", "date")] {
        if let Some(v) = msg.header(h).map(decode_words).filter(|v| !v.trim().is_empty()) {
            lines.push(format!("**{label}:** {}", v.trim().replace('<', "&lt;").replace('>', "&gt;")));
        }
    }
    if !lines.is_empty() {
        out.push_str(&lines.join("  \n"));
        out.push_str("\n\n");
    }
    let mut w = Walk::default();
    if let Some(b) = body(&msg, 0, &mut w) {
        out.push_str(b.trim());
        out.push_str("\n\n");
    }
    if !w.attachments.is_empty() {
        out.push_str("## Attachments\n\n");
        for (name, ty, size) in &w.attachments {
            out.push_str(&format!("- {name} ({ty}, {})\n", human_size(*size)));
        }
        out.push('\n');
        ex.warnings.push(format!("{} attachment(s) were listed but not converted", w.attachments.len()));
    }
    if w.parts > MAX_PARTS {
        ex.warnings.push(format!("the message has more than {MAX_PARTS} parts; the rest were skipped"));
    }
    ex.title_hint = subject;
    ex.content = out;
    Ok(ex)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG: &str = "Return-Path: <ana@example.com>\r\n\
From: =?utf-8?Q?Ana_Mar=C3=ADa?= <ana@example.com>\r\n\
To: team@example.com,\r\n bob@example.com\r\n\
Subject: =?utf-8?B?UTMgcmVzdWx0cyDinIU=?=\r\n\
Date: Tue, 15 Dec 2026 10:00:00 +0000\r\n\
Message-ID: <1@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/alternative; boundary=alt\r\n\
\r\n\
--alt\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Plain version.\r\n\
--alt\r\n\
Content-Type: text/html; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
<p>Revenue grew <b>12%</b> in M=FCnchen and the rest of the region, a=\r\n\
s planned.</p>\r\n\
--alt--\r\n\
--outer\r\n\
Content-Type: application/pdf; name=\"report.pdf\"\r\n\
Content-Disposition: attachment; filename*=utf-8''Q3%20r%C3%A9sum%C3%A9.pdf\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--outer--\r\n";

    #[test]
    fn converts_a_multipart_message() {
        let dir = std::env::temp_dir().join(format!("doc2md-eml-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.eml");
        std::fs::write(&p, MSG).unwrap();
        let ex = extract(&p).unwrap();
        let c = &ex.content;
        assert_eq!(ex.title_hint.as_deref(), Some("Q3 results ✅"));
        assert!(
            c.starts_with("# Q3 results ✅\n\n**From:** Ana María &lt;ana@example.com&gt;  \n**To:** team@example.com, bob@example.com"),
            "{c}"
        );
        assert!(c.contains("**Date:** Tue, 15 Dec 2026"), "{c}");
        assert!(
            c.contains("Revenue grew **12%** in München and the rest of the region, as planned."),
            "HTML preferred, QP and charset decoded: {c}"
        );
        assert!(!c.contains("Plain version"), "{c}");
        assert!(c.contains("## Attachments\n\n- Q3 résumé.pdf (application/pdf, 9 bytes)"), "{c}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn plain_message_and_encoded_words() {
        let m = split(b"Subject: Hello\nFrom: a@b.c\n\nLine one\nLine two\n");
        let mut w = Walk::default();
        assert_eq!(body(&m, 0, &mut w).unwrap(), "Line one\nLine two\n");
        assert_eq!(decode_words("=?utf-8?q?caf=C3=A9?= =?utf-8?q?_bar?= plain"), "café bar plain");
        assert_eq!(decode_words("no =?bogus"), "no =?bogus");
    }
}
