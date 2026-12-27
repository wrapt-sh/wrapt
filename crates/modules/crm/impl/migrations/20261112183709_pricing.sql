-- pricing: CP1 of ADR-0111 (Stripe prices on deals, a win-probability ladder, stage history).
-- Qualify every object with the crate's schema (crm.<name>); see ADR-0003.
--
-- Expand only (N-1 safe, ADR-0003): the migration widens one CHECK and adds nullable or defaulted
-- columns and new tables. It changes no deal value. The existing pipeline keeps its stored
-- `value_mode = 'per_unit'`, so the previous binary still reads it; the new code treats a
-- `per_unit` pipeline as Stripe-capable with an empty offer (the legacy fallback) and stores
-- `stripe` only when an admin saves a pricing rule.
-- The CRM tables are small and the new objects are empty, so the lock-taking statements below
-- are bounded by lock_timeout and statement_timeout.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The pipeline's value mode may now be 'stripe' (written only by the new binary's rule save).
-- squawk-ignore ban-drop-constraint
ALTER TABLE crm.pipeline DROP CONSTRAINT pipeline_value_mode_check;
ALTER TABLE crm.pipeline
    ADD CONSTRAINT pipeline_value_mode_check CHECK (value_mode IN ('manual', 'per_unit', 'stripe')) NOT VALID;
-- squawk-ignore constraint-missing-not-valid
ALTER TABLE crm.pipeline VALIDATE CONSTRAINT pipeline_value_mode_check;

ALTER TABLE crm.pipeline
    ADD COLUMN unit_field_entity text NOT NULL DEFAULT 'company'
        CONSTRAINT pipeline_unit_field_entity_check CHECK (unit_field_entity IN ('company', 'deal')),
    ADD COLUMN unit_label text NOT NULL DEFAULT 'unit'
        CONSTRAINT pipeline_unit_label_check CHECK (char_length(unit_label) BETWEEN 1 AND 40),
    ADD COLUMN unit_label_plural text NOT NULL DEFAULT 'units'
        CONSTRAINT pipeline_unit_label_plural_check CHECK (char_length(unit_label_plural) BETWEEN 1 AND 40),
    ADD COLUMN include_one_time boolean NOT NULL DEFAULT false;

-- The existing per-seat pipeline counts seats.
UPDATE crm.pipeline SET unit_label = 'seat', unit_label_plural = 'seats'
WHERE unit_field_key = 'seats';

-- Which Stripe products and prices a pipeline offers; a row with no price_id offers every
-- eligible price of the product, including later ones.
CREATE TABLE crm.pipeline_offer (
    id uuid PRIMARY KEY,
    pipeline_id uuid NOT NULL REFERENCES crm.pipeline (id),
    product_id text NOT NULL CHECK (char_length(product_id) BETWEEN 1 AND 255),
    price_id text CHECK (char_length(price_id) BETWEEN 1 AND 255),
    quantity_one boolean NOT NULL DEFAULT false
);
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX pipeline_offer_unique ON crm.pipeline_offer (pipeline_id, product_id, COALESCE(price_id, ''));

-- The price a deal snapshots (one per deal); evaluation reads only this row.
CREATE TABLE crm.deal_price (
    deal_id uuid PRIMARY KEY REFERENCES crm.deal (id),
    source_key text NOT NULL,
    stripe_price_id text NOT NULL,
    stripe_product_id text NOT NULL,
    product_name text NOT NULL,
    nickname text,
    currency text NOT NULL CHECK (currency ~ '^[a-z]{3}$'),
    billing_scheme text NOT NULL CHECK (billing_scheme IN ('per_unit', 'tiered')),
    tiers_mode text CHECK (tiers_mode IN ('graduated', 'volume')),
    unit_amount_decimal text,
    tiers jsonb NOT NULL DEFAULT '[]',
    transform_quantity jsonb,
    price_interval text CHECK (price_interval IN ('day', 'week', 'month', 'year')),
    -- squawk-ignore prefer-bigint-over-int
    interval_count integer CHECK (interval_count >= 1),
    price_type text NOT NULL CHECK (price_type IN ('recurring', 'one_time')),
    quantity_one boolean NOT NULL DEFAULT false,
    active_in_stripe boolean NOT NULL DEFAULT true,
    snapshot_hash text NOT NULL,
    snapshotted_at timestamptz NOT NULL
);
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX deal_price_stripe_price ON crm.deal_price (stripe_price_id);

