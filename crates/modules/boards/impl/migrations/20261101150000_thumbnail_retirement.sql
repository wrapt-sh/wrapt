-- BD7 follow-up (ADR-0014, ADR-0019): a replaced or erased thumbnail file is a cleanup obligation
-- that commits with the change that dropped its reference. The files service retires it after the
-- commit; the obligation is deleted only once the file is retired. A file under a legal hold keeps
-- its obligation until the hold is released, and the housekeeping job retries what is left.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE boards.thumbnail_retirement (
    board_id uuid NOT NULL REFERENCES boards.board (id) ON DELETE CASCADE,
    file_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (board_id, file_id)
);
