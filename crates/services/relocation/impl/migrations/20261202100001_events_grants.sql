-- events_grants: derived grants from crates/platform/events/grants.toml.
-- Written by `cargo xtask new-grants`; arch-check admits only these GRANTs and requires them all.
-- Relocation writes audit entries and events (plan D15) but enqueues no job, so it holds no jobs
-- or graph grants (least privilege).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SCHEMA events TO harness_relocation;
GRANT USAGE ON SCHEMA audit TO harness_relocation;
GRANT INSERT ON events.outbox TO harness_relocation;
GRANT INSERT ON audit.entry TO harness_relocation;
