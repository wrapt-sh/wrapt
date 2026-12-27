-- notes_project_compat_trigger: N-1 compatibility for PJ3 (ADR-0112, "Absorbing the Threads
-- projects"). The previous binary inserts spaces and notes without a project; these BEFORE INSERT
-- triggers give a space the first project (the fixed id of the Default project, a literal because a
-- module must not read projects.project) and a note its space's project when the column is null.
-- The current binary always writes the column. Triggers and functions go at the contract step (PJ8).
-- Qualify every object with the crate's schema (notes.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE FUNCTION notes.stamp_space_project() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.project_id IS NULL THEN
        NEW.project_id := '01930000-0000-7000-8000-00000000de01'::uuid;
    END IF;
    RETURN NEW;
END
$$;

CREATE FUNCTION notes.stamp_note_project() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.project_id IS NULL THEN
        SELECT s.project_id INTO NEW.project_id FROM notes.space s WHERE s.id = NEW.space_id;
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER space_stamp_project BEFORE INSERT ON notes.space
    FOR EACH ROW EXECUTE FUNCTION notes.stamp_space_project();
CREATE TRIGGER note_stamp_project BEFORE INSERT ON notes.note
    FOR EACH ROW EXECUTE FUNCTION notes.stamp_note_project();
