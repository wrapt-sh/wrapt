-- expiry_obligation: the durable record of the ClickHouse `is_deleted` rows one retention expiry
-- page still has to write (plan db-external-calls-analytics D3, ADR-0061 "As built (external
-- calls)", ADR-0068). The page deletes the expired identity rows in Postgres and commits this row
-- in the same transaction; the ClickHouse statements run afterwards with no transaction open, and
-- the row is deleted when they answered. A row whose holder died (its lease ended) is taken over
-- by one drain, the old holder's queries are settled, and the statements run again (they write
-- `is_deleted` rows only for keys still live, at the row's fixed `version`). While the Analytics
-- purge fence is set a row is written parked (its lease already ended) and nothing is sent.
-- `kind` says which arrays are used: `persons` (`person_ids`, for identity_tombstones), `members`
-- (`namespaces`, `account_ids` and `person_ids` side by side), `accounts` (`namespaces` and
-- `account_ids`). The person ids are pseudonymous (category AnalyticsIdentified).
-- Expand only: an older release neither reads nor writes the table (ADR-0003, N-1).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.expiry_obligation (
    id uuid PRIMARY KEY,
    holder uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('persons', 'members', 'accounts')),
    version bigint NOT NULL,
    person_ids uuid[] NOT NULL DEFAULT '{}',
    namespaces text[] NOT NULL DEFAULT '{}',
    account_ids text[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    lease_until timestamptz NOT NULL
);
