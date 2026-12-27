-- Create the task table.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE tasks.task (
    id uuid PRIMARY KEY,
    version bigint NOT NULL DEFAULT 1,
    title text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
