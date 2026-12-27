-- task_project_compat_trigger: N-1 compatibility for PJ3 (ADR-0112, "Absorbing the Threads projects").
-- The previous binary inserts tasks, labels, task types and custom field definitions without a
-- project; these BEFORE INSERT triggers stamp the first project (the fixed id of the Default project,
-- a literal because a module must not read projects.project) when the column is null. The current
-- binary always writes the column. Triggers and functions go at the contract step (PJ8).
-- Qualify every object with the crate's schema (tasks.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE FUNCTION tasks.stamp_platform_project() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.platform_project_id IS NULL THEN
        NEW.platform_project_id := '01930000-0000-7000-8000-00000000de01'::uuid;
    END IF;
    RETURN NEW;
END
$$;

CREATE FUNCTION tasks.stamp_project() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.project_id IS NULL THEN
        NEW.project_id := '01930000-0000-7000-8000-00000000de01'::uuid;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER task_stamp_project BEFORE INSERT ON tasks.task
    FOR EACH ROW EXECUTE FUNCTION tasks.stamp_platform_project();
CREATE TRIGGER label_stamp_project BEFORE INSERT ON tasks.label
    FOR EACH ROW EXECUTE FUNCTION tasks.stamp_project();
CREATE TRIGGER task_type_stamp_project BEFORE INSERT ON tasks.task_type
    FOR EACH ROW EXECUTE FUNCTION tasks.stamp_project();
CREATE TRIGGER custom_field_def_stamp_project BEFORE INSERT ON tasks.custom_field_def
    FOR EACH ROW EXECUTE FUNCTION tasks.stamp_project();
