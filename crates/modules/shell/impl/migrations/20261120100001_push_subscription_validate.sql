-- push_subscription_validate: validates the check of the previous migration in its own
-- transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE shell.user_pref VALIDATE CONSTRAINT user_pref_push_title_check;
