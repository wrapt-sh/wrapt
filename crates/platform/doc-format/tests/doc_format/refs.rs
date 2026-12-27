use wrapt_doc_format::refs::{canonical_ref, page_key};

#[test]
fn canonical_forms() {
    for (input, want) in [
        ("T-205", "T-205"),
        ("t-205", "T-205"),
        ("L-3/RUN-42", "L-3/run-42"),
        ("M-41@100s", "M-41@01:40"),
        ("M-41@1:40", "M-41@01:40"),
        ("M-41@1:00:00", "M-41@01:00:00"),
        ("N-4#b7f3", "N-4#b7f3"),
        ("STRIPE:Quince:CUS_123", "stripe:Quince:CUS_123"),
    ] {
        assert_eq!(canonical_ref(input).as_deref(), Some(want), "{input}");
    }
}

#[test]
fn rejected() {
    for input in [
        "",
        "T",
        "T-",
        "T-0",
        "T-0123",
        "TOOLONG-1",
        "T-1 ",
        " T-1",
        "T-1/run",
        "T-1@1:61:00",
        "T-1#",
        "stripe:",
        "stripe:a b",
        "T-205\n",
        "nope",
    ] {
        assert_eq!(canonical_ref(input), None, "{input:?}");
    }
}

#[test]
fn page_keys_are_n_refs_without_child_or_anchor() {
    assert_eq!(page_key("N-12").as_deref(), Some("N-12"));
    assert_eq!(page_key("n-12").as_deref(), Some("N-12"));
    assert_eq!(page_key("T-12"), None);
    assert_eq!(page_key("N-12#abc"), None);
    assert_eq!(page_key("N-12/run-1"), None);
}
