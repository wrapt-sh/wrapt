//! A company name reduced to a comparison key.
//!
//! NEW in DR2a: unlike the other functions of this crate it has no predecessor in the repository
//! and no caller yet. It is additive; the Directory's organization matching (DR5 and later) is
//! its first user.

/// Legal-form tokens dropped from the end of a name.
const LEGAL_FORMS: &[&str] = &[
    "inc",
    "incorporated",
    "llc",
    "ltd",
    "limited",
    "gmbh",
    "corp",
    "corporation",
    "co",
    "company",
    "plc",
    "ag",
    "sa",
    "bv",
    "oy",
    "ab",
    "pty",
    "srl",
    "spa",
    "sas",
    "group",
    "holding",
];

/// The comparison key of a company name: lower case, every non-alphanumeric character a space,
/// whitespace collapsed, trailing legal-form tokens (`inc`, `llc`, `gmbh`, ...) dropped repeatedly,
/// but never down to nothing: when every token is a legal form, the tokens are kept.
#[must_use]
pub fn company_name_key(name: &str) -> String {
    let lower = collapse_initialisms(&name.to_lowercase());
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let mut end = tokens.len();
    while end > 0 && LEGAL_FORMS.contains(&tokens[end - 1]) {
        end -= 1;
    }
    if end == 0 {
        end = tokens.len();
    }
    tokens[..end].join(" ")
}

/// Joins dotted initialisms (`s.a.`, `b.v.`, `l.l.c.`) into one word (`sa`, `bv`, `llc`) so
/// their legal-form meaning survives the split on punctuation. Words with a longer segment, such
/// as `acme.io`, are left alone.
fn collapse_initialisms(lower: &str) -> String {
    lower
        .split_whitespace()
        .map(|word| {
            let core = word.trim_end_matches(',');
            let initialism = core.contains('.')
                && core
                    .trim_end_matches('.')
                    .split('.')
                    .all(|part| part.chars().count() == 1 && part.chars().all(char::is_alphabetic));
            if initialism {
                core.replace('.', "")
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
