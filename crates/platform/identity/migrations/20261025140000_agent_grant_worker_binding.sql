-- agent_grant_worker_binding: allows the `worker` binding on agent grants (AG7 D3, ADR-0009): a grant held
-- in the worker for a Loops run, bound to no sandbox and never turned into a bearer token. The other CHECK
-- (`(binding = 'sandbox') = (sandbox_id IS NOT NULL)`) stays right for it: a worker grant has no sandbox id.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The replacement CHECK admits every value the old one did and adds `worker`, so dropping it removes
-- no guarantee existing clients rely on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.agent_grant DROP CONSTRAINT agent_grant_binding_check;
ALTER TABLE identity.agent_grant
    ADD CONSTRAINT agent_grant_binding_check CHECK (binding IN ('sandbox', 'probe', 'worker')) NOT VALID;
