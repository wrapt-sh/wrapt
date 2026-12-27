//! TSK-FR-52: the SPA's copyable ASCII branch name.

use unicode_normalization::UnicodeNormalization;

pub(crate) fn branch_name(key: &str, title: &str) -> String {
    let prefix = format!("{}/", key.to_lowercase());
    let mut slug = String::new();
    // The SPA removes precisely U+0300..U+036F before lowercasing, rather than every
    // Unicode mark. Other non-ASCII characters become separators after NFKD.
    for c in title
        .nfkd()
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .flat_map(char::to_lowercase)
    {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "task" } else { slug };
    let cap = 60_usize.saturating_sub(prefix.len());
    format!(
        "{prefix}{}",
        slug[..slug.len().min(cap)].trim_end_matches('-')
    )
}

#[cfg(test)]
mod tests {
    use super::branch_name;

    #[test]
    fn spa_branch_vectors() {
        assert_eq!(
            branch_name("T-205", "Fix checkout total"),
            "t-205/fix-checkout-total"
        );
        assert_eq!(
            branch_name("T-205", "Réparer — checkout / total!"),
            "t-205/reparer-checkout-total"
        );
        let long = branch_name("T-205", &"Very long title ".repeat(20));
        assert!(long.len() <= 60);
        assert!(long.starts_with("t-205/"));
        assert!(!long.ends_with('-'));
        assert!(
            long[6..]
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        );
        assert_eq!(branch_name("T-205", "🔧"), "t-205/task");
    }

    #[test]
    fn accents_compatibility_and_empty_slugs() {
        assert_eq!(
            branch_name("T-9", "Crème brûlée Ångström"),
            "t-9/creme-brulee-angstrom"
        );
        assert_eq!(branch_name("T-9", "Ｆｉｘ ﬁles ①"), "t-9/fix-files-1");
        assert_eq!(branch_name("T-9", "a\u{301}b"), "t-9/ab");
        assert_eq!(branch_name("T-9", ""), "t-9/task");
        assert_eq!(branch_name("T-9", "---"), "t-9/task");
    }

    #[test]
    fn long_title_trims_a_dash_at_the_cut() {
        assert_eq!(
            branch_name("T-205", &format!("{} tail", "x".repeat(53))),
            format!("t-205/{}", "x".repeat(53))
        );
        assert_eq!(branch_name("T-205", &"x".repeat(200)).len(), 60);
    }
}
