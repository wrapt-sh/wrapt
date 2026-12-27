-- BD6 follow-up (ADR-0019, ADR-0103): the agent ledgers name the board they belong to, so that a
-- legal hold on a board also protects its replay rows and apply results (erasure, delete mode and
-- expiry skip them). Rows written before this migration are linked from what their results hold.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE boards.tool_request ADD COLUMN board_id uuid;
ALTER TABLE boards.apply_ledger ADD COLUMN board_id uuid;

-- A direct write or revert result names its edit; a pending creation names its board.
UPDATE boards.tool_request r SET board_id = e.board_id
  FROM boards.agent_edit e
 WHERE r.board_id IS NULL AND e.id::text = r.result->>'revert_token';
UPDATE boards.tool_request r SET board_id = (r.result->>'board')::uuid
 WHERE r.board_id IS NULL
   AND r.result->>'board' ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$';
-- A finished creation names its board by reference (`B-n`).
UPDATE boards.tool_request r SET board_id = b.id
  FROM boards.board b
 WHERE r.board_id IS NULL AND r.tool = 'create_board'
   AND r.result->>'reference' = 'B-' || b.number::text;

-- An applied proposal names its edit or, for a creation, its board.
UPDATE boards.apply_ledger l SET board_id = e.board_id
  FROM boards.agent_edit e
 WHERE l.board_id IS NULL AND e.id::text = l.result->'inverse'->>'agent_edit_id';
UPDATE boards.apply_ledger l SET board_id = (l.result->>'created_id')::uuid
 WHERE l.board_id IS NULL
   AND l.result->>'created_id' ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$';
-- A revert row belongs to the board of the same proposal's apply row.
UPDATE boards.apply_ledger l SET board_id = a.board_id
  FROM boards.apply_ledger a
 WHERE l.board_id IS NULL AND l.operation = 'revert'
   AND a.proposal_id = l.proposal_id AND a.operation = 'apply' AND a.board_id IS NOT NULL;
