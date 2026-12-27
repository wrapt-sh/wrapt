-- Create the audit trail.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE audit.entry (
    id uuid PRIMARY KEY,
    action text NOT NULL
);
