-- erasure of exported CRM identities (CC6 D20, ADR-0019, ADR-0062 "As built (CC6)").
-- `analytics.crm_sync` copies the CRM's person keys (`dim.person_email`: an HMAC of the email and
-- the person key `P-n`) into ClickHouse. An erasure request records the keys of its subject here,
-- in the same transaction that holds the `crm_sync` cursor row lock, so the sync never writes a
-- recorded key back and `analytics.erasure_purge` can delete the rows physically. Both lists are
-- one-way keys, not addresses.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE analytics.erasure_request
    ADD COLUMN email_hmacs text[] NOT NULL DEFAULT '{}',
    ADD COLUMN person_keys text[] NOT NULL DEFAULT '{}';
