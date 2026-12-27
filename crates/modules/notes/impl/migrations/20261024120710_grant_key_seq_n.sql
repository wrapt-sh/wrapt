-- grant_key_seq_n: harness-notes may draw numbers of prefix N.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261024120709_prefix_n.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_n TO harness_notes;
