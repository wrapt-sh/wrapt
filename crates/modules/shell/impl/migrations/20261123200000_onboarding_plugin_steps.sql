-- onboarding_plugin_steps: a content plugin's self-report step id is `<plugin>.<item>` (PL6,
-- ADR-0115). Expand step: the tick check, which allowed only `granola`, gains a second arm for
-- that format, and the policy table's id length check grows from 64 to 128 characters (a plugin
-- id and an item id are each at most 63 characters). Both new checks are NOT VALID and validated
-- by the next migration; every existing row satisfies them, and the previous binary (N-1) only
-- reads and writes `granola` and the four core ids.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- Each old check is replaced by a strictly wider one in the same release, so no existing client loses a guarantee it relied on.
-- squawk-ignore ban-drop-constraint
ALTER TABLE shell.onboarding_tick DROP CONSTRAINT onboarding_tick_step_check;
ALTER TABLE shell.onboarding_tick
    ADD CONSTRAINT onboarding_tick_step_format_check
    CHECK (step_id = 'granola'
        OR (length(step_id) <= 128 AND step_id ~ '^[a-z0-9-]+[.][a-z0-9-]+$')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE shell.onboarding_step_policy DROP CONSTRAINT onboarding_step_policy_step_check;
ALTER TABLE shell.onboarding_step_policy
    ADD CONSTRAINT onboarding_step_policy_step_length_check
    CHECK (length(step_id) BETWEEN 1 AND 128) NOT VALID;
