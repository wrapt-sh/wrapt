-- webhook_runtime: what delivering webhooks needs on top of the service-tier tables (PL8 T5,
-- ADR-0006 "Webhook delivery", amendment A5). Expand only, own schema only; every new column is
-- nullable, so statements written for the previous release keep working.
-- Qualify every object with the crate's schema (plugins.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Where the event sits in the feed: a delivery keeps a reference, never a copy of the event, and
-- every attempt reads the event again to judge it against the current ACL (A7).
ALTER TABLE plugins.webhook_delivery
    ADD COLUMN event_feed_seq bigint;

-- The plugin's webhook subscription. `webhooks_failing_since` is when the current run of failed
-- attempts began (cleared by any delivered one); `webhooks_disabled_at` is set when that run
-- reached 24 hours (ADR-0006): no new deliveries are queued until credentials are minted again
-- (enable, rotate, upgrade that widens) or an admin retries a dead delivery.
ALTER TABLE plugins.plugin
    ADD COLUMN webhooks_failing_since timestamptz,
    ADD COLUMN webhooks_disabled_at timestamptz;
