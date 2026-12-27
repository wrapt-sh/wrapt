-- resource_binding_version: a row version for resource bindings (ADR-0112 "Repos are bindings").
-- Expand only: the column has a default, so the previous release, whose INSERT lists no version,
-- keeps working; it is bumped by `PATCH /projects/{slug}/resources/{id}` (`If-Match`).
-- Qualify every object with the crate's schema (projects.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE projects.resource_binding ADD COLUMN version bigint NOT NULL DEFAULT 1 CHECK (version >= 1);
