-- squawk-ignore-file adding-foreign-key-constraint
-- board_folders: workspace folders of the Boards list (plan BD7b, ADR-0101 section 3).
-- A folder has no owner and no user reference (nothing for the privacy handler to erase); a board
-- is in zero or one folder. Names are unique ignoring case. The "at most 200 folders" rule is the
-- service's. `ON DELETE SET NULL` is only a safety net: the service files each board under "No
-- folder" itself (version, editor and event) before it deletes the folder.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE boards.folder (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80),
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL
);

CREATE UNIQUE INDEX folder_name_lower ON boards.folder (lower(name));

-- A new nullable column on a small table: the foreign key's scan and lock are brief.
-- squawk-ignore adding-foreign-key-constraint
ALTER TABLE boards.board
    ADD COLUMN folder_id uuid REFERENCES boards.folder (id) ON DELETE SET NULL;

-- A new index on an existing table: the boards table is small and the lock is brief.
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX board_folder ON boards.board (folder_id) WHERE folder_id IS NOT NULL;
