-- person_redirect: a durable merge redirect (loser key -> winner key) recorded by the
-- `campaigns.merged` consumer, so a touch for a loser key that arrives after the merge is written
-- to the winner whatever the CRM port answers (ADR-0105). Keys only, no text.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE campaigns.person_redirect (
    loser_key text PRIMARY KEY CHECK (loser_key ~ '^P-[0-9]+$'),
    winner_key text NOT NULL CHECK (winner_key ~ '^P-[0-9]+$' AND winner_key <> loser_key),
    merged_at timestamptz NOT NULL
);
