# Referrer domain lists

- Origin: compiled by the Wrapt team (public knowledge of search engines, social networks, AI assistants and webmail hosts); not copied from a third-party list.
- Licence: the repository's own licence (no third-party material).
- Format: one registrable domain per line; a referrer host matches when it equals the domain or ends with `.` plus the domain. `search`, `social`, `ai_assistant`, `email`; `internal` is decided from the property's hosts, everything else is `other`.
- Used by: `src/enrich/referrer.rs`.
