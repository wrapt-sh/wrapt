-- project skillsets and per-thread skill records (ADR-0094 decisions 6, 7): the library skills a
-- project starts threads with, and the versions a thread pinned at creation. Expand only: new
-- tables and defaulted columns; nothing existing changes.
-- Qualify every object with the crate's schema (threads.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE threads.project_skill (
    project_id uuid NOT NULL REFERENCES threads.project (id),
    -- squawk-ignore prefer-bigint-over-smallint
    position smallint NOT NULL CHECK (position >= 0),
    skill_id uuid NOT NULL REFERENCES threads.skill (id),
    PRIMARY KEY (project_id, skill_id)
);

CREATE INDEX project_skill_order ON threads.project_skill (project_id, position);

ALTER TABLE threads.project ADD COLUMN include_builtins boolean NOT NULL DEFAULT true;

-- What a thread pinned: the name, content version and digest at creation, so the thread keeps
-- them after the skill is edited or deleted. The name is copied for the views and the manifest.
CREATE TABLE threads.thread_skill (
    thread_id uuid NOT NULL REFERENCES threads.thread (id),
    -- squawk-ignore prefer-bigint-over-smallint
    position smallint NOT NULL CHECK (position >= 0),
    skill_id uuid NOT NULL REFERENCES threads.skill (id),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 64),
    -- squawk-ignore prefer-bigint-over-int
    version integer NOT NULL CHECK (version >= 1),
    digest text NOT NULL CHECK (digest ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (thread_id, skill_id)
);

CREATE INDEX thread_skill_order ON threads.thread_skill (thread_id, position);

ALTER TABLE threads.thread ADD COLUMN skills_builtins boolean NOT NULL DEFAULT true;
