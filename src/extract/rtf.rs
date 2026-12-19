//! RTF: text, paragraphs, bold and italic, and tables (rows of cells). Embedded pictures,
//! objects, fonts, colours and document metadata are skipped; nothing is executed.

use super::{ExtractError, Extracted, XResult, write_table};
use std::path::Path;

/// Destinations whose text is not part of the document body.
const SKIP: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "listtable",
    "listoverridetable",
    "revtbl",
    "rsidtbl",
    "generator",
    "xmlnstbl",
    "themedata",
    "colorschememapping",
    "datastore",
    "latentstyles",
    "fldinst",
    "filetbl",
    "pgdsctbl",
    "shpinst",
    "nonshppict",
    "bkmkstart",
    "bkmkend",
];
const MAX_DEPTH: usize = 512;

#[derive(Clone)]
struct State {
    skip: bool,
    bold: bool,
    italic: bool,
    /// `\ucN`: characters that follow a `\u` escape as a fallback for old readers.
    uc: usize,
    codepage: &'static encoding_rs::Encoding,
}

#[derive(Default)]
struct Out {
    md: String,
    para: String,
    /// Open run of styled text: (bold, italic, text).
    run: (bool, bool, String),
    row: Vec<String>,
    rows: Vec<Vec<String>>,
    in_table: bool,
    title: Option<String>,
}

impl Out {
    fn text(&mut self, st: &State, s: &str) {
        if (st.bold, st.italic) != (self.run.0, self.run.1) {
            self.flush_run();
            self.run.0 = st.bold;
            self.run.1 = st.italic;
        }
        self.run.2.push_str(s);
    }
    fn flush_run(&mut self) {
        let (b, i, t) = std::mem::take(&mut self.run);
        if t.trim().is_empty() || !(b || i) {
            self.para.push_str(&t);
            return;
        }
        let m = match (b, i) {
            (true, true) => "***",
            (true, false) => "**",
            _ => "*",
        };
        let lead = &t[..t.len() - t.trim_start().len()];
        let trail = &t[t.trim_end().len()..];
        self.para.push_str(&format!("{lead}{m}{}{m}{trail}", t.trim()));
    }
    fn end_para(&mut self) {
        self.flush_run();
        let p = std::mem::take(&mut self.para);
        let p = p.trim();
        if self.in_table {
            // A paragraph inside a cell: kept on its own line in that cell.
            if !p.is_empty() {
                self.para = format!("{p}\n");
            }
            return;
        }
        if !p.is_empty() {
            self.md.push_str(&p.replace('\n', "  \n"));
            self.md.push_str("\n\n");
        }
    }
    fn end_cell(&mut self) {
        self.flush_run();
        self.row.push(std::mem::take(&mut self.para).trim().to_string());
    }
    fn end_row(&mut self) {
        self.flush_run();
        if !self.para.trim().is_empty() {
            self.end_cell();
        }
        let row = std::mem::take(&mut self.row);
        if row.iter().any(|c| !c.is_empty()) {
            self.rows.push(row);
        }
    }
    fn end_table(&mut self) {
        if !self.rows.is_empty() {
            write_table(&mut self.md, &std::mem::take(&mut self.rows));
        }
        self.in_table = false;
    }
}

fn codepage(n: i32) -> &'static encoding_rs::Encoding {
    let label = match n {
        437 | 850 | 1252 => "windows-1252",
        65001 => "utf-8",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        10000 => "macintosh",
        874 => "windows-874",
        1250..=1258 => return encoding_rs::Encoding::for_label(format!("windows-{n}").as_bytes()).unwrap_or(encoding_rs::WINDOWS_1252),
        _ => "windows-1252",
    };
    encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::WINDOWS_1252)
}

