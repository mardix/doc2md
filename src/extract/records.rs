//! Rows written as labelled records, where each value sits next to its column name:
//!
//! ```text
//! **Row 1**
//! - name: Ana
//! - city: Paris
//! ```
//!
//! Shared by CSV/TSV, spreadsheets (`table_format: records`) and JSON.

use super::write_table;

/// Rows per table when a list is written as tables; each one repeats the header.
pub const ROWS_PER_TABLE: usize = 100;
/// Longer texts with line breaks are written as a block, so they can still be split in chunks.
const BLOCK_CHARS: usize = 300;

/// Column names: blank ones are named by position, repeated ones are numbered.
pub struct Header(Vec<String>);

impl Header {
    pub fn new(cells: &[String]) -> Header {
        let mut seen = std::collections::HashMap::<String, usize>::new();
        let names = cells.iter().enumerate().map(|(i, c)| {
            let name = if c.trim().is_empty() { format!("column {}", i + 1) } else { label(c) };
            let n = seen.entry(name.clone()).or_insert(0);
            *n += 1;
            if *n > 1 { format!("{name} ({n})") } else { name }
        });
        Header(names.collect())
    }
}

/// A name on one line.
pub fn label(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.is_empty() { "\"\"".into() } else { s }
}

pub fn write_label(out: &mut String, n: usize) {
    out.push_str(&format!("**Row {n}**\n"));
}

/// One row; empty cells are left out, and cells past the header are named by position.
pub fn write_record(out: &mut String, n: usize, header: &Header, row: &[String]) {
    write_label(out, n);
    for (i, v) in row.iter().enumerate().filter(|(_, v)| !v.trim().is_empty()) {
        out.push_str("- ");
        match header.0.get(i) {
            Some(h) => out.push_str(h),
            None => out.push_str(&format!("column {}", i + 1)),
        }
        out.push(':');
        write_value(out, 0, v.trim());
    }
    out.push('\n');
}

/// A text after `- name:` (or `-`) of a bullet at `indent`, up to the end of the line. Line
/// breaks become `<br>`; a long text keeps its lines, indented under the bullet.
pub fn write_value(out: &mut String, indent: usize, v: &str) {
    let v = v.trim_end();
    if !v.contains(['\n', '\r']) {
        out.push(' ');
        out.push_str(if v.is_empty() { "\"\"" } else { v });
        out.push('\n');
        return;
    }
    let fences = v.lines().filter(|l| l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~")).count();
    if v.len() > BLOCK_CHARS && fences % 2 == 0 {
        out.push('\n');
        for line in v.lines() {
            if !line.trim().is_empty() {
                out.extend(std::iter::repeat_n(' ', indent + 2));
                out.push_str(line);
            }
            out.push('\n');
        }
    } else {
        out.push(' ');
        out.push_str(&v.replace("\r\n", "\n").replace(['\n', '\r'], "<br>"));
        out.push('\n');
    }
}

/// Tables of [`ROWS_PER_TABLE`] rows that each repeat the header.
pub fn write_tables(out: &mut String, header: &[String], rows: &[Vec<String>]) {
    if rows.is_empty() {
        write_table(out, &[header.to_vec()]);
    }
    for block in rows.chunks(ROWS_PER_TABLE) {
        let mut table = Vec::with_capacity(block.len() + 1);
        table.push(header.to_vec());
        table.extend_from_slice(block);
        write_table(out, &table);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn records_name_every_value() {
        let mut out = String::new();
        let h = Header::new(&s(&["name", "", "name", "long\nlabel"]));
        write_record(&mut out, 3, &h, &s(&["Ana", "x", "", "a\r\nb", "extra"]));
        write_record(&mut out, 4, &h, &s(&["", "", "Bo"]));
        assert_eq!(out, "**Row 3**\n- name: Ana\n- column 2: x\n- long label: a<br>b\n- column 5: extra\n\n**Row 4**\n- name (2): Bo\n\n");
    }

    #[test]
    fn long_texts_keep_their_lines() {
        let mut out = String::new();
        write_value(&mut out, 2, &format!("{}\n\nsecond", "x".repeat(300)));
        assert_eq!(out, format!("\n    {}\n\n    second\n", "x".repeat(300)));
        // An unclosed code fence would swallow the rest of the document.
        out.clear();
        write_value(&mut out, 0, &format!("{}\n```\ncode", "x".repeat(300)));
        assert!(out.ends_with("<br>```<br>code\n"), "{out}");
    }
}
