-- Add an optional note to widgets.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE fx_widgets.widget ADD COLUMN note text NULL;
