-- apply_ledger: the operation ledger and commit fence of the C8 handlers `product.event_definition`
-- and `web.event_definition` (DT6b review finding 3, ADR-0090 "Exactly once", module author guide
-- section 5 obligation 1). One row per `(proposal_id, operation)`, locked first in the transaction
-- that writes the change; `fenced_through` is raised by `settle` so a late attempt changes
-- nothing, and `result` holds the committed outcome so a retry after a lost response returns it.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE analytics.apply_ledger (
    proposal_id uuid NOT NULL,
    operation text NOT NULL,
    fenced_through bigint NOT NULL DEFAULT 0,
    result jsonb,
    PRIMARY KEY (proposal_id, operation)
);
