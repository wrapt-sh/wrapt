//! The attendee CSV of the event import (plan CM7a 2.4): UTF-8 with an optional byte-order mark,
//! a header row with `email` and an optional `name` (any case and order), quoted fields with
//! commas, doubled quotes and line breaks, blank lines skipped, extra columns ignored. Pure.

/// The largest file, in bytes.
pub(crate) const MAX_BYTES: usize = 1024 * 1024;
/// The most data rows a person may import.
pub(crate) const MAX_ROWS: usize = 2000;
/// The most data rows an agent may import (ADR-0009, CMP-FR-44).
pub(crate) const AGENT_MAX_ROWS: usize = 20;

/// Why a file was refused as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CsvError {
    /// More than [`MAX_BYTES`].
    TooLarge,
    /// No header row.
    NoHeader,
    /// The header has no `email` column.
    NoEmailColumn,
    /// A quoted field is not closed.
    Unterminated,
    /// More data rows than the limit.
    TooManyRows,
}

/// One data row: its number in the file (the header is row 1) and the trimmed cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) row: u32,
    pub(crate) email: String,
    pub(crate) name: Option<String>,
}

/// Splits the text into records of cells. A record that ends at a line break outside quotes; a
/// blank line is an empty record (kept so row numbers match the file).
fn records(text: &str) -> Result<Vec<Vec<String>>, CsvError> {
    let mut out = Vec::new();
    let mut cells: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut was_quoted = false;
    let mut chars = text.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        any = true;
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cell.push(c);
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() && !was_quoted => {
                quoted = true;
                was_quoted = true;
            }
            ',' => {
                cells.push(std::mem::take(&mut cell));
                was_quoted = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                cells.push(std::mem::take(&mut cell));
                was_quoted = false;
                out.push(std::mem::take(&mut cells));
                any = false;
            }
            _ => cell.push(c),
        }
    }
    if quoted {
        return Err(CsvError::Unterminated);
    }
    if any {
        cells.push(cell);
        out.push(cells);
    }
    Ok(out)
}

fn blank(cells: &[String]) -> bool {
    cells.iter().all(|c| c.trim().is_empty())
}

/// Reads the file. `max_rows` is the limit on data rows (blank lines do not count).
pub(crate) fn parse(text: &str, max_rows: usize) -> Result<Vec<Row>, CsvError> {
    if text.len() > MAX_BYTES {
        return Err(CsvError::TooLarge);
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let all = records(text)?;
    let mut iter = all.iter().enumerate();
    let header = loop {
        match iter.next() {
            None => return Err(CsvError::NoHeader),
            Some((_, cells)) if blank(cells) => {}
            Some((_, cells)) => break cells,
        }
    };
    let column = |name: &str| {
        header
            .iter()
            .position(|h| h.trim().eq_ignore_ascii_case(name))
    };
    let email_at = column("email").ok_or(CsvError::NoEmailColumn)?;
    let name_at = column("name");
    let mut rows = Vec::new();
    for (i, cells) in iter {
        if blank(cells) {
            continue;
        }
        if rows.len() >= max_rows {
            return Err(CsvError::TooManyRows);
        }
        let cell = |at: usize| cells.get(at).map(|c| c.trim().to_owned());
        rows.push(Row {
            row: u32::try_from(i + 1).unwrap_or(u32::MAX),
            email: cell(email_at).unwrap_or_default(),
            name: name_at.and_then(cell).filter(|n| !n.is_empty()),
        });
    }
    Ok(rows)
}

/// Whether `email` is plausibly an address: one `@`, a local part, a dotted domain, no spaces.
pub(crate) fn plausible_email(email: &str) -> bool {
    if email.len() > 254 || email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && local.len() <= 64
            && !domain.contains('@')
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && !domain.contains("..")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<Row> {
        parse(text, MAX_ROWS).unwrap()
    }

    #[test]
    fn an_address_the_crm_would_refuse_is_not_plausible() {
        assert!(plausible_email(&format!("{}@x.example", "a".repeat(64))));
        assert!(!plausible_email(&format!("{}@x.example", "a".repeat(65))));
    }

    #[test]
    fn a_header_in_any_case_and_order_with_extra_columns() {
        let r = rows("Company,NAME, Email ,notes\nOrchard,Jane Rowan,jane@orchard.example,x\n");
        assert_eq!(
            r,
            vec![Row {
                row: 2,
                email: "jane@orchard.example".into(),
                name: Some("Jane Rowan".into())
            }]
        );
    }

    #[test]
    fn a_byte_order_mark_is_ignored() {
        let r = rows("\u{feff}email\njane@orchard.example\n");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].name, None);
    }

    #[test]
    fn quoted_fields_keep_commas_quotes_and_line_breaks() {
        let r = rows(
            "name,email\r\n\"Rowan, Jane \"\"JR\"\"\",jane@orchard.example\r\n\"Two\nlines\",b@x.example\r\n",
        );
        assert_eq!(r[0].name.as_deref(), Some("Rowan, Jane \"JR\""));
        assert_eq!(r[0].row, 2);
        assert_eq!(r[1].name.as_deref(), Some("Two\nlines"));
        assert_eq!(r[1].row, 3);
    }

    #[test]
    fn blank_lines_are_skipped_and_row_numbers_follow_the_file() {
        let r = rows("email\n\na@x.example\n   \n\nb@x.example");
        assert_eq!(r.iter().map(|r| r.row).collect::<Vec<_>>(), [3, 6]);
    }

    #[test]
    fn a_short_row_has_an_empty_email() {
        let r = rows("name,email\nJane\n");
        assert_eq!(r[0].email, "");
        assert_eq!(r[0].name.as_deref(), Some("Jane"));
    }

    #[test]
    fn a_missing_column_or_header_is_refused() {
        assert_eq!(parse("name\nJane\n", 10), Err(CsvError::NoEmailColumn));
        assert_eq!(parse("", 10), Err(CsvError::NoHeader));
        assert_eq!(parse("\n\n", 10), Err(CsvError::NoHeader));
        assert_eq!(parse("email\n\"a@x", 10), Err(CsvError::Unterminated));
    }

    #[test]
    fn the_row_and_size_limits_hold() {
        let body: String = (0..3).map(|i| format!("a{i}@x.example\n")).collect();
        assert_eq!(parse(&format!("email\n{body}"), 3).unwrap().len(), 3);
        assert_eq!(
            parse(&format!("email\n{body}"), 2),
            Err(CsvError::TooManyRows)
        );
        let big = format!("email\n{}", "a".repeat(MAX_BYTES));
        assert_eq!(parse(&big, MAX_ROWS), Err(CsvError::TooLarge));
    }

    #[test]
    fn emails_are_checked_for_shape() {
        assert!(plausible_email("jane@orchard.example"));
        for bad in [
            "jane",
            "@x.example",
            "a@b",
            "a b@x.example",
            "a@@x.example",
            "a@.x.example",
        ] {
            assert!(!plausible_email(bad), "{bad}");
        }
    }
}
