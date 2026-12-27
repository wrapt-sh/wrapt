-- grant_key_seq_md: harness-outreach may draw numbers of prefix MD.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261103180126_prefix_md.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_md TO harness_outreach;
