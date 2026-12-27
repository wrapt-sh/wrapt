-- usage_summary_day: the ledger of the daily `product.account.usage_summarized` events (DT6b I3,
-- ADR-0081). A UTC day is emitted once, in the transaction that records it: a failure before the
-- commit emits nothing, and a re-run of a ledgered day emits nothing. Holds counts only; no
-- personal data.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.usage_summary_day (
    day date PRIMARY KEY,
    accounts bigint NOT NULL CHECK (accounts >= 0),
    emitted_at timestamptz NOT NULL
);
