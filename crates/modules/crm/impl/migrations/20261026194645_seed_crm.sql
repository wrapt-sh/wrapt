-- seed_crm: the sales pipeline, its stages, profile fields, domain rules and the erasure key (CC4 D2).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

-- No pricing model is assumed: an admin chooses one, as for the pipeline of every later project.
INSERT INTO crm.pipeline (id, slug, name, value_mode, currency, lost_reasons) VALUES
    ('019a1000-0000-7000-8000-000000000001', 'sales', 'Sales', 'manual', 'USD',
     ARRAY['No budget', 'Chose a competitor', 'Building in-house', 'No response', 'Not a fit']);

INSERT INTO crm.stage (id, pipeline_id, key, name, position, kind) VALUES
    ('019a1000-0000-7000-8000-000000000011', '019a1000-0000-7000-8000-000000000001', 'inbound', 'Inbound', 0, 'open'),
    ('019a1000-0000-7000-8000-000000000012', '019a1000-0000-7000-8000-000000000001', 'contacted', 'Contacted', 1, 'open'),
    ('019a1000-0000-7000-8000-000000000013', '019a1000-0000-7000-8000-000000000001', 'demo', 'Demo', 2, 'open'),
    ('019a1000-0000-7000-8000-000000000014', '019a1000-0000-7000-8000-000000000001', 'pilot', 'Pilot', 3, 'open'),
    ('019a1000-0000-7000-8000-000000000015', '019a1000-0000-7000-8000-000000000001', 'won', 'Won', 4, 'won'),
    ('019a1000-0000-7000-8000-000000000016', '019a1000-0000-7000-8000-000000000001', 'lost', 'Lost', 5, 'lost');

INSERT INTO crm.custom_field_def (id, entity_type, key, label, type, options, required, position) VALUES
    ('019a1000-0000-7000-8000-000000000101', 'company', 'org_size', 'Org size', 'number', '{"integer":true,"min":0}', false, 0),
    ('019a1000-0000-7000-8000-000000000102', 'company', 'seats', 'Seats', 'number', '{"integer":true,"min":0}', false, 1),
    ('019a1000-0000-7000-8000-000000000103', 'company', 'use_cases', 'Use cases', 'multi_select',
     '{"choices":["Sales","Operations","Support","Marketing"],"allow_other":true}', false, 2),
    ('019a1000-0000-7000-8000-000000000104', 'company', 'support_channels', 'Support channels', 'multi_select',
     '{"choices":["Email","Chat","Phone","Social media","Forum"],"allow_other":true,"visible_if":{"field":"use_cases","in":["Support"]}}', false, 3),
    ('019a1000-0000-7000-8000-000000000105', 'company', 'industry', 'Industry', 'multi_select',
     '{"choices":["Software","Retail","Finance","Healthcare","Logistics"],"allow_other":true}', false, 4),
    ('019a1000-0000-7000-8000-000000000106', 'company', 'regions', 'Regions', 'multi_select',
     '{"choices":["North America","Europe","Asia-Pacific","Latin America","Middle East and Africa"],"allow_other":true}', false, 5),
    ('019a1000-0000-7000-8000-000000000107', 'company', 'languages', 'Languages', 'multi_select',
     '{"choices":["English","German","French","Spanish"],"allow_other":true}', false, 6),
    ('019a1000-0000-7000-8000-000000000108', 'company', 'existing_customer', 'Existing customer', 'checkbox', '{}', false, 7),
    ('019a1000-0000-7000-8000-000000000109', 'deal', 'pilot_start', 'Pilot start', 'date', '{}', false, 0);

INSERT INTO crm.domain_rule (pattern, kind, source) VALUES
    ('gmail.com', 'free_mail', 'seed'),
    ('googlemail.com', 'free_mail', 'seed'),
    ('outlook.com', 'free_mail', 'seed'),
    ('hotmail.com', 'free_mail', 'seed'),
    ('live.com', 'free_mail', 'seed'),
    ('msn.com', 'free_mail', 'seed'),
    ('yahoo.com', 'free_mail', 'seed'),
    ('icloud.com', 'free_mail', 'seed'),
    ('me.com', 'free_mail', 'seed'),
    ('proton.me', 'free_mail', 'seed'),
    ('protonmail.com', 'free_mail', 'seed'),
    ('aol.com', 'free_mail', 'seed'),
    ('gmx.com', 'free_mail', 'seed'),
    ('mail.com', 'free_mail', 'seed'),
    ('yandex.com', 'free_mail', 'seed'),
    ('zoho.com', 'free_mail', 'seed'),
    ('mailinator.com', 'disposable', 'seed'),
    ('guerrillamail.com', 'disposable', 'seed'),
    ('10minutemail.com', 'disposable', 'seed'),
    ('tempmail.com', 'disposable', 'seed'),
    ('zoom.us', 'ignored', 'seed'),
    ('calendly.com', 'ignored', 'seed'),
    ('resource.calendar.google.com', 'ignored', 'seed');

-- Generated once per database; ADR-0019 tombstones with a managed pepper replace it (CC4 D17).
INSERT INTO crm.erasure_key (id, key)
VALUES (1, decode(replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''), 'hex'));
