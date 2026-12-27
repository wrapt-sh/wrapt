-- signup_modes_validate: validates the shape check of the previous migration in its own
-- transaction.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE identity.signup_request VALIDATE CONSTRAINT signup_request_shape;
