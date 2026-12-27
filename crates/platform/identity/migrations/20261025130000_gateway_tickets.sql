-- gateway_tickets: identity.ticket, the single-use record of gateway tickets (ADR-0009, AG4 G2).
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Short-lived, single-use gateway tickets (ADR-0009). Store only the registered identity,
-- never the signed JWT or the caller's claims. DML grants come from the schema defaults.
CREATE TABLE identity.ticket (
    jti uuid PRIMARY KEY,
    audience text NOT NULL,
    subject uuid NOT NULL,
    issued_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz
);

CREATE INDEX ticket_expires_idx ON identity.ticket (expires_at);
