//! JSON and JSON Lines. A list of objects becomes records (or a table); an object becomes its
//! plain values, then one section per nested object or list. Very deep JSON is kept as an
//! indented code block. Key order and numbers are kept exactly as written, which is why this
//! does not go through `serde_json::Value`.

use super::records::{label, write_label, write_tables, write_value};
use super::{ExtractError, Extracted, XResult};
use crate::rpc::TableFormat;
use std::borrow::Cow;
use std::path::Path;

/// Objects and lists nested deeper than this are easier to read as JSON than as bullets.
const MAX_DEPTH: usize = 8;
/// A list of plain values goes on one line up to this size.
const INLINE_CHARS: usize = 500;
const INLINE_ITEM_CHARS: usize = 80;
/// Lists whose objects have more distinct keys than this are written as records, not tables.
const MAX_TABLE_COLS: usize = 256;

enum Node<'a> {
    /// A number, `true`, `false` or `null`, as written.
    Raw(&'a str),
    Str(Cow<'a, str>),
    List(Vec<Node<'a>>),
    Obj(Vec<(Cow<'a, str>, Node<'a>)>),
}
use Node::*;

impl Node<'_> {
    fn is_plain(&self) -> bool {
        matches!(self, Raw(_) | Str(_))
    }
    /// The text of a plain value; an empty string is shown as `""`.
    fn plain(&self) -> Option<&str> {
        match self {
            Raw(s) => Some(s),
            Str(s) if s.trim().is_empty() => Some("\"\""),
            Str(s) => Some(s),
            _ => None,
        }
    }
}

/// Syntax check of the whole text, without recursion (safe for any nesting).
fn validate(s: &str) -> Result<(), serde_json::Error> {
    serde_json::from_str::<serde::de::IgnoredAny>(s).map(drop)
}

fn depth(s: &str) -> usize {
    let (mut d, mut max, mut in_str, mut esc) = (0usize, 0, false, false);
    for b in s.bytes() {
        if in_str {
            match b {
                _ if esc => esc = false,
                b'\\' => esc = true,
                b'"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' | b'[' => {
                d += 1;
                max = max.max(d);
            }
            b'}' | b']' => d -= 1,
            _ => {}
        }
    }
    max
}

/// Parser for text that passed [`validate`] and is at most [`MAX_DEPTH`] deep.
struct Parser<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> u8 {
        let b = self.s.as_bytes();
        while b.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
        b.get(self.i).copied().unwrap_or(0)
    }
    /// Step over `,` between items; false at the closing bracket (which is consumed).
    fn more(&mut self, close: u8) -> bool {
        match self.peek() {
            b',' => self.i += 1,
            c if c == close || c == 0 => {
                self.i += 1;
                return false;
            }
            _ => {}
        }
        true
    }
    fn string(&mut self) -> Cow<'a, str> {
        self.peek();
        let start = self.i;
        let b = self.s.as_bytes();
        self.i += 1;
        while self.i < b.len() && b[self.i] != b'"' {
            self.i += if b[self.i] == b'\\' { 2 } else { 1 };
        }
        let end = self.i.min(b.len());
        self.i += 1;
        let inner = &self.s[start + 1..end];
        if !inner.contains('\\') {
            return Cow::Borrowed(inner);
        }
        // Escapes that are not valid text (half of a surrogate pair) are left as written.
        serde_json::from_str::<String>(&self.s[start..=end]).map_or(Cow::Borrowed(inner), Cow::Owned)
    }
    fn value(&mut self) -> Node<'a> {
        match self.peek() {
            b'"' => Str(self.string()),
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                while self.more(b']') {
                    v.push(self.value());
                }
                List(v)
            }
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                while self.more(b'}') {
                    let k = self.string();
                    self.peek();
                    self.i += 1; // ':'
                    v.push((k, self.value()));
                }
                Obj(v)
            }
            _ => {
                let rest = &self.s[self.i..];
                let end = rest.find(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ']' | '}')).unwrap_or(rest.len());
                self.i += end;
                Raw(&rest[..end])
            }
        }
    }
}