ALTER TABLE crm.deal
    -- squawk-ignore prefer-bigint-over-int
    ADD COLUMN quantity integer CONSTRAINT deal_quantity_check CHECK (quantity >= 0),
    ADD COLUMN value_one_time_cents bigint CONSTRAINT deal_value_one_time_check CHECK (value_one_time_cents >= 0);

-- Win probability per stage: the ladder for existing pipelines. Open stages, in board order,
-- i = 0 .. n-1, get round5(10 + 70 i / (n - 1)) (50 for one open stage); won 100, lost 0.
-- A stage added by the previous binary reads 0 until an admin sets it.
ALTER TABLE crm.stage
    -- squawk-ignore prefer-bigint-over-int
    ADD COLUMN win_probability_pct integer NOT NULL DEFAULT 0
        CONSTRAINT stage_win_probability_check CHECK (win_probability_pct BETWEEN 0 AND 100);

UPDATE crm.stage s SET win_probability_pct = l.pct
FROM (
    SELECT id,
           CASE kind
               WHEN 'won' THEN 100
               WHEN 'lost' THEN 0
               ELSE CASE WHEN n = 1 THEN 50
                         ELSE ((2 * (10 * (n - 1) + 70 * i) + 5 * (n - 1)) / (10 * (n - 1)))::int * 5
                    END
           END AS pct
    FROM (
        SELECT id, kind,
               count(*) FILTER (WHERE kind = 'open') OVER (PARTITION BY pipeline_id) AS n,
               (count(*) FILTER (WHERE kind = 'open') OVER (PARTITION BY pipeline_id ORDER BY position)) - 1 AS i
        FROM crm.stage
    ) ranked
) l
WHERE s.id = l.id;

-- Every stage a deal entered (ADR-0111 amendment 2026-11-12): written in the same transaction as
-- each stage change, deal creation and reopen.
CREATE TABLE crm.deal_stage_entry (
    deal_id uuid NOT NULL REFERENCES crm.deal (id),
    stage_id uuid NOT NULL REFERENCES crm.stage (id),
    entered_at timestamptz NOT NULL,
    PRIMARY KEY (deal_id, stage_id, entered_at)
);
-- squawk-ignore require-concurrent-index-creation
CREATE INDEX deal_stage_entry_stage ON crm.deal_stage_entry (stage_id, entered_at);

-- Backfill from the timeline (kinds crm.created, crm.stage_changed, crm.reopened). A company merge
-- rewrites timeline rows to the surviving deal, so a deal that survived a deal merge, or holds
-- items naming another deal, is excluded: it gets only its current stage at stage_entered_at,
-- like a deal with no timeline rows. Merged deals get nothing.
INSERT INTO crm.deal_stage_entry (deal_id, stage_id, entered_at)
SELECT DISTINCT t.deal_id, s.id, t.occurred_at
FROM crm.timeline_item t
JOIN crm.deal d ON d.id = t.deal_id AND d.status <> 'merged'
JOIN crm.stage s ON s.pipeline_id = d.pipeline_id
    AND s.key = CASE t.kind WHEN 'crm.stage_changed' THEN t.payload ->> 'to_stage' ELSE t.payload ->> 'stage' END
WHERE t.kind IN ('crm.created', 'crm.stage_changed', 'crm.reopened')
  AND NOT EXISTS (SELECT 1 FROM crm.deal m WHERE m.merged_into_id = d.id)
  AND NOT EXISTS (
      SELECT 1 FROM crm.timeline_item o
      WHERE o.deal_id = d.id AND o.payload ->> 'deal' IS NOT NULL AND o.payload ->> 'deal' <> 'D-' || d.number
  )
ON CONFLICT DO NOTHING;

INSERT INTO crm.deal_stage_entry (deal_id, stage_id, entered_at)
SELECT d.id, d.stage_id, d.stage_entered_at
FROM crm.deal d
WHERE d.status <> 'merged'
  AND NOT EXISTS (SELECT 1 FROM crm.deal_stage_entry e WHERE e.deal_id = d.id)
ON CONFLICT DO NOTHING;
