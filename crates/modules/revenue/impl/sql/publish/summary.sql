-- revenue_api.account_revenue_summary (plan DT7c D13, ADR-0075 section 4): one row per mapped
-- account over the published build; see facts.sql for ${build_branches} (summary_branch.sql).
CREATE OR REPLACE VIEW ${revenue_api}.account_revenue_summary AS
${build_branches}