/// The documents in the text: one, or one per line (JSON Lines).
fn documents(text: &str) -> Result<Vec<&str>, String> {
    let whole = match validate(text) {
        Ok(()) => return Ok(vec![text]),
        Err(e) => e,
    };
    let lines = || text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty());
    let first_is_json = lines().next().is_some_and(|(_, l)| l.trim_start().starts_with(['{', '[']) && validate(l).is_ok());
    if !first_is_json {
        return Err(whole.to_string());
    }
    lines().map(|(i, l)| validate(l).map(|()| l).map_err(|e| format!("line {}: {e}", i + 1))).collect()
}

/// Plain values on one line (`a, b, c`), when that is readable and unambiguous.
fn inline(list: &[Node]) -> Option<String> {
    let mut out = String::new();
    for v in list {
        let s = v.plain()?;
        if s.len() > INLINE_ITEM_CHARS || s.contains([',', '\n', '\r']) {
            return None;
        }
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(s);
        if out.len() > INLINE_CHARS {
            return None;
        }
    }
    Some(out)
}

fn bullet(out: &mut String, indent: usize) {
    out.extend(std::iter::repeat_n(' ', indent));
    out.push('-');
}

/// What follows `- name:` or `-`: a value on the same line, or nested bullets.
fn write_node(out: &mut String, indent: usize, node: &Node) {
    match node {
        Raw(s) => write_value(out, indent, s),
        Str(s) => write_value(out, indent, s),
        List(l) if l.is_empty() => out.push_str(" (empty list)\n"),
        Obj(o) if o.is_empty() => out.push_str(" (empty object)\n"),
        List(l) => match inline(l) {
            Some(s) => write_value(out, indent, &s),
            None => {
                out.push('\n');
                write_items(out, indent + 2, l);
            }
        },
        Obj(o) => {
            out.push('\n');
            write_fields(out, indent + 2, o);
        }
    }
}

fn write_fields(out: &mut String, indent: usize, fields: &[(Cow<str>, Node)]) {
    for (k, v) in fields {
        bullet(out, indent);
        out.push(' ');
        out.push_str(&label(k));
        out.push(':');
        write_node(out, indent, v);
    }
}

fn write_items(out: &mut String, indent: usize, list: &[Node]) {
    for (i, v) in list.iter().enumerate() {
        bullet(out, indent);
        let nested = match v {
            Obj(o) => !o.is_empty(),
            List(l) => inline(l).is_none(),
            _ => false,
        };
        if nested {
            out.push_str(&format!(" Row {}", i + 1));
        }
        write_node(out, indent, v);
    }
}

/// Header and rows, when every object only holds plain values or short lists of them.
fn as_table(list: &[Node]) -> Option<(Vec<String>, Vec<Vec<String>>)> {
    let mut index = std::collections::HashMap::<&str, usize>::new();
    let mut header = Vec::new();
    let mut rows = Vec::with_capacity(list.len());
    for item in list {
        let Obj(fields) = item else { return None };
        let mut row: Vec<Option<String>> = vec![None; header.len()];
        for (k, v) in fields {
            let cell = match v {
                List(l) if l.is_empty() => "(empty list)".to_string(),
                List(l) => inline(l)?,
                Obj(o) if o.is_empty() => "(empty object)".to_string(),
                v => v.plain()?.to_string(),
            };
            let col = *index.entry(k).or_insert_with(|| {
                header.push(label(k));
                header.len() - 1
            });
            if header.len() > MAX_TABLE_COLS {
                return None;
            }
            row.resize(header.len(), None);
            // A key used twice in one object has no place in a table.
            if row[col].replace(cell).is_some() {
                return None;
            }
        }
        rows.push(row.into_iter().map(Option::unwrap_or_default).collect());
    }
    (!header.is_empty()).then_some((header, rows))
}

/// A list on its own (the whole document, or a section).
fn write_list(out: &mut String, list: &[Node], format: TableFormat) {
    if list.is_empty() {
        out.push_str("(empty list)\n\n");
    } else if !list.iter().any(|n| matches!(n, Obj(_))) {
        write_items(out, 0, list);
        out.push('\n');
    } else if let Some((header, rows)) = (format == TableFormat::Table).then(|| as_table(list)).flatten() {
        write_tables(out, &header, &rows);
    } else {
        for (i, v) in list.iter().enumerate() {
            write_label(out, i + 1);
            match v {
                Obj(o) if !o.is_empty() => write_fields(out, 0, o),
                v => {
                    bullet(out, 0);
                    write_node(out, 0, v);
                }
            }
            out.push('\n');
        }
    }
}

