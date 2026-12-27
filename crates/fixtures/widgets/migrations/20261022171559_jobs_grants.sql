-- jobs_grants: derived grants from crates/platform/jobs/grants.toml.
-- Written by `cargo xtask new-grants`; arch-check admits only these GRANTs and requires them all.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SCHEMA jobs TO harness_fx_widgets;
GRANT SELECT, INSERT ON jobs.job TO harness_fx_widgets;
