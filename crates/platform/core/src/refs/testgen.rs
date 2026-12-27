//! Shared proptest strategies for the `refs` submodules' tests.

use super::{Anchor, ChildKey, ExternalRef, Fragment, HumanKey, KeyRef, Prefix, Ref, TextRef};
use proptest::prelude::*;

pub(crate) fn arb_key_ref() -> impl Strategy<Value = KeyRef> {
    let key = ("[A-Z]{1,4}", 1u64..=999_999_999_999u64)
        .prop_map(|(p, n)| HumanKey::new(Prefix::try_new(&p).unwrap(), n).unwrap());
    let child = proptest::option::of(
        ("[a-z][a-z0-9]{0,10}", 1u64..=999_999_999_999u64)
            .prop_map(|(k, n)| ChildKey::new(&k, n).unwrap()),
    );
    let anchor = proptest::option::of(prop_oneof![
        any::<u32>().prop_map(Anchor::Time),
        "[A-Za-z0-9_-]{1,64}".prop_map(|f| Anchor::Fragment(Fragment::new(&f).unwrap())),
    ]);
    (key, child, anchor).prop_map(|(key, child, anchor)| KeyRef { key, child, anchor })
}

pub(crate) fn arb_ref() -> impl Strategy<Value = Ref> {
    let external = ("[a-z][a-z0-9_]{0,20}", "[A-Za-z0-9_.:-]{1,200}")
        .prop_map(|(ns, id)| Ref::External(ExternalRef::new(&ns, &id).unwrap()));
    prop_oneof![3 => arb_key_ref().prop_map(Ref::Key), 1 => external]
}

/// A text ref whose label (if any) may contain almost anything the grammar allows.
pub(crate) fn arb_text_ref() -> impl Strategy<Value = TextRef> {
    (arb_ref(), proptest::option::of("[^\\r\\n]{1,60}"))
        .prop_filter_map("label must satisfy the label rules", |(r, label)| {
            TextRef::new(r, label.as_deref()).ok()
        })
}

/// A text ref whose label has no Markdown-significant characters (safe to wrap in code).
pub(crate) fn arb_plain_text_ref() -> impl Strategy<Value = TextRef> {
    (arb_ref(), proptest::option::of("[a-z][a-z ]{0,30}[a-z]"))
        .prop_map(|(r, label)| TextRef::new(r, label.as_deref()).unwrap())
}