fn write_root(out: &mut String, root: &Node, format: TableFormat) {
    let fields = match root {
        Obj(o) if o.is_empty() => return out.push_str("(empty object)\n"),
        Obj(o) => o,
        List(l) => return write_list(out, l, format),
        v => return out.push_str(v.plain().unwrap_or_default()),
    };
    // Plain values (and lists of them) first, so they don't end up under another key's heading.
    let is_section = |n: &Node| match n {
        List(l) => l.is_empty() || !l.iter().all(Node::is_plain),
        n => !n.is_plain(),
    };
    let start = out.len();
    for (k, v) in fields.iter().filter(|(_, v)| !is_section(v)) {
        bullet(out, 0);
        out.push_str(&format!(" {}:", label(k)));
        write_node(out, 0, v);
    }
    if out.len() > start {
        out.push('\n');
    }
    for (k, v) in fields.iter().filter(|(_, v)| is_section(v)) {
        out.push_str(&format!("## {}\n\n", label(k)));
        match v {
            List(l) => write_list(out, l, format),
            Obj(o) if o.is_empty() => out.push_str("(empty object)\n\n"),
            Obj(o) => {
                write_fields(out, 0, o);
                out.push('\n');
            }
            _ => {}
        }
    }
}

/// Re-indent valid JSON without changing any value.
fn pretty(out: &mut String, s: &str) {
    let newline = |out: &mut String, d: usize| {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', d.min(32) * 2)); // capped: nesting can be unlimited
    };
    let (mut d, mut in_str, mut esc, mut opened) = (0usize, false, false, false);
    for c in s.chars() {
        if in_str {
            out.push(c);
            match c {
                _ if esc => esc = false,
                '\\' => esc = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        if c.is_ascii_whitespace() {
            continue;
        }
        let closing = matches!(c, '}' | ']');
        if closing {
            d -= 1;
        }
        // Empty `{}` and `[]` stay on one line.
        if opened != closing {
            newline(out, d);
        }
        opened = matches!(c, '{' | '[');
        match c {
            ',' => {
                out.push(',');
                newline(out, d);
            }
            ':' => out.push_str(": "),
            _ => {
                out.push(c);
                in_str = c == '"';
                d += usize::from(opened);
            }
        }
    }
    out.push('\n');
}

pub fn convert(text: &str, format: TableFormat) -> Result<String, String> {
    let docs = documents(text)?;
    let lines = docs.len() > 1;
    let mut out = String::with_capacity(text.len() * 2);
    if docs.iter().any(|d| depth(d) + usize::from(lines) > MAX_DEPTH) {
        out.push_str("```json\n");
        docs.iter().for_each(|d| pretty(&mut out, d));
        out.push_str("```\n");
        return Ok(out);
    }
    let mut nodes: Vec<Node> = docs.into_iter().map(|s| Parser { s, i: 0 }.value()).collect();
    let root = if lines { List(nodes) } else { nodes.remove(0) };
    write_root(&mut out, &root, format);
    Ok(out)
}

pub fn extract(path: &Path, format: TableFormat) -> XResult<Extracted> {
    let bytes = std::fs::read(path).map_err(|e| ExtractError::Corrupt(e.to_string()))?;
    let (text, fallback) = super::decode_text(&bytes, "windows-1252");
    let mut ex = Extracted::default();
    if fallback {
        ex.warnings.push("the file was not UTF-8; it was read as Windows-1252".into());
    }
    if text.trim().is_empty() {
        return Ok(ex);
    }
    ex.content = convert(&text, format).unwrap_or_else(|e| {
        ex.warnings.push(format!("not valid JSON ({e}); kept as plain text"));
        text
    });
    Ok(ex)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(s: &str) -> String {
        convert(s, TableFormat::Auto).unwrap()
    }

    #[test]
    fn an_object_with_every_shape() {
        let src = r#"{"report_id": "RPT-2026-0091", "store": {"name": "Nordic Desk Co.", "address": {"city": "Oslo"}, "currencies": ["NOK", "EUR"]},
          "orders": [{"id": 900719925474099312345678, "items": [{"sku": "KB-201", "price": 89.90}, {"sku": "MS-114", "price": 1.0E+2}],
                      "coupon": null, "notes": "Leave at the door.\nCall on arrival."},
                     {"id": 2, "items": [], "notes": ""}],
          "warnings": [], "total": -0.10, "meta": {}}"#;
        assert_eq!(
            md(src),
            "- report_id: RPT-2026-0091\n- total: -0.10\n\n\
             ## store\n\n- name: Nordic Desk Co.\n- address:\n  - city: Oslo\n- currencies: NOK, EUR\n\n\
             ## orders\n\n**Row 1**\n- id: 900719925474099312345678\n- items:\n  - Row 1\n    - sku: KB-201\n    - price: 89.90\n  \
             - Row 2\n    - sku: MS-114\n    - price: 1.0E+2\n- coupon: null\n- notes: Leave at the door.<br>Call on arrival.\n\n\
             **Row 2**\n- id: 2\n- items: (empty list)\n- notes: \"\"\n\n\
             ## warnings\n\n(empty list)\n\n## meta\n\n(empty object)\n\n"
        );
    }

    #[test]
    fn lists_and_lines() {
        assert_eq!(
            md(r#"[{"z":1,"a":"caf\u00e9 \"x\" \ud83d\ude00"},{}]"#),
            "**Row 1**\n- z: 1\n- a: café \"x\" 😀\n\n**Row 2**\n- (empty object)\n\n"
        );
        assert_eq!(md("{\"a\":1}\n\n{\"a\":[1,2]}\r\n"), "**Row 1**\n- a: 1\n\n**Row 2**\n- a: 1, 2\n\n", "JSON Lines");
        assert_eq!(md(r#"["a", "b, c"]"#), "- a\n- b, c\n\n");
        assert_eq!(md(r#"[[1,2],[3,[4]]]"#), "- 1, 2\n- Row 2\n  - 3\n  - 4\n\n");
        assert_eq!(md(r#"[1,{"a":2}]"#), "**Row 1**\n- 1\n\n**Row 2**\n- a: 2\n\n", "mixed lists");
        assert_eq!(md(r#"{"tags":["x, y","z"]}"#), "- tags:\n  - x, y\n  - z\n\n");
        assert_eq!(md("42"), "42");
        assert_eq!(md("[]"), "(empty list)\n\n");
        assert_eq!(md(r#"{"a":"\ud800"}"#), "- a: \\ud800\n\n", "invalid escapes stay as written");
    }

    #[test]
    fn tables_when_flat() {
        let t = |s| convert(s, TableFormat::Table).unwrap();
        assert_eq!(
            t(r#"[{"a":1,"b":"x|y"},{"b":null,"c":["p","q"]}]"#),
            "| a | b | c |\n| --- | --- | --- |\n| 1 | x\\|y |  |\n|  | null | p, q |\n\n"
        );
        assert!(t(r#"[{"a":{"b":1}}]"#).starts_with("**Row 1**"), "nested objects need records");
        assert!(t(r#"[{"a":1,"a":2}]"#).contains("- a: 1\n- a: 2"), "a repeated key is not lost");
    }

    #[test]
    fn deep_and_invalid() {
        let deep = format!("{}{{\"k\": [], \"v\":1.50}}{}", "[".repeat(9), "]".repeat(9));
        let c = md(&deep);
        assert!(
            c.starts_with("```json\n[\n  [\n") && c.contains("\"k\": [],\n") && c.contains("\"v\": 1.50\n") && c.ends_with("\n]\n```\n"),
            "{c}"
        );
        // Nesting that would overflow the stack of a recursive parser, or grow quadratically.
        let n = 100_000;
        assert!(md(&format!("{}{}", "[".repeat(n), "]".repeat(n))).len() < n * 150);
        assert!(convert("{\"a\":1}\n{oops}\n", TableFormat::Auto).unwrap_err().starts_with("line 2:"));
        assert!(convert("{\"a\": }", TableFormat::Auto).is_err());
    }
}
