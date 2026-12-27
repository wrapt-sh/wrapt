-- board_projection: how far the projection of the document has read (plan BD1b task 6).
-- `projected_seq` is the document sequence the `item_index` rows, the link graph and
-- `item_count` reflect. It is the compaction watermark: updates above it are never folded away
-- before the projection has consumed them.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE boards.board ADD COLUMN projected_seq bigint NOT NULL DEFAULT 0;
