-- create_identity: the identity schema of ADR-0009 (users, groups, data-class grants, sessions, PATs, pending Google sign-ins) and the system user.
-- Qualify every object with the crate's schema (identity.<name>); see ADR-0003.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE identity."user" (
    id uuid PRIMARY KEY,
    email text NOT NULL UNIQUE CHECK (email = lower(email)),
    google_sub text UNIQUE,
    handle text NOT NULL UNIQUE CHECK (handle ~ '^@[a-z0-9][a-z0-9._-]{0,38}$'),
    display_name text NOT NULL,
    avatar_url text,
    timezone text NOT NULL DEFAULT 'UTC',
    role text NOT NULL CHECK (role IN ('admin', 'member', 'guest')),
    status text NOT NULL CHECK (status IN ('active', 'suspended', 'deactivated')),
    is_system boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    last_login_at timestamptz
);

CREATE TABLE identity."group" (
    id uuid PRIMARY KEY,
    slug text NOT NULL UNIQUE,
    name text NOT NULL,
    source text NOT NULL CHECK (source IN ('google', 'local')),
    google_email text
);

CREATE TABLE identity.group_member (
    group_id uuid NOT NULL REFERENCES identity."group" (id),
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    PRIMARY KEY (group_id, user_id)
);

CREATE INDEX group_member_user_idx ON identity.group_member (user_id);

CREATE TABLE identity."grant" (
    id uuid PRIMARY KEY,
    principal_kind text NOT NULL CHECK (principal_kind IN ('user', 'group')),
    principal_id uuid NOT NULL,
    data_class text NOT NULL
        CHECK (data_class IN ('revenue', 'crm.pii', 'recordings.private', 'analytics.pii', 'secrets')),
    reason text NOT NULL,
    granted_by uuid NOT NULL REFERENCES identity."user" (id),
    granted_at timestamptz NOT NULL,
    expires_at timestamptz,
    revoked_at timestamptz,
    revoked_by uuid REFERENCES identity."user" (id),
    CHECK ((revoked_at IS NULL) = (revoked_by IS NULL))
);

CREATE INDEX grant_principal_idx ON identity."grant" (principal_id) WHERE revoked_at IS NULL;

CREATE TABLE identity.session (
    id uuid PRIMARY KEY,
    id_hash bytea NOT NULL UNIQUE,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    created_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    idle_expires_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    auth_time timestamptz,
    csrf_secret bytea NOT NULL,
    ip inet,
    user_agent text,
    sign_in_method text NOT NULL CHECK (sign_in_method IN ('google', 'dev')),
    revoked_at timestamptz,
    revoked_reason text
);

CREATE INDEX session_user_idx ON identity.session (user_id) WHERE revoked_at IS NULL;

CREATE TABLE identity.pat (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES identity."user" (id),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 100),
    token_hash bytea NOT NULL UNIQUE,
    scopes text[] NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    last_used_at timestamptz,
    last_used_ip inet,
    revoked_at timestamptz
);

CREATE INDEX pat_user_idx ON identity.pat (user_id);

CREATE TABLE identity.oidc_login (
    state_hash bytea PRIMARY KEY,
    binding_hash bytea NOT NULL,
    nonce text NOT NULL,
    pkce_verifier text NOT NULL,
    return_to text NOT NULL,
    step_up boolean NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL
);

-- The platform's own user: the actor of system and integration work. No sign-in accepts it.
INSERT INTO identity."user"
    (id, email, handle, display_name, role, status, is_system, created_at, updated_at)
VALUES
    ('00000000-0000-7000-8000-000000000001', 'system@harness.example', '@system', 'Harness',
     'admin', 'active', true, now(), now());
