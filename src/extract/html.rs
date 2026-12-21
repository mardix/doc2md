//! HTML -> Markdown using the zero-copy `tl` parser. Scripts and styles are stripped and
//! never executed; external resources are never fetched.

use super::{ExtractError, Extracted, XResult, write_table};
use std::path::Path;
use tl::{Node, NodeHandle, Parser};

const MAX_DEPTH: usize = 128;

pub fn extract_file(path: &Path, extract_images: bool, main_content: bool) -> XResult<Extracted> {
    let bytes = std::fs::read(path).map_err(|e| ExtractError::Corrupt(e.to_string()))?;
    let html = String::from_utf8_lossy(&bytes);
    let mode = if extract_images { ImgMode::Inline } else { ImgMode::Off };
    let mut ex = convert_opts(&html, mode, main_content);
    if !extract_images {
        return Ok(ex);
    }
    let mut images = super::images::Images::new(true);
    super::images::resolve(&mut ex, None, &mut images)?;
    images.finish(&mut ex);
    Ok(ex)
}

/// What to do with `<img>` tags.
#[derive(Clone, Copy)]
pub enum ImgMode<'a> {
    /// Keep the alt text only (images not extracted).
    Off,
    /// Extract images embedded as `data:` URIs.
    Inline,
    /// Also extract images stored in the surrounding package, relative to this directory (EPUB).
    Package(&'a str),
}

/// Decode a `data:image/…` URI.
fn data_uri(src: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let (head, data) = src.strip_prefix("data:")?.split_once(',')?;
    if !head.starts_with("image/") {
        return None;
    }
    if head.ends_with(";base64") {
        let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD.decode(clean).ok()
    } else {
        Some(percent_encoding::percent_decode_str(data).collect())
    }
}

