-- When Analytics first learned the address of a person, and whether a website told it (ADR-0126
-- section 6). The identity job writes both with the address. They stay empty on the rows from
-- before, and on those the previous release writes: such an address is older than any arrival.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE analytics.person
    ADD COLUMN email_known_at timestamptz,
    ADD COLUMN email_from_site boolean;
