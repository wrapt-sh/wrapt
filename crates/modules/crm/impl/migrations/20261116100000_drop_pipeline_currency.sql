-- CRM pricing CP3b (ADR-0111, ADR-0003 contract step): the pipeline's own currency is gone, the
-- project's currency is the only one (ADR-0112 "Currency"). Qualify every object with the
-- crate's schema (crm.<name>); see ADR-0003.
--
-- Contract, N-1 safe: the previous release (CP3a) neither reads nor writes this column once the
-- first project's currency is initialized (its provision insert omits it; the column keeps its
-- default for any older writer), so nothing running reads a missing column. The column's CHECK
-- goes with it. The pipeline table is tiny; the statement is bounded by the timeouts below.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- squawk-ignore ban-drop-column
ALTER TABLE crm.pipeline DROP COLUMN currency;
