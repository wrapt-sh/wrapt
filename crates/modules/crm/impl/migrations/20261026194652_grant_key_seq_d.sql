-- grant_key_seq_d: harness-crm may draw numbers of prefix D.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261026194651_prefix_d.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_d TO harness_crm;
