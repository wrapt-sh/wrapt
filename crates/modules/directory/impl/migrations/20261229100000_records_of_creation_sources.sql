-- records_of_creation_sources: the creation source that made a person or an organization while no
-- rule that always applies would have created it (ADR-0126 section 6). NULL for every other
-- record, and again once a plugin creates the record by its own rules.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE directory.person ADD COLUMN creation_source text;
ALTER TABLE directory.organization ADD COLUMN creation_source text;
