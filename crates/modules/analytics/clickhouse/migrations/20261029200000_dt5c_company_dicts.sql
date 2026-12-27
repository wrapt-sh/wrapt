-- Company resolution inputs (DT5c D1, ADR-0066 "Resolution and precedence", ADR-0062 rule 7):
-- three dictionaries the one company SQL reads, so the session job and the web company reads
-- cannot drift. They reload in full every lifetime, like the CRM dimensions (ADR-0061).
GRANT SELECT ON ${analytics}.persons TO harness_dict;
GRANT SELECT ON ${analytics}.account_members TO harness_dict;
GRANT SELECT ON ${dim}.company_redirects TO harness_dict;

-- The person's email domain (the PII itself stays in Postgres, ADR-0062); persons without one are absent.
CREATE DICTIONARY IF NOT EXISTS ${analytics}.person_domain_dict (namespace String, person_id UUID, email_domain String)
PRIMARY KEY namespace, person_id
SOURCE(CLICKHOUSE(QUERY 'SELECT namespace, person_id, email_domain FROM ${analytics}.persons FINAL WHERE is_deleted = 0 AND notEmpty(email_domain)' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

-- The person's first account (ADR-0062 rule 7): `first_seen` of a membership is written once,
-- unlike `last_seen`, so the choice is stable when memberships change A -> B -> A.
CREATE DICTIONARY IF NOT EXISTS ${analytics}.person_account_dict (namespace String, person_id UUID, account_id String)
PRIMARY KEY namespace, person_id
SOURCE(CLICKHOUSE(QUERY 'SELECT namespace, person_id, argMin(account_id, first_seen) AS account_id FROM ${analytics}.account_members FINAL WHERE is_deleted = 0 GROUP BY namespace, person_id' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);

-- A merged company to its survivor (one hop, as the table is; CC6).
CREATE DICTIONARY IF NOT EXISTS ${dim}.company_redirects_dict (from_id UUID, to_id UUID)
PRIMARY KEY from_id
SOURCE(CLICKHOUSE(QUERY 'SELECT from_id, to_id FROM ${dim}.company_redirects FINAL WHERE is_deleted = 0' USER 'harness_dict'))
LAYOUT(COMPLEX_KEY_HASHED())
LIFETIME(MIN 60 MAX 300);
