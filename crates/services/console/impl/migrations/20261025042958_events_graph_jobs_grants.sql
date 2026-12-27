-- events_graph_jobs_grants: derived grants from crates/platform/events/grants.toml, crates/platform/graph/grants.toml, crates/platform/jobs/grants.toml.
-- Written by `cargo xtask new-grants`; arch-check admits only these GRANTs and requires them all.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SCHEMA events TO harness_console;
GRANT USAGE ON SCHEMA audit TO harness_console;
GRANT INSERT ON events.outbox TO harness_console;
GRANT INSERT ON audit.entry TO harness_console;
GRANT USAGE ON SCHEMA graph TO harness_console;
GRANT SELECT ON graph.prefix TO harness_console;
GRANT SELECT ON graph.link_kind TO harness_console;
GRANT SELECT, INSERT, UPDATE ON graph.entity TO harness_console;
GRANT SELECT, INSERT, UPDATE ON graph.child_counter TO harness_console;
GRANT SELECT, INSERT, UPDATE, DELETE ON graph.alias TO harness_console;
GRANT SELECT, INSERT, UPDATE, DELETE ON graph.link TO harness_console;
GRANT SELECT, INSERT, UPDATE, DELETE ON graph.user_mention TO harness_console;
GRANT USAGE ON SCHEMA jobs TO harness_console;
GRANT SELECT, INSERT ON jobs.job TO harness_console;
GRANT INSERT ON jobs.workflow_run TO harness_console;
GRANT INSERT ON jobs.workflow_step TO harness_console;
GRANT INSERT ON jobs.workflow_signal TO harness_console;
