-- grant_key_seq_ab: harness-ab may draw numbers of prefix AB.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261028003623_prefix_ab.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_ab TO harness_experiments;
