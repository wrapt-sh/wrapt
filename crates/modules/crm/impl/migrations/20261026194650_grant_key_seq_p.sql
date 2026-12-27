-- grant_key_seq_p: harness-crm may draw numbers of prefix P.
-- Written by `cargo xtask new-prefix`; the sequence is created by harness-graph's 20261026194649_prefix_p.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_p TO harness_crm;
