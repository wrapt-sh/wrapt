-- signals_validate: validates the checks added NOT VALID by signals.
SET lock_timeout = '5s';
SET statement_timeout = '60s';

ALTER TABLE crm.timeline_item VALIDATE CONSTRAINT timeline_item_severity_check;
ALTER TABLE crm.timeline_item VALIDATE CONSTRAINT timeline_item_rule_check;
ALTER TABLE crm.company_summary VALIDATE CONSTRAINT company_summary_health_check;
ALTER TABLE crm.company_summary VALIDATE CONSTRAINT company_summary_billing_check;
