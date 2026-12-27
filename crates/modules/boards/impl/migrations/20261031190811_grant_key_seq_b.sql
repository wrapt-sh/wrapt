-- grant_key_seq_b: harness-boards may draw numbers of prefix B.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261031190810_prefix_b.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_b TO harness_boards;
