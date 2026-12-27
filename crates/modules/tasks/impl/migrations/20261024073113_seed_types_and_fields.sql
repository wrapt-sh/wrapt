-- seed_types_and_fields: the six PRD-01 templates and MVP dev/ab field sets (WK1a D2).
-- Options use the shape parsed by harness_core::fields; later field sets need migrations.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

INSERT INTO tasks.task_type (key, label, color, icon, template_md, position) VALUES
    ('dev', 'Development', '#5E6AD2', 'code', E'## Problem\n\n## Proposal\n\n## Acceptance criteria\n', 0),
    ('ab', 'A/B test', '#A86BC2', 'flask', E'## Hypothesis\n\n## Evidence\n\n## Metric and guardrails\n\n## Variants\n\n## Risks\n', 1),
    ('sales', 'Sales', '#45A887', 'handshake', E'## Context\n\n## Ask\n\n## Next step\n', 2),
    ('mkt', 'Marketing', '#D59748', 'megaphone', E'## Goal\n\n## Audience\n\n## Channels\n\n## Measurement\n', 3),
    ('infra', 'Infrastructure', '#5A94C5', 'server', E'## Change\n\n## Risk\n\n## Rollback\n\n## Verification\n', 4),
    ('harness', 'Harness', '#C66A80', 'sparkles', E'## Problem\n\n## Proposal\n', 5);

INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position) VALUES
    ('019a0000-0000-7000-8000-000000000001', 'task', 'kind', 'Kind', 'select', '{"choices":["feature","bug","chore","spike"]}', false, 0),
    ('019a0000-0000-7000-8000-000000000002', 'task', 'repos', 'Repositories', 'multi_select', '{"choices":[],"allow_other":true}', false, 1),
    ('019a0000-0000-7000-8000-000000000003', 'task', 'component', 'Component', 'text', '{}', false, 2),
    ('019a0000-0000-7000-8000-000000000004', 'task', 'hypothesis', 'Hypothesis', 'text', '{"max_len":2000}', false, 3),
    ('019a0000-0000-7000-8000-000000000005', 'task', 'primary_metric', 'Primary metric', 'text', '{}', false, 4),
    ('019a0000-0000-7000-8000-000000000006', 'task', 'guardrails', 'Guardrails', 'text', '{"max_lines":2}', false, 5),
    ('019a0000-0000-7000-8000-000000000007', 'task', 'surface', 'Surface', 'select', '{"choices":["web","app","email","api","other"],"allow_other":false}', false, 6),
    ('019a0000-0000-7000-8000-000000000008', 'task', 'audience', 'Audience', 'text', '{}', false, 7),
    ('019a0000-0000-7000-8000-000000000009', 'task', 'expected_effect', 'Expected effect (%)', 'number', '{"integer":false,"min":-100,"max":1000}', false, 8);

INSERT INTO tasks.type_field (type_key, field_key, position, rule) VALUES
    ('dev', 'kind', 0, '{}'),
    ('dev', 'repos', 1, '{}'),
    ('dev', 'component', 2, '{}'),
    ('ab', 'hypothesis', 0, '{}'),
    ('ab', 'primary_metric', 1, '{}'),
    ('ab', 'guardrails', 2, '{}'),
    ('ab', 'surface', 3, '{}'),
    ('ab', 'audience', 4, '{}'),
    ('ab', 'expected_effect', 5, '{}');
