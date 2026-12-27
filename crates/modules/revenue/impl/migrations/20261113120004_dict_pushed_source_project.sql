-- dict_pushed accepts the `source_project` table (PJ7 T7, ADR-0112). Expand only: the CHECK list
-- only grows, so the previous binary (which never writes the new name) is unaffected.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The CHECK is replaced by a wider one (the list only grows), so no guarantee is lost.
-- squawk-ignore ban-drop-constraint
ALTER TABLE revenue.dict_pushed DROP CONSTRAINT dict_pushed_table_name_check;
ALTER TABLE revenue.dict_pushed ADD CONSTRAINT dict_pushed_table_name_check CHECK (table_name IN
    ('seat_settings', 'price_overrides', 'subscription_mrr_overrides', 'exclusions', 'customer_links', 'source_project'))
    NOT VALID;
-- Existing rows all satisfy the wider list; PJ8's contract wave validates the NOT VALID constraints
-- (ADR-0112), in its own transaction.
