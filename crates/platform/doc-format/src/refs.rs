//! The entity reference grammar of ADR-0008, as far as the converter needs it: the canonical form
//! of a ref (a port of `packages/api-client/src/refs/grammar.ts`) and the page key `N-<n>`.

fn is_digit(c: u8) -> bool {
    c.is_ascii_digit()
}

fn all(s: &str, ok: impl Fn(u8) -> bool) -> bool {
    s.bytes().all(ok)
}

fn number(digits: &str) -> Option<u64> {
    if digits.is_empty() || digits.len() > 12 || digits.starts_with('0') || !all(digits, is_digit) {
        return None;
    }
    digits.parse().ok()
}

fn digits_at_most(s: &str, limit: u64) -> Option<u64> {
    if s.is_empty() || !all(s, is_digit) {
        return None;
    }
    let trimmed = s.trim_start_matches('0');
    if trimmed.len() > 16 {
        return None;
    }
    let n: u64 = if trimmed.is_empty() {
        0
    } else {
        trimmed.parse().ok()?
    };
    (n <= limit).then_some(n)
}

fn two_digits(s: &str) -> Option<u64> {
    if s.len() != 2 {
        return None;
    }
    digits_at_most(s, 99).filter(|v| *v < 60)
}

const MAX_U32: u64 = 4_294_967_295;

fn parse_time(t: &str) -> Option<u64> {
    let total = if t.ends_with(['s', 'S']) {
        digits_at_most(&t[..t.len() - 1], MAX_U32)?
    } else {
        let parts: Vec<&str> = t.split(':').collect();
        match parts.as_slice() {
            [a, b] if (1..=2).contains(&a.len()) => digits_at_most(a, 99)? * 60 + two_digits(b)?,
            [a, b, c] => digits_at_most(a, MAX_U32)? * 3600 + two_digits(b)? * 60 + two_digits(c)?,
            _ => return None,
        }
    };
    (total <= MAX_U32).then_some(total)
}

fn format_time(secs: u64) -> String {
    if secs < 3600 {
        format!("@{:02}:{:02}", secs / 60, secs % 60)
    } else {
        format!(
            "@{:02}:{:02}:{:02}",
            secs / 3600,
            (secs / 60) % 60,
            secs % 60
        )
    }
}

fn is_alnum(c: u8) -> bool {
    c.is_ascii_alphanumeric()
}

fn parse_key(s: &str, dash: usize) -> Option<String> {
    let prefix = s[..dash].to_ascii_uppercase();
    if !(1..=4).contains(&prefix.len()) || !all(&prefix, |c| c.is_ascii_uppercase()) {
        return None;
    }
    let bytes = s.as_bytes();
    let digits_start = dash + 1;
    let mut digits_end = digits_start;
    while digits_end < bytes.len() && is_digit(bytes[digits_end]) {
        digits_end += 1;
    }
    let n = number(&s[digits_start..digits_end])?;
    let mut out = format!("{prefix}-{n}");
    let mut pos = digits_end;
    if bytes.get(pos) == Some(&b'/') {
        let kind_start = pos + 1;
        let mut kind_end = kind_start;
        while kind_end < bytes.len() && is_alnum(bytes[kind_end]) {
            kind_end += 1;
        }
        if bytes.get(kind_end) != Some(&b'-') {
            return None;
        }
        let num_start = kind_end + 1;
        let mut num_end = num_start;
        while num_end < bytes.len() && is_digit(bytes[num_end]) {
            num_end += 1;
        }
        let child_n = number(&s[num_start..num_end])?;
        let kind = s[kind_start..kind_end].to_ascii_lowercase();
        if kind.is_empty()
            || kind.len() > 32
            || !kind.as_bytes()[0].is_ascii_lowercase()
            || !all(&kind, |c| c.is_ascii_lowercase() || is_digit(c))
        {
            return None;
        }
        out.push_str(&format!("/{kind}-{child_n}"));
        pos = num_end;
    }
    let rest = &s[pos..];
    match rest.as_bytes().first() {
        None => Some(out),
        Some(b'@') => {
            out.push_str(&format_time(parse_time(&rest[1..])?));
            Some(out)
        }
        Some(b'#') => {
            let frag = &rest[1..];
            let ok = !frag.is_empty()
                && frag.len() <= 64
                && all(frag, |c| is_alnum(c) || c == b'_' || c == b'-');
            ok.then(|| {
                out.push('#');
                out.push_str(frag);
                out
            })
        }
        Some(_) => None,
    }
}

/// The canonical form of the ref `input` (`t-205` becomes `T-205`, `M-41@100s` becomes
/// `M-41@01:40`), or `None` when ADR-0008's grammar rejects it.
#[must_use]
pub fn canonical_ref(input: &str) -> Option<String> {
    if input.is_empty() {
        return None;
    }
    let lead = input
        .bytes()
        .position(|c| !(is_alnum(c) || c == b'_'))
        .unwrap_or(input.len());
    match input.as_bytes().get(lead) {
        Some(b'-') => parse_key(input, lead),
        Some(b':') => {
            let namespace = input[..lead].to_ascii_lowercase();
            let id = &input[lead + 1..];
            let ns_ok = !namespace.is_empty()
                && namespace.as_bytes()[0].is_ascii_lowercase()
                && all(&namespace, |c| {
                    c.is_ascii_lowercase() || is_digit(c) || c == b'_'
                });
            let id_ok = !id.is_empty()
                && id.len() <= 200
                && all(id, |c| {
                    is_alnum(c) || matches!(c, b'_' | b'.' | b':' | b'-')
                });
            (ns_ok && id_ok).then(|| format!("{namespace}:{id}"))
        }
        _ => None,
    }
}

/// The canonical page key `N-12` for `body`, or `None` (a ref of another prefix, with a child or
/// an anchor, is not a page key).
#[must_use]
pub fn page_key(body: &str) -> Option<String> {
    let canonical = canonical_ref(body)?;
    let rest = canonical.strip_prefix("N-")?;
    (!rest.is_empty() && all(rest, is_digit)).then_some(canonical)
}
