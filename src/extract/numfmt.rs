//! Spreadsheet number formats: show a numeric cell the way the spreadsheet does, so dates
//! are dates (not serial numbers like `46096`), percentages are percentages and currency keeps
//! its symbol and decimals.

/// How a cell's number is shown.
#[derive(Debug, Clone, PartialEq)]
pub enum NumFmt {
    /// As stored (with floating-point noise trimmed).
    General,
    /// A date and/or time. `elapsed`: `[h]` style total hours.
    DateTime { date: bool, time: bool, seconds: bool, elapsed: bool },
    /// Percentage with this many decimals.
    Percent { decimals: usize },
    /// Fixed decimals, optional thousands separator, and literal text around the number
    /// (currency symbols, units).
    Number { decimals: usize, thousands: bool, prefix: String, suffix: String },
}

/// The format code of a built-in number format id (ECMA-376 18.8.30).
pub fn builtin(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "General",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        14 => "yyyy-mm-dd",
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        22 => "yyyy-mm-dd h:mm",
        37 | 38 => "#,##0",
        39 | 40 => "#,##0.00",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mm:ss.0",
        // Locale-specific date formats (CJK and others) use ids 27-36 and 50-58.
        27..=36 | 50..=58 => "yyyy-mm-dd",
        _ => return None,
    })
}

/// Classify a format code. Only the first section (positive numbers) is used.
pub fn parse(code: &str) -> NumFmt {
    // Split off the first section, and turn literals into plain text: "quoted", \x, [$€-407].
    let mut section = String::new(); // format characters only
    let mut literal_before = String::new();
    let mut literal_after = String::new();
    let mut seen_digit = false;
    let mut elapsed = false;
    let mut chars = code.chars().peekable();
    let mut push_lit = |s: &str, seen_digit: bool| {
        if seen_digit { literal_after.push_str(s) } else { literal_before.push_str(s) }
    };
    while let Some(c) = chars.next() {
        match c {
            ';' => break,
            '"' => {
                let mut s = String::new();
                for d in chars.by_ref() {
                    if d == '"' {
                        break;
                    }
                    s.push(d);
                }
                push_lit(&s, seen_digit);
            }
            '\\' => {
                if let Some(d) = chars.next() {
                    push_lit(&d.to_string(), seen_digit);
                }
            }
            // `_x` (space as wide as x) and `*x` (repeat x to fill): layout only.
            '_' | '*' => {
                chars.next();
            }
            '[' => {
                let mut s = String::new();
                for d in chars.by_ref() {
                    if d == ']' {
                        break;
                    }
                    s.push(d);
                }
                if let Some(cur) = s.strip_prefix('$') {
                    // [$€-407]: a currency symbol and a locale.
                    let sym = cur.split('-').next().unwrap_or("");
                    push_lit(sym, seen_digit);
                } else if matches!(s.to_ascii_lowercase().as_str(), "h" | "hh" | "m" | "mm" | "s" | "ss") {
                    elapsed = true;
                    section.push_str(&s.to_ascii_lowercase());
                }
                // Colours and conditions ([Red], [>100]) are ignored.
            }
            '$' | '€' | '£' | '¥' | '₹' | '₩' | '₽' | '¢' => push_lit(&c.to_string(), seen_digit),
            '0' | '#' | '?' => {
                seen_digit = true;
                section.push(c);
            }
            _ => section.push(c),
        }
    }
    let lower = section.to_ascii_lowercase();
    if lower.contains("general") || lower.trim() == "@" || lower.trim().is_empty() {
        return NumFmt::General;
    }
    // Date/time tokens, once AM/PM markers are out of the way ("m" alone is month or minute).
    let tokens = lower.replace("am/pm", "").replace("a/p", "");
    let (has_date, has_time) = (tokens.contains(['y', 'd']), tokens.contains(['h', 's']));
    if has_date || has_time || (tokens.contains('m') && !tokens.contains(['0', '#', '?'])) {
        let date = has_date || !has_time;
        return NumFmt::DateTime { date, time: has_time, seconds: tokens.contains('s'), elapsed };
    }
    let decimals = lower.split_once('.').map_or(0, |(_, d)| d.chars().take_while(|c| matches!(c, '0' | '#' | '?')).count());
    if lower.contains('%') {
        return NumFmt::Percent { decimals };
    }
    if lower.contains('e') {
        return NumFmt::General; // scientific
    }
    let int_part = lower.split('.').next().unwrap_or("");
    let thousands = int_part.contains(',') && int_part.contains(['0', '#']);
    // Only symbols and units are kept around the number, not stray spacing.
    let clean = |s: &str| s.trim().to_string();
    NumFmt::Number { decimals, thousands, prefix: clean(&literal_before), suffix: clean(&literal_after) }
}

