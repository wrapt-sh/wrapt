-- prefix_d: the key sequence of prefix D.
-- Written by `cargo xtask new-prefix`; allocate_key draws numbers from it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE SEQUENCE graph.key_seq_d AS bigint MAXVALUE 999999999999;
