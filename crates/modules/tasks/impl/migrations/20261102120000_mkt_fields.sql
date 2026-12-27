-- mkt_fields: the campaign field set of the `mkt` task type (Campaigns CM1, ADR-0104).
-- `campaign` holds the campaign slug and is set by Campaigns when it creates starter tasks.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position) VALUES
    ('019a0000-0000-7000-8000-00000000000d', 'task', 'channels', 'Channels', 'multi_select', '{"choices":[],"allow_other":true}', false, 12),
    ('019a0000-0000-7000-8000-00000000000e', 'task', 'campaign', 'Campaign', 'text', '{"max_len":40}', false, 13),
    ('019a0000-0000-7000-8000-00000000000f', 'task', 'launch_date', 'Launch date', 'date', '{}', false, 14),
    ('019a0000-0000-7000-8000-000000000010', 'task', 'target_metric', 'Target metric', 'text', '{}', false, 15);

INSERT INTO tasks.type_field (type_key, field_key, position, rule) VALUES
    ('mkt', 'channels', 0, '{}'),
    ('mkt', 'campaign', 1, '{}'),
    ('mkt', 'launch_date', 2, '{}'),
    ('mkt', 'target_metric', 3, '{}');
