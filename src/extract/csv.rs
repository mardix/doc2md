//! CSV and TSV: one record per row, or tables with `table_format: table`. The delimiter
//! (`,` `;` tab `|`) and the character set are detected.

use super::records::{Header, write_record, write_tables};
use super::{ExtractError, Extracted, XResult};
use crate::rpc::TableFormat;
use std::path::Path;

const MAX_COLS: usize = 16_384;

/// The delimiter that splits the first lines into the same number of fields most often.
fn detect_delimiter(text: &str) -> char {
    let sample: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).take(20).collect();
    let mut best = (',', 0usize);
    for d in [',', ';', '\t', '|'] {
        let counts: Vec<usize> = sample.iter().map(|l| parse(l, d).first().map_or(0, Vec::len)).collect();
        let Some(&first) = counts.first() else { continue };
        if first < 2 {
            continue;
        }
        let agree = counts.iter().filter(|&&c| c == first).count();
        if agree > best.1 {
            best = (d, agree);
        }
    }
    best.0
}

/// RFC 4180: fields separated by `delim`, `"quoted"` fields may hold the delimiter, newlines
/// and `""` (a quote).
fn parse(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let (mut row, mut field) = (Vec::new(), String::new());
    let (mut quoted, mut at_start) = (false, true);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if at_start => {
                quoted = true;
                at_start = false;
            }
            c if c == delim => {
                if row.len() < MAX_COLS {
                    row.push(std::mem::take(&mut field));
                } else {
                    field.clear();
                }
                at_start = true;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_start = true;
            }
            _ => {
                field.push(c);
                at_start = false;
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

pub fn extract(path: &Path, format: TableFormat) -> XResult<Extracted> {
    let bytes = std::fs::read(path).map_err(|e| ExtractError::Corrupt(e.to_string()))?;
    let (text, fallback) = super::decode_text(&bytes, "windows-1252");
    let mut ex = Extracted::default();
    if fallback {
        ex.warnings.push("the file was not UTF-8; it was read as Windows-1252".into());
    }
    let blank = |r: &[String]| r.iter().all(|c| c.trim().is_empty());
    let mut rows = parse(&text, detect_delimiter(&text)).into_iter().skip_while(|r| blank(r));
    let Some(header) = rows.next() else {
        return Ok(ex);
    };
    // Rows keep their position in the file: blank rows are left out but counted.
    let (numbers, rows): (Vec<usize>, Vec<Vec<String>>) = rows.enumerate().filter(|(_, r)| !blank(r)).map(|(i, r)| (i + 1, r)).unzip();
    let mut out = String::with_capacity(text.len() * 2);
    if format == TableFormat::Table || rows.is_empty() {
        write_tables(&mut out, &header, &rows);
    } else {
        let header = Header::new(&header);
        for (n, row) in numbers.iter().zip(&rows) {
            write_record(&mut out, *n, &header, row);
        }
    }
    ex.content = out;
    Ok(ex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quotes_and_detects_delimiters() {
        let rows = parse("a,\"b, c\",\"say \"\"hi\"\"\"\r\n1,\"two\nlines\",3\n", ',');
        assert_eq!(rows, vec![vec!["a", "b, c", "say \"hi\""], vec!["1", "two\nlines", "3"]]);
        assert_eq!(detect_delimiter("a;b;c\n1;2,5;3\n"), ';', "European CSV with decimal commas");
        assert_eq!(detect_delimiter("a\tb\n1\t2\n"), '\t');
        assert_eq!(detect_delimiter("name,city\nAna,Paris\n"), ',');
        assert_eq!(detect_delimiter("just one column\nvalue\n"), ',');
    }

    #[test]
    fn writes_tables_that_repeat_the_header() {
        let dir = std::env::temp_dir().join(format!("doc2md-csv-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.csv");
        let mut csv = String::from("id;name\n");
        for i in 0..250 {
            csv.push_str(&format!("{i};n|{i}\n"));
        }
        std::fs::write(&p, &csv).unwrap();
        let c = extract(&p, TableFormat::Table).unwrap().content;
        assert_eq!(c.matches("| id | name |").count(), 3, "250 rows: 3 tables");
        assert!(c.contains("| 249 | n\\|249 |"), "pipes are escaped");
        // Records by default; a blank row is left out but counted.
        std::fs::write(&p, "name,city\nAna,Paris\n,\nBo,\n").unwrap();
        assert_eq!(extract(&p, TableFormat::Auto).unwrap().content, "**Row 1**\n- name: Ana\n- city: Paris\n\n**Row 3**\n- name: Bo\n\n");
        std::fs::write(&p, "name,city\n").unwrap();
        assert!(extract(&p, TableFormat::Auto).unwrap().content.starts_with("| name | city |"), "only a header");
        // Windows-1252 (an Excel export) and UTF-16 with a byte-order mark.
        std::fs::write(&p, b"name,city\nJos\xe9,M\xfcnchen\n").unwrap();
        let ex = extract(&p, TableFormat::Table).unwrap();
        assert!(ex.content.contains("| José | München |") && !ex.warnings.is_empty(), "{ex:?}");
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("a\tb\n1\t2\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        std::fs::write(&p, utf16).unwrap();
        assert!(extract(&p, TableFormat::Table).unwrap().content.contains("| 1 | 2 |"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
