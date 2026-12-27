-- grant_key_seq_th: harness-threads may draw numbers of prefix TH.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261025041120_prefix_th.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_th TO harness_threads;
