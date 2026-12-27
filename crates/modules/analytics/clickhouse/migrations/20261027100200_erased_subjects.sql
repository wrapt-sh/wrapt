-- Erased subjects (ADR-0061, ADR-0019) and the dictionary the exposure view consults. Also the
-- dictionary-source user: a passwordless user that can log in only from the server itself and
-- holds SELECT on the dictionary source tables, so no credentials appear in DDL (DT2 plan D5).
CREATE USER IF NOT EXISTS harness_dict IDENTIFIED WITH no_password HOST LOCAL;

CREATE TABLE IF NOT EXISTS ${analytics}.erased_subjects (person_id UUID, erased_at DateTime)
ENGINE = ReplacingMergeTree ORDER BY person_id
TTL erased_at + INTERVAL 60 DAY;                                -- outlives the 30-day archive and reconciler window

GRANT SELECT ON ${analytics}.erased_subjects TO harness_dict;

CREATE DICTIONARY IF NOT EXISTS ${analytics}.erased_subjects_dict (person_id UUID, erased UInt8 DEFAULT 1)
PRIMARY KEY person_id
SOURCE(CLICKHOUSE(QUERY 'SELECT person_id, 1 AS erased FROM ${analytics}.erased_subjects' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 0 MAX 60);
