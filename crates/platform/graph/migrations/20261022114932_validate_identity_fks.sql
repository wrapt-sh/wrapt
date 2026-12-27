-- validate_identity_fks: validates the two identity foreign keys added NOT VALID (ADR-0009 D14).
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';
ALTER TABLE graph.link VALIDATE CONSTRAINT link_created_by_fkey;
ALTER TABLE graph.user_mention VALIDATE CONSTRAINT user_mention_user_id_fkey;
