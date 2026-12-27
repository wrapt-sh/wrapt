-- sandbox.state_generation: the generation the reported `state` belongs to (set from the control
-- plane's state report). `desired = running, state = ready` converges only when this equals the
-- current generation, so a suspend followed by a resume before any report is still handed to the
-- control plane. Rows that exist already are taken as converged.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE threads.sandbox ADD COLUMN state_generation bigint;
UPDATE threads.sandbox SET state_generation = generation;
