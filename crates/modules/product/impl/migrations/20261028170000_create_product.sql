-- create_product: the DT6a tables of the product module (ADR-0002, ADR-0003, plan DT6 D9).
-- A dashboard is an ordered list of cards; a card is a catalog metric (by key, validated by the
-- service because the catalog lives in another schema) or a saved insight of this schema. A saved
-- insight keeps a C3 ad hoc query as jsonb; the service parses it as the insight's kind. The
-- dashboard id is also the id of its external graph entity `dashboard:<slug>`. Enums are text
-- plus CHECK. At most 24 cards per dashboard, so `position` is a small integer.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE product.saved_insight (
    id uuid PRIMARY KEY,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    kind text NOT NULL CHECK (kind IN ('trend', 'breakdown', 'funnel', 'retention')),
    query jsonb NOT NULL CHECK (jsonb_typeof(query) = 'object'),
    namespace text NOT NULL CHECK (namespace ~ '^[a-z][a-z0-9_-]{0,63}$'),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    archived_at timestamptz
);

CREATE INDEX saved_insight_kind_idx ON product.saved_insight (kind, name, id);

CREATE TABLE product.dashboard (
    id uuid PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z][a-z0-9-]{0,63}$'),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 120),
    description text NOT NULL DEFAULT '' CHECK (char_length(description) <= 500),
    notes_md text NOT NULL DEFAULT '' CHECK (char_length(notes_md) <= 20000),
    namespace text NOT NULL CHECK (namespace ~ '^[a-z][a-z0-9_-]{0,63}$'),
    owner_id uuid NOT NULL REFERENCES identity."user" (id),
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    updated_by uuid NOT NULL REFERENCES identity."user" (id),
    archived_at timestamptz
);

CREATE TABLE product.dashboard_card (
    dashboard_id uuid NOT NULL REFERENCES product.dashboard (id),
    -- squawk-ignore prefer-bigint-over-int
    position integer NOT NULL CHECK (position BETWEEN 0 AND 23),
    kind text NOT NULL CHECK (kind IN ('metric', 'insight')),
    metric_key text CHECK (metric_key ~ '^MET-[0-9]+$'),
    insight_id uuid REFERENCES product.saved_insight (id),
    PRIMARY KEY (dashboard_id, position),
    CHECK (
        (kind = 'metric' AND metric_key IS NOT NULL AND insight_id IS NULL)
        OR (kind = 'insight' AND insight_id IS NOT NULL AND metric_key IS NULL)
    )
);

CREATE INDEX dashboard_card_insight_idx ON product.dashboard_card (insight_id)
    WHERE insight_id IS NOT NULL;
