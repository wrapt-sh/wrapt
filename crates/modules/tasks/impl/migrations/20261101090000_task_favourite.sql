-- task_favourite: per-user task favourites for the Tasks sidebar (tasks-groom-menu plan, task 2).
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE tasks.favourite (
    task_id uuid NOT NULL REFERENCES tasks.task (id),
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (task_id, user_id)
);
CREATE INDEX favourite_user ON tasks.favourite (user_id);
