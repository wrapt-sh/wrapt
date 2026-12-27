-- attempt_target_facts: what the target said about its sign-in configuration (OV4f Group C, plan
-- D7, review M6). The connect step keeps the authenticated hello answer's file-configured providers
-- and sign-in settings here, so the checks that run before the freeze compute the post-restore
-- effective state. Nothing in it is secret (kinds, slugs, issuers, client ids and three flags).
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE relocation.attempt ADD COLUMN target_facts jsonb;
