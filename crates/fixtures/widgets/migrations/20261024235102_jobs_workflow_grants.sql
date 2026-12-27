-- jobs_workflow_grants: derived grants from crates/platform/jobs/grants.toml (SV9 D2).
-- arch-check admits only the listed privileges for this crate and requires them all.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT INSERT ON jobs.workflow_run TO harness_fx_widgets;
GRANT INSERT ON jobs.workflow_step TO harness_fx_widgets;
GRANT INSERT ON jobs.workflow_signal TO harness_fx_widgets;
