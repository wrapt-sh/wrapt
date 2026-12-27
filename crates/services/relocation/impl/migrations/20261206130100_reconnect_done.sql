-- reconnect_done: the reconnect list of a moved server (OV4g, ADR-0125 section 5). Expand only
-- (ADR-0003): one new table. An administrator marks an item of the list fixed (an OAuth app, a
-- webhook, a push address changed at the provider, which nothing here can check); the row records
-- who and when. `item` is the list's stable key, such as `webhook:<connection id>`.
-- Qualify every object with the crate's schema (relocation.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE relocation.reconnect_done (
    item text PRIMARY KEY,
    done_by uuid,                                         -- a plain id (identity owns people)
    done_at timestamptz NOT NULL
);
