-- seed_themes: the generic theme taxonomy of ADR-0043 (about 25 admin-curated themes that Pass B
-- assigns; free topics are added per meeting).
SET lock_timeout = '5s';
SET statement_timeout = '60s';

INSERT INTO meetings.topic (id, kind, slug, name, description, position) VALUES
    (gen_random_uuid(), 'theme', 'pricing', 'Pricing', 'Plans, discounts, packaging and price changes', 1),
    (gen_random_uuid(), 'theme', 'onboarding', 'Onboarding', 'Getting new customers or staff started', 2),
    (gen_random_uuid(), 'theme', 'security_compliance', 'Security & compliance', 'Security reviews, audits, certifications and policies', 3),
    (gen_random_uuid(), 'theme', 'hiring', 'Hiring', 'Recruiting, interviews and offers', 4),
    (gen_random_uuid(), 'theme', 'roadmap', 'Roadmap', 'Planned product work and priorities', 5),
    (gen_random_uuid(), 'theme', 'pilot', 'Pilot', 'Trials and proofs of concept with customers', 6),
    (gen_random_uuid(), 'theme', 'analytics', 'Analytics', 'Metrics, dashboards and measurement', 7),
    (gen_random_uuid(), 'theme', 'integrations', 'Integrations', 'Connections with other products and APIs', 8),
    (gen_random_uuid(), 'theme', 'churn_retention', 'Churn & retention', 'Cancellations, renewals and keeping customers', 9),
    (gen_random_uuid(), 'theme', 'support', 'Support', 'Customer questions, tickets and escalations', 10),
    (gen_random_uuid(), 'theme', 'marketing', 'Marketing', 'Campaigns, content and positioning', 11),
    (gen_random_uuid(), 'theme', 'sales_pipeline', 'Sales pipeline', 'Deals, prospects and forecasts', 12),
    (gen_random_uuid(), 'theme', 'partnerships', 'Partnerships', 'Resellers, referrals and joint work', 13),
    (gen_random_uuid(), 'theme', 'infrastructure', 'Infrastructure', 'Hosting, reliability and deployments', 14),
    (gen_random_uuid(), 'theme', 'performance', 'Performance', 'Speed, scale and capacity', 15),
    (gen_random_uuid(), 'theme', 'incidents', 'Incidents', 'Outages, bugs in production and follow-ups', 16),
    (gen_random_uuid(), 'theme', 'documentation', 'Documentation', 'Guides, help articles and internal docs', 17),
    (gen_random_uuid(), 'theme', 'a_b_testing', 'A/B testing', 'Experiments, variants and results', 18),
    (gen_random_uuid(), 'theme', 'budget_finance', 'Budget & finance', 'Costs, invoices, forecasts and spending', 19),
    (gen_random_uuid(), 'theme', 'legal_contracts', 'Legal & contracts', 'Agreements, terms and negotiations', 20),
    (gen_random_uuid(), 'theme', 'team_culture', 'Team & culture', 'Ways of working, roles and feedback', 21),
    (gen_random_uuid(), 'theme', 'planning', 'Planning', 'Schedules, milestones and commitments', 22),
    (gen_random_uuid(), 'theme', 'customer_feedback', 'Customer feedback', 'What customers ask for or complain about', 23),
    (gen_random_uuid(), 'theme', 'competitors', 'Competitors', 'Other products and market moves', 24),
    (gen_random_uuid(), 'theme', 'ai_automation', 'AI & automation', 'Models, agents and automated workflows', 25);
