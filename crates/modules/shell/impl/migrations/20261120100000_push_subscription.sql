-- push_subscription: Web Push (OS3f, ADR-0116). The instance's VAPID key pair, one active at a
-- time (a partial unique index; rotation retires it), and each person's browser subscriptions.
-- A subscription is bound to the public key it was created with (`vapid_key_id`, RFC 8292 4.2),
-- so rotating a key deletes the subscriptions bound to it. The endpoint and the two keys are
-- credentials: never logged, never in an API response. Times come from the injected clock.
-- Qualify every object with the crate's schema (shell.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE shell.push_vapid_key (
    id uuid PRIMARY KEY,
    public_key bytea NOT NULL,
    private_key bytea NOT NULL,
    created_at timestamptz NOT NULL,
    retired_at timestamptz NULL,
    CONSTRAINT push_vapid_key_public_check CHECK (octet_length(public_key) = 65),
    CONSTRAINT push_vapid_key_private_check CHECK (octet_length(private_key) = 32)
);

-- At most one active key: the constant expression makes every active row collide.
CREATE UNIQUE INDEX push_vapid_key_active_idx ON shell.push_vapid_key ((true)) WHERE retired_at IS NULL;

CREATE TABLE shell.push_subscription (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    endpoint text NOT NULL,
    p256dh bytea NOT NULL,
    auth bytea NOT NULL,
    user_agent text NULL,
    vapid_key_id uuid NOT NULL REFERENCES shell.push_vapid_key (id),
    created_at timestamptz NOT NULL,
    last_success_at timestamptz NULL,
    CONSTRAINT push_subscription_endpoint_unique UNIQUE (user_id, endpoint),
    CONSTRAINT push_subscription_endpoint_check CHECK (
        endpoint ~ '^https://' AND octet_length(endpoint) <= 2048
    ),
    CONSTRAINT push_subscription_p256dh_check CHECK (octet_length(p256dh) = 65),
    CONSTRAINT push_subscription_auth_check CHECK (octet_length(auth) = 16),
    CONSTRAINT push_subscription_agent_check CHECK (user_agent IS NULL OR char_length(user_agent) <= 200)
);

CREATE INDEX push_subscription_key_idx ON shell.push_subscription (vapid_key_id);

-- Opt-in routing (plan "Opt-in routing"): enabling push on a device sets `push_enabled`, and
-- `push_title` chooses what a push shows (`generic`, or `item`: the item's title unless it
-- carries a restricted data class).
ALTER TABLE shell.user_pref
    ADD COLUMN push_enabled boolean NOT NULL DEFAULT false,
    ADD COLUMN push_title text NOT NULL DEFAULT 'generic',
    ADD CONSTRAINT user_pref_push_title_check CHECK (push_title IN ('generic', 'item')) NOT VALID;
