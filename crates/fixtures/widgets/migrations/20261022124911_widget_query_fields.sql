-- widget_query_fields: the columns the collection-query fixture needs (ADR-0004 D16): a human
-- key number, queryable fields, the lifecycle columns and the ADR-0003 visibility columns.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE fx_widgets.widget
    ADD COLUMN number bigint NULL,
    ADD COLUMN status text NOT NULL DEFAULT 'todo',
    ADD COLUMN priority int8 NULL,
    ADD COLUMN labels text[] NOT NULL DEFAULT '{}',
    ADD COLUMN assignee uuid NULL,
    ADD COLUMN gadget_id uuid NULL,
    ADD COLUMN archived_at timestamptz NULL,
    ADD COLUMN deleted_at timestamptz NULL,
    ADD COLUMN visibility text NOT NULL DEFAULT 'org',
    ADD COLUMN acl_principals uuid[] NOT NULL DEFAULT '{}',
    ADD COLUMN data_class text NULL;

ALTER TABLE fx_widgets.widget
    ADD CONSTRAINT widget_status_check CHECK (status IN ('todo', 'doing', 'done')) NOT VALID;
ALTER TABLE fx_widgets.widget
    ADD CONSTRAINT widget_visibility_check CHECK (visibility IN ('org', 'restricted')) NOT VALID;
