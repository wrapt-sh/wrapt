-- grant_key_seq_met: harness-analytics may draw numbers of prefix MET.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261028150101_prefix_met.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_met TO harness_analytics;
