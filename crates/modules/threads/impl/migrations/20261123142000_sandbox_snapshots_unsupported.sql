-- sandbox_snapshots_unsupported: OS4a (ADR-0117 section 1). Expand only. A runner without
-- snapshots answers a `cold` command with the typed reason `snapshots`; the core records it here so
-- the tiering sweep never asks that sandbox for `cold` again. A defaulted boolean is metadata only on
-- PostgreSQL 17, and the previous release (N-1) neither reads nor writes it: its inserts and updates
-- leave the default `false`.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.sandbox ADD COLUMN snapshots_unsupported boolean NOT NULL DEFAULT false;
