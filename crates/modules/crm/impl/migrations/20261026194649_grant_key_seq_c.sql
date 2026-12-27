-- grant_key_seq_c: harness-crm may draw numbers of prefix C.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261026194648_prefix_c.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_c TO harness_crm;
