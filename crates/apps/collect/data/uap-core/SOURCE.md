# uap-core regexes.yaml

- Origin: https://github.com/ua-parser/uap-core (`regexes.yaml`), taken from the `uap-core` directory of the crates.io package `ua-parser` 0.2.2 (the same data that crate version is tested against); uap-core package version 0.18.0.
- Licence: Apache-2.0 (`LICENSE` in this directory, copyright Google Inc. and the uap-core contributors).
- Used by: `src/enrich/ua.rs` (embedded with `include_str!`, parsed once at startup).
- Update: replace `regexes.yaml` with the file of a newer ua-parser release; the tests in `src/enrich/ua.rs` pin fixed strings.
