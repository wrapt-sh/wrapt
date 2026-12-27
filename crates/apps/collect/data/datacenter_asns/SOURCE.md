# Datacenter ASN list

- Origin: compiled by the Wrapt team from the providers' registered autonomous-system numbers (public RIR registry data); a short list of the best-known cloud and hosting networks, not copied from a third-party list.
- Licence: the repository's own licence (no third-party material).
- Format: `AS<number> <name>` per line; `#` starts a comment.
- Used by: `src/enrich/bot.rs` (`bot_reason = datacenter`). Deployments can extend the verdict with `[collect.bots] crawler_ranges`.