/// Round half away from zero, as spreadsheets do (`format!` rounds exact halves to even).
fn round_to(v: f64, decimals: usize) -> f64 {
    let p = 10f64.powi(decimals.min(15) as i32);
    (v * p).round() / p
}

fn group_thousands(int: &str) -> String {
    let mut out = String::with_capacity(int.len() + int.len() / 3);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Trim floating-point noise: `0.30000000000000004` -> `0.3` (15 significant digits, as
/// spreadsheets show).
pub fn general(v: f64, raw: &str) -> String {
    if !v.is_finite() || raw.len() <= 15 {
        return raw.to_string();
    }
    let mag = if v == 0.0 { 0 } else { v.abs().log10().floor() as i32 };
    let decimals = (14 - mag).clamp(0, 15) as usize;
    let s = format!("{v:.decimals$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

/// A date serial as a calendar date-time: `(year, month, day, hour, minute, second)`.
fn serial_to_datetime(serial: f64, date1904: bool) -> Option<(i32, u8, u8, u32, u32, u32)> {
    if !serial.is_finite() || !(0.0..2_958_466.0).contains(&serial) {
        return None;
    }
    let mut days = serial.floor() as i64;
    let mut secs = ((serial - serial.floor()) * 86_400.0).round() as i64;
    if secs >= 86_400 {
        days += 1;
        secs -= 86_400;
    }
    // 1900 system: serial 1 is 1900-01-01, and Lotus's phantom 1900-02-29 is serial 60.
    let base = if date1904 {
        time::Date::from_calendar_date(1904, time::Month::January, 1).ok()?
    } else if days < 61 {
        if days == 60 {
            return Some((1900, 2, 29, (secs / 3600) as u32, (secs % 3600 / 60) as u32, (secs % 60) as u32));
        }
        time::Date::from_calendar_date(1899, time::Month::December, 31).ok()?
    } else {
        time::Date::from_calendar_date(1899, time::Month::December, 30).ok()?
    };
    let d = base.checked_add(time::Duration::days(days))?;
    Some((d.year(), d.month() as u8, d.day(), (secs / 3600) as u32, (secs % 3600 / 60) as u32, (secs % 60) as u32))
}

/// Show a numeric cell value with its format. `raw` is the stored value.
pub fn format(raw: &str, fmt: &NumFmt, date1904: bool) -> String {
    let Ok(v) = raw.trim().parse::<f64>() else { return raw.to_string() };
    match fmt {
        NumFmt::General => general(v, raw.trim()),
        NumFmt::DateTime { date, time, seconds, elapsed } => {
            if *elapsed {
                let total = (v * 86_400.0).round() as i64;
                let (h, m, s) = (total / 3600, total % 3600 / 60, total % 60);
                return if *seconds { format!("{h}:{m:02}:{s:02}") } else { format!("{h}:{m:02}") };
            }
            let Some((y, mo, d, h, mi, s)) = serial_to_datetime(v, date1904) else { return raw.to_string() };
            let t = if *seconds { format!("{h:02}:{mi:02}:{s:02}") } else { format!("{h:02}:{mi:02}") };
            match (date, time) {
                (true, true) => format!("{y:04}-{mo:02}-{d:02} {t}"),
                (true, false) => format!("{y:04}-{mo:02}-{d:02}"),
                _ => t,
            }
        }
        NumFmt::Percent { decimals } => format!("{:.*}%", decimals, round_to(v * 100.0, *decimals)),
        NumFmt::Number { decimals, thousands, prefix, suffix } => {
            let s = format!("{:.*}", decimals, round_to(v.abs(), *decimals));
            let (int, frac) = s.split_once('.').map_or((s.as_str(), None), |(a, b)| (a, Some(b)));
            let int = if *thousands { group_thousands(int) } else { int.to_string() };
            let num = match frac {
                Some(f) => format!("{int}.{f}"),
                None => int,
            };
            let sign = if v < 0.0 && s.chars().any(|c| matches!(c, '1'..='9')) { "-" } else { "" };
            let sp = |a: &str| if a.chars().last().is_some_and(char::is_alphabetic) { " " } else { "" };
            let after = |a: &str| if a.chars().next().is_some_and(char::is_alphabetic) { format!(" {a}") } else { a.to_string() };
            format!("{sign}{prefix}{}{num}{}", sp(prefix), if suffix.is_empty() { String::new() } else { after(suffix) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(raw: &str, code: &str) -> String {
        format(raw, &parse(code), false)
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(f("46096", "yyyy-mm-dd"), "2026-03-15");
        assert_eq!(f("46096", "m/d/yyyy"), "2026-03-15");
        assert_eq!(f("46096", "d-mmm-yy"), "2026-03-15");
        assert_eq!(f("46096", "mmm-yy"), "2026-03-15");
        assert_eq!(f("46096.75", "m/d/yyyy h:mm"), "2026-03-15 18:00");
        assert_eq!(f("0.5", "h:mm AM/PM"), "12:00");
        assert_eq!(f("0.75", "h:mm:ss"), "18:00:00");
        assert_eq!(f("1.5", "[h]:mm:ss"), "36:00:00", "elapsed hours");
        assert_eq!(f("1", "yyyy-mm-dd"), "1900-01-01");
        assert_eq!(f("61", "yyyy-mm-dd"), "1900-03-01");
        assert_eq!(f("0", "yyyy-mm-dd"), "1899-12-31");
        assert_eq!(format("0", &parse("yyyy-mm-dd"), true), "1904-01-01");
        assert_eq!(f("44927", r#"dddd", "mmmm d", "yyyy"#), "2023-01-01");
        assert_eq!(f("not a number", "yyyy-mm-dd"), "not a number");
    }

    #[test]
    fn numbers_percent_currency() {
        assert_eq!(f("0.125", "0%"), "13%");
        assert_eq!(f("0.125", "0.00%"), "12.50%");
        assert_eq!(f("1234567.891", "#,##0.00"), "1,234,567.89");
        assert_eq!(f("1234.5", r##""$"#,##0.00"##), "$1,234.50");
        assert_eq!(f("-1234.5", "$#,##0.00_);[Red]($#,##0.00)"), "-$1,234.50");
        assert_eq!(f("1234.5", "[$€-407] #,##0.00"), "€1,234.50");
        assert_eq!(f("1234.5", "#,##0.00 [$€-407]"), "1,234.50€");
        assert_eq!(f("12", r#"0 "kg""#), "12 kg");
        assert_eq!(f("12", "0"), "12");
        assert_eq!(f("-0.001", "0.00"), "0.00", "no negative zero");
        assert_eq!(f("0.30000000000000004", "General"), "0.3");
        assert_eq!(f("123456789012", "General"), "123456789012");
        assert_eq!(f("1.5E-3", "0.00E+00"), "1.5E-3");
        assert_eq!(f("42", "@"), "42");
    }
}
