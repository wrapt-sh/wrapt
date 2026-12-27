-- no-transaction
-- squawk-disable-assume-in-transaction
-- squawk-ignore-file require-lock-timeout, require-statement-timeout
-- What the recordings sweep reads to find recordings still to package (CC3 D4).
-- squawk-ignore prefer-robust-stmts
CREATE INDEX CONCURRENTLY recording_package_open_idx ON meetings.recording (package_state, updated_at) WHERE package_state IN ('none', 'pending', 'processing', 'waiting_toolchain');
