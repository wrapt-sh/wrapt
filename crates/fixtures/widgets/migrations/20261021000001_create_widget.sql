-- Create the widget table (a fixture for the migration, query and OCC path).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE fx_widgets.widget (
    id uuid PRIMARY KEY,
    version bigint NOT NULL DEFAULT 1,
    title text NOT NULL,
    due_on date NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
