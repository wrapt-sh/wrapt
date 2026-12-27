-- data_class_format_check_validate: validates the format check of the previous migration in its own
-- transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity."grant" VALIDATE CONSTRAINT grant_data_class_format_check;
