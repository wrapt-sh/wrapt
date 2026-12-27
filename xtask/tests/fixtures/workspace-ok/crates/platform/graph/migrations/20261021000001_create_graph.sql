-- Create the graph tables.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE graph.entity (
    id uuid PRIMARY KEY,
    prefix text NOT NULL
);

CREATE TABLE graph.link (
    from_id uuid NOT NULL REFERENCES graph.entity (id),
    to_id uuid NOT NULL REFERENCES graph.entity (id),
    kind text NOT NULL
);
