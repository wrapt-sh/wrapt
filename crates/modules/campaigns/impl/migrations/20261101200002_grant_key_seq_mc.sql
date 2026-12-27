-- grant_key_seq_mc: harness-campaigns may draw numbers of prefix MC.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261101185153_prefix_mc.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_mc TO harness_campaigns;
