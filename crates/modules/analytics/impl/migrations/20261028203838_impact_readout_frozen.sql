-- impact_readout_frozen: a readout freezes only when it was computed at or after `final_at` AND
-- its data reached the last post bucket's closure (`final_at` minus the 7-day grace), so a stalled
-- ingestion watermark never freezes a partial estimate (ADR-0069 as built, review M1). The flag
-- is written by the Rust rule (`estimate::is_frozen`) and the refresh walk reads it, so Rust and
-- SQL share one rule.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE analytics.impact_readout ADD COLUMN frozen boolean NOT NULL DEFAULT false;

UPDATE analytics.impact_readout
   SET frozen = true
 WHERE status <> 'pending'
   AND final_at IS NOT NULL
   AND computed_at >= final_at
   AND (result -> 'readout' ->> 'data_through')::timestamptz >= final_at - interval '7 days';
