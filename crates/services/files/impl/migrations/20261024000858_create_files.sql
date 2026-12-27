-- create_files: the files service's tables (ADR-0014, SV2 plan D2).
-- files.object is a platform record, not a user-visible entity: no key, number, version or ACL
-- columns, because access is the owner's (graph.entity). Rows are never deleted; expired,
-- deleted and erased files stay as tombstones (status = 'deleted').
SET lock_timeout = '5s';
SET statement_timeout = '60s';

CREATE TABLE files.object (
    id uuid PRIMARY KEY,
    bucket text NOT NULL,
    -- Where the bytes the row describes live: the staging key while a single upload is pending,
    -- the multipart key for a multipart upload, the published attempt key once ready.
    key text NOT NULL,
    owner_ref text NOT NULL,
    owner_id uuid NOT NULL REFERENCES graph.entity (id),
    -- <module>/<entity type>/<owner id>/: where every key of the file lives, kept so erasure can
    -- sweep the owner's storage prefix whatever state the owner entity is in.
    owner_prefix text NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('attachment', 'image')),
    filename text NOT NULL CHECK (char_length(filename) BETWEEN 1 AND 255),
    data_class text,
    retention_class text,
    content_type text NOT NULL,
    size_bytes bigint CHECK (size_bytes >= 0),
    sha256 bytea CHECK (length(sha256) = 32),
    -- quarantined is reserved for malware scanning and unused in Phase 1.
    status text NOT NULL CHECK (status IN ('pending', 'ready', 'quarantined', 'deleted')),
    retention_until timestamptz,
    legal_hold boolean NOT NULL DEFAULT false,
    created_by uuid NOT NULL REFERENCES identity."user" (id),
    agent_ref text,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    ready_at timestamptz,
    deleted_at timestamptz,
    -- A purge of the published bytes was committed and is irreversible.
    purge_claimed_at timestamptz,
    -- The store confirmed the published bytes are gone.
    purged_at timestamptz,
    UNIQUE (bucket, key)
);

CREATE INDEX object_owner_ready_idx ON files.object (owner_id, created_at) WHERE status = 'ready';
-- Erasure by owner reaches every status.
CREATE INDEX object_owner_idx ON files.object (owner_id);

-- One row while an upload is pending; deleted when it ends.
CREATE TABLE files.upload (
    object_id uuid PRIMARY KEY REFERENCES files.object (id),
    mode text NOT NULL CHECK (mode IN ('single', 'multipart')),
    multipart_id text,
    declared_size bigint NOT NULL CHECK (declared_size >= 0),
    declared_sha256 bytea CHECK (length(declared_sha256) = 32),
    declared_content_type text NOT NULL,
    part_size bigint NOT NULL CHECK (part_size > 0),
    -- integer on purpose: S3 allows at most 10,000 parts per upload.
    -- squawk-ignore prefer-bigint-over-int
    part_count integer NOT NULL CHECK (part_count > 0),
    expires_at timestamptz NOT NULL,
    -- The latest expiry of any URL issued for the upload (register, refresh).
    url_expires_at timestamptz NOT NULL
);
-- The sweeper's expiry scan.
CREATE INDEX upload_expires_idx ON files.upload (expires_at);

-- A completion attempt's private copy, tracked before it is written.
CREATE TABLE files.attempt (
    id uuid PRIMARY KEY,
    object_id uuid NOT NULL REFERENCES files.object (id),
    bucket text NOT NULL,
    key text NOT NULL,
    started_at timestamptz NOT NULL
);
CREATE INDEX attempt_started_idx ON files.attempt (started_at);
CREATE INDEX attempt_object_idx ON files.attempt (object_id);

-- The durable ledger of store keys to delete (every version).
CREATE TABLE files.cleanup (
    bucket text NOT NULL,
    key text NOT NULL,
    object_id uuid REFERENCES files.object (id),
    -- For a multipart key: aborted again until the store no longer knows the upload.
    multipart_id text,
    not_before timestamptz NOT NULL,
    reason text NOT NULL CHECK (reason IN ('expired', 'superseded', 'staging', 'deleted', 'erased')),
    PRIMARY KEY (bucket, key)
);
CREATE INDEX cleanup_not_before_idx ON files.cleanup (not_before);
CREATE INDEX cleanup_object_idx ON files.cleanup (object_id);
