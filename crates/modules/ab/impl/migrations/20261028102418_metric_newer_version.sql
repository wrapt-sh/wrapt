-- metric_newer_version: the newest catalog version of a pinned metric, set by the consumer of
-- analytics.metric.versioned (plan D20, A22). Results stay on the pinned version; the page shows
-- a "metric version changed" banner while newer_version > metric_version.
-- Qualify every object with the crate's schema (experiments.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE experiments.experiment_metric ADD COLUMN newer_version bigint;
