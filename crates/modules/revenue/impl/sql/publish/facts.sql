-- revenue_api.account_revenue_facts (plan DT7c D13, ADR-0075 section 4): the stable view over the
-- published build. ${build_branches} is one branch (facts_branch.sql) per build database that is
-- published or being published, joined with UNION ALL; each branch only returns rows while the
-- publication pointer names its build, so the views switch builds with one pointer insert.
CREATE OR REPLACE VIEW ${revenue_api}.account_revenue_facts AS
${build_branches}
