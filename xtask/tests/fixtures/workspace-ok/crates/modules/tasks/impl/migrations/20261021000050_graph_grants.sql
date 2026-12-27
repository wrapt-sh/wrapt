-- Grants from the platform grants.toml files (cargo xtask new-grants).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SCHEMA graph TO harness_tasks;
GRANT SELECT, INSERT, UPDATE ON graph.entity TO harness_tasks;
GRANT SELECT, INSERT, UPDATE, DELETE ON graph.link TO harness_tasks;
