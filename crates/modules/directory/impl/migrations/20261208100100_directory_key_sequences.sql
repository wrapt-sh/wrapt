-- directory_key_sequences: harness-directory may draw numbers of prefixes P and C.
-- Release R2 (DR5b, ADR-0126 section 15): the Directory registers people and organizations with the
-- graph. The CRM keeps its usage of the same sequences (a rollback to the previous release creates
-- people with them); nothing is revoked.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

GRANT USAGE ON SEQUENCE graph.key_seq_p, graph.key_seq_c TO harness_directory;
