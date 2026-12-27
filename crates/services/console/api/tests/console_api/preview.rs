#![allow(clippy::unwrap_used)]

use proptest::prelude::*;
use rstest::rstest;
use wrapt_console_api::preview::{PreviewHost, sanitize_next};

#[rstest]
#[case("3000--th-1.preview.wrapt.example:8090", Some((3000, "TH-1")))]
#[case("3000--TH-1.PREVIEW.WRAPT.EXAMPLE:8090", Some((3000, "TH-1")))]
#[case("1025--th-1.preview.wrapt.example:8090", Some((1025, "TH-1")))]
#[case("65535--th-23.preview.wrapt.example:8090", Some((65535, "TH-23")))]
#[case("1024--th-1.preview.wrapt.example:8090", None)]
#[case("22--th-1.preview.wrapt.example:8090", None)]
#[case("0--th-1.preview.wrapt.example:8090", None)]
#[case("03000--th-1.preview.wrapt.example:8090", None)]
#[case("65536--th-1.preview.wrapt.example:8090", None)]
#[case("+3000--th-1.preview.wrapt.example:8090", None)]
#[case("3000-th-1.preview.wrapt.example:8090", None)]
#[case("3000--th-0.preview.wrapt.example:8090", None)]
#[case("3000--th-01.preview.wrapt.example:8090", None)]
#[case("3000--th-1.extra.preview.wrapt.example:8090", None)]
#[case("extra.3000--th-1.preview.wrapt.example:8090", None)]
#[case("3000--th-1.preview.wrapt.example.evil.example:8090", None)]
#[case("3000--th-1.preview.wrapt.example:8091", None)]
#[case("3000--th-1.preview.wrapt.example", None)]
#[case("3000--th-1.preview.wrapt.example:8090/path", None)]
#[case("3000--th-1.preview.wrapt.example:8090\r\n", None)]
fn preview_host_table(#[case] host: &str, #[case] expected: Option<(u16, &str)>) {
    assert_eq!(
        PreviewHost::parse(host, "preview.wrapt.example:8090"),
        expected.map(|(port, thread_key)| PreviewHost {
            port,
            thread_key: thread_key.into()
        })
    );
}

#[test]
fn preview_domain_with_and_without_listener_port() {
    let host = PreviewHost {
        port: 3000,
        thread_key: "TH-1".into(),
    };
    assert_eq!(
        host.format("preview.wrapt.example"),
        "3000--th-1.preview.wrapt.example"
    );
    assert_eq!(
        PreviewHost::parse(
            &host.format("preview.wrapt.example"),
            "preview.wrapt.example"
        ),
        Some(host)
    );
}

proptest! {
    #[test]
    fn preview_format_parse_roundtrip(port in 1025u16..=u16::MAX, thread in 1u64..=u64::MAX) {
        let host = PreviewHost { port, thread_key: format!("TH-{thread}") };
        prop_assert_eq!(PreviewHost::parse(&host.format("preview.wrapt.example:8090"), "preview.wrapt.example:8090"), Some(host));
    }
}

#[rstest]
#[case("/", "/")]
#[case("/path?q=one#two", "/path?q=one#two")]
#[case("/λ", "/λ")]
#[case("", "/")]
#[case("relative", "/")]
#[case("https://wrapt.example", "/")]
#[case("//wrapt.example/path", "/")]
#[case("///path", "/")]
#[case("/path//other", "/")]
#[case("/\\wrapt.example", "/")]
#[case("/path\n", "/")]
#[case("/path\u{7f}", "/")]
fn next_path_table(#[case] input: &str, #[case] expected: &str) {
    assert_eq!(sanitize_next(input), expected);
}
