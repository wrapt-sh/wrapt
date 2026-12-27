-- layer_contract_drop_layer_key_key: contract step of ADR-0112 (PJ8b). The per-project unique index of the expand step now
-- covers what layer_key_key covered across the whole workspace, so the global constraint goes. No foreign key references it.
-- Qualify every object with the crate's schema (experiments.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

-- squawk-ignore ban-drop-constraint
ALTER TABLE experiments.layer DROP CONSTRAINT IF EXISTS layer_key_key;
