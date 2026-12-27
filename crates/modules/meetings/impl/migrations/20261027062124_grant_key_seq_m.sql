-- grant_key_seq_m: harness-meetings may draw numbers of prefix M.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261027062123_prefix_m.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_m TO harness_meetings;
