# isbot pattern list

- Origin: https://github.com/omrilotan/isbot, `src/patterns.json`, commit `3f9c982acd95b1be033fa3c14b2a7ece565ba10a` (2026-10-01), package version 5.2.2.
- Licence: Unlicense (public domain dedication; `LICENSE` in this directory).
- Format: a JSON array of regular expressions matched case-insensitively against the user agent. Six patterns use lookaround and are compiled with `fancy-regex`, the rest with `regex`.
- Adaptation (at compile time, the file is unmodified): a `-` right after a class escape such as `[\w\d-.]` is a literal in JavaScript and an error in Rust's `regex`, so `bot.rs` escapes it before compiling.
- Used by: `src/enrich/bot.rs`.
