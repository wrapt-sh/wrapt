-- runner_binding: OV4a (ADR-0117 amendment, plan D4). Expand only (ADR-0003).
--
-- * threads.runner_binding: which control-plane service accounts (by NAME, the name the
--   `[threads] control_plane_accounts` list and the route guard use) may act for a runner
--   profile. A profile may have more than one account (an assignment); an unbound profile is
--   claimed by the first claiming call, see runner/binding.rs.
-- * Every profile whose current lease owner is `legacy:<account>` is bound to that account. A
--   profile held by a fenced owner (an opaque incarnation id) stays unbound: no account can be
--   derived in SQL; its running controller's next poll binds it. No operator step.
--
-- The statements are idempotent, so the file can be run again.
--
-- Down path: the previous release (N-1) does not read the table, so rolling back needs no data
-- change. To remove it after a rollback: DROP TABLE threads.runner_binding.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE IF NOT EXISTS threads.runner_binding (
    profile text NOT NULL,
    account text NOT NULL,
    bound_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (profile, account)
);

INSERT INTO threads.runner_binding (profile, account)
SELECT profile, substr(owner_id, length('legacy:') + 1)
FROM threads.runner_lease
WHERE left(owner_id, length('legacy:')) = 'legacy:'
  AND length(owner_id) > length('legacy:')
ON CONFLICT DO NOTHING;
