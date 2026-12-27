-- type_field_project_backfill: gives every type field the project of its type (ADR-0112, PJ8c drop). tasks.type_field holds the nine seeded rows, so one UPDATE is enough, no batching.
-- task_type.project_id is NOT NULL since PJ8a, and each type_key is a task_type key, so every row finds its project. Safe to rerun.
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '120s';

UPDATE tasks.type_field tf SET project_id = tt.project_id FROM tasks.task_type tt WHERE tt.key = tf.type_key AND tf.project_id IS NULL;
