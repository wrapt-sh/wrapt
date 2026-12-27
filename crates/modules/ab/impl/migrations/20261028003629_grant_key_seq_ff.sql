-- grant_key_seq_ff: harness-ab may draw numbers of prefix FF.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261028003628_prefix_ff.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_ff TO harness_experiments;
