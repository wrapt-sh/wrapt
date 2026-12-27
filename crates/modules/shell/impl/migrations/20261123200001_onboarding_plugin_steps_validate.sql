-- onboarding_plugin_steps_validate: validates the checks of the previous migration in their own
-- transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE shell.onboarding_tick VALIDATE CONSTRAINT onboarding_tick_step_format_check;
ALTER TABLE shell.onboarding_step_policy VALIDATE CONSTRAINT onboarding_step_policy_step_length_check;
