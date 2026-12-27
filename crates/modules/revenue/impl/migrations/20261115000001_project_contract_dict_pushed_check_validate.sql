SET lock_timeout = '5s';
SET statement_timeout = '60s';
-- ADR-0112 contract step (PJ8a): validate the CHECK that PJ7 added NOT VALID when it added
-- `source_project`. Its own transaction; VALIDATE takes only SHARE UPDATE EXCLUSIVE.
ALTER TABLE revenue.dict_pushed VALIDATE CONSTRAINT dict_pushed_table_name_check;
