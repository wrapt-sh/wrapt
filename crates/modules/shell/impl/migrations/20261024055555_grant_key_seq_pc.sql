-- grant_key_seq_pc: harness-shell may draw numbers of prefix PC.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261024055554_prefix_pc.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_pc TO harness_shell;