pub fn convert(src: &[u8]) -> Extracted {
    let mut out = Out::default();
    let mut st = State { skip: false, bold: false, italic: false, uc: 1, codepage: encoding_rs::WINDOWS_1252 };
    let mut stack: Vec<State> = Vec::new();
    // `\'hh` bytes are collected so multi-byte code pages decode as a whole.
    let mut bytes: Vec<u8> = Vec::new();
    let mut skip_chars = 0usize;
    let mut in_title = false;
    let mut title_depth = 0usize;
    let mut title = String::new();
    let mut i = 0;
    let mut too_deep = false;

    macro_rules! flush_bytes {
        () => {
            if !bytes.is_empty() {
                let s = st.codepage.decode_without_bom_handling(&bytes).0.into_owned();
                bytes.clear();
                if !st.skip {
                    out.text(&st, &s);
                }
            }
        };
    }

    while i < src.len() {
        let c = src[i];
        match c {
            b'{' => {
                flush_bytes!();
                if stack.len() >= MAX_DEPTH {
                    too_deep = true;
                    break;
                }
                stack.push(st.clone());
                i += 1;
                // `{\*\dest ...}`: an optional destination the reader may ignore.
                if src[i..].starts_with(b"\\*") {
                    st.skip = true;
                }
            }
            b'}' => {
                flush_bytes!();
                if in_title && stack.len() <= title_depth {
                    in_title = false;
                }
                if let Some(s) = stack.pop() {
                    st = s;
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&n) = src.get(i) else { break };
                if n.is_ascii_alphabetic() {
                    let start = i;
                    while i < src.len() && src[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let word = std::str::from_utf8(&src[start..i]).unwrap_or("");
                    let num_start = i;
                    if i < src.len() && (src[i] == b'-' || src[i].is_ascii_digit()) {
                        i += 1;
                        while i < src.len() && src[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    let param: Option<i32> = std::str::from_utf8(&src[num_start..i]).ok().and_then(|s| s.parse().ok());
                    if src.get(i) == Some(&b' ') {
                        i += 1;
                    }
                    if word != "u" {
                        flush_bytes!();
                    }
                    match word {
                        w if SKIP.contains(&w) => st.skip = true,
                        "title" => {
                            st.skip = true;
                            in_title = true;
                            title_depth = stack.len();
                        }
                        "ansicpg" => st.codepage = codepage(param.unwrap_or(1252)),
                        "mac" => st.codepage = codepage(10000),
                        "uc" => st.uc = param.unwrap_or(1).max(0) as usize,
                        "u" => {
                            flush_bytes!();
                            let v = param.unwrap_or(0);
                            let v = if v < 0 { (v + 65_536) as u32 } else { v as u32 };
                            let ch = char::from_u32(v).unwrap_or('\u{fffd}');
                            if in_title {
                                title.push(ch);
                            } else if !st.skip {
                                out.text(&st, &ch.to_string());
                            }
                            skip_chars = st.uc;
                        }
                        "par" | "sect" | "page" if !st.skip => out.end_para(),
                        "line" if !st.skip => out.text(&st, "\n"),
                        "tab" if !st.skip => out.text(&st, " "),
                        "emdash" if !st.skip => out.text(&st, "—"),
                        "endash" if !st.skip => out.text(&st, "–"),
                        "bullet" if !st.skip => out.text(&st, "•"),
                        "lquote" if !st.skip => out.text(&st, "‘"),
                        "rquote" if !st.skip => out.text(&st, "’"),
                        "ldblquote" if !st.skip => out.text(&st, "“"),
                        "rdblquote" if !st.skip => out.text(&st, "”"),
                        "b" => st.bold = param != Some(0),
                        "i" => st.italic = param != Some(0),
                        "plain" => {
                            st.bold = false;
                            st.italic = false;
                        }
                        "trowd" if !st.skip => {
                            if !out.in_table {
                                out.end_para();
                                out.in_table = true;
                            }
                        }
                        "intbl" if !st.skip && !out.in_table => {
                            out.end_para();
                            out.in_table = true;
                        }
                        "cell" if !st.skip => out.end_cell(),
                        "row" if !st.skip => out.end_row(),
                        // A paragraph that is not in a table ends the table.
                        "pard" if !st.skip && out.in_table => {
                            // `\pard` also starts each cell paragraph; the table only ends
                            // when the paragraph that follows has no `\intbl`.
                            let rest = &src[i..src.len().min(i + 200)];
                            let next_par = rest.windows(4).position(|w| w == b"\\par" || w == b"\\cel" || w == b"\\row");
                            let has_intbl = rest.windows(6).take(next_par.unwrap_or(rest.len())).any(|w| w == b"\\intbl");
                            if !has_intbl && out.row.is_empty() && out.para.trim().is_empty() {
                                out.end_table();
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                match n {
                    b'\'' => {
                        let hex =
                            src.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                        i += 3;
                        if skip_chars > 0 {
                            skip_chars -= 1;
                        } else if let Some(b) = hex {
                            if in_title {
                                title.push_str(&st.codepage.decode_without_bom_handling(&[b]).0);
                            } else {
                                bytes.push(b);
                            }
                        }
                        continue;
                    }
                    b'~' => out.text(&st, "\u{a0}"),
                    b'-' | b'_' => {}
                    b'\n' | b'\r' if !st.skip => out.end_para(),
                    b'{' | b'}' | b'\\' if !st.skip => {
                        flush_bytes!();
                        if in_title {
                            title.push(n as char);
                        } else {
                            out.text(&st, &(n as char).to_string());
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                // Plain text up to the next control character.
                let start = i;
                while i < src.len() && !matches!(src[i], b'{' | b'}' | b'\\' | b'\r' | b'\n') {
                    i += 1;
                }
                let mut chunk = &src[start..i];
                // Characters after `\u` that stand in for it in old readers.
                while skip_chars > 0 && !chunk.is_empty() {
                    chunk = &chunk[1..];
                    skip_chars -= 1;
                }
                if in_title {
                    title.push_str(&st.codepage.decode_without_bom_handling(chunk).0);
                } else if !st.skip {
                    bytes.extend_from_slice(chunk);
                }
            }
        }
    }
    flush_bytes!();
    out.end_para();
    if out.in_table || !out.rows.is_empty() {
        out.end_row();
        out.end_table();
    }
    let title = title.trim().to_string();
    out.title = (!title.is_empty()).then_some(title);
    let mut ex = Extracted { title_hint: out.title.take(), content: out.md, ..Default::default() };
    if too_deep {
        ex.warnings.push(format!("groups nested deeper than {MAX_DEPTH} levels; the rest was skipped"));
    }
    ex
}

pub fn extract(path: &Path) -> XResult<Extracted> {
    let bytes = std::fs::read(path).map_err(|e| ExtractError::Corrupt(e.to_string()))?;
    if !bytes.starts_with(b"{\\rtf") {
        return Err(ExtractError::Corrupt("not an RTF document".into()));
    }
    let mut ex = convert(&bytes);
    if bytes.windows(5).any(|w| w == b"\\pict") {
        ex.warnings.push("embedded pictures were not transcribed".into());
    }
    Ok(ex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_styles_and_escapes() {
        let rtf = br#"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0 Times;}}{\colortbl;\red0\green0\blue0;}
{\info{\title Quarterly report}{\author Ana}}
{\*\generator Riched20;}\pard Hello {\b bold} and {\i italic} text.\par
Caf\'e9 na\u239?ve \u8364? 5\line next line\par
{\pict\pngblip 89504e47}Braces \{ \} and \\ backslash.\par
}"#;
        let ex = convert(rtf);
        assert_eq!(ex.title_hint.as_deref(), Some("Quarterly report"));
        assert_eq!(ex.content, "Hello **bold** and *italic* text.\n\nCafé naïve € 5  \nnext line\n\nBraces { } and \\ backslash.\n\n");
    }

    #[test]
    fn tables() {
        let rtf = br#"{\rtf1\ansi Before.\par
\trowd\cellx1000\cellx2000\pard\intbl Name\cell Qty\cell\row
\trowd\cellx1000\cellx2000\pard\intbl Apples\cell 3\cell\row
\pard After.\par}"#;
        let c = convert(rtf).content;
        assert_eq!(c, "Before.\n\n| Name | Qty |\n| --- | --- |\n| Apples | 3 |\n\nAfter.\n\n");
    }

    #[test]
    fn code_pages() {
        // Windows-1251 (Cyrillic) and Shift-JIS bytes.
        assert_eq!(convert(br"{\rtf1\ansi\ansicpg1251 \'cf\'f0\'e8\'e2\'e5\'f2\par}").content, "Привет\n\n");
        assert_eq!(convert(br"{\rtf1\ansi\ansicpg932 \'93\'fa\'96\'7b\par}").content, "日本\n\n");
    }
}
