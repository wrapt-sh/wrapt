-- local_owner: the local owner and the `local` sign-in method (OV1b, ADR-0123 D6).
-- Expand only (ADR-0003): one nullable column on `identity.instance` and its foreign key, added
-- NOT VALID and validated by the next migration; the `sign_in_method` check of
-- `session` and `desktop_login` is replaced by a strictly wider one that also accepts 'local', added
-- NOT VALID and validated by the next migration. An older release never meets a 'local' row: only
-- the new release writes one, and only for a proven-local request.
-- The sets keep every method of the passkeys migration (20261124150500), which runs first.
-- Qualify every object with the crate's schema (ADR-0003).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- The user that this computer's instance was set up for. SET NULL keeps the instance row when the
-- user row is erased. The foreign key is NOT VALID here (no table scan under a strong lock) and is
-- validated in the next file.
ALTER TABLE identity.instance ADD COLUMN local_owner_id uuid NULL;
ALTER TABLE identity.instance
    ADD CONSTRAINT instance_local_owner_id_fkey
    FOREIGN KEY (local_owner_id) REFERENCES identity."user" (id) ON DELETE SET NULL NOT VALID;

-- Widening: the constraints are re-added immediately as NOT VALID and validated in the next file.
-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.session DROP CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.session
    ADD CONSTRAINT session_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc', 'magic_link', 'passkey', 'local')) NOT VALID;

-- squawk-ignore ban-drop-constraint
ALTER TABLE identity.desktop_login DROP CONSTRAINT desktop_login_sign_in_method_check;
ALTER TABLE identity.desktop_login
    ADD CONSTRAINT desktop_login_sign_in_method_check
    CHECK (sign_in_method IN ('google', 'dev', 'password', 'oidc', 'magic_link', 'passkey', 'local')) NOT VALID;
