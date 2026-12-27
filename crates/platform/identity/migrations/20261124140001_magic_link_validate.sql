-- magic_link_validate: validates the widened and new checks of the previous migration in their own
-- transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.auth_provider VALIDATE CONSTRAINT auth_provider_kind_check;
ALTER TABLE identity.auth_provider VALIDATE CONSTRAINT auth_provider_slug_check;
ALTER TABLE identity.auth_provider VALIDATE CONSTRAINT auth_provider_magic_link_shape;
ALTER TABLE identity.auth_provider VALIDATE CONSTRAINT auth_provider_magic_link_slug;
ALTER TABLE identity.session VALIDATE CONSTRAINT session_sign_in_method_check;
ALTER TABLE identity.desktop_login VALIDATE CONSTRAINT desktop_login_sign_in_method_check;
