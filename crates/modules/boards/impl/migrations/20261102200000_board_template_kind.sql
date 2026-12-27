-- board_template_kind: a company template holds a whole board (`board`, the new-board picker's
-- entries) or one frame with its children (`frame`, inserted into an existing board). Plan
-- BD7c2 T4, ADR-0101. Every existing row is a board template or an ordinary board.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- A constant default: a metadata-only change, no table rewrite.
ALTER TABLE boards.board
    ADD COLUMN template_kind text NOT NULL DEFAULT 'board'
        CHECK (template_kind IN ('board', 'frame'));
