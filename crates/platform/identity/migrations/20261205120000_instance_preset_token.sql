-- instance_preset_token: the preset setup code of a server a move created (OV4g, ADR-0125). Expand
-- only (ADR-0003): one nullable column; nothing existing changes. It records the SHA-256 of the
-- preset setup token once it was inserted, so it is armed at most once ever, even after the token
-- row was burned, spent by a move claim, expired or deleted. A hash only, never the code itself.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.instance ADD COLUMN preset_token_hash bytea;
