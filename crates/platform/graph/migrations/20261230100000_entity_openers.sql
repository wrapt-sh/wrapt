-- entity_openers: what opens a contact, a row of module `directory` (ADR-0126 section 9): one
-- entry `plugin/module/class` per plugin that states something about it. The graph may not read
-- the Directory's tables, so this is a copy that the Directory writes through `Graph::set_openers`.
-- Expand step only: a nullable column without a default (a metadata-only change). NULL means "not
-- told yet" and follows the rule of the previous binary (N-1): the row opens as the CRM's rows do.
-- N-1 never reads or writes the column. No index: it is read with the row.
-- Qualify every object with the crate's schema (graph.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE graph.entity ADD COLUMN openers text[];
