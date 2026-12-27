-- widget_validate_checks: validates the checks added NOT VALID by the previous migration, in
-- their own transaction so reads are not blocked while existing rows are checked.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE fx_widgets.widget VALIDATE CONSTRAINT widget_status_check;
ALTER TABLE fx_widgets.widget VALIDATE CONSTRAINT widget_visibility_check;
