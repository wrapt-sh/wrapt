//! `parseTextRef` of ADR-0008: `[[ref]]` or `[[ref|label]]`.

use super::table::ChipRef;
use crate::refs::canonical_ref;

const MAX_LABEL_CHARS: usize = 200;

/// The canonical ref and the label of a chip, or `None` when the grammar rejects the text.
pub(super) fn parse_text_ref(raw: &str) -> Option<ChipRef> {
    let inner = raw.strip_prefix("[[")?.strip_suffix("]]")?;
    match inner.find('|') {
        None => canonical_ref(inner).map(|r| (r, None)),
        Some(bar) => {
            let reference = canonical_ref(&inner[..bar])?;
            let label = inner[bar + 1..].trim();
            if label.is_empty()
                || label.chars().count() > MAX_LABEL_CHARS
                || label.contains("]]")
                || label.contains(['\n', '\r'])
            {
                return None;
            }
            Some((reference, Some(label.to_owned())))
        }
    }
}