/// Remove `<script>`, `<style>`, `<noscript>`, `<template>` blocks and comments, case-insensitively.
fn strip_blocks(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    'outer: while i < html.len() {
        let rest = &lower[i..];
        if rest.starts_with("<!--") {
            match rest.find("-->") {
                Some(end) => {
                    i += end + 3;
                    continue;
                }
                None => break,
            }
        }
        for tag in ["script", "style", "noscript", "template"] {
            if rest.starts_with('<')
                && rest[1..].starts_with(tag)
                && rest[1 + tag.len()..].starts_with(|c: char| c == '>' || c.is_whitespace())
            {
                let close = format!("</{tag}");
                match rest.find(&close) {
                    Some(end) => {
                        let after = rest[end..].find('>').map(|g| end + g + 1).unwrap_or(rest.len());
                        i += after;
                    }
                    None => i = html.len(),
                }
                continue 'outer;
            }
        }
        // `</a\n>`: the parser doesn't recognise a closing tag with space before `>`, which
        // would leave the element open and nest the rest of the page inside it.
        if let Some(tail) = rest.strip_prefix("</") {
            let name_len = tail.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == ':')).unwrap_or(tail.len());
            let after = &tail[name_len..];
            let ws = after.len() - after.trim_start().len();
            if name_len > 0 && ws > 0 && after[ws..].starts_with('>') {
                out.push_str(&html[i..i + 2 + name_len]);
                out.push('>');
                i += 2 + name_len + ws + 1;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        let decoded = end.filter(|e| rest.as_bytes().get(*e) == Some(&b';')).and_then(|e| {
            let name = &rest[1..e];
            let c = if let Some(num) = name.strip_prefix('#') {
                let n = if let Some(h) = num.strip_prefix(['x', 'X']) { u32::from_str_radix(h, 16).ok() } else { num.parse().ok() };
                n.and_then(char::from_u32)
            } else {
                match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "mdash" => Some('—'),
                    "ndash" => Some('–'),
                    "hellip" => Some('…'),
                    "copy" => Some('©'),
                    "reg" => Some('®'),
                    "rsquo" => Some('’'),
                    "lsquo" => Some('‘'),
                    "rdquo" => Some('”'),
                    "ldquo" => Some('“'),
                    "euro" => Some('€'),
                    _ => None,
                }
            };
            c.map(|c| (c, e + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

struct Ctx<'p, 'a> {
    parser: &'p Parser<'a>,
    out: String,
    line: String,
    lists: Vec<(bool, u32)>,
    pre: usize,
    title: Option<String>,
    images: usize,
    img_mode: ImgMode<'a>,
    inline: Vec<Vec<u8>>,
    table: Option<HtmlTable>,
    /// Leave out site chrome (menus, page header and footer, sidebars, banners).
    skip_chrome: bool,
    /// Inside `<main>` / `<article>`: a `<header>` or `<footer>` there belongs to the content.
    in_content: usize,
}

/// Whether an element is site chrome rather than page content: navigation, the page-level
/// header and footer, sidebars, dialogs, hidden elements, cookie banners and skip links.
fn is_chrome(tag: &tl::HTMLTag, name: &str, in_content: bool) -> bool {
    if matches!(name, "nav" | "aside" | "dialog") || (!in_content && matches!(name, "header" | "footer")) {
        return true;
    }
    let attrs = tag.attributes();
    let attr = |k: &str| attrs.get(k).flatten().map(|v| v.as_utf8_str().to_ascii_lowercase());
    if attrs.contains("hidden") || attr("aria-hidden").as_deref() == Some("true") {
        return true;
    }
    if let Some(role) = attr("role") {
        let role = role.trim();
        if matches!(role, "navigation" | "complementary" | "search" | "dialog" | "alertdialog")
            || (!in_content && matches!(role, "banner" | "contentinfo"))
        {
            return true;
        }
    }
    if let Some(style) = attr("style") {
        let s: String = style.chars().filter(|c| !c.is_whitespace()).collect();
        if s.contains("display:none") || s.contains("visibility:hidden") {
            return true;
        }
    }
    let ids = format!("{} {}", attr("id").unwrap_or_default(), attr("class").unwrap_or_default());
    ids.split_whitespace().any(|t| {
        t.contains("cookie") || t.contains("consent") || t.contains("gdpr") || t.starts_with("skip-link") || t.starts_with("skip-to")
    })
}

fn is_main(tag: &tl::HTMLTag, name: &str) -> bool {
    name == "main" || tag.attributes().get("role").flatten().is_some_and(|r| r.as_utf8_str().trim().eq_ignore_ascii_case("main"))
}

impl Ctx<'_, '_> {
    fn flush(&mut self) {
        let t = self.line.trim();
        if !t.is_empty() {
            if let Some(c) = self.table.as_mut().and_then(|t| t.cell.as_mut()) {
                if !c.is_empty() {
                    c.push(' ');
                }
                c.push_str(t);
            } else {
                self.out.push_str(t);
                self.out.push_str("\n\n");
            }
        }
        self.line.clear();
    }

    fn text(&mut self, raw: &str) {
        let t = decode_entities(raw);
        if self.pre > 0 {
            self.line.push_str(&t);
            return;
        }
        let mut last_space = self.line.ends_with(' ') || self.line.is_empty();
        for c in t.chars() {
            if c.is_whitespace() {
                if !last_space {
                    self.line.push(' ');
                    last_space = true;
                }
            } else {
                self.line.push(c);
                last_space = false;
            }
        }
    }

    fn children(&mut self, h: &NodeHandle, depth: usize) {
        let Some(Node::Tag(tag)) = h.get(self.parser) else { return };
        for c in tag.children().top().iter() {
            self.node(c, depth + 1);
        }
    }

    fn inner(&mut self, h: &NodeHandle, depth: usize) -> String {
        let saved = std::mem::take(&mut self.line);
        self.children(h, depth);
        std::mem::replace(&mut self.line, saved)
    }

    fn node(&mut self, h: &NodeHandle, depth: usize) {
        let Some(node) = h.get(self.parser) else { return };
        let tag = match node {
            Node::Raw(b) => {
                self.text(&b.as_utf8_str());
                return;
            }
            Node::Comment(_) => return,
            Node::Tag(t) => t,
        };
        if depth > MAX_DEPTH {
            // Pathologically deep markup: flatten to text iteratively (no recursion).
            let mut stack: Vec<NodeHandle> = tag.children().top().as_slice().iter().rev().copied().collect();
            let mut text = String::new();
            while let Some(h) = stack.pop() {
                match h.get(self.parser) {
                    Some(Node::Raw(b)) => {
                        text.push_str(&b.as_utf8_str());
                        text.push(' ');
                    }
                    Some(Node::Tag(t)) => stack.extend(t.children().top().as_slice().iter().rev().copied()),
                    _ => {}
                }
            }
            self.text(&text);
            return;
        }
        let name = tag.name().as_utf8_str().to_ascii_lowercase();
        if self.skip_chrome && name != "head" && is_chrome(tag, &name, self.in_content > 0) {
            return;
        }
        if name == "article" || is_main(tag, &name) {
            self.in_content += 1;
            self.flush();
            self.children(h, depth);
            self.flush();
            self.in_content -= 1;
            return;
        }
        match name.as_str() {
            "head" => {
                if let Some(t) =
                    tag.find_node(self.parser, &mut |n| n.as_tag().is_some_and(|t| t.name().as_utf8_str().eq_ignore_ascii_case("title")))
                    && let Some(Node::Tag(tt)) = t.get(self.parser)
                {
                    let s = decode_entities(tt.inner_text(self.parser).trim());
                    if !s.is_empty() {
                        self.title = Some(s);
                    }
                }
            }
            "script" | "style" | "noscript" | "template" | "svg" | "iframe" | "object" | "embed" | "canvas" | "button" | "select" => {}
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                let level = (name.as_bytes()[1] - b'0') as usize;
                let text = self.inner(h, depth);
                let text = text.trim();
                if !text.is_empty() {
                    if self.table.as_ref().is_some_and(|t| t.cell.is_some()) {
                        self.line.push_str(text);
                        self.flush();
                    } else {
                        self.out.push_str(&"#".repeat(level));
                        self.out.push(' ');
                        self.out.push_str(text);
                        self.out.push_str("\n\n");
                    }
                }
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "aside" | "figure" | "figcaption" | "address"
            | "form" | "fieldset" | "dl" | "dt" | "dd" | "body" | "html" | "details" | "summary" => {
                self.flush();
                self.children(h, depth);
                self.flush();
            }
            "br" => {
                if self.pre > 0 {
                    self.line.push('\n');
                } else {
                    self.line.push_str("  \n");
                }
            }
            "hr" => {
                self.flush();
                self.out.push_str("---\n\n");
            }
            "pre" => {
                self.flush();
                self.pre += 1;
                let text = self.inner(h, depth);
                self.pre -= 1;
                let text = text.trim_matches('\n');
                let fence = if text.contains("```") { "~~~" } else { "```" };
                self.out.push_str(fence);
                self.out.push('\n');
                self.out.push_str(text);
                self.out.push('\n');
                self.out.push_str(fence);
                self.out.push_str("\n\n");
            }
            "code" if self.pre == 0 => {
                let text = self.inner(h, depth);
                if !text.trim().is_empty() {
                    let tick = if text.contains('`') { "``" } else { "`" };
                    self.line.push_str(tick);
                    self.line.push_str(text.trim());
                    self.line.push_str(tick);
                }
            }
            "strong" | "b" | "em" | "i" => {
                let m = if matches!(name.as_str(), "strong" | "b") { "**" } else { "*" };
                let text = self.inner(h, depth);
                let t = text.trim();
                if !t.is_empty() {
                    if text.starts_with(' ') && !self.line.ends_with(' ') {
                        self.line.push(' ');
                    }
                    self.line.push_str(m);
                    self.line.push_str(t);
                    self.line.push_str(m);
                    if text.ends_with(' ') {
                        self.line.push(' ');
                    }
                }
            }
            "a" => {
                let href = tag.attributes().get("href").flatten().map(|b| decode_entities(&b.as_utf8_str()));
                let text = self.inner(h, depth);
                let t = text.trim();
                match href.filter(|u| !u.starts_with("javascript:") && !u.is_empty()) {
                    Some(u) if !t.is_empty() && !u.starts_with('#') => {
                        self.line.push('[');
                        self.line.push_str(t);
                        self.line.push_str("](");
                        self.line.push_str(&u.replace(' ', "%20"));
                        self.line.push(')');
                    }
                    _ => self.line.push_str(t),
                }
            }
            "img" => {
                self.images += 1;
                let alt = tag.attributes().get("alt").flatten().map(|a| decode_entities(a.as_utf8_str().trim())).filter(|a| !a.is_empty());
                let src = tag.attributes().get("src").flatten().map(|s| decode_entities(s.as_utf8_str().trim()));
                let placed = match (self.img_mode, src) {
                    (ImgMode::Off, _) | (_, None) => None,
                    (_, Some(s)) if s.starts_with("data:") => data_uri(&s).map(|b| {
                        self.inline.push(b);
                        super::images::marker(&format!("#{}", self.inline.len() - 1), alt.as_deref())
                    }),
                    (ImgMode::Package(base), Some(s)) if !s.contains("://") && !s.starts_with("//") => {
                        let path = s.split(['?', '#']).next().unwrap_or_default();
                        let path = percent_encoding::percent_decode_str(path).decode_utf8_lossy();
                        Some(super::images::marker(&super::resolve(base, &path), alt.as_deref()))
                    }
                    _ => None,
                };
                match (placed, alt) {
                    (Some(m), _) => self.line.push_str(&m),
                    (None, Some(alt)) => self.line.push_str(&format!("[image: {alt}]")),
                    (None, None) => {}
                }
            }
            "ul" | "ol" => {
                self.flush();
                self.lists.push((name == "ol", 0));
                self.children(h, depth);
                self.lists.pop();
                if self.lists.is_empty() {
                    self.out.push('\n');
                }
            }
            "li" => {
                self.flush();
                let indent = "   ".repeat(self.lists.len().saturating_sub(1));
                let marker = match self.lists.last_mut() {
                    Some((true, n)) => {
                        *n += 1;
                        format!("{n}. ")
                    }
                    _ => "- ".to_string(),
                };
                let saved = std::mem::take(&mut self.out);
                self.children(h, depth);
                self.flush();
                let body = std::mem::replace(&mut self.out, saved);
                let mut lines = body.trim().lines().filter(|l| !l.trim().is_empty());
                self.out.push_str(&indent);
                self.out.push_str(&marker);
                self.out.push_str(lines.next().unwrap_or(""));
                self.out.push('\n');
                for l in lines {
                    if !l.starts_with(' ') {
                        self.out.push_str(&indent);
                        self.out.push_str("   ");
                    }
                    self.out.push_str(l);
                    self.out.push('\n');
                }
            }
            "blockquote" => {
                self.flush();
                let saved = std::mem::take(&mut self.out);
                self.children(h, depth);
                self.flush();
                let body = std::mem::replace(&mut self.out, saved);
                for l in body.trim().lines() {
                    self.out.push_str("> ");
                    self.out.push_str(l);
                    self.out.push('\n');
                }
                self.out.push('\n');
            }
            "table" => {
                self.flush();
                let outer = self.table.take();
                self.table = Some(HtmlTable::default());
                self.children(h, depth);
                let rows = self.table.take().unwrap_or_default().rows;
                self.table = outer;
                if let Some(c) = self.table.as_mut().and_then(|t| t.cell.as_mut()) {
                    for r in rows {
                        c.push_str(&r.into_iter().filter(|c| !c.trim().is_empty()).collect::<Vec<_>>().join(" / "));
                        c.push(' ');
                    }
                } else {
                    write_table(&mut self.out, &rows);
                }
            }
            "thead" | "tbody" | "tfoot" => {
                // A `rowspan` ends with its section.
                if let Some(t) = self.table.as_mut() {
                    t.spans.clear();
                }
                self.children(h, depth);
            }
            "tr" => {
                if let Some(t) = self.table.as_mut() {
                    t.rows.push(Vec::new());
                }
                self.children(h, depth);
                if let Some(t) = self.table.as_mut() {
                    t.end_row();
                }
            }
            "td" | "th" => {
                if self.table.is_some() {
                    self.flush();
                    self.table.as_mut().unwrap().cell = Some(String::new());
                    self.children(h, depth);
                    self.flush();
                    let span = |name| tag.attributes().get(name).flatten().and_then(|v| v.as_utf8_str().trim().parse::<usize>().ok());
                    let (cols, rows) = (span("colspan").unwrap_or(1), span("rowspan").unwrap_or(1));
                    if let Some(t) = self.table.as_mut() {
                        let c = t.cell.take().unwrap_or_default();
                        t.push_cell(c, cols, rows);
                    }
                } else {
                    self.children(h, depth);
                }
            }
            _ => self.children(h, depth),
        }
    }
}

/// A table being read. Cells merged with `colspan` / `rowspan` show their text once, and the
/// other places they cover are left empty, so every value stays under its own header.
#[derive(Default)]
struct HtmlTable {
    rows: Vec<Vec<String>>,
    cell: Option<String>,
    /// Rows below that a cell above still covers, by column.
    spans: Vec<usize>,
}

const MAX_SPAN: usize = 100;

impl HtmlTable {
    /// Step over the places covered from above.
    fn skip_covered(row: &mut Vec<String>, spans: &mut [usize]) {
        while let Some(n) = spans.get_mut(row.len()).filter(|n| **n > 0) {
            *n -= 1;
            row.push(String::new());
        }
    }
    fn push_cell(&mut self, text: String, cols: usize, rows: usize) {
        if self.rows.is_empty() {
            self.rows.push(Vec::new());
        }
        let Some(row) = self.rows.last_mut() else { return };
        Self::skip_covered(row, &mut self.spans);
        let col = row.len();
        let end = col + cols.clamp(1, MAX_SPAN);
        row.push(text);
        row.resize(end, String::new());
        // `rowspan="0"` covers the rest of the section.
        let below = if rows == 0 { usize::MAX } else { rows - 1 };
        if self.spans.len() < end {
            self.spans.resize(end, 0);
        }
        self.spans[col..end].fill(below);
    }
    fn end_row(&mut self) {
        let Some(row) = self.rows.last_mut() else { return };
        // Places after the last cell that are still covered from above count this row too.
        for n in self.spans.iter_mut().skip(row.len()) {
            *n = n.saturating_sub(1);
        }
        // A title over the whole table often has a `colspan` larger than the table.
        while row.len() > 1 && row.last().is_some_and(String::is_empty) {
            row.pop();
        }
    }
}

pub fn convert(html: &str) -> Extracted {
    convert_with(html, ImgMode::Off)
}

pub fn convert_with(html: &str, img_mode: ImgMode<'_>) -> Extracted {
    convert_opts(html, img_mode, false)
}

fn non_ws(s: &str) -> usize {
    s.chars().filter(|c| !c.is_whitespace()).count()
}

/// Below this much text, a `<main>` element is compared with the page without its chrome.
const MIN_MAIN_CHARS: usize = 200;
/// Below this much text, the cleaned page counts as empty and the whole page is kept.
const MIN_KEPT_CHARS: usize = 50;

/// Convert HTML. With `main_content`, only the page's content is kept: its `<main>` (or
/// `role="main"`), else its only `<article>`, else the page without its chrome (see
/// [`is_chrome`]). If that leaves almost nothing while the page has more, the whole page is
/// kept with a warning. `Extracted::main_content` says which applied.
pub fn convert_opts(html: &str, img_mode: ImgMode<'_>, main_content: bool) -> Extracted {
    if !main_content {
        return convert_raw(html, img_mode, Pick::Whole(false));
    }
    let mut picked = convert_raw(html, img_mode, Pick::Main);
    if picked.main_content.is_none() || non_ws(&picked.content) < MIN_MAIN_CHARS {
        let filtered = convert_raw(html, img_mode, Pick::Whole(true));
        if picked.main_content.is_none() || non_ws(&filtered.content) > non_ws(&picked.content) * 2 {
            picked = filtered;
        }
    }
    if non_ws(&picked.content) < MIN_KEPT_CHARS {
        let full = convert_raw(html, img_mode, Pick::Whole(false));
        if non_ws(&full.content) > non_ws(&picked.content) * 2 {
            let mut full = full;
            full.main_content = Some("full_page");
            full.warnings.push("no main content was found, so the whole page was kept (menus, header and footer included)".into());
            return full;
        }
    }
    picked
}

#[derive(Clone, Copy)]
enum Pick {
    /// Only the `<main>` element (or the only `<article>`); `main_content` stays `None` if none.
    Main,
    /// The whole document; `true` leaves out site chrome.
    Whole(bool),
}

/// The page's main element: the first visible `<main>` / `role="main"`, else its only `<article>`.
fn find_main(dom: &tl::VDom) -> Option<NodeHandle> {
    let mut articles = Vec::new();
    for (i, n) in dom.nodes().iter().enumerate() {
        let Some(t) = n.as_tag() else { continue };
        let name = t.name().as_utf8_str().to_ascii_lowercase();
        if is_main(t, &name) && !is_chrome(t, &name, true) {
            return Some(NodeHandle::new(i as u32));
        }
        if name == "article" {
            articles.push(NodeHandle::new(i as u32));
        }
    }
    (articles.len() == 1).then(|| articles[0])
}

fn convert_raw(html: &str, img_mode: ImgMode<'_>, pick: Pick) -> Extracted {
    let cleaned = strip_blocks(html);
    let mut ex = Extracted::default();
    let dom = match tl::parse(&cleaned, tl::ParserOptions::default()) {
        Ok(d) => d,
        Err(_) => {
            ex.content = cleaned.clone();
            ex.warnings.push("HTML could not be parsed; returned as text".into());
            return ex;
        }
    };
    let parser = dom.parser();
    let mut ctx = Ctx {
        parser,
        out: String::with_capacity(cleaned.len() / 2),
        line: String::new(),
        lists: Vec::new(),
        pre: 0,
        title: None,
        images: 0,
        img_mode,
        inline: Vec::new(),
        table: None,
        skip_chrome: matches!(pick, Pick::Main | Pick::Whole(true)),
        in_content: 0,
    };
    match pick {
        Pick::Main => {
            let Some(main) = find_main(&dom) else { return ex };
            // The title still comes from <head>.
            if let Some(head) =
                dom.nodes().iter().position(|n| n.as_tag().is_some_and(|t| t.name().as_utf8_str().eq_ignore_ascii_case("head")))
            {
                ctx.node(&NodeHandle::new(head as u32), 0);
            }
            ctx.node(&main, 0);
            ex.main_content = Some("main_element");
        }
        Pick::Whole(skip) => {
            for h in dom.children() {
                ctx.node(h, 0);
            }
            if skip {
                ex.main_content = Some("without_chrome");
            }
        }
    }
    ctx.flush();
    if ctx.images > 0 && matches!(ctx.img_mode, ImgMode::Off) {
        ex.warnings.push(format!("{} image(s) were not transcribed", ctx.images));
    }
    ex.inline_images = std::mem::take(&mut ctx.inline);
    ex.title_hint = ctx.title;
    ex.content = ctx.out;
    ex
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converts_basic_html() {
        let ex = convert(
            "<html><head><title>T &amp; U</title><script>if(a<b){}</script></head><body><h1>Hello</h1><p>One <b>bold</b> and <a href=\"https://x.com\">link</a>.</p><ul><li>a</li><li>b</li></ul><table><tr><th>h1</th><th>h2</th></tr><tr><td>1</td><td>2|3</td></tr></table><pre>code\n  x</pre></body></html>",
        );
        assert_eq!(ex.title_hint.as_deref(), Some("T & U"));
        let c = &ex.content;
        assert!(c.contains("# Hello\n"), "{c}");
        assert!(c.contains("One **bold** and [link](https://x.com)."), "{c}");
        assert!(c.contains("- a\n- b\n"), "{c}");
        assert!(c.contains("| h1 | h2 |\n| --- | --- |\n| 1 | 2\\|3 |"), "{c}");
        assert!(c.contains("```\ncode\n  x\n```"), "{c}");
        assert!(!c.contains("if(a"), "{c}");
    }
    const BODY: &str = "Our quarterly results were strong across every region, with revenue up twelve percent and margins improving in all three product lines this year.";

    fn site(main: &str) -> String {
        format!(
            "<html><head><title>Results</title></head><body>\
             <header><a href=\"/\">Acme</a><nav><ul><li><a href=\"/a\">About</a></li><li><a href=\"/p\">Products</a></li></ul></nav></header>\
             <div id=\"cookie-banner\">We use cookies. Accept all?</div><a class=\"skip-link\" href=\"#c\">Skip to content</a>\
             {main}\
             <aside>Popular posts: one, two, three</aside><div style=\"display: none\">hidden promo</div>\
             <footer>© 2026 Acme. All rights reserved.</footer></body></html>"
        )
    }

    fn chrome_free(c: &str) {
        for junk in ["About", "Products", "cookies", "Skip to content", "Popular posts", "hidden promo", "All rights reserved"] {
            assert!(!c.contains(junk), "{junk} should be gone: {c}");
        }
    }

    #[test]
    fn main_content_keeps_the_main_element() {
        let html = site(&format!(
            "<main><article><header><h1>Q3 results</h1><p>By Ana</p></header><p>{BODY}</p><footer>Tags: finance</footer></article></main>"
        ));
        let ex = convert_opts(&html, ImgMode::Off, true);
        assert_eq!(ex.main_content, Some("main_element"));
        assert_eq!(ex.title_hint.as_deref(), Some("Results"), "the title still comes from <head>");
        chrome_free(&ex.content);
        // An article's own header and footer are content.
        assert!(
            ex.content.contains("# Q3 results") && ex.content.contains("By Ana") && ex.content.contains("Tags: finance"),
            "{}",
            ex.content
        );
        // Off: the whole page, as before.
        let all = convert_opts(&html, ImgMode::Off, false);
        assert!(all.main_content.is_none() && all.content.contains("Products") && all.content.contains("All rights reserved"));
    }

    #[test]
    fn main_content_without_markup_drops_the_chrome() {
        let ex = convert_opts(&site(&format!("<div class=\"content\"><h1>Q3 results</h1><p>{BODY}</p></div>")), ImgMode::Off, true);
        assert_eq!(ex.main_content, Some("without_chrome"));
        chrome_free(&ex.content);
        assert!(ex.content.contains(BODY));
        // Two articles (a listing): no single main element, so the chrome is filtered instead.
        let ex = convert_opts(&site(&format!("<article><p>{BODY}</p></article><article><p>{BODY}</p></article>")), ImgMode::Off, true);
        assert_eq!(ex.main_content, Some("without_chrome"));
        assert_eq!(ex.content.matches("quarterly").count(), 2);
    }

    #[test]
    fn main_content_falls_back_to_the_whole_page() {
        // An empty <main> (filled by script) and everything else in chrome: keep the page.
        let html = format!("<body><main></main><nav><p>{BODY}</p><p>{BODY}</p></nav></body>");
        let ex = convert_opts(&html, ImgMode::Off, true);
        assert_eq!(ex.main_content, Some("full_page"));
        assert!(ex.content.contains(BODY) && ex.warnings[0].contains("whole page"), "{ex:?}");
        // A main element too small next to the filtered page is passed over.
        let html = format!("<body><main><p>Hi</p></main><div><p>{BODY}</p><p>{BODY}</p></div></body>");
        assert_eq!(convert_opts(&html, ImgMode::Off, true).main_content, Some("without_chrome"));
    }

    #[test]
    fn merged_cells_keep_their_columns() {
        let t = |h: &str| convert(&format!("<table>{h}</table>")).content;
        assert_eq!(
            t(
                "<tr><th>Region</th><th colspan=2>2025</th><th>Notes</th></tr><tr><td rowspan='2'>North</td><td>1</td><td>2</td><td>ok</td></tr>\
               <tr><td>3</td><td>4</td><td>late</td></tr><tr><td>South</td><td>5</td></tr>"
            ),
            "| Region | 2025 |  | Notes |\n| --- | --- | --- | --- |\n| North | 1 | 2 | ok |\n|  | 3 | 4 | late |\n| South | 5 |  |  |\n\n"
        );
        // Both at once, and a span in the last column.
        assert_eq!(
            t(
                "<tr><td>a</td><td rowspan=2 colspan=2>b</td><td rowspan=2>c</td></tr><tr><td>d</td></tr><tr><td>e</td><td>f</td><td>g</td><td>h</td></tr>"
            ),
            "| a | b |  | c |\n| --- | --- | --- | --- |\n| d |  |  |  |\n| e | f | g | h |\n\n"
        );
        // A span wider than the table adds no columns, and one longer than its section stops there.
        assert_eq!(
            t("<thead><tr><th colspan=100 rowspan=0>Title</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody>"),
            "| Title |  |\n| --- | --- |\n| 1 | 2 |\n\n"
        );
        assert_eq!(t("<tr><td colspan=x rowspan=-1>1</td><td>2</td></tr>"), "| 1 | 2 |\n| --- | --- |\n\n");
        // Nested tables keep to their own columns.
        assert_eq!(
            t("<tr><td rowspan=2>a</td><td><table><tr><td colspan=3>x</td><td>y</td></tr></table></td></tr><tr><td>b</td></tr>"),
            "| a | x / y |\n| --- | --- |\n|  | b |\n\n"
        );
    }

    #[test]
    fn closing_tags_with_space_before_the_bracket() {
        let ex = convert("<body><ul><li><a href=\"#c\"\n>Skip</a\n  ></li></ul><div><p>Hello world</p></div></body>");
        assert_eq!(ex.content, "- Skip\n\nHello world\n\n");
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a &lt;b&gt; &#65;&#x42; &bogus; & c"), "a <b> AB &bogus; & c");
    }
    #[test]
    fn deep_nesting_does_not_overflow() {
        let html = "<div>".repeat(5000) + "deep" + &"</div>".repeat(5000);
        let ex = convert(&html);
        assert!(ex.content.contains("deep"));
    }
}
