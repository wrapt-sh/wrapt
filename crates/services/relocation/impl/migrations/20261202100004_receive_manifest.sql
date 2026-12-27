-- receive_manifest: the manifest of the bundle a receive restored (OV4f Group D2, plan D6): versions,
-- counts, key check values and the people who get one-time links; never key material. The restore
-- stores it so the finish step (a separate process) can verify the keys and issue the links.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';
ALTER TABLE relocation.receive ADD COLUMN manifest jsonb;
