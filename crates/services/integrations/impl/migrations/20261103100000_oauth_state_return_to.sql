-- oauth_state_return_to: where a consent returns the person and which optional features it asked
-- for (ML1a, ADR-0110 §2). `return_to` was validated against an allow-list of in-app paths when the
-- flow started; the callback redirects there. `features` is the closed list the start accepted
-- (`email`), so the callback can tell the screen whether the feature scope was granted.
-- Expand step only: both columns are additive, so the previous binary keeps inserting without them.
-- Qualify every object with the crate's schema (integrations.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE integrations.oauth_state ADD COLUMN return_to text;
ALTER TABLE integrations.oauth_state ADD COLUMN features text[] NOT NULL DEFAULT '{}';
