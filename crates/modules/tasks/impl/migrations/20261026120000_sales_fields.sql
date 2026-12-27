-- sales_fields: the CRM link fields of the `sales` task type (CC4 D21, ADR-0030).
-- `company` stays optional: a static required flag would break existing sales tasks.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position) VALUES
    ('019a0000-0000-7000-8000-00000000000a', 'task', 'company', 'Company', 'ref', '{"prefixes":["C"]}', false, 9),
    ('019a0000-0000-7000-8000-00000000000b', 'task', 'contact', 'Contact', 'ref', '{"prefixes":["P"]}', false, 10),
    ('019a0000-0000-7000-8000-00000000000c', 'task', 'next_action_kind', 'Next action', 'select', '{"choices":["follow_up","meeting"],"allow_other":false}', false, 11);

INSERT INTO tasks.type_field (type_key, field_key, position, rule) VALUES
    ('sales', 'company', 0, '{}'),
    ('sales', 'contact', 1, '{}'),
    ('sales', 'next_action_kind', 2, '{}');
